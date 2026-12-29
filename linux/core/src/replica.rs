//! What the user sees: the server state from the index plus local changes that are not
//! uploaded yet. On macOS, the system keeps this for a File Provider.

use crate::content::Content;
use crate::dav::{Entry, Time, now, valid_name};
use crate::error::{Error, Result, fail};
use crate::index::{Index, Version};
use crate::modification::split_extension;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const ROOT: u64 = 1;
/// Lets programs finish a series of changes, such as saving to a new file and renaming it.
const SETTLE: Duration = Duration::from_millis(1000);
/// Uploads a file that a program keeps open after this many times as long.
const OPEN: u32 = 30;

/// Why a change was not uploaded.
#[derive(Debug, Clone)]
pub struct Fault { pub error: Error, pub retry: Option<Instant> }

impl Fault {
    fn waits(&self, now: Instant) -> bool { self.retry.is_none_or(|retry| retry > now) }
}

#[derive(Clone)]
pub struct Node {
    pub ino: u64,
    /// None until the item is uploaded.
    pub remote: Option<String>,
    pub parent: u64,
    pub name: String,
    pub folder: bool,
    /// The parent ID and name on the server that a local move started from.
    pub base: Option<(String, String)>,
    /// The version that the local contents are based on.
    pub etag: String,
    pub size: u64,
    pub modified: Time,
    /// The contents changed here.
    pub dirty: bool,
    /// Deleted on the server, but kept because of local changes.
    pub gone: bool,
    pub content: Option<Arc<Content>>,
    pub fault: Option<Fault>,
    pub download_fault: Option<Error>,
    pub changed: Instant,
    /// A change is being applied on the server.
    pub busy: bool,
}

impl Node {
    fn new(ino: u64, parent: u64, name: &str, folder: bool) -> Self {
        Self {
            ino, remote: None, parent, name: name.into(), folder, base: None, etag: String::new(), size: 0,
            modified: now(), dirty: false, gone: false, content: None, fault: None, download_fault: None,
            changed: Instant::now(), busy: false,
        }
    }

    pub fn len(&self) -> u64 { self.content.as_ref().map_or(self.size, |content| content.len()) }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    fn complete(&self) -> bool { self.content.as_ref().is_some_and(|content| content.is_complete()) }
}

/// A local deletion that is not on the server yet.
#[derive(Clone)]
pub struct Tomb { pub version: Version, pub folder: bool, pub fault: Option<Fault>, pub changed: Instant, pub busy: bool }

#[derive(Default, Clone, Copy)]
struct Opens { all: u32, writers: u32 }

/// A snapshot of a local change to apply on the server.
#[derive(Clone)]
pub struct Job {
    pub ino: u64,
    pub remote: Option<String>,
    pub parent: String,
    pub name: String,
    pub folder: bool,
    pub renamed: bool,
    pub reparented: bool,
    pub etag: String,
    pub dirty: bool,
    pub content: Option<Arc<Content>>,
    pub generation: u64,
    pub size: u64,
    pub modified: Time,
}

pub enum Work { Delete(String, Tomb), Change(Job), /** Items wait for each other's names. */ Detour(Job) }
pub enum Next { Run(Work), At(Instant), Idle }

/// A change that is being sent. Others that touch the same names or folders wait for it.
struct Running { ino: Option<u64>, remote: Option<String>, parent: String, name: String, /** On the server now. */ origin: Option<String> }

enum Ready { Now, At(Instant), /** Waits for another node or an unknown one. */ Blocked(Option<u64>) }

