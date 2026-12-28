//! The background process: keeps every account mounted and answers the app and the command line.

use crate::filesystem::DriveFs;
use drive_core::account::{Account, data_directory, mount_directory, remove_if_present, socket_path};
use drive_core::domain::Domain;
use drive_core::error::{Error, Result, fail};
use drive_core::ipc::{Answer, Call, Location};
use fuser::{BackgroundSession, Config, MountOption, SessionACL};
use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Notify};

struct Place { domain: Arc<Domain>, path: PathBuf, session: Option<BackgroundSession>, error: Option<String> }

#[derive(Default)]
struct Service { places: Mutex<BTreeMap<String, Place>>, quit: Notify }

/// Runs until it is told to stop.
pub async fn run() -> Result<()> {
    let lock = std::fs::File::create(data_directory()?.join("provider.lock"))?;
    // SAFETY: the file is open. The lock is released when the process ends, however that happens.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return fail("The background process of Drive is already running.");
    }
    let service = Arc::new(Service::default());
    for account in Account::load_all()? {
        let name = account.name.clone();
        if let Err(error) = service.add(account).await { eprintln!("{name}: {error}"); }
    }
    let path = socket_path()?;
    // Left behind by a crash: the lock shows that nobody else uses it.
    remove_if_present(&path)?;
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            connection = listener.accept() => {
                let Ok((stream, _)) = connection else { continue };
                let service = service.clone();
                tokio::spawn(async move { let _ = service.serve(stream).await; });
            }
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
            () = service.quit.notified() => break,
        }
    }
    let _ = remove_if_present(&path);
    let places = std::mem::take(&mut *service.places.lock().await);
    let closing: Vec<_> = places.into_values().map(|place| tokio::spawn(place.close())).collect();
    for place in closing { let _ = place.await; }
    Ok(())
}

impl Place {
    /// Takes the folder away first, so nothing changes any more. Then lets an upload finish.
    async fn close(mut self) -> Arc<Domain> {
        if let Some(session) = self.session.take() { unmount(session, &self.path).await; }
        self.domain.shut_down().await;
        self.domain
    }
}

async fn unmount(session: BackgroundSession, path: &Path) {
    let result = tokio::task::spawn_blocking(move || session.umount_and_join()).await;
    // In use: programs keep what they have open, but the folder goes.
    if !matches!(result, Ok(Ok(()))) { detach(path); }
    let _ = std::fs::remove_dir(path);
}

/// Removes a mount whose process is gone or that is still in use.
fn detach(path: &Path) {
    if !is_mounted(path) { return; }
    for command in ["fusermount3", "fusermount"] {
        if std::process::Command::new(command).arg("-uz").arg(path).status().is_ok_and(|status| status.success()) { return; }
    }
}

/// Reads the list of the kernel, because looking at a broken mount fails or hangs.
fn is_mounted(path: &Path) -> bool {
    let escaped = path.to_string_lossy().replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
    std::fs::read_to_string("/proc/self/mounts").unwrap_or_default().lines().any(|line| line.split(' ').nth(1) == Some(&escaped))
}

fn mount(domain: &Arc<Domain>, path: &Path) -> Result<BackgroundSession> {
    detach(path);
    std::fs::create_dir_all(path)?;
    if std::fs::read_dir(path)?.next().is_some() {
        return fail(format!("{} is not empty. Move its contents away and start Drive again.", path.display()));
    }
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("drive".into()), MountOption::Subtype("drive".into()), MountOption::DefaultPermissions,
        MountOption::NoSuid, MountOption::NoDev,
    ];
    config.acl = SessionACL::Owner;
    // Otherwise a slow disk access holds up everything else.
    config.n_threads = Some(4);
    let session = fuser::Session::new(DriveFs::new(domain.clone()), path, &config).and_then(fuser::Session::spawn);
    session.map_err(|error| Error::Drive(format!("The folder {} could not be created: {error}", path.display())))
}

