use crate::account::{Account, Credentials};
use crate::error::{DavConflict, Error, Result, fail};
use crate::listing;
use base64::{Engine, prelude::BASE64_STANDARD};
use bytes::Bytes;
use futures_util::Stream;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Method, RequestBuilder, Response, header};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

/// Nanoseconds since 1970.
pub type Time = i64;
pub const NANOS: i64 = 1_000_000_000;
pub const USER_AGENT: &str = "Drive (Linux)";

pub fn now() -> Time {
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
}

/// An item as Nextcloud reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub parent: String,
    pub path: Vec<String>,
    pub folder: bool,
    pub etag: String,
    pub size: Option<u64>,
    pub modified: Option<Time>,
    #[serde(default)]
    pub pinned: bool,
}

impl Entry {
    pub const ROOT: &str = "root";
    pub fn name(&self) -> &str { self.path.last().map_or("Cloud", String::as_str) }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// Everything but the unreserved characters. The URL parser would silently drop tabs and line breaks.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// The shared connection pool. Never follows redirects, keeps no cookies and caches nothing.
pub fn transport() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| client_builder().build().expect("TLS is available")).clone()
}

pub fn client_builder() -> reqwest::ClientBuilder {
    Client::builder().redirect(reqwest::redirect::Policy::none()).referer(false)
        .https_only(true).connect_timeout(Duration::from_secs(20)).user_agent(USER_AGENT)
}

/// The last time a transfer moved. A total timeout would cut off large files.
#[derive(Clone)]
struct Activity { start: Instant, last: Arc<AtomicU64> }

impl Activity {
    fn new() -> Self { Self { start: Instant::now(), last: Arc::default() } }
    fn mark(&self) { self.last.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed); }
    async fn idle(&self, limit: Duration) {
        loop {
            let last = self.start + Duration::from_millis(self.last.load(Ordering::Relaxed));
            if last.elapsed() >= limit { return; }
            tokio::time::sleep_until((last + limit).into()).await;
        }
    }
}

fn timed_out() -> Error {
    Error::Network { offline: false, message: "Could not reach Nextcloud: The request timed out.".into() }
}

const IDLE: Duration = Duration::from_secs(60);

/// Something to upload. Its size is fixed when the upload starts.
pub trait Upload: Send + Sync + 'static {
    fn size(&self) -> u64;
    /// Fails if the contents changed since the upload started.
    fn read(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize>;
}

/// Tells two states of a local file apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Version { pub size: u64, pub modified: Time }

impl Version {
    pub fn of(data: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self { size: data.len(), modified: data.mtime().saturating_mul(NANOS).saturating_add(data.mtime_nsec()) }
    }

    pub fn check(&self, data: &std::fs::Metadata) -> Result<()> {
        if Self::of(data) == *self { Ok(()) } else { fail("The file changed in the meantime. It is uploaded with the next sync.") }
    }
}

/// One version of a local file. Stops the upload if somebody changes the file.
pub struct FileUpload { file: std::fs::File, version: Version }

impl FileUpload {
    pub fn open(path: &Path, version: Version) -> Result<Arc<Self>> {
        let file = std::fs::File::open(path)?;
        version.check(&file.metadata()?)?;
        Ok(Arc::new(Self { file, version }))
    }
}

impl Upload for FileUpload {
    fn size(&self) -> u64 { self.version.size }
    fn read(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = std::os::unix::fs::FileExt::read_at(&self.file, buffer, offset)?;
        self.version.check(&self.file.metadata()?).map_err(std::io::Error::other)?;
        Ok(count)
    }
}

