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

fn join(folder: &Entry, item: &Entry) -> Vec<String> { [folder.path.as_slice(), &[item.name().into()]].concat() }

/// What is known about the server. `listings` has the version of every folder whose children are known.
pub struct Index {
    pub items: HashMap<String, Entry>,
    pub listings: HashMap<String, String>,
    children: HashMap<String, HashSet<String>>,
    changed: HashSet<String>,
    /// Not in their old folder any more. They may turn up in another one.
    removed: HashMap<String, Removed>,
    removals: u64,
    /// Rows that differ from the database.
    pub touched: HashSet<String>,
}

struct Removed {
    entry: Entry,
    /// The version of the known children, if there was one.
    listing: Option<String>,
    /// The same for everything that disappeared together with its folder.
    removal: u64,
}

impl Default for Index {
    fn default() -> Self { Self::restore([], []) }
}

impl Index {
    pub fn restore(items: impl IntoIterator<Item = Entry>, listings: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut index = Self {
            items: HashMap::new(), listings: listings.into_iter().collect(), children: HashMap::new(),
            changed: HashSet::new(), removed: HashMap::new(), removals: 0, touched: HashSet::new(),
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

    pub fn lookup(&self, id: &str) -> Result<&Entry> { self.items.get(id).ok_or(Error::NoSuchItem) }

    pub fn children(&self, id: &str) -> impl Iterator<Item = &Entry> {
        self.children.get(id).into_iter().flatten().filter_map(|child| self.items.get(child))
    }

    fn is_inside(&self, id: &str, folder: &str) -> bool {
        let mut place = id;
        while place != Entry::ROOT {
            if place == folder { return true; }
            match self.items.get(place) { Some(entry) => place = &entry.parent, None => return false }
        }
        false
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
        self.changed.insert(id.into());
        self.touched.insert(id.into());
    }

    pub fn put(&mut self, mut entry: Entry) {
        if self.removed.contains_key(&entry.id) { self.bring_back(&entry.id); }
        if self.is_inside(&entry.parent, &entry.id) {
            // Two folders changed places, and only a part of that is known. The next refresh looks everywhere.
            self.remove(&entry.id);
            for (folder, etag) in &mut self.listings { etag.clear(); self.touched.insert(folder.clone()); }
            return;
        }
        // The folder may have moved after this was requested.
        if let Some(parent) = self.items.get(&entry.parent) && entry.id != Entry::ROOT { entry.path = join(parent, &entry); }
        let id = entry.id.clone();
        if let Some(old) = self.items.get(&id) {
            entry.pinned = old.pinned;
            if *old == entry { return; }
        }
        self.insert(entry);
        self.change(&id);
        self.move_children(&id);
    }

    fn move_children(&mut self, id: &str) {
        let mut next = vec![id.to_string()];
        while let Some(id) = next.pop() {
            let folder = &self.items[&id];
            let moved: Vec<_> = self.children(&id).map(|child| (child.id.clone(), join(folder, child))).filter(|(id, path)| self.items[id].path != *path).collect();
            for (id, path) in moved {
                self.items.get_mut(&id).expect("children are items").path = path;
                self.touched.insert(id.clone());
                next.push(id);
            }
        }
    }

    /// It only moved, so everything that left with it is still inside. What was missing before stays missing.
    fn bring_back(&mut self, id: &str) {
        let Some(removal) = self.removed.get(id).map(|item| item.removal) else { return };
        let mut next = vec![id.to_string()];
        while let Some(id) = next.pop() {
            let Some(mut item) = self.removed.remove(&id) else { continue };
            if let Some(parent) = self.items.get(&item.entry.parent) { item.entry.path = join(parent, &item.entry); }
            next.extend(self.removed.values().filter(|child| child.removal == removal && child.entry.parent == id).map(|child| child.entry.id.clone()));
            if let Some(listing) = item.listing { self.listings.insert(id.clone(), listing); }
            self.insert(item.entry);
            self.change(&id);
        }
    }

    pub fn pin(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.items.get_mut(id).ok_or(Error::NoSuchItem)?.pinned = enabled;
        self.change(id);
        Ok(())
    }

    /// Also forgets everything inside.
    pub fn remove(&mut self, id: &str) {
        self.removals += 1;
        for id in self.descendants(id) {
            let Some(entry) = self.items.remove(&id) else { continue };
            if let Some(siblings) = self.children.get_mut(&entry.parent) { siblings.remove(&id); }
            self.children.remove(&id);
            let listing = self.listings.remove(&id);
            self.changed.remove(&id);
            self.touched.insert(id.clone());
            self.removed.insert(id, Removed { entry, listing, removal: self.removals });
        }
    }

    /// The same for an item in a folder that is missing itself. It returns together with the folder.
    pub fn follow(&mut self, id: &str, folder: &str) {
        self.remove(id);
        let Some(removal) = self.removed.get(folder).map(|folder| folder.removal) else { return };
        for item in self.removed.values_mut() { if item.removal == self.removals { item.removal = removal; } }
    }

    /// Takes over the listing of one folder.
    pub fn merge(&mut self, listing: Vec<Entry>) {
        let folder = &listing[0];
        if self.listings.get(&folder.id) != Some(&folder.etag) {
            self.listings.insert(folder.id.clone(), folder.etag.clone());
            self.touched.insert(folder.id.clone());
        }
        let current: HashSet<&str> = listing.iter().map(|entry| entry.id.as_str()).collect();
        let gone: Vec<String> = self.children.get(&folder.id).into_iter().flatten()
            .filter(|id| !current.contains(id.as_str())).cloned().collect();
        for id in gone { self.remove(&id); }
        for entry in listing { self.put(entry); }
    }

    /// Updated items since the last call.
    pub fn take_updates(&mut self) -> Vec<Entry> {
        std::mem::take(&mut self.changed).iter().filter(|id| *id != Entry::ROOT).filter_map(|id| self.items.get(id).cloned()).collect()
    }

    /// Removed items since the last call. Only final after all folders were listed.
    pub fn take_removed(&mut self) -> Vec<String> { std::mem::take(&mut self.removed).into_keys().collect() }
    /// Whether a folder changed since its children were listed.
    pub fn is_outdated(&self) -> bool {
        self.listings.iter().any(|(id, etag)| self.items.get(id).is_some_and(|entry| entry.etag != *etag))
    }

    /// Whether it may still turn up in another folder.
    pub fn is_missing(&self, id: &str) -> bool { self.removed.contains_key(id) }

    pub fn has_removed(&self) -> bool { !self.removed.is_empty() }
}
