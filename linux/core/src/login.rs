use crate::account::{Account, Credentials, remove_if_present};
use crate::dav::{Dav, Entry, transport, valid_name};
use crate::error::{Error, Result, fail};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Method, header};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Nextcloud Login Flow v2: the user signs in with their browser and the server
/// hands this app its own app password. The app never sees the real one.
/// https://docs.nextcloud.com/server/latest/developer_manual/client_apis/LoginFlow/
pub struct LoginFlow {
    pub server: Url,
    pub client: Client,
    pub interval: Duration,
    /// The server forgets the token after 20 minutes.
    pub lifetime: Duration,
}

#[derive(Debug, Deserialize)]
pub struct Poll { pub token: String, pub endpoint: Url }

#[derive(Debug, Deserialize)]
pub struct Request {
    pub poll: Poll,
    /// To be opened in the default browser.
    pub login: Url,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant { pub server: Url, pub login_name: String, pub app_password: String }

/// Accepts what people type or copy from the browser, such as `cloud.example.com/`.
pub fn address(text: &str) -> Result<Url> {
    let mut text = text.trim().to_string();
    if !text.contains("://") { text.insert_str(0, "https://"); }
    let text = text.trim_end_matches('/');
    let text = text.strip_suffix("/index.php").unwrap_or(text);
    match Url::parse(text) {
        Ok(url) if url.scheme() == "https" && url.has_host() && url.username().is_empty() && url.password().is_none()
            && url.query().is_none() && url.fragment().is_none() => Ok(url),
        _ => fail("Enter the HTTPS address of your Nextcloud, for example https://cloud.example.com."),
    }
}

/// Without the slash that the URL parser adds to a bare host.
pub fn server_text(url: &Url) -> String { url.as_str().trim_end_matches('/').into() }

impl LoginFlow {
    pub fn new(server: Url) -> Self {
        Self { server, client: transport(), interval: Duration::from_secs(1), lifetime: Duration::from_secs(20 * 60) }
    }

    pub async fn start(&self) -> Result<Request> {
        let url = Url::parse(&format!("{}/index.php/login/v2", server_text(&self.server)))
            .map_err(|_| Error::Drive("Invalid Nextcloud address".into()))?;
        let (data, status) = self.post(url, None).await?;
        match status {
            200 => {}
            300..=399 => return fail("This address redirects. Enter the address your browser shows when Nextcloud is open."),
            _ => return fail(format!("No Nextcloud sign-in found at this address (HTTP {status}).")),
        }
        let request: Request = serde_json::from_slice(&data)
            .map_err(|_| Error::Drive("No Nextcloud sign-in found at this address.".into()))?;
        self.check(&request.poll.endpoint)?;
        self.check(&request.login)?;
        Ok(request)
    }

    /// Waits until the user has granted access. The server returns the grant only once.
    pub async fn wait(&self, request: &Request) -> Result<Grant> {
        let body = format!("token={}", utf8_percent_encode(&request.poll.token, NON_ALPHANUMERIC));
        let end = Instant::now() + self.lifetime;
        while Instant::now() < end {
            match self.post(request.poll.endpoint.clone(), Some(body.clone())).await {
                Ok((data, 200)) => {
                    let grant: Grant = serde_json::from_slice(&data)?;
                    self.check(&grant.server)?;
                    if grant.login_name.is_empty() || grant.app_password.is_empty() {
                        return fail("Nextcloud returned an incomplete sign-in.");
                    }
                    return Ok(grant);
                }
                Ok((_, 404 | 429 | 500..=599)) => {} // Not granted yet, or busy.
                Ok((_, status)) => return fail(format!("Nextcloud stopped the sign-in (HTTP {status}).")),
                // Keep waiting: the network may change while the user is in the browser.
                Err(Error::Network { .. }) => {}
                Err(error) => return Err(error),
            }
            tokio::time::sleep(self.interval).await;
        }
        fail("The sign-in expired. Try again.")
    }

