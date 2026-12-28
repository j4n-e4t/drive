use crate::account::{Account, data_directory, read_json, remove_if_present, write_atomic};
use crate::dav::{Time, valid_name};
use crate::error::{Result, fail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice { Mine, Server, Both }

/// A file edited on this computer and on Nextcloud. The provider records it, the app adds
/// the user's choice, and the provider applies that when it retries the change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub id: String,
    pub path: Vec<String>,
    pub server_tag: String,
    pub server_modified: Option<Time>,
    pub server_size: Option<u64>,
    pub local_modified: Option<Time>,
    pub local_size: Option<u64>,
    #[serde(default)]
    pub choice: Option<Choice>,
}

impl Conflict {
    pub fn name(&self) -> &str { self.path.last().map_or("", String::as_str) }

    /// The choice, if it was made for exactly these two versions.
    pub fn choice(&self, server_tag: &str, local_modified: Option<Time>, local_size: Option<u64>) -> Option<Choice> {
        let same = self.server_tag == server_tag && self.local_modified == local_modified && self.local_size == local_size;
        if same { self.choice } else { None }
    }
}

const MARKER: &str = "conflict-";

impl Account {
    fn conflict_file(&self, item: &str) -> Result<PathBuf> {
        if !valid_name(item) { return fail("Invalid item"); }
        self.file(&format!("{MARKER}{item}"))
    }

    pub fn conflict(&self, item: &str) -> Option<Conflict> {
        read_json(&self.conflict_file(item).ok()?).ok()
    }

    pub fn store_conflict(&self, conflict: &Conflict) -> Result<()> {
        write_atomic(&self.conflict_file(&conflict.id)?, &serde_json::to_vec(conflict)?)
    }

    pub fn remove_conflict(&self, item: &str) {
        if let Ok(path) = self.conflict_file(item) { let _ = std::fs::remove_file(path); }
    }

    pub fn remove_conflicts(&self) -> Result<()> {
        let prefix = format!("{}.{MARKER}", self.id);
        for file in std::fs::read_dir(data_directory()?)? {
            let file = file?;
            if file.file_name().to_string_lossy().starts_with(&prefix) { remove_if_present(&file.path())?; }
        }
        Ok(())
    }

    /// Records the user's choice for the versions they were shown.
    pub fn choose(&self, shown: &Conflict, choice: Choice) -> Result<()> {
        let Some(mut latest) = self.conflict(&shown.id) else { return fail("This conflict is already resolved."); };
        if (Conflict { choice: shown.choice, ..latest.clone() }) != *shown {
            return fail("The file changed again. Review the new versions.");
        }
        latest.choice = Some(choice);
        self.store_conflict(&latest)
    }
}
