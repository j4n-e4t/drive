use crate::dav::Entry;
use crate::error::{Error, Result};
use std::collections::{HashMap, HashSet};

/// The versions a local change was based on.
#[derive(Debug, Clone, PartialEq)]
pub struct Version { pub content: String, pub parent: String, pub name: String }

impl Entry {
    pub fn version(&self) -> Version {
        Version { content: self.etag.clone(), parent: self.parent.clone(), name: self.name().into() }
    }

    pub fn matches(&self, base: &Version) -> bool { base.content == self.etag && self.matches_metadata(base) }

    /// A pin is not part of the version, so it never invalidates an outstanding edit.
    pub fn matches_metadata(&self, base: &Version) -> bool { base.parent == self.parent && base.name == self.name() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Anchor { generation: uuid::Uuid, revision: u64 }

/// What is known about the server. `listings` has the version of every folder whose children are known.
pub struct Index {
    pub items: HashMap<String, Entry>,
    pub listings: HashMap<String, String>,
    children: HashMap<String, HashSet<String>>,
    revision: u64,
    changed: HashMap<String, u64>,
    removed: HashMap<String, u64>,
    generation: uuid::Uuid,
    /// Rows that differ from the database.
    pub touched: HashSet<String>,
}

impl Default for Index {
    fn default() -> Self { Self::restore([], []) }
}

impl Index {
    pub fn restore(items: impl IntoIterator<Item = Entry>, listings: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut index = Self {
            items: HashMap::new(), listings: listings.into_iter().collect(), children: HashMap::new(), revision: 0,
            changed: HashMap::new(), removed: HashMap::new(), generation: uuid::Uuid::new_v4(), touched: HashSet::new(),
        };
        for entry in items { index.insert(entry); }
        index
    }

    fn insert(&mut self, entry: Entry) {
        if entry.id != Entry::ROOT {
            if let Some(old) = self.items.get(&entry.id).filter(|old| old.parent != entry.parent)
                && let Some(siblings) = self.children.get_mut(&old.parent) { siblings.remove(&entry.id); }
            self.children.entry(entry.parent.clone()).or_default().insert(entry.id.clone());
        }
        self.items.insert(entry.id.clone(), entry);
    }

    pub fn anchor(&self) -> Anchor { Anchor { generation: self.generation, revision: self.revision } }

    pub fn lookup(&self, id: &str) -> Result<&Entry> { self.items.get(id).ok_or(Error::NoSuchItem) }

    pub fn children(&self, id: &str) -> impl Iterator<Item = &Entry> {
        self.children.get(id).into_iter().flatten().filter_map(|child| self.items.get(child))
    }

    fn descendants(&self, id: &str) -> Vec<String> {
        let mut all = Vec::new();
        let mut next = vec![id.to_string()];
        while let Some(id) = next.pop() {
            next.extend(self.children.get(&id).into_iter().flatten().cloned());
            all.push(id);
        }
        all
    }

    fn change(&mut self, id: &str) {
        self.revision += 1;
        self.changed.insert(id.into(), self.revision);
        self.removed.remove(id);
        self.touched.insert(id.into());
    }

    pub fn put(&mut self, mut entry: Entry) {
        if let Some(old) = self.items.get(&entry.id) {
            entry.pinned = old.pinned;
            if *old == entry { return; }
            if old.folder && old.path != entry.path {
                let depth = old.path.len();
                for id in self.descendants(&entry.id).into_iter().skip(1) {
                    let child = self.items.get_mut(&id).expect("children are items");
                    child.path = [entry.path.as_slice(), &child.path[depth..]].concat();
                    self.touched.insert(id);
                }
            }
        }
        let id = entry.id.clone();
        self.insert(entry);
        self.change(&id);
    }

    pub fn pin(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.items.get_mut(id).ok_or(Error::NoSuchItem)?.pinned = enabled;
        self.change(id);
        Ok(())
    }

    /// Also forgets everything inside.
    pub fn remove(&mut self, id: &str) {
        for id in self.descendants(id) {
            let Some(entry) = self.items.remove(&id) else { continue };
            if let Some(siblings) = self.children.get_mut(&entry.parent) { siblings.remove(&id); }
            self.children.remove(&id);
            self.listings.remove(&id);
            self.changed.remove(&id);
            self.revision += 1;
            self.removed.insert(id.clone(), self.revision);
            self.touched.insert(id);
        }
    }

    /// Takes over the listing of one folder.
    pub fn merge(&mut self, listing: Vec<Entry>) {
        let folder = &listing[0];
        if self.listings.get(&folder.id) != Some(&folder.etag) {
            self.listings.insert(folder.id.clone(), folder.etag.clone());
            self.touched.insert(folder.id.clone());
            self.revision += 1;
        }
        let current: HashSet<&str> = listing.iter().map(|entry| entry.id.as_str()).collect();
        let gone: Vec<String> = self.children.get(&folder.id).into_iter().flatten()
            .filter(|id| !current.contains(id.as_str())).cloned().collect();
        for id in gone { self.remove(&id); }
        for entry in listing { self.put(entry); }
    }

    /// Everything that changed since the anchor: updated items and the IDs of removed ones.
    pub fn changes(&self, anchor: &Anchor) -> Result<(Vec<Entry>, Vec<String>)> {
        if anchor.generation != self.generation || anchor.revision > self.revision { return Err(Error::SyncAnchorExpired); }
        let updates = self.changed.iter().filter(|(id, revision)| **revision > anchor.revision && *id != Entry::ROOT)
            .filter_map(|(id, _)| self.items.get(id).cloned()).collect();
        let removed = self.removed.iter().filter(|(_, revision)| **revision > anchor.revision)
            .map(|(id, _)| id.clone()).collect();
        Ok((updates, removed))
    }

    /// Change history is only needed until the replica has taken it over.
    pub fn forget_changes(&mut self) {
        self.changed.clear();
        self.removed.clear();
    }
}
