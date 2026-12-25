//! Bienvenida e inicio de sesión: dirección del servidor y OAuth en el navegador del sistema.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use aediles_core::api;
use aediles_core::auth::{self, AuthorizeOptions, CallbackPage, Tokens};
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::application::{language, settings};
use crate::config::{APP_ID, DEFAULT_SERVER};
use crate::runtime::run;
use crate::secrets::StoredSession;
use crate::widgets::common::untrusted_server_message;

/// Nombre de este dispositivo en la lista de sesiones del servidor.
fn device_name() -> String {
    let host = glib::host_name();
    crate::i18n::fill(&gettext("Aediles on {host}"), &[("host", &host)])
}

type SignedIn = Box<dyn Fn(StoredSession)>;

pub struct LoginPage {
    pub widget: adw::ToolbarView,
    stack: gtk::Stack,
    server: adw::EntryRow,
    error: gtk::Label,
    sign_in: gtk::Button,
    register: gtk::Button,
    waiting_url: RefCell<Option<String>>,
    cancel: RefCell<Option<tokio::sync::oneshot::Sender<()>>>,
    on_signed_in: RefCell<Option<SignedIn>>,
    /// Comprobación pendiente de si el servidor admite altas (al escribir la dirección).
    check: RefCell<Option<glib::SourceId>>,
    check_generation: Cell<u64>,
}

impl LoginPage {
    pub fn new() -> Rc<LoginPage> {
        let header = adw::HeaderBar::builder().show_title(false).build();
        let menu = gio::Menu::new();
        menu.append(Some(&gettext("_Keyboard Shortcuts")), Some("app.shortcuts"));
        menu.append(Some(&gettext("_About Aediles")), Some("app.about"));
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&menu)
                .primary(true)
                .tooltip_text(gettext("Main Menu"))
                .build(),
        );

        let saved = settings().string("server-url");
        let server = adw::EntryRow::builder()
            .title(gettext("Server Address"))
            .text(if saved.is_empty() { DEFAULT_SERVER.to_owned() } else { saved.to_string() })
            .input_purpose(gtk::InputPurpose::Url)
            .activates_default(true)
            .build();
        let group = adw::PreferencesGroup::builder()
            .description(gettext(
                "The address of the Aediles server of your organization, for example aediles.example.org.",
            ))
            .build();
        group.add_css_class("server-group");
        group.add(&server);
        let error = gtk::Label::builder().wrap(true).visible(false).css_classes(["error"]).build();
        let sign_in = gtk::Button::builder()
            .label(gettext("_Sign In"))
            .use_underline(true)
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .build();
        let register = gtk::Button::builder()
            .label(gettext("_Create an Account"))
            .use_underline(true)
            .css_classes(["pill"])
            .halign(gtk::Align::Center)
            .build();
        let buttons = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).build();
        buttons.append(&sign_in);
        buttons.append(&register);
        let form = gtk::Box::new(gtk::Orientation::Vertical, 12);
        form.append(&group);
        form.append(&error);
        form.append(&buttons);
        let clamp = adw::Clamp::builder().maximum_size(420).child(&form).build();
        let welcome = adw::StatusPage::builder()
            .icon_name(APP_ID)
            .title(gettext("Welcome to Aediles"))
            .description(gettext("Organize your tasks in boards, lists and cards, together with your team."))
            .child(&clamp)
            .build();
        welcome.add_css_class("login-page");

        // Esperando al navegador
        let copy =
            gtk::Button::builder().label(gettext("_Copy Link")).use_underline(true).css_classes(["pill"]).build();
        let cancel = gtk::Button::builder().label(gettext("_Cancel")).use_underline(true).css_classes(["pill"]).build();
        let waiting_buttons = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).build();
        waiting_buttons.append(&copy);
        waiting_buttons.append(&cancel);
        let waiting = adw::StatusPage::builder()
            .title(gettext("Continue in Your Browser"))
            .description(gettext(
                "Sign in on the page that has just opened. If it did not open, copy the link and paste it in your browser.",
            ))
            .child(&waiting_buttons)
            .build();
        waiting.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&waiting))));

        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&welcome, Some("welcome"));
        stack.add_named(&waiting, Some("waiting"));
        let widget = adw::ToolbarView::new();
        widget.add_top_bar(&header);
        widget.set_content(Some(&stack));

        let page = Rc::new(LoginPage {
            widget,
            stack,
            server,
            error,
            sign_in,
            register,
            waiting_url: RefCell::new(None),
            cancel: RefCell::new(None),
            on_signed_in: RefCell::new(None),
            check: RefCell::new(None),
            check_generation: Cell::new(0),
        });
        // «Crear una cuenta» solo si el servidor admite altas (docs/despliegue.md#cuentas)
        let weak = Rc::downgrade(&page);
        page.server.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.schedule_registration_check();
            }
        });
        page.schedule_registration_check();
        let weak = Rc::downgrade(&page);
        page.sign_in.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.start(false);
            }
        });
        let weak = Rc::downgrade(&page);
        page.register.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.start(true);
            }
        });
        let weak = Rc::downgrade(&page);
        page.server.connect_entry_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                page.start(false);
            }
        });
        let weak = Rc::downgrade(&page);
        copy.connect_clicked(move |button| {
            if let Some(page) = weak.upgrade()
                && let Some(url) = page.waiting_url.borrow().as_ref()
            {
                button.clipboard().set_text(url);
                crate::window::toast(&gettext("Link copied"));
            }
        });
        let weak = Rc::downgrade(&page);
        cancel.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                if let Some(sender) = page.cancel.borrow_mut().take() {
                    let _ = sender.send(());
                }
                page.reset();
            }
        });
        page
    }

    /// Pregunta al servidor escrito si admite altas, medio segundo después de dejar de escribir.
    fn schedule_registration_check(self: &Rc<Self>) {
        if let Some(source) = self.check.borrow_mut().take() {
            source.remove();
        }
        let generation = self.check_generation.get() + 1;
        self.check_generation.set(generation);
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(Duration::from_millis(500), move || {
            let Some(page) = weak.upgrade() else { return };
            page.check.borrow_mut().take();
            let Ok(server) = api::normalize_server(&page.server.text()) else {
                page.register.set_visible(true);
                return;
            };
            let weak = Rc::downgrade(&page);
            glib::spawn_future_local(async move {
                let result = run(async move {
                    let http = api::http_client()?;
                    api::server_config(&http, &server).await
                })
                .await;
                let Some(page) = weak.upgrade() else { return };
                // Solo cuenta la respuesta de la última dirección escrita; si no responde, se ofrece
                if page.check_generation.get() == generation {
                    page.register.set_visible(!result.is_ok_and(|config| config.registration_closed()));
                }
            });
        });
        self.check.replace(Some(source));
    }

    pub fn connect_signed_in(&self, f: impl Fn(StoredSession) + 'static) {
        *self.on_signed_in.borrow_mut() = Some(Box::new(f));
    }

    pub fn reset(&self) {
        self.stack.set_visible_child_name("welcome");
        self.set_busy(false);
    }

    pub fn show_error(&self, message: &str) {
        self.reset();
        self.error.set_label(message);
        self.error.set_visible(true);
    }

    fn set_busy(&self, busy: bool) {
        self.sign_in.set_sensitive(!busy);
        self.register.set_sensitive(!busy);
        self.server.set_sensitive(!busy);
    }

    fn start(self: &Rc<Self>, register: bool) {
        self.error.set_visible(false);
        let Ok(server) = api::normalize_server(&self.server.text()) else {
            self.show_error(&gettext("Enter a valid address. Only encrypted (https) addresses are accepted."));
            return;
        };
        self.set_busy(true);
        let weak = Rc::downgrade(self);
        let window = self.widget.root().and_downcast::<gtk::Window>();
        glib::spawn_future_local(async move {
            let result = sign_in(server.clone(), register, weak.clone(), window).await;
            let Some(page) = weak.upgrade() else { return };
            match result {
                Ok(Some(stored)) => {
                    let _ = settings().set_string("server-url", server.as_str());
                    if let Some(callback) = page.on_signed_in.borrow().as_ref() {
                        callback(stored);
                    }
                }
                Ok(None) => page.reset(),
                Err(message) => page.show_error(&message),
            }
        });
    }
}

