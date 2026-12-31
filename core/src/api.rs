//! Cliente de la API v1 con el token Bearer de la sesión OAuth.
//!
//! - El token de acceso se renueva antes de caducar y, si la API responde 401, una vez más.
//!   Las renovaciones se serializan: el servidor rota el *refresh token* en cada uso y, si
//!   ve uno ya usado, revoca la sesión entera (detección de reutilización).
//! - Cada rotación se comunica a quien creó el cliente para guardarla en el llavero.
//! - Las funciones son asíncronas sobre Tokio; la interfaz las lanza en su runtime.

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, StatusCode, header};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::Url;

use crate::Result;
use crate::auth::{self, Tokens};
use crate::error::{ApiError, Error};
use crate::invitations::{Invited, Invitee};
use crate::model::{
    Activity, Automation, AutomationRun, BoardBootstrap, BoardMember, BoardStats, BoardTemplate, Bootstrap,
    DeletedBoard, DeletedCardsPage, Delta, DescriptionVersion, Device, GalleryItem, ImportJob, OpsResponse, Page,
    SearchResults, ServerConfig, UserSummary, Viewer, WireOp,
};
use crate::moderation::Report;

/// Recibe los tokens nuevos tras cada renovación (`None`: la sesión ya no es válida).
pub type TokenListener = Arc<dyn Fn(Option<Tokens>) + Send + Sync>;

const USER_AGENT: &str = if cfg!(windows) {
    concat!("Aediles/", env!("CARGO_PKG_VERSION"), " (Windows)")
} else {
    concat!("Aediles/", env!("CARGO_PKG_VERSION"), " (GNOME)")
};

/// Cliente HTTP compartido (conexiones reutilizadas, TLS con los certificados del sistema).
pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .https_only(false)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(Error::from)
}

