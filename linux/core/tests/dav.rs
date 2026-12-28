//! Ported from Tests/Checks.swift, Tests/Transport.swift and Tests/Conflicts.swift.

mod common;

use common::*;
use drive_core::conflict::{Choice, Conflict};
use drive_core::dav::{Dav, Entry, FileUpload, Version, now};
use drive_core::error::{DavConflict, Error};
use drive_core::index::Index;
use drive_core::modification::copy_name;
use drive_core::storage::{Quota, storage_size};
use reqwest::Method;
use std::sync::Arc;

fn path(name: &str) -> Vec<String> { vec![name.into()] }

fn entry(id: &str, name: &str, folder: bool) -> Entry {
    Entry { id: id.into(), parent: Entry::ROOT.into(), path: path(name), folder, etag: "\"v1\"".into(), size: (!folder).then_some(4), modified: None, pinned: false }
}

#[tokio::test]
async fn requests() {
    let dav = dav(reqwest::Client::new());
    assert_eq!(dav.url(&[]).unwrap().as_str(), "https://cloud.example.org/nc/remote.php/dav/files/a%20b");
    let request = dav.request(Method::GET, &path("résumé #1%.txt"), Some("\"v1\"")).unwrap().build().unwrap();
    assert!(request.url().as_str().ends_with("r%C3%A9sum%C3%A9%20%231%25.txt"));
    assert_eq!(request.headers()["if-match"], "\"v1\"");
    assert!(dav.url(&path("a\tb\n")).unwrap().as_str().ends_with("/a%09b%0A"));
    for name in ["..", ".", "a/b", ""] { assert!(dav.url(&path(name)).is_err()); }
    for code in [207, 302, 401, 403, 404, 409, 412, 423, 500, 507] { assert!(Dav::check(code, &[200, 201, 204]).is_err()); }
    let mut plain = dav.clone();
    plain.account.server = "http://cloud.example.org".into();
    assert!(plain.url(&[]).is_err());
}

