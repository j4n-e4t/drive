//! An HTTPS server in this process, and on top of it a small Nextcloud with the preconditions the app relies on.
#![allow(dead_code)]

use bytes::Bytes;
use drive_core::account::{Account, Credentials};
use drive_core::dav::{Dav, client_builder};
use futures_util::StreamExt;
use http_body_util::{BodyExt, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::Frame;
use hyper::{Request, Response, body::Incoming, service::service_fn};
use percent_encoding::percent_decode_str;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const HOST: &str = "cloud.example.org";

pub struct Call { pub method: String, pub path: String, pub query: String, pub headers: hyper::HeaderMap, pub body: Vec<u8> }

impl Call {
    pub fn header(&self, name: &str) -> Option<&str> { self.headers.get(name).and_then(|value| value.to_str().ok()) }
    pub fn name(&self) -> String { decode(self.path.rsplit('/').next().unwrap()) }
}

fn decode(text: &str) -> String { percent_decode_str(text).decode_utf8().unwrap().into_owned() }

#[derive(Default)]
pub struct Reply {
    pub code: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    /// Between two parts of the body.
    pub pause: Duration,
    /// Closes the connection instead of answering.
    pub hang_up: bool,
}

impl Reply {
    pub fn code(code: u16) -> Self { Self { code, ..Self::default() } }
    pub fn text(code: u16, body: impl Into<String>) -> Self { Self { code, body: body.into().into_bytes(), ..Self::default() } }
    pub fn tag(mut self, tag: &str) -> Self { self.headers.push(("ETag", tag.into())); self }
}

/// Serves until the test ends. Returns a client that only reaches this server.
pub async fn serve(answer: impl Fn(Call) -> Reply + Send + Sync + 'static) -> reqwest::Client {
    let certified = rcgen::generate_simple_self_signed([HOST.to_string()]).unwrap();
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key).unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, answer) = (acceptor.clone(), answer.clone());
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else { return };
                let service = service_fn(move |request: Request<Incoming>| {
                    let answer = answer.clone();
                    async move {
                        let (parts, body) = request.into_parts();
                        // An upload that was cut off is never stored.
                        let body = body.collect().await.map_err(std::io::Error::other)?.to_bytes().to_vec();
                        let call = Call {
                            method: parts.method.to_string(), path: parts.uri.path().into(),
                            query: parts.uri.query().unwrap_or("").into(), headers: parts.headers, body,
                        };
                        let reply = tokio::task::spawn_blocking(move || answer(call)).await.map_err(std::io::Error::other)?;
                        if reply.hang_up { return Err(std::io::Error::other("hung up")); }
                        let mut response = Response::builder().status(reply.code).header("Content-Length", reply.body.len());
                        for (name, value) in reply.headers { response = response.header(name, value); }
                        let chunks: Vec<Bytes> = reply.body.chunks(64 * 1024).map(Bytes::copy_from_slice).collect();
                        let pause = reply.pause;
                        let body = futures_util::stream::iter(chunks).then(move |chunk| async move {
                            tokio::time::sleep(pause).await;
                            Ok::<_, std::io::Error>(Frame::data(chunk))
                        });
                        Ok(response.body(UnsyncBoxBody::new(StreamBody::new(body))).unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), service).await;
            });
        }
    });
    client_builder().add_root_certificate(reqwest::Certificate::from_der(certified.cert.der()).unwrap())
        .resolve(HOST, address).no_proxy().build().unwrap()
}

pub fn account() -> Account { Account::new("Personal", &format!("https://{HOST}/nc"), "a b") }

pub fn dav(client: reqwest::Client) -> Dav {
    Dav { account: account(), secrets: Credentials { password: "fixture".into(), login: None }, client }
}

#[derive(Clone, Debug, PartialEq)]
pub struct File { pub id: u64, pub version: u64, pub body: Option<Vec<u8>> }
impl File { pub fn tag(&self) -> String { format!("\"{}-{}\"", self.id, self.version) } }

type Hook = Box<dyn FnOnce(&mut State) + Send>;

