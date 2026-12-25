//! Inicio de sesión con OAuth 2 (Authorization Code + PKCE S256) para aplicaciones nativas,
//! según el RFC 8252 (docs/seguridad.md):
//!
//! - El navegador del sistema muestra las pantallas de cuenta del servidor; la aplicación
//!   nunca ve la contraseña.
//! - La respuesta vuelve a una escucha local en `127.0.0.1` con un puerto aleatorio, que
//!   acepta una sola respuesta válida (con el `state` esperado) y se cierra.
//! - Cliente público, sin secreto: el verificador PKCE protege el código.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::Result;
use crate::error::Error;

/// Tokens de la sesión. Se guardan en el llavero del sistema, nunca en disco ni en GSettings.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Caducidad del token de acceso (segundos desde 1970).
    pub expires_at: i64,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Nunca en los registros
        f.debug_struct("Tokens").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl Tokens {
    pub fn expires_soon(&self) -> bool {
        jiff::Timestamp::now().as_second() > self.expires_at - 60
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

impl From<TokenResponse> for Tokens {
    fn from(r: TokenResponse) -> Self {
        Tokens {
            access_token: r.access_token,
            refresh_token: r.refresh_token,
            expires_at: jiff::Timestamp::now().as_second() + r.expires_in,
        }
    }
}

fn random_token() -> String {
    let bytes: [u8; 32] = rand::rng().random();
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Petición de autorización en curso: verificador PKCE, `state` y la escucha local.
pub struct Authorization {
    verifier: String,
    state: String,
    listener: TcpListener,
    pub redirect_uri: String,
    /// Dirección que hay que abrir en el navegador.
    pub url: Url,
}

impl std::fmt::Debug for Authorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authorization").field("redirect_uri", &self.redirect_uri).finish_non_exhaustive()
    }
}

pub struct AuthorizeOptions<'a> {
    pub server: &'a Url,
    pub client_id: &'a str,
    /// Idioma de las pantallas de cuenta (`ui_locales`).
    pub locale: &'a str,
    /// Abre directamente el alta de cuenta (`prompt=create`).
    pub register: bool,
}

/// Prepara la autorización: abre la escucha local y construye la dirección del navegador.
pub async fn begin(options: AuthorizeOptions<'_>) -> Result<Authorization> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| Error::Auth(e.to_string()))?;
    let port = listener.local_addr().map_err(|e| Error::Auth(e.to_string()))?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let verifier = random_token();
    let state = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = options.server.join("oauth/authorize").map_err(|e| Error::Data(e.to_string()))?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", options.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", "")
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("ui_locales", options.locale);
        if options.register {
            query.append_pair("prompt", "create");
        }
    }
    Ok(Authorization { verifier, state, listener, redirect_uri, url })
}

/// Textos de la página que ve el usuario en el navegador al volver.
pub struct CallbackPage<'a> {
    pub language: &'a str,
    pub title: &'a str,
    pub body: &'a str,
}

impl Authorization {
    /// Espera la vuelta del navegador (hasta `timeout`) y canjea el código por los tokens.
    pub async fn finish(
        self,
        http: &reqwest::Client,
        server: &Url,
        client_id: &str,
        device_name: &str,
        page: CallbackPage<'_>,
        timeout: Duration,
    ) -> Result<Tokens> {
        let code = tokio::time::timeout(timeout, self.wait_for_code(&page))
            .await
            .map_err(|_| Error::Auth("timed out".to_owned()))??;
        let url = server.join("oauth/token").map_err(|e| Error::Data(e.to_string()))?;
        let params = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("code_verifier", self.verifier.as_str()),
            ("device_name", device_name),
        ];
        token_request(http, url, &params).await
    }

    async fn wait_for_code(&self, page: &CallbackPage<'_>) -> Result<String> {
        loop {
            let (stream, peer) = self.listener.accept().await.map_err(|e| Error::Auth(e.to_string()))?;
            // Solo conexiones del propio equipo (la escucha ya está en 127.0.0.1)
            if !peer.ip().is_loopback() {
                continue;
            }
            match handle_connection(stream, &self.state, page).await {
                Ok(Some(result)) => return result,
                Ok(None) => {}
                Err(e) => tracing::debug!("ignoring a local connection: {e}"),
            }
        }
    }
}

/// Atiende una petición de la escucha local. `Ok(None)`: no era la vuelta de OAuth.
async fn handle_connection(
    mut stream: TcpStream,
    expected_state: &str,
    page: &CallbackPage<'_>,
) -> std::io::Result<Option<Result<String>>> {
    let mut buffer = vec![0u8; 8192];
    let mut read = 0;
    // Solo hace falta la primera línea; límite de 8 KB y de 5 s por conexión
    let first_line = loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer[read..]))
            .await
            .map_err(|_| std::io::Error::other("slow client"))??;
        if n == 0 {
            return Ok(None);
        }
        read += n;
        if let Some(end) = buffer[..read].iter().position(|&b| b == b'\n') {
            break String::from_utf8_lossy(&buffer[..end]).trim().to_owned();
        }
        if read == buffer.len() {
            return Ok(None);
        }
    };
    let target = first_line.strip_prefix("GET ").and_then(|rest| rest.split(' ').next()).unwrap_or_default();
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else { return Ok(None) };
    if url.path() != "/callback" {
        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        return Ok(None);
    }
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    // Un `state` distinto no es nuestra respuesta (otra pestaña, un intento de inyección): se ignora
    if param("state").as_deref() != Some(expected_state) {
        stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        return Ok(None);
    }
    respond(&mut stream, page).await?;
    if let Some(error) = param("error") {
        return Ok(Some(Err(Error::Auth(error))));
    }
    Ok(Some(param("code").filter(|c| !c.is_empty()).ok_or_else(|| Error::Auth("missing code".to_owned()))))
}

