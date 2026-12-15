//! `password` records (design 5.6 and 5.7), wire-compatible with the iOS (`TabRipple/Sync/V2`) and Android (`android/core`) clients.
//!
//! Chrome's profile password store is the local side: `tabripple_core::sync_cdp::Login` rows read through the `TabRippleSync` CDP domain.
//! `Client::reconcile_passwords` compares those rows with the replica and the last projection (`PasswordShadow`), stages record edits
//! and returns the Chrome edits to apply. Nothing here logs or formats a username, password or note.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use tabripple_core::sync_cdp::{Login, LoginKey, RowDigest};

pub(super) const KIND: &str = "password";
pub(super) const PREFIX: &str = "pw.";
const MAX_USERNAME: usize = 512;
const MAX_PASSWORD: usize = 4096;
const MAX_NOTE: usize = 8192;

/// One last-writer-wins field: `{"v": value, "t": "<HLC>"}`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Lww {
    pub v: String,
    pub t: String,
}

/// The encrypted `rec` of a password record. Field names and JSON shapes are the iOS and Android ones exactly.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordRecord {
    pub origin: String,
    pub realm: String,
    /// `form`, `basic` or `digest`.
    pub scheme: String,
    #[serde(default)]
    pub form_url: String,
    #[serde(default)]
    pub username_field: String,
    #[serde(default)]
    pub password_field: String,
    pub username: Lww,
    pub password: Lww,
    pub note: Lww,
    pub created_at: i64,
    #[serde(default)]
    pub last_used_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
}

impl fmt::Debug for PasswordRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PasswordRecord({}, <redacted>)", self.origin)
    }
}

impl PasswordRecord {
    pub fn latest_edit(&self) -> &str {
        [&self.username.t, &self.password.t, &self.note.t].into_iter().max().expect("three fields")
    }

    /// A tombstone loses to any field edited after it (the same revival rule as bookmarks).
    pub fn is_alive(&self) -> bool {
        self.deleted.as_deref().is_none_or(|d| self.latest_edit() > d)
    }

    /// The same-account key `(scheme, realm, username)`; `realm` is Chrome's `signon_realm`.
    pub fn account(&self) -> Account {
        Account { scheme: self.scheme.clone(), realm: self.realm.clone(), username: self.username.v.clone() }
    }

    /// Field-wise merge (iOS `SyncPasswordRecord.merged`): the record with the newer latest edit supplies the shared fields.
    pub fn merged(&self, other: &Self) -> Self {
        let mut base = if other.latest_edit() > self.latest_edit() { other.clone() } else { self.clone() };
        let lww = |a: &Lww, b: &Lww| if b.t > a.t { b.clone() } else { a.clone() };
        base.username = lww(&self.username, &other.username);
        base.password = lww(&self.password, &other.password);
        base.note = lww(&self.note, &other.note);
        base.created_at = self.created_at.min(other.created_at);
        base.last_used_at = self.last_used_at.max(other.last_used_at);
        base.deleted = self.deleted.clone().max(other.deleted.clone());
        base
    }

    fn timestamps(&self) -> impl Iterator<Item = &str> {
        [self.username.t.as_str(), self.password.t.as_str(), self.note.t.as_str()].into_iter().chain(self.deleted.as_deref())
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Account {
    pub scheme: String,
    pub realm: String,
    pub username: String,
}

/// What this Mac last projected for a record: enough to tell a local edit from a remote one, without keeping values
/// (passwords and notes appear only as SHA-256 digests). Stored encrypted by the app next to the replica.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PasswordShadow(pub BTreeMap<String, Shadow>);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub scheme: String,
    pub realm: String,
    pub username: String,
    /// What the record said (digests) when it was last projected: the value every Chrome row of the account is taken to hold,
    /// except the rows listed in `rows`.
    pub password: String,
    pub note: String,
    /// Chrome rows (by `row_key`) that still hold an older projected value because the write that would have updated them did not
    /// land. A row that took its write is not here, so its applied value is never mistaken for a local edit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rows: BTreeMap<String, RowShadow>,
    /// When the projection last changed (ms). A local edit is provably newer than the last sync only if it was made after this.
    #[serde(default)]
    pub synced_at: i64,
    /// The first time a Chrome note that differs from the projection was seen (Chrome has no time for a note edit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_seen: Option<NoteSeen>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RowShadow {
    pub password: String,
    pub note: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteSeen {
    pub digest: String,
    pub at: i64,
}

impl Shadow {
    /// The password and note digests a Chrome row is known to have held when last projected.
    fn base(&self, row: &str) -> (&str, &str) {
        self.rows.get(row).map_or((self.password.as_str(), self.note.as_str()), |r| (r.password.as_str(), r.note.as_str()))
    }

    fn same_projection(&self, other: &Shadow) -> bool {
        (&self.scheme, &self.realm, &self.username, &self.password, &self.note) == (&other.scheme, &other.realm, &other.username, &other.password, &other.note)
    }

    fn account(&self) -> Account {
        Account { scheme: self.scheme.clone(), realm: self.realm.clone(), username: self.username.clone() }
    }
}

/// Names a Chrome row inside a shadow without keeping its key: the SHA-256 of the five key fields.
fn row_key(key: &LoginKey) -> String {
    digest(&[key.signon_realm.as_str(), &key.url, &key.username_element, &key.username_value, &key.password_element].join("\0"))
}

impl fmt::Debug for PasswordShadow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PasswordShadow({} entries)", self.0.len())
    }
}

/// An edit to make in Chrome's password store. An update or removal names the row as this reconcile read it (`expect`): Chrome refuses
/// it when the user changed that login in the meantime, and the next round plans from the new state.
#[derive(Clone, PartialEq)]
pub enum ChromeOp {
    Add(Login),
    /// Replace the login named by `old` (the key changes when the username does).
    Update { login: Login, old: LoginKey, expect: RowDigest },
    Remove { key: LoginKey, expect: RowDigest },
}

impl fmt::Debug for ChromeOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChromeOp::Add(l) => write!(f, "Add({l:?})"),
            ChromeOp::Update { login, .. } => write!(f, "Update({login:?})"),
            ChromeOp::Remove { key, .. } => write!(f, "Remove({key:?})"),
        }
    }
}

/// The result of one reconcile: Chrome edits to apply, then the shadow to keep for the edits Chrome took.
#[derive(Debug)]
pub struct PasswordPlan {
    pub ops: Vec<ChromeOp>,
    /// The record each op belongs to (`ops[i]` is for `op_ids[i]`).
    pub op_ids: Vec<String>,
    /// The shadow if every op takes effect. Use `settle` once the ops ran.
    pub shadow: PasswordShadow,
    /// Records staged for upload (new, edited or tombstoned).
    pub staged: usize,
}

impl PasswordPlan {
    /// The shadow to keep after the ops ran: `done[i]` says whether `ops[i]` took effect, and only a write that landed moves its Chrome row
    /// to the new projection.
    /// - An add Chrome refused leaves no shadow ("never projected"): it is added again next round and never tombstoned, so a login
    ///   Chrome would not take is never mistaken for one the user deleted.
    /// - An update Chrome refused (or that never ran) keeps that one row at the value it had before (`Shadow::rows`), so a login the
    ///   user changed meanwhile still differs from it and the next round sees the edit, while the rows of the same record that did take
    ///   their update are at the new projection and are not mistaken for edits.
    /// - A removal Chrome refused keeps the record's shadow as it was, so the next round tries again.
    pub fn settle(&self, previous: &PasswordShadow, done: &[bool]) -> PasswordShadow {
        let mut next = self.shadow.clone();
        let undone = self.ops.iter().zip(&self.op_ids).enumerate().filter(|(i, _)| !done.get(*i).copied().unwrap_or(false)).map(|(_, pair)| pair);
        for (op, id) in undone {
            let Some(old) = previous.0.get(id) else {
                next.0.remove(id);
                continue;
            };
            match (op, next.0.get_mut(id)) {
                (ChromeOp::Update { old: key, .. }, Some(entry)) => {
                    let row = row_key(key);
                    let (password, note) = old.base(&row);
                    entry.rows.insert(row, RowShadow { password: password.into(), note: note.into() });
                }
                _ => {
                    next.0.insert(id.clone(), old.clone());
                }
            }
        }
        next
    }
}

pub(super) fn digest(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn lww_ms(t: &str) -> i64 {
    t.split('-').next().and_then(|ms| ms.parse().ok()).unwrap_or(0)
}

/// `{ms:015}-{counter:05}-{device}`, the shared HLC text form.
pub(super) fn hlc(ms: i64, device: &str) -> String {
    format!("{ms:015}-00000-{device}")
}

fn zero_clock(device: &str) -> String {
    hlc(0, device)
}

fn origin_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host() && url.username().is_empty() && url.password().is_none())
        .then(|| url.origin().ascii_serialization())
}

fn scheme_name(chrome: i32) -> Option<&'static str> {
    match chrome {
        0 => Some("form"),
        1 => Some("basic"),
        2 => Some("digest"),
        _ => None,
    }
}

fn chrome_scheme(name: &str) -> i32 {
    match name {
        "basic" => 1,
        "digest" => 2,
        _ => 0,
    }
}

/// Accepts the `password` envelopes this client can read (shape, limits, clocks). Values are not otherwise judged.
pub(super) fn valid(id: &str, doc: &Value) -> bool {
    let rec = &doc["rec"];
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Some(uuid) = id.strip_prefix(PREFIX) else { return false };
    if uuid::Uuid::parse_str(uuid).is_err() { return false }
    let Ok(r) = serde_json::from_value::<PasswordRecord>(rec.clone()) else { return false };
    let now = now().unwrap_or(0);
    let clock_ok = |t: &str| t.splitn(3, '-').nth(2).is_some_and(|node| session::clock(t, node, now));
    matches!(r.scheme.as_str(), "form" | "basic" | "digest")
        && origin_of(&r.origin).is_some()
        && r.username.v.encode_utf16().count() <= MAX_USERNAME && r.password.v.encode_utf16().count() <= MAX_PASSWORD
        && r.note.v.encode_utf16().count() <= MAX_NOTE && r.created_at >= 0
        && r.timestamps().all(clock_ok)
}

/// Merge a pending local edit with the server's current row. `None` means the server row already has everything.
pub(super) fn merge(next: &Value, old: &Value) -> Option<Value> {
    let (Ok(mine), Ok(theirs)) = (PasswordRecord::deserialize(&next["rec"]), PasswordRecord::deserialize(&old["rec"])) else { return None };
    if old["writeMin"].as_u64().is_none_or(|n| n > 2) { return None }
    let merged = theirs.merged(&mine);
    // Start from the server row so fields this client does not know survive the edit.
    let mut doc = old.clone();
    let (Some(out), Ok(Value::Object(fields))) = (doc["rec"].as_object_mut(), serde_json::to_value(&merged)) else { return None };
    out.remove("deleted");
    out.extend(fields);
    (doc["rec"] != old["rec"]).then_some(doc)
}

