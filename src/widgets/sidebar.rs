//! Barra lateral (`.navigation-sidebar`): bandeja, planificador, búsquedas guardadas, destacados y
//! los tableros de cada espacio, con sus plantillas aparte en un grupo plegable
//! (docs/personalizacion.md#plantillas-de-tablero).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::{Board, SavedSearch, Workspace};
use gettextrs::gettext;
use gtk::{gdk, gio, glib};

use crate::application::settings;
use crate::backgrounds::swatch_class;
use crate::i18n::fill;
use crate::session::{Connection, Event, Session};
use crate::widgets::{dialogs, search_dialog};
use crate::window::{toast, toast_with_undo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    Inbox,
    Planner,
    Board(String),
}

type OnSelect = Box<dyn Fn(Destination)>;

pub struct Sidebar {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListBox,
    session: Session,
    rows: RefCell<Vec<(Destination, gtk::ListBoxRow)>>,
    /// Búsquedas guardadas (docs/busqueda.md): abren la búsqueda, no son un destino.
    searches: RefCell<Vec<(SavedSearch, gtk::ListBoxRow)>>,
    current: RefCell<Destination>,
    on_select: RefCell<Option<OnSelect>>,
    rebuilding: Cell<bool>,
    signature: RefCell<String>,
    listener: Cell<u64>,
    /// Borrar un espacio necesita conexión: la acción se desactiva sin ella.
    delete_workspace: gio::SimpleAction,
    /// Fila que pliega o despliega las plantillas de cada espacio.
    template_toggles: RefCell<Vec<(String, gtk::ListBoxRow)>>,
    /// Espacios con el grupo de plantillas desplegado (se recuerda en este equipo).
    expanded: RefCell<HashSet<String>>,
}

impl Drop for Sidebar {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
    }
}

fn header_row(title: &str) -> gtk::ListBoxRow {
    let label = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .margin_top(12)
        .margin_start(6)
        .build();
    label.add_css_class("heading");
    label.add_css_class("dimmed");
    let row = gtk::ListBoxRow::builder().child(&label).activatable(false).selectable(false).focusable(false).build();
    row.update_property(&[gtk::accessible::Property::Label(title)]);
    row
}

/// Cabecera de un espacio de trabajo con su menú: abrir sus ajustes en la web y, para sus
/// administradores, eliminarlo.
fn workspace_header_row(workspace: &Workspace, web: bool) -> gtk::ListBoxRow {
    let admin = workspace.my_role.as_deref() == Some("admin");
    if !admin && !web {
        return header_row(&workspace.name);
    }
    let label = gtk::Label::builder()
        .label(&workspace.name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    label.add_css_class("heading");
    label.add_css_class("dimmed");
    let menu = gio::Menu::new();
    if web {
        let open = gio::MenuItem::new(Some(&gettext("_Open in the Web")), None);
        open.set_action_and_target_value(Some("workspace.open-web"), Some(&workspace.id.to_variant()));
        menu.append_item(&open);
    }
    if admin {
        let danger = gio::Menu::new();
        let delete = gio::MenuItem::new(Some(&gettext("_Delete Workspace…")), None);
        delete.set_action_and_target_value(Some("workspace.delete"), Some(&workspace.id.to_variant()));
        danger.append_item(&delete);
        menu.append_section(None, &danger);
    }
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .menu_model(&menu)
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Workspace Menu"))
        .build();
    button.add_css_class("flat");
    button.update_property(&[gtk::accessible::Property::Label(&fill(
        &gettext("Menu of “{workspace}”"),
        &[("workspace", &workspace.name)],
    ))]);
    let content = gtk::Box::builder().spacing(6).margin_top(6).margin_start(6).build();
    content.append(&label);
    content.append(&button);
    let row = gtk::ListBoxRow::builder().child(&content).activatable(false).selectable(false).focusable(false).build();
    row.update_property(&[gtk::accessible::Property::Label(&workspace.name)]);
    row
}

/// Fila que pliega o despliega el grupo de plantillas de un espacio.
fn templates_toggle_row(count: usize, expanded: bool) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    // Decorativo: la fila ya dice si está desplegada
    content.append(
        &gtk::Image::builder()
            .icon_name(if expanded { "pan-down-symbolic" } else { "pan-end-symbolic" })
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build(),
    );
    let title = gettext("Templates");
    content.append(&gtk::Label::builder().label(&title).xalign(0.0).hexpand(true).build());
    let number = gtk::Label::new(Some(&count.to_string()));
    number.add_css_class("dimmed");
    number.add_css_class("sidebar-count");
    content.append(&number);
    let row = gtk::ListBoxRow::builder().child(&content).selectable(false).build();
    row.set_tooltip_text(Some(&if expanded { gettext("Hide the templates") } else { gettext("Show the templates") }));
    row.update_property(&[gtk::accessible::Property::Label(&format!("{title}, {count}"))]);
    row.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
    row
}

