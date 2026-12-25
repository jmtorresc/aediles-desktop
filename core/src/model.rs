//! Entidades del contrato de la API (`Api/openapi/v1.json`). Los campos opcionales o que
//! pueden faltar en los eventos de tiempo real llevan valor por defecto.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub type Id = String;

/// Un `null` de la API vale como el valor por defecto (falso, lista vacía, texto vacío).
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(deserializer: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSummary {
    pub id: Id,
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub username: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Me {
    pub id: Id,
    pub name: String,
    pub username: String,
    pub email: String,
    #[serde(default, deserialize_with = "nullable")]
    pub email_verified: bool,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub locale: String,
    #[serde(default, deserialize_with = "nullable")]
    pub timezone: String,
    #[serde(default, deserialize_with = "nullable")]
    pub theme: String,
    #[serde(default, deserialize_with = "nullable")]
    pub colorblind_mode: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub email_notifications: String,
    #[serde(default)]
    pub notification_prefs: Value,
    #[serde(default, deserialize_with = "nullable")]
    pub two_factor_enabled: bool,
    /// Búsquedas guardadas de la cuenta (docs/busqueda.md): van con `/me` y se guardan en la
    /// réplica con él, así que se ven también sin conexión.
    #[serde(default, deserialize_with = "nullable")]
    pub saved_searches: Vec<SavedSearch>,
    /// Si la cuenta ha aceptado los términos de uso vigentes. `None` cuando no se sabe: un
    /// servidor anterior, o un perfil guardado antes de que existieran.
    #[serde(default)]
    pub terms_accepted: Option<bool>,
    /// Personas bloqueadas: sus comentarios se muestran plegados.
    #[serde(default, deserialize_with = "nullable")]
    pub blocked_user_ids: Vec<Id>,
}

/// Búsqueda guardada: nombre y consulta (docs/busqueda.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub id: Id,
    pub name: String,
    pub query: String,
}

impl Me {
    pub fn summary(&self) -> UserSummary {
        UserSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            username: self.username.clone(),
            avatar_url: self.avatar_url.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Id,
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub slug: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub visibility: String,
    #[serde(default)]
    pub my_role: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

/// Fondo de un tablero: de la paleta, un color `#rrggbb` o una imagen propia (ver
/// [`crate::background`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Background {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
    /// Tono medio de la imagen (`#rrggbb`); solo en las de tipo `image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl Default for Background {
    fn default() -> Self {
        Background { kind: "color".to_owned(), value: "blue".to_owned(), color: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub id: Id,
    pub workspace_id: Id,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub visibility: String,
    #[serde(default, deserialize_with = "nullable")]
    pub background: Background,
    #[serde(default)]
    pub settings: Value,
    #[serde(default, deserialize_with = "nullable")]
    pub is_template: bool,
    #[serde(default)]
    pub closed_at: Option<String>,
    #[serde(default)]
    pub my_role: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub starred: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

impl Board {
    /// Puede editar el contenido (administrador o miembro; no observador).
    pub fn can_edit(&self) -> bool {
        matches!(self.my_role.as_deref(), Some("admin" | "member"))
    }

    pub fn is_admin(&self) -> bool {
        self.my_role.as_deref() == Some("admin")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardList {
    pub id: Id,
    pub board_id: Id,
    pub name: String,
    pub position: String,
    /// Límite de tarjetas (WIP): solo avisa al pasarlo (docs/personalizacion.md).
    #[serde(default)]
    pub card_limit: Option<i64>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Badges {
    #[serde(default, deserialize_with = "nullable")]
    pub comments: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub attachments: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub checklist_items: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub checklist_items_checked: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: Id,
    #[serde(default)]
    pub board_id: Option<Id>,
    /// Número corto en su tablero (#42, docs/personalizacion.md#números-de-tarjeta). Lo pone el
    /// servidor: las creadas sin conexión no lo tienen hasta sincronizarse, y en la bandeja no hay.
    #[serde(default)]
    pub number: Option<i64>,
    #[serde(default)]
    pub list_id: Option<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub inbox: bool,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub description_version: i64,
    pub position: String,
    #[serde(default)]
    pub start_at: Option<String>,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub due_reminder_minutes: Option<i64>,
    #[serde(default)]
    pub recurrence: Option<Value>,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub cover: Option<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub is_template: bool,
    #[serde(default)]
    pub mirror_of_id: Option<Id>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub created_by: Option<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub label_ids: Vec<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub member_ids: Vec<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub badges: Badges,
    /// Valores de los campos personalizados del tablero (docs/personalizacion.md).
    #[serde(default, deserialize_with = "nullable")]
    pub custom_fields: Vec<FieldValue>,
    /// Tarjetas que la bloquean (docs/personalizacion.md#dependencias), con si ya no cuentan
    /// según el servidor. Sin títulos: pueden ser de un tablero que no se ve.
    #[serde(default, deserialize_with = "nullable")]
    pub blocked_by: Vec<Blocker>,
    /// Tarjetas que esta bloquea.
    #[serde(default, deserialize_with = "nullable")]
    pub blocks: Vec<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Una tarjeta que bloquea a otra: `done` si ya está completada o archivada (lo dice el servidor;
/// con la tarjeta en la réplica manda su estado local, ver `Replica::is_blocked`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub id: Id,
    #[serde(default, deserialize_with = "nullable")]
    pub done: bool,
}

impl Card {
    /// Valor de un campo personalizado, si lo tiene.
    pub fn field_value(&self, field_id: &str) -> Option<&Value> {
        self.custom_fields.iter().find(|f| f.field_id == field_id).map(|f| &f.value)
    }

    pub fn is_completed(&self) -> bool {
        self.completed_at.is_some()
    }

    pub fn has_description(&self) -> bool {
        self.description.as_deref().is_some_and(|d| !d.trim().is_empty())
    }

    /// Color de portada (`cover.color`), si lo tiene.
    pub fn cover_color(&self) -> Option<&str> {
        self.cover.as_ref()?.get("color")?.as_str()
    }

    /// Imagen adjunta de portada (`cover.attachment_id`), si lo es y tiene forma de UUID
    /// (docs/personalizacion.md#portadas-con-imagen). Va en rutas de la API y de la caché.
    pub fn cover_attachment(&self) -> Option<&str> {
        self.cover.as_ref()?.get("attachment_id")?.as_str().filter(|id| uuid::Uuid::parse_str(id).is_ok())
    }

    /// Si la portada ocupa toda la tarjeta (`size: full`); si no, va encima del título.
    pub fn cover_full(&self) -> bool {
        self.cover.as_ref().and_then(|c| c.get("size")).and_then(Value::as_str) == Some("full")
    }
}

/// Valor de un campo personalizado en una tarjeta: texto, número, fecha ISO, `true` o el id
/// de una opción.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldValue {
    pub field_id: Id,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOption {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

/// Campo personalizado de un tablero (docs/personalizacion.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomField {
    pub id: Id,
    pub board_id: Id,
    pub name: String,
    /// `text`, `number`, `date`, `checkbox` o `list`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "nullable")]
    pub options: Vec<FieldOption>,
    #[serde(default, deserialize_with = "nullable")]
    pub show_on_front: bool,
    /// Solo en los de número: su total se ve en la cabecera de cada lista y en las estadísticas.
    #[serde(default, deserialize_with = "nullable")]
    pub sum_in_lists: bool,
    /// Unidad del total («h», «€»…), en los de número.
    #[serde(default)]
    pub unit: Option<String>,
    pub position: String,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub id: Id,
    pub board_id: Id,
    #[serde(default)]
    pub name: Option<String>,
    pub color: String,
    pub position: String,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checklist {
    pub id: Id,
    pub card_id: Id,
    pub title: String,
    pub position: String,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChecklistItem {
    pub id: Id,
    pub checklist_id: Id,
    pub text: String,
    #[serde(default, deserialize_with = "nullable")]
    pub checked: bool,
    #[serde(default)]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub assignee_id: Option<Id>,
    pub position: String,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: String,
    #[serde(default, deserialize_with = "nullable")]
    pub count: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub user_ids: Vec<Id>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub id: Id,
    pub card_id: Id,
    #[serde(default)]
    pub user: Option<UserSummary>,
    pub body: String,
    #[serde(default)]
    pub edited_at: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub reactions: Vec<Reaction>,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    /// Comentario al que responde (la raíz del hilo: un solo nivel).
    #[serde(default)]
    pub parent_id: Option<Id>,
    /// Fijado arriba de la tarjeta (como mucho uno por tarjeta).
    #[serde(default)]
    pub pinned_at: Option<String>,
    #[serde(default)]
    pub pinned_by: Option<Id>,
}

impl Comment {
    pub fn is_pinned(&self) -> bool {
        self.pinned_at.is_some()
    }
}

/// Recordatorio personal de una tarjeta (docs/personalizacion.md#recordatorios-personales):
/// solo de quien lo pone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardReminder {
    pub card_id: Id,
    pub remind_at: String,
}

/// Versión anterior de la descripción (`GET /cards/{id}/description-versions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescriptionVersion {
    pub id: Id,
    #[serde(default)]
    pub description: Option<String>,
    /// Quién la escribió; `None` en el texto que había antes de empezar el historial.
    #[serde(default)]
    pub user: Option<NamedRef>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: Id,
    pub card_id: Id,
    #[serde(default)]
    pub user_id: Option<Id>,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub version: i64,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedRef {
    pub id: Id,
    #[serde(default, alias = "title")]
    pub name: String,
}

/// La invitación de un aviso; en qué está, con [`Notification::invitation_state`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvitationRef {
    pub id: Id,
    #[serde(default)]
    pub target_name: String,
    #[serde(default)]
    pub role: String,
    pub status: String,
    #[serde(default)]
    pub expires_at: String,
}

/// Comunicado de quien administra el servidor (`server.announcement`): trae ya su texto.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Announcement {
    pub title: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub id: Id,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub actor: Option<UserSummary>,
    #[serde(default)]
    pub board: Option<NamedRef>,
    #[serde(default)]
    pub card: Option<NamedRef>,
    /// Solo en las invitaciones (`board.invited`, `workspace.invited`).
    #[serde(default)]
    pub invitation: Option<InvitationRef>,
    #[serde(default)]
    pub announcement: Option<Announcement>,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub read_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardMember {
    pub board_id: Id,
    pub user: UserSummary,
    pub role: String,
    #[serde(default)]
    pub joined_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceMember {
    pub workspace_id: Id,
    pub user: UserSummary,
    pub role: String,
    #[serde(default)]
    pub joined_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Star {
    pub board_id: Id,
    pub position: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: Id,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub id: Id,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub user: Option<UserSummary>,
    /// Regla que lo hizo, si no fue una persona (docs/automatizaciones.md).
    #[serde(default)]
    pub automation: Option<ActivityAutomation>,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub created_at: Option<String>,
}

// ---- Protocolo de sincronización -------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: Id,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeOp {
    Upsert,
    Delete,
    Purge,
}

/// Elemento de `/sync` y del evento de tiempo real `change`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeItem {
    #[serde(default, deserialize_with = "nullable")]
    pub seq: i64,
    pub scope: Scope,
    pub entity: String,
    pub id: Id,
    pub op: ChangeOp,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub partial: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Delta {
    pub changes: Vec<ChangeItem>,
    pub cursor: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub has_more: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InboxData {
    #[serde(default, deserialize_with = "nullable")]
    pub cards: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub checklists: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub checklist_items: Vec<Value>,
}

/// Respuesta de `GET /sync/bootstrap`.
#[derive(Debug, Clone, Deserialize)]
pub struct Bootstrap {
    pub cursor: i64,
    pub me: Value,
    #[serde(default, deserialize_with = "nullable")]
    pub workspaces: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub workspace_members: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub boards: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub board_stars: Vec<Star>,
    #[serde(default, deserialize_with = "nullable")]
    pub card_watches: Vec<Id>,
    #[serde(default, deserialize_with = "nullable")]
    pub card_reminders: Vec<CardReminder>,
    #[serde(default)]
    pub inbox: InboxData,
}

/// Miembro tal como lo devuelve `GET /sync/bootstrap/boards/{id}` (usuario y rol en el mismo nivel).
#[derive(Debug, Clone, Deserialize)]
pub struct FlatMember {
    #[serde(flatten)]
    pub user: UserSummary,
    pub role: String,
    #[serde(default)]
    pub joined_at: Option<String>,
}

/// Respuesta de `GET /sync/bootstrap/boards/{id}`.
#[derive(Debug, Clone, Deserialize)]
pub struct BoardBootstrap {
    pub board: Value,
    #[serde(default, deserialize_with = "nullable")]
    pub members: Vec<FlatMember>,
    #[serde(default, deserialize_with = "nullable")]
    pub lists: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub custom_fields: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub cards: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub checklists: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub checklist_items: Vec<Value>,
}

/// Operación tal como se envía a `POST /sync/ops`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireOp {
    pub op_id: Id,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<Id>,
    pub data: Value,
    pub client_ts: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpError {
    #[serde(default, deserialize_with = "nullable")]
    pub code: String,
    #[serde(default, deserialize_with = "nullable")]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OpResult {
    pub op_id: Id,
    pub status: String,
    #[serde(default)]
    pub entity: Option<Value>,
    #[serde(default)]
    pub error: Option<OpError>,
    #[serde(default, deserialize_with = "nullable")]
    pub conflict: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OpsResponse {
    pub results: Vec<OpResult>,
    #[serde(default, deserialize_with = "nullable")]
    pub cursor: i64,
}

// ---- Configuración pública del servidor (`GET /api/v1/config`) ---------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeConfig {
    pub key: String,
    pub host: String,
    pub port: u16,
    pub scheme: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClients {
    #[serde(default)]
    pub desktop: Option<String>,
}

/// Versión más antigua de cada aplicación que el servidor admite.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinAppVersions {
    #[serde(default)]
    pub desktop: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default)]
    pub api_version: Option<String>,
    /// Versión del servidor (desde la 0.3.0).
    #[serde(default)]
    pub server_version: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub min_app_versions: MinAppVersions,
    /// Quién puede crear una cuenta: `open`, `invitation` o `closed`.
    #[serde(default)]
    pub registration: Option<String>,
    pub realtime: RealtimeConfig,
    #[serde(default)]
    pub oauth_clients: OAuthClients,
    #[serde(default)]
    pub account_url: Option<String>,
    #[serde(default)]
    pub register_url: Option<String>,
    /// La aplicación web, para lo que aquí no se hace (editar automatizaciones).
    #[serde(default)]
    pub web_url: Option<String>,
    /// Términos de uso y política de privacidad: páginas públicas del servidor, y la versión de
    /// los términos que hay que aceptar antes de escribir. Un servidor anterior no los trae.
    #[serde(default)]
    pub terms_url: Option<String>,
    #[serde(default)]
    pub privacy_url: Option<String>,
    #[serde(default)]
    pub terms_version: Option<String>,
}

impl ServerConfig {
    /// El servidor no admite altas: nadie puede crear una cuenta desde la aplicación.
    pub fn registration_closed(&self) -> bool {
        self.registration.as_deref() == Some("closed")
    }

    /// La aplicación es más antigua que la mínima que admite el servidor.
    pub fn requires_update(&self, app_version: &str) -> bool {
        self.min_app_versions.desktop.as_deref().is_some_and(|minimum| crate::version::is_older(app_version, minimum))
    }
}

/// Tablero borrado que la cuenta puede restaurar hasta su purga (docs/personalizacion.md#papelera-de-tableros).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedBoard {
    pub id: Id,
    pub workspace_id: Id,
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub background: Background,
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub purge_at: Option<String>,
}

/// Quien borró una tarjeta (papelera de tarjetas).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedBy {
    pub id: Id,
    pub name: String,
}

/// Tarjeta borrada de un tablero, en su papelera hasta la purga
/// (docs/personalizacion.md#papelera-de-tarjetas).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedCard {
    pub id: Id,
    #[serde(default)]
    pub number: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub list_id: Option<Id>,
    #[serde(default)]
    pub list_name: Option<String>,
    /// Si vuelve a su lista; si no, irá al final de la primera lista abierta.
    #[serde(default, deserialize_with = "nullable")]
    pub list_open: bool,
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub deleted_by: Option<DeletedBy>,
    #[serde(default)]
    pub purge_at: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub can_restore: bool,
}

/// Una página de la papelera de tarjetas y el cursor de la siguiente.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct DeletedCardsPage {
    #[serde(default, deserialize_with = "nullable")]
    pub data: Vec<DeletedCard>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

// ---- Estadísticas (docs/personalizacion.md#estadísticas) ---------------------------------

/// `GET /boards/{id}/stats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardStats {
    #[serde(default, deserialize_with = "nullable")]
    pub totals: StatsTotals,
    #[serde(default, deserialize_with = "nullable")]
    pub lists: Vec<ListStats>,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<LabelStats>,
    #[serde(default, deserialize_with = "nullable")]
    pub members: Vec<MemberStats>,
    #[serde(default, deserialize_with = "nullable")]
    pub weekly: Vec<WeekStats>,
    /// Totales de los campos de número que se suman en las listas.
    #[serde(default, deserialize_with = "nullable")]
    pub sums: Vec<SumStats>,
}

/// Total de un campo de número sobre las tarjetas sin archivar: en todo el tablero, por lista y
/// por persona.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SumStats {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub total: f64,
    #[serde(default, deserialize_with = "nullable")]
    pub lists: Vec<SumPart>,
    #[serde(default, deserialize_with = "nullable")]
    pub members: Vec<SumPart>,
}

/// La parte de un total que corresponde a una lista o a una persona.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SumPart {
    pub id: Id,
    #[serde(default, deserialize_with = "nullable")]
    pub total: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsTotals {
    #[serde(default, deserialize_with = "nullable")]
    pub open: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub completed: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub archived: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub overdue: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub due_week: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub no_due: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub blocked: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListStats {
    pub id: Id,
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub open: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub completed: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub overdue: i64,
    /// Días que llevan de media en la lista las abiertas; sin abiertas, ninguno.
    #[serde(default)]
    pub avg_days_in_list: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelStats {
    pub id: Id,
    #[serde(default)]
    pub name: Option<String>,
    pub color: String,
    #[serde(default, deserialize_with = "nullable")]
    pub count: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberStats {
    pub id: Id,
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub count: i64,
}

/// Una semana (empieza el lunes, `YYYY-MM-DD`): tarjetas creadas y completadas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeekStats {
    pub week: String,
    #[serde(default, deserialize_with = "nullable")]
    pub created: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub completed: i64,
}

// ---- Automatizaciones (docs/automatizaciones.md) ---------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityAutomation {
    pub id: Id,
    #[serde(default)]
    pub name: Option<String>,
}

/// Resumen de una regla ya traducido por la API.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AutomationSummary {
    #[serde(default)]
    pub trigger: String,
    #[serde(default, deserialize_with = "nullable")]
    pub conditions: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AutomationRunCard {
    pub id: Id,
    pub title: String,
}

/// Una ejecución del registro de una regla.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AutomationRun {
    pub id: Id,
    #[serde(default)]
    pub card: Option<AutomationRunCard>,
    /// `running`, `done`, `failed` o `throttled`.
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
}

/// Regla de un tablero. Aquí solo se muestra, se activa, se borra o, si es un botón, se pulsa;
/// se edita en la web.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Automation {
    pub id: Id,
    pub name: String,
    pub enabled: bool,
    /// Disparador tal como lo guarda la API (`{type, …}`); los botones llevan `scope`.
    #[serde(default)]
    pub trigger: Value,
    #[serde(default)]
    pub summary: AutomationSummary,
    #[serde(default)]
    pub last_run: Option<AutomationRun>,
    #[serde(default)]
    pub created_by: Option<UserSummary>,
}

/// Alcance de un botón de automatización (docs/automatizaciones.md#botones).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonScope {
    /// En el detalle de cada tarjeta, sobre esa tarjeta.
    Card,
    /// En el menú del tablero, sobre cada tarjeta de una lista.
    Board,
}

impl Automation {
    /// Si la regla es un botón activo, su alcance.
    pub fn button(&self) -> Option<ButtonScope> {
        if !self.enabled || self.trigger.get("type").and_then(Value::as_str) != Some("button") {
            return None;
        }
        match self.trigger.get("scope").and_then(Value::as_str) {
            Some("board") => Some(ButtonScope::Board),
            _ => Some(ButtonScope::Card),
        }
    }
}

// ---- Presencia (docs/sincronizacion.md#presencia) --------------------------------------

/// Alguien que tiene abierto un tablero ahora.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewer {
    pub user_id: Id,
    pub name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// Tarjeta que tiene abierta, si alguna.
    #[serde(default)]
    pub card_id: Option<Id>,
    /// `title` o `description` mientras los edita.
    #[serde(default)]
    pub editing: Option<String>,
}

// ---- Galería de fondos (docs/personalizacion.md#galería-de-fondos) --------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GalleryItem {
    pub id: String,
    pub name: String,
    pub color: String,
    pub thumbnail_url: String,
}

