//! Ventana principal: inicio de sesión, barra lateral y contenido (bandeja o tablero) en un
//! `AdwNavigationSplitView` adaptable, avisos con `AdwToastOverlay` y notificaciones.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use aediles_core::replica::Notice;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::application::{apply_theme, settings};
use crate::backgrounds;
use crate::config::APP_ID;
use crate::i18n::notification_text;
use crate::runtime::run;
use crate::secrets::{self, StoredSession};
use crate::session::{Event, Session};
use crate::widgets::board_view::BoardView;
use crate::widgets::common::untrusted_server_message;
use crate::widgets::inbox_view::InboxView;
use crate::widgets::login_page::LoginPage;
use crate::widgets::notifications::NotificationsButton;
use crate::widgets::planner_view::PlannerView;
use crate::widgets::sidebar::{Destination, Sidebar};
use crate::widgets::terms_page::TermsPage;
use crate::widgets::{capture_dialog, card_dialog, dialogs, markdown_editor, preferences, search_dialog};

thread_local! {
    static WINDOW: RefCell<Weak<Window>> = const { RefCell::new(Weak::new()) };
}

fn current() -> Option<Rc<Window>> {
    WINDOW.with(|w| w.borrow().upgrade())
}

/// La sesión abierta, también con la ventana cerrada en segundo plano.
pub fn current_session() -> Option<Session> {
    current()?.session()
}

/// Qué mostrar al llegar desde fuera de la ventana: una notificación, GNOME Shell (resultados
/// de búsqueda) o la captura rápida (acción del lanzador, `--capture` o el atajo global).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Card(String),
    Board(String),
    /// La búsqueda de la aplicación con este texto.
    Search(String),
    /// «Añadir a la bandeja», sin abrir la ventana si no estaba abierta.
    Capture,
}

/// Servidor de la sesión abierta y su versión (para «Acerca de»).
pub fn server_details() -> Option<(String, Option<String>)> {
    let session = current()?.session()?;
    let version = session.config().and_then(|c| c.server_version);
    Some((session.server(), version))
}

/// Aviso breve en la ventana.
/// Abre en el navegador una dirección que da el servidor (términos, cuenta, web): solo http(s),
/// para que no pueda lanzar otros manejadores del sistema (`file:`, `smb:`, `ms-*:`).
pub fn open_web(url: &str, window: Option<&gtk::Window>) {
    let Some(url) = aediles_core::markdown::safe_link(url).filter(|u| u.starts_with("http")) else {
        tracing::warn!("refusing to open a non-web address from the server");
        return;
    };
    gtk::UriLauncher::new(&url).launch(window, gio::Cancellable::NONE, |_| {});
}

pub fn toast(text: &str) {
    // Los avisos interpretan marcado: el texto (mensajes de error, nombres) va escapado
    show_toast(adw::Toast::new(&glib::markup_escape_text(text)));
}

/// Aviso con el botón *Deshacer*.
pub fn toast_with_undo(text: &str, undo: impl Fn() + 'static) {
    let toast = adw::Toast::builder().title(glib::markup_escape_text(text)).button_label(gettext("_Undo")).build();
    toast.connect_button_clicked(move |_| undo());
    show_toast(toast);
}

/// Muestra el aviso sobre el diálogo abierto si tiene su propia capa de avisos (el detalle de
/// la tarjeta); si no, en la ventana. Así no queda tapado ni su *Deshacer* fuera de alcance.
fn show_toast(toast: adw::Toast) {
    let Some(window) = current() else { return };
    let overlay = window.window.visible_dialog().and_then(|d| d.child()).and_downcast::<adw::ToastOverlay>();
    overlay.as_ref().unwrap_or(&window.toasts).add_toast(toast);
}

/// El tablero que se está viendo, si se está viendo uno.
pub fn current_board() -> Option<String> {
    match &*current()?.destination.borrow() {
        Destination::Board(id) => Some(id.clone()),
        _ => None,
    }
}

/// Responde a la invitación de un aviso.
pub fn answer_invitation(invitation_id: &str, accept: bool) {
    if let Some(window) = current() {
        window.answer_invitation(invitation_id, accept);
    }
}

pub fn open_inbox() {
    if let Some(window) = current() {
        window.navigate(Destination::Inbox);
    }
}

pub fn open_board(board_id: &str) {
    if let Some(window) = current() {
        window.navigate(Destination::Board(board_id.to_owned()));
    }
}

/// Abre una tarjeta: muestra su tablero (o la bandeja) y su detalle.
pub fn open_card(card_id: &str) {
    let Some(window) = current() else { return };
    let Some(session) = window.session() else { return };
    let card = session.replica().cards.get(card_id).cloned();
    let Some(card) = card else {
        toast(&gettext("The card is not available"));
        return;
    };
    let destination = match card.board_id {
        Some(board) if !card.inbox => Destination::Board(board),
        _ => Destination::Inbox,
    };
    if *window.destination.borrow() != destination || window.view.borrow().is_none() {
        window.navigate(destination);
    }
    card_dialog::present(&session, card_id, &window.window);
}

