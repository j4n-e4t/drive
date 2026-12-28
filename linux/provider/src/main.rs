mod filesystem;
mod service;

use drive_core::account::Account;
use drive_core::conflict::Choice;
use drive_core::domain::IssueKind;
use drive_core::error::{Error, Result, fail};
use drive_core::ipc::{Answer, Call, Location, call, is_stopped};
use drive_core::login::{LoginFlow, address, connect};
use drive_core::storage::storage_size;
use std::path::PathBuf;
use std::process::ExitCode;
use tokio_util::sync::CancellationToken;

const USAGE: &str = "\
Drive shows Nextcloud files in the file system and downloads them when they are opened.

drivectl provider                       Run the background process
drivectl login SERVER [NAME]            Connect an account
drivectl reconnect ACCOUNT              Sign in again
drivectl logout ACCOUNT                 Remove an account and keep its downloaded files
drivectl status                         Show accounts, pending changes and problems
drivectl refresh                        Look for changes on Nextcloud now
drivectl retry                          Try failed changes again
drivectl resolve ID mine|server|both    Choose a version of a file that changed on both sides
drivectl keep PATH...                   Always keep files or folders offline
drivectl unkeep PATH...                 Allow automatic removal again
drivectl free PATH...                   Remove downloads; the files stay on Nextcloud
drivectl quit                           Stop the background process";

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match command(&arguments.iter().map(String::as_str).collect::<Vec<_>>()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if is_stopped(&error) => {
            eprintln!("The background process of Drive is not running. Start it with: drivectl provider");
            ExitCode::FAILURE
        }
        Err(error) => { eprintln!("{error}"); ExitCode::FAILURE }
    }
}

async fn command(arguments: &[&str]) -> Result<()> {
    match arguments {
        ["provider"] => service::run().await,
        ["login", server] => login(server, None).await,
        ["login", server, name] => login(server, Some(name)).await,
        ["reconnect", name] => {
            let account = find(name)?;
            let account = sign_in(LoginFlow::new(address(&account.server)?), account, true).await?;
            call(&Call::Add { id: account.id }).await?;
            Ok(())
        }
        ["logout", name] => {
            let account = find(name)?;
            if let Answer::Preserved(Some(path)) = call(&Call::Remove { id: account.id.clone() }).await? {
                println!("Preserved files at {}", path.display());
            }
            account.forget().await
        }
        ["status"] => status().await,
        ["refresh"] => { for location in locations().await? { call(&Call::Refresh { id: location.id }).await?; } Ok(()) }
        ["retry"] => { for location in locations().await? { call(&Call::Retry { id: location.id }).await?; } Ok(()) }
        ["resolve", id, choice] => {
            let choice = match *choice {
                "mine" => Choice::Mine, "server" => Choice::Server, "both" => Choice::Both,
                _ => return fail("Choose mine, server or both."),
            };
            for account in Account::load_all()? {
                let Some(conflict) = account.conflict(id) else { continue };
                account.choose(&conflict, choice)?;
                call(&Call::Retry { id: account.id }).await?;
                return Ok(());
            }
            fail("This conflict is already resolved.")
        }
        ["keep", paths @ ..] if !paths.is_empty() => keep(paths, true).await,
        ["unkeep", paths @ ..] if !paths.is_empty() => keep(paths, false).await,
        ["free", paths @ ..] if !paths.is_empty() => {
            for path in paths {
                if let Answer::Removed(count) = call(&Call::Evict { path: absolute(path)? }).await? {
                    println!("Removed {count} {} · {path}", if count == 1 { "download" } else { "downloads" });
                }
            }
            Ok(())
        }
        ["quit"] => call(&Call::Quit).await.map(|_| ()),
        ["version" | "--version"] => { println!("{}", env!("CARGO_PKG_VERSION")); Ok(()) }
        ["help" | "--help" | "-h"] | [] => { println!("{USAGE}"); Ok(()) }
        _ => fail(USAGE),
    }
}

fn absolute(path: &str) -> Result<PathBuf> {
    // Not resolved further: asking the file system could download something.
    let path = std::path::absolute(path)?;
    let mut clean = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir { clean.pop(); } else { clean.push(part); }
    }
    Ok(clean)
}

fn find(name: &str) -> Result<Account> {
    let mut accounts: Vec<_> = Account::load_all()?.into_iter().filter(|account| account.name == name || account.id == name).collect();
    match accounts.len() {
        1 => Ok(accounts.remove(0)),
        0 => fail(format!("There is no account named “{name}”.")),
        _ => fail(format!("Several accounts are named “{name}”. Use the ID from the status instead.")),
    }
}

async fn locations() -> Result<Vec<Location>> {
    match call(&Call::Locations).await? { Answer::Locations(locations) => Ok(locations), _ => fail("Unexpected answer") }
}

async fn keep(paths: &[&str], enabled: bool) -> Result<()> {
    for path in paths { call(&Call::Keep { path: absolute(path)?, enabled }).await?; }
    Ok(())
}

async fn sign_in(flow: LoginFlow, account: Account, existing: bool) -> Result<Account> {
    let request = flow.start().await?;
    println!("Open this address in a browser and grant access:\n\n{}\n", request.login);
    let grant = flow.wait(&request).await?;
    connect(account, existing, grant, &CancellationToken::new()).await
}

async fn login(server: &str, name: Option<&str>) -> Result<()> {
    // Fails now rather than after signing in if nothing could show the account.
    let known = locations().await?;
    let server = address(server)?;
    let name = name.map_or_else(|| server.host_str().unwrap_or("Nextcloud").to_string(), String::from);
    let account = sign_in(LoginFlow::new(server.clone()), Account::new(&name, server.as_str(), ""), false).await?;
    call(&Call::Add { id: account.id.clone() }).await?;
    let location = locations().await?.into_iter().find(|location| location.id == account.id && !known.contains(location));
    println!("Connected as {}. Your files are in {}", account.user, location.map(|location| location.path.display().to_string()).unwrap_or_default());
    Ok(())
}

async fn status() -> Result<()> {
    let locations = locations().await?;
    let accounts = Account::load_all()?;
    if accounts.is_empty() { println!("No accounts. Connect one with: drivectl login SERVER"); }
    for account in accounts {
        println!("{} · {} on {} · {}", account.name, account.user, account.host(), account.id);
        let Some(location) = locations.iter().find(|location| location.id == account.id) else { println!("  Not loaded"); continue };
        println!("  {}", location.path.display());
        if let Some(error) = &location.error { println!("  {error}"); }
        if let Answer::LocalFiles(files) = call(&Call::LocalFiles { id: account.id.clone() }).await? {
            println!("  {} on this computer", storage_size(files.iter().map(|file| file.bytes as i64).sum()));
        }
        let Answer::Pending(pending) = call(&Call::Pending { id: account.id.clone() }).await? else { return Err(Error::NoSuchItem) };
        if pending.rows.is_empty() && pending.issues.is_empty() { println!("  Up to date"); }
        for row in pending.rows { println!("  {row}"); }
        for issue in pending.issues {
            println!("  {}: {}", issue.name, issue.message);
            match issue.kind {
                IssueKind::Conflict => println!("    drivectl resolve {} mine|server|both", issue.id),
                IssueKind::SignIn => println!("    drivectl reconnect {}", account.id),
                IssueKind::Other => {}
            }
        }
    }
    Ok(())
}