fn destination_row(icon: Option<&str>, swatch: Option<&str>, title: &str, count: Option<usize>) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    if let Some(icon) = icon {
        // Decorativo: el nombre de la fila ya lo dice todo
        content
            .append(&gtk::Image::builder().icon_name(icon).accessible_role(gtk::AccessibleRole::Presentation).build());
    }
    if let Some(class) = swatch {
        let dot = gtk::Box::builder().width_request(16).height_request(16).valign(gtk::Align::Center).build();
        dot.add_css_class(class);
        dot.add_css_class("sidebar-swatch");
        content.append(&dot);
    }
    content.append(
        &gtk::Label::builder().label(title).xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build(),
    );
    if let Some(count) = count.filter(|c| *c > 0) {
        let label = gtk::Label::new(Some(&count.to_string()));
        label.add_css_class("dimmed");
        label.add_css_class("sidebar-count");
        content.append(&label);
    }
    let row = gtk::ListBoxRow::builder().child(&content).build();
    let name = match count.filter(|c| *c > 0) {
        Some(count) => format!("{title}, {count}"),
        None => title.to_owned(),
    };
    row.update_property(&[gtk::accessible::Property::Label(&name)]);
    row
}

impl Sidebar {
    pub fn new(session: &Session) -> Rc<Sidebar> {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
        list.add_css_class("navigation-sidebar");
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Boards"))]);
        let widget =
            gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).vexpand(true).build();
        let sidebar = Rc::new(Sidebar {
            widget,
            list,
            session: session.clone(),
            rows: RefCell::new(Vec::new()),
            searches: RefCell::new(Vec::new()),
            current: RefCell::new(Destination::Inbox),
            on_select: RefCell::new(None),
            rebuilding: Cell::new(false),
            signature: RefCell::new(String::new()),
            listener: Cell::new(0),
            delete_workspace: gio::SimpleAction::new("delete", Some(glib::VariantTy::STRING)),
            template_toggles: RefCell::new(Vec::new()),
            expanded: RefCell::new(settings().strv("expanded-templates").iter().map(|s| s.to_string()).collect()),
        });
        let weak = Rc::downgrade(&sidebar);
        sidebar.list.connect_row_activated(move |_, row| {
            let Some(sidebar) = weak.upgrade() else { return };
            if sidebar.rebuilding.get() {
                return;
            }
            let toggle = sidebar.template_toggles.borrow().iter().find(|(_, r)| r == row).map(|(w, _)| w.clone());
            if let Some(workspace) = toggle {
                sidebar.toggle_templates(&workspace);
                return;
            }
            let search = sidebar.searches.borrow().iter().find(|(_, r)| r == row).map(|(s, _)| s.query.clone());
            if let Some(query) = search {
                // Se lanza la búsqueda y se vuelve a marcar el destino de antes
                let current = sidebar.current.borrow().clone();
                sidebar.select(&current);
                search_dialog::present_query(&sidebar.session, &sidebar.widget, Some(&query));
                return;
            }
            let destination = sidebar.rows.borrow().iter().find(|(_, r)| r == row).map(|(d, _)| d.clone());
            if let Some(destination) = destination {
                sidebar.current.replace(destination.clone());
                if let Some(callback) = sidebar.on_select.borrow().as_ref() {
                    callback(destination);
                }
            }
        });
        let weak = Rc::downgrade(&sidebar);
        let id = session.connect(move |_, event| {
            let Some(sidebar) = weak.upgrade() else { return };
            match event {
                Event::Changed(changes) if changes.structure || changes.inbox => sidebar.rebuild(),
                Event::Status => sidebar.update_workspace_actions(),
                _ => {}
            }
        });
        sidebar.listener.set(id);
        sidebar.setup_search_actions();
        sidebar.setup_workspace_actions();
        sidebar.setup_template_actions();
        sidebar.rebuild();
        sidebar
    }

    /// Renombrar y borrar búsquedas guardadas (menú contextual de su fila; necesita conexión).
    fn setup_search_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let rename = gio::SimpleAction::new("rename", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        rename.connect_activate(move |_, parameter| {
            let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) else {
                return;
            };
            let searches = sidebar.session.me().map(|m| m.saved_searches).unwrap_or_default();
            let Some(current) = searches.iter().find(|s| s.id == id).map(|s| s.name.clone()) else { return };
            if sidebar.session.connection() != Connection::Online {
                toast(&gettext("Saving searches needs a connection"));
                return;
            }
            let session = sidebar.session.clone();
            dialogs::ask_text(&sidebar.widget, &gettext("Rename Search"), &gettext("Rename"), &current, move |name| {
                let renamed: Vec<SavedSearch> = searches
                    .iter()
                    .map(|s| {
                        if s.id == id {
                            SavedSearch { name: name.chars().take(60).collect(), ..s.clone() }
                        } else {
                            s.clone()
                        }
                    })
                    .collect();
                search_dialog::save_searches(&session, renamed, gettext("Search renamed"));
            });
        });
        group.add_action(&rename);
        let delete = gio::SimpleAction::new("delete", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        delete.connect_activate(move |_, parameter| {
            let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) else {
                return;
            };
            if sidebar.session.connection() != Connection::Online {
                toast(&gettext("Saving searches needs a connection"));
                return;
            }
            let before = sidebar.session.me().map(|m| m.saved_searches).unwrap_or_default();
            let after: Vec<SavedSearch> = before.iter().filter(|s| s.id != id).cloned().collect();
            let session = sidebar.session.clone();
            glib::spawn_future_local(async move {
                match session.save_searches(after).await {
                    Ok(()) => {
                        let s = session.clone();
                        toast_with_undo(&gettext("Search deleted"), move || {
                            search_dialog::save_searches(&s, before.clone(), gettext("Search restored"));
                        });
                    }
                    Err(e) if e.is_transient() => toast(&gettext("Saving searches needs a connection")),
                    Err(e) => toast(&e.to_string()),
                }
            });
        });
        group.add_action(&delete);
        self.list.insert_action_group("search", Some(&group));
    }

    /// Menú de cada espacio: abrir sus ajustes en la web y eliminarlo (docs/permisos.md: solo
    /// sus administradores; la API lo comprueba igualmente).
    fn setup_workspace_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let weak = Rc::downgrade(self);
        self.delete_workspace.connect_activate(move |_, parameter| {
            let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) else {
                return;
            };
            dialogs::delete_workspace(&sidebar.session, &id, &sidebar.widget);
        });
        group.add_action(&self.delete_workspace);
        let open = gio::SimpleAction::new("open-web", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        open.connect_activate(move |_, parameter| {
            let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) else {
                return;
            };
            let Some(web) = sidebar.session.config().and_then(|c| c.web_url).filter(|u| !u.is_empty()) else { return };
            let url = format!("{}/w/{id}/ajustes", web.trim_end_matches('/'));
            let window = sidebar.widget.root().and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        group.add_action(&open);
        self.list.insert_action_group("workspace", Some(&group));
        self.update_workspace_actions();
    }

    fn update_workspace_actions(&self) {
        self.delete_workspace.set_enabled(self.session.connection() == Connection::Online);
    }

    /// Menú de cada plantilla: crear un tablero a partir de ella o dejar de usarla como plantilla.
    fn setup_template_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let create = gio::SimpleAction::new("use", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        create.connect_activate(move |_, parameter| {
            if let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) {
                dialogs::create_board_from(&sidebar.session, Some(&id), &sidebar.widget);
            }
        });
        group.add_action(&create);
        let stop = gio::SimpleAction::new("stop", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        stop.connect_activate(move |_, parameter| {
            if let (Some(sidebar), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) {
                if sidebar.session.connection() != Connection::Online {
                    toast(&gettext("Changing the options needs a connection."));
                    return;
                }
                dialogs::set_board_template(&sidebar.session, &id, false);
            }
        });
        group.add_action(&stop);
        self.list.insert_action_group("template", Some(&group));
    }

    /// Pliega o despliega las plantillas de un espacio y lo recuerda.
    fn toggle_templates(&self, workspace_id: &str) {
        let open = !self.expanded.borrow().contains(workspace_id);
        self.set_templates_expanded(workspace_id, open);
        self.rebuild();
        // El foco vuelve a la fila del grupo, que se ha rehecho
        let row = self.template_toggles.borrow().iter().find(|(w, _)| w == workspace_id).map(|(_, r)| r.clone());
        if let Some(row) = row {
            row.grab_focus();
        }
    }

    fn set_templates_expanded(&self, workspace_id: &str, open: bool) {
        let mut expanded = self.expanded.borrow_mut();
        if open {
            expanded.insert(workspace_id.to_owned());
        } else {
            expanded.remove(workspace_id);
        }
        let mut saved: Vec<String> = expanded.iter().cloned().collect();
        saved.sort();
        let _ = settings().set_strv("expanded-templates", saved.iter().map(String::as_str).collect::<Vec<_>>());
    }

    /// Fila de una plantilla, con su menú contextual (clic derecho, pulsación larga o la tecla Menú).
    fn template_row(&self, board: &Board) -> gtk::ListBoxRow {
        let row = destination_row(None, Some(&swatch_class(&board.background)), &board.name, None);
        if let Some(content) = row.child() {
            content.set_margin_start(18);
        }
        row.update_property(&[gtk::accessible::Property::Description(&gettext("Board template"))]);
        let menu = gio::Menu::new();
        let create = gio::MenuItem::new(Some(&gettext("_New Board From Template…")), None);
        create.set_action_and_target_value(Some("template.use"), Some(&board.id.to_variant()));
        menu.append_item(&create);
        if board.is_admin() {
            let stop = gio::MenuItem::new(Some(&gettext("_Stop Using as Template")), None);
            stop.set_action_and_target_value(Some("template.stop"), Some(&board.id.to_variant()));
            menu.append_item(&stop);
        }
        attach_context_menu(&row, menu);
        row
    }

    /// Fila de una búsqueda guardada, con su menú contextual (clic derecho, pulsación larga o
    /// la tecla Menú).
    fn search_row(&self, search: &SavedSearch) -> gtk::ListBoxRow {
        let row = destination_row(Some("system-search-symbolic"), None, &search.name, None);
        row.set_tooltip_text(Some(&search.query));
        let menu = gio::Menu::new();
        let rename = gio::MenuItem::new(Some(&gettext("_Rename…")), None);
        rename.set_action_and_target_value(Some("search.rename"), Some(&search.id.to_variant()));
        menu.append_item(&rename);
        let delete = gio::MenuItem::new(Some(&gettext("_Delete")), None);
        delete.set_action_and_target_value(Some("search.delete"), Some(&search.id.to_variant()));
        menu.append_item(&delete);
        attach_context_menu(&row, menu);
        row
    }

    pub fn connect_select(&self, f: impl Fn(Destination) + 'static) {
        *self.on_select.borrow_mut() = Some(Box::new(f));
    }

    /// Marca el destino actual (sin avisar).
    pub fn select(&self, destination: &Destination) {
        self.current.replace(destination.clone());
        let hidden_template = match destination {
            Destination::Board(id) if !self.rows.borrow().iter().any(|(d, _)| d == destination) => self
                .session
                .replica()
                .boards
                .get(id)
                .filter(|b| b.is_template && b.closed_at.is_none())
                .map(|b| b.workspace_id.clone()),
            _ => None,
        };
        if let Some(workspace) =
            hidden_template.filter(|w| !self.rebuilding.get() && !self.expanded.borrow().contains(w))
        {
            // Su grupo se despliega (y se queda así) para que se vea dónde está; rebuild vuelve a
            // llamar a select
            self.set_templates_expanded(&workspace, true);
            self.rebuild();
            return;
        }
        self.rebuilding.set(true);
        let row = self.rows.borrow().iter().find(|(d, _)| d == destination).map(|(_, r)| r.clone());
        match row {
            Some(row) => self.list.select_row(Some(&row)),
            None => self.list.unselect_all(),
        }
        self.rebuilding.set(false);
    }

    fn rebuild(&self) {
        let (inbox, starred, workspaces, searches) = {
            let r = self.session.replica();
            let inbox = r.inbox_cards().iter().filter(|c| !c.is_completed()).count();
            let starred = r.starred_non_templates();
            let workspaces: Vec<(Workspace, Vec<Board>, Vec<Board>)> = r
                .sorted_workspaces()
                .into_iter()
                .map(|w| {
                    let (boards, templates) = r.workspace_boards(&w.id);
                    (w, boards, templates)
                })
                .collect();
            let searches = r.me.as_ref().map(|m| m.saved_searches.clone()).unwrap_or_default();
            (inbox, starred, workspaces, searches)
        };
        let web = self.session.config().and_then(|c| c.web_url).is_some_and(|u| !u.is_empty());
        let expanded = self.expanded.borrow().clone();
        let signature = format!(
            "{inbox}|{web}|{}|{}|{}",
            searches.iter().map(|s| format!("{}:{}:{}", s.id, s.name, s.query)).collect::<Vec<_>>().join(","),
            starred.iter().map(|b| format!("{}:{}:{}", b.id, b.name, b.background.value)).collect::<Vec<_>>().join(","),
            workspaces
                .iter()
                .map(|(w, boards, templates)| format!(
                    "{}:{}:{:?}:{}={}#{}",
                    w.id,
                    w.name,
                    w.my_role,
                    expanded.contains(&w.id),
                    boards
                        .iter()
                        .map(|b| format!("{}:{}:{}", b.id, b.name, b.background.value))
                        .collect::<Vec<_>>()
                        .join(","),
                    templates
                        .iter()
                        .map(|b| format!("{}:{}:{}:{:?}", b.id, b.name, b.background.value, b.my_role))
                        .collect::<Vec<_>>()
                        .join(",")
                ))
                .collect::<Vec<_>>()
                .join(";")
        );
        if *self.signature.borrow() == signature {
            return;
        }
        *self.signature.borrow_mut() = signature;

        self.rebuilding.set(true);
        self.list.remove_all();
        let mut rows = Vec::new();
        let inbox_row = destination_row(Some("inbox-symbolic"), None, &gettext("Inbox"), Some(inbox));
        self.list.append(&inbox_row);
        rows.push((Destination::Inbox, inbox_row));
        let planner_row = destination_row(Some("x-office-calendar-symbolic"), None, &gettext("Planner"), None);
        self.list.append(&planner_row);
        rows.push((Destination::Planner, planner_row));
        let mut search_rows = Vec::new();
        if !searches.is_empty() {
            self.list.append(&header_row(&gettext("Saved Searches")));
            for search in &searches {
                let row = self.search_row(search);
                self.list.append(&row);
                search_rows.push((search.clone(), row));
            }
        }
        *self.searches.borrow_mut() = search_rows;
        if !starred.is_empty() {
            self.list.append(&header_row(&gettext("Starred")));
            for board in &starred {
                let row = destination_row(None, Some(&swatch_class(&board.background)), &board.name, None);
                self.list.append(&row);
                // Un tablero destacado aparece dos veces: la fila de destacados es la que se marca
                rows.push((Destination::Board(board.id.clone()), row));
            }
        }
        let mut toggles = Vec::new();
        for (workspace, boards, templates) in &workspaces {
            self.list.append(&workspace_header_row(workspace, web));
            for board in boards {
                let row = destination_row(None, Some(&swatch_class(&board.background)), &board.name, None);
                self.list.append(&row);
                rows.push((Destination::Board(board.id.clone()), row));
            }
            if templates.is_empty() {
                continue;
            }
            let open = expanded.contains(&workspace.id);
            let toggle = templates_toggle_row(templates.len(), open);
            self.list.append(&toggle);
            toggles.push((workspace.id.clone(), toggle));
            if open {
                for board in templates {
                    let row = self.template_row(board);
                    self.list.append(&row);
                    rows.push((Destination::Board(board.id.clone()), row));
                }
            }
        }
        *self.template_toggles.borrow_mut() = toggles;
        *self.rows.borrow_mut() = rows;
        self.rebuilding.set(false);
        let current = self.current.borrow().clone();
        self.select(&current);
    }
}

