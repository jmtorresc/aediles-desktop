//! Portales de escritorio (xdg-desktop-portal) por D-Bus, sin dependencias añadidas: permiso para
//! seguir en segundo plano e iniciar con la sesión (`org.freedesktop.portal.Background`) y el
//! atajo global para añadir a la bandeja (`org.freedesktop.portal.GlobalShortcuts`). Valen dentro
//! y fuera de Flatpak.
//!
//! Los dos responden con una petición (`org.freedesktop.portal.Request`): hay que escuchar su
//! señal `Response` en la ruta que el portal calcula a partir del nombre de la conexión y de un
//! `handle_token` propio, y suscribirse antes de llamar para no perderla.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use gtk::gio;
use gtk::glib::{self, Variant, VariantDict};
use gtk::prelude::*;

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const BACKGROUND: &str = "org.freedesktop.portal.Background";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

/// Identificador del atajo de captura (el portal lo devuelve en `Activated`).
pub const CAPTURE_SHORTCUT: &str = "capture";

/// Tupla con los valores tal cual: `(a, b).to_variant()` metería un diccionario `a{sv}` en una
/// caja `v`, y los portales esperan el tipo exacto.
fn tuple<const N: usize>(values: [Variant; N]) -> Variant {
    Variant::tuple_from_iter(values)
}

/// `a(sa{sv})`: los atajos de `BindShortcuts`.
fn shortcuts_variant(id: &str, properties: &VariantDict) -> Variant {
    let shortcut = tuple([id.to_variant(), properties.end()]);
    Variant::array_from_iter_with_type(glib::VariantTy::new("(sa{sv})").expect("a valid type"), [shortcut])
}

fn connection() -> Option<gio::DBusConnection> {
    // En Windows hay D-Bus para no abrir la aplicación dos veces, pero no portales
    if cfg!(windows) {
        return None;
    }
    gio::Application::default()?.dbus_connection()
}

fn next_token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!("aediles{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Ruta de la petición: `/org/freedesktop/portal/desktop/request/<emisor>/<token>`, con el
/// nombre único de la conexión sin `:` y con `_` en vez de `.`.
fn request_path(connection: &gio::DBusConnection, token: &str) -> Option<String> {
    let sender = connection.unique_name()?;
    let sender = sender.trim_start_matches(':').replace('.', "_");
    Some(format!("{PATH}/request/{sender}/{token}"))
}

/// Llama a un método de un portal que responde con una petición y espera su respuesta:
/// `(código, resultados)`, donde 0 es éxito, 1 cancelado por la persona y 2 otro error.
/// `build` recibe las opciones con el `handle_token` ya puesto y devuelve los parámetros.
async fn request(
    connection: &gio::DBusConnection,
    interface: &str,
    method: &str,
    build: impl FnOnce(&VariantDict) -> Variant,
) -> Result<(u32, VariantDict), glib::Error> {
    let token = next_token();
    let path = request_path(connection, &token)
        .ok_or_else(|| glib::Error::new(gio::IOErrorEnum::NotConnected, "no unique name"))?;
    let (sender, receiver) = async_channel::bounded::<(u32, VariantDict)>(1);
    let _subscription = connection.subscribe_to_signal(
        Some(DESTINATION),
        Some("org.freedesktop.portal.Request"),
        Some("Response"),
        Some(&path),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some((code, results)) = signal.parameters.get::<(u32, HashMap<String, Variant>)>() {
                let dict = VariantDict::new(None);
                for (key, value) in results {
                    dict.insert_value(&key, &value);
                }
                let _ = sender.try_send((code, dict));
            }
        },
    );
    let options = VariantDict::new(None);
    options.insert("handle_token", &token);
    let parameters = build(&options);
    connection
        .call_future(Some(DESTINATION), PATH, interface, method, Some(&parameters), None, gio::DBusCallFlags::NONE, -1)
        .await?;
    receiver.recv().await.map_err(|_| glib::Error::new(gio::IOErrorEnum::Closed, "no response from the portal"))
}

/// Versión de la interfaz del portal, si existe (`None` si no hay portal o no la implementa).
async fn version(interface: &str) -> Option<u32> {
    let connection = connection()?;
    let reply = connection
        .call_future(
            Some(DESTINATION),
            PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(interface, "version").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5_000,
        )
        .await
        .ok()?;
    reply.child_value(0).as_variant()?.get::<u32>()
}

// ---- Segundo plano -----------------------------------------------------------------------------

/// Lo que el sistema permite tras `RequestBackground`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    pub background: bool,
    pub autostart: bool,
}

