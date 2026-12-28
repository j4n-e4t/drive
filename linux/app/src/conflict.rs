use crate::model::Model;
use crate::ui::{button, column, dialog, label, margins, paragraph, row, set_or_hide, spacer, with_icon};
use adw::prelude::*;
use chrono::{DateTime, Local};
use drive_core::account::Account;
use drive_core::conflict::{Choice, Conflict};
use drive_core::dav::Time;
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;

pub fn date(time: Time) -> String { DateTime::from_timestamp_nanos(time).with_timezone(&Local).format("%-d %b %Y, %H:%M:%S").to_string() }

fn version(title: &str, icon: &str, modified: Option<Time>, size: Option<u64>) -> gtk::Box {
    let column = column(4);
    column.set_hexpand(true);
    column.append(&with_icon(icon, &label(title, &["heading"])));
    column.append(&label(&modified.map_or("Unknown date".into(), date), &[]));
    column.append(&label(&size.map_or("Unknown size".into(), |size| glib::format_size(size).to_string()), &["dim-label"]));
    column
}

fn describe(choice: Choice) -> (&'static str, &'static str) {
    match choice {
        Choice::Both => ("Keep Both", "Your version is uploaded next to the original as a “conflicted copy”."),
        Choice::Mine => ("Replace on Nextcloud", "Your version replaces the one on Nextcloud. The replaced version may still be in Nextcloud’s version history."),
        Choice::Server => ("Discard My Changes", "The changes you made on this computer are lost."),
    }
}

pub fn show(model: &Rc<Model>, account: Account, conflict: Conflict) {
    let content = column(16);
    margins(&content, 24);
    content.append(&paragraph(&format!("“{}” was changed on this computer and on Nextcloud.", conflict.name()), &[]));
    let versions = row(12);
    versions.append(&version("This computer", "computer-symbolic", conflict.local_modified, conflict.local_size));
    versions.append(&version("Nextcloud", "drive-cloud-symbolic", conflict.server_modified, conflict.server_size));
    content.append(&versions);

    let choice = Rc::new(Cell::new(Choice::Both));
    let explanation = paragraph("", &["dim-label"]);
    explanation.set_height_request(44);
    explanation.set_yalign(0.0);
    let apply = gtk::Button::new();
    let update = Rc::new(glib::clone!(#[weak] explanation, #[weak] apply, move |choice: Choice| {
        let (label, text) = describe(choice);
        explanation.set_label(text);
        apply.set_label(label);
        apply.set_css_classes(&[if choice == Choice::Both { "suggested-action" } else { "destructive-action" }]);
    }));
    let options = column(6);
    let mut first: Option<gtk::CheckButton> = None;
    for (option, text) in [(Choice::Both, "Both versions"), (Choice::Mine, "This computer’s version"), (Choice::Server, "Nextcloud’s version")] {
        let check = gtk::CheckButton::with_label(text);
        check.set_group(first.as_ref());
        check.connect_toggled(glib::clone!(#[strong] choice, #[strong] update, move |check| {
            if check.is_active() { choice.set(option); update(option); }
        }));
        options.append(&check);
        first.get_or_insert(check);
    }
    if let Some(first) = &first { first.set_active(true); }
    content.append(&options);
    content.append(&explanation);

    let problem = paragraph("", &["error"]);
    set_or_hide(&problem, "");
    content.append(&problem);
    let dialog = dialog("Resolve conflict", 460, &content);
    let buttons = row(8);
    let spinner = gtk::Spinner::new();
    buttons.append(&spinner);
    buttons.append(&spacer());
    buttons.append(&button("Cancel", glib::clone!(#[weak] dialog, move || { dialog.close(); })));
    buttons.append(&apply);
    content.append(&buttons);

    apply.connect_clicked(glib::clone!(#[weak] model, #[weak] dialog, #[weak] content, #[weak] problem, #[weak] spinner, move |_| {
        content.set_sensitive(false);
        dialog.set_can_close(false);
        spinner.start();
        let (account, conflict, choice) = (account.clone(), conflict.clone(), choice.get());
        glib::spawn_future_local(async move {
            let result = model.resolve(account, conflict, choice).await;
            dialog.set_can_close(true);
            content.set_sensitive(true);
            spinner.stop();
            match result { Ok(()) => { dialog.close(); } Err(error) => set_or_hide(&problem, &error.to_string()) }
        });
    }));
    // Losing a version always takes a deliberate click.
    dialog.set_focus(first.as_ref());
    dialog.present(model.parent().as_ref());
}
