//! The main window.

use crate::model::{Model, Summary};
use crate::ui::*;
use crate::{conflict, connect, storage};
use adw::prelude::*;
use drive_core::account::Account;
use drive_core::dav::Dav;
use drive_core::domain::{Issue, IssueKind, LocalFile};
use drive_core::error::fail;
use drive_core::ipc::{Answer, Call, call};
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// The name in the settings, the label and the icon.
const ICONS: &[(&str, &str, &str)] = &[
    ("cloud", "Cloud (Default)", "drive-cloud-symbolic"),
    ("person", "Personal", "avatar-default-symbolic"),
    ("house", "Home", "user-home-symbolic"),
    ("person.2", "Family", "system-users-symbolic"),
    ("briefcase", "Work", "drive-briefcase-symbolic"),
    ("graduationcap", "University", "drive-graduation-symbolic"),
    ("books.vertical", "Books", "drive-books-symbolic"),
    ("building.2", "Organisation", "drive-building-symbolic"),
    ("folder", "Folder", "folder-symbolic"),
    ("server.rack", "Server", "network-server-symbolic"),
    ("photo", "Photos", "image-x-generic-symbolic"),
    ("star", "Star", "starred-symbolic"),
];

fn icon_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for (name, label, _) in ICONS {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("account.icon"), Some(&name.to_variant()));
        menu.append_item(&item);
    }
    menu
}

pub struct AccountsWindow {
    pub window: adw::ApplicationWindow,
    model: Rc<Model>,
    split: adw::NavigationSplitView,
    list: gtk::ListBox,
    update: gtk::Button,
    update_label: adw::ButtonContent,
    pages: gtk::Stack,
    empty_problem: gtk::Label,
    avatar: adw::Avatar,
    host: gtk::Label,
    user: gtk::Label,
    open: gtk::Button,
    photos: gtk::Button,
    photos_label: adw::ButtonContent,
    disconnected: gtk::Label,
    online: gtk::Label,
    local: gtk::Label,
    details: gtk::Button,
    errors: gtk::Box,
    errors_label: gtk::Label,
    issues: gtk::Box,
    pending: gtk::Label,
    pending_area: gtk::ScrolledWindow,
    activity: gtk::Label,
    icon: gio::SimpleAction,
    selection: RefCell<Option<String>>,
    files: RefCell<Vec<LocalFile>>,
    /// What the list and the issues show now.
    rows: RefCell<Vec<(String, String, String, usize)>>,
    shown: RefCell<Option<Summary>>,
    tasks: RefCell<Vec<glib::JoinHandle<()>>>,
    updating: Cell<bool>,
}

fn storage_column(name: &str, icon: &str) -> (gtk::Box, gtk::Label) {
    let column = column(5);
    column.set_hexpand(true);
    let title = with_icon(icon, &label(name, &[]));
    title.add_css_class("dim-label");
    column.append(&title);
    let value = paragraph("Checking…", &["heading"]);
    value.set_selectable(true);
    column.append(&value);
    (column, value)
}

impl AccountsWindow {
    pub fn new(model: &Rc<Model>) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder().application(&model.app).title("Drive").icon_name(crate::APP_ID)
            .default_width(820).default_height(600).width_request(360).height_request(420).hide_on_close(true).build();

        // The sidebar
        let list = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let sidebar = adw::ToolbarView::new();
        sidebar.add_top_bar(&adw::HeaderBar::new());
        let list_area = scrolled(&list);
        list_area.set_vexpand(true);
        sidebar.set_content(Some(&list_area));
        let update_label = content("software-update-available-symbolic", "");
        update_label.set_halign(gtk::Align::Start);
        let update = gtk::Button::builder().child(&update_label).css_classes(["flat", "accent"]).visible(false).action_name("app.check-updates").build();
        let add_label = content("list-add-symbolic", "Add Account…");
        add_label.set_halign(gtk::Align::Start);
        let add = gtk::Button::builder().child(&add_label).css_classes(["flat"]).build();
        let bottom = column(4);
        margins(&bottom, 6);
        bottom.append(&update);
        bottom.append(&add);
        sidebar.add_bottom_bar(&bottom);
        sidebar.set_bottom_bar_style(adw::ToolbarStyle::RaisedBorder);

