//! Small helpers for building windows, and the bridge between GTK and the background threads.

use drive_core::error::{Error, Result};
use gtk::prelude::*;
use std::sync::OnceLock;
use tokio::runtime::Runtime;

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("threads are available"))
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) { self.0.abort(); }
}

/// Runs network and file access away from the main thread. Stops it if nobody waits any longer.
pub async fn run<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    let mut task = AbortOnDrop(runtime().spawn(work));
    (&mut task.0).await.unwrap_or_else(|error| Err(Error::Drive(error.to_string())))
}

/// Like `run`, but always finishes.
pub async fn finish<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    runtime().spawn(work).await.unwrap_or_else(|error| Err(Error::Drive(error.to_string())))
}

pub fn row(spacing: i32) -> gtk::Box { gtk::Box::new(gtk::Orientation::Horizontal, spacing) }
pub fn column(spacing: i32) -> gtk::Box { gtk::Box::new(gtk::Orientation::Vertical, spacing) }

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).css_classes(classes).build()
}

/// A text of several lines.
pub fn paragraph(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

/// A single line that is cut in the middle if there is no room.
pub fn short(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label
}

/// Text that belongs to an icon, with the tooltip of the whole.
pub fn with_icon(icon: &str, label: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = row(8);
    row.append(&gtk::Image::from_icon_name(icon));
    row.append(label);
    row
}

/// Fills the free space between two widgets.
pub fn spacer() -> gtk::Box {
    let spacer = row(0);
    spacer.set_hexpand(true);
    spacer
}

pub fn line() -> gtk::Separator { gtk::Separator::new(gtk::Orientation::Horizontal) }

pub fn button(text: &str, action: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.connect_clicked(move |_| action());
    button
}

pub fn icon_button(icon: &str, name: &str, action: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::builder().icon_name(icon).tooltip_text(name).css_classes(["flat"]).build();
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button.connect_clicked(move |_| action());
    button
}

pub fn content(icon: &str, text: &str) -> adw::ButtonContent {
    adw::ButtonContent::builder().icon_name(icon).label(text).build()
}

pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(child).build()
}

pub fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() { list.remove(&child); }
}

pub fn margins(widget: &impl IsA<gtk::Widget>, size: i32) {
    widget.set_margin_top(size);
    widget.set_margin_bottom(size);
    widget.set_margin_start(size);
    widget.set_margin_end(size);
}

/// Shows an error text or hides its place.
pub fn set_or_hide(label: &gtk::Label, text: &str) {
    label.set_label(text);
    label.set_visible(!text.is_empty());
}

pub fn percent(fraction: f64) -> String { format!("{:.0} %", fraction * 100.0) }

/// A dialog with a title bar around its contents.
pub fn dialog(title: &str, width: i32, child: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(child));
    adw::Dialog::builder().title(title).content_width(width).child(&view).build()
}
