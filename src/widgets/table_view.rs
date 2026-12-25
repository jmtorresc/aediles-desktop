//! Vista de tabla (docs/personalizacion.md#vista-de-tabla): las tarjetas abiertas de un tablero, o
//! de todo su espacio de trabajo, en un `GtkColumnView` con orden por columna, filtro con la
//! sintaxis de búsqueda (docs/busqueda.md) y acciones en bloque. Todo sale de la réplica y cada
//! cambio es la operación de siempre por la cola, así que funciona también sin conexión.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::fractional::position_between;
use aediles_core::model::{BoardList, Card, Id, Label};
use aediles_core::replica::{CardPatch, Place};
use aediles_core::search::{SearchQuery, State, card_matches, now};
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};

use crate::i18n::{DueState, due_label, due_state, fill};
use crate::session::{Event, Session};
use crate::widgets::common::label_pill;
use crate::widgets::{card_dialog, dialogs};
use crate::window::toast_with_undo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Board,
    Workspace,
}

/// Lo que se ve de una tarjeta en la tabla (copiado de la réplica al rehacerla).
#[derive(Debug, Clone)]
struct Row {
    id: Id,
    board_id: Id,
    number: Option<i64>,
    title: String,
    board: String,
    list: String,
    /// Para ordenar por lista: el tablero y la posición de la lista.
    list_key: (String, String),
    position: String,
    labels: Vec<Label>,
    members: String,
    due_at: Option<String>,
    overdue: bool,
    completed: bool,
    blocked: bool,
}

pub struct TableView {
    pub widget: gtk::Box,
    session: Session,
    board_id: Id,
    scope: Cell<Scope>,
    filter: gtk::SearchEntry,
    count: gtk::Label,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    stack: gtk::Stack,
    board_column: gtk::ColumnViewColumn,
    action_bar: gtk::ActionBar,
    selected: gtk::Label,
    complete: gtk::Button,
    labels_button: gtk::MenuButton,
    members_button: gtk::MenuButton,
    signature: RefCell<String>,
    listener: Cell<u64>,
}

impl Drop for TableView {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
    }
}

fn row_of(object: &glib::Object) -> Option<Row> {
    object.downcast_ref::<glib::BoxedAnyObject>().map(|o| o.borrow::<Row>().clone())
}

/// Columna con una celda que se rellena con la fila (`bind`) y, si se da, un orden.
fn column(
    title: &str,
    expand: bool,
    setup: impl Fn() -> gtk::Widget + 'static,
    bind: impl Fn(&gtk::Widget, &Row) + 'static,
    order: Option<fn(&Row, &Row) -> Ordering>,
) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&setup()));
        }
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        if let (Some(child), Some(row)) = (item.child(), item.item().as_ref().and_then(row_of)) {
            bind(&child, &row);
        }
    });
    let column = gtk::ColumnViewColumn::builder().title(title).factory(&factory).expand(expand).resizable(true).build();
    if let Some(order) = order {
        let sorter = gtk::CustomSorter::new(move |a, b| match (row_of(a), row_of(b)) {
            (Some(a), Some(b)) => order(&a, &b).into(),
            _ => gtk::Ordering::Equal,
        });
        column.set_sorter(Some(&sorter));
    }
    column
}

fn text_cell() -> gtk::Widget {
    gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build().upcast()
}

fn set_text(widget: &gtk::Widget, text: &str) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        label.set_label(text);
        label.set_tooltip_text((!text.is_empty()).then_some(text));
    }
}

/// Icono que se ve o no según un estado, con su texto para lectores de pantalla.
fn flag_cell(icon: &'static str) -> impl Fn() -> gtk::Widget {
    move || gtk::Image::builder().icon_name(icon).halign(gtk::Align::Start).build().upcast()
}

fn set_flag(widget: &gtk::Widget, on: bool, text: &str) {
    widget.set_visible(on);
    widget.set_tooltip_text(on.then_some(text));
    widget.update_property(&[gtk::accessible::Property::Label(if on { text } else { "" })]);
}

fn lower(text: &str) -> String {
    text.to_lowercase()
}

