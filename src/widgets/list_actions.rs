//! Acciones del menú de cada lista (docs/personalizacion.md#acciones-de-lista): ordenar sus
//! tarjetas, moverlas o archivarlas todas, copiar la lista y su límite de tarjetas. Son las
//! operaciones de siempre aplicadas en bloque (la cola las manda por lotes), así que funcionan
//! también sin conexión; donde tiene sentido, con «Deshacer».

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::fractional::position_between;
use aediles_core::lists::{SortBy, sort_list};
use aediles_core::model::{Board, BoardList, Card, Id};
use aediles_core::replica::{CopyKeep, Place};
use gettextrs::{gettext, ngettext};
use gtk::glib;

use crate::i18n::fill;
use crate::session::Session;
use crate::widgets::dialogs::{confirm, form_dialog};
use crate::window::{toast, toast_with_undo};

fn plural(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn counted(n: usize, pattern: &str) -> String {
    fill(pattern, &[("n", &n.to_string())])
}

/// Dónde estaba cada tarjeta, para deshacer: id, lista y posición.
type Before = Vec<(Id, Option<Id>, String)>;

fn undo_moves(session: &Session, text: &str, before: Before) {
    let weak = session.downgrade();
    toast_with_undo(text, move || {
        let Some(session) = weak.upgrade() else { return };
        session.apply(|r| {
            for (id, list, position) in &before {
                if let Some(list) = list
                    && r.lists.contains_key(list)
                    && r.cards.contains_key(id)
                {
                    r.move_card(id, &Place::List(list.clone()), position);
                }
            }
        });
    });
}

fn before_of(cards: &[Card]) -> Before {
    cards.iter().map(|c| (c.id.clone(), c.list_id.clone(), c.position.clone())).collect()
}

/// Ordena las tarjetas sin archivar de la lista, moviendo solo las que hace falta.
pub fn sort(session: &Session, list_id: &str, by: SortBy) {
    let cards = session.replica().cards_of_list(list_id);
    let moves = sort_list(&cards, by);
    if moves.is_empty() {
        toast(&gettext("The list is already in that order"));
        return;
    }
    let moved: Vec<&Id> = moves.iter().map(|(id, _)| id).collect();
    let before = before_of(&cards.iter().filter(|c| moved.contains(&&c.id)).cloned().collect::<Vec<_>>());
    let place = Place::List(list_id.to_owned());
    session.apply(|r| {
        for (id, position) in &moves {
            r.move_card(id, &place, position);
        }
    });
    undo_moves(session, &gettext("List sorted"), before);
}

/// Lista de destino para «Mover todas»: tablero y lista, como al mover tarjetas de la tabla.
fn choose_list(
    session: &Session,
    title: &str,
    exclude: &str,
    parent: &impl IsA<gtk::Widget>,
    done: impl Fn(Id) + 'static,
) {
    let current_board = session.replica().lists.get(exclude).map(|l| l.board_id.clone());
    let boards: Vec<Board> = {
        let r = session.replica();
        let mut boards: Vec<Board> =
            r.boards.values().filter(|b| b.closed_at.is_none() && b.can_edit()).cloned().collect();
        boards.sort_by_key(|b| b.name.to_lowercase());
        boards
    };
    let names: Vec<&str> = boards.iter().map(|b| b.name.as_str()).collect();
    let board_row = adw::ComboRow::builder().title(gettext("Board")).model(&gtk::StringList::new(&names)).build();
    let list_row = adw::ComboRow::builder().title(gettext("List")).build();
    let group = adw::PreferencesGroup::builder()
        .description(gettext("Cards moved to another board lose their labels and custom field values."))
        .build();
    group.add(&board_row);
    group.add(&list_row);
    let (dialog, ok) = form_dialog(title, &gettext("Move"), &group);

    let lists: Rc<RefCell<Vec<BoardList>>> = Rc::default();
    let boards = Rc::new(boards);
    let update = {
        let (s, lists, list_row, boards, ok, exclude) =
            (session.clone(), lists.clone(), list_row.clone(), boards.clone(), ok.clone(), exclude.to_owned());
        move |index: u32| {
            let items: Vec<BoardList> = boards
                .get(index as usize)
                .map(|b| s.replica().lists_of(&b.id))
                .unwrap_or_default()
                .into_iter()
                .filter(|l| l.id != exclude)
                .collect();
            let names: Vec<&str> = items.iter().map(|l| l.name.as_str()).collect();
            list_row.set_model(Some(&gtk::StringList::new(&names)));
            list_row.set_sensitive(!items.is_empty());
            ok.set_sensitive(!items.is_empty());
            *lists.borrow_mut() = items;
        }
    };
    let initial =
        boards.iter().position(|b| Some(&b.id) == current_board.as_ref()).map_or(0, |i| u32::try_from(i).unwrap_or(0));
    board_row.set_selected(initial);
    update(initial);
    board_row.connect_selected_notify(move |row| update(row.selected()));

    let dialog_weak = dialog.downgrade();
    ok.connect_clicked(move |_| {
        let Some(list) = lists.borrow().get(list_row.selected() as usize).map(|l| l.id.clone()) else { return };
        done(list);
        if let Some(d) = dialog_weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
}

/// «Mover todas las tarjetas…»: al final de otra lista (también de otro tablero), en su orden.
pub fn move_all(session: &Session, list_id: &str, parent: &impl IsA<gtk::Widget>) {
    let cards = session.replica().cards_of_list(list_id);
    if cards.is_empty() {
        return;
    }
    let title = counted(cards.len(), &ngettext("Move {n} Card", "Move {n} Cards", plural(cards.len())));
    let s = session.clone();
    let source = list_id.to_owned();
    choose_list(session, &title, list_id, parent, move |target| {
        // Las que haya en ese momento (pueden haber cambiado con el diálogo abierto)
        let cards = s.replica().cards_of_list(&source);
        let before = before_of(&cards);
        s.apply(|r| {
            let mut last = r.cards_of_list(&target).last().map(|c| c.position.clone());
            for card in &cards {
                let position = position_between(last.as_deref(), None);
                r.move_card(&card.id, &Place::List(target.clone()), &position);
                last = Some(position);
            }
        });
        let text = counted(cards.len(), &ngettext("{n} card moved", "{n} cards moved", plural(cards.len())));
        // A otro tablero pierden sus etiquetas y sus campos: devolverlas no los recupera, así
        // que solo se ofrece deshacer dentro del mismo tablero (como en la web)
        let same_board = {
            let r = s.replica();
            let board_of = |list: &str| r.lists.get(list).map(|l| l.board_id.clone());
            board_of(&source).is_some() && board_of(&source) == board_of(&target)
        };
        if same_board {
            undo_moves(&s, &text, before);
        } else {
            toast(&text);
        }
    });
}

/// «Archivar todas las tarjetas…», con confirmación y «Deshacer».
pub fn archive_all(session: &Session, list_id: &str, parent: &impl IsA<gtk::Widget>) {
    let (name, count) = {
        let r = session.replica();
        (r.lists.get(list_id).map(|l| l.name.clone()).unwrap_or_default(), r.cards_of_list(list_id).len())
    };
    if count == 0 {
        return;
    }
    let (s, list) = (session.clone(), list_id.to_owned());
    confirm(
        parent,
        &gettext("Archive All Cards?"),
        &fill(
            &ngettext(
                "The {n} card in “{list}” will be archived. Archived cards can be restored from Archived Items.",
                "The {n} cards in “{list}” will be archived. Archived cards can be restored from Archived Items.",
                plural(count),
            ),
            &[("n", &count.to_string()), ("list", &name)],
        ),
        &gettext("Archive All"),
        move || {
            let ids: Vec<Id> = s.replica().cards_of_list(&list).into_iter().map(|c| c.id).collect();
            s.apply(|r| ids.iter().for_each(|id| r.archive_card(id, true)));
            let text = counted(ids.len(), &ngettext("{n} card archived", "{n} cards archived", plural(ids.len())));
            let weak = s.downgrade();
            toast_with_undo(&text, move || {
                if let Some(session) = weak.upgrade() {
                    session.apply(|r| ids.iter().for_each(|id| r.archive_card(id, false)));
                }
            });
        },
    );
}

/// «Copiar la lista…»: una lista nueva justo detrás, con su límite y copia de sus tarjetas
/// (checklists, etiquetas, miembros y campos); las espejo se copian como espejo.
pub fn copy(session: &Session, list_id: &str, parent: &impl IsA<gtk::Widget>) {
    let Some(list) = session.replica().lists.get(list_id).cloned() else { return };
    let suggested = fill(&gettext("{list} (copy)"), &[("list", &list.name)]);
    let s = session.clone();
    crate::widgets::dialogs::ask_text(parent, &gettext("Copy List"), &gettext("Copy"), &suggested, move |name| {
        let name: String = name.chars().take(120).collect();
        s.apply(|r| {
            let lists = r.lists_of(&list.board_id);
            let next =
                lists.iter().position(|l| l.id == list.id).and_then(|i| lists.get(i + 1)).map(|l| l.position.clone());
            let position = position_between(Some(&list.position), next.as_deref());
            let copy = r.create_list_at(&list.board_id, &name, Some(position), list.card_limit);
            let place = Place::List(copy.clone());
            for card in r.cards_of_list(&list.id) {
                if card.mirror_of_id.is_some() {
                    r.mirror_card(&card.id, &copy, None);
                } else {
                    r.copy_card(&card.id, &place, &card.title, CopyKeep::default(), None);
                }
            }
        });
        toast(&gettext("List copied"));
    });
}

/// Límite de tarjetas de la lista (WIP): solo es un aviso en su cabecera.
pub fn set_limit(session: &Session, list_id: &str, parent: &impl IsA<gtk::Widget>) {
    let Some(list) = session.replica().lists.get(list_id).cloned() else { return };
    let count = session.replica().cards_of_list(list_id).len();
    let current = list.card_limit.unwrap_or_else(|| i64::try_from(count.max(1)).unwrap_or(5));
    #[allow(clippy::cast_precision_loss)]
    let spin = adw::SpinRow::builder()
        .title(gettext("Maximum Cards"))
        .adjustment(&gtk::Adjustment::new(current as f64, 1.0, 999.0, 1.0, 10.0, 0.0))
        .numeric(true)
        .build();
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&list.name))
        .description(gettext(
            "The list header warns when the list has more cards than this. Cards can still be added and moved.",
        ))
        .build();
    group.add(&spin);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&group);
    let remove = gtk::Button::builder()
        .label(gettext("_Remove Limit"))
        .use_underline(true)
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .visible(list.card_limit.is_some())
        .build();
    content.append(&remove);
    let (dialog, ok) = form_dialog(&gettext("Card Limit"), &gettext("Set"), &content);
    let (s, id, weak) = (session.clone(), list_id.to_owned(), dialog.downgrade());
    ok.connect_clicked(move |_| {
        #[allow(clippy::cast_possible_truncation)]
        let limit = (spin.value().round() as i64).clamp(1, 999);
        s.apply(|r| r.set_list_limit(&id, Some(limit)));
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    let (s, id, weak) = (session.clone(), list_id.to_owned(), dialog.downgrade());
    remove.connect_clicked(move |_| {
        s.apply(|r| r.set_list_limit(&id, None));
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
}
