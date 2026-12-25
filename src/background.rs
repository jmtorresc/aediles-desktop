//! Segundo plano: seguir al cerrar la ventana, iniciar con la sesión y el atajo global de la
//! captura rápida (Desktop/README.md). Las preferencias guardan lo que la persona quiere; aquí
//! se pide permiso al sistema (portal `Background`) y se registra el atajo (portal
//! `GlobalShortcuts`) mientras la aplicación está abierta.
//!
//! Con la ventana cerrada en segundo plano, la ventana solo se oculta (ver `window.rs`): su
//! sesión sigue con el tiempo real y la sincronización, los avisos llegan como notificaciones
//! (`GNotification`) y la ventana oculta mantiene viva la aplicación (`GtkApplication` la retiene
//! mientras tenga ventanas). Al cerrar sesión o desactivar la preferencia, la ventana se destruye
//! y la aplicación termina.
//!
//! En Windows no hace falta permiso, el inicio con la sesión se apunta en el registro y no hay
//! atajo global (la preferencia no se enseña).

use std::cell::{Cell, RefCell};

use gettextrs::gettext;
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::application::settings;
use crate::portals;

/// Dentro de Flatpak (con portales obligatorios para el segundo plano y el arranque).
pub fn sandboxed() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

fn reason() -> String {
    gettext("Receive notifications and changes with the window closed")
}

/// Activa o desactiva «Seguir en segundo plano». Al activarlo se pide permiso al sistema; si lo
/// niega, devuelve el mensaje para explicarlo y la preferencia queda como estaba.
pub async fn set_run_in_background(enabled: bool) -> Result<(), String> {
    let s = settings();
    if !enabled {
        let _ = s.set_boolean("run-in-background", false);
        if s.boolean("autostart") {
            let _ = set_autostart(false).await;
        }
        return Ok(());
    }
    if let Some(grant) = portals::request_background(&reason(), s.boolean("autostart")).await
        && !grant.background
    {
        return Err(gettext(
            "The system does not allow Aediles to run in the background. You can change it in Settings › Apps.",
        ));
    }
    // Sin portal (fuera de Flatpak, en un escritorio sin él) no hace falta permiso
    let _ = s.set_boolean("run-in-background", true);
    Ok(())
}

/// Activa o desactiva «Iniciar al iniciar sesión» (en segundo plano, con `aediles --background`).
pub async fn set_autostart(enabled: bool) -> Result<(), String> {
    let s = settings();
    if sandboxed() {
        // Al desactivarlo se avisa igual al portal (quita el arranque), responda lo que responda
        let grant = portals::request_background(&reason(), enabled).await;
        if enabled {
            match grant {
                Some(grant) if grant.background && grant.autostart => {}
                Some(_) => {
                    return Err(gettext(
                        "The system does not allow Aediles to start on login. You can change it in Settings › Apps.",
                    ));
                }
                None => return Err(gettext("This system does not let applications start on login")),
            }
        }
    } else if let Err(e) = autostart::set(enabled) {
        // Fuera de Flatpak se escribe el lanzador de inicio, como haría el portal
        tracing::warn!("could not update the start on login: {e}");
        return Err(gettext("Could not set Aediles to start on login"));
    }
    let _ = s.set_boolean("autostart", enabled);
    Ok(())
}

/// El lanzador de inicio de sesión fuera de Flatpak.
#[cfg(not(windows))]
mod autostart {
    use gtk::glib;

    use crate::config::APP_ID;

    pub fn entry() -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName=Aediles\nIcon={APP_ID}\nExec=aediles --background\n\
             X-GNOME-Autostart-enabled=true\nX-Flatpak-Skip=true\n"
        )
    }

    pub fn set(enabled: bool) -> std::io::Result<()> {
        let path = glib::user_config_dir().join("autostart").join(format!("{APP_ID}.desktop"));
        if !enabled {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, entry())
    }
}

