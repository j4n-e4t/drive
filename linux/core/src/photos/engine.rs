//! Uploads every asset that is not in the index.

use super::index::SyncIndex;
use super::{PhotoCounts, jpeg, path};
use crate::dav::{Time, Upload, Version};
use crate::error::{Error, Result, fail};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Names and sizes of an asset's files.
pub struct AssetOriginals {
    pub created: Option<Time>,
    /// In the order of the export. The size is none if it is not known.
    pub files: Vec<(String, Option<u64>)>,
}

#[derive(Clone)]
pub struct ExportedFile {
    pub path: PathBuf,
    pub name: String,
    /// The version that the asset ID stands for. Any other is not uploaded.
    pub version: Version,
    /// The size of a conversion can differ between versions of the encoder.
    pub converted: bool,
}

impl ExportedFile {
    pub fn new(path: PathBuf, name: &str) -> Result<Self> {
        let version = Version::of(&std::fs::metadata(&path)?);
        Ok(Self { path, name: name.into(), version, converted: false })
    }
}

pub struct ExportedAsset { pub created: Option<Time>, pub files: Vec<ExportedFile> }

pub trait AssetSource: Send + Sync {
    /// All assets, and what could not be read.
    fn asset_ids(&self) -> impl Future<Output = Result<(Vec<String>, Vec<SyncFailure>)>> + Send;
    fn originals(&self, asset: &str) -> impl Future<Output = Result<AssetOriginals>> + Send;
    /// The files of the asset, always in the same order.
    fn export(&self, asset: &str) -> impl Future<Output = Result<ExportedAsset>> + Send;
}

pub struct RemoteItem { pub name: String, pub folder: bool, pub size: Option<u64> }

pub type Progress = Arc<dyn Fn(f64) + Send + Sync>;

pub trait RemoteStore: Send + Sync {
    fn check_connection(&self) -> impl Future<Output = Result<()>> + Send;
    /// The size of the file in bytes, or none if it does not exist.
    fn size(&self, path: &str) -> impl Future<Output = Result<Option<u64>>> + Send;
    /// None if the folder does not exist.
    fn contents(&self, folder: &str) -> impl Future<Output = Result<Option<Vec<RemoteItem>>>> + Send;
    fn create_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send;
    fn upload(&self, file: Arc<dyn Upload>, path: &str, modified: Option<Time>, progress: Progress)
        -> impl Future<Output = Result<()>> + Send;
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyncFailure { pub id: String, pub name: String, pub reason: String }

#[derive(Debug, Clone, PartialEq)]
pub enum SyncEvent {
    Started(PhotoCounts),
    Preparing { filename: String },
    Uploading { filename: String, progress: f64 },
    Synced(String),
    Failed(SyncFailure),
}

pub struct SyncEngine<'a, S, R> {
    pub source: &'a S,
    pub remote: &'a R,
    pub index: &'a SyncIndex,
    pub folder: &'a str,
    /// Holds converted photos until they are uploaded.
    pub temporary: PathBuf,
    pub converts_heic: bool,
    pub on_event: Arc<dyn Fn(SyncEvent) + Send + Sync>,
}

struct Cleanup<'a>(&'a Path);
impl Drop for Cleanup<'_> {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(self.0); }
}

fn mismatch(name: &str) -> Error {
    Error::Drive(format!("{name} has a different size on Nextcloud. The remote file was left unchanged."))
}

