//! Fondos de tablero en la interfaz (docs/personalizacion.md#fondos-de-tablero).
//!
//! - Los de la paleta tienen su clase en `style.css` (`board-bg-blue`…).
//! - Los colores libres (`board-bg-c3a7bd5`) y las imágenes (`board-bg-i<nombre>`) reciben una
//!   clase propia cuya regla se añade a un proveedor de CSS de la aplicación.
//! - La imagen se descarga una vez a la caché, guardada por su nombre, que cambia con cada
//!   imagen: no caduca nunca. Mientras se descarga, o si falla, se pinta su tono medio.
//! - El mismo proveedor lleva las reglas de la ventana teñida con el fondo del tablero (la
//!   preferencia `tint-window`): tiene más prioridad que `style.css` para poder anularlo.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use aediles_core::background::Look;
use aediles_core::model::Background;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::runtime::run;
use crate::session::Session;

/// Tras un fallo de red no se vuelve a pedir la misma imagen hasta pasado este tiempo.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Ventana teñida: el fondo lo pinta la ventana entera y lo que hay encima deja de ser opaco.
/// Las superficies con texto (barra lateral, cabecera, listas) siguen siendo legibles: la barra
/// lateral es translúcida y la cabecera del tablero lleva un velo del tono contrario al texto.
///
/// El velo va en la barra superior entera (`.top-bar`) y no en la `headerbar`: dentro de la
/// barra, la cabecera deja 3 px por arriba y por abajo, y arriba se veía una franja del fondo
/// sin atenuar entre el borde de la ventana y el velo.
///
/// El de la barra lateral va en su contenido (`.main-sidebar`) y no en `.sidebar-pane`, que solo
/// existe con la ventana ancha: en la estrecha, la barra es una página y se quedaba sin velo.
const TINT_CSS: &str = "
window.board-tinted .board-surface { background-color: transparent; background-image: none; }
window.board-tinted .sidebar-pane { background-color: transparent; }
window.board-tinted .main-sidebar { background-color: alpha(var(--sidebar-bg-color), 0.84); }
window.board-tinted .main-sidebar headerbar { background-color: transparent; box-shadow: none; }
window.board-tinted .board-page > .top-bar headerbar { background-color: transparent; box-shadow: none; }
window.board-tinted.tint-dark .board-page > .top-bar { background-color: alpha(black, 0.28); box-shadow: none; }
window.board-tinted.tint-dark .board-page > .top-bar headerbar { color: white; }
window.board-tinted.tint-light .board-page > .top-bar { background-color: alpha(white, 0.5); box-shadow: none; }
window.board-tinted.tint-light .board-page > .top-bar headerbar { color: alpha(black, 0.8); }
window.board-tinted.tint-light .board-page > .top-bar toggle-group { --active-toggle-bg-color: white; --active-toggle-fg-color: alpha(black, 0.8); }
window.board-tinted .content-pane { background-color: transparent; }
";

thread_local! {
    static STYLES: RefCell<Styles> = RefCell::new(Styles::default());
}

#[derive(Default)]
struct Styles {
    provider: Option<gtk::CssProvider>,
    /// Clase → regla, en orden estable para no recargar el CSS si nada cambia.
    rules: BTreeMap<String, String>,
    /// Imágenes descargándose.
    pending: HashSet<String>,
    /// Imágenes que fallaron: las de red se reintentan pasado un rato; las demás, nunca.
    failed: HashMap<String, Option<Instant>>,
}

impl Styles {
    fn set_rule(&mut self, class: &str, rule: String) {
        if self.rules.get(class) == Some(&rule) {
            return;
        }
        self.rules.insert(class.to_owned(), rule);
        self.reload();
    }

    fn reload(&mut self) {
        let provider = self.provider.get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            if let Some(display) = gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
                );
            }
            provider
        });
        let mut css = String::from(TINT_CSS);
        for rule in self.rules.values() {
            css.push_str(rule);
            css.push('\n');
        }
        provider.load_from_string(&css);
    }
}

/// Carpeta de la caché de imágenes (privada de la aplicación en Flatpak).
fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("aediles").join("backgrounds")
}

/// Ruta de una imagen en la caché. `name` ya está validado (32 hexadecimales).
fn cache_path(name: &str) -> PathBuf {
    cache_dir().join(format!("{name}.webp"))
}

/// Clase de un icono de tablero (barra lateral, búsqueda, planificador): el color o su tono,
/// nunca la imagen.
pub fn swatch_class(background: &Background) -> String {
    match background.look() {
        Look::Preset(key) => format!("board-bg-{key}"),
        Look::Color(hex) => color_class(hex),
        Look::Image { color: Some(hex), .. } => color_class(hex),
        Look::Image { color: None, .. } => "board-bg-blue".to_owned(),
    }
}

