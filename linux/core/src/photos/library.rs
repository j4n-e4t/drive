//! Read-only access to the pictures folder.
//!
//! The ID of an asset comes from its contents, so that moving or renaming a
//! photo does not upload it again. Reading everything takes a while the first
//! time, after that only new and changed files are read.

use super::engine::{AssetOriginals, AssetSource, ExportedAsset, ExportedFile, Progress, SyncFailure};
use super::path::hex;
use super::{PhotoFilter, year_month};
use crate::account::{config_home, data_directory, mount_directory};
use crate::dav::{NANOS, Time, Version, now};
use crate::error::{Error, Result, fail};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PHOTOS: &[&str] = &["jpg", "jpeg", "jpe", "heic", "heif", "avif", "png", "gif", "webp", "tif", "tiff", "bmp", "jxl", "jp2",
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "srw", "x3f", "3fr", "erf", "kdc",
    "mrw", "rwl", "iiq"];
const VIDEOS: &[&str] = &["mov", "mp4", "m4v", "avi", "mkv", "webm", "mts", "m2ts", "3gp", "3g2", "mpg", "mpeg", "wmv"];
/// Trash and previews of photo apps and file managers.
const IGNORED: &[&str] = &[".thumbnails", ".dtrash", ".cache", ".@__thumb", "@eaDir", "lost+found", ".git"];

/// The user's pictures folder, which has another name in every language.
pub fn default_folder() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into());
    let text = std::fs::read_to_string(config_home().join("user-dirs.dirs")).unwrap_or_default();
    text.lines().find_map(|line| {
        let path = line.trim().strip_prefix("XDG_PICTURES_DIR=\"")?.strip_suffix('"')?;
        match path.strip_prefix("$HOME/") { Some(rest) => Some(home.join(rest)), None => path.starts_with('/').then(|| path.into()) }
    }).unwrap_or_else(|| home.join("Pictures"))
}

#[derive(Debug, Clone, PartialEq)]
struct Media { path: PathBuf, relative: PathBuf, version: Version, created: Time, favorite: bool, video: bool, hidden: bool }

/// One photo or video. A Live Photo has its video as the second file.
#[derive(Debug, Clone)]
struct Asset { created: Time, files: Vec<Media> }

pub struct Catalog { pub albums: Vec<String>, pub years: Vec<i32> }

pub struct PhotoLibrary {
    root: PathBuf,
    filter: PhotoFilter,
    cache: PathBuf,
    /// While reading files that were not seen before.
    progress: Option<Progress>,
    stop: CancellationToken,
    assets: Arc<Mutex<HashMap<String, Asset>>>,
}

impl PhotoLibrary {
    pub fn new(root: PathBuf, filter: PhotoFilter, progress: Option<Progress>) -> Result<Self> {
        Ok(Self::with_cache(root, filter, progress, data_directory()?.join("library.sqlite")))
    }

    pub fn with_cache(root: PathBuf, filter: PhotoFilter, progress: Option<Progress>, cache: PathBuf) -> Self {
        Self { root, filter, cache, progress, stop: CancellationToken::new(), assets: Arc::default() }
    }

    fn scan(&self) -> Scan {
        Scan { root: self.root.clone(), filter: self.filter.clone(), cache: self.cache.clone(),
               progress: self.progress.clone(), stop: self.stop.clone() }
    }

    pub async fn catalog(&self) -> Result<Catalog> {
        let scan = self.scan();
        blocking(move || {
            let (media, _) = scan.media(&scan.open_cache()?)?;
            let mut albums = BTreeSet::new();
            for folder in media.iter().filter_map(|item| item.relative.parent()) {
                albums.extend(folder.ancestors().filter(|path| !path.as_os_str().is_empty()).map(|path| path.to_string_lossy().into_owned()));
            }
            let mut albums: Vec<String> = albums.into_iter().collect();
            albums.sort_by_cached_key(|name| natural(name));
            let years: BTreeSet<i32> = media.iter().map(|item| year_month(item.created).0).collect();
            Ok(Catalog { albums, years: years.into_iter().rev().collect() })
        }).await
    }

