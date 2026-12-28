mod common;

use drive_core::account::Account;
use drive_core::dav::{NANOS, Time, Upload};
use drive_core::error::{DavConflict, Error, Result};
use drive_core::photos::engine::*;
use drive_core::photos::history::{PhotoHistory, Settings};
use drive_core::photos::index::SyncIndex;
use drive_core::photos::library::PhotoLibrary;
use drive_core::photos::rebuild::{RebuildResult, SyncRebuild};
use drive_core::photos::{Media, PhotoCounts, PhotoFilter, jpeg, path};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const JUNE: Time = 1_718_000_000 * NANOS;

fn strings(names: &[&str]) -> HashSet<String> { names.iter().map(|name| name.to_string()).collect() }

/// Asset ID, then names and contents.
#[derive(Clone)]
struct FakeSource { directory: PathBuf, assets: Vec<(String, Vec<(String, Vec<u8>)>)>, unknown_sizes: bool, created: Option<Time> }

impl FakeSource {
    fn new(directory: &Path) -> Self { Self { directory: directory.into(), assets: Vec::new(), unknown_sizes: false, created: Some(JUNE) } }
    fn with(mut self, id: &str, files: &[(&str, &[u8])]) -> Self {
        self.assets.push((id.into(), files.iter().map(|(name, data)| (name.to_string(), data.to_vec())).collect()));
        self
    }
    fn files(&self, id: &str) -> &[(String, Vec<u8>)] { &self.assets.iter().find(|asset| asset.0 == id).unwrap().1 }
}

impl AssetSource for FakeSource {
    async fn asset_ids(&self) -> Result<(Vec<String>, Vec<SyncFailure>)> {
        Ok((self.assets.iter().map(|asset| asset.0.clone()).collect(), Vec::new()))
    }
    async fn originals(&self, id: &str) -> Result<AssetOriginals> {
        let size = |data: &Vec<u8>| (!self.unknown_sizes).then_some(data.len() as u64);
        Ok(AssetOriginals { created: self.created, files: self.files(id).iter().map(|(name, data)| (name.clone(), size(data))).collect() })
    }
    async fn export(&self, id: &str) -> Result<ExportedAsset> {
        let files = self.files(id).iter().enumerate().map(|(position, (name, data))| {
            let path = self.directory.join(format!("{id}-{position}"));
            std::fs::write(&path, data)?;
            ExportedFile::new(path, name)
        }).collect::<Result<_>>()?;
        Ok(ExportedAsset { created: self.created, files })
    }
}

#[derive(Default)]
struct FakeRemote { files: Mutex<BTreeMap<String, Vec<u8>>>, uploads: Mutex<usize>, errors: Mutex<Vec<(String, Error)>>, truncates: bool, hangs: bool }

impl FakeRemote {
    fn fail(&self, key: &str, error: Error) { self.errors.lock().unwrap().push((key.into(), error)); }
    fn uploads(&self) -> usize { *self.uploads.lock().unwrap() }
    fn get(&self, path: &str) -> Option<Vec<u8>> { self.files.lock().unwrap().get(path).cloned() }
    fn set(&self, path: &str, data: Option<Vec<u8>>) {
        let mut files = self.files.lock().unwrap();
        match data { Some(data) => files.insert(path.into(), data), None => files.remove(path) };
    }
}

