//! The local source of truth for which assets have been uploaded.

use crate::account::remove_if_present;
use crate::error::{Error, Result};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

pub struct SyncIndex { database: Mutex<Connection> }

impl SyncIndex {
    pub fn open(path: &Path) -> Result<Self> {
        let database = Connection::open(path)?;
        database.busy_timeout(std::time::Duration::from_secs(5))?;
        database.execute_batch(
            "CREATE TABLE IF NOT EXISTS synced_assets (
                asset_id TEXT PRIMARY KEY,
                remote_paths TEXT NOT NULL,
                synced_at DATETIME NOT NULL
            );")?;
        Ok(Self { database: Mutex::new(database) })
    }

    pub fn clear_history(path: &Path) -> Result<()> {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_os_string();
            file.push(suffix);
            remove_if_present(Path::new(&file))?;
        }
        Ok(())
    }

    fn database(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn synced_ids(&self) -> Result<HashSet<String>> {
        let database = self.database();
        let mut statement = database.prepare("SELECT asset_id FROM synced_assets")?;
        let ids = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn remote_paths(&self, asset: &str) -> Result<Option<Vec<String>>> {
        let json: Option<String> = self.database()
            .query_row("SELECT remote_paths FROM synced_assets WHERE asset_id = ?", [asset], |row| row.get(0)).optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(|error| Error::Index(error.to_string()))).transpose()
    }

    pub fn insert(&self, asset: &str, paths: &[String]) -> Result<()> { Self::add(&self.database(), asset, paths) }

    /// Either all rows are replaced or none.
    pub fn replace_all(&self, assets: &HashMap<String, Vec<String>>) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        change.execute("DELETE FROM synced_assets", [])?;
        for (id, paths) in assets { Self::add(&change, id, paths)?; }
        change.commit()?;
        Ok(())
    }

    fn add(database: &Connection, asset: &str, paths: &[String]) -> Result<()> {
        let date = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        database.prepare_cached("INSERT OR REPLACE INTO synced_assets (asset_id, remote_paths, synced_at) VALUES (?, ?, ?)")?
            .execute((asset, serde_json::to_string(paths)?, date))?;
        Ok(())
    }
}
