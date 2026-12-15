//! `history` and `historyClear` records (design 5.6, 5.7, 6.5 and sync-protocol 3.8, 3.9, 4), wire-compatible with the iOS and Android clients.
//!
//! `history`: `{"page": pageKey, "url": {v, t}, "title": {v, t}, "slots": {"<device id>": {"count", "visits": [ms, ...10], "first", "t"}}, "deleted": "<HLC>"}`,
//! id `hi.<HMAC(idKey, "history|" + pageKey)>`. `historyClear`: `{"id", "pages"?, "from"?, "to", "at", "device"}`, id `hc.<uuid>`.
//!
//! This Mac writes only its own slot, and the slot is a plain function of Chrome's own visits (`getVisits` with `localOnly`: no visit another device made,
//! no visit of an agent window): its count is the number of those visits in the 90 days, `visits` the latest ten, `first` the earliest. Because it is
//! derived and not accumulated, any number of rounds over the same Chrome history write the same slot (no double counting), and a page Chrome no longer
//! shows is never emptied for being absent: only a clear or the 90-day limit takes visits out of a slot.
//!
//! Other devices' slots are never rewritten. Clears and the 90-day limit only mask them in the view (`shown`) that is put into Chrome as synced visits
//! (`addSyncedPages`, never uploaded again). A received clear is also applied to Chrome once (`deleteVisits`, synced visits included): exactly the visits
//! in its range and of the pages it names go, the redirect chains they belong to are not followed, a visit outside is kept. A deletion the user makes in
//! Chrome becomes a clear (`ClearSpec`) that names no more than Chrome deleted: a page is named only by its exact address without a fragment, and
//! only while no other variant of it still has visits in the range (the phones key a page without its fragment, so a clear of it would take the
//! variants too); where that cannot be said exactly no page clear is published, and the phones keep the page (deleting less is the safe side).
//! "Still has visits" counts every stored visit of the page key in the range (`Scope::Every`: redirect parents and hidden visits too), except the
//! visits this Mac itself put in a moment ago (`Inserted`).
use super::bookmark::{Cell, page_key, web_address};
use super::password::digest;
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use tabripple_core::sync_cdp::{HistoryDeletion, SyncedPage, VisitedPage, Visits};

pub(super) const KIND: &str = "history";
pub(super) const PREFIX: &str = "hi.";
pub(super) const CLEAR_KIND: &str = "historyClear";
pub(super) const CLEAR_PREFIX: &str = "hc.";

/// History is shared for the last 90 days only.
pub const WINDOW_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// Visit times a slot lists (`HistoryEntry.recentVisitLimit` on iOS).
pub const VISITS_PER_SLOT: usize = 10;
/// A slot's count is held to this (the other platforms clamp what they read to it).
pub const MAX_COUNT: i64 = 1_000_000;
/// New records are not made past this many (the phones stop at the same number).
pub const MAX_RECORDS: usize = 50_000;
/// This client sends addresses up to this long (it accepts up to 32 KB); a longer page stays out of the records.
pub const MAX_URL_SENT: usize = 8 * 1024;
const MAX_URL_RECEIVED: usize = 32 * 1024;
const MAX_TITLE_RECEIVED: usize = 16 * 1024;
const MAX_SLOTS: usize = 64;
const MAX_NODE: usize = 64;
const MAX_PAGES_RECEIVED: usize = 10_000;
/// A clear this client makes names at most this many pages (iOS cuts at the same number), and at most this many bytes of them: the record must fit an
/// envelope (64 KB) however long the addresses are.
const PAGES_PER_CLEAR: usize = 100;
const PAGE_BYTES_PER_CLEAR: usize = 32 * 1024;
/// A round writes at most this many history records and puts at most this many pages into Chrome; the next round goes on.
pub const MAX_STAGE: usize = 3_000;
pub const MAX_PROJECT: usize = 1_000;
/// A merged record is dropped when it would not fit an envelope (64 KB) with room to spare.
const MAX_MERGED_BYTES: usize = 56 * 1024;

/// One device's visits of a page (times and counts only; no address or title).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub count: i64,
    pub visits: Vec<i64>,
    /// Written as `null` when unknown (as Android does; iOS reads it as absent): an omitted key would be put back from the stored copy as a "field this
    /// client does not know".
    #[serde(default)]
    pub first: Option<i64>,
    pub t: String,
}

impl Slot {
    fn empty(t: &str) -> Self { Self { count: 0, visits: vec![], first: None, t: t.into() } }
    fn clamped(&self) -> i64 { self.count.clamp(0, MAX_COUNT) }
    /// The slot without its clock: two slots with the same content are the same slot.
    fn same(&self, other: &Self) -> bool { self.clamped() == other.clamped() && self.visits == other.visits && self.first == other.first }

    /// The slot without the visits in `[start, end]` (`HistorySlot.clearing` of iOS): when the listed visits all go but the first visit is outside the
    /// range, older unlisted visits exist and the slot keeps the first visit with the count of the unlisted ones.
    fn clearing(&self, start: Option<i64>, end: i64, t: &str) -> Slot {
        let in_range = |v: i64| v >= start.unwrap_or(i64::MIN) && v <= end;
        let kept: Vec<i64> = self.visits.iter().copied().filter(|v| !in_range(*v)).collect();
        let first_cleared = self.first.is_some_and(in_range);
        if kept.len() == self.visits.len() && !first_cleared { return self.clone() }
        let unsampled = (self.clamped() - self.visits.len() as i64).max(0);
        if kept.is_empty() {
            return match self.first {
                Some(first) if unsampled > 0 && !in_range(first) => Slot { count: unsampled, visits: vec![first], first: self.first, t: t.into() },
                _ => Slot::empty(t),
            };
        }
        let dropped = (self.visits.len() - kept.len()) as i64;
        let reset = start.is_none() || first_cleared;
        Slot {
            count: if reset { kept.len() as i64 } else { (kept.len() as i64).max(self.clamped() - dropped) },
            first: if reset { kept.iter().min().copied() } else { self.first },
            visits: kept,
            t: t.into(),
        }
    }
}

/// The encrypted `rec` of a `history` record. Field names and JSON shapes are the iOS and Android ones exactly.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub page: String,
    pub url: Cell<String>,
    pub title: Cell<String>,
    pub slots: BTreeMap<String, Slot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
}

impl fmt::Debug for HistoryRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "HistoryRecord(<redacted>)") }
}

impl HistoryRecord {
    fn timestamps(&self) -> impl Iterator<Item = &str> {
        [self.url.t.as_str(), self.title.t.as_str()].into_iter().chain(self.deleted.as_deref()).chain(self.slots.values().map(|s| s.t.as_str()))
    }
    fn latest(&self) -> &str { self.timestamps().max().unwrap_or("") }

    /// Which visit the shared address and title describe, before masking any device's slot.
    fn latest_visit(&self) -> Option<i64> {
        self.slots.values().filter(|s| s.count > 0).flat_map(|s| s.visits.iter().copied().chain(s.first)).max()
    }

    fn redact_metadata(&mut self, at: &str) -> bool {
        if !self.url.v.contains('#') && self.title.v.is_empty() { return false }
        strip_metadata(&mut self.url.v, &mut self.title.v);
        // Only the matching clear and the cells it replaces matter, not a later scan or slot cleanup.
        // A staged cell wins ties against the stored copy in `merged`.
        if self.url.t.as_str() < at { self.url.t = at.into(); }
        if self.title.t.as_str() < at { self.title.t = at.into(); }
        true
    }

    /// A tombstone loses to a slot with visits written after it (iOS `SyncRecordDocument.deleted`).
    pub fn is_dead(&self) -> bool {
        self.deleted.as_deref().is_some_and(|d| !self.slots.values().any(|s| s.count > 0 && s.t.as_str() > d))
    }

    /// Per device the slot with the later clock, url and title the later clock (`HistoryRecord.merged` of the other platforms), the tombstone the later
    /// one: a tombstone only counts while no slot with visits is newer than it (`is_dead`), so keeping the later one never hides a newer visit.
    fn merged(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.deleted = self.deleted.clone().max(other.deleted.clone());
        if other.url.t > out.url.t { out.url = other.url.clone(); }
        if other.title.t > out.title.t { out.title = other.title.clone(); }
        for (device, slot) in &other.slots {
            if out.slots.get(device).is_some_and(|mine| mine.t >= slot.t) { continue }
            out.slots.insert(device.clone(), slot.clone());
        }
        out
    }
}

/// The encrypted `rec` of a `historyClear` record.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ClearRecord {
    /// The phones fill a missing id in from the envelope's.
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<i64>,
    pub to: i64,
    pub at: String,
    #[serde(default)]
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
}

impl fmt::Debug for ClearRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "ClearRecord(<redacted>)") }
}

impl ClearRecord {
    fn covers(&self, page: &str) -> bool { self.pages.as_ref().is_none_or(|p| p.iter().any(|k| k == page)) }
    fn masks(&self, page: &str, time: i64) -> bool { time >= self.from.unwrap_or(i64::MIN) && time <= self.to && self.covers(page) }
}

fn document(rec: impl Serialize) -> Value { json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec}) }
fn writable(doc: &Value) -> bool { doc["writeMin"].as_u64().is_some_and(|n| n <= 2) }

fn clock_ok(t: &str, now: i64) -> bool { t.splitn(3, '-').nth(2).is_some_and(|node| session::clock(t, node, now)) }

/// Accepts the `history` envelopes this client can read: the id is the page's keyed id, the page and address are web addresses, sizes and clocks are right.
pub(super) fn valid(id_key: &[u8; 32], id: &str, doc: &Value) -> bool {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Ok(r) = HistoryRecord::deserialize(&doc["rec"]) else { return false };
    let now = now().unwrap_or(0);
    web_address(&r.page) && web_address(&r.url.v) && r.url.v.len() <= MAX_URL_RECEIVED && r.title.v.len() <= MAX_TITLE_RECEIVED
        && c::history_record_id(id_key, &r.page) == id
        && r.slots.len() <= MAX_SLOTS
        && r.slots.iter().all(|(device, s)| !device.is_empty() && device.len() <= MAX_NODE && s.visits.len() <= VISITS_PER_SLOT)
        && r.timestamps().all(|t| clock_ok(t, now))
}

/// Accepts the `historyClear` envelopes this client can read: `hc.<uuid>` with the same id inside, a range that makes sense, sizes and clocks.
pub(super) fn valid_clear(id: &str, doc: &Value) -> bool {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Some(uuid) = id.strip_prefix(CLEAR_PREFIX) else { return false };
    let Ok(r) = ClearRecord::deserialize(&doc["rec"]) else { return false };
    let now = now().unwrap_or(0);
    let Ok(uuid) = uuid::Uuid::parse_str(uuid) else { return false };
    (r.id.is_empty() || uuid::Uuid::parse_str(&r.id).is_ok_and(|a| a == uuid)) && r.device.len() <= MAX_NODE
        && r.from.is_none_or(|f| f <= r.to) && r.to <= now.saturating_add(86_400_000)
        && r.pages.as_ref().is_none_or(|p| p.len() <= MAX_PAGES_RECEIVED && p.iter().all(|k| k.len() <= MAX_URL_RECEIVED))
        && clock_ok(&r.at, now) && r.deleted.as_deref().is_none_or(|d| clock_ok(d, now))
}

/// Merge a staged history edit with the server's row: per device the later slot, url and title the later clock, the tombstone as the edit has it.
/// `None`: the server row already has everything, or the result would not fit an envelope.
pub(super) fn merge(next: &Value, old: &Value) -> Option<Value> {
    let (Ok(mine), Ok(theirs)) = (HistoryRecord::deserialize(&next["rec"]), HistoryRecord::deserialize(&old["rec"])) else { return None };
    if !writable(old) { return None }
    let merged = mine.merged(&theirs);
    let mut doc = old.clone();
    let Ok(mut rec) = serde_json::to_value(&merged) else { return None };
    super::keep_unknown(&mut rec, &old["rec"], &next["rec"], merged.deleted.is_some());
    let (Some(out), Value::Object(rec)) = (doc["rec"].as_object_mut(), rec) else { return None };
    out.remove("deleted");
    out.extend(rec);
    if doc["rec"] == old["rec"] || serde_json::to_vec(&doc).ok()?.len() > MAX_MERGED_BYTES { return None }
    Some(doc)
}

/// A clear never changes once made; only a tombstone can be added.
pub(super) fn merge_clear(next: &Value, old: &Value) -> Option<Value> {
    let (Ok(mine), Ok(theirs)) = (ClearRecord::deserialize(&next["rec"]), ClearRecord::deserialize(&old["rec"])) else { return None };
    if !writable(old) { return None }
    let deleted = mine.deleted.clone().max(theirs.deleted.clone());
    if deleted == theirs.deleted { return None }
    let mut doc = old.clone();
    doc["rec"]["deleted"] = json!(deleted);
    Some(doc)
}

pub(super) fn dead(doc: &Value) -> bool { HistoryRecord::deserialize(&doc["rec"]).is_ok_and(|r| r.is_dead()) }
pub(super) fn dead_clear(doc: &Value) -> bool { doc["rec"]["deleted"].is_string() }

/// What Chrome says about one page: the address and title of its latest visit, and the times of its own visits (ms, ascending), in the 90 days.
#[derive(Clone, PartialEq)]
pub struct LocalPage {
    pub key: String,
    pub url: String,
    pub title: String,
    pub times: Vec<i64>,
}

impl fmt::Debug for LocalPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "LocalPage(<redacted>)") }
}

/// Where the agent's action log says the agent worked, as a site and a time span (milliseconds). A visit read from a scan of Chrome's history (every
/// upload is one) cannot be told from the user's own unless the bridge tagged it (`SOURCE_ACTOR`), and it does that only for tabs the agent holds
/// while history is synced: the agent's visits from before the patch, or made while history sync was off after a tab's mark ran out, carry no tag.
/// So every visit of the same site inside such a span is left out, in every round (a few real visits next to the agent's are lost too: what the
/// agent browsed must never reach the phones). The log has the site (the registrable domain), not the address, so the match is by site.
#[derive(Clone)]
pub struct AgentWindows {
    by_site: BTreeMap<String, Vec<(i64, i64)>>,
    site_of: fn(&str) -> String,
}

impl Default for AgentWindows {
    fn default() -> Self { Self { by_site: BTreeMap::new(), site_of: |host| host.to_owned() } }
}

impl AgentWindows {
    /// `spans`: `(site, from, to)`. `site_of` turns a host into its site the way the log wrote it.
    pub fn new(spans: impl IntoIterator<Item = (String, i64, i64)>, site_of: fn(&str) -> String) -> Self {
        let mut by_site: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
        for (site, from, to) in spans { by_site.entry(site).or_default().push((from, to)); }
        for spans in by_site.values_mut() {
            spans.sort_unstable();
            let mut merged: Vec<(i64, i64)> = Vec::with_capacity(spans.len());
            for (from, to) in spans.drain(..) {
                match merged.last_mut() { Some(last) if from <= last.1 => last.1 = last.1.max(to), _ => merged.push((from, to)) }
            }
            *spans = merged;
        }
        Self { by_site, site_of }
    }

    pub fn is_empty(&self) -> bool { self.by_site.is_empty() }

    fn site(&self, url: &str) -> Option<String> {
        if self.is_empty() { return None }
        let host = url::Url::parse(url).ok()?.host_str()?.to_owned();
        Some((self.site_of)(&host))
    }

    fn excludes(&self, site: Option<&str>, t: i64) -> bool {
        let Some(site) = site else { return false };
        let Some(spans) = self.by_site.get(site) else { return false };
        let at = spans.partition_point(|(from, _)| *from <= t);
        at > 0 && spans[at - 1].1 >= t
    }
}

/// Groups `getVisits` pages by page key (one page can have several addresses that differ in the fragment). Pages that are not web addresses or
/// are too long, visits before `cutoff` and visits inside an agent window (`AgentWindows`) are left out.
pub fn local_pages(pages: &[VisitedPage], cutoff: i64, agent: &AgentWindows) -> Vec<LocalPage> {
    let mut by_key: BTreeMap<String, (LocalPage, i64)> = BTreeMap::new();
    for page in pages {
        if page.url.len() > MAX_URL_SENT || !web_address(&page.url) { continue }
        let site = agent.site(&page.url);
        let times: Vec<i64> = page.times.iter().map(|t| t.floor() as i64).filter(|t| *t >= cutoff && !agent.excludes(site.as_deref(), *t)).collect();
        let Some(&latest) = times.iter().max() else { continue };
        let key = page_key(&page.url);
        let entry = by_key.entry(key.clone()).or_insert_with(|| (LocalPage { key, url: page.url.clone(), title: String::new(), times: vec![] }, i64::MIN));
        if latest >= entry.1 {
            entry.1 = latest;
            entry.0.url = page.url.clone();
            entry.0.title = session::clean_text(&page.title, 256);
        }
        entry.0.times.extend(times);
    }
    by_key.into_values().map(|(mut page, _)| { page.times.sort_unstable(); page }).collect()
}

/// Reads one `getVisits` answer's pages into the running list.
pub fn append_visits(into: &mut Vec<VisitedPage>, visits: Visits) { into.extend(visits.pages); }

/// A clear to make from a deletion the user did in Chrome: `pages` is `None` for every page; `from` `None` for the start of time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearSpec {
    /// Chrome's deletion event, independent of the visit range and of when verification succeeds.
    #[serde(default)]
    pub at: i64,
    pub pages: Option<Vec<String>>,
    pub from: Option<i64>,
    pub to: i64,
}

/// The page key a deletion of this exact address can be named by: the address without a fragment. An address with a fragment is one variant of a
/// page, and a clear names pages by their key without the fragment (that is how the phones key them): naming it would take every other variant
/// too, so no page is named for it.
fn exact_page_key(url: &str) -> Option<String> {
    if url.len() > MAX_URL_SENT || !web_address(url) { return None }
    let parsed = url::Url::parse(url).ok()?;
    parsed.fragment().is_none().then(|| page_key(url))
}

/// The clears a Chrome deletion stands for. Nothing for a deletion this app made itself (`echo`), for Chrome's own expiry of old visits, or for
/// one that names nothing. A range that has no end, or ends after the deletion happened, ends at `at`: later visits are not touched. A page is
/// named only by an address without a fragment (`exact_page_key`); `clears_from` goes on to drop the pages that other variants still have visits of.
pub fn clears_for(d: &HistoryDeletion) -> Vec<ClearSpec> {
    if d.echo || d.expired { return vec![] }
    let at = d.at.max(0.0).floor() as i64;
    let chunks = |urls: &[String], from: Option<i64>, to: i64| -> Vec<ClearSpec> {
        let keys: BTreeSet<String> = urls.iter().filter_map(|u| exact_page_key(u)).collect();
        let mut specs: Vec<ClearSpec> = Vec::new();
        let (mut group, mut bytes): (Vec<String>, usize) = (vec![], 0);
        for key in keys {
            if !group.is_empty() && (group.len() == PAGES_PER_CLEAR || bytes + key.len() > PAGE_BYTES_PER_CLEAR) {
                specs.push(ClearSpec { at, pages: Some(std::mem::take(&mut group)), from, to });
                bytes = 0;
            }
            bytes += key.len();
            group.push(key);
        }
        if !group.is_empty() { specs.push(ClearSpec { at, pages: Some(group), from, to }); }
        specs
    };
    if d.all_history { return vec![ClearSpec { at, pages: None, from: None, to: at }] }
    if d.rangeless { return chunks(&d.urls, None, at) }
    let from = (d.begin > 0.0).then(|| d.begin.floor() as i64);
    // Chrome's end is exclusive and a clear's is inclusive; a microsecond is the smallest range, and a visit of that millisecond is in it.
    let to = if d.end <= 0.0 || d.end >= at as f64 { at } else { (d.end - 0.001).floor() as i64 };
    if from.is_some_and(|f| f > to) { return vec![] }
    if d.restricted { chunks(&d.restrict_urls, from, to) } else { vec![ClearSpec { at, pages: None, from, to }] }
}