impl RemoteStore for FakeRemote {
    async fn check_connection(&self) -> Result<()> { Ok(()) }
    async fn size(&self, path: &str) -> Result<Option<u64>> { Ok(self.get(path).map(|data| data.len() as u64)) }
    async fn create_directory(&self, _: &str) -> Result<()> { Ok(()) }
    async fn contents(&self, folder: &str) -> Result<Option<Vec<RemoteItem>>> {
        if let Some((_, error)) = self.errors.lock().unwrap().iter().find(|error| error.0 == "list") { return Err(error.clone()); }
        let mut items = BTreeMap::new();
        for (path, data) in &*self.files.lock().unwrap() {
            let Some(rest) = path.strip_prefix(&format!("{folder}/")) else { continue };
            let (name, folder) = rest.split_once('/').map_or((rest, false), |(name, _)| (name, true));
            items.insert(name.to_string(), RemoteItem { name: name.into(), folder, size: (!folder).then_some(data.len() as u64) });
        }
        Ok((!items.is_empty()).then(|| items.into_values().collect()))
    }
    async fn upload(&self, file: Arc<dyn Upload>, path: &str, _: Option<Time>, _: Progress) -> Result<()> {
        if self.hangs { std::future::pending::<()>().await; }
        if let Some((_, error)) = self.errors.lock().unwrap().iter().find(|error| path.contains(&error.0)) { return Err(error.clone()); }
        *self.uploads.lock().unwrap() += 1;
        let mut data = vec![0; file.size() as usize];
        assert_eq!(file.read(0, &mut data)?, data.len());
        if self.truncates { data.pop(); }
        self.set(path, Some(data));
        Ok(())
    }
}

type Events = Arc<Mutex<Vec<SyncEvent>>>;

async fn sync(source: &impl AssetSource, remote: &FakeRemote, index: &SyncIndex, folder: &str, temporary: &Path, converts: bool) -> (Result<()>, Vec<SyncEvent>) {
    let events = Events::default();
    let sink = events.clone();
    let result = SyncEngine {
        source, remote, index, folder, temporary: temporary.join("work"), converts_heic: converts,
        on_event: Arc::new(move |event| sink.lock().unwrap().push(event)),
    }.run().await;
    assert!(!temporary.join("work").exists());
    let events = events.lock().unwrap().clone();
    (result, events)
}

#[test]
fn filters_and_counts() {
    let mut filter = PhotoFilter::default();
    let january = 1_735_689_600 * NANOS;
    let december = january - 1;
    assert!(filter.matches(None, false, false, false) && filter.matches(Some(january), true, false, true));
    filter.years = [2024, 2025].into();
    filter.months = [1, 3].into();
    assert!(filter.matches(Some(january), false, false, false));
    assert!(!filter.matches(Some(december), false, false, false) && !filter.matches(None, false, false, false));
    filter.months.insert(12);
    assert!(filter.matches(Some(december), false, false, false));
    filter.years.remove(&2024);
    assert!(!filter.matches(Some(december), false, false, false));
    filter.media = Media::Videos;
    filter.favorites_only = true;
    filter.include_hidden = false;
    assert!(filter.matches(Some(january), true, true, false));
    assert!(!filter.matches(Some(january), false, true, false) && !filter.matches(Some(january), true, false, false));
    assert!(!filter.matches(Some(january), true, true, true));
    filter.albums = ["one".into(), "two".into()].into();
    let saved: PhotoFilter = serde_json::from_str(&serde_json::to_string(&filter).unwrap()).unwrap();
    assert_eq!(saved, filter);
    let counts = PhotoCounts::new(&["one".into(), "two".into(), "three".into()], &strings(&["unrelated", "two"]));
    assert_eq!((counts.total, counts.synced, counts.remaining()), (3, 1, 2));
    assert_eq!(PhotoCounts::new(&[], &strings(&["one"])).fraction(), 0.0);
}

#[test]
fn remote_paths() {
    let hash = path::hash("live");
    // The same as in the macOS app.
    assert_eq!(hash, "247610f4dedd");
    let paths = path::paths("/A/B/", "live", Some(JUNE), &["IMG.HEIC", "img.heic", "a:b?.x", " . ", "none", ".hidden"]);
    assert_eq!(paths, [
        format!("A/B/2024/06/IMG_{hash}.HEIC"), format!("A/B/2024/06/img_{hash}-2.heic"), format!("A/B/2024/06/a_b__{hash}.x"),
        format!("A/B/2024/06/Untitled_{hash}"), format!("A/B/2024/06/none_{hash}"), format!("A/B/2024/06/hidden_{hash}"),
    ]);
    for path in &paths { assert_eq!(path::hash_in_path(path), Some(hash.as_str()), "{path}"); }
    let long = path::paths("A", "live", None, &["ü".repeat(200) + ".jpg"]);
    assert!(long[0].starts_with("A/Undated/üü") && long[0].len() < 220);
    assert_eq!(path::paths("A", "x", None, &["u\u{308}.jpg"])[0].chars().nth(10), Some('ü'));
    assert_eq!(path::hash_in_path("Photos/2024/06/IMG_0123456789ab-2"), Some("0123456789ab"));
    assert_eq!(path::hash_in_path("Photos/2024/06/IMG_1234.HEIC"), None);
    assert_eq!(path::hash_in_path("a_0123456789ab/IMG.HEIC"), None);
}

