//! Vista de un tablero: listas como columnas con desplazamiento horizontal.
//!
//! - Las columnas se reutilizan al refrescar (por id de lista) para no perder el foco ni lo
//!   que se esté escribiendo; solo se reconstruyen las tarjetas de las que cambian.
//! - Arrastrar y soltar con ranura visible y desplazamiento automático en los bordes;
//!   alternativa con teclado (Alt + flechas) y con el menú de la tarjeta (*Mover…*).
//! - Filtro del tablero con la sintaxis de la búsqueda (docs/busqueda.md) y accesos rápidos;
//!   se recuerda por tablero en este equipo (docs/personalizacion.md#filtrar-el-tablero).
//! - Cada lista dice cuántas tarjetas tiene (y cuántas se ven con el filtro), su límite, la
//!   suma de los campos de número y se puede plegar (docs/personalizacion.md#acciones-de-lista).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use aediles_core::fields::format_number;
use aediles_core::fractional::position_between;
use aediles_core::lists::{SortBy, sums};
use aediles_core::model::{Board, BoardList, ButtonScope, Card, CustomField, Id, Label, UserSummary};
use aediles_core::replica::Place;
use aediles_core::search::{SearchQuery, filter_cards, has_token, label_token, now, toggle_token};
use gettextrs::{gettext, ngettext, pgettext};
use gtk::{gdk, gio, glib};

use crate::application::settings;
use crate::backgrounds::background_class;
use crate::i18n::fill;
use crate::session::{Event, Session};
use crate::widgets::attach;
use crate::widgets::card_tile::{TileContext, card_tile};
use crate::widgets::common::{label_name, offline_banner, outdated_banner, status_page};
use crate::widgets::vertical_label::VerticalLabel;
use crate::widgets::{automations, card_dialog, custom_fields, dialogs, list_actions};
use crate::window::{toast, toast_with_undo};

const COLUMN_WIDTH: i32 = 272;
/// Ancho de una lista plegada.
const COLLAPSED_WIDTH: i32 = 44;
/// Filtros y listas plegadas que se recuerdan como mucho (los más antiguos se olvidan).
const MAX_REMEMBERED: usize = 200;