/// Inicio de sesión completo. `Ok(None)`: cancelado por el usuario.
async fn sign_in(
    server: aediles_core::url::Url,
    register: bool,
    page: std::rc::Weak<LoginPage>,
    window: Option<gtk::Window>,
) -> Result<Option<StoredSession>, String> {
    let http = api::http_client().map_err(|e| e.to_string())?;
    let (h, s) = (http.clone(), server.clone());
    let config = run(async move { api::server_config(&h, &s).await }).await.map_err(|e| match e {
        aediles_core::Error::Certificate(_) => {
            tracing::warn!("{e}");
            untrusted_server_message()
        }
        e => {
            tracing::info!("could not read the server configuration: {e}");
            if e.is_transient() {
                gettext("Could not connect to the server. Check the address and your connection.")
            } else {
                gettext("This address does not belong to an Aediles server.")
            }
        }
    })?;
    if register && config.registration_closed() {
        return Err(gettext("This server does not accept new accounts. Ask whoever runs it to create one for you."));
    }
    let client_id =
        config.oauth_clients.desktop.ok_or_else(|| gettext("This server does not accept the desktop application."))?;

    let (s, c) = (server.clone(), client_id.clone());
    let locale = language();
    let authorization =
        run(
            async move { auth::begin(AuthorizeOptions { server: &s, client_id: &c, locale: &locale, register }).await },
        )
        .await
        .map_err(|e| e.to_string())?;
    let url = authorization.url.to_string();
    if let Some(page) = page.upgrade() {
        page.waiting_url.replace(Some(url.clone()));
        page.stack.set_visible_child_name("waiting");
    }
    gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
        if let Err(e) = result {
            tracing::warn!("could not open the browser: {e}");
        }
    });

    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    if let Some(page) = page.upgrade() {
        page.cancel.replace(Some(sender));
    }
    let (s, c, name) = (server.clone(), client_id.clone(), device_name());
    let (title, body) = (gettext("You Are Signed In"), gettext("You can close this page and return to Aediles."));
    let language = language();
    let finish = run(async move {
        let page = CallbackPage { language: &language, title: &title, body: &body };
        tokio::select! {
            result = authorization.finish(&http, &s, &c, &name, page, Duration::from_secs(300)) => result.map(Some),
            _ = receiver => Ok(None),
        }
    });
    let tokens: Option<Tokens> = finish.await.map_err(|e| match e {
        aediles_core::Error::Auth(reason) if reason == "access_denied" => gettext("The sign-in was cancelled."),
        aediles_core::Error::Auth(reason) if reason == "timed out" => gettext("The sign-in took too long. Try again."),
        aediles_core::Error::Certificate(_) => untrusted_server_message(),
        other => fill_error(&other),
    })?;
    Ok(tokens.map(|tokens| StoredSession { server: server.to_string(), client_id, tokens }))
}

fn fill_error(error: &aediles_core::Error) -> String {
    crate::i18n::fill(&gettext("The sign-in failed: {error}"), &[("error", &error.to_string())])
}