#[tokio::test]
async fn backup_resumes_and_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let database = dir.join("account.sqlite");
    let index = SyncIndex::open(&database).unwrap();
    let source = FakeSource::new(dir).with("live", &[("IMG.HEIC", b"image"), ("IMG.MOV", b"movie")]).with("other", &[("IMG.HEIC", b"other")]);
    let remote = FakeRemote::default();
    remote.fail(".MOV", Error::Conflict(DavConflict::Locked));
    let (result, events) = sync(&source, &remote, &index, "Pictures", dir, false).await;
    result.unwrap();
    assert!(events.contains(&SyncEvent::Failed(SyncFailure {
        id: "live".into(), name: "IMG.MOV".into(), reason: "The item is locked on Nextcloud (HTTP 423).".into() })));
    let partial = index.synced_ids().unwrap();
    assert_eq!(partial, strings(&["other"]));
    assert_eq!(PhotoCounts::new(&source.asset_ids().await.unwrap().0, &partial).fraction(), 0.5);
    remote.errors.lock().unwrap().clear();
    for _ in 0..2 { sync(&source, &remote, &index, "Pictures", dir, false).await.0.unwrap(); }
    let reopened = SyncIndex::open(&database).unwrap();
    let paths = reopened.remote_paths("live").unwrap().unwrap();
    assert!(remote.uploads() == 3 && paths.len() == 2 && paths[0].starts_with("Pictures/2024/06/IMG_"));

    // Another destination starts from nothing.
    let replacement = dir.join("replacement.sqlite");
    SyncIndex::open(&replacement).unwrap().insert("live", &paths).unwrap();
    SyncIndex::clear_history(&replacement).unwrap();
    let fresh = SyncIndex::open(&replacement).unwrap();
    assert!(fresh.synced_ids().unwrap().is_empty());
    sync(&source, &remote, &fresh, "Family/Backups", dir, false).await.0.unwrap();
    let moved = fresh.remote_paths("live").unwrap().unwrap();
    assert!(moved.len() == 2 && moved.iter().all(|path| path.starts_with("Family/Backups/2024/06/")));
    assert_eq!(reopened.remote_paths("live").unwrap().unwrap(), paths);

    // A truncated upload never counts, and is never replaced.
    let other = SyncIndex::open(&dir.join("other.sqlite")).unwrap();
    let truncated = FakeRemote { truncates: true, ..Default::default() };
    for _ in 0..2 { sync(&source, &truncated, &other, "Pictures", dir, false).await.0.unwrap(); }
    assert!(other.synced_ids().unwrap().is_empty() && truncated.uploads() == 2);

    // Errors that hit everything stop the sync.
    for error in [Error::NotAuthenticated(401), Error::InsufficientQuota, Error::Network { offline: true, message: "x".into() }] {
        let remote = FakeRemote::default();
        remote.fail("IMG", error.clone());
        let (result, events) = sync(&source, &remote, &other, "Pictures", dir, false).await;
        assert_eq!(result, Err(error));
        assert!(!events.iter().any(|event| matches!(event, SyncEvent::Failed(_))));
    }

    // Stopping leaves nothing behind and marks nothing as done.
    let hanging = FakeRemote { hangs: true, ..Default::default() };
    let run = sync(&source, &hanging, &other, "Pictures", dir, false);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(100), run).await.is_err());
    assert!(!dir.join("work").exists() && other.synced_ids().unwrap().is_empty());
}

