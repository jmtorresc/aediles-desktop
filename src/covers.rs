//! Portadas con imagen (docs/personalizacion.md#portadas-con-imagen) e imágenes adjuntas dentro
//! del texto de una tarjeta (docs/personalizacion.md#imágenes-en-el-texto): las dos son la
//! miniatura del adjunto, así que comparten caché.
//!
//! La miniatura de la portada se descarga con la sesión (`GET /cards/{id}/cover/{adjunto}`) y se
//! guarda en la caché de la aplicación por el id del adjunto, cuyo contenido no cambia: no caduca.
//! Sin conexión se ve la que ya esté en la caché. Las imágenes que aún se están descargando se
//! pintan como un hueco, y al llegar se ponen en todas las tarjetas que las esperan.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::runtime::run;
use crate::session::Session;

/// Tras un fallo de red se vuelve a pedir la portada pasado este tiempo.
const RETRY_OFFLINE: Duration = Duration::from_secs(60);

/// Una portada recién elegida en esta réplica puede no ser aún la del servidor (404 mientras
/// llega la operación): se reintenta pronto, unas cuantas veces.
const RETRY_SOON: Duration = Duration::from_secs(4);
const ATTEMPTS: u32 = 6;

#[derive(Default)]
struct Covers {
    /// Imágenes esperando su portada, por adjunto.
    waiting: HashMap<String, Vec<glib::WeakRef<gtk::Picture>>>,
    /// Portadas descargándose.
    pending: HashSet<String>,
    /// Las que fallaron: cuándo se puede volver a pedir (nunca si se agotaron los intentos) y
    /// cuántas veces van.
    failed: HashMap<String, (Option<Instant>, u32)>,
}

thread_local! {
    static COVERS: RefCell<Covers> = RefCell::new(Covers::default());
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("aediles").join("covers")
}

/// Ruta en la caché. `attachment` ya viene validado como UUID (`Card::cover_attachment`).
fn cache_path(attachment: &str) -> PathBuf {
    cache_dir().join(format!("{attachment}.webp"))
}

/// La imagen de portada de una tarjeta: recortada para llenar su sitio, nunca deformada. `card_id`
/// es la tarjeta que tiene la portada (en una espejo, su original).
pub fn picture(session: &Session, card_id: &str, attachment: &str) -> gtk::Picture {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .can_shrink(true)
        .hexpand(true)
        .css_classes(["card-cover-image"])
        // Es decorativa: el resumen de la tarjeta ya dice que tiene portada
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    let path = cache_path(attachment);
    if path.is_file() {
        show(&picture, &path);
    } else {
        wait_for(attachment, &picture);
        fetch(session, card_id, attachment);
    }
    picture
}

/// Imagen adjunta dentro del texto de una tarjeta (`![texto](attachment:ID)`): entera, sin
/// recortar ni agrandar. `card_id` es la tarjeta del texto (en una espejo, su original).
pub fn inline_picture(session: &Session, card_id: &str, attachment: &str, alt: &str) -> gtk::Picture {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::ScaleDown)
        .can_shrink(true)
        .halign(gtk::Align::Start)
        .alternative_text(alt)
        .css_classes(["inline-image"])
        .build();
    picture.set_size_request(-1, 48);
    // Al llegar la imagen, su altura (como mucho 360 px); el ancho se ajusta al sitio que haya
    picture.connect_paintable_notify(|picture| {
        if let Some(paintable) = picture.paintable() {
            picture.set_size_request(-1, paintable.intrinsic_height().clamp(24, 360));
        }
    });
    let path = cache_path(attachment);
    if path.is_file() {
        show(&picture, &path);
    } else {
        wait_for(attachment, &picture);
        fetch_from(session, card_id, attachment, Source::Inline);
    }
    picture
}

/// Apunta la imagen para ponerle la miniatura cuando llegue. Si ya no se va a pedir (se agotaron
/// los intentos), no: la lista crecería con cada repintado sin vaciarse nunca.
fn wait_for(attachment: &str, picture: &gtk::Picture) {
    COVERS.with(|covers| {
        let mut covers = covers.borrow_mut();
        if matches!(covers.failed.get(attachment), Some((None, _))) {
            return;
        }
        let waiting = covers.waiting.entry(attachment.to_owned()).or_default();
        // Fuera las de tarjetas que ya no existen
        waiting.retain(|picture| picture.upgrade().is_some());
        waiting.push(picture.downgrade());
    });
}

