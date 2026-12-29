//! One account as a file system: listings, downloads and uploads around its replica.

use crate::account::{Account, Credentials};
use crate::conflict::Conflict;
use crate::content::{Content, Plan};
use crate::dav::{Dav, Entry, now, transport};
use crate::error::{DavConflict, Error, Result, fail};
use crate::replica::{Job, Next, Node, ROOT, Replica, Tomb, Work, errno, unavailable};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

const POLL: Duration = Duration::from_secs(60);
/// Opening a folder looks for remote changes if the last look is older than this.
const FRESH: Duration = Duration::from_secs(10);
/// Changes that are sent at the same time.
const UPLOADS: usize = 4;

#[derive(Default)]
struct Status {
    events: VecDeque<String>,
    /// The server is unreachable. Nothing runs before then.
    hold: Option<Instant>,
    failures: u32,
    signed_out: bool,
    last_error: Option<String>,
    refreshed: Option<Instant>,
}

pub struct Domain {
    pub account: Account,
    client: Client,
    replica: Mutex<Replica>,
    status: Mutex<Status>,
    secrets: tokio::sync::Mutex<Option<Credentials>>,
    listing: tokio::sync::Mutex<()>,
    refreshing: tokio::sync::Mutex<()>,
    downloads: Semaphore,
    uploads: Notify,
    polls: Notify,
    pins: Notify,
    stop: CancellationToken,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

enum Outcome {
    Saved { entry: Entry, uploaded: bool, fetch: bool },
    /// Deleted on the server, with nothing here to keep.
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueKind { Conflict, SignIn, Other }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue { pub id: String, pub name: String, pub message: String, pub kind: IssueKind }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pending { pub rows: Vec<String>, pub issues: Vec<Issue>, pub more: bool }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalFile { pub path: PathBuf, pub bytes: u64 }

impl LocalFile {
    pub fn name(&self) -> String { self.path.file_name().unwrap_or_default().to_string_lossy().into_owned() }
    pub fn folder(&self) -> String {
        self.path.parent().into_iter().flat_map(Path::components).map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>().join(" / ")
    }
}

const FOLDER_GONE: &str = "Nextcloud does not accept this item in its folder. Move it to another folder.";

impl Domain {
    pub fn open(account: Account) -> Result<Arc<Self>> { Self::with_client(account, transport()) }

    pub fn with_client(account: Account, client: Client) -> Result<Arc<Self>> {
        let replica = Replica::open(&account.file("sqlite")?, &account.file("contents")?)?;
        let events = std::fs::read_to_string(account.file("activity")?).unwrap_or_default().lines().map(String::from).collect();
        Ok(Arc::new(Self {
            account, client, replica: Mutex::new(replica), status: Mutex::new(Status { events, ..Status::default() }),
            secrets: tokio::sync::Mutex::new(None), listing: tokio::sync::Mutex::new(()), refreshing: tokio::sync::Mutex::new(()), downloads: Semaphore::new(8),
            uploads: Notify::new(), polls: Notify::new(), pins: Notify::new(), stop: CancellationToken::new(), tasks: Mutex::default(),
        }))
    }

    /// Starts polling and uploading.
    pub fn start(self: &Arc<Self>) {
        let tasks = [
            tokio::spawn(self.clone().run_uploads()), tokio::spawn(self.clone().run_polls()), tokio::spawn(self.clone().run_pins()),
        ];
        self.tasks.lock().unwrap().extend(tasks);
    }

    /// Lets a running upload finish for a moment. Anything else continues with the next start.
    pub async fn shut_down(&self) {
        self.stop.cancel();
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(8), task).await.is_err() { abort.abort(); }
        }
        if let Err(error) = self.replica().commit() { eprintln!("The sync state was not saved: {error}"); }
    }

    pub fn replica(&self) -> MutexGuard<'_, Replica> { self.replica.lock().unwrap() }
    fn status(&self) -> MutexGuard<'_, Status> { self.status.lock().unwrap() }

    async fn dav(&self) -> Result<Dav> {
        let mut secrets = self.secrets.lock().await;
        if secrets.is_none() { *secrets = Some(self.account.credentials().await?); }
        let secrets = secrets.clone().expect("just loaded");
        Ok(Dav { account: self.account.clone(), secrets, client: self.client.clone() })
    }

    fn log(&self, message: &str) {
        let mut status = self.status();
        status.events.push_front(format!("{}  {message}", chrono::Local::now().format("%-d %b %Y, %H:%M")));
        status.events.truncate(100);
        let text = status.events.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
        let written = self.account.file("activity").and_then(|path| Ok(std::fs::write(path, text)?));
        if let Err(error) = written { eprintln!("Drive activity write failed: {error}"); }
    }

