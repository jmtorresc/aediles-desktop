//! Dependencias de una tarjeta en su detalle (docs/personalizacion.md#dependencias): las que la
//! bloquean y las que bloquea, para abrirlas y quitarlas, y «Añadir bloqueo…» con un buscador de
//! las tarjetas de la réplica. Funciona sin conexión: es la operación `card.block` de la cola.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::{Card, Id};
use aediles_core::replica::{BlockError, MAX_BLOCKERS, Replica};
use gettextrs::{gettext, ngettext};
use gtk::glib;

use crate::i18n::fill;
use crate::session::Session;
use crate::widgets::card_dialog;
use crate::window::{toast, toast_with_undo};

/// Tarjetas que se ofrecen en el buscador como mucho.
const SHOWN: usize = 50;

pub struct Dependencies {
    pub group: adw::PreferencesGroup,
    add: gtk::Button,
    rows: RefCell<Vec<gtk::Widget>>,
    signature: RefCell<String>,
    session: Session,
    card_id: Id,
}

/// Fila de otra tarjeta: su título si se ve, o que no se tiene acceso.
struct Other {
    id: Id,
    /// Título, número, tablero y si se puede editar su tablero; nada si no está en la réplica.
    card: Option<(String, Option<i64>, String, bool)>,
    done: bool,
}

impl Dependencies {
    pub fn new(session: &Session, card_id: &str) -> Rc<Dependencies> {
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Add Blocker"))
            .css_classes(["flat"])
            .build();
        let group = adw::PreferencesGroup::builder().title(gettext("Dependencies")).build();
        group.set_header_suffix(Some(&add));
        let deps = Rc::new(Dependencies {
            group,
            add,
            rows: RefCell::new(Vec::new()),
            signature: RefCell::new(String::new()),
            session: session.clone(),
            card_id: card_id.to_owned(),
        });
        let weak = Rc::downgrade(&deps);
        deps.add.connect_clicked(move |_| {
            if let Some(deps) = weak.upgrade() {
                deps.pick();
            }
        });
        deps
    }

    pub fn refresh(self: &Rc<Self>, editable: bool) {
        let (card, blockers, dependents, blocked) = {
            let r = self.session.replica();
            let Some(card) = r.cards.get(&self.card_id).cloned() else { return };
            let other = |id: &Id, server_done: bool| Other {
                id: id.clone(),
                card: r.cards.get(id).map(|c| (c.title.clone(), c.number, board_name(&r, c), board_editable(&r, c))),
                done: match r.cards.get(id) {
                    Some(c) => c.completed_at.is_some() || c.archived_at.is_some(),
                    None => server_done,
                },
            };
            let blockers: Vec<Other> = card.blocked_by.iter().map(|b| other(&b.id, b.done)).collect();
            let dependents: Vec<Other> = card.blocks.iter().map(|id| other(id, false)).collect();
            let blocked = r.is_blocked(&card);
            (card, blockers, dependents, blocked)
        };
        // Solo las tarjetas de un tablero tienen dependencias
        let applies = card.board_id.is_some() && card.mirror_of_id.is_none();
        self.group.set_visible(applies && (editable || !blockers.is_empty() || !dependents.is_empty()));
        self.add.set_visible(editable && card.blocked_by.len() < MAX_BLOCKERS);
        let pending = blockers.iter().filter(|b| !b.done).count();
        self.group.set_description(
            blocked
                .then(|| {
                    let n = u32::try_from(pending).unwrap_or(u32::MAX);
                    fill(
                        &ngettext("Blocked: waiting for {n} card", "Blocked: waiting for {n} cards", n),
                        &[("n", &pending.to_string())],
                    )
                })
                .as_deref(),
        );

        let signature = format!(
            "{editable}|{}|{}",
            blockers.iter().map(|b| format!("{}:{}:{:?}", b.id, b.done, b.card)).collect::<Vec<_>>().join(","),
            dependents.iter().map(|b| format!("{}:{}:{:?}", b.id, b.done, b.card)).collect::<Vec<_>>().join(","),
        );
        if *self.signature.borrow() == signature {
            return;
        }
        self.signature.replace(signature);
        for row in self.rows.borrow_mut().drain(..) {
            self.group.remove(&row);
        }
        if blockers.is_empty() && dependents.is_empty() {
            let row = adw::ActionRow::builder()
                .title(gettext("Not blocked by other cards"))
                .subtitle(gettext("Add the cards this one has to wait for"))
                .build();
            row.add_css_class("dimmed");
            self.group.add(&row);
            self.rows.borrow_mut().push(row.upcast());
            return;
        }
        for blocker in &blockers {
            let row = self.row(blocker, true, editable);
            self.group.add(&row);
            self.rows.borrow_mut().push(row.upcast());
        }
        for dependent in &dependents {
            // Quitarla pide poder editar la bloqueada, que es la otra
            let can_remove = dependent.card.as_ref().is_some_and(|c| c.3);
            let row = self.row(dependent, false, can_remove);
            self.group.add(&row);
            self.rows.borrow_mut().push(row.upcast());
        }
    }

