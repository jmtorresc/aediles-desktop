//! Núcleo de Aediles para escritorio, sin dependencias de GTK (se prueba con `cargo test`):
//!
//! - [`model`]: entidades del contrato de la API (Api/openapi/v1.json).
//! - [`replica`]: réplica local de lo que el usuario puede ver, con su cola de operaciones
//!   pendientes, persistida en SQLite ([`store`]) para trabajar sin conexión.
//! - [`api`], [`auth`] y [`realtime`]: HTTP, OAuth 2 con PKCE y escucha *loopback*, y el
//!   tiempo real de Reverb (protocolo Pusher).
//! - [`fractional`]: índices fraccionarios compartidos con la API, la web y Android.
//! - [`markdown`]: Markdown de descripciones y comentarios a marcado de Pango, sin HTML.
//! - [`planner`]: el Planificador, calculado con la réplica (docs/planificador.md).
//! - [`fields`]: campos personalizados: lectura y presentación de valores (docs/personalizacion.md).
//! - [`background`]: fondos de tablero: paleta, color libre e imagen (docs/personalizacion.md).
//! - [`search`]: búsqueda con filtros sobre la réplica, también sin conexión (docs/busqueda.md).
//! - [`invitations`]: a quién se invita y en qué está cada invitación (docs/notificaciones.md).
//! - [`lists`]: ordenar las tarjetas de una lista y sumar sus campos de número.
//! - [`licenses`]: el inventario de bibliotecas de terceros y sus licencias.
//! - [`moderation`]: términos de uso, denuncias y personas bloqueadas.
//!
//! El protocolo está descrito en `docs/sincronizacion.md`.

pub mod api;
pub mod auth;
pub mod background;
pub mod cards;
pub mod error;
pub mod fields;
pub mod format;
pub mod fractional;
pub mod highlight;
pub mod invitations;
pub mod licenses;
pub mod lists;
pub mod markdown;
pub mod model;
pub mod moderation;
pub mod planner;
pub mod realtime;
pub mod replica;
pub mod search;
pub mod store;
pub mod version;

pub use error::{Error, Result};
// Tipos de la red que usa la aplicación (misma versión que el núcleo)
pub use jiff;
pub use reqwest;
pub use url;

/// Marca de tiempo actual en RFC 3339 (UTC), como las que devuelve la API.
pub fn now() -> String {
    jiff::Timestamp::now().to_string()
}

/// Nuevo identificador de entidad u operación (UUIDv7: ordenable y generado en el cliente).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}
