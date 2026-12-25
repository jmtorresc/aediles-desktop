//! Runtime de Tokio para la red. GTK es dueño del hilo principal: las peticiones se lanzan
//! aquí y su resultado se espera desde el bucle de GLib.

use std::future::Future;
use std::sync::OnceLock;

use aediles_core::{Error, Result};

pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("aediles-net")
            .enable_all()
            .build()
            .expect("the Tokio runtime starts")
    })
}

/// Ejecuta `future` en Tokio y devuelve su resultado al hilo de la interfaz.
///
/// Si la API rechaza la petición porque faltan por aceptar los términos de uso
/// (`terms_required`), se avisa a la sesión, que muestra la pantalla para aceptarlos: así vale
/// para cualquier escritura, la haga quien la haga.
pub async fn run<T: Send + 'static>(future: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    let result =
        runtime().spawn(future).await.unwrap_or_else(|e| Err(Error::Data(format!("background task failed: {e}"))));
    if result.as_ref().is_err_and(Error::is_terms_required) {
        crate::window::terms_required();
    }
    result
}