/// Exactly `size` bytes, or an error that makes the server discard the upload.
fn body(source: Arc<dyn Upload>, activity: Activity, progress: impl Fn(u64) + Send + Sync + 'static)
    -> impl Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    let progress = Arc::new(progress);
    futures_util::stream::try_unfold(0u64, move |offset| {
        let (source, activity, progress) = (source.clone(), activity.clone(), progress.clone());
        async move {
            activity.mark();
            progress(offset);
            let left = source.size() - offset;
            if left == 0 { return Ok(None); }
            let chunk = tokio::task::spawn_blocking(move || {
                let mut buffer = vec![0; left.min(256 * 1024) as usize];
                let count = source.read(offset, &mut buffer)?;
                if count == 0 { return Err(std::io::Error::other("The file got shorter during the upload.")); }
                buffer.truncate(count);
                Ok(Bytes::from(buffer))
            }).await.map_err(std::io::Error::other)??;
            let next = offset + chunk.len() as u64;
            Ok(Some((chunk, next)))
        }
    })
}

#[derive(Clone)]
pub struct Dav {
    pub account: Account,
    pub secrets: Credentials,
    pub client: Client,
}

impl Dav {
    pub fn new(account: Account, secrets: Credentials) -> Self {
        Self { account, secrets, client: transport() }
    }

    fn base(&self) -> Result<Url> {
        let invalid = || Error::Drive("Invalid Nextcloud address".into());
        let base = Url::parse(&self.account.server).map_err(|_| invalid())?;
        let plain = base.scheme() == "https" && base.has_host() && base.username().is_empty()
            && base.password().is_none() && base.query().is_none() && base.fragment().is_none();
        if plain { Ok(base) } else { Err(invalid()) }
    }

    pub fn server_url<S: AsRef<str>>(&self, components: &[S]) -> Result<Url> {
        let mut text = self.base()?.as_str().trim_end_matches('/').to_string();
        for component in components {
            if !valid_name(component.as_ref()) { return fail("Invalid WebDAV path component"); }
            text.push('/');
            text.extend(utf8_percent_encode(component.as_ref(), COMPONENT));
        }
        Url::parse(&text).map_err(|_| Error::Drive("Invalid Nextcloud address".into()))
    }

    pub fn url(&self, path: &[String]) -> Result<Url> {
        let mut components = vec!["remote.php", "dav", "files", &self.account.user];
        components.extend(path.iter().map(String::as_str));
        self.server_url(&components)
    }

    pub fn request(&self, method: Method, path: &[String], etag: Option<&str>) -> Result<RequestBuilder> {
        let mut request = self.signed(method, self.url(path)?)?;
        if let Some(etag) = etag { request = request.header(header::IF_MATCH, etag); }
        Ok(request)
    }

    /// A request to the account API, which works before the user ID is known.
    pub fn ocs(&self, method: Method, path: &[&str]) -> Result<RequestBuilder> {
        let mut url = self.server_url(&[&["ocs", "v2.php"], path].concat())?;
        url.set_query(Some("format=json"));
        Ok(self.signed(method, url)?.header("OCS-APIRequest", "true"))
    }

    pub fn signed(&self, method: Method, url: Url) -> Result<RequestBuilder> {
        let login = self.secrets.login.as_ref().unwrap_or(&self.account.user);
        if login.contains(':') { return fail("Sign in with a user name without a colon."); }
        let mut auth = header::HeaderValue::from_str(
            &format!("Basic {}", BASE64_STANDARD.encode(format!("{login}:{}", self.secrets.password))))
            .map_err(|_| Error::Drive("Invalid credentials".into()))?;
        auth.set_sensitive(true);
        Ok(self.client.request(method, url).header(header::AUTHORIZATION, auth))
    }

    pub fn check(status: u16, allowed: &[u16]) -> Result<()> {
        Err(match status {
            409 => Error::Conflict(DavConflict::Conflict),
            412 => Error::Conflict(DavConflict::Changed),
            423 => Error::Conflict(DavConflict::Locked),
            code if allowed.contains(&code) => return Ok(()),
            code @ (300..=399 | 401 | 403) => Error::NotAuthenticated(code),
            404 => Error::NoSuchItem,
            507 => Error::InsufficientQuota,
            500..=599 => Error::ServerUnreachable,
            code => Error::Status(code),
        })
    }

    async fn send(&self, request: RequestBuilder, activity: &Activity, idle: Duration, allowed: &[u16]) -> Result<Response> {
        let response = tokio::select! {
            response = request.send() => response?,
            () = activity.idle(idle) => return Err(timed_out()),
        };
        Self::check(response.status().as_u16(), allowed)?;
        Ok(response)
    }