    fn asset(&self, id: &str) -> Result<Asset> {
        self.assets.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(id).cloned()
            .ok_or_else(|| Error::Drive("The item is no longer in the pictures folder.".into()))
    }
}

/// Scans run in the background until they notice that nobody waits for them.
impl Drop for PhotoLibrary {
    fn drop(&mut self) { self.stop.cancel(); }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    // One at a time, so that two accounts do not read the same new files twice.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let guard = ONE.lock().await;
    tokio::task::spawn_blocking(move || { let _guard = guard; work() }).await.map_err(std::io::Error::other)?
}

impl AssetSource for PhotoLibrary {
    async fn asset_ids(&self) -> Result<(Vec<String>, Vec<SyncFailure>)> {
        let scan = self.scan();
        let (assets, failures) = blocking(move || scan.assets()).await?;
        let ids = assets.iter().map(|(id, _)| id.clone()).collect();
        *self.assets.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = assets.into_iter().collect();
        Ok((ids, failures))
    }

    async fn originals(&self, id: &str) -> Result<AssetOriginals> {
        let asset = self.asset(id)?;
        Ok(AssetOriginals {
            created: Some(asset.created),
            files: asset.files.iter().map(|file| (file.name(), Some(file.version.size))).collect(),
        })
    }

    async fn export(&self, id: &str) -> Result<ExportedAsset> {
        let asset = self.asset(id)?;
        for file in &asset.files {
            // A file that is still being copied here changes again within moments.
            let age = now() - file.version.modified;
            if (0..5 * NANOS).contains(&age) { tokio::time::sleep(Duration::from_nanos((5 * NANOS - age) as u64)).await; }
            let current = std::fs::metadata(&file.path).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Error::Drive(format!("{} is no longer in the pictures folder.", file.name())),
                _ => error.into(),
            })?;
            file.version.check(&current)?;
        }
        Ok(ExportedAsset {
            created: Some(asset.created),
            files: asset.files.into_iter()
                .map(|file| ExportedFile { name: file.name(), version: file.version, path: file.path, converted: false }).collect(),
        })
    }
}

impl Media {
    fn name(&self) -> String { self.path.file_name().unwrap_or_default().to_string_lossy().into_owned() }
}

struct Scan { root: PathBuf, filter: PhotoFilter, cache: PathBuf, progress: Option<Progress>, stop: CancellationToken }

