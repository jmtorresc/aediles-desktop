//! Réplica local de lo que el usuario puede ver y cola de operaciones pendientes
//! (docs/sincronizacion.md). Es la misma lógica que la web (`Web/src/stores/replica.ts` y
//! `ops.ts`), con la réplica y la cola persistidas en SQLite para trabajar sin conexión:
//!
//! - Cada entidad se aplica solo si su `version` es más reciente que la local.
//! - Cada acción del usuario se aplica al momento (optimista) y se encola como operación; si
//!   el servidor la rechaza, se vuelve a su estado (o se deshace la creación).
//! - Mientras una entidad tiene operaciones pendientes, los cambios que llegan del servidor
//!   para ella se aplazan: aplicarlos pisaría la edición local.
//!
//! La réplica vive en el hilo de la interfaz; la red la gestiona quien la usa, que después
//! pregunta qué ha cambiado ([`Replica::take_changes`]) para refrescar las vistas.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::fractional::{compare_positioned, position_between};
use crate::model::{
    Blocker, Board, BoardBootstrap, BoardList, BoardMember, Bootstrap, Card, CardReminder, ChangeItem, ChangeOp,
    Checklist, ChecklistItem, Comment, CustomField, FieldOption, Id, Label, Me, Notification, OpResult, Star,
    UserSummary, WireOp, Workspace, WorkspaceMember,
};
use crate::store::Store;
use crate::{Result, new_id, now};

/// Campos propios de quien mira: no llegan en la difusión y se conservan los locales.
const VIEWER_FIELDS: [&str; 3] = ["my_role", "starred", "watching"];
/// Operaciones por lote enviado a `/sync/ops`.
pub const BATCH_SIZE: usize = 50;
/// Reintentos de una operación que el servidor no pudo procesar (`status: error`).
const MAX_ATTEMPTS: u32 = 5;

/// Lo que ha cambiado desde la última consulta, para refrescar solo las vistas afectadas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Espacios, tableros, destacados o el propio usuario (barra lateral).
    pub structure: bool,
    /// Tableros cuyo contenido o datos han cambiado.
    pub boards: HashSet<Id>,
    /// Tarjetas con cambios (datos, checklists, seguimiento).
    pub cards: HashSet<Id>,
    /// Tarjetas cuyos comentarios han cambiado.
    pub comments: HashSet<Id>,
    pub inbox: bool,
    pub notifications: bool,
    /// La cola de operaciones pendientes ha cambiado.
    pub queue: bool,
    /// Tableros borrados de la réplica por pérdida de acceso.
    pub purged: HashSet<Id>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Changes::default()
    }

    pub fn merge(&mut self, other: Changes) {
        self.structure |= other.structure;
        self.boards.extend(other.boards);
        self.cards.extend(other.cards);
        self.comments.extend(other.comments);
        self.inbox |= other.inbox;
        self.notifications |= other.notifications;
        self.queue |= other.queue;
        self.purged.extend(other.purged);
    }
}

/// Aviso para el usuario tras procesar las respuestas del servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// El servidor rechazó un cambio y se ha deshecho; el mensaje viene traducido de la API.
    Rejected(Option<String>),
    /// Otra persona editó la descripción a la vez; la versión sobrescrita queda en la actividad.
    Conflict,
}

/// Trabajo que pide un cambio recibido.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Followup {
    /// El evento llegó sin datos: hay que pedir `/sync` desde el cursor.
    Sync,
    /// Acceso nuevo a un tablero: hay que descargar su contenido.
    LoadBoard(Id),
}

/// Destino de una tarjeta: una lista o la bandeja de entrada propia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    List(Id),
    Inbox,
}

/// Cambios de los campos de una tarjeta (`None` = sin cambios; `Some(None)` = vaciar).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardPatch {
    pub title: Option<String>,
    pub description: Option<Option<String>>,
    pub start_at: Option<Option<String>>,
    pub due_at: Option<Option<String>>,
    pub due_reminder_minutes: Option<Option<i64>>,
    pub cover: Option<Option<Value>>,
    pub is_template: Option<bool>,
}

/// Cambios de la definición de un campo personalizado (el tipo no cambia nunca).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FieldPatch {
    pub name: Option<String>,
    pub options: Option<Vec<FieldOption>>,
    pub show_on_front: Option<bool>,
    /// Solo en los de número: sumarlo en las listas y su unidad (`Some(None)` = sin unidad).
    pub sum_in_lists: Option<bool>,
    pub unit: Option<Option<String>>,
    pub position: Option<String>,
}

/// Qué conserva una copia de tarjeta además de su contenido (docs/personalizacion.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyKeep {
    pub checklists: bool,
    pub labels: bool,
    pub members: bool,
    pub custom_fields: bool,
}

impl Default for CopyKeep {
    fn default() -> Self {
        CopyKeep { checklists: true, labels: true, members: true, custom_fields: true }
    }
}

impl CopyKeep {
    fn wire(self) -> Vec<&'static str> {
        [
            (self.checklists, "checklists"),
            (self.labels, "labels"),
            (self.members, "members"),
            (self.custom_fields, "custom_fields"),
        ]
        .into_iter()
        .filter_map(|(keep, name)| keep.then_some(name))
        .collect()
    }
}

/// Operación que crea una tarjeta a partir de un elemento de checklist: su entidad es el
/// elemento (lo que se revierte), pero lo que crea es una tarjeta.
const CONVERT_ITEM: &str = "checklist_item.convert";
const BLOCK: &str = "card.block";

/// Tarjetas que pueden bloquear a una como mucho (como la API).
pub const MAX_BLOCKERS: usize = 20;

/// Por qué no se puede marcar una dependencia (docs/personalizacion.md#dependencias).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    /// Alguna de las dos no está en la réplica.
    Unavailable,
    /// La misma tarjeta, una de la bandeja o una espejo.
    NotOnBoard,
    /// Ya depende de esta: se formaría un ciclo.
    Cycle,
    TooMany,
}

/// Operación en cola, persistida hasta que el servidor la confirma o la rechaza.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingOp {
    pub op_id: Id,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub entity_id: Option<Id>,
    pub data: Value,
    /// Entidad afectada (`card`, `list`…) e id (el de la nueva, al crear).
    pub entity: String,
    pub target: Id,
    /// Estado previo para revertir si el servidor la rechaza sin devolver la entidad.
    #[serde(default)]
    pub before: Option<Value>,
    pub client_ts: String,
    #[serde(default)]
    pub attempts: u32,
}

impl PendingOp {
    fn wire(&self) -> WireOp {
        WireOp {
            op_id: self.op_id.clone(),
            kind: self.kind.clone(),
            entity_id: self.entity_id.clone(),
            data: self.data.clone(),
            client_ts: self.client_ts.clone(),
        }
    }
}

trait Entity: Serialize + DeserializeOwned {
    fn version(&self) -> i64;
}

macro_rules! entity {
    ($($t:ty),*) => {$(
        impl Entity for $t {
            fn version(&self) -> i64 { self.version }
        }
    )*};
}
entity!(Workspace, Board, BoardList, Card, Label, CustomField, Checklist, ChecklistItem, Comment);

impl Entity for Notification {
    fn version(&self) -> i64 {
        0
    }
}

fn persist(store: Option<&Store>, kind: &str, id: &str, value: &impl Serialize) {
    let Some(store) = store else { return };
    match serde_json::to_string(value) {
        Ok(json) => {
            if let Err(e) = store.put(kind, id, &json) {
                tracing::warn!("could not save {kind} {id}: {e}");
            }
        }
        Err(e) => tracing::warn!("could not serialize {kind} {id}: {e}"),
    }
}

fn unpersist(store: Option<&Store>, kind: &str, id: &str) {
    if let Some(store) = store
        && let Err(e) = store.delete(kind, id)
    {
        tracing::warn!("could not delete {kind} {id}: {e}");
    }
}

/// Guarda una entidad si es más reciente que la local; devuelve la anterior y si se aplicó.
fn put_in<T: Entity + Clone>(
    map: &mut HashMap<Id, T>,
    store: Option<&Store>,
    kind: &str,
    mut data: Value,
    force: bool,
) -> Option<(Option<T>, T)> {
    let id = data.get("id")?.as_str()?.to_owned();
    let current = map.get(&id);
    if let Some(current) = current {
        let incoming = data.get("version").and_then(Value::as_i64).unwrap_or(0);
        if !force && current.version() > incoming {
            return None;
        }
        if let (Value::Object(obj), Ok(Value::Object(cur))) = (&mut data, serde_json::to_value(current)) {
            for field in VIEWER_FIELDS {
                if obj.get(field).is_none_or(Value::is_null)
                    && let Some(value) = cur.get(field)
                {
                    obj.insert(field.to_owned(), value.clone());
                }
            }
        }
    }
    let value: T = match serde_json::from_value(data) {
        Ok(value) => value,
        Err(e) => {
            tracing::warn!("ignoring an invalid {kind}: {e}");
            return None;
        }
    };
    persist(store, kind, &id, &value);
    let previous = map.insert(id, value.clone());
    Some((previous, value))
}

fn sorted<T: Clone>(items: impl Iterator<Item = T>, key: impl Fn(&T) -> (&str, &str)) -> Vec<T> {
    let mut items: Vec<T> = items.collect();
    items.sort_by(|a, b| compare_positioned(key(a), key(b)));
    items
}

#[derive(Default)]
pub struct Replica {
    store: Option<Store>,
    pub me: Option<Me>,
    pub cursor: i64,
    pub workspaces: HashMap<Id, Workspace>,
    /// Clave `espacio|usuario`.
    pub workspace_members: HashMap<String, WorkspaceMember>,
    pub boards: HashMap<Id, Board>,
    /// Clave `tablero|usuario`.
    pub board_members: HashMap<String, BoardMember>,
    pub stars: HashMap<Id, Star>,
    pub lists: HashMap<Id, BoardList>,
    pub cards: HashMap<Id, Card>,
    pub labels: HashMap<Id, Label>,
    pub custom_fields: HashMap<Id, CustomField>,
    pub checklists: HashMap<Id, Checklist>,
    pub items: HashMap<Id, ChecklistItem>,
    pub watches: HashSet<Id>,
    /// Recordatorios personales pendientes: tarjeta => cuándo (ISO 8601).
    pub reminders: HashMap<Id, String>,
    /// Borradores de comentario por tarjeta (también sin almacén: pruebas).
    drafts: HashMap<Id, String>,
    /// Comentarios por tarjeta (se descargan al abrirla y se guardan en caché).
    pub comments: HashMap<Id, HashMap<Id, Comment>>,
    pub notifications: HashMap<Id, Notification>,
    pub loaded_boards: HashSet<Id>,
    queue: VecDeque<PendingOp>,
    deferred: HashMap<(String, Id), ChangeItem>,
    changes: Changes,
}