    pub async fn read(&self, request: RequestBuilder, allowed: &[u16]) -> Result<Vec<u8>> {
        let mut response = self.send(request, &Activity::new(), IDLE, allowed).await?;
        let mut data = Vec::new();
        while let Some(chunk) = next_chunk(&mut response).await? { data.extend_from_slice(&chunk); }
        Ok(data)
    }

    pub async fn list(&self, path: &[String], parent: &str, children: bool) -> Result<Vec<Entry>> {
        let request = self.request(Method::from_bytes(b"PROPFIND").unwrap(), path, None)?
            .header("Depth", if children { "1" } else { "0" })
            .header(header::CONTENT_TYPE, "application/xml")
            .body(concat!(
                r#"<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop>"#,
                "<oc:fileid/><d:resourcetype/><d:getetag/><d:getcontentlength/><d:getlastmodified/>",
                "</d:prop></d:propfind>"));
        let data = self.read(request, &[207]).await?;
        listing::parse(&data, &self.url(path)?, path, parent)
    }

    /// Without children, a listing always has exactly this item.
    pub async fn stat(&self, path: &[String], parent: &str) -> Result<Entry> {
        Ok(self.list(path, parent, false).await?.swap_remove(0))
    }

    /// The item at a path, or none.
    pub async fn find(&self, path: &[String], parent: &str) -> Result<Option<Entry>> {
        match self.stat(path, parent).await {
            Ok(entry) => Ok(Some(entry)),
            Err(Error::NoSuchItem) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Streams `start..end` of exactly the version in `item`.
    pub async fn stream(&self, item: &Entry, start: u64, end: u64) -> Result<Download> {
        let size = item.size.ok_or(Error::VersionNoLongerAvailable)?;
        let whole = start == 0 && end == size;
        let mut request = self.request(Method::GET, &item.path, Some(&item.etag))?;
        if !whole { request = request.header(header::RANGE, format!("bytes={start}-{}", end - 1)); }
        let response = match self.send(request, &Activity::new(), IDLE, &[200, 206]).await {
            Err(Error::Conflict(DavConflict::Changed) | Error::Status(416)) => return Err(Error::VersionNoLongerAvailable),
            response => response?,
        };
        let text = |name| response.headers().get(name).and_then(|value| value.to_str().ok());
        if text(header::ETAG) != Some(&item.etag) { return Err(Error::VersionNoLongerAvailable); }
        let partial = response.status() == 206;
        if partial {
            let expected = format!("bytes {start}-{}/{size}", end - 1);
            if text(header::CONTENT_RANGE) != Some(&expected) { return Err(Error::VersionNoLongerAvailable); }
        } else if response.content_length().is_some_and(|length| length != size) {
            return Err(Error::VersionNoLongerAvailable);
        }
        // A server may ignore the range and send everything.
        let (position, limit) = if partial { (start, end) } else { (0, size) };
        Ok(Download { response, position, start, end, limit })
    }

    pub async fn download(&self, item: &Entry, target: &Path) -> Result<()> {
        let size = item.size.ok_or(Error::VersionNoLongerAvailable)?;
        let mut stream = self.stream(item, 0, size).await?;
        let partial = target.with_extension("part");
        let result = async {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::create(&partial).await?;
            while let Some((_, chunk)) = stream.next().await? { file.write_all(&chunk).await?; }
            file.flush().await?;
            tokio::fs::rename(&partial, target).await?;
            Ok(())
        }.await;
        if result.is_err() { let _ = std::fs::remove_file(&partial); }
        result
    }

    pub async fn move_item(&self, entry: &Entry, path: &[String], parent: &str) -> Result<Entry> {
        // SabreDAV compares specific If-Match tags only for files. Check folder identity
        // immediately before requiring existence on MOVE. Its ETag changes with anything
        // inside it, which a move keeps, so a different one is no conflict.
        if entry.folder {
            let source = self.stat(&entry.path, &entry.parent).await?;
            if !source.folder || source.id != entry.id { return Err(Error::Conflict(DavConflict::Changed)); }
        }
        self.write("MOVE", &entry.path, Some(if entry.folder { "*" } else { &entry.etag }), None, Some(path)).await?;
        let moved = self.stat(path, parent).await?;
        if moved.id != entry.id || moved.folder != entry.folder || (!entry.folder && moved.etag != entry.etag) {
            return fail("Moved item changed");
        }
        Ok(moved)
    }

    /// Every write names the version it replaces, or requires that there is none.
    pub async fn write(&self, method: &str, path: &[String], etag: Option<&str>,
                       file: Option<Arc<dyn Upload>>, destination: Option<&[String]>) -> Result<Option<String>> {
        if path.is_empty() || (etag.is_none() && method != "PUT" && method != "MKCOL") {
            return fail("Missing WebDAV write precondition");
        }
        let mut request = self.request(Method::from_bytes(method.as_bytes()).unwrap(), path, etag)?;
        if etag.is_none() { request = request.header(header::IF_NONE_MATCH, "*"); }
        if let Some(destination) = destination {
            request = request.header("Destination", self.url(destination)?.as_str()).header("Overwrite", "F");
        }
        let activity = Activity::new();
        if let Some(file) = file { request = with_file(request, file, activity.clone(), |_| {}); }
        let allowed: &[u16] = if method == "DELETE" { &[204] } else { &[201, 204] };
        let response = self.send(request, &activity, IDLE, allowed).await?;
        Ok(response.headers().get(header::ETAG).and_then(|tag| tag.to_str().ok()).map(String::from))
    }

    /// An upload with progress, for photos. Never replaces a file.
    pub async fn put_new(&self, path: &[String], file: Arc<dyn Upload>, modified: Option<Time>,
                         progress: impl Fn(f64) + Send + Sync + 'static) -> Result<()> {
        let mut request = self.request(Method::PUT, path, None)?.header(header::IF_NONE_MATCH, "*");
        if let Some(date) = modified.filter(|date| *date >= NANOS) { request = request.header("X-OC-MTime", date / NANOS); }
        let activity = Activity::new();
        let total = file.size().max(1) as f64;
        let request = with_file(request, file, activity.clone(), move |sent| progress(sent as f64 / total));
        self.send(request, &activity, Duration::from_secs(300), &[201, 204]).await.map(|_| ())
    }
}

fn with_file(request: RequestBuilder, file: Arc<dyn Upload>, activity: Activity,
             progress: impl Fn(u64) + Send + Sync + 'static) -> RequestBuilder {
    request.header(header::CONTENT_TYPE, "application/octet-stream").header(header::CONTENT_LENGTH, file.size())
        .body(reqwest::Body::wrap_stream(body(file, activity, progress)))
}

async fn next_chunk(response: &mut Response) -> Result<Option<Bytes>> {
    tokio::time::timeout(IDLE, response.chunk()).await.map_err(|_| timed_out())?.map_err(Error::from)
}

pub struct Download { response: Response, position: u64, start: u64, end: u64, limit: u64 }

impl Download {
    /// The next requested bytes and their offset. Ends only after all of them, a truncated transfer is an error.
    pub async fn next(&mut self) -> Result<Option<(u64, Bytes)>> {
        loop {
            // Reads up to the end of the body to notice one that is too long.
            if self.position >= self.end && self.limit > self.end { return Ok(None); }
            let Some(mut chunk) = next_chunk(&mut self.response).await? else {
                return if self.position == self.limit { Ok(None) } else {
                    Err(Error::Network { offline: false, message: "The download was cut off.".into() })
                };
            };
            let mut offset = self.position;
            self.position += chunk.len() as u64;
            if self.position > self.limit { return Err(Error::VersionNoLongerAvailable); }
            if self.position <= self.start { continue; }
            if offset < self.start {
                chunk = chunk.split_off((self.start - offset) as usize);
                offset = self.start;
            }
            chunk.truncate((self.end - offset) as usize);
            return Ok(Some((offset, chunk)));
        }
    }
}
