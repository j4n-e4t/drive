use crate::model::Model;
use crate::ui::{button, column, dialog, finish, margins, paragraph, row, run, set_or_hide, spacer};
use adw::prelude::*;
use drive_core::account::Account;
use drive_core::error::{Error, Result, fail};
use drive_core::ipc;
use drive_core::login::{LoginFlow, address, connect, server_text};
use drive_core::photos::history::PhotoHistory;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

struct Connect {
    model: Rc<Model>,
    /// None for a new account.
    existing: Option<Account>,
    dialog: adw::Dialog,
    form: adw::PreferencesGroup,
    name: adw::EntryRow,
    server: adw::EntryRow,
    hint: gtk::Label,
    browser: gtk::Box,
    problem: gtk::Label,
    spinner: gtk::Spinner,
    sign_in: gtk::Button,
    login: RefCell<String>,
    running: RefCell<Option<CancellationToken>>,
}

pub fn show(model: &Rc<Model>, existing: Option<Account>, connected: impl Fn(&str) + 'static) {
    let content = column(16);
    margins(&content, 24);
    let form = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder().title("Folder name").build();
    let server = adw::EntryRow::builder().title("Server, for example https://cloud.example.com").input_purpose(gtk::InputPurpose::Url).build();
    form.add(&name);
    form.add(&server);
    content.append(&form);
    let hint = paragraph("", &["dim-label"]);
    content.append(&hint);
    let browser = column(8);
    browser.append(&paragraph("Sign in and grant access in your browser. This window continues on its own.", &[]));
    let browser_buttons = row(8);
    browser.append(&browser_buttons);
    content.append(&browser);
    let problem = paragraph("", &["error"]);
    problem.set_selectable(true);
    content.append(&problem);

    let buttons = row(8);
    let spinner = gtk::Spinner::new();
    buttons.append(&spinner);
    buttons.append(&spacer());
    content.append(&buttons);
    let sign_in = gtk::Button::builder().label("Sign In…").css_classes(["suggested-action"]).build();
    let dialog = dialog(if existing.is_some() { "Reconnect account" } else { "Add Nextcloud account" }, 480, &content);

    if let Some(account) = &existing {
        name.set_text(&account.name);
        server.set_text(&account.server);
        hint.set_label(&format!("Sign in as “{}” in your browser.", account.user));
    } else {
        hint.set_label("You sign in with your browser. This app never sees your password.");
    }
    let this = Rc::new(Connect {
        model: model.clone(), existing, dialog: dialog.clone(), form, name, server, hint, browser, problem, spinner, sign_in,
        login: RefCell::default(), running: RefCell::default(),
    });

    browser_buttons.append(&button("Open Browser Again", glib::clone!(#[weak] this, move || this.open_browser())));
    browser_buttons.append(&button("Copy Link", glib::clone!(#[weak] this, move || this.dialog.clipboard().set_text(&this.login.borrow()))));
    buttons.append(&button("Cancel", glib::clone!(#[weak] this, move || { this.dialog.close(); })));
    buttons.append(&this.sign_in);
    let connected = Rc::new(connected);
    // The dialog keeps this alive until it closes.
    this.sign_in.connect_clicked(glib::clone!(#[strong] this, move |_| {
        let stop = CancellationToken::new();
        this.running.replace(Some(stop.clone()));
        this.refresh();
        this.problem.set_visible(false);
        glib::spawn_future_local(glib::clone!(#[strong] this, #[strong] connected, async move {
            let result = this.connect(&stop).await;
            this.running.take();
            this.login.take();
            this.refresh();
            match result {
                Ok(account) => { connected(&account.id); this.dialog.close(); }
                Err(_) if stop.is_cancelled() => {}
                Err(error) => set_or_hide(&this.problem, &error.to_string()),
            }
        }));
    }));
    dialog.connect_closed(glib::clone!(#[strong] this, move |_| {
        if let Some(stop) = &*this.running.borrow() { stop.cancel(); }
    }));
    for entry in [&this.name, &this.server] {
        entry.connect_changed(glib::clone!(#[weak] this, move |_| this.refresh()));
        entry.connect_entry_activated(glib::clone!(#[weak] this, move |_| { this.sign_in.activate(); }));
    }
    this.problem.set_visible(false);
    this.refresh();
    dialog.present(model.parent().as_ref());
    if this.existing.is_none() { this.name.grab_focus(); } else { this.sign_in.grab_focus(); }
}

impl Connect {
    fn refresh(&self) {
        let running = self.running.borrow().is_some();
        self.form.set_sensitive(!running && self.existing.is_none());
        self.hint.set_visible(!running);
        self.browser.set_visible(running && !self.login.borrow().is_empty());
        self.spinner.set_spinning(running);
        self.sign_in.set_sensitive(!running && !self.name.text().trim().is_empty() && !self.server.text().trim().is_empty());
    }

    fn open_browser(&self) {
        let launcher = gtk::UriLauncher::new(&self.login.borrow());
        launcher.launch(self.model.parent().as_ref(), gio::Cancellable::NONE, |_| {});
    }

    async fn connect(&self, stop: &CancellationToken) -> Result<Account> {
        let account = match &self.existing {
            Some(account) => account.clone(),
            None => Account::new(self.name.text().trim(), &server_text(&address(&self.server.text())?), ""),
        };
        let server = address(&account.server)?;
        if Account::load_all()?.iter().any(|other| other.id != account.id && other.folder_name() == account.folder_name()) {
            return fail("Choose a unique folder name.");
        }
        let cancelled = || async { stop.cancelled().await; Err(Error::Cancelled) };
        let request = tokio::select! {
            result = run({ let server = server.clone(); async move { LoginFlow::new(server).start().await } }) => result?,
            result = cancelled() => return result,
        };
        self.login.replace(request.login.to_string());
        self.refresh();
        self.open_browser();
        let grant = tokio::select! {
            result = run(async move { LoginFlow::new(server).wait(&request).await }) => result?,
            result = cancelled() => return result,
        };
        self.login.take();
        self.refresh();
        self.model.show();

        // From here on it either finishes or takes everything back.
        let (existing, stop) = (self.existing.is_some(), stop.clone());
        let account = finish(async move {
            let account = connect(account, existing, grant, &stop).await?;
            ipc::show(&account, existing).await?;
            Ok(account)
        }).await?;
        if !existing { PhotoHistory::new(&account, &self.model.settings).restore()?; }
        self.model.load();
        Ok(account)
    }
}