/// Clase que pinta el fondo entero de un tablero. Si es una imagen que aún no está en la
/// caché, mientras se descarga vale su tono medio; al llegar, el tablero se da por cambiado y
/// quien lo muestra pide otra vez la clase, que ya es la de la imagen. Cambiar solo la regla de
/// una clase que ya tenía el nodo no bastaba: GTK no volvía a pintar el fondo hasta reabrir el
/// tablero (se veía al crear uno desde una plantilla).
pub fn background_class(session: &Session, board_id: &str, background: &Background) -> String {
    let Look::Image { name, color } = background.look() else { return swatch_class(background) };
    let class = format!("board-bg-i{name}");
    let color = color.unwrap_or("#1f6fb2");
    let path = cache_path(name);
    if path.is_file() {
        set_rule(&class, image_rule(&class, color, &path));
        class
    } else {
        fetch(session, board_id, name, &class, color);
        color_class(color)
    }
}

fn color_class(hex: &str) -> String {
    let hex = hex.trim_start_matches('#').to_ascii_lowercase();
    let class = format!("board-bg-c{hex}");
    set_rule(&class, format!(".{class} {{ background-color: #{hex}; }}"));
    class
}

fn image_rule(class: &str, color: &str, path: &std::path::Path) -> String {
    // La URI va codificada (espacios, comillas): no puede cerrar la cadena del CSS
    let uri = gio::File::for_path(path).uri();
    format!(
        ".{class} {{ background-color: {color}; background-image: url(\"{uri}\"); background-size: cover; \
         background-position: center; background-repeat: no-repeat; }}"
    )
}

fn set_rule(class: &str, rule: String) {
    STYLES.with(|styles| styles.borrow_mut().set_rule(class, rule));
}

/// Descarga la imagen a la caché (una vez a la vez por imagen) y completa su regla.
fn fetch(session: &Session, board_id: &str, name: &str, class: &str, color: &str) {
    let skip = STYLES.with(|styles| {
        let mut styles = styles.borrow_mut();
        let waiting = match styles.failed.get(name) {
            Some(Some(when)) => when.elapsed() < RETRY_AFTER,
            Some(None) => true,
            None => false,
        };
        waiting || !styles.pending.insert(name.to_owned())
    });
    if skip {
        return;
    }
    let (api, board, image, path) = (session.api(), board_id.to_owned(), name.to_owned(), cache_path(name));
    let (name, class, color, weak) = (name.to_owned(), class.to_owned(), color.to_owned(), session.downgrade());
    let board_id = board_id.to_owned();
    glib::spawn_future_local(async move {
        let target = path.clone();
        let result = run(async move {
            let bytes = api.board_background(&board, &image, false).await?;
            write_atomically(&target, &bytes).map_err(|e| aediles_core::Error::Data(e.to_string()))
        })
        .await;
        STYLES.with(|styles| {
            let mut styles = styles.borrow_mut();
            styles.pending.remove(&name);
            match &result {
                Ok(()) => {
                    styles.failed.remove(&name);
                }
                Err(e) => {
                    tracing::info!("could not download the board background: {e}");
                    // Sin red se reintenta más tarde; si ya no existe (otra imagen), nunca
                    let retry = e.is_transient().then(Instant::now);
                    styles.failed.insert(name.clone(), retry);
                }
            }
        });
        if result.is_ok() {
            set_rule(&class, image_rule(&class, &color, &path));
            if let Some(session) = weak.upgrade() {
                // Quien muestra el tablero (la vista y la ventana teñida) pone ya la clase de la imagen
                session.touch_board(&board_id);
                prune(&session);
            }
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

/// Quita de la caché las imágenes que ya no usa ningún tablero (al arrancar y tras cada
/// descarga: al cambiar el fondo, la imagen anterior deja de servirse).
pub fn prune(session: &Session) {
    let used: HashSet<String> = session
        .replica()
        .boards
        .values()
        .filter_map(|b| b.background.image_name().map(|n| format!("{n}.webp")))
        .collect();
    let Ok(entries) = std::fs::read_dir(cache_dir()) else { return };
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !used.contains(&file) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Al cerrar la sesión: fuera las imágenes de la caché y las reglas de esta cuenta.
pub fn forget() {
    let _ = std::fs::remove_dir_all(cache_dir());
    STYLES.with(|styles| {
        let mut styles = styles.borrow_mut();
        styles.rules.clear();
        styles.pending.clear();
        styles.failed.clear();
        if styles.provider.is_some() {
            styles.reload();
        }
    });
}

/// Fondo de la ventana teñida: las clases que hay que poner en la ventana para un tablero.
pub fn tint_classes(session: &Session, board_id: &str, background: &Background) -> Vec<String> {
    let tone = if background.is_dark() { "tint-dark" } else { "tint-light" };
    vec!["board-tinted".to_owned(), tone.to_owned(), background_class(session, board_id, background)]
}
