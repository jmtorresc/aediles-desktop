//! Adjuntar ficheros a una tarjeta: con el botón, soltándolos encima (desde Archivos) o
//! pegándolos (una captura del portapapeles). Siempre la misma subida, con los mismos límites
//! del servidor y el mismo aviso cuando un proxy rechaza un fichero demasiado grande.

use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gdk, gio, glib};

use crate::i18n::fill;
use crate::runtime::run;
use crate::session::{Connection, Session};
use crate::widgets::common::upload_error;
use crate::window::toast;

/// Lo que se espera, como mucho, a que una tarjeta recién creada llegue al servidor.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Sube ficheros a una tarjeta uno tras otro; `done` al terminar (para refrescar la lista).
pub fn upload_files(session: &Session, card_id: &str, files: Vec<gio::File>, done: impl Fn() + 'static) {
    let (session, card_id) = (session.clone(), card_id.to_owned());
    glib::spawn_future_local(async move {
        let mut any = false;
        for file in files {
            let name = file
                .basename()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "file".to_owned());
            let Ok((bytes, _)) = file.load_contents_future().await else {
                toast(&fill(&gettext("“{name}” could not be read"), &[("name", &name)]));
                continue;
            };
            let (content_type, _) = gio::content_type_guess(Some(&name), Some(&*bytes));
            let mime = gio::content_type_get_mime_type(&content_type)
                .map_or_else(|| "application/octet-stream".to_owned(), |m| m.to_string());
            if !upload(&session, &card_id, name, bytes.to_vec(), mime).await {
                break;
            }
            any = true;
        }
        if any {
            session.sync();
        }
        done();
    });
}

/// Sube un contenido ya leído (una imagen pegada). Devuelve si ha ido bien.
async fn upload(session: &Session, card_id: &str, name: String, bytes: Vec<u8>, mime: String) -> bool {
    upload_returning(session, card_id, name, bytes, mime, false).await.is_some()
}

/// Como `upload`, pero devuelve el id del adjunto creado. Con `inline`, la imagen es para el texto
/// de la tarjeta y no pasa a ser su portada.
async fn upload_returning(
    session: &Session,
    card_id: &str,
    name: String,
    bytes: Vec<u8>,
    mime: String,
    inline: bool,
) -> Option<String> {
    toast(&fill(&gettext("Uploading “{name}”…"), &[("name", &name)]));
    let (api, id, key) = (session.api(), card_id.to_owned(), aediles_core::new_id());
    match run(async move { api.upload_attachment_as(&id, Some((name, bytes, mime)), None, inline, &key).await }).await {
        Ok(value) => Some(
            value
                .pointer("/data/id")
                .or_else(|| value.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned(),
        ),
        Err(e) => {
            toast(&upload_error(&e, &gettext("Attaching needs a connection")));
            None
        }
    }
}

/// Pega en el texto de una tarjeta una imagen del portapapeles (una captura): la adjunta y llama a
/// `inserted` con su id y su nombre para poner su referencia (docs/personalizacion.md#imágenes-en-el-texto).
/// `false` si no hay solo una imagen (el texto lo pega el propio campo).
pub fn paste_image(
    session: &Session,
    card_id: &str,
    widget: &impl IsA<gtk::Widget>,
    inserted: impl Fn(String, String) + 'static,
) -> bool {
    let clipboard = widget.clipboard();
    let formats = clipboard.formats().union_deserialize_types();
    if !formats.contains_type(gdk::Texture::static_type()) || formats.contains_type(glib::Type::STRING) {
        return false;
    }
    let (session, card_id) = (session.clone(), card_id.to_owned());
    glib::spawn_future_local(async move {
        let Ok(Some(texture)) = clipboard.read_texture_future().await else {
            toast(&gettext("The image could not be pasted"));
            return;
        };
        let stamp = glib::DateTime::now_local()
            .and_then(|now| now.format("%Y-%m-%d %H.%M.%S"))
            .map(|s| s.to_string())
            .unwrap_or_default();
        let name = format!("{}.png", fill(&gettext("Pasted image {date}"), &[("date", &stamp)]));
        let bytes = texture.save_to_png_bytes().to_vec();
        if let Some(id) = upload_returning(&session, &card_id, name.clone(), bytes, "image/png".to_owned(), true).await
            && !id.is_empty()
        {
            inserted(id, name);
            session.sync();
        }
    });
    true
}

/// Sube ficheros a una tarjeta que se acaba de crear en esta réplica, en cuanto el servidor la
/// tiene. Sin conexión se queda creada sin ellos y se avisa.
pub fn upload_when_sent(session: &Session, card_id: &str, files: Vec<gio::File>) {
    let (weak, card_id) = (session.downgrade(), card_id.to_owned());
    session.flush();
    glib::spawn_future_local(async move {
        let started = std::time::Instant::now();
        loop {
            let Some(session) = weak.upgrade() else { return };
            if !session.replica().card_unsent(&card_id) {
                upload_files(&session, &card_id, files, || {});
                return;
            }
            if session.connection() == Connection::Offline || started.elapsed() > SEND_TIMEOUT {
                toast(&gettext("The card was created without the files: attaching needs a connection"));
                return;
            }
            drop(session);
            glib::timeout_future(Duration::from_millis(250)).await;
        }
    });
}

/// Soltar ficheros sobre `widget` (se resalta al pasar por encima con ellos).
pub fn file_drop_target(widget: &impl IsA<gtk::Widget>, on_files: impl Fn(Vec<gio::File>, f64, f64) + 'static) {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    target.connect_drop(move |_, value, x, y| {
        let Ok(list) = value.get::<gdk::FileList>() else { return false };
        let files = list.files();
        if files.is_empty() {
            return false;
        }
        on_files(files, x, y);
        true
    });
    widget.add_controller(target);
}

/// Pega en una tarjeta lo que haya en el portapapeles: ficheros (copiados en Archivos) o una
/// imagen (una captura de pantalla, como PNG). `false` si no hay nada que adjuntar.
pub fn paste(session: &Session, card_id: &str, widget: &impl IsA<gtk::Widget>, done: impl Fn() + 'static) -> bool {
    let clipboard = widget.clipboard();
    // Lo copiado en otra aplicación solo anuncia tipos MIME: se traducen a los tipos de GDK
    let formats = clipboard.formats().union_deserialize_types();
    let (session, card_id) = (session.clone(), card_id.to_owned());
    if formats.contains_type(gdk::FileList::static_type()) {
        glib::spawn_future_local(async move {
            let Ok(value) = clipboard.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await
            else {
                return;
            };
            if let Ok(list) = value.get::<gdk::FileList>() {
                upload_files(&session, &card_id, list.files(), done);
            }
        });
        return true;
    }
    if formats.contains_type(gdk::Texture::static_type()) {
        glib::spawn_future_local(async move {
            let Ok(Some(texture)) = clipboard.read_texture_future().await else {
                toast(&gettext("The image could not be pasted"));
                return;
            };
            let stamp = glib::DateTime::now_local()
                .and_then(|now| now.format("%Y-%m-%d %H.%M.%S"))
                .map(|s| s.to_string())
                .unwrap_or_default();
            let name = format!("{}.png", fill(&gettext("Pasted image {date}"), &[("date", &stamp)]));
            let bytes = texture.save_to_png_bytes().to_vec();
            if upload(&session, &card_id, name, bytes, "image/png".to_owned()).await {
                session.sync();
            }
            done();
        });
        return true;
    }
    false
}