    /// The server chooses these addresses. Never send the token or password anywhere else, or unencrypted.
    fn check(&self, url: &Url) -> Result<()> {
        if url.scheme() == "https" && url.host_str() == self.server.host_str()
            && url.port_or_known_default() == self.server.port_or_known_default() { return Ok(()); }
        fail(format!(
            "Nextcloud returned a sign-in address on another server ({}://{}). Enter that address if it is right, or check “overwrite.cli.url” and “overwriteprotocol” on the server.",
            url.scheme(), url.host_str().unwrap_or("")))
    }

    async fn post(&self, url: Url, body: Option<String>) -> Result<(Vec<u8>, u16)> {
        // The user agent names the app password in the user's Nextcloud security settings.
        let mut request = self.client.post(url).timeout(Duration::from_secs(30)).header(header::ACCEPT, "application/json");
        request = match body {
            Some(body) => request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(body),
            None => request.header(header::CONTENT_LENGTH, 0),
        };
        let response = request.send().await?;
        let status = response.status().as_u16();
        Ok((response.bytes().await?.to_vec(), status))
    }
}

impl Dav {
    /// The ID used in WebDAV paths. People can also sign in with an email address, which is not the ID.
    pub async fn user_id(&self) -> Result<String> {
        match self.current_user().await?["id"].as_str() {
            Some(id) if valid_name(id) => Ok(id.into()),
            _ => fail("Nextcloud returned an invalid user ID."),
        }
    }

    /// Deletes the app password that this request is signed with.
    pub async fn revoke_app_password(&self) -> Result<()> {
        let request = self.ocs(Method::DELETE, &["core", "apppassword"])?.timeout(Duration::from_secs(10));
        self.read(request, &[200]).await.map(|_| ())
    }
}

/// Checks a new sign-in and stores it. An app password that ends up unused is revoked.
pub async fn connect(mut account: Account, existing: bool, grant: Grant, cancelled: &CancellationToken) -> Result<Account> {
    if !existing { account.server = server_text(&grant.server); }
    let secrets = Credentials { password: grant.app_password, login: Some(grant.login_name) };
    let mut dav = Dav::new(account.clone(), secrets.clone());
    let checked = async {
        let user = dav.user_id().await?;
        if existing && user != account.user {
            return fail(format!(
                "You signed in as “{user}”, but this location belongs to “{}”. Sign out in the browser and try again.", account.user));
        }
        account.user = user;
        dav.account = account.clone();
        if !dav.stat(&[], Entry::ROOT).await?.folder { return fail("Expected a Nextcloud folder"); }
        if cancelled.is_cancelled() { return Err(Error::Cancelled); }
        let previous = if existing { account.credentials().await.ok() } else { None };
        account.store(Some(&secrets)).await?;
        if !existing && let Err(error) = account.save() {
            let _ = account.store(None).await;
            return Err(error);
        }
        Ok(previous)
    }.await;
    match checked {
        Ok(previous) => {
            if let Some(previous) = previous { account.revoke(previous).await; }
            Ok(account)
        }
        Err(error) => {
            let _ = dav.revoke_app_password().await;
            Err(error)
        }
    }
}

impl Account {
    /// Deletes an app password on the server, unless the user created it and may use it elsewhere.
    /// The account is removed or replaced even if that fails.
    pub async fn revoke(&self, credentials: Credentials) {
        if credentials.login.is_none() { return; }
        if let Err(error) = Dav::new(self.clone(), credentials).revoke_app_password().await {
            eprintln!("App password was not revoked: {error}");
        }
    }

    /// Signs out and deletes the sign-in. Files and sync state are left to the caller.
    pub async fn forget(&self) -> Result<()> {
        if let Ok(credentials) = self.credentials().await { self.revoke(credentials).await; }
        self.store(None).await?;
        remove_if_present(&self.file("account")?)
    }
}