impl TableView {
    #[allow(clippy::too_many_lines)]
    pub fn new(session: &Session, board_id: &str) -> Rc<TableView> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let column_view = gtk::ColumnView::builder().show_row_separators(true).reorderable(false).build();
        column_view.add_css_class("card-table");
        let sorted = gtk::SortListModel::new(Some(store.clone()), column_view.sorter());
        let selection = gtk::MultiSelection::new(Some(sorted));
        column_view.set_model(Some(&selection));
        column_view.update_property(&[gtk::accessible::Property::Label(&gettext("Cards"))]);

        let title = column(
            &gettext("Card"),
            true,
            || {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let number = gtk::Label::builder().css_classes(["dimmed", "numeric"]).build();
                let title = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
                row.append(&number);
                row.append(&title);
                row.upcast()
            },
            |widget, row| {
                let number = widget.first_child().and_downcast::<gtk::Label>();
                let title = widget.last_child().and_downcast::<gtk::Label>();
                if let Some(number) = number {
                    number.set_label(&row.number.map(|n| format!("#{n}")).unwrap_or_default());
                    number.set_visible(row.number.is_some());
                }
                if let Some(title) = title {
                    title.set_label(&row.title);
                    title.set_tooltip_text(Some(&row.title));
                }
            },
            Some(|a, b| lower(&a.title).cmp(&lower(&b.title)).then(a.number.cmp(&b.number))),
        );
        let board_column = column(
            &gettext("Board"),
            false,
            text_cell,
            |w, r| set_text(w, &r.board),
            Some(|a, b| lower(&a.board).cmp(&lower(&b.board))),
        );
        let list = column(
            &gettext("List"),
            false,
            text_cell,
            |w, r| set_text(w, &r.list),
            Some(|a, b| a.list_key.cmp(&b.list_key).then(a.position.as_bytes().cmp(b.position.as_bytes()))),
        );
        let labels = column(
            &gettext("Labels"),
            false,
            || adw::WrapBox::builder().child_spacing(4).line_spacing(4).build().upcast(),
            |widget, row| {
                let Some(wrap) = widget.downcast_ref::<adw::WrapBox>() else { return };
                while let Some(child) = wrap.first_child() {
                    wrap.remove(&child);
                }
                for label in &row.labels {
                    wrap.append(&label_pill(label, true));
                }
            },
            Some(|a, b| a.labels.len().cmp(&b.labels.len()).reverse()),
        );
        let members = column(
            &gettext("Members"),
            false,
            text_cell,
            |w, r| set_text(w, &r.members),
            Some(|a, b| (a.members.is_empty(), lower(&a.members)).cmp(&(b.members.is_empty(), lower(&b.members)))),
        );
        let due = column(
            &gettext("Due"),
            false,
            text_cell,
            |widget, row| {
                set_text(widget, &row.due_at.as_deref().map(due_label).unwrap_or_default());
                if row.overdue {
                    widget.add_css_class("error");
                } else {
                    widget.remove_css_class("error");
                }
            },
            Some(|a, b| (a.due_at.is_none(), &a.due_at).cmp(&(b.due_at.is_none(), &b.due_at))),
        );
        let done = column(
            &gettext("Completed"),
            false,
            flag_cell("object-select-symbolic"),
            |w, r| set_flag(w, r.completed, &gettext("Completed")),
            Some(|a, b| b.completed.cmp(&a.completed)),
        );
        let blocked = column(
            &gettext("Blocked"),
            false,
            flag_cell("changes-prevent-symbolic"),
            |w, r| set_flag(w, r.blocked, &gettext("Blocked by another card")),
            Some(|a, b| b.blocked.cmp(&a.blocked)),
        );
        for c in [&title, &board_column, &list, &labels, &members, &due, &done, &blocked] {
            column_view.append_column(c);
        }

        // Barra superior: alcance, filtro y cuántas hay
        let scope = adw::ToggleGroup::builder().valign(gtk::Align::Center).build();
        scope.add(adw::Toggle::builder().name("board").label(gettext("This Board")).build());
        scope.add(adw::Toggle::builder().name("workspace").label(gettext("Whole Workspace")).build());
        scope.set_active_name(Some("board"));
        let filter = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Filter, for example label:urgent due:week"))
            .hexpand(true)
            .build();
        // El texto de ejemplo no es un nombre: el lector anunciaría un campo sin rótulo
        filter.update_property(&[gtk::accessible::Property::Label(&gettext("Filter the cards"))]);
        let count = gtk::Label::builder().css_classes(["dimmed", "numeric"]).build();
        let top =
            gtk::Box::builder().spacing(12).margin_top(6).margin_bottom(6).margin_start(12).margin_end(12).build();
        top.append(&scope);
        top.append(&filter);
        top.append(&count);