/// Visits this Mac itself put into Chrome a moment ago, as (page key, millisecond): a deletion that landed while the write went in must not take the copy
/// the write made for a visit of the page the user left (`clears_from`).
pub type Inserted = BTreeSet<(String, i64)>;

/// The clears to make from a deletion the user did in Chrome (`clears_for`), without a page that is not exactly what Chrome deleted: a page is dropped
/// when Chrome still has a visit of it inside the range (another address of the same page, a synced visit of another device under another address, a
/// redirect parent or a hidden visit that no history page shows: the deletion named one address, a clear of the page would take those too). Every stored
/// visit counts (`Scope::Every`) except the ones in `inserted`. When Chrome cannot be asked, no page is named.
pub async fn clears_from(chrome: &impl HistoryChrome, d: &HistoryDeletion, now: i64, inserted: &Inserted) -> Vec<ClearSpec> {
    verified_clears(chrome, clears_for(d), now, inserted).await.unwrap_or_default()
}

async fn verified_clears(chrome: &impl HistoryChrome, mut specs: Vec<ClearSpec>, now: i64, inserted: &Inserted) -> Result<Vec<ClearSpec>> {
    let named: BTreeSet<&String> = specs.iter().flat_map(|s| s.pages.iter().flatten()).collect();
    if named.is_empty() { return Ok(specs) }
    let from = specs.iter().map(|s| s.from.unwrap_or(i64::MIN)).min().unwrap_or(i64::MIN).max(now.saturating_sub(WINDOW_MS));
    let to = specs.iter().map(|s| s.to).max().unwrap_or(0);
    let remaining = read_visits(chrome, from, Some(to.saturating_add(1)), Scope::Every).await?;
    let mut times_of: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for page in &remaining {
        let key = page_key(&page.url);
        if !named.contains(&key) { continue }
        let left = page.times.iter().map(|t| t.floor() as i64).filter(|ms| !inserted.contains(&(key.clone(), *ms)));
        times_of.entry(key.clone()).or_default().extend(left);
    }
    for spec in &mut specs {
        let Some(pages) = spec.pages.as_mut() else { continue };
        pages.retain(|page| !times_of.get(page).is_some_and(|times| times.iter().any(|t| *t >= spec.from.unwrap_or(i64::MIN) && *t <= spec.to)));
    }
    specs.retain(|s| s.pages.as_ref().is_none_or(|p| !p.is_empty()));
    Ok(specs)
}

/// Only held in the sealed account shadow until Chrome can verify the original page bounds.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingDeletion {
    specs: Vec<ClearSpec>,
    inserted: Inserted,
    late: bool,
}

impl PendingDeletion {
    fn new(specs: Vec<ClearSpec>, inserted: &Inserted, late: bool) -> Self {
        let named: BTreeSet<_> = specs.iter().flat_map(|s| s.pages.iter().flatten()).collect();
        let inserted = inserted.iter().filter(|(key, _)| named.contains(key)).cloned().collect();
        Self { specs, inserted, late }
    }
}

/// A received clear to put into Chrome: delete the visits in `[from, to]` (all pages, or the pages named).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearOp {
    pub id: String,
    pub from: Option<i64>,
    pub to: i64,
    pub pages: Option<Vec<String>>,
    /// A clear made while this Mac had history sync off: it takes the synced visits this Mac projected, not this Mac's own history.
    pub synced_only: bool,
}

impl ClearOp {
    /// The `deleteVisits` bounds: Chrome's end is exclusive, so one millisecond past the last one the clear names.
    pub fn bounds(&self) -> (Option<f64>, f64) { (self.from.map(|f| f as f64), self.to.saturating_add(1) as f64) }
}

/// The visits of the other devices to put into Chrome for one page.
#[derive(Clone, PartialEq)]
pub struct Projection {
    pub key: String,
    pub record: String,
    /// The page key of the record (what a clear names).
    pub page: String,
    pub url: String,
    pub title: String,
    pub device: String,
    pub times: Vec<i64>,
    pub digest: String,
    /// The newest visit across all slots, for clears heard between planning and the Chrome write.
    metadata_visit: Option<i64>,
}

fn strip_metadata(url: &mut String, title: &mut String) {
    if let Some(i) = url.find('#') { url.truncate(i); }
    title.clear();
}

impl fmt::Debug for Projection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "Projection(<redacted>)") }
}

/// Clear ids and slot digests, plus exact page keys only while a deletion awaits verification. Sealed in the data vault.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryShadow {
    /// Whether the first round (the merge of this Mac's history with the account's) is over: the clears that existed before it were made before
    /// this Mac joined, and are not put into Chrome (they still hide what they cover from the records and from Chrome's projection).
    #[serde(default)]
    pub merged: bool,
    /// Received clears already put into Chrome.
    #[serde(default)]
    pub applied: BTreeSet<String>,
    /// Per record and device (a short digest of both), a short digest of the slot's visits as last put into Chrome. The address is not part of it:
    /// a page whose fragment changed is not put in a second time.
    #[serde(default)]
    pub projected: BTreeMap<String, String>,
    /// The times this Mac had history sync off (milliseconds), kept after it is turned on again: a clear that was made (by its own creation stamp) while
    /// the Mac was off may reach it long after, and then takes the synced visits it projected, never its own history (`ClearOp::synced_only`). The
    /// shadow itself is kept while it is off: a Mac that joined before is not a new one when it is turned on again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<OffSpan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingDeletion>,
}

/// A time this Mac had history sync off: from when, and until when (`None` while it is still off).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffSpan {
    pub from: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<i64>,
}

impl OffSpan {
    fn holds(&self, t: i64) -> bool { t >= self.from && self.to.is_none_or(|to| t <= to) }
}

/// The off times kept at most; past it the oldest two become one wider one (a wider one takes more clears for the pause's: the safe side).
const MAX_OFF_SPANS: usize = 32;

impl fmt::Debug for HistoryShadow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "HistoryShadow(merged {}, {} clears, {} slots, {} off)", self.merged, self.applied.len(), self.projected.len(), self.off.len()) }
}

impl HistoryShadow {
    /// This Mac turns history sync off: what it knows stays, and the time is kept (`off`).
    pub fn paused(mut self, now: i64) -> Self {
        if self.merged && self.off.last().is_none_or(|span| span.to.is_some()) { self.off.push(OffSpan { from: now, to: None }); }
        self
    }

    /// A round runs, so history sync is on: a pause that was open ends now. A clear created after it was not made while this Mac was off. Pauses
    /// whose clears are long out of the 90 days are forgotten.
    fn resumed(&mut self, now: i64) {
        if let Some(open) = self.off.last_mut().filter(|span| span.to.is_none()) { open.to = Some(now.max(open.from)); }
        // A clear made at `t` reaches at most a day past it, so one made before `now - window - 2 days` is out of the window with its range.
        let forget = now.saturating_sub(WINDOW_MS + 2 * 86_400_000);
        self.off.retain(|span| span.to.is_none_or(|to| to >= forget));
        while self.off.len() > MAX_OFF_SPANS {
            let oldest = self.off.remove(0);
            self.off[0].from = oldest.from;
        }
    }

    /// Whether a clear created at `at_ms` (the milliseconds of its own stamp) was made while this Mac had history sync off.
    fn off_at(&self, at_ms: i64) -> bool { self.off.iter().any(|span| span.holds(at_ms)) }
}

fn short(s: &str) -> String { digest(s)[..16].to_owned() }

/// What a round decided: the records staged for upload, what to put into Chrome, and which clears are due in Chrome.
#[derive(Debug, Default)]
pub struct HistoryPlan {
    pub staged: usize,
    pub projections: Vec<Projection>,
    /// More is due than one round carries.
    pub more: bool,
    live_clears: BTreeSet<String>,
    /// Every clear the plan knew, live or not: one staged after the plan (a deletion heard while the batch ran) is not forgotten for not being in it.
    known_clears: BTreeSet<String>,
    live_projections: BTreeSet<String>,
}

impl HistoryPlan {
    /// The shadow after the round: a projection counts as done only when Chrome took it (`done[i]` for `projections[i]`), and a clear or a slot
    /// that no longer exists is forgotten.
    pub fn settle(&self, shadow: &HistoryShadow, done: &[bool]) -> HistoryShadow {
        let mut next = shadow.clone();
        for (p, ok) in self.projections.iter().zip(done) {
            if *ok { next.projected.insert(short(&format!("{}|{}", p.record, p.device)), p.digest.clone()); }
        }
        next.applied.retain(|id| self.live_clears.contains(id) || !self.known_clears.contains(id));
        next.projected.retain(|k, _| self.live_projections.contains(k));
        next
    }
}

type Rows<T> = BTreeMap<String, (T, bool)>;

impl Client {
    fn data_doc(&self, id: &str) -> Option<&Value> { self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)) }

    /// Every history record as it will be once the staged edit is sent (the edit merged into the stored row, as the server merges them: a slot
    /// that arrived after the edit was staged is in it, and so is the stored row's tombstone) with whether this client may write it.
    fn history_rows(&self) -> Rows<HistoryRecord> {
        let ids: BTreeSet<&String> = self.replica.rows.keys().chain(self.replica.data_pending.keys()).filter(|id| id.starts_with(PREFIX)).collect();
        ids.into_iter().filter_map(|id| {
            let staged = self.replica.data_pending.get(id);
            let stored = self.replica.rows.get(id).map(|r| &r.doc);
            match (staged, stored) {
                (Some(mine), Some(theirs)) => {
                    let (mine, parsed) = (HistoryRecord::deserialize(&mine["rec"]).ok()?, HistoryRecord::deserialize(&theirs["rec"]).ok()?);
                    Some((id.clone(), (mine.merged(&parsed), writable(theirs))))
                }
                (Some(doc), None) | (None, Some(doc)) => Some((id.clone(), (HistoryRecord::deserialize(&doc["rec"]).ok()?, writable(doc)))),
                (None, None) => None,
            }
        }).collect()
    }

    /// The tombstone of the stored row of a page (not a staged one).
    fn stored_tombstone(&self, id: &str) -> Option<String> {
        self.replica.rows.get(id).and_then(|r| r.doc["rec"]["deleted"].as_str()).map(str::to_owned)
    }

    /// Every clear (a staged tombstone in place of the stored row), dead ones included.
    fn clear_rows(&self) -> Rows<ClearRecord> {
        let ids: BTreeSet<&String> = self.replica.rows.keys().chain(self.replica.data_pending.keys()).filter(|id| id.starts_with(CLEAR_PREFIX)).collect();
        ids.into_iter().filter_map(|id| {
            let doc = self.data_doc(id)?;
            Some((id.clone(), (ClearRecord::deserialize(&doc["rec"]).ok()?, writable(doc))))
        }).collect()
    }

    /// A clock for this device: the round's time, and always later than `previous` (a clock of any device).
    fn stamp(&self, now: i64, previous: Option<&str>) -> String {
        let prior = previous.map_or(0, super::password::lww_ms);
        super::password::hlc(now.max(prior.saturating_add(1)), self.device_id())
    }

    fn put(&mut self, id: &str, rec: impl Serialize) {
        let mut doc = document(rec);
        let tombstone = doc["rec"]["deleted"].is_string();
        // Fields this client does not know stay as the stored copy has them (a tombstone taken back does not come back this way).
        if let Some(old) = self.data_doc(id) { extensions(&mut doc, old); }
        if !tombstone { if let Some(rec) = doc["rec"].as_object_mut() { rec.remove("deleted"); } }
        self.replica.data_pending.insert(id.into(), doc);
    }

    /// The key the record ids of history are made with (the account's id key).
    pub fn history_id_key(&self) -> Result<[u8; 32]> { self.ring()?.id_key() }

    /// The history records currently in the replica (for tests and display).
    pub fn history_records(&self) -> BTreeMap<String, HistoryRecord> { self.history_rows().into_iter().map(|(id, (r, _))| (id, r)).collect() }

    /// Stage the clears for a deletion the user made in Chrome. Returns how many were staged. The own slots are cleaned by the next round.
    /// The clears are marked as put into Chrome in `shadow`: Chrome is where the user made the deletion.
    pub fn stage_history_clears(&mut self, specs: &[ClearSpec], shadow: &mut HistoryShadow, _now: i64) -> Result<usize> {
        Ok(self.stage_clears(specs, shadow, true)?.len())
    }

    /// Stages a clear per spec and returns their record ids in order. With `mark_applied` the shadow counts each as already in Chrome; without it the
    /// caller does that once it has made sure of it (a deletion heard while a write went in: the write may have put visits into its range).
    fn stage_clears(&mut self, specs: &[ClearSpec], shadow: &mut HistoryShadow, mark_applied: bool) -> Result<Vec<String>> {
        let mut ids = Vec::with_capacity(specs.len());
        for spec in specs {
            let id = format!("{CLEAR_PREFIX}{}", uuid::Uuid::new_v4());
            // Only older sealed specs lack the event time. Their range end is the last known lower bound.
            let at = super::password::hlc(spec.at.max(spec.to), self.device_id());
            if mark_applied { shadow.applied.insert(id.clone()); }
            let rec = ClearRecord { id: id[CLEAR_PREFIX.len()..].to_owned(), pages: spec.pages.clone(), from: spec.from, to: spec.to, at, device: self.device_id().to_owned(), deleted: None };
            self.put(&id, &rec);
            ids.push(id);
        }
        Ok(ids)
    }

    /// The live clears that still reach into the 90 days, with the tombstones of those that no longer do staged.
    fn live_clears(&mut self, now: i64) -> Result<Vec<(String, ClearRecord)>> {
        let cutoff = now.saturating_sub(WINDOW_MS);
        let mut live = Vec::new();
        let mut expired = Vec::new();
        for (id, (rec, can_write)) in self.clear_rows() {
            if rec.deleted.is_some() { continue }
            if rec.to < cutoff { if can_write { expired.push((id, rec)); } } else { live.push((id, rec)); }
        }
        for (id, mut rec) in expired {
            rec.deleted = Some(self.stamp(now, Some(&rec.at)));
            self.put(&id, &rec);
        }
        Ok(live)
    }

    /// The received clears not yet put into Chrome, oldest first. The very first round of a Mac that never joined has none: what was cleared before
    /// this Mac joined is only accounted for (`HistoryShadow::merged`). A clear whose own creation stamp falls inside a time this Mac had history sync
    /// off (`HistoryShadow::off`, kept for good, however many rounds ran since and whenever the clear arrives) goes into Chrome as a clear of the
    /// synced visits it had projected only (`ClearOp::synced_only`): its own history stays (what the clears cover is still not uploaded).
    pub fn plan_history_clears(&mut self, shadow: &mut HistoryShadow, now: i64) -> Result<Vec<ClearOp>> {
        if !shadow.merged {
            // The first round: what was cleared before this Mac joined is not put into Chrome.
            let ids: Vec<String> = self.live_clears(now)?.into_iter().map(|(id, _)| id).collect();
            shadow.applied.extend(ids);
            shadow.merged = true;
            return Ok(vec![]);
        }
        // A clear that names no page at all (an empty list) covers nothing, and Chrome would refuse an empty list.
        let mut ops: Vec<ClearOp> = self.live_clears(now)?.into_iter().filter(|(id, r)| !shadow.applied.contains(id) && r.pages.as_ref().is_none_or(|p| !p.is_empty()))
            .map(|(id, r)| {
                let while_off = shadow.off_at(super::password::lww_ms(&r.at));
                ClearOp { id, from: r.from, to: r.to, pages: r.pages, synced_only: while_off }
            }).collect();
        ops.sort_by(|a, b| a.to.cmp(&b.to).then_with(|| a.id.cmp(&b.id)));
        Ok(ops)
    }

    /// Every live clear (the ones that still reach into the 90 days), for checking visits about to be put into Chrome against them.
    pub fn history_masks(&mut self, now: i64) -> Result<Masks> {
        Ok(Masks(self.live_clears(now)?.into_iter().map(|(_, r)| r).collect()))
    }

    /// Compare Chrome's own visits with the records: stage the edits of this Mac's slots (and the tombstones that follow), and list what of the other
    /// devices' visits is to be put into Chrome. `local` is the whole local read (an incomplete one must not be passed in: pages are never emptied for
    /// being absent, but a half read would stage half a picture). Called once per batch with the same read until nothing is left (`HistoryPlan::more`).
    pub fn plan_history(&mut self, id_key: &[u8; 32], local: &[LocalPage], shadow: &HistoryShadow, now: i64) -> Result<HistoryPlan> {
        let cutoff = now.saturating_sub(WINDOW_MS);
        let device = self.device_id().to_owned();
        let clears: Vec<ClearRecord> = self.live_clears(now)?.into_iter().map(|(_, r)| r).collect();
        let applicable = |page: &str| clears.iter().filter(|c| c.covers(page)).map(|c| (c.from, c.to)).collect::<Vec<_>>();
        // Up to when the latest clear that covers the page reaches (no later than now): a tombstone is dated just after it, so a visit made after the
        // clear is never hidden by it, however late this Mac got to the clear (the clock of the round is not the clock of the deletion).
        let cleared_through = |page: &str| clears.iter().filter(|c| c.covers(page)).map(|c| c.to.min(now)).max().unwrap_or(0);
        let cleared = |ranges: &[(Option<i64>, i64)], time: i64| ranges.iter().any(|(f, to)| time >= f.unwrap_or(i64::MIN) && time <= *to);
        let rows = self.history_rows();
        let by_id: BTreeMap<String, &LocalPage> = local.iter().map(|p| (c::history_record_id(id_key, &p.key), p)).collect();
        let mut live = rows.values().filter(|(r, _)| !r.is_dead()).count();

        // 1. The edits, most recent page first.
        let mut edits: Vec<(i64, String, HistoryRecord)> = Vec::new();
        let ids: BTreeSet<&String> = rows.keys().chain(by_id.keys()).collect();
        for id in ids {
            let existing = rows.get(id);
            if existing.is_some_and(|(_, can_write)| !can_write) { continue }
            let old = existing.map(|(r, _)| r);
            let page = by_id.get(id.as_str()).copied();
            let key = old.map(|r| r.page.as_str()).or(page.map(|p| p.key.as_str())).unwrap_or_default().to_owned();
            let ranges = applicable(&key);
            let own_old = old.and_then(|r| r.slots.get(&device));
            // Metadata describes the newest visit, not every fragment of the same page.
            let previous = old.and_then(HistoryRecord::latest_visit);
            let local_last = page.and_then(|p| p.times.last().copied());
            // An older range may be cleared after an unseen revisit. Bound only the metadata
            // edit by the range end; pause handling still needs the actual deletion time.
            let redact_at = previous.max(local_last).and_then(|ms| clears.iter().filter(|c| c.masks(&key, ms)).map(|c| {
                if super::password::lww_ms(&c.at) <= c.to { c.at.clone() }
                else { super::password::hlc(c.to.max(0), &c.device) }
            }).max());
            // This Mac's slot: derived from Chrome's visits when the page is there; a page Chrome does not show is only cleaned by clears and the limit.
            let t = self.stamp(now, old.map(|r| r.latest()));
            let own_new = match page {
                Some(p) => {
                    let times: Vec<i64> = p.times.iter().copied().filter(|t| *t >= cutoff && !cleared(&ranges, *t)).collect();
                    match times.last() {
                        None => own_old.map(|s| clean_slot(s, &ranges, cutoff, &t)),
                        Some(_) => Some(Slot {
                            count: (times.len() as i64).min(MAX_COUNT),
                            visits: times[times.len().saturating_sub(VISITS_PER_SLOT)..].to_vec(),
                            first: times.first().copied(),
                            t: t.clone(),
                        }),
                    }
                }
                None => own_old.map(|s| clean_slot(s, &ranges, cutoff, &t)),
            };
            let slot_changed = match (own_old, &own_new) {
                (Some(a), Some(b)) => !a.same(b),
                (None, Some(b)) => b.count > 0,
                (Some(a), None) => a.count > 0,
                (None, None) => false,
            };
            let mut rec = match old {
                Some(r) => r.clone(),
                None => {
                    let Some(p) = page.filter(|_| own_new.as_ref().is_some_and(|s| s.count > 0) && live < MAX_RECORDS) else { continue };
                    live += 1;
                    let visit = self.stamp(local_last.unwrap_or(now).min(now), None);
                    HistoryRecord { page: p.key.clone(), url: Cell { v: p.url.clone(), t: visit.clone() }, title: Cell { v: p.title.clone(), t: visit }, slots: BTreeMap::new(), deleted: None }
                }
            };
            if slot_changed {
                if let Some(slot) = own_new { rec.slots.insert(device.clone(), slot); }
                // A genuine latest visit refreshes even unchanged metadata: a concurrent clear of the
                // previous visit must lose. Cleaning an older slot must not replace a peer's newer title.
                if let (Some(p), Some(ms)) = (page, local_last) && old.is_some() && local_last > previous && redact_at.is_none() {
                    let visit = self.stamp(ms.min(now), Some(rec.url.t.as_str().max(&rec.title.t)));
                    rec.url = Cell { v: p.url.clone(), t: visit.clone() };
                    rec.title = Cell { v: p.title.clone(), t: visit };
                }
            }
            // A tombstone that is only staged (the stored row has none, or an older one) and hides visits that show: a slot of another device made
            // after the clear arrived since it was staged, and the visit is outside every clear. The staged tombstone is taken back.
            let stale_tombstone = rec.is_dead() && rec.deleted > self.stored_tombstone(id) && !shown(&rec, &ranges, cutoff).is_empty();
            if stale_tombstone { rec.deleted = self.stored_tombstone(id); }
            // A record with no slot left that has visits (after every clear and the limit) is a tombstone. A new slot is always clocked after the
            // tombstone, so a record that has visits again is alive without the marker being taken away (`is_dead`). The tombstone is dated just after
            // the latest slot it hides and the time the latest clear that covers the page reaches, not by this round: a visit another device makes after
            // the clear (and whose record has not reached this Mac yet) has a clock after it, so it is never hidden by this tombstone.
            let tomb_changed = rec.deleted.is_none() && shown(&rec, &ranges, cutoff).is_empty();
            let metadata_changed = redact_at.as_deref().is_some_and(|at| rec.redact_metadata(at));
            if !slot_changed && !tomb_changed && !stale_tombstone && !metadata_changed { continue }
            if tomb_changed {
                let hidden = rec.slots.values().filter(|s| s.count > 0).map(|s| super::password::lww_ms(&s.t)).max().unwrap_or(0);
                let floor = hidden.max(cleared_through(&key));
                rec.deleted = Some(if floor > 0 { self.stamp(floor.saturating_add(1), None) } else { t.clone() });
            }
            // A slot that was not changed keeps its own clock: only a real change moves it.
            let recency = page.and_then(|p| p.times.last().copied()).unwrap_or(0);
            edits.push((recency, id.clone(), rec));
        }
        edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let more_edits = edits.len() > MAX_STAGE;
        edits.truncate(MAX_STAGE);
        let staged = edits.len();
        for (_, id, rec) in edits { self.put(&id, &rec); }

        // 2. What of the other devices' visits Chrome is to have.
        let mut plan = HistoryPlan { staged, ..Default::default() };
        let clear_rows = self.clear_rows();
        plan.known_clears = clear_rows.keys().cloned().collect();
        plan.live_clears = clear_rows.into_iter().filter(|(_, (r, _))| r.deleted.is_none()).map(|(id, _)| id).collect();
        let mut due: Vec<Projection> = Vec::new();
        for (id, (mut rec, _)) in self.history_rows() {
            // Whether a visit shows is decided by its own time against the live clears (`shown`), never by the clocks of the slots against a
            // tombstone: a phone's visit made after a clear shows even when the page's tombstone is dated after the clock of that phone's slot.
            if !web_address(&rec.url.v) { continue }
            let ranges = applicable(&rec.page);
            // Projection cannot depend on an upload: writeMin and MAX_STAGE can both leave the original row here.
            let metadata_visit = rec.latest_visit();
            if metadata_visit.is_some_and(|ms| cleared(&ranges, ms)) { strip_metadata(&mut rec.url.v, &mut rec.title.v); }
            for (other, slot) in shown(&rec, &ranges, cutoff) {
                // A phone whose clock runs far ahead must not put visits into Chrome's future.
                let visits: Vec<i64> = slot.visits.iter().copied().filter(|t| *t <= now.saturating_add(86_400_000)).collect();
                if other == device || visits.is_empty() { continue }
                let key = short(&format!("{id}|{other}"));
                plan.live_projections.insert(key.clone());
                let title = session::clean_text(&rec.title.v, 256);
                // The visits are what was put into Chrome, not the address: the same visits under another fragment of the page are the same visits.
                let digest = short(&format!("{visits:?}"));
                if shadow.projected.get(&key) == Some(&digest) { continue }
                due.push(Projection { key, record: id.clone(), page: rec.page.clone(), url: rec.url.v.clone(), title, device: other, times: visits, digest, metadata_visit });
            }
        }
        due.sort_by(|a, b| b.times.last().cmp(&a.times.last()).then_with(|| a.key.cmp(&b.key)));
        plan.more = more_edits || due.len() > MAX_PROJECT;
        due.truncate(MAX_PROJECT);
        plan.projections = due;
        Ok(plan)
    }
}