/// Acciones del menú del tablero, de cada lista y de cada tarjeta.
type BoardAction = (&'static str, fn(&Rc<BoardView>));
type ColumnAction = (&'static str, fn(&Rc<BoardView>, &Rc<Column>));
type CardAction = (&'static str, Box<dyn Fn(&Rc<BoardView>, &str)>);
/// Margen de los bordes que desplaza el tablero al arrastrar.
const EDGE: f64 = 64.0;

/// Campo de texto que aparece en lugar de un botón («Añadir una tarjeta»).
struct Composer {
    stack: gtk::Stack,
    entry: gtk::Entry,
}

impl Composer {
    fn new(button_label: &str, placeholder: &str, on_submit: impl Fn(String) + 'static) -> Composer {
        let button = gtk::Button::builder()
            .child(&crate::widgets::common::icon_label_button("list-add-symbolic", button_label))
            .css_classes(["flat"])
            .halign(gtk::Align::Fill)
            .build();
        let entry = gtk::Entry::builder().placeholder_text(placeholder).max_length(512).build();
        crate::widgets::common::label_editable(&entry, placeholder);
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&button, Some("button"));
        stack.add_named(&entry, Some("entry"));

        let (stack_weak, entry_weak) = (stack.downgrade(), entry.downgrade());
        button.connect_clicked(move |_| {
            if let (Some(stack), Some(entry)) = (stack_weak.upgrade(), entry_weak.upgrade()) {
                stack.set_visible_child_name("entry");
                entry.grab_focus();
            }
        });
        entry.connect_activate(move |entry| {
            let text = entry.text().trim().to_owned();
            if !text.is_empty() {
                entry.set_text("");
                on_submit(text);
            }
        });
        let keys = gtk::EventControllerKey::new();
        let stack_weak = stack.downgrade();
        keys.connect_key_pressed(move |controller, key, _, _| {
            if key == gdk::Key::Escape
                && let (Some(stack), Some(entry)) =
                    (stack_weak.upgrade(), controller.widget().and_downcast::<gtk::Entry>())
            {
                entry.set_text("");
                stack.set_visible_child_name("button");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let stack_weak = stack.downgrade();
        focus.connect_leave(move |controller| {
            if let (Some(stack), Some(entry)) = (stack_weak.upgrade(), controller.widget().and_downcast::<gtk::Entry>())
                && entry.text().trim().is_empty()
            {
                stack.set_visible_child_name("button");
            }
        });
        entry.add_controller(focus);
        Composer { stack, entry }
    }

    fn open(&self) {
        self.stack.set_visible_child_name("entry");
        self.entry.grab_focus();
    }
}

struct Column {
    list_id: Id,
    /// Lo que va en la fila de columnas: limita el ancho para que ningún contenido la ensanche
    clamp: adw::Clamp,
    widget: gtk::Box,
    /// La lista desplegada: cabecera, sumas, tarjetas y «Añadir una tarjeta».
    full: gtk::Box,
    /// La lista plegada: una franja con su contador y su nombre en vertical.
    strip: gtk::Button,
    strip_name: VerticalLabel,
    strip_count: gtk::Label,
    title: gtk::EditableLabel,
    count: gtk::Label,
    /// Totales de los campos de número que se suman.
    sums: gtk::Label,
    listbox: gtk::ListBox,
    composer: Composer,
    menu: gtk::MenuButton,
    signature: RefCell<String>,
    /// Lo que decidió el menú de la lista: se rehace solo si cambia (si no, se cerraría abierto).
    menu_key: RefCell<String>,
    /// Las tarjetas que se ven (con el filtro, solo las que lo cumplen).
    cards: RefCell<Vec<Card>>,
    collapsed: Cell<bool>,
}

pub struct BoardView {
    pub widget: adw::ToolbarView,
    board_id: Id,
    session: Session,
    title: adw::WindowTitle,
    star: gtk::ToggleButton,
    menu: gtk::MenuButton,
    stack: gtk::Stack,
    scroller: gtk::ScrolledWindow,
    columns_box: gtk::Box,
    add_list: gtk::Box,
    columns: RefCell<Vec<Rc<Column>>>,
    listener: Cell<u64>,
    dragging: Cell<bool>,
    refresh_pending: Cell<bool>,
    focus_card: RefCell<Option<Id>>,
    background: RefCell<String>,
    can_edit: Cell<bool>,
    scroll_speed: Rc<Cell<f64>>,
    updating_star: Cell<bool>,
    /// Aviso de tablero plantilla, con el botón para crear uno a partir de él.
    template_banner: adw::Banner,
    /// Originales de las espejo de este tablero: si cambian, se vuelve a pintar.
    mirrored: RefCell<std::collections::HashSet<Id>>,
    /// Quienes ven el tablero ahora (docs/sincronizacion.md#presencia).
    viewers: gtk::Box,
    /// Lo que decidió el menú del tablero (se rehace solo si cambia).
    menu_key: RefCell<String>,
    /// Botones de tablero activos (docs/automatizaciones.md#botones), pedidos con conexión: id y nombre.
    buttons: RefCell<Vec<(Id, String)>>,
    /// «Tablero» o «Tabla».
    mode: adw::ToggleGroup,
    /// La vista de tabla, creada la primera vez que se elige.
    table: RefCell<Option<Rc<crate::widgets::table_view::TableView>>>,
    /// Filtro del tablero (docs/personalizacion.md#filtrar-el-tablero).
    filter_bar: gtk::SearchBar,
    filter: gtk::SearchEntry,
    filter_button: gtk::ToggleButton,
    quick_mine: gtk::ToggleButton,
    quick_overdue: gtk::ToggleButton,
    quick_labels: gtk::MenuButton,
    /// Mientras se ajustan los accesos rápidos al texto (no deben volver a cambiarlo).
    syncing_filter: Cell<bool>,
    /// Listas plegadas en este equipo.
    collapsed: RefCell<HashSet<Id>>,
}

impl Drop for BoardView {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
        self.session.leave_board(&self.board_id);
    }
}

impl BoardView {
    #[allow(clippy::too_many_lines)]
    pub fn new(session: &Session, board_id: &str) -> Rc<BoardView> {
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let star = gtk::ToggleButton::builder().icon_name("non-starred-symbolic").build();
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("Board Menu"))
            .primary(false)
            .build();
        let search = gtk::Button::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search"))
            .action_name("win.search")
            .build();
        // Tablero en columnas o en tabla (docs/personalizacion.md#vista-de-tabla)
        let mode = adw::ToggleGroup::builder().valign(gtk::Align::Center).build();
        mode.add(
            adw::Toggle::builder().name("board").label(gettext("Board")).tooltip(gettext("Show as Columns")).build(),
        );
        mode.add(
            adw::Toggle::builder().name("table").label(gettext("Table")).tooltip(gettext("Show as Table")).build(),
        );
        mode.set_active_name(Some("board"));
        header.pack_start(&mode);
        header.pack_end(&menu);
        header.pack_end(&star);
        header.pack_end(&search);
        // Filtro del tablero: el botón abre la barra (Ctrl+F)
        let filter_button =
            gtk::ToggleButton::builder().icon_name("funnel-symbolic").tooltip_text(gettext("Filter Cards")).build();
        header.pack_end(&filter_button);
        let viewers = gtk::Box::builder().valign(gtk::Align::Center).margin_end(6).visible(false).build();
        viewers.add_css_class("viewers");
        header.pack_end(&viewers);

        let columns_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .valign(gtk::Align::Fill)
            .halign(gtk::Align::Start)
            .build();
        columns_box.add_css_class("board");
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&columns_box)
            .vexpand(true)
            .build();
        // El fondo del tablero (la ventana teñida lo vuelve transparente: lo pinta ella)
        scroller.add_css_class("board-surface");

        let stack = gtk::Stack::new();
        let loading = adw::StatusPage::builder().title(gettext("Loading Board…")).build();
        loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
        stack.add_named(&loading, Some("loading"));
        stack.add_named(&scroller, Some("board"));
        stack.add_named(
            &status_page(
                "network-offline-symbolic",
                &gettext("Not Available Offline"),
                Some(&gettext("This board will be available once it has been downloaded with a connection.")),
                None,
            ),
            Some("offline"),
        );
        stack.add_named(
            &status_page(
                "board-symbolic",
                &gettext("Board Not Available"),
                Some(&gettext("It has been deleted or you no longer have access to it.")),
                Some((&gettext("Go to the Inbox"), "win.inbox")),
            ),
            Some("gone"),
        );

        let filter = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Filter, for example label:urgent due:week"))
            .hexpand(true)
            .build();
        filter.update_property(&[gtk::accessible::Property::Label(&gettext("Filter cards"))]);
        let quick_mine = gtk::ToggleButton::builder()
            .label(gettext("_Mine"))
            .use_underline(true)
            .tooltip_text(gettext("Cards assigned to me"))
            .build();
        let quick_overdue = gtk::ToggleButton::builder()
            .label(gettext("_Overdue"))
            .use_underline(true)
            .tooltip_text(gettext("Cards past their due date"))
            .build();
        let quick_labels = gtk::MenuButton::builder()
            .label(gettext("_Labels"))
            .use_underline(true)
            .tooltip_text(gettext("Cards with a label"))
            .build();
        // Su menú se rellena con las etiquetas: sin un nombre propio, el lector las leería todas
        quick_labels.update_property(&[gtk::accessible::Property::Label(&gettext("_Labels").replace('_', ""))]);
        let filter_box = gtk::Box::builder().spacing(6).build();
        filter_box.append(&filter);
        filter_box.append(&quick_mine);
        filter_box.append(&quick_overdue);
        filter_box.append(&quick_labels);
        let filter_bar = gtk::SearchBar::builder()
            .child(&adw::Clamp::builder().maximum_size(760).child(&filter_box).build())
            .show_close_button(true)
            .build();
        filter_bar.connect_entry(&filter);
        filter_button.bind_property("active", &filter_bar, "search-mode-enabled").bidirectional().sync_create().build();

        let widget = adw::ToolbarView::new();
        widget.add_css_class("board-page");
        widget.add_top_bar(&header);
        widget.add_top_bar(&filter_bar);
        widget.add_top_bar(&offline_banner(session));
        widget.add_top_bar(&outdated_banner(session));
        let template_banner = adw::Banner::builder()
            .title(gettext("This board is a template"))
            .button_label(gettext("_Create Board"))
            .action_name("board.copy")
            .build();
        widget.add_top_bar(&template_banner);
        widget.set_content(Some(&stack));

        let add_list = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Start).build();
        add_list.set_size_request(COLUMN_WIDTH, -1);
        add_list.set_hexpand(false);
        add_list.add_css_class("add-column");

        let view = Rc::new_cyclic(|weak: &Weak<BoardView>| {
            let weak = weak.clone();
            let add_list_composer = Composer::new(&gettext("Add a List"), &gettext("List name"), move |name| {
                if let Some(view) = weak.upgrade() {
                    let board = view.board_id.clone();
                    view.session.apply(|r| r.create_list(&board, &name));
                }
            });
            add_list_composer.stack.set_margin_top(6);
            add_list_composer.stack.set_margin_bottom(6);
            add_list_composer.stack.set_margin_start(6);
            add_list_composer.stack.set_margin_end(6);
            add_list.append(&add_list_composer.stack);
            BoardView {
                widget,
                board_id: board_id.to_owned(),
                session: session.clone(),
                title,
                star,
                menu,
                stack,
                scroller,
                columns_box,
                add_list,
                columns: RefCell::new(Vec::new()),
                listener: Cell::new(0),
                dragging: Cell::new(false),
                refresh_pending: Cell::new(false),
                focus_card: RefCell::new(None),
                background: RefCell::new(String::new()),
                can_edit: Cell::new(false),
                scroll_speed: Rc::new(Cell::new(0.0)),
                updating_star: Cell::new(false),
                template_banner,
                mirrored: RefCell::default(),
                viewers,
                menu_key: RefCell::new(String::new()),
                buttons: RefCell::new(Vec::new()),
                mode,
                table: RefCell::new(None),
                filter_bar,
                filter,
                filter_button,
                quick_mine,
                quick_overdue,
                quick_labels,
                syncing_filter: Cell::new(false),
                collapsed: RefCell::new(settings().strv("collapsed-lists").iter().map(|s| s.to_string()).collect()),
            }
        });
        view.columns_box.append(&view.add_list);
        let weak = Rc::downgrade(&view);
        view.mode.connect_active_name_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                view.show_mode();
            }
        });
        view.setup_actions();
        view.setup_autoscroll();
        view.setup_list_drop_target();
        view.setup_filter();

        let weak = Rc::downgrade(&view);
        view.star.connect_toggled(move |button| {
            if let Some(view) = weak.upgrade()
                && !view.updating_star.get()
            {
                let (board, starred) = (view.board_id.clone(), button.is_active());
                view.session.apply(|r| r.star(&board, starred));
            }
        });

        let weak = Rc::downgrade(&view);
        let id = session.connect(move |_, event| {
            let Some(view) = weak.upgrade() else { return };
            match event {
                Event::Changed(changes)
                    if changes.boards.contains(&view.board_id)
                        || changes.structure
                        || changes.cards.iter().any(|c| view.mirrored.borrow().contains(c)) =>
                {
                    view.refresh();
                }
                Event::Presence(board) if *board == view.board_id => view.refresh_viewers(),
                // Al recuperar la conexión, los botones pueden haber cambiado
                Event::Status => view.refresh_viewers(),
                _ => {}
            }
        });
        view.listener.set(id);
        session.enter_board(board_id);
        view.load_buttons();
        let weak = Rc::downgrade(&view);
        view.menu.connect_active_notify(move |menu| {
            if menu.is_active()
                && let Some(view) = weak.upgrade()
            {
                view.load_buttons();
            }
        });

        let loaded = session.replica().loaded_boards.contains(board_id);
        if loaded {
            view.refresh();
        } else {
            view.stack.set_visible_child_name("loading");
            view.refresh_header();
            let weak = Rc::downgrade(&view);
            let session = session.clone();
            let board_id = board_id.to_owned();
            glib::spawn_future_local(async move {
                let result = session.load_board(&board_id).await;
                let Some(view) = weak.upgrade() else { return };
                match result {
                    Ok(()) => view.refresh(),
                    Err(aediles_core::Error::Api(e)) if e.status == 404 => {
                        view.session.apply(|r| r.purge_board(&board_id));
                        view.stack.set_visible_child_name("gone");
                    }
                    Err(_) => view.stack.set_visible_child_name("offline"),
                }
            });
        }
        view
    }

    // ---- Cabecera y acciones ----------------------------------------------------------------

    fn setup_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let entries: [BoardAction; 14] = [
            ("report", |v| {
                crate::widgets::moderation::report(
                    &v.session,
                    aediles_core::moderation::SubjectKind::Board,
                    &v.board_id,
                    &v.widget,
                );
            }),
            ("settings", |v| dialogs::board_settings(&v.session, &v.board_id, &v.widget)),
            ("deleted", |v| dialogs::deleted_cards(&v.session, &v.board_id, &v.widget)),
            ("filter", |v| v.find()),
            ("stats", |v| crate::widgets::stats_dialog::present(&v.session, &v.board_id, &v.widget)),
            ("fields", |v| custom_fields::manage(&v.session, &v.board_id, v.can_edit.get(), &v.widget)),
            ("automations", |v| {
                let manage =
                    v.session.replica().boards.get(&v.board_id).is_some_and(|b| b.is_admin() && b.closed_at.is_none());
                automations::manage(&v.session, &v.board_id, manage, &v.widget);
            }),
            ("copy", |v| dialogs::create_board_from(&v.session, Some(&v.board_id), &v.widget)),
            ("stop-template", |v| {
                if v.session.connection() == crate::session::Connection::Online {
                    dialogs::set_board_template(&v.session, &v.board_id, false);
                } else {
                    toast(&gettext("Changing the options needs a connection."));
                }
            }),
            ("export", |v| dialogs::export_board(&v.session, &v.board_id, &v.widget)),
            ("members", |v| dialogs::board_members(&v.session, &v.board_id, &v.widget)),
            ("archived", |v| dialogs::archived_items(&v.session, &v.board_id, &v.widget)),
            ("delete", |v| dialogs::delete_board(&v.session, &v.board_id, &v.widget)),
            ("add-card", |v| {
                if let Some(column) = v.columns.borrow().first() {
                    column.composer.open();
                }
            }),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    handler(&view);
                }
            });
            group.add_action(&action);
        }
        // Botón de tablero: el parámetro es el id de la regla
        let press = gio::SimpleAction::new("press", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        press.connect_activate(move |_, parameter| {
            if let (Some(view), Some(id)) = (weak.upgrade(), parameter.and_then(glib::Variant::get::<String>)) {
                automations::press(&view.session, &id, None);
            }
        });
        group.add_action(&press);
        self.widget.insert_action_group("board", Some(&group));
    }

    fn board_menu(&self, board: &Board) -> gio::Menu {
        let menu = gio::Menu::new();
        let main = gio::Menu::new();
        if board.is_admin() {
            main.append(Some(&gettext("Board _Settings…")), Some("board.settings"));
        }
        main.append(Some(&gettext("_Members")), Some("board.members"));
        main.append(Some(&gettext("Custom _Fields…")), Some("board.fields"));
        if board.can_edit() {
            main.append(Some(&gettext("A_utomations…")), Some("board.automations"));
        }
        main.append(Some(&gettext("_Archived Items")), Some("board.archived"));
        if board.can_edit() {
            main.append(Some(&gettext("_Deleted Cards")), Some("board.deleted"));
        }
        main.append(Some(&gettext("S_tatistics")), Some("board.stats"));
        menu.append_section(None, &main);
        let buttons = self.buttons.borrow();
        if !buttons.is_empty() {
            let section = gio::Menu::new();
            for (id, name) in buttons.iter() {
                let item = gio::MenuItem::new(Some(&name.replace('_', "__")), None);
                item.set_action_and_target_value(Some("board.press"), Some(&id.to_variant()));
                section.append_item(&item);
            }
            menu.append_section(Some(&gettext("Buttons")), &section);
        }
        let copy = gio::Menu::new();
        if board.is_template {
            copy.append(Some(&gettext("_New Board From Template…")), Some("board.copy"));
            if board.is_admin() {
                copy.append(Some(&gettext("_Stop Using as Template")), Some("board.stop-template"));
            }
        } else {
            copy.append(Some(&gettext("_Copy Board…")), Some("board.copy"));
        }
        // Como en el servidor: solo miembros y administradores
        if board.can_edit() {
            copy.append(Some(&gettext("_Export…")), Some("board.export"));
        }
        menu.append_section(None, &copy);
        let report = gio::Menu::new();
        report.append(Some(&gettext("_Report…")), Some("board.report"));
        menu.append_section(None, &report);
        if board.is_admin() {
            let danger = gio::Menu::new();
            danger.append(Some(&gettext("_Delete Board…")), Some("board.delete"));
            menu.append_section(None, &danger);
        }
        menu
    }

    fn refresh_header(&self) {
        let (board, workspace) = {
            let r = self.session.replica();
            let board = r.boards.get(&self.board_id).cloned();
            let workspace = board.as_ref().and_then(|b| r.workspaces.get(&b.workspace_id)).map(|w| w.name.clone());
            (board, workspace)
        };
        let Some(board) = board else { return };
        self.title.set_title(&board.name);
        // Una plantilla se distingue de los tableros también al abrirla
        let workspace = workspace.unwrap_or_default();
        self.title.set_subtitle(&if board.is_template {
            fill(&gettext("Template · {workspace}"), &[("workspace", &workspace)])
        } else {
            workspace
        });
        self.updating_star.set(true);
        self.star.set_active(board.starred);
        self.updating_star.set(false);
        self.star.set_icon_name(if board.starred { "starred-symbolic" } else { "non-starred-symbolic" });
        self.star.set_tooltip_text(Some(&if board.starred { gettext("Unstar Board") } else { gettext("Star Board") }));
        let menu_key =
            format!("{}|{}|{}|{:?}", board.is_admin(), board.can_edit(), board.is_template, self.buttons.borrow());
        if *self.menu_key.borrow() != menu_key {
            self.menu.set_menu_model(Some(&self.board_menu(&board)));
            self.menu.set_active(false);
            self.menu_key.replace(menu_key);
        }
        let class = background_class(&self.session, &self.board_id, &board.background);
        let previous = self.background.replace(class.clone());
        if previous != class {
            if !previous.is_empty() {
                self.scroller.remove_css_class(&previous);
            }
            self.scroller.add_css_class(&class);
        }
        self.can_edit.set(board.can_edit());
        self.add_list.set_visible(board.can_edit());
        self.template_banner.set_revealed(board.is_template && board.closed_at.is_none());
    }

    /// Avatares de quienes ven el tablero ahora (sin contarse), con conexión.
    fn refresh_viewers(&self) {
        while let Some(child) = self.viewers.first_child() {
            self.viewers.remove(&child);
        }
        let viewers = self.session.viewers(&self.board_id);
        self.viewers.set_visible(!viewers.is_empty());
        if viewers.is_empty() {
            return;
        }
        const SHOWN: usize = 4;
        for viewer in viewers.iter().take(SHOWN) {
            let user = UserSummary {
                id: viewer.user_id.clone(),
                name: viewer.name.clone(),
                username: String::new(),
                avatar_url: viewer.avatar_url.clone(),
            };
            self.viewers.append(&crate::widgets::common::avatar(&self.session, &user, 24));
        }
        if viewers.len() > SHOWN {
            let more = gtk::Label::new(Some(&format!("+{}", viewers.len() - SHOWN)));
            more.add_css_class("caption");
            more.add_css_class("dimmed");
            more.set_margin_start(9);
            self.viewers.append(&more);
        }
        let names = viewers.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", ");
        let n = u32::try_from(viewers.len()).unwrap_or(u32::MAX);
        let text = fill(&ngettext("Also viewing: {names}", "Also viewing: {names}", n), &[("names", &names)]);
        self.viewers.set_tooltip_text(Some(&text));
        self.viewers.update_property(&[gtk::accessible::Property::Label(&text)]);
    }

    /// Pide los botones de tablero (con conexión, para quien puede editarlo) y rehace el menú.
    fn load_buttons(self: &Rc<Self>) {
        let can_edit =
            self.session.replica().boards.get(&self.board_id).is_some_and(|b| b.can_edit() && b.closed_at.is_none());
        if !can_edit || self.session.connection() != crate::session::Connection::Online {
            return;
        }
        let (weak, api, board) = (Rc::downgrade(self), self.session.api(), self.board_id.clone());
        glib::spawn_future_local(async move {
            let Ok(rules) = crate::runtime::run(async move { api.automations(&board).await }).await else { return };
            let Some(view) = weak.upgrade() else { return };
            // Solo id y nombre: si cambia otra cosa (su última ejecución) no se rehace el menú, que
            // se cerraría si está abierto
            let buttons: Vec<(Id, String)> =
                rules.into_iter().filter(|r| r.button() == Some(ButtonScope::Board)).map(|r| (r.id, r.name)).collect();
            if *view.buttons.borrow() != buttons {
                *view.buttons.borrow_mut() = buttons;
                view.refresh_header();
            }
        });
    }

    // ---- Filtro del tablero ------------------------------------------------------------------

    /// Términos de los accesos rápidos, en el idioma de la interfaz (la búsqueda entiende los dos).
    fn mine_token() -> String {
        format!("{}:{}", pgettext("search key", "member"), pgettext("search value", "me"))
    }

    fn overdue_token() -> String {
        format!("{}:{}", pgettext("search key", "due"), pgettext("search value", "overdue"))
    }

    fn label_token_of(label: &Label) -> String {
        label_token(&pgettext("search key", "label"), label.name.as_deref(), &label.color)
    }

    /// Texto del filtro, si hay alguno que aplicar.
    fn filter_text(&self) -> Option<String> {
        if !self.filter_bar.is_search_mode() || self.is_table() {
            return None;
        }
        let text = self.filter.text().to_string();
        (!SearchQuery::parse(&text).is_empty()).then_some(text)
    }

    fn setup_filter(self: &Rc<Self>) {
        // El filtro que tenía este tablero en este equipo
        let saved: HashMap<String, String> = settings().get("board-filters");
        if let Some(text) = saved.get(&self.board_id).filter(|t| !t.trim().is_empty()) {
            self.filter.set_text(text);
            self.filter_bar.set_search_mode(true);
        }
        self.sync_quick_filters();

        let weak = Rc::downgrade(self);
        self.filter.connect_search_changed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.remember_filter();
                view.sync_quick_filters();
                view.refresh();
            }
        });
        // Cerrar la barra (Escape o su botón) quita el filtro
        let weak = Rc::downgrade(self);
        self.filter_bar.connect_search_mode_enabled_notify(move |bar| {
            let Some(view) = weak.upgrade() else { return };
            if bar.is_search_mode() {
                view.filter.grab_focus();
            } else if !view.filter.text().is_empty() {
                view.filter.set_text("");
            } else {
                view.refresh();
            }
        });
        for (button, token) in [
            (&self.quick_mine, Self::mine_token as fn() -> String),
            (&self.quick_overdue, Self::overdue_token as fn() -> String),
        ] {
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                let Some(view) = weak.upgrade() else { return };
                if view.syncing_filter.get() {
                    return;
                }
                let token = token();
                if has_token(&view.filter.text(), &token) != button.is_active() {
                    view.filter.set_text(&toggle_token(&view.filter.text(), &token));
                }
            });
        }
        // Etiquetas: la lista se rehace al abrirla (con las del tablero en ese momento)
        let popover = gtk::Popover::new();
        self.quick_labels.set_popover(Some(&popover));
        let weak = Rc::downgrade(self);
        popover.connect_show(move |popover| {
            if let Some(view) = weak.upgrade() {
                popover.set_child(Some(&view.labels_filter_list()));
            }
        });
    }

    /// Casillas de las etiquetas del tablero, marcadas si están en el filtro.
    fn labels_filter_list(self: &Rc<Self>) -> gtk::Widget {
        let labels = self.session.replica().labels_of(&self.board_id);
        if labels.is_empty() {
            return gtk::Label::builder()
                .label(gettext("This board has no labels"))
                .css_classes(["dimmed"])
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .build()
                .upcast();
        }
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let text = self.filter.text();
        for label in labels {
            let token = Self::label_token_of(&label);
            let check = gtk::CheckButton::builder().active(has_token(&text, &token)).build();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let dot = gtk::Box::builder().width_request(12).height_request(12).valign(gtk::Align::Center).build();
            dot.add_css_class(&crate::widgets::common::label_class(&label.color));
            dot.add_css_class("label-dot");
            content.append(&dot);
            content.append(&gtk::Label::new(Some(&label_name(&label))));
            check.set_child(Some(&content));
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                let Some(view) = weak.upgrade() else { return };
                if has_token(&view.filter.text(), &token) != check.is_active() {
                    view.filter.set_text(&toggle_token(&view.filter.text(), &token));
                }
            });
            list.append(&check);
        }
        list.upcast()
    }

    /// Los accesos rápidos reflejan lo que dice el texto del filtro.
    fn sync_quick_filters(&self) {
        self.syncing_filter.set(true);
        let text = self.filter.text();
        self.quick_mine.set_active(has_token(&text, &Self::mine_token()));
        self.quick_overdue.set_active(has_token(&text, &Self::overdue_token()));
        let labels = self.session.replica().labels_of(&self.board_id);
        let with_label = labels.iter().any(|l| has_token(&text, &Self::label_token_of(l)));
        if with_label {
            self.quick_labels.add_css_class("accent");
        } else {
            self.quick_labels.remove_css_class("accent");
        }
        self.syncing_filter.set(false);
        let active = self.filter_text().is_some();
        self.filter_button.set_tooltip_text(Some(&if active {
            gettext("Filter Cards (active)")
        } else {
            gettext("Filter Cards")
        }));
        if active {
            self.filter_button.add_css_class("accent");
        } else {
            self.filter_button.remove_css_class("accent");
        }
    }

    /// Guarda el filtro de este tablero en este equipo (vacío: se olvida).
    fn remember_filter(&self) {
        let s = settings();
        let mut saved: HashMap<String, String> = s.get("board-filters");
        let text = self.filter.text().trim().to_owned();
        if text.is_empty() {
            if saved.remove(&self.board_id).is_none() {
                return;
            }
        } else {
            saved.insert(self.board_id.clone(), text.chars().take(200).collect());
            if saved.len() > MAX_REMEMBERED {
                let other = saved.keys().find(|k| **k != self.board_id).cloned();
                if let Some(other) = other {
                    saved.remove(&other);
                }
            }
        }
        let _ = s.set("board-filters", &saved);
    }

    /// Ctrl+F: en columnas abre el filtro (y lo enfoca); en tabla, su propio filtro.
    pub fn find(&self) {
        if self.is_table() {
            if let Some(table) = self.table.borrow().as_ref() {
                table.focus_filter();
            }
            return;
        }
        self.filter_bar.set_search_mode(true);
        self.filter.grab_focus();
    }

    // ---- Listas plegadas ----------------------------------------------------------------------

    fn toggle_collapsed(self: &Rc<Self>, list_id: &str) {
        {
            let mut collapsed = self.collapsed.borrow_mut();
            if !collapsed.remove(list_id) {
                collapsed.insert(list_id.to_owned());
            }
        }
        // Las demás ventanas o tableros pueden haber plegado otras: se parte de lo guardado
        let s = settings();
        let mut saved: Vec<String> = s.strv("collapsed-lists").iter().map(|v| v.to_string()).collect();
        saved.retain(|id| id != list_id);
        if self.collapsed.borrow().contains(list_id) {
            saved.push(list_id.to_owned());
        }
        if saved.len() > MAX_REMEMBERED {
            saved.drain(..saved.len() - MAX_REMEMBERED);
        }
        let _ = s.set_strv("collapsed-lists", saved.iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(column) = self.columns.borrow().iter().find(|c| c.list_id == list_id) {
            column.signature.borrow_mut().clear();
        }
        self.refresh();
    }

    // ---- Tablero o tabla ---------------------------------------------------------------------

    fn is_table(&self) -> bool {
        self.mode.active_name().as_deref() == Some("table")
    }

    /// Muestra las columnas o la tabla (creándola la primera vez), si el tablero está descargado.
    fn show_mode(self: &Rc<Self>) {
        // El filtro de columnas no se aplica a la tabla, que tiene el suyo
        let table = self.is_table();
        self.filter_button.set_visible(!table);
        self.filter_bar.set_visible(!table);
        if !self.session.replica().loaded_boards.contains(&self.board_id) {
            return;
        }
        if !self.is_table() {
            self.stack.set_visible_child_name("board");
            self.refresh();
            return;
        }
        if self.table.borrow().is_none() {
            let table = crate::widgets::table_view::TableView::new(&self.session, &self.board_id);
            self.stack.add_named(&table.widget, Some("table"));
            self.table.replace(Some(table));
        }
        self.stack.set_visible_child_name("table");
    }

    // ---- Refresco -----------------------------------------------------------------------------

    pub fn refresh(self: &Rc<Self>) {
        if self.dragging.get() {
            self.refresh_pending.set(true);
            return;
        }
        let exists = self.session.replica().boards.contains_key(&self.board_id);
        if !exists {
            self.stack.set_visible_child_name("gone");
            return;
        }
        self.refresh_header();
        if !self.session.replica().loaded_boards.contains(&self.board_id) {
            return;
        }
        if self.is_table() {
            self.show_mode();
            return;
        }
        self.stack.set_visible_child_name("board");
        let started = std::time::Instant::now();

        let (lists, cards_by_list, labels, members, fields, watches, show_names, show_covers, originals) = {
            let r = self.session.replica();
            let lists = r.lists_of(&self.board_id);
            let cards_by_list: HashMap<Id, Vec<Card>> =
                lists.iter().map(|l| (l.id.clone(), r.cards_of_list(&l.id))).collect();
            let labels: HashMap<Id, Label> =
                r.labels_of(&self.board_id).into_iter().map(|l| (l.id.clone(), l)).collect();
            let members: HashMap<Id, UserSummary> =
                r.members_of(&self.board_id).into_iter().map(|m| (m.user.id.clone(), m.user)).collect();
            let watches = r.watches.clone();
            let show_names = r.me.as_ref().is_some_and(|m| m.colorblind_mode);
            // Ajuste del tablero «Mostrar portadas» (activado si no se ha tocado)
            let show_covers = r
                .boards
                .get(&self.board_id)
                .and_then(|b| b.settings.get("show_covers"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true);
            let fields = r.fields_of(&self.board_id);
            // Las espejo se pintan con su original: su estado entra en la firma de la columna
            let originals: HashMap<Id, Option<Card>> = cards_by_list
                .values()
                .flatten()
                .filter_map(|c| c.mirror_of_id.clone().map(|id| (id, r.mirror_original(c).cloned())))
                .collect();
            (lists, cards_by_list, labels, members, fields, watches, show_names, show_covers, originals)
        };
        *self.mirrored.borrow_mut() = originals.keys().cloned().collect();
        // Lo que comparten todas las tarjetas (etiquetas, miembros, modo daltónicos), en orden estable
        let mut label_list: Vec<&Label> = labels.values().collect();
        label_list.sort_by(|a, b| a.id.cmp(&b.id));
        let mut member_list: Vec<&UserSummary> = members.values().collect();
        member_list.sort_by(|a, b| a.id.cmp(&b.id));
        let mut original_list: Vec<(&Id, &Option<Card>)> = originals.iter().collect();
        original_list.sort_by(|a, b| a.0.cmp(b.0));
        let context_signature = format!(
            "{}|{}|{}|{}|{show_names}|{show_covers}",
            serde_json::to_string(&label_list).unwrap_or_default(),
            serde_json::to_string(&member_list).unwrap_or_default(),
            serde_json::to_string(&fields).unwrap_or_default(),
            serde_json::to_string(&original_list).unwrap_or_default()
        );

        let filter = self.filter_text();
        let now = now();
        let mut existing: HashMap<Id, Rc<Column>> =
            self.columns.take().into_iter().map(|c| (c.list_id.clone(), c)).collect();
        let mut columns = Vec::new();
        let mut previous: Option<gtk::Widget> = None;
        for (index, list) in lists.iter().enumerate() {
            let column = existing.remove(&list.id).unwrap_or_else(|| self.new_column(list));
            if column.clamp.parent().is_none() {
                self.columns_box.insert_child_after(&column.clamp, previous.as_ref());
            } else {
                self.columns_box.reorder_child_after(&column.clamp, previous.as_ref());
            }
            previous = Some(column.clamp.clone().upcast());
            let all = cards_by_list.get(&list.id).cloned().unwrap_or_default();
            let total = all.len();
            let cards = match &filter {
                Some(text) => filter_cards(&self.session.replica(), text, all, &now),
                None => all,
            };
            let ctx = TileContext {
                session: &self.session,
                labels: &labels,
                members: &members,
                fields: &fields,
                show_label_names: show_names,
                watching: false,
                show_covers,
            };
            let place = ColumnPlace { index, lists: lists.len(), total, filtering: filter.is_some() };
            self.update_column(&column, list, cards, &ctx, &watches, &context_signature, place);
            columns.push(column);
        }
        for (_, column) in existing {
            self.columns_box.remove(&column.clamp);
        }
        tracing::debug!(board = %self.board_id, ms = started.elapsed().as_millis(), "tablero pintado");
        self.columns_box.reorder_child_after(&self.add_list, previous.as_ref());
        *self.columns.borrow_mut() = columns;

        if let Some(card_id) = self.focus_card.take() {
            self.focus_row(&card_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_column(
        self: &Rc<Self>,
        column: &Rc<Column>,
        list: &BoardList,
        cards: Vec<Card>,
        ctx: &TileContext<'_>,
        watches: &HashSet<Id>,
        context_signature: &str,
        place: ColumnPlace,
    ) {
        if !column.title.is_editing() && column.title.text() != list.name {
            column.title.set_text(&list.name);
        }
        column.widget.update_property(&[gtk::accessible::Property::Label(&list.name)]);
        let (count, tooltip, over) = count_text(cards.len(), place.total, place.filtering, list.card_limit);
        for label in [&column.count, &column.strip_count] {
            label.set_label(&count);
            label.set_tooltip_text(Some(&tooltip));
            label.update_property(&[gtk::accessible::Property::Label(&tooltip)]);
            if over {
                label.add_css_class("warning");
            } else {
                label.remove_css_class("warning");
            }
        }
        if over {
            column.widget.add_css_class("over-limit");
        } else {
            column.widget.remove_css_class("over-limit");
        }
        // Sumas de los campos de número, de las tarjetas que se ven
        // Sin tarjetas a la vista no hay nada que sumar
        let (sums_text, sums_tooltip) =
            if cards.is_empty() { Default::default() } else { sums_text(&cards, ctx.fields) };
        column.sums.set_visible(!sums_text.is_empty());
        column.sums.set_label(&sums_text);
        column.sums.set_tooltip_text(Some(&sums_tooltip));
        column.sums.update_property(&[gtk::accessible::Property::Label(&sums_tooltip)]);

        let collapsed = self.collapsed.borrow().contains(&list.id);
        column.collapsed.set(collapsed);
        column.full.set_visible(!collapsed);
        column.strip.set_visible(collapsed);
        column.widget.set_size_request(if collapsed { COLLAPSED_WIDTH } else { COLUMN_WIDTH }, -1);
        if collapsed {
            column.widget.add_css_class("collapsed");
        } else {
            column.widget.remove_css_class("collapsed");
        }
        column.strip_name.set_text(&list.name);
        column.strip.set_tooltip_text(Some(&fill(&gettext("Expand “{list}”"), &[("list", &list.name)])));
        column.strip.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("Expand “{list}”, {count}"),
            &[("list", &list.name), ("count", &tooltip)],
        ))]);
        let menu = ColumnMenu {
            index: place.index,
            lists: place.lists,
            can_edit: self.can_edit.get(),
            collapsed,
            cards: place.total,
            limit: list.card_limit.is_some(),
        };
        let menu_key = format!("{menu:?}");
        if *column.menu_key.borrow() != menu_key {
            column.menu.set_menu_model(Some(&column_menu(&menu)));
            // Si se cambia mientras se cierra (la acción elegida mueve la lista), el botón se
            // quedaría como abierto y el siguiente clic no lo abriría
            column.menu.set_active(false);
            column.menu_key.replace(menu_key);
        }
        column.composer.stack.set_visible(self.can_edit.get());
        column.title.set_editable(self.can_edit.get());

        let signature = format!(
            "{}|{}|{}|{}|{collapsed}",
            serde_json::to_string(&cards).unwrap_or_default(),
            cards.iter().map(|c| watches.contains(&c.id)).map(|w| if w { '1' } else { '0' }).collect::<String>(),
            context_signature,
            self.can_edit.get()
        );
        if *column.signature.borrow() == signature {
            return;
        }
        *column.signature.borrow_mut() = signature;
        column.listbox.remove_all();
        for card in &cards {
            let ctx = TileContext { watching: watches.contains(&card.id), ..*ctx };
            let row = self.card_row(column, card, &ctx);
            column.listbox.append(&row);
        }
        *column.cards.borrow_mut() = cards;
    }

    fn new_column(self: &Rc<Self>, list: &BoardList) -> Rc<Column> {
        let widget =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).valign(gtk::Align::Start).build();
        widget.set_size_request(COLUMN_WIDTH, -1);
        widget.set_hexpand(false);
        // Ancho fijo: ni el título editable ni el contenido de las tarjetas ensanchan la columna
        let clamp = adw::Clamp::builder()
            .maximum_size(COLUMN_WIDTH)
            .tightening_threshold(COLUMN_WIDTH)
            .valign(gtk::Align::Start)
            .hexpand(false)
            .child(&widget)
            .build();
        widget.add_css_class("board-column");
        widget.update_property(&[gtk::accessible::Property::Label(&list.name)]);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("column-header");
        let title = gtk::EditableLabel::builder().text(&list.name).hexpand(true).build();
        // Un nombre largo se parte en líneas en vez de ensanchar la columna
        crate::widgets::common::wrap_editable_label(&title);
        crate::widgets::common::edit_on_release(&title);
        title.add_css_class("heading");
        crate::widgets::common::label_editable(&title, &gettext("List name"));
        let count = gtk::Label::new(None);
        count.add_css_class("dimmed");
        count.add_css_class("column-count");
        let sums = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .visible(false)
            .css_classes(["caption", "dimmed", "column-sums", "numeric"])
            .build();
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("List Menu"))
            .css_classes(["flat"])
            .build();
        header.append(&title);
        header.append(&count);
        header.append(&menu);

        let listbox = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        listbox.add_css_class("cards");
        listbox.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("Cards in {list}"),
            &[("list", &list.name)],
        ))]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&listbox)
            .build();

        let weak = Rc::downgrade(self);
        let list_id = list.id.clone();
        let composer = Composer::new(&gettext("Add a Card"), &gettext("Card title"), move |title| {
            if let Some(view) = weak.upgrade() {
                let place = Place::List(list_id.clone());
                view.focus_card.replace(None);
                let id = view.session.apply(|r| r.create_card(&place, &title, None));
                view.scroll_column_to_end(&list_id);
                view.warn_if_filtered(&id);
            }
        });
        composer.stack.set_margin_start(6);
        composer.stack.set_margin_end(6);
        composer.stack.set_margin_bottom(6);

        let full = gtk::Box::new(gtk::Orientation::Vertical, 6);
        full.append(&header);
        full.append(&sums);
        full.append(&scroller);
        full.append(&composer.stack);
        widget.append(&full);

        // Plegada: el contador arriba y el nombre en vertical; al pulsarla se despliega
        let strip_name = VerticalLabel::new(&list.name);
        strip_name.add_css_class("heading");
        let strip_count = gtk::Label::builder().css_classes(["dimmed", "column-count", "caption"]).build();
        let strip_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        strip_box.append(&strip_count);
        strip_box.append(&strip_name);
        let strip = gtk::Button::builder()
            .child(&strip_box)
            .css_classes(["flat", "column-strip"])
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        widget.append(&strip);

        let column = Rc::new(Column {
            list_id: list.id.clone(),
            clamp,
            widget,
            full,
            strip,
            strip_name,
            strip_count,
            title,
            count,
            sums,
            listbox,
            composer,
            menu,
            signature: RefCell::new(String::new()),
            menu_key: RefCell::new(String::new()),
            cards: RefCell::new(Vec::new()),
            collapsed: Cell::new(false),
        });
        let (weak, list_id) = (Rc::downgrade(self), list.id.clone());
        column.strip.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.toggle_collapsed(&list_id);
            }
        });

        // Renombrar al terminar de editar el título
        let weak = Rc::downgrade(self);
        let list_id = list.id.clone();
        column.title.connect_editing_notify(move |label| {
            if label.is_editing() {
                return;
            }
            let Some(view) = weak.upgrade() else { return };
            let name = label.text().trim().to_owned();
            let current = view.session.replica().lists.get(&list_id).map(|l| l.name.clone());
            match current {
                Some(current) if name.is_empty() => label.set_text(&current),
                Some(current) if current != name => view.session.apply(|r| r.update_list(&list_id, Some(&name), None)),
                _ => {}
            }
        });

        let weak = Rc::downgrade(self);
        let list_id = list.id.clone();
        column.listbox.connect_row_activated(move |_, row| {
            let Some(view) = weak.upgrade() else { return };
            let card = view.card_at(&list_id, row.index());
            if let Some(card) = card {
                card_dialog::present(&view.session, &card.id, &view.widget);
            }
        });

        self.setup_column_actions(&column);
        self.setup_drop_target(&column);
        self.setup_list_drag(&column, &header);
        self.setup_list_drag(&column, &column.strip);
        column
    }

    fn setup_column_actions(self: &Rc<Self>, column: &Rc<Column>) {
        let group = gio::SimpleActionGroup::new();
        let entries: [ColumnAction; 9] = [
            ("add-card", |v, c| {
                if c.collapsed.get() {
                    v.toggle_collapsed(&c.list_id);
                }
                c.composer.open();
            }),
            ("collapse", |v, c| v.toggle_collapsed(&c.list_id)),
            ("move-all", |v, c| list_actions::move_all(&v.session, &c.list_id, &v.widget)),
            ("archive-all", |v, c| list_actions::archive_all(&v.session, &c.list_id, &v.widget)),
            ("copy", |v, c| list_actions::copy(&v.session, &c.list_id, &v.widget)),
            ("limit", |v, c| list_actions::set_limit(&v.session, &c.list_id, &v.widget)),
            ("move-left", |v, c| v.move_list(&c.list_id, -1)),
            ("move-right", |v, c| v.move_list(&c.list_id, 1)),
            ("archive", |v, c| {
                let list = c.list_id.clone();
                v.session.apply(|r| r.archive_list(&list, true));
                let session = v.session.downgrade();
                toast_with_undo(&gettext("List archived"), move || {
                    if let Some(session) = session.upgrade() {
                        session.apply(|r| r.archive_list(&list, false));
                    }
                });
            }),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, None);
            let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
            action.connect_activate(move |_, _| {
                if let (Some(view), Some(column)) = (weak.upgrade(), column_weak.upgrade()) {
                    handler(&view, &column);
                }
            });
            group.add_action(&action);
        }
        // Ordenar: el parámetro es el criterio
        let sort = gio::SimpleAction::new("sort", Some(glib::VariantTy::STRING));
        let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
        sort.connect_activate(move |_, parameter| {
            let by = parameter.and_then(glib::Variant::get::<String>).and_then(|k| SortBy::from_key(&k));
            if let (Some(view), Some(column), Some(by)) = (weak.upgrade(), column_weak.upgrade(), by) {
                list_actions::sort(&view.session, &column.list_id, by);
            }
        });
        group.add_action(&sort);
        column.widget.insert_action_group("list", Some(&group));
    }

    /// Una tarjeta recién creada que el filtro no deja ver: se avisa para que no parezca perdida.
    fn warn_if_filtered(&self, card_id: &str) {
        let Some(text) = self.filter_text() else { return };
        let hidden = {
            let r = self.session.replica();
            r.cards.get(card_id).is_some_and(|c| filter_cards(&r, &text, vec![c.clone()], &now()).is_empty())
        };
        if hidden {
            toast(&gettext("Card added. The filter hides it."));
        }
    }

    fn move_list(&self, list_id: &str, delta: isize) {
        let index = self.session.replica().lists_of(&self.board_id).iter().position(|l| l.id == list_id);
        if let Some(index) = index {
            self.move_list_to(list_id, index.saturating_add_signed(delta));
        }
    }

    /// Deja una lista en el puesto `target` (contado sin ella).
    fn move_list_to(&self, list_id: &str, target: usize) {
        let lists = self.session.replica().lists_of(&self.board_id);
        if target >= lists.len() || lists.iter().position(|l| l.id == list_id).is_none_or(|index| index == target) {
            return;
        }
        let others: Vec<&BoardList> = lists.iter().filter(|l| l.id != list_id).collect();
        let prev = target.checked_sub(1).and_then(|i| others.get(i)).map(|l| l.position.as_str());
        let next = others.get(target).map(|l| l.position.as_str());
        let position = position_between(prev, next);
        self.session.apply(|r| r.update_list(list_id, None, Some(&position)));
    }

    fn card_at(&self, list_id: &str, index: i32) -> Option<Card> {
        let columns = self.columns.borrow();
        let column = columns.iter().find(|c| c.list_id == list_id)?;
        let cards = column.cards.borrow();
        usize::try_from(index).ok().and_then(|i| cards.get(i)).cloned()
    }

    fn scroll_column_to_end(&self, list_id: &str) {
        let columns = self.columns.borrow();
        if let Some(column) = columns.iter().find(|c| c.list_id == list_id)
            && let Some(scroller) =
                column.listbox.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>()
        {
            let adjustment = scroller.vadjustment();
            glib::idle_add_local_once(move || adjustment.set_value(adjustment.upper()));
        }
    }

    fn focus_row(&self, card_id: &str) {
        for column in self.columns.borrow().iter() {
            let index = column.cards.borrow().iter().position(|c| c.id == card_id);
            if let Some(index) = index.and_then(|i| i32::try_from(i).ok())
                && let Some(row) = column.listbox.row_at_index(index)
            {
                row.grab_focus();
                return;
            }
        }
    }

    // ---- Tarjetas -------------------------------------------------------------------------------

    fn card_row(self: &Rc<Self>, column: &Rc<Column>, card: &Card, ctx: &TileContext<'_>) -> gtk::ListBoxRow {
        let (tile, summary) = card_tile(card, ctx);
        let row = gtk::ListBoxRow::builder().child(&tile).activatable(true).build();
        row.update_property(&[gtk::accessible::Property::Label(&summary)]);

        let group = gio::SimpleActionGroup::new();
        let completed = card.is_completed();
        let entries: [CardAction; 4] = [
            ("open", Box::new(|v, id| card_dialog::present(&v.session, id, &v.widget))),
            ("move", Box::new(|v, id| dialogs::move_card(&v.session, id, &v.widget))),
            ("complete", Box::new(move |v, id| v.session.apply(|r| r.complete_card(id, !completed)))),
            ("archive", Box::new(|v, id| archive_with_undo(&v.session, id))),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            let id = card.id.clone();
            action.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    handler(&view, &id);
                }
            });
            group.add_action(&action);
        }
        row.insert_action_group("card", Some(&group));
        for name in ["move", "complete", "archive"] {
            if let Some(action) = group.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(self.can_edit.get());
            }
        }

        // Menú contextual (botón derecho, tecla Menú o Mayús+F10)
        let menu = card_menu(card.is_completed());
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let menu_clone = menu.clone();
        click.connect_pressed(move |gesture, _, x, y| {
            if let Some(widget) = gesture.widget() {
                popup_menu(&widget, &menu_clone, Some((x, y)));
            }
        });
        row.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        let id = card.id.clone();
        let list_id = column.list_id.clone();
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
            let menu_key =
                key == gdk::Key::Menu || (key == gdk::Key::F10 && modifiers.contains(gdk::ModifierType::SHIFT_MASK));
            if menu_key {
                if let Some(widget) = controller.widget() {
                    popup_menu(&widget, &menu, None);
                }
                return glib::Propagation::Stop;
            }
            if !modifiers.contains(gdk::ModifierType::ALT_MASK) || !view.can_edit.get() {
                return glib::Propagation::Proceed;
            }
            let moved = match key {
                gdk::Key::Left => view.move_card_by_keyboard(&id, &list_id, -1, 0),
                gdk::Key::Right => view.move_card_by_keyboard(&id, &list_id, 1, 0),
                gdk::Key::Up => view.move_card_by_keyboard(&id, &list_id, 0, -1),
                gdk::Key::Down => view.move_card_by_keyboard(&id, &list_id, 0, 1),
                _ => return glib::Propagation::Proceed,
            };
            if moved { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        row.add_controller(keys);

        if self.can_edit.get() {
            self.setup_drag_source(&row, &tile, &card.id);
            // Ficheros soltados encima de la tarjeta: se le adjuntan
            let (session, id) = (self.session.clone(), card.id.clone());
            attach::file_drop_target(&row, move |files, _, _| attach::upload_files(&session, &id, files, || {}));
        }
        row
    }

    /// Mueve con el teclado: `dx` cambia de lista (misma altura), `dy` sube o baja en la lista.
    fn move_card_by_keyboard(&self, card_id: &str, list_id: &str, dx: isize, dy: isize) -> bool {
        let lists = self.session.replica().lists_of(&self.board_id);
        let Some(list_index) = lists.iter().position(|l| l.id == list_id) else { return false };
        let current = self.session.replica().cards_of_list(list_id);
        let Some(card_index) = current.iter().position(|c| c.id == card_id) else { return false };
        let target_list = list_index.saturating_add_signed(dx);
        if target_list >= lists.len() {
            return false;
        }
        let target_id = lists[target_list].id.clone();
        let others: Vec<Card> =
            self.session.replica().cards_of_list(&target_id).into_iter().filter(|c| c.id != card_id).collect();
        let index = if dx == 0 {
            let index = card_index.saturating_add_signed(dy);
            if index >= current.len() || index == card_index {
                return false;
            }
            index
        } else {
            card_index.min(others.len())
        };
        let prev = index.checked_sub(1).and_then(|i| others.get(i)).map(|c| c.position.as_str());
        let next = others.get(index).map(|c| c.position.as_str());
        let position = position_between(prev, next);
        self.focus_card.replace(Some(card_id.to_owned()));
        self.session.apply(|r| r.move_card(card_id, &Place::List(target_id), &position));
        true
    }

    // ---- Arrastrar y soltar ------------------------------------------------------------------------

    fn setup_drag_source(self: &Rc<Self>, row: &gtk::ListBoxRow, tile: &gtk::Box, card_id: &str) {
        let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        let id = card_id.to_owned();
        source.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&id.to_value())));
        let (weak, tile_weak, row_weak) = (Rc::downgrade(self), tile.downgrade(), row.downgrade());
        source.connect_drag_begin(move |source, _| {
            if let Some(tile) = tile_weak.upgrade() {
                let paintable = gtk::WidgetPaintable::new(Some(&tile));
                source.set_icon(Some(&paintable), tile.width() / 2, 12);
            }
            if let Some(row) = row_weak.upgrade() {
                row.set_opacity(0.4);
            }
            if let Some(view) = weak.upgrade() {
                view.dragging.set(true);
            }
        });
        let (weak, row_weak) = (Rc::downgrade(self), row.downgrade());
        source.connect_drag_end(move |_, _, _| {
            if let Some(row) = row_weak.upgrade() {
                row.set_opacity(1.0);
            }
            if let Some(view) = weak.upgrade() {
                view.dragging.set(false);
                view.scroll_speed.set(0.0);
                if view.refresh_pending.replace(false) {
                    let view = view.clone();
                    glib::idle_add_local_once(move || view.refresh());
                }
            }
        });
        row.add_controller(source);
    }

    /// Arrastrar una lista por su cabecera (o por su franja, si está plegada).
    fn setup_list_drag(self: &Rc<Self>, column: &Rc<Column>, handle: &impl IsA<gtk::Widget>) {
        // También por el nombre de la lista: un clic lo edita y un arrastre mueve la lista
        let source = gtk::DragSource::builder()
            .actions(gdk::DragAction::MOVE)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
        source.connect_prepare(move |source, x, y| {
            let (view, column) = (weak.upgrade()?, column_weak.upgrade()?);
            // Con el nombre en edición, arrastrar selecciona texto
            if !view.can_edit.get() || column.title.is_editing() {
                return None;
            }
            let handle = source.widget()?;
            let hot = handle.compute_point(&column.widget, &gtk::graphene::Point::new(x as f32, y as f32))?;
            let paintable = gtk::WidgetPaintable::new(Some(&column.widget));
            source.set_icon(Some(&paintable), hot.x() as i32, hot.y() as i32);
            Some(gdk::ContentProvider::for_value(&DraggedList(column.list_id.clone()).to_value()))
        });
        let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
        source.connect_drag_begin(move |_, _| {
            if let (Some(view), Some(column)) = (weak.upgrade(), column_weak.upgrade()) {
                column.clamp.set_opacity(0.4);
                view.dragging.set(true);
            }
        });
        let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
        source.connect_drag_end(move |_, _, _| {
            if let Some(column) = column_weak.upgrade() {
                column.clamp.set_opacity(1.0);
            }
            if let Some(view) = weak.upgrade() {
                view.dragging.set(false);
                view.scroll_speed.set(0.0);
                view.refresh_pending.set(false);
                // Siempre: si se ha cancelado, devuelve la lista a su sitio
                glib::idle_add_local_once(move || view.refresh());
            }
        });
        handle.add_controller(source);
    }

    /// Soltar una lista en la fila de listas: mientras se arrastra, se va colocando donde quedaría.
    fn setup_list_drop_target(self: &Rc<Self>) {
        let target = gtk::DropTarget::new(DraggedList::static_type(), gdk::DragAction::MOVE);
        target.set_preload(true);
        let weak = Rc::downgrade(self);
        target.connect_motion(move |target, x, _| {
            if let (Some(view), Some(DraggedList(id))) =
                (weak.upgrade(), target.value().and_then(|v| v.get::<DraggedList>().ok()))
            {
                view.preview_list_move(&id, x);
            }
            gdk::DragAction::MOVE
        });
        let weak = Rc::downgrade(self);
        target.connect_drop(move |_, value, x, _| {
            let (Some(view), Ok(DraggedList(id))) = (weak.upgrade(), value.get::<DraggedList>()) else { return false };
            let Some(index) = view.list_drop_index(&id, x) else { return false };
            view.move_list_to(&id, index);
            true
        });
        // En toda la zona del tablero: a la derecha de la última lista, también se suelta al final
        self.scroller.add_controller(target);
    }

    /// Puesto (contado sin la propia lista) para la coordenada en la zona del tablero. `None` si la
    /// lista es de otro tablero.
    fn list_drop_index(&self, list_id: &str, x: f64) -> Option<usize> {
        let point = self.scroller.compute_point(&self.columns_box, &gtk::graphene::Point::new(x as f32, 0.0))?;
        let columns = self.columns.borrow();
        if !columns.iter().any(|c| c.list_id == list_id) {
            return None;
        }
        let widths: Vec<i32> = columns.iter().filter(|c| c.list_id != list_id).map(|c| c.clamp.width()).collect();
        Some(list_index_at(&widths, self.columns_box.spacing(), f64::from(point.x())))
    }

    fn preview_list_move(&self, list_id: &str, x: f64) {
        let Some(index) = self.list_drop_index(list_id, x) else { return };
        let columns = self.columns.borrow();
        let Some(moving) = columns.iter().find(|c| c.list_id == list_id) else { return };
        let previous = index.checked_sub(1).and_then(|i| columns.iter().filter(|c| c.list_id != list_id).nth(i));
        let previous = previous.map(|c| c.clamp.clone().upcast::<gtk::Widget>());
        if moving.clamp.prev_sibling() != previous {
            self.columns_box.reorder_child_after(&moving.clamp, previous.as_ref());
        }
    }

    /// Soltar en una lista: una tarjeta (se mueve ahí) o ficheros desde Archivos (tarjeta nueva
    /// con el nombre del primero, en ese sitio, y con todos adjuntos).
    fn setup_drop_target(self: &Rc<Self>, column: &Rc<Column>) {
        let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::MOVE | gdk::DragAction::COPY);
        target.set_types(&[gdk::FileList::static_type(), glib::Type::STRING]);
        let column_weak = Rc::downgrade(column);
        target.connect_motion(move |target, x, y| {
            if let Some(column) = column_weak.upgrade() {
                let index = column.drop_index(x, y);
                column.show_indicator(index);
            }
            let files = target.current_drop().is_some_and(|d| d.formats().contains_type(gdk::FileList::static_type()));
            if files { gdk::DragAction::COPY } else { gdk::DragAction::MOVE }
        });
        let column_weak = Rc::downgrade(column);
        target.connect_leave(move |_| {
            if let Some(column) = column_weak.upgrade() {
                column.clear_indicator();
            }
        });
        let (weak, column_weak) = (Rc::downgrade(self), Rc::downgrade(column));
        target.connect_drop(move |_, value, x, y| {
            let (Some(view), Some(column)) = (weak.upgrade(), column_weak.upgrade()) else { return false };
            column.clear_indicator();
            let index = column.drop_index(x, y);
            if let Ok(list) = value.get::<gdk::FileList>() {
                view.drop_files(list.files(), &column, index);
                return true;
            }
            let Ok(card_id) = value.get::<String>() else { return false };
            view.drop_card(&card_id, &column, index);
            true
        });
        column.widget.add_controller(target);
    }

    fn drop_card(&self, card_id: &str, column: &Column, index: usize) {
        let displayed = column.cards.borrow().clone();
        let before = displayed.iter().take(index).filter(|c| c.id != card_id).count();
        let others: Vec<&Card> = displayed.iter().filter(|c| c.id != card_id).collect();
        // Soltar en el mismo sitio no cambia nada
        if let Some(current) = displayed.iter().position(|c| c.id == card_id)
            && current == before
        {
            return;
        }
        let position = self.position_before(&column.list_id, others.get(before).copied(), Some(card_id));
        let list = column.list_id.clone();
        self.focus_card.replace(Some(card_id.to_owned()));
        self.session.apply(|r| r.move_card(card_id, &Place::List(list), &position));
    }

    /// Posición para dejar una tarjeta justo antes de `next` (una de las que se ven) o, sin
    /// ella, al final de la lista. Cuenta con todas las de la lista, también las que el filtro
    /// oculta: si no, la nueva posición podría repetir la de una oculta.
    fn position_before(&self, list_id: &str, next: Option<&Card>, moving: Option<&str>) -> String {
        let all: Vec<Card> = self
            .session
            .replica()
            .cards_of_list(list_id)
            .into_iter()
            .filter(|c| Some(c.id.as_str()) != moving)
            .collect();
        match next.and_then(|n| all.iter().position(|c| c.id == n.id)) {
            Some(at) => {
                let prev = at.checked_sub(1).and_then(|i| all.get(i)).map(|c| c.position.as_str());
                position_between(prev, Some(all[at].position.as_str()))
            }
            None => position_between(all.last().map(|c| c.position.as_str()), None),
        }
    }

    /// Tarjeta nueva en la posición soltada con el nombre del primer fichero (sin extensión);
    /// los ficheros se adjuntan en cuanto el servidor tiene la tarjeta.
    fn drop_files(&self, files: Vec<gtk::gio::File>, column: &Column, index: usize) {
        if files.is_empty() || !self.can_edit.get() {
            return;
        }
        let title = files[0]
            .basename()
            .and_then(|p| p.file_stem().map(|n| n.to_string_lossy().into_owned()))
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| gettext("Files"));
        let displayed = column.cards.borrow().clone();
        let position = self.position_before(&column.list_id, displayed.get(index), None);
        let place = Place::List(column.list_id.clone());
        let id = self.session.apply(|r| r.create_card(&place, &title, Some(position)));
        self.focus_card.replace(Some(id.clone()));
        attach::upload_when_sent(&self.session, &id, files);
    }

    /// Desplaza el tablero al acercar lo que se arrastra a los bordes.
    fn setup_autoscroll(self: &Rc<Self>) {
        let motion = gtk::DropControllerMotion::new();
        let (speed, scroller) = (self.scroll_speed.clone(), self.scroller.downgrade());
        motion.connect_motion(move |_, x, _| {
            let Some(scroller) = scroller.upgrade() else { return };
            let width = f64::from(scroller.width());
            let value = if x < EDGE {
                -(EDGE - x) / 3.0
            } else if x > width - EDGE {
                (x - (width - EDGE)) / 3.0
            } else {
                0.0
            };
            let was_idle = speed.get() == 0.0;
            speed.set(value);
            if was_idle && value != 0.0 {
                let speed = speed.clone();
                scroller.add_tick_callback(move |scroller, _| {
                    let step = speed.get();
                    if step == 0.0 {
                        return glib::ControlFlow::Break;
                    }
                    let adjustment = scroller.hadjustment();
                    adjustment.set_value(adjustment.value() + step);
                    glib::ControlFlow::Continue
                });
            }
        });
        let speed = self.scroll_speed.clone();
        motion.connect_leave(move |_| speed.set(0.0));
        self.scroller.add_controller(motion);
    }
}

