//! The photo sync of one account: its choices, its state and the running task.

use super::engine::{Progress, SyncEngine, SyncEvent, SyncFailure};
use super::history::{PhotoHistory, Settings};
use super::index::SyncIndex;
use super::library::{PhotoLibrary, default_folder};
use super::rebuild::{RebuildResult, SyncRebuild};
use super::{PhotoCounts, PhotoFilter};
use crate::account::{Account, data_directory};
use crate::dav::{Dav, Time, now, valid_name};
use crate::error::{Error, Result, fail};
use crate::ipc::{self, Call};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const INTERVAL: Duration = Duration::from_secs(900);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PhotoState {
    pub automatic: bool,
    pub folder: Option<String>,
    /// The pictures folder on this computer.
    pub source: PathBuf,
    pub running: bool,
    /// Whether the user started this sync by hand.
    pub manual: bool,
    pub rebuilding: bool,
    pub stopping: bool,
    pub rebuild_result: Option<RebuildResult>,
    /// Changes when the index was replaced, so that shown counts are out of date.
    pub revision: usize,
    pub operation: String,
    pub progress: Option<f64>,
    pub counts: Option<PhotoCounts>,
    /// Whether `counts` comes from the current run rather than an earlier preview.
    pub counted: bool,
    pub filter: PhotoFilter,
    pub converts_heic: bool,
    pub completed: usize,
    pub failures: Vec<SyncFailure>,
    pub problem: Option<String>,
    pub last_sync: Option<Time>,
}

impl PhotoState {
    pub fn error_count(&self) -> usize { self.failures.len() + usize::from(self.problem.is_some()) }
}

#[derive(Default)]
struct Control { stop: CancellationToken, task: Option<JoinHandle<()>>, timer: Option<JoinHandle<()>>, removed: bool }

impl Control {
    fn cancel_timer(&mut self) { if let Some(timer) = self.timer.take() { timer.abort(); } }
}

pub struct PhotoBackup {
    pub account: Account,
    history: PhotoHistory,
    state: watch::Sender<PhotoState>,
    control: Mutex<Control>,
    runtime: Handle,
    this: Weak<Self>,
}

impl PhotoBackup {
    pub fn new(account: &Account, settings: &Arc<Settings>, runtime: Handle) -> Arc<Self> {
        let history = PhotoHistory::new(account, settings);
        let key = history.key();
        let mut state = PhotoState {
            converts_heic: settings.flag(&format!("{key}.jpeg")),
            source: settings.get(&format!("{key}.source")).unwrap_or_else(default_folder),
            folder: settings.get(&format!("{key}.folder")),
            ..PhotoState::default()
        };
        if settings.has(&format!("{key}.filter")) {
            match settings.get(&format!("{key}.filter")) {
                Some(filter) => state.filter = filter,
                None => {
                    state.problem = Some("Could not load photo filters. Review the selection before syncing.".into());
                    let _ = settings.set(&key, false);
                }
            }
        }
        if state.folder.is_some() {
            state.automatic = settings.flag(&key);
            state.last_sync = history.last_sync();
        }
        Arc::new_cyclic(|this| Self {
            account: account.clone(), history, state: watch::Sender::new(state), control: Mutex::default(), runtime, this: this.clone(),
        })
    }

    pub fn state(&self) -> PhotoState { self.state.borrow().clone() }
    pub fn changes(&self) -> watch::Receiver<PhotoState> { self.state.subscribe() }
    pub fn key(&self) -> String { self.history.key() }

    /// Held for every change that depends on whether a sync runs.
    fn control(&self) -> MutexGuard<'_, Control> { self.control.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) }
    fn change(&self, change: impl FnOnce(&mut PhotoState)) { self.state.send_modify(change); }
    fn save(&self, suffix: &str, value: impl serde::Serialize) -> Result<()> {
        self.history.settings.set(&format!("{}{suffix}", self.key()), value)
    }