/// The live clears at one moment: whether a visit of a page is still allowed into Chrome.
pub struct Masks(Vec<ClearRecord>);

impl Masks {
    /// Whether no clear covers the visit of this page at this time.
    pub fn allows(&self, page: &str, time: i64) -> bool {
        !self.0.iter().any(|c| c.masks(page, time))
    }
}

/// This Mac's own slot with the clears and the 90-day limit applied (the slot of a page Chrome does not show).
fn clean_slot(slot: &Slot, ranges: &[(Option<i64>, i64)], cutoff: i64, t: &str) -> Slot {
    let mut out = slot.clone();
    for (from, to) in ranges { out = out.clearing(*from, *to, t); }
    out.clearing(None, cutoff - 1, t)
}

/// The slots a viewer sees: every clear and the limit applied, empty slots left out. The stored slots stay as they are.
fn shown(rec: &HistoryRecord, ranges: &[(Option<i64>, i64)], cutoff: i64) -> BTreeMap<String, Slot> {
    rec.slots.iter().map(|(d, s)| (d.clone(), clean_slot(s, ranges, cutoff, &s.t))).filter(|(_, s)| s.clamped() > 0).collect()
}

/// Records in the phones' shape for window-free runs against a real browser (the `test-switches` bundle) and unit tests. Not part of a release build.
#[cfg(any(test, feature = "simulator"))]
pub fn phone_record_for_tests(id_key: &[u8; 32], device: &str, url: &str, visits: &[i64], count: i64, t: &str) -> (String, Value) {
    let page = page_key(url);
    let rec = HistoryRecord {
        page: page.clone(), url: Cell { v: url.into(), t: t.into() }, title: Cell { v: "phone title".into(), t: t.into() },
        slots: [(device.to_owned(), Slot { count, visits: visits.to_vec(), first: visits.first().copied(), t: t.into() })].into(), deleted: None,
    };
    (c::history_record_id(id_key, &page), document(&rec))
}

/// A `historyClear` in the phones' shape, for the same uses.
#[cfg(any(test, feature = "simulator"))]
pub fn phone_clear_for_tests(device: &str, from: Option<i64>, to: i64, _at_ms: i64, t: &str) -> (String, Value) {
    let id = uuid::Uuid::new_v4();
    let rec = ClearRecord { id: id.to_string(), pages: None, from, to, at: t.into(), device: device.into(), deleted: None };
    (format!("{CLEAR_PREFIX}{id}"), document(&rec))
}

// ---------------------------------------------------------------------------------------------------------------------------------------------------
// One round against the browser.

/// Which of Chrome's visits a read is after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// What this Mac uploads: the visits a history page shows that this Mac made itself (not another device's, not an agent window's).
    Own,
    /// Every stored visit of a web page: the redirect parents and hidden visits no history page shows, another device's, an agent window's. For asking
    /// what is left of a page after a deletion.
    Every,
}

/// The browser side of a history round: `TabRippleSync`'s `getVisits`, `deleteVisits` and `addSyncedPages`, and the deletions the user made that it has heard.
#[allow(async_fn_in_trait)]
pub trait HistoryChrome {
    /// One batch of Chrome's visits from `begin_ms` (to `end_ms`, exclusive, when given), continuing at `after_us`.
    async fn visits(&self, begin_ms: f64, end_ms: Option<f64>, scope: Scope, after_us: Option<f64>) -> tabripple_core::error::Result<Visits>;
    /// Deletes exactly the visits in `[from_ms, to_ms)` (`from_ms` open when `None`), of the pages named when there are any, and only the synced ones
    /// when asked. Returns how many.
    async fn delete(&self, from_ms: Option<f64>, to_ms: f64, pages: Option<&[String]>, synced_only: bool) -> tabripple_core::error::Result<usize>;
    /// Puts other devices' visits of some pages into Chrome's history. One answer per page: how many visits were new, or -1 for a page Chrome refused.
    async fn add(&self, pages: &[SyncedPage]) -> tabripple_core::error::Result<Vec<i64>>;
    /// The deletions the user made in Chrome that were heard and not yet taken, without waiting.
    fn heard_deletions(&self) -> Vec<HistoryDeletion> { vec![] }
}

impl HistoryChrome for tabripple_core::cdp::SyncCdp {
    async fn visits(&self, begin_ms: f64, end_ms: Option<f64>, scope: Scope, after_us: Option<f64>) -> tabripple_core::error::Result<Visits> { self.get_visits(Some(begin_ms), end_ms, scope == Scope::Own, after_us, scope == Scope::Every).await }
    async fn delete(&self, from_ms: Option<f64>, to_ms: f64, pages: Option<&[String]>, synced_only: bool) -> tabripple_core::error::Result<usize> { self.delete_visits(from_ms, Some(to_ms), pages, synced_only).await }
    async fn add(&self, pages: &[SyncedPage]) -> tabripple_core::error::Result<Vec<i64>> { self.add_synced_pages(pages).await }
}

/// What the last history round left, sealed in the data vault.
pub const SHADOW_FILE: &str = "sync-v2-history";
/// A batch puts at most this many pages (and this many visits) into Chrome in one call.
const ADD_PAGES: usize = 100;
const ADD_VISITS: usize = 1_500;
/// A read of Chrome's visits is at most this many calls (5,000 visits each).
const READ_CALLS: usize = 200;

fn load_shadow(vault: &Vault, dir: &Path, account: &str) -> Result<HistoryShadow> {
    match vault.read(&dir.join(SHADOW_FILE), &format!("{SHADOW_FILE}/{account}")) {
        Loaded::Opened(raw) => Ok(serde_json::from_slice(&raw)?),
        Loaded::Missing => Ok(HistoryShadow::default()),
        _ => anyhow::bail!("history projection cannot be opened"),
    }
}

fn save_shadow(vault: &Vault, dir: &Path, account: &str, before: &HistoryShadow, shadow: &HistoryShadow) -> Result<()> {
    if before == shadow { return Ok(()) }
    ensure!(vault.write(&dir.join(SHADOW_FILE), &format!("{SHADOW_FILE}/{account}"), &serde_json::to_vec(shadow)?)?, "history projection was not saved");
    Ok(())
}

/// Turns history sync off for this account: the shadow is kept (a Mac that joined is not a new one when it is turned on again) with the time.
pub fn pause(vault: &Vault, dir: &Path, account: &str, now: i64) -> Result<()> {
    let before = load_shadow(vault, dir, account)?;
    save_shadow(vault, dir, account, &before, &before.clone().paused(now))
}

/// The switch, not the next successful network round, ends an open pause.
pub fn resume(vault: &Vault, dir: &Path, account: &str, now: i64) -> Result<()> {
    let before = load_shadow(vault, dir, account)?;
    let mut shadow = before.clone();
    shadow.resumed(now);
    save_shadow(vault, dir, account, &before, &shadow)
}

/// The worker stages verified clears immediately, even offline. Keep unverified page keys
/// separately so a failed browser read cannot drop them or block unrelated types.
pub async fn prepare_deletions(chrome: &impl HistoryChrome, heard: &[HistoryDeletion], vault: &Vault, dir: &Path, account: &str, now: i64) -> Result<Vec<ClearSpec>> {
    let (pages, mut ready): (Vec<_>, Vec<_>) = heard.iter().flat_map(clears_for).partition(|s| s.pages.is_some());
    let inserted = Inserted::new();
    match verified_clears(chrome, pages.clone(), now, &inserted).await {
        Ok(checked) => ready.extend(checked),
        Err(_) => {
            let before = load_shadow(vault, dir, account)?;
            let mut shadow = before.clone();
            shadow.pending.push(PendingDeletion::new(pages, &inserted, false));
            save_shadow(vault, dir, account, &before, &shadow)?;
        }
    }
    Ok(ready)
}

/// Reads Chrome's visits in `[begin_ms, end_ms)` (to the end of the history when `None`). An error anywhere fails the whole read.
async fn read_visits(chrome: &impl HistoryChrome, begin_ms: i64, end_ms: Option<i64>, scope: Scope) -> Result<Vec<VisitedPage>> {
    let mut pages = Vec::new();
    let mut after = None;
    for _ in 0..READ_CALLS {
        let batch = chrome.visits(begin_ms as f64, end_ms.map(|e| e as f64), scope, after).await.map_err(|e| anyhow::anyhow!("reading Chrome's visits failed: {}", short_error(&e)))?;
        let next = batch.next_us;
        append_visits(&mut pages, batch);
        match next { Some(n) => after = Some(n), None => return Ok(pages) }
    }
    anyhow::bail!("Chrome's history is longer than one round reads")
}

/// Reads all of Chrome's own visits of the 90 days (the ones this Mac uploads). An error anywhere fails the whole read (nothing is staged from half a picture).
pub async fn read_local(chrome: &impl HistoryChrome, now: i64, agent: &AgentWindows) -> Result<Vec<LocalPage>> {
    let cutoff = now.saturating_sub(WINDOW_MS);
    let pages = read_visits(chrome, cutoff, None, Scope::Own).await?;
    Ok(local_pages(&pages, cutoff, agent))
}

/// A browser error without values (the message of a protocol error names no address).
fn short_error(e: &tabripple_core::error::Error) -> &'static str {
    match e { tabripple_core::error::Error::Protocol { .. } => "protocol error", _ => "connection error" }
}

/// What `absorb_deletions` took.
#[derive(Debug, Default)]
pub struct Absorbed {
    /// The clears staged, each with the id of its record.
    pub staged: Vec<(String, ClearSpec)>,
    /// A deletion the user made was heard, whether or not it makes a clear (an address with a fragment makes none): a read of Chrome's visits kept from
    /// before it still has the visits the user deleted.
    pub user_deleted: bool,
}

/// Takes the deletions the user made that the browser has reported, stages them as clears at once (and makes them safe on disk: a crash right after
/// cannot lose the user's deletion), and returns the clears. The shadow counts them as already in Chrome: the user did it there. Not when
/// `confirm_later`: a deletion heard while a write into Chrome went in may have had its range filled by that write, and the caller marks the clear
/// done only once it has removed what the write put there. `inserted`: the visits that write put in (`clears_from`).
pub async fn absorb_deletions(client: &mut Client, chrome: &impl HistoryChrome, vault: &Vault, dir: &Path, replica: &Path, shadow: &mut HistoryShadow, now: i64, inserted: &Inserted, confirm_later: bool) -> Result<Absorbed> {
    // Retry before draining more events. A failed retry leaves the sealed batch intact.
    let retrying = !shadow.pending.is_empty();
    let mut specs = Vec::new();
    for pending in &shadow.pending {
        let checked = verified_clears(chrome, pending.specs.clone(), now, &pending.inserted).await?;
        if pending.late {
            for spec in &checked {
                chrome.delete(spec.from.map(|f| f as f64), spec.to.saturating_add(1) as f64, spec.pages.as_deref(), true).await?;
            }
        }
        specs.extend(checked);
    }
    let heard = chrome.heard_deletions();
    let mut out = Absorbed { user_deleted: retrying || heard.iter().any(|d| !d.echo && !d.expired), ..Default::default() };
    let fresh = heard.iter().flat_map(clears_for).collect::<Vec<_>>();
    match verified_clears(chrome, fresh.clone(), now, inserted).await {
        Ok(checked) => specs.extend(checked),
        Err(error) => {
            let before = shadow.clone();
            shadow.pending.push(PendingDeletion::new(fresh, inserted, confirm_later));
            save_shadow(vault, dir, client.account_id(), &before, shadow)?;
            return Err(error);
        }
    }
    if specs.is_empty() && !retrying { return Ok(out) }
    let ids = client.stage_clears(&specs, shadow, !confirm_later)?;
    client.checkpoint(vault, replica)?;
    shadow.pending.clear();
    ensure!(vault.write(&dir.join(SHADOW_FILE), &format!("{SHADOW_FILE}/{}", client.account_id()), &serde_json::to_vec(&*shadow)?)?, "history projection was not saved");
    out.staged = ids.into_iter().zip(specs).collect();
    Ok(out)
}

/// What one batch of a history round did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// How many records were staged.
    pub staged: usize,
    /// More is due than one batch carries: call again (with the same `scan`; the worker's loop gets to run in between).
    pub more: bool,
    /// A deletion the user made was heard during the batch: whoever keeps a read of Chrome's visits must read it again.
    pub heard_deletions: bool,
}