/// La API ha rechazado una escritura porque faltan por aceptar los términos de uso: la sesión
/// lo comprueba y, si es así, aparece la pantalla para aceptarlos.
pub fn terms_required() {
    if let Some(session) = current_session() {
        session.terms_required();
    }
}

pub fn sign_out() {
    if let Some(window) = current()
        && let Some(session) = window.session()
    {
        window.explicit_sign_out.set(true);
        glib::spawn_future_local(async move { session.logout().await });
    }
}

type WindowAction = (&'static str, fn(&Rc<Window>));

enum View {
    Inbox(Rc<InboxView>),
    // Solo hay que mantenerla viva mientras se muestra: se actualiza sola con los cambios
    Planner(#[expect(dead_code, reason = "keeps the view alive")] Rc<PlannerView>),
    Board(Rc<BoardView>),
}

struct Main {
    container: adw::BreakpointBin,
    split: adw::NavigationSplitView,
    sidebar: Rc<Sidebar>,
    _notifications: Rc<NotificationsButton>,
    content: adw::NavigationPage,
}

pub struct Window {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    login: Rc<LoginPage>,
    terms: Rc<TermsPage>,
    error_page: adw::StatusPage,
    session: RefCell<Option<Session>>,
    main: RefCell<Option<Main>>,
    view: RefCell<Option<View>>,
    destination: RefCell<Destination>,
    explicit_sign_out: Cell<bool>,
    /// Clases de la ventana teñida con el fondo del tablero abierto (preferencia `tint-window`).
    tint: RefCell<Vec<String>>,
    /// Lo que hay que mostrar cuando la sesión esté lista (se pidió antes de cargarla).
    pending: RefCell<Option<Target>>,
}

impl Window {
    pub fn new(app: &adw::Application) -> Rc<Window> {
        let s = settings();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Aediles")
            .default_width(s.int("window-width"))
            .default_height(s.int("window-height"))
            .maximized(s.boolean("window-maximized"))
            .width_request(360)
            .height_request(294)
            .build();
        if cfg!(debug_assertions) {
            window.add_css_class("devel");
        }

        let loading = adw::StatusPage::builder().title(gettext("Loading…")).build();
        loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
        let loading_view = adw::ToolbarView::new();
        loading_view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        loading_view.set_content(Some(&loading));

        let retry = gtk::Button::builder()
            .label(gettext("_Try Again"))
            .use_underline(true)
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .action_name("win.retry")
            .build();
        let sign_out_button = gtk::Button::builder()
            .label(gettext("_Sign Out"))
            .use_underline(true)
            .css_classes(["pill"])
            .halign(gtk::Align::Center)
            .action_name("win.sign-out")
            .build();
        let error_buttons =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).halign(gtk::Align::Center).build();
        error_buttons.append(&retry);
        error_buttons.append(&sign_out_button);
        let error_page = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title(gettext("Could Not Connect"))
            .child(&error_buttons)
            .build();
        let error_view = adw::ToolbarView::new();
        error_view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        error_view.set_content(Some(&error_page));

        let login = LoginPage::new();
        let terms = TermsPage::new();
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&loading_view, Some("loading"));
        stack.add_named(&login.widget, Some("login"));
        stack.add_named(&error_view, Some("error"));
        stack.add_named(&terms.widget, Some("terms"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        window.set_content(Some(&toasts));

        let this = Rc::new(Window {
            window,
            toasts,
            stack,
            login,
            terms,
            error_page,
            session: RefCell::new(None),
            main: RefCell::new(None),
            view: RefCell::new(None),
            destination: RefCell::new(Destination::Inbox),
            explicit_sign_out: Cell::new(false),
            tint: RefCell::new(Vec::new()),
            pending: RefCell::new(None),
        });
        WINDOW.with(|w| *w.borrow_mut() = Rc::downgrade(&this));
        this.setup_actions();

        let weak = Rc::downgrade(&this);
        this.login.connect_signed_in(move |stored| {
            if let Some(window) = weak.upgrade() {
                let stored_clone = stored.clone();
                glib::spawn_future_local(async move {
                    if let Err(e) =
                        run(async move { secrets::save(Some(stored_clone)).await.map_err(aediles_core::Error::Data) })
                            .await
                    {
                        tracing::warn!("could not store the session in the keyring: {e}");
                        toast(&gettext(
                            "The session could not be saved in the keyring; you will have to sign in again next time",
                        ));
                    }
                });
                window.start_session(&stored, true);
            }
        });

        let weak = Rc::downgrade(&this);
        this.window.connect_close_request(move |window| {
            let s = settings();
            if !window.is_maximized() {
                // El tamaño por defecto (el que fija quien redimensiona), no el asignado: en una
                // ventana con decoración propia no coinciden, y guardar el asignado la estrechaba
                // unos píxeles cada vez que se cerraba
                let (width, height) = window.default_size();
                let _ = s.set_int("window-width", width);
                let _ = s.set_int("window-height", height);
            }
            let _ = s.set_boolean("window-maximized", window.is_maximized());
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            if this.runs_in_background() {
                // En segundo plano la ventana solo se oculta: la sesión sigue con el tiempo
                // real, la sincronización y los avisos (y mantiene viva la aplicación)
                this.hide_to_background();
                return glib::Propagation::Stop;
            }
            this.view.borrow_mut().take();
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(&this);
        settings().connect_changed(Some("run-in-background"), move |s, key| {
            // Al desactivar el segundo plano con la ventana cerrada, la aplicación termina
            if !s.boolean(key)
                && let Some(window) = weak.upgrade()
                && !window.window.is_visible()
            {
                window.release();
            }
        });
        let weak = Rc::downgrade(&this);
        settings().connect_changed(Some("tint-window"), move |_, _| {
            if let Some(window) = weak.upgrade() {
                window.update_tint();
            }
        });
        let weak = Rc::downgrade(&this);
        this.window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let Some(session) = weak.upgrade().and_then(|w| w.session())
            {
                session.sync();
            }
        });

        this.restore();
        this
    }

    /// Muestra la ventana; si estaba en segundo plano, vuelve a construir la vista que tenía.
    pub fn present(self: &Rc<Self>) {
        self.window.present();
        if self.view.borrow().is_none() && self.main.borrow().is_some() {
            let destination = self.destination.borrow().clone();
            self.navigate(destination);
        }
    }

    /// Abre algo pedido desde fuera; si la sesión aún no está lista, cuando lo esté.
    pub fn open(self: &Rc<Self>, target: Target) {
        if target != Target::Capture {
            self.present();
        }
        if self.is_ready() {
            self.show_target(target);
        } else {
            self.pending.replace(Some(target));
            // Lo pedido espera a que se acepten los términos: hay que ver su pantalla
            if self.stack.visible_child_name().as_deref() == Some("terms") {
                self.window.present();
            }
        }
    }

    /// Con la sesión iniciada y la interfaz principal construida (aunque esté oculta).
    fn is_ready(&self) -> bool {
        self.session().is_some()
            && self.main.borrow().is_some()
            && self.stack.visible_child_name().as_deref() == Some("main")
    }

    fn show_target(self: &Rc<Self>, target: Target) {
        let Some(session) = self.session() else { return };
        match target {
            Target::Card(id) => open_card(&id),
            Target::Board(id) => {
                if session.replica().boards.contains_key(&id) {
                    self.navigate(Destination::Board(id));
                } else {
                    toast(&gettext("The board is not available"));
                }
            }
            Target::Search(text) => search_dialog::present_query(&session, &self.window, Some(&text)),
            Target::Capture => {
                // Sobre la ventana si está a la vista; si no, como ventana pequeña aparte
                let parent = self.window.is_visible().then(|| self.window.clone().upcast::<gtk::Widget>());
                let weak = Rc::downgrade(self);
                capture_dialog::present(&session, parent.as_ref(), move || {
                    if let Some(window) = weak.upgrade() {
                        window.after_capture();
                    }
                });
            }
        }
    }

    /// Si al cerrar la ventana la aplicación sigue en segundo plano: con la preferencia
    /// activada y la sesión iniciada.
    fn runs_in_background(&self) -> bool {
        settings().boolean("run-in-background") && self.is_ready()
    }

    /// Oculta la ventana sin cerrar la sesión. Cierra los diálogos y suelta la vista (así deja
    /// de avisar de presencia en el tablero); al volver a mostrarla se construye otra vez.
    fn hide_to_background(&self) {
        for _ in 0..8 {
            let Some(dialog) = self.window.visible_dialog() else { break };
            dialog.force_close();
        }
        self.view.borrow_mut().take();
        if let Some(main) = self.main.borrow().as_ref() {
            main.content.set_child(None::<&gtk::Widget>);
        }
        self.update_tint();
        self.window.set_visible(false);
        glib::spawn_future_local(crate::portals::set_background_status(gettext("Receiving notifications and changes")));
    }

    /// Termina con la ventana (y con ella la sesión): sin otra ventana ni espera pendiente, la
    /// aplicación se cierra. Se usa con la ventana oculta, al salir del segundo plano.
    fn release(&self) {
        let window = self.window.clone();
        glib::idle_add_local_once(move || window.destroy());
    }

    /// Tras «Añadir a la bandeja» con la ventana cerrada y sin segundo plano: espera un poco a
    /// que se envíe (sin conexión queda en la cola guardada) y suelta la aplicación.
    fn after_capture(self: &Rc<Self>) {
        if self.window.is_visible() || self.runs_in_background() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            for _ in 0..20 {
                let Some(window) = weak.upgrade() else { return };
                if window.window.is_visible() || window.runs_in_background() {
                    return;
                }
                let done = window
                    .session()
                    .is_none_or(|s| s.pending() == 0 || s.connection() == crate::session::Connection::Offline);
                if done {
                    break;
                }
                drop(window);
                glib::timeout_future(std::time::Duration::from_millis(500)).await;
            }
            if let Some(window) = weak.upgrade()
                && !window.window.is_visible()
                && !window.runs_in_background()
                && !capture_dialog::is_open()
            {
                window.release();
            }
        });
    }

    /// Sin sesión que mostrar con la ventana oculta: se enseña si alguien esperaba algo (para
    /// iniciar sesión) y, si no, se suelta la aplicación.
    fn hidden_without_session(self: &Rc<Self>) {
        if self.window.is_visible() {
            return;
        }
        if self.pending.borrow().is_some() {
            self.window.present();
        } else {
            self.release();
        }
    }

    fn show_error(self: &Rc<Self>, description: &str) {
        self.error_page.set_description(Some(description));
        self.stack.set_visible_child_name("error");
        self.hidden_without_session();
    }

    fn session(&self) -> Option<Session> {
        self.session.borrow().clone()
    }

    fn setup_actions(self: &Rc<Self>) {
        let entries: [WindowAction; 13] = [
            // Escribiendo en una caja con Markdown, Ctrl+K y Ctrl+I son su enlace y su cursiva
            ("search", |w| {
                if markdown_editor::format_focused(&w.window, "link") {
                    return;
                }
                if let Some(s) = w.session() {
                    search_dialog::present(&s, &w.window);
                }
            }),
            // Ctrl+F: con un tablero a la vista, su filtro; si no, la búsqueda
            ("find", |w| {
                let board = match w.view.borrow().as_ref() {
                    Some(View::Board(board)) => Some(board.clone()),
                    _ => None,
                };
                match board {
                    Some(board) => board.find(),
                    None => {
                        if let Some(s) = w.session() {
                            search_dialog::present(&s, &w.window);
                        }
                    }
                }
            }),
            ("inbox", |w| {
                if markdown_editor::format_focused(&w.window, "italic") {
                    return;
                }
                w.navigate(Destination::Inbox);
                if let Some(View::Inbox(inbox)) = w.view.borrow().as_ref() {
                    inbox.focus_capture();
                }
            }),
            ("new-board", |w| {
                if let Some(s) = w.session() {
                    dialogs::create_board(&s, &w.window);
                }
            }),
            ("import", |w| {
                if let Some(s) = w.session() {
                    crate::widgets::import_dialog::present(&s, &w.window);
                }
            }),
            ("new-workspace", |w| {
                if let Some(s) = w.session() {
                    dialogs::create_workspace(&s, &w.window);
                }
            }),
            ("deleted-boards", |w| {
                if let Some(s) = w.session() {
                    dialogs::deleted_boards(&s, &w.window);
                }
            }),
            ("new-card", |w| {
                let board = match w.view.borrow().as_ref() {
                    Some(View::Board(board)) => Some(board.widget.clone()),
                    _ => None,
                };
                match board {
                    Some(widget) => {
                        let _ = widget.activate_action("board.add-card", None);
                    }
                    None => {
                        w.navigate(Destination::Inbox);
                        if let Some(View::Inbox(inbox)) = w.view.borrow().as_ref() {
                            inbox.focus_capture();
                        }
                    }
                }
            }),
            ("sync", |w| {
                if let Some(s) = w.session() {
                    s.retry_now();
                    toast(&gettext("Synchronizing…"));
                }
            }),
            ("toggle-sidebar", |w| {
                // En pantallas estrechas alterna entre la barra lateral y el contenido
                if let Some(main) = w.main.borrow().as_ref()
                    && main.split.is_collapsed()
                {
                    main.split.set_show_content(!main.split.shows_content());
                }
            }),
            ("preferences", |w| {
                if let Some(s) = w.session() {
                    preferences::present(&s, &w.window);
                }
            }),
            ("retry", |w| w.restore()),
            ("sign-out", |w| {
                glib::spawn_future_local(async {
                    let _ = run(async { secrets::save(None).await.map_err(aediles_core::Error::Data) }).await;
                });
                crate::session::forget_local_data();
                w.show_login(None);
            }),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(window) = weak.upgrade() else { return };
                // Sin aceptar los términos no hay aplicación que usar: ni con los atajos
                if window.stack.visible_child_name().as_deref() == Some("terms")
                    && !matches!(name, "retry" | "sign-out")
                {
                    return;
                }
                handler(&window);
            });
            self.window.add_action(&action);
        }
    }

    // ---- Sesión ---------------------------------------------------------------------------------

    /// Busca la sesión guardada en el llavero.
    fn restore(self: &Rc<Self>) {
        self.stack.set_visible_child_name("loading");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let stored = run(async { secrets::load().await.map_err(aediles_core::Error::Data) }).await;
            let Some(window) = weak.upgrade() else { return };
            match stored {
                Ok(Some(stored)) => window.start_session(&stored, false),
                Ok(None) => window.show_login(None),
                Err(e) => {
                    tracing::warn!("could not read the keyring: {e}");
                    window.show_login(Some(&gettext(
                        "The system keyring is not available, so the session cannot be kept.",
                    )));
                }
            }
        });
    }

    fn show_login(self: &Rc<Self>, error: Option<&str>) {
        self.teardown();
        match error {
            Some(message) => self.login.show_error(message),
            None => self.login.reset(),
        }
        self.stack.set_visible_child_name("login");
        self.hidden_without_session();
    }

    fn teardown(&self) {
        self.terms.clear();
        self.view.borrow_mut().take();
        if let Some(main) = self.main.borrow_mut().take() {
            self.stack.remove(&main.container);
        }
        self.session.borrow_mut().take();
        self.update_tint();
    }

    /// Con la preferencia activada y un tablero abierto, la ventana entera (barra de título y
    /// barra lateral incluidas) toma su fondo; si no, vuelve a su aspecto normal.
    fn update_tint(&self) {
        let wanted = match (&*self.destination.borrow(), self.session()) {
            (Destination::Board(id), Some(session))
                if settings().boolean("tint-window")
                    && self.main.borrow().is_some()
                    && matches!(*self.view.borrow(), Some(View::Board(_))) =>
            {
                let background = session.replica().boards.get(id).map(|b| b.background.clone());
                background.map(|b| backgrounds::tint_classes(&session, id, &b)).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let mut current = self.tint.borrow_mut();
        if *current == wanted {
            return;
        }
        for class in current.iter().filter(|c| !wanted.contains(c)) {
            self.window.remove_css_class(class);
        }
        for class in &wanted {
            self.window.add_css_class(class);
        }
        *current = wanted;
    }

    fn start_session(self: &Rc<Self>, stored: &StoredSession, fresh_login: bool) {
        self.teardown();
        self.explicit_sign_out.set(false);
        let session = match Session::new(stored) {
            Ok(session) => session,
            Err(e) => {
                self.show_login(Some(&e.to_string()));
                return;
            }
        };
        let weak = Rc::downgrade(self);
        session.connect(move |session, event| {
            if let Some(window) = weak.upgrade() {
                window.on_session_event(session, event);
            }
        });
        self.session.replace(Some(session.clone()));
        // Tras iniciar sesión, lo guardado puede ser de otra cuenta: no se enseña ni se envía
        // nada hasta comprobarlo, tampoco si la aplicación se cerró antes de saberlo
        let fresh_login = fresh_login || session.unverified();
        if fresh_login {
            session.mark_unverified();
        }
        // Si se cerró la aplicación sin aceptar los términos, no se enseñan los tableros mientras
        // se comprueba: después sale la pantalla para aceptarlos (o los tableros, sin conexión)
        let terms_pending = session.me().is_some_and(|me| me.terms_accepted == Some(false));
        let has_data = session.has_local_data() && !fresh_login && !terms_pending;
        if has_data {
            self.show_main(&session);
        } else {
            self.stack.set_visible_child_name("loading");
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = session.connect_to_server(fresh_login).await;
            let Some(window) = weak.upgrade() else { return };
            // Mientras tanto se ha cerrado esta sesión (o se ha iniciado otra): ya no es cosa suya
            if !window.session.borrow().as_ref().is_some_and(|s| s.is(&session)) {
                return;
            }
            match result {
                Ok(()) if session.needs_terms() => window.show_terms(&session),
                Ok(()) => {
                    if !has_data {
                        window.show_main(&session);
                    }
                }
                Err(aediles_core::Error::Unauthorized) => {
                    window.show_login(Some(&gettext("Your session has ended. Sign in again.")));
                }
                Err(e) if e.is_transient() && session.has_local_data() && !fresh_login => {
                    if !has_data {
                        window.show_main(&session);
                    }
                    session.start_offline(&e);
                }
                Err(e @ aediles_core::Error::Certificate(_)) => {
                    tracing::warn!("{e}");
                    window.show_error(&untrusted_server_message());
                }
                Err(e) if e.is_transient() => {
                    window.show_error(&gettext(
                        "Aediles needs a connection the first time to download your boards. Check your connection and try again.",
                    ));
                }
                Err(e) => {
                    tracing::warn!("could not start the session: {e}");
                    window.show_error(&glib::markup_escape_text(&e.to_string()));
                }
            }
        });
    }

    fn on_session_event(self: &Rc<Self>, session: &Session, event: &Event) {
        match event {
            Event::Notice(Notice::Rejected(message)) => {
                toast(&message.clone().unwrap_or_else(|| gettext("The change could not be saved")));
            }
            Event::Notice(Notice::Conflict) => toast(&gettext(
                "Someone else edited the description at the same time; the previous version is in the activity",
            )),
            Event::Notification(notification) => self.notify(notification),
            Event::SignedOut => {
                let explicit = self.explicit_sign_out.replace(false);
                let message = gettext("Your session has ended. Sign in again.");
                self.show_login(if explicit { None } else { Some(&message) });
            }
            Event::Changed(changes) => {
                if changes.structure
                    && let Some(me) = session.me()
                {
                    apply_theme(&me.theme);
                }
                let tinted_board = if let Destination::Board(board) = &*self.destination.borrow() {
                    if changes.purged.contains(board) {
                        toast(&gettext("You no longer have access to this board"));
                    }
                    changes.structure || changes.boards.contains(board)
                } else {
                    false
                };
                // El fondo puede haber cambiado (también desde otro dispositivo)
                if tinted_board {
                    self.update_tint();
                }
            }
            Event::Terms => {
                if session.needs_terms() {
                    self.show_terms(session);
                } else if self.stack.visible_child_name().as_deref() == Some("terms") {
                    self.terms.clear();
                    // Aceptados antes de acabar la primera descarga: la espera sigue en «Cargando»
                    if self.main.borrow().is_some() || session.has_local_data() {
                        self.show_main(session);
                    } else {
                        self.stack.set_visible_child_name("loading");
                    }
                }
            }
            Event::Status | Event::Presence(_) => {}
        }
    }

    /// Antes de usar la aplicación hay que aceptar los términos de uso: su pantalla ocupa la
    /// ventana, y se cierran los diálogos abiertos (aparece también con la aplicación en uso, si
    /// los términos cambian). Lo que se pidió desde fuera espera a que se acepten.
    fn show_terms(self: &Rc<Self>, session: &Session) {
        if self.stack.visible_child_name().as_deref() == Some("terms") {
            return;
        }
        for _ in 0..8 {
            let Some(dialog) = self.window.visible_dialog() else { break };
            dialog.force_close();
        }
        self.terms.show(session);
        self.stack.set_visible_child_name("terms");
        // Con la ventana oculta (en segundo plano) no se enseña sin más; sí cuando alguien
        // espera algo de ella, como la captura rápida
        if !self.window.is_visible() && self.pending.borrow().is_some() {
            self.window.present();
        }
    }

    /// Notificación de escritorio de un aviso nuevo (si la ventana no está en primer plano).
    fn notify(&self, notification: &aediles_core::model::Notification) {
        if self.window.is_active() || !settings().boolean("desktop-notifications") {
            return;
        }
        let Some(app) = self.window.application() else { return };
        let n = gio::Notification::new(&notification_text(notification));
        let announcement = notification.announcement.as_ref().map(|a| &a.message);
        if let Some(body) = announcement.or(notification.excerpt.as_ref()) {
            n.set_body(Some(body));
        }
        n.set_icon(&gio::ThemedIcon::new(&format!("{APP_ID}-symbolic")));
        if let Some(card) = &notification.card {
            n.set_default_action_and_target_value("app.open-card", Some(&card.id.to_variant()));
        }
        // Vencimientos y recordatorios: completar o posponer sin abrir la aplicación
        if let Some(card) = notification
            .card
            .as_ref()
            .filter(|_| matches!(notification.kind.as_str(), "card.due_soon" | "card.reminder"))
        {
            n.add_button_with_target_value(&gettext("Complete"), "app.complete-card", Some(&card.id.to_variant()));
            n.add_button_with_target_value(&gettext("Snooze One Day"), "app.snooze-card", Some(&card.id.to_variant()));
        } else if let Some(invitation) = &notification.invitation {
            n.add_button_with_target_value(
                &gettext("Accept"),
                "app.accept-invitation",
                Some(&invitation.id.to_variant()),
            );
            n.add_button_with_target_value(
                &gettext("Decline"),
                "app.decline-invitation",
                Some(&invitation.id.to_variant()),
            );
        } else {
            n.add_button_with_target_value(
                &gettext("Mark as Read"),
                "app.mark-read",
                Some(&notification.id.to_variant()),
            );
        }
        app.send_notification(Some(&notification.id), &n);
    }

    /// Completa una tarjeta desde su notificación (también con la ventana cerrada, en segundo plano).
    pub fn complete_card(&self, card_id: &str) {
        let Some(session) = self.session() else { return };
        if session.replica().cards.contains_key(card_id) {
            session.apply(|r| r.complete_card(card_id, true));
            session.flush();
        }
    }

    /// Pospone un día el vencimiento de una tarjeta desde su notificación.
    pub fn snooze_card(&self, card_id: &str) {
        let Some(session) = self.session() else { return };
        let due = session.replica().cards.get(card_id).map(|c| c.due_at.clone());
        let Some(due) = due else { return };
        let tz = aediles_core::jiff::tz::TimeZone::system();
        let now = aediles_core::jiff::Timestamp::now();
        if let Some(at) = aediles_core::cards::snoozed(due.as_deref(), aediles_core::cards::Snooze::Day, &tz, now) {
            let patch = aediles_core::replica::CardPatch { due_at: Some(Some(at)), ..Default::default() };
            session.apply(|r| r.update_card(card_id, patch));
            session.flush();
        }
    }

    /// Responde a una invitación desde su notificación o desde la lista de avisos. Al aceptar la de
    /// un tablero, lo abre.
    pub fn answer_invitation(&self, invitation_id: &str, accept: bool) {
        let Some(session) = self.session() else { return };
        let id = invitation_id.to_owned();
        glib::spawn_future_local(async move {
            match session.answer_invitation(&id, accept).await {
                Ok(Some(board)) => open_board(&board),
                Ok(None) if accept => toast(&gettext("Invitation accepted")),
                Ok(None) => toast(&gettext("Invitation declined")),
                Err(e) if e.is_transient() => toast(&gettext("Answering an invitation needs a connection.")),
                Err(e) => toast(&e.to_string()),
            }
        });
    }

    /// Marca un aviso como leído (acción de la notificación de escritorio).
    pub fn mark_read(&self, id: &str) {
        if let Some(session) = self.session() {
            session.mark_read(Some(id));
        }
    }

    // ---- Interfaz principal ----------------------------------------------------------------------

    fn show_main(self: &Rc<Self>, session: &Session) {
        if let Some(me) = session.me() {
            apply_theme(&me.theme);
        }
        backgrounds::prune(session);
        crate::covers::prune(session);
        crate::widgets::preview_dialog::forget();
        if self.main.borrow().is_none() {
            let main = self.build_main(session);
            self.stack.add_named(&main.container, Some("main"));
            self.main.replace(Some(main));
        }
        self.stack.set_visible_child_name("main");
        // Pedido desde fuera antes de tener la sesión (una tarjeta, un tablero, la captura…)
        let pending = self.pending.take();
        let last = settings().string("last-page");
        let destination = if last == "inbox" || last.is_empty() {
            Destination::Inbox
        } else if last == "planner" {
            Destination::Planner
        } else if session.replica().boards.contains_key(last.as_str()) {
            Destination::Board(last.to_string())
        } else {
            Destination::Inbox
        };
        if self.window.is_visible() {
            self.navigate(destination);
            if let Some(main) = self.main.borrow().as_ref()
                && main.split.is_collapsed()
            {
                main.split.set_show_content(false);
            }
        } else {
            // Oculta (al iniciar en segundo plano): la vista se construye al mostrarla
            if let Some(main) = self.main.borrow().as_ref() {
                main.sidebar.select(&destination);
            }
            self.destination.replace(destination);
        }
        if let Some(target) = pending {
            self.show_target(target);
        }
    }

    fn build_main(self: &Rc<Self>, session: &Session) -> Main {
        let sidebar = Sidebar::new(session);
        let weak = Rc::downgrade(self);
        sidebar.connect_select(move |destination| {
            if let Some(window) = weak.upgrade() {
                window.navigate(destination);
            }
        });
        let notifications = NotificationsButton::new(session);

        let new_menu = gio::Menu::new();
        new_menu.append(Some(&gettext("New _Board…")), Some("win.new-board"));
        new_menu.append(Some(&gettext("_Import Board…")), Some("win.import"));
        new_menu.append(Some(&gettext("New _Workspace…")), Some("win.new-workspace"));
        let primary = gio::Menu::new();
        let sync = gio::Menu::new();
        sync.append(Some(&gettext("_Synchronize Now")), Some("win.sync"));
        sync.append(Some(&gettext("_Deleted Boards…")), Some("win.deleted-boards"));
        primary.append_section(None, &sync);
        let app_section = gio::Menu::new();
        app_section.append(Some(&gettext("_Preferences")), Some("app.preferences"));
        app_section.append(Some(&gettext("_Keyboard Shortcuts")), Some("app.shortcuts"));
        app_section.append(Some(&gettext("_About Aediles")), Some("app.about"));
        primary.append_section(None, &app_section);

        let header = adw::HeaderBar::new();
        header.pack_start(
            &gtk::MenuButton::builder()
                .icon_name("list-add-symbolic")
                .menu_model(&new_menu)
                .tooltip_text(gettext("New"))
                .build(),
        );
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&primary)
                .primary(true)
                .tooltip_text(gettext("Main Menu"))
                .build(),
        );
        header.pack_end(&notifications.widget);
        let sidebar_view = adw::ToolbarView::builder().css_classes(["main-sidebar"]).build();
        sidebar_view.add_top_bar(&header);
        sidebar_view.set_content(Some(&sidebar.widget));
        // El tirador para cambiar el ancho va sobre el borde de la barra (make_sidebar_resizable)
        let sidebar_overlay = gtk::Overlay::builder().child(&sidebar_view).build();
        let sidebar_page =
            adw::NavigationPage::builder().title("Aediles").tag("sidebar").child(&sidebar_overlay).build();

        let content = adw::NavigationPage::builder()
            .title(gettext("Inbox"))
            .tag("content")
            .child(&gtk::Box::new(gtk::Orientation::Vertical, 0))
            .build();
        let split = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&content)
            .min_sidebar_width(220.0)
            .max_sidebar_width(300.0)
            .build();
        make_sidebar_resizable(&split, &sidebar_view);
        let container = adw::BreakpointBin::builder().child(&split).width_request(360).height_request(294).build();
        let condition = adw::BreakpointCondition::parse("max-width: 720sp").expect("valid breakpoint condition");
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        container.add_breakpoint(breakpoint);
        Main { container, split, sidebar, _notifications: notifications, content }
    }

    fn navigate(self: &Rc<Self>, destination: Destination) {
        let Some(session) = self.session() else { return };
        let main = self.main.borrow();
        let Some(main) = main.as_ref() else { return };
        let same = *self.destination.borrow() == destination && self.view.borrow().is_some();
        if !same {
            let (view, widget, title): (View, gtk::Widget, String) = match &destination {
                Destination::Inbox => {
                    let inbox = InboxView::new(&session);
                    let widget = inbox.widget.clone().upcast();
                    (View::Inbox(inbox), widget, gettext("Inbox"))
                }
                Destination::Planner => {
                    let planner = PlannerView::new(&session);
                    let widget = planner.widget.clone().upcast();
                    (View::Planner(planner), widget, gettext("Planner"))
                }
                Destination::Board(id) => {
                    let board = BoardView::new(&session, id);
                    let widget = board.widget.clone().upcast();
                    let name = session.replica().boards.get(id).map(|b| b.name.clone()).unwrap_or_default();
                    (View::Board(board), widget, name)
                }
            };
            main.content.set_child(Some(&widget));
            main.content.set_title(&title);
            self.view.replace(Some(view));
            self.destination.replace(destination.clone());
            let page = match &destination {
                Destination::Inbox => "inbox".to_owned(),
                Destination::Planner => "planner".to_owned(),
                Destination::Board(id) => id.clone(),
            };
            let _ = settings().set_string("last-page", &page);
        }
        main.sidebar.select(&destination);
        main.split.set_show_content(true);
        self.update_tint();
    }
}

