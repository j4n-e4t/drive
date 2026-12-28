use std::path::Path;
use std::process::Command;

/// Puts the icons into the program.
fn main() {
    let icons = Path::new("icons/scalable/actions");
    let mut names: Vec<String> = std::fs::read_dir(icons).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let files: String = names.iter().map(|name| format!("<file>scalable/actions/{name}</file>")).collect();
    let files = files + "<file>scalable/apps/com.julianeckert.drive.svg</file>";
    let output = std::env::var("OUT_DIR").unwrap();
    let list = format!("{output}/icons.gresource.xml");
    std::fs::write(&list, format!(r#"<gresources><gresource prefix="/com/julianeckert/drive/icons">{files}</gresource></gresources>"#)).unwrap();
    let status = Command::new("glib-compile-resources").args(["--sourcedir=icons", "--sourcedir=../data/icons", &format!("--target={output}/icons.gresource"), &list])
        .status().expect("glib-compile-resources is part of the GLib development files");
    assert!(status.success());
    println!("cargo::rerun-if-changed=icons");
    println!("cargo::rerun-if-changed=../data/icons");
}
