//! La sesión (servidor, cliente OAuth y tokens) se guarda en el llavero del sistema. En Linux,
//! con `oo7`: el Secret Service fuera de Flatpak y el portal de secretos dentro. En Windows, en
//! el Administrador de credenciales. Nunca en ficheros ni en GSettings (docs/seguridad.md).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use aediles_core::auth::Tokens;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub server: String,
    pub client_id: String,
    pub tokens: Tokens,
}

#[cfg(not(windows))]
mod store {
    use std::collections::HashMap;

    use crate::config::APP_ID;

    fn attributes() -> HashMap<String, String> {
        HashMap::from([("application".to_owned(), APP_ID.to_owned()), ("kind".to_owned(), "session".to_owned())])
    }

    pub async fn read() -> Result<Option<Vec<u8>>, String> {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        let _ = keyring.unlock().await;
        let items = keyring.search_items(&attributes()).await.map_err(|e| e.to_string())?;
        let Some(item) = items.first() else { return Ok(None) };
        let secret = item.secret().await.map_err(|e| e.to_string())?;
        Ok(Some(secret.as_bytes().to_vec()))
    }

    pub async fn write(secret: Vec<u8>) -> Result<(), String> {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        keyring.create_item("Aediles", &attributes(), secret, true).await.map_err(|e| e.to_string())
    }

    pub async fn delete() -> Result<(), String> {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        keyring.delete(&attributes()).await.map_err(|e| e.to_string())
    }
}

/// Administrador de credenciales de Windows: cifradas con la cuenta de la persona y solo en este
/// equipo. Cada credencial admite 2560 bytes y los tokens pueden ocupar más, así que la sesión se
/// reparte en varias (`pieces`).
#[cfg(windows)]
mod store {
    use std::collections::HashMap;
    use std::sync::Arc;

    use keyring_core::{CredentialStore, Entry, Error};

    use super::pieces;
    use crate::config::APP_ID;

    fn open() -> Result<Arc<CredentialStore>, Error> {
        Ok(windows_native_keyring_store::Store::new()?)
    }

    /// La credencial de un trozo: `session.com.jamonete.Aediles`, `session-1.com…`
    fn entry(store: &Arc<CredentialStore>, index: usize) -> Result<Entry, Error> {
        let user = if index == 0 { "session".to_owned() } else { format!("session-{index}") };
        Entry::new_in_store_with_modifiers(store, APP_ID, &user, &HashMap::from([("persistence", "Local")]))
    }

