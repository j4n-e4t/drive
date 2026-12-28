use crate::dav::Upload;
use crate::error::{Error, Result};
use std::fs::File;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::watch;

const MIN_WINDOW: u64 = 1 << 20;
const MAX_WINDOW: u64 = 64 << 20;
/// A reader this far ahead of a running transfer gets its own.
const PATIENCE: u64 = 2 << 20;
const MAX_FLIGHTS: usize = 4;

/// Sorted, separate byte ranges.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    pub fn add(&mut self, start: u64, end: u64) {
        if start >= end { return; }
        let from = self.0.partition_point(|range| range.1 < start);
        let to = self.0.partition_point(|range| range.0 <= end);
        let merged = self.0[from..to].iter().fold((start, end), |all, range| (all.0.min(range.0), all.1.max(range.1)));
        self.0.splice(from..to, [merged]);
    }

    /// The end of the range that holds this position, or the position itself.
    pub fn covered(&self, position: u64) -> u64 {
        self.0.iter().find(|range| range.0 <= position && position < range.1).map_or(position, |range| range.1)
    }

    /// Where the next range after this position starts.
    fn next(&self, position: u64) -> Option<u64> {
        self.0.iter().map(|range| range.0).find(|start| *start > position)
    }
}

/// One running transfer. Its end shrinks when another transfer takes over the rest.
struct Flight { id: u64, position: u64, end: u64, progress: watch::Sender<Option<Error>> }

struct Fetch {
    size: u64,
    present: Ranges,
    flights: Vec<Flight>,
    next_id: u64,
    /// How much to request at once. Grows while a reader goes through the file in order.
    window: u64,
    expected: u64,
    /// Local contents replaced the remote ones.
    stopped: bool,
}

pub enum Plan {
    Ready,
    /// Changes with every received chunk. Closes when the transfer is over.
    Wait(watch::Receiver<Option<Error>>),
    /// A new transfer to run, which the reader waits for.
    Start(u64, watch::Receiver<Option<Error>>),
}

/// The local copy of one version of a file. Missing parts of the sparse file are
/// streamed in when somebody reads them.
pub struct Content {
    pub ino: u64,
    /// The remote file and version that the missing parts come from.
    pub remote: String,
    pub etag: String,
    path: PathBuf,
    file: File,
    fetch: Mutex<Fetch>,
    length: AtomicU64,
    complete: AtomicBool,
    /// Counts local changes, so an upload notices them.
    generation: AtomicU64,
    discarded: AtomicBool,
    pub used: AtomicI64,
}

impl Content {
    /// An empty sparse file of the remote size.
    pub fn create(directory: &Path, ino: u64, remote: &str, etag: &str, size: u64) -> Result<Arc<Self>> {
        let path = directory.join(ino.to_string());
        let file = File::options().read(true).write(true).create(true).truncate(true).mode(0o600).open(&path)?;
        file.set_len(size)?;
        Ok(Self::new(path, file, ino, remote, etag, size, size == 0))
    }

    /// A complete copy from an earlier run.
    pub fn open(directory: &Path, ino: u64, remote: &str, etag: &str) -> Result<Arc<Self>> {
        let path = directory.join(ino.to_string());
        let file = File::options().read(true).write(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self::new(path, file, ino, remote, etag, size, true))
    }

    fn new(path: PathBuf, file: File, ino: u64, remote: &str, etag: &str, size: u64, complete: bool) -> Arc<Self> {
        Arc::new(Self {
            ino, remote: remote.into(), etag: etag.into(), path, file,
            fetch: Mutex::new(Fetch {
                size, present: Ranges::default(), flights: Vec::new(), next_id: 0, window: MIN_WINDOW, expected: 0, stopped: complete,
            }),
            length: size.into(), complete: complete.into(), generation: 0.into(), discarded: false.into(),
            used: crate::dav::now().into(),
        })
    }

    fn fetch(&self) -> MutexGuard<'_, Fetch> { self.fetch.lock().unwrap() }
    pub fn path(&self) -> &Path { &self.path }
    pub fn len(&self) -> u64 { self.length.load(Ordering::SeqCst) }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    pub fn is_complete(&self) -> bool { self.complete.load(Ordering::SeqCst) }
    pub fn generation(&self) -> u64 { self.generation.load(Ordering::SeqCst) }
    pub fn is_downloading(&self) -> bool { !self.fetch().flights.is_empty() }
    pub fn sync(&self) -> Result<()> { Ok(self.file.sync_data()?) }

    /// Bytes on disk.
    pub fn stored(&self) -> u64 {
        if self.is_complete() { self.len() } else { self.fetch().present.0.iter().map(|range| range.1 - range.0).sum() }
    }

