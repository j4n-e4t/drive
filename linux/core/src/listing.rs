use crate::dav::{Entry, NANOS, valid_name};
use crate::error::{Error, Result};
use percent_encoding::percent_decode_str;
use roxmltree::{Document, Node};
use std::collections::HashSet;
use url::Url;

const DAV: &str = "DAV:";
const OWNCLOUD: &str = "http://owncloud.org/ns";

fn child<'a>(node: Node<'a, 'a>, key: &str, uri: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|child| child.has_tag_name((uri, key)))
}

fn text(node: Node) -> String {
    node.descendants().filter(Node::is_text).filter_map(|part| part.text()).collect()
}

/// Decoded components. An encoded slash stays inside its component, where `valid_name` rejects it.
fn components(url: &Url) -> Option<Vec<String>> {
    url.path().split('/').filter(|part| !part.is_empty())
        .map(|part| percent_decode_str(part).decode_utf8().ok().map(|name| name.into_owned()))
        .collect()
}

/// The item at `path` first, then its children. Rejects anything incomplete, because a
/// missing row would look like a deletion.
pub fn parse(data: &[u8], url: &Url, path: &[String], parent: &str) -> Result<Vec<Entry>> {
    parse_rows(data, url, path, parent)
        .ok_or_else(|| Error::Drive("Incomplete or unexpected Nextcloud listing".into()))
}

fn parse_rows(data: &[u8], url: &Url, path: &[String], parent: &str) -> Option<Vec<Entry>> {
    let xml = std::str::from_utf8(data).ok()?;
    // roxmltree rejects document types, and with them entities.
    let document = Document::parse(xml).ok()?;
    let root = document.root_element();
    if !root.has_tag_name((DAV, "multistatus")) { return None; }
    let base = components(url)?;
    let mut entries = Vec::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for response in root.children().filter(|node| node.has_tag_name((DAV, "response"))) {
        let location = components(&url.join(text(child(response, "href", DAV)?).trim()).ok()?)?;
        let suffix = location.strip_prefix(base.as_slice())?;
        if suffix.len() > 1 || !suffix.iter().all(|name| valid_name(name)) || !names.insert(suffix.to_vec()) { return None; }
        let props: Vec<_> = response.children().filter(|node| node.has_tag_name((DAV, "propstat")))
            .filter(|node| child(*node, "status", DAV).is_some_and(|status| text(status).split(' ').nth(1) == Some("200")))
            .filter_map(|node| child(node, "prop", DAV)).collect();
        let find = |key: &str, uri: &str| props.iter().find_map(|prop| child(*prop, key, uri));

        let id = text(find("fileid", OWNCLOUD)?);
        id.parse::<u64>().ok()?;
        if !ids.insert(id.clone()) { return None; }
        let etag = text(find("getetag", DAV)?);
        let inner = etag.strip_prefix('"')?.strip_suffix('"')?;
        if inner.is_empty() || inner.contains(['"', '\n', '\r']) { return None; }
        let folder = child(find("resourcetype", DAV)?, "collection", DAV).is_some();
        let size = find("getcontentlength", DAV).and_then(|node| text(node).parse::<u64>().ok());
        if !folder && size.is_none() { return None; }
        let modified = find("getlastmodified", DAV)
            .and_then(|node| chrono::DateTime::parse_from_rfc2822(&text(node)).ok())
            .map(|date| date.timestamp() * NANOS);
        let full = [path, suffix].concat();
        entries.push(Entry {
            id: if full.is_empty() { Entry::ROOT.into() } else { id },
            parent: parent.into(), path: full, folder, etag, size, modified, pinned: false,
        });
    }
    let index = entries.iter().position(|entry| entry.path == path)?;
    let item = entries.remove(index);
    for entry in &mut entries { entry.parent = item.id.clone(); }
    entries.insert(0, item);
    Some(entries)
}
