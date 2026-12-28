use crate::model::Model;
use crate::ui::*;
use crate::{conflict::date, picker};
use adw::prelude::*;
use drive_core::account::Account;
use drive_core::photos::backup::{PhotoBackup, PhotoState};
use drive_core::photos::{Media, PhotoFilter};
use drive_core::storage::grouped;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// What a count was made for.
#[derive(Clone, PartialEq)]
struct PreviewKey { filter: PhotoFilter, folder: Option<String>, source: PathBuf, refresh: usize, revision: usize }

pub struct PhotoWindow {
    pub window: adw::Window,
    model: Rc<Model>,
    backup: Arc<PhotoBackup>,
    automatic: gtk::Switch,
    folder: gtk::Label,
    choose: gtk::Button,
    source: gtk::Label,
    choose_source: gtk::Button,
    selection: gtk::Box,
    all_albums: gtk::Button,
    search: gtk::SearchEntry,
    album_list: gtk::Box,
    album_summary: gtk::Label,
    years: gtk::MenuButton,
    year_list: gtk::Box,
    months_label: gtk::Label,
    all_months: gtk::Button,
    months: Vec<gtk::ToggleButton>,
    media: Vec<gtk::ToggleButton>,
    favorites: gtk::CheckButton,
    hidden: gtk::CheckButton,
    jpeg: gtk::CheckButton,
    jpeg_hint: gtk::Label,
    count: gtk::Label,
    remaining: gtk::Label,
    recount: gtk::Button,
    progress: gtk::ProgressBar,
    operation: gtk::Label,
    operation_progress: gtk::Label,
    start: gtk::Button,
    failed: gtk::MenuButton,
    failures: gtk::Box,
    background: gtk::Label,

    /// None while loading.
    catalog: RefCell<Option<(Vec<String>, Vec<i32>)>>,
    shown_albums: RefCell<Option<(Vec<String>, String, BTreeSet<String>)>>,
    shown_years: RefCell<Option<(Vec<i32>, BTreeSet<i32>)>>,
    shown_failures: Cell<usize>,
    preview_error: RefCell<String>,
    counting: Cell<Option<f64>>,
    refresh_count: Cell<usize>,
    preview_key: RefCell<Option<PreviewKey>>,
    preview: RefCell<Option<glib::JoinHandle<()>>>,
    loading: RefCell<Option<glib::JoinHandle<()>>>,
    updating: Cell<bool>,
}

