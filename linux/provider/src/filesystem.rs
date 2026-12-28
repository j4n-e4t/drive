//! Shows an account as a normal folder through FUSE.

use drive_core::content::Content;
use drive_core::domain::{Domain, disk_space};
use drive_core::error::{Error, Result};
use drive_core::replica::{Node, Replica, errno};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, InitFlags, KernelConfig, LockOwner, Mode,
    OpenAccMode, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen,
    ReplyStatfs, ReplyWrite, ReplyXattr, Request, RequestId, SecurityContext, SetAttr, TimeOrNow, WriteFlags, XattrFlags,
};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

/// How long the kernel may use a name or date without asking again.
const TTL: Duration = Duration::from_secs(1);
/// For file managers: `online`, `local`, `kept`, `pending` or `failed`.
const STATUS: &str = "user.drive.status";

type Row = (u64, FileType, OsString);

#[derive(Clone)]
enum Open { File { ino: u64, content: Arc<Content>, writes: bool }, Folder(Arc<Vec<Row>>) }

struct Waiting { pid: u32, stop: CancellationToken }

pub struct DriveFs {
    domain: Arc<Domain>,
    runtime: Handle,
    open: Arc<Mutex<HashMap<u64, Open>>>,
    next: Arc<AtomicU64>,
    waiting: Arc<Mutex<HashMap<RequestId, Waiting>>>,
    uid: u32,
    gid: u32,
}

fn code(error: &Error) -> Errno {
    Errno::from_i32(match error {
        Error::Io { code, .. } => *code,
        Error::NoSuchItem => libc::ENOENT,
        Error::NotAuthenticated(_) => libc::EACCES,
        Error::InsufficientQuota => libc::EDQUOT,
        Error::Network { .. } | Error::ServerUnreachable => libc::EHOSTUNREACH,
        Error::VersionNoLongerAvailable => libc::ESTALE,
        Error::DirectoryNotEmpty => libc::ENOTEMPTY,
        Error::Collision(_) => libc::EEXIST,
        Error::Interrupted | Error::Cancelled => libc::EINTR,
        _ => libc::EIO,
    })
}

fn text(name: &OsStr) -> Result<&str> { name.to_str().ok_or(errno(libc::EILSEQ)) }

/// Whether the process that waits for an answer was killed. Other signals do not interrupt it, as on a local disk.
fn is_killed(pid: u32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else { return true };
    status.lines().filter_map(|line| line.strip_prefix("SigPnd:").or(line.strip_prefix("ShdPnd:")))
        .filter_map(|mask| u64::from_str_radix(mask.trim(), 16).ok()).any(|mask| mask & (1 << (libc::SIGKILL - 1)) != 0)
}

impl DriveFs {
    pub fn new(domain: Arc<Domain>) -> Self {
        // SAFETY: these calls cannot fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        Self { domain, runtime: Handle::current(), open: Arc::default(), next: Arc::new(1.into()), waiting: Arc::default(), uid, gid }
    }

    fn attributes(&self, node: &Node) -> FileAttr { attributes(node, self.uid, self.gid) }