pub struct Replica {
    pub index: Index,
    pub nodes: HashMap<u64, Node>,
    children: HashMap<u64, BTreeMap<String, u64>>,
    by_remote: HashMap<String, u64>,
    pub tombs: BTreeMap<String, Tomb>,
    /// Nodes without a name that are still open.
    orphans: HashMap<u64, Node>,
    opens: HashMap<u64, Opens>,
    pending: BTreeSet<u64>,
    running: Vec<Running>,
    next_ino: u64,
    /// Items whose upload finished while a listing was on its way. The listing may be older.
    recent: HashSet<String>,
    /// Folders with items that could not get their name yet.
    deferred: BTreeSet<String>,
    database: Connection,
    touched: HashSet<u64>,
    touched_tombs: HashSet<String>,
    contents: PathBuf,
    /// How long nothing may change before an upload.
    pub settle: Duration,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS items (id TEXT PRIMARY KEY, parent TEXT NOT NULL, path TEXT NOT NULL, folder INTEGER NOT NULL,
    etag TEXT NOT NULL, size INTEGER, modified INTEGER, pinned INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS listings (id TEXT PRIMARY KEY, etag TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS nodes (ino INTEGER PRIMARY KEY, remote TEXT, parent INTEGER NOT NULL, name TEXT NOT NULL,
    folder INTEGER NOT NULL, base_parent TEXT, base_name TEXT, etag TEXT NOT NULL, size INTEGER NOT NULL,
    modified INTEGER NOT NULL, dirty INTEGER NOT NULL, gone INTEGER NOT NULL, complete INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS tombs (id TEXT PRIMARY KEY, etag TEXT NOT NULL, parent TEXT NOT NULL, name TEXT NOT NULL, folder INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY CHECK (id = 0), next_ino INTEGER NOT NULL);
";

impl Replica {
    pub fn open(database: &Path, contents: &Path) -> Result<Self> {
        std::fs::create_dir_all(contents)?;
        let database = Connection::open(database)?;
        database.execute_batch(SCHEMA)?;
        let index = {
            let mut items = database.prepare("SELECT id, parent, path, folder, etag, size, modified, pinned FROM items")?;
            let items = items.query_map([], |row| Ok((row.get::<_, String>(2)?, Entry {
                id: row.get(0)?, parent: row.get(1)?, path: Vec::new(), folder: row.get(3)?, etag: row.get(4)?,
                size: row.get(5)?, modified: row.get(6)?, pinned: row.get(7)?,
            })))?.map(|row| {
                let (path, entry) = row?;
                Ok(Entry { path: serde_json::from_str(&path)?, ..entry })
            }).collect::<Result<Vec<_>>>()?;
            let mut listings = database.prepare("SELECT id, etag FROM listings")?;
            let listings = listings.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
            Index::restore(items, listings)
        };
        let nodes = {
            let mut nodes = database.prepare("SELECT ino, remote, parent, name, folder, base_parent, base_name, etag, size, modified, dirty, gone, complete FROM nodes")?;
            nodes.query_map([], |row| {
                let base: (Option<String>, Option<String>) = (row.get(5)?, row.get(6)?);
                let node = Node {
                    remote: row.get(1)?, base: base.0.zip(base.1), etag: row.get(7)?, size: row.get(8)?, modified: row.get(9)?,
                    dirty: row.get(10)?, gone: row.get(11)?, ..Node::new(row.get(0)?, row.get(2)?, &row.get::<_, String>(3)?, row.get(4)?)
                };
                Ok((node, row.get::<_, bool>(12)?))
            })?.collect::<Result<Vec<_>, _>>()?
        };
        let tombs = {
            let mut tombs = database.prepare("SELECT id, etag, parent, name, folder FROM tombs")?;
            tombs.query_map([], |row| Ok((row.get(0)?, Tomb {
                version: Version { content: row.get(1)?, parent: row.get(2)?, name: row.get(3)? }, folder: row.get(4)?,
                fault: None, changed: Instant::now(), busy: false,
            })))?.collect::<Result<BTreeMap<_, _>, _>>()?
        };
        let next_ino = database.query_row("SELECT next_ino FROM counter", [], |row| row.get(0)).unwrap_or(ROOT + 1);
        let mut replica = Self {
            index, nodes: HashMap::new(), children: HashMap::new(), by_remote: HashMap::new(), tombs,
            orphans: HashMap::new(), opens: HashMap::new(), pending: BTreeSet::new(), running: Vec::new(), next_ino, recent: HashSet::new(),
            deferred: BTreeSet::new(), database, touched: HashSet::new(), touched_tombs: HashSet::new(), contents: contents.into(),
            settle: SETTLE,
        };
        let mut known = HashSet::new();
        for (mut node, complete) in nodes {
            if complete || node.dirty {
                match Content::open(contents, node.ino, node.remote.as_deref().unwrap_or(""), &node.etag) {
                    // Cut off by a crash. The server still has this version.
                    Ok(content) if !node.dirty && content.len() != node.size => {}
                    Ok(content) => { known.insert(node.ino); node.content = Some(content); }
                    // Never upload an empty file in place of lost contents.
                    Err(error) => {
                        eprintln!("The local copy of {} is lost: {error}", node.name);
                        node.dirty = false;
                        node.etag.clear();
                        if node.remote.is_none() { replica.touched.insert(node.ino); continue; }
                    }
                }
            }
            replica.children.entry(node.parent).or_default().insert(node.name.clone(), node.ino);
            if let Some(remote) = &node.remote { replica.by_remote.insert(remote.clone(), node.ino); }
            replica.next_ino = replica.next_ino.max(node.ino + 1);
            replica.nodes.insert(node.ino, node);
        }
        if let std::collections::hash_map::Entry::Vacant(root) = replica.nodes.entry(ROOT) {
            root.insert(Node { remote: Some(Entry::ROOT.into()), parent: ROOT, ..Node::new(ROOT, ROOT, "", true) });
            replica.by_remote.insert(Entry::ROOT.into(), ROOT);
            replica.touched.insert(ROOT);
        }
        if let Some(top) = replica.children.get_mut(&ROOT) { top.remove(""); }
        // Incomplete downloads of the last run.
        for file in std::fs::read_dir(contents)?.flatten() {
            let ino = file.file_name().to_string_lossy().parse::<u64>().ok();
            if ino.is_none_or(|ino| !known.contains(&ino)) { let _ = std::fs::remove_file(file.path()); }
        }
        replica.reconcile();
        for ino in replica.nodes.keys().copied().collect::<Vec<_>>() { replica.note(ino); }
        replica.commit()?;
        Ok(replica)
    }

    /// Writes all changes since the last commit in one transaction.
    pub fn commit(&mut self) -> Result<()> {
        if self.touched.is_empty() && self.touched_tombs.is_empty() && self.index.touched.is_empty() { return Ok(()); }
        let transaction = self.database.transaction()?;
        for ino in &self.touched {
            match self.nodes.get(ino) {
                None => { transaction.prepare_cached("DELETE FROM nodes WHERE ino = ?")?.execute([ino])?; }
                Some(node) => {
                    let (base_parent, base_name) = node.base.clone().unzip();
                    transaction.prepare_cached("INSERT OR REPLACE INTO nodes VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")?.execute(params![
                        node.ino, node.remote, node.parent, node.name, node.folder, base_parent, base_name, node.etag, node.len(),
                        node.modified, node.dirty, node.gone, node.complete()])?;
                }
            }
        }
        for id in &self.touched_tombs {
            match self.tombs.get(id) {
                None => { transaction.prepare_cached("DELETE FROM tombs WHERE id = ?")?.execute([id])?; }
                Some(tomb) => {
                    transaction.prepare_cached("INSERT OR REPLACE INTO tombs VALUES (?, ?, ?, ?, ?)")?.execute(params![
                        id, tomb.version.content, tomb.version.parent, tomb.version.name, tomb.folder])?;
                }
            }
        }
        for id in &self.index.touched {
            match self.index.items.get(id) {
                None => { transaction.prepare_cached("DELETE FROM items WHERE id = ?")?.execute([id])?; }
                Some(entry) => {
                    transaction.prepare_cached("INSERT OR REPLACE INTO items VALUES (?, ?, ?, ?, ?, ?, ?, ?)")?.execute(params![
                        entry.id, entry.parent, serde_json::to_string(&entry.path)?, entry.folder, entry.etag, entry.size,
                        entry.modified, entry.pinned])?;
                }
            }
            match self.index.listings.get(id) {
                None => { transaction.prepare_cached("DELETE FROM listings WHERE id = ?")?.execute([id])?; }
                Some(etag) => { transaction.prepare_cached("INSERT OR REPLACE INTO listings VALUES (?, ?)")?.execute([id, etag])?; }
            }
        }
        transaction.prepare_cached("INSERT OR REPLACE INTO counter VALUES (0, ?)")?.execute([self.next_ino])?;
        transaction.commit()?;
        self.touched.clear();
        self.touched_tombs.clear();
        self.index.touched.clear();
        Ok(())
    }

    // MARK: Reading

    /// A named node, or one that is only open any more.
    pub fn node(&self, ino: u64) -> Result<&Node> {
        // The kernel looks up the name again after this error.
        self.nodes.get(&ino).or_else(|| self.orphans.get(&ino)).ok_or(Error::Io { code: libc::ESTALE, message: "Stale file".into() })
    }

    pub fn folder(&self, ino: u64) -> Result<&Node> {
        let node = self.node(ino)?;
        if node.folder { Ok(node) } else { Err(errno(libc::ENOTDIR)) }
    }

    /// Whether the children are known.
    pub fn is_listed(&self, node: &Node) -> bool {
        node.remote.as_ref().is_none_or(|id| self.index.listings.contains_key(id))
    }

    pub fn child(&self, parent: u64, name: &str) -> Option<&Node> {
        self.children.get(&parent)?.get(name).and_then(|ino| self.nodes.get(ino))
    }

    pub fn children(&self, parent: u64) -> impl Iterator<Item = &Node> {
        self.children.get(&parent).into_iter().flat_map(BTreeMap::values).filter_map(|ino| self.nodes.get(ino))
    }

    pub fn by_remote(&self, id: &str) -> Option<&Node> { self.by_remote.get(id).and_then(|ino| self.nodes.get(ino)) }

    /// Relative to the root of the account.
    pub fn path(&self, ino: u64) -> PathBuf {
        let mut names = Vec::new();
        let mut current = ino;
        while current != ROOT && let Some(node) = self.nodes.get(&current) {
            names.push(node.name.as_str());
            current = node.parent;
            if names.len() > self.nodes.len() { break; }
        }
        names.iter().rev().collect()
    }

    pub fn is_pinned(&self, ino: u64) -> bool {
        self.nodes.get(&ino).and_then(|node| node.remote.as_ref()).and_then(|id| self.index.items.get(id)).is_some_and(|entry| entry.pinned)
    }

    /// Pinned itself or by a folder around it.
    pub fn is_kept(&self, ino: u64) -> bool {
        let mut current = ino;
        loop {
            if self.is_pinned(current) { return true; }
            if current == ROOT { return false; }
            let Some(node) = self.nodes.get(&current) else { return false };
            current = node.parent;
        }
    }

    pub fn is_pending(&self, ino: u64) -> bool { self.pending.contains(&ino) }
    pub fn pending(&self) -> impl Iterator<Item = &Node> { self.pending.iter().filter_map(|ino| self.nodes.get(ino)) }

    fn depth(&self, ino: u64) -> usize { self.path(ino).components().count() }

    fn moved(&self, node: &Node) -> bool {
        node.base.as_ref().is_some_and(|(parent, name)| *name != node.name || self.remote_of(node.parent) != Some(parent))
    }

    fn remote_of(&self, ino: u64) -> Option<&String> { self.nodes.get(&ino)?.remote.as_ref() }

    // MARK: Bookkeeping

    fn note(&mut self, ino: u64) {
        self.touched.insert(ino);
        let needed = self.nodes.get(&ino)
            .is_some_and(|node| ino != ROOT && (node.remote.is_none() || node.dirty || self.moved(node)));
        if needed { self.pending.insert(ino); } else { self.pending.remove(&ino); }
    }

    fn touch_node(&mut self, ino: u64) {
        if let Some(node) = self.nodes.get_mut(&ino) {
            node.changed = Instant::now();
            node.fault = None;
        }
        self.note(ino);
    }

    fn attach(&mut self, node: Node) {
        self.children.entry(node.parent).or_default().insert(node.name.clone(), node.ino);
        if let Some(remote) = &node.remote { self.by_remote.insert(remote.clone(), node.ino); }
        let ino = node.ino;
        self.nodes.insert(ino, node);
        self.note(ino);
    }

    fn detach_name(&mut self, ino: u64) {
        let Some(node) = self.nodes.get(&ino) else { return };
        if let Some(siblings) = self.children.get_mut(&node.parent) && siblings.get(&node.name) == Some(&ino) {
            siblings.remove(&node.name);
        }
    }

    /// Takes a node out of the tree. Programs that have it open can go on using it.
    fn unhook(&mut self, ino: u64) -> Option<Node> {
        self.detach_name(ino);
        let node = self.nodes.remove(&ino)?;
        if let Some(remote) = &node.remote && self.by_remote.get(remote) == Some(&ino) { self.by_remote.remove(remote); }
        self.note(ino);
        if let Some(content) = &node.content { content.discard(); }
        if self.opens.contains_key(&ino) { self.orphans.insert(ino, node.clone()); }
        Some(node)
    }

    /// Removes a node that no longer exists on the server.
    fn drop_node(&mut self, ino: u64) {
        if self.unhook(ino).is_none() { return; }
        for child in self.children.remove(&ino).into_iter().flat_map(BTreeMap::into_values).collect::<Vec<_>>() { self.drop_node(child); }
    }

    fn free_name(&self, parent: u64, name: &str) -> String {
        let (stem, extension) = split_extension(name);
        let remote = self.remote_of(parent).cloned().unwrap_or_default();
        let known: HashSet<&str> = self.index.children(&remote).map(Entry::name).collect();
        (2..).map(|number| format!("{stem} {number}{extension}"))
            .find(|name| self.child(parent, name).is_none() && !known.contains(name.as_str())).expect("numbers do not run out")
    }

    fn next_ino(&mut self) -> u64 {
        self.next_ino += 1;
        self.next_ino - 1
    }

    // MARK: Changes by programs

    fn check_name(&self, parent: u64, name: &str) -> Result<()> {
        let folder = self.folder(parent)?;
        if !valid_name(name) { return Err(errno(libc::EINVAL)); }
        if name.len() > 255 { return Err(errno(libc::ENAMETOOLONG)); }
        if !self.nodes.contains_key(&folder.ino) { return Err(errno(libc::ENOENT)); }
        // Deleted files go to the trash of Nextcloud. A trash folder in here would be uploaded.
        if parent == ROOT && (name == ".Trash" || name.starts_with(".Trash-")) { return Err(errno(libc::EPERM)); }
        Ok(())
    }

    pub fn create(&mut self, parent: u64, name: &str, folder: bool) -> Result<u64> {
        self.check_name(parent, name)?;
        if self.child(parent, name).is_some() { return Err(errno(libc::EEXIST)); }
        let ino = self.next_ino();
        let mut node = Node::new(ino, parent, name, folder);
        if !folder {
            node.content = Some(Content::create(&self.contents, ino, "", "", 0)?);
            node.dirty = true;
        }
        self.attach(node);
        self.modify_folder(parent);
        Ok(ino)
    }

    fn modify_folder(&mut self, ino: u64) {
        if let Some(node) = self.nodes.get_mut(&ino) { node.modified = now(); }
    }

    /// A new local item takes the place of a remote one, as when a program saves to a new file
    /// and renames it. Keeping the identity keeps versions, shares and conflict detection.
    fn take_over(&mut self, ino: u64, old: &Node) {
        let (Some(remote), Some(base)) = (old.remote.clone(), old.base.clone()) else { return };
        let node = self.nodes.get_mut(&ino).expect("the caller has it");
        node.remote = Some(remote.clone());
        node.base = Some(base);
        node.etag = old.etag.clone();
        node.gone = old.gone;
        node.dirty = true;
        self.by_remote.insert(remote, ino);
        self.touch_node(ino);
    }

    /// Deletes a node and remembers to delete it on the server.
    fn bury(&mut self, ino: u64) {
        let Some(node) = self.unhook(ino) else { return };
        self.children.remove(&ino);
        self.modify_folder(node.parent);
        let (Some(remote), Some((parent, name))) = (node.remote.clone(), node.base.clone()) else { return };
        if !self.index.items.contains_key(&remote) { return; }
        // The program renamed the original away and saved a new file under its name.
        let heir = self.by_remote.get(&parent).and_then(|parent| self.child(*parent, &name))
            .filter(|heir| heir.remote.is_none() && !heir.folder && !node.folder).map(|heir| heir.ino);
        if let Some(heir) = heir { return self.take_over(heir, &node); }
        self.tombs.insert(remote.clone(), Tomb {
            version: Version { content: node.etag, parent, name }, folder: node.folder, fault: None, changed: Instant::now(), busy: false,
        });
        self.touched_tombs.insert(remote);
    }

    pub fn delete(&mut self, parent: u64, name: &str, folder: bool) -> Result<()> {
        self.folder(parent)?;
        let node = self.child(parent, name).ok_or(errno(libc::ENOENT))?;
        match (node.folder, folder) {
            (true, false) => return Err(errno(libc::EISDIR)),
            (false, true) => return Err(errno(libc::ENOTDIR)),
            (true, true) if self.children(node.ino).next().is_some() => return Err(errno(libc::ENOTEMPTY)),
            _ => {}
        }
        self.bury(node.ino);
        Ok(())
    }

    pub fn rename(&mut self, parent: u64, name: &str, new_parent: u64, new_name: &str, replace: bool) -> Result<()> {
        self.folder(parent)?;
        self.check_name(new_parent, new_name)?;
        let node = self.child(parent, name).ok_or(errno(libc::ENOENT))?;
        let (ino, folder, new) = (node.ino, node.folder, node.remote.is_none());
        let mut ancestor = new_parent;
        while ancestor != ROOT {
            if ancestor == ino { return Err(errno(libc::EINVAL)); }
            ancestor = self.nodes.get(&ancestor).ok_or(errno(libc::ENOENT))?.parent;
        }
        if let Some(target) = self.child(new_parent, new_name) {
            if target.ino == ino { return Ok(()); }
            if !replace { return Err(errno(libc::EEXIST)); }
            let old = target.clone();
            if !folder && !old.folder && new && old.remote.is_some() {
                self.unhook(old.ino);
                self.take_over(ino, &old);
            } else {
                self.delete(new_parent, new_name, folder)?;
            }
        }
        self.detach_name(ino);
        let node = self.nodes.get_mut(&ino).expect("just looked up");
        node.parent = new_parent;
        node.name = new_name.into();
        self.children.entry(new_parent).or_default().insert(new_name.into(), ino);
        self.touch_node(ino);
        self.modify_folder(parent);
        self.modify_folder(new_parent);
        Ok(())
    }

    /// The contents of a file, which may still have to be downloaded.
    pub fn content(&mut self, ino: u64) -> Result<Arc<Content>> {
        let node = self.node(ino)?;
        if node.folder { return Err(errno(libc::EISDIR)); }
        if let Some(content) = &node.content { return Ok(content.clone()); }
        let content = Content::create(&self.contents, ino, node.remote.as_deref().unwrap_or(""), &node.etag, node.size)?;
        let node = self.nodes.get_mut(&ino).or_else(|| self.orphans.get_mut(&ino)).expect("just looked up");
        node.content = Some(content.clone());
        Ok(content)
    }

    pub fn opened(&mut self, ino: u64, writes: bool) {
        let opens = self.opens.entry(ino).or_default();
        opens.all += 1;
        opens.writers += u32::from(writes);
    }

    pub fn closed(&mut self, ino: u64, writes: bool) {
        let Some(opens) = self.opens.get_mut(&ino) else { return };
        opens.all -= 1;
        opens.writers -= u32::from(writes);
        let writers = opens.writers;
        if opens.all == 0 {
            self.opens.remove(&ino);
            self.orphans.remove(&ino);
        }
        if writes && writers == 0 {
            if self.nodes.get(&ino).is_some_and(|node| node.dirty) { self.touched.insert(ino); }
            self.settle(ino);
        }
    }

    pub fn is_open(&self, ino: u64) -> bool { self.opens.contains_key(&ino) }
    fn writers(&self, ino: u64) -> bool { self.opens.get(&ino).is_some_and(|opens| opens.writers > 0) }

    /// Call after every change of the contents. Returns whether this is the first one.
    pub fn edited(&mut self, ino: u64) -> bool {
        let Some(node) = self.nodes.get_mut(&ino).or_else(|| self.orphans.get_mut(&ino)) else { return false };
        node.modified = now();
        node.changed = Instant::now();
        node.fault = None;
        if std::mem::replace(&mut node.dirty, true) { return false; }
        if self.nodes.contains_key(&ino) { self.note(ino); }
        true
    }

    pub fn set_modified(&mut self, ino: u64, modified: Time) {
        // Dates are not stored on Nextcloud, so only a file that will be uploaded has its own.
        if let Some(node) = self.nodes.get_mut(&ino) && node.dirty {
            node.modified = modified;
            self.touched.insert(ino);
        }
    }

    // MARK: Changes by the server

    pub fn begin_listing(&mut self) { self.recent.clear(); }

    /// Takes over a listing, except for items that this computer changed after it was requested.
    pub fn merge(&mut self, mut listing: Vec<Entry>) {
        let id = listing[0].id.clone();
        // Also those that are missing in the listing, because they were created after it.
        let outdated = listing.iter().map(|entry| &entry.id).chain(self.index.children(&id).map(|entry| &entry.id)).any(|id| self.recent.contains(id));
        if !outdated { return self.index.merge(listing); }
        if self.recent.contains(&id) {
            let Some(folder) = self.index.items.get(&id).cloned() else { return };
            let depth = listing[0].path.len();
            for entry in &mut listing[1..] { entry.path = [folder.path.as_slice(), &entry.path[depth..]].concat(); }
            listing[0] = folder;
        }
        listing.retain(|entry| entry.id == id || !self.recent.contains(&entry.id));
        listing.extend(self.index.children(&id).filter(|entry| self.recent.contains(&entry.id)).cloned());
        self.index.merge(listing);
        // Not the whole truth, so the next refresh looks again.
        self.look_again(id);
    }

    /// Records the result of an own change.
    pub fn record(&mut self, entry: Entry) {
        self.recent.insert(entry.id.clone());
        let (id, parent) = (entry.id.clone(), entry.parent.clone());
        let known = self.index.items.get(&id);
        // A refresh during the change may know something newer, like another change, a deletion or a new folder at this
        // path. It would not look there again, so this makes sure that the next one does.
        let same = known.is_some_and(|known| known.parent == parent && known.etag == entry.etag && known.path == entry.path);
        let folders = [known.map_or(&parent, |known| &known.parent), &id].map(String::clone);
        self.index.put(entry);
        if !same { for folder in folders { self.look_again(folder); } }
        if parent != Entry::ROOT && !self.index.items.contains_key(&parent) { self.index.follow(&id, &parent); }
    }

    /// Lists a folder again with the next refresh, if it is known.
    fn look_again(&mut self, folder: String) {
        let Some(listing) = self.index.listings.get_mut(&folder) else { return };
        listing.clear();
        self.index.touched.insert(folder);
    }

    pub fn forget(&mut self, id: &str) {
        self.recent.insert(id.into());
        self.index.remove(id);
        if self.tombs.remove(id).is_some() { self.touched_tombs.insert(id.into()); }
    }

    /// Brings the nodes up to date with the index. `complete` if all folders were just listed. Before that,
    /// a missing item may only have moved.
    pub fn apply(&mut self, complete: bool) {
        let removed = if complete { self.index.take_removed() } else { Vec::new() };
        let updates = self.index.take_updates();
        self.apply_changes(updates, removed);
        for folder in std::mem::take(&mut self.deferred) { self.add_children(&folder); }
    }

    /// The same after a restart, when it is not known what changed.
    fn reconcile(&mut self) {
        let updates = self.index.items.values().filter(|entry| entry.id != Entry::ROOT).cloned().collect();
        let removed = self.by_remote.keys().chain(self.tombs.keys())
            .filter(|id| *id != Entry::ROOT && !self.index.items.contains_key(*id)).cloned().collect();
        self.apply_changes(updates, removed);
    }

    fn apply_changes(&mut self, mut updates: Vec<Entry>, removed: Vec<String>) {
        for id in &removed {
            if self.tombs.remove(id).is_some() { self.touched_tombs.insert(id.clone()); }
        }
        let mut removed: Vec<_> = removed.iter().filter_map(|id| self.by_remote.get(id)).map(|ino| (self.depth(*ino), *ino)).collect();
        removed.sort_by(|a, b| b.cmp(a));
        for (_, ino) in removed { self.vanish(ino); }

        updates.sort_by_key(|entry| entry.path.len());
        let mut moves = Vec::new();
        let mut added = Vec::new();
        let mut known = Vec::new();
        for entry in updates {
            let Some(ino) = self.by_remote.get(&entry.id).copied() else { added.push(entry); continue };
            let parent = self.by_remote.get(&entry.parent).copied();
            let local_parent = self.remote_of(self.nodes[&ino].parent).cloned();
            let node = self.nodes.get_mut(&ino).expect("indexed nodes exist");
            let (base_parent, base_name) = node.base.clone().unwrap_or_default();
            // Only what did not change here follows the server.
            let target = (
                if local_parent.as_ref() == Some(&base_parent) { parent.unwrap_or(node.parent) } else { node.parent },
                if node.name == base_name { entry.name().to_string() } else { node.name.clone() },
            );
            let base = Some((entry.parent.clone(), entry.name().into()));
            let changed = node.base != base || node.gone;
            node.base = base;
            node.gone = false;
            if node.folder { node.modified = entry.modified.unwrap_or(node.modified); }
            if target != (node.parent, node.name.clone()) {
                self.detach_name(ino);
                moves.push((ino, target));
            }
            if changed { self.note(ino); }
            known.push(ino);
        }
        for (ino, (parent, name)) in moves {
            self.untangle(ino, parent);
            self.make_room(parent, &name);
            let node = self.nodes.get_mut(&ino).expect("nothing was removed");
            node.parent = parent;
            node.name = name.clone();
            self.children.entry(parent).or_default().insert(name, ino);
            self.note(ino);
        }
        for ino in known { self.settle(ino); }
        for entry in added { self.add(entry); }
    }

    /// The server moved a folder into one that was moved into it here at the same time. Undoes the move here,
    /// because Nextcloud would refuse it.
    fn untangle(&mut self, ino: u64, parent: u64) {
        loop {
            let mut chain = Vec::new();
            let mut place = parent;
            while place != ino {
                if place == ROOT || chain.len() > self.nodes.len() { return; }
                chain.push(place);
                match self.nodes.get(&place) { Some(node) => place = node.parent, None => return }
            }
            // On the server they are not inside each other, so one of them was moved here.
            let moved = chain.iter().find_map(|place| {
                let node = &self.nodes[place];
                let (parent, name) = node.base.clone()?;
                let parent = self.by_remote.get(&parent).copied().unwrap_or(ROOT);
                (parent != node.parent).then_some((*place, parent, name))
            });
            let Some(first) = chain.first() else { return };
            let (place, parent, name) = moved.unwrap_or_else(|| (*first, ROOT, self.nodes[first].name.clone()));
            self.detach_name(place);
            // Its old place may be inside it by now. Every step puts one more folder back, so this ends.
            self.untangle(place, parent);
            self.make_room(parent, &name);
            let node = self.nodes.get_mut(&place).expect("just looked up");
            node.parent = parent;
            node.name = name.clone();
            self.children.entry(parent).or_default().insert(name, place);
            self.note(place);
            self.note_children(place);
        }
    }

    /// A remote item has the name of a local one that is not uploaded yet.
    fn make_room(&mut self, parent: u64, name: &str) {
        let Some(occupant) = self.child(parent, name).map(|node| node.ino) else { return };
        let free = self.free_name(parent, name);
        self.detach_name(occupant);
        self.nodes.get_mut(&occupant).expect("just looked up").name = free.clone();
        self.children.entry(parent).or_default().insert(free, occupant);
        self.touch_node(occupant);
    }

    fn add(&mut self, entry: Entry) {
        if self.tombs.contains_key(&entry.id) || self.by_remote.contains_key(&entry.id) { return; }
        let Some(parent) = self.by_remote.get(&entry.parent).copied() else { return };
        if let Some(occupant) = self.child(parent, entry.name()) {
            if occupant.folder == entry.folder {
                if occupant.remote.is_none() {
                    // Creating it shows whether both are the same, such as after a lost confirmation.
                    self.deferred.insert(entry.parent);
                    return;
                }
                // A changed file whose original was deleted. Now it is a change of the file that replaced it.
                if occupant.gone && !occupant.folder { return self.adopt(occupant.ino, entry); }
            }
            self.make_room(parent, entry.name());
        }
        let ino = self.next_ino();
        let folder = entry.folder.then(|| entry.id.clone());
        self.attach(Node {
            remote: Some(entry.id.clone()), base: Some((entry.parent.clone(), entry.name().into())), etag: entry.etag.clone(),
            size: entry.size.unwrap_or(0), modified: entry.modified.unwrap_or(0), ..Node::new(ino, parent, entry.name(), entry.folder)
        });
        // Known already if the folder was only away for a while.
        if let Some(id) = folder { self.add_children(&id); }
    }

    fn adopt(&mut self, ino: u64, entry: Entry) {
        let node = self.nodes.get_mut(&ino).expect("the caller has it");
        let old = node.remote.replace(entry.id.clone());
        node.base = Some((entry.parent, entry.path.last().cloned().unwrap_or_default()));
        node.gone = false;
        if let Some(old) = old { self.by_remote.remove(&old); }
        self.by_remote.insert(entry.id, ino);
        self.note(ino);
    }

    /// Adds nodes for all known children, also for those that did not change.
    pub fn add_children(&mut self, id: &str) {
        for entry in self.index.children(id).cloned().collect::<Vec<_>>() { self.add(entry); }
    }

    /// The item was deleted on the server. Local changes survive that.
    fn vanish(&mut self, ino: u64) {
        let Some(node) = self.nodes.get(&ino) else { return };
        let filled = self.children(ino).next().is_some();
        if !(node.busy || node.dirty || filled || self.writers(ino)) { return self.drop_node(ino); }
        // A folder with changes inside is created again.
        if node.folder && !node.busy { return self.part(ino); }
        self.nodes.get_mut(&ino).expect("just looked up").gone = true;
        self.note(ino);
    }

    /// Makes this a new local item.
    fn part(&mut self, ino: u64) {
        let Some(node) = self.nodes.get_mut(&ino) else { return };
        let old = node.remote.take();
        node.base = None;
        node.gone = false;
        if let Some(old) = old { self.by_remote.remove(&old); }
        self.touch_node(ino);
        self.note_children(ino);
    }

    /// Their place on the server depends on the folder.
    fn note_children(&mut self, ino: u64) {
        for child in self.children(ino).map(|node| node.ino).collect::<Vec<_>>() { self.note(child); }
    }

    /// Lets go of an outdated copy, unless somebody is changing it.
    fn settle(&mut self, ino: u64) {
        let Some(node) = self.nodes.get(&ino) else { return };
        if node.folder || node.dirty || node.busy || self.writers(ino) { return; }
        let Some(remote) = &node.remote else { return };
        let Some(entry) = self.index.items.get(remote).cloned() else {
            if node.gone { self.drop_node(ino); }
            return;
        };
        if node.etag == entry.etag {
            let node = self.nodes.get_mut(&ino).expect("just looked up");
            node.modified = entry.modified.unwrap_or(node.modified);
            return;
        }
        // Another version is another file: whoever has the old one open keeps reading it.
        let old = self.unhook(ino).expect("just looked up");
        let new = Node {
            ino: self.next_ino(), etag: entry.etag, size: entry.size.unwrap_or(0), modified: entry.modified.unwrap_or(0),
            content: None, ..old
        };
        self.attach(new);
    }

    // MARK: Uploading

    fn readiness(&self, ino: u64, now: Instant) -> Ready {
        let node = &self.nodes[&ino];
        if node.busy || node.fault.as_ref().is_some_and(|fault| fault.waits(now)) { return Ready::Blocked(None); }
        let settled = node.changed + self.settle * if node.dirty && self.writers(ino) { OPEN } else { 1 };
        if settled > now { return Ready::At(settled); }
        let Some(parent) = self.nodes.get(&node.parent) else { return Ready::Blocked(None) };
        let Some(target) = &parent.remote else { return Ready::Blocked(Some(parent.ino)) };
        let origin = node.base.as_ref().map(|base| &base.0);
        if self.clashes(node.remote.as_ref(), target, &node.name, origin) { return Ready::Blocked(None); }
        if node.remote.is_some() && !self.moved(node) { return Ready::Now; }
        // The name is free on the server only after its last owner has moved away or is deleted.
        let owner = self.index.children(target).find(|entry| entry.name() == node.name && Some(&entry.id) != node.remote.as_ref());
        if let Some(owner) = owner {
            // A deleted folder goes when everything that was moved out of it has left, which may be this very item.
            if self.tombs.contains_key(&owner.id) { return Ready::Blocked(self.leaving(&owner.id)); }
            if let Some(other) = self.by_remote(&owner.id) && self.moved(other) { return Ready::Blocked(Some(other.ino)); }
        }
        // A folder cannot move into one that is still inside it on the server.
        let place = |id: &String| self.index.items.get(id).map(|entry| entry.path.as_slice());
        if let (Some(from), Some(to)) = (node.remote.as_ref().and_then(place), place(target)) && node.folder && to.starts_with(from) {
            return Ready::Blocked(None);
        }
        Ready::Now
    }

    /// Whether a running change has to finish first.
    fn clashes(&self, remote: Option<&String>, parent: &str, name: &str, origin: Option<&String>) -> bool {
        let inside = |place: &str, folder: &str| {
            let mut place = place;
            loop {
                if place == folder { return true; }
                match self.index.items.get(place) { Some(entry) if place != Entry::ROOT => place = &entry.parent, _ => return false }
            }
        };
        self.running.iter().any(|run| {
            (run.remote.is_some() && run.remote.as_ref() == remote) || (run.parent == parent && run.name == name)
                || run.remote.as_ref().is_some_and(|id| inside(parent, id) || origin.is_some_and(|origin| inside(origin, id)))
                || remote.is_some_and(|id| inside(&run.parent, id) || run.origin.as_ref().is_some_and(|origin| inside(origin, id)))
        })
    }

    fn leaving(&self, id: &str) -> Option<u64> {
        self.index.children(id).find_map(|child| self.by_remote.get(&child.id).copied().or_else(|| self.leaving(&child.id)))
    }

    pub fn next(&self, now: Instant) -> Next {
        let mut soonest: Option<Instant> = None;
        let mut wait = |time: Instant| soonest = Some(soonest.map_or(time, |other: Instant| other.min(time)));
        for (id, tomb) in &self.tombs {
            if tomb.busy { continue; }
            if let Some(fault) = &tomb.fault && fault.waits(now) {
                if let Some(retry) = fault.retry { wait(retry); }
                continue;
            }
            if tomb.changed + self.settle > now { wait(tomb.changed + self.settle); continue; }
            // What was inside is moved out or deleted first.
            let used = self.index.children(id).any(|child| self.tombs.contains_key(&child.id) || self.by_remote.contains_key(&child.id));
            let clash = self.index.items.get(id).is_some_and(|entry| self.clashes(Some(id), &entry.parent, entry.name(), None));
            if !used && !clash { return Next::Run(Work::Delete(id.clone(), tomb.clone())); }
        }
        let mut blocked = HashMap::new();
        for ino in &self.pending {
            match self.readiness(*ino, now) {
                Ready::Now => return Next::Run(Work::Change(self.job(*ino))),
                Ready::At(time) => wait(time),
                Ready::Blocked(by) => {
                    if let Some(retry) = self.nodes[ino].fault.as_ref().and_then(|fault| fault.retry) && retry > now { wait(retry); }
                    if let Some(by) = by { blocked.insert(*ino, by); }
                }
            }
        }
        if let Some(time) = soonest { return Next::At(time); }
        // Items that wait for each other's names. Move one out of the way.
        for start in blocked.keys() {
            let mut current = *start;
            for _ in 0..blocked.len() {
                let Some(next) = blocked.get(&current) else { break };
                current = *next;
                if current == *start {
                    if let Some(job) = self.detour(current) { return Next::Run(Work::Detour(job)); }
                    break;
                }
            }
        }
        Next::Idle
    }

    /// Only an item on the server occupies a name there. It goes as near to its new place as possible,
    /// because its old folder may be waiting to be deleted.
    fn detour(&self, ino: u64) -> Option<Job> {
        let node = &self.nodes[&ino];
        let from = self.index.items.get(node.remote.as_ref()?)?;
        let mut folder = self.nodes.get(&node.parent);
        let parent = loop {
            let Some(place) = folder else { break Entry::ROOT.into() };
            let known = place.remote.as_ref().and_then(|id| self.index.items.get(id));
            if let Some(entry) = known && !entry.path.starts_with(&from.path) { break entry.id.clone(); }
            folder = if place.ino == ROOT { None } else { self.nodes.get(&place.parent) };
        };
        if self.clashes(node.remote.as_ref(), &parent, &node.name, Some(&from.parent)) { return None; }
        Some(Job { parent, ..self.job(ino) })
    }

    fn job(&self, ino: u64) -> Job {
        let node = &self.nodes[&ino];
        let (base_parent, base_name) = node.base.clone().unzip();
        let parent = self.remote_of(node.parent).cloned().unwrap_or_default();
        Job {
            ino, remote: node.remote.clone(), renamed: base_name.is_some_and(|name| name != node.name),
            reparented: base_parent.is_some_and(|base| base != parent), parent, name: node.name.clone(), folder: node.folder,
            etag: node.etag.clone(), dirty: node.dirty, generation: node.content.as_ref().map_or(0, |content| content.generation()),
            content: node.content.clone(), size: node.len(), modified: node.modified,
        }
    }

    pub fn begin(&mut self, work: &Work) {
        match work {
            Work::Delete(id, tomb) => {
                if let Some(tomb) = self.tombs.get_mut(id) { tomb.busy = true; }
                let Version { parent, name, .. } = tomb.version.clone();
                self.running.push(Running { ino: None, remote: Some(id.clone()), parent, name, origin: None });
            }
            Work::Change(job) | Work::Detour(job) => {
                let Some(node) = self.nodes.get_mut(&job.ino) else { return };
                node.busy = true;
                self.running.push(Running {
                    ino: Some(job.ino), remote: job.remote.clone(), parent: job.parent.clone(), name: job.name.clone(),
                    origin: node.base.clone().map(|base| base.0),
                });
            }
        }
    }

    /// The item is on the server now, as `entry`. `uploaded` if its contents are the ones of the job,
    /// `fetch` if the server contents replace them.
    pub fn finish(&mut self, job: &Job, entry: Entry, uploaded: bool, fetch: bool) {
        self.running.retain(|run| run.ino != Some(job.ino));
        let (id, version) = (entry.id.clone(), entry.version());
        let modified = entry.modified;
        self.record(entry);
        if let Some(node) = self.nodes.get_mut(&job.ino) { node.busy = false; }
        let owner = self.nodes.get(&job.ino)
            .filter(|node| node.remote == job.remote || node.remote.as_ref() == Some(&id)).map(|node| node.ino);
        let Some(ino) = owner else {
            // Deleted or replaced here in the meantime.
            if let Some(tomb) = self.tombs.get_mut(&id) {
                tomb.version = version;
                self.touched_tombs.insert(id);
            } else if let Some(heir) = self.by_remote.get(&id).copied() {
                let node = self.nodes.get_mut(&heir).expect("indexed nodes exist");
                node.base = Some((version.parent, version.name));
                if uploaded { node.etag = version.content; }
                self.note(heir);
            } else {
                let tomb = Tomb { version, folder: job.folder, fault: None, changed: Instant::now(), busy: false };
                self.tombs.insert(id.clone(), tomb);
                self.touched_tombs.insert(id);
            }
            return self.apply(false);
        };
        if let Some(old) = &job.remote && *old != id { self.by_remote.remove(old); }
        if let Some(other) = self.by_remote.get(&id).copied() && other != ino {
            // A folder with this name was already there. Everything belongs into one.
            if self.subtree(other).contains(&ino) {
                // It cannot stay inside itself, so it goes where the server has it.
                let parent = self.by_remote.get(&version.parent).copied().unwrap_or(ROOT);
                self.detach_name(ino);
                self.untangle(other, parent);
                self.make_room(parent, &version.name);
                let node = self.nodes.get_mut(&ino).expect("just looked up");
                node.parent = parent;
                node.name = version.name.clone();
                self.children.entry(parent).or_default().insert(version.name.clone(), ino);
            }
            for child in self.children(other).map(|node| node.ino).collect::<Vec<_>>() {
                let name = self.nodes[&child].name.clone();
                self.make_room(ino, &name);
                self.detach_name(child);
                self.nodes.get_mut(&child).expect("just listed").parent = ino;
                self.children.entry(ino).or_default().insert(name, child);
            }
            if self.nodes.get(&other).is_some_and(|node| node.dirty) { self.part(other); } else { self.drop_node(other); }
        }
        self.by_remote.insert(id.clone(), ino);
        let node = self.nodes.get_mut(&ino).expect("just looked up");
        let unchanged = node.content.as_ref().is_none_or(|content| content.generation() == job.generation);
        node.remote = Some(id.clone());
        node.base = Some((version.parent, version.name));
        node.gone = false;
        node.fault = None;
        if uploaded { node.etag = version.content; }
        if (uploaded || fetch) && unchanged {
            node.dirty = false;
            node.modified = modified.unwrap_or(node.modified);
        }
        self.note(ino);
        if job.remote.as_deref() != Some(&*id) { self.note_children(ino); }
        self.settle(ino);
        self.apply(false);
    }

    /// The first half of a change is on the server: the item moved, but is not uploaded yet.
    pub fn rebase(&mut self, ino: u64, entry: Entry) {
        let version = entry.version();
        if let Some(node) = self.nodes.get_mut(&ino) && node.remote.as_ref() == Some(&entry.id) {
            node.base = Some((version.parent, version.name));
            self.note(ino);
        }
        self.record(entry);
    }

    /// The item is gone from the server and nothing here is worth keeping.
    pub fn finish_gone(&mut self, job: &Job) {
        self.running.retain(|run| run.ino != Some(job.ino));
        if let Some(node) = self.nodes.get_mut(&job.ino) {
            node.busy = false;
            // Unless it stands for another item by now.
            if node.remote == job.remote { self.vanish(job.ino); } else { self.note(job.ino); self.settle(job.ino); }
        }
        self.apply(false);
    }

    pub fn finish_error(&mut self, job: &Job, error: Error, retry: Option<Instant>) {
        self.running.retain(|run| run.ino != Some(job.ino));
        let gone = self.nodes.get(&job.ino).and_then(|node| node.remote.as_ref()).is_some_and(|id| !self.index.items.contains_key(id));
        if let Some(node) = self.nodes.get_mut(&job.ino) {
            node.busy = false;
            match &error {
                Error::Interrupted => node.changed = Instant::now(),
                Error::Collision(existing) => {
                    let name = node.name.clone();
                    let parent = node.parent;
                    self.record((**existing).clone());
                    if self.child(parent, &name).map(|node| node.ino) == Some(job.ino) { self.make_room(parent, &name); }
                }
                _ => node.fault = Some(Fault { error, retry }),
            }
            self.note(job.ino);
            if gone { self.vanish(job.ino); }
            // The server may have a new version since the change began.
            self.settle(job.ino);
        }
        self.apply(false);
    }

    pub fn finish_deletion(&mut self, id: &str, result: Result<()>, retry: Option<Instant>) {
        self.running.retain(|run| run.ino.is_some() || run.remote.as_deref() != Some(id));
        if let Some(tomb) = self.tombs.get_mut(id) { tomb.busy = false; }
        match result {
            Ok(()) | Err(Error::NoSuchItem) => self.forget(id),
            Err(Error::RejectedDeletion { entry, .. }) => {
                self.record(*entry);
                self.restore(id);
            }
            Err(Error::DirectoryNotEmpty) => self.restore(id),
            // It starts again in a moment.
            Err(Error::Interrupted) => if let Some(tomb) = self.tombs.get_mut(id) { tomb.changed = Instant::now(); },
            Err(error) => if let Some(tomb) = self.tombs.get_mut(id) { tomb.fault = Some(Fault { error, retry }); },
        }
        self.apply(false);
    }

    /// Brings back an item that must not be deleted, and the folders around it.
    fn restore(&mut self, id: &str) {
        if self.tombs.remove(id).is_none() { return; }
        self.touched_tombs.insert(id.into());
        let Some(entry) = self.index.items.get(id).cloned() else { return };
        self.restore(&entry.parent);
        // Something in there is not known yet.
        if entry.folder && self.index.listings.remove(id).is_some() { self.index.touched.insert(id.into()); }
        self.add(entry);
    }

    /// Lets everything that failed run again.
    pub fn retry(&mut self) {
        for node in self.nodes.values_mut() {
            node.fault = None;
            node.download_fault = None;
        }
        for tomb in self.tombs.values_mut() { tomb.fault = None; }
    }

    // MARK: Local copies

    /// Remembers that a download is complete.
    pub fn completed(&mut self, content: &Arc<Content>) {
        if self.nodes.get(&content.ino).and_then(|node| node.content.as_ref()).is_some_and(|own| Arc::ptr_eq(own, content)) {
            self.touched.insert(content.ino);
        }
    }

    pub fn can_evict(&self, node: &Node) -> bool {
        !node.folder && node.content.is_some() && node.remote.is_some() && !node.dirty && !node.busy && !node.gone
            && !self.is_open(node.ino) && !self.is_kept(node.ino)
    }

    /// Removes a download. The file stays visible.
    pub fn evict(&mut self, ino: u64) -> bool {
        if !self.nodes.get(&ino).is_some_and(|node| self.can_evict(node)) { return false; }
        if let Some(content) = self.nodes.get_mut(&ino).and_then(|node| node.content.take()) { content.discard(); }
        // A later download starts a new local file while the old one may still be deleted.
        let old = self.unhook(ino).expect("just looked up");
        let new = Node { ino: self.next_ino(), ..old };
        self.attach(new);
        true
    }

    pub fn subtree(&self, ino: u64) -> Vec<u64> {
        let mut all = vec![ino];
        let mut position = 0;
        while position < all.len() {
            all.extend(self.children(all[position]).map(|node| node.ino));
            position += 1;
        }
        all
    }
}

pub fn errno(code: i32) -> Error {
    Error::Io { code, message: std::io::Error::from_raw_os_error(code).to_string() }
}

pub fn unavailable<T>() -> Result<T> { fail("This item is not available right now.") }
