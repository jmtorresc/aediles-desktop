//! «Licencias de terceros»: las bibliotecas de software libre que van con la aplicación, agrupadas
//! por licencia y con buscador; al elegir una, el texto de su licencia y sus avisos de copyright.
//! Sale del inventario que genera `build-aux/third-party-licenses.py`, incluido en el GResource.

use std::rc::Rc;

use adw::prelude::*;
use aediles_core::licenses::{Inventory, Library, PLATFORM, SystemLibrary, matches};
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};

use crate::i18n::fill;

const INVENTORY_RESOURCE: &str = "/com/jamonete/Aediles/third-party-licenses.json";

/// Enlace interno del diálogo «Acerca de» que abre esta pantalla.
pub const LINK: &str = "aediles:third-party-licenses";

fn inventory() -> Option<Inventory> {
    let bytes = gio::resources_lookup_data(INVENTORY_RESOURCE, gio::ResourceLookupFlags::NONE)
        .map_err(|e| tracing::warn!("could not read the third-party licenses: {e}"))
        .ok()?;
    let json = std::str::from_utf8(&bytes).ok()?;
    Inventory::parse(json).map_err(|e| tracing::warn!("could not read the third-party licenses: {e}")).ok()
}

/// Nombre de una licencia para mostrarlo (la de SQLite no es una licencia: es dominio público).
fn license_name(license: &str) -> String {
    if license == "blessing" { gettext("Public domain") } else { license.to_owned() }
}

fn open_uri(widget: &impl IsA<gtk::Widget>, uri: &str) {
    let window = widget.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(uri).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
}

/// Qué son las bibliotecas que no van dentro del ejecutable y dónde están sus licencias.
pub fn shared_libraries_note() -> String {
    if cfg!(windows) {
        gettext(
            "Aediles is installed with these libraries as separate .dll files, which you can replace with your own builds. Their licenses are in the share\\licenses folder of the installation, and their source code is at each link.",
        )
    } else {
        gettext(
            "Aediles uses these libraries without including them: they come with the GNOME runtime or with the system, which also has their licenses. Their source code is at each link.",
        )
    }
}

/// Las bibliotecas aparte (GTK, libadwaita…) como marcado para una sección legal de «Acerca de»:
/// cada una con su licencia y el enlace a su código fuente.
pub fn shared_libraries_markup() -> String {
    let Some(inventory) = inventory() else { return String::new() };
    let lines: Vec<String> = inventory
        .shared(PLATFORM)
        .iter()
        .map(|library| {
            format!(
                "<a href=\"{}\">{}</a> · {}",
                glib::markup_escape_text(&library.source),
                glib::markup_escape_text(&library.name),
                glib::markup_escape_text(&license_name(&library.license))
            )
        })
        .collect();
    format!("{}\n\n{}", glib::markup_escape_text(&shared_libraries_note()), lines.join("\n"))
}

/// Fila que abre en el navegador el código fuente de una biblioteca.
fn source_row(title: &str, subtitle: &str, uri: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(glib::markup_escape_text(subtitle))
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
    let uri = uri.to_owned();
    row.connect_activated(move |row| open_uri(row, &uri));
    row
}

fn property_row(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(glib::markup_escape_text(value))
        .subtitle_selectable(true)
        .build();
    row.add_css_class("property");
    row
}

/// Página con el contenido bajo una barra de cabecera, desplazable y de ancho contenido.
fn page(title: &str, content: &impl IsA<gtk::Widget>, top: Option<&gtk::Widget>) -> adw::NavigationPage {
    let clamp = adw::Clamp::builder()
        .maximum_size(600)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .child(content)
        .build();
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    if let Some(top) = top {
        toolbar.add_top_bar(top);
    }
    toolbar.set_content(Some(&scroller));
    adw::NavigationPage::builder().title(title).child(&toolbar).build()
}

/// Detalle de una biblioteca: versión, licencia, código fuente y sus textos de licencia.
fn library_page(inventory: &Inventory, library: &Library) -> adw::NavigationPage {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 24);
    let details = adw::PreferencesGroup::new();
    details.add(&property_row(&gettext("Version"), &library.version));
    details.add(&property_row(&gettext("License"), &license_name(&library.license)));
    details.add(&source_row(&gettext("Source Code"), &library.source, &library.source));
    content.append(&details);
    for (file, text) in inventory.texts_of(library) {
        let group = adw::PreferencesGroup::builder().title(glib::markup_escape_text(file)).build();
        let label = gtk::Label::builder()
            .label(text.trim_end())
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(0.0)
            .css_classes(["license-text"])
            .build();
        let card = adw::Bin::builder().child(&label).css_classes(["card"]).build();
        group.add(&card);
        content.append(&group);
    }
    page(&library.name, &content, None)
}