    /// Decides when to try again. None waits for the user.
    fn note_failure(&self, error: &Error) -> Option<Instant> {
        let mut status = self.status();
        match error {
            Error::Network { .. } | Error::ServerUnreachable | Error::Keyring(_) => {
                // Requests that run at the same time fail together.
                if status.hold.is_none_or(|hold| hold <= Instant::now()) {
                    let delay = Duration::from_secs(5 << status.failures.min(4)).min(POLL);
                    status.failures += 1;
                    status.hold = Some(Instant::now() + delay);
                }
                status.hold
            }
            Error::NotAuthenticated(401) => { status.signed_out = true; None }
            Error::Conflict(DavConflict::Locked) => Some(Instant::now() + POLL),
            _ => None,
        }
    }

    fn note_success(&self) {
        let mut status = self.status();
        status.failures = 0;
        status.last_error = None;
        if status.hold.take().is_some() { self.uploads.notify_one(); }
    }

    // MARK: Listings

    fn entry(&self, id: &str) -> Result<Entry> { self.replica().index.lookup(id).cloned() }

    /// Fetches one folder and merges it into the index. The caller applies the changes.
    async fn fetch_listing(&self, id: &str) -> Result<()> {
        let folder = match self.entry(id) {
            Err(_) if id == Entry::ROOT => None,
            folder => Some(folder?),
        };
        let (path, parent) = folder.map_or((Vec::new(), Entry::ROOT.into()), |folder| (folder.path, folder.parent));
        self.replica().begin_listing();
        let listing = self.dav().await?.list(&path, &parent, true).await?;
        if listing[0].id != id || !listing[0].folder { return Err(Error::NoSuchItem); }
        self.replica().merge(listing);
        Ok(())
    }

    pub async fn refresh_folder(&self, id: &str) -> Result<()> { self.fetch_folder(id, None).await }

    /// Lists one folder now, `unless` this node was listed by somebody else in the meantime.
    async fn fetch_folder(&self, id: &str, unless: Option<u64>) -> Result<()> {
        let incomplete = {
            let _guard = self.listing.lock().await;
            if let Some(ino) = unless {
                let replica = self.replica();
                if replica.is_listed(replica.folder(ino)?) { return Ok(()); }
            }
            self.fetch_listing(id).await?;
            let mut replica = self.replica();
            replica.apply(false);
            replica.add_children(id);
            replica.commit()?;
            let index = &replica.index;
            index.has_removed() || index.children(id).any(|child| index.listings.get(&child.id).is_some_and(|etag| *etag != child.etag))
        };
        // Moved or deleted: only the other folders tell. A folder in here may also have been listed before it changed.
        if incomplete { self.refresh().await } else { Ok(()) }
    }

    /// Looks for changes in all folders whose children are known.
    pub async fn refresh(&self) -> Result<()> {
        let _guard = self.refreshing.lock().await;
        let mut seen = HashSet::new();
        let mut next = Some(Entry::ROOT.to_string());
        let mut result = Ok(());
        let mut rounds = 0;
        let mut complete = true;
        while let Some(id) = next {
            {
                let _guard = self.listing.lock().await;
                match self.fetch_listing(&id).await {
                    // Deleted since its parent was listed. The next refresh notices that.
                    Err(Error::NoSuchItem) if id != Entry::ROOT => {}
                    Err(error) => { result = Err(error); break; }
                    Ok(()) => {}
                }
            }
            seen.insert(id);
            let replica = self.replica();
            // Folders near the root first, because an item may have moved into a folder that moved itself.
            next = replica.index.listings.iter().filter(|(id, _)| !seen.contains(*id))
                .filter_map(|(id, etag)| replica.index.items.get(id).filter(|entry| entry.etag != *etag))
                .min_by_key(|entry| entry.path.len()).map(|entry| entry.id.clone());
            // Something changed during the refresh, here or on the server, in a folder that was already seen.
            if next.is_none() && replica.index.is_outdated() {
                rounds += 1;
                if rounds < 4 {
                    seen.clear();
                    next = Some(Entry::ROOT.to_string());
                } else {
                    // What seems to be gone may be in there. The next refresh tells.
                    complete = !replica.index.has_removed();
                }
            }
        }
        let mut replica = self.replica();
        // All at once, so an item that moved between two folders is no deletion.
        replica.apply(complete && result.is_ok());
        replica.commit()?;
        drop(replica);
        if result.is_ok() {
            self.status().refreshed = Some(Instant::now());
            self.pins.notify_one();
        }
        result
    }