#[derive(Default)]
pub struct State {
    /// By path. The root is the empty path.
    pub files: BTreeMap<String, File>,
    next: u64,
    /// Method and path of every request.
    pub calls: Vec<(String, String)>,
    pub ranges: Vec<Option<String>>,
    pub offline: bool,
    pub signed_out: bool,
    /// Runs once, after an upload arrived but before it is stored.
    pub before_put: Option<Hook>,
    /// Stores the next upload, but never says so.
    pub lose_reply: bool,
    pub pause: Duration,
    /// Answers with this status for paths that contain the text.
    pub fail: Option<(String, u16)>,
}

impl State {
    fn touch(&mut self, path: &str) {
        // As in Nextcloud, a change gives all folders above a new version.
        let mut path = path;
        while !path.is_empty() {
            path = path.rfind('/').map_or("", |slash| &path[..slash]);
            if let Some(folder) = self.files.get_mut(path) { folder.version += 1; }
        }
    }

    pub fn put(&mut self, path: &str, body: impl Into<Vec<u8>>) { self.store(path, Some(body.into())); }
    pub fn folder(&mut self, path: &str) { self.store(path, None); }

    fn store(&mut self, path: &str, body: Option<Vec<u8>>) {
        self.next += 1;
        let id = self.next;
        let file = self.files.entry(path.into()).or_insert(File { id, version: 0, body: None });
        file.version += 1;
        file.body = body;
        self.touch(path);
    }

    pub fn remove(&mut self, path: &str) {
        self.files.retain(|name, _| name != path && !name.starts_with(&format!("{path}/")));
        self.touch(path);
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        let moved: Vec<_> = self.files.iter().filter(|(name, _)| *name == from || name.starts_with(&format!("{from}/")))
            .map(|(name, file)| (name.clone(), file.clone())).collect();
        for (name, file) in moved {
            self.files.remove(&name);
            self.files.insert(format!("{to}{}", &name[from.len()..]), file);
        }
        self.touch(from);
        self.touch(to);
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.files.get(path)?.body.clone().map(|body| String::from_utf8_lossy(&body).into_owned())
    }

    /// All paths but the root.
    pub fn paths(&self) -> Vec<&str> { self.files.keys().map(String::as_str).filter(|path| !path.is_empty()).collect() }
    pub fn count(&self, method: &str) -> usize { self.calls.iter().filter(|call| call.0 == method).count() }

    fn row(&self, path: &str) -> String {
        let file = &self.files[path];
        let href: String = path.split('/').map(|part| percent_encoding::utf8_percent_encode(part, percent_encoding::NON_ALPHANUMERIC).to_string())
            .collect::<Vec<_>>().join("/");
        let kind = if file.body.is_none() { "<d:collection/>" } else { "" };
        let size = file.body.as_ref().map(|body| format!("<d:getcontentlength>{}</d:getcontentlength>", body.len())).unwrap_or_default();
        format!("<d:response><d:href>/nc/remote.php/dav/files/a%20b/{href}</d:href><d:propstat><d:prop><oc:fileid>{}</oc:fileid>\
            <d:resourcetype>{kind}</d:resourcetype><d:getetag>{}</d:getetag>{size}<d:getlastmodified>Mon, 10 Jun 2024 06:13:20 GMT</d:getlastmodified>\
            </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", file.id, file.tag().replace('"', "&quot;"))
    }