    /// `blocker`: la otra bloquea a esta; si no, esta bloquea a la otra.
    fn row(self: &Rc<Self>, other: &Other, blocker: bool, removable: bool) -> adw::ActionRow {
        let (title, details) = match &other.card {
            Some((title, number, board, _)) => {
                let mut details = Vec::new();
                if let Some(number) = number {
                    details.push(format!("#{number}"));
                }
                details.push(board.clone());
                (title.clone(), details.join(" · "))
            }
            None => (gettext("A card you don’t have access to"), String::new()),
        };
        let role = match (blocker, other.done) {
            (true, false) => gettext("Blocks this card"),
            (true, true) => gettext("Done: no longer blocks this card"),
            (false, _) => gettext("Waiting for this card"),
        };
        let subtitle = if details.is_empty() { role } else { format!("{role} · {details}") };
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&title))
            .subtitle(glib::markup_escape_text(&subtitle))
            .activatable(other.card.is_some())
            .build();
        let icon = match (blocker, other.done) {
            (true, false) => "changes-prevent-symbolic",
            (true, true) => "object-select-symbolic",
            (false, _) => "go-next-symbolic",
        };
        row.add_prefix(
            &gtk::Image::builder().icon_name(icon).accessible_role(gtk::AccessibleRole::Presentation).build(),
        );
        if removable {
            let remove = gtk::Button::builder()
                .icon_name("edit-delete-symbolic")
                .tooltip_text(gettext("Remove Dependency"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (weak, id) = (Rc::downgrade(self), other.id.clone());
            remove.connect_clicked(move |_| {
                if let Some(deps) = weak.upgrade() {
                    let (card, blocking) =
                        if blocker { (deps.card_id.clone(), id.clone()) } else { (id.clone(), deps.card_id.clone()) };
                    deps.set(&card, &blocking, false);
                }
            });
            row.add_suffix(&remove);
        }
        if other.card.is_some() {
            let (session, id, group) = (self.session.clone(), other.id.clone(), self.group.downgrade());
            row.connect_activated(move |_| {
                if let Some(group) = group.upgrade() {
                    card_dialog::present(&session, &id, &group);
                }
            });
        }
        row
    }

    /// Marca o quita la dependencia y, al quitarla, ofrece deshacerlo.
    fn set(&self, card_id: &str, blocker_id: &str, blocked: bool) {
        match self.session.apply(|r| r.block_card(card_id, blocker_id, blocked)) {
            Ok(()) if !blocked => {
                let (session, card, blocker) = (self.session.clone(), card_id.to_owned(), blocker_id.to_owned());
                toast_with_undo(&gettext("Dependency removed"), move || {
                    let _ = session.apply(|r| r.block_card(&card, &blocker, true));
                });
            }
            Ok(()) => {}
            Err(e) => toast(&error_text(e)),
        }
    }

    /// Buscador de tarjetas para «Añadir bloqueo…».
    fn pick(self: &Rc<Self>) {
        let search = gtk::SearchEntry::builder().placeholder_text(gettext("Search cards by title or #number")).build();
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Cards"))]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .min_content_height(320)
            .vexpand(true)
            .build();
        let hint = gtk::Label::builder()
            .label(gettext("Choose the card this one has to wait for. It can be on another board."))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dimmed"])
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        let choices = Rc::new(board_choices(&self.session.replica(), &self.card_id));
        let names: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
        let board_row = adw::ComboRow::builder()
            .title(gettext("Board"))
            .model(&gtk::StringList::new(&names))
            .enable_search(true)
            .search_match_mode(gtk::StringFilterMatchMode::Substring)
            .expression(gtk::PropertyExpression::new(
                gtk::StringObject::static_type(),
                None::<gtk::Expression>,
                "string",
            ))
            .build();
        let filter = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        filter.add_css_class("boxed-list");
        filter.append(&board_row);
        content.append(&hint);
        content.append(&filter);
        content.append(&search);
        content.append(&scroller);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .title(gettext("Add Blocker"))
            .content_width(480)
            .content_height(560)
            .child(&toolbar)
            .build();

        let fill_list = {
            let (session, card_id, list) = (self.session.clone(), self.card_id.clone(), list.clone());
            let (weak, dialog_weak) = (Rc::downgrade(self), dialog.downgrade());
            move |query: &str, board: Option<&str>| {
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                let candidates = candidates(&session.replica(), &card_id, query, board);
                if candidates.is_empty() {
                    let row = adw::ActionRow::builder().title(gettext("No cards found")).build();
                    row.add_css_class("dimmed");
                    list.append(&row);
                    return;
                }
                for (id, title, subtitle) in candidates {
                    let row = adw::ActionRow::builder()
                        .title(glib::markup_escape_text(&title))
                        .subtitle(glib::markup_escape_text(&subtitle))
                        .activatable(true)
                        .build();
                    let (weak, dialog_weak) = (weak.clone(), dialog_weak.clone());
                    row.connect_activated(move |_| {
                        if let Some(deps) = weak.upgrade() {
                            let card = deps.card_id.clone();
                            deps.set(&card, &id, true);
                        }
                        if let Some(dialog) = dialog_weak.upgrade() {
                            dialog.close();
                        }
                    });
                    list.append(&row);
                }
            }
        };
        fill_list("", None);
        let selected = move |row: &adw::ComboRow| choices.get(row.selected() as usize).and_then(|(id, _)| id.clone());
        let refill = {
            let (search, board_row, selected) = (search.downgrade(), board_row.downgrade(), selected.clone());
            Rc::new(move || {
                if let (Some(search), Some(row)) = (search.upgrade(), board_row.upgrade()) {
                    fill_list(&search.text(), selected(&row).as_deref());
                }
            })
        };
        let filler = refill.clone();
        search.connect_search_changed(move |_| filler());
        let session = self.session.clone();
        board_row.connect_selected_notify(move |row| {
            refill();
            // Un tablero que aún no se haya descargado (recién llegado): sus tarjetas, al tenerlas
            let Some(id) = selected(row).filter(|id| !session.replica().loaded_boards.contains(id)) else { return };
            let (session, refill) = (session.clone(), refill.clone());
            glib::spawn_future_local(async move {
                match session.load_board(&id).await {
                    Ok(()) => refill(),
                    Err(e) => tracing::info!("could not download board {id}: {e}"),
                }
            });
        });
        dialog.present(Some(&self.group));
        search.grab_focus();
    }
}

