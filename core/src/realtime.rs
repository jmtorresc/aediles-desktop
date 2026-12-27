//! Tiempo real con Laravel Reverb (protocolo Pusher, versión 7): un único canal privado por
//! usuario, `private-user.{id}`, autorizado con el token de la API
//! (docs/sincronizacion.md#tiempo-real).
//!
//! La conexión se mantiene sola: responde a los *pings*, comprueba que el servidor sigue ahí
//! y se reconecta con espera creciente. Tras cada reconexión, quien la usa pide `/sync` para
//! recuperar lo que se haya perdido.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rand::RngExt as _;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::api::Api;
use crate::error::Error;
use crate::model::{ChangeItem, RealtimeConfig, Viewer};

#[derive(Debug, Clone, PartialEq)]
pub enum RealtimeEvent {
    Connecting,
    /// Suscrito al canal; `reconnected` si ya lo estuvo antes (hay que pedir `/sync`).
    Connected {
        reconnected: bool,
    },
    Disconnected,
    /// La sesión ya no es válida: no se reintenta.
    Unauthorized,
    Change(Box<ChangeItem>),
    /// Quién ve ahora un tablero (docs/sincronizacion.md#presencia).
    Presence {
        board_id: String,
        viewers: Vec<Viewer>,
    },
}

/// Conexión en segundo plano; se cierra al soltarla.
pub struct Realtime {
    task: JoinHandle<()>,
}

impl Drop for Realtime {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Realtime {
    /// Empieza a conectar en el runtime de Tokio actual.
    pub fn start(config: RealtimeConfig, user_id: String, api: Api, events: UnboundedSender<RealtimeEvent>) -> Self {
        let task = tokio::spawn(run(config, user_id, api, events));
        Realtime { task }
    }
}

pub fn socket_url(config: &RealtimeConfig) -> String {
    // Sin cifrar solo en el propio equipo, diga lo que diga la configuración del servidor: por
    // el tiempo real viaja el contenido de las tarjetas
    let host = config.host.trim_start_matches('[').trim_end_matches(']');
    let local = matches!(host, "localhost" | "127.0.0.1" | "::1") || host.ends_with(".localhost");
    let scheme = if config.scheme == "https" || !local { "wss" } else { "ws" };
    format!(
        "{scheme}://{}:{}/app/{}?protocol=7&client=aediles&version={}&flash=false",
        config.host,
        config.port,
        config.key,
        env!("CARGO_PKG_VERSION")
    )
}

enum Outcome {
    /// Se cerró o falló: reintentar tras la espera (inmediato si `soon`).
    Retry { soon: bool },
    /// No tiene sentido reintentar (sesión caducada o error permanente del servidor).
    Stop,
}

async fn run(config: RealtimeConfig, user_id: String, api: Api, events: UnboundedSender<RealtimeEvent>) {
    let channel = format!("private-user.{user_id}");
    let mut connected_before = false;
    let mut delay = Duration::from_secs(1);
    loop {
        let _ = events.send(RealtimeEvent::Connecting);
        let outcome = session(&config, &channel, &api, &events, &mut connected_before, &mut delay).await;
        let _ = events.send(RealtimeEvent::Disconnected);
        match outcome {
            Outcome::Stop => return,
            Outcome::Retry { soon: true } => delay = Duration::from_secs(1),
            Outcome::Retry { soon: false } => {}
        }
        // Espera creciente con variación aleatoria para no reconectar todos a la vez
        let jitter = rand::rng().random_range(0..=delay.as_millis() as u64 / 2);
        tokio::time::sleep(delay + Duration::from_millis(jitter)).await;
        delay = (delay * 2).min(Duration::from_secs(60));
        if events.is_closed() {
            return;
        }
    }
}

async fn session(
    config: &RealtimeConfig,
    channel: &str,
    api: &Api,
    events: &UnboundedSender<RealtimeEvent>,
    connected_before: &mut bool,
    delay: &mut Duration,
) -> Outcome {
    let (mut socket, _) =
        match tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(socket_url(config))).await
        {
            Ok(Ok(socket)) => socket,
            Ok(Err(e)) => {
                tracing::debug!("real-time connection failed: {e}");
                return Outcome::Retry { soon: false };
            }
            Err(_) => return Outcome::Retry { soon: false },
        };
    let mut activity_timeout = Duration::from_secs(30);
    let mut waiting_pong = false;
    loop {
        let next = tokio::time::timeout(activity_timeout, socket.next()).await;
        let message = match next {
            // Sin actividad: se comprueba que el servidor sigue ahí
            Err(_) if !waiting_pong => {
                waiting_pong = true;
                let ping = json!({ "event": "pusher:ping", "data": {} }).to_string();
                if socket.send(Message::text(ping)).await.is_err() {
                    return Outcome::Retry { soon: true };
                }
                continue;
            }
            Err(_) => return Outcome::Retry { soon: true },
            Ok(None) => return Outcome::Retry { soon: false },
            Ok(Some(Err(e))) => {
                tracing::debug!("real-time connection closed: {e}");
                return Outcome::Retry { soon: false };
            }
            Ok(Some(Ok(message))) => message,
        };
        waiting_pong = false;
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Ping(payload) => {
                let _ = socket.send(Message::Pong(payload)).await;
                continue;
            }
            Message::Close(_) => return Outcome::Retry { soon: false },
            _ => continue,
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
        let event = frame.get("event").and_then(Value::as_str).unwrap_or_default();
        // `data` llega como texto JSON dentro del JSON
        let data: Value = match frame.get("data") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(other) => other.clone(),
            None => Value::Null,
        };
        match event {
            "pusher:connection_established" => {
                if let Some(timeout) = data.get("activity_timeout").and_then(Value::as_u64) {
                    activity_timeout = Duration::from_secs(timeout.clamp(10, 120));
                }
                let Some(socket_id) = data.get("socket_id").and_then(Value::as_str) else {
                    return Outcome::Retry { soon: false };
                };
                let auth = match api.broadcasting_auth(socket_id, channel).await {
                    Ok(auth) => auth,
                    Err(Error::Unauthorized) => {
                        let _ = events.send(RealtimeEvent::Unauthorized);
                        return Outcome::Stop;
                    }
                    Err(e) => {
                        tracing::debug!("could not authorize the real-time channel: {e}");
                        return Outcome::Retry { soon: false };
                    }
                };
                let subscribe = json!({ "event": "pusher:subscribe", "data": { "auth": auth, "channel": channel } });
                if socket.send(Message::text(subscribe.to_string())).await.is_err() {
                    return Outcome::Retry { soon: true };
                }
            }
            "pusher_internal:subscription_succeeded" => {
                *delay = Duration::from_secs(1);
                let _ = events.send(RealtimeEvent::Connected { reconnected: *connected_before });
                *connected_before = true;
            }
            "pusher:ping" => {
                let pong = json!({ "event": "pusher:pong", "data": {} }).to_string();
                let _ = socket.send(Message::text(pong)).await;
            }
            "pusher:error" => {
                let code = data.get("code").and_then(Value::as_u64).unwrap_or(0);
                tracing::debug!("real-time error {code}: {data}");
                // 4000–4099: no reintentar; 4200–4299: reintentar al momento
                return match code {
                    4000..=4099 => Outcome::Stop,
                    4200..=4299 => Outcome::Retry { soon: true },
                    _ => Outcome::Retry { soon: false },
                };
            }
            "change" => match serde_json::from_value::<ChangeItem>(data) {
                Ok(item) => {
                    if events.send(RealtimeEvent::Change(Box::new(item))).is_err() {
                        return Outcome::Stop;
                    }
                }
                Err(e) => tracing::debug!("ignoring an invalid change event: {e}"),
            },
            "presence" => match presence(&data) {
                Some(event) => {
                    if events.send(event).is_err() {
                        return Outcome::Stop;
                    }
                }
                None => tracing::debug!("ignoring an invalid presence event"),
            },
            _ => {}
        }
    }
}