/// Whether the envelope should carry the `deleted` flag: tombstoned and not revived by a later edit.
pub(super) fn dead(doc: &Value) -> bool {
    PasswordRecord::deserialize(&doc["rec"]).is_ok_and(|r| !r.is_alive())
}

fn document(rec: &PasswordRecord) -> Value {
    json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec})
}

/// A Chrome login this engine syncs: not blocked, an HTML form or HTTP auth login on a web origin, with a value.
struct Mapped<'a> {
    login: &'a Login,
    origin: String,
    scheme: &'static str,
}

fn mapped(login: &Login) -> Option<Mapped<'_>> {
    if login.blocked() || login.password_value.is_empty() || login.username_value.encode_utf16().count() > MAX_USERNAME
        || login.password_value.encode_utf16().count() > MAX_PASSWORD
        || login.note.as_deref().is_some_and(|n| n.encode_utf16().count() > MAX_NOTE) { return None }
    let scheme = scheme_name(login.scheme)?;
    let origin = origin_of(&login.url)?;
    let realm_ok = if scheme == "form" { login.signon_realm == format!("{origin}/") } else { login.signon_realm.starts_with(&format!("{origin}/")) };
    realm_ok.then_some(Mapped { login, origin, scheme })
}

fn account_of(m: &Mapped) -> Account {
    Account { scheme: m.scheme.into(), realm: m.login.signon_realm.clone(), username: m.login.username_value.clone() }
}

/// The password and note of a Chrome row as one read saw them (what the bridge checks before it changes or removes the row).
pub fn row_digest(l: &Login) -> RowDigest {
    RowDigest { password_sha256: digest(&l.password_value), note_sha256: digest(note_of(l)) }
}

/// What the user changed in a Chrome login since the record was last projected, and did so after the record's deletion.
struct Edited {
    password: bool,
    note: bool,
}

/// `tomb` is the clock (ms) of the record's tombstone when it is known. A password change counts if Chrome dates it after that. Chrome has
/// no time for a note change, so it counts from when this Mac first saw it (`note_seen`, or `now` for a change seen in this round).
/// Without a tombstone clock (the tombstone was cleaned up, or the record is alive under another name) a change counts only if it is
/// provably newer than the shadow's last synced state: the row differs from the projection and was changed after the projection moved.
fn edited_since(sh: &Shadow, c: &Login, tomb: Option<i64>, now: i64) -> Edited {
    let (base_password, base_note) = sh.base(&row_key(&c.key()));
    let after = tomb.unwrap_or(sh.synced_at);
    let note_at = sh.note_seen.as_ref().filter(|seen| seen.digest == digest(note_of(c))).map_or(now, |seen| seen.at);
    Edited { password: digest(&c.password_value) != base_password && local_changed_at(c) > after, note: digest(note_of(c)) != base_note && note_at > after }
}

/// The record this Mac projected under an account, found through the shadow (which names the record by id), so a record another device
/// renamed in place is still the one that was projected. `tomb` is its deletion clock when it is dead and still stored; `in_place` says
/// it is dead under this very account (so a local edit can revive it as it is).
struct Projected<'a> {
    id: &'a String,
    sh: &'a Shadow,
    tomb: Option<i64>,
    in_place: bool,
}

fn projected_as<'a>(shadow: &'a PasswordShadow, rows: &BTreeMap<String, PasswordRecord>, account: &Account) -> Option<Projected<'a>> {
    shadow.0.iter().filter(|(_, sh)| sh.account() == *account).map(|(id, sh)| {
        let dead = rows.get(id).filter(|r| !r.is_alive());
        Projected { id, sh, tomb: dead.and_then(|r| r.deleted.as_deref()).map(lww_ms), in_place: dead.is_some_and(|r| r.account() == *account) }
    }).min_by_key(|p| (p.tomb.is_none(), p.id.clone()))
}

impl PasswordShadow {
    /// Notes changed in Chrome since the last projection, with the time this Mac first saw each (Chrome has none). `reconcile_passwords`
    /// does this itself; call it when a round cannot reach the server, so a note edited while offline is dated by when it was seen and
    /// not by the round that finally runs after another device's deletion. `None` when nothing changed.
    pub fn observe_notes(&self, local: &[Login], now: i64) -> Option<PasswordShadow> {
        let mut by_account: BTreeMap<Account, Vec<&Login>> = BTreeMap::new();
        for m in local.iter().filter_map(mapped) { by_account.entry(account_of(&m)).or_default().push(m.login); }
        let mut next = self.clone();
        for sh in next.0.values_mut() {
            let Some(logins) = by_account.get(&sh.account()) else { continue };
            let c = canonical(logins);
            let base_note = sh.base(&row_key(&c.key())).1.to_owned();
            let seen = noted(sh, c, &base_note, now);
            sh.note_seen = seen;
        }
        (next != *self).then_some(next)
    }
}

/// The unprojected note difference of a shadowed account, dated by when it was first seen. `projected` is the note digest the account will
/// have after this round (so an edit the round takes into the record is no longer a difference).
fn noted(sh: &Shadow, c: &Login, projected: &str, now: i64) -> Option<NoteSeen> {
    let digest = digest(note_of(c));
    (digest != projected).then(|| sh.note_seen.clone().filter(|seen| seen.digest == digest).unwrap_or(NoteSeen { digest, at: now }))
}

/// One write per Chrome login and round: an update aimed at the row an earlier update of this round produces (a rename, then field
/// changes) becomes part of that update, so two writes made from one snapshot cannot undo each other.
fn coalesce(planned: Vec<(ChromeOp, String)>) -> (Vec<ChromeOp>, Vec<String>) {
    let mut out: Vec<(ChromeOp, String)> = Vec::new();
    for (op, id) in planned {
        if let ChromeOp::Update { login, old, .. } = &op {
            let earlier = out.iter_mut().find_map(|(o, _)| match o {
                ChromeOp::Update { login: made, .. } if made.key() == *old => Some(made),
                _ => None,
            });
            if let Some(made) = earlier {
                *made = login.clone();
                continue;
            }
        }
        out.push((op, id));
    }
    out.into_iter().unzip()
}

/// Which of several Chrome entries for one account speaks for it: the most recently changed password.
fn canonical<'a>(logins: &[&'a Login]) -> &'a Login {
    logins.iter().copied().max_by(|a, b| {
        let at = |l: &Login| l.date_password_modified.filter(|m| *m > 0.0).unwrap_or(l.date_created);
        at(a).total_cmp(&at(b)).then_with(|| a.date_last_used.unwrap_or(0.0).total_cmp(&b.date_last_used.unwrap_or(0.0))).then_with(|| b.key().cmp(&a.key()))
    }).expect("at least one login")
}

fn local_changed_at(l: &Login) -> i64 {
    l.date_password_modified.filter(|m| *m > 0.0).unwrap_or(l.date_created) as i64
}

fn note_of(l: &Login) -> &str {
    l.note.as_deref().unwrap_or("")
}

fn new_record(m: &Mapped, device: &str, now: i64) -> PasswordRecord {
    let l = m.login;
    // The password's clock is when it changed in Chrome, so the newer of two independently saved passwords wins.
    let changed = local_changed_at(l).clamp(1, now.max(1));
    let note = note_of(l);
    PasswordRecord {
        origin: m.origin.clone(), realm: l.signon_realm.clone(), scheme: m.scheme.into(),
        form_url: l.url.clone(), username_field: l.username_element.clone(), password_field: l.password_element.clone(),
        username: Lww { v: l.username_value.clone(), t: hlc(now, device) },
        password: Lww { v: l.password_value.clone(), t: hlc(changed, device) },
        // An empty note gets the oldest clock so any device's note wins (as iOS and Android do).
        note: Lww { v: note.into(), t: if note.is_empty() { zero_clock(device) } else { hlc(now, device) } },
        created_at: l.date_created as i64, last_used_at: l.date_last_used.unwrap_or(0.0) as i64, deleted: None,
    }
}

fn login_from(rec: &PasswordRecord) -> Login {
    Login {
        signon_realm: rec.realm.clone(),
        url: if rec.form_url.is_empty() { format!("{}/", rec.origin) } else { rec.form_url.clone() },
        scheme: chrome_scheme(&rec.scheme),
        username_element: rec.username_field.clone(),
        username_value: rec.username.v.clone(),
        password_element: rec.password_field.clone(),
        password_value: rec.password.v.clone(),
        date_created: rec.created_at as f64,
        date_last_used: (rec.last_used_at > 0).then_some(rec.last_used_at as f64),
        date_password_modified: Some(lww_ms(&rec.password.t) as f64),
        action: None,
        note: Some(rec.note.v.clone()),
        blocked_by_user: None,
    }
}

impl Client {
    /// A restored snapshot is not a deletion. Stage acknowledged rows and tombstones
    /// with their original timestamps, without replacing unsent local edits.
    pub(super) fn recover_passwords(&mut self) {
        for (id, prior) in &self.replica.rows {
            if !id.starts_with(PREFIX) || !valid(id, &prior.doc) { continue; }
            if prior.doc["writeMin"].as_u64().is_none_or(|n| n > 2) { continue; }
            self.replica.data_pending.entry(id.clone()).or_insert_with(|| prior.doc.clone());
        }
    }

    // A delayed first password scan can find a newer edit or deletion. Merge before
    // the Chrome projection, which would otherwise prefer the staged copy verbatim.
    pub(super) fn reconcile_pending_passwords(&mut self, rows: &BTreeMap<String, super::Row>) {
        self.replica.data_pending.retain(|id, local| {
            if !id.starts_with(PREFIX) { return true; }
            let Some(row) = rows.get(id) else { return true };
            let Some(doc) = merge(local, &row.doc) else { return false };
            *local = doc;
            true
        });
    }