impl PhotoWindow {
    pub fn new(model: &Rc<Model>, backup: Arc<PhotoBackup>) -> Rc<Self> {
        let content = column(14);
        margins(&content, 24);
        content.set_margin_top(6);

        let top = row(10);
        top.append(&with_icon("image-x-generic-symbolic", &label("Photo Sync", &["title-2"])));
        top.append(&spacer());
        top.append(&label("Automatic photo sync", &[]));
        let automatic = gtk::Switch::builder().valign(gtk::Align::Center)
            .tooltip_text("Run now and check again every 15 minutes while Drive is running.").build();
        automatic.update_property(&[gtk::accessible::Property::Label("Automatic photo sync")]);
        top.append(&automatic);
        content.append(&top);

        let place = |icon: &str| {
            let text = short("", &[]);
            let line = row(8);
            line.append(&with_icon(icon, &text));
            line.append(&spacer());
            content.append(&line);
            (line, text)
        };
        let (source_line, source) = place("computer-symbolic");
        let choose_source = gtk::Button::with_label("Choose Pictures…");
        source_line.append(&choose_source);
        let (folder_line, folder) = place("folder-remote-symbolic");
        let choose = gtk::Button::with_label("Choose Folder…");
        folder_line.append(&choose);
        content.append(&line());

        // Albums
        let albums = column(10);
        albums.set_width_request(264);
        let title = row(8);
        title.append(&label("Albums", &["heading"]));
        title.append(&spacer());
        let all_albums = gtk::Button::with_label("All Albums");
        title.append(&all_albums);
        albums.append(&title);
        let search = gtk::SearchEntry::builder().placeholder_text("Search albums").build();
        albums.append(&search);
        let album_list = column(6);
        let area = scrolled(&album_list);
        area.set_vexpand(true);
        albums.append(&area);
        let album_summary = label("", &["dim-label"]);
        albums.append(&album_summary);

        // Dates and kinds
        let filters = column(12);
        filters.set_hexpand(true);
        let dates = row(8);
        dates.append(&label("Capture date", &["heading"]));
        dates.append(&spacer());
        let year_list = column(4);
        margins(&year_list, 6);
        let year_area = scrolled(&year_list);
        year_area.set_propagate_natural_height(true);
        year_area.set_propagate_natural_width(true);
        year_area.set_max_content_height(300);
        let years = gtk::MenuButton::builder().popover(&gtk::Popover::builder().child(&year_area).build()).build();
        dates.append(&years);
        filters.append(&dates);
        let month_line = row(8);
        let months_label = label("", &[]);
        month_line.append(&months_label);
        month_line.append(&spacer());
        let all_months = gtk::Button::with_label("All Months");
        month_line.append(&all_months);
        filters.append(&month_line);
        let grid = gtk::Grid::builder().column_homogeneous(true).column_spacing(5).row_spacing(6).build();
        let months: Vec<_> = MONTHS.iter().map(|name| gtk::ToggleButton::with_label(name)).collect();
        for (position, month) in months.iter().enumerate() { grid.attach(month, position as i32 % 6, position as i32 / 6, 1, 1); }
        filters.append(&grid);
        filters.append(&line());
        let kinds = row(0);
        kinds.add_css_class("linked");
        kinds.set_homogeneous(true);
        let media: Vec<_> = Media::ALL.iter().map(|(_, name)| gtk::ToggleButton::with_label(name)).collect();
        for button in &media {
            if button != &media[0] { button.set_group(Some(&media[0])); }
            kinds.append(button);
        }
        filters.append(&kinds);
        let favorites = gtk::CheckButton::with_label("Favourites only");
        favorites.set_tooltip_text(Some("Photos rated with five stars, for example in digiKam or darktable"));
        let hidden = gtk::CheckButton::with_label("Include hidden");
        hidden.set_tooltip_text(Some("Files and folders whose names start with a dot"));
        let checks = row(20);
        checks.append(&favorites);
        checks.append(&hidden);
        filters.append(&checks);
        let jpeg = gtk::CheckButton::with_label("Convert HEIC photos to JPEG");
        filters.append(&jpeg);
        let jpeg_hint = paragraph("", &["dim-label", "caption"]);
        jpeg_hint.set_height_request(34);
        jpeg_hint.set_yalign(0.0);
        filters.append(&jpeg_hint);

        let selection = row(22);
        selection.set_vexpand(true);
        selection.append(&albums);
        selection.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        selection.append(&filters);
        content.append(&selection);
        content.append(&line());

        // Status
        let counts = row(8);
        let count = label("", &["heading", "numeric"]);
        let remaining = label("", &["numeric"]);
        let recount = icon_button("view-refresh-symbolic", "Refresh count", || {});
        counts.append(&count);
        counts.append(&spacer());
        counts.append(&remaining);
        counts.append(&recount);
        content.append(&counts);
        let progress = gtk::ProgressBar::new();
        content.append(&progress);
        let work = row(8);
        let operation = short("", &[]);
        operation.set_hexpand(true);
        let operation_progress = label("", &["numeric"]);
        work.append(&operation);
        work.append(&operation_progress);
        content.append(&work);
        let bottom = row(8);
        let start = gtk::Button::new();
        bottom.append(&start);
        let failures = column(8);
        margins(&failures, 8);
        let failure_area = scrolled(&failures);
        failure_area.set_size_request(380, 220);
        let failed = gtk::MenuButton::builder().popover(&gtk::Popover::builder().child(&failure_area).build()).build();
        bottom.append(&failed);
        bottom.append(&spacer());
        let background = short("You can close this window. This continues in the background.", &["dim-label"]);
        bottom.append(&background);
        content.append(&bottom);

        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&content));
        let window = adw::Window::builder().application(&model.app).title(format!("Photo Sync – {}", backup.account.name))
            .default_width(740).default_height(700).content(&view).icon_name(crate::APP_ID).build();

        let this = Rc::new(Self {
            window, model: model.clone(), backup, automatic, folder, choose, source, choose_source, selection, all_albums, search, album_list,
            album_summary, years, year_list, months_label, all_months, months, media, favorites, hidden, jpeg, jpeg_hint, count, remaining,
            recount, progress, operation, operation_progress, start, failed, failures, background,
            catalog: RefCell::default(), shown_albums: RefCell::default(), shown_years: RefCell::default(), shown_failures: Cell::default(),
            preview_error: RefCell::default(), counting: Cell::default(), refresh_count: Cell::default(), preview_key: RefCell::default(),
            preview: RefCell::default(), loading: RefCell::default(), updating: Cell::default(),
        });
        this.connect();
        this.load_catalog();
        this.refresh();
        this
    }

    fn connect(self: &Rc<Self>) {
        self.automatic.connect_active_notify(glib::clone!(#[weak(rename_to = this)] self, move |switch| {
            if this.updating.get() { return; }
            this.report(this.backup.set_automatic(switch.is_active()));
        }));
        self.choose.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| picker::show(&this.model, this.backup.clone(), &this.window)));
        self.choose_source.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            let dialog = gtk::FileDialog::builder().title("Choose Pictures Folder").modal(true)
                .initial_folder(&gio::File::for_path(&this.backup.state().source)).build();
            dialog.select_folder(Some(&this.window), gio::Cancellable::NONE, glib::clone!(#[weak] this, move |result| {
                let Some(path) = result.ok().and_then(|folder| folder.path()) else { return };
                this.report(this.backup.choose_source(path));
                this.load_catalog();
            }));
        }));
        self.recount.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.refresh_count.set(this.refresh_count.get() + 1);
            this.load_catalog();
            this.refresh();
        }));
        self.start.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            if this.backup.state().running { this.backup.stop(); } else { this.backup.start(true); }
        }));
        self.search.connect_search_changed(glib::clone!(#[weak(rename_to = this)] self, move |_| this.refresh()));
        self.all_albums.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.edit(|filter| filter.albums.clear())));
        self.all_months.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.edit(|filter| filter.months.clear())));
        for (month, button) in (1..).zip(&self.months) {
            button.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |button| {
                let on = button.is_active();
                this.edit(|filter| if on { filter.months.insert(month); } else { filter.months.remove(&month); });
            }));
        }
        for ((kind, _), button) in Media::ALL.into_iter().zip(&self.media) {
            button.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |button| {
                if button.is_active() { this.edit(|filter| filter.media = kind); }
            }));
        }
        self.favorites.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |check| this.edit(|filter| filter.favorites_only = check.is_active())));
        self.hidden.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |check| this.edit(|filter| filter.include_hidden = check.is_active())));
        self.jpeg.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |check| {
            if !this.updating.get() { this.report(this.backup.set_converts_heic(check.is_active())); }
        }));
        self.model.listen(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] false, move || {
            // Closes itself when its account is removed. Closing it does not stop a running sync.
            if this.model.backup(&this.backup.account.id).is_none() { this.window.close(); return false; }
            this.refresh();
            true
        }));
    }

    fn report(&self, result: drive_core::error::Result<()>) {
        if let Err(error) = result { self.model.alert(&error.to_string()); }
        self.model.notify();
    }

    fn edit(self: &Rc<Self>, change: impl FnOnce(&mut PhotoFilter)) {
        if self.updating.get() { return; }
        let mut filter = self.backup.state().filter;
        change(&mut filter);
        self.report(self.backup.update_filter(filter));
        self.refresh();
    }

    fn load_catalog(self: &Rc<Self>) {
        if let Some(task) = self.loading.take() { task.abort(); }
        self.catalog.take();
        self.shown_albums.take();
        self.loading.replace(Some(glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            let backup = this.backup.clone();
            // The preview reports a missing folder.
            let catalog = run(async move { backup.library(PhotoFilter::default(), None)?.catalog().await }).await;
            this.catalog.replace(Some(catalog.map(|catalog| (catalog.albums, catalog.years)).unwrap_or_default()));
            this.refresh();
        }))));
    }

    fn update_preview(self: &Rc<Self>, state: &PhotoState) {
        let key = PreviewKey {
            filter: state.filter.clone(), folder: state.folder.clone(), source: state.source.clone(),
            refresh: self.refresh_count.get(), revision: state.revision,
        };
        if state.running || self.preview_key.borrow().as_ref() == Some(&key) { return; }
        self.preview_key.replace(Some(key));
        if let Some(task) = self.preview.take() { task.abort(); }
        self.preview_error.take();
        self.counting.set(None);
        self.preview.replace(Some(glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            glib::timeout_future(Duration::from_millis(180)).await;
            let backup = this.backup.clone();
            let (sender, mut steps) = watch::channel(0.0);
            let reader = glib::spawn_future_local(glib::clone!(#[weak] this, async move {
                while steps.changed().await.is_ok() {
                    this.counting.set(Some(*steps.borrow_and_update()));
                    this.model.notify();
                }
            }));
            let result = run(async move {
                backup.preview(Arc::new(move |fraction: f64| {
                    sender.send_if_modified(|step| { let next = fraction - *step >= 0.01; if next { *step = fraction; } next });
                })).await
            }).await;
            reader.abort();
            this.counting.set(None);
            this.preview_error.replace(result.err().map(|error| error.to_string()).unwrap_or_default());
            this.refresh();
        }))));
    }

    fn refresh(self: &Rc<Self>) {
        let state = self.backup.state();
        self.update_preview(&state);
        self.updating.set(true);
        let filter = &state.filter;
        let preview_error = self.preview_error.borrow().clone();
        let can_start = state.folder.is_some() && preview_error.is_empty() && state.counts.is_some_and(|counts| counts.total > 0);
        self.automatic.set_active(state.automatic);
        self.automatic.set_sensitive(!state.stopping && (state.automatic || can_start));
        let account = &self.backup.account.name;
        self.folder.set_label(&state.folder.as_ref().map_or("No folder selected".into(), |folder| if folder.is_empty() { account.clone() } else { format!("{account} / {folder}") }));
        self.folder.set_tooltip_text(Some(&state.folder.as_ref().map_or("Choose a Nextcloud folder".into(), |folder| format!("/{folder}"))));
        self.source.set_label(&state.source.to_string_lossy());
        self.source.set_tooltip_text(Some("The pictures folder on this computer"));
        for button in [&self.choose, &self.choose_source] { button.set_sensitive(!state.running); }
        self.selection.set_sensitive(!state.running);

        self.show_albums(filter);
        self.show_years(filter);
        self.months_label.set_label(&if filter.months.is_empty() { "All months".into() } else { format!("Selected months: {}", filter.months.len()) });
        self.all_months.set_sensitive(!filter.months.is_empty());
        for (month, button) in (1..).zip(&self.months) { button.set_active(filter.months.contains(&month)); }
        for ((kind, _), button) in Media::ALL.iter().zip(&self.media) { button.set_active(*kind == filter.media); }
        self.favorites.set_active(filter.favorites_only);
        self.hidden.set_active(filter.include_hidden);
        self.jpeg.set_active(state.converts_heic);
        self.jpeg_hint.set_label(if state.converts_heic {
            "New uploads store a JPEG instead of the HEIC original. Photos already backed up stay as they are."
        } else { "Originals are grouped by year and month (UTC). Live Photos count as one item." });

        match state.counts {
            Some(counts) => {
                self.count.set_label(&format!("{} of {} synced", grouped(counts.synced), grouped(counts.total)));
                self.remaining.set_label(&format!("{} remaining · {}", grouped(counts.remaining()), percent(counts.fraction())));
                self.progress.set_fraction(counts.fraction());
            }
            None => {
                let text = match self.counting.get() {
                    _ if !preview_error.is_empty() => "Count unavailable".into(),
                    Some(fraction) => format!("Counting selected items… {}", percent(fraction)),
                    None => "Counting selected items…".into(),
                };
                self.count.set_label(&text);
                self.remaining.set_label("");
                self.progress.set_fraction(0.0);
            }
        }
        self.recount.set_sensitive(!state.running);
        self.operation.set_css_classes(&["dim-label"]);
        self.operation_progress.set_label("");
        let text = if state.running {
            self.operation.set_css_classes(&[]);
            self.operation_progress.set_label(&state.progress.map(percent).unwrap_or_default());
            if state.stopping { "Stopping…".into() } else { state.operation.clone() }
        } else if let Some(problem) = Some(preview_error).filter(|error| !error.is_empty()).or(state.problem.clone()) {
            self.operation.set_css_classes(&["error"]);
            problem
        } else if let Some(time) = state.last_sync {
            format!("Last successful sync: {}", date(time))
        } else { "One-way backup. Changing filters never removes existing files.".into() };
        self.operation.set_label(&text);
        self.operation.set_tooltip_text(Some(&text));

        self.start.set_label(if state.running { "Stop" } else { "Sync Now" });
        self.start.set_sensitive(if state.running { !state.stopping } else { can_start });
        if state.running { self.start.remove_css_class("suggested-action"); } else { self.start.add_css_class("suggested-action"); }
        self.background.set_visible(state.running);
        self.failed.set_visible(!state.failures.is_empty());
        self.failed.set_label(&format!("{} failed…", grouped(state.failures.len())));
        if state.failures.len() < self.shown_failures.get() { clear(&self.failures); self.shown_failures.set(0); }
        // Thousands of rows help nobody and would block the window.
        for failure in state.failures.iter().take(500).skip(self.shown_failures.get()) {
            self.failures.append(&paragraph(&format!("{} · {}", failure.name, failure.reason), &[]));
        }
        self.shown_failures.set(state.failures.len().min(500));
        self.updating.set(false);
    }

    fn show_albums(self: &Rc<Self>, filter: &PhotoFilter) {
        self.all_albums.set_sensitive(!filter.albums.is_empty());
        self.album_summary.set_label(&if filter.albums.is_empty() { "Entire pictures folder".into() } else { format!("Selected albums: {}", filter.albums.len()) });
        let catalog = self.catalog.borrow();
        let Some((albums, _)) = &*catalog else {
            if self.shown_albums.borrow().is_none() {
                clear(&self.album_list);
                self.album_list.append(&gtk::Spinner::builder().spinning(true).halign(gtk::Align::Start).build());
            }
            return;
        };
        let shown = Some((albums.clone(), self.search.text().to_lowercase(), filter.albums.clone()));
        if *self.shown_albums.borrow() == shown { return; }
        clear(&self.album_list);
        let add = |name: &str, label: &str| {
            let text = short(label, &[]);
            let check = gtk::CheckButton::builder().child(&text).active(filter.albums.contains(name)).tooltip_text(name).build();
            let name = name.to_string();
            check.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |check| {
                let on = check.is_active();
                this.edit(|filter| if on { filter.albums.insert(name.clone()); } else { filter.albums.remove(&name); });
            }));
            self.album_list.append(&check);
        };
        for missing in filter.albums.iter().filter(|name| !albums.contains(name)) { add(missing, "Unavailable album"); }
        let query = self.search.text().to_lowercase();
        for name in albums.iter().filter(|name| name.to_lowercase().contains(&query)) { add(name, name); }
        if albums.is_empty() { self.album_list.append(&label("No albums available", &["dim-label"])); }
        self.shown_albums.replace(shown);
    }

    fn show_years(self: &Rc<Self>, filter: &PhotoFilter) {
        self.years.set_label(&match filter.years.len() {
            0 => "All Years".into(),
            1 | 2 => filter.years.iter().map(i32::to_string).collect::<Vec<_>>().join(", "),
            count => format!("{count} years"),
        });
        let catalog = self.catalog.borrow();
        self.years.set_sensitive(catalog.is_some());
        let Some((_, years)) = &*catalog else { return };
        let shown = Some((years.clone(), filter.years.clone()));
        if *self.shown_years.borrow() == shown { return; }
        clear(&self.year_list);
        let all = button("All Years", glib::clone!(#[weak(rename_to = this)] self, move || this.edit(|filter| filter.years.clear())));
        all.add_css_class("flat");
        self.year_list.append(&all);
        for year in years.iter().chain(&filter.years).copied().collect::<BTreeSet<i32>>().into_iter().rev() {
            let check = gtk::CheckButton::with_label(&year.to_string());
            check.set_active(filter.years.contains(&year));
            check.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |check| {
                let on = check.is_active();
                this.edit(|filter| if on { filter.years.insert(year); } else { filter.years.remove(&year); });
            }));
            self.year_list.append(&check);
        }
        self.shown_years.replace(shown);
    }
}

