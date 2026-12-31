//! Sesión con un servidor: une la réplica local, la API, el tiempo real y la interfaz.
//!
//! - Toda acción del usuario pasa por [`Session::apply`]: se aplica en la réplica al momento,
//!   se encola y se envía en segundo plano. Sin red, la cola espera (persistida) y se
//!   reintenta con espera creciente, al volver la red y cada 5 minutos.
//! - Los cambios del servidor llegan por el tiempo real y por `/sync`.
//! - Las vistas se suscriben con [`Session::connect`] y refrescan lo que les afecta.

use std::cell::{Cell, Ref, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use aediles_core::api::{self, Api, TokenListener};
use aediles_core::auth::Tokens;
use aediles_core::model::{
    ChangeOp, Id, Me, Notification, OpError, OpResult, SavedSearch, ServerConfig, UserSummary, Viewer, WireOp,
};
use aediles_core::moderation::{self, Report};
use aediles_core::realtime::{Realtime, RealtimeEvent};
use aediles_core::replica::{Changes, Followup, Notice, Replica};
use aediles_core::store::Store;
use aediles_core::url::Url;
use aediles_core::{Error, Result};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::runtime::{run, runtime};
use crate::secrets::{self, StoredSession};

/// Cada cuánto se pide `/sync` aunque el tiempo real esté conectado.
const PERIODIC_SYNC: u32 = 300;

/// Una imagen que no se pudo descargar se vuelve a pedir pasado este tiempo.
const TEXTURE_RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum Event {
    Changed(Rc<Changes>),
    /// Ha cambiado la conexión o la cola pendiente.
    Status,
    Notice(Notice),
    /// Aviso nuevo recibido en este momento (para la notificación de escritorio).
    Notification(Box<Notification>),
    /// La sesión ya no es válida (revocada o cerrada).
    SignedOut,
    /// Ha cambiado quién ve un tablero (docs/sincronizacion.md#presencia).
    Presence(String),
    /// Hay que aceptar los términos de uso antes de seguir, o ya se han aceptado
    /// ([`Session::needs_terms`]).
    Terms,
}

/// Qué hacer con un lote de la cola que `/sync/ops` no ha aceptado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchFailure {
    /// La sesión ya no vale.
    SignedOut,
    /// Faltan por aceptar los términos de uso: el lote se queda en la cola, tal cual, hasta
    /// que se acepten.
    TermsRequired,
    /// Sin red o el servidor no puede ahora: se reintenta con la espera creciente.
    Retry,
    /// El lote entero no es válido: se descarta para no bloquear la cola.
    Discard,
}

