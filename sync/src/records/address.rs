//! `address` records (design 5.6, 5.7, 5.11), wire-compatible with the iOS (`TabRipple/Sync/V2`) and Android (`android/core`) clients.
//!
//! `{"fields": {"NAME_FULL": {"v": "...", "t": "<HLC>"}, ...}, "lastUsedAt": ms, "deleted": "<HLC>"}`, id `ad.<UUID>`. Field names are Chromium
//! `FieldType` names and the set is open: names this client does not know are kept in the record and never touched.
//!
//! Chrome's address profiles (the `TabRippleSync` domain's `getAddresses`) are the local side; `Client::plan_addresses` compares them with the
//! replica and a shadow of the last projection and returns the Chrome edits to make. Nothing here logs or formats a field value.
//!
//! Rules (the ones agreed across the platforms):
//!  * Two addresses are the same when their fields are equal after `normalize_value`: NFC, trimmed and whitespace-collapsed text, e-mail
//!    case-folded, phone numbers stripped of spaces, hyphens, dots and parentheses only.
//!  * A value is sent only up to 1,024 UTF-8 bytes and received up to 4,096.
//!  * An edit touches only the fields the user changed; every field has its own clock; the later clock wins; `lastUsedAt` takes the larger value.
//!  * A tombstone is beaten by any field edited after it (revival). A record whose fields are all empty is hidden: it is neither shown nor added
//!    to Chrome, and two such records are never merged.
//!  * Of several live records for one address the smaller id keeps the merged fields and the others get a tombstone.
use super::password::{Lww, digest, hlc, lww_ms};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use tabripple_core::sync_cdp::{ADDRESS_FIELDS, Address, AddressField};

pub(super) const KIND: &str = "address";
pub(super) const PREFIX: &str = "ad.";
/// The longest value (UTF-8 bytes) this client sends, and the longest it accepts.
pub const MAX_SEND_BYTES: usize = 1024;
pub const MAX_RECEIVE_BYTES: usize = 4096;
const MAX_FIELDS: usize = 64;
const MAX_NAME: usize = 64;
/// A newer Chrome use date than the record's is only worth a write when it is this much newer (autofill makes one on every fill).
const USED_THRESHOLD_MS: i64 = 24 * 60 * 60 * 1000;
const EMAIL: &str = "EMAIL_ADDRESS";
const PHONE: &str = "PHONE_HOME_WHOLE_NUMBER";

/// The encrypted `rec` of an address record. Field names and JSON shapes are the iOS and Android ones exactly.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressRecord {
    pub fields: BTreeMap<String, Lww>,
    #[serde(default)]
    pub last_used_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
}

impl fmt::Debug for AddressRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "AddressRecord(<redacted>)") }
}

impl AddressRecord {
    /// The latest field clock ("" when there are no fields).
    pub fn latest_edit(&self) -> &str { self.fields.values().map(|f| f.t.as_str()).max().unwrap_or("") }

    /// A tombstone loses to any field edited after it.
    pub fn is_alive(&self) -> bool { self.deleted.as_deref().is_none_or(|d| self.latest_edit() > d) }

    /// The text of every non-empty field.
    pub fn values(&self) -> BTreeMap<String, String> {
        self.fields.iter().filter(|(_, f)| !f.v.is_empty()).map(|(k, f)| (k.clone(), f.v.clone())).collect()
    }

    /// No field holds text: the record stays but is not shown.
    pub fn is_hidden(&self) -> bool { self.fields.values().all(|f| f.v.trim().is_empty()) }

    /// Per field the later clock, `lastUsedAt` the larger value, the later tombstone (iOS `SyncAddressRecord.merged`, Android `AddressRecord.merged`).
    pub fn merged(&self, other: &Self) -> Self {
        let mut fields = self.fields.clone();
        for (name, theirs) in &other.fields {
            match fields.get(name) {
                Some(mine) if mine.t >= theirs.t => {}
                _ => { fields.insert(name.clone(), theirs.clone()); }
            }
        }
        Self { fields, last_used_at: self.last_used_at.max(other.last_used_at), deleted: self.deleted.clone().max(other.deleted.clone()) }
    }

    fn timestamps(&self) -> impl Iterator<Item = &str> { self.fields.values().map(|f| f.t.as_str()).chain(self.deleted.as_deref()) }
}

/// One value as it is compared for "the same address": NFC, trimmed with inner whitespace runs collapsed, then e-mail lowercase and phone
/// numbers stripped of whitespace, hyphens, dots and parentheses (digits and `+ , # *` stay).
pub fn normalize_value(field: &str, value: &str) -> String {
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc().normalize(value);
    let collapsed = nfc.split(is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    match field {
        EMAIL => collapsed.to_lowercase(),
        PHONE => collapsed.chars().filter(|c| !is_space(*c) && !matches!(c, '-' | '.' | '(' | ')')).collect(),
        _ => collapsed,
    }
}

/// Java's `[\s\p{Z}]`: ASCII whitespace and every Unicode separator, but not U+0085 (a control character).
fn is_space(c: char) -> bool { c.is_whitespace() && c != '\u{85}' }

/// The fields compared for "the same address" (empty ones dropped).
pub fn normalize(fields: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    fields.iter().map(|(k, v)| (k.clone(), normalize_value(k, v))).filter(|(_, v)| !v.is_empty()).collect()
}

fn sendable(value: &str) -> bool { value.len() <= MAX_SEND_BYTES }

const COUNTRY: &str = "ADDRESS_HOME_COUNTRY";

/// The names (lower case) people and the phones' free-text field use for a country, by ISO 3166 code. Chrome's profile takes only the two-letter
/// code, so a name is mapped here and a name not in the list is left out of the Chrome write.
const COUNTRY_NAMES: [(&str, &[&str]); 12] = [
    ("KR", &["대한민국", "한국", "남한", "south korea", "korea", "republic of korea", "korea, republic of", "korea (south)", "rok"]),
    ("US", &["미국", "미합중국", "united states", "united states of america", "usa", "u.s.", "u.s.a.", "america"]),
    ("JP", &["일본", "일본국", "japan", "nippon"]),
    ("CN", &["중국", "중화인민공화국", "china", "people's republic of china", "prc", "mainland china"]),
    ("TW", &["대만", "타이완", "taiwan"]),
    ("HK", &["홍콩", "hong kong"]),
    ("GB", &["영국", "united kingdom", "uk", "u.k.", "great britain", "england"]),
    ("CA", &["캐나다", "canada"]),
    ("AU", &["호주", "오스트레일리아", "australia"]),
    ("DE", &["독일", "germany", "deutschland"]),
    ("FR", &["프랑스", "france"]),
    ("VN", &["베트남", "vietnam", "viet nam"]),
];

/// The two-letter code Chrome takes for a country value: a code as it is (upper case), a well-known name mapped, anything else `None`.
pub fn chrome_country(value: &str) -> Option<String> {
    let text = normalize_value(COUNTRY, value);
    if text.chars().count() == 2 && text.chars().all(|c| c.is_ascii_alphabetic()) { return Some(text.to_ascii_uppercase()) }
    let lower = text.to_lowercase();
    COUNTRY_NAMES.iter().find(|(_, names)| names.contains(&lower.as_str())).map(|(code, _)| (*code).to_owned())
}

/// What Chrome is told for a field of a record: the value itself, except the country, which becomes its code. `None`: Chrome cannot take it
/// (the field is left out of the write and the record keeps its value, so the rest of the address still reaches Chrome). An empty country is not
/// text Chrome cannot take but no country: it clears Chrome's.
fn chrome_value(name: &str, value: &str) -> Option<String> {
    if name != COUNTRY { return Some(value.to_owned()) }
    if normalize_value(name, value).is_empty() { return Some(String::new()) }
    chrome_country(value)
}

/// Whether Chrome's text and the record's text of a field are the same value: equal after the agreed normalization, or (the country) the record
/// names the country the code stands for.
fn equivalent(name: &str, chrome: &str, record: &str) -> bool {
    normalize_value(name, chrome) == normalize_value(name, record)
        || name == COUNTRY && chrome_country(record).zip(chrome_country(chrome)).is_some_and(|(a, b)| a == b)
}

/// The fields compared to bind a Chrome profile to a record that holds the same address: like `normalize`, with the country as its code.
fn binding_key(fields: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut key = normalize(fields);
    if let Some(code) = key.get(COUNTRY).and_then(|v| chrome_country(v)) { key.insert(COUNTRY.into(), code); }
    key
}

/// Accepts the `address` envelopes this client can read: id, field count and names, value sizes, clocks.
pub(super) fn valid(id: &str, doc: &Value) -> bool {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Some(uuid) = id.strip_prefix(PREFIX) else { return false };
    if uuid::Uuid::parse_str(uuid).is_err() { return false }
    let Ok(r) = AddressRecord::deserialize(&doc["rec"]) else { return false };
    let now = now().unwrap_or(0);
    let clock_ok = |t: &str| t.splitn(3, '-').nth(2).is_some_and(|node| session::clock(t, node, now));
    r.fields.len() <= MAX_FIELDS
        && r.fields.iter().all(|(name, f)| (1..=MAX_NAME).contains(&name.chars().count()) && f.v.len() <= MAX_RECEIVE_BYTES)
        && (0..=now.saturating_add(86_400_000)).contains(&r.last_used_at)
        && r.timestamps().all(clock_ok)
}

/// Merge a pending local edit with the server's current row (field by field). `None`: the server row already has everything.
pub(super) fn merge(next: &Value, old: &Value) -> Option<Value> {
    let (Ok(mine), Ok(theirs)) = (AddressRecord::deserialize(&next["rec"]), AddressRecord::deserialize(&old["rec"])) else { return None };
    if old["writeMin"].as_u64().is_none_or(|n| n > 2) { return None }
    let merged = theirs.merged(&mine);
    // Start from the server row so fields this client does not know survive the edit.
    let mut doc = old.clone();
    let Ok(mut fields) = serde_json::to_value(&merged) else { return None };
    // Fields this client does not know inside a field's own `{v, t}` survive too, from either copy (the field that wins replaces the other whole).
    super::keep_unknown(&mut fields, &old["rec"], &next["rec"], merged.deleted.is_some());
    let (Some(out), Value::Object(fields)) = (doc["rec"].as_object_mut(), fields) else { return None };
    out.remove("deleted");
    out.extend(fields);
    (doc["rec"] != old["rec"]).then_some(doc)
}

/// Whether the envelope should carry the `deleted` flag: tombstoned and not revived by a later edit.
pub(super) fn dead(doc: &Value) -> bool { AddressRecord::deserialize(&doc["rec"]).is_ok_and(|r| !r.is_alive()) }

fn document(rec: &AddressRecord) -> Value { json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec}) }

