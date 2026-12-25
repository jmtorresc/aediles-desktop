//! Puerta de los términos de uso: antes de usar la aplicación hay que aceptarlos. Ocupa la
//! ventana entera, como el inicio de sesión, y solo se sale de ella aceptando o cerrando sesión.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::config::APP_ID;
use crate::session::Session;

pub struct TermsPage {
    pub widget: adw::ToolbarView,
    session: RefCell<Option<Session>>,
    links: adw::PreferencesGroup,
    terms: adw::ActionRow,
    privacy: adw::ActionRow,
    error: gtk::Label,
    accept: gtk::Button,
    accept_stack: gtk::Stack,
    sign_out: gtk::Button,
}

/// Una de las reglas, con su icono (decorativo: la regla ya lo dice todo).
fn rule(icon: &str, text: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(text).use_markup(false).build();
    let image = gtk::Image::builder().icon_name(icon).accessible_role(gtk::AccessibleRole::Presentation).build();
    image.add_css_class("accent");
    row.add_prefix(&image);
    row
}

/// Fila que abre una página del servidor en el navegador.
fn link(title: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).activatable(true).build();
    row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
    row
}

impl TermsPage {
    pub fn new() -> Rc<TermsPage> {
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

        let rules = adw::PreferencesGroup::new();
        rules.add(&rule(
            "channel-secure-symbolic",
            &gettext("What you write is yours, and only the people you share it with can see it."),
        ));
        rules.add(&rule(
            "action-unavailable-symbolic",
            &gettext("No harassment, hate, sexual content or illegal activity."),
        ));
        rules.add(&rule(
            "security-high-symbolic",
            &gettext("You can report anything that breaks the rules and block anyone who bothers you."),
        ));

        let links = adw::PreferencesGroup::new();
        let terms = link(&gettext("Read the Terms of Use"));
        let privacy = link(&gettext("Privacy Policy"));
        links.add(&terms);
        links.add(&privacy);

        let error = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .visible(false)
            .css_classes(["error"])
            .build();
        // Mientras se envía, el botón conserva su tamaño y enseña que está trabajando
        let accept_stack = gtk::Stack::builder().hhomogeneous(true).vhomogeneous(true).build();
        accept_stack.add_named(
            &gtk::Label::builder().label(gettext("_Accept and Continue")).use_underline(true).build(),
            Some("label"),
        );
        accept_stack.add_named(&adw::Spinner::new(), Some("working"));
        let accept = gtk::Button::builder()
            .child(&accept_stack)
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .build();
        accept.update_property(&[gtk::accessible::Property::Label(&gettext("Accept and Continue"))]);
        let sign_out = gtk::Button::builder()
            .label(gettext("_Sign Out"))
            .use_underline(true)
            .css_classes(["pill"])
            .halign(gtk::Align::Center)
            .build();
        let buttons = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).build();
        buttons.append(&accept);
        buttons.append(&sign_out);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&rules);
        content.append(&links);
        content.append(&error);
        content.append(&buttons);
        let clamp = adw::Clamp::builder().maximum_size(480).child(&content).build();
        let page = adw::StatusPage::builder()
            .icon_name(APP_ID)
            .title(gettext("Before You Start"))
            .description(gettext(
                "Aediles is a place to work with other people. To keep it that way, these are the rules:",
            ))
            .child(&clamp)
            .build();

        let widget = adw::ToolbarView::new();
        widget.add_top_bar(&header);
        widget.set_content(Some(&page));

        let this = Rc::new(TermsPage {
            widget,
            session: RefCell::new(None),
            links,
            terms,
            privacy,
            error,
            accept,
            accept_stack,
            sign_out,
        });
        this.connect_signals();
        this
    }

    /// Muestra la puerta para esta sesión, sin errores de un intento anterior.
    pub fn show(&self, session: &Session) {
        let config = session.config();
        let has_terms = config.as_ref().is_some_and(|c| c.terms_url.is_some());
        let has_privacy = config.as_ref().is_some_and(|c| c.privacy_url.is_some());
        self.terms.set_visible(has_terms);
        self.privacy.set_visible(has_privacy);
        self.links.set_visible(has_terms || has_privacy);
        self.session.replace(Some(session.clone()));
        self.error.set_visible(false);
        self.set_working(false);
        self.accept.grab_focus();
    }

    /// Suelta la sesión (al aceptar o al cerrarla).
    pub fn clear(&self) {
        self.session.take();
        self.set_working(false);
    }

    fn set_working(&self, working: bool) {
        self.accept_stack.set_visible_child_name(if working { "working" } else { "label" });
        self.accept.set_sensitive(!working);
        self.sign_out.set_sensitive(!working);
    }

    fn open(&self, url: Option<String>) {
        let Some(url) = url else { return };
        let window = self.widget.root().and_downcast::<gtk::Window>();
        gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.terms.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                let url = page.session.borrow().as_ref().and_then(Session::config).and_then(|c| c.terms_url);
                page.open(url);
            }
        });
        let weak = Rc::downgrade(self);
        self.privacy.connect_activated(move |_| {
            if let Some(page) = weak.upgrade() {
                let url = page.session.borrow().as_ref().and_then(Session::config).and_then(|c| c.privacy_url);
                page.open(url);
            }
        });
        let weak = Rc::downgrade(self);
        self.accept.connect_clicked(move |_| {
            let Some(page) = weak.upgrade() else { return };
            let Some(session) = page.session.borrow().clone() else { return };
            page.error.set_visible(false);
            page.set_working(true);
            let weak = weak.clone();
            glib::spawn_future_local(async move {
                let result = session.accept_terms().await;
                let Some(page) = weak.upgrade() else { return };
                // Mientras tanto se ha cerrado esa sesión: ya no es cosa suya
                if !page.session.borrow().as_ref().is_some_and(|s| s.is(&session)) {
                    return;
                }
                page.set_working(false);
                // Si ha ido bien, la sesión avisa y la ventana pasa a la aplicación
                if let Err(e) = result {
                    tracing::info!("could not accept the terms of use: {e}");
                    let message = if e.is_transient() {
                        gettext("Could not reach the server. Check your connection and try again.")
                    } else {
                        e.to_string()
                    };
                    page.error.set_label(&message);
                    page.error.set_visible(true);
                    page.error.announce(&message, gtk::AccessibleAnnouncementPriority::Medium);
                }
            });
        });
        self.sign_out.connect_clicked(|_| crate::window::sign_out());
    }
}