impl Column {
    /// Posición de inserción para la coordenada (en la columna) de lo que se arrastra.
    fn drop_index(&self, x: f64, y: f64) -> usize {
        let count = self.cards.borrow().len();
        // Plegada: al final
        if self.collapsed.get() {
            return count;
        }
        let Some(point) = self.widget.compute_point(&self.listbox, &gtk::graphene::Point::new(x as f32, y as f32))
        else {
            return count;
        };
        for index in 0..count {
            let Some(row) = i32::try_from(index).ok().and_then(|i| self.listbox.row_at_index(i)) else { break };
            if let Some(bounds) = row.compute_bounds(&self.listbox)
                && point.y() < bounds.y() + bounds.height() / 2.0
            {
                return index;
            }
        }
        count
    }

    fn show_indicator(&self, index: usize) {
        self.clear_indicator();
        let count = self.cards.borrow().len();
        if count == 0 || self.collapsed.get() {
            self.widget.add_css_class("drop-target-empty");
        } else if index < count {
            if let Some(row) = i32::try_from(index).ok().and_then(|i| self.listbox.row_at_index(i)) {
                row.add_css_class("drop-before");
            }
        } else if let Some(row) = i32::try_from(count - 1).ok().and_then(|i| self.listbox.row_at_index(i)) {
            row.add_css_class("drop-after");
        }
    }