fn extension(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

impl Scan {
    fn check(&self) -> Result<()> { if self.stop.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) } }

    fn open_cache(&self) -> Result<Connection> {
        let database = Connection::open(&self.cache)?;
        database.busy_timeout(Duration::from_secs(5))?;
        // The hash is only there once somebody needed it.
        database.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS media (
                path BLOB PRIMARY KEY, size INTEGER NOT NULL, modified INTEGER NOT NULL,
                created INTEGER NOT NULL, favorite INTEGER NOT NULL, hash TEXT
            );")?;
        Ok(database)
    }

    /// Every photo and video, oldest first.
    fn media(&self, cache: &Connection) -> Result<(Vec<Media>, Vec<SyncFailure>)> {
        let mounts = mount_directory();
        // Also follows a link to the pictures folder itself, but none inside it.
        let root = std::fs::canonicalize(&self.root).ok().filter(|root| root.is_dir()).ok_or_else(||
            Error::Drive(format!("The pictures folder {} is not available.", self.root.display())))?;
        let mut failures = Vec::new();
        let mut found = Vec::new();
        let mut sidecars = HashMap::new();
        let walk = walkdir::WalkDir::new(&root).follow_links(false).into_iter().filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || !(IGNORED.contains(&&*name) || name.starts_with(".Trash") || entry.path() == mounts)
        });
        for entry in walk {
            self.check()?;
            let mut failed = |path: &Path, reason: String| failures.push(SyncFailure {
                id: path.to_string_lossy().into(), name: path.file_name().unwrap_or_default().to_string_lossy().into(), reason,
            });
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    // Nothing below an unreadable root would look like an empty library.
                    if error.depth() == 0 { return fail(format!("The pictures folder {} is not readable.", self.root.display())); }
                    if error.io_error().is_none_or(|error| error.kind() != std::io::ErrorKind::NotFound) {
                        failed(error.path().unwrap_or(&root), error.io_error().map_or_else(|| error.to_string(), |error| error.to_string()));
                    }
                    continue;
                }
            };
            if !entry.file_type().is_file() { continue; }
            let kind = extension(entry.path());
            let video = VIDEOS.contains(&kind.as_str());
            if !video && !PHOTOS.contains(&kind.as_str()) {
                if kind == "xmp" { sidecars.insert(entry.path().with_extension(""), entry.path().to_path_buf()); }
                continue;
            }
            // macOS puts such files next to the real ones on other file systems.
            if entry.file_name().as_bytes().starts_with(b"._") { continue; }
            let Ok(data) = std::fs::symlink_metadata(entry.path()) else { continue };
            let (version, path) = (Version::of(&data), entry.into_path());
            let relative = path.strip_prefix(&root).unwrap_or(&path).to_path_buf();
            let hidden = relative.iter().any(|part| part.as_bytes().starts_with(b"."));
            // An empty file is one that somebody is about to write.
            if version.size == 0 { continue; }
            let known: Option<(Time, bool)> = cache.prepare_cached("SELECT created, favorite FROM media WHERE path = ? AND size = ? AND modified = ?")?
                .query_row((path.as_os_str().as_bytes(), version.size, version.modified), |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
            let (created, favorite) = match known {
                Some(known) => known,
                None => match inspect(&path, &kind, video) {
                    Ok((created, favorite)) => {
                        let created = created.unwrap_or(version.modified);
                        cache.prepare_cached("INSERT OR REPLACE INTO media (path, size, modified, created, favorite) VALUES (?, ?, ?, ?, ?)")?
                            .execute((path.as_os_str().as_bytes(), version.size, version.modified, created, favorite))?;
                        (created, favorite)
                    }
                    Err(error) => {
                        if error.kind() != std::io::ErrorKind::NotFound { failed(&path, error.to_string()); }
                        continue;
                    }
                },
            };
            found.push(Media { path, relative, version, created, favorite, video, hidden });
        }
        // photo.xmp or photo.jpg.xmp
        for item in &mut found {
            if let Some(file) = sidecars.get(&item.path).or_else(|| sidecars.get(&item.path.with_extension("")))
                && let Ok(text) = std::fs::read(file) && let Some(favorite) = five_stars(&text) { item.favorite = favorite; }
        }
        found.sort_by(|a, b| (a.created, &a.path).cmp(&(b.created, &b.path)));
        Ok((found, failures))
    }

    fn assets(&self) -> Result<(Vec<(String, Asset)>, Vec<SyncFailure>)> {
        let cache = self.open_cache()?;
        let (media, mut failures) = self.media(&cache)?;
        if !self.filter.albums.iter().all(|album| media.iter().any(|item| in_album(item, album))) {
            return fail("A selected album is unavailable. Review the album selection or the pictures folder.");
        }

        // The video of a Live Photo has the name of its photo.
        let stem = |item: &Media| item.path.with_extension("");
        let mut videos: HashMap<PathBuf, Media> = media.iter().filter(|item| extension(&item.path) == "mov")
            .map(|item| (stem(item), item.clone())).collect();
        let mut assets = Vec::new();
        let mut paired = HashSet::new();
        for item in media.iter().filter(|item| matches!(extension(&item.path).as_str(), "heic" | "heif" | "jpg" | "jpeg")) {
            if let Some(video) = videos.remove(&stem(item)) {
                paired.extend([item.path.clone(), video.path.clone()]);
                assets.push(Asset { created: item.created, files: vec![item.clone(), video] });
            }
        }
        assets.extend(media.iter().filter(|item| !paired.contains(&item.path)).map(|item| Asset { created: item.created, files: vec![item.clone()] }));
        assets.retain(|asset| {
            let item = &asset.files[0];
            self.filter.matches(Some(item.created), item.video, item.favorite, item.hidden)
                && (self.filter.albums.is_empty() || self.filter.albums.iter().any(|album| in_album(item, album)))
        });
        assets.sort_by(|a, b| (a.created, &a.files[0].path).cmp(&(b.created, &b.files[0].path)));

        // Hash what is new, with progress by size.
        let mut hashes = HashMap::new();
        let mut unread = Vec::new();
        for file in assets.iter().flat_map(|asset| &asset.files) {
            let known: Option<Option<String>> = cache.prepare_cached("SELECT hash FROM media WHERE path = ? AND size = ? AND modified = ?")?
                .query_row((file.path.as_os_str().as_bytes(), file.version.size, file.version.modified), |row| row.get(0)).optional()?;
            match known.flatten() { Some(hash) => { hashes.insert(file.path.clone(), hash); }, None => unread.push(file) }
        }
        let total = unread.iter().map(|file| file.version.size).sum::<u64>().max(1) as f64;
        let mut done = 0;
        for file in unread {
            let result = self.hash(file, |count| {
                done += count;
                if let Some(progress) = &self.progress { progress(done as f64 / total); }
            });
            match result {
                Ok(hash) => {
                    cache.prepare_cached("UPDATE media SET hash = ? WHERE path = ? AND size = ? AND modified = ?")?
                        .execute((&hash, file.path.as_os_str().as_bytes(), file.version.size, file.version.modified))?;
                    hashes.insert(file.path.clone(), hash);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => failures.push(SyncFailure { id: file.path.to_string_lossy().into(), name: file.name(), reason: error.to_string() }),
            }
        }
        self.forget_missing(&cache)?;

        let mut seen = HashSet::new();
        let assets = assets.into_iter().filter_map(|asset| {
            let parts: Option<Vec<&str>> = asset.files.iter().map(|file| hashes.get(&file.path).map(String::as_str)).collect();
            let id = parts?.join("+");
            // The same photo in two folders is one asset.
            seen.insert(id.clone()).then_some((id, asset))
        }).collect();
        Ok((assets, failures))
    }

    fn hash(&self, item: &Media, mut progress: impl FnMut(u64)) -> Result<String> {
        let mut file = File::open(&item.path)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            self.check()?;
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            hasher.update(&buffer[..count]);
            progress(count as u64);
        }
        item.version.check(&file.metadata()?)?;
        Ok(hex(&hasher.finalize()))
    }

    /// Keeps the cache from growing forever.
    fn forget_missing(&self, cache: &Connection) -> Result<()> {
        let paths: Vec<Vec<u8>> = cache.prepare("SELECT path FROM media")?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        for path in paths {
            self.check()?;
            // Not if a whole disk is away.
            let file = Path::new(OsStr::from_bytes(&path));
            if matches!(std::fs::symlink_metadata(file), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
                && file.parent().is_some_and(Path::exists) {
                cache.execute("DELETE FROM media WHERE path = ?", [path])?;
            }
        }
        Ok(())
    }
}