    /// Makes the children of a folder known.
    pub async fn ensure_listed(&self, ino: u64) -> Result<()> {
        for attempt in 0..2 {
            let id = {
                let replica = self.replica();
                let node = replica.folder(ino)?;
                if replica.is_listed(node) { return Ok(()); }
                node.remote.clone().expect("a new folder is listed")
            };
            match self.fetch_folder(&id, Some(ino)).await {
                // Moved or deleted on the server.
                Err(Error::NoSuchItem) if attempt == 0 => self.refresh().await?,
                result => return result,
            }
        }
        Ok(())
    }

    /// A program looks at a folder. Remote changes show up soon after.
    pub fn viewed(&self) {
        let status = self.status();
        if status.hold.is_none() && status.refreshed.is_some_and(|time| time.elapsed() > FRESH) { self.polls.notify_one(); }
    }

    async fn run_polls(self: Arc<Self>) {
        loop {
            if !self.status().signed_out {
                match tokio::select! { result = self.refresh() => result, () = self.stop.cancelled() => return } {
                    Ok(()) => self.note_success(),
                    Err(error) => {
                        self.note_failure(&error);
                        let message = error.to_string();
                        let repeated = self.status().last_error.replace(message.clone()).is_some_and(|last| last == message);
                        if !repeated { self.log(&message); }
                    }
                }
                self.free_space();
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                () = self.polls.notified() => {}
                () = self.stop.cancelled() => return,
            }
        }
    }

    /// Looks for remote changes now.
    pub fn signal(&self) { self.polls.notify_one(); }

    /// Tries everything again that failed, with a new sign-in if there is one.
    pub async fn retry(&self) {
        *self.secrets.lock().await = None;
        self.replica().retry();
        {
            let mut status = self.status();
            status.hold = None;
            status.failures = 0;
            status.signed_out = false;
        }
        self.uploads.notify_one();
        self.pins.notify_one();
        self.polls.notify_one();
    }

    // MARK: Downloads

    /// Waits until a part of the file is there.
    pub async fn ensure(self: &Arc<Self>, content: &Arc<Content>, start: u64, end: u64, whole: bool) -> Result<()> {
        loop {
            let mut progress = match content.plan(start, end, whole) {
                Plan::Ready => return Ok(()),
                Plan::Start(id, progress) => {
                    tokio::spawn(self.clone().transfer(content.clone(), id));
                    progress
                }
                Plan::Wait(progress) => progress,
            };
            // Closed means that the transfer is over. The next plan shows whether it was enough.
            if progress.changed().await.is_ok() && let Some(error) = progress.borrow().clone() { return Err(error); }
        }
    }