    fn clear_indicator(&self) {
        self.widget.remove_css_class("drop-target-empty");
        let mut child = self.listbox.first_child();
        while let Some(widget) = child {
            widget.remove_css_class("drop-before");
            widget.remove_css_class("drop-after");
            child = widget.next_sibling();
        }
    }
}

/// Una lista que se arrastra por el tablero (las tarjetas viajan como texto, con su id).
#[derive(Debug, Clone, PartialEq, Eq, glib::Boxed)]
#[boxed_type(name = "AedilesDraggedList")]
struct DraggedList(Id);

/// Puesto que corresponde a la coordenada `x` entre listas con esos anchos, sin contar la que se
/// arrastra. Depende solo del puntero, no de dónde está ya el hueco: así no baila al moverse.
fn list_index_at(widths: &[i32], spacing: i32, x: f64) -> usize {
    let mut start = 0.0;
    for (index, width) in widths.iter().enumerate() {
        if x < start + f64::from(*width) / 2.0 {
            return index;
        }
        start += f64::from(width + spacing);
    }
    widths.len()
}

/// Dónde está una lista y cuántas tarjetas tiene (sin filtro).
#[derive(Debug, Clone, Copy)]
struct ColumnPlace {
    index: usize,
    lists: usize,
    total: usize,
    filtering: bool,
}