impl Replica {
    /// Adjuntos que son portada de alguna tarjeta de la réplica (para limpiar la caché de
    /// portadas, docs/personalizacion.md#portadas-con-imagen).
    pub fn cover_attachments(&self) -> HashSet<String> {
        self.cards.values().filter_map(|c| c.cover_attachment().map(str::to_owned)).collect()
    }

    /// Adjuntos que se muestran dentro de la descripción de alguna tarjeta (para no quitarlos de la
    /// caché, docs/personalizacion.md#imágenes-en-el-texto).
    pub fn inline_image_attachments(&self) -> HashSet<String> {
        self.cards
            .values()
            .filter_map(|c| c.description.as_deref())
            .filter(|d| d.contains(crate::markdown::ATTACHMENT_IMAGE))
            .flat_map(crate::markdown::segments)
            .filter_map(|s| match s {
                crate::markdown::Segment::Image { attachment_id, .. } => Some(attachment_id),
                crate::markdown::Segment::Text(_) => None,
            })
            .collect()
    }

    /// Réplica sin persistencia (pruebas).
    pub fn in_memory() -> Self {
        Replica::default()
    }

    /// Carga la réplica guardada.
    pub fn open(store: Store) -> Result<Self> {
        let mut replica = Replica { store: Some(store), ..Replica::default() };
        replica.load()?;
        Ok(replica)
    }

    fn load(&mut self) -> Result<()> {
        let Some(store) = self.store.as_ref() else { return Ok(()) };
        self.cursor = store.meta("cursor")?.and_then(|c| c.parse().ok()).unwrap_or(0);
        self.me = store.meta("me")?.and_then(|m| serde_json::from_str(&m).ok());
        let (entities, ops) = (store.entities()?, store.ops()?);
        for (kind, id, data) in entities {
            if let Err(e) = self.load_entity(&kind, id, &data) {
                tracing::warn!("ignoring a saved {kind}: {e}");
            }
        }
        for data in ops {
            match serde_json::from_str::<PendingOp>(&data) {
                Ok(op) => self.queue.push_back(op),
                Err(e) => tracing::warn!("ignoring a saved operation: {e}"),
            }
        }
        Ok(())
    }

    fn load_entity(&mut self, kind: &str, id: String, data: &str) -> serde_json::Result<()> {
        fn parse<T: DeserializeOwned>(data: &str) -> serde_json::Result<T> {
            serde_json::from_str(data)
        }
        match kind {
            "workspace" => drop(self.workspaces.insert(id, parse(data)?)),
            "workspace_member" => drop(self.workspace_members.insert(id, parse(data)?)),
            "board" => drop(self.boards.insert(id, parse(data)?)),
            "board_member" => drop(self.board_members.insert(id, parse(data)?)),
            "star" => drop(self.stars.insert(id, parse(data)?)),
            "list" => drop(self.lists.insert(id, parse(data)?)),
            "card" => drop(self.cards.insert(id, parse(data)?)),
            "label" => drop(self.labels.insert(id, parse(data)?)),
            "custom_field" => drop(self.custom_fields.insert(id, parse(data)?)),
            "checklist" => drop(self.checklists.insert(id, parse(data)?)),
            "checklist_item" => drop(self.items.insert(id, parse(data)?)),
            "watch" => drop(self.watches.insert(id)),
            "reminder" => drop(self.reminders.insert(id, parse(data)?)),
            "loaded_board" => drop(self.loaded_boards.insert(id)),
            "notification" => drop(self.notifications.insert(id, parse(data)?)),
            "comment" => {
                let comment: Comment = parse(data)?;
                self.comments.entry(comment.card_id.clone()).or_default().insert(id, comment);
            }
            _ => {}
        }
        Ok(())
    }

    fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// Lo que ha cambiado desde la última llamada.
    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    // ---- Cuenta ------------------------------------------------------------------

    /// Cuenta (servidor y usuario) a la que pertenece la réplica guardada.
    pub fn account(&self) -> Option<String> {
        self.store().and_then(|s| s.meta("account").ok().flatten())
    }

    pub fn set_account(&self, account: &str) {
        if let Some(store) = self.store()
            && let Err(e) = store.set_meta("account", account)
        {
            tracing::warn!("could not save the account: {e}");
        }
    }

    /// Se ha iniciado sesión y aún no se ha comprobado que lo guardado sea de esa cuenta: hasta
    /// entonces no se enseña ni se envía nada, tampoco si la aplicación se cierra a medias.
    pub fn unverified(&self) -> bool {
        self.store().is_some_and(|s| s.meta("unverified").ok().flatten().is_some())
    }

    pub fn set_unverified(&self, unverified: bool) {
        let Some(store) = self.store() else { return };
        let result = if unverified { store.set_meta("unverified", "1") } else { store.delete_meta("unverified") };
        if let Err(e) = result {
            tracing::warn!("could not save the account check: {e}");
        }
    }

    /// Olvida todo: réplica, cola y cursor (cerrar sesión o cambiar de cuenta).
    pub fn reset(&mut self) {
        let store = self.store.take();
        if let Some(store) = &store
            && let Err(e) = store.clear()
        {
            tracing::warn!("could not clear the local data: {e}");
        }
        *self = Replica { store, ..Replica::default() };
        self.changes = Changes { structure: true, inbox: true, notifications: true, queue: true, ..Changes::default() };
    }

    pub fn set_cursor(&mut self, cursor: i64) {
        self.cursor = cursor;
        if let Some(store) = self.store()
            && let Err(e) = store.set_meta("cursor", &cursor.to_string())
        {
            tracing::warn!("could not save the cursor: {e}");
        }
    }

    pub fn set_me(&mut self, me: Me) {
        if let Some(store) = self.store()
            && let Ok(json) = serde_json::to_string(&me)
        {
            let _ = store.set_meta("me", &json);
        }
        self.me = Some(me);
        self.changes.structure = true;
    }

    /// Los términos de uso están aceptados o no (lo dice el servidor al aceptarlos o al
    /// rechazar una escritura con `terms_required`).
    pub fn set_terms_accepted(&mut self, accepted: bool) {
        if let Some(mut me) = self.me.clone().filter(|me| me.terms_accepted != Some(accepted)) {
            me.terms_accepted = Some(accepted);
            self.set_me(me);
        }
    }

    /// Anota que se ha bloqueado o desbloqueado a una persona, con el perfil guardado.
    pub fn set_blocked(&mut self, user_id: &str, blocked: bool) {
        let Some(mut me) = self.me.clone() else { return };
        if me.blocked_user_ids.iter().any(|id| id == user_id) == blocked {
            return;
        }
        if blocked {
            me.blocked_user_ids.push(user_id.to_owned());
        } else {
            me.blocked_user_ids.retain(|id| id != user_id);
        }
        self.set_me(me);
    }

    /// La lista entera de personas bloqueadas, tal como la da el servidor.
    pub fn set_blocked_users(&mut self, user_ids: Vec<Id>) {
        if let Some(mut me) = self.me.clone().filter(|me| me.blocked_user_ids != user_ids) {
            me.blocked_user_ids = user_ids;
            self.set_me(me);
        }
    }

    /// Si la cuenta ha bloqueado a esa persona.
    pub fn has_blocked(&self, user_id: &str) -> bool {
        self.me.as_ref().is_some_and(|me| me.blocked_user_ids.iter().any(|id| id == user_id))
    }

    // ---- Lecturas -------------------------------------------------------------------

    pub fn sorted_workspaces(&self) -> Vec<Workspace> {
        let mut items: Vec<Workspace> = self.workspaces.values().cloned().collect();
        items.sort_by_key(|w| w.name.to_lowercase());
        items
    }

    pub fn boards_of(&self, workspace_id: &str) -> Vec<Board> {
        let mut items: Vec<Board> =
            self.boards.values().filter(|b| b.workspace_id == workspace_id && b.closed_at.is_none()).cloned().collect();
        items.sort_by_key(|b| b.name.to_lowercase());
        items
    }

    /// Tableros abiertos de un espacio separados de sus plantillas (docs/personalizacion.md:
    /// las plantillas no se mezclan con los tableros), cada grupo por nombre.
    pub fn workspace_boards(&self, workspace_id: &str) -> (Vec<Board>, Vec<Board>) {
        self.boards_of(workspace_id).into_iter().partition(|b| !b.is_template)
    }

    /// Destacados que son tableros (las plantillas destacadas van en su grupo).
    pub fn starred_non_templates(&self) -> Vec<Board> {
        self.starred_boards().into_iter().filter(|b| !b.is_template).collect()
    }

    /// Tableros abiertos de todos los espacios, sin plantillas, por nombre.
    pub fn open_boards(&self) -> Vec<Board> {
        let mut items: Vec<Board> =
            self.boards.values().filter(|b| b.closed_at.is_none() && !b.is_template).cloned().collect();
        items.sort_by_key(|b| b.name.to_lowercase());
        items
    }

