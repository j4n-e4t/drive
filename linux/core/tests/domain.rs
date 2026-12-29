//! The local file system against a small Nextcloud: what programs do here has to arrive there, and the other way round.

mod common;

use common::*;
use drive_core::account::{Account, Credentials};
use drive_core::conflict::Choice;
use drive_core::dav::Entry;
use drive_core::domain::{Domain, IssueKind};
use drive_core::error::{Error, Result};
use drive_core::replica::{ROOT, Replica};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

struct Desk { cloud: Cloud, account: Account, domain: Arc<Domain> }

fn split(path: &str) -> (&str, &str) { path.rsplit_once('/').unwrap_or(("", path)) }

impl Desk {
    async fn new(prepare: impl FnOnce(&mut State)) -> Self {
        data_directory();
        let cloud = Cloud::new().await;
        prepare(&mut cloud.state());
        let account = account();
        account.store(Some(&Credentials { password: "fixture".into(), login: None })).await.unwrap();
        let domain = Self::open(&account, &cloud);
        domain.start();
        domain.refresh().await.unwrap();
        Self { cloud, account, domain }
    }

    fn open(account: &Account, cloud: &Cloud) -> Arc<Domain> {
        let domain = Domain::with_client(account.clone(), cloud.client.clone()).unwrap();
        domain.replica().settle = Duration::from_millis(20);
        domain
    }

    /// As after a crash or restart.
    async fn restart(&mut self) {
        self.domain.shut_down().await;
        self.domain = Self::open(&self.account, &self.cloud);
        self.domain.start();
    }

