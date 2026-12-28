use crate::model::Model;
use crate::ui::{button, column, dialog, icon_button, margins, paragraph, row, run, scrolled, short, spacer};
use adw::prelude::*;
use drive_core::dav::{Dav, Entry, valid_name};
use drive_core::photos::backup::PhotoBackup;
use drive_core::photos::library::natural;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

struct Picker {
    backup: Arc<PhotoBackup>,
    dialog: adw::Dialog,
    up: gtk::Button,
    place: gtk::Label,
    pages: gtk::Stack,
    list: gtk::ListBox,
    problem: gtk::Label,
    name: gtk::Entry,
    hint: gtk::Label,
    choose: gtk::Button,
    path: RefCell<Vec<String>>,
    folders: RefCell<Vec<String>>,
    ready: Cell<bool>,
    /// Only the answer to the last request counts.
    request: Cell<usize>,
}

const HINT: &str = "Changing folders resets local sync history and turns off automatic sync. Existing backups stay in place. New folders are created during sync.";

pub fn show(model: &Rc<Model>, backup: Arc<PhotoBackup>, parent: &impl IsA<gtk::Widget>) {
    let content = column(12);
    margins(&content, 20);
    let top = row(8);
    content.append(&top);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).valign(gtk::Align::Start).build();
    margins(&list, 2);
    let problem = paragraph("", &[]);
    problem.set_justify(gtk::Justification::Center);
    let retry = gtk::Button::builder().label("Retry").halign(gtk::Align::Center).build();
    let failed = column(8);
    failed.set_valign(gtk::Align::Center);
    failed.append(&problem);
    failed.append(&retry);
    let pages = gtk::Stack::builder().height_request(240).vexpand(true).build();
    pages.add_named(&scrolled(&list), Some("list"));
    pages.add_named(&gtk::Spinner::builder().spinning(true).halign(gtk::Align::Center).build(), Some("loading"));
    pages.add_named(&failed, Some("failed"));
    pages.add_named(&gtk::Label::builder().label("No subfolders").css_classes(["dim-label"]).build(), Some("empty"));
    content.append(&pages);
    let name = gtk::Entry::builder().placeholder_text("New subfolder name (optional)").activates_default(true).build();
    content.append(&name);
    let hint = paragraph(HINT, &["dim-label", "caption"]);
    content.append(&hint);
    let buttons = row(8);
    content.append(&buttons);
    let dialog = dialog("Choose Photo Sync Folder", 440, &content);
    let choose = gtk::Button::builder().label("Use This Folder").css_classes(["suggested-action"]).build();
    let place = short("", &[]);

    let this = Rc::new_cyclic(|this: &std::rc::Weak<Picker>| {
        let weak = this.clone();
        let up = icon_button("go-previous-symbolic", "Up", move || if let Some(this) = weak.upgrade() { this.path.borrow_mut().pop(); this.load(); });
        Picker {
            backup, dialog: dialog.clone(), up, place, pages, list, problem, name, hint, choose, path: RefCell::default(),
            folders: RefCell::default(), ready: Cell::default(), request: Cell::default(),
        }
    });
    top.append(&this.up);
    top.append(&this.place);
    buttons.append(&button("Cancel", glib::clone!(#[weak] dialog, move || { dialog.close(); })));
    buttons.append(&spacer());
    buttons.append(&this.choose);
    dialog.set_default_widget(Some(&this.choose));
    retry.connect_clicked(glib::clone!(#[weak] this, move |_| this.load()));
    this.name.connect_changed(glib::clone!(#[weak] this, move |_| this.refresh()));
    this.list.connect_row_activated(glib::clone!(#[weak] this, move |_, row| {
        let Some(name) = this.folders.borrow().get(row.index() as usize).cloned() else { return };
        this.path.borrow_mut().push(name);
        this.load();
    }));
    this.choose.connect_clicked(glib::clone!(#[weak] this, move |_| {
        match this.backup.choose_folder(&this.destination()) {
            Ok(()) => { this.dialog.close(); }
            Err(error) => this.fail(&error.to_string()),
        }
    }));
    // A sync can start in the meantime.
    model.listen(glib::clone!(#[weak] this, #[upgrade_or] false, move || { this.refresh(); true }));
    this.load();
    dialog.connect_closed(glib::clone!(#[strong] this, move |_| this.request.set(usize::MAX)));
    dialog.present(Some(parent));
}

impl Picker {
    fn destination(&self) -> Vec<String> {
        let mut path = self.path.borrow().clone();
        let name = self.name.text().to_string();
        if !name.is_empty() { path.push(name); }
        path
    }

    fn refresh(&self) {
        let name = self.name.text();
        let wrong = !name.is_empty() && !valid_name(&name);
        self.hint.set_label(if wrong { "Enter one folder name without a slash." } else { HINT });
        if wrong { self.hint.add_css_class("error"); } else { self.hint.remove_css_class("error"); }
        self.up.set_sensitive(!self.path.borrow().is_empty());
        self.choose.set_sensitive(self.ready.get() && !self.backup.state().running && !wrong);
    }

    fn fail(&self, message: &str) {
        self.ready.set(false);
        self.problem.set_label(message);
        self.pages.set_visible_child_name("failed");
        self.refresh();
    }

    fn load(self: &Rc<Self>) {
        let request = self.request.get().wrapping_add(1);
        self.request.set(request);
        self.ready.set(false);
        self.name.set_text("");
        self.pages.set_visible_child_name("loading");
        let path = self.path.borrow().clone();
        let account = self.backup.account.clone();
        self.place.set_label(&std::iter::once(&account.name).chain(&path).cloned().collect::<Vec<_>>().join(" / "));
        self.place.set_tooltip_text(Some(&format!("/{}", path.join("/"))));
        self.refresh();
        glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            let result = run(async move {
                let dav = Dav::new(account.clone(), account.credentials().await?);
                let entries = dav.list(&path, Entry::ROOT, true).await?;
                let mut folders: Vec<String> = entries.iter().skip(1).filter(|entry| entry.folder).map(|entry| entry.name().into()).collect();
                folders.sort_by_cached_key(|name| natural(name));
                Ok(folders)
            }).await;
            if this.request.get() != request { return; }
            match result {
                Ok(folders) => {
                    this.list.remove_all();
                    for name in &folders {
                        let line = row(8);
                        margins(&line, 10);
                        line.append(&gtk::Image::from_icon_name("folder-symbolic"));
                        line.append(&short(name, &[]));
                        line.append(&spacer());
                        line.append(&gtk::Image::from_icon_name("go-next-symbolic"));
                        this.list.append(&gtk::ListBoxRow::builder().child(&line).activatable(true).build());
                    }
                    this.pages.set_visible_child_name(if folders.is_empty() { "empty" } else { "list" });
                    this.folders.replace(folders);
                    this.ready.set(true);
                    this.refresh();
                }
                Err(error) => this.fail(&error.to_string()),
            }
        }));
    }
}