/// Evento `presence`: `{board_id, viewers}`.
fn presence(data: &Value) -> Option<RealtimeEvent> {
    let board_id = data.get("board_id")?.as_str()?.to_owned();
    let viewers = serde_json::from_value(data.get("viewers")?.clone()).ok()?;
    Some(RealtimeEvent::Presence { board_id, viewers })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_presence_events() {
        let data = serde_json::json!({
            "board_id": "b1",
            "viewers": [{"user_id": "u1", "name": "Ana", "avatar_url": null, "card_id": "c1", "editing": "description", "seen_at": "2026-12-16T10:00:00+00:00"}],
        });
        let Some(RealtimeEvent::Presence { board_id, viewers }) = presence(&data) else { panic!("no presence") };
        assert_eq!(board_id, "b1");
        assert_eq!(viewers[0].name, "Ana");
        assert_eq!(viewers[0].editing.as_deref(), Some("description"));
        assert!(presence(&serde_json::json!({"viewers": []})).is_none());
    }

    #[test]
    fn builds_the_socket_url() {
        let config =
            RealtimeConfig { key: "clave".into(), host: "ws.example.org".into(), port: 443, scheme: "https".into() };
        assert!(socket_url(&config).starts_with("wss://ws.example.org:443/app/clave?protocol=7"));
        let local = RealtimeConfig { scheme: "http".into(), host: "localhost".into(), port: 8080, ..config.clone() };
        assert!(socket_url(&local).starts_with("ws://localhost:8080/app/"));
        let plain = RealtimeConfig { scheme: "http".to_owned(), ..config };
        assert!(socket_url(&plain).starts_with("wss://ws.example.org:443/app/"));
    }
}
