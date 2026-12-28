//! The icon in the status area. KDE and most other desktops show it, GNOME needs an extension.

use crate::ui::runtime;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Handle, TrayMethods};
use std::sync::{Arc, Mutex};

#[derive(Clone, PartialEq, Default)]
pub struct TrayState { pub errors: usize, pub accounts: Vec<(String, String)>, pub can_sync: bool, pub update: String }

/// An action of the app and its parameter.
pub struct Command {
    pub action: &'static str,
    pub target: Option<String>,
    /// Lets Wayland raise the window, because it proves that the user clicked something.
    pub token: Option<String>,
}

struct Icon { state: TrayState, commands: async_channel::Sender<Command> }

impl Icon {
    fn item(&self, label: &str, command: &'static str, target: Option<String>, enabled: bool) -> MenuItem<Self> {
        // An underscore would mark a keyboard shortcut.
        StandardItem {
            label: label.replace('_', "__"), enabled,
            activate: Box::new(move |icon: &mut Self, token| {
                let _ = icon.commands.try_send(Command { action: command, target: target.clone(), token });
            }),
            ..Default::default()
        }.into()
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String { "com.julianeckert.drive".into() }
    fn title(&self) -> String { if self.state.errors > 0 { "Drive · Sync error" } else { "Drive" }.into() }
    fn icon_name(&self) -> String {
        if self.state.errors > 0 { "drive-cloud-warning-symbolic" } else { "drive-cloud-symbolic" }.into()
    }
    fn activate(&mut self, _: i32, _: i32, token: Option<String>) {
        let _ = self.commands.try_send(Command { action: "show", target: None, token });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items = Vec::new();
        if self.state.errors > 0 {
            items.push(StandardItem { label: format!("Sync errors: {}", self.state.errors), enabled: false, ..Default::default() }.into());
        }
        items.push(self.item("Show Drive", "show", None, true));
        items.push(self.item("Sync All", "sync-all", None, self.state.can_sync));
        if !self.state.accounts.is_empty() { items.push(MenuItem::Separator); }
        for (id, name) in &self.state.accounts {
            items.push(self.item(&format!("Open {name} in Files"), "open", Some(id.clone()), true));
        }
        items.push(MenuItem::Separator);
        items.push(self.item("Settings…", "settings", None, true));
        items.push(self.item(&self.state.update, "check-updates", None, true));
        items.push(MenuItem::Separator);
        items.push(self.item("Quit Drive", "quit", None, true));
        items
    }
}

#[derive(Clone, Default)]
pub struct Tray { handle: Arc<Mutex<Option<Handle<Icon>>>>, latest: Arc<Mutex<TrayState>> }

impl Tray {
    pub fn start(&self, commands: async_channel::Sender<Command>) {
        let tray = self.clone();
        runtime().spawn(async move {
            let icon = Icon { state: tray.latest(), commands };
            // Waits for a status area that appears later. Without one the window still works.
            match icon.assume_sni_available(true).spawn().await {
                Ok(handle) => {
                    *tray.handle.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle.clone());
                    let state = tray.latest();
                    handle.update(|icon| icon.state = state).await;
                }
                Err(error) => eprintln!("No tray icon: {error}"),
            }
        });
    }

    fn latest(&self) -> TrayState { self.latest.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() }

    pub fn update(&self, state: TrayState) {
        {
            let mut latest = self.latest.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if *latest == state { return; }
            *latest = state.clone();
        }
        let handle = self.handle.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(handle) = handle { runtime().spawn(async move { handle.update(|icon| icon.state = state).await; }); }
    }
}
