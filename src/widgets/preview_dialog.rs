//! Vista previa de los adjuntos de una tarjeta sin salir de la aplicación
//! (docs/personalizacion.md#vista-previa-de-adjuntos): imágenes, PDF y texto. Los demás se abren en
//! la aplicación predeterminada para su tipo, siempre tras confirmarlo, o se guardan.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use aediles_core::model::Attachment;
use gettextrs::gettext;
use gtk::{gdk, gio, glib};

use crate::i18n::{file_size, fill};
use crate::pdf::{self, PdfEvent};
use crate::runtime::run;
use crate::session::Session;
use crate::window::toast;

/// Un texto más largo se abre en su aplicación.
const MAX_TEXT: i64 = 1024 * 1024;

/// Ancho de las páginas de un PDF en la vista previa.
const PAGE_WIDTH: i32 = 780;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image,
    Pdf,
    Text,
    Other,
}

fn kind_of(mime: Option<&str>, size: Option<i64>) -> Kind {
    match mime.unwrap_or_default() {
        "application/pdf" => Kind::Pdf,
        "text/plain" | "text/csv" | "text/markdown" | "application/json" if size.unwrap_or(0) <= MAX_TEXT => Kind::Text,
        // Solo los formatos corrientes: SVG, TIFF y demás no pasan por los decodificadores
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => Kind::Image,
        _ => Kind::Other,
    }
}

/// Tipos de fichero que el sistema ejecuta (o que ejecutan algo) al abrirlos, en Windows y en
/// Linux (un `.jar` con Java instalado, un `.exe` con Wine, un paquete con su instalador).
const PROGRAMS: &[&str] = &[
    "accde",
    "ade",
    "adp",
    "appimage",
    "cab",
    "deb",
    "desktop",
    "deskthemepack",
    "flatpak",
    "flatpakref",
    "mde",
    "msu",
    "pyz",
    "pyzw",
    "rpm",
    "run",
    "sct",
    "sh",
    "snap",
    "theme",
    "themepack",
    "vsto",
    "website",
    "wsc",
    "xbap",
    "appinstaller",
    "application",
    "appref-ms",
    "appx",
    "appxbundle",
    "bat",
    "chm",
    "cmd",
    "com",
    "cpl",
    "diagcab",
    "exe",
    "gadget",
    "hlp",
    "hta",
    "img",
    "inf",
    "iso",
    "jar",
    "jnlp",
    "js",
    "jse",
    "library-ms",
    "lnk",
    "msc",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "pif",
    "ps1",
    "ps1xml",
    "ps2",
    "psc1",
    "psd1",
    "psm1",
    "py",
    "pyw",
    "rdp",
    "reg",
    "scf",
    "scr",
    "search-ms",
    "settingcontent-ms",
    "sh",
    "url",
    "vb",
    "vbe",
    "vbs",
    "vhd",
    "vhdx",
    "ws",
    "wsf",
    "wsh",
    "xll",
];

/// Si «abrir» el adjunto sería ejecutarlo.
fn is_program(name: &str) -> bool {
    let name = safe_name(name);
    name.rsplit_once('.').is_some_and(|(_, e)| PROGRAMS.contains(&e.to_lowercase().as_str()))
}

fn opens_as_program(attachment: &Attachment) -> bool {
    is_program(&attachment.name)
}

/// Abre un adjunto de fichero: con su vista previa o, si no la tiene, preguntando qué hacer.
pub fn open(session: &Session, attachment: &Attachment, parent: &impl IsA<gtk::Widget>) {
    match kind_of(attachment.mime.as_deref(), attachment.size) {
        Kind::Other => ask_to_open(session, attachment, parent),
        kind => present(session, attachment, kind, parent),
    }
}

