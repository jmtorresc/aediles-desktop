//! Proveedor de búsqueda de GNOME Shell (`org.gnome.Shell.SearchProvider2`): al escribir en la
//! vista general aparecen las tarjetas y tableros que coinciden, con la misma búsqueda que la
//! aplicación (texto y filtros, docs/busqueda.md) y sobre la réplica local, así que funciona sin
//! conexión. GNOME Shell activa la aplicación por D-Bus (`--gapplication-service`) si no está
//! abierta: entonces no abre ventana y lee la réplica guardada; se cierra sola por inactividad.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use aediles_core::replica::Replica;
use aediles_core::search::{self, QuickHit};
use gettextrs::gettext;
use gtk::gio;
use gtk::glib::{self, Variant};
use gtk::prelude::*;

use crate::application::AedilesApplication;
use crate::config::APP_ID;
use crate::window::Target;

pub const OBJECT_PATH: &str = "/com/jamonete/Aediles/SearchProvider";

/// Resultados como mucho (GNOME Shell enseña unos pocos por aplicación).
const LIMIT: usize = 6;

/// La réplica leída del disco (sin sesión abierta), y si hay sesión en el llavero, se vuelven a
/// leer pasados unos segundos.
const LOCAL_TTL: Duration = Duration::from_secs(20);

/// Segundos que sigue abierta tras la última llamada de GNOME Shell.
const KEEP_ALIVE: u32 = 30;

const INTERFACE: &str = r#"
<node>
  <interface name="org.gnome.Shell.SearchProvider2">
    <method name="GetInitialResultSet">
      <arg type="as" name="terms" direction="in"/>
      <arg type="as" name="results" direction="out"/>
    </method>
    <method name="GetSubsearchResultSet">
      <arg type="as" name="previous_results" direction="in"/>
      <arg type="as" name="terms" direction="in"/>
      <arg type="as" name="results" direction="out"/>
    </method>
    <method name="GetResultMetas">
      <arg type="as" name="identifiers" direction="in"/>
      <arg type="aa{sv}" name="metas" direction="out"/>
    </method>
    <method name="ActivateResult">
      <arg type="s" name="identifier" direction="in"/>
      <arg type="as" name="terms" direction="in"/>
      <arg type="u" name="timestamp" direction="in"/>
    </method>
    <method name="LaunchSearch">
      <arg type="as" name="terms" direction="in"/>
      <arg type="u" name="timestamp" direction="in"/>
    </method>
  </interface>
</node>"#;

/// Exporta el proveedor en la conexión de la aplicación (desde `dbus_register`).
pub fn register(
    app: &AedilesApplication,
    connection: &gio::DBusConnection,
) -> Result<gio::RegistrationId, glib::Error> {
    let node = gio::DBusNodeInfo::for_xml(INTERFACE)?;
    let interface = node.lookup_interface("org.gnome.Shell.SearchProvider2").expect("the interface is in the XML");
    let app = app.downgrade();
    connection
        .register_object(OBJECT_PATH, &interface)
        .method_call(move |_, _, _, _, method, parameters, invocation| {
            let Some(app) = app.upgrade() else { return };
            keep_alive(&app);
            match method {
                // Las búsquedas responden tras comprobar la sesión (el llavero se lee aparte)
                "GetInitialResultSet" | "GetSubsearchResultSet" => {
                    let index = if method == "GetInitialResultSet" { 0 } else { 1 };
                    let terms = parameters.child_value(index).get::<Vec<String>>().unwrap_or_default();
                    glib::spawn_future_local(async move {
                        let found = if signed_in().await { results(&terms) } else { Vec::new() };
                        invocation.return_value(Some(&(found,).to_variant()));
                    });
                }
                "GetResultMetas" => {
                    let ids = parameters.child_value(0).get::<Vec<String>>().unwrap_or_default();
                    glib::spawn_future_local(async move {
                        let found = if signed_in().await { metas(&ids) } else { Vec::new() };
                        invocation.return_value(Some(&(found,).to_variant()));
                    });
                }
                "ActivateResult" => {
                    let id = parameters.child_value(0).get::<String>().unwrap_or_default();
                    invocation.return_value(None);
                    let target = if let Some(card) = id.strip_prefix("card:") {
                        Target::Card(card.to_owned())
                    } else if let Some(board) = id.strip_prefix("board:") {
                        Target::Board(board.to_owned())
                    } else {
                        return;
                    };
                    app.show_target(target);
                }
                "LaunchSearch" => {
                    let terms = parameters.child_value(0).get::<Vec<String>>().unwrap_or_default();
                    invocation.return_value(None);
                    app.show_target(Target::Search(terms.join(" ")));
                }
                _ => invocation.return_error(gio::DBusError::UnknownMethod, "unknown method"),
            }
        })
        .build()
}