// ---- Plantillas de tablero incluidas (docs/personalizacion.md#plantillas-incluidas) ----

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TemplateLabel {
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub color: String,
}

/// Una plantilla del catálogo del servidor (`GET /board-templates`), en el idioma de la cuenta.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BoardTemplate {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Ilustración de la galería que lleva de fondo (su miniatura está en la galería).
    #[serde(default)]
    pub gallery: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub lists: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<TemplateLabel>,
    #[serde(default, deserialize_with = "nullable")]
    pub custom_fields: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub cards: u32,
}

// ---- Importación (docs/importacion.md) --------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ImportMember {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub suggested_user_id: Option<Id>,
}

/// Resumen del fichero (Trello, Aediles o CSV), para confirmar antes de importar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ImportPreview {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub lists: u32,
    #[serde(default)]
    pub cards: u32,
    #[serde(default)]
    pub archived_cards: u32,
    #[serde(default)]
    pub checklists: u32,
    #[serde(default)]
    pub comments: u32,
    #[serde(default)]
    pub attachments: u32,
    #[serde(default)]
    pub labels: u32,
    #[serde(default)]
    pub custom_fields: u32,
    #[serde(default, deserialize_with = "nullable")]
    pub members: Vec<ImportMember>,
}

/// Informe de una importación terminada.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ImportResult {
    pub board_id: Id,
    #[serde(default)]
    pub lists: u32,
    #[serde(default)]
    pub cards: u32,
    #[serde(default)]
    pub checklists: u32,
    #[serde(default)]
    pub comments: u32,
    #[serde(default)]
    pub attachments: u32,
    #[serde(default)]
    pub labels: u32,
    #[serde(default)]
    pub custom_fields: u32,
    /// Solo en las exportaciones de Aediles.
    #[serde(default)]
    pub dependencies: u32,
    #[serde(default, deserialize_with = "nullable")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ImportJob {
    pub id: Id,
    /// Formato que ha reconocido el servidor: `trello_json`, `aediles_json` o `csv`.
    #[serde(default, deserialize_with = "nullable")]
    pub source: String,
    /// `pending`, `queued`, `running`, `done` o `failed`.
    pub status: String,
    #[serde(default)]
    pub preview: Option<ImportPreview>,
    #[serde(default)]
    pub result: Option<ImportResult>,
    #[serde(default)]
    pub error: Option<String>,
}

