//! What all windows show: accounts, their folders, pending changes and photo syncs.

use crate::accounts::AccountsWindow;
use crate::photos::PhotoWindow;
use crate::tray::{Tray, TrayState};
use crate::ui::{finish, run, runtime};
use crate::update::Updates;
use adw::prelude::*;
use drive_core::account::Account;
use drive_core::conflict::{Choice, Conflict};
use drive_core::domain::{Issue, IssueKind, Pending};
use drive_core::error::{Result, fail};
use drive_core::ipc::{self, Answer, Call, Location, call};
use drive_core::photos::backup::PhotoBackup;
use drive_core::photos::history::{PhotoHistory, Settings};
use gtk::{gio, glib};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Default)]
pub struct Summary { pub text: String, pub issues: Vec<Issue>, pub conflicts: HashMap<String, Conflict> }

impl Summary {
    fn new(account: &Account, pending: Pending) -> Self {
        let conflicts = pending.issues.iter().filter(|issue| issue.kind == IssueKind::Conflict)
            .filter_map(|issue| Some((issue.id.clone(), account.conflict(&issue.id)?))).collect();
        let mut rows = pending.rows;
        if pending.more { rows.push("More items pending…".into()); }
        let text = if rows.is_empty() && pending.issues.is_empty() { "No pending items reported".into() } else { rows.join("\n") };
        Self { text, issues: pending.issues, conflicts }
    }
}

/// Runs after every change until it returns false.
type Listener = Rc<dyn Fn() -> bool>;

pub struct Model {
    pub app: adw::Application,
    pub settings: Arc<Settings>,
    pub accounts: RefCell<Vec<Account>>,
    pub locations: RefCell<HashMap<String, Location>>,
    pub summaries: RefCell<HashMap<String, Summary>>,
    pub backups: RefCell<BTreeMap<String, Arc<PhotoBackup>>>,
    pub updates: Updates,
    /// Why the background process does not answer.
    pub problem: RefCell<String>,
    requesting_sync: Cell<bool>,
    listeners: RefCell<Vec<Listener>>,
    scheduled: Cell<bool>,
    window: OnceCell<Rc<AccountsWindow>>,
    photo_windows: RefCell<HashMap<String, Rc<PhotoWindow>>>,
    tray: Tray,
    launched: Cell<Option<Instant>>,
    restart: Rc<Cell<bool>>,
    this: Weak<Self>,
}

impl Model {
    pub fn new(app: &adw::Application, restart: Rc<Cell<bool>>) -> Result<Rc<Self>> {
        let settings = Settings::standard()?;
        Ok(Rc::new_cyclic(|this| Self {
            app: app.clone(), updates: Updates::new(&settings), settings, accounts: RefCell::default(), locations: RefCell::default(),
            summaries: RefCell::default(), backups: RefCell::default(), problem: RefCell::default(), requesting_sync: Cell::default(),
            listeners: RefCell::default(), scheduled: Cell::default(), window: OnceCell::new(), photo_windows: RefCell::default(),
            tray: Tray::default(), launched: Cell::default(), restart, this: this.clone(),
        }))
    }

    pub fn rc(&self) -> Rc<Self> { self.this.upgrade().expect("in use") }