    /// Runs something that may take long, and answers when it is done. The kernel sends other requests meanwhile.
    fn run<T: Send + 'static>(
        &self, request: &Request, work: impl Future<Output = Result<T>> + Send + 'static,
        answer: impl FnOnce(Result<T, Errno>) + Send + 'static, undo: impl FnOnce(T) + Send + 'static,
    ) {
        let id = request.request_id();
        let stop = CancellationToken::new();
        self.waiting.lock().unwrap().insert(id, Waiting { pid: request.pid(), stop: stop.clone() });
        let waiting = self.waiting.clone();
        self.runtime.spawn(async move {
            // On its own, so an interruption never leaves half of a change behind.
            let mut work = tokio::spawn(work);
            let result = tokio::select! {
                result = &mut work => Some(result.unwrap_or_else(|_| Err(errno(libc::EIO)))),
                () = stop.cancelled() => None,
            };
            waiting.lock().unwrap().remove(&id);
            match result {
                Some(result) => answer(result.map_err(|error| code(&error))),
                None => {
                    answer(Err(Errno::EINTR));
                    if let Ok(Ok(value)) = work.await { undo(value); }
                }
            }
        });
    }

    /// Changes names in a folder whose children have to be known first.
    fn change<T: Send + 'static>(
        &self, request: &Request, folders: Vec<u64>, change: impl FnOnce(&mut Replica) -> Result<T> + Send + 'static,
        answer: impl FnOnce(Result<T, Errno>) + Send + 'static, undo: impl FnOnce(T) + Send + 'static,
    ) {
        let domain = self.domain.clone();
        self.run(request, async move {
            for folder in folders { domain.ensure_listed(folder).await?; }
            let result = {
                let mut replica = domain.replica();
                let result = change(&mut replica);
                replica.commit()?;
                result
            };
            domain.changed();
            result
        }, answer, undo);
    }

    fn file(&self, handle: FileHandle) -> Result<(u64, Arc<Content>), Errno> {
        match self.open.lock().unwrap().get(&handle.0) {
            Some(Open::File { ino, content, .. }) => Ok((*ino, content.clone())),
            _ => Err(Errno::EBADF),
        }
    }

    fn status(&self, ino: u64) -> Result<&'static str> {
        let replica = self.domain.replica();
        let node = replica.node(ino)?;
        Ok(if node.fault.is_some() || node.download_fault.is_some() { "failed" }
            else if replica.is_pending(ino) { "pending" }
            else if replica.is_kept(ino) { "kept" }
            else if node.content.as_ref().is_some_and(|content| content.is_complete()) { "local" }
            else { "online" })
    }
}

fn attributes(node: &Node, uid: u32, gid: u32) -> FileAttr {
    let time = if node.modified >= 0 { UNIX_EPOCH + Duration::from_nanos(node.modified as u64) }
        else { UNIX_EPOCH - Duration::from_nanos(node.modified.unsigned_abs()) };
    let size = if node.folder { 4096 } else { node.len() };
    FileAttr {
        ino: INodeNo(node.ino), size,
        // The full size even for files that are only online: some programs take a file without blocks for zeros.
        blocks: size.div_ceil(512),
        atime: time, mtime: time, ctime: time, crtime: time,
        kind: if node.folder { FileType::Directory } else { FileType::RegularFile },
        perm: if node.folder { 0o755 } else { 0o644 },
        nlink: 1, uid, gid, rdev: 0, blksize: 128 << 10, flags: 0,
    }
}

fn insert(open: &Mutex<HashMap<u64, Open>>, next: &AtomicU64, value: Open) -> FileHandle {
    let handle = next.fetch_add(1, Ordering::Relaxed);
    open.lock().unwrap().insert(handle, value);
    FileHandle(handle)
}

