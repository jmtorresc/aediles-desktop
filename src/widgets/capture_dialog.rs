//! Captura rápida: «Añadir a la bandeja» con título y descripción opcional, desde la acción del
//! lanzador («Nueva tarjeta en la bandeja»), `aediles --capture` o el atajo global. Con la
//! ventana cerrada aparece sola, como ventana pequeña. Funciona sin conexión: la tarjeta entra
//! en la réplica y en la cola, y se envía al volver la red.

use std::cell::RefCell;

use adw::prelude::*;
use aediles_core::replica::{CardPatch, Place};
use gettextrs::gettext;
use gtk::glib;

use crate::session::{Connection, Event, Session};
use crate::widgets::markdown_editor::{MarkdownEditor, Toolbar};

thread_local! {
    static OPEN: RefCell<glib::WeakRef<adw::Dialog>> = RefCell::new(glib::WeakRef::new());
}

/// Si el diálogo está abierto.
pub fn is_open() -> bool {
    OPEN.with(|o| o.borrow().upgrade().is_some())
}

/// Lo que se añade: el título sin espacios a los lados y la descripción solo si tiene texto.
pub fn fields(title: &str, description: &str) -> Option<(String, Option<String>)> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let description = description.trim();
    Some((title.to_owned(), (!description.is_empty()).then(|| description.to_owned())))
}

/// Muestra el diálogo sobre `parent` o, sin él, como ventana aparte. `on_closed` se llama al
/// cerrarlo (se haya añadido o no).
pub fn present(session: &Session, parent: Option<&gtk::Widget>, on_closed: impl Fn() + 'static) {
    // Uno solo a la vez: si ya está abierto, se trae al frente
    if let Some(dialog) = OPEN.with(|o| o.borrow().upgrade()) {
        match dialog.root().and_downcast::<gtk::Window>() {
            Some(window) => window.present(),
            None => dialog.present(parent),
        }
        return;
    }

    let title = adw::EntryRow::builder().title(gettext("Title")).activates_default(false).build();
    let titles = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    titles.append(&title);

    let description = MarkdownEditor::new(&gettext("Description"), None, (96, 240), Toolbar::WhileWriting);
    let description_group =
        adw::PreferencesGroup::builder().title(gettext("Description")).description(gettext("Optional")).build();
    description_group.add(&description.widget);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&titles);
    content.append(&description_group);
    // Sin conexión lo dice (y se actualiza si cambia mientras se escribe)
    let offline = gtk::Label::builder()
        .label(gettext("Without a connection: it will be sent when the connection is back"))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dimmed", "caption"])
        .visible(session.connection() == Connection::Offline)
        .build();
    content.append(&offline);
    let label = offline.downgrade();
    let listener = session.connect(move |session, event| {
        if let (Event::Status, Some(label)) = (event, label.upgrade()) {
            label.set_visible(session.connection() == Connection::Offline);
        }
    });

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let add = gtk::Button::builder()
        .label(gettext("_Add"))
        .use_underline(true)
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&add);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&content));

    let dialog = adw::Dialog::builder()
        .title(gettext("Add to Inbox"))
        .content_width(420)
        .child(&toolbar)
        .default_widget(&add)
        .focus_widget(&title)
        .build();
    OPEN.with(|o| o.borrow().set(Some(&dialog)));

    let button = add.clone();
    title.connect_changed(move |row| button.set_sensitive(!row.text().trim().is_empty()));
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });

    let submit = {
        // Los campos, débiles: `submit` se conecta a ellos mismos y, con referencias fuertes, no se
        // liberarían al cerrar (ni el editor soltaría lo que escucha del tema)
        let (session, title, dialog) = (session.clone(), title.downgrade(), dialog.downgrade());
        let (editor, view) = (description.widget.downgrade(), description.view.downgrade());
        move || {
            let (Some(title), Some(widget), Some(view)) = (title.upgrade(), editor.upgrade(), view.upgrade()) else {
                return;
            };
            let description = MarkdownEditor { widget, view };
            let Some((title, description)) = fields(&title.text(), &description.text()) else { return };
            let id = session.apply(|r| r.create_card(&Place::Inbox, &title, None));
            if let Some(description) = description {
                session.apply(|r| {
                    r.update_card(&id, CardPatch { description: Some(Some(description)), ..CardPatch::default() });
                });
            }
            if let Some(dialog) = dialog.upgrade() {
                let in_window = dialog
                    .root()
                    .is_some_and(|root| root.downcast_ref::<adw::ApplicationWindow>().is_some_and(|w| w.is_visible()));
                dialog.close();
                if in_window {
                    crate::window::toast(&gettext("Added to the inbox"));
                }
            }
        }
    };
    let submit = std::rc::Rc::new(submit);
    let s = submit.clone();
    add.connect_clicked(move |_| s());
    let s = submit.clone();
    title.connect_entry_activated(move |_| s());
    // Ctrl+Intro en la descripción también añade (Intro hace un salto de línea)
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, state| {
        if matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter)
            && state.contains(gtk::gdk::ModifierType::CONTROL_MASK)
        {
            submit();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    description.view.add_controller(keys);

    let s = session.clone();
    dialog.connect_closed(move |_| {
        s.disconnect(listener);
        on_closed();
    });
    dialog.present(parent);
}

#[cfg(test)]
mod tests {
    use super::fields;

    #[test]
    fn needs_a_title_and_trims() {
        assert_eq!(fields("  ", "algo"), None);
        assert_eq!(fields(" Llamar a Ana ", "  "), Some(("Llamar a Ana".into(), None)));
        assert_eq!(fields("Comprar", " pan\n"), Some(("Comprar".into(), Some("pan".into()))));
    }
}