fn in_album(item: &Media, album: &str) -> bool {
    item.relative.parent().is_some_and(|folder| folder.ancestors().any(|path| path.to_string_lossy() == album))
}

/// Sorts "Day 2" before "Day 10" and ignores case.
pub fn natural(text: &str) -> Vec<(String, u64)> {
    let mut parts = vec![(String::new(), 0u64)];
    let mut digits = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        if let Some(digit) = c.to_digit(10) {
            let last = parts.last_mut().expect("never empty");
            last.1 = last.1.saturating_mul(10).saturating_add(digit.into());
            digits = true;
        } else {
            if digits { parts.push((String::new(), 0)); digits = false; }
            parts.last_mut().expect("never empty").0.push(c);
        }
    }
    parts
}

/// When it was taken, and whether it has five stars.
fn inspect(path: &Path, kind: &str, video: bool) -> std::io::Result<(Option<Time>, bool)> {
    let mut file = File::open(path)?;
    let mut start = Vec::new();
    (&mut file).take(256 * 1024).read_to_end(&mut start)?;
    let favorite = five_stars(&start).unwrap_or(false);
    file.rewind()?;
    let created = match kind {
        "mov" | "mp4" | "m4v" | "3gp" | "3g2" => movie_date(&mut file).unwrap_or(None),
        _ if video => None,
        _ => photo_date(file),
    };
    // Cameras without a clock say 1904, 1970 or something from the future.
    Ok((created.filter(|date| *date > 86400 * NANOS && *date < now() + 86400 * NANOS), favorite))
}