#[tokio::test]
async fn rebuild_restores_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let source = FakeSource::new(dir).with("live", &[("IMG.HEIC", b"image"), ("IMG.MOV", b"movie")]).with("other", &[("IMG.HEIC", b"other")]);
    let remote = FakeRemote::default();
    let original = SyncIndex::open(&dir.join("a.sqlite")).unwrap();
    sync(&source, &remote, &original, "Pictures", dir, false).await.0.unwrap();
    let index = SyncIndex::open(&dir.join("rebuilt.sqlite")).unwrap();
    let rebuild = async |source: &FakeSource, folder: &str| SyncRebuild { source, remote: &remote, index: &index, folder }.run(Arc::new(|_| {})).await;
    let mut library = source.clone().with("new", &[("IMG.HEIC", b"never uploaded")]);
    let result = |matched, unverified| RebuildResult { total: 3, matched, unverified };

    // An item that is gone here does not survive, a complete backup does.
    index.insert("deleted", &["Pictures/2024/06/x".into()]).unwrap();
    assert_eq!(rebuild(&library, "Pictures").await.unwrap(), result(2, 0));
    assert_eq!(index.synced_ids().unwrap(), strings(&["live", "other"]));
    let paths = index.remote_paths("live").unwrap().unwrap();
    assert_eq!(paths, original.remote_paths("live").unwrap().unwrap());

    // Failing keeps the index.
    remote.fail("list", Error::Conflict(DavConflict::Locked));
    assert_eq!(rebuild(&library, "Pictures").await, Err(Error::Conflict(DavConflict::Locked)));
    remote.errors.lock().unwrap().clear();
    assert_eq!(index.synced_ids().unwrap(), strings(&["live", "other"]));

    // Half a Live Photo, a truncated file and an unknown size are not backups.
    remote.set(&paths[1], None);
    assert_eq!(rebuild(&library, "Pictures").await.unwrap(), result(1, 1));
    remote.set(&paths[1], Some(b"movi".to_vec()));
    assert_eq!(rebuild(&library, "Pictures").await.unwrap(), result(1, 1));
    remote.set(&paths[1], Some(b"movie".to_vec()));
    library.unknown_sizes = true;
    assert_eq!(rebuild(&library, "Pictures").await.unwrap(), result(0, 2));
    library.unknown_sizes = false;
    assert_eq!(rebuild(&library, "Missing").await.unwrap(), result(0, 0));
    assert_eq!(remote.uploads(), 3);
}

#[test]
fn history_returns_with_the_login() {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::load(dir.path().join("settings.json")).unwrap();
    let mount = |url: &str, user: &str| PhotoHistory::new(&Account::new("x", url, user), &settings);

    let original = mount("https://Cloud.Example.org:443/nc/", "alice");
    let key = format!("photos.{}", original.account.id);
    assert_eq!(original.key(), key);
    let filter = PhotoFilter { years: [2025].into(), ..Default::default() };
    settings.set(&key, true).unwrap();
    settings.set(&format!("{key}.folder"), "My Photos").unwrap();
    settings.set(&format!("{key}.filter"), &filter).unwrap();
    settings.set(&format!("{key}.last"), 123).unwrap();
    original.detach().unwrap();

    let url = "https://cloud.example.org/nc";
    for (url, user) in [(url, "bob"), ("https://other.example.org/nc", "alice"), ("https://cloud.example.org/other", "alice"),
                        ("https://cloud.example.org:8443/nc", "alice")] {
        let other = mount(url, user);
        other.restore().unwrap();
        assert_ne!(other.key(), key);
    }
    let restored = mount(url, "alice");
    restored.restore().unwrap();
    assert!(restored.account.id != original.account.id && restored.key() == key && restored.filename() == original.filename());
    // Everything is still there after a restart, but automatic sync is off.
    let settings = Settings::load(dir.path().join("settings.json")).unwrap();
    assert!(!settings.flag(&key));
    assert_eq!(settings.get::<String>(&format!("{key}.folder")).unwrap(), "My Photos");
    assert_eq!(settings.get::<PhotoFilter>(&format!("{key}.filter")).unwrap(), filter);
    let restored = PhotoHistory { settings: settings.clone(), ..restored };
    assert_eq!(restored.last_sync(), Some(123));
    let same = PhotoHistory::new(&Account::new("x", url, "alice"), &settings);
    same.restore().unwrap();
    assert_ne!(same.filename(), restored.filename());
    restored.detach().unwrap();
    let again = PhotoHistory::new(&Account::new("x", url, "alice"), &settings);
    again.restore().unwrap();
    assert_eq!(again.key(), key);
}

