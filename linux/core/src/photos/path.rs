//! Builds remote paths that depend only on the asset itself, so an interrupted
//! upload is retried at the same location instead of creating a duplicate.
//!
//! ```text
//! Pictures/2024/06/IMG_1234_a1b2c3d4e5f6.HEIC
//! ```
//!
//! The hash of the asset ID keeps apart the many different photos that share a
//! camera filename. Files of one asset share the hash, so the two halves of a
//! Live Photo stay next to each other.

use super::year_month;
use crate::dav::Time;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

pub fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }

pub fn hash(asset: &str) -> String { hex(&Sha256::digest(asset.as_bytes())[..6]) }

/// The hash of the asset that a file in the backup belongs to.
pub fn hash_in_path(path: &str) -> Option<&str> {
    let name = &path[path.rfind('/').map_or(0, |slash| slash + 1)..];
    let stem = name.rfind('.').map_or(name, |dot| &name[..dot]);
    let stem = match stem.rsplit_once('-') {
        Some((start, copy)) if !copy.is_empty() && copy.bytes().all(|byte| byte.is_ascii_digit()) => start,
        _ => stem,
    };
    let (_, hash) = stem.rsplit_once('_')?;
    (hash.len() == 12 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))).then_some(hash)
}

/// Returns one path per filename, in the same order.
pub fn paths<S: AsRef<str>>(folder: &str, asset: &str, created: Option<Time>, filenames: &[S]) -> Vec<String> {
    let hash = hash(asset);
    let mut directory: Vec<String> = folder.split('/').filter(|part| !part.is_empty()).map(String::from).collect();
    match created.map(year_month) {
        Some((year, month)) => directory.extend([format!("{year:04}"), format!("{month:02}")]),
        None => directory.push("Undated".into()),
    }
    let directory = directory.join("/");

    let mut used = HashSet::new();
    filenames.iter().map(|filename| {
        let (stem, ext) = split(&sanitize(filename.as_ref()));
        let mut name = format!("{stem}_{hash}{ext}");
        let mut copy = 2;
        while !used.insert(name.to_lowercase()) {
            name = format!("{stem}_{hash}-{copy}{ext}");
            copy += 1;
        }
        format!("{directory}/{name}")
    }).collect()
}

/// Replaces characters that Nextcloud or common sync clients reject.
fn sanitize(filename: &str) -> String {
    let forbidden = |c: char| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
        // Invisible format characters.
        | '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fffd}');
    let text: String = filename.nfc().map(|c| if forbidden(c) { '_' } else { c }).collect();
    text.trim_matches(['.', ' ']).into()
}

/// The stem and the extension with its dot.
pub fn split(filename: &str) -> (String, String) {
    let (stem, ext) = match filename.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < filename.len() && !filename[dot..].contains(' ') => filename.split_at(dot),
        _ => (filename, ""),
    };
    let mut stem = stem.to_string();
    // Nextcloud limits names to 250 bytes; leave room for hash and extension.
    while stem.len() > 180 { stem.pop(); }
    (if stem.is_empty() { "Untitled".into() } else { stem }, ext.into())
}