        // The selected account
        let detail = column(14);
        margins(&detail, 24);
        let avatar = adw::Avatar::new(56, None, true);
        let host = short("", &["title-2"]);
        host.set_selectable(true);
        let user = short("", &["dim-label"]);
        user.set_selectable(true);
        let names = column(4);
        names.set_valign(gtk::Align::Center);
        names.set_hexpand(true);
        names.append(&host);
        names.append(&user);
        let head = row(14);
        head.append(&avatar);
        head.append(&names);
        detail.append(&head);

        let open = gtk::Button::builder().child(&content("folder-symbolic", "Open in Files")).css_classes(["suggested-action"]).build();
        let photos_label = content("image-x-generic-symbolic", "Photo Sync…");
        let photos = gtk::Button::builder().child(&photos_label).build();
        let refresh = gtk::Button::with_label("Refresh");
        let menu = gio::Menu::new();
        menu.append_submenu(Some("Sidebar Icon"), &icon_menu());
        let more = gio::Menu::new();
        more.append(Some("Reconnect…"), Some("account.reconnect"));
        more.append(Some("Remove…"), Some("account.remove"));
        menu.append_section(None, &more);
        let account_menu = gtk::MenuButton::builder().label("Account").menu_model(&menu).valign(gtk::Align::Start).build();
        let bar = row(8);
        for button in [&open, &photos, &refresh] { bar.append(button); }
        bar.append(&spacer());
        bar.append(&account_menu);
        detail.append(&bar);
        let disconnected = paragraph("", &["dim-label"]);
        detail.append(&disconnected);

        detail.append(&line());
        let storages = row(12);
        let (online_column, online) = storage_column("Online storage", "drive-cloud-symbolic");
        let (local_column, local) = storage_column("Local storage", "drive-harddisk-symbolic");
        local_column.set_tooltip_text(Some("Total size of downloaded files in this account"));
        let details = gtk::Button::builder().label("Details…").valign(gtk::Align::Center).build();
        details.update_property(&[gtk::accessible::Property::Label("Local storage details")]);
        storages.append(&online_column);
        storages.append(&local_column);
        storages.append(&details);
        detail.append(&storages);
        detail.append(&line());

        let errors_label = label("", &["error"]);
        let errors = with_icon("dialog-warning-symbolic", &errors_label);
        errors.add_css_class("error");
        let title = row(12);
        title.append(&label("Pending changes", &["heading"]));
        title.append(&errors);
        detail.append(&title);
        let issues = column(8);
        let pending = paragraph("Checking…", &[]);
        pending.set_selectable(true);
        let changes = column(8);
        changes.append(&issues);
        changes.append(&pending);
        let pending_area = scrolled(&changes);
        pending_area.set_propagate_natural_height(true);
        pending_area.set_min_content_height(60);
        detail.append(&pending_area);
        detail.append(&label("Recent activity", &["heading"]));
        let activity = paragraph("", &[]);
        activity.set_selectable(true);
        activity.set_valign(gtk::Align::Start);
        let activity_area = scrolled(&activity);
        activity_area.set_vexpand(true);
        activity_area.set_min_content_height(80);
        detail.append(&activity_area);