        let scroller = gtk::ScrolledWindow::builder()
            .child(&column_view)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("view-list-symbolic")
            .title(gettext("No Cards"))
            .description(gettext("No open card matches the filter."))
            .vexpand(true)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&scroller, Some("table"));
        stack.add_named(&empty, Some("empty"));

        // Acciones en bloque sobre las seleccionadas
        let selected = gtk::Label::builder().css_classes(["heading"]).build();
        let move_button = gtk::Button::builder().label(gettext("_Move…")).use_underline(true).build();
        let labels_button = gtk::MenuButton::builder().label(gettext("_Labels")).use_underline(true).build();
        let members_button = gtk::MenuButton::builder().label(gettext("M_embers")).use_underline(true).build();
        let due_button = gtk::MenuButton::builder().label(gettext("_Due Date")).use_underline(true).build();
        let complete = gtk::Button::builder().label(gettext("_Complete")).use_underline(true).build();
        let archive = gtk::Button::builder().label(gettext("_Archive")).use_underline(true).build();
        let action_bar = gtk::ActionBar::builder().revealed(false).build();
        action_bar.pack_start(&selected);
        for button in [
            move_button.upcast_ref::<gtk::Widget>(),
            labels_button.upcast_ref(),
            members_button.upcast_ref(),
            due_button.upcast_ref(),
        ] {
            action_bar.pack_start(button);
        }
        action_bar.pack_end(&archive);
        action_bar.pack_end(&complete);

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&top);
        widget.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        widget.append(&stack);
        widget.append(&action_bar);

        let view = Rc::new(TableView {
            widget,
            session: session.clone(),
            board_id: board_id.to_owned(),
            scope: Cell::new(Scope::Board),
            filter,
            count,
            store,
            selection,
            stack,
            board_column,
            action_bar,
            selected,
            complete,
            labels_button,
            members_button,
            signature: RefCell::new(String::new()),
            listener: Cell::new(0),
        });
        view.board_column.set_visible(false);

        let weak = Rc::downgrade(&view);
        scope.connect_active_name_notify(move |group| {
            if let Some(view) = weak.upgrade() {
                let scope =
                    if group.active_name().as_deref() == Some("workspace") { Scope::Workspace } else { Scope::Board };
                view.scope.set(scope);
                view.board_column.set_visible(scope == Scope::Workspace);
                view.refresh();
            }
        });
        let weak = Rc::downgrade(&view);
        view.filter.connect_search_changed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.refresh();
            }
        });
        let weak = Rc::downgrade(&view);
        view.selection.connect_selection_changed(move |_, _, _| {
            if let Some(view) = weak.upgrade() {
                view.refresh_actions();
            }
        });
        let weak = Rc::downgrade(&view);
        column_view.connect_activate(move |cv, position| {
            let Some(view) = weak.upgrade() else { return };
            if let Some(row) = cv.model().and_then(|m| m.item(position)).as_ref().and_then(row_of) {
                card_dialog::present(&view.session, &row.id, &view.widget);
            }
        });
        let weak = Rc::downgrade(&view);
        move_button.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.move_selected();
            }
        });
        let weak = Rc::downgrade(&view);
        view.complete.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.complete_selected();
            }
        });
        let weak = Rc::downgrade(&view);
        archive.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.archive_selected();
            }
        });
        due_button.set_popover(Some(&view.due_popover()));
        // Con un menú propio, el lector tomaría como nombre todo su texto
        for (button, label) in [
            (&view.labels_button, gettext("_Labels")),
            (&view.members_button, gettext("M_embers")),
            (&due_button, gettext("_Due Date")),
        ] {
            button.update_property(&[gtk::accessible::Property::Label(&label.replace('_', ""))]);
        }
        view.setup_actions();

        let weak = Rc::downgrade(&view);
        let id = session.connect(move |_, event| {
            let Some(view) = weak.upgrade() else { return };
            if let Event::Changed(changes) = event
                && (changes.structure || !changes.cards.is_empty() || !changes.boards.is_empty())
            {
                view.refresh();
            }
        });
        view.listener.set(id);
        view.refresh();
        view
    }

    /// Ctrl+F con la tabla a la vista.
    pub fn focus_filter(&self) {
        self.filter.grab_focus();
    }

    // ---- Filas ---------------------------------------------------------------------------------

    /// Rehace las filas si ha cambiado algo de lo que se ve, conservando la selección.
    pub fn refresh(self: &Rc<Self>) {
        let rows = self.rows();
        let signature = format!("{:?}", rows.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>());
        if *self.signature.borrow() == signature {
            return;
        }
        self.signature.replace(signature);
        let keep: HashSet<Id> = self.selected_ids().into_iter().collect();
        let objects: Vec<glib::BoxedAnyObject> = rows.iter().cloned().map(glib::BoxedAnyObject::new).collect();
        self.store.splice(0, self.store.n_items(), &objects);
        // La selección va por la lista ordenada: se busca cada fila por su id
        self.selection.unselect_all();
        for position in 0..self.selection.n_items() {
            if let Some(row) = self.selection.item(position).as_ref().and_then(row_of)
                && keep.contains(&row.id)
            {
                self.selection.select_item(position, false);
            }
        }
        let n = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        self.count.set_label(&fill(&ngettext("{n} card", "{n} cards", n), &[("n", &rows.len().to_string())]));
        self.stack.set_visible_child_name(if rows.is_empty() { "empty" } else { "table" });
        self.refresh_actions();
    }

    fn rows(&self) -> Vec<Row> {
        let r = self.session.replica();
        let Some(board) = r.boards.get(&self.board_id) else { return Vec::new() };
        let boards: Vec<_> = match self.scope.get() {
            Scope::Board => vec![board.clone()],
            Scope::Workspace => r.boards_of(&board.workspace_id),
        };
        let query = SearchQuery::parse(&self.filter.text());
        let archived = query.states.contains(&State::Archived);
        let now = now();
        let mut rows = Vec::new();
        for board in &boards {
            let lists: Vec<BoardList> = r.lists_of(&board.id);
            for list in &lists {
                let mut cards: Vec<&Card> = r
                    .cards
                    .values()
                    .filter(|c| c.list_id.as_deref() == Some(list.id.as_str()))
                    .filter(|c| (archived || c.archived_at.is_none()) && c.mirror_of_id.is_none() && !c.is_template)
                    .filter(|c| card_matches(&r, &query, c, &now))
                    .collect();
                cards.sort_by(|a, b| a.position.as_bytes().cmp(b.position.as_bytes()).then(a.id.cmp(&b.id)));
                for card in cards {
                    let labels: Vec<Label> = card.label_ids.iter().filter_map(|id| r.labels.get(id).cloned()).collect();
                    let members: Vec<String> =
                        card.member_ids.iter().filter_map(|id| r.user_by_id(id)).map(|u| u.name).collect();
                    let overdue = due_state(card) == Some(DueState::Overdue);
                    rows.push(Row {
                        id: card.id.clone(),
                        board_id: board.id.clone(),
                        number: card.number,
                        title: card.title.clone(),
                        board: board.name.clone(),
                        list: list.name.clone(),
                        list_key: (board.name.to_lowercase(), list.position.clone()),
                        position: card.position.clone(),
                        labels,
                        members: members.join(", "),
                        due_at: card.due_at.clone(),
                        overdue,
                        completed: card.is_completed(),
                        blocked: r.is_blocked(card),
                    });
                }
            }
        }
        rows
    }

    fn selected_rows(&self) -> Vec<Row> {
        let set = self.selection.selection();
        (0..set.size())
            .filter_map(|i| u32::try_from(i).ok())
            .filter_map(|i| self.selection.item(set.nth(i)))
            .filter_map(|o| row_of(&o))
            .collect()
    }

    fn selected_ids(&self) -> Vec<Id> {
        self.selected_rows().into_iter().map(|r| r.id).collect()
    }

    // ---- Acciones en bloque ----------------------------------------------------------------

    /// Tablero común de las seleccionadas, si son todas del mismo (etiquetas y miembros son suyos).
    fn common_board(rows: &[Row]) -> Option<Id> {
        let first = rows.first()?.board_id.clone();
        rows.iter().all(|r| r.board_id == first).then_some(first)
    }

    fn refresh_actions(&self) {
        let rows = self.selected_rows();
        self.action_bar.set_revealed(!rows.is_empty());
        let n = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        self.selected.set_label(&fill(&ngettext("{n} selected", "{n} selected", n), &[("n", &rows.len().to_string())]));
        let all_done = !rows.is_empty() && rows.iter().all(|r| r.completed);
        self.complete.set_label(&if all_done { gettext("Mark as _Pending") } else { gettext("_Complete") });
        let board = Self::common_board(&rows);
        let editable = rows.iter().all(|r| self.editable(&r.board_id));
        self.action_bar.set_sensitive(editable);
        // Etiquetas y miembros: solo si todas son del mismo tablero
        let (labels_menu, members_menu) = match &board {
            Some(board) => (self.labels_menu(board), self.members_menu(board)),
            None => (gio::Menu::new(), gio::Menu::new()),
        };
        self.labels_button.set_menu_model(Some(&labels_menu));
        self.members_button.set_menu_model(Some(&members_menu));
        for button in [&self.labels_button, &self.members_button] {
            button.set_sensitive(board.is_some());
            button.set_tooltip_text(board.is_none().then(|| gettext("Select cards from a single board")).as_deref());
        }
    }

    fn editable(&self, board_id: &str) -> bool {
        self.session.replica().boards.get(board_id).is_some_and(|b| b.can_edit() && b.closed_at.is_none())
    }

    fn labels_menu(&self, board_id: &str) -> gio::Menu {
        let labels = self.session.replica().labels_of(board_id);
        let (add, remove) = (gio::Menu::new(), gio::Menu::new());
        for label in &labels {
            let name = crate::widgets::common::label_name(label).replace('_', "__");
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("table.label-add"), Some(&label.id.to_variant()));
            add.append_item(&item);
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("table.label-remove"), Some(&label.id.to_variant()));
            remove.append_item(&item);
        }
        let menu = gio::Menu::new();
        menu.append_section(Some(&gettext("Add Label")), &add);
        menu.append_section(Some(&gettext("Remove Label")), &remove);
        menu
    }

    fn members_menu(&self, board_id: &str) -> gio::Menu {
        let members = self.session.replica().members_of(board_id);
        let (add, remove) = (gio::Menu::new(), gio::Menu::new());
        for member in &members {
            let name = member.user.name.replace('_', "__");
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("table.member-add"), Some(&member.user.id.to_variant()));
            add.append_item(&item);
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("table.member-remove"), Some(&member.user.id.to_variant()));
            remove.append_item(&item);
        }
        let menu = gio::Menu::new();
        menu.append_section(Some(&gettext("Assign")), &add);
        menu.append_section(Some(&gettext("Unassign")), &remove);
        menu
    }

    fn setup_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        type Handler = fn(&Rc<TableView>, &str);
        let entries: [(&str, Handler); 4] = [
            ("label-add", |v, id| v.toggle_label(id, true)),
            ("label-remove", |v, id| v.toggle_label(id, false)),
            ("member-add", |v, id| v.toggle_member(id, true)),
            ("member-remove", |v, id| v.toggle_member(id, false)),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, parameter| {
                if let (Some(view), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) {
                    handler(&view, &id);
                }
            });
            group.add_action(&action);
        }
        self.widget.insert_action_group("table", Some(&group));
    }

    /// Aviso del cambio con «Deshacer», que aplica `undo` a cada tarjeta.
    fn done(&self, text: &str, undo: impl Fn(&mut aediles_core::replica::Replica) + 'static) {
        let session = self.session.clone();
        toast_with_undo(text, move || session.apply(|r| undo(r)));
    }

    /// Texto con `{n}` (ya traducido con su plural).
    fn counted(n: usize, pattern: &str) -> String {
        fill(pattern, &[("n", &n.to_string())])
    }

    fn complete_selected(&self) {
        let rows = self.selected_rows();
        let completed = !rows.iter().all(|r| r.completed);
        let changed: Vec<Id> = rows.iter().filter(|r| r.completed != completed).map(|r| r.id.clone()).collect();
        if changed.is_empty() {
            return;
        }
        self.session.apply(|r| changed.iter().for_each(|id| r.complete_card(id, completed)));
        let text = if completed {
            Self::counted(
                changed.len(),
                &ngettext(
                    "{n} card completed",
                    "{n} cards completed",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        } else {
            Self::counted(
                changed.len(),
                &ngettext(
                    "{n} card marked as pending",
                    "{n} cards marked as pending",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        };
        self.done(&text, move |r| changed.iter().for_each(|id| r.complete_card(id, !completed)));
    }

    fn archive_selected(&self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        self.session.apply(|r| ids.iter().for_each(|id| r.archive_card(id, true)));
        let text = Self::counted(
            ids.len(),
            &ngettext("{n} card archived", "{n} cards archived", u32::try_from(ids.len()).unwrap_or(u32::MAX)),
        );
        self.done(&text, move |r| ids.iter().for_each(|id| r.archive_card(id, false)));
    }

    fn toggle_label(&self, label_id: &str, attached: bool) {
        let changed: Vec<Id> = {
            let r = self.session.replica();
            self.selected_ids()
                .into_iter()
                .filter(|id| r.cards.get(id).is_some_and(|c| c.label_ids.iter().any(|l| l == label_id) != attached))
                .collect()
        };
        if changed.is_empty() {
            return;
        }
        self.session.apply(|r| changed.iter().for_each(|id| r.toggle_label(id, label_id, attached)));
        let text = if attached {
            Self::counted(
                changed.len(),
                &ngettext(
                    "Label added to {n} card",
                    "Label added to {n} cards",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        } else {
            Self::counted(
                changed.len(),
                &ngettext(
                    "Label removed from {n} card",
                    "Label removed from {n} cards",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        };
        let label = label_id.to_owned();
        self.done(&text, move |r| changed.iter().for_each(|id| r.toggle_label(id, &label, !attached)));
    }

    fn toggle_member(&self, user_id: &str, attached: bool) {
        let changed: Vec<Id> = {
            let r = self.session.replica();
            self.selected_ids()
                .into_iter()
                .filter(|id| r.cards.get(id).is_some_and(|c| c.member_ids.iter().any(|m| m == user_id) != attached))
                .collect()
        };
        if changed.is_empty() {
            return;
        }
        self.session.apply(|r| changed.iter().for_each(|id| r.toggle_member(id, user_id, attached)));
        let text = if attached {
            Self::counted(
                changed.len(),
                &ngettext(
                    "Assigned to {n} card",
                    "Assigned to {n} cards",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        } else {
            Self::counted(
                changed.len(),
                &ngettext(
                    "Unassigned from {n} card",
                    "Unassigned from {n} cards",
                    u32::try_from(changed.len()).unwrap_or(u32::MAX),
                ),
            )
        };
        let user = user_id.to_owned();
        self.done(&text, move |r| changed.iter().for_each(|id| r.toggle_member(id, &user, !attached)));
    }

    /// Fija o quita el vencimiento de todas (con lo que tenía cada una para deshacerlo).
    fn set_due(&self, due: Option<String>) {
        let before: Vec<(Id, Option<String>)> = {
            let r = self.session.replica();
            self.selected_ids().into_iter().filter_map(|id| r.cards.get(&id).map(|c| (id, c.due_at.clone()))).collect()
        };
        if before.is_empty() {
            return;
        }
        let patch = |due: Option<String>| CardPatch { due_at: Some(due), ..Default::default() };
        self.session.apply(|r| before.iter().for_each(|(id, _)| r.update_card(id, patch(due.clone()))));
        let text = if due.is_some() {
            Self::counted(
                before.len(),
                &ngettext(
                    "Due date set on {n} card",
                    "Due date set on {n} cards",
                    u32::try_from(before.len()).unwrap_or(u32::MAX),
                ),
            )
        } else {
            Self::counted(
                before.len(),
                &ngettext(
                    "Due date removed from {n} card",
                    "Due date removed from {n} cards",
                    u32::try_from(before.len()).unwrap_or(u32::MAX),
                ),
            )
        };
        self.done(&text, move |r| before.iter().for_each(|(id, old)| r.update_card(id, patch(old.clone()))));
    }

    fn due_popover(self: &Rc<Self>) -> gtk::Popover {
        let calendar = gtk::Calendar::new();
        let set =
            gtk::Button::builder().label(gettext("_Set")).use_underline(true).css_classes(["suggested-action"]).build();
        let remove = gtk::Button::builder().label(gettext("_Remove")).use_underline(true).build();
        let buttons = gtk::Box::builder().spacing(6).halign(gtk::Align::End).build();
        buttons.append(&remove);
        buttons.append(&set);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        content.append(&calendar);
        content.append(&buttons);
        let popover = gtk::Popover::builder().child(&content).build();
        let (weak, p) = (Rc::downgrade(self), popover.downgrade());
        set.connect_clicked(move |_| {
            let day = calendar.date();
            // A mediodía, como al poner una fecha sin hora en el detalle de la tarjeta
            let iso = glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), 12, 0, 0.0)
                .and_then(|d| d.to_utc())
                .and_then(|d| d.format_iso8601())
                .ok();
            if let (Some(view), Some(iso)) = (weak.upgrade(), iso) {
                view.set_due(Some(iso.to_string()));
            }
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        let (weak, p) = (Rc::downgrade(self), popover.downgrade());
        remove.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.set_due(None);
            }
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        popover
    }

    /// «Mover…»: a una lista de un tablero editable, al final y en su orden actual.
    fn move_selected(self: &Rc<Self>) {
        let rows = self.selected_rows();
        if rows.is_empty() {
            return;
        }
        let boards: Vec<_> = {
            let r = self.session.replica();
            let mut boards: Vec<_> =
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
        let n = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        let title = fill(&ngettext("Move {n} Card", "Move {n} Cards", n), &[("n", &rows.len().to_string())]);
        let (dialog, ok) = dialogs::form_dialog(&title, &gettext("Move"), &group);

        let lists: Rc<RefCell<Vec<BoardList>>> = Rc::default();
        let boards = Rc::new(boards);
        let update = {
            let (s, lists, list_row, boards, ok) =
                (self.session.clone(), lists.clone(), list_row.clone(), boards.clone(), ok.clone());
            move |index: u32| {
                let items = boards.get(index as usize).map(|b| s.replica().lists_of(&b.id)).unwrap_or_default();
                let names: Vec<&str> = items.iter().map(|l| l.name.as_str()).collect();
                list_row.set_model(Some(&gtk::StringList::new(&names)));
                ok.set_sensitive(!items.is_empty());
                *lists.borrow_mut() = items;
            }
        };
        let initial = boards.iter().position(|b| b.id == rows[0].board_id).map_or(0, |i| u32::try_from(i).unwrap_or(0));
        board_row.set_selected(initial);
        update(initial);
        board_row.connect_selected_notify(move |row| update(row.selected()));

        let (weak, dialog_weak) = (Rc::downgrade(self), dialog.downgrade());
        ok.connect_clicked(move |_| {
            let Some(list) = lists.borrow().get(list_row.selected() as usize).map(|l| l.id.clone()) else { return };
            if let Some(view) = weak.upgrade() {
                view.move_to(&rows, &list);
            }
            if let Some(d) = dialog_weak.upgrade() {
                d.close();
            }
        });
        dialog.present(Some(&self.widget));
    }

    fn move_to(&self, rows: &[Row], list_id: &str) {
        let before: Vec<(Id, Option<Id>, String)> = {
            let r = self.session.replica();
            rows.iter()
                .filter_map(|row| r.cards.get(&row.id))
                .filter(|c| c.list_id.as_deref() != Some(list_id))
                .map(|c| (c.id.clone(), c.list_id.clone(), c.position.clone()))
                .collect()
        };
        if before.is_empty() {
            return;
        }
        let target = list_id.to_owned();
        self.session.apply(|r| {
            for (id, _, _) in &before {
                let last = r.cards_of_list(&target).last().map(|c| c.position.clone());
                let position = position_between(last.as_deref(), None);
                r.move_card(id, &Place::List(target.clone()), &position);
            }
        });
        let text = Self::counted(
            before.len(),
            &ngettext("{n} card moved", "{n} cards moved", u32::try_from(before.len()).unwrap_or(u32::MAX)),
        );
        self.done(&text, move |r| {
            for (id, list, position) in &before {
                if let Some(list) = list
                    && r.lists.contains_key(list)
                {
                    r.move_card(id, &Place::List(list.clone()), position);
                }
            }
        });
    }
}
