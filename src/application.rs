//! Aplicación: acciones globales, atajos, «Acerca de» con el historial de Novedades,
//! las acciones de las notificaciones de escritorio y la integración con GNOME: proveedor de
//! búsqueda (`search_provider.rs`), captura rápida (`app.capture`, `--capture`) y segundo
//! plano (`--background`, `background.rs`).

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::config::{APP_ID, DEV_SCHEMA_DIR, RESOURCE_BASE, VERSION};
use crate::widgets::licenses_dialog;
use crate::window::{Target, Window};

/// Ajustes de la aplicación (GSettings); sin instalar, el esquema compilado por `build.rs`.
pub fn settings() -> gio::Settings {
    thread_local! {
        static SETTINGS: gio::Settings = {
            let source = gio::SettingsSchemaSource::default();
            let schema = source.as_ref().and_then(|s| s.lookup(APP_ID, true)).or_else(|| {
                gio::SettingsSchemaSource::from_directory(DEV_SCHEMA_DIR, source.as_ref(), false)
                    .ok()
                    .and_then(|s| s.lookup(APP_ID, false))
            });
            let schema = schema.expect("the GSettings schema is installed or compiled by build.rs");
            gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None)
        };
    }
    SETTINGS.with(Clone::clone)
}

/// Idioma de la interfaz (`es` o `en`), para las pantallas de cuenta y los mensajes de la API.
pub fn language() -> String {
    let names = glib::language_names();
    let first = names.iter().map(|n| n.to_string()).find(|n| n != "C" && n != "POSIX").unwrap_or_default();
    if first.starts_with("es") { "es".to_owned() } else { "en".to_owned() }
}