/// Menú contextual de una fila: clic derecho, pulsación larga o la tecla Menú. El menú se crea
/// al abrirlo y se suelta al cerrarlo: la fila no se queda con hijos al rehacer la lista.
fn attach_context_menu(row: &gtk::ListBoxRow, menu: gio::Menu) {
    let show = {
        let row = row.downgrade();
        move |x: f64, y: f64| {
            let Some(row) = row.upgrade() else { return };
            let popover =
                gtk::PopoverMenu::builder().menu_model(&menu).has_arrow(false).halign(gtk::Align::Start).build();
            popover.set_parent(&row);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.connect_closed(|popover| {
                let popover = popover.clone();
                // Después de que el menú active su acción
                glib::idle_add_local_once(move || popover.unparent());
            });
            popover.popup();
        }
    };
    let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    let s = show.clone();
    click.connect_pressed(move |_, _, x, y| s(x, y));
    row.add_controller(click);
    let long = gtk::GestureLongPress::new();
    let s = show.clone();
    long.connect_pressed(move |_, x, y| s(x, y));
    row.add_controller(long);
    let keys = gtk::EventControllerKey::new();
    let row_weak = row.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let menu_key =
            key == gdk::Key::Menu || (key == gdk::Key::F10 && modifiers.contains(gdk::ModifierType::SHIFT_MASK));
        if menu_key && let Some(row) = row_weak.upgrade() {
            show(12.0, f64::from(row.height()) / 2.0);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    row.add_controller(keys);
}