fn present(session: &Session, attachment: &Attachment, kind: Kind, parent: &impl IsA<gtk::Widget>) {
    let header = adw::HeaderBar::new();
    let title = adw::WindowTitle::new(&attachment.name, &attachment.size.map(file_size).unwrap_or_default());
    header.set_title_widget(Some(&title));
    let external =
        gtk::Button::builder().icon_name("document-open-symbolic").tooltip_text(gettext("Open in Another App")).build();
    external.set_visible(!opens_as_program(attachment));
    let save = gtk::Button::builder().icon_name("document-save-symbolic").tooltip_text(gettext("Save As…")).build();
    let zoom = gtk::ToggleButton::builder()
        .icon_name("zoom-original-symbolic")
        .tooltip_text(gettext("Actual Size"))
        .visible(false)
        .build();
    header.pack_start(&save);
    header.pack_start(&external);
    header.pack_start(&zoom);
    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    stack.add_named(&adw::Spinner::new(), Some("loading"));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    let dialog =
        adw::Dialog::builder().title(&attachment.name).content_width(900).content_height(760).child(&toolbar).build();

    let (s, item, weak) = (session.clone(), attachment.clone(), dialog.downgrade());
    external.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            open_external(&s, &item, &dialog);
        }
    });
    let (s, item, weak) = (session.clone(), attachment.clone(), dialog.downgrade());
    save.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            save_as(&s, &item, &dialog);
        }
    });
    dialog.present(Some(parent));

    let (session, attachment, stack) = (session.clone(), attachment.clone(), stack.downgrade());
    let scale = parent.as_ref().scale_factor();
    glib::spawn_future_local(async move {
        let bytes = fetch(&session, &attachment).await;
        let Some(stack) = stack.upgrade() else { return };
        let content: Option<gtk::Widget> = match (bytes, kind) {
            (Err(e), _) => {
                let offline = matches!(e, aediles_core::Error::Network(_));
                let text = if offline { gettext("Attachments are shown with a connection.") } else { e.to_string() };
                show_problem(&stack, &gettext("The attachment could not be downloaded"), &text);
                return;
            }
            (Ok(bytes), Kind::Image) => image_view(&session, &attachment, bytes, &zoom).await,
            (Ok(bytes), Kind::Pdf) => pdf_view(bytes, scale).await,
            (Ok(bytes), _) => Some(text_view(&attachment.name, &bytes)),
        };
        match content {
            Some(content) => {
                stack.add_named(&content, Some("content"));
                stack.set_visible_child_name("content");
            }
            None => show_problem(
                &stack,
                &gettext("This file cannot be previewed"),
                &gettext("You can save it or open it in another app."),
            ),
        }
    });
}

fn show_problem(stack: &gtk::Stack, title: &str, description: &str) {
    let page = adw::StatusPage::builder()
        .icon_name("dialog-warning-symbolic")
        .title(title)
        .description(glib::markup_escape_text(description))
        .build();
    stack.add_named(&page, Some("problem"));
    stack.set_visible_child_name("problem");
}

/// La imagen, ajustada a la ventana; con el botón (o doble clic), a su tamaño real. Si el sistema
/// no sabe leer su formato, la miniatura que hizo el servidor.
async fn image_view(
    session: &Session,
    attachment: &Attachment,
    bytes: Vec<u8>,
    zoom: &gtk::ToggleButton,
) -> Option<gtk::Widget> {
    let texture = match decode(bytes).await {
        Some(texture) => texture,
        None => {
            let (api, url) = (session.api(), attachment.thumbnail_url.clone()?);
            decode(run(async move { api.download(&url).await }).await.ok()?).await?
        }
    };
    let picture = gtk::Picture::builder()
        .paintable(&texture)
        .content_fit(gtk::ContentFit::ScaleDown)
        .alternative_text(&attachment.name)
        .build();
    let scroller = gtk::ScrolledWindow::builder().child(&picture).hexpand(true).vexpand(true).build();
    zoom.set_visible(true);
    let weak = picture.downgrade();
    zoom.connect_toggled(move |zoom| {
        if let Some(picture) = weak.upgrade() {
            picture.set_can_shrink(!zoom.is_active());
        }
    });
    let click = gtk::GestureClick::new();
    let weak = zoom.downgrade();
    click.connect_pressed(move |_, presses, _, _| {
        if let (2, Some(zoom)) = (presses, weak.upgrade()) {
            zoom.set_active(!zoom.is_active());
        }
    });
    picture.add_controller(click);
    Some(scroller.upcast())
}

/// Descomprime la imagen fuera del hilo de la interfaz.
async fn decode(bytes: Vec<u8>) -> Option<gdk::Texture> {
    gio::spawn_blocking(move || gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()).await.ok().flatten()
}