/// One batch of a history round: put the clears received since the last batch into Chrome, read Chrome's own visits (once for the whole round: `scan`
/// keeps the read for the next batch), stage this Mac's slots and tombstones, put a batch of the other devices' visits into Chrome. The shadow moves
/// only for what Chrome confirmed: a refused clear or page is tried again next time, and a broken connection stops the batch after the part that went
/// through was saved. Deletions the user makes meanwhile are taken before each write into Chrome: a visit a clear covers is not put in, and a clear that
/// came while a write went in removes what the write put into its range.
pub async fn sync_history(client: &mut Client, chrome: &impl HistoryChrome, vault: &Vault, dir: &Path, replica: &Path, id_key: &[u8; 32], now: i64, scan: &mut Option<Vec<LocalPage>>, agent: &AgentWindows) -> Result<Batch> {
    let account = client.account_id().to_owned();
    let mut shadow = load_shadow(vault, dir, &account)?;
    let first = shadow.clone();
    let mut heard = false;
    // A round runs, so history sync is on: the time it was off (if it was) is over, and is kept.
    shadow.resumed(now);
    let nothing = Inserted::new();
    // 0. What the user deleted since the last time is staged first, so nothing below goes against it.
    heard |= absorb_deletions(client, chrome, vault, dir, replica, &mut shadow, now, &nothing, false).await?.user_deleted;
    // 1. Clears received (or made here): put into Chrome, synced visits included; what lies outside their ranges stays.
    let ops = client.plan_history_clears(&mut shadow, now)?;
    let mut broken = None;
    for op in &ops {
        let to = op.to.saturating_add(1) as f64;
        match chrome.delete(op.from.map(|f| f as f64), to, op.pages.as_deref(), op.synced_only).await {
            Ok(_) => { shadow.applied.insert(op.id.clone()); }
            Err(tabripple_core::error::Error::Protocol { .. }) => tabripple_core::trace::log("sync history: Chrome did not take a clear; the next round will retry"),
            Err(e) => { broken = Some(e); break }
        }
    }
    // The clear tombstones staged above must be on disk before the shadow forgets them; the shadow of the clears that went through is saved now.
    client.checkpoint(vault, replica)?;
    save_shadow(vault, dir, &account, &first, &shadow)?;
    if let Some(e) = broken { return Err(e.into()) }
    // 2. Chrome's own visits against the records: one read for the round.
    heard |= absorb_deletions(client, chrome, vault, dir, replica, &mut shadow, now, &nothing, false).await?.user_deleted;
    let local = match scan.take().filter(|_| !heard) {
        Some(local) => local,
        None => read_local(chrome, now, agent).await?,
    };
    // A deletion heard from here on is not in `local`: the read must not be kept for the next batch, which would upload the visits it deleted.
    let mut stale = false;
    let plan = client.plan_history(id_key, &local, &shadow, now)?;
    client.checkpoint(vault, replica)?;
    // 3. Other devices' visits into Chrome, a batch of pages per call.
    let mut done = vec![false; plan.projections.len()];
    let mut start = 0;
    while start < plan.projections.len() {
        let mut end = start;
        let mut visits = 0;
        while end < plan.projections.len() && end - start < ADD_PAGES && (end == start || visits + plan.projections[end].times.len() <= ADD_VISITS) {
            visits += plan.projections[end].times.len();
            end += 1;
        }
        // What the user cleared since the plan was made is taken first, and every visit is checked against every clear: nothing a clear covers goes in.
        let before = absorb_deletions(client, chrome, vault, dir, replica, &mut shadow, now, &nothing, false).await?;
        stale |= before.user_deleted;
        heard |= before.user_deleted;
        let masks = client.history_masks(now)?;
        let mut pages = Vec::new();
        let mut at = Vec::new();
        for (k, p) in plan.projections.iter().enumerate().take(end).skip(start) {
            let times: Vec<f64> = p.times.iter().filter(|t| masks.allows(&p.page, **t)).map(|t| *t as f64).collect();
            // Nothing of it is left to put in: a clear took it, and the clear stays, so it is done.
            if times.is_empty() { done[k] = true; continue }
            let (mut url, mut title) = (p.url.clone(), p.title.clone());
            if p.metadata_visit.is_some_and(|ms| !masks.allows(&p.page, ms)) { strip_metadata(&mut url, &mut title); }
            pages.push(SyncedPage { url, title, originator: p.device.clone(), visit_times: times });
            at.push(k);
        }
        if !pages.is_empty() {
            // What the write put in for sure (every visit of a page was new): a deletion that landed meanwhile does not take these for what the user left.
            let mut inserted = Inserted::new();
            match chrome.add(&pages).await {
                Ok(added) => for (n, k) in at.iter().enumerate() {
                    done[*k] = added.get(n).is_some_and(|a| *a >= 0);
                    if added.get(n).is_some_and(|a| *a == pages[n].visit_times.len() as i64) {
                        inserted.extend(pages[n].visit_times.iter().map(|t| (page_key(&pages[n].url), *t as i64)));
                    }
                },
                Err(tabripple_core::error::Error::Protocol { .. }) => tabripple_core::trace::log("sync history: Chrome skipped a batch of pages; the next round will retry"),
                // The answer did not come, but the write may have gone in: the deletions heard meanwhile are looked at all the same (below).
                Err(e) => broken = Some(e),
            }
            // A deletion that took effect before the write went in was reported before its answer: what the write put into the range goes again. A clear
            // staged here is done once that removal is confirmed after the last write, not before; until then the next round applies it in full.
            let late = absorb_deletions(client, chrome, vault, dir, replica, &mut shadow, now, &inserted, true).await?;
            stale |= late.user_deleted;
            heard |= late.user_deleted;
            for (id, spec) in &late.staged {
                let to = spec.to.saturating_add(1) as f64;
                match chrome.delete(spec.from.map(|f| f as f64), to, spec.pages.as_deref(), true).await {
                    Ok(_) => { shadow.applied.insert(id.clone()); }
                    Err(tabripple_core::error::Error::Protocol { .. }) => tabripple_core::trace::log("sync history: Chrome did not take the removal of visits put in during a clear; the next round will retry"),
                    Err(e) => { broken.get_or_insert(e); break }
                }
            }
            if broken.is_some() { break }
        }
        start = end;
    }
    shadow = plan.settle(&shadow, &done);
    save_shadow(vault, dir, &account, &first, &shadow)?;
    if let Some(e) = broken { return Err(e.into()) }
    // More is due than a batch carries and this batch went through: the next one reads nothing again (unless a deletion was heard).
    let more = plan.more && done.iter().all(|d| *d) && !(plan.staged == 0 && plan.projections.is_empty());
    *scan = (more && !stale).then_some(local);
    Ok(Batch { staged: plan.staged, more, heard_deletions: heard })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabripple_core::error::{Error, Result as ChromeResult};
    use anyhow::Result;
    use std::cell::RefCell;

    const KEY: [u8; 32] = [7; 32];
    const DAY: i64 = 86_400_000;
    const MINUTE: i64 = 60_000;

    fn real_now() -> i64 { tabripple_core::util::now_ms() as i64 }
    fn at(ms: i64, device: &str) -> String { format!("{ms:015}-00000-{device}") }
    fn page_id(key: &str) -> String { c::history_record_id(&KEY, key) }
    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sync-history-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One visit in the fake browser: where it came from (`None`: this Mac's own browsing), whether an agent window made it, and whether it is a
    /// redirect parent (no history page shows it, and only a read of every visit finds it).
    #[derive(Clone)]
    struct Visit { url: String, title: String, ms: i64, origin: Option<String>, agent: bool, hidden: bool }

    /// A deletion the fake browser carries out on its own while the engine is busy (a user clear at an awkward moment).
    #[derive(Clone)]
    struct Mid {
        /// After this many `add` calls (counted from the start of the Mac's story): the clear happens before the batch is put in, or after.
        at_add: usize,
        before_write: bool,
        from: Option<i64>,
        to: Option<i64>,
        pages: Option<Vec<String>>,
    }

    /// A browser that keeps visits, answers `getVisits` in batches, dedupes synced visits and deletes by range and page like the patched one: exactly the
    /// visits that match, never a redirect chain's other visits.
    struct FakeChrome {
        visits: RefCell<Vec<Visit>>,
        /// How many stored visits one `getVisits` call looks at (5,000 in the real one).
        batch: usize,
        calls: RefCell<Vec<String>>,
        /// The next calls of a kind fail: "add" (the first page of the batch is refused), "delete" or "visits" with a protocol error, "break-add",
        /// "break-delete" or "break-visits" with a broken connection, "timeout-add" (the write goes in and its answer never comes).
        fail: RefCell<Vec<&'static str>>,
        /// The deletions the user made that the engine has not taken yet.
        heard: RefCell<Vec<HistoryDeletion>>,
        mid: RefCell<Vec<Mid>>,
        /// The browser's clock for the deletions it reports.
        clock: std::cell::Cell<i64>,
        /// The `add` call with this number (from 1) breaks the connection.
        break_at_add: std::cell::Cell<Option<usize>>,
        /// Every visit the engine had deleted: its page key, time and whether this Mac made it itself.
        engine_deleted: RefCell<Vec<(String, i64, bool)>>,
        /// A user clear of a range that happens right after the next read of visits answered (so the read still has the visits).
        after_visits: RefCell<Vec<(Option<i64>, Option<i64>)>>,
    }

    impl FakeChrome {
        fn new() -> Self {
            Self { visits: RefCell::new(vec![]), batch: 5000, calls: RefCell::new(vec![]), fail: RefCell::new(vec![]), heard: RefCell::new(vec![]), mid: RefCell::new(vec![]), clock: std::cell::Cell::new(0), break_at_add: std::cell::Cell::new(None), engine_deleted: RefCell::new(vec![]), after_visits: RefCell::new(vec![]) }
        }
        fn visit(&self, url: &str, ms: i64) { self.visits.borrow_mut().push(Visit { url: url.into(), title: format!("title of {url}"), ms, origin: None, agent: false, hidden: false }); }
        fn agent_visit(&self, url: &str, ms: i64) { self.visits.borrow_mut().push(Visit { url: url.into(), title: String::new(), ms, origin: None, agent: true, hidden: false }); }
        fn redirect_parent(&self, url: &str, ms: i64) { self.visits.borrow_mut().push(Visit { url: url.into(), title: String::new(), ms, origin: None, agent: false, hidden: true }); }
        fn calls_of(&self, kind: &str) -> usize { self.calls.borrow().iter().filter(|c| c.starts_with(kind)).count() }
        fn take_fail(&self, kind: &str) -> Option<Error> {
            let mut fail = self.fail.borrow_mut();
            let at = fail.iter().position(|k| k.strip_prefix("break-").unwrap_or(k) == kind)?;
            let which = fail.remove(at);
            Some(if which.starts_with("break-") { Error::Other("connection lost".into()) } else { Error::Protocol { code: -32000, message: "refused".into() } })
        }
        /// Own visits of a page (the page key), ascending.
        fn own_times(&self, key: &str) -> Vec<i64> {
            let mut times: Vec<i64> = self.visits.borrow().iter().filter(|v| v.origin.is_none() && !v.agent && page_key(&v.url) == key).map(|v| v.ms).collect();
            times.sort_unstable();
            times
        }
        fn synced_times(&self, key: &str, origin: &str) -> Vec<i64> {
            let mut times: Vec<i64> = self.visits.borrow().iter().filter(|v| v.origin.as_deref() == Some(origin) && page_key(&v.url) == key).map(|v| v.ms).collect();
            times.sort_unstable();
            times
        }
        /// What the user does in the browser: delete exactly those visits, and queue the event the browser sends. `urls` names exact addresses (the
        /// history page's per-row delete and "remove from history"), `pages` page keys (what a received clear says).
        fn user_clear(&self, from: Option<i64>, to: Option<i64>, urls: Option<Vec<String>>, now: i64) -> Vec<(String, i64)> {
            let end = to.map(|t| t + 1).unwrap_or(i64::MAX);
            let gone = self.remove(|v| v.ms >= from.unwrap_or(i64::MIN) && v.ms < end && urls.as_ref().is_none_or(|u| u.contains(&v.url)));
            self.heard.borrow_mut().push(HistoryDeletion {
                all_history: from.is_none() && to.is_none() && urls.is_none(), expired: false, begin: from.unwrap_or(0) as f64,
                end: to.map_or(9.2e18, |t| (t + 1) as f64), restricted: urls.is_some(), restrict_urls: urls.clone().unwrap_or_default(), urls: vec![],
                at: now as f64, echo: false, rangeless: false, requested: false,
            });
            gone
        }
        /// Removes the visits that match, returning them as (page key, time).
        fn remove(&self, doomed: impl Fn(&Visit) -> bool) -> Vec<(String, i64)> {
            let mut gone = Vec::new();
            self.visits.borrow_mut().retain(|v| if doomed(v) { gone.push((page_key(&v.url), v.ms)); false } else { true });
            gone
        }
        /// The user asks to clear a time range (clear browsing data): the browser reports the request even when there is nothing in the range.
        fn user_request(&self, from: Option<i64>, to: Option<i64>, now: i64) -> Vec<(String, i64)> {
            let end = to.map(|t| t + 1).unwrap_or(i64::MAX);
            let gone = self.remove(|v| v.ms >= from.unwrap_or(i64::MIN) && v.ms < end);
            self.heard.borrow_mut().push(HistoryDeletion {
                all_history: from.is_none() && to.is_none(), expired: false, begin: from.unwrap_or(0) as f64, end: to.map_or(9.2e18, |t| (t + 1) as f64),
                restricted: false, restrict_urls: vec![], urls: vec![], at: now as f64, echo: false, rangeless: false, requested: true,
            });
            gone
        }
        /// "Remove from history" of exact addresses (no time range).
        fn user_remove_urls(&self, urls: Vec<String>, now: i64) -> Vec<(String, i64)> {
            let gone = self.remove(|v| urls.contains(&v.url));
            self.heard.borrow_mut().push(HistoryDeletion {
                all_history: false, expired: false, begin: 0.0, end: 0.0, restricted: false, restrict_urls: vec![], urls, at: now as f64, echo: false, rangeless: true, requested: false,
            });
            gone
        }
        fn run_mid(&self, before_write: bool) {
            let adds = self.calls_of("add");
            let due: Vec<Mid> = self.mid.borrow().iter().filter(|m| m.at_add == adds && m.before_write == before_write).cloned().collect();
            self.mid.borrow_mut().retain(|m| !(m.at_add == adds && m.before_write == before_write));
            for m in due {
                let now = self.clock.get();
                // A clear by page keys stands for the user's request of a range; pages are exact addresses of the user's deletion.
                match m.pages { Some(urls) => { self.user_clear(m.from, m.to, Some(urls), now); } None => { self.user_request(m.from, m.to, now); } }
            }
        }
    }

    impl HistoryChrome for FakeChrome {
        async fn visits(&self, begin_ms: f64, end_ms: Option<f64>, scope: Scope, after_us: Option<f64>) -> ChromeResult<Visits> {
            self.calls.borrow_mut().push("visits".into());
            if let Some(e) = self.take_fail("visits") { return Err(e) }
            if scope == Scope::Every && let Some(e) = self.take_fail("check") { return Err(e) }
            let mut stored: Vec<Visit> = self.visits.borrow().clone();
            stored.sort_by_key(|v| v.ms);
            let from_us = after_us.unwrap_or(0.0).max(begin_ms * 1000.0);
            let rest: Vec<&Visit> = stored.iter().filter(|v| (v.ms as f64) * 1000.0 >= from_us && end_ms.is_none_or(|e| (v.ms as f64) < e)).collect();
            let looked: &[&Visit] = &rest[..rest.len().min(self.batch)];
            let mut pages: Vec<VisitedPage> = Vec::new();
            for v in looked.iter().filter(|v| scope == Scope::Every || (v.origin.is_none() && !v.agent && !v.hidden)) {
                match pages.iter_mut().find(|p| p.url == v.url) {
                    Some(p) => p.times.push(v.ms as f64 + 0.25),
                    None => pages.push(VisitedPage { url: v.url.clone(), title: v.title.clone(), times: vec![v.ms as f64 + 0.25] }),
                }
            }
            let next_us = (rest.len() > self.batch).then(|| looked.last().map(|v| v.ms as f64 * 1000.0 + 1.0)).flatten();
            let late = if self.after_visits.borrow().is_empty() { None } else { Some(self.after_visits.borrow_mut().remove(0)) };
            if let Some((from, to)) = late { self.user_request(from, to, self.clock.get()); }
            Ok(Visits { pages, examined: looked.len(), next_us })
        }

        async fn delete(&self, from_ms: Option<f64>, to_ms: f64, pages: Option<&[String]>, synced_only: bool) -> ChromeResult<usize> {
            self.calls.borrow_mut().push(format!("delete {from_ms:?} {to_ms} {} {synced_only}", pages.map_or(0, <[String]>::len)));
            if let Some(e) = self.take_fail("delete") { return Err(e) }
            assert!(pages.is_none_or(|p| !p.is_empty()), "an empty page list must never be sent");
            let from = from_ms.map_or(i64::MIN, |f| f as i64);
            let mut gone = Vec::new();
            self.visits.borrow_mut().retain(|v| {
                let doomed = v.ms >= from && (v.ms as f64) < to_ms && pages.is_none_or(|p| p.contains(&page_key(&v.url))) && (!synced_only || v.origin.is_some());
                if doomed { gone.push((page_key(&v.url), v.ms, v.origin.is_none())); }
                !doomed
            });
            let count = gone.len();
            self.engine_deleted.borrow_mut().extend(gone);
            Ok(count)
        }

        async fn add(&self, pages: &[SyncedPage]) -> ChromeResult<Vec<i64>> {
            self.calls.borrow_mut().push(format!("add {}", pages.len()));
            if self.break_at_add.get() == Some(self.calls_of("add")) { return Err(Error::Other("connection lost".into())) }
            self.run_mid(true);
            // "timeout-add": the write goes in and its answer never comes.
            let lose_answer = { let mut fail = self.fail.borrow_mut(); fail.iter().position(|k| *k == "timeout-add").map(|at| fail.remove(at)).is_some() };
            let refuse_first = match self.take_fail("add") { Some(Error::Protocol { .. }) => true, Some(e) => return Err(e), None => false };
            let mut answers = Vec::new();
            for (n, page) in pages.iter().enumerate() {
                if refuse_first && n == 0 { answers.push(-1); continue }
                let mut added = 0;
                for t in &page.visit_times {
                    let ms = *t as i64;
                    // The same device's visit of the same time of the same page (whatever the fragment) is the same visit.
                    let have = self.visits.borrow().iter().any(|v| v.origin.as_deref() == Some(page.originator.as_str()) && v.ms == ms && page_key(&v.url) == page_key(&page.url));
                    if !have { self.visits.borrow_mut().push(Visit { url: page.url.clone(), title: page.title.clone(), ms, origin: Some(page.originator.clone()), agent: false, hidden: false }); added += 1; }
                }
                answers.push(added);
            }
            self.run_mid(false);
            if lose_answer { return Err(Error::Other("timed out".into())) }
            Ok(answers)
        }

        fn heard_deletions(&self) -> Vec<HistoryDeletion> { std::mem::take(&mut *self.heard.borrow_mut()) }
    }

    /// One Mac of a test: its replica client, browser, vault and folder.
    struct Mac { client: Client, chrome: FakeChrome, vault: Vault, dir: std::path::PathBuf, scan: Option<Vec<LocalPage>>, agent: AgentWindows, batches: usize }
    impl Mac {
        fn new() -> Self { Mac { client: Client::detached().unwrap(), chrome: FakeChrome::new(), vault: Vault::ephemeral(), dir: temp_dir(), scan: None, agent: AgentWindows::default(), batches: 0 } }
        fn device(&self) -> String { self.client.device_id().to_owned() }
        fn replica_path(&self) -> std::path::PathBuf { self.dir.join("replica") }
        /// One batch, the way the worker calls it.
        async fn batch(&mut self, now: i64) -> Result<Batch> {
            self.chrome.clock.set(now);
            let replica = self.replica_path();
            sync_history(&mut self.client, &self.chrome, &self.vault, &self.dir, &replica, &KEY, now, &mut self.scan, &self.agent).await
        }
        /// A round: batches until nothing is left (the worker runs the next one when its loop is free), the records staged in all of them.
        async fn round(&mut self, now: i64) -> usize {
            let mut staged = 0;
            for _ in 0..60 {
                let batch = self.batch(now).await.unwrap();
                self.batches += 1;
                staged += batch.staged;
                if !batch.more { return staged }
            }
            panic!("a round that never ends")
        }
        fn shadow(&self) -> HistoryShadow { load_shadow(&self.vault, &self.dir, self.client.account_id()).unwrap() }
        fn own_slot(&self, key: &str) -> Option<Slot> { self.client.history_records().get(&page_id(key)).and_then(|r| r.slots.get(&self.device()).cloned()) }
    }
    impl Drop for Mac { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.dir); } }

    /// A server that merges the way `flush_data` merges.
    #[derive(Default)]
    struct Server(BTreeMap<String, Value>);
    impl Server {
        fn pull(&self, c: &mut Client) { for (id, doc) in &self.0 { c.inject_row(id, doc.clone()); } }
        fn push(&mut self, c: &mut Client) {
            for (id, doc) in std::mem::take(&mut c.replica.data_pending) {
                let merged = match self.0.get(&id) { Some(old) => super::super::data::merge(&id, doc, old).unwrap_or_else(|| old.clone()), None => doc };
                self.0.insert(id, merged);
            }
            self.pull(c);
        }
    }

    // ---- wire format ---------------------------------------------------------------------------------------------------------------------

    #[test]
    fn a_record_in_the_phones_shape_reads_and_writes_back_the_same() {
        let phone = "3f2a0000-0000-4000-8000-000000000001";
        let t = at(1_800_000_000_000, phone);
        let doc = json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {
            "page": "https://m.naver.com/", "url": {"v": "https://m.naver.com/#top", "t": t}, "title": {"v": "naver", "t": t},
            "slots": {phone: {"count": 57, "visits": [1_799_999_000_000_i64, 1_799_999_500_000_i64], "first": 1_790_000_000_000_i64, "t": t}}}});
        let id = page_id("https://m.naver.com/");
        let rec = HistoryRecord::deserialize(&doc["rec"]).unwrap();
        assert_eq!(serde_json::to_value(&rec).unwrap(), doc["rec"], "no field is renamed, added or dropped");
        assert!(valid(&KEY, &id, &doc) || at(1_800_000_000_000, phone) > at(real_now() + DAY, phone), "valid unless the fixture clock is in the future");
        // Android writes `first: null`, and the phones fill a missing clear id in from the envelope's.
        let android = json!({"page": "https://a.example/", "url": {"v": "https://a.example/", "t": t}, "title": {"v": "", "t": t}, "slots": {phone: {"count": 1, "visits": [5], "first": null, "t": t}}});
        assert!(HistoryRecord::deserialize(&android).is_ok());
        let clear = json!({"pages": ["https://a.example/"], "to": 9, "at": t, "device": phone});
        assert!(ClearRecord::deserialize(&clear).is_ok());
    }

    #[test]
    fn what_the_other_platforms_refuse_this_client_refuses_too() {
        let me = "3f2a0000-0000-4000-8000-000000000001";
        let t = at(real_now() - MINUTE, me);
        let rec = |page: &str, url: &str| json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"page": page, "url": {"v": url, "t": t}, "title": {"v": "x", "t": t},
            "slots": {me: {"count": 1, "visits": [1], "t": t}}}});
        let good = rec("https://a.example/", "https://a.example/#x");
        assert!(valid(&KEY, &page_id("https://a.example/"), &good));
        assert!(!valid(&KEY, &page_id("https://other.example/"), &good), "the id must be the page's keyed id");
        assert!(!valid(&[8; 32], &page_id("https://a.example/"), &good), "and made with this account's key");
        assert!(!valid(&KEY, &page_id("javascript:alert(1)"), &rec("javascript:alert(1)", "javascript:alert(1)")), "web addresses only");
        let mut many = good.clone();
        many["rec"]["slots"][me]["visits"] = json!((0..11).collect::<Vec<i64>>());
        assert!(!valid(&KEY, &page_id("https://a.example/"), &many), "at most ten visits in a slot");
        let mut future = good.clone();
        future["rec"]["title"]["t"] = json!(at(real_now() + 2 * DAY, me));
        assert!(!valid(&KEY, &page_id("https://a.example/"), &future), "a clock more than a day ahead");
        let mut newer = good.clone();
        newer["readMin"] = json!(3);
        assert!(!valid(&KEY, &page_id("https://a.example/"), &newer), "a record that needs a newer client is not read");
        // Clears.
        let uuid = "30000000-0000-4000-8000-000000000001";
        let clear = |extra: Value| { let mut d = json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"id": uuid, "to": 10, "at": t, "device": me}}); for (k, v) in extra.as_object().unwrap() { d["rec"][k] = v.clone(); } d };
        assert!(valid_clear(&format!("hc.{uuid}"), &clear(json!({}))));
        assert!(!valid_clear("hc.30000000-0000-4000-8000-000000000002", &clear(json!({}))), "the id inside must be the envelope's");
        assert!(!valid_clear(&format!("hc.{uuid}"), &clear(json!({"from": 11}))), "a range that ends before it begins");
        assert!(!valid_clear(&format!("hc.{uuid}"), &clear(json!({"to": real_now() + 2 * DAY}))), "a clear dated in the future");
    }

    // ---- slots ---------------------------------------------------------------------------------------------------------------------------

    fn slot(count: i64, visits: &[i64], first: Option<i64>) -> Slot { Slot { count, visits: visits.to_vec(), first, t: "a".into() } }

    #[test]
    fn a_slot_loses_a_range_the_way_the_phones_do() {
        // All listed visits go, the first visit is outside the range: older unlisted visits exist, one stays as the first.
        let s = slot(57, &[100, 110, 120], Some(10)).clearing(Some(100), 130, "b");
        assert_eq!((s.count, s.visits.clone(), s.first), (54, vec![10], Some(10)));
        // Everything in the range, nothing older: empty.
        assert_eq!(slot(3, &[100, 110, 120], Some(100)).clearing(Some(100), 130, "b").count, 0);
        // Part of the list: the count drops by what left the list.
        let s = slot(57, &[100, 110, 120], Some(10)).clearing(Some(110), 130, "b");
        assert_eq!((s.count, s.visits, s.first), (55, vec![100], Some(10)));
        // A range that touches nothing leaves the slot and its clock alone.
        let s = slot(3, &[100, 110, 120], Some(100)).clearing(Some(200), 300, "b");
        assert_eq!(s.t, "a");
        // The first visit in the range moves the first to the earliest kept one.
        let s = slot(3, &[100, 110, 120], Some(100)).clearing(None, 105, "b");
        assert_eq!((s.count, s.visits, s.first), (2, vec![110, 120], Some(110)));
    }

    // ---- this Mac's slot -----------------------------------------------------------------------------------------------------------------

    const PAGE: &str = "https://shop.example/item";

    #[tokio::test]
    async fn the_slot_is_derived_from_chrome_so_a_hundred_rounds_write_it_once_and_an_import_is_not_counted_twice() {
        let now = real_now();
        let mut mac = Mac::new();
        // A page imported with many visits (the phones count `max(1, visitCount)` once; here Chrome has all of them): 57 visits.
        for i in 0..57 { mac.chrome.visit(PAGE, now - 40 * DAY + i * 1000); }
        mac.chrome.visit(&format!("{PAGE}#frag"), now - DAY);
        assert_eq!(mac.round(now).await, 1);
        let s = mac.own_slot(PAGE).unwrap();
        assert_eq!((s.count, s.visits.len(), s.first), (58, 10, Some(now - 40 * DAY)), "every visit counted once, the last ten listed");
        assert_eq!(*s.visits.last().unwrap(), now - DAY, "a fragment is the same page");
        let before = mac.client.pending_docs().clone();
        for i in 1..=100 { assert_eq!(mac.round(now + i * MINUTE).await, 0, "round {i} writes nothing"); }
        assert_eq!(mac.client.pending_docs(), &before, "and the staged record is byte for byte the same");
        let rec = &mac.client.history_records()[&page_id(PAGE)];
        assert_eq!(rec.url.v, format!("{PAGE}#frag"), "the address of the latest visit");
        assert!(!rec.is_dead());
    }

    #[tokio::test]
    async fn visits_older_than_ninety_days_stay_out_and_a_slot_ages_out_into_a_tombstone() {
        let now = real_now();
        let mut mac = Mac::new();
        mac.chrome.visit(PAGE, now - 91 * DAY);
        mac.chrome.visit("https://news.example/", now - 89 * DAY);
        assert_eq!(mac.round(now).await, 1, "only the page inside the window is a record");
        assert!(mac.own_slot(PAGE).is_none() && mac.own_slot("https://news.example/").is_some());
        // Eight days later the news page is out of the window, too: its slot empties and the record becomes a tombstone (Chrome still has the visit).
        let later = now + 8 * DAY;
        assert_eq!(mac.round(later).await, 1);
        let rec = &mac.client.history_records()[&page_id("https://news.example/")];
        assert_eq!(rec.slots[&mac.device()].count, 0);
        assert!(rec.is_dead());
        assert_eq!(mac.chrome.own_times("https://news.example/").len(), 1, "nothing is deleted from Chrome for being old");
        assert_eq!(mac.round(later + MINUTE).await, 0);
    }

    #[tokio::test]
    async fn a_page_chrome_no_longer_shows_keeps_its_slot_and_its_record() {
        let now = real_now();
        let mut mac = Mac::new();
        mac.chrome.visit(PAGE, now - DAY);
        mac.round(now).await;
        let slot = mac.own_slot(PAGE).unwrap();
        // The visit disappears without a deletion event (Chrome's own cleanup, a read that missed it): absent is not deleted.
        mac.chrome.visits.borrow_mut().clear();
        assert_eq!(mac.round(now + MINUTE).await, 0);
        assert_eq!(mac.own_slot(PAGE).unwrap(), slot);
        assert!(!mac.client.history_records()[&page_id(PAGE)].is_dead());
    }

    #[tokio::test]
    async fn agent_window_visits_are_not_uploaded_and_do_not_make_a_record() {
        let now = real_now();
        let mut mac = Mac::new();
        mac.chrome.agent_visit("https://bank.example/account", now - DAY);
        mac.chrome.agent_visit(PAGE, now - DAY);
        mac.chrome.visit(PAGE, now - 2 * DAY);
        mac.round(now).await;
        assert!(mac.own_slot("https://bank.example/account").is_none());
        let s = mac.own_slot(PAGE).unwrap();
        assert_eq!((s.count, s.visits), (1, vec![now - 2 * DAY]), "the agent's visit of a page the user also visited is not counted");
    }

    #[tokio::test]
    async fn a_read_cut_into_batches_gives_the_same_slots_as_one_read() {
        let now = real_now();
        let (mut one, mut cut) = (Mac::new(), Mac::new());
        cut.chrome = FakeChrome { batch: 7, ..FakeChrome::new() };
        for i in 0..100 {
            let url = format!("https://p{}.example/", i % 13);
            for m in [&one, &cut] { m.chrome.visit(&url, now - 80 * DAY + i * 7 * MINUTE); }
        }
        one.round(now).await;
        cut.round(now).await;
        assert!(cut.chrome.calls_of("visits") > 10, "the read really was cut");
        let slots = |m: &Mac| (0..13).map(|i| { let s = m.own_slot(&format!("https://p{i}.example/")).unwrap(); (s.count, s.visits, s.first) }).collect::<Vec<_>>();
        assert_eq!(slots(&one), slots(&cut));
    }

    #[tokio::test]
    async fn a_read_that_fails_stages_nothing_and_fails_the_round() {
        let now = real_now();
        let mut mac = Mac::new();
        mac.chrome.visit(PAGE, now - DAY);
        mac.chrome.fail.borrow_mut().push("break-visits");
        assert!(mac.batch(now).await.is_err());
        assert!(mac.client.pending_docs().is_empty(), "half a picture is never staged");
        assert_eq!(mac.round(now).await, 1);
    }

    // ---- other devices' visits and clears ------------------------------------------------------------------------------------------------

    fn phone_record(phone: &str, url: &str, visits: &[i64], count: i64, now: i64) -> (String, Value) {
        let key = page_key(url);
        let t = at(now - MINUTE, phone);
        let rec = HistoryRecord { page: key.clone(), url: Cell { v: url.into(), t: t.clone() }, title: Cell { v: "phone title".into(), t: t.clone() },
            slots: [(phone.to_owned(), Slot { count, visits: visits.to_vec(), first: visits.first().copied(), t })].into(), deleted: None };
        (page_id(&key), document(&rec))
    }

    const PHONE: &str = "40000000-0000-4000-8000-000000000001";

    #[tokio::test]
    async fn a_phones_visits_go_into_chrome_once_as_visits_of_that_phone_and_are_never_uploaded_back() {
        let now = real_now();
        let mut mac = Mac::new();
        let (id, doc) = phone_record(PHONE, "https://phone.example/read#a", &[now - 3 * DAY, now - 2 * DAY], 57, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE), vec![now - 3 * DAY, now - 2 * DAY], "the listed visits, not the count");
        for i in 1..=5 { assert_eq!(mac.round(now + i * MINUTE).await, 0); }
        assert_eq!(mac.chrome.calls_of("add"), 1, "the same slot is not sent again");
        assert!(mac.own_slot("https://phone.example/read").is_none(), "the phone's visits are not this Mac's");
        // The phone visits again: only the slot that changed is sent, and Chrome (which skips known visits) ends with three.
        let (_, doc) = phone_record(PHONE, "https://phone.example/read#a", &[now - 3 * DAY, now - 2 * DAY, now - DAY], 58, now + 2 * MINUTE);
        mac.client.inject_row(&id, doc);
        mac.round(now + 3 * MINUTE).await;
        assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE).len(), 3);
        assert_eq!(mac.chrome.calls_of("add"), 2);
        assert_eq!(mac.chrome.own_times("https://phone.example/read").len(), 0, "never one of this Mac's own visits");
    }

    #[tokio::test]
    async fn a_page_chrome_refuses_is_tried_again_and_a_broken_connection_keeps_what_went_through() {
        let now = real_now();
        let mut mac = Mac::new();
        for i in 0..3 {
            let (id, doc) = phone_record(PHONE, &format!("https://p{i}.example/"), &[now - DAY], 1, now);
            mac.client.inject_row(&id, doc);
        }
        mac.chrome.fail.borrow_mut().push("add");
        mac.round(now).await;
        let landed = (0..3).filter(|i| !mac.chrome.synced_times(&format!("https://p{i}.example/"), PHONE).is_empty()).count();
        assert_eq!(landed, 2, "one refused");
        assert_eq!(mac.shadow().projected.len(), 2, "the shadow knows only what Chrome took");
        mac.round(now + MINUTE).await;
        assert!((0..3).all(|i| !mac.chrome.synced_times(&format!("https://p{i}.example/"), PHONE).is_empty()), "the refused one comes on the next round");
        // A broken connection in the middle: the round fails after saving what went through.
        let mut other = Mac::new();
        for i in 0..4 {
            let (id, doc) = phone_record(PHONE, &format!("https://q{i}.example/"), &[now - DAY + i], 1, now);
            other.client.inject_row(&id, doc);
        }
        other.chrome.fail.borrow_mut().push("break-add");
        assert!(other.batch(now).await.is_err());
        assert_eq!(other.shadow().projected.len(), 0, "the batch that was broken is not accounted for");
        other.round(now + MINUTE).await;
        assert!((0..4).all(|i| !other.chrome.synced_times(&format!("https://q{i}.example/"), PHONE).is_empty()));
        // Many pages go in calls of a hundred: a break in the second call keeps the first one's accounting.
        let mut big = Mac::new();
        for i in 0..250 {
            let (id, doc) = phone_record(PHONE, &format!("https://b{i}.example/"), &[now - DAY + i], 1, now);
            big.client.inject_row(&id, doc);
        }
        big.chrome.break_at_add.set(Some(2));
        assert!(big.batch(now).await.is_err());
        assert_eq!((big.chrome.calls_of("add"), big.shadow().projected.len()), (2, 100), "a hundred pages per call, and the first call is accounted for");
        big.chrome.break_at_add.set(None);
        big.round(now + MINUTE).await;
        assert_eq!(big.shadow().projected.len(), 250);
        assert_eq!(big.chrome.calls_of("add"), 2 + 2, "the hundred that went in are not sent again: two calls for the other hundred and fifty");
    }

    #[tokio::test]
    async fn a_phones_visits_older_than_the_window_or_in_the_future_are_not_put_into_chrome() {
        let now = real_now();
        let mut mac = Mac::new();
        let (id, doc) = phone_record(PHONE, "https://odd.example/", &[now - 95 * DAY, now - DAY, now + 3 * DAY], 3, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times("https://odd.example/", PHONE), vec![now - DAY]);
    }

    fn clear_doc(phone: &str, from: Option<i64>, to: i64, pages: Option<Vec<&str>>, now: i64) -> (String, Value) {
        let id = uuid::Uuid::new_v4();
        let rec = ClearRecord { id: id.to_string(), pages: pages.map(|p| p.into_iter().map(String::from).collect()), from, to, at: at(now, phone), device: phone.into(), deleted: None };
        (format!("{CLEAR_PREFIX}{id}"), document(&rec))
    }

    /// A Mac that joined before `now` (its first round is over) with these own pages.
    async fn joined(now: i64, pages: &[(&str, i64)]) -> Mac {
        let mut mac = Mac::new();
        mac.round(now - 10 * DAY).await;
        for (url, ms) in pages { mac.chrome.visit(url, *ms); }
        mac
    }

    #[tokio::test]
    async fn a_received_range_clear_deletes_its_range_here_synced_visits_included_and_keeps_what_is_outside() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/", now - 5 * DAY), ("https://a.example/", now - 2 * DAY), ("https://b.example/", now - 30 * DAY), ("https://b.example/", now - 3 * DAY)]).await;
        let (id, doc) = phone_record(PHONE, "https://c.example/", &[now - 4 * DAY, now - DAY], 2, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times("https://c.example/", PHONE).len(), 2);
        // The phone cleared [now-4d-1h, now-2d-1h]: that takes a.example's older visit (-3d is not there; -5d is outside, -2d is inside? -2d > -2d-1h: outside), b's -3d, c's -4d.
        let (cid, cdoc) = clear_doc(PHONE, Some(now - 4 * DAY - 3_600_000), now - 2 * DAY - 3_600_000, None, now);
        mac.client.inject_row(&cid, cdoc);
        mac.round(now + MINUTE).await;
        assert_eq!(mac.chrome.own_times("https://a.example/"), vec![now - 5 * DAY, now - 2 * DAY], "outside the range on both sides: kept");
        assert_eq!(mac.chrome.own_times("https://b.example/"), vec![now - 30 * DAY], "older than the range is kept, the one inside went");
        assert_eq!(mac.chrome.synced_times("https://c.example/", PHONE), vec![now - DAY], "a synced visit inside the range went, the later one stayed");
        // The slots follow Chrome, and the clear is accounted for: the next rounds delete nothing more.
        assert_eq!(mac.own_slot("https://b.example/").map(|s| (s.count, s.visits)), Some((1, vec![now - 30 * DAY])), "b keeps the visit before the range");
        let deletes = mac.chrome.calls_of("delete");
        mac.round(now + 2 * MINUTE).await;
        assert_eq!(mac.chrome.calls_of("delete"), deletes);
        assert!(mac.shadow().applied.contains(&cid));
    }

    #[tokio::test]
    async fn a_received_page_clear_takes_every_address_variant_of_the_page_and_nothing_else() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/x", now - 2 * DAY), ("https://a.example/x#top", now - DAY), ("https://a.example/xy", now - DAY), ("https://b.example/", now - DAY)]).await;
        let (cid, cdoc) = clear_doc(PHONE, None, now, Some(vec!["https://a.example/x"]), now);
        mac.client.inject_row(&cid, cdoc);
        mac.round(now).await;
        let left: Vec<String> = mac.chrome.visits.borrow().iter().map(|v| v.url.clone()).collect();
        assert_eq!(left, vec!["https://a.example/xy".to_owned(), "https://b.example/".to_owned()]);
        // The own slots of the cleared page are gone and the page is a tombstone; the others are untouched.
        assert!(mac.own_slot("https://a.example/x").is_none() || mac.client.history_records().get(&page_id("https://a.example/x")).is_none_or(|r| r.is_dead()));
        assert_eq!(mac.own_slot("https://b.example/").unwrap().count, 1);
    }

    #[tokio::test]
    async fn a_clear_chrome_refuses_is_retried_and_one_that_is_broken_midway_is_not_forgotten() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/", now - 2 * DAY)]).await;
        let (c1, d1) = clear_doc(PHONE, None, now - DAY, None, now);
        mac.client.inject_row(&c1, d1);
        mac.chrome.fail.borrow_mut().push("delete");
        mac.round(now).await;
        assert!(!mac.shadow().applied.contains(&c1), "refused: not accounted for");
        assert_eq!(mac.chrome.own_times("https://a.example/").len(), 1);
        assert!(mac.own_slot("https://a.example/").is_none(), "the upload is already masked by the clear");
        mac.round(now + MINUTE).await;
        assert!(mac.shadow().applied.contains(&c1));
        assert!(mac.chrome.own_times("https://a.example/").is_empty());
    }

    #[tokio::test]
    async fn what_was_cleared_before_this_mac_joined_is_not_deleted_here_and_does_not_go_up() {
        let now = real_now();
        let mut mac = Mac::new();
        let (cid, cdoc) = clear_doc(PHONE, None, now - DAY, None, now - 2 * DAY);
        mac.client.inject_row(&cid, cdoc);
        mac.chrome.visit("https://old.example/", now - 5 * DAY);
        mac.chrome.visit("https://new.example/", now - MINUTE);
        mac.round(now).await;
        assert_eq!(mac.chrome.own_times("https://old.example/").len(), 1, "the Mac's own history is not deleted by something that happened before it joined");
        assert_eq!(mac.chrome.calls_of("delete"), 0);
        assert!(mac.own_slot("https://old.example/").is_none(), "but what the clear covers is not uploaded");
        assert!(mac.own_slot("https://new.example/").is_some());
        assert!(mac.shadow().merged && mac.shadow().applied.contains(&cid));
    }

    #[tokio::test]
    async fn a_clear_that_has_aged_out_gets_a_tombstone_and_is_not_applied() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/", now - 5 * DAY)]).await;
        let (cid, cdoc) = clear_doc(PHONE, None, now - 100 * DAY, None, now - 100 * DAY);
        mac.client.inject_row(&cid, cdoc);
        mac.round(now).await;
        assert_eq!(mac.chrome.own_times("https://a.example/").len(), 1);
        assert!(mac.client.pending_docs()[&cid]["rec"]["deleted"].is_string(), "the expired clear is tombstoned, as the phones do");
        assert_eq!(mac.chrome.calls_of("delete"), 0);
    }

    // ---- what the user does in Chrome ----------------------------------------------------------------------------------------------------

    fn deletion(f: impl FnOnce(&mut HistoryDeletion)) -> HistoryDeletion {
        let mut d = HistoryDeletion { all_history: false, expired: false, begin: 0.0, end: 0.0, restricted: false, restrict_urls: vec![], urls: vec![], at: 1_800_000_100_000.0, echo: false, rangeless: false, requested: false };
        f(&mut d);
        d
    }

    #[test]
    fn a_deletion_in_chrome_becomes_the_clear_the_phones_expect() {
        let at = 1_800_000_100_000_i64;
        // "Clear all history".
        assert_eq!(clears_for(&deletion(|d| d.all_history = true)), vec![ClearSpec { at, pages: None, from: None, to: at }]);
        // "The last hour": the range has no end (Chrome says the largest time): it ends when the deletion happened.
        assert_eq!(clears_for(&deletion(|d| { d.begin = (at - 3_600_000) as f64; d.end = 9.2e18; })), vec![ClearSpec { at, pages: None, from: Some(at - 3_600_000), to: at }]);
        // A day: Chrome's end is exclusive, the clear's is inclusive.
        assert_eq!(clears_for(&deletion(|d| { d.begin = 1_000.0; d.end = 2_000.0; })), vec![ClearSpec { at, pages: None, from: Some(1_000), to: 1_999 }]);
        // One entry of the history page: the address and its day (here a microsecond). Named by its page key only when it has no fragment.
        let one = clears_for(&deletion(|d| { d.begin = 5_000.0; d.end = 5_000.001; d.restricted = true; d.restrict_urls = vec!["https://a.example/x".into()]; }));
        assert_eq!(one, vec![ClearSpec { at, pages: Some(vec!["https://a.example/x".into()]), from: Some(5_000), to: 5_000 }]);
        // An address with a fragment is one variant of its page: a clear of the page would take the others too, so no page is named.
        let fragment = |url: &str| clears_for(&deletion(|d| { d.begin = 5_000.0; d.end = 5_000.001; d.restricted = true; d.restrict_urls = vec![url.into()]; }));
        assert!(fragment("https://a.example/x#frag").is_empty() && fragment("https://a.example/x#").is_empty());
        let mixed = clears_for(&deletion(|d| { d.rangeless = true; d.urls = vec!["https://a.example/guide#intro".into(), "https://a.example/guide".into(), "https://b.example/".into()]; }));
        assert_eq!(mixed[0].pages, Some(vec!["https://a.example/guide".into(), "https://b.example/".into()]), "the exact addresses are named, the fragment variant is not");
        // The user's request to clear a range (clear browsing data) is a clear of the range, found anything or not.
        let requested = clears_for(&deletion(|d| { d.requested = true; d.begin = 1_000.0; d.end = 2_000.0; }));
        assert_eq!(requested, vec![ClearSpec { at, pages: None, from: Some(1_000), to: 1_999 }]);
        // "Remove from history" on addresses: no range, those pages up to now; many pages are cut into clears of 100.
        let urls: Vec<String> = (0..250).map(|i| format!("https://a.example/{i}")).collect();
        let many = clears_for(&deletion(|d| { d.rangeless = true; d.urls = urls.clone(); }));
        assert_eq!(many.iter().map(|c| c.pages.as_ref().unwrap().len()).collect::<Vec<_>>(), vec![100, 100, 50]);
        assert!(many.iter().all(|c| c.from.is_none() && c.to == at));
        // Not the user's: this app's own deletions, Chrome's expiry, non-web addresses.
        assert!(clears_for(&deletion(|d| { d.all_history = true; d.echo = true; })).is_empty());
        assert!(clears_for(&deletion(|d| { d.all_history = true; d.expired = true; })).is_empty());
        assert!(clears_for(&deletion(|d| { d.rangeless = true; d.urls = vec!["chrome://settings".into(), "file:///x".into()]; })).is_empty());
        // Long addresses: a clear is cut by size too, so a record always fits an envelope.
        let long: Vec<String> = (0..30).map(|i| format!("https://a.example/{i}/{}", "p".repeat(7_000))).collect();
        let cut = clears_for(&deletion(|d| { d.rangeless = true; d.urls = long.clone(); }));
        assert!(cut.len() >= 6 && cut.iter().all(|c| c.pages.as_ref().unwrap().iter().map(String::len).sum::<usize>() <= PAGE_BYTES_PER_CLEAR), "{} clears", cut.len());
        assert_eq!(cut.iter().map(|c| c.pages.as_ref().unwrap().len()).sum::<usize>(), 30, "every page is in one of them");
    }

    #[tokio::test]
    async fn a_user_clear_is_staged_as_a_clear_record_and_not_applied_back_to_chrome() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/", now - 2 * DAY), ("https://a.example/", now - MINUTE)]).await;
        mac.round(now).await;
        mac.chrome.user_clear(Some(now - 3_600_000), None, None, now);
        mac.round(now + 1).await;
        assert_eq!(mac.chrome.calls_of("delete"), 0, "Chrome is where the user did it");
        let clears: Vec<&Value> = mac.client.pending_docs().iter().filter(|(k, _)| k.starts_with("hc.")).map(|(_, v)| v).collect();
        assert_eq!(clears.len(), 1);
        assert_eq!((clears[0]["rec"]["from"].as_i64(), clears[0]["rec"]["to"].as_i64()), (Some(now - 3_600_000), Some(now)));
        let s = mac.own_slot("https://a.example/").unwrap();
        assert_eq!((s.count, s.visits), (1, vec![now - 2 * DAY]), "the slot has the visit before the range");
    }

    // ---- sending -------------------------------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn history_records_go_out_in_requests_under_the_servers_body_limit() {
        use crate::http_test::{client as test_client, reply_with, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = test_client(&listener).unwrap();
        ring(&mut client).unwrap();
        client.replica.generation = Some("gen".into());
        let now = real_now();
        let dev = client.device_id().to_owned();
        let total = 300;
        for n in 0..total {
            let key = format!("https://long.example/{n}/{}", "u".repeat(7_000));
            let rec = HistoryRecord { page: key.clone(), url: Cell { v: key.clone(), t: at(now - MINUTE, &dev) }, title: Cell { v: "t".repeat(256), t: at(now - MINUTE, &dev) },
                slots: [(dev.clone(), Slot { count: 10, visits: (0..10).map(|i| now - DAY + i).collect(), first: Some(now - DAY), t: at(now - MINUTE, &dev) })].into(), deleted: None };
            client.replica.data_pending.insert(page_id(&key), document(&rec));
        }
        let server = async {
            let (mut written, mut sizes) = (0usize, Vec::new());
            while written < total {
                reply_with(&listener, "POST /v2/changes", |body| {
                    assert!(body.len() < tabripple_sync_proto::wire::limits::MAX_REQUEST_BYTES, "a request of {} bytes", body.len());
                    let request: tabripple_sync_proto::wire::WriteRequest = serde_json::from_slice(body).unwrap();
                    assert!(request.writes.iter().all(|w| w.record_type == "history"));
                    sizes.push(request.writes.len());
                    written += request.writes.len();
                    (200, json!({"results": request.writes.iter().map(|w| json!({"id": w.id, "ok": true, "seq": 1})).collect::<Vec<_>>(), "head": 1}))
                }).await.unwrap();
            }
            sizes
        };
        let (sizes, sent) = tokio::time::timeout(std::time::Duration::from_secs(30), async { tokio::join!(server, client.flush_data(super::super::data::DataKinds { history: true, ..Default::default() })) }).await.unwrap();
        sent.unwrap();
        assert!(sizes.len() >= 3, "300 records of ~10 KB cannot fit in two requests: {sizes:?}");
        assert!(client.replica.data_pending.is_empty());
        // With the type off nothing of it is sent.
        client.replica.data_pending.insert(page_id("https://x.example/"), document(json!({})));
        assert!(client.flush_data(super::super::data::DataKinds::default()).await.is_ok());
        assert_eq!(client.replica.data_pending.len(), 1);
    }

    // ---- what the review found ----------------------------------------------------------------------------------------------------------------

    fn clears_staged(mac: &Mac) -> Vec<ClearRecord> {
        mac.client.pending_docs().iter().filter(|(k, _)| k.starts_with(CLEAR_PREFIX)).map(|(_, v)| ClearRecord::deserialize(&v["rec"]).unwrap()).collect()
    }

    #[tokio::test]
    async fn deleting_one_address_of_a_page_never_clears_the_page_with_its_other_variants() {
        let now = real_now();
        let day = (now / DAY) * DAY - 3 * DAY;
        let guide = "https://a.example/guide";
        let mut mac = joined(now, &[(guide, day + 5 * MINUTE), (&format!("{guide}#intro"), day + 9 * MINUTE), ("https://a.example/solo", day + 7 * MINUTE)]).await;
        mac.round(now).await;
        // The history page's delete of `/guide#intro` for its day: an address with a fragment is one variant, no page is named.
        mac.chrome.user_clear(Some(day), Some(day + DAY - 1), Some(vec![format!("{guide}#intro")]), now);
        mac.round(now + MINUTE).await;
        assert!(clears_staged(&mac).is_empty(), "no clear for a fragment variant: the phones would lose every variant of the page that day");
        // The delete of `/guide` itself while `/guide#intro` is still there on that day: a clear of the page would take it too.
        mac.chrome.visit(guide, day + 11 * MINUTE);
        mac.chrome.visit(&format!("{guide}#intro"), day + 13 * MINUTE);
        mac.chrome.user_clear(Some(day), Some(day + DAY - 1), Some(vec![guide.to_owned()]), now);
        mac.round(now + 2 * MINUTE).await;
        assert!(clears_staged(&mac).is_empty(), "the variant left in the range keeps the page clear from being made");
        // "Remove from history" of `/guide` (every visit of that address) with the variant still there: the same.
        mac.chrome.visit(guide, day + 12 * MINUTE);
        mac.chrome.user_remove_urls(vec![guide.to_owned()], now + 3 * MINUTE);
        mac.round(now + 3 * MINUTE).await;
        assert!(clears_staged(&mac).is_empty());
        // A page with no other variant is named, with the exact range Chrome deleted.
        mac.chrome.user_clear(Some(day), Some(day + DAY - 1), Some(vec!["https://a.example/solo".to_owned()]), now);
        mac.round(now + 4 * MINUTE).await;
        let clears = clears_staged(&mac);
        assert_eq!(clears.len(), 1);
        assert_eq!((clears[0].pages.clone(), clears[0].from, clears[0].to), (Some(vec!["https://a.example/solo".to_owned()]), Some(day), day + DAY - 1));
        // And the removal of an address no variant of which is left names it up to now.
        mac.chrome.visit("https://a.example/lone", now - HOUR_MS);
        mac.chrome.user_remove_urls(vec!["https://a.example/lone".to_owned()], now + 5 * MINUTE);
        mac.round(now + 5 * MINUTE).await;
        assert!(clears_staged(&mac).iter().any(|c| c.pages.as_deref() == Some(&["https://a.example/lone".to_owned()][..]) && c.from.is_none() && c.to == now + 5 * MINUTE));
    }
    const HOUR_MS: i64 = 3_600_000;

    #[tokio::test]
    async fn a_received_clear_deletes_only_the_visits_its_page_and_time_name() {
        let now = real_now();
        let t0 = now - 5 * DAY;
        let (a, b) = ("https://a.example/", "https://b.example/");
        // A redirect-like chain (the same time, two pages), a fragment variant of the cleared page outside the range, a later visit of the page.
        let mut mac = joined(now, &[(a, t0), (b, t0), (&format!("{b}#x"), t0 + DAY), (b, t0 + 2 * DAY)]).await;
        let (cid, cdoc) = clear_doc(PHONE, Some(t0), t0, Some(vec![b]), now);
        mac.client.inject_row(&cid, cdoc);
        mac.round(now).await;
        assert_eq!(mac.chrome.own_times(a), vec![t0], "the chain's other page is not a page the clear names");
        assert_eq!(mac.chrome.own_times(b), vec![t0 + DAY, t0 + 2 * DAY], "of the page named only the visit in the range went, the variant and the later visit stay");
        let deleted = mac.chrome.engine_deleted.borrow().clone();
        assert_eq!(deleted, vec![(b.to_owned(), t0, true)], "exactly one visit");
        assert!(mac.chrome.calls.borrow().iter().any(|c| c == &format!("delete Some({}.0) {} 1 false", t0, t0 + 1)), "{:?}", mac.chrome.calls.borrow());
    }

    #[test]
    fn visits_at_a_site_the_agent_worked_on_at_that_time_are_left_out_of_what_is_uploaded() {
        let page = |url: &str, times: &[f64]| VisitedPage { url: url.into(), title: "t".into(), times: times.to_vec() };
        let spans = vec![("agent.example".to_owned(), 1_000, 2_000), ("agent.example".to_owned(), 1_900, 3_000), ("other.example".to_owned(), 10_000, 11_000)];
        let windows = AgentWindows::new(spans, |host| host.trim_start_matches("www.").to_owned());
        let pages = [
            page("https://www.agent.example/a", &[900.0, 1_500.0, 2_900.0, 3_100.0, 5_500.0]),
            page("https://news.example/x", &[1_500.0]),
            page("https://other.example/", &[10_500.0, 12_000.0]),
        ];
        let local = local_pages(&pages, 0, &windows);
        let times = |key: &str| local.iter().find(|p| p.key == key).map(|p| p.times.clone());
        assert_eq!(times("https://www.agent.example/a"), Some(vec![900, 3_100, 5_500]), "inside the (merged) windows of the site: out");
        assert_eq!(times("https://news.example/x"), Some(vec![1_500]), "another site is not the agent's");
        assert_eq!(times("https://other.example/"), Some(vec![12_000]), "a window of any time counts, not only an early one");
        assert_eq!(local_pages(&pages, 0, &AgentWindows::default()).iter().map(|p| p.times.len()).sum::<usize>(), 8, "no windows, no exclusion");
    }

    #[tokio::test]
    async fn a_visit_inside_the_agents_window_stays_out_of_every_round_not_only_the_first() {
        let now = real_now();
        let mut mac = Mac::new();
        let site = "https://agent.example/page";
        mac.agent = AgentWindows::new(vec![("agent.example".to_owned(), now - 3 * HOUR_MS, now + HOUR_MS)], |host| host.to_owned());
        mac.chrome.visit(site, now - 2 * HOUR_MS);
        mac.chrome.visit(site, now - 10 * HOUR_MS);
        mac.chrome.visit("https://mine.example/", now - 2 * HOUR_MS);
        mac.round(now).await;
        assert_eq!(mac.own_slot(site).map(|s| (s.count, s.visits)), Some((1, vec![now - 10 * HOUR_MS])), "the visit inside the agent's window is not uploaded");
        assert_eq!(mac.own_slot("https://mine.example/").map(|s| s.count), Some(1), "another site at the same time is");
        // Every later round makes the same slot (the slot is derived, so the exclusion must hold in each).
        for i in 1..=3 { assert_eq!(mac.round(now + i * MINUTE).await, 0); }
        assert_eq!(mac.own_slot(site).map(|s| s.count), Some(1));
        // The agent browsed while history sync was off, and its mark had run out: nothing tagged that visit, and it is read from the scan in a later
        // round. It is inside the agent's window, so it is not uploaded either; a visit after the window is.
        mac.chrome.visit(site, now + 10 * MINUTE);
        mac.round(now + 12 * MINUTE).await;
        assert_eq!(mac.own_slot(site).map(|s| s.count), Some(1), "the untagged visit of a later round inside the window stays out");
        mac.chrome.visit(site, now + 2 * HOUR_MS);
        mac.round(now + 2 * HOUR_MS + MINUTE).await;
        assert_eq!(mac.own_slot(site).map(|s| s.count), Some(2), "a visit after the window counts");
    }

    #[tokio::test]
    async fn a_clear_the_user_makes_while_the_batch_is_read_keeps_the_visits_it_covers_out_of_chrome() {
        let now = real_now();
        let mut mac = joined(now, &[]).await;
        let (id, doc) = phone_record(PHONE, "https://phone.example/read", &[now - 3 * DAY, now - DAY], 2, now);
        mac.client.inject_row(&id, doc);
        let (id, doc) = phone_record(PHONE, &format!("{PAGE}#private"), &[now - 5 * DAY, now - 3 * DAY], 2, now);
        mac.client.inject_row(&id, doc);
        // The user clears [4 days ago, 2 days ago] just after the read of Chrome's visits answered: the plan was made without knowing.
        mac.chrome.after_visits.borrow_mut().push((Some(now - 4 * DAY), Some(now - 2 * DAY)));
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE), vec![now - DAY], "the visit the clear covers is not put in");
        assert_eq!(mac.chrome.synced_times(PAGE, PHONE), vec![now - 5 * DAY]);
        assert!(mac.chrome.visits.borrow().iter().any(|v| v.url == PAGE && v.title.is_empty()));
        let clears = clears_staged(&mac);
        assert_eq!((clears.len(), clears[0].from, clears[0].to), (1, Some(now - 4 * DAY), now - 2 * DAY));
        assert!(mac.chrome.heard.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_clear_that_takes_effect_while_a_write_goes_in_removes_what_the_write_put_into_its_range() {
        let now = real_now();
        for before_write in [true, false] {
            let mut mac = joined(now, &[]).await;
            let (id, doc) = phone_record(PHONE, "https://phone.example/read", &[now - 3 * DAY, now - DAY], 2, now);
            mac.client.inject_row(&id, doc);
            let k = mac.chrome.calls_of("add") + 1;
            mac.chrome.mid.borrow_mut().push(Mid { at_add: k, before_write, from: Some(now - 4 * DAY), to: Some(now - 2 * DAY), pages: None });
            mac.round(now).await;
            assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE), vec![now - DAY], "before_write {before_write}: nothing inside the range is left");
            assert_eq!(clears_staged(&mac).len(), 1);
            if before_write {
                assert!(mac.chrome.engine_deleted.borrow().iter().any(|(_, ms, own)| *ms == now - 3 * DAY && !own), "the write's visit was removed again, and it was a synced one");
                assert!(mac.chrome.calls.borrow().iter().any(|c| c.starts_with("delete") && c.ends_with(" 0 true")), "{:?}", mac.chrome.calls.borrow());
            }
            // The next rounds put nothing back.
            for i in 1..=3 { mac.round(now + i * MINUTE).await; }
            assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE), vec![now - DAY]);
        }
    }

    #[tokio::test]
    async fn a_request_to_clear_a_range_with_no_visits_in_it_is_still_a_clear() {
        let now = real_now();
        let mut mac = joined(now, &[("https://a.example/", now - MINUTE)]).await;
        mac.round(now).await;
        // Nothing of this Mac is in the range (the phones' visits there are what the user wants gone): Chrome found nothing to delete.
        mac.chrome.user_request(Some(now - 20 * DAY), Some(now - 10 * DAY), now);
        mac.round(now + MINUTE).await;
        let clears = clears_staged(&mac);
        assert_eq!(clears.iter().map(|c| (c.pages.clone(), c.from, c.to)).collect::<Vec<_>>(), vec![(None, Some(now - 20 * DAY), now - 10 * DAY)]);
        assert_eq!(mac.chrome.calls_of("delete"), 0, "and nothing is done to Chrome: the user did it there");
    }

    #[tokio::test]
    async fn a_mac_that_joined_before_puts_the_clears_made_while_it_was_off_into_the_synced_visits_it_projected_and_leaves_its_own() {
        let now = real_now();
        let mut mac = joined(now, &[("https://mine.example/", now - 2 * DAY)]).await;
        let (id, doc) = phone_record(PHONE, "https://phone.example/read", &[now - 3 * DAY, now - 2 * DAY], 2, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times("https://phone.example/read", PHONE).len(), 2);
        // History sync is turned off here; meanwhile the phone clears everything up to a day ago.
        pause(&mac.vault, &mac.dir, mac.client.account_id(), now + MINUTE).unwrap();
        assert!(mac.shadow().merged && mac.shadow().off == vec![OffSpan { from: now + MINUTE, to: None }], "the shadow stays");
        let (cid, cdoc) = clear_doc(PHONE, None, now - DAY, None, now + HOUR_MS);
        mac.client.inject_row(&cid, cdoc);
        // Turned on again: the synced visits the clear covers go, this Mac's own history stays, and is not uploaded for the range.
        mac.round(now + 2 * HOUR_MS).await;
        assert!(mac.chrome.synced_times("https://phone.example/read", PHONE).is_empty(), "the projected visits the clear covers are gone");
        assert_eq!(mac.chrome.own_times("https://mine.example/"), vec![now - 2 * DAY], "this Mac's own visits are not what the user cleared on the phone");
        assert!(mac.chrome.calls.borrow().iter().any(|c| c.starts_with("delete") && c.ends_with(" 0 true")), "{:?}", mac.chrome.calls.borrow());
        assert!(mac.shadow().applied.contains(&cid) && mac.shadow().merged);
        assert_eq!(mac.shadow().off, vec![OffSpan { from: now + MINUTE, to: Some(now + 2 * HOUR_MS) }], "the time it was off is kept, closed by the round that ran again");
        // A clear made before the pause, or while on, is applied in full as ever; and a Mac that never joined still skips what came before it.
        let (c2, d2) = clear_doc(PHONE, None, now - 2 * DAY, None, now + 3 * HOUR_MS);
        mac.client.inject_row(&c2, d2);
        mac.round(now + 4 * HOUR_MS).await;
        assert!(mac.chrome.own_times("https://mine.example/").is_empty(), "a clear made while it is on takes the own visits too");
    }

    #[tokio::test]
    async fn a_tombstone_made_before_a_phones_later_visit_reached_this_mac_does_not_hide_that_visit() {
        let now = real_now();
        let page = "https://shop.example/item";
        let mut mac = joined(now, &[(page, now - 5 * HOUR_MS)]).await;
        let mut server = Server::default();
        mac.round(now - 4 * HOUR_MS).await;
        server.push(&mut mac.client);
        // The user clears everything at `clear_at`; this Mac gets to it only at `round_at`, after a phone visited the page again (its record is on the server).
        let (clear_at, round_at) = (now - 3 * HOUR_MS, now);
        mac.chrome.user_request(None, None, clear_at);
        let visit = clear_at + 10 * MINUTE;
        let (id, doc) = phone_record(PHONE, page, &[visit], 1, visit + MINUTE);
        server.0.insert(id.clone(), doc);
        mac.round(round_at).await;
        server.push(&mut mac.client);
        let rec = &mac.client.history_records()[&id];
        assert!(!rec.is_dead(), "the tombstone is dated by the clear, not by this round: the phone's later visit is alive");
        mac.round(round_at + MINUTE).await;
        assert_eq!(mac.chrome.synced_times(page, PHONE), vec![visit], "and it is put into Chrome");
        // A tombstone that is only staged and hides a visit outside every clear is taken back.
        let (id2, doc2) = phone_record(PHONE, "https://shop.example/two", &[visit], 1, visit + MINUTE);
        let mut stale = HistoryRecord::deserialize(&doc2["rec"]).unwrap();
        stale.deleted = Some(at(round_at + HOUR_MS, &mac.device()));
        mac.client.inject_row(&id2, doc2);
        mac.client.replica.data_pending.insert(id2.clone(), document(&stale));
        assert!(mac.client.history_records()[&id2].is_dead(), "the staged tombstone hides the visit");
        mac.round(round_at + 2 * MINUTE).await;
        assert!(!mac.client.history_records()[&id2].is_dead() && mac.client.pending_docs().get(&id2).is_none_or(|d| d["rec"]["deleted"].is_null()), "taken back");
    }

    #[tokio::test]
    async fn a_partial_clear_does_not_project_the_removed_fragment_and_title() {
        let now = real_now();
        let mut mac = joined(now, &[]).await;
        let page = "https://phone.example/read?q=a%23b";
        let (id, doc) = phone_record(PHONE, &format!("{page}#private"), &[now - 3 * DAY, now - DAY], 2, now);
        mac.client.inject_row(&id, doc);
        let (cid, clear) = clear_doc(PHONE, Some(now - 2 * DAY), now, Some(vec![page]), now);
        mac.client.inject_row(&cid, clear);
        mac.round(now).await;
        let row = &mac.client.history_records()[&id];
        assert_eq!(row.url.v, page);
        assert!(row.title.v.is_empty());
        assert_eq!(mac.chrome.synced_times(page, PHONE), vec![now - 3 * DAY]);
        let stamp = row.url.t.clone();
        mac.round(now + MINUTE).await;
        assert_eq!(mac.client.history_records()[&id].url.t, stamp);
    }

    #[test]
    fn projections_redact_read_only_and_deferred_rows_before_their_edits_can_be_staged() {
        let now = real_now();
        let mut mac = Mac::new();
        let (cid, clear) = clear_doc(PHONE, Some(now - DAY), now - DAY, None, now);
        mac.client.inject_row(&cid, clear);
        for (key, min) in [(PAGE, 2), ("https://read-only.example/", 3)] {
            let (id, mut doc) = phone_record(PHONE, &format!("{key}#private"), &[now - 2 * DAY, now - DAY], 2, now);
            doc["writeMin"] = json!(min);
            mac.client.inject_row(&id, doc);
        }
        let local: Vec<_> = (0..MAX_STAGE).map(|i| {
            let key = format!("https://local.example/{i}");
            LocalPage { url: key.clone(), key, title: String::new(), times: vec![now] }
        }).collect();
        let plan = mac.client.plan_history(&KEY, &local, &HistoryShadow::default(), now).unwrap();
        assert!(plan.more && plan.staged == MAX_STAGE);
        assert_eq!(plan.projections.len(), 2);
        for p in plan.projections {
            assert!(!mac.client.pending_docs().contains_key(&p.record));
            assert_eq!(p.times, vec![now - 2 * DAY]);
            assert!(p.url == p.page && p.title.is_empty());
        }
    }

    #[tokio::test]
    async fn late_redaction_loses_to_a_genuine_revisit_even_with_the_same_fragment_and_title() {
        let now = real_now();
        let url = format!("{PAGE}#again");
        let mut a = joined(now, &[]).await;
        let mut b = joined(now, &[(&url, now - 2 * MINUTE)]).await;
        let mut server = Server::default();
        turn(&mut server, &mut b, now - MINUTE).await;
        server.pull(&mut a.client);
        a.chrome.user_request(None, None, now);
        b.chrome.visit(&url, now + MINUTE);
        turn(&mut server, &mut b, now + 2 * MINUTE).await;
        let peer = b.own_slot(PAGE).unwrap();
        // A has not pulled the revisit. Its maintenance work runs last.
        a.round(now + 3 * MINUTE).await;
        let id = page_id(PAGE);
        let staged = &a.client.history_records()[&id];
        assert!(staged.title.v.is_empty() && staged.url.v == PAGE);
        assert_eq!(staged.url.t, at(now, &a.device()));
        server.push(&mut a.client);
        let row = &a.client.history_records()[&id];
        assert_eq!(row.slots[&b.device()], peer);
        assert_eq!(row.url.v, url);
        assert_eq!(row.title.v, format!("title of {url}"));
        a.round(now + 4 * MINUTE).await;
        assert_eq!(a.chrome.synced_times(PAGE, &b.device()), vec![now + MINUTE]);
    }

    #[tokio::test]
    async fn clearing_an_older_range_keeps_a_revisit_before_the_deletion_request() {
        let now = real_now();
        let mut a = joined(now, &[]).await;
        let mut b = joined(now, &[(&format!("{PAGE}#old"), now - DAY)]).await;
        let mut server = Server::default();
        turn(&mut server, &mut b, now - DAY).await;
        server.pull(&mut a.client);
        let url = format!("{PAGE}#today");
        b.chrome.visit(&url, now - MINUTE);
        turn(&mut server, &mut b, now - MINUTE).await;
        // A hasn't received today's visit when the user deletes yesterday's history.
        a.chrome.user_request(Some(now - 2 * DAY), Some(now - 2 * MINUTE), now);
        a.round(now + MINUTE).await;
        server.push(&mut a.client);
        let row = &a.client.history_records()[&page_id(PAGE)];
        assert_eq!(row.url.v, url);
        assert_eq!(row.title.v, format!("title of {url}"));
    }

    #[tokio::test]
    async fn a_page_of_a_phone_whose_fragment_changes_is_not_put_into_chrome_a_second_time() {
        let now = real_now();
        let mut mac = joined(now, &[]).await;
        let key = "https://phone.example/read";
        let (id, doc) = phone_record(PHONE, &format!("{key}#a"), &[now - 3 * DAY, now - 2 * DAY], 2, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        // The phone's address moves to another fragment, the visits are the same: nothing is sent.
        let (_, doc) = phone_record(PHONE, &format!("{key}#b"), &[now - 3 * DAY, now - 2 * DAY], 2, now + MINUTE);
        mac.client.inject_row(&id, doc);
        mac.round(now + 2 * MINUTE).await;
        assert_eq!(mac.chrome.calls_of("add"), 1);
        // A new visit under the new fragment: the old ones are not added again under it (Chrome keeps one visit per device and time of the page).
        let (_, doc) = phone_record(PHONE, &format!("{key}#c"), &[now - 3 * DAY, now - 2 * DAY, now - DAY], 3, now + 3 * MINUTE);
        mac.client.inject_row(&id, doc);
        mac.round(now + 4 * MINUTE).await;
        assert_eq!(mac.chrome.synced_times(key, PHONE), vec![now - 3 * DAY, now - 2 * DAY, now - DAY], "three visits, not five");
    }

    #[tokio::test]
    async fn a_large_first_sync_reads_chrome_once_and_works_in_batches() {
        let now = real_now();
        let mut mac = Mac::new();
        // 3,400 pages of this Mac (more than a batch stages) and 1,300 of a phone (more than a batch puts into Chrome).
        for i in 0..3_400 { mac.chrome.visit(&format!("https://own{i}.example/"), now - DAY + i); }
        for i in 0..1_300 {
            let (id, doc) = phone_record(PHONE, &format!("https://phone{i}.example/"), &[now - 2 * DAY + i], 1, now);
            mac.client.inject_row(&id, doc);
        }
        let first = mac.batch(now).await.unwrap();
        assert!(first.more && first.staged == MAX_STAGE, "a batch stages at most {MAX_STAGE} records: {first:?}");
        assert_eq!(mac.chrome.calls_of("visits"), 1);
        let mut batches = 1;
        loop {
            let batch = mac.batch(now + batches).await.unwrap();
            batches += 1;
            if !batch.more { break }
            assert!(batches < 20);
        }
        assert!(batches >= 2, "{batches} batches");
        assert_eq!(mac.chrome.calls_of("visits"), 1, "Chrome's history was read once for the whole round, not once per batch");
        assert_eq!(mac.client.history_records().values().filter(|r| r.slots.contains_key(&mac.device())).count(), 3_400);
        assert_eq!((0..1_300).filter(|i| !mac.chrome.synced_times(&format!("https://phone{i}.example/"), PHONE).is_empty()).count(), 1_300);
        assert!(mac.chrome.calls_of("add") <= 1_300 / ADD_PAGES + 2, "{} add calls for 1,300 pages", mac.chrome.calls_of("add"));
        // The read is kept for the batches of one round only: the next round reads Chrome again.
        mac.chrome.visit("https://one-more.example/", now);
        assert_eq!(mac.round(now + MINUTE).await, 1);
        assert_eq!(mac.chrome.calls_of("visits"), 2);
    }

    #[test]
    fn a_shadow_remembers_when_history_was_turned_off_only_after_it_joined() {
        assert!(HistoryShadow::default().paused(5).off.is_empty(), "a Mac that never joined has nothing to remember");
        let joined = HistoryShadow { merged: true, ..Default::default() };
        assert_eq!(joined.clone().paused(5).paused(9).off, vec![OffSpan { from: 5, to: None }], "the first time is kept");
    }

    // ---- what the second review found ---------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn a_clear_made_while_a_mac_was_off_still_takes_only_its_synced_visits_when_it_reaches_the_mac_after_the_mac_is_on_again() {
        let now = real_now();
        let mut mac = joined(now, &[("https://mine.example/", now - 2 * DAY)]).await;
        let (id, doc) = phone_record(PHONE, "https://phone.example/read", &[now - 3 * DAY, now - 2 * DAY], 2, now);
        mac.client.inject_row(&id, doc);
        mac.round(now).await;
        pause(&mac.vault, &mac.dir, mac.client.account_id(), now + MINUTE).unwrap();
        // Turned on again before the phone (offline) is back: rounds run, none has the clear. They must not forget that the Mac was off.
        for i in 0..3 { mac.round(now + 2 * HOUR_MS + i * MINUTE).await; }
        assert_eq!(mac.shadow().off, vec![OffSpan { from: now + MINUTE, to: Some(now + 2 * HOUR_MS) }]);
        // The phone is back with the clear it made while the Mac was off (its own stamp says when).
        let (cid, cdoc) = clear_doc(PHONE, None, now - DAY, None, now + HOUR_MS);
        mac.client.inject_row(&cid, cdoc);
        mac.round(now + 5 * HOUR_MS).await;
        assert!(mac.chrome.synced_times("https://phone.example/read", PHONE).is_empty(), "the projected visits the clear covers are gone");
        assert_eq!(mac.chrome.own_times("https://mine.example/"), vec![now - 2 * DAY], "this Mac's own history is not what the user cleared on the phone");
        // One made after the Mac was on again is a clear like any other.
        let (c2, d2) = clear_doc(PHONE, None, now - DAY, None, now + 4 * HOUR_MS);
        mac.client.inject_row(&c2, d2);
        mac.round(now + 6 * HOUR_MS).await;
        assert!(mac.chrome.own_times("https://mine.example/").is_empty() && mac.shadow().applied.contains(&c2));
    }

    #[tokio::test]
    async fn turning_history_on_offline_ends_the_pause_before_the_next_round() {
        let now = real_now();
        let page = "https://mine.example/";
        let mut mac = joined(now, &[(page, now - DAY)]).await;
        pause(&mac.vault, &mac.dir, mac.client.account_id(), now + MINUTE).unwrap();
        resume(&mac.vault, &mac.dir, mac.client.account_id(), now + 2 * MINUTE).unwrap();
        let (id, doc) = clear_doc(PHONE, None, now + 3 * MINUTE, None, now + 3 * MINUTE);
        mac.client.inject_row(&id, doc);
        mac.chrome.visit(page, now + 4 * MINUTE);
        mac.round(now + HOUR_MS).await;
        assert_eq!(mac.chrome.own_times(page), vec![now + 4 * MINUTE]);
    }

    #[tokio::test]
    async fn a_retried_page_clear_uses_the_deletion_event_during_the_other_macs_pause() {
        let now = real_now();
        let visit = now - DAY;
        let mut a = joined(now, &[(PAGE, visit)]).await;
        let mut b = joined(now, &[(PAGE, visit + 1)]).await;
        let mut server = Server::default();
        turn(&mut server, &mut a, now - MINUTE).await;
        turn(&mut server, &mut b, now - MINUTE).await;
        assert_eq!(b.chrome.synced_times(PAGE, &a.device()), vec![visit]);
        pause(&b.vault, &b.dir, b.client.account_id(), now).unwrap();

        // The range predates the pause. Both events happen during it; only the page check fails.
        a.chrome.user_clear(Some(visit), Some(visit + 1), Some(vec![PAGE.into()]), now + 1);
        a.chrome.user_request(Some(visit - DAY), Some(visit - MINUTE), now + 2);
        a.chrome.fail.borrow_mut().push("break-check");
        let heard = a.chrome.heard_deletions();
        let ready = prepare_deletions(&a.chrome, &heard, &a.vault, &a.dir, a.client.account_id(), now + 3).await.unwrap();
        let mut shadow = a.shadow();
        assert_eq!(shadow.pending.len(), 1);
        assert_eq!(a.client.stage_history_clears(&ready, &mut shadow, now + 4).unwrap(), 1);
        assert_eq!(clears_staged(&a)[0].at, at(now + 2, &a.device()));
        resume(&b.vault, &b.dir, b.client.account_id(), now + 5).unwrap();
        turn(&mut server, &mut a, now + MINUTE).await;
        let clear = a.client.clear_rows().into_values().map(|(c, _)| c).find(|c| c.pages.is_some()).unwrap();
        assert_eq!((clear.at, clear.from, clear.to), (at(now + 1, &a.device()), Some(visit), visit + 1));
        turn(&mut server, &mut b, now + 2 * MINUTE).await;
        assert_eq!(b.chrome.own_times(PAGE), vec![visit + 1]);
        assert!(b.chrome.synced_times(PAGE, &a.device()).is_empty());
    }

    #[tokio::test]
    async fn a_failed_page_check_retries_the_exact_deletion_before_projection() {
        let now = real_now();
        let (page, other) = ("https://a.example/item", "https://b.example/item");
        let mut mac = joined(now, &[(page, now - DAY), (other, now - DAY)]).await;
        mac.chrome.redirect_parent(&format!("{other}#hidden"), now - MINUTE);
        mac.chrome.user_remove_urls(vec![page.into(), other.into()], now);
        let heard = mac.chrome.heard_deletions();
        mac.chrome.fail.borrow_mut().push("break-visits");
        let specs = prepare_deletions(&mac.chrome, &heard, &mac.vault, &mac.dir, mac.client.account_id(), now).await.unwrap();
        assert!(specs.is_empty() && mac.shadow().pending.len() == 1);
        mac.chrome.visit(page, now + MINUTE);
        mac.chrome.fail.borrow_mut().push("visits");
        assert!(mac.batch(now + MINUTE).await.is_err());
        assert!(clears_staged(&mac).is_empty());
        mac.round(now + 2 * MINUTE).await;
        let clears = clears_staged(&mac);
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].pages, Some(vec![page.to_owned()]));
        assert_eq!((clears[0].from, clears[0].to), (None, now));
        assert_eq!(mac.chrome.own_times(page), vec![now + MINUTE]);
        assert!(mac.shadow().pending.is_empty());
    }

    #[tokio::test]
    async fn a_page_clear_is_not_published_while_a_redirect_parent_or_hidden_visit_of_the_page_is_left() {
        let now = real_now();
        let day = (now / DAY) * DAY - 3 * DAY;
        let guide = "https://a.example/guide";
        let mut mac = joined(now, &[(guide, day + 5 * MINUTE)]).await;
        // `/guide#intro` is only the parent of a redirect chain: no history page and no read of the visits a person sees has it.
        mac.chrome.redirect_parent(&format!("{guide}#intro"), day + 9 * MINUTE);
        mac.round(now).await;
        mac.chrome.user_clear(Some(day), Some(day + DAY - 1), Some(vec![guide.to_owned()]), now);
        mac.round(now + MINUTE).await;
        assert!(clears_staged(&mac).is_empty(), "the phones and the other Macs would lose the parent's visit too");
        // With nothing of the page left in the range the page is named.
        mac.chrome.visits.borrow_mut().retain(|v| !v.hidden);
        mac.chrome.visit(guide, day + 6 * MINUTE);
        mac.chrome.user_clear(Some(day), Some(day + DAY - 1), Some(vec![guide.to_owned()]), now);
        mac.round(now + 2 * MINUTE).await;
        assert_eq!(clears_staged(&mac).iter().map(|c| c.pages.clone()).collect::<Vec<_>>(), vec![Some(vec![guide.to_owned()])]);
    }

    #[tokio::test]
    async fn a_copy_this_mac_put_in_after_the_users_delete_is_not_taken_for_a_visit_the_user_left() {
        let now = real_now();
        let day = (now / DAY) * DAY - 3 * DAY;
        let page = "https://shop.example/item";
        let mut mac = joined(now, &[]).await;
        let (id, doc) = phone_record(PHONE, &format!("{page}#frag"), &[day + 5 * MINUTE], 1, now);
        mac.client.inject_row(&id, doc);
        // The user deletes the page's address for that day after the engine's check and before its write: the write puts the phone's visit into the range.
        let k = mac.chrome.calls_of("add") + 1;
        mac.chrome.mid.borrow_mut().push(Mid { at_add: k, before_write: true, from: Some(day), to: Some(day + DAY - 1), pages: Some(vec![page.to_owned()]) });
        mac.round(now).await;
        assert!(mac.chrome.synced_times(page, PHONE).is_empty(), "the copy the write made goes again");
        assert_eq!(clears_staged(&mac).iter().map(|c| c.pages.clone()).collect::<Vec<_>>(), vec![Some(vec![page.to_owned()])], "and the deletion is published: only the copy was in the way");
    }

    #[tokio::test]
    async fn a_failed_check_during_projection_keeps_the_inserted_copy_evidence() {
        let now = real_now();
        let page = "https://shop.example/item";
        let mut mac = joined(now, &[]).await;
        let (id, doc) = phone_record(PHONE, page, &[now - DAY], 1, now);
        mac.client.inject_row(&id, doc);
        mac.chrome.mid.borrow_mut().push(Mid { at_add: 1, before_write: true, from: None, to: None, pages: Some(vec![page.into()]) });
        mac.chrome.fail.borrow_mut().push("break-check");
        assert!(mac.batch(now).await.is_err());
        assert!(clears_staged(&mac).is_empty());
        assert_eq!(mac.chrome.synced_times(page, PHONE), vec![now - DAY]);
        mac.chrome.visit(page, now + MINUTE);
        mac.round(now + 2 * MINUTE).await;
        assert!(mac.chrome.synced_times(page, PHONE).is_empty());
        assert_eq!(mac.chrome.own_times(page), vec![now + MINUTE]);
        let clears = clears_staged(&mac);
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].at, at(now, &mac.device()));
    }

    #[tokio::test]
    async fn a_write_whose_answer_never_came_is_checked_against_the_clears_heard_meanwhile_and_a_clear_is_done_only_when_its_removal_is() {
        let now = real_now();
        let page = "https://phone.example/read";
        for removal_fails in [false, true] {
            let mut mac = joined(now, &[]).await;
            let (id, doc) = phone_record(PHONE, page, &[now - 3 * DAY, now - DAY], 2, now);
            mac.client.inject_row(&id, doc);
            let k = mac.chrome.calls_of("add") + 1;
            mac.chrome.mid.borrow_mut().push(Mid { at_add: k, before_write: true, from: Some(now - 4 * DAY), to: Some(now - 2 * DAY), pages: None });
            mac.chrome.fail.borrow_mut().push("timeout-add");
            if removal_fails { mac.chrome.fail.borrow_mut().push("break-delete"); }
            assert!(mac.batch(now).await.is_err(), "the round fails: the write's outcome is not known");
            let clear = clears_staged(&mac);
            assert_eq!(clear.len(), 1);
            let cid = mac.client.pending_docs().keys().find(|k| k.starts_with(CLEAR_PREFIX)).cloned().unwrap();
            if removal_fails {
                assert_eq!(mac.chrome.synced_times(page, PHONE).len(), 2, "the copy is still in the range");
                assert!(!mac.shadow().applied.contains(&cid), "the clear is not marked done: its removal was not confirmed after the write");
                mac.round(now + MINUTE).await;
            } else {
                assert!(mac.shadow().applied.contains(&cid), "removed and confirmed");
            }
            assert_eq!(mac.chrome.synced_times(page, PHONE), vec![now - DAY], "removal_fails {removal_fails}: nothing inside the range is left");
            assert!(mac.shadow().applied.contains(&cid));
        }
    }

    #[tokio::test]
    async fn a_phones_visit_made_after_a_clear_shows_although_the_pages_tombstone_is_dated_after_its_slot() {
        let now = real_now();
        let page = "https://shop.example/item";
        let mut mac = joined(now, &[]).await;
        let (cid, cdoc) = clear_doc(PHONE, None, now - 3 * HOUR_MS, None, now - 3 * HOUR_MS);
        mac.client.inject_row(&cid, cdoc);
        // The phone visited an hour ago (its slot is clocked then); the page's tombstone, made for visits the clear hid, is dated after that.
        let visit = now - HOUR_MS;
        let (id, doc) = phone_record(PHONE, page, &[visit], 1, visit + MINUTE);
        let mut rec = HistoryRecord::deserialize(&doc["rec"]).unwrap();
        rec.deleted = Some(at(now - 30 * MINUTE, "50000000-0000-4000-8000-000000000002"));
        assert!(rec.is_dead(), "by the clocks the page is dead");
        mac.client.inject_row(&id, document(&rec));
        mac.round(now).await;
        assert_eq!(mac.chrome.synced_times(page, PHONE), vec![visit], "the visit is after the clear, so it is put into Chrome");
    }

    #[tokio::test]
    async fn a_url_deleted_between_the_batches_of_a_large_first_sync_is_not_uploaded_from_the_kept_read() {
        let now = real_now();
        let mut mac = Mac::new();
        let fragment_only = "https://own0.example/#frag";
        for i in 0..3_400 { mac.chrome.visit(&if i == 0 { fragment_only.to_owned() } else { format!("https://own{i}.example/") }, now - DAY + i); }
        let first = mac.batch(now).await.unwrap();
        assert!(first.more && first.staged == MAX_STAGE && mac.chrome.calls_of("visits") == 1);
        // The oldest page is staged in the second batch. The user deletes its address (it has a fragment: no clear can name it) before that.
        mac.chrome.user_clear(Some(now - DAY - 1), Some(now), Some(vec![fragment_only.to_owned()]), now);
        for i in 1..10 { if !mac.batch(now + i).await.unwrap().more { break } }
        assert!(mac.own_slot("https://own0.example/").is_none(), "the deleted visit is not uploaded");
        assert_eq!(mac.chrome.calls_of("visits"), 2, "the kept read was dropped and Chrome was read again");
        assert_eq!(mac.client.history_records().values().filter(|r| r.slots.contains_key(&mac.device())).count(), 3_399);
    }

    // ---- two Macs -------------------------------------------------------------------------------------------------------------------------

    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: usize) -> usize { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; (self.0 % n as u64) as usize }
    }

    /// `HISTORY_CONVERGE_SEEDS=<n>` runs seeds 0..n, `HISTORY_CONVERGE_FROM=<k>` starts at k (to replay one failing seed).
    fn seeds(default: u64) -> std::ops::Range<u64> {
        let var = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u64>().ok());
        var("HISTORY_CONVERGE_FROM").unwrap_or(0)..var("HISTORY_CONVERGE_SEEDS").unwrap_or(default)
    }

    /// A Mac's turn as the app runs it: fetch, a round (the user's deletions the browser reported are taken first), upload.
    async fn turn(server: &mut Server, mac: &mut Mac, now: i64) {
        server.pull(&mut mac.client);
        mac.round(now).await;
        server.push(&mut mac.client);
    }

    /// The pages every Mac may browse: several sites, with fragment variants.
    fn url_of(rng: &mut Rng) -> String {
        let n = rng.next(6);
        let base = format!("https://s{}.example/p{}", n % 3, n);
        if rng.next(4) == 0 { format!("{base}#f{}", rng.next(2)) } else { base }
    }

    /// Whether a clear (of the server's records, dead ones too) covers a visit of a page.
    fn clear_covers(server: &Server, page: &str, time: i64, live_only: bool, cutoff: i64) -> bool {
        server.0.iter().filter(|(id, _)| id.starts_with(CLEAR_PREFIX)).any(|(_, doc)| {
            let c = ClearRecord::deserialize(&doc["rec"]).unwrap();
            (!live_only || c.deleted.is_none() && c.to >= cutoff) && c.covers(page) && time >= c.from.unwrap_or(i64::MIN) && time <= c.to
        })
    }

    #[tokio::test]
    async fn two_macs_with_random_visits_clears_pauses_and_time_agree_and_then_stay_quiet() {
        // What the stories did, so that a test that passes by doing nothing is noticed.
        let (mut seen_synced, mut seen_remote_deletes, mut seen_tombstones, mut seen_aged, mut seen_mid, mut seen_paused, mut seen_late_cleanups) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        for seed in seeds(200) {
            let mut rng = Rng(seed * 2_654_435_761 + 1);
            let start = real_now() - 400 * DAY;
            let mut now = start;
            let mut server = Server::default();
            let mut macs = [Mac::new(), Mac::new()];
            // Visits the user deleted in a way that is not meant to reach the other Mac (an address with a fragment, "remove from history", a deletion
            // made while sync was off): the other Mac may keep the synced copy, and that is the safe side.
            let mut unsure: [BTreeSet<(String, i64)>; 2] = [BTreeSet::new(), BTreeSet::new()];
            let mut paused = [false, false];
            // Both Macs joined at the start of the story.
            for m in 0..2 { turn(&mut server, &mut macs[m], now).await; }
            for _ in 0..30 {
                for m in 0..2 {
                    for _ in 0..rng.next(4) {
                        now += 1 + rng.next(3 * MINUTE as usize) as i64;
                        let mut gone: Vec<(String, i64)> = Vec::new();
                        let mut propagates = true;
                        let was_paused = paused[m];
                        match rng.next(20) {
                            0..=7 => macs[m].chrome.visit(&url_of(&mut rng), now),
                            8 => macs[m].chrome.agent_visit(&url_of(&mut rng), now),
                            // A redirect-like chain: two pages with the very same time.
                            9 => { let (a, b) = (url_of(&mut rng), url_of(&mut rng)); macs[m].chrome.visit(&a, now); macs[m].chrome.visit(&b, now); }
                            10 => { let from = now - rng.next(2 * DAY as usize) as i64; gone = if rng.next(2) == 0 { macs[m].chrome.user_clear(Some(from), None, None, now) } else { macs[m].chrome.user_request(Some(from), None, now) }; }
                            // The history page's delete of an address (with its fragment, if it has one) for a day.
                            11 => { let url = url_of(&mut rng); let from = now - rng.next(3 * DAY as usize) as i64; gone = macs[m].chrome.user_clear(Some(from), Some(from + DAY), Some(vec![url]), now); propagates = false; }
                            12 => { let (a, b) = (now - rng.next(20 * DAY as usize) as i64, now - rng.next(10 * DAY as usize) as i64); if a < b { gone = macs[m].chrome.user_clear(Some(a), Some(b), None, now); } }
                            13 => { if rng.next(6) == 0 { gone = macs[m].chrome.user_request(None, None, now); } }
                            14 => { let url = url_of(&mut rng); gone = macs[m].chrome.user_remove_urls(vec![url], now); propagates = false; }
                            // The user clears a range at an awkward moment: while a batch of a phone's pages is being put in.
                            15 => { let k = macs[m].chrome.calls_of("add") + 1; macs[m].chrome.mid.borrow_mut().push(Mid { at_add: k, before_write: rng.next(2) == 0, from: Some(now - rng.next(30 * DAY as usize) as i64), to: None, pages: None }); }
                            // History sync is turned off and on again.
                            16 => {
                                if paused[m] { paused[m] = false; } else if rng.next(3) == 0 {
                                    // The app stages a deletion the moment it hears it, so what the user deleted before the switch went off is already in.
                                    macs[m].round(now).await;
                                    paused[m] = true;
                                    pause(&macs[m].vault, &macs[m].dir, macs[m].client.account_id(), now).unwrap();
                                    seen_paused += 1;
                                }
                            }
                            _ => macs[m].chrome.visit(&url_of(&mut rng), now),
                        }
                        // What the user deletes while history sync is off is not reported.
                        if paused[m] && was_paused { macs[m].chrome.heard.borrow_mut().clear(); propagates = false; }
                        if !propagates { unsure[m].extend(gone); }
                    }
                }
                // Sometimes a long quiet stretch: visits age out of the 90 days.
                if rng.next(5) == 0 { now += rng.next(60 * DAY as usize) as i64; }
                // A Mac sometimes misses a turn (offline): the other goes on alone. One that has history sync off does not run.
                for m in [0usize, 1, 0, 1] {
                    if rng.next(5) == 0 || paused[m] { continue }
                    now += MINUTE;
                    turn(&mut server, &mut macs[m], now).await;
                }
            }
            // Sync is turned on again everywhere, and the story settles.
            for _ in 0..6 { for m in [0usize, 1] { now += MINUTE; turn(&mut server, &mut macs[m], now).await; } }
            let cutoff = now - WINDOW_MS;
            let devices = [macs[0].device(), macs[1].device()];
            for (m, other) in [(0usize, 1usize), (1, 0)] {
                // Everything another Mac has in Chrome from this Mac is a visit this Mac still has: a deletion reached the other side.
                let keys: BTreeSet<String> = macs[m].chrome.visits.borrow().iter().chain(macs[other].chrome.visits.borrow().iter()).map(|v| page_key(&v.url)).collect();
                for key in &keys {
                    let mine = macs[m].chrome.own_times(key);
                    for t in macs[other].chrome.synced_times(key, &devices[m]) {
                        assert!(t < cutoff || mine.contains(&t) || unsure[m].contains(&(key.clone(), t)), "seed {seed}: Mac {other} still shows a visit of Mac {m} that Mac {m} deleted: {key}");
                    }
                    // Mac m's latest ten visits of the page in the window that no clear covers are in the other Chrome.
                    let latest: Vec<i64> = mine.iter().copied().filter(|t| *t >= cutoff && !clear_covers(&server, key, *t, false, cutoff)).rev().take(VISITS_PER_SLOT).collect();
                    let there = macs[other].chrome.synced_times(key, &devices[m]);
                    let unlisted = latest.iter().any(|t| unsure[other].contains(&(key.clone(), *t)));
                    assert!(unlisted || latest.iter().all(|t| there.contains(t) || clear_covers(&server, key, *t, false, cutoff)), "seed {seed}: Mac {other} misses visits of Mac {m} on {key}: {latest:?} vs {there:?}");
                    // The slot on the server is Chrome's own history, less what a clear covers.
                    if let Some(slot) = macs[m].own_slot(key) {
                        let inside: Vec<i64> = mine.iter().copied().filter(|t| *t >= cutoff && !clear_covers(&server, key, *t, true, cutoff)).collect();
                        if !inside.is_empty() && !unsure[m].iter().any(|(k, _)| k == key) {
                            assert_eq!((slot.count, slot.visits.clone()), (inside.len() as i64, inside[inside.len().saturating_sub(10)..].to_vec()), "seed {seed}: Mac {m}'s slot of {key}");
                        }
                    }
                }
            }
            for m in [0usize, 1] {
                // No synced visit is left that a live clear covers: not one a write put in while the clear was being made, not one put in while this Mac was off.
                for v in macs[m].chrome.visits.borrow().iter().filter(|v| v.origin.is_some()) {
                    assert!(v.ms < cutoff || !clear_covers(&server, &page_key(&v.url), v.ms, true, cutoff), "seed {seed}: Mac {m} still has a synced visit a clear covers: {} {}", v.url, v.ms);
                }
                // The engine deleted nothing a clear does not name.
                for (key, ms, own) in macs[m].chrome.engine_deleted.borrow().iter() {
                    assert!(clear_covers(&server, key, *ms, false, cutoff), "seed {seed}: Mac {m} deleted {} visit {key} at {ms} that no clear covers", if *own { "an own" } else { "a synced" });
                }
                seen_synced += macs[m].chrome.visits.borrow().iter().filter(|v| v.origin.is_some()).count();
                seen_remote_deletes += macs[m].chrome.calls_of("delete");
                seen_aged += macs[m].chrome.visits.borrow().iter().filter(|v| v.ms < cutoff).count();
                seen_late_cleanups += macs[m].chrome.engine_deleted.borrow().iter().filter(|(_, _, own)| !own).count();
            }
            seen_mid += macs.iter().map(|m| m.chrome.calls_of("add")).sum::<usize>().min(1);
            seen_tombstones += macs[0].client.history_records().values().filter(|r| r.is_dead()).count();
            // A settled Mac is quiet: nothing staged, nothing sent to Chrome.
            for m in [0usize, 1] {
                server.pull(&mut macs[m].client);
                let (adds, deletes) = (macs[m].chrome.calls_of("add"), macs[m].chrome.calls_of("delete"));
                now += MINUTE;
                assert_eq!(macs[m].round(now).await, 0, "seed {seed}: Mac {m} is quiet");
                assert_eq!((macs[m].chrome.calls_of("add"), macs[m].chrome.calls_of("delete")), (adds, deletes), "seed {seed}: Mac {m} sends nothing to Chrome");
            }
            // No record that shows visits is a tombstone, and no record without visits is alive.
            for (id, rec) in macs[0].client.history_records() {
                let ranges: Vec<(Option<i64>, i64)> = macs[0].client.clear_rows().values().filter(|(c, _)| c.deleted.is_none() && c.covers(&rec.page)).map(|(c, _)| (c.from, c.to)).collect();
                assert_eq!(shown(&rec, &ranges, cutoff).is_empty(), rec.is_dead(), "seed {seed}: {id} tombstone does not follow what is shown");
            }
        }
        if std::env::var("HISTORY_CONVERGE_SEEDS").is_err() {
            assert!(seen_synced > 100 && seen_remote_deletes > 50 && seen_tombstones > 50 && seen_paused > 50, "the stories did too little: {seen_synced} synced visits, {seen_remote_deletes} clears applied, {seen_tombstones} tombstones, {seen_paused} pauses");
        }
        eprintln!("history stories: {seen_synced} synced visits, {seen_remote_deletes} clears applied, {seen_tombstones} tombstones, {seen_aged} visits past the window, {seen_paused} pauses, {seen_mid} stories with writes, {seen_late_cleanups} synced visits removed by clears");
    }
}