async fn respond(stream: &mut TcpStream, page: &CallbackPage<'_>) -> std::io::Result<()> {
    let escape = crate::markdown::escape;
    let html = format!(
        "<!doctype html><html lang=\"{}\"><head><meta charset=\"utf-8\"><title>{}</title>\
         <meta name=\"viewport\" content=\"width=device-width\"><style>body{{font-family:system-ui,sans-serif;\
         display:grid;place-items:center;min-height:90vh;margin:0;color:#2e3436}}main{{text-align:center;max-width:28em}}\
         @media(prefers-color-scheme:dark){{body{{background:#242424;color:#fff}}}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p></main></body></html>",
        escape(page.language),
        escape(page.title),
        escape(page.title),
        escape(page.body)
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

async fn token_request(http: &reqwest::Client, url: Url, params: &[(&str, &str)]) -> Result<Tokens> {
    let response = http.post(url).header(reqwest::header::ACCEPT, "application/json").form(params).send().await?;
    let status = response.status();
    if !status.is_success() {
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        let message = body
            .get("error_description")
            .or_else(|| body.get("message"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("token request failed")
            .to_owned();
        return Err(Error::Api(crate::error::ApiError {
            status: status.as_u16(),
            message,
            errors: Vec::new(),
            code: None,
            retry_after: None,
        }));
    }
    Ok(response.json::<TokenResponse>().await?.into())
}

/// Renueva los tokens (el servidor rota el *refresh token*).
pub async fn refresh(http: &reqwest::Client, server: &Url, client_id: &str, refresh_token: &str) -> Result<Tokens> {
    let url = server.join("oauth/token").map_err(|e| Error::Data(e.to_string()))?;
    token_request(
        http,
        url,
        &[("grant_type", "refresh_token"), ("client_id", client_id), ("refresh_token", refresh_token)],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: CallbackPage<'static> = CallbackPage { language: "es", title: "Listo", body: "Vuelve a Aediles" };

    async fn get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn builds_the_authorization_url_with_pkce() {
        let server = Url::parse("https://aediles.example.org/").unwrap();
        let auth = begin(AuthorizeOptions { server: &server, client_id: "cliente", locale: "es", register: true })
            .await
            .unwrap();
        let pairs: std::collections::HashMap<_, _> = auth.url.query_pairs().into_owned().collect();
        assert_eq!(auth.url.path(), "/oauth/authorize");
        assert_eq!(pairs["client_id"], "cliente");
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["prompt"], "create");
        assert_eq!(pairs["ui_locales"], "es");
        assert!(pairs["redirect_uri"].starts_with("http://127.0.0.1:") && pairs["redirect_uri"].ends_with("/callback"));
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(auth.verifier.as_bytes()));
        assert_eq!(pairs["code_challenge"], expected);
        assert_eq!(pairs["state"], auth.state);
        assert!(auth.verifier.len() >= 43);
    }

    #[tokio::test]
    async fn accepts_only_the_callback_with_the_right_state() {
        let server = Url::parse("https://aediles.example.org/").unwrap();
        let auth =
            begin(AuthorizeOptions { server: &server, client_id: "c", locale: "es", register: false }).await.unwrap();
        let port = auth.listener.local_addr().unwrap().port();
        let state = auth.state.clone();
        let waiting = tokio::spawn(async move { auth.wait_for_code(&PAGE).await });

        assert!(get(port, "/favicon.ico").await.starts_with("HTTP/1.1 404"));
        assert!(get(port, "/callback?code=robado&state=otro").await.starts_with("HTTP/1.1 400"));
        let page = get(port, &format!("/callback?code=bueno&state={state}")).await;
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("Vuelve a Aediles"));
        assert!(page.contains("Content-Security-Policy: default-src 'none'"));
        assert_eq!(waiting.await.unwrap().unwrap(), "bueno");
    }

    #[tokio::test]
    async fn reports_errors_from_the_server() {
        let server = Url::parse("https://aediles.example.org/").unwrap();
        let auth =
            begin(AuthorizeOptions { server: &server, client_id: "c", locale: "en", register: false }).await.unwrap();
        let port = auth.listener.local_addr().unwrap().port();
        let state = auth.state.clone();
        let waiting = tokio::spawn(async move { auth.wait_for_code(&PAGE).await });
        get(port, &format!("/callback?error=access_denied&state={state}")).await;
        assert!(matches!(waiting.await.unwrap(), Err(Error::Auth(e)) if e == "access_denied"));
    }

    #[test]
    fn never_prints_tokens() {
        let tokens = Tokens { access_token: "secreto".into(), refresh_token: "otro".into(), expires_at: 1 };
        assert!(!format!("{tokens:?}").contains("secreto"));
        assert!(tokens.expires_soon());
    }
}