/// Lo que decide qué ofrece el menú de una lista.
#[derive(Debug, Clone, Copy)]
struct ColumnMenu {
    index: usize,
    lists: usize,
    can_edit: bool,
    collapsed: bool,
    cards: usize,
    limit: bool,
}

/// Contador de la cabecera, su texto completo (lectores de pantalla y descripción emergente) y
/// si pasa del límite: «5», «5 / 3» con límite y «2 de 5» con el filtro.
fn count_text(shown: usize, total: usize, filtering: bool, limit: Option<i64>) -> (String, String, bool) {
    let n = u32::try_from(total).unwrap_or(u32::MAX);
    let over = limit.is_some_and(|limit| i64::try_from(total).unwrap_or(i64::MAX) > limit);
    let (short, mut long) = if filtering {
        (
            fill(&gettext("{shown} of {total}"), &[("shown", &shown.to_string()), ("total", &total.to_string())]),
            fill(
                &ngettext("{shown} of {total} card shown", "{shown} of {total} cards shown", n),
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            ),
        )
    } else {
        (total.to_string(), fill(&ngettext("{n} card", "{n} cards", n), &[("n", &total.to_string())]))
    };
    let short = match limit {
        Some(limit) if !filtering => format!("{short} / {limit}"),
        _ => short,
    };
    if let Some(limit) = limit {
        let pattern = if over { gettext("over the limit of {limit}") } else { gettext("limit {limit}") };
        long = format!("{long} · {}", fill(&pattern, &[("limit", &limit.to_string())]));
    }
    (short, long, over)
}