/// Las páginas, una debajo de otra; las que aún no están pintadas ocupan su sitio en blanco.
async fn pdf_view(bytes: Vec<u8>, scale: i32) -> Option<gtk::Widget> {
    let events = pdf::render(bytes, (PAGE_WIDTH * scale) as f32);
    let Ok(PdfEvent::Opened { sizes, total }) = events.recv().await else { return None };
    let pages = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    let mut pictures = Vec::new();
    for (index, (width, height)) in sizes.iter().enumerate() {
        let number = fill(
            &gettext("Page {number} of {total}"),
            &[("number", &(index + 1).to_string()), ("total", &total.to_string())],
        );
        let picture = gtk::Picture::builder()
            .paintable(&gdk::Paintable::new_empty(width.ceil() as i32, height.ceil() as i32))
            .content_fit(gtk::ContentFit::Contain)
            .alternative_text(&number)
            .tooltip_text(&number)
            .css_classes(["pdf-page"])
            .build();
        pages.append(&picture);
        pictures.push(picture);
    }
    if total > sizes.len() {
        let more = fill(
            &gettext("Only the first {count} pages are shown. Open the file in another app to see the rest."),
            &[("count", &sizes.len().to_string())],
        );
        pages.append(&gtk::Label::builder().label(more).wrap(true).css_classes(["dimmed"]).build());
    }
    let clamp = adw::Clamp::builder().maximum_size(PAGE_WIDTH + 24).child(&pages).build();
    // Las páginas, a su altura natural: con la mínima, que es la de serie, encogerían hasta caber
    let viewport = gtk::Viewport::builder().vscroll_policy(gtk::ScrollablePolicy::Natural).child(&clamp).build();
    let scroller = gtk::ScrolledWindow::builder()
        .child(&viewport)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .build();
    // Las demás páginas van llegando con la vista ya abierta; si se cierra, se dejan de pintar
    let pictures: Vec<glib::WeakRef<gtk::Picture>> = pictures.iter().map(ObjectExt::downgrade).collect();
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            let PdfEvent::Page(index, page) = event else { break };
            let Some(picture) = pictures.get(index).and_then(glib::WeakRef::upgrade) else { break };
            let texture = gdk::MemoryTexture::new(
                page.width,
                page.height,
                gdk::MemoryFormat::R8g8b8a8Premultiplied,
                &glib::Bytes::from_owned(page.pixels),
                usize::try_from(page.width).unwrap_or(0) * 4,
            );
            picture.set_paintable(Some(&texture));
        }
    });
    Some(scroller.upcast())
}

fn text_view(name: &str, bytes: &[u8]) -> gtk::Widget {
    let view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(name)]);
    // Sin caracteres nulos: GTK cortaría el texto en el primero
    view.buffer().set_text(&String::from_utf8_lossy(bytes).replace('\0', "\u{fffd}"));
    gtk::ScrolledWindow::builder().child(&view).hexpand(true).vexpand(true).build().upcast()
}

// ---- Sin vista previa: otra aplicación o guardar ---------------------------------------------

fn ask_to_open(session: &Session, attachment: &Attachment, parent: &impl IsA<gtk::Widget>) {
    let program = opens_as_program(attachment);
    let (title, body) = if program {
        (
            gettext("“{name}” Can Run Programs"),
            gettext(
                "For your safety, Aediles does not open this type of file. You can save it, and open it yourself only if you trust whoever attached it.",
            ),
        )
    } else {
        (
            gettext("Open “{name}” in Another App?"),
            gettext(
                "Aediles cannot preview this type of file. It will be downloaded and opened in its default app. Open it only if you trust whoever attached it.",
            ),
        )
    };
    let alert = adw::AlertDialog::new(Some(&fill(&title, &[("name", &attachment.name)])), Some(&body));
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response("save", &gettext("Save As…"));
    if !program {
        alert.add_response("open", &gettext("Open"));
        alert.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    }
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    let (session, attachment, weak) = (session.clone(), attachment.clone(), parent.as_ref().downgrade());
    alert.connect_response(None, move |_, response| {
        let Some(parent) = weak.upgrade() else { return };
        match response {
            "open" => open_external(&session, &attachment, &parent),
            "save" => save_as(&session, &attachment, &parent),
            _ => {}
        }
    });
    alert.present(Some(parent));
}