    /// Lists every folder on the way, as the kernel does.
    async fn find(&self, path: &str) -> Result<u64> {
        let mut ino = ROOT;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            self.domain.ensure_listed(ino).await?;
            ino = self.domain.replica().child(ino, name).map(|node| node.ino).ok_or(Error::NoSuchItem)?;
        }
        Ok(ino)
    }

    async fn read(&self, path: &str) -> Result<String> {
        match self.try_read(path).await {
            // The kernel looks for the name again, once.
            Err(Error::Io { code: libc::ESTALE, .. }) => self.try_read(path).await,
            result => result,
        }
    }

    async fn try_read(&self, path: &str) -> Result<String> {
        let ino = self.find(path).await?;
        let content = self.domain.open_file(ino, false, false).await?;
        let data = self.domain.read(&content, 0, 1 << 20).await;
        self.domain.close_file(ino, false);
        Ok(String::from_utf8(data?).unwrap())
    }

    async fn write(&self, path: &str, text: &str) { self.try_write(path, text).await.unwrap(); }

    async fn try_write(&self, path: &str, text: &str) -> Result<()> {
        let (parent, name) = split(path);
        let parent = self.find(parent).await?;
        self.domain.ensure_listed(parent).await?;
        let existing = self.domain.replica().child(parent, name).map(|node| node.ino);
        let ino = match existing { Some(ino) => ino, None => self.domain.replica().create(parent, name, false)? };
        let content = self.domain.open_file(ino, true, true).await?;
        self.domain.write(ino, &content, 0, text.as_bytes()).await?;
        self.domain.close_file(ino, true);
        self.domain.changed();
        Ok(())
    }

    async fn folder(&self, path: &str) {
        let (parent, name) = split(path);
        let parent = self.find(parent).await.unwrap();
        self.domain.replica().create(parent, name, true).unwrap();
        self.domain.changed();
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let ((from, name), (to, new)) = (split(from), split(to));
        let (from, to) = (self.find(from).await?, self.find(to).await?);
        for parent in [from, to] { self.domain.ensure_listed(parent).await?; }
        self.domain.replica().rename(from, name, to, new, true)?;
        self.domain.changed();
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let ino = self.find(path).await?;
        let (parent, name) = split(path);
        let parent = self.find(parent).await?;
        let folder = self.domain.replica().node(ino)?.folder;
        if folder { self.domain.ensure_listed(ino).await?; }
        self.domain.replica().delete(parent, name, folder)?;
        self.domain.changed();
        Ok(())
    }

    fn idle(&self) -> bool {
        let replica = self.domain.replica();
        // A change that was taken back while it was sent is pending again after the answer.
        replica.pending().next().is_none() && replica.tombs.is_empty() && replica.nodes.values().all(|node| !node.busy)
    }

    async fn synced(&self) {
        for _ in 0..1000 {
            if self.idle() { return; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let calls = self.cloud.state().calls.clone();
        panic!("Not uploaded: {:?} after {:?}", self.domain.pending(), &calls[calls.len().saturating_sub(30)..]);
    }

    /// All paths, with the contents of files.
    async fn tree(&self) -> Vec<(String, Option<String>)> {
        let mut all = Vec::new();
        let mut folders = vec![(ROOT, String::new())];
        while let Some((ino, path)) = folders.pop() {
            self.domain.ensure_listed(ino).await.unwrap();
            let children: Vec<_> = self.domain.replica().children(ino).map(|node| (node.ino, node.name.clone(), node.folder)).collect();
            for (ino, name, folder) in children {
                let path = if path.is_empty() { name } else { format!("{path}/{name}") };
                all.push((path.clone(), if folder { None } else { Some(self.read(&path).await.unwrap_or_else(|error| format!("unreadable: {error:?}"))) }));
                if folder { folders.push((ino, path)); }
            }
        }
        all.sort();
        all
    }

    fn server_tree(&self) -> Vec<(String, Option<String>)> {
        let state = self.cloud.state();
        state.paths().iter().map(|path| (path.to_string(), state.text(path))).collect()
    }

    async fn assert_equal(&self) {
        self.domain.refresh().await.unwrap();
        assert_eq!(self.tree().await, self.server_tree());
    }
}

fn text(size: usize) -> String { (0..size).map(|index| char::from(b'a' + (index * 7 % 26) as u8)).collect() }

#[tokio::test(flavor = "multi_thread")]
async fn reads_are_streamed() {
    let size = 6 << 20;
    let desk = Desk::new(|state| {
        state.put("film", text(size));
        state.folder("a");
        state.folder("a/b");
        state.put("a/b/deep", "x");
        state.put("empty", "");
        state.pause = Duration::from_millis(5);
    }).await;
    assert!(desk.cloud.state().calls.iter().all(|call| call.1.is_empty()), "nobody opened a folder yet");
    let ino = desk.find("film").await.unwrap();
    let content = desk.domain.open_file(ino, false, false).await.unwrap();
    // The end first, as media players do.
    let end = desk.domain.read(&content, size as u64 - 100, 4096).await.unwrap();
    assert_eq!(end, &text(size).as_bytes()[size - 100..]);
    assert!(content.stored() < size as u64 / 2 && !content.is_complete());
    // Then the whole file in order, with several readers at once.
    let mut readers = Vec::new();
    for _ in 0..4 {
        let (domain, content) = (desk.domain.clone(), content.clone());
        readers.push(tokio::spawn(async move {
            let mut all = Vec::new();
            while all.len() < size { all.extend(domain.read(&content, all.len() as u64, 128 << 10).await.unwrap()); }
            all
        }));
    }
    for reader in readers { assert!(reader.await.unwrap() == text(size).as_bytes()); }
    desk.domain.close_file(ino, false);
    eventually("the download is complete", || content.is_complete()).await;
    let ranges = desk.cloud.state().ranges.clone();
    let bytes: u64 = ranges.iter().map(|range| {
        let (start, end) = range.as_ref().unwrap().strip_prefix("bytes=").unwrap().split_once('-').unwrap();
        end.parse::<u64>().unwrap() + 1 - start.parse::<u64>().unwrap()
    }).sum();
    assert!(bytes < size as u64 * 5 / 4, "requested {bytes} bytes: {ranges:?}");
    assert_eq!(desk.read("a/b/deep").await.unwrap(), "x");
    assert_eq!(desk.read("empty").await.unwrap(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn local_changes_arrive() {
    let mut desk = Desk::new(|state| {
        state.folder("docs");
        state.put("docs/a.txt", "one");
        state.put("old", "old");
    }).await;
    desk.write("docs/a.txt", "two").await;
    desk.write("new", "fresh").await;
    desk.folder("x").await;
    desk.folder("x/y").await;
    desk.write("x/y/z", "deep").await;
    desk.write("blank", "").await;
    desk.synced().await;
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().text("docs/a.txt").unwrap(), "two");
    assert_eq!(desk.cloud.state().text("x/y/z").unwrap(), "deep");
    let id = desk.cloud.state().files["old"].id;
    desk.rename("old", "x/renamed").await.unwrap();
    desk.rename("x", "w").await.unwrap();
    desk.write("w/y/z", "after").await;
    desk.synced().await;
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().files["w/renamed"].id, id, "moved, not copied");
    assert!(matches!(desk.delete("w").await, Err(Error::Io { code: libc::ENOTEMPTY, .. })));
    for path in ["w/y/z", "w/y", "w/renamed", "w", "new"] { desk.delete(path).await.unwrap(); }
    desk.synced().await;
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().paths(), ["blank", "docs", "docs/a.txt"]);
    // Nothing is uploaded or downloaded again after a restart.
    let transfers = |desk: &Desk| { let state = desk.cloud.state(); state.count("PUT") + state.count("GET") };
    let before = transfers(&desk);
    desk.restart().await;
    assert_eq!(desk.read("docs/a.txt").await.unwrap(), "two");
    desk.assert_equal().await;
    assert_eq!(transfers(&desk), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn programs_save_in_different_ways() {
    let desk = Desk::new(|state| for name in ["a", "b", "c"] { state.put(name, "one"); }).await;
    let ids: Vec<u64> = ["a", "b", "c"].iter().map(|name| desk.cloud.state().files[*name].id).collect();
    // A new file is renamed over the original.
    desk.write(".a.tmp", "two").await;
    desk.rename(".a.tmp", "a").await.unwrap();
    // The original becomes a backup, which goes away after the save.
    desk.rename("b", "b~").await.unwrap();
    desk.write("b", "two").await;
    desk.delete("b~").await.unwrap();
    // The new file is already uploaded when it replaces the original.
    desk.write("c.new", "two").await;
    eventually("c.new is uploaded", || desk.cloud.state().text("c.new").is_some()).await;
    desk.rename("c.new", "c").await.unwrap();
    desk.synced().await;
    desk.assert_equal().await;
    let state = desk.cloud.state();
    assert_eq!(state.paths(), ["a", "b", "c"]);
    for name in ["a", "b", "c"] { assert_eq!(state.text(name).unwrap(), "two"); }
    // The file keeps its identity, and with it its versions and shares.
    assert_eq!([state.files["a"].id, state.files["b"].id], ids[..2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn names_swap_and_folders_turn_inside_out() {
    let desk = Desk::new(|state| {
        for name in ["a", "b", "c"] { state.put(name, name); }
        state.folder("out");
        state.folder("out/in");
        state.put("out/in/file", "f");
    }).await;
    for (from, to) in [("a", "tmp"), ("b", "a"), ("c", "b"), ("tmp", "c")] { desk.rename(from, to).await.unwrap(); }
    desk.rename("out/in", "in").await.unwrap();
    desk.rename("out", "in/out").await.unwrap();
    assert!(desk.rename("in", "in/out/in").await.is_err());
    desk.synced().await;
    desk.assert_equal().await;
    let state = desk.cloud.state();
    assert_eq!(["a", "b", "c", "in/file"].map(|name| state.text(name).unwrap()), ["b", "c", "a", "f"]);
    assert!(state.files.contains_key("in/out") && state.count("PUT") == 0);
    drop(state);
    // A folder replaces the one around it.
    desk.rename("in/out", "tmp").await.unwrap();
    desk.delete("in/file").await.unwrap();
    desk.delete("in").await.unwrap();
    desk.rename("tmp", "in").await.unwrap();
    desk.synced().await;
    desk.assert_equal().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_changes_arrive() {
    let desk = Desk::new(|state| {
        for name in ["edited", "renamed", "deleted", "open"] { state.put(name, "one"); }
        state.folder("f");
        state.put("f/x", "x");
    }).await;
    desk.tree().await;
    let ino = desk.find("open").await.unwrap();
    let content = desk.domain.open_file(ino, false, false).await.unwrap();
    {
        let mut state = desk.cloud.state();
        state.put("edited", "longer");
        state.rename("renamed", "f/moved");
        state.remove("deleted");
        state.put("open", "two");
        state.put("f/new", "new");
    }
    desk.assert_equal().await;
    assert_eq!(desk.domain.read(&content, 0, 10).await.unwrap(), b"one", "an open file does not change");
    desk.domain.close_file(ino, false);
    assert_ne!(desk.find("open").await.unwrap(), ino, "the new version is a new file for the kernel");
    // A rename here and an edit there both survive, and so do a rename here and a move there.
    desk.rename("edited", "mine").await.unwrap();
    desk.cloud.state().put("edited", "theirs");
    desk.rename("f/moved", "f/named").await.unwrap();
    desk.cloud.state().rename("f/moved", "moved");
    desk.synced().await;
    desk.assert_equal().await;
    let state = desk.cloud.state();
    assert_eq!(state.text("mine").unwrap(), "theirs");
    assert_eq!(state.text("named").unwrap(), "one");
}

#[tokio::test(flavor = "multi_thread")]
async fn both_sides_edit() {
    for choice in [Choice::Mine, Choice::Server, Choice::Both] {
        let mut desk = Desk::new(|state| { state.put("a.txt", "one"); state.put("same", "one"); }).await;
        desk.tree().await;
        { let mut state = desk.cloud.state(); state.put("a.txt", "theirs"); state.put("same", "equal"); }
        desk.write("a.txt", "mine").await;
        desk.write("same", "equal").await;
        eventually("the conflict shows up", || desk.domain.pending().issues.iter().any(|issue| issue.kind == IssueKind::Conflict)).await;
        eventually("equal contents are no conflict", || desk.domain.replica().pending().count() == 1).await;
        desk.restart().await;
        eventually("the conflict survives", || desk.domain.pending().issues.iter().any(|issue| issue.kind == IssueKind::Conflict)).await;
        assert_eq!(desk.read("a.txt").await.unwrap(), "mine");
        assert_eq!(desk.cloud.state().text("a.txt").unwrap(), "theirs");
        let issue = desk.domain.pending().issues[0].clone();
        let shown = desk.account.conflict(&issue.id).unwrap();
        desk.account.choose(&shown, choice).unwrap();
        desk.domain.retry().await;
        desk.synced().await;
        desk.assert_equal().await;
        assert_eq!(desk.read("a.txt").await.unwrap(), if choice == Choice::Mine { "mine" } else { "theirs" });
        let copy = desk.cloud.state().paths().iter().find(|path| path.contains("conflicted copy")).map(|path| path.to_string());
        assert_eq!(copy.is_some(), choice == Choice::Both);
        if let Some(copy) = copy { assert_eq!(desk.read(&copy).await.unwrap(), "mine"); }
        assert!(desk.domain.pending().issues.is_empty() && desk.account.conflict(&issue.id).is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deletions_never_lose_changes() {
    let desk = Desk::new(|state| {
        for name in ["a", "b", "c"] { state.put(name, "one"); }
        state.folder("f");
        state.put("f/x", "x");
        state.folder("g");
        state.put("g/x", "x");
    }).await;
    desk.tree().await;
    // Changed there, deleted here: the change comes back.
    desk.cloud.state().put("a", "newer");
    desk.delete("a").await.unwrap();
    // Deleted there, changed here: the change is uploaded.
    desk.cloud.state().remove("b");
    desk.write("b", "mine").await;
    // Deleted there, untouched here.
    desk.cloud.state().remove("c");
    // The folder got a new file that nobody here has seen.
    desk.delete("f/x").await.unwrap();
    desk.cloud.state().put("f/unseen", "important");
    desk.delete("f").await.unwrap();
    // A changed file inside a folder that is gone there.
    desk.write("g/x", "changed").await;
    desk.cloud.state().remove("g");
    desk.synced().await;
    desk.domain.refresh().await.unwrap();
    assert_eq!(desk.read("a").await.unwrap(), "newer");
    assert_eq!(desk.cloud.state().text("b").unwrap(), "mine");
    assert!(desk.find("c").await.is_err());
    assert_eq!(desk.read("f/unseen").await.unwrap(), "important");
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().text("g/x").unwrap(), "changed", "the folder is created again");
}

#[tokio::test(flavor = "multi_thread")]
async fn interruptions() {
    let mut desk = Desk::new(|state| { state.put("a", "one"); state.put("cached", "here"); }).await;
    desk.read("cached").await.unwrap();
    desk.cloud.state().offline = true;
    assert!(matches!(desk.read("a").await, Err(Error::Network { .. } | Error::ServerUnreachable)));
    assert_eq!(desk.read("cached").await.unwrap(), "here");
    desk.write("offline", "written offline").await;
    desk.write("cached", "changed offline").await;
    desk.restart().await;
    assert_eq!(desk.read("offline").await.unwrap(), "written offline");
    desk.cloud.state().offline = false;
    desk.domain.retry().await;
    desk.synced().await;
    desk.assert_equal().await;
    // The upload arrives, but the connection breaks before the answer.
    for name in ["cached", "brand new"] {
        desk.cloud.state().lose_reply = true;
        desk.write(name, "stored once").await;
        eventually("the reply got lost", || !desk.cloud.state().lose_reply).await;
        desk.domain.retry().await;
        desk.synced().await;
        assert!(desk.domain.pending().issues.is_empty(), "no conflict with the own upload");
    }
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().paths(), ["a", "brand new", "cached", "offline"]);
    // A program writes while the upload runs.
    let (domain, ino) = (desk.domain.clone(), desk.find("a").await.unwrap());
    let content = domain.open_file(ino, true, false).await.unwrap();
    domain.write(ino, &content, 0, b"two").await.unwrap();
    domain.close_file(ino, true);
    let late = (domain.clone(), content.clone());
    desk.cloud.state().before_put = Some(Box::new(move |_| late.0.write_local(ino, &late.1, 0, b"three").unwrap()));
    desk.synced().await;
    assert_eq!(desk.cloud.state().text("a").unwrap(), "three");
    // The password was revoked.
    desk.cloud.state().signed_out = true;
    desk.write("a", "four").await;
    eventually("the account asks to reconnect", || desk.domain.pending().issues.iter().any(|issue| issue.kind == IssueKind::SignIn)).await;
    desk.cloud.state().signed_out = false;
    desk.domain.retry().await;
    desk.synced().await;
    assert_eq!(desk.cloud.state().text("a").unwrap(), "four");
    // The server refuses one file, which does not stop the others.
    desk.cloud.state().fail = Some(("bad".into(), 507));
    desk.write("bad", "x").await;
    desk.write("good", "x").await;
    eventually("the good file arrives", || desk.cloud.state().text("good").is_some()).await;
    eventually("the bad one is reported", || desk.domain.pending().issues.iter().any(|issue| issue.name == "bad")).await;
    desk.cloud.state().fail = None;
    desk.domain.retry().await;
    desk.synced().await;
    desk.assert_equal().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn same_name_on_both_sides() {
    let desk = Desk::new(|state| state.folder("f")).await;
    desk.tree().await;
    desk.cloud.state().put("note.txt", "theirs");
    desk.cloud.state().folder("both");
    desk.write("note.txt", "mine").await;
    desk.folder("both").await;
    desk.write("both/inside", "x").await;
    desk.synced().await;
    desk.assert_equal().await;
    let state = desk.cloud.state();
    assert_eq!(state.text("note.txt").unwrap(), "theirs");
    assert_eq!(state.text("note 2.txt").unwrap(), "mine");
    assert_eq!(state.text("both/inside").unwrap(), "x");
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_move_into_each_other() {
    let mut desk = Desk::new(|state| {
        for folder in ["a", "b"] { state.folder(folder); state.put(&format!("{folder}/file"), folder); }
    }).await;
    desk.tree().await;
    // Not sent before the other change arrives.
    desk.domain.replica().settle = Duration::from_secs(1);
    desk.rename("b", "a/b").await.unwrap();
    desk.cloud.state().rename("a", "b/a");
    desk.domain.refresh().await.unwrap();
    assert_eq!(desk.read("b/a/file").await.unwrap(), "a");
    desk.synced().await;
    desk.assert_equal().await;
    assert_eq!(desk.cloud.state().paths(), ["b", "b/a", "b/a/file", "b/file"]);
    desk.restart().await;
    desk.assert_equal().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keeping_and_removing_downloads() {
    let desk = Desk::new(|state| {
        state.folder("f");
        state.folder("f/g");
        state.put("f/g/x", "x");
        state.put("loose", text(5000));
    }).await;
    let folder = desk.find("f").await.unwrap();
    desk.domain.pin(folder, true).unwrap();
    let stored = |path: &str| desk.domain.local_files().iter().any(|file| file.path == Path::new(path));
    eventually("the folder is offline", || stored("f/g/x")).await;
    desk.cloud.state().put("f/g/later", "later");
    desk.domain.refresh().await.unwrap();
    eventually("new files follow", || stored("f/g/later")).await;
    assert!(desk.domain.evict(folder).is_err());
    desk.domain.pin(folder, false).unwrap();
    assert_eq!(desk.domain.evict(folder).unwrap(), 2);
    desk.read("loose").await.unwrap();
    eventually("the download is complete", || desk.domain.local_files().iter().any(|file| file.bytes == 5000)).await;
    let ino = desk.find("loose").await.unwrap();
    let content = desk.domain.open_file(ino, false, false).await.unwrap();
    assert_eq!(desk.domain.evict(ino).unwrap(), 0, "in use");
    desk.domain.close_file(ino, false);
    drop(content);
    assert_eq!(desk.domain.evict(ino).unwrap(), 1);
    let contents = desk.account.file("contents").unwrap();
    eventually("no local files are left behind", || std::fs::read_dir(&contents).unwrap().count() == 0).await;
    assert_eq!(desk.read("loose").await.unwrap(), text(5000));
    // Removing the account keeps what is here.
    desk.write("f/unsent", "precious").await;
    desk.domain.shut_down().await;
    let target = tempfile::tempdir().unwrap();
    let folder = desk.domain.preserve(&target.path().join("Kept")).unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(folder.join("f/unsent")).unwrap(), "precious");
    assert_ne!(desk.domain.preserve(&target.path().join("Kept")).unwrap().unwrap(), folder);
}

struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
    fn pick<'a>(&mut self, from: &'a [String]) -> &'a str { &from[self.below(from.len())] }
}

/// Random changes on both sides at once, with restarts. In the end, both sides are equal and no written text is lost.
async fn chaos(seed: u64, remote: bool) {
    let mut desk = Desk::new(|state| {
        for folder in ["a", "b", "a/c"] { state.folder(folder); state.put(&format!("{folder}/1"), folder); }
    }).await;
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let names: Vec<String> = ["1", "2", "3", "a", "b", "c", "a/1", "a/2", "a/c", "a/c/1", "a/c/2", "b/1", "b/2", "b/c", "b/a", "b/a/1", "c/1", "c/a"].map(String::from).into();
    let mut log = Vec::new();
    for step in 0..60 {
        let (one, two) = (random.pick(&names).to_string(), random.pick(&names).to_string());
        let action = random.below(if remote { 13 } else { 9 });
        let mut done = true;
        match action {
            0..=2 => done = desk.try_write(&one, &format!("text {step}")).await.is_ok(),
            3 => {
                let (parent, name) = split(&one);
                done = match desk.find(parent).await { Ok(parent) => desk.domain.replica().create(parent, name, true).is_ok(), Err(_) => false };
                desk.domain.changed();
            }
            4..=6 => done = desk.rename(&one, &two).await.is_ok(),
            7 => done = desk.delete(&one).await.is_ok(),
            8 => if random.below(3) == 0 { desk.restart().await; } else { tokio::time::sleep(Duration::from_millis(random.below(80) as u64)).await; },
            _ => {
                let mut state = desk.cloud.state();
                let parent_exists = |state: &State, path: &str| state.files.get(split(path).0).is_some_and(|file| file.body.is_none());
                match action {
                    9 if parent_exists(&state, &one) && state.files.get(&one).is_none_or(|file| file.body.is_some()) => state.put(&one, format!("remote {step}")),
                    10 if parent_exists(&state, &one) && !state.files.contains_key(&one) => state.folder(&one),
                    11 if state.files.contains_key(&one) && parent_exists(&state, &two) && !state.files.contains_key(&two) && !two.starts_with(&format!("{one}/")) => state.rename(&one, &two),
                    12 if state.files.contains_key(&one) => state.remove(&one),
                    _ => done = false,
                }
            }
        }
        if done { log.push(format!("{step}: {action} {one} {two}")); }
        if random.below(4) == 0 { tokio::time::sleep(Duration::from_millis(random.below(40) as u64)).await; }
        if random.below(8) == 0 { let _ = desk.domain.refresh().await; }
    }
    let context = || {
        let calls: Vec<_> = desk.cloud.state().calls.iter().filter(|call| call.0 != "GET").map(|call| format!("{} {}", call.0, call.1)).collect();
        let replica = desk.domain.replica();
        let items: Vec<_> = replica.index.items.values().map(|entry| format!("{} {} in {} listed {:?} {} -> {:?}", entry.id, entry.path.join("/"), entry.parent, replica.index.listings.get(&entry.id), entry.etag, replica.by_remote(&entry.id).map(|node| (node.ino, node.parent, &node.name)))).collect();
        let nodes: Vec<_> = replica.nodes.values().map(|node| format!("{} {:?} {:?} base {:?} etag {} dirty {} gone {} busy {} indexed {}", node.ino, replica.path(node.ino), node.remote, node.base, node.etag, node.dirty, node.gone, node.busy, node.remote.as_ref().is_some_and(|id| replica.index.items.contains_key(id)))).collect();
        format!("seed {seed}\n{}\n{}\n{}\n{}", nodes.join("\n"), items.join("\n"), log.join("\n"), calls[calls.len().saturating_sub(80)..].join("\n"))
    };
    // Resolve what needs a decision, as a user would.
    let mut finished = false;
    let mut rescued = 0;
    for round in 0..400 {
        desk.domain.refresh().await.unwrap();
        if desk.idle() { finished = true; break; }
        for issue in desk.domain.pending().issues {
            if issue.kind == IssueKind::Conflict {
                if let Some(shown) = desk.account.conflict(&issue.id).filter(|shown| shown.choice.is_none()) { let _ = desk.account.choose(&shown, Choice::Both); }
            } else if issue.message.contains("in its folder") || issue.message.contains("has the name of this file") {
                let moved = desk.domain.replica().pending().find(|node| node.fault.is_some()).map(|node| (node.parent, node.name.clone()));
                if let Some((parent, name)) = moved {
                    rescued += 1;
                    desk.domain.replica().rename(parent, &name, ROOT, &format!("rescued {rescued}"), false).unwrap();
                }
            }
        }
        if round % 5 == 4 { desk.domain.retry().await; }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pending: Vec<_> = desk.domain.replica().pending().map(|node| (node.name.clone(), node.remote.clone(), node.gone, node.fault.clone())).collect();
    assert!(finished, "stuck: {pending:?} {:?}\n{}", desk.domain.pending(), context());
    desk.domain.refresh().await.unwrap();
    assert_eq!(desk.tree().await, desk.server_tree(), "{}", context());
    // What the next start loads is the same.
    let context = context();
    desk.restart().await;
    assert!(desk.idle(), "{context}");
    assert_eq!(desk.tree().await, desk.server_tree(), "{context}");
}

/// `SEEDS=5..6` repeats one run.
fn seeds(first: u64) -> std::ops::Range<u64> {
    let Ok(range) = std::env::var("SEEDS") else { return first..first + 40 };
    let (from, to) = range.split_once("..").unwrap();
    from.parse().unwrap()..to.parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn random_local_changes() {
    let runs = seeds(1).map(|seed| tokio::spawn(chaos(seed, false)));
    for run in runs.collect::<Vec<_>>() { run.await.unwrap(); }
}

#[tokio::test(flavor = "multi_thread")]
async fn random_changes_on_both_sides() {
    let runs = seeds(100).map(|seed| tokio::spawn(chaos(seed, true)));
    for run in runs.collect::<Vec<_>>() { run.await.unwrap(); }
}

/// The answer to a listing may be older than a change of this computer that was confirmed first.
#[test]
fn outdated_listings_keep_own_changes() {
    let directory = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(&directory.path().join("sqlite"), &directory.path().join("contents")).unwrap();
    let entry = |id: &str, parent: &str, path: &[&str]| Entry {
        id: id.into(), parent: parent.into(), path: path.iter().map(|name| name.to_string()).collect(),
        folder: true, etag: "\"1\"".into(), size: None, modified: None, pinned: false,
    };
    let (root, folder, new) = (entry(Entry::ROOT, Entry::ROOT, &[]), entry("1", Entry::ROOT, &["x"]), entry("2", "1", &["x", "y"]));
    replica.merge(vec![root, folder.clone()]);
    replica.apply(false);
    replica.begin_listing();
    replica.record(new);
    replica.merge(vec![folder.clone()]);
    assert!(replica.index.lookup("2").is_ok());
    // A later answer without it means that it was deleted.
    replica.begin_listing();
    replica.merge(vec![folder.clone()]);
    assert!(replica.index.lookup("2").is_err());

    // The folder changed again while this computer renamed it. The version from before must not hide that.
    let newer = Entry { etag: "\"2\"".into(), ..folder.clone() };
    replica.merge(vec![folder.clone()]);
    replica.merge(vec![entry(Entry::ROOT, Entry::ROOT, &[]), newer]);
    replica.record(folder.clone());
    assert_ne!(replica.index.listings["1"], folder.etag, "looks again");
    assert_ne!(replica.index.listings[Entry::ROOT], folder.etag, "looks again");

    // Another client replaced the folder while this computer moved something into it.
    let other = entry("3", Entry::ROOT, &["x"]);
    let moved = |parent: &str| entry("4", parent, &["x", "z"]);
    replica.begin_listing();
    replica.merge(vec![entry(Entry::ROOT, Entry::ROOT, &[]), other.clone()]);
    replica.merge(vec![other.clone(), moved("3")]);
    replica.record(moved("1"));
    assert_ne!(replica.index.listings["3"], other.etag, "looks again");
    replica.begin_listing();
    replica.merge(vec![other, moved("3")]);
    assert_eq!(replica.index.lookup("4").unwrap().parent, "3");

    // A folder that moves brings back what is inside, but not what was deleted before.
    let root = entry(Entry::ROOT, Entry::ROOT, &[]);
    let folder = |path: &[&str]| entry("5", Entry::ROOT, path);
    replica.begin_listing();
    replica.merge(vec![root.clone(), folder(&["y"])]);
    replica.merge(vec![folder(&["y"]), entry("6", "5", &["y", "stays"]), entry("7", "5", &["y", "goes"])]);
    replica.merge(vec![folder(&["y"]), entry("6", "5", &["y", "stays"])]);
    replica.merge(vec![root.clone()]);
    replica.merge(vec![root.clone(), folder(&["renamed"])]);
    assert_eq!(replica.index.lookup("6").unwrap().path, ["renamed", "stays"]);
    assert!(replica.index.lookup("7").is_err());

    // The same for a change of this computer that is confirmed while its folder is missing.
    replica.merge(vec![root.clone()]);
    replica.record(entry("6", "5", &["renamed", "stays"]));
    replica.merge(vec![root, folder(&["again"])]);
    assert_eq!(replica.index.lookup("6").unwrap().path, ["again", "stays"]);
}