/// Totales de los campos que se suman, para la cabecera: el texto corto y el completo.
fn sums_text(cards: &[Card], fields: &[CustomField]) -> (String, String) {
    let decimal = custom_fields::decimal_separator();
    let mut short = Vec::new();
    let mut long = Vec::new();
    for (field, total) in sums(cards, fields) {
        let number = format_number(total, decimal);
        let value = match field.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(unit) => fill(&gettext("{total} {unit}"), &[("total", &number), ("unit", unit)]),
            None => number,
        };
        short.push(match field.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(_) => value.clone(),
            None => fill(&gettext("{field}: {total}"), &[("field", &field.name), ("total", &value)]),
        });
        long.push(fill(&gettext("Total of {field}: {total}"), &[("field", &field.name), ("total", &value)]));
    }
    (short.join(" · "), long.join(". "))
}

fn column_menu(m: &ColumnMenu) -> gio::Menu {
    let menu = gio::Menu::new();
    if m.can_edit {
        let add = gio::Menu::new();
        add.append(Some(&gettext("_Add a Card")), Some("list.add-card"));
        menu.append_section(None, &add);
    }
    if m.can_edit && m.cards > 0 {
        let cards = gio::Menu::new();
        if m.cards > 1 {
            let sort = gio::Menu::new();
            for (label, by) in [
                (gettext("_Due Date"), SortBy::Due),
                (gettext("_Name"), SortBy::Name),
                (gettext("_Newest First"), SortBy::Newest),
                (gettext("_Oldest First"), SortBy::Oldest),
            ] {
                let item = gio::MenuItem::new(Some(&label), None);
                item.set_action_and_target_value(Some("list.sort"), Some(&by.key().to_variant()));
                sort.append_item(&item);
            }
            cards.append_submenu(Some(&gettext("_Sort Cards By")), &sort);
        }
        cards.append(Some(&gettext("_Move All Cards…")), Some("list.move-all"));
        cards.append(Some(&gettext("Archive All _Cards…")), Some("list.archive-all"));
        menu.append_section(None, &cards);
    }
    if m.can_edit {
        let list = gio::Menu::new();
        list.append(Some(&gettext("Co_py List…")), Some("list.copy"));
        let limit = if m.limit { gettext("Change Card _Limit…") } else { gettext("Set Card _Limit…") };
        list.append(Some(&limit), Some("list.limit"));
        menu.append_section(None, &list);
        let order = gio::Menu::new();
        if m.index > 0 {
            order.append(Some(&gettext("Move List _Left")), Some("list.move-left"));
        }
        if m.index + 1 < m.lists {
            order.append(Some(&gettext("Move List _Right")), Some("list.move-right"));
        }
        menu.append_section(None, &order);
    }
    // Plegar es de este equipo: también para quien solo puede ver el tablero
    let view = gio::Menu::new();
    view.append(
        Some(&if m.collapsed { gettext("_Expand List") } else { gettext("C_ollapse List") }),
        Some("list.collapse"),
    );
    menu.append_section(None, &view);
    if m.can_edit {
        let archive = gio::Menu::new();
        archive.append(Some(&gettext("A_rchive List")), Some("list.archive"));
        menu.append_section(None, &archive);
    }
    menu
}