/// Descarga el fichero a la caché y lo abre con la aplicación predeterminada (en Flatpak, con el
/// portal, que le da acceso solo a ese fichero).
fn open_external(session: &Session, attachment: &Attachment, parent: &impl IsA<gtk::Widget>) {
    if opens_as_program(attachment) {
        return ask_to_open(session, attachment, parent);
    }
    let window = parent.as_ref().root().and_downcast::<gtk::Window>();
    let (session, attachment) = (session.clone(), attachment.clone());
    toast(&gettext("Downloading the attachment…"));
    glib::spawn_future_local(async move {
        let Ok(bytes) = fetch(&session, &attachment).await else {
            toast(&gettext("The attachment could not be downloaded"));
            return;
        };
        // El identificador viene del servidor y forma parte de la ruta: solo vale un UUID
        if !is_uuid(&attachment.id) {
            toast(&gettext("The attachment could not be saved"));
            return;
        }
        let path = cache_dir().join(&attachment.id).join(safe_name(&attachment.name));
        let target = path.clone();
        let written = gio::spawn_blocking(move || write(&target, &bytes).is_ok()).await.unwrap_or(false);
        if !written {
            toast(&gettext("The attachment could not be saved"));
            return;
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if let Err(e) = launcher.launch_future(window.as_ref()).await
            && !e.matches(gtk::DialogError::Dismissed)
        {
            tracing::info!("could not open the attachment: {e}");
            toast(&gettext("No app could open the attachment"));
        }
    });
}

pub fn save_as(session: &Session, attachment: &Attachment, parent: &impl IsA<gtk::Widget>) {
    let window = parent.as_ref().root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileDialog::builder().initial_name(safe_name(&attachment.name)).modal(true).build();
    let (session, attachment) = (session.clone(), attachment.clone());
    glib::spawn_future_local(async move {
        let Ok(file) = dialog.save_future(window.as_ref()).await else { return };
        let Ok(bytes) = fetch(&session, &attachment).await else {
            toast(&gettext("The attachment could not be downloaded"));
            return;
        };
        match file.replace_contents_future(bytes, None, false, gio::FileCreateFlags::REPLACE_DESTINATION).await {
            Ok(_) => {
                if let Some(path) = file.path() {
                    mark_as_downloaded(&path);
                }
                toast(&gettext("Attachment saved"));
            }
            Err(_) => toast(&gettext("The attachment could not be saved")),
        }
    });
}

/// Descarga el adjunto con su URL firmada, que dura 5 minutos: si ya ha caducado (la tarjeta lleva
/// un rato abierta), pide otra.
async fn fetch(session: &Session, attachment: &Attachment) -> aediles_core::Result<Vec<u8>> {
    let (api, attachment) = (session.api(), attachment.clone());
    run(async move {
        if let Some(url) = &attachment.download_url {
            match api.download(url).await {
                Err(e) if e.status() == Some(403) => {}
                result => return result,
            }
        }
        let card = api.card(&attachment.card_id).await?;
        let current: Vec<Attachment> =
            card.get("attachments").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default();
        let url = current.into_iter().find(|a| a.id == attachment.id).and_then(|a| a.download_url);
        api.download(&url.ok_or_else(|| aediles_core::Error::Data("the attachment is gone".to_owned()))?).await
    })
    .await
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Deja la caché de Aediles (adjuntos abiertos, portadas, fondos) solo para quien usa el equipo.
pub fn restrict_cache() {
    let dir = glib::user_cache_dir().join("aediles");
    if std::fs::create_dir_all(&dir).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes)?;
    mark_as_downloaded(path);
    Ok(())
}

/// En Windows, la marca de «descargado de Internet» que ponen los navegadores: con ella el sistema
/// avisa antes de ejecutar el fichero y Office lo abre protegido. Solo la admiten los discos NTFS.
#[cfg(windows)]
fn mark_as_downloaded(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    if let Err(e) = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        tracing::info!("could not mark the attachment as downloaded: {e}");
    }
}

