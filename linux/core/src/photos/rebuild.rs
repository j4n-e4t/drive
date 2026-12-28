//! Restores the index from what is in the pictures folder and on Nextcloud.
//! Transfers no photos and changes neither side.

use super::engine::{AssetOriginals, AssetSource, Progress, RemoteStore};
use super::index::SyncIndex;
use super::{jpeg, path};
use crate::error::Result;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RebuildResult {
    pub total: usize,
    pub matched: usize,
    /// Backed up under the right name, but incomplete or of a different or unknown size.
    pub unverified: usize,
}

pub struct SyncRebuild<'a, S, R> { pub source: &'a S, pub remote: &'a R, pub index: &'a SyncIndex, pub folder: &'a str }

impl<S: AssetSource, R: RemoteStore> SyncRebuild<'_, S, R> {
    /// Replaces the index only at the end, so stopping or failing keeps the old one.
    pub async fn run(&self, progress: Progress) -> Result<RebuildResult> {
        self.remote.check_connection().await?;
        let sizes = self.remote_files().await?;
        let hashes: HashSet<&str> = sizes.keys().filter_map(|path| path::hash_in_path(path)).collect();

        let (ids, _) = self.source.asset_ids().await?;
        let mut result = RebuildResult { total: ids.len(), ..Default::default() };
        let mut found = HashMap::new();
        for (position, id) in ids.iter().enumerate() {
            if position % 50 == 0 { progress(position as f64 / ids.len() as f64); }
            if !hashes.contains(path::hash(id).as_str()) { continue; }
            match self.backup(id, &self.source.originals(id).await?, &sizes) {
                Some(paths) => { found.insert(id.clone(), paths); }
                None => result.unverified += 1,
            }
        }
        self.index.replace_all(&found)?;
        result.matched = found.len();
        Ok(result)
    }

    /// The paths of a complete backup, either of the originals or with HEIC photos as JPEG.
    fn backup(&self, id: &str, originals: &AssetOriginals, sizes: &HashMap<String, u64>) -> Option<Vec<String>> {
        if originals.files.is_empty() { return None; }
        [false, true].into_iter().find_map(|converts| {
            // The size of a JPEG is not known.
            let files: Vec<(String, Option<u64>, bool)> = originals.files.iter().map(|(name, size)| {
                match jpeg::name(name).filter(|_| converts) {
                    Some(jpeg) => (jpeg, None, true),
                    None => (name.clone(), *size, false),
                }
            }).collect();
            let paths = path::paths(self.folder, id, originals.created, &files.iter().map(|file| &file.0).collect::<Vec<_>>());
            let complete = paths.iter().zip(&files).all(|(path, (_, expected, converted))| {
                sizes.get(path).is_some_and(|size| if *converted { *size > 0 } else { Some(*size) == *expected })
            });
            complete.then_some(paths)
        })
    }

    /// Only looks where the backup puts files: YYYY/MM and Undated.
    async fn remote_files(&self) -> Result<HashMap<String, u64>> {
        let number = |name: &str, digits: usize| name.len() == digits && name.bytes().all(|byte| byte.is_ascii_digit());
        let mut directories = Vec::new();
        for item in self.remote.contents(self.folder).await?.unwrap_or_default().iter().filter(|item| item.folder) {
            let directory = if self.folder.is_empty() { item.name.clone() } else { format!("{}/{}", self.folder, item.name) };
            if item.name == "Undated" {
                directories.push(directory);
            } else if number(&item.name, 4) {
                for month in self.remote.contents(&directory).await?.unwrap_or_default() {
                    if month.folder && number(&month.name, 2) { directories.push(format!("{directory}/{}", month.name)); }
                }
            }
        }
        let mut sizes = HashMap::new();
        for directory in directories {
            for item in self.remote.contents(&directory).await?.unwrap_or_default() {
                if let (false, Some(size)) = (item.folder, item.size) { sizes.insert(format!("{directory}/{}", item.name), size); }
            }
        }
        Ok(sizes)
    }
}