    /// Deletes the local file as soon as nobody uses it any more, and stops its uploads.
    pub fn discard(&self) {
        self.discarded.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    // MARK: Local access

    pub fn read_at(&self, offset: u64, size: usize) -> Result<Vec<u8>> {
        self.used.store(crate::dav::now(), Ordering::Relaxed);
        let mut buffer = vec![0; size];
        let mut count = 0;
        while count < size {
            match self.file.read_at(&mut buffer[count..], offset + count as u64) {
                Ok(0) => break,
                Ok(read) => count += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        buffer.truncate(count);
        Ok(buffer)
    }

    /// Only for complete contents.
    pub fn write_at(&self, offset: u64, data: &[u8]) -> Result<()> {
        // Counted before the write. An upload that read any of the new bytes sees the new count afterwards.
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.file.write_all_at(data, offset)?;
        self.length.fetch_max(offset + data.len() as u64, Ordering::SeqCst);
        Ok(())
    }

    /// Anything but a size of zero needs complete contents.
    pub fn truncate(&self, size: u64) -> Result<()> {
        let mut fetch = self.fetch();
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.file.set_len(size)?;
        self.length.store(size, Ordering::SeqCst);
        fetch.stopped = true;
        self.complete.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// The contents of this generation. The upload fails if they change before it is over.
    pub fn upload(self: &Arc<Self>, generation: u64) -> Arc<dyn Upload> {
        Arc::new(Snapshot { generation, size: self.len(), content: self.clone() })
    }

    // MARK: Streaming

    /// What a reader of `start..end` has to do next. `whole` asks for the rest of the file at once.
    pub fn plan(&self, start: u64, end: u64, whole: bool) -> Plan {
        if self.is_complete() { return Plan::Ready; }
        let mut fetch = self.fetch();
        if fetch.stopped { return Plan::Ready; }
        let end = end.min(fetch.size);
        let mut position = start;
        while position < end {
            let covered = fetch.present.covered(position);
            if covered == position { break; }
            position = covered;
        }
        if position >= end { return Plan::Ready; }
        if let Some(index) = fetch.flights.iter().position(|flight| flight.position <= position && position < flight.end) {
            let near = whole || position - fetch.flights[index].position <= PATIENCE || fetch.flights.len() >= MAX_FLIGHTS;
            if near { return Plan::Wait(fetch.flights[index].progress.subscribe()); }
            let end = std::mem::replace(&mut fetch.flights[index].end, position);
            return fetch.launch(position, end);
        }
        let sequential = start.abs_diff(fetch.expected) <= MIN_WINDOW;
        if !sequential { fetch.window = MIN_WINDOW; }
        let length = if whole { u64::MAX } else { fetch.window.max(end - position) };
        fetch.request(position, length)
    }

    /// Starts the next transfer before a sequential reader gets there.
    pub fn read_ahead(&self, start: u64, end: u64) -> Option<u64> {
        if self.is_complete() { return None; }
        let mut fetch = self.fetch();
        if fetch.stopped { return None; }
        let sequential = start.abs_diff(fetch.expected) <= MIN_WINDOW;
        fetch.expected = if sequential { fetch.expected.max(end) } else { end };
        if !sequential { fetch.window = MIN_WINDOW; }
        if !sequential || fetch.flights.len() >= MAX_FLIGHTS { return None; }
        let mut position = end;
        loop {
            let next = fetch.flights.iter().filter(|flight| flight.position <= position && position < flight.end)
                .map(|flight| flight.end).max().unwrap_or_else(|| fetch.present.covered(position));
            if next == position { break; }
            position = next;
        }
        if position >= fetch.size || position - end > fetch.window / 2 { return None; }
        fetch.window = (fetch.window * 2).min(MAX_WINDOW);
        let window = fetch.window;
        match fetch.request(position, window) { Plan::Start(id, _) => Some(id), _ => None }
    }

    /// What is left of a transfer, or nothing if it is over.
    pub fn remaining(&self, id: u64) -> Option<(u64, u64)> {
        let fetch = self.fetch();
        if fetch.stopped { return None; }
        let flight = fetch.flights.iter().find(|flight| flight.id == id)?;
        // Nobody will read the rest. A program that still has the file open asks again.
        let unwanted = self.discarded.load(Ordering::SeqCst) && flight.progress.receiver_count() == 0;
        (flight.position < flight.end && !unwanted).then_some((flight.position, flight.end))
    }

    /// Returns false if the rest is not needed.
    pub fn store(&self, id: u64, offset: u64, data: &[u8]) -> Result<bool> {
        let mut fetch = self.fetch();
        if fetch.stopped { return Ok(false); }
        let end = offset + data.len() as u64;
        self.file.write_all_at(data, offset)?;
        fetch.present.add(offset, end);
        let Some(flight) = fetch.flights.iter_mut().find(|flight| flight.id == id) else { return Ok(false) };
        flight.position = end;
        flight.progress.send_replace(None);
        Ok(flight.position < flight.end)
    }

    /// Ends a transfer and wakes its readers. Returns whether this completed the file.
    pub fn finish(&self, id: u64, error: Option<Error>) -> Result<bool> {
        let mut fetch = self.fetch();
        let Some(index) = fetch.flights.iter().position(|flight| flight.id == id) else { return Ok(false) };
        let flight = fetch.flights.swap_remove(index);
        if error.is_some() { flight.progress.send_replace(error); }
        if fetch.stopped || self.is_complete() || fetch.present.covered(0) < fetch.size { return Ok(false); }
        // On disk before it is remembered as complete.
        self.file.sync_data()?;
        self.complete.store(true, Ordering::SeqCst);
        Ok(true)
    }
}

impl Fetch {
    /// Up to the next part that is there or on its way.
    fn request(&mut self, start: u64, length: u64) -> Plan {
        let end = self.present.next(start).into_iter()
            .chain(self.flights.iter().map(|flight| flight.position).filter(|position| *position > start))
            .fold(self.size.min(start.saturating_add(length)), u64::min);
        self.launch(start, end)
    }

    fn launch(&mut self, position: u64, end: u64) -> Plan {
        self.next_id += 1;
        let (progress, receiver) = watch::channel(None);
        self.flights.push(Flight { id: self.next_id, position, end, progress });
        Plan::Start(self.next_id, receiver)
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        if *self.discarded.get_mut() { let _ = std::fs::remove_file(&self.path); }
    }
}

struct Snapshot { content: Arc<Content>, generation: u64, size: u64 }

impl Upload for Snapshot {
    fn size(&self) -> u64 { self.size }
    fn read(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.content.file.read_at(buffer, offset)?;
        if self.content.generation() != self.generation { return Err(std::io::Error::other(Error::Interrupted)); }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let mut ranges = Ranges::default();
        ranges.add(10, 20);
        ranges.add(30, 40);
        ranges.add(0, 5);
        assert_eq!(ranges.0, [(0, 5), (10, 20), (30, 40)]);
        assert_eq!((ranges.covered(5), ranges.covered(10), ranges.next(10)), (5, 20, Some(30)));
        ranges.add(20, 30);
        assert_eq!(ranges.0, [(0, 5), (10, 40)]);
        ranges.add(5, 5);
        ranges.add(4, 50);
        assert_eq!(ranges.0, [(0, 50)]);
    }

    fn started(plan: Plan) -> u64 {
        match plan { Plan::Start(id, _) => id, Plan::Wait(_) => panic!("waits"), Plan::Ready => panic!("ready") }
    }

    #[test]
    fn streams_only_what_is_read() {
        let directory = tempfile::tempdir().unwrap();
        let size = 20 * MIN_WINDOW;
        let content = Content::create(directory.path(), 5, "7", "\"v\"", size).unwrap();
        let first = started(content.plan(0, 100, false));
        assert_eq!(content.remaining(first), Some((0, MIN_WINDOW)));
        assert!(matches!(content.plan(50, 100, false), Plan::Wait(_)));
        // A jump to the end gets its own small transfer.
        let last = started(content.plan(size - 10, size, false));
        assert_eq!(content.remaining(last), Some((size - 10, size)));
        assert!(content.store(first, 0, &[1; 4096]).unwrap());
        assert!(matches!(content.plan(0, 4096, false), Plan::Ready));
        assert!(matches!(content.plan(0, 4097, false), Plan::Wait(_)));
        // The transfer that covers the rest stops where the next one starts.
        let rest = started(content.plan(MIN_WINDOW, size, true));
        assert_eq!(content.remaining(rest), Some((MIN_WINDOW, size - 10)));
        assert!(!content.store(last, size - 10, &[9; 10]).unwrap());
        assert!(!content.finish(last, None).unwrap());
        // A reader far ahead takes over the end of a running transfer.
        let ahead = started(content.plan(10 * MIN_WINDOW, 10 * MIN_WINDOW + 1, false));
        assert_eq!(content.remaining(rest), Some((MIN_WINDOW, 10 * MIN_WINDOW)));
        assert_eq!(content.remaining(ahead), Some((10 * MIN_WINDOW, size - 10)));
        assert_eq!(content.stored(), 4106);
    }

    #[test]
    fn local_changes_stop_transfers_and_uploads() {
        let directory = tempfile::tempdir().unwrap();
        let content = Content::create(directory.path(), 5, "7", "\"v\"", 100).unwrap();
        let id = started(content.plan(0, 100, true));
        content.truncate(0).unwrap();
        assert!(!content.store(id, 0, &[1; 100]).unwrap());
        assert!(content.is_complete() && content.read_at(0, 100).unwrap().is_empty());
        content.write_at(0, b"mine").unwrap();
        let upload = content.upload(content.generation());
        let mut buffer = [0; 10];
        assert_eq!(upload.read(0, &mut buffer).unwrap(), 4);
        content.write_at(0, b"m").unwrap();
        assert!(upload.read(0, &mut buffer).is_err());
        content.discard();
        assert!(content.path().exists());
        let path = content.path().to_path_buf();
        drop((content, upload));
        assert!(!path.exists());
    }
}