/// One of Chrome's address profiles as the engine sees it: the synced fields (non-empty ones only), modification and last-use times.
#[derive(Clone, PartialEq)]
pub struct LocalAddress {
    pub guid: String,
    pub fields: BTreeMap<String, String>,
    pub modified_ms: i64,
    pub used_ms: i64,
}

impl fmt::Debug for LocalAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "LocalAddress({}, <redacted>)", self.guid) }
}

impl LocalAddress {
    pub fn from_chrome(a: &Address) -> Self {
        let fields = ADDRESS_FIELDS.iter().filter_map(|name| Some((name.to_string(), a.get(name).to_owned())).filter(|(_, v)| !v.is_empty())).collect();
        Self { guid: a.guid.to_ascii_lowercase(), fields, modified_ms: a.date_modified as i64, used_ms: a.date_last_used as i64 }
    }

    fn get(&self, name: &str) -> &str { self.fields.get(name).map_or("", String::as_str) }
}

/// What this Mac last projected for each Chrome profile, without values: for every synced field a digest of what Chrome held and the clock the
/// record's field had. A field edited in Chrome since then differs by digest; a field edited elsewhere differs by clock. Stored encrypted next to the replica.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AddressShadow(pub BTreeMap<String, Bound>);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Bound {
    /// The record this Chrome profile is the local copy of (`ad.<uuid>`; the uuid is the profile's guid unless the profile was adopted).
    pub record: String,
    pub fields: BTreeMap<String, Seen>,
    /// Chrome's last-use time of the profile (Unix ms) when it was last projected. A use after that is worth a write; a profile Chrome just
    /// created (its creation counts as a use) is not a use.
    #[serde(default)]
    pub used: i64,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// SHA-256 of the field's value in Chrome ("" digests as the empty string's).
    pub local: String,
    /// The clock of the record's field ("" when the record had none).
    pub t: String,
}

impl fmt::Debug for AddressShadow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "AddressShadow({} profiles)", self.0.len()) }
}

/// A Chrome edit to make, with the profile's values as this round read them (the precondition) and the record it belongs to.
#[derive(Clone, PartialEq)]
pub enum AddressOp {
    /// Set these fields (an empty value clears one). A guid Chrome does not have yet is created.
    Save { guid: String, record: String, values: Vec<(String, String)>, expected: Option<Vec<(String, String)>> },
    Remove { guid: String, record: String, expected: Vec<(String, String)> },
}

impl fmt::Debug for AddressOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddressOp::Save { guid, .. } => write!(f, "Save({guid}, <redacted>)"),
            AddressOp::Remove { guid, .. } => write!(f, "Remove({guid}, <redacted>)"),
        }
    }
}

impl AddressOp {
    pub fn guid(&self) -> &str { match self { AddressOp::Save { guid, .. } | AddressOp::Remove { guid, .. } => guid } }

    pub fn save_fields(values: &[(String, String)]) -> Vec<AddressField> { values.iter().map(|(n, v)| AddressField::new(n, v)).collect() }
}

/// The result of one plan: Chrome edits (removals first), the shadow if every edit takes effect, and how many records were staged.
#[derive(Debug)]
pub struct AddressPlan {
    pub ops: Vec<AddressOp>,
    pub shadow: AddressShadow,
    pub staged: usize,
}

impl AddressPlan {
    /// The shadow to keep once the ops ran. `read_back[i]` is the profile as Chrome returned it after `ops[i]` (a save), `Some(None)` is a removal
    /// that took effect, `None` an edit Chrome refused or that never ran. Only an edit that landed moves its profile to the new projection:
    /// a refused add leaves no shadow (it is tried again and never read as a deletion), a refused update or removal keeps the profile as it was.
    pub fn settle(&self, previous: &AddressShadow, read_back: &[Option<Option<Address>>]) -> AddressShadow {
        let mut next = self.shadow.clone();
        for (i, op) in self.ops.iter().enumerate() {
            let guid = op.guid();
            match (op, read_back.get(i).cloned().flatten()) {
                (AddressOp::Remove { .. }, Some(_)) => { next.0.remove(guid); }
                (AddressOp::Save { values, .. }, Some(Some(address))) => {
                    // The fields this edit wrote are projected as Chrome holds them now: whatever it reformatted does not read as a local edit later.
                    // The other fields keep the value this round read, so a change the user made to them meanwhile is still an edit next round.
                    if let Some(bound) = next.0.get_mut(guid) {
                        for (name, _) in values { if let Some(seen) = bound.fields.get_mut(name) { seen.local = digest(address.get(name)); } }
                        bound.used = address.date_last_used as i64;
                    }
                }
                _ => match previous.0.get(guid) {
                    Some(old) => { next.0.insert(guid.to_owned(), old.clone()); }
                    None => { next.0.remove(guid); }
                },
            }
        }
        next
    }
}

