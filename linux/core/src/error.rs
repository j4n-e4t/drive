use crate::dav::Entry;

/// Every failure the sync logic tells apart. Cloneable, because one failed
/// download can have several waiting readers.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A plain message for the user.
    Drive(String),
    Conflict(DavConflict),
    /// An HTTP status that WebDAV does not expect here.
    Status(u16),
    /// Carries the status, because only 401 means that the whole account is signed out.
    NotAuthenticated(u16),
    NoSuchItem,
    InsufficientQuota,
    ServerUnreachable,
    VersionNoLongerAvailable,
    DirectoryNotEmpty,
    SyncAnchorExpired,
    /// Another item already has this name.
    Collision(Box<Entry>),
    /// The file changed on both sides and the user has not chosen a version yet.
    EditConflict(Box<Entry>),
    RejectedDeletion { entry: Box<Entry>, reason: String },
    /// `offline` if every other request would fail as well.
    Network { offline: bool, message: String },
    /// The passwords are not available, for example before the user logs in.
    Keyring(String),
    /// The local photo index failed.
    Index(String),
    Io { code: i32, message: String },
    /// The local file changed while it was being uploaded.
    Interrupted,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DavConflict {
    Conflict = 409,
    Changed = 412,
    Locked = 423,
}

impl std::fmt::Display for DavConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::Conflict => "Nextcloud reported a conflict (HTTP 409).",
            Self::Changed => "The remote version changed (HTTP 412).",
            Self::Locked => "The item is locked on Nextcloud (HTTP 423).",
        })
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Drive(message) => f.write_str(message),
            Self::Conflict(conflict) => conflict.fmt(f),
            Self::Status(code) => write!(f, "Unexpected WebDAV response (HTTP {code})"),
            Self::NotAuthenticated(403) => f.write_str("Nextcloud denied access to this item (HTTP 403)."),
            Self::NotAuthenticated(_) => f.write_str("Nextcloud did not accept the sign-in. Reconnect the account."),
            Self::NoSuchItem => f.write_str("The item does not exist on Nextcloud."),
            Self::InsufficientQuota => f.write_str("There is not enough free space on Nextcloud."),
            Self::ServerUnreachable => f.write_str("Nextcloud is not available right now."),
            Self::VersionNoLongerAvailable => f.write_str("This version is no longer on Nextcloud."),
            Self::DirectoryNotEmpty => f.write_str("The folder is not empty."),
            Self::SyncAnchorExpired => f.write_str("The sync state is out of date."),
            Self::Collision(entry) => write!(f, "“{}” already exists.", entry.name()),
            Self::EditConflict(server) => write!(
                f, "{} was changed on this computer and on Nextcloud. Choose which version to keep.", server.name()),
            Self::RejectedDeletion { entry, reason } => {
                write!(f, "{} · {reason} Keeping the server copy.", entry.name())
            }
            Self::Network { message, .. } => f.write_str(message),
            Self::Keyring(message) => write!(
                f, "The keyring is not available ({message}). Drive stores its app passwords in GNOME Keyring, KWallet or another Secret Service."),
            Self::Index(message) => write!(f, "The local index failed: {message}"),
            Self::Io { message, .. } => f.write_str(message),
            Self::Interrupted => f.write_str("The file changed during the upload."),
            Self::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io { code: error.raw_os_error().unwrap_or(libc::EIO), message: error.to_string() }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Index(error.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Drive(format!("Unreadable data: {error}"))
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        // The sources hold the useful part, such as "Connection refused".
        let mut message = String::new();
        let mut source: Option<&dyn std::error::Error> = Some(&error);
        let mut offline = error.is_connect();
        while let Some(current) = source {
            message = current.to_string();
            if let Some(io) = current.downcast_ref::<std::io::Error>() {
                use std::io::ErrorKind::*;
                offline |= matches!(io.kind(), NetworkUnreachable | HostUnreachable | NetworkDown);
            }
            source = current.source();
        }
        if error.is_timeout() { message = "The request timed out.".into(); }
        Self::Network { offline, message: format!("Could not reach Nextcloud: {message}") }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Drive(message.into()))
}