fn board_name(r: &Replica, card: &Card) -> String {
    card.board_id.as_ref().and_then(|b| r.boards.get(b)).map(|b| b.name.clone()).unwrap_or_default()
}

fn board_editable(r: &Replica, card: &Card) -> bool {
    card.board_id.as_ref().and_then(|b| r.boards.get(b)).is_some_and(|b| b.can_edit() && b.closed_at.is_none())
}

/// Candidatas del buscador: id, título y dónde está cada una.
fn candidates(r: &Replica, card_id: &str, query: &str, board: Option<&str>) -> Vec<(Id, String, String)> {
    r.blocker_candidates(card_id, query, board)
        .into_iter()
        .take(SHOWN)
        .map(|c| {
            let mut details = Vec::new();
            if let Some(number) = c.number {
                details.push(format!("#{number}"));
            }
            details.push(board_name(r, c));
            if let Some(list) = c.list_id.as_ref().and_then(|l| r.lists.get(l)) {
                details.push(list.name.clone());
            }
            if c.is_completed() {
                details.push(gettext("Completed"));
            }
            (c.id.clone(), c.title.clone(), details.join(" · "))
        })
        .collect()
}

/// Tableros del filtro del buscador, con su id: todos (`None`), el de la tarjeta y los demás.
/// Los que se llaman igual llevan el nombre de su espacio de trabajo.
fn board_choices(r: &Replica, card_id: &str) -> Vec<(Option<Id>, String)> {
    let current = r.cards.get(card_id).and_then(|c| c.board_id.clone());
    let boards = r.open_boards();
    let mut choices = vec![(None, gettext("All Boards"))];
    choices.extend(current.clone().map(|id| (Some(id), gettext("This Board"))));
    for board in boards.iter().filter(|b| Some(&b.id) != current.as_ref()) {
        let repeated = boards.iter().filter(|b| b.name == board.name).count() > 1;
        let name = match r.workspaces.get(&board.workspace_id).filter(|_| repeated) {
            Some(workspace) => format!("{} · {}", board.name, workspace.name),
            None => board.name.clone(),
        };
        choices.push((Some(board.id.clone()), name));
    }
    choices
}

fn error_text(error: BlockError) -> String {
    match error {
        BlockError::Cycle => gettext("That card already depends on this one: it would make a cycle."),
        BlockError::TooMany => {
            fill(&gettext("A card can be blocked by at most {max} cards."), &[("max", &MAX_BLOCKERS.to_string())])
        }
        BlockError::NotOnBoard => gettext("Only a card on a board can block another one."),
        BlockError::Unavailable => gettext("The card is not available."),
    }
}