/// Normaliza la dirección del servidor que escribe el usuario (`aediles.example.org` → `https://…/`).
pub fn normalize_server(input: &str) -> Result<Url> {
    let input = input.trim().trim_end_matches('/');
    let with_scheme = if input.contains("://") { input.to_owned() } else { format!("https://{input}") };
    let mut url = Url::parse(&with_scheme).map_err(|e| Error::Data(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::Data(format!("unsupported address: {input}")));
    }
    // Sin cifrar solo en el propio equipo (desarrollo)
    if url.scheme() == "http" && !is_local(&url) {
        return Err(Error::Data("an encrypted (https) address is required".to_owned()));
    }
    url.set_query(None);
    url.set_fragment(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn is_local(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        || url.host_str().is_some_and(|h| h.ends_with(".localhost"))
}

/// Configuración pública del servidor (`GET /api/v1/config`).
pub async fn server_config(http: &reqwest::Client, server: &Url) -> Result<ServerConfig> {
    let url = server.join("api/v1/config").map_err(|e| Error::Data(e.to_string()))?;
    let response = http.get(url).header(header::ACCEPT, "application/json").send().await?;
    Ok(check(response).await?.json().await?)
}

/// Nombre de fichero de un `Content-Disposition` (`filename*=UTF-8''…` o `filename=…`), sin
/// rutas: solo el último componente y sin caracteres de control.
pub fn attachment_filename(header: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    for part in header.split(';').map(str::trim) {
        if let Some(value) = part.strip_prefix("filename*=") {
            let encoded = value.splitn(3, '\'').nth(2).unwrap_or(value);
            extended = Some(percent_decode(encoded.trim_matches('"')));
        } else if let Some(value) = part.strip_prefix("filename=") {
            plain = Some(value.trim_matches('"').to_owned());
        }
    }
    let name = extended.or(plain)?;
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim().trim_start_matches('.').to_owned();
    (!name.is_empty()).then_some(name)
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Convierte una respuesta de error de la API en [`Error`].
async fn check(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == StatusCode::UNAUTHORIZED {
        return Err(Error::Unauthorized);
    }
    let retry_after =
        response.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| status.canonical_reason().unwrap_or("error").to_owned(), str::to_owned);
    let errors = body
        .get("errors")
        .and_then(Value::as_object)
        .map(|errors| {
            errors
                .iter()
                .filter_map(|(field, messages)| {
                    let first = messages.as_array()?.first()?.as_str()?;
                    Some((field.clone(), first.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    let code = body.get("code").and_then(Value::as_str).map(str::to_owned);
    Err(Error::Api(ApiError { status: status.as_u16(), message, errors, code, retry_after }))
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    server: Url,
    client_id: String,
    tokens: Arc<Mutex<Option<Tokens>>>,
    listener: TokenListener,
    language: Arc<std::sync::Mutex<String>>,
}

impl Api {
    pub fn new(http: reqwest::Client, server: Url, client_id: String, tokens: Tokens, listener: TokenListener) -> Self {
        Api {
            http,
            server,
            client_id,
            tokens: Arc::new(Mutex::new(Some(tokens))),
            listener,
            language: Arc::new(std::sync::Mutex::new("en".to_owned())),
        }
    }

    pub fn server(&self) -> &Url {
        &self.server
    }

    /// Idioma de los mensajes de error de la API (`Accept-Language`).
    pub fn set_language(&self, language: &str) {
        if let Ok(mut current) = self.language.lock() {
            *current = language.to_owned();
        }
    }

    /// URL de la API v1. La ruta solo admite palabras e identificadores (sin «..», «?» ni «#») y
    /// la consulta va aparte: un id que llegue de fuera (la acción D-Bus `app.mark-read`, por
    /// ejemplo) no puede llevar la petición, con el token, a otra ruta ni añadirle parámetros.
    fn url(&self, path: &str) -> Result<Url> {
        self.url_with_query(path, &[])
    }

    fn url_with_query(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let path = path.trim_matches('/');
        let safe = |segment: &str| {
            !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if !path.split('/').all(safe) {
            return Err(Error::Data(format!("Ruta de la API no válida: {path}")));
        }
        let mut url = self.server.join(&format!("api/v1/{path}")).map_err(|e| Error::Data(e.to_string()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    /// Token de acceso vigente, renovado si caduca en menos de un minuto (o si `force`).
    async fn access_token(&self, force: bool) -> Result<String> {
        let mut guard = self.tokens.lock().await;
        let Some(tokens) = guard.as_ref() else { return Err(Error::Unauthorized) };
        if !force && !tokens.expires_soon() {
            return Ok(tokens.access_token.clone());
        }
        match auth::refresh(&self.http, &self.server, &self.client_id, &tokens.refresh_token).await {
            Ok(fresh) => {
                let access = fresh.access_token.clone();
                *guard = Some(fresh.clone());
                (self.listener)(Some(fresh));
                Ok(access)
            }
            Err(Error::Api(e)) if matches!(e.status, 400 | 401) => {
                *guard = None;
                (self.listener)(None);
                Err(Error::Unauthorized)
            }
            Err(e) => Err(e),
        }
    }

    async fn send(&self, build: impl Fn(&str) -> Result<RequestBuilder>) -> Result<Response> {
        let language = self.language.lock().map(|l| l.clone()).unwrap_or_default();
        let mut forced = false;
        loop {
            let token = self.access_token(forced).await?;
            let request = build(&token)?
                .header(header::ACCEPT, "application/json")
                .header(header::ACCEPT_LANGUAGE, language.as_str());
            match check(request.send().await?).await {
                Err(Error::Unauthorized) if !forced => forced = true,
                result => return result,
            }
        }
    }

    async fn request<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<&Value>) -> Result<T> {
        self.request_url(method, self.url(path)?, body).await
    }

    async fn request_url<T: DeserializeOwned>(&self, method: Method, url: Url, body: Option<&Value>) -> Result<T> {
        let response = self
            .send(|token| {
                let mut request = self.http.request(method.clone(), url.clone()).bearer_auth(token);
                if let Some(body) = body {
                    request = request.json(body);
                }
                Ok(request)
            })
            .await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(serde_json::from_value(Value::Null)?);
        }
        let text = response.text().await?;
        if text.is_empty() {
            return Ok(serde_json::from_value(Value::Null)?);
        }
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request(Method::GET, path, None).await
    }

    pub async fn post<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        self.request(Method::POST, path, Some(body)).await
    }

    pub async fn patch<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        self.request(Method::PATCH, path, Some(body)).await
    }

    pub async fn put<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        self.request(Method::PUT, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        self.request::<Value>(Method::DELETE, path, None).await.map(drop)
    }

    // ---- Sincronización ---------------------------------------------------------------

    pub async fn bootstrap(&self) -> Result<Bootstrap> {
        self.get("sync/bootstrap").await
    }

    pub async fn bootstrap_board(&self, board_id: &str) -> Result<BoardBootstrap> {
        self.get(&format!("sync/bootstrap/boards/{board_id}")).await
    }

    pub async fn delta(&self, cursor: i64) -> Result<Delta> {
        let cursor = cursor.to_string();
        self.request_url(Method::GET, self.url_with_query("sync", &[("cursor", &cursor), ("limit", "500")])?, None)
            .await
    }

    pub async fn ops(&self, ops: &[WireOp]) -> Result<OpsResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            ops: &'a [WireOp],
        }
        let body = serde_json::to_value(Body { ops })?;
        self.post("sync/ops", &body).await
    }

    // ---- Lecturas bajo demanda ----------------------------------------------------------

    pub async fn comments(&self, card_id: &str) -> Result<Vec<Value>> {
        Ok(self.get::<Page<Value>>(&format!("cards/{card_id}/comments")).await?.data)
    }

    /// Detalle de una tarjeta (adjuntos y seguimiento).
    pub async fn card(&self, card_id: &str) -> Result<Value> {
        let response: Value = self.get(&format!("cards/{card_id}")).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    pub async fn card_activity(&self, card_id: &str) -> Result<Vec<Activity>> {
        Ok(self.get::<Page<Activity>>(&format!("cards/{card_id}/activity")).await?.data)
    }

    pub async fn notifications(&self) -> Result<Vec<Value>> {
        Ok(self.get::<Page<Value>>("notifications").await?.data)
    }

    pub async fn read_notification(&self, id: Option<&str>) -> Result<()> {
        let path = id.map_or_else(|| "notifications/read".to_owned(), |id| format!("notifications/{id}/read"));
        self.post::<Value>(&path, &json!({})).await.map(drop)
    }

    /// Descarta un aviso o todos (`None`): dejan de aparecer en todos los dispositivos.
    pub async fn dismiss_notification(&self, id: Option<&str>) -> Result<()> {
        let path = id.map_or_else(|| "notifications".to_owned(), |id| format!("notifications/{id}"));
        self.delete(&path).await
    }

    pub async fn search(&self, query: &str) -> Result<SearchResults> {
        self.request_url(Method::GET, self.url_with_query("search", &[("q", query)])?, None).await
    }

    // ---- Cuenta y sesiones ----------------------------------------------------------------

    pub async fn me(&self) -> Result<Value> {
        let response: Value = self.get("me").await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    pub async fn update_me(&self, changes: &Value) -> Result<Value> {
        let response: Value = self.patch("me", changes).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    pub async fn devices(&self) -> Result<Vec<Device>> {
        let response: Value = self.get("me/devices").await?;
        Ok(serde_json::from_value(response.get("data").cloned().unwrap_or(response))?)
    }

    pub async fn revoke_device(&self, device_id: &str) -> Result<()> {
        self.delete(&format!("me/devices/{device_id}")).await
    }

    /// Nombre de este dispositivo en la lista de sesiones.
    pub async fn name_device(&self, name: &str) -> Result<()> {
        self.put::<Value>("me/devices/current", &json!({ "name": name, "platform": "desktop" })).await.map(drop)
    }

    /// Cierra la sesión de este dispositivo en el servidor (revoca sus tokens).
    pub async fn logout(&self) -> Result<()> {
        let result = self.delete("me/devices/current").await;
        *self.tokens.lock().await = None;
        result
    }

    // ---- Moderación: términos de uso, bloqueos y denuncias (necesitan conexión) -----------

    /// Acepta los términos de uso vigentes (`terms_version` de `/config`); devuelve el perfil.
    /// Responde 422 si esa versión ya no es la vigente.
    pub async fn accept_terms(&self, version: &str) -> Result<Value> {
        let response: Value = self.post("me/terms", &json!({ "version": version })).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Personas bloqueadas por la cuenta.
    pub async fn blocked_users(&self) -> Result<Vec<UserSummary>> {
        Ok(self.get::<Page<UserSummary>>("me/blocks").await?.data)
    }

    /// Bloquea a una persona (idempotente).
    pub async fn block_user(&self, user_id: &str) -> Result<()> {
        self.put::<Value>(&format!("me/blocks/{user_id}"), &json!({})).await.map(drop)
    }

    pub async fn unblock_user(&self, user_id: &str) -> Result<()> {
        self.delete(&format!("me/blocks/{user_id}")).await
    }

    /// Denuncia un contenido o a una persona ante quien administra el servidor.
    pub async fn report(&self, report: &Report) -> Result<()> {
        self.post::<Value>("reports", &report.body()).await.map(drop)
    }

    // ---- Operaciones que necesitan conexión (REST) --------------------------------------

    pub async fn create_workspace(&self, name: &str) -> Result<Value> {
        let response: Value = self.post("workspaces", &json!({ "name": name })).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Crea un tablero en blanco o, con `source` (tablero de partida y si se copian sus
    /// tarjetas), a partir de una plantilla o de otro tablero. Sin `background` se conserva el
    /// del tablero de partida.
    pub async fn create_board(
        &self,
        workspace_id: &str,
        name: &str,
        background: Option<&str>,
        start: BoardStart<'_>,
    ) -> Result<Value> {
        let mut body = json!({ "workspace_id": workspace_id, "name": name });
        if let Some(background) = background {
            body["background"] = json!({ "type": "color", "value": background });
        }
        match start {
            BoardStart::Blank => {}
            BoardStart::Copy { board_id, keep_cards } => {
                body["source_board_id"] = json!(board_id);
                body["keep_cards"] = json!(keep_cards);
            }
            BoardStart::Template(key) => body["template"] = json!(key),
        }
        let response: Value = self.post("boards", &body).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Plantillas de tablero incluidas en el servidor, en el idioma de la cuenta.
    pub async fn board_templates(&self) -> Result<Vec<BoardTemplate>> {
        let page: Page<BoardTemplate> = self.get("board-templates").await?;
        Ok(page.data)
    }

    // ---- Importación (docs/importacion.md) ----

    /// Sube un fichero para importar (exportación de Trello o de Aediles, o un CSV) y devuelve su
    /// resumen. El servidor reconoce el formato por el contenido. Va comprimido con gzip: ocupa
    /// unas diez veces menos y así pasa por los proxies con límite de tamaño.
    pub async fn upload_import(&self, workspace_id: &str, name: &str, contents: &[u8]) -> Result<ImportJob> {
        let url = self.url(&format!("workspaces/{workspace_id}/imports"))?;
        let (bytes, file_name) = import_upload(name, contents)?;
        let response = self
            .send(|token| {
                let part = reqwest::multipart::Part::bytes(bytes.clone())
                    .file_name(file_name.clone())
                    .mime_str("application/gzip")
                    .map_err(Error::from)?;
                Ok(self
                    .http
                    .post(url.clone())
                    .bearer_auth(token)
                    .timeout(Duration::from_secs(300))
                    .multipart(reqwest::multipart::Form::new().part("file", part)))
            })
            .await?;
        let value: Value = response.json().await?;
        Ok(serde_json::from_value(value.get("data").cloned().unwrap_or(value))?)
    }

    // ---- Automatizaciones (docs/automatizaciones.md) ----

    pub async fn automations(&self, board_id: &str) -> Result<Vec<Automation>> {
        let page: Page<Automation> = self.get(&format!("boards/{board_id}/automations")).await?;
        Ok(page.data)
    }

    pub async fn set_automation_enabled(&self, automation_id: &str, enabled: bool) -> Result<Automation> {
        let response: Value =
            self.patch(&format!("automations/{automation_id}"), &json!({ "enabled": enabled })).await?;
        Ok(serde_json::from_value(response.get("data").cloned().unwrap_or(response))?)
    }

    pub async fn delete_automation(&self, automation_id: &str) -> Result<()> {
        self.delete(&format!("automations/{automation_id}")).await
    }

    pub async fn automation_runs(&self, automation_id: &str) -> Result<Vec<AutomationRun>> {
        let page: Page<AutomationRun> = self.get(&format!("automations/{automation_id}/runs")).await?;
        Ok(page.data)
    }

    /// Pulsa un botón (docs/automatizaciones.md#botones): con `card_id` los de tarjeta. Devuelve
    /// en cuántas tarjetas se ha ejecutado.
    pub async fn press_automation(&self, automation_id: &str, card_id: Option<&str>) -> Result<i64> {
        let body = match card_id {
            Some(card) => json!({ "card_id": card }),
            None => json!({}),
        };
        let response: Value = self.post(&format!("automations/{automation_id}/press"), &body).await?;
        Ok(response.get("runs").and_then(Value::as_i64).unwrap_or(0))
    }

    // ---- Presencia (docs/sincronizacion.md#presencia) ----

    /// Avisa de que se ve el tablero (y la tarjeta, y si se edita su título o descripción).
    /// Devuelve quién más lo ve y cada cuántos segundos hay que volver a avisar.
    pub async fn presence(
        &self,
        board_id: &str,
        card_id: Option<&str>,
        editing: Option<&str>,
    ) -> Result<(Vec<Viewer>, u64)> {
        let body = json!({ "card_id": card_id, "editing": editing });
        let response: Value = self.post(&format!("boards/{board_id}/presence"), &body).await?;
        let viewers = serde_json::from_value(response.get("data").cloned().unwrap_or(Value::Array(Vec::new())))?;
        let heartbeat = response.get("heartbeat").and_then(Value::as_u64).unwrap_or(25).clamp(10, 120);
        Ok((viewers, heartbeat))
    }

    pub async fn leave_presence(&self, board_id: &str) -> Result<()> {
        self.delete(&format!("boards/{board_id}/presence")).await
    }

    /// Confirma la importación: nombre, miembros (id de Trello → usuario o nada) y opciones.
    pub async fn start_import(&self, import_id: &str, body: &Value) -> Result<ImportJob> {
        let response: Value = self.post(&format!("imports/{import_id}/start"), body).await?;
        Ok(serde_json::from_value(response.get("data").cloned().unwrap_or(response))?)
    }

    pub async fn import_status(&self, import_id: &str) -> Result<ImportJob> {
        let response: Value = self.get(&format!("imports/{import_id}")).await?;
        Ok(serde_json::from_value(response.get("data").cloned().unwrap_or(response))?)
    }

    pub async fn discard_import(&self, import_id: &str) -> Result<()> {
        self.delete(&format!("imports/{import_id}")).await
    }

    pub async fn update_board_rest(&self, board_id: &str, changes: &Value) -> Result<Value> {
        let response: Value = self.patch(&format!("boards/{board_id}"), changes).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Añade al tablero, como miembro, a alguien de su espacio de trabajo (quien puede invitar).
    pub async fn add_board_member(&self, board_id: &str, user_id: &str) -> Result<BoardMember> {
        let body = json!({ "user_id": user_id, "role": "member" });
        let response: Value = self.post(&format!("boards/{board_id}/members"), &body).await?;
        board_member(board_id, response.get("data").cloned().unwrap_or(response))
    }

    /// Invita a un tablero por correo o por nombre de usuario: la persona recibe un enlace para
    /// unirse, válido 7 días, y un aviso si ya tiene cuenta. Si es del espacio de trabajo y se
    /// invita por su nombre de usuario, entra directamente.
    pub async fn invite_to_board(&self, board_id: &str, invitee: &Invitee, role: &str) -> Result<Invited> {
        let body = match invitee {
            Invitee::Email(email) => json!({ "email": email, "role": role }),
            Invitee::Username(username) => json!({ "username": username, "role": role }),
        };
        let response: Value = self.post(&format!("boards/{board_id}/invitations"), &body).await?;
        invited(board_id, &response)
    }

    /// Acepta o rechaza una invitación propia. Al aceptar la de un tablero, devuelve su id.
    pub async fn answer_invitation(&self, id: &str, accept: bool) -> Result<Option<crate::model::Id>> {
        let answer = if accept { "accept" } else { "decline" };
        let response: Value = self.post(&format!("invitations/{id}/{answer}"), &json!({})).await?;
        let joined = response.get("data").filter(|d| d.get("type").and_then(Value::as_str) == Some("board"));
        Ok(joined.and_then(|d| d.get("id")).and_then(Value::as_str).map(str::to_owned))
    }

    /// Borra un tablero; el servidor pide su nombre como confirmación.
    pub async fn delete_board(&self, board_id: &str, name: &str) -> Result<()> {
        self.request::<Value>(Method::DELETE, &format!("boards/{board_id}"), Some(&json!({ "confirm": name })))
            .await
            .map(drop)
    }

    /// Borra un espacio de trabajo con sus tableros (solo sus administradores); el servidor
    /// pide su nombre como confirmación y los demás reciben la purga por la sincronización.
    pub async fn delete_workspace(&self, workspace_id: &str, name: &str) -> Result<()> {
        self.request::<Value>(Method::DELETE, &format!("workspaces/{workspace_id}"), Some(&json!({ "confirm": name })))
            .await
            .map(drop)
    }

    /// Estadísticas de un tablero (docs/personalizacion.md#estadísticas).
    pub async fn board_stats(&self, board_id: &str) -> Result<BoardStats> {
        let response: Value = self.get(&format!("boards/{board_id}/stats")).await?;
        Ok(serde_json::from_value(response.get("data").cloned().unwrap_or(response))?)
    }

    // ---- Papeleras y exportación (docs/personalizacion.md) ----

    /// Tarjetas borradas de un tablero (quien puede editarlo), de 50 en 50 desde `cursor`.
    pub async fn deleted_cards(&self, board_id: &str, cursor: Option<&str>) -> Result<DeletedCardsPage> {
        let query: Vec<(&str, &str)> = cursor.map(|c| ("cursor", c)).into_iter().collect();
        self.request_url(Method::GET, self.url_with_query(&format!("boards/{board_id}/deleted-cards"), &query)?, None)
            .await
    }

    /// Restaura una tarjeta borrada (quien la creó o la borró, o un administrador del tablero);
    /// devuelve la tarjeta. Lo que cuelga de ella llega por la sincronización.
    pub async fn restore_card(&self, card_id: &str) -> Result<Value> {
        let response: Value = self.post(&format!("cards/{card_id}/restore"), &json!({})).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Tableros borrados del espacio que la cuenta puede restaurar.
    pub async fn deleted_boards(&self, workspace_id: &str) -> Result<Vec<DeletedBoard>> {
        let page: Page<DeletedBoard> = self.get(&format!("workspaces/{workspace_id}/deleted-boards")).await?;
        Ok(page.data)
    }

    /// Restaura un tablero borrado; devuelve el tablero.
    pub async fn restore_board(&self, board_id: &str) -> Result<Value> {
        let response: Value = self.post(&format!("boards/{board_id}/restore"), &json!({})).await?;
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    /// Exporta un tablero (`json` o `csv`): el nombre de fichero que propone el servidor y el contenido.
    pub async fn export_board(&self, board_id: &str, format: &str) -> Result<(String, Vec<u8>)> {
        let url = self.url_with_query(&format!("boards/{board_id}/export"), &[("format", format)])?;
        let response = self
            .send(|token| Ok(self.http.get(url.clone()).bearer_auth(token).timeout(Duration::from_secs(300))))
            .await?;
        let name = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(attachment_filename)
            .unwrap_or_else(|| format!("aediles.{format}"));
        Ok((name, response.bytes().await?.to_vec()))
    }

    pub async fn delete_attachment(&self, attachment_id: &str) -> Result<()> {
        self.delete(&format!("attachments/{attachment_id}")).await
    }

    /// Sube un adjunto (fichero o enlace). La clave de idempotencia evita duplicados al reintentar.
    pub async fn upload_attachment(
        &self,
        card_id: &str,
        file: Option<(String, Vec<u8>, String)>,
        link: Option<(String, String)>,
        idempotency_key: &str,
    ) -> Result<Value> {
        self.upload_attachment_as(card_id, file, link, false, idempotency_key).await
    }

    /// Como `upload_attachment`; con `inline`, la imagen se sube para mostrarla dentro del texto
    /// de la tarjeta y no pasa a ser su portada (docs/personalizacion.md#imágenes-en-el-texto).
    pub async fn upload_attachment_as(
        &self,
        card_id: &str,
        file: Option<(String, Vec<u8>, String)>,
        link: Option<(String, String)>,
        inline: bool,
        idempotency_key: &str,
    ) -> Result<Value> {
        let url = self.url(&format!("cards/{card_id}/attachments"))?;
        let response = self
            .send(|token| {
                let mut form = reqwest::multipart::Form::new();
                if let Some((name, bytes, mime)) = &file {
                    let part = reqwest::multipart::Part::bytes(bytes.clone())
                        .file_name(name.clone())
                        .mime_str(mime)
                        .map_err(Error::from)?;
                    form = form.part("file", part);
                }
                if let Some((name, link)) = &link {
                    form = form.text("url", link.clone()).text("name", name.clone());
                }
                if inline {
                    // `1` y no `true`: la regla `boolean` de la API no admite el texto «true»
                    form = form.text("inline", "1");
                }
                Ok(self
                    .http
                    .post(url.clone())
                    .bearer_auth(token)
                    .header("Idempotency-Key", idempotency_key)
                    .timeout(Duration::from_secs(300))
                    .multipart(form))
            })
            .await?;
        let value: Value = response.json().await?;
        Ok(value.get("data").cloned().unwrap_or(value))
    }

    // ---- Fondos de tablero (docs/personalizacion.md#fondos-de-tablero) ----

    /// Sube una imagen de fondo (solo administradores) y devuelve el tablero con el fondo nuevo.
    pub async fn upload_board_background(
        &self,
        board_id: &str,
        file_name: &str,
        bytes: Vec<u8>,
        mime: &str,
    ) -> Result<Value> {
        let url = self.url(&format!("boards/{board_id}/background"))?;
        let response = self
            .send(|token| {
                let part = reqwest::multipart::Part::bytes(bytes.clone())
                    .file_name(file_name.to_owned())
                    .mime_str(mime)
                    .map_err(Error::from)?;
                Ok(self
                    .http
                    .post(url.clone())
                    .bearer_auth(token)
                    .timeout(Duration::from_secs(300))
                    .multipart(reqwest::multipart::Form::new().part("image", part)))
            })
            .await?;
        let value: Value = response.json().await?;
        Ok(value.get("data").cloned().unwrap_or(value))
    }

    /// Galería de ilustraciones incluidas en el servidor (docs/personalizacion.md#galería-de-fondos).
    pub async fn background_gallery(&self) -> Result<Vec<GalleryItem>> {
        let page: Page<GalleryItem> = self.get("board-backgrounds/gallery").await?;
        Ok(page.data)
    }

    /// Pone de fondo una ilustración de la galería y devuelve el tablero con el fondo nuevo.
    pub async fn set_board_background_gallery(&self, board_id: &str, gallery_id: &str) -> Result<Value> {
        let value: Value =
            self.post(&format!("boards/{board_id}/background"), &json!({ "gallery": gallery_id })).await?;
        Ok(value.get("data").cloned().unwrap_or(value))
    }

    /// Descarga la imagen de fondo de un tablero (WebP), con la sesión como el resto del tablero.
    pub async fn board_background(&self, board_id: &str, name: &str, thumbnail: bool) -> Result<Vec<u8>> {
        if !crate::background::is_image_name(name) {
            return Err(Error::Data(format!("invalid background image: {name}")));
        }
        let path = format!("boards/{board_id}/background/{name}");
        let url = if thumbnail { self.url_with_query(&path, &[("size", "thumbnail")])? } else { self.url(&path)? };
        let response = self
            .send(|token| Ok(self.http.get(url.clone()).bearer_auth(token).timeout(Duration::from_secs(300))))
            .await?;
        Ok(response.bytes().await?.to_vec())
    }

    /// Miniatura de la imagen de portada de una tarjeta, con la sesión (no caduca como las URL
    /// firmadas). Las espejo pueden pedirla con su id o con el de su original.
    pub async fn card_cover(&self, card_id: &str, attachment_id: &str) -> Result<Vec<u8>> {
        if uuid::Uuid::parse_str(card_id).is_err() || uuid::Uuid::parse_str(attachment_id).is_err() {
            return Err(Error::Data(format!("invalid cover: {card_id}/{attachment_id}")));
        }
        let url = self.url(&format!("cards/{card_id}/cover/{attachment_id}"))?;
        let response = self
            .send(|token| Ok(self.http.get(url.clone()).bearer_auth(token).timeout(Duration::from_secs(120))))
            .await?;
        Ok(response.bytes().await?.to_vec())
    }

    /// Imagen adjunta mostrada dentro del texto de su tarjeta: su miniatura, con el token
    /// (docs/personalizacion.md#imágenes-en-el-texto).
    pub async fn card_image(&self, card_id: &str, attachment_id: &str) -> Result<Vec<u8>> {
        if uuid::Uuid::parse_str(card_id).is_err() || uuid::Uuid::parse_str(attachment_id).is_err() {
            return Err(Error::Data(format!("invalid image: {card_id}/{attachment_id}")));
        }
        let url = self.url(&format!("cards/{card_id}/images/{attachment_id}"))?;
        let response = self
            .send(|token| Ok(self.http.get(url.clone()).bearer_auth(token).timeout(Duration::from_secs(120))))
            .await?;
        Ok(response.bytes().await?.to_vec())
    }

    /// Versiones anteriores de la descripción de una tarjeta, de la más reciente a la más antigua.
    pub async fn description_versions(&self, card_id: &str) -> Result<Vec<DescriptionVersion>> {
        let page: Page<DescriptionVersion> = self.get(&format!("cards/{card_id}/description-versions")).await?;
        Ok(page.data)
    }

    /// Descarga un fichero de una URL firmada de la propia API (adjuntos, miniaturas, avatares).
    pub async fn download(&self, url: &str) -> Result<Vec<u8>> {
        let parsed = Url::parse(url).map_err(|e| Error::Data(e.to_string()))?;
        // Solo del propio servidor: una URL ajena nunca recibe nada de la sesión
        if parsed.origin() != self.server.origin() {
            return Err(Error::Data("download from another server".to_owned()));
        }
        let response = check(self.http.get(parsed).timeout(Duration::from_secs(300)).send().await?).await?;
        Ok(response.bytes().await?.to_vec())
    }

    /// Firma de la suscripción al canal privado del usuario (`POST /broadcasting/auth`).
    pub async fn broadcasting_auth(&self, socket_id: &str, channel: &str) -> Result<String> {
        let url = self.server.join("broadcasting/auth").map_err(|e| Error::Data(e.to_string()))?;
        let body = json!({ "socket_id": socket_id, "channel_name": channel });
        let response = self.send(|token| Ok(self.http.post(url.clone()).bearer_auth(token).json(&body))).await?;
        let value: Value = response.json().await?;
        value
            .get("auth")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Data("missing channel signature".to_owned()))
    }
}

/// Comprime con gzip (las exportaciones de Trello antes de subirlas).
/// Cómo empieza un tablero nuevo (docs/personalizacion.md#plantillas-de-tablero).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardStart<'a> {
    Blank,
    /// Copia de otro tablero (una plantilla del usuario o cualquiera que vea).
    Copy {
        board_id: &'a str,
        keep_cards: bool,
    },
    /// Una de las plantillas incluidas en el servidor, por su clave.
    Template(&'a str),
}

/// Lo que se sube al importar: el fichero comprimido con gzip (salvo que ya lo esté) y su nombre
/// acabado en `.gz`. El nombre sirve de título del tablero cuando el fichero es un CSV.
pub fn import_upload(name: &str, contents: &[u8]) -> Result<(Vec<u8>, String)> {
    let base =
        std::path::Path::new(name).file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).unwrap_or("import");
    if contents.starts_with(&[0x1f, 0x8b]) {
        let name = if base.to_ascii_lowercase().ends_with(".gz") { base.to_owned() } else { format!("{base}.gz") };
        return Ok((contents.to_vec(), name));
    }
    Ok((gzip(contents)?, format!("{base}.gz")))
}

/// Miembro de tablero a partir de la respuesta de la API, que trae los datos de la persona y, al
/// mismo nivel, su rol y la fecha de alta.
/// Respuesta de invitar a un tablero: con `member`, la persona ya ha entrado.
fn invited(board_id: &str, response: &Value) -> Result<Invited> {
    match response.pointer("/data/member") {
        Some(member) if !member.is_null() => board_member(board_id, member.clone()).map(Invited::Added),
        _ => Ok(Invited::Sent),
    }
}

fn board_member(board_id: &str, mut data: Value) -> Result<BoardMember> {
    let (role, joined_at) = match data.as_object_mut() {
        Some(fields) => (fields.remove("role"), fields.remove("joined_at")),
        None => (None, None),
    };
    let row = json!({ "board_id": board_id, "user": data, "role": role, "joined_at": joined_at });
    Ok(serde_json::from_value(row)?)
}

pub fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut encoder =
        flate2::write::GzEncoder::new(Vec::with_capacity(bytes.len() / 8), flate2::Compression::default());
    encoder.write_all(bytes).and_then(|()| encoder.finish()).map_err(|e| Error::Data(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_what_it_uploads_to_import_once() {
        let (bytes, name) = import_upload("/home/ana/Ventas 2027.csv", b"Titulo\nUna\n").unwrap();
        assert_eq!(name, "Ventas 2027.csv.gz");
        assert!(bytes.starts_with(&[0x1f, 0x8b]));
        // Ya comprimido: tal cual, y el nombre no se alarga
        let (again, name) = import_upload("tablero.json.gz", &bytes).unwrap();
        assert_eq!(again, bytes);
        assert_eq!(name, "tablero.json.gz");
        assert_eq!(import_upload("", b"{}").unwrap().1, "import.gz");
    }

    #[test]
    fn reads_the_member_added_to_a_board() {
        let member = board_member(
            "b1",
            json!({ "id": "u1", "name": "Ana", "username": "ana", "avatar_url": null, "role": "member", "joined_at": "2026-12-19T09:00:00Z" }),
        )
        .unwrap();
        assert_eq!((member.board_id.as_str(), member.role.as_str()), ("b1", "member"));
        assert_eq!((member.user.id.as_str(), member.user.name.as_str()), ("u1", "Ana"));
        assert_eq!(member.joined_at.as_deref(), Some("2026-12-19T09:00:00Z"));
        assert!(board_member("b1", json!({ "role": "member" })).is_err());
    }

    #[test]
    fn reads_the_template_catalog() {
        let page: Page<BoardTemplate> = serde_json::from_value(serde_json::json!({ "data": [{
            "key": "kanban", "name": "Kanban", "description": "Pendiente, en curso y hecho.", "gallery": "soft-shapes",
            "color": "#8d9bb5", "lists": ["Pendiente", "En curso", "Hecho"],
            "labels": [{ "name": "Urgente", "color": "red" }], "custom_fields": [], "cards": 1,
        }, { "key": "minima", "name": "Mínima", "description": null, "gallery": null, "lists": null }] }))
        .unwrap();
        assert_eq!(page.data[0].lists, ["Pendiente", "En curso", "Hecho"]);
        assert_eq!(page.data[0].labels[0].color, "red");
        assert_eq!(page.data[0].gallery.as_deref(), Some("soft-shapes"));
        assert_eq!(page.data[1].description, None);
        assert!(page.data[1].lists.is_empty());
        assert_eq!(page.data[1].cards, 0);
    }

    #[test]
    fn reads_the_file_name_of_an_export() {
        assert_eq!(
            attachment_filename("attachment; filename=aediles-lanzamiento-2026-12-16.json").as_deref(),
            Some("aediles-lanzamiento-2026-12-16.json")
        );
        assert_eq!(
            attachment_filename("attachment; filename=\"x.csv\"; filename*=UTF-8''aediles-dise%C3%B1o.csv").as_deref(),
            Some("aediles-diseño.csv")
        );
        // Nunca una ruta ni un fichero oculto
        assert_eq!(attachment_filename("attachment; filename=\"../../.bashrc\"").as_deref(), Some("bashrc"));
        assert_eq!(attachment_filename("attachment").as_deref(), None);
        assert_eq!(attachment_filename("attachment; filename=\"\"").as_deref(), None);
    }

    #[test]
    fn reads_versions_and_registration_from_the_configuration() {
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "realtime": { "key": "k", "host": "h", "port": 443, "scheme": "https" },
            "server_version": "0.3.0", "min_app_versions": { "desktop": "0.2.0", "android": "0.1.0" },
            "registration": "closed",
        }))
        .unwrap();
        assert!(config.registration_closed());
        assert!(config.requires_update("0.1.9"));
        assert!(!config.requires_update("0.2.0"));
        assert!(config.terms_version.is_none() && config.terms_url.is_none() && config.privacy_url.is_none());
        let with_terms: ServerConfig = serde_json::from_value(serde_json::json!({
            "realtime": { "key": "k", "host": "h", "port": 443, "scheme": "https" },
            "terms_url": "https://e.org/terminos", "privacy_url": "https://e.org/privacidad", "terms_version": "2026-12-25",
        }))
        .unwrap();
        assert_eq!(with_terms.terms_version.as_deref(), Some("2026-12-25"));
        assert_eq!(with_terms.terms_url.as_deref(), Some("https://e.org/terminos"));
        assert_eq!(with_terms.privacy_url.as_deref(), Some("https://e.org/privacidad"));
        // Un servidor anterior no dice nada: ni cerrado ni versión mínima
        let old: ServerConfig = serde_json::from_value(serde_json::json!({
            "realtime": { "key": "k", "host": "h", "port": 443, "scheme": "https" }, "min_app_versions": null,
        }))
        .unwrap();
        assert!(!old.registration_closed() && !old.requires_update("0.0.1") && old.server_version.is_none());
    }

    #[test]
    fn compresses_trello_exports_with_gzip() {
        use std::io::Read;
        let json = serde_json::to_vec(&serde_json::json!({
            "name": "Web", "cards": (0..500).map(|i| serde_json::json!({"id": i, "name": "Tarjeta"})).collect::<Vec<_>>(),
        }))
        .unwrap();
        let compressed = gzip(&json).unwrap();
        // Lo que la API reconoce como gzip, y bastante menor
        assert_eq!(compressed[..2], [0x1f, 0x8b]);
        assert!(compressed.len() * 5 < json.len(), "{} → {}", json.len(), compressed.len());
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice()).read_to_end(&mut back).unwrap();
        assert_eq!(back, json);
    }

    #[test]
    fn normalizes_server_addresses() {
        assert_eq!(normalize_server("aediles.example.org").unwrap().as_str(), "https://aediles.example.org/");
        assert_eq!(normalize_server(" https://e.org/aediles/ ").unwrap().as_str(), "https://e.org/aediles/");
        assert_eq!(normalize_server("http://localhost:8000").unwrap().as_str(), "http://localhost:8000/");
        assert!(normalize_server("http://aediles.example.org").is_err(), "sin cifrar fuera del equipo");
        assert!(normalize_server("ftp://e.org").is_err());
        assert!(normalize_server("").is_err());
    }

    #[test]
    fn inviting_someone_from_the_workspace_adds_them() {
        let sent =
            json!({ "data": { "status": "invited", "id": "i1", "email": null, "username": "ana", "role": "member" } });
        assert_eq!(invited("b1", &sent).unwrap(), Invited::Sent);
        let added = json!({ "data": { "status": "added", "role": "observer", "username": "ana",
            "member": { "id": "u1", "name": "Ana", "username": "ana", "avatar_url": null, "role": "observer", "joined_at": null } } });
        let Invited::Added(member) = invited("b1", &added).unwrap() else { panic!("debería haber entrado") };
        assert_eq!(
            (member.board_id.as_str(), member.user.name.as_str(), member.role.as_str()),
            ("b1", "Ana", "observer")
        );
    }

    #[test]
    fn api_paths_cannot_be_redirected_by_outside_ids() {
        let tokens = crate::auth::Tokens { access_token: "a".into(), refresh_token: "r".into(), expires_at: i64::MAX };
        let api = Api::new(
            reqwest::Client::new(),
            normalize_server("https://e.org/aediles/").unwrap(),
            "c".into(),
            tokens,
            Arc::new(|_| {}),
        );
        // Lo que podría llegar por la acción D-Bus `app.mark-read` como id de aviso
        for id in ["../me/devices?_method=DELETE#", "x?_method=DELETE&a=", "..", "%2e%2e"] {
            assert!(api.url(&format!("notifications/{id}/read")).is_err(), "debería rechazar «{id}»");
        }
        let ok = api.url("notifications/01a24841-ac22-7f89-b2db-3883b4cb84e2/read").unwrap();
        assert_eq!(ok.as_str(), "https://e.org/aediles/api/v1/notifications/01a24841-ac22-7f89-b2db-3883b4cb84e2/read");
        let name = "0123456789abcdef0123456789abcdef";
        let image = api.url_with_query(&format!("boards/b-1/background/{name}"), &[("size", "thumbnail")]).unwrap();
        assert_eq!(image.as_str(), format!("https://e.org/aediles/api/v1/boards/b-1/background/{name}?size=thumbnail"));
        let search = api.url_with_query("search", &[("q", "a&b=c #d")]).unwrap();
        assert_eq!(search.path(), "/aediles/api/v1/search");
        assert_eq!(search.query_pairs().collect::<Vec<_>>(), [("q".into(), "a&b=c #d".into())]);
    }

    #[test]
    fn reads_automations_and_their_runs() {
        let rule: Automation = serde_json::from_value(serde_json::json!({
            "id": "a1", "board_id": "b1", "name": "Cerrar lo hecho", "enabled": true,
            "trigger": {"type": "card.moved"}, "conditions": [], "actions": [{"type": "complete"}],
            "created_by": {"id": "u1", "name": "Ana", "username": "ana"},
            "summary": {"trigger": "Cuando una tarjeta llega a «Hecho»", "conditions": null, "actions": ["completarla"]},
            "last_run": {"id": "r1", "automation_id": "a1", "card": null, "status": "failed", "error": "No", "started_at": "2026-12-05T10:00:00Z"},
            "version": 1,
        }))
        .unwrap();
        assert!(rule.summary.conditions.is_empty());
        assert_eq!(rule.summary.actions, ["completarla"]);
        let run = rule.last_run.unwrap();
        assert_eq!((run.status.as_str(), run.card), ("failed", None));

        let activity: Activity = serde_json::from_value(serde_json::json!({
            "id": "x", "type": "card.completed", "user": null, "automation": {"id": "a1", "name": "Cerrar lo hecho"}, "data": {},
        }))
        .unwrap();
        assert_eq!(activity.automation.and_then(|a| a.name).as_deref(), Some("Cerrar lo hecho"));
    }

    #[test]
    fn reads_board_stats() {
        let stats: crate::model::BoardStats = serde_json::from_value(serde_json::json!({
            "generated_at": "2026-12-16T10:00:00+01:00",
            "totals": { "open": 2, "completed": 1, "archived": 1, "overdue": 1, "due_week": 1, "no_due": 0, "blocked": 0 },
            "lists": [{ "id": "l1", "name": "Pendientes", "open": 2, "completed": 0, "overdue": 1, "avg_days_in_list": 4.5 },
                      { "id": "l2", "name": "Hecho", "open": 0, "completed": 1, "overdue": 0, "avg_days_in_list": null }],
            "labels": [{ "id": "x", "name": null, "color": "red", "count": 1 }],
            "members": [{ "id": "u", "name": "Ana", "count": 1 }],
            "weekly": [{ "week": "2026-12-14", "created": 3, "completed": 1 }]
        }))
        .unwrap();
        assert_eq!((stats.totals.open, stats.totals.overdue), (2, 1));
        assert_eq!(stats.lists[0].avg_days_in_list, Some(4.5));
        assert_eq!(stats.lists[1].avg_days_in_list, None);
        assert_eq!(stats.labels[0].name, None);
        assert_eq!(stats.weekly[0].created, 3);
    }

    #[test]
    fn reads_trello_import_jobs() {
        // Resumen recién subido: listas a null y campos que no se conocen no estorban
        let pending: ImportJob = serde_json::from_value(serde_json::json!({
            "id": "i1", "workspace_id": "w1", "source": "trello_json", "status": "pending",
            "preview": {"name": "Web", "lists": 3, "cards": 6, "archived_cards": 1, "custom_fields": 4,
                "members": [{"id": "m1", "name": "Ana", "username": "ana", "suggested_user_id": "u1"}]},
            "result": null, "error": null, "created_at": "2026-12-05T10:00:00Z", "finished_at": null,
        }))
        .unwrap();
        assert!(!pending.is_running());
        let preview = pending.preview.unwrap();
        assert_eq!((preview.cards, preview.archived_cards, preview.custom_fields), (6, 1, 4));
        assert_eq!(preview.members[0].suggested_user_id.as_deref(), Some("u1"));

        let queued: ImportJob = serde_json::from_value(serde_json::json!({"id": "i1", "status": "queued"})).unwrap();
        assert!(queued.is_running());

        let done: ImportJob = serde_json::from_value(serde_json::json!({
            "id": "i1", "status": "done", "preview": null,
            "result": {"board_id": "b1", "lists": 2, "cards": 3, "warnings": null},
        }))
        .unwrap();
        let result = done.result.unwrap();
        assert_eq!((result.board_id.as_str(), result.cards), ("b1", 3));
        assert!(result.warnings.is_empty());
    }
}