fn fixture(name: &str) -> Vec<u8> { std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap() }

#[tokio::test]
async fn heic_conversion() {
    assert_eq!(jpeg::name("IMG_1.HEIC").as_deref(), Some("IMG_1.jpg"));
    assert_eq!(jpeg::name("a.b.heif").as_deref(), Some("a.b.jpg"));
    assert!(jpeg::name("IMG_1.MOV").is_none() && jpeg::name("IMG_1.DNG").is_none() && jpeg::name("heic").is_none());

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    // 320 × 200 pixels in Display P3 that have to be turned by 90 degrees.
    let heic = fixture("photo.heic");
    let mut source = FakeSource::new(dir).with("live", &[("IMG_1.HEIC", &heic), ("IMG_1.MOV", b"movie")]);
    source.created = None;
    let remote = FakeRemote::default();
    let database = dir.join("index.sqlite");
    let backup = async |converts| {
        SyncIndex::clear_history(&database).unwrap();
        let index = SyncIndex::open(&database).unwrap();
        let (result, events) = sync(&source, &remote, &index, "Fotos", dir, converts).await;
        result.unwrap();
        assert!(!events.iter().any(|event| matches!(event, SyncEvent::Failed(_))), "{events:?}");
        index.remote_paths("live").unwrap().unwrap()
    };
    let rebuild = async || {
        let index = SyncIndex::open(&database).unwrap();
        SyncRebuild { source: &source, remote: &remote, index: &index, folder: "Fotos" }.run(Arc::new(|_| {})).await.unwrap()
    };

    let paths = backup(true).await;
    assert!(paths[0].ends_with(".jpg") && paths[1].ends_with(".MOV"));
    assert_eq!(remote.get(&paths[1]).unwrap(), b"movie");
    let photo = remote.get(&paths[0]).unwrap();
    assert!(photo.starts_with(&[0xff, 0xd8, 0xff]));
    let icc = photo.windows(12).position(|part| part == b"ICC_PROFILE\0").unwrap();
    assert!(photo[icc..].windows(20).any(|part| part.iter().filter(|byte| **byte != 0).copied().collect::<Vec<_>>().starts_with(b"Display P3")));
    let info = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(&photo)).unwrap();
    let text = |tag| info.get_field(tag, exif::In::PRIMARY).unwrap().display_value().to_string();
    assert_eq!(text(exif::Tag::Orientation), "row 0 at top and column 0 at left");
    assert_eq!(text(exif::Tag::DateTimeOriginal), "2024-06-10 08:00:00");
    assert_eq!((text(exif::Tag::PixelXDimension), text(exif::Tag::PixelYDimension)), ("200".into(), "320".into()));
    assert!(text(exif::Tag::GPSLatitude).starts_with("50 deg"));
    // The size in the frame header.
    let frame = photo.windows(2).position(|part| part == [0xff, 0xc0]).unwrap();
    assert_eq!(photo[frame + 5..frame + 9], [1, 64, 0, 200]);

    // Another version may have produced another size. It is still the backup.
    remote.set(&paths[0], Some([photo, vec![0]].concat()));
    assert_eq!(backup(true).await, paths);
    assert_eq!(remote.uploads(), 2);
    assert_eq!(rebuild().await, RebuildResult { total: 1, matched: 1, unverified: 0 });
    remote.set(&paths[1], None);
    assert_eq!(rebuild().await, RebuildResult { total: 1, matched: 0, unverified: 1 });

    // Originals from before the option was on get no JPEG next to them.
    for path in &paths { remote.set(path, None); }
    let originals = backup(false).await;
    assert_eq!(backup(true).await, originals);
    assert!(originals[0].ends_with(".HEIC") && remote.files.lock().unwrap().len() == 2 && remote.uploads() == 4);
    assert_eq!(remote.get(&originals[0]).unwrap(), heic);

    // An unreadable photo is an error, never an empty JPEG.
    let broken = dir.join("broken");
    for data in [b"nope".to_vec(), Vec::new(), heic[..heic.len() / 2].to_vec()] {
        std::fs::write(&broken, data).unwrap();
        let error = jpeg::convert(&broken, &dir.join("out.jpg"), "broken.HEIC").unwrap_err();
        assert!(error.to_string().starts_with("broken.HEIC could not be converted to JPEG"));
        assert!(!dir.join("out.jpg").exists());
    }
}

