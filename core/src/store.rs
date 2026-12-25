//! Persistencia de la réplica en SQLite: cada entidad se guarda como JSON por tipo e id, y la
//! cola de operaciones pendientes en su orden. Así la aplicación arranca y trabaja sin
//! conexión con lo último que vio, y no pierde cambios hechos sin red.
//!
//! El fichero vive en el directorio de datos privado de la aplicación (en Flatpak, dentro de
//! `~/.var/app/com.jamonete.Aediles`) y solo lo puede leer su propietario. Los tokens nunca se
//! guardan aquí: van al llavero del sistema.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;

/// Versión del esquema; si cambia, la réplica se descarta y se vuelve a descargar.
const SCHEMA_VERSION: i64 = 1;

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| crate::Error::Data(e.to_string()))?;
        }
        let conn = Connection::open(path)?;
        restrict_permissions(path);
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = OFF;
             PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS entities (
                 kind TEXT NOT NULL, id TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY (kind, id)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS ops (seq INTEGER PRIMARY KEY AUTOINCREMENT, op_id TEXT NOT NULL UNIQUE, data TEXT NOT NULL);",
        )?;
        let store = Store { conn };
        let version: Option<i64> = store.meta("schema_version")?.and_then(|v| v.parse().ok());
        if version != Some(SCHEMA_VERSION) {
            store.clear()?;
            store.set_meta("schema_version", &SCHEMA_VERSION.to_string())?;
        }
        Ok(store)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_meta(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn put(&self, kind: &str, id: &str, data: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO entities (kind, id, data) VALUES (?1, ?2, ?3)
             ON CONFLICT (kind, id) DO UPDATE SET data = excluded.data",
            params![kind, id, data],
        )?;
        Ok(())
    }

    pub fn delete(&self, kind: &str, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM entities WHERE kind = ?1 AND id = ?2", params![kind, id])?;
        Ok(())
    }

    pub fn delete_kind(&self, kind: &str) -> Result<()> {
        self.conn.execute("DELETE FROM entities WHERE kind = ?1", [kind])?;
        Ok(())
    }

    /// Todas las entidades guardadas: (tipo, id, JSON).
    pub fn entities(&self) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare("SELECT kind, id, data FROM entities")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn push_op(&self, op_id: &str, data: &str) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO ops (op_id, data) VALUES (?1, ?2)", params![op_id, data])?;
        Ok(())
    }

    /// Cambia los datos de una operación pendiente sin moverla de su sitio en la cola.
    pub fn update_op(&self, op_id: &str, data: &str) -> Result<()> {
        self.conn.execute("UPDATE ops SET data = ?2 WHERE op_id = ?1", params![op_id, data])?;
        Ok(())
    }

    pub fn remove_op(&self, op_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM ops WHERE op_id = ?1", [op_id])?;
        Ok(())
    }

    /// Operaciones pendientes en el orden en que se hicieron.
    pub fn ops(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT data FROM ops ORDER BY seq")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Abre una transacción para agrupar muchas escrituras (arranque, descarga de un tablero).
    pub fn begin(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN")?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Borra la réplica, la cola y los metadatos (cerrar sesión, cambio de cuenta o de esquema).
    pub fn clear(&self) -> Result<()> {
        self.conn
            .execute_batch("DELETE FROM entities; DELETE FROM ops; DELETE FROM meta WHERE key <> 'schema_version';")?;
        Ok(())
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for file in [path.to_path_buf(), path.with_extension("db-wal"), path.with_extension("db-shm")] {
        if file.exists()
            && let Err(e) = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        {
            tracing::warn!("could not restrict the permissions of {}: {e}", file.display());
        }
    }
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_entities_ops_and_meta() {
        let store = Store::in_memory().unwrap();
        store.put("card", "1", "{\"a\":1}").unwrap();
        store.put("card", "1", "{\"a\":2}").unwrap();
        store.put("list", "2", "{}").unwrap();
        store.push_op("op-b", "B").unwrap();
        store.push_op("op-a", "A").unwrap();
        store.set_meta("cursor", "10").unwrap();

        let mut entities = store.entities().unwrap();
        entities.sort();
        assert_eq!(entities[0], ("card".into(), "1".into(), "{\"a\":2}".into()));
        assert_eq!(store.ops().unwrap(), vec!["B", "A"]);
        // Cambiar una no la mueve de su sitio
        store.update_op("op-b", "B2").unwrap();
        assert_eq!(store.ops().unwrap(), vec!["B2", "A"]);
        store.remove_op("op-b").unwrap();
        assert_eq!(store.ops().unwrap(), vec!["A"]);
        assert_eq!(store.meta("cursor").unwrap().as_deref(), Some("10"));

        store.clear().unwrap();
        assert!(store.entities().unwrap().is_empty());
        assert!(store.ops().unwrap().is_empty());
    }

    #[test]
    fn survives_reopening() {
        let dir = std::env::temp_dir().join(format!("aediles-store-{}", crate::new_id()));
        let path = dir.join("replica.db");
        {
            let store = Store::open(&path).unwrap();
            store.put("board", "b", "{}").unwrap();
            store.push_op("op", "{}").unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.entities().unwrap().len(), 1);
        assert_eq!(store.ops().unwrap().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
