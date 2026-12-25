//! Preferencias (`AdwPreferencesDialog`): cuenta (con las personas bloqueadas y los términos de
//! uso), apariencia, avisos y sesiones abiertas.

use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::Me;
use gettextrs::gettext;
use gtk::{gio, glib};
use serde_json::json;

use crate::application::{apply_theme, settings};
use crate::i18n::{fill, relative};
use crate::runtime::run;
use crate::session::Session;
use crate::widgets::common::avatar;
use crate::widgets::dialogs::confirm;
use crate::window::{sign_out, toast};

pub fn present(session: &Session, parent: &impl IsA<gtk::Widget>) {
    let Some(me) = session.me() else { return };
    let dialog = adw::PreferencesDialog::new();
    dialog.set_search_enabled(false);
    dialog.set_content_width(760);
    dialog.add(&account_page(session, &me, &dialog));
    dialog.add(&appearance_page(session, &me));
    dialog.add(&notifications_page(session, &me));
    dialog.add(&sessions_page(session));
    dialog.present(Some(parent));
}

/// Segundo plano, inicio con la sesión y atajo global de la captura (solo de este equipo). Los
/// interruptores leen la preferencia; al cambiarlos se pide permiso al sistema y, si lo niega,
/// vuelven atrás con la explicación.
fn background_group() -> adw::PreferencesGroup {
    let s = settings();
    let group = adw::PreferencesGroup::builder()
        .title(gettext("In the Background"))
        .description(gettext("With the window closed, Aediles can keep receiving notifications and changes"))
        .build();
    let run = adw::SwitchRow::builder()
        .title(gettext("Run in Background After Closing the Window"))
        .subtitle(gettext("Notifications keep arriving and changes keep syncing"))
        .build();
    s.bind("run-in-background", &run, "active").flags(gio::SettingsBindFlags::GET).build();
    run.connect_active_notify(|row| {
        let wanted = row.is_active();
        if wanted == settings().boolean("run-in-background") {
            return;
        }
        let row = row.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = crate::background::set_run_in_background(wanted).await {
                row.set_active(!wanted);
                preferences_toast(&row, &message);
            }
        });
    });
    group.add(&run);

    let autostart = adw::SwitchRow::builder()
        .title(gettext("Start on Login"))
        .subtitle(gettext("Starts in the background, without a window"))
        .build();
    s.bind("autostart", &autostart, "active").flags(gio::SettingsBindFlags::GET).build();
    s.bind("run-in-background", &autostart, "sensitive").flags(gio::SettingsBindFlags::GET).build();
    autostart.connect_active_notify(|row| {
        let wanted = row.is_active();
        if wanted == settings().boolean("autostart") {
            return;
        }
        let row = row.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = crate::background::set_autostart(wanted).await {
                row.set_active(!wanted);
                preferences_toast(&row, &message);
            }
        });
    });
    group.add(&autostart);

    let shortcut = adw::SwitchRow::builder()
        .title(gettext("Global Shortcut to Add to Inbox"))
        .subtitle(match crate::background::shortcut_trigger() {
            Some(keys) => fill(&gettext("Opens “Add to Inbox” from any app with {keys}"), &[("keys", &keys)]),
            None => gettext("Opens “Add to Inbox” from any app, with the keys you choose in the system"),
        })
        .build();
    s.bind("capture-shortcut", &shortcut, "active").build();
    s.bind("run-in-background", &shortcut, "sensitive").flags(gio::SettingsBindFlags::GET).build();
    group.add(&shortcut);
    if cfg!(windows) {
        shortcut.set_visible(false);
        return group;
    }
    // Sin el portal de atajos globales, la explicación y la alternativa
    let row = shortcut.downgrade();
    glib::spawn_future_local(async move {
        if crate::portals::shortcuts_available().await {
            return;
        }
        let Some(row) = row.upgrade() else { return };
        gio::Settings::unbind(&row, "sensitive");
        row.set_sensitive(false);
        row.set_subtitle(&gettext(
            "This system does not offer global shortcuts. Use “New Card in the Inbox” in the menu of the Aediles icon, or add a custom shortcut in Settings › Keyboard that runs “aediles --capture”.",
        ));
    });
    group
}

/// Aviso dentro de las preferencias (el de la ventana quedaría tapado por el diálogo).
fn preferences_toast(widget: &impl IsA<gtk::Widget>, text: &str) {
    if let Some(dialog) =
        widget.ancestor(adw::PreferencesDialog::static_type()).and_downcast::<adw::PreferencesDialog>()
    {
        dialog.add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
    } else {
        toast(text);
    }
}