/// Lo compilado dentro que no es un crate (SQLite, la biblioteca estándar de Rust).
fn bundled_page(library: &SystemLibrary) -> adw::NavigationPage {
    let details = adw::PreferencesGroup::new();
    details.add(&property_row(&gettext("License"), &license_name(&library.license)));
    details.add(&source_row(&gettext("Source Code"), &library.source, &library.source));
    page(&library.name, &details, None)
}

/// Una fila de la lista con lo que hace falta para filtrarla.
struct Entry {
    row: adw::ActionRow,
    name: String,
    license: String,
}

struct Section {
    group: adw::PreferencesGroup,
    entries: Vec<Entry>,
}

fn library_row(name: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(name))
        .subtitle(glib::markup_escape_text(subtitle))
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

pub fn present(parent: &impl IsA<gtk::Widget>) {
    let Some(inventory) = inventory().map(Rc::new) else { return };
    let navigation = adw::NavigationView::new();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 24);
    content.append(
        &gtk::Label::builder()
            .label(gettext("Aediles uses these free software libraries. Thanks to the people who make them."))
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build(),
    );
    let mut sections = Vec::new();

    // Las bibliotecas aparte: GTK, libadwaita y compañía
    let shared = adw::PreferencesGroup::builder()
        .title(gettext("System Libraries"))
        .description(glib::markup_escape_text(&shared_libraries_note()))
        .build();
    let mut entries = Vec::new();
    for library in inventory.shared(PLATFORM) {
        let license = license_name(&library.license);
        let row = source_row(&library.name, &license, &library.source);
        shared.add(&row);
        entries.push(Entry { row, name: library.name.clone(), license });
    }
    content.append(&shared);
    sections.push(Section { group: shared, entries });

    // Lo compilado dentro que no es de Rust
    let bundled = adw::PreferencesGroup::builder().title(gettext("Built Into Aediles")).build();
    let mut entries = Vec::new();
    for library in inventory.bundled(PLATFORM) {
        let license = license_name(&library.license);
        let row = library_row(&library.name, &license);
        let (weak, name, library) = (navigation.downgrade(), library.name.clone(), library.clone());
        row.connect_activated(move |_| {
            if let Some(navigation) = weak.upgrade() {
                navigation.push(&bundled_page(&library));
            }
        });
        bundled.add(&row);
        entries.push(Entry { row, name, license });
    }
    content.append(&bundled);
    sections.push(Section { group: bundled, entries });

    // Las de Rust, por licencia
    for group in inventory.groups(PLATFORM) {
        let count = u32::try_from(group.libraries.len()).unwrap_or(u32::MAX);
        let widget = adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(group.license))
            .description(fill(
                &ngettext("{n} library", "{n} libraries", count),
                &[("n", &group.libraries.len().to_string())],
            ))
            .build();
        let mut entries = Vec::new();
        for library in group.libraries {
            let row = library_row(&library.name, &library.version);
            let (weak, inventory, library) = (navigation.downgrade(), inventory.clone(), library.clone());
            let (name, license) = (library.name.clone(), library.license.clone());
            row.connect_activated(move |_| {
                if let Some(navigation) = weak.upgrade() {
                    navigation.push(&library_page(&inventory, &library));
                }
            });
            widget.add(&row);
            entries.push(Entry { row, name, license });
        }
        content.append(&widget);
        sections.push(Section { group: widget, entries });
    }
    let empty = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title(gettext("No Libraries Found"))
        .description(gettext("Try a different search"))
        .visible(false)
        .build();
    content.append(&empty);

    let search =
        gtk::SearchEntry::builder().placeholder_text(gettext("Search by name or license")).hexpand(true).build();
    search.update_property(&[gtk::accessible::Property::Label(&gettext("Search libraries"))]);
    search.connect_search_changed(move |entry| {
        let query = entry.text();
        let mut any = false;
        for section in &sections {
            let mut visible = false;
            for item in &section.entries {
                let shown = matches(&query, &item.name, &item.license);
                item.row.set_visible(shown);
                visible |= shown;
            }
            section.group.set_visible(visible);
            any |= visible;
        }
        empty.set_visible(!any);
    });
    let search_bar = adw::Clamp::builder()
        .maximum_size(600)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .child(&search)
        .build();
    let title = gettext("Third-Party Licenses");
    navigation.add(&page(&title, &content, Some(search_bar.upcast_ref())));
    let dialog = adw::Dialog::builder().title(title).content_width(640).content_height(720).child(&navigation).build();
    dialog.present(Some(parent));
}
