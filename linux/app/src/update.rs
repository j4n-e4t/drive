//! Checks once a day, shows the update and installs it.

use crate::model::Model;
use crate::ui::{finish, paragraph, scrolled};
use adw::prelude::*;
use drive_core::dav::{NANOS, Time, now};
use drive_core::photos::history::Settings;
use drive_core::update::{self, CURRENT, Update};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const LAST: &str = "updates.last";
const SKIPPED: &str = "updates.skipped";
const DAY: Time = 24 * 3600 * NANOS;

pub struct Updates {
    settings: Arc<Settings>,
    pub available: RefCell<Option<Update>>,
    /// Installed, but not running yet.
    pub installed: RefCell<Option<String>>,
    pub busy: Cell<bool>,
}

impl Updates {
    pub fn new(settings: &Arc<Settings>) -> Self {
        Self { settings: settings.clone(), available: RefCell::default(), installed: RefCell::default(), busy: Cell::default() }
    }
    pub fn checks_automatically(&self) -> bool { self.settings.get("updates.automatic").unwrap_or(true) }
    pub fn installs_automatically(&self) -> bool { self.settings.flag("updates.install") }
    pub fn version(&self) -> Option<String> { self.available.borrow().as_ref().map(|update| update.version.clone()) }

    /// For menus.
    pub fn label(&self) -> String {
        match (&*self.installed.borrow(), self.version()) {
            (Some(version), _) => format!("Restart to Update to Drive {version}…"),
            (None, Some(version)) => format!("Update to Drive {version}…"),
            (None, None) => "Check for Updates…".into(),
        }
    }
}

pub fn check_daily(model: &Rc<Model>) {
    model.spawn(glib::clone!(#[weak] model, async move {
        loop {
            let updates = &model.updates;
            let last: Time = updates.settings.get(LAST).unwrap_or(0);
            let due = !(0..DAY).contains(&(now() - last));
            if updates.checks_automatically() && due && updates.installed.borrow().is_none() && !updates.busy.replace(true) {
                // Without a connection the next hour tries again.
                if let Ok(found) = finish(update::check()).await {
                    let _ = updates.settings.set(LAST, now());
                    let skipped: Option<String> = updates.settings.get(SKIPPED);
                    updates.available.replace(found.filter(|update| Some(&update.version) != skipped.as_ref()));
                }
                updates.busy.set(false);
                model.notify();
                if updates.installs_automatically() && updates.available.borrow().is_some() && update::installed_prefix().is_some() {
                    install(&model, false).await;
                }
            }
            glib::timeout_future(Duration::from_secs(3600)).await;
        }
    }));
}

/// Also brings back the window of an update that was found earlier.
pub fn check_by_hand(model: &Rc<Model>) {
    if model.updates.installed.borrow().is_some() { return ask_for_restart(model); }
    if model.updates.available.borrow().is_some() { return offer(model); }
    if model.updates.busy.replace(true) { return; }
    model.notify();
    model.spawn(glib::clone!(#[weak] model, async move {
        let result = finish(update::check()).await;
        model.updates.busy.set(false);
        match result {
            Ok(found) => {
                let _ = model.updates.settings.set(LAST, now());
                let none = found.is_none();
                model.updates.available.replace(found);
                if none { model.alert(&format!("Drive {CURRENT} is the newest version for Linux.")); } else { offer(&model); }
            }
            Err(error) => model.alert(&error.to_string()),
        }
        model.notify();
    }));
}

fn offer(model: &Rc<Model>) {
    let Some(update) = model.updates.available.borrow().clone() else { return };
    let dialog = adw::AlertDialog::new(Some(&format!("Drive {} is available", update.version)), Some(&format!("You have version {CURRENT}.")));
    if !update.notes.is_empty() {
        let notes = scrolled(&paragraph(&update.notes, &[]));
        notes.set_max_content_height(260);
        notes.set_propagate_natural_height(true);
        dialog.set_extra_child(Some(&notes));
    }
    let can_install = update::installed_prefix().is_some();
    dialog.add_response("skip", "Skip This Version");
    dialog.add_response("later", "Later");
    dialog.add_response("install", if can_install { "Install Update" } else { "Open Download Page" });
    dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("install"));
    dialog.set_close_response("later");
    dialog.connect_response(None, glib::clone!(#[weak] model, move |_, response| match response {
        "skip" => {
            let _ = model.updates.settings.set(SKIPPED, &update.version);
            model.updates.available.take();
            model.notify();
        }
        "install" if can_install => model.spawn(glib::clone!(#[weak] model, async move { install(&model, true).await; })),
        "install" => {
            let page = update.link.clone().filter(|link| link.starts_with("https://"))
                .unwrap_or_else(|| "https://github.com/j4n-e4t/drive/releases/latest".into());
            gtk::UriLauncher::new(&page).launch(model.parent().as_ref(), gio::Cancellable::NONE, |_| {});
        }
        _ => {}
    }));
    dialog.present(model.parent().as_ref());
}

async fn install(model: &Rc<Model>, by_hand: bool) {
    let (Some(update), Some(prefix)) = (model.updates.available.borrow().clone(), update::installed_prefix()) else { return };
    if model.updates.busy.replace(true) { return; }
    model.notify();
    let version = update.version.clone();
    let result = finish(async move { update::install(&update, &prefix).await }).await;
    model.updates.busy.set(false);
    match result {
        Ok(()) => {
            model.updates.available.take();
            model.updates.installed.replace(Some(version));
            if by_hand { ask_for_restart(model); }
        }
        Err(error) if by_hand => model.alert(&error.to_string()),
        Err(error) => eprintln!("{error}"),
    }
    model.notify();
}

fn ask_for_restart(model: &Rc<Model>) {
    let version = model.updates.installed.borrow().clone().unwrap_or_default();
    let dialog = adw::AlertDialog::new(Some(&format!("Drive {version} is installed")),
        Some("It runs after a restart. Your Drive folders disappear for a moment, so close files you have open there."));
    dialog.add_response("later", "Later");
    dialog.add_response("restart", "Restart Drive");
    dialog.set_response_appearance("restart", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("restart"));
    dialog.set_close_response("later");
    dialog.connect_response(Some("restart"), glib::clone!(#[weak] model, move |_, _| model.restart()));
    dialog.present(model.parent().as_ref());
}