/// Los programas que Windows abre al iniciar sesión. El desinstalador quita este valor
/// (build-aux/windows-installer.iss).
#[cfg(windows)]
mod autostart {
    use windows_registry::CURRENT_USER;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Aediles";

    pub fn set(enabled: bool) -> std::io::Result<()> {
        let key = CURRENT_USER.create(RUN)?;
        if enabled {
            let exe = std::env::current_exe()?;
            key.set_string(NAME, format!("\"{}\" --background", exe.display()))?;
        } else if key.get_type(NAME).is_ok() {
            key.remove_value(NAME)?;
        }
        Ok(())
    }
}

// ---- Atajo global -------------------------------------------------------------------------------

thread_local! {
    /// Si el atajo está registrado ahora mismo, y las teclas que eligió el sistema.
    static BOUND: Cell<bool> = const { Cell::new(false) };
    static TRIGGER: RefCell<Option<String>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

/// Las teclas del atajo registrado, como las describe el sistema («Ctrl+Alt+A»).
pub fn shortcut_trigger() -> Option<String> {
    TRIGGER.with(|t| t.borrow().clone())
}

/// Se quiere el atajo: preferencia activada y la aplicación en segundo plano.
pub fn shortcut_wanted() -> bool {
    let s = settings();
    s.boolean("run-in-background") && s.boolean("capture-shortcut")
}

/// Al iniciar: registra el atajo si las preferencias lo piden y lo sigue al cambiarlas.
pub fn setup(app: &gio::Application) {
    let weak = app.downgrade();
    settings().connect_changed(None, move |_, key| {
        if matches!(key, "run-in-background" | "capture-shortcut")
            && let Some(app) = weak.upgrade()
        {
            glib::spawn_future_local(sync_shortcut(app, true));
        }
    });
    glib::spawn_future_local(sync_shortcut(app.clone(), false));
}

/// Registra o suelta el atajo según las preferencias (sin solaparse si cambian a la vez). Si
/// falla al activarlo la persona, la preferencia vuelve atrás; al iniciar se deja como está (el
/// portal puede no estar listo todavía).
async fn sync_shortcut(app: gio::Application, from_user: bool) {
    if BUSY.with(|b| b.replace(true)) {
        AGAIN.with(|a| a.set(true));
        return;
    }
    loop {
        AGAIN.with(|a| a.set(false));
        let wanted = shortcut_wanted();
        if wanted != BOUND.with(Cell::get) {
            if wanted {
                let weak = app.downgrade();
                let bound = portals::bind_capture_shortcut(&gettext("Add a card to the inbox"), move || {
                    if let Some(app) = weak.upgrade() {
                        app.activate_action("capture", None);
                    }
                })
                .await;
                match bound {
                    Ok(trigger) => {
                        BOUND.with(|b| b.set(true));
                        TRIGGER.with(|t| t.replace(trigger));
                    }
                    Err(portals::BindError::Cancelled) => {
                        // La persona no quiso elegir teclas: la preferencia vuelve a desactivarse
                        let _ = settings().set_boolean("capture-shortcut", false);
                    }
                    Err(portals::BindError::Unavailable) if from_user => {
                        let _ = settings().set_boolean("capture-shortcut", false);
                        crate::window::toast(&gettext("The system could not register the global shortcut"));
                    }
                    Err(portals::BindError::Unavailable) => {}
                }
            } else {
                portals::unbind_shortcuts().await;
                BOUND.with(|b| b.set(false));
                TRIGGER.with(|t| t.replace(None));
            }
        }
        if !AGAIN.with(Cell::get) {
            break;
        }
    }
    BUSY.with(|b| b.set(false));
}

#[cfg(all(test, not(windows)))]
mod tests {
    #[test]
    fn the_autostart_entry_starts_in_the_background() {
        let entry = super::autostart::entry();
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("\nExec=aediles --background\n"));
    }
}