impl Client {
    /// Every address row (a pending local edit in place of the stored row), dead and hidden ones included.
    fn address_rows(&self) -> BTreeMap<String, AddressRecord> {
        let ids: BTreeSet<&String> = self.replica.rows.keys().chain(self.replica.data_pending.keys()).filter(|id| id.starts_with(PREFIX)).collect();
        ids.into_iter().filter_map(|id| {
            let doc = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc))?;
            if !valid(id, doc) { return None }
            Some((id.clone(), AddressRecord::deserialize(&doc["rec"]).ok()?))
        }).collect()
    }

    /// Live, visible address records (for display and tests): equal addresses are merged into the one with the smallest id.
    pub fn addresses(&self) -> Vec<(String, AddressRecord)> {
        let rows = self.address_rows();
        let mut groups: BTreeMap<BTreeMap<String, String>, Vec<&String>> = BTreeMap::new();
        for (id, rec) in rows.iter().filter(|(_, r)| r.is_alive() && !r.is_hidden()) { groups.entry(normalize(&rec.values())).or_default().push(id); }
        groups.into_values().map(|ids| (ids[0].clone(), ids[1..].iter().fold(rows[ids[0]].clone(), |acc, id| acc.merged(&rows[*id])))).collect()
    }

    fn address_writable(&self, id: &str) -> bool {
        self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)).is_none_or(|doc| doc["writeMin"].as_u64().is_some_and(|n| n <= 2))
    }

    fn stage_address(&mut self, id: &str, rec: &AddressRecord) {
        let mut doc = document(rec);
        // Fields this client does not know stay as the stored copy has them.
        if let Some(old) = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)) { extensions(&mut doc, old); }
        self.replica.data_pending.insert(id.into(), doc);
    }

    /// Compare Chrome's address profiles with the replica: stage the record edits (uploaded by `flush_data`) and return the Chrome edits.
    /// `local` is the whole `get_addresses` list; `shadow` is what the last plan left. Call at most one plan per sync round, after the replica was
    /// fetched. A profile gets at most one Chrome edit per round, with all its changed fields in it.
    pub fn plan_addresses(&mut self, local: &[LocalAddress], shadow: &AddressShadow, now: i64) -> Result<AddressPlan> {
        let device = self.device_id().to_owned();
        let mut staged = 0usize;
        let mut rows = self.address_rows();
        // A clock after everything the record has, so the edit wins over every field it replaces (and a tombstone over every field).
        let after = |rec: &AddressRecord| hlc(now.max(lww_ms(rec.latest_edit().max(rec.deleted.as_deref().unwrap_or(""))) + 1), &device);
        let stage = |client: &mut Client, rows: &mut BTreeMap<String, AddressRecord>, staged: &mut usize, id: &str, rec: AddressRecord| {
            client.stage_address(id, &rec);
            rows.insert(id.into(), rec);
            *staged += 1;
        };

        // 1. Several live records for one address: the smallest id keeps the merged fields, the others get a tombstone.
        let mut groups: BTreeMap<BTreeMap<String, String>, Vec<String>> = BTreeMap::new();
        for (id, rec) in rows.iter().filter(|(_, r)| r.is_alive() && !r.is_hidden()) { groups.entry(normalize(&rec.values())).or_default().push(id.clone()); }
        for ids in groups.values().filter(|ids| ids.len() > 1) {
            if !ids.iter().all(|id| self.address_writable(id)) { continue }
            let canonical = ids[1..].iter().fold(rows[&ids[0]].clone(), |acc, id| acc.merged(&rows[id]));
            for id in &ids[1..] {
                let mut gone = rows[id].clone();
                gone.deleted = Some(after(&gone));
                stage(self, &mut rows, &mut staged, id, gone);
            }
            if canonical != rows[&ids[0]] { stage(self, &mut rows, &mut staged, &ids[0].clone(), canonical); }
        }

        let mut next = AddressShadow::default();
        let (mut removes, mut saves) = (Vec::new(), Vec::new());
        let mut claimed: BTreeSet<String> = BTreeSet::new(); // record ids that have a Chrome profile this round
        let local: Vec<&LocalAddress> = local.iter().filter(|a| !a.fields.is_empty()).collect();
        let by_guid: BTreeMap<&str, &LocalAddress> = local.iter().map(|a| (a.guid.as_str(), *a)).collect();
        let live_ids_by = |rows: &BTreeMap<String, AddressRecord>, key: fn(&BTreeMap<String, String>) -> BTreeMap<String, String>| -> BTreeMap<BTreeMap<String, String>, String> {
            rows.iter().filter(|(_, r)| r.is_alive() && !r.is_hidden()).map(|(id, r)| (key(&r.values()), id.clone())).fold(BTreeMap::new(), |mut acc, (k, id)| {
                acc.entry(k).and_modify(|e: &mut String| if id < *e { *e = id.clone() }).or_insert(id);
                acc
            })
        };
        let live_ids = |rows: &BTreeMap<String, AddressRecord>| live_ids_by(rows, normalize);

        // 2. Profiles Chrome had when this Mac last projected them and no longer has: the user deleted them. The record gets a tombstone
        //    (once: a dead record needs nothing). A record that is absent from the replica is left alone: absence proves nothing.
        for (guid, bound) in shadow.0.iter().filter(|(guid, _)| !by_guid.contains_key(guid.as_str())) {
            // Another Chrome profile is still a copy of the same record (two profiles bound to it): the user deleted one copy, not the address.
            if shadow.0.iter().any(|(other, b)| b.record == bound.record && by_guid.contains_key(other.as_str())) { continue }
            if let Some(rec) = rows.get(&bound.record).filter(|r| r.is_alive()).cloned() {
                if !self.address_writable(&bound.record) { next.0.insert(guid.clone(), bound.clone()); continue }
                let mut gone = rec.clone();
                gone.deleted = Some(after(&rec));
                stage(self, &mut rows, &mut staged, &bound.record, gone);
            }
        }

        // 3. Every Chrome profile.
        let by_normalized = live_ids_by(&rows, binding_key);
        for p in &local {
            let mut bound = shadow.0.get(&p.guid).cloned().or_else(|| {
                // Not projected before: it is the local copy of the record with its guid, or of the one that holds the same address.
                let own = format!("{PREFIX}{}", p.guid);
                let record = if rows.contains_key(&own) { Some(own) } else { by_normalized.get(&binding_key(&p.fields)).cloned() };
                record.filter(|id| !claimed.contains(id) && !shadow.0.values().any(|b| &b.record == id)).map(|record| Bound { record, fields: BTreeMap::new(), used: 0 })
            });
            // The record of this profile is a tombstone, but a live record holds the very same address: it is a duplicate the engine merged (5.6),
            // not a deletion. The profile is never removed for it: it is bound to the surviving record (only the synced fields are compared and
            // written, whatever else the profile holds stays), also when the survivor already has a profile of its own: both are copies of the
            // record, each is kept up to date with it, and neither is removed for no longer matching it by value.
            if let Some(old) = bound.as_ref().filter(|b| rows.get(&b.record).is_some_and(|r| !r.is_alive())) {
                let by_value = by_normalized.get(&binding_key(&p.fields)).filter(|id| **id != old.record).cloned();
                // The survivor was edited since (a phone changed it), so the profile no longer matches it by value. It is still the copy of the
                // same address when it is unchanged here and another profile, still in Chrome, held exactly the same text when both were last
                // projected and is bound to a live record: the one the duplicates were merged into.
                let unedited_twin = || {
                    let unedited = !old.fields.is_empty() && ADDRESS_FIELDS.iter().all(|n| old.fields.get(*n).is_some_and(|s| s.local == digest(p.get(n))));
                    if !unedited { return None }
                    shadow.0.iter().filter(|(guid, _)| **guid != p.guid && by_guid.contains_key(guid.as_str()))
                        .filter(|(_, q)| ADDRESS_FIELDS.iter().all(|n| q.fields.get(*n).map(|s| &s.local) == old.fields.get(*n).map(|s| &s.local)))
                        .filter_map(|(guid, q)| Some(next.0.get(guid).map_or(&q.record, |b| &b.record)).filter(|record| rows.get(*record).is_some_and(|r| r.is_alive() && !r.is_hidden())))
                        .min().cloned()
                };
                if let Some(record) = by_value.or_else(unedited_twin) {
                    claimed.insert(record.clone());
                    bound = Some(Bound { record, fields: old.fields.clone(), used: old.used });
                }
            }
            let Some(bound) = bound else {
                // A new address: a record of its own (id = the profile's guid).
                let Ok(_) = uuid::Uuid::parse_str(&p.guid) else { continue };
                let id = format!("{PREFIX}{}", p.guid);
                let t = hlc(now, &device);
                let fields: BTreeMap<String, Lww> = p.fields.iter().filter(|(_, v)| sendable(v)).map(|(k, v)| (k.clone(), Lww { v: v.clone(), t: t.clone() })).collect();
                if fields.is_empty() { continue }
                let rec = AddressRecord { fields, last_used_at: p.used_ms.max(0), deleted: None };
                next.0.insert(p.guid.clone(), Bound { record: id.clone(), fields: ADDRESS_FIELDS.iter().map(|n| (n.to_string(), Seen { local: digest(p.get(n)), t: if rec.fields.contains_key(*n) { t.clone() } else { String::new() } })).collect(), used: p.used_ms });
                claimed.insert(id.clone());
                stage(self, &mut rows, &mut staged, &id, rec);
                continue;
            };
            claimed.insert(bound.record.clone());
            let Some(rec) = rows.get(&bound.record).cloned() else {
                // The record is not in the replica (a tombstone that was cleaned up, or a lost row): put it back from the profile. Nothing is deleted.
                let t = hlc(now, &device);
                let fields: BTreeMap<String, Lww> = p.fields.iter().filter(|(_, v)| sendable(v)).map(|(k, v)| (k.clone(), Lww { v: v.clone(), t: t.clone() })).collect();
                if fields.is_empty() { continue }
                next.0.insert(p.guid.clone(), Bound { record: bound.record.clone(), fields: ADDRESS_FIELDS.iter().map(|n| (n.to_string(), Seen { local: digest(p.get(n)), t: if fields.contains_key(*n) { t.clone() } else { String::new() } })).collect(), used: p.used_ms });
                stage(self, &mut rows, &mut staged, &bound.record, AddressRecord { fields, last_used_at: p.used_ms.max(0), deleted: None });
                continue;
            };
            let writable = self.address_writable(&bound.record);
            let first_projection = bound.fields.is_empty();
            let seen_of = |name: &str| bound.fields.get(name).cloned().unwrap_or(Seen { local: digest(p.get(name)), t: rec.fields.get(name).map_or_else(String::new, |f| f.t.clone()) });
            // What Chrome's profile changed since the last projection, by field.
            let local_changed = |name: &str| !first_projection && digest(p.get(name)) != seen_of(name).local;
            let expected: Vec<(String, String)> = ADDRESS_FIELDS.iter().map(|n| (n.to_string(), p.get(n).to_owned())).collect();

            if !rec.is_alive() {
                // A tombstone nothing newer has revived: an edit made in Chrome since the last projection revives the address (all differing fields
                // are written with a fresh clock, like the phones); otherwise the deletion reaches Chrome.
                // An edit counts only when it was made after the deletion: an older offline edit does not bring back what a phone deleted later.
                let tomb_ms = lww_ms(rec.deleted.as_deref().unwrap_or(""));
                let edited = p.modified_ms > tomb_ms && (first_projection || ADDRESS_FIELDS.iter().any(|n| local_changed(n)));
                if edited && writable {
                    let t = after(&rec);
                    let mut revived = rec.clone();
                    for name in ADDRESS_FIELDS {
                        let (chrome, record) = (p.get(name), rec.fields.get(name).map_or("", |f| f.v.as_str()));
                        if !equivalent(name, chrome, record) && sendable(chrome) { revived.fields.insert(name.to_string(), Lww { v: chrome.to_owned(), t: t.clone() }); }
                    }
                    revived.last_used_at = revived.last_used_at.max(p.used_ms);
                    next.0.insert(p.guid.clone(), Bound { record: bound.record.clone(), fields: ADDRESS_FIELDS.iter().map(|n| (n.to_string(), Seen { local: digest(p.get(n)), t: revived.fields.get(*n).map_or_else(String::new, |f| f.t.clone()) })).collect(), used: p.used_ms });
                    stage(self, &mut rows, &mut staged, &bound.record, revived);
                } else if !edited {
                    removes.push(AddressOp::Remove { guid: p.guid.clone(), record: bound.record.clone(), expected });
                    next.0.insert(p.guid.clone(), bound.clone());
                } else { next.0.insert(p.guid.clone(), bound.clone()); }
                continue;
            }

            if rec.is_hidden() && !ADDRESS_FIELDS.iter().any(|n| local_changed(n)) && !first_projection {
                // Another device emptied every field: the address is hidden there, so it leaves Chrome too (and comes back if it is filled in again).
                removes.push(AddressOp::Remove { guid: p.guid.clone(), record: bound.record.clone(), expected });
                next.0.insert(p.guid.clone(), bound.clone());
                continue;
            }

            let mut edited = rec.clone();
            let t = after(&rec);
            let mut values: Vec<(String, String)> = Vec::new();
            let mut seen_next: BTreeMap<String, Seen> = BTreeMap::new();
            for name in ADDRESS_FIELDS {
                let chrome = p.get(name);
                let (record, record_t) = rec.fields.get(name).map_or(("", ""), |f| (f.v.as_str(), f.t.as_str()));
                let same = equivalent(name, chrome, record);
                let seen = seen_of(name);
                let remote_changed = !first_projection && record_t != seen.t;
                let mut field_t = record_t.to_owned();
                if first_projection && !same {
                    // The profile and the record were never compared (a lost shadow, or a profile that has the record's guid): Chrome's text is kept.
                    if sendable(chrome) && writable { edited.fields.insert(name.to_string(), Lww { v: chrome.to_owned(), t: t.clone() }); field_t = t.clone(); }
                } else if local_changed(name) {
                    // The user changed this field in Chrome: it is written, with a clock after the record's (it wins over a change made elsewhere at the same time).
                    if !same && sendable(chrome) && writable { edited.fields.insert(name.to_string(), Lww { v: chrome.to_owned(), t: t.clone() }); field_t = t.clone(); }
                } else if remote_changed && !same {
                    // Changed elsewhere and not touched in Chrome: Chrome gets the record's text. A country Chrome cannot take (free text that is
                    // no known name) is left out: the rest of the address still goes, the record keeps its text, and Chrome keeps its own.
                    if let Some(value) = chrome_value(name, record) { values.push((name.to_string(), value)); }
                }
                seen_next.insert(name.to_string(), Seen { local: digest(values.iter().find(|(n, _)| n == name).map_or(chrome, |(_, v)| v.as_str())), t: field_t });
            }
            // A use since the last projection raises the record's `lastUsedAt` (the larger value wins): by itself only when it is a day newer.
            let used_since = !first_projection && p.used_ms > bound.used;
            if used_since && p.used_ms > rec.last_used_at && (p.used_ms > rec.last_used_at + USED_THRESHOLD_MS || edited != rec) && writable {
                edited.last_used_at = p.used_ms;
            }
            if edited != rec { stage(self, &mut rows, &mut staged, &bound.record, edited); }
            next.0.insert(p.guid.clone(), Bound { record: bound.record.clone(), fields: seen_next, used: p.used_ms });
            if !values.is_empty() {
                // Only the fields this edit writes are conditions: a change the user makes to another field meanwhile is not overwritten
                // (the bridge writes into the profile as it is when the edit runs) and is seen as an edit next round.
                let expected = values.iter().map(|(n, _)| (n.clone(), p.get(n).to_owned())).collect();
                saves.push(AddressOp::Save { guid: p.guid.clone(), record: bound.record.clone(), values, expected: Some(expected) });
            }
        }

        // 4. Live, visible records no Chrome profile is the copy of: Chrome gets a new profile with the record's guid.
        let local_guids: BTreeSet<&str> = by_guid.keys().copied().collect();
        let live = live_ids(&rows);
        for id in live.values().filter(|id| !claimed.contains(*id)) {
            let guid = id.trim_start_matches(PREFIX).to_ascii_lowercase();
            if local_guids.contains(guid.as_str()) || shadow.0.contains_key(&guid) { continue }
            let rec = &rows[id];
            let values: Vec<(String, String)> = rec.fields.iter().filter(|(name, f)| ADDRESS_FIELDS.contains(&name.as_str()) && !f.v.is_empty()).filter_map(|(n, f)| Some((n.clone(), chrome_value(n, &f.v)?))).collect();
            if values.is_empty() { continue }
            // Projected once Chrome took it: the shadow gets the profile as Chrome returns it.
            let fields = ADDRESS_FIELDS.iter().map(|n| (n.to_string(), Seen { local: digest(values.iter().find(|(name, _)| name == n).map_or("", |(_, v)| v.as_str())), t: rec.fields.get(*n).map_or_else(String::new, |f| f.t.clone()) })).collect();
            next.0.insert(guid.clone(), Bound { record: id.clone(), fields, used: 0 });
            saves.push(AddressOp::Save { guid, record: id.clone(), values, expected: None });
        }
        removes.extend(saves);
        Ok(AddressPlan { ops: removes, shadow: next, staged })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE_NODE: &str = "20000000-0000-4000-8000-0000000000aa";
    const GUID: &str = "6f1c0e9a-1111-4222-8333-444455556666";
    fn t(ms: i64) -> String { format!("{ms:015}-00000-{PHONE_NODE}") }
    fn rid(guid: &str) -> String { format!("ad.{guid}") }
    fn record(fields: &[(&str, &str, i64)], used: i64, deleted: Option<i64>) -> Value {
        let mut rec = json!({"fields": fields.iter().map(|(n, v, at)| (n.to_string(), json!({"v": v, "t": t(*at)}))).collect::<serde_json::Map<_, _>>(), "lastUsedAt": used});
        if let Some(at) = deleted { rec["deleted"] = json!(t(at)); }
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec})
    }
    fn local(guid: &str, fields: &[(&str, &str)], modified: i64, used: i64) -> LocalAddress {
        LocalAddress { guid: guid.into(), fields: fields.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(), modified_ms: modified, used_ms: used }
    }
    fn chrome(guid: &str, fields: &[(&str, &str)]) -> Address {
        Address { guid: guid.into(), fields: ADDRESS_FIELDS.iter().map(|n| AddressField::new(n, fields.iter().find(|(f, _)| f == n).map_or("", |(_, v)| v))).collect(), date_modified: 0.0, date_last_used: 0.0 }
    }
    const NOW: i64 = 1_800_000_000_000;
    // The clock check refuses a time more than a day ahead, so the tests run at the real time.
    fn base() -> i64 { now().unwrap() - 3_600_000 }
    fn client() -> Client { Client::detached().unwrap() }
    fn pending_rec(c: &Client, id: &str) -> Value { c.pending_docs()[id]["rec"].clone() }

    const KOREAN: [(&str, &str); 6] = [
        ("ADDRESS_HOME_COUNTRY", "KR"), ("NAME_FULL", "홍길동"), ("ADDRESS_HOME_STREET_ADDRESS", "서울특별시 강남구 테헤란로 123"),
        ("ADDRESS_HOME_ZIP", "06236"), ("PHONE_HOME_WHOLE_NUMBER", "010-1234-5678"), ("EMAIL_ADDRESS", "Hong@Example.test"),
    ];

    #[test]
    fn the_record_has_the_shape_the_phones_write_and_keeps_what_it_does_not_know() {
        let doc = json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {
            "fields": {"NAME_FULL": {"v": "홍길동", "t": t(base())}, "FUTURE_FIELD": {"v": "x", "t": t(base())}}, "lastUsedAt": 5, "futureTop": {"keep": 1}}});
        assert!(valid(&rid(GUID), &doc));
        let rec = AddressRecord::deserialize(&doc["rec"]).unwrap();
        assert_eq!(serde_json::to_value(&rec).unwrap(), json!({"fields": doc["rec"]["fields"], "lastUsedAt": 5}), "field names and shapes are the shared ones; a live record has no `deleted`");
        // A newer edit from this client keeps the field and the top-level field it does not know.
        let mut mine = record(&[("NAME_FULL", "김철수", base() + 10)], 0, None);
        mine["rec"]["fields"].as_object_mut().unwrap().remove("FUTURE_FIELD");
        let merged = merge(&mine, &doc).unwrap();
        assert_eq!(merged["rec"]["fields"]["NAME_FULL"]["v"], "김철수");
        assert_eq!((merged["rec"]["fields"]["FUTURE_FIELD"]["v"].as_str(), merged["rec"]["futureTop"].clone()), (Some("x"), json!({"keep": 1})));
        assert!(merge(&record(&[("NAME_FULL", "older", base() - 10)], 0, None), &doc).is_none(), "an older edit never replaces the server's");
        // A tombstone and a newer field edit: the edit revives.
        let dead = record(&[("NAME_FULL", "a", base())], 0, Some(base() + 5));
        assert!(dead_of(&dead));
        let revived = merge(&record(&[("NAME_FULL", "b", base() + 9)], 0, None), &dead).unwrap();
        assert!(!dead_of(&revived), "a field edited after the tombstone revives the record");
        assert!(dead_of(&merge(&record(&[("NAME_FULL", "b", base() + 1)], 0, Some(base() + 7)), &dead).unwrap_or(dead.clone())));
    }
    fn dead_of(doc: &Value) -> bool { dead(doc) }

    #[test]
    fn fields_this_client_does_not_know_inside_a_field_survive_a_merge() {
        let b = base();
        let mut old = record(&[("NAME_FULL", "홍길동", b), ("ADDRESS_HOME_ZIP", "06236", b)], 0, None);
        old["rec"]["fields"]["NAME_FULL"]["source"] = json!("phone");
        old["rec"]["fields"]["ADDRESS_HOME_ZIP"]["checked"] = json!({"by": "x"});
        let mine = record(&[("NAME_FULL", "김철수", b + 10)], 0, None);
        let merged = merge(&mine, &old).unwrap();
        assert_eq!((merged["rec"]["fields"]["NAME_FULL"]["v"].as_str(), merged["rec"]["fields"]["NAME_FULL"]["source"].as_str()), (Some("김철수"), Some("phone")), "the newer name keeps the extra inside the field it replaced");
        assert_eq!(merged["rec"]["fields"]["ADDRESS_HOME_ZIP"]["checked"], json!({"by": "x"}));
    }

    #[test]
    fn receive_limits_are_4096_bytes_a_field_64_fields_and_plausible_clocks() {
        let big = |n: usize| record(&[("NAME_FULL", &"가".repeat(n / 3), base())], 0, None);
        assert!(valid(&rid(GUID), &big(4095)), "4,095 bytes is accepted");
        assert!(!valid(&rid(GUID), &big(4098)), "more than 4,096 bytes is not");
        let many: Vec<(String, String)> = (0..65).map(|i| (format!("F{i}"), "x".into())).collect();
        let doc = record(&many.iter().map(|(n, v)| (n.as_str(), v.as_str(), base())).collect::<Vec<_>>(), 0, None);
        assert!(!valid(&rid(GUID), &doc), "65 fields is too many");
        assert!(!valid(&rid(GUID), &record(&[("NAME_FULL", "x", now().unwrap() + 2 * 86_400_000)], 0, None)), "a clock two days ahead is refused");
        assert!(!valid("ad.not-a-uuid", &record(&[("NAME_FULL", "x", base())], 0, None)));
        assert!(!valid(&rid(GUID), &record(&[("NAME_FULL", "x", base())], -1, None)));
        let mut newer = record(&[("NAME_FULL", "x", base())], 0, None);
        newer["readMin"] = json!(3);
        assert!(!valid(&rid(GUID), &newer), "a record a newer client needs is read as not understood");
    }

    #[test]
    fn two_addresses_are_the_same_after_the_agreed_normalization() {
        // NFC: a composed and a decomposed Hangul syllable are the same text.
        assert_eq!(normalize_value("NAME_FULL", "\u{1112}\u{1161}\u{11AB}"), normalize_value("NAME_FULL", "한"));
        assert_eq!(normalize_value("NAME_FULL", "  홍 \u{3000}길\t동 \n"), "홍 길 동", "trimmed and every whitespace run, ideographic space included, becomes one space");
        assert_eq!(normalize_value("EMAIL_ADDRESS", " Hong@Example.TEST "), "hong@example.test");
        assert_eq!(normalize_value("NAME_FULL", "ÄB"), "ÄB", "only e-mail is case-folded");
        assert_eq!(normalize_value("PHONE_HOME_WHOLE_NUMBER", "+82 (10) 1234-5678"), "+821012345678");
        assert_eq!(normalize_value("PHONE_HOME_WHOLE_NUMBER", "010.1234.5678"), "01012345678");
        assert_eq!(normalize_value("PHONE_HOME_WHOLE_NUMBER", "+82 10 1234 5678,#*"), "+821012345678,#*", "digits and + , # * stay");
        assert_eq!(normalize_value("ADDRESS_HOME_ZIP", "06 236"), "06 236", "other fields only get the whitespace cleanup");
        let a: BTreeMap<_, _> = [("NAME_FULL".to_owned(), "홍길동".to_owned()), ("EMAIL_ADDRESS".to_owned(), "A@B.c".to_owned()), ("ADDRESS_HOME_ZIP".to_owned(), " ".to_owned())].into();
        assert_eq!(normalize(&a).len(), 2, "an empty value is the same as no field");
    }

    #[test]
    fn a_new_chrome_address_becomes_a_record_in_the_shared_shape_and_a_quiet_round_changes_nothing() {
        let mut c = client();
        let now = base() + 10_000;
        let p = local(GUID, &KOREAN, now - 5000, now - 1000);
        let plan = c.plan_addresses(&[p.clone()], &AddressShadow::default(), now).unwrap();
        assert!((plan.staged, plan.ops.len()) == (1, 0));
        let rec = pending_rec(&c, &rid(GUID));
        assert_eq!(rec["fields"].as_object().unwrap().len(), 6);
        assert_eq!((rec["fields"]["ADDRESS_HOME_COUNTRY"]["v"].as_str(), rec["fields"]["NAME_FULL"]["v"].as_str(), rec["lastUsedAt"].as_i64()), (Some("KR"), Some("홍길동"), Some(now - 1000)));
        assert!(rec.get("deleted").is_none());
        assert!(rec["fields"]["NAME_FULL"]["t"].as_str().unwrap().starts_with(&format!("{now:015}-00000-")), "every field carries the new clock: {rec}");
        // The next round (after the upload) finds nothing to do.
        c.accept_pending();
        let again = c.plan_addresses(&[p.clone()], &plan.shadow, now + 300_000).unwrap();
        assert_eq!((again.staged, again.ops.len()), (0, 0));
        assert_eq!(again.shadow, plan.shadow);
        assert!(c.pending_docs().is_empty());
        // A field longer than 1,024 bytes is not sent; the rest is.
        let mut c = client();
        let long = local("6f1c0e9a-2222-4222-8333-444455556666", &[("NAME_FULL", "이름"), ("ADDRESS_HOME_STREET_ADDRESS", &"a".repeat(1025))], 0, 0);
        c.plan_addresses(&[long], &AddressShadow::default(), now).unwrap();
        let rec = pending_rec(&c, &rid("6f1c0e9a-2222-4222-8333-444455556666"));
        assert!(rec["fields"].get("NAME_FULL").is_some() && rec["fields"].get("ADDRESS_HOME_STREET_ADDRESS").is_none(), "1,025 bytes stays out, the rest goes: {rec}");
        let edge = local("6f1c0e9a-3333-4222-8333-444455556666", &[("ADDRESS_HOME_STREET_ADDRESS", &"a".repeat(1024))], 0, 0);
        let mut c = client();
        c.plan_addresses(&[edge], &AddressShadow::default(), now).unwrap();
        assert!(pending_rec(&c, &rid("6f1c0e9a-3333-4222-8333-444455556666"))["fields"].get("ADDRESS_HOME_STREET_ADDRESS").is_some(), "1,024 bytes goes");
    }

    #[test]
    fn a_record_from_another_device_is_added_to_chrome_with_its_guid_and_a_quiet_round_follows() {
        let mut c = client();
        let b = base();
        c.inject_row(&rid(GUID), record(&[("NAME_FULL", "김철수", b), ("PHONE_HOME_WHOLE_NUMBER", "+82 10 5555 6666", b), ("ADDRESS_HOME_ZIP", "", b), ("FUTURE_FIELD", "x", b)], 0, None));
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b + 1000).unwrap();
        let [AddressOp::Save { guid, record, values, expected }] = &plan.ops[..] else { panic!("one save expected: {:?}", plan.ops) };
        assert_eq!((guid.as_str(), record.as_str(), expected.is_none()), (GUID, rid(GUID).as_str(), true));
        assert_eq!(values.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["NAME_FULL", "PHONE_HOME_WHOLE_NUMBER"], "empty and unknown fields are not sent to Chrome");
        assert_eq!(plan.staged, 0, "nothing to upload");
        // Chrome took it and read it back: the profile is projected as read.
        let back = chrome(GUID, &[("NAME_FULL", "김철수"), ("PHONE_HOME_WHOLE_NUMBER", "+82 10 5555 6666")]);
        let kept = plan.settle(&AddressShadow::default(), &[Some(Some(back.clone()))]);
        let quiet = c.plan_addresses(&[LocalAddress::from_chrome(&back)], &kept, b + 300_000).unwrap();
        assert_eq!((quiet.ops.len(), quiet.staged), (0, 0));
        // A refused add leaves no shadow: it is tried again, and the missing profile is never read as a deletion.
        let refused = plan.settle(&AddressShadow::default(), &[None]);
        assert!(refused.0.is_empty());
        let retry = c.plan_addresses(&[], &refused, b + 600_000).unwrap();
        assert_eq!((retry.ops.len(), retry.staged), (1, 0));
        assert!(c.pending_docs().is_empty(), "no tombstone for a profile Chrome never took");
    }

    #[test]
    fn an_edit_in_chrome_changes_only_the_fields_the_user_changed() {
        let mut c = client();
        let b = base();
        let p = local(GUID, &KOREAN, 0, 0);
        // Start from a projected state: the record holds exactly Chrome's values, each with its own old clock.
        let old = |name: &str| b - 100_000 - ADDRESS_FIELDS.iter().position(|n| *n == name).unwrap() as i64;
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, old(n))), 0, None));
        let plan = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b).unwrap();
        let shadow = plan.shadow.clone();
        assert!((plan.staged, plan.ops.len()) == (0, 0), "the same address on both sides is one address: nothing is written");
        // The user changes the phone and clears the e-mail in Chrome.
        let mut edited = p.clone();
        edited.fields.insert("PHONE_HOME_WHOLE_NUMBER".into(), "010-9999-0000".into());
        edited.fields.remove("EMAIL_ADDRESS");
        let plan = c.plan_addresses(&[edited.clone()], &shadow, b + 5000).unwrap();
        assert_eq!(plan.staged, 1);
        let rec = pending_rec(&c, &rid(GUID));
        let clock = |name: &str| rec["fields"][name]["t"].as_str().unwrap().to_owned();
        assert_eq!((rec["fields"]["PHONE_HOME_WHOLE_NUMBER"]["v"].as_str(), rec["fields"]["EMAIL_ADDRESS"]["v"].as_str()), (Some("010-9999-0000"), Some("")), "a cleared field is written empty");
        for name in ["NAME_FULL", "ADDRESS_HOME_ZIP", "ADDRESS_HOME_STREET_ADDRESS", "ADDRESS_HOME_COUNTRY"] {
            assert_eq!(clock(name), t(old(name)), "{name} was not touched, so its clock did not move");
        }
        assert!(clock("PHONE_HOME_WHOLE_NUMBER") > t(b) && clock("EMAIL_ADDRESS") > t(b));
        assert!(plan.ops.is_empty());
    }

    #[test]
    fn a_change_made_elsewhere_reaches_chrome_field_by_field_and_a_chrome_edit_wins_a_same_window_conflict() {
        let mut c = client();
        let b = base();
        let p = local(GUID, &KOREAN, 0, 0);
        let stamp = |n: &str| b - 50_000 - ADDRESS_FIELDS.iter().position(|f| *f == n).unwrap() as i64;
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v, )| (n, v, stamp(n))), 0, None));
        let shadow = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b).unwrap().shadow;
        // A phone changes the zip and the street.
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, stamp(n))), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 1000)});
        doc["rec"]["fields"]["ADDRESS_HOME_STREET_ADDRESS"] = json!({"v": "경기도 성남시 판교로 1", "t": t(b + 1000)});
        c.inject_row(&rid(GUID), doc);
        let plan = c.plan_addresses(&[p.clone()], &shadow, b + 2000).unwrap();
        let [AddressOp::Save { values, expected, .. }] = &plan.ops[..] else { panic!("one save expected: {:?}", plan.ops) };
        let mut names: Vec<_> = values.iter().map(|(n, _)| n.as_str()).collect();
        names.sort();
        assert_eq!(names, ["ADDRESS_HOME_STREET_ADDRESS", "ADDRESS_HOME_ZIP"], "only the changed fields are written");
        let expected = expected.as_ref().unwrap();
        assert_eq!((expected.len(), expected.iter().find(|(n, _)| n == "ADDRESS_HOME_ZIP").map(|(_, v)| v.as_str())), (2, Some("06236")), "the precondition is the old Chrome value of exactly those fields");
        assert_eq!(plan.staged, 0);
        // The user edited the zip in Chrome in the same window: the Chrome edit is staged with a later clock, the street still follows the phone.
        let mut both = p.clone();
        both.fields.insert("ADDRESS_HOME_ZIP".into(), "99999".into());
        let plan = c.plan_addresses(&[both], &shadow, b + 3000).unwrap();
        assert_eq!(pending_rec(&c, &rid(GUID))["fields"]["ADDRESS_HOME_ZIP"]["v"], "99999");
        let [AddressOp::Save { values, .. }] = &plan.ops[..] else { panic!("the street still follows the phone") };
        assert_eq!(values.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["ADDRESS_HOME_STREET_ADDRESS"]);
        // Settling: the written field is projected as Chrome read it back; a field the user changed meanwhile stays an edit.
        let back = chrome(GUID, &[("ADDRESS_HOME_STREET_ADDRESS", "경기도 성남시 판교로 1 "), ("ADDRESS_HOME_ZIP", "11111")]);
        let kept = plan.settle(&shadow, &[Some(Some(back.clone()))]);
        let bound = &kept.0[GUID];
        assert_eq!(bound.fields["ADDRESS_HOME_STREET_ADDRESS"].local, digest("경기도 성남시 판교로 1 "));
        assert_eq!(bound.fields["ADDRESS_HOME_ZIP"].local, plan.shadow.0[GUID].fields["ADDRESS_HOME_ZIP"].local, "a field this edit did not write keeps what the round read");
    }

    #[test]
    fn a_profile_the_user_deleted_gets_a_tombstone_and_one_missing_from_the_replica_does_not() {
        let mut c = client();
        let b = base();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let p = local(GUID, &KOREAN, 0, 0);
        let shadow = c.plan_addresses(&[p], &AddressShadow::default(), b).unwrap().shadow;
        let plan = c.plan_addresses(&[], &shadow, b + 1000).unwrap();
        assert_eq!(plan.staged, 1);
        let rec = AddressRecord::deserialize(&pending_rec(&c, &rid(GUID))).unwrap();
        assert!(!rec.is_alive() && rec.deleted.as_deref() > Some(rec.latest_edit()), "the tombstone is newer than every field");
        assert!(plan.shadow.0.is_empty(), "the profile is gone from the shadow");
        // A profile with a shadow whose record is not in the replica at all: nothing is deleted, the record is put back.
        let mut c = client();
        let plan = c.plan_addresses(&[local(GUID, &KOREAN, 0, 0)], &shadow, b).unwrap();
        assert_eq!(plan.staged, 1);
        assert!(AddressRecord::deserialize(&pending_rec(&c, &rid(GUID))).unwrap().is_alive(), "absence from the replica is no deletion");
        // A shadow for a profile that is gone and whose record is absent: no tombstone is invented.
        let mut c = client();
        let plan = c.plan_addresses(&[], &shadow, b).unwrap();
        assert_eq!((plan.staged, c.pending_docs().len()), (0, 0));
    }

    #[test]
    fn a_remote_tombstone_removes_the_profile_and_an_edit_made_in_chrome_since_then_revives_it() {
        let b = base();
        let dead = record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, Some(b - 1000));
        let p = local(GUID, &KOREAN, 0, 0);
        let projected = {
            let mut c = client();
            c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
            c.plan_addresses(&[p.clone()], &AddressShadow::default(), b - 2000).unwrap().shadow
        };
        let mut c = client();
        c.inject_row(&rid(GUID), dead.clone());
        let plan = c.plan_addresses(&[p.clone()], &projected, b).unwrap();
        let [AddressOp::Remove { guid, expected, .. }] = &plan.ops[..] else { panic!("one removal expected: {:?}", plan.ops) };
        assert_eq!((guid.as_str(), expected.len()), (GUID, 6), "the removal carries every field as the condition");
        assert!(plan.shadow.0.contains_key(GUID), "the profile stays in the shadow until Chrome removed it");
        assert!(plan.settle(&projected, &[Some(None)]).0.is_empty());
        assert!(plan.settle(&projected, &[None]).0.contains_key(GUID), "a refused removal is tried again");
        assert_eq!(plan.staged, 0);
        // The user edited the phone in Chrome after the last projection: the address is revived with the Chrome values that differ.
        let mut edited = p.clone();
        edited.fields.insert("PHONE_HOME_WHOLE_NUMBER".into(), "010-9999-0000".into());
        edited.modified_ms = b + 500;
        let plan = c.plan_addresses(&[edited], &projected, b + 1000).unwrap();
        assert!(plan.ops.is_empty() && plan.staged == 1);
        let rec = AddressRecord::deserialize(&pending_rec(&c, &rid(GUID))).unwrap();
        assert!(rec.is_alive() && rec.fields["PHONE_HOME_WHOLE_NUMBER"].v == "010-9999-0000");
        // Merged with the tombstone on the server, the revived record is alive.
        let merged = merge(&c.pending_docs()[&rid(GUID)], &dead).unwrap();
        assert!(!super::dead(&merged));
    }

    #[test]
    fn a_chrome_address_that_matches_an_existing_record_after_normalization_is_the_same_address() {
        let mut c = client();
        let b = base();
        // The phone has the address with a different e-mail case, a phone with spaces, and decomposed Hangul.
        c.inject_row(&rid("7a000000-0000-4000-8000-000000000001"), record(&[("NAME_FULL", "\u{1112}\u{1169}\u{11BC}", b), ("EMAIL_ADDRESS", "HONG@EXAMPLE.TEST", b), ("PHONE_HOME_WHOLE_NUMBER", "010 1234 5678", b)], 0, None));
        let p = local(GUID, &[("NAME_FULL", "홍"), ("EMAIL_ADDRESS", "hong@example.test"), ("PHONE_HOME_WHOLE_NUMBER", "010-1234-5678")], 0, 0);
        let plan = c.plan_addresses(&[p], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "no second record and nothing written to Chrome");
        assert_eq!(plan.shadow.0[GUID].record, "ad.7a000000-0000-4000-8000-000000000001", "the profile is the local copy of the phone's record");
        // Different content is two addresses.
        let mut c = client();
        c.inject_row(&rid("7a000000-0000-4000-8000-000000000001"), record(&[("NAME_FULL", "김철수", b)], 0, None));
        let plan = c.plan_addresses(&[local(GUID, &[("NAME_FULL", "홍길동")], 0, 0)], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!(plan.staged, 1);
        assert_eq!(plan.ops.len(), 1, "and the phone's record also reaches Chrome");
    }

    #[test]
    fn equal_live_records_collapse_to_the_smallest_id_and_hidden_records_are_neither_merged_nor_added() {
        let mut c = client();
        let b = base();
        let (small, big) = ("11111111-0000-4000-8000-000000000001", "99999999-0000-4000-8000-000000000001");
        c.inject_row(&rid(big), record(&[("NAME_FULL", "홍길동", b), ("EMAIL_ADDRESS", "a@b.test", b + 50)], 0, None));
        c.inject_row(&rid(small), record(&[("NAME_FULL", "홍길동 ", b), ("ADDRESS_HOME_ZIP", "06236", b + 20)], 0, None));
        let (h1, h2) = ("33333333-0000-4000-8000-000000000001", "44444444-0000-4000-8000-000000000001");
        c.inject_row(&rid(h1), record(&[("NAME_FULL", "  ", b)], 0, None));
        c.inject_row(&rid(h2), record(&[("NAME_FULL", "", b + 1)], 0, None));
        // The two records differ by a field, so they are two addresses: nothing collapses.
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!(plan.staged, 0);
        assert_eq!(plan.ops.len(), 2, "two different addresses are added to Chrome; the hidden ones are not");
        // Make them equal: the smaller id keeps the merged fields and the other is tombstoned.
        let mut c = client();
        c.inject_row(&rid(big), record(&[("NAME_FULL", "홍길동", b), ("EMAIL_ADDRESS", "A@B.test", b + 50)], 7, None));
        c.inject_row(&rid(small), record(&[("NAME_FULL", "홍길동", b + 20), ("EMAIL_ADDRESS", "a@b.test", b)], 9, None));
        c.inject_row(&rid(h1), record(&[("NAME_FULL", "", b)], 0, None));
        c.inject_row(&rid(h2), record(&[("NAME_FULL", "", b)], 0, None));
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!(plan.staged, 2, "the other record is tombstoned and the survivor takes the later e-mail from it");
        let gone = AddressRecord::deserialize(&pending_rec(&c, &rid(big))).unwrap();
        assert!(!gone.is_alive());
        assert!(!c.pending_docs().contains_key(&rid(h1)) && !c.pending_docs().contains_key(&rid(h2)), "hidden records are left alone");
        assert_eq!(plan.ops.len(), 1, "one Chrome profile for the one address");
        let [AddressOp::Save { guid, .. }] = &plan.ops[..] else { panic!() };
        assert_eq!(guid, small);
        assert_eq!(c.addresses().len(), 1);
        let (id, merged) = &c.addresses()[0];
        assert_eq!((id.as_str(), merged.fields["EMAIL_ADDRESS"].v.as_str(), merged.last_used_at), (rid(small).as_str(), "A@B.test", 9));
    }

    #[test]
    fn an_address_another_device_emptied_leaves_chrome_and_returns_when_filled_in_again() {
        let b = base();
        let p = local(GUID, &KOREAN, 0, 0);
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let shadow = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b - 2000).unwrap().shadow;
        let empty: Vec<(&str, &str, i64)> = KOREAN.iter().map(|(n, _)| (*n, "", b)).collect();
        c.inject_row(&rid(GUID), record(&empty, 0, None));
        let plan = c.plan_addresses(&[p], &shadow, b + 1000).unwrap();
        assert!(matches!(&plan.ops[..], [AddressOp::Remove { .. }]), "{:?}", plan.ops);
        assert_eq!(plan.staged, 0);
        // The profile is gone; the record is alive but hidden, so nothing is added. Filled in again, it comes back.
        let gone = plan.settle(&shadow, &[Some(None)]);
        let none = c.plan_addresses(&[], &gone, b + 2000).unwrap();
        assert!(none.ops.is_empty() && none.staged == 0 && c.pending_docs().is_empty(), "hidden: no tombstone, no add");
        let mut refilled = record(&empty, 0, None);
        refilled["rec"]["fields"]["NAME_FULL"] = json!({"v": "홍길동", "t": t(b + 5000)});
        c.inject_row(&rid(GUID), refilled);
        let back = c.plan_addresses(&[], &gone.clone(), b + 6000).unwrap();
        assert!(matches!(&back.ops[..], [AddressOp::Save { guid, .. }] if guid == GUID));
    }

    #[test]
    fn last_used_follows_real_uses_only() {
        let b = base();
        let day = 24 * 60 * 60 * 1000;
        // A profile Chrome just created for a record (its creation counts as a use) does not raise the record's `lastUsedAt` (a record
        // nobody has used has 0, and the first real use does raise it: that case is the last step).
        let mut c = client();
        c.inject_row(&rid(GUID), record(&[("NAME_FULL", "김철수", b - 10)], b, None));
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b).unwrap();
        let mut made = chrome(GUID, &[("NAME_FULL", "김철수")]);
        made.date_last_used = b as f64;
        let shadow = plan.settle(&AddressShadow::default(), &[Some(Some(made.clone()))]);
        let quiet = c.plan_addresses(&[LocalAddress::from_chrome(&made)], &shadow, b + 1000).unwrap();
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0), "the creation is not a use");
        // A use a few minutes later is not worth a write by itself; one more than a day later is.
        let mut used = LocalAddress::from_chrome(&made);
        used.used_ms = b + 300_000;
        assert_eq!(c.plan_addresses(&[used.clone()], &shadow, b + 400_000).unwrap().staged, 0);
        used.used_ms = b + day + 1;
        let plan = c.plan_addresses(&[used.clone()], &shadow, b + day + 10).unwrap();
        assert_eq!(plan.staged, 1);
        let rec = pending_rec(&c, &rid(GUID));
        assert_eq!((rec["lastUsedAt"].as_i64(), rec["fields"]["NAME_FULL"]["t"].as_str()), (Some(b + day + 1), Some(t(b - 10).as_str())), "only `lastUsedAt` changed; no field was restamped");
        // A record nobody used has 0: the first real use writes it.
        let mut c = client();
        c.inject_row(&rid(GUID), record(&[("NAME_FULL", "김철수", b - 10)], 0, None));
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b).unwrap();
        let shadow = plan.settle(&AddressShadow::default(), &[Some(Some(made.clone()))]);
        let mut used = LocalAddress::from_chrome(&made);
        used.used_ms = b + 300_000;
        assert_eq!(c.plan_addresses(&[used], &shadow, b + 400_000).unwrap().staged, 1);
        // Adopting a record for a profile that already exists does not touch `lastUsedAt` either.
        let mut c = client();
        c.inject_row(&rid("7a000000-0000-4000-8000-000000000001"), record(&[("NAME_FULL", "박영희", b)], 0, None));
        let mut p = local(GUID, &[("NAME_FULL", "박영희")], 0, 0);
        p.used_ms = b;
        assert_eq!(c.plan_addresses(&[p], &AddressShadow::default(), b + 10).unwrap().staged, 0);
    }

    #[test]
    fn settle_keeps_a_refused_edit_as_it_was() {
        let b = base();
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let p = local(GUID, &KOREAN, 0, 0);
        let projected = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b - 2000).unwrap().shadow;
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 100)});
        c.inject_row(&rid(GUID), doc);
        let plan = c.plan_addresses(&[p], &projected, b).unwrap();
        assert_ne!(plan.shadow, projected, "if the write lands the zip is at the record's clock");
        assert_eq!(plan.settle(&projected, &[None]), projected, "Chrome refused: the profile stays as it was, so the next round sees the same difference");
    }

    #[test]
    fn a_profile_bound_to_the_losing_duplicate_is_rebound_to_the_survivor_and_never_removed() {
        let b = base();
        let (small, big) = ("11111111-0000-4000-8000-000000000001", "99999999-0000-4000-8000-000000000001");
        // The Mac had projected the address as `big`'s profile (Chrome holds city and state too, which no record has).
        let mut c = client();
        c.inject_row(&rid(big), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
        let on_big = local(big, &KOREAN, b - 8000, b - 8000);
        let shadow = c.plan_addresses(&[on_big.clone()], &AddressShadow::default(), b - 8000).unwrap().shadow;
        // A phone made the same address under a smaller id: the engine merges them, `big` gets a tombstone.
        c.inject_row(&rid(small), record(&KOREAN.map(|(n, v)| (n, v, b - 7000)), 0, None));
        let plan = c.plan_addresses(&[on_big.clone()], &shadow, b).unwrap();
        assert!(!AddressRecord::deserialize(&pending_rec(&c, &rid(big))).unwrap().is_alive(), "the duplicate record is tombstoned");
        assert!(plan.ops.is_empty(), "no removal of the profile and no new profile with only the six fields: {:?}", plan.ops);
        assert_eq!(plan.shadow.0[big].record, rid(small), "the profile now belongs to the surviving record");
        // The next round (after the upload) is quiet and the profile is kept.
        c.accept_pending();
        let again = c.plan_addresses(&[on_big.clone()], &plan.shadow, b + 300_000).unwrap();
        assert_eq!((again.ops.len(), again.staged), (0, 0), "{:?}", again.ops);
        // The survivor then changes on a phone: only that field is written, to the same profile.
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 7000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 400_000)});
        c.inject_row(&rid(small), doc);
        let edit = c.plan_addresses(&[on_big.clone()], &again.shadow, b + 500_000).unwrap();
        let [AddressOp::Save { guid, values, .. }] = &edit.ops[..] else { panic!("one save expected: {:?}", edit.ops) };
        assert_eq!((guid.as_str(), values.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()), (big, vec!["ADDRESS_HOME_ZIP"]));

        // Two Chrome profiles that hold the same address, each projected for its own record: both stay, only the records are merged.
        let mut c = client();
        c.inject_row(&rid(big), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
        c.inject_row(&rid(small), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
        let (on_small, on_big) = (local(small, &KOREAN, b - 8000, 0), local(big, &KOREAN, b - 8000, 0));
        let shadow = AddressShadow([(small.to_owned(), Bound { record: rid(small), fields: BTreeMap::new(), used: 0 }), (big.to_owned(), Bound { record: rid(big), fields: BTreeMap::new(), used: 0 })].into());
        let plan = c.plan_addresses(&[on_small, on_big], &shadow, b).unwrap();
        assert!(plan.ops.is_empty(), "neither profile is removed: {:?}", plan.ops);
        assert!(plan.shadow.0.contains_key(small) && plan.shadow.0.contains_key(big));
        c.accept_pending();
        let again = c.plan_addresses(&[local(small, &KOREAN, b - 8000, 0), local(big, &KOREAN, b - 8000, 0)], &plan.shadow, b + 300_000).unwrap();
        assert!(again.ops.is_empty(), "and the next round leaves them both: {:?}", again.ops);
    }

    /// Two Chrome profiles of one address and two records for it, the way a Mac and a phone can make them: the plan merges the records and both
    /// profiles end up bound to the survivor. Returns the client, the shadow and the survivor's and the loser's guids.
    fn two_profiles_one_address(b: i64) -> (Client, AddressShadow, &'static str, &'static str) {
        let (small, big) = ("11111111-0000-4000-8000-000000000001", "99999999-0000-4000-8000-000000000001");
        let mut c = client();
        c.inject_row(&rid(small), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
        c.inject_row(&rid(big), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
        let plan = c.plan_addresses(&[local(small, &KOREAN, b - 8000, 0), local(big, &KOREAN, b - 8000, 0)], &AddressShadow::default(), b).unwrap();
        assert!(plan.ops.is_empty(), "{:?}", plan.ops);
        c.accept_pending();
        (c, plan.shadow, small, big)
    }

    #[test]
    fn both_profiles_of_a_merged_address_are_bound_to_the_survivor_and_follow_a_phones_edit_keeping_their_own_data() {
        let b = base();
        let (mut c, shadow, small, big) = two_profiles_one_address(b);
        assert_eq!((shadow.0[small].record.as_str(), shadow.0[big].record.as_str()), (rid(small).as_str(), rid(small).as_str()), "both profiles are copies of the surviving record");
        // A phone edits the survivor: the zip. The second profile no longer matches it by value, and is not removed for that.
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 400_000)});
        c.inject_row(&rid(small), doc);
        let plan = c.plan_addresses(&[local(small, &KOREAN, b - 8000, 0), local(big, &KOREAN, b - 8000, 0)], &shadow, b + 500_000).unwrap();
        assert!(plan.ops.iter().all(|op| matches!(op, AddressOp::Save { .. })), "no removal: {:?}", plan.ops);
        let mut saved: Vec<(&str, Vec<&str>)> = plan.ops.iter().map(|op| match op {
            AddressOp::Save { guid, values, .. } => (guid.as_str(), values.iter().map(|(n, _)| n.as_str()).collect()),
            AddressOp::Remove { .. } => unreachable!(),
        }).collect();
        saved.sort();
        assert_eq!(saved, [(small, vec!["ADDRESS_HOME_ZIP"]), (big, vec!["ADDRESS_HOME_ZIP"])], "the change reaches every bound profile, and only the changed field is written, so what only Chrome holds stays");
    }

    #[test]
    fn a_profile_whose_record_was_merged_away_is_not_removed_when_the_survivor_changed_before_it_was_seen() {
        let b = base();
        let (mut c, shadow, small, big) = two_profiles_one_address(b);
        // The shadow of a Mac that last projected the second profile for the record the duplicates were merged away from.
        let mut old = shadow.clone();
        old.0.get_mut(big).unwrap().record = rid(big);
        assert!(!AddressRecord::deserialize(&c.replica().rows[&rid(big)].doc["rec"]).unwrap().is_alive());
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 400_000)});
        c.inject_row(&rid(small), doc);
        let plan = c.plan_addresses(&[local(small, &KOREAN, b - 8000, 0), local(big, &KOREAN, b - 8000, 0)], &old, b + 500_000).unwrap();
        assert!(plan.ops.iter().all(|op| matches!(op, AddressOp::Save { guid, .. } if guid == small || guid == big)), "{:?}", plan.ops);
        assert_eq!(plan.ops.len(), 2, "both get the new zip");
        assert_eq!(plan.shadow.0[big].record, rid(small), "and it is bound to the survivor now");
        // A profile nobody else shares its text with, whose record a phone deleted, is a deleted address.
        let mut alone = client();
        alone.inject_row(&rid(big), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, Some(b - 100)));
        alone.inject_row(&rid(small), record(&[("NAME_FULL", "김철수", b - 9000)], 0, None));
        let projected = {
            let mut shadow = AddressShadow::default();
            let mut c = client();
            c.inject_row(&rid(big), record(&KOREAN.map(|(n, v)| (n, v, b - 9000)), 0, None));
            shadow = c.plan_addresses(&[local(big, &KOREAN, b - 8000, 0)], &shadow, b - 5000).unwrap().shadow;
            shadow
        };
        let plan = alone.plan_addresses(&[local(big, &KOREAN, b - 8000, 0)], &projected, b + 1000).unwrap();
        assert!(plan.ops.iter().any(|op| matches!(op, AddressOp::Remove { guid, .. } if guid == big)), "the deleted address leaves Chrome: {:?}", plan.ops);
    }

    #[test]
    fn deleting_one_of_two_profiles_bound_to_a_record_does_not_delete_the_address() {
        let b = base();
        let (mut c, shadow, small, big) = two_profiles_one_address(b);
        let plan = c.plan_addresses(&[local(small, &KOREAN, b - 8000, 0)], &shadow, b + 1000).unwrap();
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "the other profile is still a copy of the record: no tombstone, no removal");
        assert!(plan.shadow.0.contains_key(small) && !plan.shadow.0.contains_key(big), "only the deleted profile is forgotten");
        // Both deleted: now it is a deletion.
        let plan = c.plan_addresses(&[], &shadow, b + 2000).unwrap();
        assert_eq!(plan.staged, 1);
        assert!(!AddressRecord::deserialize(&pending_rec(&c, &rid(small))).unwrap().is_alive());
    }

    #[test]
    fn clearing_the_country_on_a_phone_clears_it_in_chrome() {
        let b = base();
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let p = local(GUID, &KOREAN, 0, 0);
        let shadow = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b - 2000).unwrap().shadow;
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_COUNTRY"] = json!({"v": "", "t": t(b + 1000)});
        c.inject_row(&rid(GUID), doc);
        let plan = c.plan_addresses(&[p.clone()], &shadow, b + 2000).unwrap();
        let [AddressOp::Save { values, expected, .. }] = &plan.ops[..] else { panic!("one save expected: {:?}", plan.ops) };
        assert_eq!(values, &[("ADDRESS_HOME_COUNTRY".to_owned(), String::new())], "an empty country clears Chrome's");
        assert_eq!(expected.as_deref(), Some(&[("ADDRESS_HOME_COUNTRY".to_owned(), "KR".to_owned())][..]));
        assert_eq!(plan.staged, 0);
        // Chrome took it: the profile has none now, and the next round is quiet.
        let back = chrome(GUID, &KOREAN.iter().copied().filter(|(n, _)| *n != "ADDRESS_HOME_COUNTRY").collect::<Vec<_>>());
        let kept = plan.settle(&shadow, &[Some(Some(back.clone()))]);
        let quiet = c.plan_addresses(&[LocalAddress::from_chrome(&back)], &kept, b + 3000).unwrap();
        assert_eq!((quiet.ops.len(), quiet.staged), (0, 0));
        // Free text that is no country stays what it was: only an empty value clears.
        assert_eq!(chrome_value(COUNTRY, "  "), Some(String::new()));
        assert_eq!(chrome_value(COUNTRY, "Narnia"), None);
    }

    #[test]
    fn a_shadow_kept_from_before_the_type_was_turned_off_reads_a_deletion_that_a_cleared_one_does_not() {
        let b = base();
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let projected = c.plan_addresses(&[local(GUID, &KOREAN, 0, 0)], &AddressShadow::default(), b - 2000).unwrap().shadow;
        // While the type was off the user deleted the profile in Chrome. Kept shadow: the engine takes it for a deletion made now and tombstones
        // the record on every other device.
        let stale = c.plan_addresses(&[], &projected, b + 1000).unwrap();
        assert_eq!(stale.staged, 1, "this is what the app avoids by forgetting the shadow when the type is turned off");
        // Forgotten shadow (the app's rule): no tombstone; the record is added back to Chrome like in a first sync.
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let fresh = c.plan_addresses(&[], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!((fresh.staged, c.pending_docs().len()), (0, 0));
        assert!(matches!(&fresh.ops[..], [AddressOp::Save { guid, .. }] if guid == GUID));
        // And a profile that was deleted on a phone while the type was off is removed from Chrome, not revived: with no shadow the profile
        // counts as an edit only when it was modified after the tombstone.
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, Some(b - 1000)));
        let plan = c.plan_addresses(&[local(GUID, &KOREAN, b - 6000, 0)], &AddressShadow::default(), b + 1000).unwrap();
        assert!(matches!(&plan.ops[..], [AddressOp::Remove { .. }]) && plan.staged == 0, "{:?}", plan.ops);
    }

    #[test]
    fn an_older_offline_edit_does_not_revive_a_later_phone_deletion_but_a_newer_one_does() {
        let b = base();
        let dead = record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, Some(b));
        let projected = {
            let mut c = client();
            c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
            c.plan_addresses(&[local(GUID, &KOREAN, 0, 0)], &AddressShadow::default(), b - 2000).unwrap().shadow
        };
        let edited = |modified: i64| {
            let mut p = local(GUID, &KOREAN, modified, 0);
            p.fields.insert("PHONE_HOME_WHOLE_NUMBER".into(), "010-9999-0000".into());
            p
        };
        // The edit was made at b - 500, the phone deleted at b: the deletion is the later action and reaches Chrome.
        let mut c = client();
        c.inject_row(&rid(GUID), dead.clone());
        let plan = c.plan_addresses(&[edited(b - 500)], &projected, b + 1000).unwrap();
        assert_eq!(plan.staged, 0, "the record stays deleted");
        assert!(matches!(&plan.ops[..], [AddressOp::Remove { .. }]), "{:?}", plan.ops);
        // Edited after the deletion: revived.
        let plan = c.plan_addresses(&[edited(b + 500)], &projected, b + 1000).unwrap();
        assert!(plan.ops.is_empty() && plan.staged == 1);
    }

    #[test]
    fn a_country_written_as_a_name_is_mapped_to_its_code_and_an_unknown_one_never_fails_the_whole_address() {
        for (name, code) in [("South Korea", "KR"), ("대한민국", "KR"), (" 한국 ", "KR"), ("United States of America", "US"), ("미국", "US"), ("usa", "US"),
                             ("Japan", "JP"), ("일본", "JP"), ("China", "CN"), ("중국", "CN"), ("kr", "KR"), ("Kr", "KR")] {
            assert_eq!(chrome_country(name).as_deref(), Some(code), "{name}");
        }
        for name in ["Narnia", "", "K", "KOR", "서울"] { assert_eq!(chrome_country(name), None, "{name:?} is not a country Chrome takes"); }
        let b = base();
        // A phone changed the address: the country as free text, the zip changed too.
        let mut c = client();
        c.inject_row(&rid(GUID), record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None));
        let p = local(GUID, &KOREAN, 0, 0);
        let shadow = c.plan_addresses(&[p.clone()], &AddressShadow::default(), b - 2000).unwrap().shadow;
        let mut doc = record(&KOREAN.map(|(n, v)| (n, v, b - 5000)), 0, None);
        doc["rec"]["fields"]["ADDRESS_HOME_COUNTRY"] = json!({"v": "South Korea", "t": t(b + 1000)});
        doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(b + 1000)});
        c.inject_row(&rid(GUID), doc.clone());
        let plan = c.plan_addresses(&[p.clone()], &shadow, b + 2000).unwrap();
        let [AddressOp::Save { values, .. }] = &plan.ops[..] else { panic!("one save expected: {:?}", plan.ops) };
        assert!(values.iter().any(|(n, v)| n == "ADDRESS_HOME_ZIP" && v == "13529"));
        assert!(values.iter().all(|(n, _)| n != "ADDRESS_HOME_COUNTRY"), "same country as the code Chrome has: nothing to write: {values:?}");
        // "Narnia" is no country Chrome can take: it is left out of the write, the zip still goes, the record keeps its text.
        doc["rec"]["fields"]["ADDRESS_HOME_COUNTRY"] = json!({"v": "Narnia", "t": t(b + 3000)});
        c.inject_row(&rid(GUID), doc.clone());
        let plan = c.plan_addresses(&[p.clone()], &shadow, b + 4000).unwrap();
        let [AddressOp::Save { values, .. }] = &plan.ops[..] else { panic!("one save expected: {:?}", plan.ops) };
        assert_eq!(values.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["ADDRESS_HOME_ZIP"], "the country is left out");
        assert_eq!(plan.staged, 0, "the record keeps its value");
        // A name the table knows is written as the code.
        doc["rec"]["fields"]["ADDRESS_HOME_COUNTRY"] = json!({"v": "일본", "t": t(b + 3000)});
        c.inject_row(&rid(GUID), doc.clone());
        let plan = c.plan_addresses(&[p.clone()], &shadow, b + 4000).unwrap();
        let [AddressOp::Save { values, .. }] = &plan.ops[..] else { panic!() };
        assert_eq!(values.iter().find(|(n, _)| n == "ADDRESS_HOME_COUNTRY").map(|(_, v)| v.as_str()), Some("JP"));
        // A record only a phone has, with a country name Chrome cannot take: the profile is still made, without the country.
        let mut c = client();
        c.inject_row(&rid(GUID), record(&[("NAME_FULL", "김철수", b), ("ADDRESS_HOME_COUNTRY", "Narnia", b), ("ADDRESS_HOME_ZIP", "06236", b)], 0, None));
        let plan = c.plan_addresses(&[], &AddressShadow::default(), b + 1000).unwrap();
        let [AddressOp::Save { values, .. }] = &plan.ops[..] else { panic!("the address is still added: {:?}", plan.ops) };
        assert_eq!(values.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["ADDRESS_HOME_ZIP", "NAME_FULL"]);
        // A Chrome profile with the code and a record with the name are one address on first sight.
        let mut c = client();
        c.inject_row(&rid("7a000000-0000-4000-8000-000000000001"), record(&[("NAME_FULL", "홍길동", b), ("ADDRESS_HOME_COUNTRY", "South Korea", b)], 0, None));
        let plan = c.plan_addresses(&[local(GUID, &[("NAME_FULL", "홍길동"), ("ADDRESS_HOME_COUNTRY", "KR")], 0, 0)], &AddressShadow::default(), b + 1000).unwrap();
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "no second record and no write");
    }

    #[test]
    fn debug_output_hides_values() {
        let mut c = client();
        let p = local(GUID, &KOREAN, 0, 0);
        let plan = c.plan_addresses(&[p.clone()], &AddressShadow::default(), base()).unwrap();
        let shown = format!("{p:?} {plan:?} {:?} {:?}", AddressRecord::deserialize(&pending_rec(&c, &rid(GUID))).unwrap(), AddressOp::Save { guid: GUID.into(), record: rid(GUID), values: vec![("NAME_FULL".into(), "홍길동".into())], expected: None });
        assert!(!shown.contains("홍길동") && !shown.contains("010-1234") && !shown.contains("Example"), "{shown}");
        let _ = NOW;
    }
}
