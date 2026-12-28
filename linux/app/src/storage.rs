use crate::model::Model;
use crate::ui::{button, column, dialog, icon_button, label, margins, row, short, spacer, with_icon};
use adw::prelude::*;
use drive_core::account::Account;
use drive_core::domain::LocalFile;
use drive_core::storage::{grouped, storage_size};
use gtk::{gio, glib};
use std::path::PathBuf;
use std::rc::Rc;

pub fn total(files: &[LocalFile]) -> String { storage_size(files.iter().map(|file| file.bytes as i64).sum()) }

/// Files come sorted, the largest first.
pub fn show(model: &Rc<Model>, account: &Account, root: PathBuf, files: &[LocalFile]) {
    let content = column(14);
    margins(&content, 24);
    let top = row(8);
    let name = short(&account.name, &["dim-label"]);
    top.append(&with_icon("drive-harddisk-symbolic", &name));
    top.append(&spacer());
    top.append(&label(&total(files), &["title-2", "numeric"]));
    content.append(&top);

    if files.is_empty() {
        let empty = adw::StatusPage::builder().icon_name("drive-cloud-symbolic").title("No downloaded files").vexpand(true).build();
        content.append(&empty);
    } else {
        let mut list = gio::ListStore::new::<glib::BoxedAnyObject>();
        list.extend(files.iter().cloned().map(glib::BoxedAnyObject::new));
        let factory = gtk::SignalListItemFactory::new();
        let account_name = account.name.clone();
        factory.connect_bind(glib::clone!(#[weak] model, move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let Some(file) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
            let file = file.borrow::<LocalFile>().clone();
            let row = row(12);
            row.set_margin_start(8);
            row.set_margin_end(4);
            row.set_margin_top(6);
            row.set_margin_bottom(6);
            row.append(&gtk::Image::from_icon_name("text-x-generic-symbolic"));
            let texts = column(2);
            texts.set_hexpand(true);
            let name = short(&file.name(), &[]);
            name.set_tooltip_text(Some(&file.name()));
            texts.append(&name);
            let folder = file.folder();
            texts.append(&short(if folder.is_empty() { &account_name } else { &folder }, &["dim-label", "caption"]));
            row.append(&texts);
            row.append(&label(&storage_size(file.bytes as i64), &["numeric"]));
            let path = root.join(&file.path);
            let reveal = icon_button("folder-open-symbolic", "Show in Files", glib::clone!(#[weak] model, move || {
                let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
                launcher.open_containing_folder(model.parent().as_ref(), gio::Cancellable::NONE, glib::clone!(#[weak] model, move |result| {
                    if let Err(error) = result && !error.matches(gtk::DialogError::Dismissed) {
                        model.alert(&format!("Couldn’t show file in the file manager: {error}"));
                    }
                }));
            }));
            reveal.set_valign(gtk::Align::Center);
            row.append(&reveal);
            item.set_child(Some(&row));
        }));
        factory.connect_unbind(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() { item.set_child(gtk::Widget::NONE); }
        });
        let view = gtk::ListView::new(Some(gtk::NoSelection::new(Some(list))), Some(factory));
        view.set_show_separators(true);
        view.add_css_class("card");
        content.append(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&view).build());
    }

    let dialog = dialog("Local storage", 580, &content);
    dialog.set_content_height(480);
    let bottom = row(8);
    if !files.is_empty() {
        let text = if files.len() == 1 { "1 downloaded file".into() } else { format!("{} downloaded files · Largest first", grouped(files.len())) };
        bottom.append(&label(&text, &["dim-label"]));
    }
    bottom.append(&spacer());
    let done = button("Done", glib::clone!(#[weak] dialog, move || { dialog.close(); }));
    done.add_css_class("suggested-action");
    bottom.append(&done);
    content.append(&bottom);
    dialog.set_default_widget(Some(&done));
    dialog.present(model.parent().as_ref());
}