impl ImportJob {
    pub fn is_running(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }
}

/// Página de una colección paginada por cursor.
#[derive(Debug, Clone, Deserialize)]
pub struct Page<T> {
    pub data: Vec<T>,
}

/// Resultado de la búsqueda (`GET /search`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchResults {
    #[serde(default, deserialize_with = "nullable")]
    pub cards: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub boards: Vec<Value>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_buttons_numbers_and_saved_searches() {
        let rule = |trigger: Value, enabled: bool| -> Automation {
            serde_json::from_value(
                json!({ "id": "a1", "name": "Pasar a revisión", "enabled": enabled, "trigger": trigger }),
            )
            .unwrap()
        };
        assert_eq!(rule(json!({ "type": "button", "scope": "card" }), true).button(), Some(ButtonScope::Card));
        assert_eq!(
            rule(json!({ "type": "button", "scope": "board", "list_id": "l1" }), true).button(),
            Some(ButtonScope::Board)
        );
        assert_eq!(rule(json!({ "type": "button", "scope": "card" }), false).button(), None);
        assert_eq!(rule(json!({ "type": "card.created" }), true).button(), None);

        let card: Card =
            serde_json::from_value(json!({ "id": "c1", "title": "T", "position": "a0", "number": 42 })).unwrap();
        assert_eq!(card.number, Some(42));
        let inbox: Card = serde_json::from_value(json!({ "id": "c2", "title": "T", "position": "a0" })).unwrap();
        assert_eq!(inbox.number, None);

        let me: Me = serde_json::from_value(json!({
            "id": "u1", "name": "Ana", "username": "ana", "email": "ana@x.test",
            "saved_searches": [{ "id": "s1", "name": "Lo mío", "query": "miembro:yo" }],
        }))
        .unwrap();
        assert_eq!(me.saved_searches[0].query, "miembro:yo");
        let old: Me =
            serde_json::from_value(json!({ "id": "u1", "name": "Ana", "username": "ana", "email": "a@x.test" }))
                .unwrap();
        assert!(old.saved_searches.is_empty());
    }
}
