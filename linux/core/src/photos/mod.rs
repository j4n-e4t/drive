//! One-way backup of the pictures folder.

pub mod backup;
pub mod engine;
pub mod history;
pub mod index;
pub mod jpeg;
pub mod library;
pub mod path;
pub mod rebuild;
mod remote;

use crate::dav::{NANOS, Time};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

/// The year and month in UTC, so that travelling does not move a photo to another month.
pub fn year_month(date: Time) -> (i32, u32) {
    let date = DateTime::<Utc>::from_timestamp(date.div_euclid(NANOS), 0).unwrap_or_default();
    (date.year(), date.month())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Media { #[default] All, Photos, Videos }

impl Media {
    pub const ALL: [(Self, &str); 3] = [(Self::All, "All"), (Self::Photos, "Photos"), (Self::Videos, "Videos")];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoFilter {
    /// Folders inside the pictures folder, each with everything below it.
    pub albums: BTreeSet<String>,
    pub years: BTreeSet<i32>,
    pub months: BTreeSet<u32>,
    pub media: Media,
    pub favorites_only: bool,
    pub include_hidden: bool,
}

impl Default for PhotoFilter {
    fn default() -> Self {
        Self {
            albums: BTreeSet::new(), years: BTreeSet::new(), months: BTreeSet::new(),
            media: Media::All, favorites_only: false, include_hidden: true,
        }
    }
}

impl PhotoFilter {
    pub fn matches(&self, date: Option<Time>, video: bool, favorite: bool, hidden: bool) -> bool {
        let media = match self.media { Media::All => true, Media::Photos => !video, Media::Videos => video };
        if (hidden && !self.include_hidden) || (self.favorites_only && !favorite) || !media { return false; }
        if self.years.is_empty() && self.months.is_empty() { return true; }
        let Some(date) = date else { return false };
        let (year, month) = year_month(date);
        (self.years.is_empty() || self.years.contains(&year)) && (self.months.is_empty() || self.months.contains(&month))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoCounts { pub total: usize, pub synced: usize }

impl PhotoCounts {
    pub fn new(ids: &[String], indexed: &HashSet<String>) -> Self {
        Self { total: ids.len(), synced: ids.iter().filter(|id| indexed.contains(*id)).count() }
    }
    pub fn remaining(&self) -> usize { self.total.saturating_sub(self.synced) }
    pub fn fraction(&self) -> f64 { if self.total == 0 { 0.0 } else { self.synced as f64 / self.total as f64 } }
}