fn done(reply: ReplyEmpty) -> impl FnOnce(Result<(), Errno>) + Send {
    move |result| match result { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
}

fn data(reply: ReplyData) -> impl FnOnce(Result<Vec<u8>, Errno>) + Send {
    move |result| match result { Ok(data) => reply.data(&data), Err(error) => reply.error(error) }
}

fn entry(reply: ReplyEntry) -> impl FnOnce(Result<FileAttr, Errno>) + Send {
    move |result| match result {
        // Numbers are never used twice, so the generation does not matter.
        Ok(attributes) => reply.entry(&TTL, &attributes, Generation(0)),
        Err(error) => reply.error(error),
    }
}

fn attr(reply: ReplyAttr) -> impl FnOnce(Result<FileAttr, Errno>) + Send {
    move |result| match result { Ok(attributes) => reply.attr(&TTL, &attributes), Err(error) => reply.error(error) }
}

fn writes(flags: OpenFlags) -> bool { flags.acc_mode() != OpenAccMode::O_RDONLY }

impl Filesystem for DriveFs {
    fn init(&mut self, _: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        // Emptying a file on opening must not download it first.
        let _ = config.add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC);
        let _ = config.set_max_background(64);
        Ok(())
    }

    fn interrupt(&self, _: &Request, id: RequestId) -> Result<(), Errno> {
        match self.waiting.lock().unwrap().get(&id) {
            Some(waiting) if is_killed(waiting.pid) => { waiting.stop.cancel(); Ok(()) }
            // It may be killed later.
            Some(_) => Err(Errno::EAGAIN),
            None => Ok(()),
        }
    }

    fn lookup(&self, request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let name = match text(name) { Ok(name) => name, Err(_) => return reply.error(Errno::ENOENT) };
        let known = {
            let replica = self.domain.replica();
            let folder = match replica.folder(parent.0) { Ok(folder) => folder, Err(error) => return reply.error(code(&error)) };
            match replica.child(parent.0, name) {
                Some(node) => Some(Ok(self.attributes(node))),
                None if replica.is_listed(folder) => Some(Err(Errno::ENOENT)),
                None => None,
            }
        };
        if let Some(known) = known { return entry(reply)(known); }
        let (domain, name, uid, gid) = (self.domain.clone(), name.to_string(), self.uid, self.gid);
        self.run(request, async move {
            domain.ensure_listed(parent.0).await?;
            domain.replica().child(parent.0, &name).map(|node| attributes(node, uid, gid)).ok_or(Error::NoSuchItem)
        }, entry(reply), drop);
    }

    fn getattr(&self, _: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        let result = self.domain.replica().node(ino.0).map(|node| self.attributes(node)).map_err(|error| code(&error));
        attr(reply)(result);
    }

    fn setattr(&self, request: &Request, ino: INodeNo, changes: SetAttr, _: Option<FileHandle>, _: bool, reply: ReplyAttr) {
        // Nextcloud has no permissions and owners. Programs that set them would only be confused by errors.
        let time = changes.mtime.map(|time| match time { TimeOrNow::SpecificTime(time) => time, TimeOrNow::Now => SystemTime::now() })
            .map(|time| match time.duration_since(UNIX_EPOCH) {
                Ok(time) => time.as_nanos() as i64,
                Err(error) => -(error.duration().as_nanos() as i64),
            });
        let domain = self.domain.clone();
        let (uid, gid) = (self.uid, self.gid);
        let finish = move |domain: &Domain| {
            let mut replica = domain.replica();
            if let Some(time) = time { replica.set_modified(ino.0, time); }
            replica.node(ino.0).map(|node| attributes(node, uid, gid))
        };
        let Some(size) = changes.size else { return attr(reply)(finish(&domain).map_err(|error| code(&error))) };
        self.run(request, async move {
            domain.truncate(ino.0, size).await?;
            finish(&domain)
        }, attr(reply), drop);
    }

    fn mknod(
        &self, request: &Request, parent: INodeNo, name: &OsStr, kind: FileType, _: Mode, _: Mode, _: u32, _: Owner,
        _: &[SecurityContext<'_>], reply: ReplyEntry,
    ) {
        if kind != FileType::RegularFile { return reply.error(Errno::EPERM); }
        self.make(request, parent, name, false, reply);
    }

    fn mkdir(&self, request: &Request, parent: INodeNo, name: &OsStr, _: Mode, _: Mode, _: Owner, _: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.make(request, parent, name, true, reply);
    }

    fn unlink(&self, request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let name = match text(name) { Ok(name) => name.to_string(), Err(error) => return reply.error(code(&error)) };
        self.change(request, vec![], move |replica| replica.delete(parent.0, &name, false), done(reply), drop);
    }

    fn rmdir(&self, request: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let name = match text(name) { Ok(name) => name.to_string(), Err(error) => return reply.error(code(&error)) };
        // Somebody else may have put something in there that nobody has seen here.
        let folder = self.domain.replica().child(parent.0, &name).filter(|node| node.folder).map(|node| node.ino);
        self.change(request, folder.into_iter().collect(), move |replica| replica.delete(parent.0, &name, true), done(reply), drop);
    }

    fn symlink(&self, _: &Request, _: INodeNo, _: &OsStr, _: &Path, _: Owner, _: &[SecurityContext<'_>], reply: ReplyEntry) {
        reply.error(Errno::EPERM);
    }

    fn link(&self, _: &Request, _: INodeNo, _: INodeNo, _: &OsStr, reply: ReplyEntry) { reply.error(Errno::EPERM); }

    fn rename(
        &self, request: &Request, parent: INodeNo, name: &OsStr, new_parent: INodeNo, new_name: &OsStr, flags: RenameFlags,
        _: Option<Owner>, reply: ReplyEmpty,
    ) {
        if !(flags - RenameFlags::RENAME_NOREPLACE).is_empty() { return reply.error(Errno::EINVAL); }
        let names = text(name).and_then(|name| Ok((name.to_string(), text(new_name)?.to_string())));
        let (name, new_name) = match names { Ok(names) => names, Err(error) => return reply.error(code(&error)) };
        let mut folders = vec![parent.0, new_parent.0];
        folders.extend(self.domain.replica().child(new_parent.0, &new_name).filter(|node| node.folder).map(|node| node.ino));
        let replace = !flags.contains(RenameFlags::RENAME_NOREPLACE);
        self.change(request, folders, move |replica| replica.rename(parent.0, &name, new_parent.0, &new_name, replace), done(reply), drop);
    }

    fn open(&self, request: &Request, ino: INodeNo, flags: OpenFlags, _: bool, reply: ReplyOpen) {
        let (domain, writes, truncate) = (self.domain.clone(), writes(flags), flags.0 & libc::O_TRUNC != 0);
        let (open, next, undo) = (self.open.clone(), self.next.clone(), self.domain.clone());
        self.run(request, async move { domain.open_file(ino.0, writes, truncate).await }, move |result| match result {
            Ok(content) => reply.opened(insert(&open, &next, Open::File { ino: ino.0, content, writes }), FopenFlags::empty()),
            Err(error) => reply.error(error),
        }, move |_| undo.close_file(ino.0, writes));
    }

    fn create(
        &self, request: &Request, parent: INodeNo, name: &OsStr, _: Mode, _: Mode, flags: OpenFlags, _: bool, _: Owner,
        _: &[SecurityContext<'_>], reply: ReplyCreate,
    ) {
        let name = match text(name) { Ok(name) => name.to_string(), Err(error) => return reply.error(code(&error)) };
        let (writes, uid, gid) = (writes(flags), self.uid, self.gid);
        let (open, next, undo) = (self.open.clone(), self.next.clone(), self.domain.clone());
        self.change(request, vec![parent.0], move |replica| {
            let ino = replica.create(parent.0, &name, false)?;
            let content = replica.content(ino)?;
            replica.opened(ino, writes);
            Ok((attributes(replica.node(ino)?, uid, gid), Open::File { ino, content, writes }))
        }, move |result| match result {
            Ok((attributes, file)) => {
                reply.created(&TTL, &attributes, Generation(0), insert(&open, &next, file), FopenFlags::empty());
            }
            Err(error) => reply.error(error),
        }, move |(attributes, _)| undo.close_file(attributes.ino.0, writes));
    }

    fn read(
        &self, request: &Request, _: INodeNo, handle: FileHandle, offset: u64, size: u32, _: OpenFlags, _: Option<LockOwner>, reply: ReplyData,
    ) {
        let content = match self.file(handle) { Ok((_, content)) => content, Err(error) => return reply.error(error) };
        if content.is_complete() { return data(reply)(content.read_at(offset, size as usize).map_err(|error| code(&error))); }
        let domain = self.domain.clone();
        self.run(request, async move { domain.read(&content, offset, size as usize).await }, data(reply), drop);
    }

    fn write(
        &self, request: &Request, _: INodeNo, handle: FileHandle, offset: u64, data: &[u8], _: WriteFlags, _: OpenFlags,
        _: Option<LockOwner>, reply: ReplyWrite,
    ) {
        let (ino, content) = match self.file(handle) { Ok(file) => file, Err(error) => return reply.error(error) };
        let size = data.len() as u32;
        let answer = move |result: Result<(), Errno>| match result { Ok(()) => reply.written(size), Err(error) => reply.error(error) };
        if content.is_complete() { return answer(self.domain.write_local(ino, &content, offset, data).map_err(|error| code(&error))); }
        let (domain, data) = (self.domain.clone(), data.to_vec());
        self.run(request, async move { domain.write(ino, &content, offset, &data).await }, answer, drop);
    }

    fn flush(&self, _: &Request, _: INodeNo, _: FileHandle, _: LockOwner, reply: ReplyEmpty) { reply.ok(); }

    fn release(
        &self, _: &Request, _: INodeNo, handle: FileHandle, _: OpenFlags, _: Option<LockOwner>, _: bool, reply: ReplyEmpty,
    ) {
        let closed = self.open.lock().unwrap().remove(&handle.0);
        if let Some(Open::File { ino, content, writes }) = closed {
            drop(content);
            self.domain.close_file(ino, writes);
        }
        reply.ok();
    }

    fn fsync(&self, _: &Request, _: INodeNo, handle: FileHandle, _: bool, reply: ReplyEmpty) {
        let content = match self.file(handle) { Ok((_, content)) => content, Err(error) => return reply.error(error) };
        self.runtime.spawn_blocking(move || done(reply)(content.sync().map_err(|error| code(&error))));
    }

    fn opendir(&self, request: &Request, ino: INodeNo, _: OpenFlags, reply: ReplyOpen) {
        let (domain, open, next) = (self.domain.clone(), self.open.clone(), self.next.clone());
        self.run(request, async move {
            domain.ensure_listed(ino.0).await?;
            domain.viewed();
            // A snapshot, so changes during the listing neither hide nor repeat an item.
            let replica = domain.replica();
            let mut rows = vec![
                (ino.0, FileType::Directory, OsString::from(".")),
                (replica.folder(ino.0)?.parent, FileType::Directory, OsString::from("..")),
            ];
            rows.extend(replica.children(ino.0).map(|node| {
                (node.ino, if node.folder { FileType::Directory } else { FileType::RegularFile }, node.name.clone().into())
            }));
            Ok(rows)
        }, move |result| match result {
            Ok(rows) => reply.opened(insert(&open, &next, Open::Folder(Arc::new(rows))), FopenFlags::empty()),
            Err(error) => reply.error(error),
        }, drop);
    }

    fn readdir(&self, _: &Request, _: INodeNo, handle: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let rows = match self.open.lock().unwrap().get(&handle.0) {
            Some(Open::Folder(rows)) => rows.clone(),
            _ => return reply.error(Errno::EBADF),
        };
        for (index, (ino, kind, name)) in rows.iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(*ino), index as u64 + 1, *kind, name) { break; }
        }
        reply.ok();
    }

    fn releasedir(&self, _: &Request, _: INodeNo, handle: FileHandle, _: OpenFlags, reply: ReplyEmpty) {
        self.open.lock().unwrap().remove(&handle.0);
        reply.ok();
    }

    fn fsyncdir(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) { reply.ok(); }

    fn statfs(&self, _: &Request, _: INodeNo, reply: ReplyStatfs) {
        // Everything is stored here first, so the local disk is what limits a program.
        let space = self.domain.account.file("contents").ok().and_then(|path| disk_space(&path));
        let Some((free, total)) = space else { return reply.error(Errno::EIO) };
        const BLOCK: u32 = 4096;
        let (free, total) = (free / u64::from(BLOCK), total / u64::from(BLOCK));
        reply.statfs(total, free, free, 0, 0, BLOCK, 255, BLOCK);
    }

    fn getxattr(&self, _: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        if name != STATUS { return reply.error(Errno::ENODATA); }
        match self.status(ino.0) {
            Ok(status) if size == 0 => reply.size(status.len() as u32),
            Ok(status) if (size as usize) < status.len() => reply.error(Errno::ERANGE),
            Ok(status) => reply.data(status.as_bytes()),
            Err(error) => reply.error(code(&error)),
        }
    }

    // The status is not listed, so that no program copies it.
    fn listxattr(&self, _: &Request, _: INodeNo, size: u32, reply: ReplyXattr) {
        if size == 0 { reply.size(0) } else { reply.data(&[]) }
    }

    fn setxattr(&self, _: &Request, _: INodeNo, _: &OsStr, _: &[u8], _: XattrFlags, _: u32, _: bool, reply: ReplyEmpty) {
        reply.error(Errno::ENOTSUP);
    }

    fn removexattr(&self, _: &Request, _: INodeNo, _: &OsStr, reply: ReplyEmpty) { reply.error(Errno::ENOTSUP); }
}

impl DriveFs {
    fn make(&self, request: &Request, parent: INodeNo, name: &OsStr, folder: bool, reply: ReplyEntry) {
        let name = match text(name) { Ok(name) => name.to_string(), Err(error) => return reply.error(code(&error)) };
        let (uid, gid) = (self.uid, self.gid);
        self.change(request, vec![parent.0], move |replica| {
            let ino = replica.create(parent.0, &name, folder)?;
            Ok(attributes(replica.node(ino)?, uid, gid))
        }, entry(reply), drop);
    }
}
