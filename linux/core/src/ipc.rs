//! How the app and the command line talk to the background process: one JSON line each way per connection.

use crate::account::{Account, socket_path};
use crate::domain::{LocalFile, Pending};
use crate::error::{Error, Result, fail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "call")]
pub enum Call {
    Locations,
    /// Shows a stored account as a folder. Repairs the folder if it is already there.
    Add { id: String },
    /// Hides an account and forgets its sync state. Downloaded files stay in a normal folder.
    Remove { id: String },
    Pending { id: String },
    LocalFiles { id: String },
    /// Looks for remote changes.
    Refresh { id: String },
    /// Tries everything again that failed.
    Retry { id: String },
    Keep { path: PathBuf, enabled: bool },
    /// Deletes the local copy of a file or folder.
    Evict { path: PathBuf },
    Quit,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Answer {
    Done,
    Locations(Vec<Location>),
    /// Where the downloaded files are now.
    Preserved(Option<PathBuf>),
    Pending(Pending),
    LocalFiles(Vec<LocalFile>),
    Removed(usize),
    Failed(String),
}

/// An account in the file system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    pub path: PathBuf,
    /// Why the folder is not there.
    pub error: Option<String>,
}

pub async fn call(call: &Call) -> Result<Answer> {
    let mut stream = UnixStream::connect(socket_path()?).await?;
    let mut line = serde_json::to_vec(call)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).await?;
    if answer.is_empty() { return fail("The background process of Drive stopped."); }
    match serde_json::from_str(&answer)? { Answer::Failed(message) => Err(Error::Drive(message)), answer => Ok(answer) }
}

/// Shows an account that just signed in. A new one that cannot be shown is forgotten again.
pub async fn show(account: &Account, existing: bool) -> Result<()> {
    let result = call(&Call::Add { id: account.id.clone() }).await;
    if result.is_err() && !existing {
        let _ = call(&Call::Remove { id: account.id.clone() }).await;
        account.forget().await?;
    }
    result.map(|_| ())
}

/// Whether nothing listens, as opposed to a failed call.
pub fn is_stopped(error: &Error) -> bool {
    matches!(error, Error::Io { code: libc::ENOENT | libc::ECONNREFUSED, .. })
}