/// Guarda cambios del perfil en el servidor (necesita conexión).
fn update_me(session: &Session, changes: serde_json::Value) {
    let session = session.clone();
    glib::spawn_future_local(async move {
        let api = session.api();
        match run(async move { api.update_me(&changes).await }).await {
            Ok(value) => {
                if let Ok(me) = serde_json::from_value::<Me>(value) {
                    session.apply(|r| r.set_me(me));
                }
            }
            Err(e) if e.is_transient() => toast(&gettext("Changing the profile needs a connection")),
            Err(e) => toast(&e.to_string()),
        }
    });
}

fn account_page(session: &Session, me: &Me, dialog: &adw::PreferencesDialog) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder().title(gettext("Account")).icon_name("avatar-default-symbolic").build();
    let profile = adw::PreferencesGroup::new();
    let picture = avatar(session, &me.summary(), 96);
    picture.set_halign(gtk::Align::Center);
    picture.set_margin_bottom(12);
    profile.add(&picture);
    page.add(&profile);

    let group = adw::PreferencesGroup::builder().title(gettext("Profile")).build();
    let fields = [
        ("name", gettext("Name"), me.name.clone()),
        ("username", gettext("Username"), me.username.clone()),
        ("bio", gettext("About You"), me.bio.clone().unwrap_or_default()),
    ];
    for (key, title, value) in fields {
        let row = adw::EntryRow::builder().title(title).text(&value).show_apply_button(true).build();
        let s = session.clone();
        row.connect_apply(move |row| {
            let mut changes = serde_json::Map::new();
            changes.insert(key.to_owned(), json!(row.text().trim()));
            update_me(&s, serde_json::Value::Object(changes));
        });
        group.add(&row);
    }
    let email = adw::ActionRow::builder().title(gettext("Email")).subtitle(glib::markup_escape_text(&me.email)).build();
    email.add_css_class("property");
    group.add(&email);
    if let Some(url) = session.config().and_then(|c| c.account_url) {
        let row = adw::ActionRow::builder()
            .title(gettext("Password and Security"))
            .subtitle(gettext("Change your password or two-factor authentication on the web"))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        let d = dialog.downgrade();
        let account_url = url.clone();
        row.connect_activated(move |_| {
            let window = d.upgrade().and_then(|d| d.root()).and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&account_url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        group.add(&row);

        // En la web, con la contraseña: borrar los datos sin cerrar la cuenta, o eliminarla entera
        let erase = adw::ActionRow::builder()
            .title(gettext("Erase My Data"))
            .subtitle(gettext("Erase all your content and keep the account, on the web"))
            .activatable(true)
            .build();
        erase.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        let d = dialog.downgrade();
        let erase_url = format!("{url}#borrar-datos");
        erase.connect_activated(move |_| {
            let window = d.upgrade().and_then(|d| d.root()).and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&erase_url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        group.add(&erase);

        let delete = adw::ActionRow::builder()
            .title(gettext("Delete Account"))
            .subtitle(gettext("Delete your account and its data on the web"))
            .activatable(true)
            .build();
        delete.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        let d = dialog.downgrade();
        delete.connect_activated(move |_| {
            let window = d.upgrade().and_then(|d| d.root()).and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&format!("{url}#eliminar-cuenta")).launch(
                window.as_ref(),
                gio::Cancellable::NONE,
                |_| {},
            );
        });
        group.add(&delete);
    }
    page.add(&group);
    page.add(&crate::widgets::moderation::blocked_group(session));
    if let Some(legal) = crate::widgets::moderation::legal_group(session) {
        page.add(&legal);
    }

    let session_group = adw::PreferencesGroup::new();
    let sign_out_row = adw::ButtonRow::builder().title(gettext("_Sign Out")).use_underline(true).build();
    sign_out_row.add_css_class("destructive-action");
    let d = dialog.downgrade();
    sign_out_row.connect_activated(move |_| {
        let Some(dialog) = d.upgrade() else { return };
        let weak = dialog.downgrade();
        confirm(
            &dialog,
            &gettext("Sign Out?"),
            &gettext(
                "The local copy of your boards will be deleted from this computer, including changes not sent yet.",
            ),
            &gettext("Sign Out"),
            move || {
                if let Some(dialog) = weak.upgrade() {
                    dialog.close();
                }
                sign_out();
            },
        );
    });
    session_group.add(&sign_out_row);
    page.add(&session_group);
    page
}

fn appearance_page(session: &Session, me: &Me) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(gettext("Appearance"))
        .icon_name("applications-graphics-symbolic")
        .build();
    let group = adw::PreferencesGroup::new();
    let style = adw::ComboRow::builder()
        .title(gettext("Style"))
        .model(&gtk::StringList::new(&[&gettext("Follow System"), &gettext("Light"), &gettext("Dark")]))
        .selected(match me.theme.as_str() {
            "light" => 1,
            "dark" => 2,
            _ => 0,
        })
        .build();
    let s = session.clone();
    style.connect_selected_notify(move |row| {
        let theme = ["system", "light", "dark"][row.selected().min(2) as usize];
        apply_theme(theme);
        update_me(&s, json!({ "theme": theme }));
    });
    group.add(&style);
    let colorblind = adw::SwitchRow::builder()
        .title(gettext("Label Names"))
        .subtitle(gettext("Always show the name of labels, not only their color"))
        .active(me.colorblind_mode)
        .build();
    let s = session.clone();
    colorblind.connect_active_notify(move |row| update_me(&s, json!({ "colorblind_mode": row.is_active() })));
    group.add(&colorblind);
    page.add(&group);

    // Solo de este equipo (GSettings), no de la cuenta
    let computer = adw::PreferencesGroup::builder().title(gettext("On This Computer")).build();
    let tint = adw::SwitchRow::builder()
        .title(gettext("Tint the Window With the Board Background"))
        .subtitle(gettext("While a board is open, its color or image also fills the title bar and the sidebar"))
        .build();
    settings().bind("tint-window", &tint, "active").build();
    computer.add(&tint);
    page.add(&computer);
    page
}

fn notifications_page(session: &Session, me: &Me) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder().title(gettext("Notifications")).icon_name("bell-symbolic").build();
    let desktop = adw::PreferencesGroup::builder().title(gettext("On This Computer")).build();
    let enabled = adw::SwitchRow::builder()
        .title(gettext("Desktop Notifications"))
        .subtitle(gettext("Mentions, comments, assignments and due dates"))
        .build();
    settings().bind("desktop-notifications", &enabled, "active").build();
    desktop.add(&enabled);
    page.add(&desktop);
    page.add(&background_group());

    let email = adw::PreferencesGroup::builder().title(gettext("Email")).build();
    let frequency = adw::ComboRow::builder()
        .title(gettext("Email Notifications"))
        .model(&gtk::StringList::new(&[&gettext("Never"), &gettext("Periodically"), &gettext("Instantly")]))
        .selected(match me.email_notifications.as_str() {
            "never" => 0,
            "instant" => 2,
            _ => 1,
        })
        .build();
    let s = session.clone();
    frequency.connect_selected_notify(move |row| {
        let value = ["never", "periodic", "instant"][row.selected().min(2) as usize];
        update_me(&s, json!({ "email_notifications": value }));
    });
    email.add(&frequency);
    page.add(&email);
    page
}