fn touch(path: &Path, seconds: i64) {
    std::fs::File::options().append(true).open(path).unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds as u64)).unwrap();
}

#[tokio::test]
async fn pictures_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Pictures");
    let write = |name: &str, data: &[u8]| {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        touch(&path, 1_600_000_000);
    };
    let movie = |seconds: u32| {
        let mut header = [&[0; 4][..], &(seconds + 2_082_844_800).to_be_bytes(), &[0; 12]].concat();
        for name in [b"mvhd", b"moov"] {
            header = [&(header.len() as u32 + 8).to_be_bytes()[..], name, &header].concat();
        }
        [&[0, 0, 0, 12][..], b"ftypqt  ", &header].concat()
    };
    write("Trip/IMG_1.HEIC", &fixture("photo.heic"));
    write("Trip/IMG_1.MOV", b"live");
    write("Trip/Day 2/clip.mp4", &movie(1_735_689_600));
    write("Trip/copy of clip.mp4", &movie(1_735_689_600));
    write("Trip/clip.txt", b"text");
    write("Trip/empty.jpg", b"");
    write("Trip/._IMG_1.HEIC", b"resource fork");
    write("scan.png", b"png <xmp:Rating>5</xmp:Rating>");
    write("raw.dng", b"raw");
    write("raw.xmp", b"<x xmp:Rating=\"5\"/>");
    write(".private/secret.jpg", b"secret");
    write(".Trash-1000/files/gone.jpg", b"gone");
    write(".thumbnails/small.jpg", b"small");
    std::os::unix::fs::symlink(root.join("scan.png"), root.join("link.png")).unwrap();
    std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();

    let library = |filter: PhotoFilter| PhotoLibrary::with_cache(root.clone(), filter, None, dir.path().join("library.sqlite"));
    let names = async |filter: PhotoFilter| {
        let library = library(filter);
        let (ids, failures) = library.asset_ids().await.unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        let mut names = Vec::new();
        for id in &ids { names.push(library.originals(id).await.unwrap().files.into_iter().map(|file| file.0).collect::<Vec<_>>().join("+")); }
        names
    };
    // Oldest first. The copy of the video is the same asset.
    let all = names(PhotoFilter::default()).await;
    assert_eq!(all, ["secret.jpg", "raw.dng", "scan.png", "IMG_1.HEIC+IMG_1.MOV", "clip.mp4"]);
    assert_eq!(names(PhotoFilter { include_hidden: false, favorites_only: true, ..Default::default() }).await, ["raw.dng", "scan.png"]);
    assert_eq!(names(PhotoFilter { media: Media::Videos, ..Default::default() }).await, ["clip.mp4"]);
    assert_eq!(names(PhotoFilter { years: [2024].into(), ..Default::default() }).await, ["IMG_1.HEIC+IMG_1.MOV"]);
    assert_eq!(names(PhotoFilter { albums: ["Trip/Day 2".into()].into(), ..Default::default() }).await, ["clip.mp4"]);
    assert_eq!(names(PhotoFilter { albums: ["Trip".into()].into(), ..Default::default() }).await, ["IMG_1.HEIC+IMG_1.MOV", "clip.mp4"]);
    assert!(library(PhotoFilter { albums: ["Gone".into()].into(), ..Default::default() }).asset_ids().await.is_err());
    let catalog = library(PhotoFilter::default()).catalog().await.unwrap();
    assert_eq!(catalog.albums, [".private", "Trip", "Trip/Day 2"]);
    assert_eq!(catalog.years, [2025, 2024, 2020]);

    // Moving a photo keeps its ID, changing it does not.
    let ids = async || library(PhotoFilter::default()).asset_ids().await.unwrap().0;
    let before = ids().await;
    std::fs::rename(root.join("scan.png"), root.join("Trip/renamed.png")).unwrap();
    assert_eq!(before.iter().collect::<HashSet<_>>(), ids().await.iter().collect());
    let open = library(PhotoFilter::default());
    let (listed, _) = open.asset_ids().await.unwrap();
    std::fs::write(root.join("raw.dng"), "other").unwrap();
    touch(&root.join("raw.dng"), 1_600_000_001);
    assert_ne!(before, ids().await);
    // Never uploads other contents under the ID of the old ones.
    let mut failed = 0;
    for id in &listed { if open.export(id).await.is_err() { failed += 1; } }
    assert_eq!(failed, 1);

    let missing = PhotoLibrary::with_cache(dir.path().join("nothing"), PhotoFilter::default(), None, dir.path().join("library.sqlite"));
    assert!(missing.asset_ids().await.unwrap_err().to_string().contains("is not available"));
}