fn batch_failure(error: &Error) -> BatchFailure {
    match error {
        Error::Unauthorized => BatchFailure::SignedOut,
        e if e.is_terms_required() => BatchFailure::TermsRequired,
        e if e.is_transient() => BatchFailure::Retry,
        _ => BatchFailure::Discard,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Online,
    Connecting,
    Offline,
}

type Listener = Rc<dyn Fn(&Session, &Event)>;
type TextureWaiter = Box<dyn FnOnce(gdk::Texture)>;

pub struct Inner {
    replica: RefCell<Replica>,
    api: Api,
    http: aediles_core::reqwest::Client,
    server: Url,
    config: RefCell<Option<ServerConfig>>,
    connection: Cell<Connection>,
    /// Sin conexión porque no se puede verificar el certificado del servidor.
    untrusted: Cell<bool>,
    flushing: Cell<bool>,
    syncing: Cell<bool>,
    sync_again: Cell<bool>,
    retry_delay: Cell<u32>,
    retry_source: RefCell<Option<glib::SourceId>>,
    periodic_source: RefCell<Option<glib::SourceId>>,
    network_handler: RefCell<Option<glib::SignalHandlerId>>,
    realtime: RefCell<Option<Realtime>>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next_listener: Cell<u64>,
    signed_out: Cell<bool>,
    /// Lo último que se avisó de [`Session::needs_terms`], para avisar solo cuando cambia.
    terms_pending: Cell<bool>,
    /// Se está preguntando al servidor por los términos (tras un `terms_required`).
    checking_terms: Cell<bool>,
    textures: RefCell<HashMap<String, gdk::Texture>>,
    /// Quienes esperan una imagen que se está descargando, por dirección.
    texture_waiters: RefCell<HashMap<String, Vec<TextureWaiter>>>,
    /// Las que fallaron y cuándo: no se vuelven a pedir hasta pasado un rato.
    texture_failures: RefCell<HashMap<String, Instant>>,
    presence: RefCell<Presence>,
}

/// Presencia (docs/sincronizacion.md#presencia): el tablero y la tarjeta que se ven aquí, que
/// se avisan a la API cada `heartbeat` segundos, y quién más ve cada tablero.
#[derive(Default)]
struct Presence {
    board: Option<Id>,
    card: Option<Id>,
    editing: Option<String>,
    heartbeat: u64,
    source: Option<glib::SourceId>,
    viewers: HashMap<Id, Vec<Viewer>>,
}

#[derive(Clone)]
pub struct Session(Rc<Inner>);

#[derive(Clone)]
pub struct WeakSession(Weak<Inner>);

impl WeakSession {
    pub fn upgrade(&self) -> Option<Session> {
        self.0.upgrade().map(Session)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(source) = self.retry_source.take() {
            source.remove();
        }
        if let Some(source) = self.periodic_source.take() {
            source.remove();
        }
        if let Some(source) = self.presence.borrow_mut().source.take() {
            source.remove();
        }
        if let Some(handler) = self.network_handler.take() {
            gio::NetworkMonitor::default().disconnect(handler);
        }
    }
}

fn store_path() -> std::path::PathBuf {
    glib::user_data_dir().join("aediles").join("replica.db")
}

/// La réplica guardada, solo para leerla (el proveedor de búsqueda de GNOME Shell, cuando la
/// aplicación se ha abierto solo para buscar). Tras cerrar sesión está vacía.
pub fn open_local_replica() -> Option<Replica> {
    let path = store_path();
    if !path.exists() {
        return None;
    }
    Store::open(&path).and_then(Replica::open).map_err(|e| tracing::warn!("could not read the local data: {e}")).ok()
}

/// Borra los datos locales (al cerrar sesión sin una sesión abierta).
pub fn forget_local_data() {
    if let Ok(store) = Store::open(&store_path()) {
        let _ = store.clear();
    }
    crate::backgrounds::forget();
    crate::covers::forget();
    crate::widgets::preview_dialog::forget();
    crate::search_provider::forget_local();
}

impl Session {
    /// Abre la réplica guardada y prepara la API con los tokens. No hace peticiones todavía.
    pub fn new(stored: &StoredSession) -> Result<Session> {
        let server = Url::parse(&stored.server).map_err(|e| Error::Data(e.to_string()))?;
        let http = api::http_client()?;
        let listener: TokenListener = {
            let server = stored.server.clone();
            let client_id = stored.client_id.clone();
            std::sync::Arc::new(move |tokens: Option<Tokens>| {
                let session =
                    tokens.map(|tokens| StoredSession { server: server.clone(), client_id: client_id.clone(), tokens });
                // Contada desde ya, antes de que la tarea empiece (ver `secrets::PendingWrite`)
                let pending = secrets::PendingWrite::start();
                tokio::spawn(async move {
                    let _pending = pending;
                    if let Err(e) = secrets::save(session).await {
                        tracing::warn!("could not update the session in the keyring: {e}");
                    }
                });
            })
        };
        let api = Api::new(http.clone(), server.clone(), stored.client_id.clone(), stored.tokens.clone(), listener);
        api.set_language(&crate::application::language());
        let replica = match Store::open(&store_path()) {
            Ok(store) => Replica::open(store).unwrap_or_else(|e| {
                tracing::warn!("could not read the local data: {e}");
                Replica::in_memory()
            }),
            Err(e) => {
                tracing::warn!("could not open the local data: {e}");
                Replica::in_memory()
            }
        };
        Ok(Session(Rc::new(Inner {
            replica: RefCell::new(replica),
            api,
            http,
            server,
            config: RefCell::new(None),
            connection: Cell::new(Connection::Connecting),
            untrusted: Cell::new(false),
            flushing: Cell::new(false),
            syncing: Cell::new(false),
            sync_again: Cell::new(false),
            retry_delay: Cell::new(1),
            retry_source: RefCell::new(None),
            periodic_source: RefCell::new(None),
            network_handler: RefCell::new(None),
            realtime: RefCell::new(None),
            listeners: RefCell::new(Vec::new()),
            next_listener: Cell::new(1),
            signed_out: Cell::new(false),
            terms_pending: Cell::new(false),
            checking_terms: Cell::new(false),
            textures: RefCell::new(HashMap::new()),
            texture_waiters: RefCell::new(HashMap::new()),
            texture_failures: RefCell::new(HashMap::new()),
            presence: RefCell::new(Presence::default()),
        })))
    }

    /// Si es la misma sesión (no otra con la misma cuenta).
    pub fn is(&self, other: &Session) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn downgrade(&self) -> WeakSession {
        WeakSession(Rc::downgrade(&self.0))
    }

    pub fn replica(&self) -> Ref<'_, Replica> {
        self.0.replica.borrow()
    }

    pub fn api(&self) -> Api {
        self.0.api.clone()
    }

    pub fn config(&self) -> Option<ServerConfig> {
        self.0.config.borrow().clone()
    }

    /// Dirección del servidor de la sesión.
    pub fn server(&self) -> String {
        self.0.server.to_string()
    }

    /// El servidor ya no admite esta versión de la aplicación (docs/personalizacion.md#versiones-de-las-aplicaciones).
    pub fn requires_update(&self) -> bool {
        self.0.config.borrow().as_ref().is_some_and(|c| c.requires_update(crate::config::VERSION))
    }

    pub fn me(&self) -> Option<Me> {
        self.0.replica.borrow().me.clone()
    }

    pub fn connection(&self) -> Connection {
        self.0.connection.get()
    }

    /// Sin conexión porque el certificado del servidor no se puede verificar (no por la red).
    pub fn untrusted(&self) -> bool {
        self.0.untrusted.get()
    }

    pub fn pending(&self) -> usize {
        self.0.replica.borrow().pending_count()
    }

    /// Tiene datos guardados con los que mostrar la interfaz sin esperar a la red.
    pub fn has_local_data(&self) -> bool {
        let replica = self.0.replica.borrow();
        replica.me.is_some() && replica.cursor > 0
    }

    // ---- Suscripciones -----------------------------------------------------------------

    pub fn connect(&self, f: impl Fn(&Session, &Event) + 'static) -> u64 {
        let id = self.0.next_listener.get();
        self.0.next_listener.set(id + 1);
        self.0.listeners.borrow_mut().push((id, Rc::new(f)));
        id
    }

    pub fn disconnect(&self, id: u64) {
        self.0.listeners.borrow_mut().retain(|(i, _)| *i != id);
    }

    /// Da un tablero por cambiado sin tocar sus datos, para que lo vuelvan a pintar quienes lo
    /// muestran (por ejemplo, cuando acaba de llegar la imagen de su fondo).
    pub fn touch_board(&self, board_id: &str) {
        let mut changes = Changes::default();
        changes.boards.insert(board_id.to_owned());
        self.emit(&Event::Changed(Rc::new(changes)));
    }

    fn emit(&self, event: &Event) {
        let listeners: Vec<Listener> = self.0.listeners.borrow().iter().map(|(_, l)| l.clone()).collect();
        for listener in listeners {
            listener(self, event);
        }
    }

    fn publish(&self, changes: Changes) {
        let queue_changed = changes.queue;
        let profile_changed = changes.structure;
        if !changes.is_empty() {
            self.emit(&Event::Changed(Rc::new(changes)));
        }
        // El perfil dice si los términos están aceptados
        if profile_changed {
            self.update_terms();
        }
        if queue_changed {
            self.emit(&Event::Status);
        }
    }

    fn set_connection(&self, connection: Connection) {
        if connection == Connection::Online {
            self.0.untrusted.set(false);
        }
        let previous = self.0.connection.replace(connection);
        if previous != connection {
            self.emit(&Event::Status);
            // Sin conexión no se sabe quién mira; al volver se pregunta otra vez
            if connection == Connection::Online {
                self.send_presence();
            } else {
                self.forget_viewers();
            }
        }
    }

    /// Sin conexión por un error transitorio; se anota si es por el certificado del servidor.
    fn went_offline(&self, error: &Error) {
        let untrusted = matches!(error, Error::Certificate(_));
        let changed = self.0.untrusted.replace(untrusted) != untrusted;
        if changed && untrusted {
            tracing::warn!("{error}");
        }
        if self.0.connection.replace(Connection::Offline) != Connection::Offline || changed {
            self.emit(&Event::Status);
        }
    }

    // ---- Acciones ------------------------------------------------------------------------

    /// Aplica una acción del usuario en la réplica y envía lo encolado.
    pub fn apply<R>(&self, f: impl FnOnce(&mut Replica) -> R) -> R {
        let (result, changes) = {
            let mut replica = self.0.replica.borrow_mut();
            let result = f(&mut replica);
            (result, replica.take_changes())
        };
        let queued = changes.queue;
        self.publish(changes);
        if queued {
            self.flush();
        }
        result
    }

    // ---- Arranque ------------------------------------------------------------------------

    /// La sesión es nueva y lo guardado puede ser de otra cuenta: queda anotado hasta que
    /// [`Self::connect_to_server`] lo compruebe, aunque la aplicación se cierre antes.
    pub fn mark_unverified(&self) {
        self.0.replica.borrow().set_unverified(true);
    }

    /// Un inicio de sesión anterior no llegó a comprobar la cuenta.
    pub fn unverified(&self) -> bool {
        self.0.replica.borrow().unverified()
    }

    /// Conecta con el servidor: comprueba la cuenta (tras iniciar sesión), sincroniza, envía
    /// la cola pendiente y abre el tiempo real.
    pub async fn connect_to_server(&self, fresh_login: bool) -> Result<()> {
        let account = self.0.server.to_string();
        if fresh_login {
            let api = self.api();
            let me: Me = serde_json::from_value(run(async move { api.me().await }).await?)?;
            let replica_me = self.me().map(|m| m.id);
            let same_account =
                self.0.replica.borrow().account().as_deref() == Some(&account) && replica_me.as_deref() == Some(&me.id);
            if !same_account {
                self.apply(Replica::reset);
            }
            self.apply(|r| r.set_me(me));
            self.0.replica.borrow().set_unverified(false);
        }
        self.0.replica.borrow().set_account(&account);
        self.load_config().await;
        if self.0.replica.borrow().cursor == 0 {
            self.bootstrap().await?;
        } else {
            // El perfil solo llega con el arranque completo: se pide para saber si los términos
            // de uso siguen aceptados y a quién se ha bloqueado desde otro dispositivo
            if !fresh_login {
                self.refresh_me().await?;
            }
            self.sync_now().await?;
        }
        self.set_connection(Connection::Online);
        self.start_background();
        Ok(())
    }

    async fn load_config(&self) {
        if let Err(e) = self.fetch_config().await {
            tracing::warn!("could not read the server configuration: {e}");
        }
    }

    async fn fetch_config(&self) -> Result<()> {
        let (http, server) = (self.0.http.clone(), self.0.server.clone());
        let config = run(async move { api::server_config(&http, &server).await }).await?;
        if config.requires_update(crate::config::VERSION) {
            tracing::warn!("the server needs a newer version of the application than {}", crate::config::VERSION);
        }
        *self.0.config.borrow_mut() = Some(config);
        // Los avisos (versión antigua) dependen de la configuración
        self.emit(&Event::Status);
        self.update_terms();
        Ok(())
    }

    /// Pide el perfil (`/me`) y lo guarda con la réplica.
    async fn refresh_me(&self) -> Result<()> {
        let api = self.api();
        let me: Me = serde_json::from_value(run(async move { api.me().await }).await?)?;
        self.apply(|r| r.set_me(me));
        Ok(())
    }

    /// Sin red al arrancar: se trabaja con la réplica y se reintenta en segundo plano.
    pub fn start_offline(&self, error: &Error) {
        self.went_offline(error);
        self.start_background();
        self.schedule_retry();
    }

    fn start_background(&self) {
        if self.0.periodic_source.borrow().is_none() {
            let weak = self.downgrade();
            let source = glib::timeout_add_seconds_local(PERIODIC_SYNC, move || {
                let Some(session) = weak.upgrade() else { return glib::ControlFlow::Break };
                session.sync();
                glib::ControlFlow::Continue
            });
            *self.0.periodic_source.borrow_mut() = Some(source);
        }
        if self.0.network_handler.borrow().is_none() {
            let weak = self.downgrade();
            let handler = gio::NetworkMonitor::default().connect_network_changed(move |_, available| {
                if let Some(session) = weak.upgrade()
                    && available
                {
                    session.retry_now();
                }
            });
            *self.0.network_handler.borrow_mut() = Some(handler);
        }
        self.start_realtime();
        self.flush();
        self.load_notifications();
        self.load_missing_boards();
    }

    async fn bootstrap(&self) -> Result<()> {
        let api = self.api();
        let data = run(async move { api.bootstrap().await }).await?;
        self.apply(|r| r.apply_bootstrap(data));
        Ok(())
    }

    // ---- Envío de la cola ------------------------------------------------------------------

    /// Envía las operaciones pendientes en lotes, en orden.
    pub fn flush(&self) {
        // Sin aceptar los términos el servidor rechaza cualquier escritura: la cola espera
        if self.0.flushing.get() || self.0.signed_out.get() || self.pending() == 0 || self.needs_terms() {
            return;
        }
        self.0.flushing.set(true);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            loop {
                let Some(session) = weak.upgrade() else { return };
                let batch = session.0.replica.borrow().next_batch();
                if batch.is_empty() {
                    break;
                }
                let api = session.api();
                let sent = batch.clone();
                drop(session);
                let result = run(async move { api.ops(&sent).await }).await;
                let Some(session) = weak.upgrade() else { return };
                match result {
                    Ok(response) => {
                        let delay = session.0.retry_delay.get();
                        session.on_reachable();
                        session.settle(&batch, response.results);
                        // El servidor no pudo con alguna: sigue en su sitio de la cola y se reenvía
                        // más tarde, con la espera creciente (enseguida solo gastaría sus intentos)
                        if session.0.replica.borrow().awaits_retry(&batch) {
                            session.0.retry_delay.set(delay);
                            session.schedule_retry();
                            break;
                        }
                    }
                    Err(e) => match batch_failure(&e) {
                        BatchFailure::SignedOut => {
                            session.signed_out();
                            break;
                        }
                        BatchFailure::TermsRequired => {
                            // No se descarta nada: se envía al aceptar los términos (`run` ya
                            // ha avisado a la sesión, que pregunta al servidor y muestra la puerta)
                            tracing::info!("the pending changes wait until the terms of use are accepted");
                            break;
                        }
                        BatchFailure::Retry => {
                            tracing::info!("could not send the pending changes: {e}");
                            session.went_offline(&e);
                            session.schedule_retry();
                            break;
                        }
                        BatchFailure::Discard => {
                            // El lote entero no es válido (no debería ocurrir): se descarta para no bloquear la cola
                            tracing::warn!("the server refused a batch of changes: {e}");
                            let results = batch
                                .iter()
                                .map(|op| OpResult {
                                    op_id: op.op_id.clone(),
                                    status: "rejected".to_owned(),
                                    entity: None,
                                    error: Some(OpError { code: "validation".to_owned(), message: e.to_string() }),
                                    conflict: false,
                                })
                                .collect();
                            session.settle(&batch, results);
                        }
                    },
                }
            }
            if let Some(session) = weak.upgrade() {
                session.0.flushing.set(false);
                session.emit(&Event::Status);
            }
        });
    }

    fn settle(&self, batch: &[WireOp], results: Vec<OpResult>) {
        let notices = self.apply(|r| r.settle(batch, results));
        for notice in notices {
            self.emit(&Event::Notice(notice));
        }
    }

    // ---- Sincronización -----------------------------------------------------------------------

    /// Pide los cambios desde el cursor en segundo plano.
    pub fn sync(&self) {
        if self.0.signed_out.get() {
            return;
        }
        if self.0.syncing.get() {
            self.0.sync_again.set(true);
            return;
        }
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(session) = weak.upgrade() else { return };
            match session.sync_now().await {
                Ok(()) => session.on_reachable(),
                Err(Error::Unauthorized) => session.signed_out(),
                Err(e) if e.is_transient() => {
                    session.went_offline(&e);
                    session.schedule_retry();
                }
                Err(e) => tracing::warn!("synchronization failed: {e}"),
            }
        });
    }

    async fn sync_now(&self) -> Result<()> {
        if self.0.syncing.replace(true) {
            self.0.sync_again.set(true);
            return Ok(());
        }
        let result = self.sync_pages().await;
        self.0.syncing.set(false);
        if self.0.sync_again.replace(false) {
            self.sync();
        }
        result
    }

    async fn sync_pages(&self) -> Result<()> {
        if self.0.replica.borrow().cursor == 0 {
            return self.bootstrap().await;
        }
        loop {
            let cursor = self.0.replica.borrow().cursor;
            let api = self.api();
            let page = match run(async move { api.delta(cursor).await }).await {
                Err(Error::Api(e)) if e.status == 410 => return self.bootstrap().await,
                other => other?,
            };
            let mut boards = Vec::new();
            let notifications = self.apply(|r| {
                let mut fresh = Vec::new();
                for item in page.changes {
                    let is_new_notification = item.entity == "notification"
                        && item.op == ChangeOp::Upsert
                        && !r.notifications.contains_key(&item.id);
                    let id = item.id.clone();
                    for followup in r.apply_change(item) {
                        if let Followup::LoadBoard(board) = followup {
                            boards.push(board);
                        }
                    }
                    if is_new_notification && let Some(n) = r.notifications.get(&id) {
                        fresh.push(n.clone());
                    }
                }
                r.set_cursor(page.cursor);
                fresh
            });
            for notification in notifications.into_iter().filter(|n| n.read_at.is_none()) {
                self.emit(&Event::Notification(Box::new(notification)));
            }
            for board in boards {
                self.load_board_in_background(&board);
            }
            if !page.has_more {
                break;
            }
        }
        self.load_missing_boards();
        Ok(())
    }

    /// Descarga un tablero (contenido completo) para tenerlo disponible sin conexión.
    pub async fn load_board(&self, board_id: &str) -> Result<()> {
        let api = self.api();
        let id = board_id.to_owned();
        let data = run(async move { api.bootstrap_board(&id).await }).await?;
        self.apply(|r| r.apply_board(data));
        Ok(())
    }

    pub fn load_board_in_background(&self, board_id: &str) {
        let weak = self.downgrade();
        let board_id = board_id.to_owned();
        glib::spawn_future_local(async move {
            let Some(session) = weak.upgrade() else { return };
            match session.load_board(&board_id).await {
                Ok(()) => {}
                Err(Error::Api(e)) if e.status == 404 => session.apply(|r| r.purge_board(&board_id)),
                Err(e) => tracing::info!("could not download board {board_id}: {e}"),
            }
        });
    }

    /// Descarga uno a uno los tableros que aún no están en la réplica.
    fn load_missing_boards(&self) {
        let boards = self.0.replica.borrow().boards_to_load();
        if boards.is_empty() {
            return;
        }
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            for board in boards {
                let Some(session) = weak.upgrade() else { return };
                if session.0.replica.borrow().loaded_boards.contains(&board) {
                    continue;
                }
                if let Err(e) = session.load_board(&board).await {
                    tracing::info!("could not download board {board}: {e}");
                    if e.is_transient() {
                        return;
                    }
                }
            }
        });
    }

    pub fn load_notifications(&self) {
        let weak = self.downgrade();
        let api = self.api();
        glib::spawn_future_local(async move {
            if let Ok(items) = run(async move { api.notifications().await }).await
                && let Some(session) = weak.upgrade()
            {
                session.apply(|r| r.set_notifications(items));
            }
        });
    }

    /// Marca como leídos un aviso o todos (`None`).
    pub fn mark_read(&self, id: Option<&str>) {
        self.apply(|r| r.mark_read(id));
        let api = self.api();
        let id = id.map(str::to_owned);
        glib::spawn_future_local(async move {
            if let Err(e) = run(async move { api.read_notification(id.as_deref()).await }).await {
                tracing::info!("could not mark the notification as read: {e}");
            }
        });
    }

    /// Descarta un aviso o todos (`None`). Si el servidor no lo hace, vuelven a la lista.
    pub fn dismiss_notifications(&self, id: Option<&str>) {
        let removed = self.apply(|r| r.dismiss_notifications(id));
        if removed.is_empty() {
            return;
        }
        let (api, weak) = (self.api(), self.downgrade());
        let id = id.map(str::to_owned);
        glib::spawn_future_local(async move {
            if let Err(e) = run(async move { api.dismiss_notification(id.as_deref()).await }).await {
                tracing::info!("could not dismiss the notifications: {e}");
                if let Some(session) = weak.upgrade() {
                    session.apply(|r| r.restore_notifications(removed));
                    crate::window::toast(&gettextrs::gettext("The notification could not be dismissed"));
                }
            }
        });
    }

    /// Acepta o rechaza la invitación de un aviso. Al aceptar la de un tablero, devuelve su id, ya
    /// en la réplica. El servidor deja el aviso leído y con la respuesta.
    pub async fn answer_invitation(&self, id: &str, accept: bool) -> Result<Option<Id>> {
        let (api, id) = (self.api(), id.to_owned());
        let result = run(async move { api.answer_invitation(&id, accept).await }).await;
        // También si falla: puede que ya se hubiera respondido desde otro sitio o la retirasen
        if let Err(e) = self.sync_now().await {
            tracing::info!("could not synchronize after answering an invitation: {e}");
        }
        let board = result?;
        if let Some(board) = board.as_ref().filter(|b| !self.replica().boards.contains_key(*b)) {
            self.load_board(board).await?;
        }
        Ok(board)
    }

    /// Descarga los comentarios de una tarjeta.
    pub fn load_comments(&self, card_id: &str) {
        let weak = self.downgrade();
        let api = self.api();
        let card_id = card_id.to_owned();
        glib::spawn_future_local(async move {
            let id = card_id.clone();
            match run(async move { api.comments(&id).await }).await {
                Ok(comments) => {
                    if let Some(session) = weak.upgrade() {
                        session.apply(|r| r.set_comments(&card_id, comments));
                    }
                }
                Err(e) => tracing::info!("could not download the comments: {e}"),
            }
        });
    }

    // ---- Conexión ----------------------------------------------------------------------------

    fn on_reachable(&self) {
        self.0.retry_delay.set(1);
        if self.connection() == Connection::Offline {
            self.set_connection(Connection::Online);
            self.flush();
        }
    }

    fn schedule_retry(&self) {
        if self.0.retry_source.borrow().is_some() || self.0.signed_out.get() {
            return;
        }
        let delay = self.0.retry_delay.get();
        self.0.retry_delay.set((delay * 2).min(60));
        let weak = self.downgrade();
        let source = glib::timeout_add_seconds_local_once(delay, move || {
            if let Some(session) = weak.upgrade() {
                session.0.retry_source.borrow_mut().take();
                session.flush();
                session.sync();
            }
        });
        *self.0.retry_source.borrow_mut() = Some(source);
    }

    /// Reintenta al momento (volvió la red, el usuario lo pide o la ventana recupera el foco).
    pub fn retry_now(&self) {
        if let Some(source) = self.0.retry_source.borrow_mut().take() {
            source.remove();
        }
        self.0.retry_delay.set(1);
        if self.0.realtime.borrow().is_none() {
            self.start_realtime();
        }
        self.flush();
        self.sync();
    }

    fn start_realtime(&self) {
        if self.0.realtime.borrow().is_some() || self.0.signed_out.get() {
            return;
        }
        let Some(user_id) = self.me().map(|m| m.id) else { return };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(session) = weak.upgrade() else { return };
            if session.config().is_none() {
                session.load_config().await;
            }
            let Some(config) = session.config() else { return };
            if session.0.realtime.borrow().is_some() {
                return;
            }
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            let realtime = {
                let _guard = runtime().enter();
                Realtime::start(config.realtime, user_id, session.api(), sender)
            };
            *session.0.realtime.borrow_mut() = Some(realtime);
            drop(session);
            while let Some(event) = receiver.recv().await {
                let Some(session) = weak.upgrade() else { return };
                session.on_realtime(event);
            }
        });
    }

    fn on_realtime(&self, event: RealtimeEvent) {
        match event {
            RealtimeEvent::Change(item) => {
                let item = *item;
                let is_new_notification = item.entity == "notification"
                    && item.op == ChangeOp::Upsert
                    && !self.0.replica.borrow().notifications.contains_key(&item.id);
                let id = item.id.clone();
                let followups = self.apply(|r| r.apply_change(item));
                for followup in followups {
                    match followup {
                        Followup::Sync => self.sync(),
                        Followup::LoadBoard(board) => self.load_board_in_background(&board),
                    }
                }
                if is_new_notification {
                    let notification = self.0.replica.borrow().notifications.get(&id).cloned();
                    if let Some(n) = notification.filter(|n| n.read_at.is_none()) {
                        self.emit(&Event::Notification(Box::new(n)));
                    }
                }
            }
            RealtimeEvent::Connected { .. } => {
                self.on_reachable();
                self.set_connection(Connection::Online);
                // Tras (re)conectar se recupera lo que se haya perdido
                self.sync();
                self.flush();
            }
            RealtimeEvent::Presence { board_id, viewers } => self.set_viewers(&board_id, viewers),
            RealtimeEvent::Connecting | RealtimeEvent::Disconnected => {}
            RealtimeEvent::Unauthorized => self.signed_out(),
        }
    }

    // ---- Presencia (docs/sincronizacion.md#presencia) ------------------------------------------

    /// Quién más ve el tablero ahora (sin contarse); nada sin conexión.
    pub fn viewers(&self, board_id: &str) -> Vec<Viewer> {
        if self.connection() != Connection::Online {
            return Vec::new();
        }
        self.0.presence.borrow().viewers.get(board_id).cloned().unwrap_or_default()
    }

    /// Se empieza a ver un tablero: se avisa ya y después cada `heartbeat` segundos.
    pub fn enter_board(&self, board_id: &str) {
        let previous = {
            let mut p = self.0.presence.borrow_mut();
            let previous = p.board.replace(board_id.to_owned()).filter(|b| b != board_id);
            p.card = None;
            p.editing = None;
            previous
        };
        if let Some(previous) = previous {
            self.leave_on_server(&previous);
        }
        self.send_presence();
    }

    /// Se deja de ver el tablero (al cerrarlo o al abrir otro).
    pub fn leave_board(&self, board_id: &str) {
        {
            let mut p = self.0.presence.borrow_mut();
            if p.board.as_deref() != Some(board_id) {
                return;
            }
            p.board = None;
            p.card = None;
            p.editing = None;
            if let Some(source) = p.source.take() {
                source.remove();
            }
            p.heartbeat = 0;
        }
        self.leave_on_server(board_id);
    }

    /// La tarjeta abierta del tablero que se ve, y si se edita su título o su descripción.
    pub fn set_presence_card(&self, board_id: Option<&str>, card_id: Option<&str>, editing: Option<&str>) {
        let changed = {
            let mut p = self.0.presence.borrow_mut();
            if p.board.is_none() || p.board.as_deref() != board_id {
                return;
            }
            let editing = card_id.and(editing).map(str::to_owned);
            let changed = p.card.as_deref() != card_id || p.editing != editing;
            p.card = card_id.map(str::to_owned);
            p.editing = editing;
            changed
        };
        if changed {
            self.send_presence();
        }
    }

    fn leave_on_server(&self, board_id: &str) {
        let had = self.0.presence.borrow_mut().viewers.remove(board_id).is_some();
        if had {
            self.emit(&Event::Presence(board_id.to_owned()));
        }
        if self.connection() != Connection::Online {
            return;
        }
        let (api, board) = (self.api(), board_id.to_owned());
        glib::spawn_future_local(async move {
            let _ = run(async move { api.leave_presence(&board).await }).await;
        });
    }

    fn send_presence(&self) {
        let (board, card, editing) = {
            let p = self.0.presence.borrow();
            (p.board.clone(), p.card.clone(), p.editing.clone())
        };
        let Some(board) = board else { return };
        if self.connection() != Connection::Online || self.0.signed_out.get() {
            return;
        }
        let (api, weak) = (self.api(), self.downgrade());
        glib::spawn_future_local(async move {
            let target = board.clone();
            let result = run(async move { api.presence(&target, card.as_deref(), editing.as_deref()).await }).await;
            let Some(session) = weak.upgrade() else { return };
            // Mientras tanto se ha dejado el tablero: no se pinta nada
            if session.0.presence.borrow().board.as_deref() != Some(board.as_str()) {
                return;
            }
            if let Ok((viewers, heartbeat)) = result {
                session.set_viewers(&board, viewers);
                session.schedule_presence(heartbeat);
            }
        });
    }

    fn schedule_presence(&self, heartbeat: u64) {
        let mut p = self.0.presence.borrow_mut();
        if p.heartbeat == heartbeat && p.source.is_some() {
            return;
        }
        if let Some(source) = p.source.take() {
            source.remove();
        }
        p.heartbeat = heartbeat;
        let weak = self.downgrade();
        p.source = Some(glib::timeout_add_seconds_local(u32::try_from(heartbeat).unwrap_or(25), move || {
            match weak.upgrade() {
                Some(session) => {
                    session.send_presence();
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            }
        }));
    }

    fn set_viewers(&self, board_id: &str, viewers: Vec<Viewer>) {
        let me = self.me().map(|m| m.id);
        let viewers: Vec<Viewer> = viewers.into_iter().filter(|v| Some(&v.user_id) != me.as_ref()).collect();
        let changed = {
            let mut p = self.0.presence.borrow_mut();
            if p.viewers.get(board_id) == Some(&viewers) {
                false
            } else {
                p.viewers.insert(board_id.to_owned(), viewers);
                true
            }
        };
        if changed {
            self.emit(&Event::Presence(board_id.to_owned()));
        }
    }

    fn forget_viewers(&self) {
        let boards: Vec<Id> = self.0.presence.borrow_mut().viewers.drain().map(|(b, _)| b).collect();
        for board in boards {
            self.emit(&Event::Presence(board));
        }
    }

    // ---- Búsquedas guardadas (docs/busqueda.md) --------------------------------------------------

    /// Guarda la lista entera de búsquedas guardadas en la cuenta (necesita conexión).
    pub async fn save_searches(&self, searches: Vec<SavedSearch>) -> Result<()> {
        let api = self.api();
        let body = serde_json::json!({ "saved_searches": searches });
        let value = run(async move { api.update_me(&body).await }).await?;
        let me: Me = serde_json::from_value(value).map_err(|e| Error::Data(e.to_string()))?;
        self.apply(|r| r.set_me(me));
        Ok(())
    }

    // ---- Moderación: términos de uso, bloqueos y denuncias ---------------------------------------

    /// Hay que aceptar los términos de uso antes de seguir usando la aplicación.
    pub fn needs_terms(&self) -> bool {
        moderation::terms_pending(self.0.config.borrow().as_ref(), self.0.replica.borrow().me.as_ref())
    }

    /// Avisa si ha cambiado [`Session::needs_terms`]; al aceptarlos, envía lo que esperaba en la cola.
    fn update_terms(&self) {
        let pending = self.needs_terms();
        if self.0.terms_pending.replace(pending) == pending || self.0.signed_out.get() {
            return;
        }
        self.emit(&Event::Terms);
        if !pending {
            self.flush();
        }
    }

    /// El servidor ha rechazado una escritura con `terms_required` (los términos han cambiado, o
    /// se aceptaron con una versión anterior): se le pregunta por los vigentes y por el perfil.
    pub fn terms_required(&self) {
        if self.0.signed_out.get() || self.0.checking_terms.replace(true) {
            return;
        }
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(session) = weak.upgrade() else { return };
            session.load_config().await;
            if let Err(e) = session.refresh_me().await {
                tracing::info!("could not ask for the profile after the terms were required: {e}");
                // Lo ha dicho el servidor: vale aunque ahora no conteste
                session.apply(|r| r.set_terms_accepted(false));
            }
            session.0.checking_terms.set(false);
        });
    }

    /// Acepta los términos de uso vigentes. Si mientras tanto han cambiado (422), se pide la
    /// versión nueva y se acepta esa.
    pub async fn accept_terms(&self) -> Result<()> {
        let version = |session: &Session| session.0.config.borrow().as_ref().and_then(|c| c.terms_version.clone());
        if version(self).is_none() {
            self.fetch_config().await?;
        }
        let mut retried = false;
        loop {
            let Some(current) = version(self) else {
                // El servidor ya no tiene términos que aceptar
                self.apply(|r| r.set_terms_accepted(true));
                return Ok(());
            };
            let api = self.api();
            match run(async move { api.accept_terms(&current).await }).await {
                Ok(value) => {
                    let me: Me = serde_json::from_value(value)?;
                    self.apply(|r| r.set_me(me));
                    return Ok(());
                }
                Err(Error::Api(e)) if e.status == 422 && !retried => {
                    retried = true;
                    self.fetch_config().await?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Si la cuenta ha bloqueado a esa persona.
    pub fn has_blocked(&self, user_id: &str) -> bool {
        self.0.replica.borrow().has_blocked(user_id)
    }

    /// Bloquea o desbloquea a una persona (necesita conexión) y lo anota en el perfil guardado.
    pub async fn set_blocked(&self, user_id: &str, blocked: bool) -> Result<()> {
        let (api, id) = (self.api(), user_id.to_owned());
        run(async move { if blocked { api.block_user(&id).await } else { api.unblock_user(&id).await } }).await?;
        self.apply(|r| r.set_blocked(user_id, blocked));
        Ok(())
    }

    /// Las personas bloqueadas, del servidor (necesita conexión); de paso se pone al día la lista
    /// del perfil, por si se bloqueó a alguien desde otro dispositivo.
    pub async fn blocked_users(&self) -> Result<Vec<UserSummary>> {
        let api = self.api();
        let users = run(async move { api.blocked_users().await }).await?;
        let ids: Vec<Id> = users.iter().map(|u| u.id.clone()).collect();
        self.apply(|r| r.set_blocked_users(ids));
        Ok(users)
    }

    /// Envía una denuncia a quien administra el servidor (necesita conexión).
    pub async fn report(&self, report: Report) -> Result<()> {
        let api = self.api();
        run(async move { api.report(&report).await }).await
    }

    // ---- Fin de la sesión ---------------------------------------------------------------------

    fn stop(&self) {
        self.0.realtime.borrow_mut().take();
        {
            let mut presence = self.0.presence.borrow_mut();
            if let Some(source) = presence.source.take() {
                source.remove();
            }
            *presence = Presence::default();
        }
        if let Some(source) = self.0.retry_source.borrow_mut().take() {
            source.remove();
        }
        if let Some(source) = self.0.periodic_source.borrow_mut().take() {
            source.remove();
        }
    }

    /// El servidor ya no acepta la sesión (revocada o caducada).
    fn signed_out(&self) {
        if self.0.signed_out.replace(true) {
            return;
        }
        self.stop();
        // La aplicación no termina hasta quitarla del llavero (con la ventana oculta en segundo
        // plano termina en cuanto la sesión acaba)
        let hold = gio::Application::default().map(|app| app.hold());
        glib::spawn_future_local(async move {
            let _ = run(async { secrets::save(None).await.map_err(Error::Data) }).await;
            drop(hold);
        });
        self.emit(&Event::SignedOut);
    }

    /// Cierra la sesión: borra primero los datos locales (no deben quedar aunque fallen la red
    /// o el llavero) y después revoca la sesión en el servidor y la quita del llavero.
    pub async fn logout(&self) {
        // Hasta revocarla y quitarla del llavero, la aplicación no termina
        let _hold = gio::Application::default().map(|app| app.hold());
        self.0.signed_out.set(true);
        self.stop();
        self.apply(Replica::reset);
        crate::backgrounds::forget();
        crate::covers::forget();
        crate::widgets::preview_dialog::forget();
        crate::search_provider::forget_local();
        self.emit(&Event::SignedOut);
        let api = self.api();
        let revoked = run(async move {
            tokio::time::timeout(Duration::from_secs(5), api.logout())
                .await
                .unwrap_or_else(|_| Err(Error::Network("timed out".to_owned())))
        })
        .await;
        if let Err(e) = revoked {
            tracing::warn!("could not revoke the session on the server: {e}");
        }
        let removed = run(async {
            match tokio::time::timeout(Duration::from_secs(10), secrets::save(None)).await {
                Ok(result) => result.map_err(Error::Data),
                Err(_) => Err(Error::Data("the keyring did not answer".to_owned())),
            }
        })
        .await;
        if let Err(e) = removed {
            tracing::warn!("could not remove the session from the keyring: {e}");
        }
    }

    // ---- Imágenes ------------------------------------------------------------------------------

    /// Imagen (avatar) del propio servidor, descargada una sola vez.
    pub fn texture(&self, url: &str, done: impl FnOnce(gdk::Texture) + 'static) {
        let cached = self.0.textures.borrow().get(url).cloned();
        if let Some(texture) = cached {
            done(texture);
            return;
        }
        if self.0.texture_failures.borrow().get(url).is_some_and(|at| at.elapsed() < TEXTURE_RETRY) {
            return;
        }
        // Ya se está descargando: se avisa también a quien la pide ahora (la misma persona sale
        // en muchas tarjetas)
        let downloading = {
            let mut waiters = self.0.texture_waiters.borrow_mut();
            let downloading = waiters.contains_key(url);
            waiters.entry(url.to_owned()).or_default().push(Box::new(done));
            downloading
        };
        if downloading {
            return;
        }
        let weak = self.downgrade();
        let api = self.api();
        let url = url.to_owned();
        glib::spawn_future_local(async move {
            let source = url.clone();
            let bytes = run(async move { api.download(&source).await }).await;
            let texture = bytes.ok().and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok());
            let Some(session) = weak.upgrade() else { return };
            let waiters = session.0.texture_waiters.borrow_mut().remove(&url).unwrap_or_default();
            let Some(texture) = texture else {
                // No para siempre: pasado un rato se vuelve a pedir cuando haga falta
                session.0.texture_failures.borrow_mut().insert(url, Instant::now());
                return;
            };
            session.0.texture_failures.borrow_mut().remove(&url);
            session.0.textures.borrow_mut().insert(url, texture.clone());
            for done in waiters {
                done(texture.clone());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use aediles_core::error::ApiError;

    use super::*;

    fn api(status: u16, code: Option<&str>) -> Error {
        Error::Api(ApiError {
            status,
            message: "error".to_owned(),
            errors: vec![],
            code: code.map(str::to_owned),
            retry_after: None,
        })
    }

    #[test]
    fn a_batch_refused_for_the_terms_waits_in_the_queue() {
        // El 403 `terms_required` no descarta el lote (como haría con cualquier otro 4xx)
        assert_eq!(batch_failure(&api(403, Some("terms_required"))), BatchFailure::TermsRequired);
        assert_eq!(batch_failure(&api(403, None)), BatchFailure::Discard);
        assert_eq!(batch_failure(&api(422, None)), BatchFailure::Discard);
        assert_eq!(batch_failure(&api(503, None)), BatchFailure::Retry);
        assert_eq!(batch_failure(&api(429, None)), BatchFailure::Retry);
        assert_eq!(batch_failure(&Error::Network("down".to_owned())), BatchFailure::Retry);
        assert_eq!(batch_failure(&Error::Unauthorized), BatchFailure::SignedOut);
    }
}