    /// Tarjetas que pueden bloquear a `card_id`: de un tablero abierto (o solo de `board`), sin
    /// archivar ni ser espejo, que no la bloqueen ya ni dependan de ella. Con `#42`, por número.
    /// Primero las de su mismo tablero y, en cada uno, las que siguen sin completar.
    pub fn blocker_candidates(&self, card_id: &str, query: &str, board: Option<&str>) -> Vec<&Card> {
        let Some(card) = self.cards.get(card_id) else { return Vec::new() };
        let query = query.trim();
        let number = query.strip_prefix('#').and_then(|n| n.parse::<i64>().ok());
        let text = crate::search::normalize(query);
        let mut found: Vec<&Card> = self
            .cards
            .values()
            .filter(|c| {
                c.id != card_id
                    && c.board_id.as_deref().is_some_and(|id| board.is_none_or(|board| board == id))
                    && c.board_id.as_ref().and_then(|id| self.boards.get(id)).is_none_or(|b| b.closed_at.is_none())
                    && c.mirror_of_id.is_none()
                    && c.archived_at.is_none()
                    && !c.is_template
                    && !card.blocked_by.iter().any(|b| b.id == c.id)
                    && !self.depends_on(&c.id, card_id)
            })
            .filter(|c| match number {
                Some(n) => c.number == Some(n),
                None => text.is_empty() || crate::search::normalize(&c.title).contains(&text),
            })
            .collect();
        found.sort_by(|a, b| {
            (a.board_id != card.board_id)
                .cmp(&(b.board_id != card.board_id))
                .then(a.is_completed().cmp(&b.is_completed()))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        found
    }

    pub fn closed_boards(&self) -> Vec<Board> {
        let mut items: Vec<Board> = self.boards.values().filter(|b| b.closed_at.is_some()).cloned().collect();
        items.sort_by_key(|b| b.name.to_lowercase());
        items
    }

    pub fn starred_boards(&self) -> Vec<Board> {
        let mut stars: Vec<&Star> = self.stars.values().collect();
        stars.sort_by(|a, b| a.position.as_bytes().cmp(b.position.as_bytes()));
        stars
            .into_iter()
            .filter_map(|s| self.boards.get(&s.board_id))
            .filter(|b| b.closed_at.is_none())
            .cloned()
            .collect()
    }

    pub fn lists_of(&self, board_id: &str) -> Vec<BoardList> {
        sorted(self.lists.values().filter(|l| l.board_id == board_id && l.archived_at.is_none()).cloned(), |l| {
            (&l.position, &l.id)
        })
    }

    pub fn cards_of_list(&self, list_id: &str) -> Vec<Card> {
        sorted(
            self.cards.values().filter(|c| c.list_id.as_deref() == Some(list_id) && c.archived_at.is_none()).cloned(),
            |c| (&c.position, &c.id),
        )
    }

    pub fn inbox_cards(&self) -> Vec<Card> {
        sorted(self.cards.values().filter(|c| c.inbox && c.archived_at.is_none()).cloned(), |c| (&c.position, &c.id))
    }

    pub fn labels_of(&self, board_id: &str) -> Vec<Label> {
        sorted(self.labels.values().filter(|l| l.board_id == board_id).cloned(), |l| (&l.position, &l.id))
    }

    /// Campos personalizados de un tablero, en su orden.
    pub fn fields_of(&self, board_id: &str) -> Vec<CustomField> {
        sorted(self.custom_fields.values().filter(|f| f.board_id == board_id).cloned(), |f| (&f.position, &f.id))
    }

    /// Plantillas de tablero que el usuario puede usar (abiertas), por nombre.
    pub fn board_templates(&self) -> Vec<Board> {
        let mut boards: Vec<Board> =
            self.boards.values().filter(|b| b.is_template && b.closed_at.is_none()).cloned().collect();
        boards.sort_by_key(|b| b.name.to_lowercase());
        boards
    }

    /// Original de una tarjeta espejo, si está disponible: en la réplica (con acceso), en un
    /// tablero y sin archivar (docs/personalizacion.md#tarjetas-espejo).
    pub fn mirror_original(&self, card: &Card) -> Option<&Card> {
        let original = self.cards.get(card.mirror_of_id.as_deref()?)?;
        (original.board_id.is_some() && original.archived_at.is_none()).then_some(original)
    }

    /// Si una tarjeta que bloquea a otra ya no cuenta: completada o archivada. Con la tarjeta en la
    /// réplica manda su estado (también lo hecho sin conexión); si no se ve, lo que dijo el servidor.
    pub fn blocker_done(&self, blocker: &Blocker) -> bool {
        match self.cards.get(&blocker.id) {
            Some(card) => card.completed_at.is_some() || card.archived_at.is_some(),
            None => blocker.done,
        }
    }

    /// Si está bloqueada: alguna de las que la bloquean sigue pendiente (docs/personalizacion.md#dependencias).
    pub fn is_blocked(&self, card: &Card) -> bool {
        card.blocked_by.iter().any(|b| !self.blocker_done(b))
    }

    /// Si `card_id` depende, directa o indirectamente, de `blocker_id` (según la réplica).
    pub fn depends_on(&self, card_id: &str, blocker_id: &str) -> bool {
        let mut seen = HashSet::new();
        let mut pending = vec![card_id.to_owned()];
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) || seen.len() > 1000 {
                continue;
            }
            for blocker in self.cards.get(&id).map(|c| c.blocked_by.as_slice()).unwrap_or_default() {
                if blocker.id == blocker_id {
                    return true;
                }
                pending.push(blocker.id.clone());
            }
        }
        false
    }

    pub fn members_of(&self, board_id: &str) -> Vec<BoardMember> {
        let mut items: Vec<BoardMember> =
            self.board_members.values().filter(|m| m.board_id == board_id).cloned().collect();
        items.sort_by_key(|m| m.user.name.to_lowercase());
        items
    }

    pub fn checklists_of(&self, card_id: &str) -> Vec<Checklist> {
        sorted(self.checklists.values().filter(|c| c.card_id == card_id).cloned(), |c| (&c.position, &c.id))
    }

    pub fn items_of(&self, checklist_id: &str) -> Vec<ChecklistItem> {
        sorted(self.items.values().filter(|i| i.checklist_id == checklist_id).cloned(), |i| (&i.position, &i.id))
    }

    /// Comentarios de una tarjeta, del más reciente al más antiguo (`None` si no se han descargado).
    pub fn comments_of(&self, card_id: &str) -> Option<Vec<Comment>> {
        let mut items: Vec<Comment> = self.comments.get(card_id)?.values().cloned().collect();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        Some(items)
    }

    pub fn notifications_sorted(&self) -> Vec<Notification> {
        let mut items: Vec<Notification> = self.notifications.values().cloned().collect();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        items
    }

    pub fn unread_count(&self) -> usize {
        self.notifications.values().filter(|n| n.read_at.is_none()).count()
    }

    pub fn user_by_id(&self, id: &str) -> Option<UserSummary> {
        if let Some(me) = &self.me
            && me.id == id
        {
            return Some(me.summary());
        }
        self.board_members
            .values()
            .find(|m| m.user.id == id)
            .map(|m| m.user.clone())
            .or_else(|| self.workspace_members.values().find(|m| m.user.id == id).map(|m| m.user.clone()))
    }

    pub fn is_watching(&self, card_id: &str) -> bool {
        self.watches.contains(card_id)
    }

    /// Operaciones pendientes de enviar.
    pub fn pending_count(&self) -> usize {
        self.queue.len()
    }

    /// Tableros abiertos aún sin descargar (para tenerlos disponibles sin conexión).
    pub fn boards_to_load(&self) -> Vec<Id> {
        let mut ids: Vec<Id> = self
            .boards
            .values()
            .filter(|b| b.closed_at.is_none() && !self.loaded_boards.contains(&b.id))
            .map(|b| b.id.clone())
            .collect();
        ids.sort();
        ids
    }

    // ---- Aplicación de entidades -------------------------------------------------------

    /// Aplica una entidad recibida del servidor (si es más reciente que la local).
    pub fn upsert(&mut self, entity: &str, data: Value, force: bool) {
        let store = self.store.as_ref();
        match entity {
            "workspace" => {
                if put_in(&mut self.workspaces, store, "workspace", data, force).is_some() {
                    self.changes.structure = true;
                }
            }
            "board" => {
                if let Some((_, board)) = put_in(&mut self.boards, store, "board", data, force) {
                    self.changes.structure = true;
                    self.changes.boards.insert(board.id);
                }
            }
            "list" => {
                if let Some((previous, list)) = put_in(&mut self.lists, store, "list", data, force) {
                    if let Some(previous) = previous {
                        self.changes.boards.insert(previous.board_id);
                    }
                    self.changes.boards.insert(list.board_id);
                }
            }
            "card" => {
                if let Some((previous, card)) = put_in(&mut self.cards, store, "card", data, force) {
                    for c in previous.iter().chain(std::iter::once(&card)) {
                        if let Some(board) = &c.board_id {
                            self.changes.boards.insert(board.clone());
                        }
                        self.changes.inbox |= c.inbox;
                    }
                    self.changes.cards.insert(card.id);
                }
            }
            "label" => {
                if let Some((_, label)) = put_in(&mut self.labels, store, "label", data, force) {
                    self.changes.boards.insert(label.board_id);
                }
            }
            "custom_field" => {
                if let Some((_, field)) = put_in(&mut self.custom_fields, store, "custom_field", data, force) {
                    self.changes.boards.insert(field.board_id);
                }
            }
            "checklist" => {
                if let Some((_, checklist)) = put_in(&mut self.checklists, store, "checklist", data, force) {
                    self.changes.cards.insert(checklist.card_id);
                }
            }
            "checklist_item" => {
                if let Some((_, item)) = put_in(&mut self.items, store, "checklist_item", data, force)
                    && let Some(checklist) = self.checklists.get(&item.checklist_id)
                {
                    self.changes.cards.insert(checklist.card_id.clone());
                }
            }
            "comment" => {
                let Some(card_id) = data.get("card_id").and_then(Value::as_str).map(str::to_owned) else { return };
                // Solo si los comentarios de esa tarjeta están en caché
                if let Some(by_card) = self.comments.get_mut(&card_id)
                    && put_in(by_card, store, "comment", data, force).is_some()
                {
                    self.changes.comments.insert(card_id);
                }
            }
            "notification" => {
                if put_in(&mut self.notifications, store, "notification", data, true).is_some() {
                    self.changes.notifications = true;
                }
            }
            "board_member" => self.put_board_member(data),
            "workspace_member" => {
                if let Ok(row) = serde_json::from_value::<WorkspaceMember>(data) {
                    let key = format!("{}|{}", row.workspace_id, row.user.id);
                    persist(store, "workspace_member", &key, &row);
                    self.workspace_members.insert(key, row);
                    self.changes.structure = true;
                }
            }
            "board_star" => {
                if let Ok(star) = serde_json::from_value::<Star>(data) {
                    persist(store, "star", &star.board_id, &star);
                    self.set_starred(&star.board_id, true);
                    self.stars.insert(star.board_id.clone(), star);
                    self.changes.structure = true;
                }
            }
            "card_watch" => {
                if let Some(card_id) = data.get("card_id").and_then(Value::as_str) {
                    persist(store, "watch", card_id, &true);
                    self.watches.insert(card_id.to_owned());
                    self.changes.cards.insert(card_id.to_owned());
                }
            }
            "card_reminder" => {
                if let Ok(reminder) = serde_json::from_value::<CardReminder>(data) {
                    persist(store, "reminder", &reminder.card_id, &reminder.remind_at);
                    self.changes.cards.insert(reminder.card_id.clone());
                    self.reminders.insert(reminder.card_id, reminder.remind_at);
                }
            }
            _ => {}
        }
    }

    fn put_board_member(&mut self, data: Value) {
        if let Ok(row) = serde_json::from_value::<BoardMember>(data) {
            let key = format!("{}|{}", row.board_id, row.user.id);
            persist(self.store.as_ref(), "board_member", &key, &row);
            self.changes.boards.insert(row.board_id.clone());
            self.board_members.insert(key, row);
        }
    }

    fn set_starred(&mut self, board_id: &str, starred: bool) {
        if let Some(board) = self.boards.get_mut(board_id) {
            board.starred = starred;
            persist(self.store.as_ref(), "board", board_id, &*board);
        }
    }

