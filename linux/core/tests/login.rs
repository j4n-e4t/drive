//! Ported from Tests/Login.swift.

mod common;

use common::*;
use drive_core::account::{Account, Credentials};
use drive_core::dav::Dav;
use drive_core::login::{LoginFlow, address, server_text};
use reqwest::Method;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ENDPOINT: &str = "https://cloud.example.org/nc/login/v2/poll";

struct State { endpoint: String, grant: String, start: u16, polls: Vec<u16>, revoked: Vec<String>, user: &'static str }

#[tokio::test]
async fn login() {
    data_directory();
    for text in ["cloud.example.org/nc", " https://cloud.example.org/nc/ ", "https://cloud.example.org/nc/index.php/"] {
        assert_eq!(server_text(&address(text).unwrap()), "https://cloud.example.org/nc");
    }
    for text in ["", "http://cloud.example.org", "https://", "https://a:b@cloud.example.org", "https://cloud.example.org/?x=1"] {
        assert!(address(text).is_err());
    }

    let state = Arc::new(Mutex::new(State {
        endpoint: ENDPOINT.into(), grant: "https://cloud.example.org/nc".into(), start: 200, polls: vec![], revoked: vec![], user: "a1b2",
    }));
    let server = state.clone();
    let client = serve(move |call| {
        let mut state = server.lock().unwrap();
        let auth = call.header("authorization").map(String::from);
        match (call.method.as_str(), call.path.as_str()) {
            ("POST", "/nc/index.php/login/v2") => {
                assert!(auth.is_none() && call.header("user-agent") == Some("Drive (Linux)"));
                Reply::text(state.start, format!(r#"{{"poll":{{"token":"a+b/c=&d","endpoint":"{}"}},"login":"https:\/\/cloud.example.org\/nc\/login\/v2\/flow\/x"}}"#, state.endpoint))
            }
            ("POST", "/nc/login/v2/poll") => {
                assert!(call.body == b"token=a%2Bb%2Fc%3D%26d" && auth.is_none());
                assert_eq!(call.header("content-type"), Some("application/x-www-form-urlencoded"));
                let code = if state.polls.is_empty() { 404 } else { state.polls.remove(0) };
                if code == 0 { return Reply { hang_up: true, ..Reply::default() }; }
                Reply::text(code, format!(r#"{{"server":"{}","loginName":"alice@example.org","appPassword":"secret"}}"#, state.grant))
            }
            // Signs in with the login name, not with the ID.
            ("GET", "/nc/ocs/v2.php/cloud/user") => {
                assert_eq!(auth.as_deref(), Some("Basic YWxpY2VAZXhhbXBsZS5vcmc6c2VjcmV0"));
                Reply::text(200, format!(r#"{{"ocs":{{"data":{{"id":"{}","quota":{{"used":1,"total":2}}}}}}}}"#, state.user))
            }
            ("PROPFIND", _) => Reply::text(207, format!("<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\"><d:response><d:href>{}</d:href>\
                <d:propstat><d:prop><oc:fileid>3</oc:fileid><d:resourcetype><d:collection/></d:resourcetype><d:getetag>\"v\"</d:getetag></d:prop>\
                <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>", call.path)),
            ("DELETE", "/nc/ocs/v2.php/core/apppassword") => {
                assert_eq!(call.header("ocs-apirequest"), Some("true"));
                state.revoked.push(auth.unwrap());
                Reply::code(200)
            }
            other => panic!("Unexpected request {other:?}"),
        }
    }).await;
    let mut flow = LoginFlow { client: client.clone(), interval: Duration::from_millis(1), ..LoginFlow::new(address("cloud.example.org/nc").unwrap()) };

    // Never send the token over HTTP or to another host.
    for bad in ["http://cloud.example.org/nc/login/v2/poll", "https://evil.example/nc/login/v2/poll", "https://cloud.example.org:8443/nc/login/v2/poll"] {
        state.lock().unwrap().endpoint = bad.into();
        assert!(flow.start().await.is_err());
    }
    state.lock().unwrap().endpoint = ENDPOINT.into();
    for status in [302, 404] {
        state.lock().unwrap().start = status;
        assert!(flow.start().await.is_err());
    }
    state.lock().unwrap().start = 200;

    let request = flow.start().await.unwrap();
    state.lock().unwrap().polls = vec![404, 404, 0, 503, 200];
    let grant = flow.wait(&request).await.unwrap();
    assert!(state.lock().unwrap().polls.is_empty() && grant.login_name == "alice@example.org" && grant.app_password == "secret");

    state.lock().unwrap().polls = vec![403];
    assert!(flow.wait(&request).await.is_err());
    state.lock().unwrap().polls = vec![200];
    state.lock().unwrap().grant = "https://evil.example".into();
    assert!(flow.wait(&request).await.is_err());
    flow.lifetime = Duration::from_millis(50);
    assert!(flow.wait(&request).await.is_err());

    let mut account = Account::new("", &server_text(&grant.server), "");
    let dav = Dav { account: account.clone(), secrets: Credentials { password: grant.app_password.clone(), login: Some(grant.login_name.clone()) }, client: client.clone() };
    assert_eq!(dav.user_id().await.unwrap(), "a1b2");
    dav.revoke_app_password().await.unwrap();
    assert_eq!(state.lock().unwrap().revoked.len(), 1);

    // Accounts from before the login flow have no login name.
    let old: Credentials = serde_json::from_str(r#"{"password":"p"}"#).unwrap();
    account.user = "bob".into();
    let signed = Dav { account, secrets: old, client }.request(Method::GET, &[], None).unwrap().build().unwrap();
    assert_eq!(signed.headers()["authorization"], "Basic Ym9iOnA=");
}
