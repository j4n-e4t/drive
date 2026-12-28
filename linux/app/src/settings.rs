use crate::model::Model;
use crate::ui::set_or_hide;
use crate::APP_ID;
use adw::prelude::*;
use drive_core::account::{config_home, remove_if_present, write_atomic};
use drive_core::error::Result;
use drive_core::photos::backup::PhotoBackup;
use drive_core::photos::rebuild::RebuildResult;
use drive_core::storage::grouped;
use drive_core::update::CURRENT;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

fn autostart_file() -> PathBuf { config_home().join("autostart").join(format!("{APP_ID}.desktop")) }

fn starts_at_login() -> bool {
    std::fs::read_to_string(autostart_file()).is_ok_and(|text| !text.lines().any(|line| line == "Hidden=true"))
}

fn set_starts_at_login(enabled: bool) -> Result<()> {
    let file = autostart_file();
    if !enabled { return remove_if_present(&file); }
    if let Some(directory) = file.parent() { std::fs::create_dir_all(directory)?; }
    let binary = std::env::current_exe()?;
    // The rules of the desktop entry specification for quoted arguments.
    let mut quoted = String::new();
    for c in binary.to_string_lossy().trim_end_matches(" (deleted)").chars() {
        match c {
            '"' | '`' | '$' => { quoted.push_str("\\\\"); quoted.push(c); }
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    write_atomic(&file, format!(
        "[Desktop Entry]\nType=Application\nName=Drive\nIcon={APP_ID}\nExec=\"{quoted}\" --background\nX-GNOME-Autostart-enabled=true\n").as_bytes())
}

fn summary(result: &RebuildResult) -> String {
    let mut text = format!("{} of {} photos and videos are backed up.", grouped(result.matched), grouped(result.total));
    if result.unverified > 0 {
        text += &format!(" {} could not be confirmed. The next sync checks them.", grouped(result.unverified));
    }
    text
}

struct Rows {
    model: Rc<Model>,
    checks: adw::SwitchRow,
    installs: adw::SwitchRow,
    version: adw::ActionRow,
    check: gtk::Button,
    photos: adw::PreferencesGroup,
    account: adw::ComboRow,
    missing: adw::ActionRow,
    rebuild_row: adw::ActionRow,
    rebuild: gtk::Button,
    progress: gtk::ProgressBar,
    result: gtk::Label,
    reset_row: adw::ActionRow,
    reset: gtk::Button,
    problem: gtk::Label,
    backups: RefCell<Vec<Arc<PhotoBackup>>>,
    error: RefCell<String>,
    /// While the rows change themselves.
    updating: Cell<bool>,
    closed: Cell<bool>,
}

const REBUILD: &str = "Compares names and sizes to find out what is already backed up. Uploads and deletes nothing. Photos whose backup you deleted on Nextcloud will upload again with the next sync.";

pub fn show(model: &Rc<Model>) {
    let page = adw::PreferencesPage::new();
    let general = adw::PreferencesGroup::new();
    let login = adw::SwitchRow::builder().title("Start at Login").active(starts_at_login()).build();
    general.add(&login);
    page.add(&general);

    let updates = adw::PreferencesGroup::builder().title("Updates").build();
    let checks = adw::SwitchRow::builder().title("Check for updates automatically").build();
    let installs = adw::SwitchRow::builder().title("Download and install updates automatically").build();
    let version = adw::ActionRow::builder().title(format!("Version {CURRENT}")).build();
    let check = gtk::Button::builder().valign(gtk::Align::Center).build();
    version.add_suffix(&check);
    updates.add(&checks);
    updates.add(&installs);
    updates.add(&version);
    page.add(&updates);

    let photos = adw::PreferencesGroup::builder().title("Photo Sync Database").build();
    let account = adw::ComboRow::builder().title("Account").build();
    let missing = adw::ActionRow::builder().title("Choose a folder in Photo Sync first.").css_classes(["dim-label"]).build();
    let rebuild_row = adw::ActionRow::builder().title("Rebuild from the pictures folder and Nextcloud").subtitle(REBUILD).build();
    let rebuild = gtk::Button::builder().valign(gtk::Align::Center).build();
    rebuild_row.add_suffix(&rebuild);
    let reset_row = adw::ActionRow::builder().title("Reset database")
        .subtitle("Forgets which photos are backed up and turns off automatic sync. Photos and Nextcloud files stay.").build();
    let reset = gtk::Button::builder().label("Reset…").valign(gtk::Align::Center).css_classes(["destructive-action"]).build();
    reset_row.add_suffix(&reset);
    for row in [account.upcast_ref::<gtk::Widget>(), missing.upcast_ref(), rebuild_row.upcast_ref(), reset_row.upcast_ref()] { photos.add(row); }
    let state = crate::ui::column(8);
    state.set_margin_top(12);
    let progress = gtk::ProgressBar::new();
    let result = crate::ui::paragraph("", &[]);
    let problem = crate::ui::paragraph("", &["error"]);
    state.append(&progress);
    state.append(&result);
    state.append(&problem);
    photos.add(&state);
    page.add(&photos);

    let rows = Rc::new(Rows {
        model: model.clone(), checks, installs, version, check, photos, account, missing, rebuild_row, rebuild, progress, result,
        reset_row, reset, problem, backups: RefCell::default(), error: RefCell::default(), updating: Cell::default(), closed: Cell::default(),
    });
    login.connect_active_notify(glib::clone!(#[weak] model, move |row| {
        if row.is_active() == starts_at_login() { return; }
        if let Err(error) = set_starts_at_login(row.is_active()) {
            model.alert(&error.to_string());
            row.set_active(starts_at_login());
        }
    }));
    for (row, key) in [(&rows.checks, "updates.automatic"), (&rows.installs, "updates.install")] {
        row.connect_active_notify(glib::clone!(#[weak] rows, move |row| {
            if rows.updating.get() { return; }
            if let Err(error) = rows.model.settings.set(key, row.is_active()) { rows.model.alert(&error.to_string()); }
            rows.refresh();
        }));
    }
    rows.check.connect_clicked(glib::clone!(#[weak] model, move |_| crate::update::check_by_hand(&model)));
    rows.account.connect_selected_notify(glib::clone!(#[weak] rows, move |_| {
        if !rows.updating.get() { rows.error.take(); rows.refresh(); }
    }));
    rows.rebuild.connect_clicked(glib::clone!(#[weak] rows, move |_| {
        let Some(backup) = rows.backup() else { return };
        rows.error.take();
        if backup.state().rebuilding { backup.stop(); } else { backup.rebuild(); }
    }));
    rows.reset.connect_clicked(glib::clone!(#[weak] rows, move |button| {
        let Some(backup) = rows.backup() else { return };
        let dialog = adw::AlertDialog::new(
            Some(&format!("Reset the photo sync database for “{}”?", backup.account.name)),
            Some("This cannot be undone. The next sync checks every selected photo again. Files already on Nextcloud are not uploaded twice. Use Rebuild to restore the database."));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("reset", "Reset Database");
        dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        dialog.connect_response(Some("reset"), glib::clone!(#[weak] rows, move |_, _| {
            rows.error.replace(backup.reset().err().map(|error| error.to_string()).unwrap_or_default());
            rows.refresh();
        }));
        dialog.present(Some(button));
    }));
    model.listen(glib::clone!(#[weak] rows, #[upgrade_or] false, move || { rows.refresh(); !rows.closed.get() }));
    rows.refresh();

    let dialog = adw::PreferencesDialog::builder().title("Settings").build();
    dialog.add(&page);
    dialog.connect_closed(move |_| rows.closed.set(true));
    dialog.present(model.parent().as_ref());
}

impl Rows {
    fn backup(&self) -> Option<Arc<PhotoBackup>> { self.backups.borrow().get(self.account.selected() as usize).cloned() }

    fn refresh(&self) {
        self.updating.set(true);
        let updates = &self.model.updates;
        self.checks.set_active(updates.checks_automatically());
        self.installs.set_active(updates.installs_automatically());
        self.installs.set_sensitive(updates.checks_automatically());
        let available = updates.version();
        let installed = updates.installed.borrow().clone();
        self.version.set_subtitle(&match (&installed, &available) {
            (Some(version), _) => format!("Drive {version} is installed and runs after a restart."),
            (None, Some(version)) => format!("Drive {version} is available."),
            (None, None) => String::new(),
        });
        self.check.set_label(if installed.is_some() { "Restart…" } else if available.is_some() { "Update…" } else { "Check Now" });
        self.check.set_sensitive(!updates.busy.get());

        let mut backups: Vec<_> = self.model.backups.borrow().values().cloned().collect();
        backups.sort_by(|a, b| a.account.name.cmp(&b.account.name));
        let ids = |list: &[Arc<PhotoBackup>]| list.iter().map(|backup| backup.account.id.clone()).collect::<Vec<_>>();
        if ids(&backups) != ids(&self.backups.borrow()) {
            let selected = self.backup().map(|backup| backup.account.id.clone());
            let names: Vec<&str> = backups.iter().map(|backup| backup.account.name.as_str()).collect();
            self.account.set_model(Some(&gtk::StringList::new(&names)));
            let position = backups.iter().position(|backup| Some(&backup.account.id) == selected.as_ref()).unwrap_or(0);
            self.account.set_selected(position as u32);
            self.backups.replace(backups);
        }
        self.updating.set(false);

        self.account.set_visible(self.backups.borrow().len() > 1);
        let backup = self.backup();
        self.photos.set_visible(backup.is_some());
        let Some(state) = backup.map(|backup| backup.state()) else { return };
        let chosen = state.folder.is_some();
        self.missing.set_visible(!chosen);
        self.rebuild_row.set_visible(chosen);
        self.reset_row.set_visible(chosen);
        self.rebuild.set_label(if state.rebuilding { "Stop" } else { "Rebuild" });
        self.rebuild.set_sensitive(if state.rebuilding { !state.stopping } else { !state.running });
        self.reset.set_sensitive(!state.running);
        self.progress.set_visible(state.rebuilding);
        self.progress.set_fraction(state.progress.unwrap_or(0.0));
        let result = if state.rebuilding { state.operation.clone() } else { state.rebuild_result.as_ref().map(summary).unwrap_or_default() };
        set_or_hide(&self.result, &result);
        let error = self.error.borrow().clone();
        set_or_hide(&self.problem, if error.is_empty() { state.problem.as_deref().unwrap_or("") } else { &error });
    }
}
