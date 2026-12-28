use crate::conflict::Choice;
use crate::dav::{Dav, Entry, Time, Upload};
use crate::error::{DavConflict, Error, Result, fail};
use crate::index::Version;
use std::sync::Arc;

pub struct SavedEdit {
    /// The item as it now is on Nextcloud.
    pub entry: Entry,
    /// The local edit, if it was stored next to the original.
    pub copy: Option<Entry>,
    /// Whether the server contents must replace the local contents.
    pub fetch: bool,
}

/// The path without its extension, and the extension with its dot.
pub fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() && !name[dot..].contains(' ') => name.split_at(dot),
        _ => (name, ""),
    }
}

pub fn copy_name(name: &str, date: Time) -> String {
    let date = chrono::DateTime::from_timestamp_nanos(date).with_timezone(&chrono::Local).format("%Y-%m-%d %H%M%S");
    let (stem, extension) = split_extension(name);
    format!("{stem} (conflicted copy {date}){extension}")
}

impl Dav {
    pub async fn upload(&self, file: Arc<dyn Upload>, path: &[String], parent: &str, old: Option<&Entry>) -> Result<Entry> {
        let tag = self.write("PUT", path, old.map(|old| old.etag.as_str()), Some(file), None).await?;
        let saved = self.stat(path, parent).await?;
        if saved.folder || Some(&saved.etag) != tag.as_ref() || old.is_some_and(|old| old.id != saved.id) {
            return fail("Cannot verify uploaded version");
        }
        Ok(saved)
    }

    /// Creates an item. An existing folder is reused, any other name clash is left to the replica,
    /// which renames the local item and tries again.
    pub async fn create(&self, path: &[String], parent: &str, file: Option<Arc<dyn Upload>>) -> Result<Entry> {
        let folder = file.is_none();
        let created = match file {
            Some(file) => self.upload(file, path, parent, None).await,
            None => match self.write("MKCOL", path, None, None, None).await {
                Ok(_) => self.stat(path, parent).await,
                Err(error) => Err(error),
            },
        };
        match created {
            Err(error @ (Error::Conflict(_) | Error::Status(_))) => match self.find(path, parent).await? {
                None => Err(error),
                Some(existing) if folder && existing.folder => Ok(existing),
                Some(existing) => Err(Error::Collision(Box::new(existing))),
            },
            Ok(created) if created.folder != folder => fail("Cannot verify created folder"),
            created => created,
        }
    }

    /// Uploads an edit that was based on the version `base`. If the server has another
    /// version by now, only `choice` decides what happens to either of them.
    pub async fn save(&self, file: Arc<dyn Upload>, server: &Entry, base: &str, choice: Option<Choice>, now: Time) -> Result<SavedEdit> {
        let saved = async {
            let choice = if base == server.etag { Some(Choice::Mine) } else { choice };
            match choice {
                None => Err(Error::EditConflict(Box::new(server.clone()))),
                Some(Choice::Mine) => Ok(SavedEdit {
                    entry: self.upload(file, &server.path, &server.parent, Some(server)).await?, copy: None, fetch: false,
                }),
                Some(Choice::Server) => Ok(SavedEdit { entry: server.clone(), copy: None, fetch: true }),
                Some(Choice::Both) => {
                    let mut path = server.path.clone();
                    *path.last_mut().expect("the root is no file") = copy_name(server.name(), now);
                    let copy = self.upload(file, &path, &server.parent, None).await?;
                    Ok(SavedEdit { entry: server.clone(), copy: Some(copy), fetch: true })
                }
            }
        }.await;
        match saved {
            Err(Error::Conflict(DavConflict::Changed)) => {
                // Someone else saved between the check and the upload.
                match self.find(&server.path, &server.parent).await? {
                    Some(latest) if !latest.folder => Err(Error::EditConflict(Box::new(latest))),
                    _ => Err(Error::Conflict(DavConflict::Changed)),
                }
            }
            saved => saved,
        }
    }

    pub async fn delete(&self, entry: &Entry, version: &Version, recursive: bool) -> Result<()> {
        let reject = |entry: &Entry, reason: &str| Err(Error::RejectedDeletion { entry: Box::new(entry.clone()), reason: reason.into() });
        if entry.id == Entry::ROOT || !entry.matches_metadata(version) || !(entry.folder || entry.matches(version)) {
            return reject(entry, "The requested version is out of date.");
        }
        let mut current = entry.clone();
        let result = async {
            let listing = self.list(&entry.path, &entry.parent, entry.folder).await?;
            if listing[0].id != entry.id || listing[0].folder != entry.folder {
                return reject(entry, "A different item now occupies this path.");
            }
            current = Entry { pinned: entry.pinned, ..listing[0].clone() };
            // Removing the last child changes the parent ETag. Only a fresh
            // empty listing of the same folder can relax that version check.
            let empty = entry.folder && listing.len() == 1;
            if !empty && !(current.etag == entry.etag && entry.matches(version)) {
                return reject(&current, "The remote version changed.");
            }
            if !recursive && entry.folder && !empty { return Err(Error::DirectoryNotEmpty); }
            self.write("DELETE", &entry.path, Some(if entry.folder { "*" } else { &entry.etag }), None, None).await
                .map(|_| ())
        }.await;
        match result {
            Err(Error::Conflict(conflict)) => reject(&current, &conflict.to_string()),
            result => result,
        }
    }
}

