//! Búsqueda de tableros y tarjetas en la réplica local, también sin conexión, con los filtros de
//! docs/busqueda.md (`etiqueta:`, `miembro:yo`, `vence:semana`, `#42`…), y las búsquedas
//! guardadas de la cuenta.

use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::SavedSearch;
use aediles_core::search::search;
use gettextrs::gettext;
use gtk::glib;

use crate::backgrounds::swatch_class;
use crate::session::{Connection, Session};
use crate::widgets::dialogs;
use crate::window::{open_board, open_card, toast};

/// Cómo se usan los filtros (en el idioma de la interfaz: valen en los dos).
fn filters_help() -> String {
    gettext(
        "Find boards and cards by their title or description, and filter them with label:, member:me, list:, board:, due:today, due:week, due:overdue, is:completed, is:archived or #42.",
    )
}

enum Hit {
    Board(String),
    Card(String),
}

pub fn present(session: &Session, parent: &impl IsA<gtk::Widget>) {
    present_query(session, parent, None);
}

/// Abre la búsqueda, con una consulta ya escrita (al lanzar una búsqueda guardada).
pub fn present_query(session: &Session, parent: &impl IsA<gtk::Widget>, query: Option<&str>) {
    let entry = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search boards and cards"))
        .tooltip_text(filters_help())
        .hexpand(true)
        .build();
    crate::widgets::common::label_editable(&entry, &gettext("Search boards and cards"));
    let header = adw::HeaderBar::builder().title_widget(&entry).build();
    let save = gtk::Button::builder()
        .icon_name("bookmark-new-symbolic")
        .tooltip_text(gettext("Save This Search"))
        .sensitive(false)
        .build();
    header.pack_end(&save);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Browse).build();
    list.add_css_class("navigation-sidebar");
    let empty = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title(gettext("Search"))
        .description(filters_help())
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(
        &gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).build(),
        Some("results"),
    );
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    let dialog =
        adw::Dialog::builder().title(gettext("Search")).content_width(560).content_height(560).child(&toolbar).build();
    entry.set_key_capture_widget(Some(&dialog));
    // Escape en el campo cierra la búsqueda (el campo se lo quedaría para vaciarse)
    let weak = dialog.downgrade();
    entry.connect_stop_search(move |_| {
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });

    let hits: Rc<std::cell::RefCell<Vec<Hit>>> = Rc::default();
    let (s, l, st, h, e, sv) =
        (session.clone(), list.clone(), stack.clone(), hits.clone(), empty.clone(), save.clone());
    entry.connect_search_changed(move |entry| {
        l.remove_all();
        h.borrow_mut().clear();
        let query = entry.text().trim().to_owned();
        sv.set_sensitive(!query.is_empty());
        if query.is_empty() {
            e.set_title(&gettext("Search"));
            e.set_description(Some(&filters_help()));
            st.set_visible_child_name("empty");
            return;
        }
        let found = search(&s.replica(), &query, &aediles_core::search::now());
        let r = s.replica();
        for board in &found.boards {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&board.name))
                .subtitle(if board.is_template { gettext("Board Template") } else { gettext("Board") })
                .activatable(true)
                .build();
            let dot = gtk::Box::builder().width_request(16).height_request(16).valign(gtk::Align::Center).build();
            dot.add_css_class(&swatch_class(&board.background));
            dot.add_css_class("sidebar-swatch");
            row.add_prefix(&dot);
            l.append(&row);
            h.borrow_mut().push(Hit::Board(board.id.clone()));
        }
        for card in &found.cards {
            let location = if card.inbox {
                gettext("Inbox")
            } else {
                let list =
                    card.list_id.as_ref().and_then(|l| r.lists.get(l)).map(|l| l.name.clone()).unwrap_or_default();
                let board =
                    card.board_id.as_ref().and_then(|b| r.boards.get(b)).map(|b| b.name.clone()).unwrap_or_default();
                match card.number {
                    Some(number) => format!("{board} › {list} · #{number}"),
                    None => format!("{board} › {list}"),
                }
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&card.title))
                .subtitle(glib::markup_escape_text(&location))
                .activatable(true)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(if card.is_completed() {
                "object-select-symbolic"
            } else {
                "description-symbolic"
            }));
            l.append(&row);
            h.borrow_mut().push(Hit::Card(card.id.clone()));
        }
        if h.borrow().is_empty() {
            e.set_title(&gettext("No Results Found"));
            e.set_description(Some(&gettext("Try a different search")));
            st.set_visible_child_name("empty");
        } else {
            st.set_visible_child_name("results");
            if let Some(first) = l.row_at_index(0) {
                l.select_row(Some(&first));
            }
        }
    });
    let (weak, h) = (dialog.downgrade(), hits.clone());
    let activate = Rc::new(move |index: i32| {
        let hit = match h.borrow().get(usize::try_from(index).unwrap_or(usize::MAX)) {
            Some(Hit::Board(id)) => Some((true, id.clone())),
            Some(Hit::Card(id)) => Some((false, id.clone())),
            None => None,
        };
        if let Some(d) = weak.upgrade() {
            d.close();
        }
        match hit {
            Some((true, id)) => open_board(&id),
            Some((false, id)) => open_card(&id),
            None => {}
        }
    });
    let a = activate.clone();
    list.connect_row_activated(move |_, row| a(row.index()));
    let l = list.clone();
    entry.connect_activate(move |_| {
        if let Some(row) = l.selected_row() {
            activate(row.index());
        }
    });
    let l = list.clone();
    entry.connect_next_match(move |_| move_selection(&l, 1));
    let l = list.clone();
    entry.connect_previous_match(move |_| move_selection(&l, -1));
    let keys = gtk::EventControllerKey::new();
    let l = list.clone();
    keys.connect_key_pressed(move |_, key, _, _| match key {
        gtk::gdk::Key::Down => {
            move_selection(&l, 1);
            glib::Propagation::Stop
        }
        gtk::gdk::Key::Up => {
            move_selection(&l, -1);
            glib::Propagation::Stop
        }
        _ => glib::Propagation::Proceed,
    });
    entry.add_controller(keys);
    // El campo, débil: él ya guarda este botón, y con los dos fuertes no se liberaría ninguno
    let (s, e, weak) = (session.clone(), entry.downgrade(), dialog.downgrade());
    save.connect_clicked(move |_| {
        let (Some(e), Some(dialog)) = (e.upgrade(), weak.upgrade()) else { return };
        let query = e.text().trim().to_owned();
        if query.is_empty() {
            return;
        }
        if s.connection() != Connection::Online {
            toast(&gettext("Saving searches needs a connection"));
            return;
        }
        let (s, current) = (s.clone(), query.clone());
        dialogs::ask_text(&dialog, &gettext("Save Search"), &gettext("Save"), &current, move |name| {
            let mut searches = s.me().map(|m| m.saved_searches).unwrap_or_default();
            if searches.len() >= 20 {
                toast(&gettext("There can be up to 20 saved searches"));
                return;
            }
            searches.push(SavedSearch {
                id: aediles_core::new_id(),
                name: name.chars().take(60).collect(),
                query: query.chars().take(200).collect(),
            });
            save_searches(&s, searches, gettext("Search saved"));
        });
    });
    dialog.present(Some(parent));
    if let Some(query) = query {
        entry.set_text(query);
        entry.set_position(-1);
    }
    entry.grab_focus();
}

/// Guarda la lista de búsquedas guardadas y avisa (necesita conexión).
pub fn save_searches(session: &Session, searches: Vec<SavedSearch>, done: String) {
    let session = session.clone();
    glib::spawn_future_local(async move {
        match session.save_searches(searches).await {
            Ok(()) => toast(&done),
            Err(e) if e.is_transient() => toast(&gettext("Saving searches needs a connection")),
            Err(e) => toast(&e.to_string()),
        }
    });
}

fn move_selection(list: &gtk::ListBox, delta: i32) {
    let index = list.selected_row().map_or(-1, |r| r.index());
    if let Some(row) = list.row_at_index((index + delta).max(0)) {
        list.select_row(Some(&row));
        row.grab_focus();
    }
}
