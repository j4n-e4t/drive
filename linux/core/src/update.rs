//! New versions come from the same GitHub releases as the macOS app, described
//! by a Sparkle feed and signed with the same key.

use crate::account::data_directory;
use crate::dav::USER_AGENT;
use crate::error::{Error, Result, fail};
use base64::{Engine, prelude::BASE64_STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const PUBLIC_KEY: &str = "9yjPy0BzIBtH92JkpM8Q8o96OVG2V4E+TW6Go1rn0rk=";
const NAMESPACE: &str = "http://www.andymatuschak.org/xml-namespaces/sparkle";

#[derive(Debug, Clone, PartialEq)]
pub struct Update { pub version: String, pub notes: String, pub link: Option<String>, url: String, signature: String }

fn feed() -> String {
    format!("https://github.com/j4n-e4t/drive/releases/latest/download/appcast-linux-{}.xml", std::env::consts::ARCH)
}

fn client() -> Result<reqwest::Client> {
    // GitHub redirects downloads to another host.
    Ok(reqwest::Client::builder().https_only(true).user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20)).read_timeout(Duration::from_secs(60)).build()?)
}

fn numbers(version: &str) -> Vec<u64> { version.split('.').map(|part| part.parse().unwrap_or(0)).collect() }

/// The newest version in the feed, if it is newer than this one.
pub fn parse(feed: &str, current: &str) -> Result<Option<Update>> {
    let document = roxmltree::Document::parse(feed).map_err(|error| Error::Drive(format!("Unreadable update feed: {error}")))?;
    let updates = document.descendants().filter(|node| node.has_tag_name("item")).filter_map(|item| {
        let text = |name: &str| item.children().find(|node| node.tag_name().name() == name).and_then(|node| node.text()).map(|text| text.trim().to_string());
        let file = item.children().find(|node| node.has_tag_name("enclosure"))?;
        Some(Update {
            version: text("shortVersionString").or_else(|| file.attribute((NAMESPACE, "shortVersionString")).map(String::from))?,
            notes: text("description").unwrap_or_default(), link: text("link"),
            url: file.attribute("url")?.into(), signature: file.attribute((NAMESPACE, "edSignature"))?.into(),
        })
    });
    Ok(updates.max_by_key(|update| numbers(&update.version)).filter(|update| numbers(&update.version) > numbers(current)))
}

/// None if this version is the newest, also as long as there is no release for Linux.
pub async fn check() -> Result<Option<Update>> {
    let response = client()?.get(feed()).send().await.map_err(offline)?;
    match response.status().as_u16() {
        200 => parse(&response.text().await.map_err(offline)?, CURRENT),
        404 => Ok(None),
        code => fail(format!("GitHub did not answer the update check (HTTP {code}).")),
    }
}

fn offline(error: reqwest::Error) -> Error { Error::Drive(format!("Could not reach GitHub: {}", error.without_url())) }

/// Rejects everything that was not signed by the developer.
pub fn verify(data: &[u8], signature: &str, key: &str) -> Result<()> {
    let valid = || -> Option<()> {
        let key = VerifyingKey::from_bytes(&BASE64_STANDARD.decode(key).ok()?.try_into().ok()?).ok()?;
        let signature = Signature::from_bytes(&BASE64_STANDARD.decode(signature).ok()?.try_into().ok()?);
        key.verify_strict(data, &signature).ok()
    };
    valid().ok_or_else(|| Error::Drive("The update is not signed correctly and was not installed.".into()))
}

/// Where `install.sh` put this app, if this user may replace it.
pub fn installed_prefix() -> Option<PathBuf> {
    let binary = std::env::current_exe().ok()?;
    let directory = binary.parent()?;
    let prefix = directory.parent()?;
    let script = prefix.join("share/drive/install.sh");
    let writable = |path: &Path| std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).is_ok_and(|path| {
        // SAFETY: the path is a valid C string for the duration of the call.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    });
    (directory.ends_with("bin") && script.is_file() && writable(directory) && writable(&script)).then(|| prefix.to_path_buf())
}

/// Replaces the installed app. The new version runs after a restart.
pub async fn install(update: &Update, prefix: &Path) -> Result<()> {
    let response = client()?.get(&update.url).send().await.map_err(offline)?;
    if response.status() != 200 { return fail(format!("The update could not be downloaded (HTTP {}).", response.status().as_u16())); }
    let data = response.bytes().await.map_err(offline)?;
    verify(&data, &update.signature, PUBLIC_KEY)?;

    let directory = data_directory()?.join("update");
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory)?;
    let result = async {
        let archive = directory.join("drive.tar.gz");
        std::fs::write(&archive, &data)?;
        run(tokio::process::Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&directory).arg("--strip-components=1")).await?;
        run(tokio::process::Command::new("sh").arg(directory.join("install.sh")).arg("--update").arg(prefix)).await
    }.await;
    let _ = std::fs::remove_dir_all(&directory);
    result
}

async fn run(command: &mut tokio::process::Command) -> Result<()> {
    let output = command.output().await?;
    if output.status.success() { return Ok(()); }
    fail(format!("The update could not be installed: {}", String::from_utf8_lossy(&output.stderr).trim()))
}