    /// Quita una entidad borrada en el servidor (o fuera del alcance del usuario).
    pub fn remove(&mut self, entity: &str, id: &str, scope_id: Option<&str>) {
        let store = self.store.as_ref();
        match entity {
            "workspace" => {
                if self.workspaces.remove(id).is_some() {
                    unpersist(store, "workspace", id);
                    self.changes.structure = true;
                }
            }
            "board" => {
                if self.boards.remove(id).is_some() {
                    unpersist(store, "board", id);
                    self.changes.structure = true;
                    self.changes.boards.insert(id.to_owned());
                }
            }
            "list" => {
                if let Some(list) = self.lists.remove(id) {
                    unpersist(store, "list", id);
                    self.changes.boards.insert(list.board_id);
                }
            }
            "card" => {
                if let Some(card) = self.cards.remove(id) {
                    unpersist(store, "card", id);
                    if let Some(board) = card.board_id {
                        self.changes.boards.insert(board);
                    }
                    self.changes.inbox |= card.inbox;
                    self.changes.cards.insert(card.id);
                }
            }
            "label" => {
                if let Some(label) = self.labels.remove(id) {
                    unpersist(store, "label", id);
                    self.changes.boards.insert(label.board_id);
                }
            }
            "custom_field" => {
                if let Some(field) = self.custom_fields.remove(id) {
                    unpersist(store, "custom_field", id);
                    self.changes.boards.insert(field.board_id);
                }
            }
            "checklist" => {
                if let Some(checklist) = self.checklists.remove(id) {
                    unpersist(store, "checklist", id);
                    self.changes.cards.insert(checklist.card_id);
                }
            }
            "checklist_item" => {
                if let Some(item) = self.items.remove(id) {
                    unpersist(store, "checklist_item", id);
                    if let Some(checklist) = self.checklists.get(&item.checklist_id) {
                        self.changes.cards.insert(checklist.card_id.clone());
                    }
                }
            }
            "comment" => {
                for (card_id, by_card) in &mut self.comments {
                    if by_card.remove(id).is_some() {
                        unpersist(store, "comment", id);
                        self.changes.comments.insert(card_id.clone());
                    }
                }
            }
            "notification" => {
                if self.notifications.remove(id).is_some() {
                    unpersist(store, "notification", id);
                    self.changes.notifications = true;
                }
            }
            "board_member" => {
                if let Some(board_id) = scope_id {
                    let key = format!("{board_id}|{id}");
                    if self.board_members.remove(&key).is_some() {
                        unpersist(store, "board_member", &key);
                        self.changes.boards.insert(board_id.to_owned());
                    }
                }
            }
            "workspace_member" => {
                if let Some(workspace_id) = scope_id {
                    let key = format!("{workspace_id}|{id}");
                    if self.workspace_members.remove(&key).is_some() {
                        unpersist(store, "workspace_member", &key);
                        self.changes.structure = true;
                    }
                }
            }
            "board_star" => {
                if self.stars.remove(id).is_some() {
                    unpersist(store, "star", id);
                }
                self.set_starred(id, false);
                self.changes.structure = true;
            }
            "card_watch" if self.watches.remove(id) => {
                unpersist(store, "watch", id);
                self.changes.cards.insert(id.to_owned());
            }
            "card_reminder" if self.reminders.remove(id).is_some() => {
                unpersist(store, "reminder", id);
                self.changes.cards.insert(id.to_owned());
            }
            _ => {}
        }
    }

    /// El usuario ha perdido el acceso a un tablero: se borran todos sus datos locales,
    /// incluidas las operaciones pendientes contra él.
    pub fn purge_board(&mut self, board_id: &str) {
        let card_ids: HashSet<Id> =
            self.cards.values().filter(|c| c.board_id.as_deref() == Some(board_id)).map(|c| c.id.clone()).collect();
        let checklist_ids: HashSet<Id> =
            self.checklists.values().filter(|c| card_ids.contains(&c.card_id)).map(|c| c.id.clone()).collect();
        let item_ids: Vec<Id> =
            self.items.values().filter(|i| checklist_ids.contains(&i.checklist_id)).map(|i| i.id.clone()).collect();
        let list_ids: Vec<Id> = self.lists.values().filter(|l| l.board_id == board_id).map(|l| l.id.clone()).collect();
        let label_ids: Vec<Id> =
            self.labels.values().filter(|l| l.board_id == board_id).map(|l| l.id.clone()).collect();
        let field_ids: Vec<Id> =
            self.custom_fields.values().filter(|f| f.board_id == board_id).map(|f| f.id.clone()).collect();
        let member_keys: Vec<String> =
            self.board_members.iter().filter(|(_, m)| m.board_id == board_id).map(|(k, _)| k.clone()).collect();

        let mut targets: HashSet<&Id> = HashSet::new();
        targets.extend(card_ids.iter());
        targets.extend(checklist_ids.iter());
        targets.extend(item_ids.iter());
        targets.extend(list_ids.iter());
        targets.extend(label_ids.iter());
        targets.extend(field_ids.iter());
        let board_id_owned = board_id.to_owned();
        targets.insert(&board_id_owned);
        let dropped: Vec<Id> =
            self.queue.iter().filter(|op| targets.contains(&op.target)).map(|op| op.op_id.clone()).collect();

        let store = self.store.as_ref();
        for id in &item_ids {
            self.items.remove(id);
            unpersist(store, "checklist_item", id);
        }
        for id in &checklist_ids {
            self.checklists.remove(id);
            unpersist(store, "checklist", id);
        }
        for id in &card_ids {
            self.cards.remove(id);
            unpersist(store, "card", id);
            if let Some(comments) = self.comments.remove(id) {
                for comment_id in comments.keys() {
                    unpersist(store, "comment", comment_id);
                }
            }
            self.watches.remove(id);
            unpersist(store, "watch", id);
        }
        for id in &list_ids {
            self.lists.remove(id);
            unpersist(store, "list", id);
        }
        for id in &label_ids {
            self.labels.remove(id);
            unpersist(store, "label", id);
        }
        for id in &field_ids {
            self.custom_fields.remove(id);
            unpersist(store, "custom_field", id);
        }
        for key in &member_keys {
            self.board_members.remove(key);
            unpersist(store, "board_member", key);
        }
        self.stars.remove(board_id);
        unpersist(store, "star", board_id);
        self.boards.remove(board_id);
        unpersist(store, "board", board_id);
        self.loaded_boards.remove(board_id);
        unpersist(store, "loaded_board", board_id);
        for op_id in dropped {
            self.drop_op(&op_id);
        }
        self.changes.structure = true;
        self.changes.purged.insert(board_id.to_owned());
        self.changes.boards.insert(board_id.to_owned());
    }

    pub fn purge_workspace(&mut self, workspace_id: &str) {
        let boards: Vec<Id> =
            self.boards.values().filter(|b| b.workspace_id == workspace_id).map(|b| b.id.clone()).collect();
        for board in boards {
            self.purge_board(&board);
        }
        let keys: Vec<String> = self
            .workspace_members
            .iter()
            .filter(|(_, m)| m.workspace_id == workspace_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.workspace_members.remove(&key);
            unpersist(self.store.as_ref(), "workspace_member", &key);
        }
        self.workspaces.remove(workspace_id);
        unpersist(self.store.as_ref(), "workspace", workspace_id);
        self.changes.structure = true;
    }

    /// Aplica un cambio de `/sync` o del tiempo real.
    pub fn apply_change(&mut self, item: ChangeItem) -> Vec<Followup> {
        match item.op {
            ChangeOp::Purge => {
                match item.entity.as_str() {
                    "board" => self.purge_board(&item.id),
                    "workspace" => self.purge_workspace(&item.id),
                    _ => {}
                }
                Vec::new()
            }
            ChangeOp::Delete => {
                self.remove(&item.entity, &item.id, Some(&item.scope.id));
                Vec::new()
            }
            ChangeOp::Upsert => {
                if self.defer(&item) {
                    return Vec::new();
                }
                let Some(data) = item.data else { return vec![Followup::Sync] };
                self.upsert(&item.entity, data, false);
                // Acceso nuevo a un tablero: se descarga su contenido
                if item.entity == "board" && item.scope.kind == "user" && !self.loaded_boards.contains(&item.id) {
                    return vec![Followup::LoadBoard(item.id)];
                }
                Vec::new()
            }
        }
    }

    // ---- Arranque y descargas ----------------------------------------------------------

    /// Arranque completo (`/sync/bootstrap`): sustituye la réplica salvo la cola pendiente.
    pub fn apply_bootstrap(&mut self, data: Bootstrap) {
        let store = self.store.take();
        if let Some(store) = &store {
            for kind in [
                "workspace",
                "workspace_member",
                "board",
                "board_member",
                "star",
                "list",
                "card",
                "label",
                "custom_field",
                "checklist",
                "checklist_item",
                "watch",
                "reminder",
                "comment",
                "loaded_board",
            ] {
                let _ = store.delete_kind(kind);
            }
        }
        let queue = std::mem::take(&mut self.queue);
        let notifications = std::mem::take(&mut self.notifications);
        let drafts = std::mem::take(&mut self.drafts);
        *self = Replica { store, queue, notifications, drafts, ..Replica::default() };

        let apply = |replica: &mut Replica| {
            if let Ok(me) = serde_json::from_value::<Me>(data.me) {
                replica.set_me(me);
            }
            for w in data.workspaces {
                replica.upsert("workspace", w, true);
            }
            for m in data.workspace_members {
                replica.upsert("workspace_member", m, true);
            }
            for b in data.boards {
                replica.upsert("board", b, true);
            }
            for s in data.board_stars {
                if let Ok(value) = serde_json::to_value(&s) {
                    replica.upsert("board_star", value, true);
                }
            }
            for card_id in data.card_watches {
                replica.upsert("card_watch", json!({ "card_id": card_id }), true);
            }
            for reminder in data.card_reminders {
                if let Ok(value) = serde_json::to_value(&reminder) {
                    replica.upsert("card_reminder", value, true);
                }
            }
            for c in data.inbox.cards {
                replica.upsert("card", c, true);
            }
            for c in data.inbox.checklists {
                replica.upsert("checklist", c, true);
            }
            for i in data.inbox.checklist_items {
                replica.upsert("checklist_item", i, true);
            }
            replica.set_cursor(data.cursor);
        };
        self.in_batch(apply);
        self.changes = Changes { structure: true, inbox: true, notifications: true, queue: true, ..Changes::default() };
    }