        // No account yet
        let empty = adw::StatusPage::builder().icon_name(crate::APP_ID).title("Drive")
            .description("Connect an account to browse its files in your file manager.").build();
        let empty_add = gtk::Button::builder().label("Add Account…").halign(gtk::Align::Center).css_classes(["pill", "suggested-action"]).build();
        let empty_problem = paragraph("", &["error"]);
        empty_problem.set_justify(gtk::Justification::Center);
        empty_problem.set_halign(gtk::Align::Center);
        let empty_box = column(16);
        empty_box.append(&empty_add);
        empty_box.append(&empty_problem);
        empty.set_child(Some(&empty_box));
        let pages = gtk::Stack::new();
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&detail, Some("account"));

        let main_menu = gio::Menu::new();
        for (label, action) in [("Sync All", "app.sync-all"), ("Settings…", "app.settings"), ("Check for Updates…", "app.check-updates"),
                                ("About Drive", "app.about"), ("Quit Drive", "app.quit")] { main_menu.append(Some(label), Some(action)); }
        let header = adw::HeaderBar::new();
        header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").tooltip_text("Main Menu").primary(true).menu_model(&main_menu).build());
        let main = adw::ToolbarView::new();
        main.add_top_bar(&header);
        main.set_content(Some(&pages));

        let split = adw::NavigationSplitView::builder().min_sidebar_width(190.0).max_sidebar_width(240.0)
            .sidebar(&adw::NavigationPage::new(&sidebar, "Accounts")).content(&adw::NavigationPage::new(&main, "Drive")).build();
        window.set_content(Some(&split));
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 640sp").expect("valid condition"));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let icon = gio::SimpleAction::new_stateful("icon", Some(glib::VariantTy::STRING), &"cloud".to_variant());
        let this = Rc::new(Self {
            window, model: model.clone(), split, list, update, update_label, pages, empty_problem, avatar, host, user, open, photos, photos_label,
            disconnected, online, local, details, errors, errors_label, issues, pending, pending_area, activity, icon,
            selection: RefCell::default(), files: RefCell::default(), rows: RefCell::default(), shown: RefCell::default(),
            tasks: RefCell::default(), updating: Cell::default(),
        });

        for button in [&add, &empty_add] { button.connect_clicked(glib::clone!(#[weak] this, move |_| this.connect(None))); }
        this.open.connect_clicked(glib::clone!(#[weak] this, move |_| if let Some(account) = this.selected() { this.model.open(&account.id); }));
        this.photos.connect_clicked(glib::clone!(#[weak] this, move |_| if let Some(account) = this.selected() { this.model.show_photos(&account.id); }));
        refresh.connect_clicked(glib::clone!(#[weak] this, move |_| {
            let Some(account) = this.selected() else { return };
            this.start_tasks();
            glib::spawn_future_local(async move {
                if let Err(error) = this.model.refresh(&account.id).await { this.model.alert(&error.to_string()); }
            });
        }));
        this.details.connect_clicked(glib::clone!(#[weak] this, move |_| {
            let Some(account) = this.selected() else { return };
            let Some(root) = this.model.locations.borrow().get(&account.id).map(|location| location.path.clone()) else { return };
            storage::show(&this.model, &account, root, &this.files.borrow());
        }));
        this.list.connect_row_selected(glib::clone!(#[weak] this, move |_, row| {
            if this.updating.get() { return; }
            let id = row.and_then(|row| this.rows.borrow().get(row.index() as usize).map(|row| row.0.clone()));
            if id.is_some() { this.select(id); }
        }));
        this.list.connect_row_activated(glib::clone!(#[weak] this, move |_, _| this.split.set_show_content(true)));
        this.account_actions();
        model.listen(glib::clone!(#[weak] this, #[upgrade_or] false, move || { this.refresh(); true }));
        this.window.connect_visible_notify(glib::clone!(#[weak] this, move |window| {
            if window.is_visible() { this.start_tasks(); } else { this.stop_tasks(); }
        }));
        this
    }

    fn account_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        self.icon.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_, name| {
            if let (Some(account), Some(name)) = (this.selected(), name.and_then(|name| name.str())) { this.model.set_icon(&account.id, name); }
        }));
        group.add_action(&self.icon);
        let reconnect = gio::SimpleAction::new("reconnect", None);
        reconnect.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            if let Some(account) = this.selected() { this.connect(Some(account)); }
        }));
        group.add_action(&reconnect);
        let remove = gio::SimpleAction::new("remove", None);
        remove.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            if let Some(account) = this.selected() { this.ask_to_remove(account); }
        }));
        group.add_action(&remove);
        self.window.insert_action_group("account", Some(&group));
    }

    fn selected(&self) -> Option<Account> { self.model.account(self.selection.borrow().as_ref()?) }

    fn connect(self: &Rc<Self>, existing: Option<Account>) {
        connect::show(&self.model, existing, glib::clone!(#[weak(rename_to = this)] self, move |id| {
            this.select(Some(id.into()));
            this.start_tasks();
            this.split.set_show_content(true);
        }));
    }

    fn ask_to_remove(self: &Rc<Self>, account: Account) {
        let dialog = adw::AlertDialog::new(
            Some("Remove this account from this computer and forget its credentials?"),
            Some("Downloaded files and photo backup history stay on this computer. Re-adding the same account restores the history with automatic photo sync off. Remote files stay in Nextcloud."));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("remove", "Remove Account");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        dialog.connect_response(Some("remove"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            let account = account.clone();
            glib::spawn_future_local(async move { this.model.remove(account).await; });
        }));
        dialog.present(Some(&self.window));
    }

    fn select(self: &Rc<Self>, id: Option<String>) {
        if *self.selection.borrow() == id { return; }
        self.selection.replace(id);
        self.shown.take();
        self.start_tasks();
        self.refresh();
    }

    pub fn refresh(self: &Rc<Self>) {
        let accounts = self.model.accounts.borrow().clone();
        if self.selected().is_none() {
            let first = accounts.first().map(|account| account.id.clone());
            if *self.selection.borrow() != first { return self.select(first); }
        }
        let rows: Vec<_> = accounts.iter().map(|account| {
            let icon = if self.model.is_connected(&account.id) {
                let name = self.model.icon(&account.id);
                ICONS.iter().find(|icon| icon.0 == name).unwrap_or(&ICONS[0]).2
            } else { "drive-cloud-slash-symbolic" };
            (account.id.clone(), account.name.clone(), icon.to_string(), self.model.errors(&account.id))
        }).collect();
        if *self.rows.borrow() != rows {
            self.updating.set(true);
            self.list.remove_all();
            for row in &rows { self.list.append(&self.sidebar_row(row)); }
            self.rows.replace(rows);
            self.updating.set(false);
        }
        let position = self.rows.borrow().iter().position(|row| Some(&row.0) == self.selection.borrow().as_ref());
        self.updating.set(true);
        self.list.select_row(position.and_then(|position| self.list.row_at_index(position as i32)).as_ref());
        self.updating.set(false);

        let updates = &self.model.updates;
        let (installed, available) = (updates.installed.borrow().clone(), updates.version());
        self.update.set_visible(installed.is_some() || available.is_some());
        self.update.set_sensitive(!updates.busy.get());
        self.update_label.set_label(&match (installed, available) {
            (Some(_), _) => "Restart to Update…".into(),
            (None, version) => format!("Get {}…", version.unwrap_or_default()),
        });

        let problem = self.model.problem.borrow().clone();
        set_or_hide(&self.empty_problem, &problem);
        let Some(account) = self.selected() else { return self.pages.set_visible_child_name("empty") };
        self.pages.set_visible_child_name("account");
        self.host.set_label(&account.host());
        self.user.set_label(&account.user);
        self.avatar.set_text(Some(&account.user));
        self.icon.set_state(&self.model.icon(&account.id).to_variant());
        let connected = self.model.is_connected(&account.id);
        self.open.set_sensitive(connected);
        let location = self.model.locations.borrow().get(&account.id).cloned();
        let state = match location {
            Some(location) => location.error.unwrap_or_default(),
            None if problem.is_empty() => "Not connected to the file system".into(),
            None => problem,
        };
        set_or_hide(&self.disconnected, &state);

        let photo = self.model.backup(&account.id).map(|backup| backup.state());
        self.photos.set_visible(photo.is_some());
        if let Some(photo) = photo {
            let failed = photo.error_count() > 0;
            self.photos_label.set_label(if photo.rebuilding { "Rebuilding…" } else if photo.running { "Syncing Photos…" } else { "Photo Sync…" });
            self.photos_label.set_icon_name(if failed { "dialog-warning-symbolic" } else { "image-x-generic-symbolic" });
            if failed { self.photos.add_css_class("error"); } else { self.photos.remove_css_class("error"); }
        }

        let summary = self.model.summaries.borrow().get(&account.id).cloned()
            .unwrap_or_else(|| Summary { text: "Checking…".into(), ..Summary::default() });
        if self.shown.borrow().as_ref() == Some(&summary) { return; }
        let count = summary.issues.len();
        self.errors.set_visible(count > 0);
        self.errors_label.set_label(&if count == 1 { "1 error".into() } else { format!("{count} errors") });
        clear(&self.issues);
        for issue in &summary.issues { self.issues.append(&self.issue_row(issue, &summary, &account)); }
        self.issues.set_visible(count > 0);
        set_or_hide(&self.pending, &summary.text);
        self.pending_area.set_max_content_height(if count > 1 { 160 } else { 90 });
        self.shown.replace(Some(summary));
    }

    fn sidebar_row(self: &Rc<Self>, (id, name, icon, errors): &(String, String, String, usize)) -> gtk::ListBoxRow {
        let line = row(10);
        line.append(&gtk::Image::from_icon_name(icon));
        let name = short(name, &[]);
        name.set_hexpand(true);
        line.append(&name);
        if *errors > 0 { line.append(&label(&errors.to_string(), &["dim-label", "numeric"])); }
        let row = gtk::ListBoxRow::builder().child(&line).build();
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        click.connect_pressed(glib::clone!(#[weak(rename_to = this)] self, #[weak] line, #[strong] id, move |_, _, x, y| {
            this.select(Some(id.clone()));
            let menu = gio::Menu::new();
            menu.append_submenu(Some("Sidebar Icon"), &icon_menu());
            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.set_parent(&line);
            popover.set_has_arrow(false);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            // After the chosen action ran.
            popover.connect_closed(|popover| { glib::idle_add_local_once(glib::clone!(#[weak] popover, move || popover.unparent())); });
            popover.popup();
        }));
        row.add_controller(click);
        row
    }

    fn issue_row(self: &Rc<Self>, issue: &Issue, summary: &Summary, account: &Account) -> gtk::Box {
        let row = row(8);
        let texts = column(2);
        texts.set_hexpand(true);
        texts.append(&short(&issue.name, &[]));
        let conflict = summary.conflicts.get(&issue.id);
        let text = if conflict.is_some() { "Changed on this computer and on Nextcloud." } else { &issue.message };
        let message = paragraph(text, &["dim-label", "caption"]);
        message.set_lines(2);
        message.set_ellipsize(gtk::pango::EllipsizeMode::End);
        message.set_tooltip_text(Some(text));
        texts.append(&message);
        row.append(&texts);
        let id = account.id.clone();
        let again = button("Try Again", glib::clone!(#[weak(rename_to = this)] self, move || {
            let id = id.clone();
            glib::spawn_future_local(async move {
                if let Err(error) = this.model.retry(&id).await { this.model.alert(&error.to_string()); }
            });
        }));
        let action = match conflict {
            Some(conflict) if conflict.choice.is_none() => {
                let (account, conflict) = (account.clone(), conflict.clone());
                button("Resolve…", glib::clone!(#[weak(rename_to = this)] self, move || conflict::show(&this.model, account.clone(), conflict.clone())))
            }
            Some(_) => { row.append(&label("Resolving…", &["dim-label"])); again }
            None if issue.kind == IssueKind::SignIn => {
                let account = account.clone();
                button("Reconnect…", glib::clone!(#[weak(rename_to = this)] self, move || this.connect(Some(account.clone()))))
            }
            None => again,
        };
        action.set_valign(gtk::Align::Center);
        row.append(&action);
        row
    }

    // MARK: What only the visible account needs

    fn stop_tasks(&self) { for task in self.tasks.take() { task.abort(); } }

    fn start_tasks(self: &Rc<Self>) {
        self.stop_tasks();
        self.avatar.set_custom_image(gdk::Paintable::NONE);
        self.online.set_label("Checking…");
        self.local.set_label("Checking…");
        self.details.set_sensitive(false);
        self.activity.set_label("");
        let Some(account) = self.selected().filter(|_| self.window.is_visible()) else { return };

        let owner = account.clone();
        let server = glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            let dav = match run(async move { Ok(Dav::new(owner.clone(), owner.credentials().await?)) }).await {
                Ok(dav) => dav,
                Err(error) => return this.online.set_label(&error.to_string()),
            };
            let photo = dav.clone();
            let quota = run(async move { dav.quota().await }).await;
            this.online.set_label(&quota.map_or("Unavailable".into(), |quota| quota.summary()));
            if let Ok(data) = run(async move { photo.avatar().await }).await
                && let Ok(image) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(data)) { this.avatar.set_custom_image(Some(&image)); }
        }));
        let id = account.id.clone();
        let local = glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            loop {
                let request = Call::LocalFiles { id: id.clone() };
                let files = run(async move {
                    match call(&request).await? { Answer::LocalFiles(files) => Ok(files), _ => fail("Unexpected answer") }
                }).await;
                match files {
                    Ok(files) => { this.local.set_label(&storage::total(&files)); this.details.set_sensitive(true); this.files.replace(files); }
                    Err(_) => { this.local.set_label("Unavailable"); this.details.set_sensitive(false); }
                }
                glib::timeout_future(Duration::from_secs(5)).await;
            }
        }));
        let activity = glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            loop {
                let text = account.file("activity").ok().and_then(|file| std::fs::read_to_string(file).ok()).unwrap_or_default();
                let text = if text.trim().is_empty() { "No recorded activity" } else { text.trim_end() };
                // Setting the same text would clear a selection.
                if this.activity.label() != text { this.activity.set_label(text); }
                glib::timeout_future(Duration::from_secs(2)).await;
            }
        }));
        self.tasks.replace(vec![server, local, activity]);
    }
}