impl<S: AssetSource, R: RemoteStore> SyncEngine<'_, S, R> {
    /// Assets that fail are reported and skipped. Fails only when continuing is
    /// pointless, for example because the server is offline. Dropping the
    /// future stops the sync at any point without losing track of anything.
    pub async fn run(&self) -> Result<()> {
        self.remote.check_connection().await?;
        let synced = self.index.synced_ids()?;
        let (ids, unreadable) = self.source.asset_ids().await?;
        (self.on_event)(SyncEvent::Started(PhotoCounts::new(&ids, &synced)));
        for failure in unreadable { (self.on_event)(SyncEvent::Failed(failure)); }

        // Also clears leftovers of a run that crashed.
        let _ = std::fs::remove_dir_all(&self.temporary);
        let _cleanup = Cleanup(&self.temporary);

        let mut known = HashSet::new();
        for id in ids.iter().filter(|id| !synced.contains(*id)) {
            let mut name = None;
            match self.sync(id, &mut name, &mut known).await {
                Ok(()) => (self.on_event)(SyncEvent::Synced(id.clone())),
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => (self.on_event)(SyncEvent::Failed(SyncFailure {
                    id: id.clone(), name: name.unwrap_or_else(|| "Unnamed item".into()), reason: error.to_string(),
                })),
            }
        }
        Ok(())
    }

    fn paths(&self, id: &str, created: Option<Time>, files: &[ExportedFile]) -> Vec<String> {
        path::paths(self.folder, id, created, &files.iter().map(|file| &file.name).collect::<Vec<_>>())
    }

    async fn sync(&self, id: &str, name: &mut Option<String>, known: &mut HashSet<String>) -> Result<()> {
        let asset = self.source.export(id).await?;
        let mut files = asset.files;
        let Some(first) = files.first() else { return fail("There is no original file.") };
        *name = Some(first.name.clone());
        (self.on_event)(SyncEvent::Preparing { filename: first.name.clone() });
        let mut paths = self.paths(id, asset.created, &files);
        let directory = self.temporary.join(uuid::Uuid::new_v4().to_string());
        let _cleanup = Cleanup(&directory);

        if self.converts_heic && files.iter().any(|file| jpeg::name(&file.name).is_some()) {
            // Do not add JPEGs next to originals from before the option was turned on.
            if self.has_originals(&files, &paths).await? { return self.index.insert(id, &paths); }
            std::fs::create_dir_all(&directory)?;
            for (position, file) in files.iter_mut().enumerate() {
                let Some(converted) = jpeg::name(&file.name) else { continue };
                let target = directory.join(format!("{position}.jpg"));
                let (original, output) = (file.clone(), target.clone());
                tokio::task::spawn_blocking(move || {
                    jpeg::convert(&original.path, &output, &original.name)?;
                    // The asset ID only belongs to the version that was read before.
                    original.version.check(&std::fs::metadata(&original.path)?)
                }).await.map_err(std::io::Error::other)??;
                *file = ExportedFile { converted: true, ..ExportedFile::new(target, &converted)? };
            }
            paths = self.paths(id, asset.created, &files);
        }

        for (file, path) in files.iter().zip(&paths) {
            *name = Some(file.name.clone());
            // Already there if an earlier run was interrupted before indexing.
            if let Some(existing) = self.remote.size(path).await? {
                if existing == file.version.size || (file.converted && existing > 0) { continue; }
                return Err(mismatch(&file.name));
            }
            self.create_parents(path, known).await?;
            let (filename, on_event) = (file.name.clone(), self.on_event.clone());
            let progress: Progress = Arc::new(move |progress| on_event(SyncEvent::Uploading { filename: filename.clone(), progress }));
            progress(0.0);
            let upload = crate::dav::FileUpload::open(&file.path, file.version)?;
            self.remote.upload(upload, path, asset.created, progress).await?;
            if self.remote.size(path).await? != Some(file.version.size) { return Err(mismatch(&file.name)); }
        }
        self.index.insert(id, &paths)
    }

    async fn has_originals(&self, files: &[ExportedFile], paths: &[String]) -> Result<bool> {
        for (file, path) in files.iter().zip(paths) {
            if self.remote.size(path).await? != Some(file.version.size) { return Ok(false); }
        }
        Ok(true)
    }

    async fn create_parents(&self, path: &str, known: &mut HashSet<String>) -> Result<()> {
        for (slash, _) in path.match_indices('/') {
            let directory = &path[..slash];
            if known.contains(directory) { continue; }
            self.remote.create_directory(directory).await?;
            known.insert(directory.into());
        }
        Ok(())
    }
}

/// Errors that would hit every remaining asset too. Timeouts and dropped
/// connections are not among them: a single oversized video can cause those,
/// and it must not block everything behind it.
fn is_fatal(error: &Error) -> bool {
    matches!(error, Error::Index(_) | Error::NotAuthenticated(_) | Error::ServerUnreachable | Error::InsufficientQuota
        | Error::Keyring(_) | Error::Cancelled | Error::Network { offline: true, .. })
}
