use crate::error::{Error, Result, fail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub server: String,
    pub user: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Credentials {
    pub password: String,
    /// The name to sign in with, which can differ from the user ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into())
}

fn base_directory(variable: &str, fallback: &str) -> PathBuf {
    // The XDG specification says to ignore relative paths.
    std::env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

/// Accounts, sync state, downloaded files and changes that are not uploaded yet.
pub fn data_directory() -> Result<PathBuf> {
    let url = match std::env::var_os("DRIVE_DATA_DIR") {
        Some(path) => PathBuf::from(path),
        None => base_directory("XDG_DATA_HOME", ".local/share").join("drive"),
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&url)?;
    Ok(url)
}

pub fn config_home() -> PathBuf {
    base_directory("XDG_CONFIG_HOME", ".config")
}

/// Where the background process listens.
pub fn socket_path() -> Result<PathBuf> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        // A separate data directory is a separate instance.
        Some(path) if std::env::var_os("DRIVE_DATA_DIR").is_none() => Ok(PathBuf::from(path).join("drive.sock")),
        _ => Ok(data_directory()?.join("drive.sock")),
    }
}

/// Every account gets a folder in here.
pub fn mount_directory() -> PathBuf {
    std::env::var_os("DRIVE_MOUNT_DIR").map(PathBuf::from).unwrap_or_else(|| home().join("Drive"))
}

/// Replaces the file in one step, so a crash never leaves half of it. Only the user can read it.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let temporary = path.with_file_name(name);
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error.into()
    })
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

impl Account {
    pub fn new(name: &str, server: &str, user: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            name: name.into(), server: server.into(), user: user.into(),
        }
    }

    pub fn file(&self, suffix: &str) -> Result<PathBuf> {
        Ok(data_directory()?.join(format!("{}.{suffix}", self.id)))
    }

    pub fn load(id: &str) -> Result<Self> {
        if uuid::Uuid::parse_str(id).is_err() { return fail("Unknown account"); }
        let account: Self = read_json(&data_directory()?.join(format!("{id}.account")))?;
        if account.id != id { return fail("Invalid account"); }
        Ok(account)
    }

    pub fn load_all() -> Result<Vec<Self>> {
        let mut accounts = Vec::new();
        for file in std::fs::read_dir(data_directory()?)? {
            let path = file?.path();
            if path.extension().is_some_and(|ext| ext == "account") {
                accounts.push(Self::load(&path.file_stem().unwrap_or_default().to_string_lossy())?);
            }
        }
        accounts.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(accounts)
    }

    pub fn save(&self) -> Result<()> {
        write_atomic(&self.file("account")?, &serde_json::to_vec(self)?)
    }

    pub fn host(&self) -> String {
        url::Url::parse(&self.server).ok().and_then(|url| url.host_str().map(String::from)).unwrap_or_default()
    }

    /// The name of the folder this account appears as.
    pub fn folder_name(&self) -> String {
        let name = self.name.replace(['/', '\0'], "_");
        if name.trim_matches('.').is_empty() { "_".into() } else { name }
    }

    pub async fn credentials(&self) -> Result<Credentials> {
        let data = match secret_file(self)? {
            Some(path) => std::fs::read(path).map_err(|_| Error::NotAuthenticated(401))?,
            None => {
                let keyring = keyring().await?;
                let items = keyring.search_items(&self.attributes()).await.map_err(keyring_error)?;
                let item = items.first().ok_or(Error::NotAuthenticated(401))?;
                item.secret().await.map_err(keyring_error)?.as_bytes().to_vec()
            }
        };
        Ok(serde_json::from_slice(&data)?)
    }

    pub async fn store(&self, credentials: Option<&Credentials>) -> Result<()> {
        if let Some(path) = secret_file(self)? {
            return match credentials {
                Some(credentials) => write_atomic(&path, &serde_json::to_vec(credentials)?),
                None => remove_if_present(&path),
            };
        }
        let keyring = keyring().await?;
        match credentials {
            Some(credentials) => {
                let data = serde_json::to_vec(credentials)?;
                keyring.create_item(&format!("Drive – {}", self.name), &self.attributes(), data, true).await
            }
            None => keyring.delete(&self.attributes()).await,
        }.map_err(keyring_error)
    }

    fn attributes(&self) -> [(&'static str, String); 2] {
        [("service", "com.julianeckert.drive".into()), ("account", self.id.clone())]
    }
}

pub fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Servers without a desktop have no keyring. The unencrypted file is only used when asked for.
fn secret_file(account: &Account) -> Result<Option<PathBuf>> {
    match std::env::var("DRIVE_SECRET_STORE").as_deref() {
        Ok("file") => Ok(Some(account.file("secret")?)),
        _ => Ok(None),
    }
}

async fn keyring() -> Result<oo7::Keyring> {
    let keyring = oo7::Keyring::new().await.map_err(keyring_error)?;
    keyring.unlock().await.map_err(keyring_error)?;
    Ok(keyring)
}

fn keyring_error(error: oo7::Error) -> Error {
    Error::Drive(format!(
        "The keyring is not available ({error}). Drive stores its app passwords in GNOME Keyring, KWallet or another Secret Service."))
}