    /// Every password row, with a pending local edit in place of the stored row. Dead rows included.
    fn password_rows(&self) -> BTreeMap<String, PasswordRecord> {
        let ids: BTreeSet<&String> = self.replica.rows.keys().chain(self.replica.data_pending.keys()).filter(|id| id.starts_with(PREFIX)).collect();
        ids.into_iter().filter_map(|id| {
            let doc = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc))?;
            if !valid(id, doc) { return None }
            Some((id.clone(), PasswordRecord::deserialize(&doc["rec"]).ok()?))
        }).collect()
    }

    /// Live password records, for display and tests.
    pub fn passwords(&self) -> Vec<(String, PasswordRecord)> {
        self.password_rows().into_iter().filter(|(_, r)| r.is_alive()).collect()
    }

    fn stage_password(&mut self, id: &str, rec: &PasswordRecord) {
        let mut doc = document(rec);
        // Fields this client does not know stay as the stored copy has them. A tombstone is never cleared here (a revived
        // account gets a new record), so copying a missing `deleted` back is harmless.
        if let Some(old) = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)) {
            extensions(&mut doc, old);
        }
        self.replica.data_pending.insert(id.into(), doc);
    }

    /// Compare Chrome's logins with the replica: stage the record edits (uploaded by `flush_data`) and return the Chrome edits.
    /// `local` is the whole `get_logins` list; `shadow` is what the last successful reconcile left. Call at most one reconcile
    /// per sync round, after the replica was fetched. Every login gets at most one Chrome write per round.
    pub fn reconcile_passwords(&mut self, local: &[Login], shadow: &PasswordShadow, now: i64) -> Result<PasswordPlan> {
        let device = self.device_id().to_owned();
        let mut ops: Vec<(ChromeOp, String)> = Vec::new();
        let mut staged = 0usize;
        let mut rows = self.password_rows();
        let mut edit = |client: &mut Client, rows: &mut BTreeMap<String, PasswordRecord>, id: &str, rec: PasswordRecord| {
            client.stage_password(id, &rec);
            rows.insert(id.into(), rec);
            staged += 1;
        };
        // A tombstone newer than every edit of the record, so it cannot be revived by older fields.
        let tomb = |rec: &PasswordRecord| hlc(now.max(lww_ms(rec.latest_edit()) + 1), &device);

        // 1. Two live records for one account (two devices added it before meeting): the smaller id keeps the merged fields.
        let mut by_account: BTreeMap<Account, Vec<String>> = BTreeMap::new();
        for (id, rec) in rows.iter().filter(|(_, r)| r.is_alive()) { by_account.entry(rec.account()).or_default().push(id.clone()); }
        for ids in by_account.values().filter(|ids| ids.len() > 1) {
            let canonical = ids[1..].iter().fold(rows[&ids[0]].clone(), |acc, id| acc.merged(&rows[id]));
            let writable = ids.iter().all(|id| self.password_writable(id));
            if !writable { continue }
            for id in &ids[1..] {
                let mut dead = rows[id].clone();
                dead.deleted = Some(tomb(&dead));
                edit(self, &mut rows, id, dead);
            }
            if canonical != rows[&ids[0]] { edit(self, &mut rows, &ids[0].clone(), canonical); }
        }

        // 2. Group Chrome's eligible logins by account.
        // Declared before `local_by`, which later borrows from it.
        let mut renamed: BTreeMap<Account, Vec<Login>> = BTreeMap::new();
        let mut local_by: BTreeMap<Account, Vec<&Login>> = BTreeMap::new();
        for m in local.iter().filter_map(mapped) { local_by.entry(account_of(&m)).or_default().push(m.login); }
        let live: BTreeMap<String, PasswordRecord> = rows.iter().filter(|(_, r)| r.is_alive()).map(|(id, r)| (id.clone(), r.clone())).collect();
        let mut live_by: BTreeMap<Account, String> = live.iter().map(|(id, r)| (r.account(), id.clone())).collect();
        let mut handled_ids: BTreeSet<String> = BTreeSet::new();
        let mut keep: BTreeSet<String> = BTreeSet::new();
        // The shadow row a renamed login stands for (it is a new key in Chrome after the rename, but the same row).
        let mut was: BTreeMap<String, String> = BTreeMap::new();
        // Notes that differ from the projection and when this Mac first saw them (see `noted`).
        let mut seen: BTreeMap<String, NoteSeen> = BTreeMap::new();

        // 3. A remote rename: the record we projected under one username now carries another (iOS renames a record in place; Android
        // writes a new record and a tombstone instead, which needs no step of its own). A rename made in Chrome is never guessed from the
        // logins that vanished and appeared: it is a deletion of the old record and a new record, as on Android, so two distinct logins
        // can never be merged into one.
        for (id, sh) in &shadow.0 {
            let Some(rec) = live.get(id) else { continue };
            let old = sh.account();
            if rec.account() == old || !local_by.contains_key(&old) || local_by.contains_key(&rec.account()) { continue }
            for l in local_by.remove(&old).unwrap_or_default() {
                let mut next = l.clone();
                next.username_value = rec.username.v.clone();
                was.insert(row_key(&next.key()), row_key(&l.key()));
                ops.push((ChromeOp::Update { login: next.clone(), old: l.key(), expect: row_digest(l) }, id.clone()));
                renamed.entry(rec.account()).or_default().push(next);
            }
            handled_ids.insert(id.clone());
        }
        let renamed_refs: BTreeMap<Account, Vec<&Login>> = renamed.iter().map(|(a, v)| (a.clone(), v.iter().collect())).collect();
        for (account, logins) in &renamed_refs { local_by.insert(account.clone(), logins.clone()); }

        // 3c. Logins Chrome has under an account whose record was deleted elsewhere (a tombstone), though the user changed them after this
        // Mac last projected them: a local edit newer than the tombstone revives the record (design 5.7) instead of being deleted. The
        // record is found through the shadow by id, and only a record that is dead under this very account is revived in place.
        let fresh: Vec<Account> = local_by.keys().filter(|a| !live_by.contains_key(*a)).cloned().collect();
        for account in fresh {
            let c = canonical(&local_by[&account]);
            let Some(p) = projected_as(shadow, &rows, &account).filter(|p| p.in_place) else { continue };
            let changed = edited_since(p.sh, c, p.tomb, now);
            if !(changed.password || changed.note) || !self.password_writable(p.id) { continue }
            let (id, tomb_ms) = (p.id.clone(), p.tomb.unwrap_or(0));
            let mut rec = rows[&id].clone();
            if changed.password { rec.password = Lww { v: c.password_value.clone(), t: hlc(local_changed_at(c), &device) }; }
            if changed.note { rec.note = Lww { v: note_of(c).into(), t: hlc(now.max(tomb_ms + 1), &device) }; }
            edit(self, &mut rows, &id, rec);
            live_by.insert(account, id);
        }

        // 4. Per account: reconcile the record with Chrome's entries.
        let accounts: BTreeSet<Account> = local_by.keys().cloned().chain(live_by.keys().cloned()).collect();
        for account in accounts {
            let logins = local_by.get(&account).cloned().unwrap_or_default();
            let record_id = live_by.get(&account).cloned();
            match (record_id, logins.is_empty()) {
                (Some(id), false) => {
                    let mut rec = rows[&id].clone();
                    let writable = self.password_writable(&id);
                    let sh = shadow.0.get(&id);
                    let c = canonical(&logins);
                    // What a Chrome row held when it was last projected (a renamed row under the name it had).
                    let base = |l: &Login| {
                        let key = row_key(&l.key());
                        sh.map(|s| s.base(was.get(&key).unwrap_or(&key)))
                    };
                    let speaker = base(c);
                    // Password: a value Chrome still has as we last projected it is not a local edit. Otherwise (or without a shadow) the
                    // clocks decide, as on iOS: a local change that is not newer than the record's clock loses.
                    if c.password_value != rec.password.v {
                        let local_edited = speaker.is_none_or(|(password, _)| password != digest(&c.password_value));
                        let local_ms = local_changed_at(c);
                        if writable && local_edited && local_ms > lww_ms(&rec.password.t) {
                            rec.password = Lww { v: c.password_value.clone(), t: hlc(local_ms, &device) };
                        }
                    }
                    // Note: a note changed in Chrome since the last projection wins, including one emptied. A Chrome note that is the
                    // projected one is not an edit, so a note another device cleared is cleared here too. Without a shadow a written note
                    // fills a record note that was never set (the oldest clock, as the other platforms write it); an empty Chrome note
                    // is not known to be an edit.
                    let local_note = note_of(c);
                    if local_note != rec.note.v {
                        let local_edited = speaker.is_some_and(|(_, note)| note != digest(local_note));
                        let never_set = sh.is_none() && rec.note.v.is_empty() && lww_ms(&rec.note.t) == 0 && !local_note.is_empty();
                        if writable && (local_edited || never_set) {
                            rec.note = Lww { v: local_note.into(), t: hlc(now.max(lww_ms(&rec.note.t) + 1), &device) };
                        }
                    }
                    // What the record now says goes to a Chrome entry of the account only if it is news to that entry: the entry still holds
                    // what was last projected to it (without a projection: what the account's speaking entry held). An entry the user
                    // changed on its own, or one that holds another value than the speaker's, is left as it is, so an idle round never
                    // copies one entry's values onto the others. The speaking entry itself always follows the record, so a local edit that
                    // lost the clock is replaced. One write per entry.
                    for l in &logins {
                        let mut next = (*l).clone();
                        let is_speaker = l.key() == c.key();
                        let (held_password, held_note) = match base(l) {
                            Some((password, note)) => (password == digest(&l.password_value), note == digest(note_of(l))),
                            None => (l.password_value == c.password_value, note_of(l) == note_of(c)),
                        };
                        if l.password_value != rec.password.v && (is_speaker || held_password) {
                            next.password_value = rec.password.v.clone();
                            next.date_password_modified = Some(lww_ms(&rec.password.t) as f64);
                        }
                        if note_of(l) != rec.note.v && (is_speaker || held_note) { next.note = Some(rec.note.v.clone()); }
                        if next != **l { ops.push((ChromeOp::Update { login: next, old: l.key(), expect: row_digest(l) }, id.clone())); }
                    }
                    if let Some(difference) = sh.and_then(|sh| noted(sh, c, &digest(&rec.note.v), now)) { seen.insert(id.clone(), difference); }
                    let last_used = logins.iter().map(|l| l.date_last_used.unwrap_or(0.0) as i64).max().unwrap_or(0);
                    if last_used > rec.last_used_at && writable && rec.last_used_at == 0 { rec.last_used_at = last_used; }
                    if rows[&id] != rec { edit(self, &mut rows, &id, rec); }
                    keep.insert(id);
                }
                (Some(id), true) => {
                    if shadow.0.contains_key(&id) && !handled_ids.contains(&id) {
                        // Deleted in Chrome since the last projection.
                        if self.password_writable(&id) {
                            let mut dead = rows[&id].clone();
                            dead.deleted = Some(tomb(&dead));
                            edit(self, &mut rows, &id, dead);
                        }
                    } else {
                        // New from another device, or one Chrome refused to take (it has no shadow, so it is tried again and never
                        // taken for a deletion).
                        ops.push((ChromeOp::Add(login_from(&rows[&id])), id.clone()));
                        keep.insert(id);
                    }
                }
                (None, false) => {
                    // No live record for this account.
                    let c = canonical(&logins);
                    let newest = logins.iter().map(|l| local_changed_at(l)).max().unwrap_or(0);
                    let projected = projected_as(shadow, &rows, &account);
                    let kept = match &projected {
                        // This Mac projected the account from a record that is gone or renamed since. Only a change the user made after
                        // the record's deletion (or, when the deletion clock is not known any more, after the last sync) keeps it;
                        // a login the user did not touch is the deleted one coming back and goes.
                        Some(p) => { let e = edited_since(p.sh, c, p.tomb, now); e.password || e.note }
                        // Never projected here. A tombstone for the same account means it was deleted elsewhere, unless Chrome saved it
                        // again afterwards.
                        None => {
                            let tombstone_ms = rows.values().filter(|r| !r.is_alive() && r.account() == account).filter_map(|r| r.deleted.as_deref()).map(lww_ms).max();
                            tombstone_ms.is_none_or(|ms| newest > ms)
                        }
                    };
                    if !kept {
                        let id = projected.map(|p| p.id.clone()).unwrap_or_default();
                        ops.extend(logins.iter().map(|l| (ChromeOp::Remove { key: l.key(), expect: row_digest(l) }, id.clone())));
                    } else if let Some(m) = mapped(c) {
                        // The new record is the one the account's speaking entry says, so the first round does not settle on another entry's value.
                        let rec = new_record(&m, &device, now);
                        let id = format!("{PREFIX}{}", uuid::Uuid::new_v4());
                        edit(self, &mut rows, &id, rec);
                        keep.insert(id.clone());
                        live_by.insert(account.clone(), id);
                    }
                }
                (None, true) => {}
            }
        }

        // 5. The shadow follows the final record values for every record that now exists in Chrome. A record keeps the time of its last
        // change while its projection stays the same.
        let mut next = PasswordShadow::default();
        for id in keep {
            let Some(rec) = rows.get(&id).filter(|r| r.is_alive()) else { continue };
            let mut entry = Shadow {
                scheme: rec.scheme.clone(), realm: rec.realm.clone(), username: rec.username.v.clone(), password: digest(&rec.password.v), note: digest(&rec.note.v),
                rows: BTreeMap::new(), synced_at: now, note_seen: seen.remove(&id),
            };
            if let Some(old) = shadow.0.get(&id).filter(|old| old.same_projection(&entry)) { entry.synced_at = old.synced_at; }
            next.0.insert(id, entry);
        }
        let (ops, op_ids) = coalesce(ops);
        Ok(PasswordPlan { ops, op_ids, shadow: next, staged })
    }

    fn password_writable(&self, id: &str) -> bool {
        self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)).is_none_or(|d| d["writeMin"].as_u64().is_some_and(|n| n <= 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // In the past: the validity check rejects clocks more than a day ahead of the real time.
    const NOW: i64 = 1_700_000_000_000;

    fn login(user: &str, secret: &str) -> Login {
        Login {
            signon_realm: "https://example.com/".into(), url: "https://example.com/login".into(), scheme: 0,
            username_element: "email".into(), username_value: user.into(), password_element: "pw".into(), password_value: secret.into(),
            date_created: NOW as f64 - 5000.0, date_last_used: None, date_password_modified: Some(NOW as f64 - 4000.0),
            action: None, note: None, blocked_by_user: None,
        }
    }

    /// A stand-in for Chrome's profile store that applies `ChromeOp`s with the real domain's rules: a key that exists is not added over,
    /// an update or removal is refused when the stored row no longer has the password and note the plan read, and (like the real
    /// bridge) an add with a form URL that is not a URL is refused.
    /// `.1` makes the store drop every write (the bridge then reports failure, as it does when its re-read after the write does not show the row).
    #[derive(Default)]
    struct FakeChrome(Vec<Login>, bool);
    impl FakeChrome {
        /// Whether each op took effect.
        fn apply(&mut self, ops: &[ChromeOp]) -> Vec<bool> {
            if self.1 { return vec![false; ops.len()] }
            let matches = |row: &Login, e: &RowDigest| row_digest(row) == *e;
            ops.iter().map(|op| match op {
                ChromeOp::Add(l) => {
                    assert!(!self.0.iter().any(|x| x.key() == l.key()), "add of an existing key");
                    if !l.url.starts_with("http") { return false }
                    self.0.push(l.clone());
                    true
                }
                ChromeOp::Update { login, old, expect } => {
                    let Some(at) = self.0.iter().position(|x| &x.key() == old) else { panic!("update of a missing login") };
                    assert!(login.key() == *old || !self.0.iter().any(|x| x.key() == login.key()), "update onto an existing key");
                    if !matches(&self.0[at], expect) { return false }
                    self.0[at] = login.clone();
                    true
                }
                ChromeOp::Remove { key, expect } => match self.0.iter().position(|x| &x.key() == key) {
                    Some(at) if !matches(&self.0[at], expect) => false,
                    Some(at) => { self.0.remove(at); true }
                    None => true,
                },
            }).collect()
        }
        fn find(&self, user: &str) -> Option<&Login> { self.0.iter().find(|l| l.username_value == user) }
    }

    /// One device: a client, its Chrome and the shadow its last reconcile left.
    struct Mac { client: Client, chrome: FakeChrome, shadow: PasswordShadow }
    impl Mac {
        async fn new() -> Mac {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            Mac { client: crate::http_test::client(&listener).unwrap(), chrome: FakeChrome::default(), shadow: PasswordShadow::default() }
        }
        fn reconcile(&mut self, now: i64) -> PasswordPlan {
            self.reconcile_with(now, |_| {})
        }
        /// `meanwhile` runs between planning and applying: the user doing something in Chrome.
        fn reconcile_with(&mut self, now: i64, meanwhile: impl FnOnce(&mut FakeChrome)) -> PasswordPlan {
            let plan = self.client.reconcile_passwords(&self.chrome.0, &self.shadow, now).unwrap();
            meanwhile(&mut self.chrome);
            let done = self.chrome.apply(&plan.ops);
            self.shadow = plan.settle(&self.shadow, &done);
            plan
        }
    }

    /// What the server does with `password` writes: merge into the stored row and bump nothing else.
    #[derive(Default)]
    struct Server(BTreeMap<String, Value>);
    impl Server {
        fn push(&mut self, from: &mut Mac) {
            let pending = std::mem::take(&mut from.client.replica.data_pending);
            for (id, next) in pending.into_iter().filter(|(id, _)| id.starts_with(PREFIX)) {
                let stored = match self.0.get(&id) { Some(old) => merge(&next, old).unwrap_or_else(|| old.clone()), None => next };
                from.client.replica.rows.insert(id.clone(), Row { seq: 1, doc: stored.clone() });
                self.0.insert(id, stored);
            }
        }
        fn pull(&self, to: &mut Mac) {
            for (id, doc) in &self.0 { to.client.replica.rows.insert(id.clone(), Row { seq: 1, doc: doc.clone() }); }
        }
    }

    #[test]
    fn a_new_record_has_the_shape_the_other_platforms_write() {
        let device = "10000000-0000-4000-8000-00000000000a";
        let l = login("me@example.com", "fake-secret");
        let rec = new_record(&mapped(&l).unwrap(), device, NOW);
        let t_now = format!("{NOW:015}-00000-{device}");
        let t_password = format!("{:015}-00000-{device}", NOW - 4000);
        assert_eq!(document(&rec), json!({
            "schema": 2, "readMin": 2, "writeMin": 2,
            "rec": {
                "origin": "https://example.com", "realm": "https://example.com/", "scheme": "form",
                "formUrl": "https://example.com/login", "usernameField": "email", "passwordField": "pw",
                "username": {"v": "me@example.com", "t": t_now},
                "password": {"v": "fake-secret", "t": t_password},
                "note": {"v": "", "t": format!("{:015}-00000-{device}", 0)},
                "createdAt": NOW - 5000, "lastUsedAt": 0
            }
        }));
        assert!(rec.is_alive() && rec.deleted.is_none());
        assert!(valid(&format!("{PREFIX}20000000-0000-4000-8000-000000000001"), &document(&rec)));
    }

    #[test]
    fn records_written_by_ios_and_android_are_read_and_unknown_fields_survive() {
        let other = "20000000-0000-4000-8000-0000000000bb";
        let t = |ms: i64| format!("{ms:015}-00000-{other}");
        let ios = json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {
            "origin": "https://accounts.example.com", "realm": "https://accounts.example.com/", "scheme": "form",
            "formUrl": "https://accounts.example.com/", "usernameField": "", "passwordField": "",
            "username": {"v": "lee", "t": t(NOW - 9000)}, "password": {"v": "pw-from-phone", "t": t(NOW - 9000)},
            "note": {"v": "", "t": t(0)}, "createdAt": NOW - 9000, "lastUsedAt": 0, "futureField": {"keep": true}}});
        let id = format!("{PREFIX}30000000-0000-4000-8000-000000000001");
        assert!(valid(&id, &ios));
        for broken in [
            json!({"scheme": "oauth"}), json!({"username": {"v": "x".repeat(513), "t": t(NOW - 9000)}}),
            json!({"password": {"v": "ok", "t": t(crate::now().unwrap() + 3 * 86_400_000)}}), json!({"origin": "ftp://example.com"}),
        ] {
            let mut doc = ios.clone();
            for (k, v) in broken.as_object().unwrap() { doc["rec"][k] = v.clone(); }
            assert!(!valid(&id, &doc), "{broken}");
        }
        assert!(!valid("pw.not-a-uuid", &ios));
        let mut future = ios.clone();
        future["readMin"] = json!(3);
        assert!(!valid(&id, &future));

        // Mac applies it to Chrome, then a local password edit keeps the field this client does not know.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut mac = Mac::new().await;
            mac.client.replica.rows.insert(id.clone(), Row { seq: 5, doc: ios.clone() });
            let plan = mac.reconcile(NOW);
            assert_eq!(plan.ops.len(), 1);
            let added = mac.chrome.find("lee").unwrap();
            assert_eq!((added.password_value.as_str(), added.scheme, added.url.as_str(), added.signon_realm.as_str()),
                ("pw-from-phone", 0, "https://accounts.example.com/", "https://accounts.example.com/"));
            mac.chrome.0[0].password_value = "pw-from-mac".into();
            mac.chrome.0[0].date_password_modified = Some(NOW as f64 + 1000.0);
            let plan = mac.reconcile(NOW + 2000);
            assert_eq!(plan.staged, 1);
            let staged = &mac.client.replica.data_pending[&id];
            assert_eq!(staged["rec"]["futureField"], json!({"keep": true}));
            assert_eq!(staged["rec"]["password"]["v"], "pw-from-mac");
            assert_eq!(staged["rec"]["username"]["t"], ios["rec"]["username"]["t"], "only the changed field gets a new clock");
        });
    }

    #[test]
    fn merge_follows_the_ios_rules() {
        let device = "d";
        let rec = |user: &str, pw: &str, tu: i64, tp: i64| PasswordRecord {
            origin: "https://example.com".into(), realm: "https://example.com/".into(), scheme: "form".into(), form_url: String::new(),
            username_field: String::new(), password_field: String::new(),
            username: Lww { v: user.into(), t: hlc(tu, device) }, password: Lww { v: pw.into(), t: hlc(tp, device) },
            note: Lww { v: String::new(), t: zero_clock(device) }, created_at: 50, last_used_at: 7, deleted: None };
        let a = rec("a", "one", 10, 10);
        let mut b = rec("b", "two", 5, 20);
        b.created_at = 40;
        b.last_used_at = 9;
        let ab = a.merged(&b);
        let ba = b.merged(&a);
        assert_eq!(ab, ba, "merge must not depend on the order");
        assert_eq!((ab.username.v.as_str(), ab.password.v.as_str(), ab.created_at, ab.last_used_at), ("a", "two", 40, 9));
        // A tombstone wins until a field is edited after it; the later of two tombstones is kept.
        let mut dead = a.clone();
        dead.deleted = Some(hlc(30, device));
        assert!(!dead.is_alive());
        let revived = dead.merged(&rec("a", "three", 10, 40));
        assert!(revived.is_alive() && revived.password.v == "three");
        let mut later = a.clone();
        later.deleted = Some(hlc(35, device));
        assert_eq!(dead.merged(&later).deleted, Some(hlc(35, device)));
        // Equal clocks keep the receiver's value.
        assert_eq!(a.merged(&rec("a", "other", 10, 10)).password.v, "one");
    }

    #[tokio::test]
    async fn a_login_saved_in_chrome_reaches_another_mac_and_a_second_pass_is_quiet() {
        let (mut a, mut b, mut server) = (Mac::new().await, Mac::new().await, Server::default());
        let mut l = login("me@example.com", "fake-secret");
        l.note = Some("memo".into());
        l.date_last_used = Some(NOW as f64 - 100.0);
        a.chrome.0.push(l);
        let plan = a.reconcile(NOW);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        server.push(&mut a);
        server.pull(&mut b);
        let plan = b.reconcile(NOW + 10);
        assert_eq!((plan.staged, plan.ops.len()), (0, 1));
        let got = b.chrome.find("me@example.com").unwrap();
        assert_eq!((got.password_value.as_str(), got.note.as_deref(), got.signon_realm.as_str(), got.url.as_str()), ("fake-secret", Some("memo"), "https://example.com/", "https://example.com/login"));
        // Nothing changed on either side: no staging, no Chrome edits, same shadow.
        for mac in [&mut a, &mut b] {
            let before = mac.shadow.clone();
            let plan = mac.reconcile(NOW + 20);
            assert_eq!((plan.staged, plan.ops.len()), (0, 0));
            assert_eq!(mac.shadow, before);
        }
        assert_eq!(a.client.passwords().len(), 1);
    }

    #[tokio::test]
    async fn edits_deletes_and_remote_renames_propagate_and_older_local_edits_lose() {
        let (mut a, mut b, mut server) = (Mac::new().await, Mac::new().await, Server::default());
        a.chrome.0.push(login("me@example.com", "first"));
        a.reconcile(NOW);
        server.push(&mut a);
        server.pull(&mut b);
        b.reconcile(NOW + 10);

        // A changes the password later than B's copy: B follows.
        a.chrome.0[0].password_value = "second".into();
        a.chrome.0[0].date_password_modified = Some(NOW as f64 + 1000.0);
        assert_eq!(a.reconcile(NOW + 1100).staged, 1);
        server.push(&mut a);
        server.pull(&mut b);
        assert_eq!(b.reconcile(NOW + 1200).ops.len(), 1);
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "second");

        // B edited its copy at a time older than the record's clock (offline edit): the newer record wins on B.
        b.chrome.0[0].password_value = "stale-offline".into();
        b.chrome.0[0].date_password_modified = Some(NOW as f64 + 500.0);
        let plan = b.reconcile(NOW + 1300);
        assert_eq!(plan.staged, 0);
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "second");

        // Another device renames the account (same record id, new username clock): the Mac follows in place.
        let (id, mut doc) = server.0.iter().next().map(|(i, d)| (i.clone(), d.clone())).unwrap();
        doc["rec"]["username"] = json!({"v": "renamed@example.com", "t": format!("{:015}-00000-ios", NOW + 5000)});
        server.0.insert(id, doc);
        server.pull(&mut a);
        server.pull(&mut b);
        for mac in [&mut a, &mut b] {
            let plan = mac.reconcile(NOW + 6000);
            assert!(plan.ops.iter().all(|op| matches!(op, ChromeOp::Update { .. })) && plan.ops.len() == 1);
            assert_eq!((mac.chrome.0.len(), mac.chrome.find("renamed@example.com").map(|l| l.password_value.as_str())), (1, Some("second")));
        }

        // A deletes it in Chrome: tombstone staged, then B removes its copy; no entry comes back afterwards.
        a.chrome.0.clear();
        assert_eq!(a.reconcile(NOW + 7000).staged, 1);
        server.push(&mut a);
        server.pull(&mut b);
        assert!(!server.0.values().any(|d| PasswordRecord::deserialize(&d["rec"]).unwrap().is_alive()));
        let plan = b.reconcile(NOW + 8000);
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Remove { .. }]));
        assert!(b.chrome.0.is_empty() && b.shadow.0.is_empty());
        assert_eq!(a.reconcile(NOW + 9000).ops.len(), 0);
        assert!(a.client.passwords().is_empty());
    }

    #[tokio::test]
    async fn chrome_entries_added_after_a_tombstone_become_a_new_record_and_duplicates_collapse() {
        let (mut a, mut server) = (Mac::new().await, Server::default());
        a.chrome.0.push(login("me@example.com", "first"));
        a.reconcile(NOW);
        server.push(&mut a);
        a.chrome.0.clear();
        a.reconcile(NOW + 100);
        server.push(&mut a);
        assert!(a.client.passwords().is_empty());
        // The user saves the account again later (Chrome's clock is after the tombstone).
        let mut again = login("me@example.com", "again");
        again.date_created = (NOW + 1000) as f64;
        again.date_password_modified = Some((NOW + 1000) as f64);
        a.chrome.0.push(again);
        let plan = a.reconcile(NOW + 2000);
        assert_eq!((plan.staged, a.client.passwords().len()), (1, 1));
        assert_eq!(a.client.passwords()[0].1.password.v, "again");
        // An older Chrome entry that predates the tombstone is the deleted one coming back from a stale copy: removed.
        let mut b = Mac::new().await;
        server.push(&mut a);
        server.pull(&mut b);
        let mut stale = login("old@example.com", "x");
        stale.date_password_modified = Some(NOW as f64 - 9000.0);
        let (id, mut dead) = (format!("{PREFIX}{}", uuid::Uuid::new_v4()), new_record(&mapped(&stale).unwrap(), "d", NOW - 9000));
        dead.deleted = Some(hlc(NOW - 100, "d"));
        server.0.insert(id.clone(), document(&dead));
        server.pull(&mut b);
        b.chrome.0.push(stale);
        let plan = b.reconcile(NOW + 3000);
        assert!(plan.ops.iter().any(|op| matches!(op, ChromeOp::Remove { key, .. } if key.username_value == "old@example.com")));

        // Two live records for one account (added on two devices before they met): the smaller id keeps the merged fields.
        let mut c = Mac::new().await;
        let (low, high) = (format!("{PREFIX}00000000-0000-4000-8000-000000000001"), format!("{PREFIX}00000000-0000-4000-8000-000000000002"));
        let mut r1 = new_record(&mapped(&login("dup@example.com", "older")).unwrap(), "d1", NOW - 3000);
        r1.password.t = hlc(NOW - 3000, "d1");
        let mut r2 = r1.clone();
        r2.password = Lww { v: "newer".into(), t: hlc(NOW - 1000, "d2") };
        c.client.replica.rows.insert(low.clone(), Row { seq: 1, doc: document(&r1) });
        c.client.replica.rows.insert(high.clone(), Row { seq: 2, doc: document(&r2) });
        c.reconcile(NOW);
        let live = c.client.passwords();
        assert_eq!(live.len(), 1);
        assert_eq!((live[0].0.as_str(), live[0].1.password.v.as_str()), (low.as_str(), "newer"));
        assert_eq!(c.chrome.find("dup@example.com").unwrap().password_value, "newer");
    }

    fn phone_edit(server: &mut Server, field: &str, value: &str, at: i64) {
        let id = server.0.keys().next().unwrap().clone();
        server.0.get_mut(&id).unwrap()["rec"][field] = json!({"v": value, "t": format!("{at:015}-00000-ios")});
    }

    async fn synced_pair(user: &str, secret: &str) -> (Mac, Mac, Server) {
        let (mut a, mut b, mut server) = (Mac::new().await, Mac::new().await, Server::default());
        a.chrome.0.push(login(user, secret));
        a.reconcile(NOW);
        server.push(&mut a);
        server.pull(&mut b);
        b.reconcile(NOW + 10);
        (a, b, server)
    }

    #[tokio::test]
    async fn a_restored_snapshot_cannot_roll_back_or_remove_an_acknowledged_password() {
        let (mut a, _, server) = synced_pair("me@example.com", "first").await;
        let older = a.client.replica.rows.clone();
        let mut newer = server;
        phone_edit(&mut newer, "password", "second", NOW + 20);
        newer.pull(&mut a);
        a.reconcile(NOW + 30);
        for snapshot in [older, BTreeMap::new()] {
            a.client.recover_passwords();
            a.client.reconcile_pending_passwords(&snapshot);
            a.client.replica.rows = snapshot;
            let plan = a.reconcile(NOW + 40);
            assert!(plan.ops.is_empty());
            assert_eq!(a.chrome.find("me@example.com").unwrap().password_value, "second");
            assert_eq!(a.client.replica.data_pending.len(), 1);
            newer.push(&mut a);
        }
    }

    #[tokio::test]
    async fn restore_during_bridge_startup_keeps_logins_but_respects_newer_deletions() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut mac = Mac { client: client(&listener)?, chrome: FakeChrome::default(), shadow: PasswordShadow::default() };
        let ring = ring(&mut mac.client)?;
        mac.client.replica.generation = Some("old".into());
        mac.chrome.0.extend([login("kept", "a"), login("removed", "b")]);
        mac.reconcile(NOW);
        Server::default().push(&mut mac);
        let (id, row) = mac.client.replica.rows.iter().find(|(_, r)| r.doc["rec"]["username"]["v"] == "removed").unwrap();
        let mut deleted = row.doc.clone();
        deleted["rec"]["deleted"] = json!(hlc(NOW + 100, "ios"));
        let ct = c::seal_record(&ring.key(1)?, &ring.account, KIND, id, 1, &serde_json::to_vec(&deleted)?)?;
        let tombstone = w::Envelope { ct: b64(ct), id: id.clone(), record_type: KIND.into(), epoch: 1, seq: 1, deleted: true };
        let server = async {
            let page = |changes: Vec<w::Envelope>| json!({"next":changes.len(),"changes":changes,"more":false,"floor":0,"storageGen":"new","genReason":"restore"});
            reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "new")?).await?;
            reply(&listener, "GET /v2/changes?after=0&types=session&limit=500&full=1&gen=old", 410,
                  json!({"error":"storageGen","genReason":"restore","storageGen":"new"})).await?;
            reply(&listener, "GET /v2/changes?after=0&types=session&limit=500&full=1&gen=new", 200, page(vec![])).await?;
            reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "new")?).await?;
            reply(&listener, "GET /v2/changes?after=0&types=password&limit=500&full=1&gen=new", 200, page(vec![tombstone])).await?;
            Ok::<(), anyhow::Error>(())
        };
        let fetch = async {
            mac.client.fetch_browser_types(&["session"], true).await?;
            mac.client.flush_data(crate::data::DataKinds::default()).await?;
            mac.client.fetch_types(&[KIND]).await
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, fetch) }).await??;
        mac.reconcile(NOW + 200);
        assert!(mac.chrome.find("kept").is_some() && mac.chrome.find("removed").is_none());
        assert_eq!(mac.client.replica.data_pending.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_login_chrome_refuses_is_never_taken_for_a_deleted_one() {
        let (mut a, _b, mut server) = synced_pair("me@example.com", "first").await;
        // A record another platform wrote whose form URL Chrome cannot take.
        let id = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        let mut odd = new_record(&mapped(&login("odd@example.com", "x")).unwrap(), "20000000-0000-4000-8000-0000000000aa", NOW - 5000);
        odd.form_url = "not a url".into();
        server.0.insert(id.clone(), document(&odd));
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 100);
        assert_eq!(plan.ops.iter().filter(|op| matches!(op, ChromeOp::Add(_))).count(), 1);
        assert!(a.chrome.find("odd@example.com").is_none());
        assert!(!a.shadow.0.contains_key(&id), "Chrome did not take it, so it was never projected");
        // Every later round tries again and never tombstones it, so the account's other devices keep their login.
        for k in 1..=3 {
            let plan = a.reconcile(NOW + 100 + 100 * k);
            assert_eq!(plan.staged, 0, "round {k}");
            assert!(plan.ops.iter().any(|op| matches!(op, ChromeOp::Add(_))));
        }
        assert!(a.client.passwords().iter().any(|(rid, _)| *rid == id));
        assert!(a.client.replica.data_pending.values().all(|d| d["rec"]["deleted"].is_null()));
        // The login that was projected is untouched by all this.
        assert!(a.chrome.find("me@example.com").is_some() && a.shadow.0.len() == 1);
    }

    #[test]
    fn the_largest_record_the_other_platforms_accept_fits_the_bridge() {
        use tabripple_core::sync_cdp::MAX_TEXT_BYTES;
        let mut rec = new_record(&mapped(&login("someone@example.com", "x")).unwrap(), "d", NOW);
        // Three-byte characters at every limit: 8,192 UTF-16 units of note are 24,576 bytes of UTF-8.
        rec.username.v = "가".repeat(MAX_USERNAME);
        rec.password.v = "가".repeat(MAX_PASSWORD);
        rec.note.v = "가".repeat(MAX_NOTE);
        assert!(valid(&format!("{PREFIX}00000000-0000-4000-8000-000000000001"), &document(&rec)));
        let l = login_from(&rec);
        assert!(l.note.as_deref().unwrap().len() > 16 * 1024, "the old 16 KiB bridge limit would have refused this note");
        for text in [&l.username_value, &l.password_value, l.note.as_ref().unwrap()] {
            assert!(text.len() <= MAX_TEXT_BYTES);
        }
        // And Chrome's copy of it is still a login this engine syncs.
        assert!(mapped(&l).is_some());
    }

    #[tokio::test]
    async fn a_plan_from_an_old_read_cannot_overwrite_or_delete_what_the_user_just_changed() {
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        a.chrome.0[0].password_value = "second".into();
        a.chrome.0[0].date_password_modified = Some(NOW as f64 + 1000.0);
        a.reconcile(NOW + 1100);
        server.push(&mut a);
        server.pull(&mut b);
        // B plans to write "second" into Chrome; the user types a password there before the write lands. The write is refused.
        let plan = b.reconcile_with(NOW + 1200, |chrome| {
            chrome.0[0].password_value = "typed-just-now".into();
            chrome.0[0].date_password_modified = Some(NOW as f64 + 1190.0);
        });
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Update { .. }]));
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "typed-just-now");
        // The next round sees the edit as the user's and keeps it.
        let plan = b.reconcile(NOW + 1300);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        assert_eq!(b.client.passwords()[0].1.password.v, "typed-just-now");
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "typed-just-now");

        // The same for a removal: another device deleted the login, the user edits it in the instant before it would go.
        a.chrome.0.clear();
        a.reconcile(NOW + 1500);
        server.push(&mut a);
        server.push(&mut b);
        server.pull(&mut b);
        let plan = b.reconcile_with(NOW + 2000, |chrome| {
            chrome.0[0].password_value = "typed-again".into();
            chrome.0[0].date_password_modified = Some(NOW as f64 + 1999.0);
        });
        assert!(plan.ops.iter().any(|op| matches!(op, ChromeOp::Remove { .. })));
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "typed-again", "the stale removal did not go through");
        // Next round: the edit is newer than the tombstone, so the record lives again with it.
        let plan = b.reconcile(NOW + 3000);
        assert!(plan.ops.is_empty() && plan.staged >= 1);
        assert_eq!(b.client.passwords()[0].1.password.v, "typed-again");
    }

    #[tokio::test]
    async fn a_stale_deletion_from_another_device_does_not_delete_a_newer_local_edit() {
        // The Mac's password sync is off while the phone deletes; the user edits the password in Chrome; sync goes back on.
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        let id = server.0.keys().next().unwrap().clone();
        b.chrome.0.clear();
        b.reconcile(NOW + 3000);
        server.push(&mut b);
        a.chrome.0[0].password_value = "edited-on-mac".into();
        a.chrome.0[0].date_password_modified = Some(NOW as f64 + 5000.0);
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 6000);
        assert!(plan.ops.is_empty(), "nothing is removed from Chrome");
        assert_eq!(a.chrome.find("me@example.com").unwrap().password_value, "edited-on-mac");
        assert_eq!(a.client.passwords().len(), 1, "the record lives again");
        assert_eq!(a.client.passwords()[0].0, id, "it is the same record, revived, not a second one");
        // The revived record reaches the phone, which gets the login back with the edited password.
        server.push(&mut a);
        server.pull(&mut b);
        b.reconcile(NOW + 7000);
        assert_eq!(b.chrome.find("me@example.com").unwrap().password_value, "edited-on-mac");

        // An edit made before the deletion does not revive it: the deletion is newer.
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        a.chrome.0[0].password_value = "edited-early".into();
        a.chrome.0[0].date_password_modified = Some(NOW as f64 + 1000.0);
        b.chrome.0.clear();
        b.reconcile(NOW + 3000);
        server.push(&mut b);
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 6000);
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Remove { .. }]) && a.client.passwords().is_empty());

        // A note changed in Chrome has no time, so it counts as newer: the login is kept.
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        let id2 = server.0.keys().next().unwrap().clone();
        b.chrome.0.clear();
        b.reconcile(NOW + 3000);
        server.push(&mut b);
        a.chrome.0[0].note = Some("written offline".into());
        server.pull(&mut a);
        a.reconcile(NOW + 6000);
        assert!(a.chrome.find("me@example.com").is_some());
        assert_eq!((a.client.passwords()[0].0.as_str(), a.client.passwords()[0].1.note.v.as_str()), (id2.as_str(), "written offline"));
    }

    fn phone_tombstone(server: &mut Server, at: i64) {
        let id = server.0.keys().next().unwrap().clone();
        server.0.get_mut(&id).unwrap()["rec"]["deleted"] = json!(format!("{at:015}-00000-ios"));
    }

    fn live_by_user(mac: &Mac) -> Vec<(String, String, String)> {
        let mut out: Vec<_> = mac.client.passwords().into_iter().map(|(id, r)| (r.username.v, r.password.v, id)).collect();
        out.sort();
        out
    }

    #[tokio::test]
    async fn a_rename_in_chrome_is_a_tombstone_and_a_new_record_as_on_android() {
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        let old_id = server.0.keys().next().unwrap().clone();
        // Another device changes the password of the old record while the Mac is offline and the user renames the login in Chrome
        // (creation time and password stay).
        phone_edit(&mut server, "password", "phone-new", NOW + 2000);
        server.pull(&mut a);
        a.chrome.0[0].username_value = "me2@example.com".into();
        let plan = a.reconcile(NOW + 3000);
        assert_eq!(plan.staged, 2, "a tombstone and a new record");
        assert!(plan.ops.is_empty(), "Chrome already has the login as the user renamed it");
        assert!(a.client.replica.data_pending[&old_id]["rec"]["deleted"].is_string());
        let live = live_by_user(&a);
        assert_eq!(live.len(), 1);
        assert_ne!(live[0].2, old_id, "a new record id, never the old one under a new name");
        // The phone's password change belongs to the record that was deleted: it does not carry over to the renamed login.
        assert_eq!((live[0].0.as_str(), live[0].1.as_str()), ("me2@example.com", "first"));
        assert_eq!(a.chrome.find("me2@example.com").unwrap().password_value, "first");

        // Another Mac follows the way it follows an Android rename: the old login goes, the new one comes, in two writes.
        server.push(&mut a);
        server.pull(&mut b);
        let plan = b.reconcile(NOW + 4000);
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Remove { .. }, ChromeOp::Add(_)] | [ChromeOp::Add(_), ChromeOp::Remove { .. }]));
        assert_eq!((b.chrome.0.len(), b.chrome.find("me2@example.com").map(|l| l.password_value.as_str())), (1, Some("first")));
        assert!(b.chrome.find("me@example.com").is_none());
    }

    #[tokio::test]
    async fn logins_that_look_alike_are_never_merged_by_a_rename_guess() {
        let (mut a, mut server) = (Mac::new().await, Server::default());
        // Same realm, same creation time, same password: everything the old rename guess looked at.
        a.chrome.0.extend([login("x@example.com", "same-pw"), login("y@example.com", "other-pw")]);
        a.reconcile(NOW);
        server.push(&mut a);
        let x_id = live_by_user(&a).into_iter().find(|(user, _, _)| user == "x@example.com").unwrap().2;
        // The user deletes x and saves z.
        a.chrome.0.retain(|l| l.username_value != "x@example.com");
        a.chrome.0.push(login("z@example.com", "same-pw"));
        let plan = a.reconcile(NOW + 1000);
        assert_eq!(plan.staged, 2);
        let live: Vec<_> = live_by_user(&a).into_iter().map(|(user, _, id)| (user, id == x_id)).collect();
        assert_eq!(live, [("y@example.com".to_owned(), false), ("z@example.com".to_owned(), false)]);
        assert!(a.client.replica.data_pending[&x_id]["rec"]["deleted"].is_string(), "x is deleted, not renamed into z");
    }

    #[tokio::test]
    async fn an_idle_round_never_copies_one_chrome_entry_onto_another() {
        // One account saved from two pages, with different passwords and notes: the more recently changed password speaks for it.
        let entry = |url: &str, secret: &str, modified: i64, note: &str| Login {
            url: url.into(), password_value: secret.into(), date_password_modified: Some((NOW + modified) as f64), note: Some(note.into()), ..login("me@example.com", secret)
        };
        let mut mac = Mac::new().await;
        mac.chrome.0.extend([entry("https://example.com/a", "older-pw", -4000, "note a"), entry("https://example.com/b", "newer-pw", -1000, "note b")]);
        let plan = mac.reconcile(NOW);
        assert_eq!(plan.ops.len(), 0, "no entry holds the speaker's value except the speaker itself");
        for round in 1..=3 {
            let plan = mac.reconcile(NOW + 100 * round);
            assert_eq!((plan.ops.len(), plan.staged), (0, 0), "round {round}");
        }
        assert_eq!(mac.chrome.0[0].password_value, "older-pw");
        assert_eq!(mac.chrome.0[0].note.as_deref(), Some("note a"));

        // Two entries that were projected with the same value follow a change of the record together, but an entry the user changed on
        // its own stays as the user left it.
        let (mut a, mut server) = (Mac::new().await, Server::default());
        let same = |url: &str, modified: i64| Login { url: url.into(), date_password_modified: Some((NOW + modified) as f64), ..login("me@example.com", "p0") };
        a.chrome.0.extend([same("https://example.com/a", -4000), same("https://example.com/b", -3000), same("https://example.com/c", -2000)]);
        a.reconcile(NOW);
        server.push(&mut a);
        a.chrome.0[0].password_value = "own-edit".into();
        a.chrome.0[0].date_password_modified = Some((NOW + 500) as f64);
        phone_edit(&mut server, "password", "phone-new", NOW + 2000);
        server.pull(&mut a);
        // The user's edit is older than the phone's change: the record keeps the phone's password.
        let plan = a.reconcile(NOW + 3000);
        let held: Vec<_> = a.chrome.0.iter().map(|l| l.password_value.as_str()).collect();
        assert_eq!(plan.ops.len(), 3);
        assert_eq!(held, ["phone-new", "phone-new", "phone-new"], "the speaking entry follows the record and the others held the old value");
        // Now a record change reaches only entries that held the last projected value.
        a.chrome.0[1].password_value = "stays".into();
        a.chrome.0[1].date_password_modified = Some((NOW + 3500) as f64);
        a.chrome.0[2].password_value = "user-wins".into();
        a.chrome.0[2].date_password_modified = Some((NOW + 4000) as f64);
        a.reconcile(NOW + 5000);
        let held: Vec<_> = a.chrome.0.iter().map(|l| l.password_value.as_str()).collect();
        assert_eq!(held, ["user-wins", "stays", "user-wins"], "the later edit is the account's password: the entry that held the old value follows, the one edited on its own is left");
        assert_eq!(a.client.passwords()[0].1.password.v, "user-wins");
    }

    #[tokio::test]
    async fn a_tombstone_is_found_by_record_id_even_after_an_in_place_rename() {
        for edit_at in [1000, 5000] {
            let (mut a, _b, mut server) = synced_pair("me@example.com", "first").await;
            let id = server.0.keys().next().unwrap().clone();
            // The Mac edits the password while offline; iOS renames the record in place (same id), then deletes it at NOW+3000.
            a.chrome.0[0].password_value = "mac-edit".into();
            a.chrome.0[0].date_password_modified = Some((NOW + edit_at) as f64);
            phone_edit(&mut server, "username", "renamed@example.com", NOW + 2000);
            phone_tombstone(&mut server, NOW + 3000);
            server.pull(&mut a);
            let plan = a.reconcile(NOW + 6000);
            if edit_at < 3000 {
                // The edit predates the deletion: it does not bring the account back.
                assert!(matches!(plan.ops.as_slice(), [ChromeOp::Remove { .. }]), "edit at {edit_at}");
                assert!(a.client.passwords().is_empty() && a.chrome.0.is_empty());
            } else {
                // The edit is newer than the deletion: the login lives on as a new record under the name Chrome has.
                assert!(plan.ops.is_empty() && a.chrome.0.len() == 1, "edit at {edit_at}");
                let live = live_by_user(&a);
                assert_eq!(live.len(), 1);
                assert_eq!((live[0].0.as_str(), live[0].1.as_str()), ("me@example.com", "mac-edit"));
                assert_ne!(live[0].2, id, "the dead record is not revived under a name it no longer has");
            }
        }
    }

    #[tokio::test]
    async fn without_a_tombstone_clock_only_an_edit_newer_than_the_last_sync_keeps_the_login() {
        // The tombstone is gone (cleaned up) while the Mac was away: nothing says when the login was deleted.
        let compacted = |edit: Option<i64>| async move {
            let (mut a, _b, mut server) = synced_pair("me@example.com", "first").await;
            if let Some(at) = edit {
                a.chrome.0[0].password_value = "edit".into();
                a.chrome.0[0].date_password_modified = Some((NOW + at) as f64);
            }
            server.0.clear();
            a.client.replica.rows.clear();
            let plan = a.reconcile(NOW + 6000);
            (plan.ops.iter().filter(|op| matches!(op, ChromeOp::Remove { .. })).count(), live_by_user(&a).len())
        };
        assert_eq!(compacted(None).await, (1, 0), "an unchanged login is the deleted one coming back: it goes");
        assert_eq!(compacted(Some(-500)).await, (1, 0), "a change dated before the last sync is not provably newer: it goes");
        assert_eq!(compacted(Some(500)).await, (0, 1), "a change made since the last sync is kept as a new record");
    }

    #[tokio::test]
    async fn a_note_edit_is_dated_by_when_this_mac_first_saw_it() {
        let setup = || async {
            let (mut a, _b, mut server) = synced_pair("me@example.com", "first").await;
            a.chrome.0[0].note = Some("written offline".into());
            (a, server)
        };
        // The Mac sees the edit at NOW+1000 but cannot reach the server; another device deletes the record at NOW+2000 (Android renames:
        // a tombstone for this record, a new one for the new name). The edit was made first, so the deletion wins.
        let (mut a, mut server) = setup().await;
        assert!(a.shadow.observe_notes(&a.chrome.0, NOW + 500).is_none() == false, "a changed note is recorded");
        let seen = a.shadow.observe_notes(&a.chrome.0, NOW + 1000).unwrap();
        a.shadow = seen;
        assert_eq!(a.shadow.observe_notes(&a.chrome.0, NOW + 1500), None, "the first time stays");
        assert_eq!(a.shadow.0.values().next().unwrap().note_seen.as_ref().map(|s| s.at), Some(NOW + 1000));
        phone_tombstone(&mut server, NOW + 2000);
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 6000);
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Remove { .. }]));
        assert!(a.client.passwords().is_empty() && a.chrome.0.is_empty(), "the older edit does not revive the deleted record");

        // The same edit seen only after the deletion is dated by the round that sees it, and keeps the login.
        let (mut a, mut server) = setup().await;
        phone_tombstone(&mut server, NOW + 2000);
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 6000);
        assert!(plan.ops.is_empty() && a.chrome.0.len() == 1);
        assert_eq!(a.client.passwords()[0].1.note.v, "written offline");

        // A note that matches the projection is not an observation, and one that goes back to it clears the time.
        let (mut a, _server) = setup().await;
        a.shadow = a.shadow.observe_notes(&a.chrome.0, NOW + 1000).unwrap();
        a.chrome.0[0].note = None;
        let cleared = a.shadow.observe_notes(&a.chrome.0, NOW + 2000).unwrap();
        assert!(cleared.0.values().all(|s| s.note_seen.is_none()));
    }

    #[tokio::test]
    async fn rows_that_took_their_write_are_not_taken_for_edits_after_a_partly_applied_batch() {
        let entry = |url: &str, modified: i64| Login { url: url.into(), date_password_modified: Some((NOW + modified) as f64), ..login("me@example.com", "pw") };
        let (mut mac, mut server) = (Mac::new().await, Server::default());
        // The first entry's password is the more recent one, so it speaks for the account.
        mac.chrome.0.extend([entry("https://example.com/a", -1000), entry("https://example.com/b", -4000)]);
        mac.reconcile(NOW);
        server.push(&mut mac);
        phone_edit(&mut server, "note", "N2", NOW + 2000);
        server.pull(&mut mac);
        // The Mac writes the note into both entries; the user types a note into the second one just before that write lands, so it is refused.
        let plan = mac.reconcile_with(NOW + 3000, |chrome| chrome.0[1].note = Some("typed".into()));
        assert_eq!(plan.ops.len(), 2);
        assert_eq!((mac.chrome.0[0].note.as_deref(), mac.chrome.0[1].note.as_deref()), (Some("N2"), Some("typed")));
        assert_eq!(mac.shadow.0.values().next().unwrap().rows.len(), 1, "only the refused entry keeps its old projection");
        // Another device changes the note again. The first entry holds N2, which the Mac wrote: that is not an edit, so N3 is not overwritten.
        phone_edit(&mut server, "note", "N3", NOW + 4000);
        server.pull(&mut mac);
        mac.reconcile(NOW + 5000);
        assert_eq!(mac.client.passwords()[0].1.note.v, "N3", "the written N2 was not taken for a local edit that beats the phone's N3");
        assert_eq!(mac.chrome.0[0].note.as_deref(), Some("N3"));
        // The entry the user typed into is left as the user wrote it.
        assert_eq!(mac.chrome.0[1].note.as_deref(), Some("typed"));
    }

    #[test]
    fn a_shadow_file_from_before_the_row_state_still_loads() {
        let old = r#"{"pw.30000000-0000-4000-8000-000000000001":{"scheme":"form","realm":"https://example.com/","username":"me","password":"aa","note":"bb"}}"#;
        let shadow: PasswordShadow = serde_json::from_str(old).unwrap();
        let sh = &shadow.0["pw.30000000-0000-4000-8000-000000000001"];
        assert!(sh.rows.is_empty() && sh.synced_at == 0 && sh.note_seen.is_none());
        assert_eq!(sh.base("any row"), ("aa", "bb"), "without a row entry a row has the record's projection");
        // And what is written back carries no empty extras.
        assert!(!serde_json::to_string(&shadow).unwrap().contains("rows"));
    }

    #[tokio::test]
    async fn a_write_the_store_dropped_never_turns_into_a_deletion() {
        // Add: the bridge reports failure when the login is not in the store afterwards.
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        let id = server.0.keys().next().unwrap().clone();
        let mut c = Mac::new().await;
        server.pull(&mut c);
        c.chrome.1 = true;
        for round in 1..=3 {
            let plan = c.reconcile(NOW + 100 * round);
            assert!(plan.ops.iter().any(|op| matches!(op, ChromeOp::Add(_))), "round {round}");
            assert_eq!(plan.staged, 0, "round {round}");
        }
        assert!(c.shadow.0.is_empty() && c.chrome.0.is_empty());
        assert!(c.client.replica.data_pending.is_empty(), "no tombstone");
        // The store recovers: the same record goes in.
        c.chrome.1 = false;
        c.reconcile(NOW + 1000);
        assert_eq!(c.chrome.find("me@example.com").map(|l| l.password_value.as_str()), Some("first"));
        assert!(c.client.passwords().iter().any(|(rid, _)| *rid == id));

        // Update: a dropped write leaves the old projection, so the unchanged entry is written again later and is not an edit.
        a.chrome.0[0].password_value = "second".into();
        a.chrome.0[0].date_password_modified = Some((NOW + 1000) as f64);
        a.reconcile(NOW + 1100);
        server.push(&mut a);
        server.pull(&mut b);
        b.chrome.1 = true;
        let plan = b.reconcile(NOW + 1200);
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(b.chrome.0[0].password_value, "first");
        b.chrome.1 = false;
        let plan = b.reconcile(NOW + 1300);
        assert_eq!((plan.staged, plan.ops.len()), (0, 1), "the same write is tried again; the old value was not taken for an edit");
        assert_eq!(b.chrome.0[0].password_value, "second");
    }

    #[tokio::test]
    async fn remote_changes_to_two_fields_of_one_login_are_one_chrome_write() {
        let (mut a, mut b, mut server) = synced_pair("me@example.com", "first").await;
        phone_edit(&mut server, "password", "phone-new", NOW + 2000);
        phone_edit(&mut server, "note", "phone note", NOW + 2100);
        server.pull(&mut b);
        let plan = b.reconcile(NOW + 3000);
        assert_eq!(plan.ops.len(), 1, "one write carries the password and the note");
        let got = b.chrome.find("me@example.com").unwrap();
        assert_eq!((got.password_value.as_str(), got.note.as_deref()), ("phone-new", Some("phone note")));
        // And a rename made on the phone at the same time travels in that same write.
        phone_edit(&mut server, "username", "renamed@example.com", NOW + 4000);
        phone_edit(&mut server, "password", "phone-newer", NOW + 4100);
        server.pull(&mut a);
        let plan = a.reconcile(NOW + 5000);
        assert!(matches!(plan.ops.as_slice(), [ChromeOp::Update { .. }]));
        let got = a.chrome.find("renamed@example.com").unwrap();
        assert_eq!((got.password_value.as_str(), got.note.as_deref().unwrap_or("")), ("phone-newer", "phone note"));
    }

    #[tokio::test]
    async fn a_note_cleared_in_chrome_stays_cleared_everywhere() {
        let (mut a, mut b, mut server) = (Mac::new().await, Mac::new().await, Server::default());
        a.chrome.0.push(Login { note: Some("memo".into()), ..login("me@example.com", "pw") });
        a.reconcile(NOW);
        server.push(&mut a);
        server.pull(&mut b);
        b.reconcile(NOW + 10);
        assert_eq!(b.chrome.find("me@example.com").unwrap().note.as_deref(), Some("memo"));

        a.chrome.0[0].note = Some(String::new());
        let plan = a.reconcile(NOW + 1000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        assert_eq!(a.client.passwords()[0].1.note.v, "");
        assert!(a.client.passwords()[0].1.note.t.as_str() > hlc(NOW, "x").as_str(), "the cleared note has a real clock");
        assert_eq!(a.chrome.find("me@example.com").unwrap().note.as_deref(), Some(""), "the old note did not come back");
        assert_eq!(a.reconcile(NOW + 1100).staged, 0);
        server.push(&mut a);
        server.pull(&mut b);
        b.reconcile(NOW + 2000);
        assert_eq!(b.chrome.find("me@example.com").unwrap().note.as_deref().unwrap_or(""), "");

        // Without a shadow an empty Chrome note is not known to be an edit: a written note fills it.
        let mut c = Mac::new().await;
        phone_edit(&mut server, "note", "phone note", NOW + 3000);
        server.pull(&mut c);
        c.chrome.0.push(login("me@example.com", "pw"));
        c.reconcile(NOW + 4000);
        assert_eq!(c.chrome.find("me@example.com").unwrap().note.as_deref(), Some("phone note"));
    }

    #[tokio::test]
    async fn only_the_edits_that_took_effect_change_the_shadow() {
        let mut mac = Mac::new().await;
        mac.chrome.0.extend([login("kept@example.com", "pw1"), login("lost@example.com", "pw2")]);
        let plan = mac.reconcile(NOW);
        assert_eq!(plan.shadow.0.len(), 2);
        // The connection broke after the first of two Chrome edits: the second one never ran.
        let remote = |user: &str| {
            let rec = new_record(&mapped(&login(user, "x")).unwrap(), "20000000-0000-4000-8000-0000000000aa", NOW - 5000);
            (format!("{PREFIX}{}", uuid::Uuid::new_v4()), document(&rec))
        };
        let mut other = Mac::new().await;
        for user in ["first@example.com", "second@example.com"] {
            let (id, doc) = remote(user);
            other.client.replica.rows.insert(id, Row { seq: 1, doc });
        }
        let plan = other.client.reconcile_passwords(&[], &PasswordShadow::default(), NOW).unwrap();
        assert_eq!((plan.ops.len(), plan.shadow.0.len()), (2, 2));
        let kept = plan.settle(&PasswordShadow::default(), &[true]);
        let first = plan.op_ids[0].clone();
        assert_eq!((kept.0.len(), kept.0.contains_key(&first)), (1, true));
        // A refused edit of a record that had a shadow leaves that shadow as it was.
        let before = mac.shadow.clone();
        let again = mac.reconcile(NOW + 1);
        assert_eq!(again.settle(&before, &[]), again.shadow);
    }

    #[test]
    fn only_syncable_chrome_entries_are_mapped() {
        let blocked = Login { blocked_by_user: Some(true), ..login("", "") };
        let mut basic = login("me", "pw");
        basic.scheme = 1;
        basic.signon_realm = "https://example.com/Admin Area".into();
        basic.url = "https://example.com/".into();
        let mut android = login("me", "pw");
        android.signon_realm = "android://hash@com.example.app/".into();
        let mut other_scheme = login("me", "pw");
        other_scheme.scheme = 3;
        assert!(mapped(&blocked).is_none() && mapped(&android).is_none() && mapped(&other_scheme).is_none() && mapped(&login("me", "")).is_none());
        assert_eq!(mapped(&basic).map(|m| m.scheme), Some("basic"));
        assert_eq!(login_from(&new_record(&mapped(&basic).unwrap(), "d", NOW)).scheme, 1);
        let shown = format!("{:?} {:?}", new_record(&mapped(&login("someone@example.com", "fake-secret")).unwrap(), "d", NOW), PasswordShadow::default());
        assert!(!shown.contains("someone") && !shown.contains("fake-secret"));
    }

    /// The staged record goes through the real seal, upload and open path with the same envelope fields the other clients use.
    #[tokio::test]
    async fn a_password_record_round_trips_through_the_encrypted_envelope() -> Result<()> {
        use crate::http_test::{client, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut mac = Mac { client: client(&listener)?, chrome: FakeChrome::default(), shadow: PasswordShadow::default() };
        let ring = ring(&mut mac.client)?;
        mac.client.replica.generation = Some("gen".into());
        mac.chrome.0.push(Login { note: Some("memo".into()), ..login("me@example.com", "fake-secret") });
        mac.reconcile(NOW);
        let id = mac.client.replica.data_pending.keys().next().unwrap().clone();
        let expected = mac.client.replica.data_pending[&id].clone();

        let server = async {
            let body = reply(&listener, "POST /v2/changes", 200, json!({"results": [{"id": id, "ok": true, "seq": 1}], "head": 1})).await?;
            let request: w::WriteRequest = serde_json::from_slice(&body)?;
            let [write] = request.writes.try_into().unwrap();
            assert_eq!((write.record_type.as_str(), write.id.as_str(), write.base, write.deleted), ("password", id.as_str(), 0, false));
            assert!(w::valid_record_id(&write.record_type, &write.id));
            let plain = c::open_record(&ring.key(write.epoch)?, &ring.account, "password", &write.id, write.epoch, &bytes(&write.ct)?)?;
            let doc: Value = serde_json::from_slice(&plain)?;
            assert_eq!(doc, expected);
            assert!(valid(&write.id, &doc));
            // The ciphertext is padded to the 256-byte block of `password` records and never carries the value in clear.
            assert!(!write.ct.contains("fake-secret") && bytes(&write.ct)?.windows(11).all(|w| w != b"fake-secret"));
            // A tombstone goes out with the envelope's deleted flag.
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, mac.client.flush_data(crate::data::DataKinds { passwords: true, ..Default::default() })) }).await??;
        assert!(mac.client.replica.data_pending.is_empty() && mac.client.replica.rows[&id].seq == 1);

        mac.chrome.0.clear();
        assert_eq!(mac.reconcile(NOW + 100).staged, 1);
        let server = async {
            let body = reply(&listener, "POST /v2/changes", 200, json!({"results": [{"id": id, "ok": true, "seq": 2}], "head": 2})).await?;
            let [write] = serde_json::from_slice::<w::WriteRequest>(&body)?.writes.try_into().unwrap();
            assert_eq!((write.base, write.deleted), (1, true));
            let doc: Value = serde_json::from_slice(&c::open_record(&ring.key(write.epoch)?, &ring.account, "password", &write.id, write.epoch, &bytes(&write.ct)?)?)?;
            assert!(doc["rec"]["deleted"].is_string() && doc["rec"]["password"]["v"] == "fake-secret", "a tombstone keeps the fields so a later edit can revive it");
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, mac.client.flush_data(crate::data::DataKinds { passwords: true, ..Default::default() })) }).await??;
        // The app turned the password type off: nothing is sent.
        mac.chrome.0.push(login("other@example.com", "fake-secret-2"));
        mac.reconcile(NOW + 200);
        mac.client.flush_data(crate::data::DataKinds { sites: true, archive: true, ..Default::default() }).await?;
        assert_eq!(mac.client.replica.data_pending.len(), 1);
        Ok(())
    }
}