    fn answer(&mut self, call: Call) -> Reply {
        let prefix = "/nc/remote.php/dav/files/a%20b";
        let Some(path) = call.path.strip_prefix(prefix) else { return Reply::code(404) };
        let path = decode(path).trim_matches('/').to_string();
        self.calls.push((call.method.clone(), path.clone()));
        if self.offline { return Reply { hang_up: true, ..Reply::default() }; }
        if self.signed_out { return Reply::code(401); }
        if let Some((text, code)) = &self.fail && path.contains(text.as_str()) { return Reply::code(*code); }
        if call.method == "PUT" && let Some(hook) = self.before_put.take() { hook(self); }
        let existing = self.files.get(&path).cloned();
        let parent = path.rfind('/').map_or("", |slash| &path[..slash]);
        if !self.files.get(parent).is_some_and(|parent| parent.body.is_none()) {
            return Reply::code(if matches!(call.method.as_str(), "PUT" | "MKCOL") { 409 } else { 404 });
        }
        let tag = existing.as_ref().map(File::tag);
        if let Some(expected) = call.header("if-match") && Some(expected) != tag.as_deref() && !(expected == "*" && tag.is_some()) {
            return Reply::code(if existing.is_none() && call.method != "PUT" { 404 } else { 412 });
        }
        if call.header("if-none-match") == Some("*") && existing.is_some() && call.method == "PUT" { return Reply::code(412); }
        match call.method.as_str() {
            "PROPFIND" => {
                let Some(file) = existing else { return Reply::code(404) };
                let mut rows = self.row(&path);
                if call.header("depth") == Some("1") && file.body.is_none() {
                    let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
                    for name in self.files.keys().filter(|name| !name.is_empty() && name.strip_prefix(&prefix).is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))) {
                        rows += &self.row(name);
                    }
                }
                Reply::text(207, format!("<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">{rows}</d:multistatus>"))
            }
            "GET" => {
                let Some(body) = existing.as_ref().and_then(|file| file.body.clone()) else { return Reply::code(404) };
                self.ranges.push(call.header("range").map(String::from));
                let mut reply = Reply { code: 200, pause: self.pause, ..Reply::default() }.tag(&tag.unwrap());
                if let Some((start, end)) = call.header("range").and_then(|range| range.strip_prefix("bytes=")?.split_once('-')) {
                    let (start, end) = (start.parse::<usize>().unwrap(), end.parse::<usize>().unwrap());
                    reply.code = 206;
                    reply.headers.push(("Content-Range", format!("bytes {start}-{end}/{}", body.len())));
                    reply.body = body[start..=end].to_vec();
                } else { reply.body = body; }
                reply
            }
            "PUT" => {
                self.store(&path, Some(call.body));
                if std::mem::take(&mut self.lose_reply) { return Reply { hang_up: true, ..Reply::default() }; }
                Reply::code(if existing.is_some() { 204 } else { 201 }).tag(&self.files[&path].tag())
            }
            "MKCOL" if existing.is_some() => Reply::code(405),
            "MKCOL" => { self.folder(&path); Reply::code(201) }
            "DELETE" if existing.is_none() => Reply::code(404),
            "DELETE" => { self.remove(&path); Reply::code(204) }
            "MOVE" => {
                let target = url::Url::parse(call.header("destination").unwrap()).unwrap();
                let target = decode(target.path().strip_prefix(prefix).unwrap()).trim_matches('/').to_string();
                assert_eq!(call.header("overwrite"), Some("F"));
                if existing.is_none() { return Reply::code(404); }
                if self.files.contains_key(&target) { return Reply::code(412); }
                if target.starts_with(&format!("{path}/")) { return Reply::code(403); }
                let parent = target.rfind('/').map_or("", |slash| &target[..slash]);
                if !self.files.get(parent).is_some_and(|parent| parent.body.is_none()) { return Reply::code(409); }
                self.rename(&path, &target);
                Reply::code(201)
            }
            other => panic!("Unexpected method {other}"),
        }
    }
}

#[derive(Clone)]
pub struct Cloud { state: Arc<Mutex<State>>, pub client: reqwest::Client }

impl Cloud {
    pub async fn new() -> Self {
        let state = Arc::new(Mutex::new(State { next: 100, ..State::default() }));
        state.lock().unwrap().files.insert(String::new(), File { id: 1, version: 1, body: None });
        let shared = state.clone();
        let client = serve(move |call| shared.lock().unwrap().answer(call)).await;
        Self { state, client }
    }

    pub fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap() }
}

/// Accounts, sync state and passwords of all tests in this process, away from the user's.
pub fn data_directory() -> std::path::PathBuf {
    static DIRECTORY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIRECTORY.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        // SAFETY: every test calls this first, and nothing else changes the environment.
        unsafe {
            std::env::set_var("DRIVE_DATA_DIR", directory.path());
            std::env::set_var("DRIVE_SECRET_STORE", "file");
        }
        directory
    }).path().into()
}

pub async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if check() { return; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("Never happened: {what}");
}