impl Service {
    async fn add(&self, account: Account) -> Result<()> {
        let mut places = self.places.lock().await;
        if let Some(place) = places.get_mut(&account.id) {
            // Somebody unmounted it, or the last try failed.
            if place.session.is_none() || !is_mounted(&place.path) {
                place.session = None;
                place.mount();
            }
            place.domain.retry().await;
            return place.error.clone().map_or(Ok(()), fail);
        }
        let base = mount_directory();
        let name = account.folder_name();
        let path = std::iter::once(base.join(&name)).chain((2..).map(|number| base.join(format!("{name} {number}"))))
            .find(|path| places.values().all(|place| place.path != *path)).expect("numbers do not run out");
        let id = account.id.clone();
        let domain = Domain::open(account)?;
        domain.start();
        let mut place = Place { domain, path, session: None, error: None };
        place.mount();
        let result = place.error.clone().map_or(Ok(()), fail);
        // It syncs what is left from the last time even without a folder.
        places.insert(id, place);
        result
    }

    async fn remove(&self, id: &str) -> Result<Option<PathBuf>> {
        let Some(place) = self.places.lock().await.remove(id) else { return Ok(None) };
        let path = place.path.clone();
        let domain = place.close().await;
        let target = path.with_file_name(format!(
            "{} (Preserved {})", path.file_name().unwrap_or_default().to_string_lossy(), chrono::Local::now().format("%Y-%m-%d")));
        let preserved = domain.preserve(&target)?;
        let account = domain.account.clone();
        drop(domain);
        for suffix in ["sqlite", "sqlite-wal", "sqlite-shm", "activity"] { remove_if_present(&account.file(suffix)?)?; }
        account.remove_conflicts()?;
        std::fs::remove_dir_all(account.file("contents")?)?;
        Ok(preserved)
    }

    async fn domain(&self, id: &str) -> Result<Arc<Domain>> {
        self.places.lock().await.get(id).map(|place| place.domain.clone()).ok_or(Error::Drive("Unknown account".into()))
    }

    /// The item at an absolute path.
    async fn find(&self, path: &Path) -> Result<(Arc<Domain>, u64)> {
        let (domain, relative) = {
            let places = self.places.lock().await;
            let found = places.values().find_map(|place| Some((place.domain.clone(), path.strip_prefix(&place.path).ok()?.to_path_buf())));
            found.ok_or_else(|| Error::Drive(format!("{} is not in a Drive folder.", path.display())))?
        };
        let ino = domain.find(&relative)?;
        Ok((domain, ino))
    }

    async fn answer(&self, call: Call) -> Result<Answer> {
        Ok(match call {
            Call::Locations => Answer::Locations(self.places.lock().await.iter().map(|(id, place)| {
                let error = place.error.clone().or_else(|| (!is_mounted(&place.path)).then(|| "The folder was unmounted.".into()));
                Location { id: id.clone(), path: place.path.clone(), error }
            }).collect()),
            Call::Add { id } => { self.add(Account::load(&id)?).await?; Answer::Done }
            Call::Remove { id } => Answer::Preserved(self.remove(&id).await?),
            Call::Pending { id } => Answer::Pending(self.domain(&id).await?.pending()),
            Call::LocalFiles { id } => Answer::LocalFiles(self.domain(&id).await?.local_files()),
            Call::Refresh { id } => { self.domain(&id).await?.signal(); Answer::Done }
            Call::Retry { id } => { self.domain(&id).await?.retry().await; Answer::Done }
            Call::Keep { path, enabled } => {
                let (domain, ino) = self.find(&path).await?;
                domain.pin(ino, enabled)?;
                Answer::Done
            }
            Call::Evict { path } => {
                let (domain, ino) = self.find(&path).await?;
                Answer::Removed(domain.evict(ino)?)
            }
            Call::Quit => { self.quit.notify_one(); Answer::Done }
        })
    }

    async fn serve(&self, stream: UnixStream) -> Result<()> {
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let answer = match serde_json::from_str(&line) {
            Ok(call) => self.answer(call).await,
            Err(error) => fail(format!("Unknown request: {error}")),
        };
        let mut line = serde_json::to_vec(&answer.unwrap_or_else(|error| Answer::Failed(error.to_string())))?;
        line.push(b'\n');
        Ok(stream.write_all(&line).await?)
    }
}

impl Place {
    fn mount(&mut self) {
        match mount(&self.domain, &self.path) {
            Ok(session) => { self.session = Some(session); self.error = None; }
            Err(error) => { eprintln!("{error}"); self.error = Some(error.to_string()); }
        }
    }
}