#[cfg(not(windows))]
fn mark_as_downloaded(_path: &Path) {}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("aediles").join("opened")
}

/// Borra los ficheros abiertos en otras aplicaciones (al arrancar y al cerrar la sesión).
pub fn forget() {
    let _ = std::fs::remove_dir_all(cache_dir());
}

/// Nombre de fichero seguro a partir del que le puso quien lo subió: sin rutas, sin caracteres de
/// control y sin empezar por punto.
fn safe_name(name: &str) -> String {
    safe_name_for(name, cfg!(windows))
}

/// En Windows, además, sin los caracteres que no admite (`:` escribiría en otra parte del fichero),
/// sin puntos ni espacios al final (los quita, y la extensión sería otra) y sin nombres de
/// dispositivo (`CON`, `COM1.txt`…).
fn safe_name_for(name: &str, windows: bool) -> String {
    let forbidden = |c: char| c == '/' || c == '\\' || c.is_control() || (windows && "<>:\"|?*".contains(c));
    let clean: String = name.chars().map(|c| if forbidden(c) { '_' } else { c }).collect();
    let mut clean = clean.trim().trim_start_matches('.').trim();
    if windows {
        clean = clean.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        let device = clean.split('.').next().unwrap_or_default().trim().to_uppercase();
        let numbered = |prefix| device.strip_prefix(prefix).is_some_and(|n: &str| n.chars().count() == 1 && n != "0");
        if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
            return format!("_{clean}");
        }
    }
    // El límite de los sistemas de ficheros es de 255 bytes; se conserva la extensión
    let (stem, extension) = clean.rsplit_once('.').map_or((clean, String::new()), |(s, e)| (s, format!(".{e}")));
    let mut stem = stem.to_owned();
    while stem.len() + extension.len() > 200 && !stem.is_empty() {
        stem.pop();
    }
    if stem.is_empty() { "attachment".to_owned() } else { format!("{stem}{extension}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_images_pdf_and_short_texts() {
        assert_eq!(kind_of(Some("image/webp"), Some(10)), Kind::Image);
        assert_eq!(kind_of(Some("application/pdf"), Some(10)), Kind::Pdf);
        assert_eq!(kind_of(Some("text/csv"), Some(10)), Kind::Text);
        assert_eq!(kind_of(Some("text/plain"), Some(MAX_TEXT + 1)), Kind::Other);
        assert_eq!(kind_of(Some("application/zip"), Some(10)), Kind::Other);
        assert_eq!(kind_of(None, None), Kind::Other);
    }

    #[test]
    fn recognizes_what_windows_would_run() {
        assert!(["setup.exe", "FACTURA.PDF.JS", "a.b.lnk", "macro.xll"].iter().all(|n| is_program(n)));
        assert!(!["informe.pdf", "exe", "hoja.xlsx", "programa.exe.txt"].iter().any(|n| is_program(n)));
    }

    #[test]
    fn makes_safe_file_names() {
        assert_eq!(safe_name("Informe final.pdf"), "Informe final.pdf");
        assert_eq!(safe_name("../../.bashrc"), "_.._.bashrc");
        assert_eq!(safe_name(".oculto"), "oculto");
        assert_eq!(safe_name("a\nb/c.txt"), "a_b_c.txt");
        assert_eq!(safe_name("..."), "attachment");
        assert_eq!(safe_name_for("acta: 12/3?.pdf", false), "acta: 12_3?.pdf");
        assert_eq!(safe_name_for("acta: 12/3?.pdf", true), "acta_ 12_3_.pdf");
        assert_eq!(safe_name_for("foto.exe. .", true), "foto.exe");
        assert_eq!(safe_name_for("nota.txt:oculto.exe", true), "nota.txt_oculto.exe");
        assert_eq!(safe_name_for("con.txt", true), "_con.txt");
        assert_eq!(safe_name_for("COM1", true), "_COM1");
        assert_eq!(safe_name_for("comida.txt", true), "comida.txt");
        let long = safe_name(&format!("{}.pdf", "ñ".repeat(300)));
        assert!(long.len() <= 200 && long.ends_with("ñ.pdf"));
    }
}