    fn idle(&self) -> Result<MutexGuard<'_, Control>> {
        let control = self.control();
        if self.state.borrow().running { return fail("Stop the photo sync first."); }
        Ok(control)
    }

    /// Applies to photos that are not backed up yet.
    pub fn set_converts_heic(&self, enabled: bool) -> Result<()> {
        let _control = self.idle()?;
        self.save(".jpeg", enabled)?;
        self.change(|state| state.converts_heic = enabled);
        Ok(())
    }

    pub fn update_filter(&self, filter: PhotoFilter) -> Result<()> {
        let _control = self.idle()?;
        if filter == self.state.borrow().filter && self.state.borrow().problem.is_none() { return Ok(()); }
        self.save(".filter", &filter)?;
        self.change(|state| { state.filter = filter; state.counts = None; state.failures.clear(); state.problem = None; });
        Ok(())
    }

    /// Another pictures folder. The history stays, because photos are recognized by their contents.
    pub fn choose_source(&self, source: PathBuf) -> Result<()> {
        let _control = self.idle()?;
        if source == self.state.borrow().source { return Ok(()); }
        let filter = PhotoFilter { albums: Default::default(), ..self.state.borrow().filter.clone() };
        self.save(".filter", &filter)?;
        self.save(".source", &source)?;
        self.change(|state| {
            state.source = source; state.filter = filter; state.counts = None; state.failures.clear(); state.problem = None;
        });
        Ok(())
    }

    pub fn library(&self, filter: PhotoFilter, progress: Option<Progress>) -> Result<PhotoLibrary> {
        PhotoLibrary::new(self.state.borrow().source.clone(), filter, progress)
    }

    fn reading(&self) -> Option<Progress> {
        let this = self.this.clone();
        Some(Arc::new(move |fraction| {
            if let Some(this) = this.upgrade() { this.report("Reading new photos and videos…".into(), Some(fraction)); }
        }))
    }

    /// Counts what the next sync would upload.
    pub async fn preview(&self, progress: Progress) -> Result<()> {
        use super::engine::AssetSource;
        let before = self.state();
        if before.running { return Ok(()); }
        let (ids, _) = self.library(before.filter.clone(), Some(progress))?.asset_ids().await?;
        let path = self.history.database()?;
        let indexed = if path.exists() { SyncIndex::open(&path)?.synced_ids()? } else { Default::default() };
        let _control = self.control();
        self.state.send_if_modified(|state| {
            let current = !state.running && state.filter == before.filter && state.source == before.source && state.revision == before.revision;
            if current { state.counts = Some(PhotoCounts::new(&ids, &indexed)); }
            current
        });
        Ok(())
    }

    fn reset_history(&self) -> Result<()> {
        SyncIndex::clear_history(&self.history.database()?)?;
        self.history.settings.remove(&format!("{}.last", self.key()))?;
        self.change(|state| {
            state.last_sync = None;
            state.rebuild_result = None;
            state.revision += 1;
            state.counts = None;
            state.problem = None;
            state.failures.clear();
        });
        Ok(())
    }

    /// Forgets which photos are backed up. Destination, filters and all files stay.
    pub fn reset(&self) -> Result<()> {
        let mut control = self.idle()?;
        self.turn_off(&mut control)?;
        self.reset_history()
    }

    pub fn choose_folder(&self, path: &[String]) -> Result<()> {
        let mut control = self.idle()?;
        if !path.iter().all(|name| valid_name(name)) { return fail("Cannot change the destination now."); }
        let destination = path.join("/");
        if self.state.borrow().folder.as_ref() == Some(&destination) { return Ok(()); }
        self.turn_off(&mut control)?;
        self.reset_history()?;
        self.save(".folder", &destination)?;
        self.change(|state| state.folder = Some(destination));
        Ok(())
    }

    fn turn_off(&self, control: &mut Control) -> Result<()> {
        control.cancel_timer();
        self.change(|state| state.automatic = false);
        self.save("", false)
    }

    pub fn set_automatic(&self, enabled: bool) -> Result<()> {
        let mut control = self.control();
        if !enabled {
            let saved = self.turn_off(&mut control);
            self.request_stop(&control);
            return saved;
        }
        if self.state.borrow().folder.is_none() || control.removed { return Ok(()); }
        self.save("", true)?;
        control.cancel_timer();
        self.change(|state| state.automatic = true);
        self.launch(&mut control, false);
        Ok(())
    }

    /// Continues automatic syncing after the app was started.
    pub fn resume(&self) {
        if self.state.borrow().automatic { self.start(false); }
    }

    pub fn start(&self, manual: bool) { self.launch(&mut self.control(), manual); }

    pub fn stop(&self) { self.request_stop(&self.control()); }

    fn request_stop(&self, control: &Control) {
        if !self.state.borrow().running { return; }
        self.change(|state| state.stopping = true);
        control.stop.cancel();
    }

    /// Stops for good, before the account is removed.
    pub async fn disconnect(&self) -> Result<()> {
        let result = self.set_automatic(false);
        let task = { let mut control = self.control(); control.removed = true; control.task.take() };
        if let Some(task) = task { let _ = task.await; }
        result
    }

    fn report(&self, operation: String, progress: Option<f64>) {
        self.state.send_if_modified(|state| {
            // Redrawing for every sent block would only cost time.
            let step = |progress: Option<f64>| progress.map(|progress| (progress * 200.0) as i64);
            if !state.running || (state.operation == operation && step(state.progress) == step(progress)) { return false; }
            state.operation = operation;
            state.progress = progress;
            true
        });
    }

    fn launch(&self, control: &mut Control, manual: bool) {
        let Some(folder) = self.begin(control, |state| {
            state.manual = manual;
            state.operation = "Checking Nextcloud and photos…".into();
            state.completed = 0;
            state.counted = false;
        }) else { return };
        let Some(this) = self.this.upgrade() else { return };
        let stop = control.stop.clone();
        control.task = Some(self.runtime.spawn(async move {
            let result = tokio::select! { biased; () = stop.cancelled() => Err(Error::Cancelled), result = this.sync(&folder) => result };
            let mut problem = None;
            match result {
                Ok(()) if this.state.borrow().failures.is_empty() => {
                    let date = now();
                    if let Err(error) = this.save(".last", date) { problem = Some(error.to_string()); }
                    this.change(|state| state.last_sync = Some(date));
                }
                Ok(()) | Err(Error::Cancelled) => {}
                Err(error) => problem = Some(error.to_string()),
            }
            // Shows the new files right away. Without the background process there is nothing to show them.
            if this.state.borrow().completed > 0 { let _ = ipc::call(&Call::Refresh { id: this.account.id.clone() }).await; }
            this.end(problem, |_| {});
        }));
    }

    async fn sync(&self, folder: &str) -> Result<()> {
        let before = self.state();
        let source = self.library(before.filter, self.reading())?;
        let remote = Dav::new(self.account.clone(), self.account.credentials().await?);
        let index = SyncIndex::open(&self.history.database()?)?;
        let this = self.this.clone();
        SyncEngine {
            source: &source, remote: &remote, index: &index, folder,
            temporary: data_directory()?.join(format!("{}.tmp", self.key())),
            converts_heic: before.converts_heic,
            on_event: Arc::new(move |event| if let Some(this) = this.upgrade() { this.handle(event) }),
        }.run().await
    }

    pub fn rebuild(&self) {
        let mut control = self.control();
        let Some(folder) = self.begin(&mut control, |state| {
            state.manual = true;
            state.rebuilding = true;
            state.rebuild_result = None;
            state.operation = "Comparing photos with Nextcloud…".into();
        }) else { return };
        let Some(this) = self.this.upgrade() else { return };
        let stop = control.stop.clone();
        control.task = Some(self.runtime.spawn(async move {
            let work = async {
                let source = this.library(PhotoFilter::default(), this.reading())?;
                let remote = Dav::new(this.account.clone(), this.account.credentials().await?);
                let index = SyncIndex::open(&this.history.database()?)?;
                let weak = this.this.clone();
                SyncRebuild { source: &source, remote: &remote, index: &index, folder: &folder }.run(Arc::new(move |fraction| {
                    if let Some(this) = weak.upgrade() { this.report("Comparing photos with Nextcloud…".into(), Some(fraction)); }
                })).await
            };
            let result = tokio::select! { biased; () = stop.cancelled() => Err(Error::Cancelled), result = work => result };
            let (found, problem) = match result {
                Ok(result) => (Some(result), None),
                Err(Error::Cancelled) => (None, None),
                Err(error) => (None, Some(error.to_string())),
            };
            this.end(problem, |state| { state.rebuild_result = found; state.revision += 1; state.counts = None; });
        }));
    }

    /// Returns the destination if a new run may start.
    fn begin(&self, control: &mut Control, change: impl FnOnce(&mut PhotoState)) -> Option<String> {
        if control.removed || self.state.borrow().running { return None; }
        let folder = self.state.borrow().folder.clone()?;
        control.cancel_timer();
        control.stop = CancellationToken::new();
        self.change(|state| {
            state.running = true;
            state.progress = None;
            state.problem = None;
            state.failures.clear();
            change(state);
        });
        Some(folder)
    }

    fn end(&self, problem: Option<String>, change: impl FnOnce(&mut PhotoState)) {
        let mut control = self.control();
        self.change(|state| {
            state.running = false;
            state.manual = false;
            state.rebuilding = false;
            state.stopping = false;
            state.progress = None;
            state.problem = problem;
            change(state);
        });
        if !self.state.borrow().automatic || control.removed { return; }
        let this = self.this.clone();
        control.timer = Some(self.runtime.spawn(async move {
            tokio::time::sleep(INTERVAL).await;
            // Starting cancels this very timer, which must not happen halfway.
            if let Some(this) = this.upgrade() { this.start(false); }
        }));
    }

    fn handle(&self, event: SyncEvent) {
        match event {
            SyncEvent::Started(counts) => self.change(|state| {
                state.counts = Some(counts);
                state.counted = true;
                state.operation = "Checking Nextcloud…".into();
                state.progress = None;
            }),
            SyncEvent::Preparing { filename } => self.report(format!("Preparing {filename}"), None),
            SyncEvent::Uploading { filename, progress } => self.report(format!("Uploading {filename}"), Some(progress)),
            SyncEvent::Synced(_) => self.change(|state| {
                state.completed += 1;
                if let Some(counts) = &mut state.counts { counts.synced += 1; }
            }),
            SyncEvent::Failed(failure) => self.change(|state| state.failures.push(failure)),
        }
    }
}