/// Pide seguir en segundo plano (y, con `autostart`, iniciar con la sesión ejecutando `aediles
/// --background`). Devuelve lo que el sistema permite; sin portal, `None`.
pub async fn request_background(reason: &str, autostart: bool) -> Option<Grant> {
    let connection = connection()?;
    let reason = reason.to_owned();
    let result = request(&connection, BACKGROUND, "RequestBackground", move |options| {
        options.insert("reason", &reason);
        options.insert("autostart", autostart);
        options.insert("commandline", vec!["aediles".to_owned(), "--background".to_owned()]);
        options.insert("dbus-activatable", false);
        tuple(["".to_variant(), options.end()])
    })
    .await;
    match result {
        Ok((0, results)) => Some(Grant {
            background: results.lookup::<bool>("background").ok().flatten().unwrap_or(true),
            autostart: results.lookup::<bool>("autostart").ok().flatten().unwrap_or(autostart),
        }),
        // 1: la persona no lo permite; 2: el portal no ha podido (p. ej. una aplicación sin
        // empaquetar que no sabe identificar), como si no estuviera
        Ok((1, _)) => Some(Grant { background: false, autostart: false }),
        Ok((code, _)) => {
            tracing::info!("the background portal could not answer (response {code})");
            None
        }
        Err(e) => {
            tracing::info!("the background portal is not available: {e}");
            None
        }
    }
}

/// Texto que el sistema muestra junto a la aplicación en «Aplicaciones en segundo plano».
pub async fn set_background_status(message: String) {
    let Some(connection) = connection() else { return };
    let options = VariantDict::new(None);
    options.insert("message", message.as_str());
    let _ = connection
        .call_future(
            Some(DESTINATION),
            PATH,
            BACKGROUND,
            "SetStatus",
            Some(&tuple([options.end()])),
            None,
            gio::DBusCallFlags::NONE,
            5_000,
        )
        .await;
}

// ---- Atajos globales ---------------------------------------------------------------------------

thread_local! {
    /// Sesión de atajos abierta y la suscripción a `Activated` (se cierran al soltarlas).
    static SHORTCUTS_SESSION: RefCell<Option<(String, gio::SignalSubscription)>> = const { RefCell::new(None) };
}

/// Si el sistema ofrece atajos globales a las aplicaciones.
pub async fn shortcuts_available() -> bool {
    version(SHORTCUTS).await.is_some()
}

/// Por qué no se registró el atajo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindError {
    /// La persona cerró el diálogo del sistema sin elegir teclas.
    Cancelled,
    /// No hay portal o falló.
    Unavailable,
}

/// Registra el atajo de captura: el sistema pregunta qué teclas usar (propone Ctrl+Alt+A) y,
/// al pulsarlas, llama a `on_activated`. Devuelve las teclas elegidas, como las describe el
/// sistema, si las dice.
pub async fn bind_capture_shortcut(
    description: &str,
    on_activated: impl Fn() + 'static,
) -> Result<Option<String>, BindError> {
    unbind_shortcuts().await;
    let Some(connection) = connection() else { return Err(BindError::Unavailable) };
    let session_token = next_token();
    let created = request(&connection, SHORTCUTS, "CreateSession", move |options| {
        options.insert("session_handle_token", &session_token);
        tuple([options.end()])
    })
    .await;
    let session = match created {
        Ok((0, results)) => session_handle(&results),
        Ok((1, _)) => return Err(BindError::Cancelled),
        Ok(_) => None,
        Err(e) => {
            tracing::info!("the global shortcuts portal is not available: {e}");
            None
        }
    };
    let Some(session) = session else { return Err(BindError::Unavailable) };

    // Se escucha antes de registrar, por si se pulsa enseguida
    let handle = session.clone();
    let subscription = connection.subscribe_to_signal(
        Some(DESTINATION),
        Some(SHORTCUTS),
        Some("Activated"),
        Some(PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            let parameters = signal.parameters;
            let session = parameters.try_child_value(0).and_then(|v| v.str().map(str::to_owned));
            let id = parameters.try_child_value(1).and_then(|v| v.str().map(str::to_owned));
            if session.as_deref() == Some(handle.as_str()) && id.as_deref() == Some(CAPTURE_SHORTCUT) {
                on_activated();
            }
        },
    );
    SHORTCUTS_SESSION.with(|s| *s.borrow_mut() = Some((session.clone(), subscription)));

    let description = description.to_owned();
    let session_path = session.clone();
    let bound = request(&connection, SHORTCUTS, "BindShortcuts", move |options| {
        let shortcut = VariantDict::new(None);
        shortcut.insert("description", &description);
        shortcut.insert("preferred_trigger", "CTRL+ALT+a");
        let shortcuts = shortcuts_variant(CAPTURE_SHORTCUT, &shortcut);
        let path =
            glib::variant::ObjectPath::try_from(session_path.as_str()).expect("the portal returns an object path");
        tuple([path.to_variant(), shortcuts, "".to_variant(), options.end()])
    })
    .await;
    match bound {
        Ok((0, results)) => Ok(trigger_description(&results)),
        Ok((code, _)) => {
            tracing::info!("the global shortcut was not bound (response {code})");
            unbind_shortcuts().await;
            Err(if code == 1 { BindError::Cancelled } else { BindError::Unavailable })
        }
        Err(e) => {
            tracing::info!("could not bind the global shortcut: {e}");
            unbind_shortcuts().await;
            Err(BindError::Unavailable)
        }
    }
}