#[tokio::test]
async fn photos_reach_nextcloud() {
    let cloud = common::Cloud::new().await;
    cloud.state().folder("Photos");
    let dir = tempfile::tempdir().unwrap();
    let source = FakeSource::new(dir.path()).with("live", &[("IMG 1.HEIC", b"image"), ("IMG 1.MOV", b"movie")]).with("empty", &[("a.jpg", b"")]);
    let index = SyncIndex::open(&dir.path().join("index.sqlite")).unwrap();
    let remote = common::dav(cloud.client.clone());
    let run = async || SyncEngine { source: &source, remote: &remote, index: &index, folder: "Photos/Linux",
        temporary: dir.path().join("work"), converts_heic: false, on_event: Arc::new(|event| {
            if let SyncEvent::Failed(failure) = event { panic!("{failure:?}"); }
        }) }.run().await;
    run().await.unwrap();
    let paths = index.remote_paths("live").unwrap().unwrap();
    assert_eq!(cloud.state().text(&paths[0]).unwrap(), "image");
    assert_eq!(cloud.state().text(&paths[1]).unwrap(), "movie");
    assert_eq!(cloud.state().count("PUT"), 3);
    let rebuilt = SyncRebuild { source: &source, remote: &remote, index: &index, folder: "Photos/Linux" }.run(Arc::new(|_| {})).await.unwrap();
    assert_eq!(rebuilt, RebuildResult { total: 2, matched: 2, unverified: 0 });
    run().await.unwrap();
    assert_eq!(cloud.state().count("PUT"), 3);

    // Directly in the root
    let index = SyncIndex::open(&dir.path().join("root.sqlite")).unwrap();
    SyncEngine { source: &source, remote: &remote, index: &index, folder: "", temporary: dir.path().join("work"),
        converts_heic: false, on_event: Arc::new(|_| {}) }.run().await.unwrap();
    assert!(index.remote_paths("live").unwrap().unwrap()[0].starts_with("2024/06/IMG 1_"));
    let rebuilt = SyncRebuild { source: &source, remote: &remote, index: &index, folder: "" }.run(Arc::new(|_| {})).await.unwrap();
    assert_eq!(rebuilt, RebuildResult { total: 2, matched: 2, unverified: 0 });
}