fn card_menu(completed: bool) -> gio::Menu {
    let menu = gio::Menu::new();
    let first = gio::Menu::new();
    first.append(Some(&gettext("_Open")), Some("card.open"));
    first.append(Some(&gettext("_Move…")), Some("card.move"));
    menu.append_section(None, &first);
    let second = gio::Menu::new();
    let complete = if completed { gettext("Mark as _Pending") } else { gettext("Mark as _Complete") };
    second.append(Some(&complete), Some("card.complete"));
    second.append(Some(&gettext("_Archive")), Some("card.archive"));
    menu.append_section(None, &second);
    menu
}

/// Abre un menú contextual junto a `widget` (en el puntero o, con teclado, en su centro).
pub fn popup_menu(widget: &gtk::Widget, menu: &gio::Menu, at: Option<(f64, f64)>) {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.set_parent(widget);
    popover.set_has_arrow(at.is_none());
    if let Some((x, y)) = at {
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    }
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        // Se desengancha después de activar la acción elegida
        glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}

/// Archiva una tarjeta con la opción de deshacerlo.
pub fn archive_with_undo(session: &Session, card_id: &str) {
    session.apply(|r| r.archive_card(card_id, true));
    let weak = session.downgrade();
    let id = card_id.to_owned();
    toast_with_undo(&gettext("Card archived"), move || {
        if let Some(session) = weak.upgrade() {
            session.apply(|r| r.archive_card(&id, false));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::list_index_at;

    #[test]
    fn finds_where_a_dragged_list_goes() {
        // Dos listas de 280 y, entre ellas, una plegada de 44, separadas 12
        let widths = [280, 44, 280];
        let at = |x: f64| list_index_at(&widths, 12, x);
        assert_eq!((at(-50.0), at(100.0), at(150.0)), (0, 0, 1));
        assert_eq!((at(300.0), at(320.0)), (1, 2));
        assert_eq!((at(480.0), at(490.0), at(5000.0)), (2, 3, 3));
        assert_eq!(list_index_at(&[], 12, 10.0), 0);
    }
}