/// El identificador de la sesión creada: una ruta de objeto (algunas versiones, una cadena).
fn session_handle(results: &VariantDict) -> Option<String> {
    let value = results.lookup_value("session_handle", None)?;
    value.str().map(str::to_owned).or_else(|| value.get::<glib::variant::ObjectPath>().map(|p| p.as_str().to_owned()))
}

/// La descripción de las teclas del atajo de captura en la respuesta de `BindShortcuts`
/// (`shortcuts`: `a(sa{sv})`, con `trigger_description`).
fn trigger_description(results: &VariantDict) -> Option<String> {
    let shortcuts = results.lookup_value("shortcuts", None)?;
    shortcuts.iter().find_map(|shortcut| {
        let id = shortcut.try_child_value(0)?;
        if id.str() != Some(CAPTURE_SHORTCUT) {
            return None;
        }
        let properties = shortcut.try_child_value(1)?;
        let properties =
            if properties.type_() == glib::VariantTy::VARIANT { properties.as_variant()? } else { properties };
        let properties = VariantDict::new(Some(&properties));
        properties.lookup::<String>("trigger_description").ok().flatten().filter(|t| !t.is_empty())
    })
}

/// Cierra la sesión de atajos: el atajo deja de funcionar hasta que se vuelva a registrar.
pub async fn unbind_shortcuts() {
    let Some((session, subscription)) = SHORTCUTS_SESSION.with(|s| s.borrow_mut().take()) else { return };
    drop(subscription);
    if let Some(connection) = connection() {
        let _ = connection
            .call_future(
                Some(DESTINATION),
                &session,
                "org.freedesktop.portal.Session",
                "Close",
                None,
                None,
                gio::DBusCallFlags::NONE,
                5_000,
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_unique_and_valid_path_elements() {
        let (a, b) = (next_token(), next_token());
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn builds_the_exact_signatures() {
        let options = VariantDict::new(None);
        options.insert("reason", "x");
        assert_eq!(tuple(["".to_variant(), options.end()]).type_().as_str(), "(sa{sv})");
        assert_eq!(tuple([options.end()]).type_().as_str(), "(a{sv})");
        let path = glib::variant::ObjectPath::try_from("/a/b").unwrap();
        let bind =
            tuple([path.to_variant(), shortcuts_variant(CAPTURE_SHORTCUT, &options), "".to_variant(), options.end()]);
        assert_eq!(bind.type_().as_str(), "(oa(sa{sv})sa{sv})");
    }

    #[test]
    fn reads_the_portal_responses() {
        // CreateSession: la sesión es una ruta de objeto o una cadena
        let path = glib::variant::ObjectPath::try_from("/org/freedesktop/portal/desktop/session/1_2/aediles1").unwrap();
        let results = VariantDict::new(None);
        results.insert_value("session_handle", &path.to_variant());
        assert_eq!(session_handle(&results).as_deref(), Some(path.as_str()));
        let results = VariantDict::new(None);
        results.insert("session_handle", "/org/x");
        assert_eq!(session_handle(&results).as_deref(), Some("/org/x"));

        // BindShortcuts: las teclas elegidas para el atajo de captura
        let properties = VariantDict::new(None);
        properties.insert("description", "Add");
        properties.insert("trigger_description", "Ctrl+Alt+A");
        let shortcuts = shortcuts_variant(CAPTURE_SHORTCUT, &properties);
        assert_eq!(shortcuts.type_().as_str(), "a(sa{sv})");
        let results = VariantDict::new(None);
        results.insert_value("shortcuts", &shortcuts);
        assert_eq!(trigger_description(&results).as_deref(), Some("Ctrl+Alt+A"));
        assert_eq!(trigger_description(&VariantDict::new(None)), None);
    }
}
