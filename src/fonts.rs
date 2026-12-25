//! En Windows, las mismas fuentes que en GNOME: Adwaita Sans para la interfaz y Adwaita Mono para el
//! código.
//!
//! Allí GTK toma la fuente del sistema (Segoe UI 9), más pequeña y con otro dibujo que la de Linux.
//! El paquete lleva las de GNOME en `share/fonts/adwaita` (build-aux/build-windows.sh) y aquí se
//! cargan en el mapa de fuentes de Pango, sin instalarlas en el sistema.

use std::path::{Path, PathBuf};

use gtk::gdk;
use gtk::prelude::*;

use crate::config::{MONOSPACE, share_dir};

/// La de GNOME (`org.gnome.desktop.interface font-name`).
const INTERFACE: &str = "Adwaita Sans";
const INTERFACE_SIZE: u32 = 11;

/// El nombre con que Windows registra una fuente del paquete. A las que varían con el tamaño óptico
/// les añade el de esa variante: «Adwaita Sans» es allí «Adwaita Sans Text», con el mismo dibujo.
fn family_name(names: &[String], family: &str) -> Option<String> {
    let variant = format!("{family} ");
    let find = |wanted: &str| names.iter().find(|n| *n == wanted);
    find(family)
        .or_else(|| find(&format!("{variant}Text")))
        .or_else(|| names.iter().find(|n| n.starts_with(&variant)))
        .cloned()
}

/// Las fuentes de una carpeta, en orden.
fn font_files(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> =
        entries.map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ttf"))).collect();
    files.sort();
    files
}

/// Carga las fuentes del paquete y las usa en toda la interfaz. Sin ellas (al ejecutar desde
/// `target/`, por ejemplo) se queda la del sistema. Se llama con GTK ya iniciado.
pub fn use_bundled() {
    let Some(dir) = share_dir().map(|share| share.join("fonts").join("adwaita")) else { return };
    let Some(map) = gtk::Label::new(None).pango_context().font_map() else { return };
    let mut loaded = false;
    for file in font_files(&dir) {
        match map.add_font_file(&file) {
            Ok(()) => loaded = true,
            Err(e) => tracing::warn!("could not load the font {}: {e}", file.display()),
        }
    }
    if !loaded {
        return;
    }
    let names: Vec<String> = map.list_families().iter().map(|f| f.name().to_string()).collect();
    let Some(interface) = family_name(&names, INTERFACE) else {
        tracing::warn!("the bundled interface font is not available after loading it");
        return;
    };
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_font_name(Some(&format!("{interface} {INTERFACE_SIZE}")));
    }
    // Las de los textos largos y de ancho fijo las eligen las hojas de estilo de libadwaita con
    // estas variables
    if let Some(display) = gdk::Display::default() {
        let css = gtk::CssProvider::new();
        css.load_from_string(&format!(
            ":root {{ --document-font-family: \"{interface}\"; --monospace-font-family: \"{MONOSPACE}\"; }}"
        ));
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_name_windows_gives_to_a_font() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let find = |list: &[&str]| family_name(&names(list), INTERFACE);
        assert_eq!(find(&["Arial", "Adwaita Sans Display", "Adwaita Sans Text"]).as_deref(), Some("Adwaita Sans Text"));
        assert_eq!(find(&["Adwaita Sans Text", "Adwaita Sans"]).as_deref(), Some("Adwaita Sans"));
        assert_eq!(find(&["Adwaita Sans Display"]).as_deref(), Some("Adwaita Sans Display"));
        assert_eq!(find(&["Arial", "Adwaita Mono", "Adwaita Sansa"]), None);
    }
}