    async fn transfer(self: Arc<Self>, content: Arc<Content>, id: u64) {
        let _permit = self.downloads.acquire().await;
        let mut tries = 0;
        let mut error = None;
        while let Some((start, end)) = content.remaining(id) {
            let result: Result<()> = async {
                let entry = self.entry(&content.remote)?;
                if entry.etag != content.etag { return Err(Error::VersionNoLongerAvailable); }
                let mut download = self.dav().await?.stream(&entry, start, end).await?;
                while let Some((offset, chunk)) = download.next().await? {
                    tries = 0;
                    if !content.store(id, offset, &chunk)? || content.remaining(id).is_none() { break; }
                }
                Ok(())
            }.await;
            match result {
                Ok(()) => {}
                // It may just have been moved by an own upload.
                Err(Error::Network { offline: false, .. } | Error::ServerUnreachable | Error::NoSuchItem) if tries < 3 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(200 << tries)).await;
                }
                Err(failure) => { error = Some(failure); break; }
            }
        }
        if matches!(error, Some(Error::NotAuthenticated(401))) { self.status().signed_out = true; }
        let failed = error.is_some();
        match content.finish(id, error) {
            Ok(true) => {
                let name = {
                    let mut replica = self.replica();
                    replica.completed(&content);
                    if let Err(error) = replica.commit() { eprintln!("The sync state was not saved: {error}"); }
                    replica.node(content.ino).map(|node| node.name.clone())
                };
                if let Ok(name) = name { self.log(&format!("Finished · Download {name}")); }
            }
            Ok(false) => {}
            Err(error) if !failed => eprintln!("A download was not saved: {error}"),
            Err(_) => {}
        }
    }

    pub async fn read(self: &Arc<Self>, content: &Arc<Content>, offset: u64, size: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(size as u64).min(content.len());
        if !content.is_complete() && offset < end {
            if let Some(id) = content.read_ahead(offset, end) { tokio::spawn(self.clone().transfer(content.clone(), id)); }
            self.ensure(content, offset, end, false).await?;
        }
        content.read_at(offset, size)
    }

    /// Opens a file. Waits for its first bytes, so that an unavailable file is an error right here.
    pub async fn open_file(self: &Arc<Self>, ino: u64, writes: bool, truncate: bool) -> Result<Arc<Content>> {
        let (content, name) = {
            let mut replica = self.replica();
            let content = replica.content(ino)?;
            replica.opened(ino, writes);
            (content, replica.node(ino)?.name.clone())
        };
        if truncate {
            let result = self.truncate_content(ino, &content, 0);
            if let Err(error) = result { self.close_file(ino, writes); return Err(error); }
        }
        if content.is_complete() { return Ok(content); }
        if content.stored() == 0 && !content.is_downloading() { self.log(&format!("Started · Download {name}")); }
        let result = self.ensure(&content, 0, 1, false).await;
        let Err(error) = result else { return Ok(content) };
        self.close_file(ino, writes);
        self.log(&format!("Download {name} · {error}"));
        if !matches!(error, Error::VersionNoLongerAvailable | Error::NoSuchItem) { return Err(error); }
        // Changed on the server since the last look. The new version is a new file, which the kernel finds by name.
        let parent = self.entry(&content.remote).map(|entry| entry.parent).unwrap_or(Entry::ROOT.into());
        self.refresh_folder(&parent).await?;
        if self.replica().node(ino).is_ok_and(|node| node.etag == content.etag) { return Err(error); }
        Err(errno(libc::ESTALE))
    }

    pub fn close_file(&self, ino: u64, writes: bool) {
        let mut replica = self.replica();
        replica.closed(ino, writes);
        if let Err(error) = replica.commit() { eprintln!("The sync state was not saved: {error}"); }
        drop(replica);
        if writes { self.uploads.notify_one(); }
    }

    fn truncate_content(&self, ino: u64, content: &Content, size: u64) -> Result<()> {
        let mut replica = self.replica();
        // A copy with missing parts must not count as changed before it is empty: a crash would upload the gaps.
        let partial = !content.is_complete();
        if partial { content.truncate(size)?; }
        // Remembered as changed before anything changes, and in one step with it for a running upload.
        if replica.edited(ino) { replica.commit()?; }
        if partial { Ok(()) } else { content.truncate(size) }
    }

    pub async fn truncate(self: &Arc<Self>, ino: u64, size: u64) -> Result<()> {
        let content = {
            let mut replica = self.replica();
            let content = replica.content(ino)?;
            replica.opened(ino, true);
            content
        };
        let result = async {
            if size > 0 { self.ensure(&content, 0, u64::MAX, true).await?; }
            self.truncate_content(ino, &content, size)
        }.await;
        self.close_file(ino, true);
        result
    }

    pub fn write_local(&self, ino: u64, content: &Content, offset: u64, data: &[u8]) -> Result<()> {
        let mut replica = self.replica();
        if replica.edited(ino) { replica.commit()?; }
        content.write_at(offset, data)
    }

    /// Needs the whole file, because Nextcloud only takes whole files.
    pub async fn write(self: &Arc<Self>, ino: u64, content: &Arc<Content>, offset: u64, data: &[u8]) -> Result<()> {
        self.ensure(content, 0, u64::MAX, true).await?;
        self.write_local(ino, content, offset, data)
    }

    /// Call after a change of names.
    pub fn changed(&self) { self.uploads.notify_one(); }

    // MARK: Uploads

    async fn run_uploads(self: Arc<Self>) {
        let mut running = tokio::task::JoinSet::new();
        while !self.stop.is_cancelled() {
            let (hold, signed_out) = {
                let status = self.status();
                (status.hold.filter(|hold| *hold > Instant::now()), status.signed_out)
            };
            let next = match hold {
                _ if signed_out || running.len() >= UPLOADS => Next::Idle,
                Some(hold) => Next::At(hold),
                None => {
                    let mut replica = self.replica();
                    let next = replica.next(Instant::now());
                    if let Next::Run(work) = &next { replica.begin(work); }
                    next
                }
            };
            let wait = match next {
                Next::Run(work) => { running.spawn(self.clone().perform(work)); continue; }
                Next::At(time) => time,
                Next::Idle => Instant::now() + Duration::from_secs(3600),
            };
            tokio::select! {
                () = tokio::time::sleep_until(wait.into()) => {}
                () = self.uploads.notified() => {}
                Some(_) = running.join_next() => {}
                () = self.stop.cancelled() => {}
            }
        }
        while running.join_next().await.is_some() {}
    }

    async fn perform(self: Arc<Self>, work: Work) {
        let label = match &work {
            Work::Delete(_, tomb) => format!("Delete {}", tomb.version.name),
            Work::Change(job) if job.remote.is_none() => format!("Create {}", job.name),
            Work::Change(job) | Work::Detour(job) => format!("Change {}", job.name),
        };
        self.log(&format!("Started · {label}"));
        let error = match work {
            Work::Delete(id, tomb) => {
                let mut result = self.delete(&id, &tomb).await;
                for _ in 0..2 {
                    if result != Err(Error::NoSuchItem) { break; }
                    // Deleted, or moved since the last refresh, maybe together with its folder.
                    result = match self.refresh().await { Ok(()) => self.delete(&id, &tomb).await, error => error };
                    if self.entry(&id).is_err() { break; }
                }
                if result == Err(Error::NoSuchItem) && self.replica().index.is_missing(&id) { result = Err(Error::Interrupted); }
                let error = result.clone().err().filter(|error| *error != Error::NoSuchItem);
                let retry = error.as_ref().and_then(|error| self.note_failure(error));
                if error.is_none() { self.account.remove_conflict(&id); }
                self.replica().finish_deletion(&id, result, retry);
                error
            }
            Work::Change(job) => {
                let error = self.finish(&job, self.change(&job).await);
                if job.folder && job.remote.is_none() && error.is_none() {
                    // From now on, changes in there are noticed. It may also have existed before.
                    let id = self.replica().node(job.ino).ok().and_then(|node| node.remote.clone());
                    if let Some(id) = id { let _ = self.refresh_folder(&id).await; }
                }
                error
            }
            Work::Detour(job) => {
                // A folder that was changed by another client is no reason to give up.
                let result = self.detour(&job).await.map_err(|error| if error == Error::NoSuchItem { Error::Interrupted } else { error });
                self.finish(&job, result)
            }
        };
        if let Err(error) = self.replica().commit() { eprintln!("The sync state was not saved: {error}"); }
        match error {
            None => { self.note_success(); self.log(&format!("Finished · {label}")); }
            // It starts again in a moment.
            Some(Error::Interrupted) => {}
            Some(error) => self.log(&format!("{label} · {error}")),
        }
    }

    async fn delete(&self, id: &str, tomb: &Tomb) -> Result<()> {
        let entry = self.entry(id)?;
        self.dav().await?.delete(&entry, &tomb.version, false).await
    }

    fn finish(&self, job: &Job, result: Result<Outcome>) -> Option<Error> {
        match result {
            Ok(Outcome::Saved { entry, uploaded, fetch }) => {
                if let Some(id) = &job.remote && job.dirty { self.account.remove_conflict(id); }
                self.replica().finish(job, entry, uploaded, fetch);
                None
            }
            Ok(Outcome::Gone) => { self.replica().finish_gone(job); None }
            Err(error) => {
                // The upload stopped itself because a program wrote to the file.
                let changed = job.content.as_ref().is_some_and(|content| content.generation() != job.generation);
                let error = if changed && !matches!(error, Error::Collision(_)) { Error::Interrupted } else { error };
                let retry = self.note_failure(&error);
                self.replica().finish_error(job, error.clone(), retry);
                Some(error)
            }
        }
    }

    /// The item as it is on the server now, or none if it was deleted there.
    async fn current(&self, id: &str, dav: &Dav) -> Result<Option<Entry>> {
        for attempt in 0..3 {
            // It may have been moved by another client since the last refresh.
            if attempt > 0 { self.refresh().await?; }
            let Ok(known) = self.entry(id) else { continue };
            if let Some(found) = dav.find(&known.path, &known.parent).await?.filter(|found| found.id == id) { return Ok(Some(found)); }
        }
        // The last refresh was not able to tell.
        if self.replica().index.is_missing(id) { return Err(Error::Interrupted); }
        Ok(None)
    }

    async fn change(&self, job: &Job) -> Result<Outcome> {
        for attempt in 0..2 {
            let result = self.try_change(job).await;
            // The answer to a change inside a folder that does not exist.
            if !matches!(result, Err(Error::NoSuchItem | Error::Conflict(DavConflict::Conflict))) { return result; }
            self.refresh().await?;
            let replica = self.replica();
            let parent = replica.node(job.ino).and_then(|node| replica.node(node.parent)).ok().and_then(|parent| parent.remote.as_ref());
            // The folder is created again first, or the item goes to the folder that replaced it.
            if parent != Some(&job.parent) { return Err(Error::Interrupted); }
            // Moved by another client: the refresh found its new place.
            if attempt == 1 || replica.index.lookup(&job.parent).is_err() { break; }
        }
        fail(FOLDER_GONE)
    }

    async fn try_change(&self, job: &Job) -> Result<Outcome> {
        let dav = self.dav().await?;
        let upload = || job.content.as_ref().map(|content| content.upload(job.generation));
        let Some(id) = &job.remote else {
            let parent = self.entry(&job.parent)?;
            let path = [parent.path.as_slice(), std::slice::from_ref(&job.name)].concat();
            let entry = match dav.create(&path, &parent.id, upload()).await {
                // An earlier upload arrived, but its confirmation did not.
                Err(Error::Collision(existing)) if self.has_same_contents(&dav, &existing, job).await => *existing,
                entry => entry?,
            };
            return Ok(Outcome::Saved { entry, uploaded: !job.folder, fetch: false });
        };
        if job.dirty { return self.save_edit(id, job, &dav).await; }
        let Some(entry) = self.current(id, &dav).await? else { return Ok(Outcome::Gone) };
        let entry = self.rename(entry, job, &dav).await?;
        Ok(Outcome::Saved { entry, uploaded: false, fetch: false })
    }

    /// Applies only what changed here, so a rename here and a move elsewhere both survive.
    async fn rename(&self, entry: Entry, job: &Job, dav: &Dav) -> Result<Entry> {
        let parent = self.entry(if job.reparented { &job.parent } else { &entry.parent })?;
        let name = if job.renamed { job.name.clone() } else { entry.name().into() };
        let path = [parent.path.as_slice(), &[name]].concat();
        if path == entry.path { return Ok(entry); }
        match dav.move_item(&entry, &path, &parent.id).await {
            Err(Error::Conflict(DavConflict::Changed)) => match dav.find(&path, &parent.id).await? {
                Some(existing) if existing.id != entry.id => Err(Error::Collision(Box::new(existing))),
                _ => Err(Error::Conflict(DavConflict::Changed)),
            },
            moved => moved,
        }
    }

    async fn save_edit(&self, id: &str, job: &Job, dav: &Dav) -> Result<Outcome> {
        let Some(content) = &job.content else { return fail("No upload data") };
        let upload = || content.upload(job.generation);
        let found = self.current(id, dav).await?;
        let known = found.is_some();
        let mut server = match found {
            Some(server) => server,
            None => {
                // Deleted on Nextcloud, or replaced by a new file with the same name.
                let parent = self.entry(&job.parent)?;
                let path = [parent.path.as_slice(), std::slice::from_ref(&job.name)].concat();
                match dav.find(&path, &parent.id).await? {
                    None => {
                        let entry = dav.upload(upload(), &path, &parent.id, None).await?;
                        self.forget(id);
                        return Ok(Outcome::Saved { entry, uploaded: true, fetch: false });
                    }
                    Some(server) if server.folder => {
                        return fail("A folder on Nextcloud now has the name of this file. Rename the file.");
                    }
                    Some(server) => server,
                }
            }
        };
        // Rename first. If it fails after an upload, a retry would conflict with that upload.
        if known {
            server = self.rename(server, job, dav).await?;
            self.replica().rebase(job.ino, server.clone());
        }
        let (modified, size) = (Some(job.modified), Some(job.size));
        let choice = self.account.conflict(id).and_then(|conflict| conflict.choice(&server.etag, modified, size));
        match dav.save(upload(), &server, &job.etag, choice, now()).await {
            Ok(saved) => {
                if let Some(copy) = saved.copy { self.replica().record(copy); }
                if !known { self.forget(id); }
                Ok(Outcome::Saved { entry: saved.entry, uploaded: !saved.fetch, fetch: saved.fetch })
            }
            Err(Error::EditConflict(server)) => {
                // Both sides made the same change, or the confirmation of an upload got lost.
                if self.has_same_contents(dav, &server, job).await {
                    if !known { self.forget(id); }
                    return Ok(Outcome::Saved { entry: *server, uploaded: true, fetch: false });
                }
                self.account.store_conflict(&Conflict {
                    id: id.into(), path: server.path.clone(), server_tag: server.etag.clone(), server_modified: server.modified,
                    server_size: server.size, local_modified: modified, local_size: size, choice: None,
                })?;
                Err(Error::EditConflict(server))
            }
            Err(error) => Err(error),
        }
    }

    fn forget(&self, id: &str) {
        self.replica().forget(id);
        self.account.remove_conflict(id);
    }

    async fn has_same_contents(&self, dav: &Dav, server: &Entry, job: &Job) -> bool {
        let Some(content) = &job.content else { return false };
        if server.folder || server.size != Some(job.size) || job.size > 256 << 20 { return false; }
        if job.size == 0 { return true; }
        let Ok(mut download) = dav.stream(server, 0, job.size).await else { return false };
        loop {
            match download.next().await {
                Ok(Some((offset, chunk))) => {
                    if content.read_at(offset, chunk.len()).ok().as_deref() != Some(&chunk[..]) { return false; }
                }
                Ok(None) => return content.generation() == job.generation,
                Err(_) => return false,
            }
        }
    }

    /// Frees a name that another item is waiting for. The next step moves this item on.
    async fn detour(&self, job: &Job) -> Result<Outcome> {
        let dav = self.dav().await?;
        let id = job.remote.as_deref().ok_or(Error::NoSuchItem)?;
        let Some(entry) = self.current(id, &dav).await? else { return Ok(Outcome::Gone) };
        let parent = self.entry(&job.parent)?;
        let path = [parent.path.as_slice(), &[format!(".{}.{}", entry.name(), uuid::Uuid::new_v4().simple())]].concat();
        let entry = dav.move_item(&entry, &path, &parent.id).await?;
        Ok(Outcome::Saved { entry, uploaded: false, fetch: false })
    }

    // MARK: Keeping and removing downloads

    pub fn pin(&self, ino: u64, enabled: bool) -> Result<()> {
        let mut replica = self.replica();
        let Some(id) = replica.node(ino)?.remote.clone() else { return fail("This item is not uploaded yet. Try again in a moment.") };
        replica.index.pin(&id, enabled)?;
        replica.apply(false);
        replica.commit()?;
        self.pins.notify_one();
        Ok(())
    }

    async fn run_pins(self: Arc<Self>) {
        loop {
            tokio::select! { () = self.pins.notified() => {} () = self.stop.cancelled() => return }
            tokio::select! { () = self.download_pinned() => {} () = self.stop.cancelled() => return }
        }
    }

    async fn download_pinned(self: &Arc<Self>) {
        let mut next: Vec<u64> = {
            let replica = self.replica();
            replica.index.items.values().filter(|entry| entry.pinned).filter_map(|entry| replica.by_remote(&entry.id)).map(|node| node.ino).collect()
        };
        let mut seen = HashSet::new();
        while let Some(ino) = next.pop() {
            if !seen.insert(ino) { continue; }
            let Some(node) = self.replica().nodes.get(&ino).cloned() else { continue };
            let result = if node.folder {
                let result = self.ensure_listed(ino).await;
                next.extend(self.replica().children(ino).map(|child| child.ino));
                result
            } else {
                if node.dirty || node.gone || node.download_fault.is_some() { continue; }
                let content = match self.replica().content(ino) { Ok(content) => content, Err(_) => continue };
                if content.is_complete() { continue; }
                self.log(&format!("Started · Download {}", node.name));
                self.ensure(&content, 0, u64::MAX, true).await
            };
            match result {
                Ok(()) => {}
                // The next refresh starts this again.
                Err(Error::Network { .. } | Error::ServerUnreachable | Error::Keyring(_) | Error::NotAuthenticated(401)) => return,
                Err(Error::VersionNoLongerAvailable | Error::NoSuchItem) => self.signal(),
                Err(error) => {
                    self.log(&format!("Download {} · {error}", node.name));
                    if let Some(node) = self.replica().nodes.get_mut(&ino) { node.download_fault = Some(error); }
                }
            }
        }
    }

    /// Removes the downloads of a file or folder and returns how many.
    pub fn evict(&self, ino: u64) -> Result<usize> {
        let mut replica = self.replica();
        if replica.is_kept(ino) { return fail("This item is always kept offline. Allow automatic removal first."); }
        let count = replica.subtree(ino).into_iter().filter(|ino| replica.evict(*ino)).count();
        replica.commit()?;
        Ok(count)
    }

    /// Removes the downloads that were not used for the longest time when the disk is almost full.
    fn free_space(&self) {
        let Ok(path) = self.account.file("contents") else { return };
        let Some((free, total)) = disk_space(&path) else { return };
        let wanted = (total / 20).min(5 << 30);
        if free >= wanted { return; }
        let mut missing = wanted - free;
        let mut replica = self.replica();
        let mut files: Vec<(i64, u64, u64)> = replica.nodes.values().filter(|node| replica.can_evict(node)).filter_map(|node| {
            let content = node.content.as_ref()?;
            Some((content.used.load(std::sync::atomic::Ordering::Relaxed), node.ino, content.stored()))
        }).collect();
        files.sort();
        for (_, ino, bytes) in files {
            if missing == 0 { break; }
            if replica.evict(ino) { missing = missing.saturating_sub(bytes); }
        }
        if let Err(error) = replica.commit() { eprintln!("The sync state was not saved: {error}"); }
    }

    // MARK: Status

    pub fn pending(&self) -> Pending {
        const LIMIT: usize = 200;
        let mut pending = Pending::default();
        if self.status().signed_out {
            pending.issues.push(Issue {
                id: String::new(), name: self.account.name.clone(), message: Error::NotAuthenticated(401).to_string(), kind: IssueKind::SignIn,
            });
        }
        let replica = self.replica();
        let mut issue = |id: &str, name: &str, error: &Error| pending.issues.push(Issue {
            id: id.into(), name: name.into(), message: error.to_string(),
            kind: match error {
                Error::NotAuthenticated(401) => IssueKind::SignIn,
                Error::EditConflict(_) => IssueKind::Conflict,
                _ => IssueKind::Other,
            },
        });
        let mut rows = Vec::new();
        for (id, tomb) in &replica.tombs {
            match &tomb.fault {
                Some(fault) => issue(id, &tomb.version.name, &fault.error),
                None => rows.push(format!("{} · Deleting", tomb.version.name)),
            }
        }
        let downloading = |node: &Node| node.content.as_ref().is_some_and(|content| content.is_downloading());
        for node in replica.nodes.values() {
            let id = || node.remote.clone().unwrap_or_else(|| format!("local-{}", node.ino));
            if let Some(fault) = &node.fault { issue(&id(), &node.name, &fault.error); }
            else if let Some(error) = &node.download_fault { issue(&id(), &node.name, error); }
            else if downloading(node) { rows.push(format!("{} · Downloading", node.name)); }
            else if node.busy { rows.push(format!("{} · Uploading", node.name)); }
            else if replica.is_pending(node.ino) { rows.push(format!("{} · Pending", node.name)); }
        }
        rows.sort();
        pending.issues.sort_by(|a, b| a.name.cmp(&b.name));
        pending.more = rows.len() > LIMIT || pending.issues.len() > LIMIT;
        rows.truncate(LIMIT);
        pending.issues.truncate(LIMIT);
        pending.rows = rows;
        pending
    }

    /// Everything that takes up space here, largest first.
    pub fn local_files(&self) -> Vec<LocalFile> {
        let replica = self.replica();
        let mut files: Vec<_> = replica.nodes.values().filter_map(|node| {
            let bytes = node.content.as_ref()?.stored();
            (bytes > 0).then(|| LocalFile { path: replica.path(node.ino), bytes })
        }).collect();
        files.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        files
    }

    pub fn find(&self, path: &Path) -> Result<u64> {
        let replica = self.replica();
        let mut ino = ROOT;
        for part in path.components() {
            let Some(name) = part.as_os_str().to_str() else { return unavailable() };
            match replica.child(ino, name) { Some(node) => ino = node.ino, None => return unavailable() }
        }
        Ok(ino)
    }

    /// Moves everything that is completely here into a normal folder, before the account is removed.
    /// Returns the folder, or none if there was nothing. Call after `shut_down`.
    pub fn preserve(&self, target: &Path) -> Result<Option<PathBuf>> {
        let replica = self.replica();
        let files: HashMap<PathBuf, Arc<Content>> = replica.nodes.values().filter_map(|node| {
            let content = node.content.clone()?;
            content.is_complete().then(|| (replica.path(node.ino), content))
        }).collect();
        if files.is_empty() { return Ok(None); }
        let mut folder = target.to_path_buf();
        for number in 2.. {
            if !folder.exists() { break; }
            folder = target.with_file_name(format!("{} {number}", target.file_name().unwrap_or_default().to_string_lossy()));
        }
        for (path, content) in files {
            let path = folder.join(path);
            if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
            // Copied, so that nothing is lost if this fails halfway.
            std::fs::copy(content.path(), &path)?;
        }
        Ok(Some(folder))
    }
}

/// Free and total bytes for this user.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: both pointers are valid, and `info` is only read after success.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 { return None; }
        info.assume_init()
    };
    Some((info.f_bavail * info.f_frsize, info.f_blocks * info.f_frsize))
}
