use super::engine::{Progress, RemoteItem, RemoteStore};
use crate::dav::{Dav, Entry, Time, Upload};
use crate::error::{Error, Result, fail};
use std::sync::Arc;

/// The empty path is the root.
fn parts(path: &str) -> Vec<String> { path.split('/').filter(|part| !part.is_empty()).map(String::from).collect() }

impl RemoteStore for Dav {
    async fn check_connection(&self) -> Result<()> { self.stat(&[], Entry::ROOT).await.map(|_| ()) }

    async fn size(&self, path: &str) -> Result<Option<u64>> {
        match self.find(&parts(path), Entry::ROOT).await? {
            None => Ok(None),
            Some(Entry { folder: false, size: Some(size), .. }) => Ok(Some(size)),
            Some(_) => fail(format!("Expected a file at {path}.")),
        }
    }

    async fn contents(&self, folder: &str) -> Result<Option<Vec<RemoteItem>>> {
        match self.list(&parts(folder), Entry::ROOT, true).await {
            Ok(entries) => Ok(Some(entries.into_iter().skip(1)
                .map(|entry| RemoteItem { name: entry.name().into(), folder: entry.folder, size: entry.size }).collect())),
            Err(Error::NoSuchItem) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn create_directory(&self, path: &str) -> Result<()> {
        match self.find(&parts(path), Entry::ROOT).await? {
            Some(existing) if existing.folder => Ok(()),
            Some(_) => fail(format!("A file already exists at {path}.")),
            None => self.write("MKCOL", &parts(path), None, None, None).await.map(|_| ()),
        }
    }

    async fn upload(&self, file: Arc<dyn Upload>, path: &str, modified: Option<Time>, progress: Progress) -> Result<()> {
        self.put_new(&parts(path), file, modified, move |fraction| progress(fraction)).await
    }
}