fn sessions_page(session: &Session) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder().title(gettext("Sessions")).icon_name("system-users-symbolic").build();
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Open Sessions"))
        .description(gettext("Devices where your account is signed in"))
        .build();
    page.add(&group);
    let state = Rc::new((session.clone(), group.clone()));
    load_devices(&state);
    page
}

fn load_devices(state: &Rc<(Session, adw::PreferencesGroup)>) {
    let (session, group) = &**state;
    let api = session.api();
    let state = state.clone();
    let group = group.clone();
    glib::spawn_future_local(async move {
        let result = run(async move { api.devices().await }).await;
        let Ok(devices) = result else {
            group.set_description(Some(&gettext("Sessions are shown with a connection.")));
            return;
        };
        for device in devices {
            // Las conexiones de asistentes (conector MCP, docs/mcp.md) también son sesiones
            let (platform, icon) = match device.platform.as_deref() {
                Some("desktop") => (gettext("Desktop"), "computer-symbolic"),
                Some("android") => (gettext("Android"), "phone-symbolic"),
                Some("web") => (gettext("Web"), "web-browser-symbolic"),
                Some("mcp") => (gettext("Assistant (MCP)"), "application-x-addon-symbolic"),
                _ => (String::new(), "computer-symbolic"),
            };
            let last = relative(device.last_seen_at.as_deref());
            let subtitle = if device.current {
                gettext("This device")
            } else {
                [platform, fill(&gettext("Last used {when}"), &[("when", &last)])]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&device.name.clone().unwrap_or_else(|| gettext("Unknown device"))))
                .subtitle(glib::markup_escape_text(&subtitle))
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            if !device.current {
                let revoke = gtk::Button::builder()
                    .label(gettext("Sign Out"))
                    .valign(gtk::Align::Center)
                    .css_classes(["destructive-action"])
                    .build();
                let (s, id, row_weak, group_weak) =
                    (state.0.clone(), device.id.clone(), row.downgrade(), group.downgrade());
                revoke.connect_clicked(move |_| {
                    let (api, id) = (s.api(), id.clone());
                    let (row_weak, group_weak) = (row_weak.clone(), group_weak.clone());
                    glib::spawn_future_local(async move {
                        match run(async move { api.revoke_device(&id).await }).await {
                            Ok(()) => {
                                if let (Some(row), Some(group)) = (row_weak.upgrade(), group_weak.upgrade()) {
                                    group.remove(&row);
                                }
                                toast(&gettext("Session closed"));
                            }
                            Err(e) => toast(&e.to_string()),
                        }
                    });
                });
                row.add_suffix(&revoke);
            }
            group.add(&row);
        }
    });
}
