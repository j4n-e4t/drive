mod accounts;
mod conflict;
mod connect;
mod model;
mod photos;
mod picker;
mod settings;
mod storage;
mod tray;
mod ui;
mod update;

use adw::prelude::*;
use gtk::{gio, glib};
use model::Model;
use std::cell::{Cell, RefCell};
use std::os::unix::process::CommandExt;
use std::rc::Rc;

pub const APP_ID: &str = "com.julianeckert.drive";
const BACKGROUND: &str = "--background";

fn main() -> glib::ExitCode {
    if std::env::args().any(|argument| argument == "--version") {
        println!("Drive {}", drive_core::update::CURRENT);
        return glib::ExitCode::SUCCESS;
    }
    glib::set_application_name("Drive");
    let icons = glib::Bytes::from_static(include_bytes!(concat!(env!("OUT_DIR"), "/icons.gresource")));
    gio::resources_register(&gio::Resource::from_data(&icons).expect("the icons are part of the program"));

    let mut flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    // A separate data directory is a separate instance.
    if std::env::var_os("DRIVE_DATA_DIR").is_some() { flags |= gio::ApplicationFlags::NON_UNIQUE; }
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    let model: Rc<RefCell<Option<Rc<Model>>>> = Rc::default();
    let restart = Rc::new(Cell::new(false));
    // Keeps running without a window, for photo sync and the tray icon.
    let hold = Rc::new(RefCell::new(None));

    app.connect_startup(glib::clone!(#[strong] model, #[strong] restart, #[strong] hold, move |app| {
        *hold.borrow_mut() = Some(app.hold());
        match Model::new(app, restart.clone()) {
            Ok(created) => {
                actions(app, &created);
                created.start();
                *model.borrow_mut() = Some(created);
            }
            Err(error) => {
                eprintln!("{error}");
                let dialog = adw::AlertDialog::new(Some("Drive cannot start"), Some(&error.to_string()));
                dialog.add_response("close", "Close");
                dialog.connect_response(None, glib::clone!(#[weak] app, move |_, _| app.quit()));
                dialog.present(None::<&gtk::Widget>);
            }
        }
    }));
    app.connect_command_line(glib::clone!(#[strong] model, move |_, line| {
        let background = line.arguments().iter().any(|argument| argument == BACKGROUND);
        if !background && let Some(model) = &*model.borrow() { model.show(); }
        glib::ExitCode::SUCCESS
    }));
    let code = app.run();
    hold.borrow_mut().take();
    if restart.get() && let Ok(binary) = std::env::current_exe() {
        // The updated file has the same path, which Linux reports as deleted.
        let binary = binary.to_string_lossy().trim_end_matches(" (deleted)").to_string();
        eprintln!("Restarting: {}", std::process::Command::new(binary).exec());
    }
    code
}

fn actions(app: &adw::Application, model: &Rc<Model>) {
    let add = |name: &str, run: fn(&Rc<Model>, &str)| {
        let parameter = (name == "open").then_some(glib::VariantTy::STRING);
        let action = gio::SimpleAction::new(name, parameter);
        action.connect_activate(glib::clone!(#[weak] model, move |_, target| {
            run(&model, target.and_then(|target| target.str()).unwrap_or(""));
        }));
        app.add_action(&action);
    };
    add("show", |model, _| model.show());
    add("sync-all", |model, _| model.sync_all());
    add("open", |model, id| model.open(id));
    add("settings", |model, _| settings::show(model));
    add("check-updates", |model, _| update::check_by_hand(model));
    add("about", |model, _| {
        let dialog = adw::AboutDialog::builder().application_name("Drive").application_icon(APP_ID)
            .version(drive_core::update::CURRENT).developer_name("Julian Eckert").license_type(gtk::License::MitX11)
            .website("https://github.com/j4n-e4t/drive").comments("Not affiliated with Nextcloud GmbH.").build();
        dialog.present(model.parent().as_ref());
    });
    add("quit", |model, _| model.quit());
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("app.settings", &["<Control>comma"]);
    app.set_accels_for_action("window.close", &["<Control>w"]);
}