    fn get(store: &Arc<CredentialStore>, index: usize) -> Result<Option<Vec<u8>>, Error> {
        match entry(store, index)?.get_secret() {
            Ok(secret) => Ok(Some(secret)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Borra los trozos desde `index` hasta el primero que no exista.
    fn delete_from(store: &Arc<CredentialStore>, index: usize) -> Result<(), Error> {
        for index in index.. {
            match entry(store, index)?.delete_credential() {
                Ok(()) => {}
                Err(Error::NoEntry) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Las llamadas a Windows esperan a su servicio de credenciales: fuera del hilo de Tokio.
    async fn blocking<T: Send + 'static>(
        work: impl FnOnce() -> Result<T, Error> + Send + 'static,
    ) -> Result<T, String> {
        tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    }

    pub async fn read() -> Result<Option<Vec<u8>>, String> {
        blocking(|| {
            let store = open()?;
            let mut found = Vec::new();
            while let Some(piece) = get(&store, found.len())? {
                found.push(piece);
            }
            Ok(pieces::join(&found))
        })
        .await
    }

    pub async fn write(secret: Vec<u8>) -> Result<(), String> {
        blocking(move || {
            let store = open()?;
            let parts = pieces::split(&secret, &aediles_core::new_id());
            for (index, piece) in parts.iter().enumerate() {
                entry(&store, index)?.set_secret(piece)?;
            }
            delete_from(&store, parts.len())
        })
        .await
    }

    pub async fn delete() -> Result<(), String> {
        blocking(|| delete_from(&open()?, 0)).await
    }
}

/// Un secreto en trozos que quepan en una credencial de Windows. Cada uno lleva delante la marca
/// de su escritura, su número y cuántos son: si una escritura se corta a medias, los trozos no
/// casan y es como si no hubiera sesión, nunca una mezcla de dos.
#[cfg(any(windows, test))]
mod pieces {
    const SIZE: usize = 2_400;

    pub fn split(secret: &[u8], stamp: &str) -> Vec<Vec<u8>> {
        let count = secret.len().div_ceil(SIZE);
        let piece = |(index, bytes): (usize, &[u8])| [format!("{stamp} {index} {count}\n").as_bytes(), bytes].concat();
        secret.chunks(SIZE).enumerate().map(piece).collect()
    }

    pub fn join(pieces: &[Vec<u8>]) -> Option<Vec<u8>> {
        let mut secret = Vec::new();
        let mut stamp: Option<&str> = None;
        let mut count = usize::MAX;
        for (index, piece) in pieces.iter().enumerate().take_while(|(index, _)| *index < 64) {
            if index == count {
                break; // sobras de una escritura anterior más larga
            }
            let end = piece.iter().position(|b| *b == b'\n')?;
            let mut header = std::str::from_utf8(&piece[..end]).ok()?.split(' ');
            let (this, number, total) = (header.next()?, header.next()?, header.next()?);
            if *stamp.get_or_insert(this) != this || number.parse() != Ok(index) {
                return None;
            }
            count = total.parse().ok()?;
            secret.extend_from_slice(&piece[end + 1..]);
        }
        (pieces.len() >= count).then_some(secret)
    }
}

/// Lee la sesión guardada (en el runtime de Tokio).
pub async fn load() -> Result<Option<StoredSession>, String> {
    Ok(store::read().await?.and_then(|secret| serde_json::from_slice(&secret).ok()))
}

/// Orden de las escrituras: si llegan dos rotaciones seguidas, gana la última.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static WRITE: tokio::sync::Mutex<u64> = tokio::sync::Mutex::const_new(0);

/// Escrituras en el llavero en curso. La aplicación no termina con una a medias: perdería el
/// último *refresh token* (el servidor revoca la sesión si se reutiliza el anterior) o dejaría
/// guardada una sesión ya cerrada.
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Marca una escritura en curso mientras vive; se crea antes de lanzarla en otro hilo.
pub struct PendingWrite(());

impl PendingWrite {
    pub fn start() -> Self {
        PENDING.fetch_add(1, Ordering::SeqCst);
        PendingWrite(())
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Al terminar la aplicación: espera (como mucho `timeout`) a las escrituras en curso, que
/// siguen en los hilos de Tokio.
pub fn wait_for_writes(timeout: Duration) {
    let start = Instant::now();
    while PENDING.load(Ordering::SeqCst) > 0 && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Guarda la sesión (`None` la borra). Se llama tras iniciar sesión y en cada rotación.
pub async fn save(session: Option<StoredSession>) -> Result<(), String> {
    let _pending = PendingWrite::start();
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mut written = WRITE.lock().await;
    if *written > generation {
        return Ok(());
    }
    match session {
        Some(session) => store::write(serde_json::to_vec(&session).map_err(|e| e.to_string())?).await?,
        None => store::delete().await?,
    }
    *written = generation;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::pieces::{join, split};

    #[test]
    fn splits_a_long_session_and_joins_it_back() {
        let secret: Vec<u8> = (0..6_000u32).map(|n| (n % 251) as u8).collect();
        let parts = split(&secret, "a");
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() <= 2_560), "each piece fits in a Windows credential");
        assert_eq!(join(&parts).as_ref(), Some(&secret));
        assert_eq!(join(&split(b"short", "b")).as_deref(), Some(&b"short"[..]));
        assert_eq!(join(&[]), None);
    }

    #[test]
    fn never_mixes_pieces_of_two_writes() {
        let (old, new) = (split(&[1; 6_000], "old"), split(&[2; 3_000], "new"));
        // Cortada tras el primer trozo: ni la vieja ni la nueva
        assert_eq!(join(&[new[0].clone(), old[1].clone(), old[2].clone()]), None);
        assert_eq!(join(&new[..1]), None);
        // Terminada, pero sin borrar lo que sobraba de la anterior
        assert_eq!(join(&[new[0].clone(), new[1].clone(), old[2].clone()]), Some(vec![2; 3_000]));
    }
}