    /// Contenido de un tablero (`/sync/bootstrap/boards/{id}`): sustituye el local, salvo lo
    /// que tiene operaciones pendientes (por ejemplo, tarjetas creadas sin conexión).
    pub fn apply_board(&mut self, data: BoardBootstrap) {
        let Some(board_id) = data.board.get("id").and_then(Value::as_str).map(str::to_owned) else { return };
        let ids = |values: &[Value]| -> HashSet<Id> {
            values.iter().filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_owned)).collect()
        };
        let (list_ids, label_ids, card_ids) = (ids(&data.lists), ids(&data.labels), ids(&data.cards));
        let field_ids = ids(&data.custom_fields);
        let pending: HashSet<Id> = self.queue.iter().map(|op| op.target.clone()).collect();

        let stale_lists: Vec<Id> = self
            .lists
            .values()
            .filter(|l| l.board_id == board_id && !list_ids.contains(&l.id) && !pending.contains(&l.id))
            .map(|l| l.id.clone())
            .collect();
        let stale_labels: Vec<Id> = self
            .labels
            .values()
            .filter(|l| l.board_id == board_id && !label_ids.contains(&l.id) && !pending.contains(&l.id))
            .map(|l| l.id.clone())
            .collect();
        let stale_fields: Vec<Id> = self
            .custom_fields
            .values()
            .filter(|f| f.board_id == board_id && !field_ids.contains(&f.id) && !pending.contains(&f.id))
            .map(|f| f.id.clone())
            .collect();
        let stale_cards: Vec<Id> = self
            .cards
            .values()
            .filter(|c| {
                c.board_id.as_deref() == Some(&board_id) && !card_ids.contains(&c.id) && !pending.contains(&c.id)
            })
            .map(|c| c.id.clone())
            .collect();
        let stale_members: Vec<String> =
            self.board_members.iter().filter(|(_, m)| m.board_id == board_id).map(|(k, _)| k.clone()).collect();

        self.in_batch(|replica| {
            for id in stale_cards {
                replica.remove("card", &id, None);
            }
            for id in stale_lists {
                replica.remove("list", &id, None);
            }
            for id in stale_labels {
                replica.remove("label", &id, None);
            }
            for id in stale_fields {
                replica.remove("custom_field", &id, None);
            }
            for key in stale_members {
                replica.board_members.remove(&key);
                unpersist(replica.store.as_ref(), "board_member", &key);
            }
            replica.upsert("board", data.board, true);
            for m in data.members {
                replica.upsert(
                    "board_member",
                    json!({ "board_id": board_id, "user": m.user, "role": m.role, "joined_at": m.joined_at }),
                    true,
                );
            }
            for (entity, values) in [
                ("list", data.lists),
                ("label", data.labels),
                ("custom_field", data.custom_fields),
                ("card", data.cards),
                ("checklist", data.checklists),
                ("checklist_item", data.checklist_items),
            ] {
                for value in values {
                    let id = value.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    if !replica.is_pending(entity, &id) {
                        replica.upsert(entity, value, false);
                    }
                }
            }
            replica.loaded_boards.insert(board_id.clone());
            persist(replica.store.as_ref(), "loaded_board", &board_id, &true);
        });
        self.changes.boards.insert(board_id);
        self.changes.structure = true;
    }

    /// Comentarios descargados de una tarjeta (sustituyen la caché, salvo los pendientes).
    pub fn set_comments(&mut self, card_id: &str, comments: Vec<Value>) {
        let previous = self.comments.remove(card_id).unwrap_or_default();
        let mut by_card: HashMap<Id, Comment> = HashMap::new();
        for (id, comment) in previous {
            if self.is_pending("comment", &id) {
                by_card.insert(id, comment);
            } else {
                unpersist(self.store.as_ref(), "comment", &id);
            }
        }
        for value in comments {
            if let Ok(comment) = serde_json::from_value::<Comment>(value)
                && !by_card.contains_key(&comment.id)
            {
                persist(self.store.as_ref(), "comment", &comment.id, &comment);
                by_card.insert(comment.id.clone(), comment);
            }
        }
        self.comments.insert(card_id.to_owned(), by_card);
        self.changes.comments.insert(card_id.to_owned());
    }

    pub fn set_notifications(&mut self, notifications: Vec<Value>) {
        for id in self.notifications.keys() {
            unpersist(self.store.as_ref(), "notification", id);
        }
        self.notifications.clear();
        self.in_batch(|replica| {
            for value in notifications {
                replica.upsert("notification", value, true);
            }
        });
        self.changes.notifications = true;
    }

    /// Marca avisos como leídos localmente (la petición la hace quien llama).
    pub fn mark_read(&mut self, id: Option<&str>) {
        let stamp = now();
        let store = self.store.as_ref();
        for notification in self.notifications.values_mut() {
            if notification.read_at.is_none() && id.is_none_or(|id| id == notification.id) {
                notification.read_at = Some(stamp.clone());
                persist(store, "notification", &notification.id, &*notification);
            }
        }
        self.changes.notifications = true;
    }

    /// Quita un aviso o todos (`None`) y devuelve los quitados, por si hay que reponerlos.
    pub fn dismiss_notifications(&mut self, id: Option<&str>) -> Vec<Notification> {
        let ids: Vec<Id> =
            self.notifications.keys().filter(|k| id.is_none_or(|id| id == k.as_str())).cloned().collect();
        let mut removed = Vec::with_capacity(ids.len());
        self.in_batch(|r| {
            for id in &ids {
                if let Some(notification) = r.notifications.remove(id) {
                    unpersist(r.store.as_ref(), "notification", id);
                    removed.push(notification);
                }
            }
        });
        self.changes.notifications = true;
        removed
    }

    /// Repone avisos quitados con [`Replica::dismiss_notifications`] cuando el servidor no los descartó.
    pub fn restore_notifications(&mut self, notifications: Vec<Notification>) {
        self.in_batch(|r| {
            for notification in notifications {
                persist(r.store.as_ref(), "notification", &notification.id, &notification);
                r.notifications.insert(notification.id.clone(), notification);
            }
        });
        self.changes.notifications = true;
    }

    /// Escribe en una sola transacción todo lo que haga `f` (la réplica en memoria se actualiza igual).
    fn in_batch(&mut self, f: impl FnOnce(&mut Replica)) {
        let begun = self.store.as_ref().map(Store::begin);
        f(self);
        if let (Some(Ok(())), Some(store)) = (begun, &self.store)
            && let Err(e) = store.commit()
        {
            tracing::warn!("could not save the local data: {e}");
        }
    }

    // ---- Cola de operaciones -------------------------------------------------------------

    fn is_pending(&self, entity: &str, id: &str) -> bool {
        self.queue.iter().any(|op| op.entity == entity && op.target == id)
    }

    /// Si una tarjeta nueva aún no ha llegado al servidor (para subirle adjuntos después).
    pub fn card_unsent(&self, card_id: &str) -> bool {
        self.queue.iter().any(|op| {
            (op.entity == "card" && op.target == card_id)
                || (op.kind == CONVERT_ITEM && op.data.get("card_id").and_then(Value::as_str) == Some(card_id))
        })
    }

    /// Aplaza un cambio del servidor si la entidad tiene operaciones pendientes.
    fn defer(&mut self, item: &ChangeItem) -> bool {
        if item.op != ChangeOp::Upsert || item.data.is_none() || !self.is_pending(&item.entity, &item.id) {
            return false;
        }
        let key = (item.entity.clone(), item.id.clone());
        let version =
            |i: &ChangeItem| i.data.as_ref().and_then(|d| d.get("version")).and_then(Value::as_i64).unwrap_or(0);
        if self.deferred.get(&key).is_none_or(|previous| version(item) >= version(previous)) {
            self.deferred.insert(key, item.clone());
        }
        true
    }

    fn release_deferred(&mut self, entity: &str, id: &str) {
        if self.is_pending(entity, id) {
            return;
        }
        if let Some(item) = self.deferred.remove(&(entity.to_owned(), id.to_owned())) {
            self.apply_change(item);
        }
    }

    fn snapshot(&self, entity: &str, id: &str) -> Option<Value> {
        let value = match entity {
            "board" => serde_json::to_value(self.boards.get(id)?),
            "list" => serde_json::to_value(self.lists.get(id)?),
            "card" => serde_json::to_value(self.cards.get(id)?),
            "label" => serde_json::to_value(self.labels.get(id)?),
            "custom_field" => serde_json::to_value(self.custom_fields.get(id)?),
            "checklist" => serde_json::to_value(self.checklists.get(id)?),
            "checklist_item" => serde_json::to_value(self.items.get(id)?),
            "comment" => serde_json::to_value(self.comments.values().find_map(|c| c.get(id))?),
            _ => return None,
        };
        value.ok()
    }

    /// Encola una operación tras aplicar su efecto local (`optimistic`).
    fn run(
        &mut self,
        kind: &str,
        entity_id: Option<&str>,
        data: Value,
        target: &str,
        optimistic: impl FnOnce(&mut Self),
    ) {
        let entity = kind.split('.').next().unwrap_or_default().to_owned();
        let before = self.snapshot(&entity, target);
        optimistic(self);
        let op = PendingOp {
            op_id: new_id(),
            kind: kind.to_owned(),
            entity_id: entity_id.map(str::to_owned),
            data,
            entity,
            target: target.to_owned(),
            before,
            client_ts: now(),
            attempts: 0,
        };
        if let Some(store) = self.store()
            && let Ok(json) = serde_json::to_string(&op)
            && let Err(e) = store.push_op(&op.op_id, &json)
        {
            tracing::warn!("could not save the operation: {e}");
        }
        self.queue.push_back(op);
        self.changes.queue = true;
    }

    fn drop_op(&mut self, op_id: &str) {
        if let Some(pos) = self.queue.iter().position(|op| op.op_id == op_id) {
            self.queue.remove(pos);
        }
        if let Some(store) = self.store() {
            let _ = store.remove_op(op_id);
        }
        self.changes.queue = true;
    }

    /// Siguiente lote para `/sync/ops` (vacío si no hay nada pendiente).
    pub fn next_batch(&self) -> Vec<WireOp> {
        self.queue.iter().take(BATCH_SIZE).map(PendingOp::wire).collect()
    }

    /// Si alguna operación del lote enviado sigue en la cola: el servidor no pudo procesarla y
    /// hay que esperar antes de enviarla otra vez.
    pub fn awaits_retry(&self, sent: &[WireOp]) -> bool {
        sent.iter().any(|wire| self.queue.iter().any(|op| op.op_id == wire.op_id))
    }

    /// Procesa la respuesta de `/sync/ops` para el lote enviado.
    pub fn settle(&mut self, sent: &[WireOp], results: Vec<OpResult>) -> Vec<Notice> {
        let mut by_id: HashMap<Id, OpResult> = results.into_iter().map(|r| (r.op_id.clone(), r)).collect();
        let mut notices = Vec::new();
        for wire in sent {
            let Some(pos) = self.queue.iter().position(|op| op.op_id == wire.op_id) else { continue };
            let Some(op) = self.queue.remove(pos) else { continue };
            self.changes.queue = true;
            let result = by_id.remove(&op.op_id);
            // Sale de la cola guardada si el servidor la ha resuelto o ya no se va a reintentar
            let settled = result.as_ref().is_some_and(|r| {
                matches!(r.status.as_str(), "applied" | "duplicate" | "rejected") || op.attempts + 1 >= MAX_ATTEMPTS
            });
            if settled && let Some(store) = self.store() {
                let _ = store.remove_op(&op.op_id);
            }
            match result {
                Some(result) if matches!(result.status.as_str(), "applied" | "duplicate") => {
                    // Si quedan más operaciones sobre la misma entidad, su respuesta traerá un estado más nuevo
                    if let Some(entity) = result.entity
                        && !self.is_pending(&op.entity, &op.target)
                    {
                        if op.kind == CONVERT_ITEM {
                            // Lo que crea es una tarjeta (el elemento ya no existe)
                            if entity.get("checklist_id").is_none() {
                                self.upsert("card", entity, false);
                            }
                        } else {
                            self.upsert(&op.entity, entity, false);
                        }
                    }
                    if result.conflict {
                        notices.push(Notice::Conflict);
                    }
                    self.release_deferred(&op.entity, &op.target);
                }
                Some(result) if result.status == "rejected" || op.attempts + 1 >= MAX_ATTEMPTS => {
                    self.revert(&op, result.entity);
                    notices.push(Notice::Rejected(result.error.map(|e| e.message).filter(|m| !m.is_empty())));
                    self.release_deferred(&op.entity, &op.target);
                }
                // Error del servidor al procesarla (o sin respuesta): se reintenta más tarde, en
                // su sitio de la cola. Al final pasaría detrás de las que dependen de ella
                _ => {
                    let op = PendingOp { attempts: op.attempts + 1, ..op };
                    if let Some(store) = self.store()
                        && let Ok(json) = serde_json::to_string(&op)
                    {
                        let _ = store.update_op(&op.op_id, &json);
                    }
                    self.queue.insert(pos, op);
                }
            }
        }
        notices
    }

    /// Vuelve al estado del servidor tras un rechazo (o deshace la creación).
    fn revert(&mut self, op: &PendingOp, server: Option<Value>) {
        if op.kind == BLOCK
            && let Some(blocker) = op.data.get("blocked_by_id").and_then(Value::as_str)
            && let Some(other) = self.cards.get(blocker)
        {
            // La otra tarjeta vuelve a como estaba: su lista de las que bloquea
            let blocked = op.data.get("blocked").and_then(Value::as_bool).unwrap_or(false);
            let mut ids: Vec<Id> = other.blocks.iter().filter(|id| **id != op.target).cloned().collect();
            if !blocked {
                ids.push(op.target.clone());
            }
            self.patch::<Card>("card", blocker, json!({ "blocks": ids }));
        }
        if op.kind == CONVERT_ITEM {
            // Ni tarjeta nueva ni elemento quitado
            if let Some(card) = op.data.get("card_id").and_then(Value::as_str) {
                self.remove("card", card, None);
            }
            if let Some(item) = server.filter(|v| v.get("checklist_id").is_some()).or_else(|| op.before.clone()) {
                self.upsert("checklist_item", item, true);
            }
            return;
        }
        match (server, &op.before) {
            (Some(entity), _) => self.upsert(&op.entity, entity, true),
            (None, Some(before)) => {
                // Un comentario borrado se vuelve a poner en la caché de su tarjeta
                if op.entity == "comment"
                    && let Some(card) = before.get("card_id").and_then(Value::as_str)
                {
                    self.comments.entry(card.to_owned()).or_default();
                }
                self.upsert(&op.entity, before.clone(), true);
            }
            (None, None) => self.remove(&op.entity, &op.target, None),
        }
    }

    // ---- Acciones del usuario (docs/sincronizacion.md#catálogo-de-operaciones-sincronizables) ----

    fn patch<T: Serialize + DeserializeOwned>(&mut self, entity: &str, id: &str, changes: Value) {
        let Some(mut current) = self.snapshot(entity, id) else { return };
        if let (Value::Object(obj), Value::Object(changes)) = (&mut current, changes) {
            obj.extend(changes);
        }
        if serde_json::from_value::<T>(current.clone()).is_ok() {
            self.upsert(entity, current, true);
        }
    }

    pub fn update_board(&mut self, board_id: &str, changes: Value) {
        self.run("board.update", Some(board_id), changes.clone(), board_id, |r| {
            r.patch::<Board>("board", board_id, changes);
        });
    }

    pub fn star(&mut self, board_id: &str, starred: bool) {
        let last = self.starred_boards().last().and_then(|b| self.stars.get(&b.id)).map(|s| s.position.clone());
        let position = position_between(last.as_deref(), None);
        let (kind, data) =
            if starred { ("board.star", json!({ "position": position })) } else { ("board.unstar", json!({})) };
        self.run(kind, Some(board_id), data, board_id, |r| {
            if starred {
                r.upsert("board_star", json!({ "board_id": board_id, "position": position }), true);
            } else {
                r.remove("board_star", board_id, None);
            }
        });
    }

    pub fn create_list(&mut self, board_id: &str, name: &str) -> Id {
        self.create_list_at(board_id, name, None, None)
    }

    /// Lista nueva en `position` (al final si no se indica) y con su límite de tarjetas.
    pub fn create_list_at(
        &mut self,
        board_id: &str,
        name: &str,
        position: Option<String>,
        card_limit: Option<i64>,
    ) -> Id {
        let id = new_id();
        let position = position.unwrap_or_else(|| {
            let last = self.lists_of(board_id).last().map(|l| l.position.clone());
            position_between(last.as_deref(), None)
        });
        let mut data = json!({ "id": id, "board_id": board_id, "name": name, "position": position });
        if let Some(limit) = card_limit {
            data["card_limit"] = json!(limit);
        }
        self.run("list.create", None, data.clone(), &id, |r| r.upsert("list", data, true));
        id
    }

    /// Fija o quita (`None`) el límite de tarjetas de una lista: solo es un aviso.
    pub fn set_list_limit(&mut self, list_id: &str, card_limit: Option<i64>) {
        let changes = json!({ "card_limit": card_limit });
        self.run("list.update", Some(list_id), changes.clone(), list_id, |r| {
            r.patch::<BoardList>("list", list_id, changes);
        });
    }

    pub fn update_list(&mut self, list_id: &str, name: Option<&str>, position: Option<&str>) {
        let mut changes = Map::new();
        if let Some(name) = name {
            changes.insert("name".into(), name.into());
        }
        if let Some(position) = position {
            changes.insert("position".into(), position.into());
        }
        let changes = Value::Object(changes);
        self.run("list.update", Some(list_id), changes.clone(), list_id, |r| {
            r.patch::<BoardList>("list", list_id, changes);
        });
    }

    pub fn archive_list(&mut self, list_id: &str, archived: bool) {
        let stamp = archived.then(now);
        self.run("list.archive", Some(list_id), json!({ "archived": archived }), list_id, |r| {
            r.patch::<BoardList>("list", list_id, json!({ "archived_at": stamp }));
        });
    }

    /// Tarjeta local nueva (optimista) en un destino: su id, la posición (al final si no se
    /// indica), los datos de destino para la operación y la tarjeta con `fields` añadidos.
    fn new_card(
        &self,
        place: &Place,
        position: Option<String>,
        fields: Value,
    ) -> (Id, String, Map<String, Value>, Value) {
        let id = new_id();
        let siblings = match place {
            Place::List(list) => self.cards_of_list(list),
            Place::Inbox => self.inbox_cards(),
        };
        let position = position.unwrap_or_else(|| position_between(siblings.last().map(|c| c.position.as_str()), None));
        let mut target = Map::new();
        let (list_id, board_id) = match place {
            Place::List(list) => {
                target.insert("list_id".into(), json!(list));
                (Some(list.clone()), self.lists.get(list).map(|l| l.board_id.clone()))
            }
            Place::Inbox => {
                target.insert("inbox".into(), json!(true));
                (None, None)
            }
        };
        let mut card = json!({
            "id": id, "title": "", "position": position, "board_id": board_id, "list_id": list_id,
            "inbox": matches!(place, Place::Inbox), "created_by": self.me.as_ref().map(|m| m.id.clone()),
            "created_at": now(), "version": 0,
        });
        if let (Value::Object(card), Value::Object(fields)) = (&mut card, fields) {
            card.extend(fields);
        }
        (id, position, target, card)
    }

    /// Crea una tarjeta al final de una lista o de la bandeja (o en `position`).
    pub fn create_card(&mut self, place: &Place, title: &str, position: Option<String>) -> Id {
        let (id, position, mut data, card) = self.new_card(place, position, json!({ "title": title }));
        data.extend([("id".into(), json!(id)), ("title".into(), json!(title)), ("position".into(), json!(position))]);
        self.run("card.create", None, Value::Object(data), &id, |r| r.upsert("card", card, true));
        id
    }

    /// Tarjeta nueva a partir de otra, plantilla o no (docs/personalizacion.md). Lo que
    /// depende del servidor (checklists, etiquetas de otro tablero…) llega con su respuesta.
    pub fn copy_card(
        &mut self,
        source_id: &str,
        place: &Place,
        title: &str,
        keep: CopyKeep,
        position: Option<String>,
    ) -> Option<Id> {
        let source = self.cards.get(source_id)?.clone();
        let same_board = match place {
            Place::List(list) => self.lists.get(list).map(|l| &l.board_id) == source.board_id.as_ref(),
            Place::Inbox => false,
        };
        let cover = source
            .cover_color()
            .map(|c| json!({ "color": c, "size": source.cover.as_ref().and_then(|v| v.get("size")) }));
        let local = json!({
            "title": title, "description": source.description, "description_version": i64::from(source.has_description()),
            "start_at": source.start_at, "due_at": source.due_at, "due_reminder_minutes": source.due_reminder_minutes,
            "recurrence": source.recurrence, "cover": cover,
            "label_ids": if same_board && keep.labels { source.label_ids.clone() } else { Vec::new() },
            "member_ids": if same_board && keep.members { source.member_ids.clone() } else { Vec::new() },
            "custom_fields": if same_board && keep.custom_fields { source.custom_fields.clone() } else { Vec::new() },
        });
        let (id, position, mut data, card) = self.new_card(place, position, local);
        data.extend([
            ("id".into(), json!(id)),
            ("source_id".into(), json!(source_id)),
            ("title".into(), json!(title)),
            ("keep".into(), json!(keep.wire())),
            ("position".into(), json!(position)),
        ]);
        self.run("card.copy", None, Value::Object(data), &id, |r| r.upsert("card", card, true));
        Some(id)
    }

    /// Tarjeta espejo de otra en una lista: no copia nada, apunta a la original.
    pub fn mirror_card(&mut self, source_id: &str, list_id: &str, position: Option<String>) -> Option<Id> {
        let source = self.cards.get(source_id)?;
        let original = source.mirror_of_id.clone().unwrap_or_else(|| source.id.clone());
        let (id, position, mut data, card) =
            self.new_card(&Place::List(list_id.to_owned()), position, json!({ "mirror_of_id": original }));
        data.extend([
            ("id".into(), json!(id)),
            ("source_id".into(), json!(source_id)),
            ("position".into(), json!(position)),
        ]);
        self.run("card.mirror", None, Value::Object(data), &id, |r| r.upsert("card", card, true));
        Some(id)
    }

    pub fn update_card(&mut self, card_id: &str, patch: CardPatch) {
        let Some(card) = self.cards.get(card_id) else { return };
        let mut data = Map::new();
        let mut local = Map::new();
        if let Some(title) = patch.title {
            data.insert("title".into(), json!(title));
        }
        if let Some(description) = patch.description {
            data.insert("description".into(), json!(description));
            data.insert("description_base_version".into(), json!(card.description_version));
            local.insert("description_version".into(), json!(card.description_version + 1));
        }
        for (key, value) in [("start_at", patch.start_at), ("due_at", patch.due_at)] {
            if let Some(value) = value {
                data.insert(key.into(), json!(value));
            }
        }
        if let Some(minutes) = patch.due_reminder_minutes {
            data.insert("due_reminder_minutes".into(), json!(minutes));
        }
        if let Some(cover) = patch.cover {
            data.insert("cover".into(), json!(cover));
        }
        if let Some(is_template) = patch.is_template {
            data.insert("is_template".into(), json!(is_template));
        }
        let mut optimistic = data.clone();
        optimistic.remove("description_base_version");
        optimistic.extend(local);
        self.run("card.update", Some(card_id), Value::Object(data), card_id, |r| {
            r.patch::<Card>("card", card_id, Value::Object(optimistic));
        });
    }

    pub fn move_card(&mut self, card_id: &str, place: &Place, position: &str) {
        let Some(card) = self.cards.get(card_id) else { return };
        let (list_id, board_id) = match place {
            Place::List(list) => (Some(list.clone()), self.lists.get(list).map(|l| l.board_id.clone())),
            Place::Inbox => (None, None),
        };
        let crosses_board = board_id != card.board_id;
        let mut data = json!({ "position": position });
        match place {
            Place::List(list) => data["list_id"] = json!(list),
            Place::Inbox => data["inbox"] = json!(true),
        }
        let mut local = json!({
            "position": position, "list_id": list_id, "board_id": board_id, "inbox": matches!(place, Place::Inbox),
        });
        // Las etiquetas y los campos son del tablero: al cambiar de tablero se quitan
        if crosses_board {
            local["label_ids"] = json!([]);
            local["custom_fields"] = json!([]);
        }
        self.run("card.move", Some(card_id), data, card_id, |r| r.patch::<Card>("card", card_id, local));
    }

    pub fn complete_card(&mut self, card_id: &str, completed: bool) {
        let stamp = completed.then(now);
        self.run("card.complete", Some(card_id), json!({ "completed": completed }), card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "completed_at": stamp }));
        });
    }

    pub fn archive_card(&mut self, card_id: &str, archived: bool) {
        let stamp = archived.then(now);
        self.run("card.archive", Some(card_id), json!({ "archived": archived }), card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "archived_at": stamp }));
        });
    }

    pub fn delete_card(&mut self, card_id: &str) {
        self.run("card.delete", Some(card_id), json!({}), card_id, |r| {
            r.remove("card", card_id, None);
            // Sus espejos se borran con ella
            let mirrors: Vec<Id> =
                r.cards.values().filter(|c| c.mirror_of_id.as_deref() == Some(card_id)).map(|c| c.id.clone()).collect();
            for mirror in mirrors {
                r.remove("card", &mirror, None);
            }
        });
    }

    pub fn toggle_label(&mut self, card_id: &str, label_id: &str, attached: bool) {
        let Some(card) = self.cards.get(card_id) else { return };
        let mut ids: Vec<Id> = card.label_ids.iter().filter(|id| *id != label_id).cloned().collect();
        if attached {
            ids.push(label_id.to_owned());
        }
        self.run("card.label", Some(card_id), json!({ "label_id": label_id, "attached": attached }), card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "label_ids": ids }));
        });
    }

    pub fn toggle_member(&mut self, card_id: &str, user_id: &str, attached: bool) {
        let Some(card) = self.cards.get(card_id) else { return };
        let mut ids: Vec<Id> = card.member_ids.iter().filter(|id| *id != user_id).cloned().collect();
        if attached {
            ids.push(user_id.to_owned());
        }
        self.run("card.member", Some(card_id), json!({ "user_id": user_id, "attached": attached }), card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "member_ids": ids }));
        });
    }

    /// Marca o desmarca que `card_id` está bloqueada por `blocker_id` (`card.block`). Comprueba en
    /// la réplica lo que comprobará el servidor, para no encolar algo que va a rechazar.
    pub fn block_card(
        &mut self,
        card_id: &str,
        blocker_id: &str,
        blocked: bool,
    ) -> std::result::Result<(), BlockError> {
        let card = self.cards.get(card_id).ok_or(BlockError::Unavailable)?;
        let mut blockers: Vec<Blocker> = card.blocked_by.iter().filter(|b| b.id != blocker_id).cloned().collect();
        if blocked {
            let blocker = self.cards.get(blocker_id).ok_or(BlockError::Unavailable)?;
            if blocker_id == card_id
                || card.board_id.is_none()
                || blocker.board_id.is_none()
                || blocker.mirror_of_id.is_some()
            {
                return Err(BlockError::NotOnBoard);
            }
            if card.blocked_by.iter().any(|b| b.id == blocker_id) {
                return Ok(());
            }
            if card.blocked_by.len() >= MAX_BLOCKERS {
                return Err(BlockError::TooMany);
            }
            if self.depends_on(blocker_id, card_id) {
                return Err(BlockError::Cycle);
            }
            blockers.push(Blocker {
                id: blocker_id.to_owned(),
                done: self.blocker_done(&Blocker { id: blocker_id.to_owned(), done: false }),
            });
        } else if !card.blocked_by.iter().any(|b| b.id == blocker_id) {
            return Ok(());
        }
        let blocks: Option<Vec<Id>> = self.cards.get(blocker_id).map(|b| {
            let mut ids: Vec<Id> = b.blocks.iter().filter(|id| *id != card_id).cloned().collect();
            if blocked {
                ids.push(card_id.to_owned());
            }
            ids
        });
        self.run(BLOCK, Some(card_id), json!({ "blocked_by_id": blocker_id, "blocked": blocked }), card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "blocked_by": blockers }));
            if let Some(blocks) = blocks {
                r.patch::<Card>("card", blocker_id, json!({ "blocks": blocks }));
            }
        });
        Ok(())
    }

    // ---- Recordatorios personales (docs/personalizacion.md#recordatorios-personales) --------------

    /// Mi recordatorio de una tarjeta, si tengo uno pendiente.
    pub fn reminder_of(&self, card_id: &str) -> Option<&str> {
        self.reminders.get(card_id).map(String::as_str)
    }

    /// Pone (o quita, con `None`) mi recordatorio de una tarjeta. Solo lo veo yo.
    pub fn set_reminder(&mut self, card_id: &str, remind_at: Option<&str>) {
        self.run("card.remind", Some(card_id), json!({ "remind_at": remind_at }), card_id, |r| match remind_at {
            Some(at) => r.upsert("card_reminder", json!({ "card_id": card_id, "remind_at": at }), true),
            None => r.remove("card_reminder", card_id, None),
        });
    }

    // ---- Borradores de comentario ---------------------------------------------------------------

    /// Comentario a medio escribir de una tarjeta (solo en este equipo, nunca se envía).
    pub fn comment_draft(&self, card_id: &str) -> Option<String> {
        let stored = self.store().and_then(|s| s.meta(&format!("draft:{card_id}")).ok().flatten());
        stored.or_else(|| self.drafts.get(card_id).cloned()).filter(|d| !d.trim().is_empty())
    }

    pub fn set_comment_draft(&mut self, card_id: &str, text: &str) {
        let text = if text.trim().is_empty() { "" } else { text };
        if let Some(store) = self.store()
            && let Err(e) = store.set_meta(&format!("draft:{card_id}"), text)
        {
            tracing::warn!("could not save the comment draft: {e}");
        }
        if text.is_empty() {
            self.drafts.remove(card_id);
        } else {
            self.drafts.insert(card_id.to_owned(), text.to_owned());
        }
    }

    pub fn watch_card(&mut self, card_id: &str, watching: bool) {
        self.run("card.watch", Some(card_id), json!({ "watching": watching }), card_id, |r| {
            if watching {
                r.upsert("card_watch", json!({ "card_id": card_id }), true);
            } else {
                r.remove("card_watch", card_id, None);
            }
        });
    }

    pub fn create_label(&mut self, board_id: &str, color: &str, name: Option<&str>) -> Id {
        let id = new_id();
        let last = self.labels_of(board_id).last().map(|l| l.position.clone());
        let position = position_between(last.as_deref(), None);
        let data = json!({ "id": id, "board_id": board_id, "color": color, "name": name, "position": position });
        self.run("label.create", None, data.clone(), &id, |r| r.upsert("label", data, true));
        id
    }

    pub fn update_label(&mut self, label_id: &str, name: Option<Option<&str>>, color: Option<&str>) {
        let mut changes = Map::new();
        if let Some(name) = name {
            changes.insert("name".into(), json!(name));
        }
        if let Some(color) = color {
            changes.insert("color".into(), json!(color));
        }
        let changes = Value::Object(changes);
        self.run("label.update", Some(label_id), changes.clone(), label_id, |r| {
            r.patch::<Label>("label", label_id, changes);
        });
    }

    pub fn delete_label(&mut self, label_id: &str) {
        self.run("label.delete", Some(label_id), json!({}), label_id, |r| {
            r.remove("label", label_id, None);
            let cards: Vec<(Id, Vec<Id>)> = r
                .cards
                .values()
                .filter(|c| c.label_ids.iter().any(|l| l == label_id))
                .map(|c| (c.id.clone(), c.label_ids.iter().filter(|l| *l != label_id).cloned().collect()))
                .collect();
            for (card_id, ids) in cards {
                r.patch::<Card>("card", &card_id, json!({ "label_ids": ids }));
            }
        });
    }

    // ---- Campos personalizados ----

    /// Crea un campo al final de los del tablero. `options` solo cuenta en los de tipo lista.
    pub fn create_field(
        &mut self,
        board_id: &str,
        name: &str,
        kind: &str,
        options: Vec<FieldOption>,
        show_on_front: bool,
        sum: Option<(bool, Option<String>)>,
    ) -> Id {
        let id = new_id();
        let last = self.fields_of(board_id).last().map(|f| f.position.clone());
        let position = position_between(last.as_deref(), None);
        let mut data = json!({
            "id": id, "board_id": board_id, "name": name, "type": kind, "show_on_front": show_on_front, "position": position,
        });
        if kind == "list" {
            data["options"] = json!(options);
        }
        // Sumar en las listas: solo los de número
        if kind == "number"
            && let Some((sum_in_lists, unit)) = sum
        {
            data["sum_in_lists"] = json!(sum_in_lists);
            data["unit"] = json!(unit);
        }
        let mut local = data.clone();
        local["version"] = json!(0);
        self.run("custom_field.create", None, data, &id, |r| r.upsert("custom_field", local, true));
        id
    }

    pub fn update_field(&mut self, field_id: &str, patch: FieldPatch) {
        let Some(field) = self.custom_fields.get(field_id).cloned() else { return };
        let mut changes = Map::new();
        if let Some(name) = patch.name {
            changes.insert("name".into(), json!(name));
        }
        if let Some(options) = &patch.options {
            changes.insert("options".into(), json!(options));
        }
        if let Some(show) = patch.show_on_front {
            changes.insert("show_on_front".into(), json!(show));
        }
        if field.kind == "number" {
            if let Some(sum) = patch.sum_in_lists {
                changes.insert("sum_in_lists".into(), json!(sum));
            }
            if let Some(unit) = patch.unit {
                changes.insert("unit".into(), json!(unit));
            }
        }
        if let Some(position) = patch.position {
            changes.insert("position".into(), json!(position));
        }
        let changes = Value::Object(changes);
        self.run("custom_field.update", Some(field_id), changes.clone(), field_id, |r| {
            r.patch::<CustomField>("custom_field", field_id, changes);
            // Los valores de las opciones quitadas desaparecen
            if let Some(options) = patch.options {
                let kept: HashSet<Id> = options.into_iter().map(|o| o.id).collect();
                r.drop_values(&field, |value| value.as_str().is_none_or(|id| !kept.contains(id)));
            }
        });
    }

    pub fn delete_field(&mut self, field_id: &str) {
        let Some(field) = self.custom_fields.get(field_id).cloned() else { return };
        self.run("custom_field.delete", Some(field_id), json!({}), field_id, |r| {
            r.remove("custom_field", field_id, None);
            r.drop_values(&field, |_| true);
        });
    }

    fn drop_values(&mut self, field: &CustomField, drop: impl Fn(&Value) -> bool) {
        let cards: Vec<(Id, Vec<crate::model::FieldValue>)> = self
            .cards
            .values()
            .filter(|c| c.board_id.as_deref() == Some(&field.board_id))
            .filter(|c| c.custom_fields.iter().any(|f| f.field_id == field.id && drop(&f.value)))
            .map(|c| {
                let kept =
                    c.custom_fields.iter().filter(|f| f.field_id != field.id || !drop(&f.value)).cloned().collect();
                (c.id.clone(), kept)
            })
            .collect();
        for (card_id, kept) in cards {
            self.patch::<Card>("card", &card_id, json!({ "custom_fields": kept }));
        }
    }

    /// Fija o quita (`None`) el valor de un campo en una tarjeta. El valor ya va normalizado
    /// ([`crate::fields`]); la API lo vuelve a validar.
    pub fn set_field_value(&mut self, card_id: &str, field_id: &str, value: Option<Value>) {
        let Some(card) = self.cards.get(card_id) else { return };
        let mut values: Vec<crate::model::FieldValue> =
            card.custom_fields.iter().filter(|f| f.field_id != field_id).cloned().collect();
        if let Some(value) = &value {
            values.push(crate::model::FieldValue { field_id: field_id.to_owned(), value: value.clone() });
        }
        let data = json!({ "field_id": field_id, "value": value });
        self.run("card.field", Some(card_id), data, card_id, |r| {
            r.patch::<Card>("card", card_id, json!({ "custom_fields": values }));
        });
    }

    pub fn create_checklist(&mut self, card_id: &str, title: &str) -> Id {
        let id = new_id();
        let last = self.checklists_of(card_id).last().map(|c| c.position.clone());
        let position = position_between(last.as_deref(), None);
        let data = json!({ "id": id, "card_id": card_id, "title": title, "position": position });
        self.run("checklist.create", None, data.clone(), &id, |r| r.upsert("checklist", data, true));
        id
    }

    pub fn update_checklist(&mut self, checklist_id: &str, title: &str) {
        self.run("checklist.update", Some(checklist_id), json!({ "title": title }), checklist_id, |r| {
            r.patch::<Checklist>("checklist", checklist_id, json!({ "title": title }));
        });
    }

    pub fn delete_checklist(&mut self, checklist_id: &str) {
        self.run("checklist.delete", Some(checklist_id), json!({}), checklist_id, |r| {
            let items: Vec<Id> = r.items_of(checklist_id).into_iter().map(|i| i.id).collect();
            for item in items {
                r.remove("checklist_item", &item, None);
            }
            r.remove("checklist", checklist_id, None);
        });
    }

    pub fn create_item(&mut self, checklist_id: &str, text: &str) -> Id {
        let id = new_id();
        let last = self.items_of(checklist_id).last().map(|i| i.position.clone());
        let position = position_between(last.as_deref(), None);
        let data = json!({ "id": id, "checklist_id": checklist_id, "text": text, "position": position });
        let local =
            json!({ "id": id, "checklist_id": checklist_id, "text": text, "position": position, "checked": false });
        self.run("checklist_item.create", None, data, &id, |r| r.upsert("checklist_item", local, true));
        id
    }

    pub fn update_item(&mut self, item_id: &str, text: Option<&str>, checked: Option<bool>) {
        let mut data = Map::new();
        let mut local = Map::new();
        if let Some(text) = text {
            data.insert("text".into(), json!(text));
        }
        if let Some(checked) = checked {
            data.insert("checked".into(), json!(checked));
            local.insert("checked_at".into(), json!(checked.then(now)));
        }
        local.extend(data.clone());
        self.run("checklist_item.update", Some(item_id), Value::Object(data), item_id, |r| {
            r.patch::<ChecklistItem>("checklist_item", item_id, Value::Object(local));
        });
    }

    pub fn delete_item(&mut self, item_id: &str) {
        self.run("checklist_item.delete", Some(item_id), json!({}), item_id, |r| {
            r.remove("checklist_item", item_id, None);
        });
    }

    /// Convierte un elemento de checklist en una tarjeta de `list_id` (docs/personalizacion.md):
    /// justo detrás de la tarjeta de origen si es su lista, al final si no, con el texto y el
    /// vencimiento del elemento y su responsable si es miembro del tablero de destino. El
    /// elemento desaparece en la misma operación.
    pub fn convert_item(&mut self, item_id: &str, list_id: &str) -> Option<Id> {
        let item = self.items.get(item_id)?.clone();
        let board_id = self.lists.get(list_id)?.board_id.clone();
        let source = self.checklists.get(&item.checklist_id).and_then(|c| self.cards.get(&c.card_id)).cloned();
        let position = source.filter(|s| s.list_id.as_deref() == Some(list_id) && s.archived_at.is_none()).map(|s| {
            // La columna del servidor usa la intercalación C: el orden de los bytes
            let next = self.cards_of_list(list_id).into_iter().map(|c| c.position).find(|p| *p > s.position);
            position_between(Some(&s.position), next.as_deref())
        });
        let assignee: Vec<Id> = item
            .assignee_id
            .clone()
            .filter(|user| self.members_of(&board_id).iter().any(|m| m.user.id == *user))
            .into_iter()
            .collect();
        let local = json!({ "title": item.text, "due_at": item.due_at, "member_ids": assignee });
        let (id, position, _, card) = self.new_card(&Place::List(list_id.to_owned()), position, local);
        let data = json!({ "card_id": id, "list_id": list_id, "position": position });
        self.run(CONVERT_ITEM, Some(item_id), data, item_id, |r| {
            r.upsert("card", card, true);
            r.remove("checklist_item", item_id, None);
        });
        Some(id)
    }

    pub fn create_comment(&mut self, card_id: &str, body: &str) -> Id {
        self.reply_comment(card_id, body, None)
    }

    /// Comentario nuevo o, con `parent`, respuesta a otro de la misma tarjeta. Como en la API, la
    /// respuesta a una respuesta cuelga de la raíz del hilo (un solo nivel).
    pub fn reply_comment(&mut self, card_id: &str, body: &str, parent: Option<&str>) -> Id {
        let id = new_id();
        let user = self.me.as_ref().map(Me::summary);
        let parent = parent.map(|p| {
            self.comments
                .get(card_id)
                .and_then(|c| c.get(p))
                .and_then(|c| c.parent_id.clone())
                .unwrap_or_else(|| p.to_owned())
        });
        let local = json!({
            "id": id, "card_id": card_id, "body": body, "user": user, "created_at": now(), "version": 0, "parent_id": parent,
        });
        let mut data = json!({ "id": id, "card_id": card_id, "body": body });
        if let Some(parent) = &parent {
            data["parent_id"] = json!(parent);
        }
        self.run("comment.create", None, data, &id, |r| {
            r.comments.entry(card_id.to_owned()).or_default();
            r.upsert("comment", local, true);
        });
        id
    }

    /// Fija un comentario arriba de su tarjeta (suelta el que hubiera) o lo suelta.
    pub fn pin_comment(&mut self, comment_id: &str, pinned: bool) {
        let me = self.me.as_ref().map(|m| m.id.clone());
        let Some(card_id) = self.comments.iter().find(|(_, c)| c.contains_key(comment_id)).map(|(k, _)| k.clone())
        else {
            return;
        };
        self.run("comment.pin", Some(comment_id), json!({ "pinned": pinned }), comment_id, |r| {
            let others: Vec<Id> = r.comments.get(&card_id).map_or_else(Vec::new, |c| {
                c.values().filter(|c| c.is_pinned() && (c.id != comment_id || !pinned)).map(|c| c.id.clone()).collect()
            });
            for other in others {
                r.patch::<Comment>("comment", &other, json!({ "pinned_at": null, "pinned_by": null }));
            }
            if pinned {
                r.patch::<Comment>("comment", comment_id, json!({ "pinned_at": now(), "pinned_by": me }));
            }
        });
    }

    pub fn update_comment(&mut self, comment_id: &str, body: &str) {
        self.run("comment.update", Some(comment_id), json!({ "body": body }), comment_id, |r| {
            r.patch::<Comment>("comment", comment_id, json!({ "body": body, "edited_at": now() }));
        });
    }

    pub fn delete_comment(&mut self, comment_id: &str) {
        self.run("comment.delete", Some(comment_id), json!({}), comment_id, |r| r.remove("comment", comment_id, None));
    }

    pub fn react(&mut self, comment_id: &str, emoji: &str, reacted: bool) {
        let me = self.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        self.run(
            "comment.reaction",
            Some(comment_id),
            json!({ "emoji": emoji, "reacted": reacted }),
            comment_id,
            |r| {
                let Some(comment) = r.comments.values().find_map(|c| c.get(comment_id)).cloned() else { return };
                let mut reactions = comment.reactions;
                match reactions.iter_mut().position(|x| x.emoji == emoji) {
                    Some(i) => {
                        let reaction = &mut reactions[i];
                        reaction.user_ids.retain(|u| *u != me);
                        if reacted {
                            reaction.user_ids.push(me.clone());
                        }
                        reaction.count = i64::try_from(reaction.user_ids.len()).unwrap_or(0);
                        if reaction.count == 0 {
                            reactions.remove(i);
                        }
                    }
                    None if reacted => reactions.push(crate::model::Reaction {
                        emoji: emoji.to_owned(),
                        count: 1,
                        user_ids: vec![me.clone()],
                    }),
                    None => {}
                }
                r.patch::<Comment>("comment", comment_id, json!({ "reactions": reactions }));
            },
        );
    }
}

#[cfg(test)]
mod tests;