fn row(suffix: &str, id: u32, folder: bool) -> String {
    format!("<d:response><d:href>/nc/remote.php/dav/files/a%20b/{suffix}</d:href>
        <d:propstat><d:prop><oc:fileid>{id}</oc:fileid><d:getetag>&quot;v1&quot;</d:getetag>
        <d:resourcetype>{}</d:resourcetype><d:getcontentlength>12</d:getcontentlength></d:prop>
        <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", if folder { "<d:collection/>" } else { "" })
}

async fn listing(rows: String) -> Result<Vec<Entry>, Error> {
    let client = serve(move |_| Reply::text(207, format!("<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">{rows}</d:multistatus>"))).await;
    dav(client).list(&[], Entry::ROOT, true).await
}

#[tokio::test]
async fn listings_and_index() {
    let base = row("", 1, true);
    let child = row("A%20B/", 2, true);
    let entries = listing(format!("{child}{base}")).await.unwrap();
    assert!(entries[1].name() == "A B" && entries[1].parent == Entry::ROOT && entries[0].id == Entry::ROOT);
    for bad in [
        child.clone(), format!("{base}{child}{child}"), format!("{base}{}", row("a%2Fb", 3, false)),
        format!("{base}{}", child.replace("200 OK", "404 Not Found")), format!("{base}{}", row("a/b", 3, false)),
        format!("{base}{}", child.replace("&quot;v1&quot;", "v1")), format!("{base}{}", child.replace(">2<", ">x<")),
    ] { assert!(listing(bad).await.is_err()); }

    let mut index = Index::default();
    index.merge(entries.clone());
    index.take_updates();
    index.pin("2", true).unwrap();
    let file = Entry { parent: "2".into(), path: vec!["A B".into(), "file".into()], ..entry("3", "", false) };
    index.merge(vec![entries[1].clone(), file.clone()]);
    assert!(index.take_updates().len() == 2 && !index.has_removed());
    let parent = index.lookup("2").unwrap();
    assert!(parent.pinned && parent.matches(&entries[1].version()));
    index.put(Entry { path: path("moved"), ..entries[1].clone() });
    assert_eq!(index.items["3"].path, ["moved", "file"]);
    assert!(!file.matches(&Entry { etag: "\"v2\"".into(), ..file.clone() }.version()));
    index.merge(vec![entries[0].clone()]);
    assert!(index.has_removed() && !index.items.contains_key("3"));
    // It turns up in another folder, with everything inside.
    index.put(Entry { path: vec!["other".into(), "place".into()], parent: "9".into(), ..entries[1].clone() });
    assert!(index.items["2"].pinned && index.items["3"].path == ["other", "place", "file"] && index.listings.contains_key("2"));
    index.remove("2");
    let mut deleted = index.take_removed();
    deleted.sort();
    assert_eq!(deleted, ["2", "3"]);
}

#[tokio::test]
async fn transport() {
    let client = serve(|call| {
        let matches = call.header("if-match").map(String::from);
        let name = call.name();
        let row = |href: &str, id: u32, tag: &str| format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><oc:fileid>{id}</oc:fileid>\
            <d:resourcetype><d:collection/></d:resourcetype><d:getetag>\"{tag}\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>");
        match call.method.as_str() {
            "PUT" => {
                if matches.is_none() { assert_eq!(call.header("if-none-match"), Some("*")); }
                Reply::code(if matches.as_deref() == Some("\"old\"") { 412 } else { 201 })
            }
            "MOVE" => {
                assert_eq!(matches.as_deref(), Some(if ["folder", "changed"].contains(&name.as_str()) { "*" } else { "\"v1\"" }));
                assert_eq!(call.header("overwrite"), Some("F"));
                assert!(call.header("destination").unwrap().ends_with("/new%20name"));
                Reply::code(201)
            }
            "PROPFIND" => {
                let tag = if ["changed", "empty"].contains(&name.as_str()) { "v2" } else { "v1" };
                let mut rows = row(&call.path, 3, tag);
                if call.header("depth") == Some("1") && name == "changed" { rows += &row(&format!("{}/new", call.path), 4, "v1"); }
                Reply::text(207, format!("<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">{rows}</d:multistatus>"))
            }
            "DELETE" => {
                assert_eq!(matches.as_deref(), Some(if name == "new name" { "\"v1\"" } else { "*" }));
                assert_ne!(name, "changed");
                Reply::code(name.parse().unwrap_or(204))
            }
            "GET" if call.path == "/nc/ocs/v2.php/cloud/user" => {
                assert!(call.header("ocs-apirequest") == Some("true") && call.query == "format=json");
                Reply::text(200, r#"{"ocs":{"data":{"quota":{"used":4096,"total":8192}}}}"#)
            }
            "GET" if call.path == "/nc/index.php/avatar/a%20b/128" => {
                assert!(call.header("authorization").is_some());
                Reply::text(200, "test")
            }
            "GET" => {
                assert_eq!(matches.as_deref(), Some("\"v1\""));
                match name.as_str() {
                    "redirect" => Reply { headers: vec![("Location", "https://evil.example/".into())], ..Reply::code(302) },
                    "other" => Reply::text(200, "test").tag("\"v2\""),
                    _ => Reply::text(200, "test").tag("\"v1\""),
                }
            }
            other => panic!("Unexpected method {other}"),
        }.tag("\"v1\"")
    }).await;
    let dav = dav(client);
    assert_eq!(dav.quota().await.unwrap(), Quota { used: 4096, total: 8192 });
    assert_eq!(dav.avatar().await.unwrap(), b"test");
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join("local");
    let mut item = entry("3", "file", false);
    item.size = Some(5);
    assert!(dav.download(&item, &local).await.is_err());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0, "a truncated transfer leaves nothing");
    item.size = Some(4);
    dav.download(&item, &local).await.unwrap();
    assert_eq!(std::fs::read(&local).unwrap(), b"test");
    assert!(matches!(dav.stream(&entry("3", "redirect", false), 0, 4).await, Err(Error::NotAuthenticated(302))));
    // A server that ignores the range sends the whole file. Only the wanted part counts.
    let mut part = dav.stream(&item, 1, 3).await.unwrap();
    assert_eq!(part.next().await.unwrap(), Some((1, "es".into())));
    assert_eq!(part.next().await.unwrap(), None);

    let upload = || Some(open(&local) as Arc<_>);
    dav.write("PUT", &item.path, None, upload(), None).await.unwrap();
    assert_eq!(dav.write("PUT", &item.path, Some("\"old\""), upload(), None).await, Err(Error::Conflict(DavConflict::Changed)));
    assert!(dav.write("DELETE", &item.path, None, None, None).await.is_err(), "no version");
    let named = |name: &str| Entry { pinned: true, ..entry("3", name, true) };
    let moved = dav.move_item(&named("folder"), &path("new name"), Entry::ROOT).await.unwrap();
    assert!(moved.id == "3" && moved.name() == "new name");
    dav.delete(&named("folder"), &named("folder").version(), true).await.unwrap();
    dav.delete(&named("empty"), &named("empty").version(), false).await.unwrap();
    // Uploads into a folder change its version, which must not block renaming it.
    assert_eq!(dav.move_item(&named("changed"), &path("new name"), Entry::ROOT).await.unwrap().id, "3");
    let replaced = Entry { id: "9".into(), ..named("folder") };
    assert_eq!(dav.move_item(&replaced, &path("new name"), Entry::ROOT).await, Err(Error::Conflict(DavConflict::Changed)));
    for name in ["409", "412", "423", "changed"] {
        let Err(Error::RejectedDeletion { entry, reason }) = dav.delete(&named(name), &named(name).version(), true).await
        else { panic!("Conflicting deletion accepted") };
        assert!(entry.id == "3" && entry.pinned);
        if name == "changed" { assert_eq!(entry.etag, "\"v2\""); } else { assert!(reason.contains(name)); }
    }
    dav.write("MOVE", &item.path, Some(&item.etag), None, Some(&path("new name"))).await.unwrap();
    dav.write("DELETE", &path("new name"), Some(&item.etag), None, None).await.unwrap();
}

#[test]
fn sizes() {
    assert_eq!(storage_size(0), "0 B");
    assert_eq!(storage_size(1_023), "1,023 B");
    assert_eq!(storage_size(1_024 * 1_024), "1 MB");
    assert_eq!(Quota { used: 4096, total: 8192 }.summary(), "4 KB of 8 KB");
    assert_eq!(Quota { used: 8_560_000_000, total: 100 << 30 }.summary(), "8 GB of 100 GB");
    assert_eq!(Quota { used: 100_240_000_000, total: -3 }.summary(), "93.4 GB used");
}

#[tokio::test]
async fn conflicts() {
    let cloud = Cloud::new().await;
    let dav = dav(cloud.client.clone());
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join("local");
    std::fs::write(&local, "mine").unwrap();
    let file = || open(&local) as Arc<_>;
    let reset = || {
        let mut state = cloud.state();
        for path in ["a.txt", "Folder"] { state.remove(path); }
        let copies: Vec<String> = state.paths().iter().map(|path| path.to_string()).collect();
        for path in copies { state.remove(&path); }
        state.put("a.txt", "older");
        state.put("a.txt", "theirs");
        state.folder("Folder");
        format!("\"{}-1\"", state.files["a.txt"].id)
    };
    let server = || async { dav.find(&path("a.txt"), Entry::ROOT).await.unwrap().unwrap() };

    // Without a choice, neither version is touched.
    let old = reset();
    let seen = server().await;
    assert!(matches!(dav.save(file(), &seen, &old, None, now()).await, Err(Error::EditConflict(server)) if server.etag == seen.etag));
    assert!(cloud.state().text("a.txt").unwrap() == "theirs" && cloud.state().paths().len() == 2);

    let saved = dav.save(file(), &seen, &seen.etag, None, now()).await.unwrap();
    assert!(!saved.fetch && cloud.state().text("a.txt").unwrap() == "mine");

    let old = reset();
    let saved = dav.save(file(), &server().await, &old, Some(Choice::Mine), now()).await.unwrap();
    assert!(!saved.fetch && cloud.state().text("a.txt").unwrap() == "mine");

    let old = reset();
    let saved = dav.save(file(), &server().await, &old, Some(Choice::Server), now()).await.unwrap();
    assert!(saved.fetch && saved.copy.is_none() && cloud.state().text("a.txt").unwrap() == "theirs" && cloud.state().paths().len() == 2);

    let old = reset();
    let saved = dav.save(file(), &server().await, &old, Some(Choice::Both), now()).await.unwrap();
    let copy = saved.copy.unwrap();
    assert!(saved.fetch && cloud.state().text("a.txt").unwrap() == "theirs");
    assert!(copy.name().starts_with("a (conflicted copy ") && copy.name().ends_with(").txt"));
    assert_eq!(cloud.state().text(copy.name()).unwrap(), "mine");

    // A save that lands just before the upload wins, even if the user chose to overwrite.
    let old = reset();
    let seen = server().await;
    cloud.state().before_put = Some(Box::new(|state| state.put("a.txt", "newest")));
    assert!(matches!(dav.save(file(), &seen, &old, Some(Choice::Mine), now()).await, Err(Error::EditConflict(server)) if server.etag != seen.etag));
    assert_eq!(cloud.state().text("a.txt").unwrap(), "newest");

    // Creating over an existing name reuses folders and reports files.
    let id = cloud.state().files["Folder"].id.to_string();
    assert_eq!(dav.create(&path("Folder"), Entry::ROOT, None).await.unwrap().id, id);
    for (name, file) in [("a.txt", Some(file())), ("a.txt", None), ("Folder", Some(file()))] {
        assert!(matches!(dav.create(&path(name), Entry::ROOT, file).await, Err(Error::Collision(_))));
    }
    assert_eq!(dav.find(&path("gone"), Entry::ROOT).await, Ok(None));

    // A choice counts only for the two versions it was made for, also after a round trip.
    let stored = Conflict {
        id: "7".into(), path: path("a.txt"), server_tag: "\"7-2\"".into(), server_modified: None, server_size: Some(6),
        local_modified: Some(1_798_307_200_123_456_789), local_size: Some(4), choice: Some(Choice::Server),
    };
    let conflict: Conflict = serde_json::from_slice(&serde_json::to_vec(&stored).unwrap()).unwrap();
    assert_eq!(conflict.choice("\"7-2\"", stored.local_modified, Some(4)), Some(Choice::Server));
    assert_eq!(conflict.choice("\"7-3\"", stored.local_modified, Some(4)), None);
    assert_eq!(conflict.choice("\"7-2\"", stored.local_modified.map(|time| time + 1), Some(4)), None);
}

#[test]
fn copy_names() {
    assert!(copy_name("a.tar.gz", 0).ends_with(").gz") && copy_name("a.tar.gz", 0).starts_with("a.tar (conflicted copy "));
    for name in ["README", ".profile", "ends."] { assert!(copy_name(name, 0).starts_with(&format!("{name} (conflicted copy "))); }
}

fn open(path: &std::path::Path) -> Arc<FileUpload> {
    FileUpload::open(path, Version::of(&std::fs::metadata(path).unwrap())).unwrap()
}