/// Ancho mínimo y máximo que se puede dar a la barra lateral arrastrando su borde.
const SIDEBAR_WIDTHS: (f64, f64) = (200.0, 480.0);
/// Lo que debe quedar, como poco, para el contenido.
const CONTENT_MIN_WIDTH: f64 = 360.0;

/// Deja cambiar el ancho de la barra lateral arrastrando su borde, y lo recuerda
/// (`sidebar-width`; 0 es el ancho automático, al que se vuelve con una doble pulsación).
///
/// `AdwNavigationSplitView` no trae tirador: se pone uno invisible sobre el borde, que solo
/// cambia el cursor, y el arrastre se escucha en la vista dividida, cuyas coordenadas no se
/// mueven mientras la barra cambia de ancho.
fn make_sidebar_resizable(split: &adw::NavigationSplitView, sidebar: &adw::ToolbarView) {
    // Estrecho, para no tapar la barra de desplazamiento de la lista
    const GRIP: i32 = 4;
    const REACH: f64 = 6.0;
    let Some(overlay) = sidebar.parent().and_downcast::<gtk::Overlay>() else { return };
    let grip = gtk::Box::builder().width_request(GRIP).halign(gtk::Align::End).build();
    grip.set_cursor_from_name(Some("col-resize"));
    grip.set_tooltip_text(Some(&gettext("Drag to resize the sidebar")));
    overlay.add_overlay(&grip);
    split.bind_property("collapsed", &grip, "visible").invert_boolean().sync_create().build();

    let apply = |split: &adw::NavigationSplitView, width: f64| {
        if width <= 0.0 {
            split.set_min_sidebar_width(220.0);
            split.set_max_sidebar_width(300.0);
        } else {
            // Primero el que no cruza al otro: mínimo y máximo nunca quedan invertidos
            if width >= split.max_sidebar_width() {
                split.set_max_sidebar_width(width);
                split.set_min_sidebar_width(width);
            } else {
                split.set_min_sidebar_width(width);
                split.set_max_sidebar_width(width);
            }
        }
    };
    let settings = crate::application::settings();
    let saved = f64::from(settings.int("sidebar-width"));
    if saved > 0.0 {
        apply(split, saved.clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1));
    }

    let drag = gtk::GestureDrag::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
    let start = Rc::new(Cell::new(0.0_f64));
    drag.connect_drag_begin(glib::clone!(
        #[weak]
        split,
        #[weak]
        sidebar,
        #[strong]
        start,
        move |gesture, x, _| {
            let width = f64::from(sidebar.width());
            let rtl = split.direction() == gtk::TextDirection::Rtl;
            let edge = if rtl { f64::from(split.width()) - width } else { width };
            start.set(0.0);
            if split.is_collapsed() || (x - edge).abs() > REACH {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            start.set(width);
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    ));
    drag.connect_drag_update(glib::clone!(
        #[weak]
        split,
        #[strong]
        start,
        move |_, offset, _| {
            if start.get() <= 0.0 {
                return;
            }
            let rtl = split.direction() == gtk::TextDirection::Rtl;
            let wanted = start.get() + if rtl { -offset } else { offset };
            let most = (f64::from(split.width()) - CONTENT_MIN_WIDTH).clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1);
            apply(&split, wanted.round().clamp(SIDEBAR_WIDTHS.0, most));
        }
    ));
    drag.connect_drag_end(glib::clone!(
        #[weak]
        split,
        #[strong]
        settings,
        #[strong]
        start,
        move |_, _, _| {
            // Solo si el arrastre empezó en el borde y llegó a fijar un ancho
            if start.replace(0.0) <= 0.0 || split.min_sidebar_width() != split.max_sidebar_width() {
                return;
            }
            #[allow(clippy::cast_possible_truncation)]
            let _ = settings.set_int("sidebar-width", split.min_sidebar_width() as i32);
        }
    ));
    split.add_controller(drag);

    // Doble pulsación en el borde: vuelve al ancho automático
    let reset = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_PRIMARY).build();
    reset.connect_pressed(glib::clone!(
        #[weak]
        split,
        move |gesture, presses, _, _| {
            if presses == 2 {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                apply(&split, 0.0);
                let _ = settings.set_int("sidebar-width", 0);
            }
        }
    ));
    grip.add_controller(reset);
}