/// Activada solo para buscar, la aplicación sigue un rato tras la última búsqueda (GNOME Shell
/// pide varias seguidas mientras se escribe) y después termina sola, salvo que la retenga una
/// ventana (también la oculta del segundo plano).
fn keep_alive(app: &AedilesApplication) {
    thread_local! {
        static HOLD: RefCell<Option<(gio::ApplicationHoldGuard, glib::SourceId)>> = const { RefCell::new(None) };
    }
    let guard = app.hold();
    let source = glib::timeout_add_seconds_local_once(KEEP_ALIVE, || {
        HOLD.with(|h| h.borrow_mut().take());
    });
    if let Some((_, previous)) = HOLD.with(|h| h.borrow_mut().replace((guard, source))) {
        previous.remove();
    }
}

/// Si hay sesión: la abierta o, si la aplicación se abrió solo para buscar, la del llavero (la
/// réplica guardada puede seguir en disco tras caducar la sesión, y entonces no se busca).
async fn signed_in() -> bool {
    if crate::window::current_session().is_some() {
        return true;
    }
    thread_local! {
        static CHECKED: std::cell::Cell<Option<(Instant, bool)>> = const { std::cell::Cell::new(None) };
    }
    if let Some((at, signed_in)) = CHECKED.with(std::cell::Cell::get)
        && at.elapsed() < LOCAL_TTL
    {
        return signed_in;
    }
    let stored = crate::runtime::run(async { crate::secrets::load().await.map_err(aediles_core::Error::Data) }).await;
    let signed_in = matches!(stored, Ok(Some(_)));
    CHECKED.with(|c| c.set(Some((Instant::now(), signed_in))));
    signed_in
}

thread_local! {
    /// La réplica leída del disco cuando la aplicación se abrió solo para buscar, y cuándo.
    static LOCAL: RefCell<Option<(Instant, Replica)>> = const { RefCell::new(None) };
}

/// Suelta la copia de la réplica leída del disco (al haber sesión y al cerrarla): no debe
/// quedarse en memoria una segunda réplica, ni datos de una cuenta que ya ha salido.
pub fn forget_local() {
    LOCAL.with(|cell| cell.borrow_mut().take());
}

/// Con la réplica de la sesión abierta o, si la aplicación se abrió solo para buscar, con la
/// guardada en disco. Sin sesión iniciada no hay nada que buscar.
fn with_replica<R>(f: impl FnOnce(&Replica) -> R) -> Option<R> {
    if let Some(session) = crate::window::current_session() {
        // Con sesión ya no hace falta la copia leída del disco
        forget_local();
        let replica = session.replica();
        return replica.me.is_some().then(|| f(&replica));
    }
    LOCAL.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.as_ref().is_none_or(|(read, _)| read.elapsed() > LOCAL_TTL) {
            *cell = crate::session::open_local_replica().map(|replica| (Instant::now(), replica));
        }
        cell.as_ref().filter(|(_, replica)| replica.me.is_some()).map(|(_, replica)| f(replica))
    })
}

fn results(terms: &[String]) -> Vec<String> {
    let query = terms.join(" ");
    if query.trim().is_empty() {
        return Vec::new();
    }
    with_replica(|replica| search::quick(replica, &query, &search::now(), LIMIT).iter().map(QuickHit::key).collect())
        .unwrap_or_default()
}

fn metas(ids: &[String]) -> Vec<HashMap<String, Variant>> {
    with_replica(|replica| {
        ids.iter()
            .filter_map(|id| search::quick_hit(replica, id).map(|hit| (id, hit)))
            .map(|(id, hit)| {
                let (name, description) = texts(&hit);
                HashMap::from([
                    ("id".to_owned(), id.to_variant()),
                    ("name".to_owned(), name.to_variant()),
                    ("description".to_owned(), description.to_variant()),
                    ("gicon".to_owned(), APP_ID.to_variant()),
                ])
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Nombre y descripción de un resultado: «título · #n» y «tablero › lista» (o «Bandeja de
/// entrada»); un tablero, con su espacio de trabajo.
pub fn texts(hit: &QuickHit) -> (String, String) {
    match hit {
        QuickHit::Board { name, workspace, .. } => {
            (name.clone(), workspace.clone().unwrap_or_else(|| gettext("Board")))
        }
        QuickHit::Card { title, number, board, list, .. } => {
            let name = match number {
                Some(n) => format!("{title} · #{n}"),
                None => title.clone(),
            };
            let place = match (board, list) {
                (Some(board), Some(list)) => format!("{board} › {list}"),
                (Some(board), None) => board.clone(),
                _ => gettext("Inbox"),
            };
            (name, place)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_cards_and_boards() {
        let card = QuickHit::Card {
            id: "a".into(),
            title: "Preparar la demo".into(),
            number: Some(7),
            board: Some("Lanzamiento".into()),
            list: Some("Pendientes".into()),
        };
        assert_eq!(texts(&card), ("Preparar la demo · #7".into(), "Lanzamiento › Pendientes".into()));
        let board = QuickHit::Board { id: "b".into(), name: "Lanzamiento".into(), workspace: Some("Equipo".into()) };
        assert_eq!(texts(&board), ("Lanzamiento".into(), "Equipo".into()));
    }

    #[test]
    fn the_interface_parses() {
        let node = gio::DBusNodeInfo::for_xml(INTERFACE).unwrap();
        let interface = node.lookup_interface("org.gnome.Shell.SearchProvider2").unwrap();
        assert!(interface.lookup_method("GetResultMetas").is_some());
    }
}