/// Helpers for window-free runs against a real browser (the `test-switches` app bundle) and for this crate's own unit tests, which build
/// with or without the `simulator` feature. Not part of a release build.
#[cfg(any(test, feature = "simulator"))]
impl Client {
    /// A client with a throwaway identity and no server: it never touches the network.
    pub fn detached() -> Result<Client> {
        let endpoint = Endpoint::new("http://127.0.0.1:9")?;
        let id = Identity {
            origin: endpoint.base.to_string(), account: uuid::Uuid::new_v4().to_string(), device: uuid::Uuid::new_v4().to_string(),
            name: "detached".into(), access: b64(c::random_bytes::<32>()?), refresh: b64(c::random_bytes::<32>()?),
            expires: now()? + 900_000, private: c::random_bytes()?, ring: None, candidate: None, revoked: false,
            checkpoint: CheckpointBinding::new(None), refresh_started: None, restore: None, device_secret: None,
            removed_at: None, retired_ring: None,
        };
        Ok(Client { endpoint, id, store: Arc::new(store::MemoryStore::default()), replica: Replica::default(), pending_reset: None })
    }

    /// Put a row in the replica as if the server had sent it.
    pub fn inject_row(&mut self, id: &str, doc: Value) {
        self.replica.rows.insert(id.into(), Row { seq: 1, doc });
    }

    /// Pretend the server accepted every staged document: they become the replica's rows and nothing is pending.
    pub fn accept_pending(&mut self) {
        for (id, doc) in std::mem::take(&mut self.replica.data_pending) {
            let seq = self.replica.rows.get(&id).map_or(0, |row| row.seq) + 1;
            self.replica.rows.insert(id, Row { seq, doc });
        }
    }

    /// The documents the replica holds as the server's rows (not the staged ones).
    pub fn row_docs(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.replica.rows.iter().map(|(id, row)| (id, &row.doc))
    }

    /// The staged (not yet uploaded) documents.
    pub fn pending_docs(&self) -> &BTreeMap<String, Value> {
        &self.replica.data_pending
    }
}