/// Estilo claro u oscuro elegido en la cuenta (por defecto, el del sistema).
pub fn apply_theme(theme: &str) {
    let scheme = match theme {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AedilesApplication {
        pub window: RefCell<Option<Rc<Window>>>,
        search_provider: RefCell<Option<gio::RegistrationId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AedilesApplication {
        const NAME: &'static str = "AedilesApplication";
        type Type = super::AedilesApplication;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for AedilesApplication {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.setup_actions();
            let accels: [(&str, &[&str]); 9] = [
                ("app.quit", &["<Control>q"]),
                ("app.preferences", &["<Control>comma"]),
                ("win.search", &["<Control>k"]),
                ("win.find", &["<Control>f"]),
                ("win.inbox", &["<Control>i"]),
                ("win.sync", &["<Control>r", "F5"]),
                ("win.toggle-sidebar", &["F9"]),
                ("win.new-card", &["<Control>n"]),
                ("window.close", &["<Control>w"]),
            ];
            for (action, keys) in accels {
                obj.set_accels_for_action(action, keys);
            }
            obj.add_main_option(
                "capture",
                glib::Char::from(b'c'),
                glib::OptionFlags::NONE,
                glib::OptionArg::None,
                &gettext("Add a card to the inbox"),
                None,
            );
            obj.add_main_option(
                "background",
                glib::Char::from(0),
                glib::OptionFlags::NONE,
                glib::OptionArg::None,
                &gettext("Start in the background, without a window"),
                None,
            );
        }
    }

    impl ApplicationImpl for AedilesApplication {
        fn startup(&self) {
            self.parent_startup();
            crate::widgets::preview_dialog::restrict_cache();
            #[cfg(windows)]
            crate::fonts::use_bundled();
            crate::background::setup(self.obj().upcast_ref());
        }

        fn activate(&self) {
            self.obj().ensure_window().present();
        }

        fn shutdown(&self) {
            // Con la ventana cerrada en segundo plano o tras la captura, la aplicación puede
            // terminar justo después de renovar o quitar la sesión: que el llavero quede al día
            crate::secrets::wait_for_writes(std::time::Duration::from_secs(5));
            self.parent_shutdown();
        }

        /// `--capture` y `--background`: se registra la aplicación para saber si ya está abierta.
        /// Si lo está, la captura se le pide por D-Bus y este proceso termina; si no, este
        /// proceso es la aplicación y sigue mientras haga falta (diálogo o segundo plano).
        fn handle_local_options(&self, options: &glib::VariantDict) -> ControlFlow<glib::ExitCode> {
            let capture = options.contains("capture");
            let background = options.contains("background");
            if !capture && !background {
                return self.parent_handle_local_options(options);
            }
            let app = self.obj();
            if let Err(e) = app.register(gio::Cancellable::NONE) {
                eprintln!("{e}");
                return ControlFlow::Break(glib::ExitCode::FAILURE);
            }
            if capture {
                app.activate_action("capture", None);
            } else if !app.is_remote() {
                app.start_in_background();
            }
            ControlFlow::Break(glib::ExitCode::SUCCESS)
        }

        fn dbus_register(&self, connection: &gio::DBusConnection, object_path: &str) -> Result<(), glib::Error> {
            self.parent_dbus_register(connection, object_path)?;
            let id = crate::search_provider::register(&self.obj(), connection)?;
            self.search_provider.replace(Some(id));
            Ok(())
        }

        fn dbus_unregister(&self, connection: &gio::DBusConnection, object_path: &str) {
            if let Some(id) = self.search_provider.take() {
                let _ = connection.unregister_object(id);
            }
            self.parent_dbus_unregister(connection, object_path);
        }
    }

    impl GtkApplicationImpl for AedilesApplication {}
    impl AdwApplicationImpl for AedilesApplication {}
}

glib::wrapper! {
    pub struct AedilesApplication(ObjectSubclass<imp::AedilesApplication>)
        @extends gio::Application, gtk::Application, adw::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl AedilesApplication {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("application-id", APP_ID)
            .property("flags", gio::ApplicationFlags::empty())
            .property("resource-base-path", RESOURCE_BASE)
            .build()
    }

    fn window(&self) -> Option<Rc<Window>> {
        self.imp().window.borrow().clone()
    }

    /// La ventana, creada sin mostrar si no existía (con su sesión, que se carga sola). Al
    /// destruirse se olvida, por si la aplicación sigue viva un rato (búsquedas de GNOME Shell).
    pub fn ensure_window(&self) -> Rc<Window> {
        if let Some(window) = self.window() {
            return window;
        }
        let window = Window::new(self.upcast_ref());
        let app = self.downgrade();
        window.window.connect_destroy(move |_| {
            if let Some(app) = app.upgrade() {
                app.imp().window.take();
            }
        });
        self.imp().window.replace(Some(window.clone()));
        window
    }

    /// Abre algo pedido desde fuera de la ventana (notificaciones, GNOME Shell, la captura).
    pub fn show_target(&self, target: Target) {
        self.ensure_window().open(target);
    }

    /// `aediles --background` (al iniciar sesión): la sesión sin ventana, si la preferencia
    /// sigue activada; si no, no se retiene nada y la aplicación termina.
    fn start_in_background(&self) {
        if settings().boolean("run-in-background") {
            self.ensure_window();
        }
    }

    fn setup_actions(&self) {
        let quit = gio::ActionEntry::builder("quit").activate(|app: &Self, _, _| app.quit()).build();
        let about = gio::ActionEntry::builder("about").activate(|app: &Self, _, _| app.show_about()).build();
        let preferences = gio::ActionEntry::builder("preferences")
            .activate(|app: &Self, _, _| {
                if let Some(window) = app.active_window() {
                    let _ = window.activate_action("win.preferences", None);
                }
            })
            .build();
        // Acciones de las notificaciones de escritorio
        let open_card = gio::ActionEntry::builder("open-card")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|app: &Self, _, parameter| match parameter.and_then(glib::Variant::get::<String>) {
                Some(id) => app.show_target(Target::Card(id)),
                None => app.activate(),
            })
            .build();
        // Captura rápida (acción del lanzador, `--capture` y el atajo global)
        let capture =
            gio::ActionEntry::builder("capture").activate(|app: &Self, _, _| app.show_target(Target::Capture)).build();
        let mark_read = gio::ActionEntry::builder("mark-read")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|app: &Self, _, parameter| {
                if let (Some(window), Some(id)) = (app.window(), parameter.and_then(glib::Variant::get::<String>)) {
                    window.mark_read(&id);
                }
            })
            .build();
        // Completar o posponer una tarjeta desde la notificación de su vencimiento o recordatorio
        let complete_card = gio::ActionEntry::builder("complete-card")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|app: &Self, _, parameter| {
                if let (Some(window), Some(id)) = (app.window(), parameter.and_then(glib::Variant::get::<String>)) {
                    window.complete_card(&id);
                }
            })
            .build();
        let snooze_card = gio::ActionEntry::builder("snooze-card")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(|app: &Self, _, parameter| {
                if let (Some(window), Some(id)) = (app.window(), parameter.and_then(glib::Variant::get::<String>)) {
                    window.snooze_card(&id);
                }
            })
            .build();
        // Responder a una invitación desde su notificación
        let [accept_invitation, decline_invitation] =
            [("accept-invitation", true), ("decline-invitation", false)].map(|(name, accept)| {
                gio::ActionEntry::builder(name)
                    .parameter_type(Some(glib::VariantTy::STRING))
                    .activate(move |app: &Self, _, parameter| {
                        if let (Some(window), Some(id)) =
                            (app.window(), parameter.and_then(glib::Variant::get::<String>))
                        {
                            window.answer_invitation(&id, accept);
                        }
                    })
                    .build()
            });
        self.add_action_entries([
            quit,
            about,
            preferences,
            open_card,
            mark_read,
            capture,
            complete_card,
            snooze_card,
            accept_invitation,
            decline_invitation,
        ]);
    }

    fn show_about(&self) {
        let Some(window) = self.active_window() else { return };
        let mut comments = gettext(
            "Organize your tasks in boards, lists and cards, together with your team, also without a connection.",
        );
        let mut debug = format!(
            "Aediles {VERSION}\nGTK {}.{}.{}\nlibadwaita {}.{}.{}",
            gtk::major_version(),
            gtk::minor_version(),
            gtk::micro_version(),
            adw::major_version(),
            adw::minor_version(),
            adw::micro_version()
        );
        // El servidor de la sesión y su versión (docs/personalizacion.md#versiones-de-las-aplicaciones)
        if let Some((server, version)) = crate::window::server_details() {
            let line = match &version {
                Some(version) => crate::i18n::fill(
                    &gettext("Connected to {server}, version {version}."),
                    &[("server", &server), ("version", version)],
                ),
                None => crate::i18n::fill(&gettext("Connected to {server}."), &[("server", &server)]),
            };
            // El diálogo interpreta marcado, y la versión la dice el servidor
            let line = glib::markup_escape_text(&line);
            comments = format!("{comments}\n\n{line}");
            debug = format!("{debug}\nServer {server}\nServer version {}", version.as_deref().unwrap_or("?"));
        }
        let about = adw::AboutDialog::builder()
            .application_name("Aediles")
            .application_icon(APP_ID)
            .developer_name("Jaime Torres")
            .version(VERSION)
            .developers(vec!["Jaime Torres"])
            .comments(comments)
            .debug_info(debug)
            .license_type(gtk::License::Gpl30)
            // GPL: quien recibe la aplicación tiene que saber dónde está su código
            .website("https://github.com/jmtorresc/aediles-desktop")
            .issue_url("https://github.com/jmtorresc/aediles-desktop/issues")
            // Translators: Replace "translator-credits" with your name/username, and optionally an email or URL.
            .translator_credits(gettext("translator-credits"))
            .copyright("© 2026 Jaime Torres")
            .build();
        // Las bibliotecas de terceros: la pantalla con todas y sus licencias, y aparte las que
        // no van dentro del ejecutable (GTK, libadwaita…), con su licencia y su código fuente
        about.add_legal_section(
            &gettext("Third-Party Libraries"),
            None,
            gtk::License::Custom,
            Some(&format!(
                "{}\n\n<a href=\"{}\">{}</a>",
                glib::markup_escape_text(&gettext(
                    "Aediles uses these free software libraries. Thanks to the people who make them."
                )),
                licenses_dialog::LINK,
                glib::markup_escape_text(&gettext("See the libraries and their licenses")),
            )),
        );
        about.add_legal_section(
            &gettext("System Libraries"),
            None,
            gtk::License::Custom,
            Some(&licenses_dialog::shared_libraries_markup()),
        );
        about.connect_activate_link(|about, uri| {
            if uri != licenses_dialog::LINK {
                return false;
            }
            licenses_dialog::present(about);
            true
        });
        // Las fuentes que lleva el paquete de Windows (`fonts.rs`), con su licencia
        #[cfg(windows)]
        about.add_legal_section(
            "Adwaita Sans, Adwaita Mono",
            Some("© 2016 The Inter Project Authors\n© 2015-2025 Renzhi Li\n© 2025 Jamie Gravendeel, Florian Müllner"),
            gtk::License::Custom,
            Some("<a href=\"https://openfontlicense.org\">SIL Open Font License 1.1</a>"),
        );
        // Novedades: el historial completo de versiones, escrito una sola vez en el metainfo
        about.set_release_notes_version(VERSION);
        about.set_release_notes(&crate::release_notes::history_markup(VERSION));
        about.present(Some(&window));
    }
}

impl Default for AedilesApplication {
    fn default() -> Self {
        Self::new()
    }
}
