//! An account gets a new ID when it is added again. Its original photo index stays
//! in place, so an existing database never needs moving.

use crate::account::{Account, data_directory, read_json, write_atomic};
use crate::dav::Time;
use crate::error::Result;
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Choices of the user in one JSON file. Only the app writes it.
pub struct Settings { path: PathBuf, values: Mutex<Map<String, Value>> }

impl Settings {
    pub fn load(path: PathBuf) -> Result<Arc<Self>> {
        let values = match std::fs::exists(&path)? { true => read_json(&path)?, false => Map::new() };
        Ok(Arc::new(Self { path, values: Mutex::new(values) }))
    }

    pub fn standard() -> Result<Arc<Self>> { Self::load(data_directory()?.join("settings.json")) }

    fn values(&self) -> MutexGuard<'_, Map<String, Value>> {
        self.values.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn has(&self, key: &str) -> bool { self.values().contains_key(key) }

    /// None if it is missing or something else.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.values().get(key).and_then(|value| serde_json::from_value(value.clone()).ok())
    }
    pub fn flag(&self, key: &str) -> bool { self.get(key).unwrap_or(false) }

    /// Changes several values in one step. They stay in effect until the app quits even if they cannot be saved.
    pub fn update(&self, change: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
        let mut values = self.values();
        change(&mut values);
        write_atomic(&self.path, &serde_json::to_vec_pretty(&*values)?)
    }

    pub fn set(&self, key: &str, value: impl Serialize) -> Result<()> {
        let value = serde_json::to_value(value)?;
        self.update(|values| { values.insert(key.into(), value); })
    }

    pub fn remove(&self, key: &str) -> Result<()> { self.update(|values| { values.remove(key); }) }
}

#[derive(Clone)]
pub struct PhotoHistory { pub account: Account, pub settings: Arc<Settings> }

impl PhotoHistory {
    pub fn new(account: &Account, settings: &Arc<Settings>) -> Self {
        Self { account: account.clone(), settings: settings.clone() }
    }

    fn binding(&self) -> String { format!("photos.binding.{}", self.account.id) }
    fn id(&self) -> String { self.settings.get(&self.binding()).unwrap_or_else(|| self.account.id.clone()) }
    pub fn key(&self) -> String { format!("photos.{}", self.id()) }
    pub fn filename(&self) -> String { format!("{}.photos.sqlite", self.id()) }
    pub fn database(&self) -> Result<PathBuf> { Ok(data_directory()?.join(self.filename())) }

    pub fn last_sync(&self) -> Option<Time> { self.settings.get(&format!("{}.last", self.key())) }

    /// The same for every way to write the address of one login.
    fn archive(&self) -> String {
        let identity = match url::Url::parse(&self.account.server) {
            Ok(url) => [url.scheme(), url.host_str().unwrap_or(""), &url.port_or_known_default().unwrap_or(443).to_string(),
                        url.path().trim_end_matches('/'), &self.account.user].join("\0"),
            Err(_) => [&self.account.server, self.account.user.as_str()].join("\0"),
        };
        format!("photos.saved.{}", BASE64_STANDARD.encode(Sha256::digest(identity.as_bytes())))
    }

    pub fn detach(&self) -> Result<()> {
        let (key, id, archive, binding) = (self.key(), self.id(), self.archive(), self.binding());
        self.settings.update(|values| {
            values.remove(&key);
            if values.contains_key(&format!("{key}.folder")) {
                let mut saved = saved(values, &archive);
                if !saved.contains(&id) { saved.push(id); }
                values.insert(archive, saved.into());
            }
            values.remove(&binding);
        })
    }

    /// Only called after signing in and adding the account. Claims a history
    /// once, so two accounts with the same login never share a writable index.
    pub fn restore(&self) -> Result<()> {
        let (archive, binding) = (self.archive(), self.binding());
        if self.settings.has(&binding) || !self.settings.has(&archive) { return Ok(()); }
        self.settings.update(|values| {
            let mut saved = saved(values, &archive);
            let Some(previous) = saved.pop().filter(|id| uuid::Uuid::parse_str(id).is_ok()) else { return };
            values.remove(&format!("photos.{previous}"));
            values.insert(binding, previous.into());
            values.insert(archive, saved.into());
        })
    }
}

fn saved(values: &Map<String, Value>, archive: &str) -> Vec<String> {
    values.get(archive).and_then(|value| serde_json::from_value(value.clone()).ok()).unwrap_or_default()
}