fn photo_date(file: File) -> Option<Time> {
    let data = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)).ok()?;
    let text = |tag| match &data.get_field(tag, exif::In::PRIMARY)?.value {
        exif::Value::Ascii(parts) => parts.first().map(|text| String::from_utf8_lossy(text).trim_matches(['\0', ' ']).to_string()),
        _ => None,
    };
    let (date, offset) = match text(exif::Tag::DateTimeOriginal) {
        Some(date) => (date, text(exif::Tag::OffsetTimeOriginal)),
        None => (text(exif::Tag::DateTimeDigitized)?, text(exif::Tag::OffsetTimeDigitized)),
    };
    let date = chrono::NaiveDateTime::parse_from_str(&date, "%Y:%m:%d %H:%M:%S").ok()?;
    let zone = offset.and_then(|offset| offset.parse::<chrono::FixedOffset>().ok());
    match zone {
        Some(zone) => date.and_local_timezone(zone).earliest()?.timestamp_nanos_opt(),
        // Most cameras do not say, so it is the time here.
        None => date.and_local_timezone(chrono::Local).earliest().map_or_else(|| date.and_utc().timestamp_nanos_opt(), |date| date.timestamp_nanos_opt()),
    }
}

/// The creation date in the header of an MP4 or QuickTime file.
fn movie_date(file: &mut File) -> std::io::Result<Option<Time>> {
    let end = file.metadata()?.len();
    let Some((start, end)) = find_atom(file, 0, end, b"moov")? else { return Ok(None) };
    let Some((start, _)) = find_atom(file, start, end, b"mvhd")? else { return Ok(None) };
    file.seek(SeekFrom::Start(start))?;
    let mut data = [0; 12];
    file.read_exact(&mut data)?;
    let seconds = if data[0] == 1 { u64::from_be_bytes(data[4..12].try_into().expect("8 bytes")) }
        else { u32::from_be_bytes(data[4..8].try_into().expect("4 bytes")).into() };
    // Counted from 1904.
    Ok(seconds.checked_sub(2_082_844_800).and_then(|seconds| i64::try_from(seconds).ok()).and_then(|seconds| seconds.checked_mul(NANOS)))
}

/// Where the contents of an atom start and end.
fn find_atom(file: &mut File, mut at: u64, end: u64, name: &[u8; 4]) -> std::io::Result<Option<(u64, u64)>> {
    while at.checked_add(8).is_some_and(|next| next <= end) {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 8];
        file.read_exact(&mut head)?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().expect("4 bytes")));
        let mut start = at + 8;
        if size == 1 {
            let mut long = [0; 8];
            file.read_exact(&mut long)?;
            size = u64::from_be_bytes(long);
            start += 8;
        } else if size == 0 {
            size = end - at;
        }
        let Some(next) = at.checked_add(size).filter(|next| *next >= start) else { return Ok(None) };
        if &head[4..] == name { return Ok(Some((start, next.min(end)))); }
        at = next;
    }
    Ok(None)
}

/// The rating in XMP data. None if there is none.
fn five_stars(data: &[u8]) -> Option<bool> {
    let tag = b"xmp:Rating";
    let at = data.windows(tag.len()).position(|part| part == tag)? + tag.len();
    let value = data[at..].iter().take(8).find(|byte| byte.is_ascii_digit() || **byte == b'-')?;
    Some(*value == b'5')
}