    /// Runs on the main thread for as long as it takes.
    pub fn spawn(&self, work: impl Future<Output = ()> + 'static) { glib::spawn_future_local(work); }

    pub fn start(self: &Rc<Self>) {
        let (sender, commands) = async_channel::unbounded();
        self.tray.start(sender);
        self.spawn(glib::clone!(#[weak(rename_to = this)] self, async move {
            while let Ok(command) = commands.recv().await {
                if let (Some(token), Some(window)) = (&command.token, this.window.get()) { window.window.set_startup_id(token); }
                this.app.activate_action(command.action, command.target.map(|target| target.to_variant()).as_ref());
            }
        }));
        self.listen(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] false, move || { this.show_status(); true }));
        crate::update::check_daily(self);
        self.load();
        self.spawn(glib::clone!(#[weak(rename_to = this)] self, async move {
            loop {
                this.refresh_status().await;
                glib::timeout_future(Duration::from_secs(2)).await;
            }
        }));
        self.spawn(glib::clone!(#[weak(rename_to = this)] self, async move {
            let accounts = this.accounts.borrow().clone();
            for account in accounts {
                let name = account.name.clone();
                if let Err(error) = run(async move { account.credentials().await }).await && this.is_visible() {
                    this.alert(&format!("{name} · {error}"));
                }
            }
        }));
    }

    pub fn listen(&self, listener: impl Fn() -> bool + 'static) { self.listeners.borrow_mut().push(Rc::new(listener)); }

    /// Tells the windows, at most ten times per second.
    pub fn notify(&self) {
        if self.scheduled.replace(true) { return; }
        glib::timeout_add_local_once(Duration::from_millis(100), glib::clone!(#[weak(rename_to = this)] self.rc(), move || {
            this.scheduled.set(false);
            let listeners = this.listeners.borrow().clone();
            let gone: Vec<Listener> = listeners.into_iter().filter(|listener| !listener()).collect();
            this.listeners.borrow_mut().retain(|listener| !gone.iter().any(|gone| Rc::ptr_eq(listener, gone)));
        }));
    }

    /// Reads the accounts from the disk.
    pub fn load(&self) {
        match Account::load_all() {
            Ok(accounts) => *self.accounts.borrow_mut() = accounts,
            Err(error) => self.alert(&error.to_string()),
        }
        self.notify();
    }

    pub fn account(&self, id: &str) -> Option<Account> { self.accounts.borrow().iter().find(|account| account.id == id).cloned() }

    /// Whether the folder of the account is there.
    pub fn is_connected(&self, id: &str) -> bool { self.locations.borrow().get(id).is_some_and(|location| location.error.is_none()) }

    async fn refresh_status(self: &Rc<Self>) {
        match run(call_locations()).await {
            Ok(locations) => {
                self.problem.take();
                let locations: HashMap<_, _> = locations.into_iter().map(|location| (location.id.clone(), location)).collect();
                if *self.locations.borrow() != locations {
                    // The command line can add and remove accounts too.
                    self.locations.replace(locations);
                    self.load();
                }
            }
            Err(error) => {
                let stopped = ipc::is_stopped(&error);
                let waiting = self.launched.get().is_some_and(|time| time.elapsed() < Duration::from_secs(10));
                if stopped && !waiting {
                    self.launched.set(Some(Instant::now()));
                    let result = finish(start_provider()).await;
                    self.problem.replace(result.err().map(|error| error.to_string()).unwrap_or_default());
                } else if !stopped || self.problem.borrow().is_empty() && !self.locations.borrow().is_empty() {
                    self.problem.replace(if stopped { "The background process of Drive stopped.".into() } else { error.to_string() });
                }
                self.locations.take();
                self.summaries.take();
                self.notify();
                return;
            }
        }
        self.update_backups();

        let accounts = self.accounts.borrow().clone();
        let mut next = HashMap::new();
        for account in accounts {
            if !self.locations.borrow().contains_key(&account.id) { continue; }
            let id = account.id.clone();
            let summary = run(async move {
                match call(&Call::Pending { id: account.id.clone() }).await? {
                    Answer::Pending(pending) => Ok(Summary::new(&account, pending)),
                    _ => fail("Unexpected answer"),
                }
            }).await;
            next.insert(id, summary.unwrap_or_else(|error| Summary { text: error.to_string(), ..Summary::default() }));
        }
        if *self.summaries.borrow() != next {
            self.summaries.replace(next);
            self.notify();
        }
    }

    fn update_backups(self: &Rc<Self>) {
        let accounts = self.accounts.borrow().clone();
        self.backups.borrow_mut().retain(|id, backup| {
            let known = accounts.iter().any(|account| account.id == *id);
            // The account is gone, so its settings are none of this app's business any more.
            if !known { backup.stop(); }
            known
        });
        for account in accounts {
            if self.backups.borrow().contains_key(&account.id) || !self.locations.borrow().contains_key(&account.id) { continue; }
            let backup = PhotoBackup::new(&account, &self.settings, runtime().handle().clone());
            let mut changes = backup.changes();
            self.spawn(glib::clone!(#[weak(rename_to = this)] self, async move {
                while changes.changed().await.is_ok() {
                    changes.borrow_and_update();
                    this.notify();
                }
            }));
            self.spawn(crate::photos::show_progress(self.app.clone(), account.clone(), backup.changes()));
            backup.resume();
            self.backups.borrow_mut().insert(account.id.clone(), backup);
            self.spawn(async move { let _ = finish(async move { call(&Call::Retry { id: account.id }).await }).await; });
            self.notify();
        }
    }

    pub fn backup(&self, id: &str) -> Option<Arc<PhotoBackup>> { self.backups.borrow().get(id).cloned() }

    pub fn errors(&self, id: &str) -> usize {
        self.summaries.borrow().get(id).map_or(0, |summary| summary.issues.len())
            + self.backups.borrow().get(id).map_or(0, |backup| backup.state().error_count())
    }

    fn show_status(&self) {
        let accounts = self.accounts.borrow();
        let errors: usize = accounts.iter().map(|account| self.errors(&account.id)).sum();
        let connected: Vec<_> = accounts.iter().filter(|account| self.is_connected(&account.id))
            .map(|account| (account.id.clone(), account.name.clone())).collect();
        self.tray.update(TrayState {
            errors, can_sync: !connected.is_empty() && !self.requesting_sync.get(), accounts: connected, update: self.updates.label(),
        });
        // Docks of Unity, KDE and GNOME extensions show this number on the icon.
        if let Some(connection) = self.app.dbus_connection() {
            let values = glib::VariantDict::new(None);
            values.insert("count", errors as i64);
            values.insert("count-visible", errors > 0);
            let content = (format!("application://{}.desktop", crate::APP_ID), values.end());
            let _ = connection.emit_signal(None, "/com/julianeckert/drive", "com.canonical.Unity.LauncherEntry", "Update",
                                           Some(&(content.0, content.1).to_variant()));
        }
    }

    // MARK: Windows

    pub fn show(&self) {
        let window = self.window.get_or_init(|| AccountsWindow::new(&self.rc()));
        window.window.present();
        window.refresh();
    }

    fn is_visible(&self) -> bool { self.window.get().is_some_and(|window| window.window.is_visible()) }

    /// The window that new dialogs belong to. Without one they stand alone.
    pub fn parent(&self) -> Option<gtk::Window> {
        self.app.active_window().filter(|window| window.is_visible())
            .or_else(|| self.window.get().map(|window| window.window.clone().upcast()).filter(|window: &gtk::Window| window.is_visible()))
    }

    pub fn alert(&self, message: &str) {
        let dialog = adw::AlertDialog::new(Some("Drive"), Some(message));
        dialog.add_response("ok", "OK");
        dialog.present(self.parent().as_ref());
    }

    pub fn show_photos(&self, id: &str) {
        let Some(backup) = self.backup(id) else { return };
        if !self.photo_windows.borrow().contains_key(id) {
            let window = PhotoWindow::new(&self.rc(), backup);
            window.window.connect_destroy(glib::clone!(#[weak(rename_to = this)] self.rc(), #[to_owned] id, move |_| {
                // The window is still busy closing.
                glib::idle_add_local_once(glib::clone!(#[weak] this, #[strong] id, move || { this.photo_windows.borrow_mut().remove(&id); }));
            }));
            self.photo_windows.borrow_mut().insert(id.into(), window);
        }
        if let Some(window) = self.photo_windows.borrow().get(id) { window.window.present(); }
    }

    // MARK: Actions

    pub fn open(&self, id: &str) {
        let Some(path) = self.locations.borrow().get(id).map(|location| location.path.clone()) else { return };
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
        let this = self.rc();
        launcher.launch(self.parent().as_ref(), gio::Cancellable::NONE, move |result| {
            if let Err(error) = result && !error.matches(gtk::DialogError::Dismissed) {
                this.alert(&format!("The file manager could not open this location: {error}"));
            }
        });
    }

    pub fn sync_all(&self) {
        if self.requesting_sync.replace(true) { return; }
        self.notify();
        let this = self.rc();
        self.spawn(async move {
            let mut failures = Vec::new();
            let accounts = this.accounts.borrow().clone();
            for account in accounts {
                if let Some(backup) = this.backup(&account.id) { backup.start(true); }
                if let Err(error) = this.retry(&account.id).await { failures.push(format!("{} · {error}", account.name)); }
            }
            this.requesting_sync.set(false);
            this.notify();
            if !failures.is_empty() { this.alert(&failures.join("\n")); }
        });
    }

    /// Tries failed changes again and looks for remote ones.
    pub async fn retry(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        finish(async move { call(&Call::Retry { id }).await.map(|_| ()) }).await
    }

    /// Also brings back a folder that was unmounted.
    pub async fn refresh(&self, id: &str) -> Result<()> {
        let request = if self.is_connected(id) { Call::Refresh { id: id.into() } } else { Call::Add { id: id.into() } };
        finish(async move { call(&request).await.map(|_| ()) }).await
    }

    pub async fn resolve(&self, account: Account, conflict: Conflict, choice: Choice) -> Result<()> {
        account.choose(&conflict, choice)?;
        self.retry(&account.id).await?;
        // Shows “Resolving…” right away.
        if let Some(summary) = self.summaries.borrow_mut().get_mut(&account.id)
            && let Some(known) = summary.conflicts.get_mut(&conflict.id) { known.choice = Some(choice); }
        self.notify();
        Ok(())
    }

    pub fn icon(&self, id: &str) -> String { self.settings.get(&icon_key(id)).unwrap_or_else(|| "cloud".into()) }

    pub fn set_icon(&self, id: &str, icon: &str) {
        if let Err(error) = self.settings.set(&icon_key(id), icon) { self.alert(&error.to_string()); }
        self.notify();
    }

    pub async fn remove(&self, account: Account) {
        let result = async {
            if let Some(backup) = self.backup(&account.id) { finish(async move { backup.disconnect().await }).await?; }
            let id = account.id.clone();
            if let Answer::Preserved(Some(path)) = finish(async move { call(&Call::Remove { id }).await }).await? {
                self.alert(&format!("Preserved files at {}", path.display()));
            }
            let forgotten = account.clone();
            finish(async move { forgotten.forget().await }).await?;
            self.settings.remove(&icon_key(&account.id))?;
            PhotoHistory::new(&account, &self.settings).detach()
        }.await;
        self.backups.borrow_mut().remove(&account.id);
        if let Err(error) = result { self.alert(&error.to_string()); }
        self.load();
    }

    pub fn quit(&self) { self.app.quit(); }

    /// Starts the installed update, in both processes.
    pub fn restart(&self) {
        let this = self.rc();
        self.spawn(async move {
            let _ = finish(async {
                let stopped = call(&Call::Quit).await.map(|_| ());
                // Until its folders are gone.
                for _ in 0..100 {
                    if call(&Call::Locations).await.is_err_and(|error| ipc::is_stopped(&error)) { break; }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                stopped
            }).await;
            this.restart.set(true);
            this.app.quit();
        });
    }
}

fn icon_key(id: &str) -> String { format!("sidebarIcon.{id}") }

async fn call_locations() -> Result<Vec<Location>> {
    match call(&Call::Locations).await? { Answer::Locations(locations) => Ok(locations), _ => fail("Unexpected answer") }
}

/// Prefers the systemd service, so that systemd starts it again after a crash.
async fn start_provider() -> Result<()> {
    use std::process::Stdio;
    if std::env::var_os("DRIVE_DATA_DIR").is_none() {
        let service = tokio::process::Command::new("systemctl").args(["--user", "start", "drive.service"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
        if service.is_ok_and(|status| status.success()) { return Ok(()); }
    }
    let neighbour = std::env::current_exe()?.with_file_name("drivectl");
    let binary = if neighbour.is_file() { neighbour } else { "drivectl".into() };
    let mut command = std::process::Command::new(binary);
    command.arg("provider").stdin(Stdio::null()).stdout(Stdio::null());
    // SAFETY: setsid is safe to call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || { libc::setsid(); Ok(()) });
    }
    let mut child = command.spawn()
        .map_err(|error| drive_core::error::Error::Drive(format!("The background process of Drive could not start: {error}")))?;
    // Files stay available after the app quits. Until then somebody has to notice the end of the process.
    std::thread::spawn(move || child.wait());
    Ok(())
}