/// De dónde se descarga la miniatura: la portada solo se sirve mientras es la portada.
#[derive(Clone, Copy)]
enum Source {
    Cover,
    Inline,
}

/// Pone la imagen de la caché. Con una textura cargada aquí y no con `set_filename`: GtkPicture
/// no pinta los WebP que abre por su cuenta (GTK 4.24), aunque sí los que recibe ya cargados.
fn show(picture: &gtk::Picture, path: &std::path::Path) {
    match gdk::Texture::from_filename(path) {
        Ok(texture) => picture.set_paintable(Some(&texture)),
        Err(e) => tracing::info!("could not read the cached card cover: {e}"),
    }
}

/// Descarga una portada a la caché (una vez a la vez por adjunto) y la pone donde se espera.
fn fetch(session: &Session, card_id: &str, attachment: &str) {
    fetch_from(session, card_id, attachment, Source::Cover);
}

fn fetch_from(session: &Session, card_id: &str, attachment: &str, source: Source) {
    let skip = COVERS.with(|covers| {
        let mut covers = covers.borrow_mut();
        let waiting = match covers.failed.get(attachment) {
            Some((Some(retry_at), _)) => Instant::now() < *retry_at,
            Some((None, _)) => true,
            None => false,
        };
        waiting || !covers.pending.insert(attachment.to_owned())
    });
    if skip {
        return;
    }
    let (api, card, id, path) = (session.api(), card_id.to_owned(), attachment.to_owned(), cache_path(attachment));
    let (name, card_again, weak) = (attachment.to_owned(), card_id.to_owned(), session.downgrade());
    glib::spawn_future_local(async move {
        let target = path.clone();
        let result = run(async move {
            let bytes = match source {
                Source::Cover => api.card_cover(&card, &id).await?,
                Source::Inline => api.card_image(&card, &id).await?,
            };
            write_atomically(&target, &bytes).map_err(|e| aediles_core::Error::Data(e.to_string()))
        })
        .await;
        let (waiting, retry) = COVERS.with(|covers| {
            let mut covers = covers.borrow_mut();
            covers.pending.remove(&name);
            match &result {
                Ok(()) => {
                    covers.failed.remove(&name);
                    (covers.waiting.remove(&name).unwrap_or_default(), None)
                }
                Err(e) => {
                    tracing::info!("could not download the card cover: {e}");
                    let attempts = covers.failed.get(&name).map_or(0, |(_, n)| *n) + 1;
                    let delay = if e.is_transient() {
                        Some(RETRY_OFFLINE)
                    } else {
                        (attempts < ATTEMPTS).then_some(RETRY_SOON)
                    };
                    covers.failed.insert(name.clone(), (delay.map(|d| Instant::now() + d), attempts));
                    if delay.is_none() {
                        // No se va a pedir más: nadie la espera
                        covers.waiting.remove(&name);
                    }
                    (Vec::new(), delay)
                }
            }
        });
        for picture in waiting.iter().filter_map(glib::WeakRef::upgrade) {
            show(&picture, &path);
        }
        // Se vuelve a pedir sola si sigue habiendo tarjetas que la esperan
        if let Some(delay) = retry {
            glib::timeout_add_local_once(delay, move || {
                let alive = COVERS.with(|covers| {
                    covers.borrow().waiting.get(&name).is_some_and(|w| w.iter().any(|p| p.upgrade().is_some()))
                });
                if let Some(session) = weak.upgrade().filter(|_| alive) {
                    fetch_from(&session, &card_again, &name, source);
                }
            });
        }
    });
}

fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}

/// Quita de la caché las portadas e imágenes que ya no usa ninguna tarjeta (al arrancar).
pub fn prune(session: &Session) {
    let used: HashSet<String> = {
        let replica = session.replica();
        let mut used = replica.cover_attachments();
        used.extend(replica.inline_image_attachments());
        used.into_iter().map(|id| format!("{id}.webp")).collect()
    };
    let Ok(entries) = std::fs::read_dir(cache_dir()) else { return };
    for entry in entries.flatten() {
        if !used.contains(&*entry.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Al cerrar la sesión: fuera las portadas de esta cuenta.
pub fn forget() {
    let _ = std::fs::remove_dir_all(cache_dir());
    COVERS.with(|covers| *covers.borrow_mut() = Covers::default());
}