impl Drop for PhotoWindow {
    fn drop(&mut self) { for task in [self.preview.take(), self.loading.take()].into_iter().flatten() { task.abort(); } }
}

/// A notification with the progress of a sync that the user started by hand. Takes the place of the Live Activity on the Mac.
pub async fn show_progress(app: adw::Application, account: Account, mut changes: watch::Receiver<PhotoState>) {
    let id = format!("photos-{}", account.id);
    let mut shown = String::new();
    loop {
        let state = changes.borrow_and_update().clone();
        let visible = state.running && state.manual && !state.rebuilding;
        let mut text = String::new();
        if visible {
            text = match state.counts.filter(|_| state.counted) {
                Some(counts) => format!("Backing up… {} of {}", grouped(counts.synced), grouped(counts.total)),
                None => "Checking Nextcloud and photos…".into(),
            };
            match state.failures.len() { 0 => {} 1 => text += "\n1 item failed", count => text += &format!("\n{count} items failed") }
        }
        if text != shown {
            if visible {
                let notification = gio::Notification::new(&format!("Photo Sync – {}", account.name));
                notification.set_body(Some(&text));
                // Stays in the list without popping up again for every step.
                notification.set_priority(gio::NotificationPriority::Low);
                app.send_notification(Some(&id), &notification);
            } else { app.withdraw_notification(&id); }
            shown = text;
            // Only a finished sync cannot wait.
            for _ in 0..5 {
                if !changes.borrow().running { break; }
                glib::timeout_future(Duration::from_secs(1)).await;
            }
            if changes.has_changed().is_err() { break; }
            if changes.has_changed().unwrap_or(false) { continue; }
        }
        if changes.changed().await.is_err() { break; }
    }
    app.withdraw_notification(&id);
}
