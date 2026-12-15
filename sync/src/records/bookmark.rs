//! `bookmark` records (design 5.6, 5.7, 6.4 and sync-protocol 3.7, 4, 5), wire-compatible with the iOS and Android clients.
//!
//! `{"kind": "bookmark"|"folder", "createdAt": ms, "title": {v, t}, "url": {v, t}, "position": {v: {parent, order}, t}, "deleted": "<HLC>"}`, id
//! `bm.<UUID>`. `parent` is `toolbar` (the bookmarks bar = the phones' favourites), `other` (Other bookmarks), `mobile` (the phones' top-level
//! list) or a folder UUID. `order` is a fractional index (`fractional.rs`); siblings sort by `(order, id)`.
//!
//! Chrome's tree (read through the bundled extension's `chrome.bookmarks`) is the local side. `Client::plan_bookmarks` stages the record edits
//! for what changed in Chrome since the last round (the shadow), then diffs the records against Chrome and returns the Chrome edits.
//!
//! What this Mac does not do:
//!  * `mobile`: an extension cannot create Chrome's Mobile bookmarks root, so records whose chain ends in `mobile` (or in a folder that was
//!    deleted) stay in the replica and are neither shown in nor removed from Chrome.
//!  * Only `http` and `https` bookmarks are synced; a bookmark with another scheme (a bookmarklet) stays in Chrome and is never touched.
//!  * Nothing is tombstoned because a record is merely absent from Chrome: only a node the shadow knew and Chrome no longer has.
use super::fractional;
use super::password::{digest, hlc, lww_ms};
use super::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use url::Url;

pub(super) const KIND: &str = "bookmark";
pub(super) const PREFIX: &str = "bm.";
pub const TOOLBAR: &str = "toolbar";
pub const OTHER: &str = "other";
pub const MOBILE: &str = "mobile";
/// Longest title (UTF-8 bytes) and address, and deepest folder (the top level is 1), as the other platforms enforce them on receive.
pub const MAX_TITLE_BYTES: usize = 16 * 1024;
pub const MAX_URL_BYTES: usize = 32 * 1024;
pub const MAX_DEPTH: usize = 64;
/// New records are not made past this many live ones (the phones stop at the same number).
pub const MAX_RECORDS: usize = 50_000;
/// One round hands the extension at most this many edits; the rest follow in the next round.
pub const MAX_OPS: usize = 3_000;
/// A duplicate the first merge asks to remove and is still there after this many rounds in a row is left alone.
const MAX_MERGE_TRIES: u8 = 4;
/// The phones' fixed root folder ids; a record never carries them.
const ROOT_IDS: [&str; 2] = ["00000000-0000-0000-0000-00000000fa70", "00000000-0000-0000-0000-00000000fa71"];
const SEP: char = '\u{1f}';

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Cell<T> {
    pub v: T,
    pub t: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub parent: String,
    pub order: String,
}

/// The encrypted `rec` of a bookmark record. Field names and JSON shapes are the iOS and Android ones exactly.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkRecord {
    pub kind: String,
    pub created_at: i64,
    pub title: Cell<String>,
    pub url: Cell<String>,
    pub position: Cell<Position>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
}

impl fmt::Debug for BookmarkRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "BookmarkRecord(<redacted>)") }
}

impl BookmarkRecord {
    pub fn latest_edit(&self) -> &str { self.title.t.as_str().max(self.url.t.as_str()).max(self.position.t.as_str()) }
    /// A tombstone loses to any field edited after it.
    pub fn is_alive(&self) -> bool { self.deleted.as_deref().is_none_or(|d| self.latest_edit() > d) }
    pub fn is_folder(&self) -> bool { self.kind == "folder" }

    /// Per field the later clock, the tombstone the later one, `kind` and `createdAt` the smaller (iOS `SyncMerge`, Android `BookmarkRecord.merged`).
    pub fn merged(&self, other: &Self) -> Self {
        fn later<T: Clone>(a: &Cell<T>, b: &Cell<T>) -> Cell<T> { if b.t > a.t { b.clone() } else { a.clone() } }
        Self {
            kind: self.kind.clone().min(other.kind.clone()),
            created_at: self.created_at.min(other.created_at),
            title: later(&self.title, &other.title),
            url: later(&self.url, &other.url),
            position: later(&self.position, &other.position),
            deleted: self.deleted.clone().max(other.deleted.clone()),
        }
    }

    fn timestamps(&self) -> [&str; 3] { [&self.title.t, &self.url.t, &self.position.t] }
}

/// The text of a title as it is sent and compared: bidirectional controls dropped, control characters turned into spaces, trimmed.
pub fn clean_title(title: &str) -> String {
    let clean: String = title.chars().filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).map(|c| if c.is_control() { ' ' } else { c }).collect();
    clean.trim().to_owned()
}

/// An address in the form two browsers agree on (`https://a.com` and `https://a.com/` are the same address).
pub fn canon(url: &str) -> String { Url::parse(url).map(|u| u.to_string()).unwrap_or_else(|_| url.to_owned()) }

/// The "same page" key of the shared protocol: no fragment, scheme and host in lower case, `/` for an empty path.
pub fn page_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) => { u.set_fragment(None); u.to_string() }
        Err(_) => url.split('#').next().unwrap_or(url).to_owned(),
    }
}

/// A web address a bookmark may have: `http` or `https`, with a host, no control characters, within 32 KB.
pub fn web_address(url: &str) -> bool {
    url.len() <= MAX_URL_BYTES && url.trim() == url && !url.chars().any(char::is_control)
        && Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

fn canonical_uuid(s: &str) -> bool { uuid::Uuid::parse_str(s).is_ok_and(|u| u.hyphenated().to_string() == s) }

/// Accepts the `bookmark` envelopes this client can read: the id names a UUID, the shape, sizes, order key, parent and clocks are right.
pub(super) fn valid(id: &str, doc: &Value) -> bool {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Some(uuid) = id.strip_prefix(PREFIX) else { return false };
    if !canonical_uuid(uuid) || ROOT_IDS.contains(&uuid) { return false }
    let Ok(r) = BookmarkRecord::deserialize(&doc["rec"]) else { return false };
    let now = now().unwrap_or(0);
    let clock_ok = |t: &str| t.splitn(3, '-').nth(2).is_some_and(|node| session::clock(t, node, now));
    let parent = r.position.v.parent.as_str();
    matches!(r.kind.as_str(), "bookmark" | "folder")
        && r.created_at >= 0
        && r.title.v.len() <= MAX_TITLE_BYTES
        && if r.is_folder() { r.url.v.len() <= MAX_URL_BYTES } else { web_address(&r.url.v) }
        && fractional::is_valid(&r.position.v.order)
        && (matches!(parent, TOOLBAR | OTHER | MOBILE) || canonical_uuid(parent) && !ROOT_IDS.contains(&parent))
        && r.timestamps().into_iter().chain(r.deleted.as_deref()).all(clock_ok)
}

/// Merge a pending local edit with the server's current row, field by field. `None`: the server row already has everything.
pub(super) fn merge(next: &Value, old: &Value) -> Option<Value> {
    if old["writeMin"].as_u64().is_none_or(|n| n > 2) { return None }
    let (Ok(mine), Ok(theirs)) = (BookmarkRecord::deserialize(&next["rec"]), BookmarkRecord::deserialize(&old["rec"])) else { return None };
    let merged = theirs.merged(&mine);
    // Start from the server row so fields this client does not know survive the edit.
    let mut doc = old.clone();
    let Ok(mut fields) = serde_json::to_value(&merged) else { return None };
    // Fields this client does not know inside a field's own `{v, t}` and inside `position.v` survive too, from either copy (the cell that wins
    // replaces the other whole). A tombstone that was revived stays revived.
    super::keep_unknown(&mut fields, &old["rec"], &next["rec"], merged.deleted.is_some());
    let (Some(out), Value::Object(fields)) = (doc["rec"].as_object_mut(), fields) else { return None };
    out.remove("deleted");
    out.extend(fields);
    (doc["rec"] != old["rec"]).then_some(doc)
}

/// Whether the envelope carries the `deleted` flag: tombstoned and not revived by a later edit.
pub(super) fn dead(doc: &Value) -> bool { BookmarkRecord::deserialize(&doc["rec"]).is_ok_and(|r| !r.is_alive()) }

// ---------------------------------------------------------------------------------------------------------------------------------------------
// Chrome's tree.

/// One bookmark or folder of Chrome's tree (`bookmarkTree` of the bundled extension).
#[derive(Clone, PartialEq)]
pub struct LocalNode {
    pub id: String,
    pub parent: String,
    pub index: usize,
    pub title: String,
    /// `None` for a folder.
    pub url: Option<String>,
    /// `bookmarks-bar`, `other`, `mobile` or `managed` for a root folder.
    pub root: Option<String>,
    pub added_ms: i64,
}

impl fmt::Debug for LocalNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "LocalNode({}, <redacted>)", self.id) }
}

/// What `bookmarkTree` answered: the change count read before the tree, the epoch of that count (a count that starts over, because the extension's
/// worker restarted, comes with another epoch), and every node (parents before children).
#[derive(Clone, Debug, Default)]
pub struct LocalTree {
    pub seq: String,
    pub epoch: String,
    pub nodes: Vec<LocalNode>,
}

pub fn parse_tree(text: &str) -> Result<LocalTree> {
    let value: Value = serde_json::from_str(text)?;
    let nodes = value["nodes"].as_array().context("no bookmark nodes")?;
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        let row = n.as_array().filter(|r| r.len() >= 7).context("malformed bookmark node")?;
        out.push(LocalNode {
            id: row[0].as_str().context("node id")?.to_owned(),
            parent: row[1].as_str().context("node parent")?.to_owned(),
            index: row[2].as_u64().unwrap_or(0) as usize,
            title: row[3].as_str().unwrap_or("").to_owned(),
            url: row[4].as_str().map(str::to_owned),
            root: row[5].as_str().map(str::to_owned),
            added_ms: row[6].as_i64().unwrap_or(0).max(0),
        });
    }
    Ok(LocalTree { seq: value["seq"].to_string(), epoch: value["epoch"].as_str().unwrap_or("").to_owned(), nodes: out })
}

/// Chrome's `mobile` root cannot be made through an extension, so the phones' top-level list lives in a folder of Other bookmarks named like
/// that root. The folder is found by the Chrome id the shadow keeps (`BookmarkShadow::mobile`), never by its title, once it is known: renamed or
/// moved by the user it is still the phones' list, and it is never uploaded as a folder of its own.
pub const MOBILE_FOLDER: &str = "모바일 북마크";

/// The Chrome id of the folder that stands for the `mobile` root: the one the shadow knows (`None` when the user deleted it), or, while none is
/// known yet, an untracked folder of that name at the top of Other bookmarks (one an interrupted round made).
fn stand_in<'a>(nodes: &'a [LocalNode], shadow: &BookmarkShadow) -> Option<&'a str> {
    if let Some(id) = &shadow.mobile { return nodes.iter().find(|n| n.id == *id && n.url.is_none() && n.root.is_none()).map(|n| n.id.as_str()) }
    let other = nodes.iter().find(|n| n.root.as_deref() == Some("other"))?;
    nodes.iter().find(|n| n.parent == other.id && n.url.is_none() && n.root.is_none() && clean_title(&n.title) == MOBILE_FOLDER && !shadow.nodes.contains_key(&n.id)).map(|n| n.id.as_str())
}

/// The syncable part of Chrome's tree: under the bookmarks bar, Other bookmarks and the folder that stands for the phones' top-level list, web
/// bookmarks and the folders holding them, within the limits.
struct View<'a> {
    by_id: BTreeMap<&'a str, &'a LocalNode>,
    /// `toolbar`, `other` and (when the stand-in folder exists) `mobile` to the Chrome id of the folder.
    roots: BTreeMap<&'static str, &'a str>,
    /// Syncable nodes, parents before children, in Chrome's order.
    order: Vec<&'a str>,
    /// Syncable children of a Chrome id (root or folder), in Chrome's order.
    kids: BTreeMap<&'a str, Vec<&'a str>>,
    depth: BTreeMap<&'a str, usize>,
}

impl<'a> View<'a> {
    fn new(nodes: &'a [LocalNode], mobile: Option<&str>) -> Result<Self> {
        let by_id: BTreeMap<&str, &LocalNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut children: BTreeMap<&str, Vec<&LocalNode>> = BTreeMap::new();
        for n in nodes { children.entry(n.parent.as_str()).or_default().push(n); }
        for list in children.values_mut() { list.sort_by_key(|n| n.index); }
        let mut roots = BTreeMap::new();
        for n in nodes {
            match n.root.as_deref() {
                Some("bookmarks-bar") => { roots.insert(TOOLBAR, n.id.as_str()); }
                Some("other") => { roots.insert(OTHER, n.id.as_str()); }
                _ => {}
            }
        }
        ensure!(roots.len() == 2, "the bookmark roots are missing");
        let mobile = mobile.and_then(|m| by_id.get(m)).map(|n| n.id.as_str());
        if let Some(id) = mobile { roots.insert(MOBILE, id); }
        let mut view = View { by_id, roots, order: Vec::new(), kids: BTreeMap::new(), depth: BTreeMap::new() };
        let mut stack: Vec<(&LocalNode, usize)> = Vec::new();
        // Preorder: the last root pushed (the bookmarks bar) is walked first, each folder's first child first.
        for root in view.roots.values() {
            for child in children.get(root).into_iter().flatten().rev() { stack.push((child, 1)); }
        }
        let mut visited: Vec<(&LocalNode, usize)> = Vec::new();
        while let Some((node, depth)) = stack.pop() {
            // The stand-in folder is a root, not a node: wherever it sits it is neither walked as a folder nor made a record.
            if Some(node.id.as_str()) == mobile { continue }
            let ok = clean_title(&node.title).len() <= MAX_TITLE_BYTES && match &node.url {
                None => depth <= MAX_DEPTH,
                Some(url) => web_address(url),
            };
            if !ok { continue }
            visited.push((node, depth));
            if node.url.is_none() { for child in children.get(node.id.as_str()).into_iter().flatten().rev() { stack.push((child, depth + 1)); } }
        }
        for (node, depth) in visited {
            view.order.push(node.id.as_str());
            view.depth.insert(node.id.as_str(), depth);
            view.kids.entry(node.parent.as_str()).or_default().push(node.id.as_str());
        }
        Ok(view)
    }

    fn node(&self, id: &str) -> &'a LocalNode { self.by_id[id] }

    /// `toolbar`, `other` or `mobile` for the Chrome id of a root.
    fn root_key(&self, chrome_id: &str) -> Option<&'static str> { self.roots.iter().find(|(_, id)| **id == chrome_id).map(|(key, _)| *key) }

    /// The parent key (`toolbar`, `other`, `mobile` or a folder uuid) of a syncable node, `None` when its folder has no uuid (yet).
    fn parent_key(&self, uuid_of: &BTreeMap<&str, String>, id: &str) -> Option<String> {
        let parent = self.node(id).parent.as_str();
        self.root_key(parent).map(str::to_owned).or_else(|| uuid_of.get(parent).cloned())
    }
}

// ---------------------------------------------------------------------------------------------------------------------------------------------
// The records as a tree.

pub struct Item {
    pub folder: bool,
    pub title: String,
    pub url: String,
    /// `toolbar`, `other`, `mobile` or the uuid of a live folder.
    pub parent: String,
    /// The root the chain of parents ends in.
    pub root: String,
}

impl Item {
    /// Whether Chrome shows it: it hangs from the bookmarks bar, Other bookmarks or the folder that stands for the phones' top-level list.
    pub fn applicable(&self) -> bool { matches!(self.root.as_str(), TOOLBAR | OTHER | MOBILE) }
}

/// The live records laid out as a tree (sync-protocol 4): a parent that is gone or not a folder puts the item at the top (`mobile`), a loop
/// is cut where the item moved last, a chain deeper than 64 folders is cut, and siblings sort by `(order, id)`.
pub struct Tree {
    pub items: BTreeMap<String, Item>,
    pub children: BTreeMap<String, Vec<String>>,
}

pub type Rows = BTreeMap<String, (BookmarkRecord, bool)>;

pub fn project(rows: &Rows) -> Tree {
    let alive: BTreeMap<&str, &BookmarkRecord> = rows.iter().filter(|(_, (r, _))| r.is_alive()).filter_map(|(id, (r, _))| Some((id.strip_prefix(PREFIX)?, r))).collect();
    let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
    for (id, rec) in &alive {
        let declared = rec.position.v.parent.as_str();
        if declared != *id && alive.get(declared).is_some_and(|p| p.is_folder()) { parent.insert(id, declared); }
    }
    // Cut loops: in each, the item whose `position.t` is the largest (the last mover; the id breaks a tie) goes to the top.
    let mut done: BTreeSet<&str> = BTreeSet::new();
    for start in alive.keys() {
        if done.contains(start) { continue }
        let (mut path, mut at): (Vec<&str>, BTreeMap<&str, usize>) = (Vec::new(), BTreeMap::new());
        let mut current = Some(*start);
        while let Some(node) = current.filter(|n| !done.contains(n)) {
            if let Some(&from) = at.get(node) {
                if let Some(breaker) = path[from..].iter().max_by(|a, b| (&alive[*a].position.t, **a).cmp(&(&alive[*b].position.t, **b))) { parent.remove(breaker); }
                break;
            }
            at.insert(node, path.len());
            path.push(node);
            current = parent.get(node).copied();
        }
        done.extend(path);
    }
    // Cut chains deeper than the limit.
    let mut depth: BTreeMap<&str, usize> = BTreeMap::new();
    for id in parent.keys().copied().collect::<Vec<_>>() {
        if depth.contains_key(id) { continue }
        let (mut chain, mut base, mut current) = (Vec::new(), 0, Some(id));
        while let Some(node) = current {
            if let Some(&known) = depth.get(node) { base = known; break }
            chain.push(node);
            current = parent.get(node).copied();
        }
        for node in chain.into_iter().rev() { base += 1; depth.insert(node, base); }
    }
    for (id, d) in &depth { if *d > MAX_DEPTH { parent.remove(id); } }

    let top = |rec: &BookmarkRecord| if matches!(rec.position.v.parent.as_str(), TOOLBAR | OTHER) { rec.position.v.parent.clone() } else { MOBILE.to_owned() };
    let mut items: BTreeMap<String, Item> = BTreeMap::new();
    let mut roots: BTreeMap<&str, String> = BTreeMap::new();
    for (id, rec) in &alive {
        let parent_key = parent.get(id).map_or_else(|| top(rec), |p| (*p).to_owned());
        items.insert((*id).to_owned(), Item { folder: rec.is_folder(), title: rec.title.v.clone(), url: rec.url.v.clone(), parent: parent_key, root: String::new() });
    }
    for id in alive.keys() {
        // Walk up to the first item whose root is known (the chains have no loops now).
        let (mut chain, mut current) = (Vec::new(), *id);
        let root = loop {
            if let Some(root) = roots.get(current) { break root.clone() }
            let p = items[current].parent.as_str();
            chain.push(current);
            if matches!(p, TOOLBAR | OTHER | MOBILE) { break p.to_owned() }
            current = alive.get_key_value(p).map_or(current, |(k, _)| *k);
            if chain.contains(&current) { break MOBILE.to_owned() }
        };
        for node in chain { roots.insert(node, root.clone()); }
    }
    for (id, item) in items.iter_mut() { item.root = roots.get(id.as_str()).cloned().unwrap_or_else(|| MOBILE.to_owned()); }
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, item) in &items { children.entry(item.parent.clone()).or_default().push(id.clone()); }
    for list in children.values_mut() { list.sort_by(|a, b| (&alive[a.as_str()].position.v.order, a).cmp(&(&alive[b.as_str()].position.v.order, b))); }
    Tree { items, children }
}

// ---------------------------------------------------------------------------------------------------------------------------------------------
// The shadow, the ops and the plan.

/// What a Chrome node looked like when the last round ended (digests, no titles or addresses).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub uuid: String,
    pub folder: bool,
    /// `toolbar`, `other`, `mobile` or the folder's uuid.
    pub parent: String,
    pub title: String,
    pub url: String,
    /// The newest clock the record had when the node was last accounted for: a deletion is dated after it, so it beats what this Mac knew.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub t: String,
}

/// How far apart two observations are recorded (a quiet round does not rewrite the sealed file for the clock alone).
const SEEN_STEP_MS: i64 = 60_000;

/// The Chrome nodes this Mac accounted for (Chrome id to record) and the order of each folder's children (record ids), as the last round left them.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BookmarkShadow {
    pub nodes: BTreeMap<String, Seen>,
    pub orders: BTreeMap<String, Vec<String>>,
    /// The Chrome id of the folder that stands for the phones' top-level list (`MOBILE_FOLDER`), once it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mobile: Option<String>,
    /// The epoch of the extension's change count at the last round. The same epoch next time means Chrome and its extension kept running, so
    /// nodes that are gone were deleted (and not lost with a profile).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub epoch: String,
    /// When a node this Mac knows was first seen missing (Chrome id to Unix ms): the time of the tree read that first showed it gone, which is
    /// the time the deletion is dated with.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gone: BTreeMap<String, i64>,
    /// When Chrome's tree was last looked at (Unix ms, to the minute): a deletion nobody saw happen is dated no later than this.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seen_ms: i64,
    /// Folders (parent keys) whose children a remote reorder was moving when the answer of an edit list was lost: Chrome may hold an
    /// intermediate order of those moves, which is never read as a reorder made here. An order those moves cannot have made is the user's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lost: BTreeMap<String, LostMoves>,
    /// The first merge is not finished (a duplicate folder's contents were moved, or a duplicate is still to be removed): the next round
    /// matches by folder path and page again, against `merge_base` only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merging: bool,
    /// The records the server had when the first merge began (record ids): the only ones a Chrome node is matched to by folder path and page, so
    /// a record this Mac staged itself since is never taken for what a phone has.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub merge_base: BTreeSet<String>,
    /// The duplicates (Chrome ids) the last round planned to remove and did not confirm, and how many rounds in a row they were left.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub merge_left: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub merge_tries: u8,
    /// Duplicates that would not go (Chrome ids): they stay in Chrome as they are, never uploaded and never removed.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub kept: BTreeSet<String>,
}

/// The moves of a remote reorder whose answer was lost, for one folder: the folder's children (record ids) as Chrome had them before, and each
/// move that may have run, in order (the record, and whether it went into the folder or out of it).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LostMoves {
    pub before: Vec<String>,
    pub moves: Vec<(String, bool)>,
}

impl LostMoves {
    /// Whether `order` (the folder's children as Chrome has them now) is what some prefix of these moves leaves: the half of a reorder, which is
    /// not the user's doing. Only records both sides know are compared (one the user deleted or added since is no reorder).
    fn explains(&self, order: &[String]) -> bool {
        let wanted: BTreeSet<&str> = order.iter().map(String::as_str).collect();
        let mut state: Vec<&str> = self.before.iter().map(String::as_str).collect();
        let same = |state: &[&str]| {
            let known: BTreeSet<&str> = state.iter().copied().collect();
            state.iter().copied().filter(|u| wanted.contains(u)).eq(order.iter().map(String::as_str).filter(|u| known.contains(u)))
        };
        if same(&state) { return true }
        for (uuid, into) in &self.moves {
            state.retain(|u| *u != uuid.as_str());
            if *into { state.push(uuid.as_str()); }
            if same(&state) { return true }
        }
        false
    }
}

fn is_zero(n: &i64) -> bool { *n == 0 }
fn is_zero_u8(n: &u8) -> bool { *n == 0 }

impl fmt::Debug for BookmarkShadow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "BookmarkShadow({} nodes)", self.nodes.len()) }
}

/// Chrome with none of the nodes it had, and not the extension run that saw them: a profile that lost its bookmarks, not twenty deletions.
/// Deletions this Mac saw happen (`gone`, kept in the shadow with the epoch that saw them) are no loss, also after a restart changed the epoch:
/// when every node that is missing was seen going, the user deleted them.
fn profile_lost(ids: &BTreeSet<&str>, shadow: &BookmarkShadow, same_epoch: bool) -> bool {
    if shadow.nodes.len() < 20 || same_epoch || shadow.nodes.keys().any(|id| ids.contains(id.as_str())) { return false }
    // The stand-in folder's own contents were never deletions of the phones' bookmarks (they are made again), so they need no observation.
    let under = if shadow.mobile.as_deref().is_some_and(|m| !ids.contains(m)) { under_mobile(shadow) } else { BTreeSet::new() };
    shadow.nodes.iter().any(|(id, seen)| !shadow.gone.contains_key(id) && !under.contains(&seen.uuid))
}

/// The records under the stand-in folder, by the shadow's own parent links: what the user's deleting that folder takes with it.
fn under_mobile(shadow: &BookmarkShadow) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = shadow.nodes.values().filter(|s| s.parent == MOBILE).map(|s| s.uuid.clone()).collect();
    loop {
        let before = set.len();
        for seen in shadow.nodes.values() { if set.contains(&seen.parent) { set.insert(seen.uuid.clone()); } }
        if set.len() == before { return set }
    }
}

/// When a node the shadow knew and Chrome no longer has was deleted, as far as this Mac can tell: when it was first seen missing (the time of
/// the tree read that showed it gone), and when no read did (`observe` did not run) no later than the last look at the tree.
fn deletion_ms(shadow: &BookmarkShadow, chrome_id: &str, now: i64) -> i64 {
    shadow.gone.get(chrome_id).copied().or((shadow.seen_ms > 0).then_some(shadow.seen_ms)).unwrap_or(now).min(now)
}

/// Note what Chrome's tree shows without changing anything in it or in the records: which nodes the shadow knows are gone and when this Mac
/// first saw them gone (the time of this read of the tree, `now`: each node is dated by its own first sighting, never by the time another
/// change was noticed), and the time of the look. Run at the start of every round, also one that cannot reach the server, so a deletion is dated
/// by when it was seen and not by the round that finally gets through (after a phone moved a bookmark out of the deleted folder).
/// `None`: nothing to keep.
pub fn observe(tree: &LocalTree, shadow: &BookmarkShadow, now: i64) -> Option<BookmarkShadow> {
    let ids: BTreeSet<&str> = tree.nodes.iter().map(|n| n.id.as_str()).collect();
    if profile_lost(&ids, shadow, !tree.epoch.is_empty() && tree.epoch == shadow.epoch) { return None }
    let mut next = shadow.clone();
    let lost_mobile = shadow.mobile.as_deref().is_some_and(|m| !ids.contains(m));
    let under = if lost_mobile { under_mobile(shadow) } else { BTreeSet::new() };
    next.gone.retain(|id, _| shadow.nodes.contains_key(id) && !ids.contains(id.as_str()));
    for (id, seen) in &shadow.nodes {
        if !ids.contains(id.as_str()) && !under.contains(&seen.uuid) { next.gone.entry(id.clone()).or_insert(now); }
    }
    if !tree.epoch.is_empty() { next.epoch = tree.epoch.clone(); }
    if now - next.seen_ms >= SEEN_STEP_MS { next.seen_ms = now; }
    (next != *shadow).then_some(next)
}

/// A Chrome node an edit names: a Chrome id, or a node an earlier edit of the same list makes.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Id(String),
    Ref(String),
}

impl Target {
    fn json(&self) -> Value { match self { Target::Id(id) => json!(id), Target::Ref(name) => json!({ "ref": name }) } }
}

/// What a node has to be for the edit to go ahead (the value this round read), so an edit the user made since is never overwritten.
#[derive(Clone, PartialEq)]
pub struct Expect {
    pub title: String,
    pub url: Option<String>,
}

/// Where a node was when this round read it: the Chrome id of its parent and its index there. A move or removal goes ahead only while the node
/// is still there, so a node the user moved meanwhile is never put back or deleted.
pub type Place = (String, usize);

#[derive(Clone, PartialEq)]
pub enum BookmarkOp {
    /// `uuid` is `MOBILE` for the folder that stands for the phones' top-level list.
    Create { name: String, parent: Target, parent_key: String, uuid: String, folder: bool, title: String, url: Option<String>, known: String },
    Update { id: String, uuid: String, title: Option<String>, url: Option<String>, expect: Expect },
    /// To the end of `parent`.
    Move { id: Target, parent: Target, parent_key: String, from: Option<Place> },
    Remove { id: String, expect: Expect, from: Option<Place> },
}

impl fmt::Debug for BookmarkOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self { BookmarkOp::Create { .. } => "Create", BookmarkOp::Update { .. } => "Update", BookmarkOp::Move { .. } => "Move", BookmarkOp::Remove { .. } => "Remove" };
        write!(f, "BookmarkOp::{name}(<redacted>)")
    }
}

impl BookmarkOp {
    fn json(&self) -> Value {
        let expect = |e: &Expect| json!({ "title": e.title, "url": e.url });
        match self {
            BookmarkOp::Create { name, parent, title, url, .. } => {
                let mut v = json!({ "op": "create", "ref": name, "parent": parent.json(), "title": title });
                if let Some(url) = url { v["url"] = json!(url); }
                v
            }
            BookmarkOp::Update { id, title, url, expect: e, .. } => {
                let mut v = json!({ "op": "update", "id": id, "expect": expect(e) });
                if let Some(title) = title { v["title"] = json!(title); }
                if let Some(url) = url { v["url"] = json!(url); }
                v
            }
            BookmarkOp::Move { id, parent, from, .. } => {
                let mut v = json!({ "op": "moveEnd", "id": id.json(), "parent": parent.json() });
                if let Some((at, index)) = from { v["expect"] = json!({ "parent": at, "index": index }); }
                v
            }
            BookmarkOp::Remove { id, expect: e, from } => {
                let mut cond = expect(e);
                if let Some((at, index)) = from { cond["parent"] = json!(at); cond["index"] = json!(index); }
                json!({ "op": "remove", "id": id, "expect": cond })
            }
        }
    }
}

/// A node as the extension read it back after a write.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadBack {
    pub parent: String,
    pub index: usize,
    pub title: String,
    pub url: Option<String>,
}

/// An edit that took effect: the Chrome id it answered with and, when the read-back worked, the node as Chrome holds it now.
#[derive(Clone, Debug, PartialEq)]
pub struct Landed {
    pub id: String,
    pub node: Option<ReadBack>,
}

/// What became of one edit.
#[derive(Clone, Debug, PartialEq)]
pub enum Applied {
    /// It took effect.
    Done(Landed),
    /// Chrome (or the condition) refused it: nothing changed.
    Refused,
    /// The answer was lost: the edit may or may not have run.
    Unknown,
}

impl Applied {
    /// An edit that took effect, with no read-back.
    pub fn done(id: impl Into<String>) -> Self { Applied::Done(Landed { id: id.into(), node: None }) }
}

/// The shadow being built: every node with its parent and digests, each parent's syncable children in order, and (to give an edit the place it
/// expects) every Chrome parent's children as Chrome has them, syncable or not. Keys are Chrome ids (`ref:<name>` for a node an edit of the list
/// makes, until its real id is known).
#[derive(Clone, Default)]
struct Sim {
    nodes: BTreeMap<String, Seen>,
    kids: BTreeMap<String, Vec<String>>,
    /// Chrome parent id to every child, in Chrome's order.
    all: BTreeMap<String, Vec<String>>,
    /// Chrome node id to Chrome parent id.
    at: BTreeMap<String, String>,
    /// The Chrome id of the stand-in folder, once it exists.
    mobile: Option<String>,
}

impl Sim {
    fn key(target: &Target, refs: &BTreeMap<String, String>) -> String {
        match target { Target::Id(id) => id.clone(), Target::Ref(name) => refs.get(name).cloned().unwrap_or_else(|| format!("ref:{name}")) }
    }

    /// Where Chrome has the node now (as far as the edits so far go).
    fn place(&self, key: &str) -> Option<Place> {
        let parent = self.at.get(key)?;
        Some((parent.clone(), self.all.get(parent)?.iter().position(|k| k == key)?))
    }

    /// Chrome cannot move a folder into itself or one of its descendants. Follow physical
    /// parents (including the stand-in), failing closed if the chain itself is cyclic.
    fn would_cycle(&self, id: &str, parent: &str) -> bool {
        let mut parent = parent;
        for _ in 0..=self.at.len() {
            if parent == id { return true }
            let Some(next) = self.at.get(parent) else { return false };
            parent = next;
        }
        true
    }

    fn detach(&mut self, key: &str) {
        if let Some(node) = self.nodes.get(key)
            && let Some(list) = self.kids.get_mut(&node.parent) { list.retain(|k| k != key); }
        if let Some(parent) = self.at.remove(key)
            && let Some(list) = self.all.get_mut(&parent) { list.retain(|k| k != key); }
    }

    /// The effect of an edit that took effect. `created` is the Chrome id of a created node (or its `ref:` placeholder while planning); `back` is the
    /// node as Chrome read it after the write: what Chrome holds is what the shadow digests, not what the edit asked for.
    fn apply(&mut self, op: &BookmarkOp, created: Option<&str>, refs: &mut BTreeMap<String, String>, back: Option<&ReadBack>) {
        let digests = |title: &str, url: Option<&str>| (digest(&clean_title(title)), digest(&canon(url.unwrap_or(""))));
        match op {
            BookmarkOp::Create { name, parent, parent_key, uuid, folder, title, url, known } => {
                let Some(id) = created else { return };
                refs.insert(name.clone(), id.to_owned());
                let at = Self::key(parent, refs);
                self.all.entry(at.clone()).or_default().push(id.to_owned());
                self.at.insert(id.to_owned(), at);
                if uuid == MOBILE { self.mobile = Some(id.to_owned()); return }
                let (title, url) = match back { Some(b) => digests(&b.title, b.url.as_deref()), None => digests(title, url.as_deref()) };
                self.nodes.insert(id.to_owned(), Seen { uuid: uuid.clone(), folder: *folder, parent: parent_key.clone(), title, url, t: known.clone() });
                self.kids.entry(parent_key.clone()).or_default().push(id.to_owned());
            }
            BookmarkOp::Update { id, title, url, .. } => {
                // Only the fields the edit wrote are settled, as Chrome holds them now. The other one keeps what this round read: if it differs in
                // Chrome by now (the user edited it while this edit ran), the next round sees a local edit and never writes the record over it.
                if let Some(node) = self.nodes.get_mut(id) {
                    if let Some(title) = title { node.title = match back { Some(b) => digest(&clean_title(&b.title)), None => digest(&clean_title(title)) }; }
                    if let Some(url) = url { node.url = match back { Some(b) => digest(&canon(b.url.as_deref().unwrap_or(""))), None => digest(&canon(url)) }; }
                }
            }
            BookmarkOp::Move { id, parent, parent_key, .. } => {
                let key = Self::key(id, refs);
                self.detach(&key);
                let at = Self::key(parent, refs);
                self.all.entry(at.clone()).or_default().push(key.clone());
                self.at.insert(key.clone(), at);
                if let Some(node) = self.nodes.get_mut(&key) {
                    node.parent = parent_key.clone();
                    self.kids.entry(parent_key.clone()).or_default().push(key);
                }
            }
            BookmarkOp::Remove { id, .. } => {
                self.detach(id);
                self.nodes.remove(id);
            }
        }
    }

    /// Whether the read-back of a landed edit shows what the edit meant: a move that left the node somewhere else was undone by the user meanwhile.
    fn as_meant(&self, op: &BookmarkOp, landed: &Landed, refs: &BTreeMap<String, String>) -> bool {
        match (op, &landed.node) {
            (BookmarkOp::Move { parent, .. }, Some(back)) => back.parent == Self::key(parent, refs),
            _ => true,
        }
    }

    /// The record ids of a folder's children as this simulation has them.
    fn order_of(&self, parent_key: &str) -> Vec<String> {
        self.kids.get(parent_key).into_iter().flatten().filter_map(|k| self.nodes.get(k)).map(|n| n.uuid.clone()).collect()
    }

    /// Note a move that may have run (its answer was lost) in the folders it touches: where the folder's children stood before the first such
    /// move, and each move after it, in order.
    fn note_move(&self, lost: &mut BTreeMap<String, LostMoves>, id: &Target, parent_key: &str, refs: &BTreeMap<String, String>) {
        let Some(node) = self.nodes.get(&Self::key(id, refs)) else { return };
        let mut touch = |folder: &str, into: bool| {
            let entry = lost.entry(folder.to_owned()).or_insert_with(|| LostMoves { before: self.order_of(folder), moves: Vec::new() });
            entry.moves.push((node.uuid.clone(), into));
        };
        touch(parent_key, true);
        if node.parent != parent_key { touch(&node.parent, false); }
    }

    fn into_shadow(self) -> BookmarkShadow {
        let orders = self.kids.iter().map(|(parent, list)| (parent.clone(), list.iter().filter_map(|k| self.nodes.get(k)).map(|n| n.uuid.clone()).collect::<Vec<_>>())).filter(|(_, l)| !l.is_empty()).collect();
        let nodes = self.nodes.into_iter().filter(|(k, _)| !k.starts_with("ref:")).collect();
        BookmarkShadow { nodes, orders, mobile: self.mobile.filter(|m| !m.starts_with("ref:")), ..Default::default() }
    }
}

/// The result of one plan: Chrome edits, the shadow as it was read, and how many records were staged.
#[derive(Clone)]
pub struct BookmarkPlan {
    pub ops: Vec<BookmarkOp>,
    pub staged: usize,
    /// More edits are due than this round carries.
    pub truncated: bool,
    /// A duplicate folder's contents were moved: another round has to match what is left by folder path and page.
    pub merging: bool,
    base: Sim,
    epoch: String,
    seen_ms: i64,
    /// What the first merge keeps while it is not finished: the records it matches against, the duplicates it asks to remove (the edit that
    /// removes each and the Chrome id), how many rounds in a row the same ones were left, and the duplicates it gave up on.
    merge_base: BTreeSet<String>,
    merge_items: Vec<(usize, String)>,
    merge_tries: u8,
    kept: BTreeSet<String>,
}

impl fmt::Debug for BookmarkPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "BookmarkPlan({} edits, {} staged)", self.ops.len(), self.staged) }
}

impl BookmarkPlan {
    /// The list for the extension's `bookmarkApply`.
    pub fn edits_json(&self) -> String { Value::Array(self.ops.iter().map(BookmarkOp::json).collect()).to_string() }

    /// The shadow to keep once the edits ran. `results[i]` is what became of edit `i`. Only edits that landed (and, when the read-back shows
    /// it, as meant) move the shadow, with the digests of what Chrome holds; a refused one leaves the node as this round read it, so the next
    /// round sees the real state (a node Chrome would not take is never read as one the user deleted). A move whose answer was lost may
    /// have run: the moves of its folders are kept, so the order Chrome then has is not read as a reorder made here when those moves can have
    /// made it. The first merge is not over while a duplicate it asked to remove is still there (refused, lost or cut off by the limit).
    pub fn settle(&self, results: &[Applied]) -> BookmarkShadow {
        let mut sim = self.base.clone();
        let mut refs = BTreeMap::new();
        let mut lost: BTreeMap<String, LostMoves> = BTreeMap::new();
        let mut unanswered_move = false;
        for (op, result) in self.ops.iter().zip(results) {
            unanswered_move |= matches!((op, result), (BookmarkOp::Move { .. }, Applied::Unknown));
            // From the first move that may have run on, every move may have: each is a step the order in Chrome can be at.
            if let (true, BookmarkOp::Move { id, parent_key, .. }) = (unanswered_move, op) { sim.note_move(&mut lost, id, parent_key, &refs); }
            if let Applied::Done(landed) = result && sim.as_meant(op, landed, &refs) { sim.apply(op, Some(&landed.id), &mut refs, landed.node.as_ref()); }
        }
        let left: BTreeSet<String> = self.merge_items.iter().filter(|(at, _)| !matches!(results.get(*at), Some(Applied::Done(_)))).map(|(_, id)| id.clone()).collect();
        let mut shadow = sim.into_shadow();
        shadow.epoch = self.epoch.clone();
        shadow.seen_ms = self.seen_ms;
        shadow.lost = lost;
        shadow.merging = self.merging || !left.is_empty();
        if shadow.merging {
            shadow.merge_base = self.merge_base.clone();
            shadow.merge_tries = self.merge_tries;
            shadow.merge_left = left;
        }
        shadow.kept = self.kept.clone();
        shadow
    }
}

/// `bookmarkApply`'s answer as one entry per edit. An answer that does not fit the edits counts as every edit unknown.
pub fn parse_apply(text: &str, count: usize) -> Vec<Applied> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(text) else { return vec![Applied::Unknown; count] };
    if list.len() != count { return vec![Applied::Unknown; count] }
    list.iter().map(|r| {
        if r["ok"] != true { return Applied::Refused }
        let Some(id) = r["id"].as_str().filter(|id| !id.is_empty()) else { return Applied::Unknown };
        let node = r["node"].as_object().and_then(|n| Some(ReadBack {
            parent: n.get("parent")?.as_str()?.to_owned(), index: n.get("index")?.as_u64()? as usize,
            title: n.get("title")?.as_str()?.to_owned(), url: n.get("url").and_then(Value::as_str).map(str::to_owned),
        }));
        Applied::Done(Landed { id: id.to_owned(), node })
    }).collect()
}

/// A folder's path from the top as the first merge compares it, following the record's declared parents through live and deleted records alike.
fn declared_path(rows: &Rows, parent: &str, depth: usize) -> Option<String> {
    if matches!(parent, TOOLBAR | OTHER | MOBILE) { return Some(parent.to_owned()) }
    if depth > MAX_DEPTH { return None }
    let (rec, _) = rows.get(&format!("{PREFIX}{parent}"))?;
    if !rec.is_folder() { return None }
    Some(format!("{}{SEP}{}", declared_path(rows, &rec.position.v.parent, depth + 1)?, rec.title.v))
}

impl Client {
    /// Every bookmark row (a pending local edit in place of the stored row), dead ones included, with whether this client may write it.
    fn bookmark_rows(&self) -> Rows {
        let ids: BTreeSet<&String> = self.replica.rows.keys().chain(self.replica.data_pending.keys()).filter(|id| id.starts_with(PREFIX)).collect();
        ids.into_iter().filter_map(|id| {
            let doc = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc))?;
            if !valid(id, doc) { return None }
            Some((id.clone(), (BookmarkRecord::deserialize(&doc["rec"]).ok()?, doc["writeMin"].as_u64().is_some_and(|n| n <= 2))))
        }).collect()
    }

    /// The live bookmarks and folders (for tests and display).
    pub fn bookmarks(&self) -> Tree { project(&self.bookmark_rows()) }

    fn put_bookmark(&mut self, rows: &mut Rows, staged: &mut usize, id: &str, rec: BookmarkRecord) {
        let mut doc = super::data::document(&rec);
        // Fields this client does not know stay as the stored copy has them.
        if let Some(old) = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|r| &r.doc)) { extensions(&mut doc, old); }
        self.replica.data_pending.insert(id.into(), doc);
        rows.insert(id.into(), (rec, true));
        *staged += 1;
    }

    /// Compare Chrome's bookmarks with the replica: stage the record edits (uploaded by `flush_data`) and return the Chrome edits. `tree` is the
    /// whole `bookmarkTree` answer; `shadow` is what the last round left (empty the first time, which merges the two sides by folder path and page
    /// the way the phones merge on their first sync). Call at most one plan per sync round, after the replica was fetched.
    pub fn plan_bookmarks(&mut self, tree: &LocalTree, shadow: &BookmarkShadow, now: i64) -> Result<BookmarkPlan> {
        let device = self.device_id().to_owned();
        let nodes: &[LocalNode] = &tree.nodes;
        let epoch = tree.epoch.clone();
        let all_ids: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let mut shadow = shadow.clone();
        // Chrome with none of the nodes it had, and not the run of the extension that saw them: a profile that lost its bookmarks, not twenty
        // deletions. The records come back instead.
        // (The folder that stands for the phones' list stays known: it is a folder of the user's, never one of the records.)
        if profile_lost(&all_ids, &shadow, !tree.epoch.is_empty() && tree.epoch == shadow.epoch) { shadow = BookmarkShadow { mobile: shadow.mobile.take(), ..Default::default() }; }
        let view = View::new(nodes, stand_in(nodes, &shadow))?;
        let mut rows = self.bookmark_rows();
        let first = shadow.nodes.is_empty();
        // The first merge: by folder path and page, many to one, as the phones do it. It goes on while a duplicate folder is being merged or a
        // duplicate it asked to remove is still there.
        let loose_round = first || shadow.merging;
        // What it matches against is built once, from what the server had when it began (as the phones do), and kept in the shadow: a record this
        // Mac staged since (a Mac-only bookmark of an earlier pass) is never taken for something a phone has.
        let merge_base: BTreeSet<String> = if !loose_round { BTreeSet::new() } else if !shadow.merge_base.is_empty() { shadow.merge_base.clone() } else {
            self.replica.rows.iter().filter(|(id, row)| id.starts_with(PREFIX) && valid(id, &row.doc)).filter_map(|(id, _)| id.strip_prefix(PREFIX).map(str::to_owned)).collect()
        };
        let mut staged = 0usize;
        // A clock after everything the record has, so an edit wins over every field it replaces.
        let after = |rec: &BookmarkRecord| hlc(now.max(lww_ms(rec.latest_edit().max(rec.deleted.as_deref().unwrap_or(""))) + 1), &device);
        let live_count = rows.values().filter(|(r, _)| r.is_alive()).count();
        let mut raw_kids: BTreeMap<&str, Vec<&LocalNode>> = BTreeMap::new();
        for n in nodes { raw_kids.entry(n.parent.as_str()).or_default().push(n); }
        for list in raw_kids.values_mut() { list.sort_by_key(|n| n.index); }

        // 1. Which record each Chrome node is: the shadow knows most. A node the shadow does not know is the same bookmark as a record that
        //    has not reached Chrome yet (the first merge matches by folder path and page, many nodes to one record; later rounds only by the same
        //    folder, title and page, which also adopts a node an interrupted round made), or a copy of something deleted elsewhere, or else new.
        let mut uuid_of: BTreeMap<&str, String> = BTreeMap::new();
        // Record id to the Chrome id of the node that is its copy.
        let mut owner: BTreeMap<String, String> = BTreeMap::new();
        for (chrome, seen) in &shadow.nodes { if all_ids.contains(chrome.as_str()) { owner.insert(seen.uuid.clone(), chrome.clone()); } }
        for id in &view.order { if let Some(seen) = shadow.nodes.get(*id) { uuid_of.insert(id, seen.uuid.clone()); } }
        let before = project(&rows);
        let record_path = {
            let mut memo: BTreeMap<String, String> = BTreeMap::new();
            for root in [TOOLBAR, OTHER, MOBILE] { memo.insert(root.into(), root.into()); }
            let mut queue: VecDeque<&String> = [TOOLBAR, OTHER, MOBILE].iter().filter_map(|r| before.children.get_key_value(*r).map(|(k, _)| k)).collect();
            while let Some(parent) = queue.pop_front() {
                let base = memo[parent].clone();
                for child in before.children.get(parent).into_iter().flatten() {
                    let item = &before.items[child];
                    if item.folder { memo.insert(child.clone(), format!("{base}{SEP}{}", item.title)); if let Some((k, _)) = before.children.get_key_value(child) { queue.push_back(k); } }
                }
            }
            memo
        };
        type Exact = BTreeMap<(String, bool, String, String), VecDeque<String>>;
        type Key = (String, bool, String);
        type DeadKey = (String, bool, String, String);
        let (mut exact, mut loose): (Exact, BTreeMap<Key, Vec<String>>) = Default::default();
        for (parent, list) in &before.children {
            if !(matches!(parent.as_str(), TOOLBAR | OTHER | MOBILE) || before.items.get(parent).is_some_and(Item::applicable)) { continue }
            for uuid in list {
                if rows.get(&format!("{PREFIX}{uuid}")).is_none_or(|(r, _)| !r.is_alive()) { continue }
                let item = &before.items[uuid];
                if !owner.contains_key(uuid) {
                    exact.entry((parent.clone(), item.folder, item.title.clone(), if item.folder { String::new() } else { canon(&item.url) })).or_default().push_back(uuid.clone());
                }
                if loose_round && merge_base.contains(uuid) {
                    let path = record_path.get(parent).cloned().unwrap_or_default();
                    loose.entry((path, item.folder, if item.folder { item.title.clone() } else { page_key(&item.url) })).or_default().push(uuid.clone());
                }
            }
        }
        // Records a phone had deleted when the merge began, by exact folder path, title and address (the fragment included): a copy this Mac
        // never tracked that is the same in all three is the deleted bookmark itself.
        let mut dead_keys: BTreeMap<DeadKey, i64> = BTreeMap::new();
        if loose_round {
            for (rec, _) in rows.iter().filter(|(id, (r, _))| !r.is_alive() && id.strip_prefix(PREFIX).is_some_and(|u| merge_base.contains(u))).map(|(_, row)| row) {
                let (Some(deleted), Some(path)) = (rec.deleted.as_deref(), declared_path(&rows, &rec.position.v.parent, 0)) else { continue };
                let key = (path, rec.is_folder(), rec.title.v.clone(), if rec.is_folder() { String::new() } else { canon(&rec.url.v) });
                let ms = lww_ms(deleted);
                dead_keys.entry(key).and_modify(|m| *m = (*m).max(ms)).or_insert(ms);
            }
        }
        // The path of every syncable node's parent, from the top.
        let mut folder_path: BTreeMap<&str, String> = view.roots.iter().map(|(name, id)| (*id, (*name).to_owned())).collect();
        let mut path_of: BTreeMap<&str, String> = BTreeMap::new();
        for id in &view.order {
            let node = view.node(id);
            let parent_path = folder_path.get(node.parent.as_str()).cloned().unwrap_or_default();
            if node.url.is_none() { folder_path.insert(id, format!("{parent_path}{SEP}{}", clean_title(&node.title))); }
            path_of.insert(id, parent_path);
        }
        let key_of = |id: &str| -> Key {
            let node = view.node(id);
            let folder = node.url.is_none();
            (path_of.get(id).cloned().unwrap_or_default(), folder, if folder { clean_title(&node.title) } else { page_key(node.url.as_deref().unwrap_or("")) })
        };
        // A copy this Mac never tracked of a bookmark or folder a phone deleted, the same in folder path, title and address: not a new bookmark, so
        // it is not uploaded (that would bring the deletion back under a new id) but dropped here. Only that sameness says it is the same one
        // (the creation date never does: it can only show that a copy is newer than the deletion, and then it is kept): a bookmark that differs
        // in the fragment or the title is another and is kept. A folder goes only when everything in it goes.
        let mut drops: BTreeSet<&str> = BTreeSet::new();
        if !dead_keys.is_empty() {
            for id in view.order.iter().rev().filter(|id| !uuid_of.contains_key(**id) && !shadow.kept.contains(**id)) {
                let node = view.node(id);
                let (path, folder, _) = key_of(id);
                let exact_key = (path, folder, clean_title(&node.title), node.url.as_deref().map(canon).unwrap_or_default());
                let hit = !loose.contains_key(&key_of(id)) && dead_keys.get(&exact_key).is_some_and(|ms| node.added_ms <= *ms);
                if hit && (node.url.is_some() || raw_kids.get(*id).into_iter().flatten().all(|c| drops.contains(c.id.as_str()))) { drops.insert(id); }
            }
        }
        let mut fresh: BTreeSet<&str> = BTreeSet::new();
        let mut adopted: BTreeMap<&str, Seen> = BTreeMap::new();
        // Duplicates of what the records already match: a bookmark is dropped (the phones drop theirs), a folder is merged into the folder the
        // records know (its contents move there, then it goes).
        let mut dup_drops: BTreeSet<&str> = BTreeSet::new();
        let mut twins: Vec<(&str, String)> = Vec::new();
        let mut live_budget = MAX_RECORDS.saturating_sub(live_count);
        for id in &view.order {
            if uuid_of.contains_key(id) || drops.contains(id) || shadow.kept.contains(*id) { continue }
            let node = view.node(id);
            let Some(parent_key) = view.parent_key(&uuid_of, id) else { continue };
            let title = clean_title(&node.title);
            let url = node.url.as_deref().map(canon);
            let mut matched = None;
            if loose_round {
                let candidates = loose.get(&key_of(id)).map(Vec::as_slice).unwrap_or_default();
                matched = candidates.iter().find(|u| !owner.contains_key(*u)).cloned();
                if matched.is_none()
                    && let Some(held) = candidates.iter().find_map(|u| owner.get(u).filter(|chrome| view.depth.contains_key(chrome.as_str()))) {
                    if node.url.is_none() { twins.push((id, held.clone())); } else { dup_drops.insert(id); }
                    continue;
                }
            }
            let take = |queue: Option<&mut VecDeque<String>>| -> Option<String> {
                let queue = queue?;
                while let Some(uuid) = queue.pop_front() { if !owner.contains_key(&uuid) { return Some(uuid) } }
                None
            };
            let matched = matched.or_else(|| take(exact.get_mut(&(parent_key.clone(), node.url.is_none(), title.clone(), url.clone().unwrap_or_default()))));
            if let Some(uuid) = matched {
                owner.insert(uuid.clone(), (*id).to_owned());
                adopted.insert(id, Seen { uuid: uuid.clone(), folder: node.url.is_none(), parent: parent_key, title: digest(&title), url: digest(url.as_deref().unwrap_or("")), t: String::new() });
                uuid_of.insert(id, uuid);
            } else if live_budget > 0 {
                live_budget -= 1;
                fresh.insert(id);
                uuid_of.insert(id, uuid::Uuid::new_v4().to_string());
            }
        }
        // The duplicates this pass asks to remove. A leftover one is never uploaded as a bookmark of its own (its record has an owner): the merge
        // goes on, matching the way it began, until they are gone. Ones that stay through several rounds are given up on: they are kept in
        // Chrome as they are, not uploaded and not removed.
        let mut kept: BTreeSet<String> = shadow.kept.iter().filter(|id| all_ids.contains(id.as_str())).cloned().collect();
        let mut merge_ids: BTreeSet<String> = drops.iter().chain(dup_drops.iter()).copied().chain(twins.iter().map(|(twin, _)| *twin)).map(str::to_owned).collect();
        let mut merge_tries = if !merge_ids.is_empty() && merge_ids == shadow.merge_left { shadow.merge_tries + 1 } else { 0 };
        if merge_tries >= MAX_MERGE_TRIES {
            kept.extend(std::mem::take(&mut merge_ids));
            (drops.clear(), dup_drops.clear(), twins.clear());
            merge_tries = 0;
        }
        let id_of: BTreeMap<String, &str> = uuid_of.iter().map(|(c, u)| (u.clone(), *c)).collect();

        // 2. What changed in Chrome since the last round, field by field: staged on the record. A record that is not in the replica is left
        //    alone (absence proves nothing); one a newer client wrote is read, not rewritten, and a node changed under it is held as it is.
        let (mut changed, mut skipped, mut held, mut reparent): (BTreeSet<&str>, BTreeSet<&str>, BTreeSet<&str>, BTreeSet<String>) = Default::default();
        let mut unplaced = BTreeSet::<&str>::new();
        let mut projected = BTreeSet::<String>::new();
        for id in &view.order {
            let (Some(uuid), false) = (uuid_of.get(id), fresh.contains(id)) else { continue };
            let Some(seen) = shadow.nodes.get(*id).or_else(|| adopted.get(id)) else { continue };
            let rid = format!("{PREFIX}{uuid}");
            let Some((rec, writable)) = rows.get(&rid).cloned() else { skipped.insert(id); continue };
            let node = view.node(id);
            let (title, url) = (clean_title(&node.title), node.url.as_deref().map(canon));
            // Inside an untracked twin only the position is unknown. Keep the last parent
            // without suppressing independent title and address edits on this UUID.
            let parent_key = view.parent_key(&uuid_of, id).unwrap_or_else(|| {
                unplaced.insert(id);
                seen.parent.clone()
            });
            let title_changed = digest(&title) != seen.title;
            let url_changed = url.as_deref().is_some_and(|u| digest(u) != seen.url);
            let parent_changed = parent_key != seen.parent;
            if !(title_changed || url_changed || parent_changed) { continue }
            changed.insert(id);
            if !writable { held.insert(id); continue }
            let mut next = rec.clone();
            let at = after(&rec);
            if title_changed && rec.title.v != title { next.title = Cell { v: title, t: at.clone() }; }
            if url_changed && url.as_deref().is_some_and(|u| canon(&rec.url.v) != u) { next.url = Cell { v: node.url.clone().unwrap_or_default(), t: at }; }
            if parent_changed && rec.position.v.parent != parent_key {
                // A projected move whose confirmation was lost is not a drag out of the missing folder.
                if before.items.get(uuid).is_some_and(|item| item.parent == parent_key)
                    && shadow.lost.get(&parent_key).is_some_and(|lost| lost.moves.iter().any(|(u, into)| *into && u == uuid)) {
                    projected.insert(uuid.clone());
                } else { reparent.insert(uuid.clone()); }
            }
            if next != rec { self.put_bookmark(&mut rows, &mut staged, &rid, next); }
        }

        // 3. Nodes the shadow knew and Chrome no longer has: the user deleted them. The record gets a tombstone, once, dated with the time the
        //    deletion was seen (`deletion_ms`): a tombstone never carries a time later than an edit another device made after that, so a bookmark
        //    a phone moved out of a folder this Mac deleted survives, and comes back to Chrome in its new place. A node that is still in Chrome
        //    but no longer syncable (its address became a bookmarklet) is not a deletion: it keeps its record as it was, as on the phones.
        //    The stand-in folder deleted by the user is no deletion of the phones' bookmarks: they are made again below.
        let lost_mobile = shadow.mobile.as_deref().is_some_and(|m| !all_ids.contains(m));
        let under = if lost_mobile { under_mobile(&shadow) } else { BTreeSet::new() };
        let mut vanished: BTreeSet<String> = BTreeSet::new();
        for (chrome, seen) in shadow.nodes.iter().filter(|(id, _)| !all_ids.contains(id.as_str())) {
            if under.contains(&seen.uuid) { continue }
            let rid = format!("{PREFIX}{}", seen.uuid);
            match rows.get(&rid).filter(|(r, _)| r.is_alive()).cloned() {
                Some((rec, true)) => {
                    // One millisecond past the time of the deletion and past every clock the record had when this Mac last accounted for the node:
                    // it beats what this Mac knew (its own last writes included) and loses to anything another device edited after.
                    let known = if seen.t.is_empty() { 0 } else { lww_ms(&seen.t) };
                    let gone = hlc(deletion_ms(&shadow, chrome, now).max(known) + 1, &device);
                    if gone.as_str() > rec.latest_edit() {
                        let mut dead = rec.clone();
                        dead.deleted = Some(gone);
                        self.put_bookmark(&mut rows, &mut staged, &rid, dead);
                        vanished.insert(seen.uuid.clone());
                    }
                }
                _ => { vanished.insert(seen.uuid.clone()); }
            }
        }
        // What is in Chrome but outside the synced set (not walked, still there): kept as the shadow had it.
        let carried: BTreeMap<&String, &Seen> = shadow.nodes.iter().filter(|(id, _)| all_ids.contains(id.as_str()) && !view.depth.contains_key(id.as_str())).collect();

        // 4. Sibling order: a folder whose children were reordered gets keys for the ones that moved; new and moved-in bookmarks get a key
        //    next to the sibling before them (the first round: after the records already there). New bookmarks become records here.
        for (parent_id, kids) in &view.kids {
            let Some(pkey) = view.root_key(parent_id).map(str::to_owned).or_else(|| uuid_of.get(parent_id).cloned()) else { continue };
            let lc: Vec<String> = kids.iter().filter_map(|k| uuid_of.get(k).cloned()).collect();
            // A lost append can only put an incoming orphan after siblings that never moved.
            // Crossing just one is ambiguous (that sibling could have been dragged instead).
            if !projected.is_empty() && let Some(lost) = shadow.lost.get(&pkey) {
                let mut stable: BTreeSet<_> = lost.before.iter().collect();
                for (uuid, _) in &lost.moves { stable.remove(uuid); }
                let mut behind = 0;
                for uuid in lc.iter().rev() {
                    if stable.contains(uuid) { behind += 1; }
                    if behind >= 2 && projected.contains(uuid) { reparent.insert(uuid.clone()); }
                }
            }
            let needs: BTreeSet<&String> = lc.iter().filter(|u| id_of.get(*u).is_some_and(|c| fresh.contains(c)) || reparent.contains(*u)).collect();
            // Chrome's order differs from the shadow's: the user reordered, unless a remote reorder was cut short and Chrome holds the half of it
            // (an order those lost moves can leave). An order they cannot have made is the user's, even in a folder with lost moves.
            let reorder = !shadow.lost.get(&pkey).is_some_and(|moves| moves.explains(&lc)) && shadow.orders.get(&pkey).is_some_and(|so| {
                let (so_set, lc_set): (BTreeSet<&String>, BTreeSet<&String>) = (so.iter().collect(), lc.iter().collect());
                lc.iter().filter(|u| so_set.contains(u)).ne(so.iter().filter(|u| lc_set.contains(u)))
            });
            if !reorder && needs.is_empty() { continue }
            let rekey_all = |rows: &Rows| {
                // Compare with what Chrome actually displayed. A phone's move out is not a local
                // move in, but an orphan projected here is a real sibling for a local drag.
                let mut existing: BTreeMap<String, String> = lc.iter().filter(|u| !needs.contains(u)).filter_map(|u| {
                    let (rec, _) = rows.get(&format!("{PREFIX}{u}"))?;
                    // A local field edit may have revived a tombstone since `before` was projected.
                    if !before.items.get(u).map_or_else(|| rec.is_alive() && rec.position.v.parent == pkey, |item| item.parent == pkey) { return None }
                    Some((u.clone(), rec.position.v.order.clone()))
                }).collect();
                let mut order: Vec<_> = lc.iter().filter(|u| needs.contains(u) || existing.contains_key(*u)).cloned().collect();
                if reorder && let Some(previous) = shadow.orders.get(&pkey) {
                    // Infer drags against shadow ranks, not the newly fetched keys. Only compare
                    // siblings present in both snapshots: projection itself is never a drag.
                    let ranks: BTreeMap<_, _> = previous.iter().enumerate().map(|(i, u)| (u.clone(), format!("{i:08}V"))).collect();
                    let common: Vec<_> = lc.iter().filter(|u| ranks.contains_key(*u)).cloned().collect();
                    let moved = fractional::rekey(&common, &ranks);
                    existing.retain(|u, _| !moved.contains_key(u));
                    // A run between two still-adjacent anchors follows that gap, not its old
                    // numeric index. For split anchors or an edge drag keep the local slot.
                    let mut anchors: Vec<_> = existing.iter().map(|(u, key)| (key, u)).collect();
                    anchors.sort_unstable();
                    let ranks: BTreeMap<_, _> = anchors.iter().enumerate().map(|(i, (_, u))| (*u, i)).collect();
                    let mut gaps = vec![Vec::new(); anchors.len()];
                    let (mut start, mut after_left) = (0, None);
                    for (slot, (i, uuid)) in order.iter().enumerate().filter(|(_, u)| existing.contains_key(*u)).enumerate() {
                        let right = ranks[uuid];
                        let gap = if after_left == Some(right) { right } else { slot };
                        gaps[gap].extend_from_slice(&order[start..i]);
                        start = i + 1;
                        after_left = Some(right + 1);
                    }
                    let tail = order.split_off(start);
                    order.clear();
                    for (run, (_, uuid)) in gaps.into_iter().zip(anchors) { order.extend(run); order.push(uuid.clone()); }
                    order.extend(tail);
                }
                let mut assigned = fractional::rekey(&order, &existing);
                // Even a fallback rebalancing keys must not adopt an untouched orphan into mobile.
                assigned.retain(|u, _| !existing.contains_key(u) || rows[&format!("{PREFIX}{u}")].0.position.v.parent == pkey);
                assigned
            };
            let mut assigned: BTreeMap<String, String> = BTreeMap::new();
            if reorder { assigned = rekey_all(&rows); } else {
                let mut siblings: Vec<(String, String)> = rows.iter().filter_map(|(id, (rec, _))| {
                    let uuid = id.strip_prefix(PREFIX)?;
                    (rec.is_alive() && rec.position.v.parent == pkey && !needs.iter().any(|n| n.as_str() == uuid)).then(|| (rec.position.v.order.clone(), uuid.to_owned()))
                }).collect();
                siblings.sort();
                if first {
                    let last = siblings.last().map(|(k, _)| k.clone());
                    match fractional::keys_between(last.as_deref(), None, lc.iter().filter(|u| needs.contains(u)).count()) {
                        Some(keys) => assigned = lc.iter().filter(|u| needs.contains(u)).cloned().zip(keys).collect(),
                        None => assigned = rekey_all(&rows),
                    }
                } else {
                    for (i, uuid) in lc.iter().enumerate().filter(|(_, u)| needs.contains(u)) {
                        let pred = lc[..i].iter().rev().find_map(|u| siblings.iter().position(|(_, s)| s == u));
                        let (lower, at) = match pred { Some(p) => (Some(siblings[p].0.clone()), p + 1), None => (None, 0) };
                        let upper = siblings.get(at).map(|(k, _)| k.clone());
                        match fractional::key_between(lower.as_deref(), upper.as_deref()) {
                            Some(key) => { siblings.insert(at, (key.clone(), uuid.clone())); assigned.insert(uuid.clone(), key); }
                            None => { assigned = rekey_all(&rows); break }
                        }
                    }
                }
            }
            for (uuid, order) in assigned {
                let rid = format!("{PREFIX}{uuid}");
                let position = |t: String| Cell { v: Position { parent: pkey.clone(), order: order.clone() }, t };
                match id_of.get(&uuid).copied().filter(|c| fresh.contains(c)) {
                    Some(chrome) => {
                        let node = view.node(chrome);
                        let t = hlc(now, &device);
                        let rec = BookmarkRecord {
                            kind: if node.url.is_none() { "folder" } else { "bookmark" }.into(), created_at: node.added_ms,
                            title: Cell { v: clean_title(&node.title), t: t.clone() }, url: Cell { v: node.url.clone().unwrap_or_default(), t: t.clone() },
                            position: position(t), deleted: None,
                        };
                        self.put_bookmark(&mut rows, &mut staged, &rid, rec);
                    }
                    None => {
                        let Some((rec, true)) = rows.get(&rid).cloned() else { continue };
                        if rec.position.v.parent == pkey && rec.position.v.order == order { continue }
                        let mut next = rec.clone();
                        next.position = position(after(&rec));
                        self.put_bookmark(&mut rows, &mut staged, &rid, next);
                    }
                }
            }
        }
        // A node that did not become a record (no key could be made) is not accounted for either.
        fresh.retain(|c| uuid_of.get(c).is_some_and(|u| rows.contains_key(&format!("{PREFIX}{u}"))));
        uuid_of.retain(|c, _| shadow.nodes.contains_key(*c) || adopted.contains_key(c) || fresh.contains(c));
        let id_of: BTreeMap<String, &str> = uuid_of.iter().map(|(c, u)| (u.clone(), *c)).collect();

        // 5. The records now say what Chrome has to become: make the Chrome edits.
        let tree = project(&rows);
        let known_of = |uuid: &str| rows.get(&format!("{PREFIX}{uuid}")).map(|(r, _)| r.latest_edit().to_owned()).unwrap_or_default();
        let mut base = Sim::default();
        for (parent, list) in &raw_kids {
            base.all.insert((*parent).to_owned(), list.iter().map(|n| n.id.clone()).collect());
            for n in list { base.at.insert(n.id.clone(), (*parent).to_owned()); }
        }
        base.mobile = view.roots.get(MOBILE).map(|id| (*id).to_owned());
        for id in &view.order {
            let Some(uuid) = uuid_of.get(id) else { continue };
            let node = view.node(id);
            let seen = if skipped.contains(id) || held.contains(id) { shadow.nodes.get(*id) } else { None };
            base.nodes.insert((*id).to_owned(), seen.cloned().unwrap_or_else(|| Seen {
                uuid: uuid.clone(), folder: node.url.is_none(),
                parent: view.parent_key(&uuid_of, id).or_else(|| shadow.nodes.get(*id).map(|s| s.parent.clone())).unwrap_or_default(),
                title: digest(&clean_title(&node.title)), url: digest(&canon(node.url.as_deref().unwrap_or(""))), t: known_of(uuid),
            }));
        }
        for (chrome, seen) in &carried { base.nodes.insert((*chrome).clone(), (*seen).clone()); }
        for (parent_id, kids) in &view.kids {
            let key = view.root_key(parent_id).map(str::to_owned).or_else(|| uuid_of.get(parent_id).cloned());
            if let Some(key) = key { base.kids.insert(key, kids.iter().filter(|k| base.nodes.contains_key(**k)).map(|k| (*k).to_owned()).collect()); }
        }
        let (mut cur, mut refs) = (base.clone(), BTreeMap::new());
        let mut ops: Vec<BookmarkOp> = Vec::new();
        let mut targets: BTreeMap<String, Target> = id_of.iter().map(|(u, c)| (u.clone(), Target::Id((*c).to_owned()))).collect();
        for (name, root) in &view.roots { targets.insert((*name).to_owned(), Target::Id((*root).to_owned())); }
        // Every edit carries the place its node had when this round read it (as far as the edits before it moved things): the extension runs
        // it only while the node is still there.
        let push = |ops: &mut Vec<BookmarkOp>, cur: &mut Sim, refs: &mut BTreeMap<String, String>, mut op: BookmarkOp| {
            match &mut op {
                BookmarkOp::Move { id: Target::Id(key), from, .. } => *from = cur.place(key),
                BookmarkOp::Remove { id, from, .. } => *from = cur.place(id),
                _ => {}
            }
            let created = if let BookmarkOp::Create { name, .. } = &op { Some(format!("ref:{name}")) } else { None };
            cur.apply(&op, created.as_deref(), refs, None);
            ops.push(op);
        };
        let untouched = |id: &str| skipped.contains(id) || held.contains(id);

        // 5a. Duplicate folders of the first merge: what is in them goes to the folder the records know (the next round matches those by
        //     path and page), and they are removed below once empty.
        let mut removals: Vec<(&str, usize)> = Vec::new();
        // The stand-in folder's Chrome id: it is not a record and no folder that goes may take it along, so it goes back to its place under Other
        // bookmarks first.
        let stand_in_id: Option<&str> = view.roots.get(MOBILE).copied();
        let mut stand_in_home = false;
        let mut merging = false;
        for (twin, into) in &twins {
            // Between merge attempts the user can nest the retained folder inside its twin.
            // Moving the contents would put an ancestor into itself. Leave the whole twin alone.
            if cur.would_cycle(twin, into) { kept.insert((*twin).to_owned()); continue }
            merging = true;
            let parent_key = uuid_of.get(into.as_str()).cloned().unwrap_or_default();
            for child in raw_kids.get(twin).into_iter().flatten().filter(|c| !drops.contains(c.id.as_str()) && !dup_drops.contains(c.id.as_str())) {
                if Some(child.id.as_str()) == stand_in_id {
                    stand_in_home = true;
                    push(&mut ops, &mut cur, &mut refs, BookmarkOp::Move { id: Target::Id(child.id.clone()), parent: targets[OTHER].clone(), parent_key: OTHER.into(), from: None });
                    continue;
                }
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Move { id: Target::Id(child.id.clone()), parent: Target::Id(into.clone()), parent_key: parent_key.clone(), from: None });
            }
            removals.push((twin, view.depth[twin]));
        }
        // 5b. Records Chrome does not have yet (never one the user just deleted), parents first. The phones' top-level list goes into its
        //     stand-in folder, made first when there is none.
        let kept_apart: BTreeSet<&str> = carried.values().map(|seen| seen.uuid.as_str()).collect();
        // The folder is made when the phones' list has something to show and there is no folder yet: a bookmark that is already in Chrome (it was
        // somewhere else until a phone moved it to the top-level list) goes into it too.
        let wanted_mobile = tree.children.get(MOBILE).is_some_and(|list| list.iter().any(|u| !vanished.contains(u) && !kept_apart.contains(u.as_str())));
        let mut queue: VecDeque<String> = [TOOLBAR.to_owned(), OTHER.to_owned(), MOBILE.to_owned()].into();
        let mut made = 0usize;
        let mut parents = Vec::new();
        while let Some(parent) = queue.pop_front() {
            if tree.children.contains_key(&parent) { parents.push(parent.clone()); }
            if parent == MOBILE && wanted_mobile && !targets.contains_key(MOBILE) {
                targets.insert(MOBILE.into(), Target::Ref("mobile".into()));
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Create {
                    name: "mobile".into(), parent: targets[OTHER].clone(), parent_key: OTHER.into(), uuid: MOBILE.into(), folder: true, title: MOBILE_FOLDER.into(), url: None, known: String::new(),
                });
            }
            for uuid in tree.children.get(&parent).into_iter().flatten() {
                let item = &tree.items[uuid];
                if item.folder { queue.push_back(uuid.clone()); }
                if targets.contains_key(uuid) || vanished.contains(uuid) || kept_apart.contains(uuid.as_str()) { continue }
                let Some(target) = targets.get(&parent).cloned() else { continue };
                let name = format!("n{made}");
                made += 1;
                targets.insert(uuid.clone(), Target::Ref(name.clone()));
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Create {
                    name, parent: target, parent_key: parent.clone(), uuid: uuid.clone(), folder: item.folder,
                    title: clean_title(&item.title), url: (!item.folder).then(|| item.url.clone()), known: known_of(uuid),
                });
            }
        }
        // 5c. Titles and addresses of nodes Chrome has.
        for id in &view.order {
            let Some(uuid) = uuid_of.get(id) else { continue };
            let Some(item) = tree.items.get(uuid).filter(|i| i.applicable()) else { continue };
            if untouched(id) { continue }
            let node = view.node(id);
            let title = (clean_title(&node.title) != item.title).then(|| item.title.clone());
            let url = (!item.folder && node.url.as_deref().map(canon) != Some(canon(&item.url))).then(|| item.url.clone());
            if title.is_some() || url.is_some() {
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Update { id: (*id).to_owned(), uuid: uuid.clone(), title, url, expect: Expect { title: node.title.clone(), url: node.url.clone() } });
            }
        }
        // 5d. Keep the parent-first traversal from 5b, but finish the other roots before mobile:
        // a folder carrying the stand-in may itself move clear of a future mobile ancestor.
        let mobile_parent = |p: &String| p == MOBILE || tree.items.get(p).is_some_and(|item| item.root == MOBILE);
        parents.sort_by_key(mobile_parent);
        for parent in &parents {
            let Some(target) = targets.get(parent).cloned() else { continue };
            let destination = Sim::key(&target, &refs);
            // Omit blocked ancestors before comparing orders, or their safe siblings either
            // never move or get appended again on every pass. Free the stand-in only if needed.
            let wanted: Vec<(String, Target)> = tree.children[parent].iter().filter_map(|u| {
                let node = targets.get(u)?;
                let key = Sim::key(node, &refs);
                if !cur.nodes.contains_key(&key) || untouched(&key) || unplaced.contains(key.as_str()) { return None }
                if cur.would_cycle(&key, &destination) {
                    let stand_in = stand_in_id.filter(|s| !stand_in_home && mobile_parent(parent)
                        && cur.would_cycle(&key, s) && cur.would_cycle(s, &destination))?;
                    stand_in_home = true;
                    push(&mut ops, &mut cur, &mut refs, BookmarkOp::Move { id: Target::Id(stand_in.to_owned()), parent: targets[OTHER].clone(), parent_key: OTHER.into(), from: None });
                    if cur.would_cycle(&key, &destination) { return None }
                }
                Some((key, node.clone()))
            }).collect();
            let want: BTreeSet<&String> = wanted.iter().map(|(k, _)| k).collect();
            let have: Vec<&String> = cur.kids.get(parent).into_iter().flatten().filter(|k| want.contains(k)).collect();
            let Some(from) = (0..wanted.len()).find(|i| have.get(*i).is_none_or(|k| **k != wanted[*i].0)) else { continue };
            // From the first mismatch, append in the wanted order.
            for (_, node) in &wanted[from..] {
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Move { id: node.clone(), parent: target.clone(), parent_key: parent.clone(), from: None });
            }
        }
        // 5e. What goes: records that are gone (unless the user changed the node since the last round), copies of what a phone deleted, duplicates
        //     of the first merge. Children first; Chrome refuses a folder that still has something in it, so what the user put in meanwhile stays.
        removals.extend(view.order.iter().copied().filter(|id| {
            let Some(uuid) = uuid_of.get(id) else { return false };
            !untouched(id) && !unplaced.contains(id) && !changed.contains(id) && rows.get(&format!("{PREFIX}{uuid}")).is_some_and(|(r, _)| !r.is_alive())
        }).chain(drops.iter().copied()).chain(dup_drops.iter().copied()).map(|id| (id, view.depth[id])));
        removals.sort_by_key(|(_, depth)| std::cmp::Reverse(*depth));
        let mut merge_items: Vec<(usize, String)> = Vec::new();
        for (id, _) in removals {
            // A folder with anything left in it cannot go: Chrome refuses it, and it would be asked again every round for as long as that stays. So
            // it is asked only when what is in it goes too (or was moved out by the edits above); otherwise it stays as it is until that changes, and
            // no edit is made.
            let kids: &[String] = cur.all.get(id).map(Vec::as_slice).unwrap_or_default();
            if kids.iter().any(|k| Some(k.as_str()) != stand_in_id) {
                if merge_ids.contains(id) { merge_items.push((usize::MAX, id.to_owned())); }
                continue;
            }
            if let (Some(stand_in), false) = (stand_in_id, stand_in_home) && kids.iter().any(|k| k == stand_in) {
                stand_in_home = true;
                push(&mut ops, &mut cur, &mut refs, BookmarkOp::Move { id: Target::Id(stand_in.to_owned()), parent: targets[OTHER].clone(), parent_key: OTHER.into(), from: None });
            }
            let node = view.node(id);
            if merge_ids.contains(id) { merge_items.push((ops.len(), id.to_owned())); }
            push(&mut ops, &mut cur, &mut refs, BookmarkOp::Remove { id: id.to_owned(), expect: Expect { title: node.title.clone(), url: node.url.clone() }, from: None });
        }
        let truncated = ops.len() > MAX_OPS;
        ops.truncate(MAX_OPS);
        let seen_ms = if shadow.seen_ms == 0 || now - shadow.seen_ms >= SEEN_STEP_MS { now } else { shadow.seen_ms };
        Ok(BookmarkPlan { ops, staged, truncated, merging, base, epoch, seen_ms, merge_base, merge_items, merge_tries, kept })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: &str = "10000000-0000-4000-8000-000000000001";
    const PHONE: &str = "20000000-0000-4000-8000-000000000002";
    fn t(device: &str, ms: i64) -> String { format!("{ms:015}-00000-{device}") }
    fn base() -> i64 { now().unwrap() - 3_600_000 }
    fn uid(n: u32) -> String { format!("30000000-0000-4000-8000-{n:012}") }

    fn record(kind: &str, title: &str, url: &str, parent: &str, order: &str, ms: i64) -> Value {
        let t = t(PHONE, ms);
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"kind": kind, "createdAt": 1_700_000_000_000i64,
            "title": {"v": title, "t": t}, "url": {"v": url, "t": t}, "position": {"v": {"parent": parent, "order": order}, "t": t}}})
    }
    fn bookmark(title: &str, url: &str, parent: &str, order: &str, ms: i64) -> Value { record("bookmark", title, url, parent, order, ms) }
    fn folder(title: &str, parent: &str, order: &str, ms: i64) -> Value { record("folder", title, "", parent, order, ms) }
    fn rid(n: u32) -> String { format!("{PREFIX}{}", uid(n)) }
    fn client(rows: &[(u32, Value)]) -> Client {
        let mut c = Client::detached().unwrap();
        for (n, doc) in rows { c.inject_row(&rid(*n), doc.clone()); }
        c
    }

    /// A stand-in for Chrome: the nodes with ids, and the same edits the extension's `bookmarkApply` makes.
    #[derive(Clone)]
    struct Chrome { nodes: Vec<LocalNode>, next: u32, epoch: String, pinned: BTreeSet<String> }
    impl Chrome {
        fn new() -> Self {
            let root = |id: &str, kind: &str| LocalNode { id: id.into(), parent: "0".into(), index: 0, title: kind.into(), url: None, root: Some(kind.into()), added_ms: 0 };
            Chrome { nodes: vec![root("1", "bookmarks-bar"), root("2", "other"), root("3", "mobile")], next: 10, epoch: "e1".into(), pinned: BTreeSet::new() }
        }
        fn add(&mut self, parent: &str, title: &str, url: Option<&str>) -> String {
            self.next += 1;
            let id = self.next.to_string();
            let index = self.nodes.iter().filter(|n| n.parent == parent).count();
            self.nodes.push(LocalNode { id: id.clone(), parent: parent.into(), index, title: title.into(), url: url.map(str::to_owned), root: None, added_ms: 1_700_000_000_000 });
            id
        }
        fn reindex(&mut self, parent: &str) {
            let mut at: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].parent == parent).collect();
            at.sort_by_key(|i| self.nodes[*i].index);
            for (n, i) in at.into_iter().enumerate() { self.nodes[i].index = n; }
        }
        /// What `bookmarkTree` answers.
        fn tree(&self) -> LocalTree { LocalTree { seq: "0".into(), epoch: self.epoch.clone(), nodes: self.nodes.clone() } }
        fn get(&self, title: &str) -> &LocalNode { self.nodes.iter().find(|n| n.title == title).unwrap() }
        fn by_id(&mut self, id: &str) -> &mut LocalNode { self.nodes.iter_mut().find(|n| n.id == id).unwrap() }
        fn remove(&mut self, id: &str) { let at = self.nodes.iter().position(|n| n.id == id).unwrap(); let parent = self.nodes.remove(at).parent; self.reindex(&parent); }
        fn move_end(&mut self, id: &str, parent: &str) {
            let old = self.by_id(id).parent.clone();
            let node = self.by_id(id);
            node.parent = parent.into();
            node.index = usize::MAX;
            self.reindex(&old);
            self.reindex(parent);
        }
        /// The whole tree under the two roots as text: titles and addresses in order, folders in braces.
        fn shape(&self) -> String {
            fn walk(chrome: &Chrome, parent: &str, out: &mut String) {
                let mut kids: Vec<&LocalNode> = chrome.nodes.iter().filter(|n| n.parent == parent).collect();
                // The stand-in folder of the phones' list is not a record: where it sits among its siblings is local, so it is shown last.
                kids.sort_by_key(|n| (n.title == MOBILE_FOLDER && n.root.is_none(), n.index));
                for n in kids {
                    match &n.url {
                        Some(url) => out.push_str(&format!("{}={};", n.title, url)),
                        None => { out.push_str(&format!("{}{{", n.title)); walk(chrome, &n.id, out); out.push_str("};") }
                    }
                }
            }
            let mut out = String::new();
            for root in ["1", "2"] { out.push_str(&format!("[{root}]")); walk(self, root, &mut out); }
            out
        }
        /// The titles under a parent title, in order.
        fn titles(&self, parent_title: &str) -> Vec<String> {
            let parent = self.get(parent_title).id.clone();
            let mut kids: Vec<&LocalNode> = self.nodes.iter().filter(|n| n.parent == parent).collect();
            kids.sort_by_key(|n| n.index);
            kids.into_iter().map(|n| n.title.clone()).collect()
        }
        fn apply(&mut self, edits: &str) -> String {
            let edits: Vec<Value> = serde_json::from_str(edits).unwrap();
            let mut made: BTreeMap<String, String> = BTreeMap::new();
            let mut out = Vec::new();
            let resolve = |made: &BTreeMap<String, String>, v: &Value| v.as_str().map(str::to_owned).or_else(|| v["ref"].as_str().and_then(|r| made.get(r).cloned()));
            for e in &edits {
                let result: Result<String, &str> = (|| {
                    // Every part of `expect` that is named must match, as the extension checks it.
                    let same = |chrome: &Chrome, id: &str| -> bool {
                        let Some(n) = chrome.nodes.iter().find(|n| n.id == id) else { return false };
                        let x = &e["expect"];
                        (x.get("title").is_none() || n.title == x["title"].as_str().unwrap_or(""))
                            && (x.get("url").is_none() || n.url.as_deref() == x["url"].as_str())
                            && (x.get("parent").is_none() || n.parent == x["parent"].as_str().unwrap_or(""))
                            && (x.get("index").is_none() || n.index as u64 == x["index"].as_u64().unwrap_or(u64::MAX))
                    };
                    match e["op"].as_str().unwrap() {
                        "create" => {
                            let parent = resolve(&made, &e["parent"]).ok_or("parent was not made")?;
                            let id = self.add(&parent, e["title"].as_str().unwrap(), e["url"].as_str());
                            made.insert(e["ref"].as_str().unwrap().to_owned(), id.clone());
                            Ok(id)
                        }
                        "update" => {
                            let id = resolve(&made, &e["id"]).ok_or("not made")?;
                            if !same(self, &id) { return Err("changed") }
                            let node = self.by_id(&id);
                            if let Some(title) = e["title"].as_str() { node.title = title.into(); }
                            if let Some(url) = e["url"].as_str() { node.url = Some(url.into()); }
                            Ok(id)
                        }
                        "moveEnd" => {
                            let id = resolve(&made, &e["id"]).ok_or("not made")?;
                            let parent = resolve(&made, &e["parent"]).ok_or("not made")?;
                            if !same(self, &id) { return Err("changed") }
                            let mut up = Some(parent.clone());
                            while let Some(p) = up {
                                if p == id { return Err("into its own subtree") }
                                up = self.nodes.iter().find(|n| n.id == p).map(|n| n.parent.clone());
                            }
                            self.move_end(&id, &parent);
                            Ok(id)
                        }
                        "remove" => {
                            let id = resolve(&made, &e["id"]).ok_or("not made")?;
                            if !same(self, &id) { return Err("changed") }
                            if self.nodes.iter().any(|n| n.parent == id) { return Err("not empty") }
                            if self.pinned.contains(&id) { return Err("cannot be removed") }
                            self.remove(&id);
                            Ok(id)
                        }
                        _ => Err("unknown"),
                    }
                })();
                out.push(match result {
                    Ok(id) => match self.nodes.iter().find(|n| n.id == id) {
                        Some(n) => json!({"ok": true, "id": id, "node": {"parent": n.parent, "index": n.index, "title": n.title, "url": n.url}}),
                        None => json!({"ok": true, "id": id, "removed": true}),
                    },
                    Err(error) => json!({"ok": false, "error": error}),
                });
            }
            Value::Array(out).to_string()
        }
    }

    /// One round as the app runs it: plan, apply to the fake Chrome, settle. The staged records become the server's rows.
    fn round(c: &mut Client, chrome: &mut Chrome, shadow: &BookmarkShadow, at: i64) -> (BookmarkPlan, BookmarkShadow) {
        let plan = c.plan_bookmarks(&chrome.tree(), shadow, at).unwrap();
        let answer = chrome.apply(&plan.edits_json());
        let next = plan.settle(&parse_apply(&answer, plan.ops.len()));
        c.accept_pending();
        (plan, next)
    }
    fn live(c: &Client) -> usize { c.bookmarks().items.len() }
    /// The phone (or any other writer) changes a stored record.
    fn phone_set(c: &mut Client, uuid: &str, f: impl FnOnce(&mut Value)) {
        let id = format!("{PREFIX}{uuid}");
        let mut doc = c.replica().rows[&id].doc.clone();
        f(&mut doc);
        c.inject_row(&id, doc);
    }

    #[test]
    fn the_shared_fixture_record_is_valid_and_wrong_shapes_are_not() {
        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/browser-records.json")).unwrap();
        let record = fixture["records"].as_array().unwrap().iter().find(|r| r["type"] == "bookmark").unwrap();
        let id = record["id"].as_str().unwrap();
        // The sample's clock is a fixed 2027 date, which the clock check rejects as the future.
        let mut sample = record["doc"].clone();
        assert!(!valid(id, &sample));
        let stamp = t("10000000-0000-4000-8000-000000000001", now().unwrap());
        for field in ["title", "url", "position"] { sample["rec"][field]["t"] = json!(stamp); }
        assert!(valid(id, &sample), "the phones' sample record must be readable");
        let doc = |f: &dyn Fn(&mut Value)| { let mut d = bookmark("a", "https://a.example/", TOOLBAR, "V", base()); f(&mut d); d };
        let id = rid(1);
        assert!(valid(&id, &doc(&|_| {})));
        assert!(!valid("bm.not-a-uuid", &doc(&|_| {})));
        assert!(!valid(&format!("{PREFIX}00000000-0000-0000-0000-00000000fa70"), &doc(&|_| {})), "a root id is not a record");
        assert!(!valid(&id, &doc(&|d| d["rec"]["url"]["v"] = json!("javascript:alert(1)"))), "a bookmark is a web address");
        assert!(!valid(&id, &doc(&|d| d["rec"]["kind"] = json!("separator"))));
        assert!(!valid(&id, &doc(&|d| d["rec"]["position"]["v"]["order"] = json!("V0"))), "an order key never ends in 0");
        assert!(!valid(&id, &doc(&|d| d["rec"]["position"]["v"]["parent"] = json!("somewhere"))));
        assert!(valid(&id, &doc(&|d| d["rec"]["position"]["v"]["parent"] = json!(uid(2)))));
        assert!(valid(&id, &doc(&|d| d["rec"]["position"]["v"]["parent"] = json!(MOBILE))));
        assert!(!valid(&id, &doc(&|d| d["rec"]["title"]["v"] = json!("x".repeat(MAX_TITLE_BYTES + 1)))));
        assert!(!valid(&id, &doc(&|d| d["rec"]["title"]["t"] = json!("garbage"))));
        assert!(!valid(&id, &doc(&|d| d["rec"]["deleted"] = json!("garbage"))));
        assert!(valid(&id, &doc(&|d| d["rec"]["deleted"] = json!(t(PHONE, base())))));
        assert!(!valid(&id, &doc(&|d| d["readMin"] = json!(3))), "a newer format is kept out");
    }

    #[test]
    fn records_merge_per_field_a_tombstone_is_beaten_by_a_later_edit_and_unknown_fields_survive() {
        let b = base();
        let mut old = bookmark("old", "https://a.example/", TOOLBAR, "V", b);
        old["rec"]["futureField"] = json!({"keep": true});
        let mut mine = bookmark("old", "https://a.example/", TOOLBAR, "V", b);
        mine["rec"]["title"] = json!({"v": "new", "t": t(DEVICE, b + 10)});
        let merged = merge(&mine, &old).unwrap();
        assert_eq!((merged["rec"]["title"]["v"].as_str(), merged["rec"]["url"]["v"].as_str()), (Some("new"), Some("https://a.example/")));
        assert_eq!(merged["rec"]["futureField"], json!({"keep": true}));
        assert!(merge(&old, &merged).is_none(), "an older local value never replaces the server's");
        // Tombstone: the later clock; a field edited after it revives.
        let mut tomb = old.clone();
        tomb["rec"]["deleted"] = json!(t(DEVICE, b + 5));
        let both = merge(&tomb, &old).unwrap();
        assert!(dead(&both));
        let revived = merge(&mine, &both).unwrap();
        assert!(!dead(&revived), "the title edit (b+10) is after the tombstone (b+5)");
        let mut locked = old.clone();
        locked["writeMin"] = json!(3);
        assert!(merge(&mine, &locked).is_none(), "a record a newer client wrote is read, not rewritten");
    }

    #[test]
    fn fields_this_client_does_not_know_inside_a_cell_and_inside_position_survive_a_merge() {
        let b = base();
        let mut old = bookmark("old", "https://a.example/", TOOLBAR, "V", b);
        old["rec"]["position"]["future"] = json!("cell-level");
        old["rec"]["position"]["v"]["pinned"] = json!({"deep": 1});
        old["rec"]["title"]["note"] = json!(3);
        let mut mine = bookmark("old", "https://a.example/", TOOLBAR, "l", b);
        mine["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "l"}, "t": t(DEVICE, b + 10)});
        mine["rec"]["title"] = json!({"v": "new", "t": t(DEVICE, b + 10)});
        let merged = merge(&mine, &old).unwrap();
        assert_eq!((merged["rec"]["position"]["v"]["order"].as_str(), merged["rec"]["title"]["v"].as_str()), (Some("l"), Some("new")), "the newer values win");
        assert_eq!((merged["rec"]["position"]["future"].as_str(), merged["rec"]["position"]["v"]["pinned"].clone(), merged["rec"]["title"]["note"].clone()), (Some("cell-level"), json!({"deep": 1}), json!(3)),
            "the cells that won still carry what the server's copy had inside them");
        // A tombstone that a later edit revived stays revived.
        let mut tomb = old.clone();
        tomb["rec"]["deleted"] = json!(t(DEVICE, b + 5));
        let revived = merge(&mine, &tomb).unwrap();
        assert!(revived["rec"].get("deleted").is_none() || !dead(&revived), "revival is kept: {revived}");
        assert_eq!(revived["rec"]["position"]["future"], "cell-level");
    }

    #[test]
    fn records_lay_out_as_a_tree_loops_are_cut_and_orphans_go_to_the_top() {
        let b = base();
        let mut c = client(&[
            (1, folder("work", TOOLBAR, "V", b)),
            (2, bookmark("in work", "https://a.example/", &uid(1), "V", b)),
            (3, bookmark("second", "https://b.example/", &uid(1), "l", b)),
            (4, bookmark("first", "https://c.example/", &uid(1), "F", b)),
            (5, bookmark("top level", "https://d.example/", MOBILE, "V", b)),
            (6, bookmark("lost", "https://e.example/", &uid(99), "V", b)),
            (7, folder("a", &uid(8), "V", b + 1)),
            (8, folder("b", &uid(7), "V", b + 2)),
            (9, bookmark("in the loop", "https://f.example/", &uid(7), "V", b)),
        ]);
        let mut dead_doc = bookmark("deleted", "https://g.example/", TOOLBAR, "V", b);
        dead_doc["rec"]["deleted"] = json!(t(PHONE, b + 100));
        c.inject_row(&rid(10), dead_doc);
        let tree = c.bookmarks();
        assert_eq!(tree.children[&uid(1)], [uid(4), uid(2), uid(3)], "siblings by order key");
        assert_eq!((tree.items[&uid(5)].root.as_str(), tree.items[&uid(6)].root.as_str(), tree.items[&uid(6)].parent.as_str()), (MOBILE, MOBILE, MOBILE), "a lost parent is the top");
        assert!(!tree.items.contains_key(&uid(10)), "a tombstoned record is not shown");
        // The loop a-b: the one moved last (b, b+2) goes to the top; a stays inside b.
        assert_eq!((tree.items[&uid(8)].parent.as_str(), tree.items[&uid(7)].parent.as_str()), (MOBILE, uid(8).as_str()));
        assert_eq!(tree.items[&uid(9)].root, MOBILE, "what the loop cut off is in the phones' top-level list");
        assert!(tree.items[&uid(9)].applicable() && !tree.items[&uid(2)].root.is_empty());
        assert_eq!(tree.items[&uid(2)].root, TOOLBAR);
    }

    #[test]
    fn a_fresh_chrome_becomes_records_in_the_shared_shape_and_a_quiet_round_changes_nothing() {
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "docs", Some("https://docs.example/"));
        chrome.add("1", "news", Some("https://news.example/"));
        chrome.add("2", "later", Some("https://later.example/"));
        chrome.add("1", "bookmarklet", Some("javascript:alert(1)"));
        chrome.add("3", "on the phone list", Some("https://m.example/"));
        let mut c = Client::detached().unwrap();
        let (plan, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        assert_eq!((plan.staged, plan.ops.len()), (4, 0), "only the three synced kinds of node, no Chrome edit");
        let tree = c.bookmarks();
        let toolbar: Vec<&Item> = tree.children[TOOLBAR].iter().map(|u| &tree.items[u]).collect();
        assert_eq!(toolbar.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["work", "news"], "Chrome's order");
        let work_uuid = &tree.children[TOOLBAR][0];
        assert_eq!(tree.items[&tree.children[work_uuid][0]].title, "docs");
        assert_eq!(tree.children[OTHER].len(), 1);
        let rec = c.replica().rows.get(&format!("{PREFIX}{work_uuid}")).unwrap().doc["rec"].clone();
        assert_eq!((rec["kind"].as_str(), rec["position"]["v"]["parent"].as_str(), rec["url"]["v"].as_str()), (Some("folder"), Some("toolbar"), Some("")));
        // A second round with nothing new: nothing staged, nothing edited, the same shadow.
        let (again, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 1000);
        assert_eq!((again.staged, again.ops.len()), (0, 0));
        assert_eq!(shadow2, shadow);
    }

    #[test]
    fn records_from_a_phone_are_made_in_chrome_in_order_and_the_phones_top_level_list_gets_a_folder_of_its_own() {
        let b = base();
        let mut c = client(&[
            (1, folder("work", TOOLBAR, "V", b)),
            (2, bookmark("docs", "https://docs.example/", &uid(1), "V", b)),
            (3, bookmark("news", "https://news.example/", TOOLBAR, "l", b)),
            (4, bookmark("later", "https://later.example/", OTHER, "V", b)),
            (5, bookmark("phone only", "https://m.example/", MOBILE, "V", b)),
        ]);
        let mut chrome = Chrome::new();
        let (plan, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        assert_eq!(plan.staged, 0);
        assert_eq!(plan.ops.iter().filter(|o| matches!(o, BookmarkOp::Create { .. })).count(), 6, "four records, the phones' list's folder, and its bookmark");
        assert_eq!(chrome.titles("bookmarks-bar"), ["work", "news"]);
        assert_eq!(chrome.titles("work"), ["docs"]);
        assert_eq!(chrome.titles("other"), ["later", MOBILE_FOLDER], "the stand-in folder is in Other bookmarks, named like Chrome's own Mobile bookmarks");
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["phone only"]);
        assert!(shadow.mobile.is_some() && shadow.nodes.len() == 5, "the folder is a root of the shadow, not one of its nodes");
        assert!(chrome.nodes.iter().filter(|n| n.root.as_deref() == Some("mobile")).all(|n| chrome.nodes.iter().all(|k| k.parent != n.id)), "Chrome's own Mobile root stays empty");
        // The next round is quiet: the stand-in is not a record to upload, and nothing is read as something to delete or create.
        let (again, shadow2) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!((again.staged, again.ops.len()), (0, 0));
        assert_eq!(shadow2, shadow);
        assert_eq!(live(&c), 5);
    }

    #[test]
    fn what_the_user_puts_in_the_stand_in_folder_goes_up_as_the_phones_top_level_list_and_the_folder_itself_never_does() {
        let b = base();
        let mut c = client(&[(1, bookmark("phone only", "https://m.example/", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        let stand_in = chrome.get(MOBILE_FOLDER).id.clone();
        // A new bookmark and a new folder in it.
        chrome.add(&stand_in, "mine", Some("https://mine.example/"));
        let box_id = chrome.add(&stand_in, "box", None);
        chrome.add(&box_id, "inside", Some("https://inside.example/"));
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, b + 5000);
        assert_eq!(plan.staged, 3, "three new records, none for the stand-in folder itself");
        let tree = c.bookmarks();
        assert_eq!(tree.children[MOBILE].iter().map(|u| tree.items[u].title.as_str()).collect::<Vec<_>>(), ["phone only", "mine", "box"]);
        let box_uuid = tree.children[MOBILE][2].clone();
        assert_eq!(tree.items[&tree.children[&box_uuid][0]].title, "inside");
        assert!(c.replica().rows.values().all(|r| r.doc["rec"]["title"]["v"] != MOBILE_FOLDER), "the stand-in folder is never a record");
        assert!(c.replica().rows.values().filter(|r| r.doc["rec"]["position"]["v"]["parent"] == MOBILE).count() == 3);
        assert_eq!(round(&mut c, &mut chrome, &shadow2, b + 6000).0.ops.len(), 0);
        // Renamed by the user: it is still the phones' list (found by its Chrome id), the name is local and nothing is made twice.
        chrome.by_id(&stand_in).title = "My phone stuff".into();
        let (plan, shadow3) = round(&mut c, &mut chrome, &shadow2, b + 7000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "a rename is local only");
        assert!(c.replica().rows.values().all(|r| r.doc["rec"]["title"]["v"] != "My phone stuff"));
        chrome.add(&stand_in, "after the rename", Some("https://after.example/"));
        let (plan, _) = round(&mut c, &mut chrome, &shadow3, b + 8000);
        assert_eq!(plan.staged, 1, "it still collects the phones' list");
        assert_eq!(c.bookmarks().children[MOBILE].len(), 4);
    }

    #[test]
    fn deleting_the_stand_in_folder_tombstones_nothing_and_the_next_round_makes_it_again() {
        let b = base();
        let mut c = client(&[
            (1, bookmark("one", "https://one.example/", MOBILE, "V", b)),
            (2, folder("sub", MOBILE, "l", b)),
            (3, bookmark("two", "https://two.example/", &uid(2), "V", b)),
            (4, bookmark("on the bar", "https://bar.example/", TOOLBAR, "V", b)),
        ]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["one", "sub"]);
        // The user deletes the folder with everything in it.
        let stand_in = chrome.get(MOBILE_FOLDER).id.clone();
        for id in chrome.nodes.iter().filter(|n| matches!(n.title.as_str(), "two" | "sub" | "one")).map(|n| n.id.clone()).collect::<Vec<_>>() { chrome.remove(&id); }
        chrome.remove(&stand_in);
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, b + 5000);
        assert_eq!(plan.staged, 0, "the phones' bookmarks are not deleted because a stand-in folder went");
        assert_eq!(live(&c), 4);
        assert_eq!(chrome.titles("other"), [MOBILE_FOLDER], "made again");
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["one", "sub"]);
        assert_eq!(chrome.titles("sub"), ["two"]);
        assert!(shadow2.mobile.is_some() && shadow2.mobile != shadow.mobile && shadow2.nodes.len() == 4);
        assert_eq!(round(&mut c, &mut chrome, &shadow2, b + 6000).0.ops.len(), 0);
        // Deleting one bookmark inside it is a deletion like any other.
        let one = chrome.get("one").id.clone();
        chrome.remove(&one);
        let (plan, _) = round(&mut c, &mut chrome, &shadow2, b + 9000);
        assert_eq!(plan.staged, 1);
        assert_eq!(live(&c), 3);
    }

    #[test]
    fn an_edit_in_chrome_stages_only_the_fields_the_user_changed() {
        let mut chrome = Chrome::new();
        chrome.add("1", "news", Some("https://news.example/"));
        chrome.add("1", "mail", Some("https://mail.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let news = chrome.get("news").id.clone();
        chrome.by_id(&news).title = "daily news".into();
        let uuid = shadow.nodes[&news].uuid.clone();
        let before = c.replica().rows[&format!("{PREFIX}{uuid}")].doc["rec"].clone();
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 5000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        let after = c.replica().rows[&format!("{PREFIX}{uuid}")].doc["rec"].clone();
        assert_eq!(after["title"]["v"], "daily news");
        assert!(after["title"]["t"].as_str() > before["title"]["t"].as_str());
        assert_eq!((&after["url"], &after["position"]), (&before["url"], &before["position"]), "the other fields keep their clocks");
        assert_ne!(shadow2.nodes[&news].title, shadow.nodes[&news].title);
        // The same address written another way is not an edit.
        chrome.by_id(&news).url = Some("https://news.example/".into());
        assert_eq!(round(&mut c, &mut chrome, &shadow2, base() + 6000).0.staged, 0);
    }

    #[test]
    fn a_change_made_elsewhere_reaches_chrome_and_a_chrome_edit_wins_a_same_window_conflict() {
        let mut chrome = Chrome::new();
        chrome.add("1", "news", Some("https://news.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let news = chrome.get("news").id.clone();
        let uuid = shadow.nodes[&news].uuid.clone();
        let phone_edit = |c: &mut Client, title: &str, url: &str, ms: i64| phone_set(c, &uuid, |doc| {
            doc["rec"]["title"] = json!({"v": title, "t": t(PHONE, ms)});
            doc["rec"]["url"] = json!({"v": url, "t": t(PHONE, ms)});
        });
        phone_edit(&mut c, "news (phone)", "https://news.example/today", base() + 10_000);
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 20_000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 1), "one Chrome edit carries both fields");
        assert_eq!((chrome.get("news (phone)").url.as_deref(), chrome.nodes.iter().filter(|n| n.id == news).count()), (Some("https://news.example/today"), 1));
        // Both sides change the title in the same window: the Chrome choice is staged and wins.
        phone_edit(&mut c, "phone again", "https://news.example/today", base() + 30_000);
        chrome.by_id(&news).title = "mac again".into();
        let (plan, _) = round(&mut c, &mut chrome, &shadow2, base() + 40_000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        assert_eq!(c.replica().rows[&format!("{PREFIX}{uuid}")].doc["rec"]["title"]["v"], "mac again");
        assert_eq!(chrome.get("mac again").id, news);
    }

    #[test]
    fn a_bookmark_the_user_deleted_gets_a_tombstone_and_one_missing_from_the_replica_does_not() {
        let mut chrome = Chrome::new();
        chrome.add("1", "keep", Some("https://keep.example/"));
        chrome.add("1", "drop", Some("https://drop.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let (keep, drop) = (chrome.get("keep").id.clone(), chrome.get("drop").id.clone());
        // The replica lost both rows (a reset): nothing is tombstoned for a node Chrome still has, and nothing is created for a record that is absent.
        let mut empty = Client::detached().unwrap();
        let plan = empty.plan_bookmarks(&chrome.tree(), &shadow, base() + 1000).unwrap();
        assert_eq!((plan.staged, plan.ops.len(), empty.pending_docs().len()), (0, 0, 0), "absence proves nothing");
        // The user deletes `drop` in Chrome.
        chrome.remove(&drop);
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 5000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        assert!(!shadow2.nodes.contains_key(&drop) && shadow2.nodes.contains_key(&keep));
        assert_eq!(live(&c), 1);
        assert!(dead(&c.replica().rows[&format!("{PREFIX}{}", shadow.nodes[&drop].uuid)].doc));
        // The record does not come back into Chrome, in this round or the next.
        assert_eq!(round(&mut c, &mut chrome, &shadow2, base() + 6000).0.ops.len(), 0);
        assert!(chrome.nodes.iter().all(|n| n.title != "drop"));
    }

    #[test]
    fn a_remote_tombstone_removes_the_node_and_an_edit_made_in_chrome_since_then_revives_it() {
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "docs", Some("https://docs.example/"));
        chrome.add("1", "news", Some("https://news.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let tombstone = |c: &mut Client, id: &str, ms: i64| {
            let uuid = shadow.nodes[id].uuid.clone();
            phone_set(c, &uuid, |doc| doc["rec"]["deleted"] = json!(t(PHONE, ms)));
        };
        let (news, docs) = (chrome.get("news").id.clone(), chrome.get("docs").id.clone());
        // A phone deleted the folder and what is in it; `news` was edited here after the tombstone.
        tombstone(&mut c, &work, base() + 10_000);
        tombstone(&mut c, &docs, base() + 10_000);
        tombstone(&mut c, &news, base() + 10_000);
        chrome.by_id(&news).title = "news (mine)".into();
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 20_000);
        assert_eq!(plan.ops.iter().filter(|o| matches!(o, BookmarkOp::Remove { .. })).count(), 2, "the folder and its bookmark, the bookmark first");
        assert!(matches!(&plan.ops[0], BookmarkOp::Remove { id, .. } if *id == docs));
        assert_eq!(chrome.titles("bookmarks-bar"), ["news (mine)"]);
        assert_eq!(live(&c), 1, "the edited bookmark is alive again");
        assert!(!shadow2.nodes.contains_key(&work) && shadow2.nodes.contains_key(&news));
    }

    #[test]
    fn moves_and_reorders_travel_both_ways_and_only_the_moved_item_gets_a_new_key() {
        let mut chrome = Chrome::new();
        for name in ["a", "b", "c", "d"] { chrome.add("1", name, Some(&format!("https://{name}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let keys = |c: &Client| -> BTreeMap<String, String> {
            c.replica().rows.values().map(|r| (r.doc["rec"]["title"]["v"].as_str().unwrap().to_owned(), r.doc["rec"]["position"]["v"]["order"].as_str().unwrap().to_owned())).collect()
        };
        let before = keys(&c);
        // `d` goes to the front in Chrome.
        let d = chrome.get("d").id.clone();
        chrome.by_id(&d).index = 0;
        for n in chrome.nodes.iter_mut().filter(|n| n.parent == "1" && n.id != d) { n.index += 1; }
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 5000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        let after = keys(&c);
        assert_eq!(after.iter().filter(|(k, v)| before[*k] != **v).map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["d"]);
        assert!(after["d"] < after["a"]);
        // A phone moves `b` to the end: Chrome follows.
        let uuid = shadow2.nodes[&chrome.get("b").id].uuid.clone();
        phone_set(&mut c, &uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "z"}, "t": t(PHONE, base() + 10_000)}));
        let (plan, shadow3) = round(&mut c, &mut chrome, &shadow2, base() + 20_000);
        assert_eq!(plan.staged, 0);
        assert_eq!(chrome.titles("bookmarks-bar"), ["d", "a", "c", "b"]);
        // A folder made on the phone with `a` moved into it: Chrome makes the folder and moves the bookmark.
        let folder_uuid = uid(50);
        c.inject_row(&rid(50), folder("box", TOOLBAR, "zz", base() + 30_000));
        let a_uuid = shadow3.nodes[&chrome.get("a").id].uuid.clone();
        phone_set(&mut c, &a_uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": folder_uuid, "order": "V"}, "t": t(PHONE, base() + 30_000)}));
        let (_, shadow4) = round(&mut c, &mut chrome, &shadow3, base() + 40_000);
        assert_eq!(chrome.titles("bookmarks-bar"), ["d", "c", "b", "box"]);
        assert_eq!(chrome.titles("box"), ["a"]);
        assert_eq!(round(&mut c, &mut chrome, &shadow4, base() + 50_000).0.ops.len(), 0);
    }

    #[test]
    fn offline_reorder_keeps_a_phones_independent_moves() {
        let b = base();
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        let archive = chrome.add("1", "archive", None);
        for name in ["a", "b", "c", "d", "e", "f"] { chrome.add(&work, name, Some(&format!("https://{name}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        // Mac moves f before d. The phone moves b away and c to the front.
        for name in ["d", "e"] { let id = chrome.get(name).id.clone(); chrome.move_end(&id, &work); }
        for (name, parent, order) in [("b", &archive, "V"), ("c", &work, "0V")] {
            let position = json!({"v": {"parent": shadow.nodes[parent].uuid, "order": order}, "t": t(PHONE, b + 1000)});
            phone_set(&mut c, &shadow.nodes[&chrome.get(name).id].uuid, |doc| doc["rec"]["position"] = position);
        }
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!(chrome.titles("archive"), ["b"]);
        assert_eq!(chrome.titles("work"), ["c", "a", "f", "d", "e"]);
        assert_eq!(plan.staged, 1, "only f was moved here");
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_merge_retry_leaves_a_twin_containing_the_retained_folder_alone() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, folder("phone", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let retained = chrome.add("1", "work", None);
        let twin = chrome.add("1", "work", None);
        chrome.pinned.insert(twin.clone());
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        assert!(shadow.merge_left.contains(&twin));
        chrome.pinned.clear();
        chrome.move_end(&retained, &twin);
        chrome.move_end(shadow.mobile.as_deref().unwrap(), &retained);
        chrome.add(&twin, "local", Some("https://local.example/"));
        let original = chrome.shape();
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 1000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 0));
        assert!(!next.merging && next.kept.contains(&twin));
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 2000);
        assert_eq!((quiet.staged, quiet.ops.len(), live(&c)), (0, 0, 2));
        assert_eq!(chrome.shape(), original);

        chrome.by_id(&retained).title = "renamed".into();
        let (rename, next) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((rename.staged, rename.ops.len()), (1, 0));
        assert_eq!(next.nodes[&retained].uuid, uid(1));
        assert_eq!(c.bookmarks().items[&uid(1)].title, "renamed");
        assert_eq!(c.bookmarks().items[&uid(1)].parent, TOOLBAR);
        assert_eq!(chrome.get("renamed").parent, twin);
        chrome.by_id(&retained).title = "work".into();
        assert_eq!(round(&mut c, &mut chrome, &next, b + 4000).0.staged, 1);
        assert_eq!(c.bookmarks().items[&uid(1)].title, "work");
    }

    #[test]
    fn offline_drag_keeps_its_surviving_neighbours_when_a_phone_moves_another_sibling_first() {
        let b = base();
        let mut c = client(&[(1, folder("a", TOOLBAR, "A", b)), (2, folder("b", TOOLBAR, "B", b)),
            (3, folder("c", TOOLBAR, "C", b)), (4, folder("d", TOOLBAR, "D", b)),
            (5, folder("e", TOOLBAR, "E", b)), (6, folder("f", TOOLBAR, "F", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        for name in ["c", "d", "e"] { let id = chrome.get(name).id.clone(); chrome.move_end(&id, "1"); }
        phone_set(&mut c, &uid(5), |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "1"}, "t": t(PHONE, b + 1000)}));
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!(chrome.titles("bookmarks-bar"), ["e", "a", "b", "f", "c", "d"]);
        assert_eq!(plan.staged, 1);
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_rename_revives_a_deleted_sibling_in_its_dragged_position() {
        let b = base();
        let mut c = client(&[(1, folder("a", TOOLBAR, "A", b)), (2, folder("b", TOOLBAR, "B", b)), (3, folder("c", TOOLBAR, "C", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        phone_set(&mut c, &uid(3), |doc| doc["rec"]["deleted"] = json!(t(PHONE, b + 1000)));
        let id = chrome.get("c").id.clone();
        chrome.by_id(&id).title = "renamed".into();
        for name in ["a", "b"] { let id = chrome.get(name).id.clone(); chrome.move_end(&id, "1"); }
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert!(plan.ops.is_empty());
        assert_eq!(next.nodes[&id].uuid, uid(3));
        assert_eq!(c.bookmarks().children[TOOLBAR], [uid(3), uid(1), uid(2)]);
        assert_eq!(c.bookmarks().items[&uid(3)].title, "renamed");
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_drag_to_front_survives_a_phone_reordering_all_the_other_siblings() {
        let b = base();
        let mut c = client(&[(1, folder("a", TOOLBAR, "A", b)), (2, folder("b", TOOLBAR, "B", b)),
            (3, folder("c", TOOLBAR, "C", b)), (4, folder("d", TOOLBAR, "D", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        for (n, name, key) in [(1, "a", "3"), (2, "b", "2"), (3, "c", "1")] {
            let id = chrome.get(name).id.clone();
            chrome.move_end(&id, "1");
            phone_set(&mut c, &uid(n), |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": key}, "t": t(PHONE, b + 1000)}));
        }
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!(chrome.titles("bookmarks-bar"), ["d", "c", "b", "a"]);
        assert_eq!(plan.staged, 1);
        assert_eq!(c.bookmarks().children[TOOLBAR], [uid(4), uid(3), uid(2), uid(1)]);
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_orphan_at_mobile_gets_a_new_parent_only_when_dragged() {
        let b = base();
        let mut c = client(&[(1, bookmark("x", "https://x.example/", &uid(99), "A", b)),
            (2, folder("a", MOBILE, "B", b)), (3, folder("b", MOBILE, "C", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["x", "a", "b"]);
        let (quiet, shadow) = round(&mut c, &mut chrome, &shadow, b + 1000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
        assert_eq!(c.replica().rows[&rid(1)].doc["rec"]["position"]["v"]["parent"], uid(99));
        let x = chrome.get("x").id.clone();
        chrome.move_end(&x, shadow.mobile.as_deref().unwrap());
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!((plan.staged, plan.ops.len()), (1, 0));
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["a", "b", "x"]);
        assert_eq!(c.replica().rows[&rid(1)].doc["rec"]["position"]["v"]["parent"], MOBILE);
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_lost_projection_is_not_a_drag_to_mobile() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("x", "https://x.example/", &uid(1), "V", b)),
            (3, folder("a", MOBILE, "A", b)), (4, folder("b", MOBILE, "B", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        phone_set(&mut c, &uid(1), |doc| doc["rec"]["deleted"] = json!(t(PHONE, b + 1000)));
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 2000).unwrap();
        chrome.apply(&plan.edits_json());
        let lost = plan.settle(&vec![Applied::Unknown; plan.ops.len()]);
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["a", "b", "x"]);
        let retry = c.plan_bookmarks(&chrome.tree(), &lost, b + 3000).unwrap();
        assert_eq!((retry.staged, retry.ops.len()), (0, 0));
        assert_eq!(c.replica().rows[&rid(2)].doc["rec"]["position"]["v"]["parent"], uid(1));

        // With the same lost answer, dragging x ahead of both siblings cannot be the append.
        for name in ["a", "b"] { let id = chrome.get(name).id.clone(); chrome.move_end(&id, lost.mobile.as_deref().unwrap()); }
        let (drag, next) = round(&mut c, &mut chrome, &lost, b + 3000);
        assert_eq!((drag.staged, drag.ops.len()), (1, 0));
        assert_eq!(c.replica().rows[&rid(2)].doc["rec"]["position"]["v"]["parent"], MOBILE);
        assert_eq!(c.bookmarks().children[MOBILE], [uid(2), uid(3), uid(4)]);
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 4000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_blocked_ancestor_does_not_block_or_repeat_a_safe_sibling_move() {
        let b = base();
        let mut c = client(&[(1, folder("ancestor", TOOLBAR, "A", b)), (2, folder("inside", &uid(1), "B", b)),
            (3, folder("safe", TOOLBAR, "C", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let inside = chrome.get("inside").id.clone();
        chrome.by_id(&inside).title = "local".into();
        // A local edit holds the newer-format destination inside the ancestor for now.
        for (n, parent) in [(1, uid(2)), (2, TOOLBAR.into()), (3, uid(2))] {
            phone_set(&mut c, &uid(n), |doc| {
                if n == 2 { doc["writeMin"] = json!(3); }
                doc["rec"]["position"]["v"]["parent"] = json!(parent);
                doc["rec"]["position"]["t"] = json!(t(PHONE, b + 1000));
            });
        }
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 1));
        assert_eq!(chrome.get("safe").parent, inside);
        assert_eq!(chrome.get("ancestor").parent, "1");
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_stand_in_stays_inside_a_folder_that_moves_out_of_the_way() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, folder("inside", &uid(1), "V", b)), (3, folder("phone", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let mobile = shadow.mobile.clone().unwrap();
        let inside = chrome.get("inside").id.clone();
        chrome.move_end(&mobile, &inside);
        for (n, parent) in [(1, MOBILE), (2, TOOLBAR)] {
            phone_set(&mut c, &uid(n), |doc| doc["rec"]["position"] = json!({"v": {"parent": parent, "order": "l"}, "t": t(PHONE, b + 1000)}));
        }
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!(chrome.titles("bookmarks-bar"), ["inside"]);
        assert_eq!(chrome.get(MOBILE_FOLDER).parent, inside);
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["phone", "work"]);
        assert_eq!((plan.staged, plan.ops.len(), live(&c)), (0, 2, 3));
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn offline_move_into_mobile_frees_the_stand_in_from_the_moving_subtree() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, folder("inside", &uid(1), "V", b)), (3, folder("phone", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let mobile = shadow.mobile.clone().unwrap();
        let inside = chrome.get("inside").id.clone();
        chrome.move_end(&mobile, &inside);
        chrome.by_id(&mobile).title = "my list".into();
        phone_set(&mut c, &uid(1), |doc| doc["rec"]["position"] = json!({"v": {"parent": MOBILE, "order": "l"}, "t": t(PHONE, b + 1000)}));
        let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!(chrome.titles("my list"), ["phone", "work"]);
        assert_eq!(chrome.get("my list").parent, "2");
        assert_eq!(next.mobile, Some(mobile));
        assert_eq!((plan.staged, live(&c)), (0, 3));
        let (quiet, _) = round(&mut c, &mut chrome, &next, b + 3000);
        assert_eq!((quiet.staged, quiet.ops.len()), (0, 0));
    }

    #[test]
    fn a_new_bookmark_in_the_middle_gets_a_key_between_its_neighbours_and_leaves_a_phones_reorder_alone() {
        let mut chrome = Chrome::new();
        for name in ["a", "b", "c"] { chrome.add("1", name, Some(&format!("https://{name}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let order_of = |c: &Client, title: &str| c.replica().rows.values().find(|r| r.doc["rec"]["title"]["v"] == title).map(|r| r.doc["rec"]["position"]["v"]["order"].as_str().unwrap().to_owned()).unwrap();
        let (ka, kb) = (order_of(&c, "a"), order_of(&c, "b"));
        // A phone moves `c` to the front while the user adds `x` between a and b in Chrome.
        let c_uuid = shadow.nodes[&chrome.get("c").id].uuid.clone();
        phone_set(&mut c, &c_uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "0V"}, "t": t(PHONE, base() + 10_000)}));
        let x = chrome.add("1", "x", Some("https://x.example/"));
        chrome.by_id(&x).index = 1;
        for n in chrome.nodes.iter_mut().filter(|n| n.parent == "1" && n.id != x && n.title != "a") { n.index += 1; }
        let (plan, _) = round(&mut c, &mut chrome, &shadow, base() + 20_000);
        assert_eq!(plan.staged, 1, "only the new bookmark is a record edit");
        let kx = order_of(&c, "x");
        assert!(ka < kx && kx < kb, "{ka} < {kx} < {kb}");
        assert_eq!(order_of(&c, "c"), "0V", "the phone's move of `c` is untouched");
        assert_eq!(chrome.titles("bookmarks-bar"), ["c", "a", "x", "b"], "Chrome follows the phone for `c` and keeps `x` where the user put it");
    }

    #[test]
    fn the_first_round_merges_by_folder_path_and_page_and_puts_the_new_ones_after_the_records() {
        let b = base();
        let mut c = client(&[
            (1, folder("work", TOOLBAR, "V", b)),
            (2, bookmark("Docs (phone title)", "https://docs.example/#top", &uid(1), "V", b)),
            (3, bookmark("news", "https://news.example/", TOOLBAR, "l", b)),
        ]);
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "Docs", Some("https://docs.example/"));
        chrome.add(&work, "only here", Some("https://here.example/"));
        chrome.add("1", "mine", Some("https://mine.example/"));
        let (plan, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        assert_eq!(plan.staged, 2, "the two bookmarks only this Mac has");
        assert_eq!(live(&c), 5, "the folder and the page that both sides had are one each");
        assert_eq!(shadow.nodes.len(), 5);
        assert_eq!(chrome.titles("work"), ["Docs (phone title)", "only here"], "the record's title wins, the new bookmark follows the records");
        assert_eq!(chrome.titles("bookmarks-bar"), ["work", "news", "mine"], "new bookmarks after the records already there");
        assert_eq!(chrome.nodes.iter().filter(|n| n.title == "work").count(), 1);
        assert_eq!(round(&mut c, &mut chrome, &shadow, b + 2000).0.ops.len(), 0);
    }

    #[test]
    fn a_profile_that_lost_all_its_bookmarks_gets_them_back_instead_of_deleting_them_everywhere() {
        let mut chrome = Chrome::new();
        for n in 0..25 { chrome.add("1", &format!("site {n}"), Some(&format!("https://s{n}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        assert_eq!(shadow.nodes.len(), 25);
        let mut empty = Chrome::new();
        empty.epoch = "after a restart".into();
        let (plan, shadow2) = round(&mut c, &mut empty, &shadow, base() + 5000);
        assert_eq!(plan.staged, 0, "no tombstone");
        assert_eq!(empty.titles("bookmarks-bar").len(), 25);
        assert_eq!(live(&c), 25);
        assert_eq!(shadow2.nodes.len(), 25);
    }

    #[test]
    fn a_refused_edit_leaves_the_shadow_as_it_was_and_is_tried_again() {
        let mut chrome = Chrome::new();
        chrome.add("1", "news", Some("https://news.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let news = chrome.get("news").id.clone();
        let uuid = shadow.nodes[&news].uuid.clone();
        phone_set(&mut c, &uuid, |doc| doc["rec"]["title"] = json!({"v": "from the phone", "t": t(PHONE, base() + 10_000)}));
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, base() + 20_000).unwrap();
        assert_eq!(plan.ops.len(), 1);
        let refused = plan.settle(&[Applied::Refused]);
        let digests = |s: &BookmarkShadow| s.nodes.values().map(|n| (n.uuid.clone(), n.parent.clone(), n.title.clone(), n.url.clone())).collect::<Vec<_>>();
        assert_eq!(digests(&refused), digests(&shadow), "nothing landed: the node stays as it was read");
        assert_eq!(refused.orders, shadow.orders);
        let landed = plan.settle(&[Applied::done(news.clone())]);
        assert_ne!(landed.nodes[&news].title, shadow.nodes[&news].title);
        // A create that was refused leaves no node in the shadow, so the record is made again and nothing is read as a deletion.
        let b = base();
        let mut c2 = client(&[(1, bookmark("new", "https://new.example/", TOOLBAR, "V", b))]);
        let mut empty = Chrome::new();
        let plan = c2.plan_bookmarks(&empty.tree(), &BookmarkShadow::default(), b + 1000).unwrap();
        let refused = plan.settle(&[Applied::Refused]);
        assert!(refused.nodes.is_empty());
        let (plan, _) = round(&mut c2, &mut empty, &refused, b + 2000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 1));
    }

    #[test]
    fn an_interrupted_round_does_not_duplicate_what_it_already_made() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("docs", "https://docs.example/", &uid(1), "V", b))]);
        let mut chrome = Chrome::new();
        // The extension made both nodes but the answer never arrived: nothing is settled.
        let plan = c.plan_bookmarks(&chrome.tree(), &BookmarkShadow::default(), b + 1000).unwrap();
        chrome.apply(&plan.edits_json());
        let lost = plan.settle(&[Applied::Unknown, Applied::Unknown]);
        assert!(lost.nodes.is_empty());
        let (plan, shadow) = round(&mut c, &mut chrome, &lost, b + 2000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "the nodes are adopted, not made twice and not sent as new records");
        assert_eq!((chrome.nodes.len(), live(&c), shadow.nodes.len()), (3 + 2, 2, 2));
    }

    #[test]
    fn a_bookmark_changed_to_a_non_web_address_keeps_its_record_and_is_a_deletion_only_when_it_is_deleted() {
        let mut chrome = Chrome::new();
        chrome.add("1", "tool", Some("https://tool.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let tool = chrome.get("tool").id.clone();
        chrome.by_id(&tool).url = Some("file:///tmp/tool.html".into());
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, base() + 5000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "no tombstone and no edit: an address sync cannot carry is invisible to sync");
        assert_eq!(live(&c), 1, "the shared record is kept as it was");
        assert!(shadow2.nodes.contains_key(&tool), "and the node is still accounted for");
        // Edited back to a web address: the new address is the local version.
        chrome.by_id(&tool).url = Some("https://tool.example/v2".into());
        let (plan, shadow3) = round(&mut c, &mut chrome, &shadow2, base() + 10_000);
        assert_eq!(plan.staged, 1);
        assert_eq!(c.replica().rows.values().next().unwrap().doc["rec"]["url"]["v"], "https://tool.example/v2");
        // Left a non-web address and then deleted: that is a deletion.
        chrome.by_id(&tool).url = Some("javascript:void(0)".into());
        let (_, shadow4) = round(&mut c, &mut chrome, &shadow3, base() + 15_000);
        chrome.remove(&tool);
        let (plan, _) = round(&mut c, &mut chrome, &shadow4, base() + 20_000);
        assert_eq!(plan.staged, 1);
        assert_eq!(live(&c), 0);
    }

    /// A folder `work` with `keep` and `other` in it, tracked, and the shadow of that round.
    fn work_folder_with_two() -> (Client, Chrome, BookmarkShadow, [String; 3]) {
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "keep", Some("https://keep.example/"));
        chrome.add(&work, "second", Some("https://second.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), base());
        let ids = [chrome.get("work").id.clone(), chrome.get("keep").id.clone(), chrome.get("second").id.clone()];
        (c, chrome, shadow, ids)
    }

    #[test]
    fn a_folder_deleted_offline_does_not_take_a_bookmark_a_phone_moved_out_of_it_later() {
        let b = base();
        for observed in [true, false] {
            let (mut c, mut chrome, shadow, [work, keep, other]) = work_folder_with_two();
            let uuids: BTreeMap<String, String> = shadow.nodes.iter().map(|(k, v)| (k.clone(), v.uuid.clone())).collect();
            let uuid = |id: &str| uuids[id].clone();
            let is_dead = |c: &Client, u: &str| dead(&c.replica().rows[&format!("{PREFIX}{u}")].doc);
            // The user deletes the folder with both bookmarks while this Mac is offline; a failed round still notes what is gone.
            for id in [&keep, &other, &work] { chrome.remove(id); }
            let shadow = if observed { observe(&chrome.tree(), &shadow, b + 6_000).expect("the deletion is noted") } else { shadow };
            if observed { assert_eq!(shadow.gone.len(), 3); }
            // Later a phone moves `keep` out of the deleted folder to the bookmarks bar.
            phone_set(&mut c, &uuid(&keep), |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "V"}, "t": t(PHONE, b + 60_000)}));
            let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, b + 120_000);
            assert!(is_dead(&c, &uuid(&work)) && is_dead(&c, &uuid(&other)), "the folder and what stayed in it are deleted (observed: {observed})");
            assert!(!is_dead(&c, &uuid(&keep)), "the bookmark the phone moved survives (observed: {observed})");
            assert_eq!(chrome.titles("bookmarks-bar"), ["keep"], "and comes back to Chrome where the phone put it (observed: {observed})");
            assert_eq!(plan.staged, 2);
            assert!(shadow2.nodes.values().any(|n| n.uuid == uuid(&keep)));
            // Never a tombstone later than the move.
            for u in [uuid(&work), uuid(&other)] {
                let tomb = c.replica().rows[&format!("{PREFIX}{u}")].doc["rec"]["deleted"].as_str().unwrap().to_owned();
                assert!(lww_ms(&tomb) < b + 60_000, "{tomb}");
            }
        }
        // A deletion nothing else touched keeps winning: the folder is deleted, the move is only for the bookmark.
        let (mut c, mut chrome, shadow, [_, keep, _]) = work_folder_with_two();
        chrome.remove(&keep);
        let (plan, _) = round(&mut c, &mut chrome, &shadow, b + 5_000);
        assert_eq!(plan.staged, 1);
        assert_eq!(live(&c), 2);
    }

    #[test]
    fn moves_and_removals_carry_the_place_the_node_had_and_the_extension_refuses_when_the_user_changed_it() {
        let b = base();
        let mut chrome = Chrome::new();
        for name in ["a", "b", "c", "d"] { chrome.add("1", name, Some(&format!("https://{name}.example/"))); }
        let docs = chrome.add("2", "docs", Some("https://docs.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        // A phone moves `b` to the end and deletes `docs`.
        phone_set(&mut c, &shadow.nodes[&chrome.get("b").id].uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "z"}, "t": t(PHONE, b + 10_000)}));
        phone_set(&mut c, &shadow.nodes[&docs].uuid, |doc| doc["rec"]["deleted"] = json!(t(PHONE, b + 10_000)));
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 20_000).unwrap();
        let edits: Vec<Value> = serde_json::from_str(&plan.edits_json()).unwrap();
        let moves: Vec<&Value> = edits.iter().filter(|e| e["op"] == "moveEnd").collect();
        assert_eq!(moves.len(), 3, "c, d and b: from the first node out of place on");
        assert!(moves.iter().all(|m| m["expect"]["parent"] == "1" && m["expect"]["index"].is_u64()), "{edits:?}");
        assert_eq!(moves[0]["expect"]["index"], chrome.get("c").index, "the index the node had when it was read");
        assert_eq!((moves[1]["expect"]["index"].as_u64(), moves[2]["expect"]["index"].as_u64()), (Some(2), Some(1)), "d is third after c went to the end, b second: the plan counts its own earlier moves");
        let remove = edits.iter().find(|e| e["op"] == "remove").unwrap();
        assert_eq!((remove["expect"]["parent"].as_str(), remove["expect"]["index"].as_u64()), (Some("2"), Some(0)));
        // The user drags `c` to the front and `docs` to the bookmarks bar before the edits run: every edit that depended on them is refused.
        let mut racing = chrome.clone();
        let c_id = racing.get("c").id.clone();
        racing.by_id(&c_id).index = 0;
        for n in racing.nodes.iter_mut().filter(|n| n.parent == "1" && n.id != c_id) { n.index += 1; }
        racing.move_end(&docs, "1");
        let answer = racing.apply(&plan.edits_json());
        let results = parse_apply(&answer, plan.ops.len());
        assert!(results.iter().all(|r| *r == Applied::Refused), "no stale move and no removal of a node the user moved: {answer}");
        assert_eq!(racing.get("docs").parent, "1");
        // Nothing landed: the shadow keeps every node where it was read, and the user's moves are seen next round.
        let kept = plan.settle(&results);
        assert_eq!(kept.nodes.keys().collect::<Vec<_>>(), shadow.nodes.keys().collect::<Vec<_>>());
        assert_eq!(kept.orders, shadow.orders);
    }

    #[test]
    fn a_landed_edit_is_settled_with_what_chrome_reads_back_not_what_was_asked() {
        let b = base();
        let mut chrome = Chrome::new();
        chrome.add("1", "news", Some("https://news.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let news = chrome.get("news").id.clone();
        phone_set(&mut c, &shadow.nodes[&news].uuid, |doc| doc["rec"]["title"] = json!({"v": "from the phone", "t": t(PHONE, b + 10_000)}));
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 20_000).unwrap();
        // Chrome stored another text than asked (it trimmed or changed it): that text is what the shadow holds, so it is not read as an edit later.
        let back = ReadBack { parent: "1".into(), index: 0, title: "from the phone (as stored)".into(), url: Some("https://news.example/".into()) };
        let kept = plan.settle(&[Applied::Done(Landed { id: news.clone(), node: Some(back) })]);
        assert_eq!(kept.nodes[&news].title, digest("from the phone (as stored)"));
        // A move whose read-back shows another parent than meant did not leave the node there: the shadow keeps the old parent.
        let mut c2 = client(&[(1, folder("box", TOOLBAR, "V", b)), (2, bookmark("x", "https://x.example/", TOOLBAR, "l", b))]);
        let mut chrome2 = Chrome::new();
        let (_, shadow2) = round(&mut c2, &mut chrome2, &BookmarkShadow::default(), b + 1000);
        let x = chrome2.get("x").id.clone();
        phone_set(&mut c2, &uid(2), |doc| doc["rec"]["position"] = json!({"v": {"parent": uid(1), "order": "V"}, "t": t(PHONE, b + 10_000)}));
        let plan = c2.plan_bookmarks(&chrome2.tree(), &shadow2, b + 20_000).unwrap();
        let [BookmarkOp::Move { .. }] = &plan.ops[..] else { panic!("one move: {:?}", plan.ops) };
        let moved_elsewhere = ReadBack { parent: "2".into(), index: 0, title: "x".into(), url: Some("https://x.example/".into()) };
        assert_eq!(plan.settle(&[Applied::Done(Landed { id: x.clone(), node: Some(moved_elsewhere) })]).nodes[&x].parent, TOOLBAR);
        let as_meant = ReadBack { parent: chrome2.get("box").id.clone(), index: 0, title: "x".into(), url: Some("https://x.example/".into()) };
        assert_eq!(plan.settle(&[Applied::Done(Landed { id: x.clone(), node: Some(as_meant) })]).nodes[&x].parent, uid(1));
    }

    #[test]
    fn deleting_a_folder_that_holds_every_tracked_bookmark_is_a_deletion_but_a_wiped_profile_is_not() {
        let b = base();
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        for n in 0..24 { chrome.add(&work, &format!("site {n}"), Some(&format!("https://s{n}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        assert_eq!(shadow.nodes.len(), 25);
        // The same extension run saw the folder go: the roots are there, nothing else is, and that is what the user did.
        let mut deleted = chrome.clone();
        for id in deleted.nodes.iter().filter(|n| n.parent == work).map(|n| n.id.clone()).collect::<Vec<_>>() { deleted.remove(&id); }
        deleted.remove(&work);
        let mut c_deleted = Client::detached().unwrap();
        for (id, row) in c.replica().rows.clone() { c_deleted.inject_row(&id, row.doc); }
        let (plan, shadow2) = round(&mut c_deleted, &mut deleted, &shadow, b + 5000);
        assert_eq!((plan.staged, plan.ops.len()), (25, 0), "25 tombstones, and nothing is put back into Chrome");
        assert_eq!(live(&c_deleted), 0);
        assert!(shadow2.nodes.is_empty());
        // Another run of the extension (Chrome was restarted) that finds a profile with none of them: it lost them.
        let mut wiped = Chrome::new();
        wiped.epoch = "restarted".into();
        let (plan, shadow3) = round(&mut c, &mut wiped, &shadow, b + 5000);
        assert_eq!(plan.staged, 0, "no tombstone");
        assert_eq!((live(&c), shadow3.nodes.len()), (25, 25), "the bookmarks are made again");
        // `observe` does not note a loss as 25 deletions either.
        let mut still_wiped = Chrome::new();
        still_wiped.epoch = "restarted".into();
        assert!(observe(&still_wiped.tree(), &shadow, b + 6000).is_none());
    }

    #[test]
    fn the_first_merge_drops_a_duplicate_bookmark_and_merges_a_duplicate_folder_into_the_folder_the_phones_have() {
        let b = base();
        let docs = bookmark("Docs (phone title)", "https://docs.example/#top", &uid(1), "V", b);
        let work = folder("work", TOOLBAR, "V", b);
        let mut c = client(&[(1, work.clone()), (2, docs.clone())]);
        // The phones hold work/docs. This Mac has two `work` folders: the first with the same page twice and one of its own, the second with
        // the same page again, a page nothing has, and a subfolder that exists in the first one too.
        let mut chrome = Chrome::new();
        let w1 = chrome.add("1", "work", None);
        chrome.add(&w1, "Docs", Some("https://docs.example/"));
        chrome.add(&w1, "Docs again", Some("https://docs.example/#else"));
        chrome.add(&w1, "only here", Some("https://here.example/"));
        let s1 = chrome.add(&w1, "sub", None);
        chrome.add(&s1, "deep", Some("https://deep.example/"));
        let w2 = chrome.add("1", "work", None);
        chrome.add(&w2, "Docs once more", Some("https://docs.example/"));
        chrome.add(&w2, "second only", Some("https://second.example/"));
        let s2 = chrome.add(&w2, "sub", None);
        chrome.add(&s2, "deep two", Some("https://deep2.example/"));
        chrome.add("1", "mine", Some("https://mine.example/"));
        let mut shadow = BookmarkShadow::default();
        let mut rounds = 0;
        loop {
            let (plan, next) = round(&mut c, &mut chrome, &shadow, b + 1000 + rounds * 1000);
            shadow = next;
            rounds += 1;
            if plan.ops.is_empty() && !plan.merging { break }
            assert!(rounds < 8, "the merge settles");
        }
        let folders: Vec<&str> = chrome.nodes.iter().filter(|n| n.url.is_none() && n.root.is_none()).map(|n| n.title.as_str()).collect();
        assert_eq!(folders.iter().filter(|t| **t == "work").count(), 1, "one `work` folder, as on the phones: {folders:?}");
        // The two `sub` folders exist only on this Mac, neither is something a phone has, so (as on the phones) both stay and keep everything.
        assert_eq!(folders.iter().filter(|t| **t == "sub").count(), 2, "{folders:?}");
        let mut titles = chrome.titles("work");
        titles.sort();
        assert_eq!(titles, ["Docs (phone title)", "only here", "second only", "sub", "sub"], "one `docs`; its duplicates are gone");
        let mut deep: Vec<String> = chrome.nodes.iter().filter(|n| n.url.is_some() && n.title.starts_with("deep")).map(|n| n.title.clone()).collect();
        deep.sort();
        assert_eq!(deep, ["deep", "deep two"], "nothing only this Mac had is lost");
        assert_eq!(chrome.titles("bookmarks-bar").len(), 2, "work and mine");
        // Records: the phones' two plus what only this Mac had; nothing was uploaded twice.
        let tree = c.bookmarks();
        let count = |title: &str| tree.items.values().filter(|i| i.title == title).count();
        assert_eq!((count("work"), count("sub"), count("Docs (phone title)"), tree.items.values().filter(|i| i.title.starts_with("Docs")).count()), (1, 2, 1, 1));
        assert_eq!(tree.items.len(), 9, "work, docs, only here, sub, deep, second only, sub, deep two, mine");
        assert!(!shadow.merging);
    }

    #[test]
    fn a_first_merge_does_not_bring_back_what_a_phone_deleted_and_a_bookmark_added_since_stays() {
        let b = base();
        let mut dead_docs = bookmark("docs", "https://docs.example/", &uid(1), "V", b);
        dead_docs["rec"]["deleted"] = json!(t(PHONE, b + 10_000));
        let mut dead_folder = folder("old", TOOLBAR, "l", b);
        dead_folder["rec"]["deleted"] = json!(t(PHONE, b + 10_000));
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, dead_docs), (3, dead_folder), (4, bookmark("news", "https://news.example/", TOOLBAR, "ll", b))]);
        // Sync was off, then on again: no shadow. The copies this Mac kept of the deleted bookmark and folder are as old as Chrome's `dateAdded`
        // says (long before the deletion); `fresh` was added after it.
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "docs", Some("https://docs.example/"));
        let fresh = chrome.add(&work, "docs", Some("https://docs.example/another"));
        let _ = fresh;
        chrome.add("1", "old", None);
        chrome.add("1", "news", Some("https://news.example/"));
        let (plan, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 20_000);
        assert_eq!(chrome.titles("work"), ["docs"], "the unchanged copy is dropped here, the other is a different page and stays");
        assert!(chrome.nodes.iter().all(|n| n.title != "old"), "the folder a phone deleted goes when it is empty");
        assert_eq!(plan.staged, 1, "only the bookmark that is not a copy of the deleted one is uploaded");
        assert_eq!(live(&c), 3, "work, news and the page that is not a copy");
        assert_eq!(c.bookmarks().items.values().filter(|i| i.url == "https://docs.example/").count(), 0, "the deleted bookmark did not come back under a new id");
        assert_eq!(shadow.nodes.len(), 3);
        // A copy added to Chrome after the phone deleted the bookmark is a new bookmark.
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, { let mut d = bookmark("docs", "https://docs.example/", &uid(1), "V", b); d["rec"]["deleted"] = json!(t(PHONE, b + 10_000)); d })]);
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        let again = chrome.add(&work, "docs", Some("https://docs.example/"));
        chrome.by_id(&again).added_ms = b + 50_000;
        let (plan, _) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 60_000);
        assert_eq!(plan.staged, 1);
        assert_eq!(chrome.titles("work"), ["docs"]);
    }

    #[test]
    fn a_remote_reorder_cut_short_with_a_lost_answer_is_never_published_as_a_local_reorder() {
        let b = base();
        let mut chrome = Chrome::new();
        for name in ["a", "b", "c", "d"] { chrome.add("1", name, Some(&format!("https://{name}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        // A phone reverses the list: d c b a.
        for (name, key) in ["a", "b", "c", "d"].iter().zip(["e", "d", "c", "b"]) {
            phone_set(&mut c, &shadow.nodes[&chrome.get(name).id].uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": key}, "t": t(PHONE, b + 10_000)}));
        }
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 20_000).unwrap();
        assert!(plan.ops.len() >= 3);
        // Only the first moves ran in Chrome; the answer never came back.
        let partial = BookmarkPlan { ops: plan.ops[..2].to_vec(), ..plan.clone() };
        chrome.apply(&partial.edits_json());
        let half = plan.settle(&vec![Applied::Unknown; plan.ops.len()]);
        assert!(half.lost.contains_key(TOOLBAR), "the folder is marked");
        let order_of = |c: &Client| -> BTreeMap<String, String> { c.replica().rows.values().map(|r| (r.doc["rec"]["title"]["v"].as_str().unwrap().to_owned(), r.doc["rec"]["position"]["v"]["order"].as_str().unwrap().to_owned())).collect() };
        let records = order_of(&c);
        let mid = chrome.titles("bookmarks-bar");
        assert_ne!(mid, ["a", "b", "c", "d"]);
        assert_ne!(mid, ["d", "c", "b", "a"], "the half order is what Chrome has now: {mid:?}");
        // Without the mark the half order would be a reorder made by the user, and it would be uploaded over the phone's.
        let mut unmarked = half.clone();
        unmarked.lost.clear();
        let mut c_unmarked = Client::detached().unwrap();
        for (id, row) in c.replica().rows.clone() { c_unmarked.inject_row(&id, row.doc); }
        assert!(c_unmarked.plan_bookmarks(&chrome.tree(), &unmarked, b + 30_000).unwrap().staged > 0, "(control) an unmarked half order reads as a reorder");
        // With it the engine carries on to the phone's order and stages nothing.
        let (plan2, shadow3) = round(&mut c, &mut chrome, &half, b + 30_000);
        assert_eq!(plan2.staged, 0, "no reorder staged");
        assert_eq!(chrome.titles("bookmarks-bar"), ["d", "c", "b", "a"], "Chrome reaches the phone's order");
        assert_eq!(order_of(&c), records, "and the records keep the phone's keys");
        assert!(shadow3.lost.is_empty());
        assert_eq!(round(&mut c, &mut chrome, &shadow3, b + 40_000).0.ops.len(), 0);
    }

    /// Rounds until nothing is left to do, as the app's loop runs them (a round's own edits, then the next while edits land).
    fn settle_all(c: &mut Client, chrome: &mut Chrome, mut shadow: BookmarkShadow, at: i64) -> BookmarkShadow {
        for pass in 0..10 {
            let (plan, next) = round(c, chrome, &shadow, at + pass * 1000);
            shadow = next;
            if plan.ops.is_empty() && !plan.merging { break }
        }
        shadow
    }

    #[test]
    fn a_repeated_first_merge_matches_only_what_the_server_had_and_never_deletes_a_bookmark_only_this_mac_has() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b))]);
        // The phones hold only the folder. This Mac has two `work` folders; each has a bookmark nobody else has, and the two are the same page
        // but for the fragment, so the first of them, staged in the first pass, must not be taken for something a phone has.
        let mut chrome = Chrome::new();
        let w1 = chrome.add("1", "work", None);
        chrome.add(&w1, "mine one", Some("https://mine.example/#one"));
        let w2 = chrome.add("1", "work", None);
        chrome.add(&w2, "mine two", Some("https://mine.example/#two"));
        let shadow = settle_all(&mut c, &mut chrome, BookmarkShadow::default(), b + 1000);
        let mut titles = chrome.titles("work");
        titles.sort();
        assert_eq!(titles, ["mine one", "mine two"], "both bookmarks stay in the one `work` folder");
        assert_eq!(chrome.nodes.iter().filter(|n| n.title == "work").count(), 1);
        let tree = c.bookmarks();
        assert_eq!(tree.items.values().filter(|i| i.title.starts_with("mine")).count(), 2, "and both are records");
        assert!(!shadow.merging && shadow.merge_base.is_empty(), "the finished merge keeps nothing");
        // A copy of what a phone has is still dropped: the match set holds the server's records.
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("docs", "https://docs.example/", &uid(1), "V", b))]);
        let mut chrome = Chrome::new();
        let w1 = chrome.add("1", "work", None);
        chrome.add(&w1, "docs one", Some("https://docs.example/"));
        let w2 = chrome.add("1", "work", None);
        chrome.add(&w2, "docs two", Some("https://docs.example/#x"));
        settle_all(&mut c, &mut chrome, BookmarkShadow::default(), b + 1000);
        assert_eq!(chrome.titles("work"), ["docs"], "the record's title");
        assert_eq!(live(&c), 2);
    }

    #[test]
    fn a_bookmark_a_phone_deleted_is_dropped_only_when_folder_title_and_exact_address_all_match() {
        let b = base();
        let mut dead = bookmark("A", "https://a.example/page#one", &uid(1), "V", b);
        dead["rec"]["deleted"] = json!(t(PHONE, b + 10_000));
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, dead)]);
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "A", Some("https://a.example/page#one"));
        chrome.add(&work, "A", Some("https://a.example/page#two"));
        chrome.add(&work, "A renamed", Some("https://a.example/page#one"));
        let elsewhere = chrome.add("1", "elsewhere", None);
        chrome.add(&elsewhere, "A", Some("https://a.example/page#one"));
        let newer = chrome.add(&work, "A", Some("https://a.example/page#one"));
        chrome.by_id(&newer).added_ms = b + 50_000;
        settle_all(&mut c, &mut chrome, BookmarkShadow::default(), b + 60_000);
        let shown: Vec<String> = chrome.nodes.iter().filter(|n| n.url.is_some()).map(|n| format!("{}={}", n.title, n.url.clone().unwrap())).collect();
        assert_eq!(shown.iter().filter(|s| s.as_str() == "A=https://a.example/page#one").count(), 2, "the copy in `elsewhere` and the one made after the deletion stay: {shown:?}");
        assert!(shown.contains(&"A=https://a.example/page#two".to_owned()), "another fragment is another bookmark: {shown:?}");
        assert!(shown.contains(&"A renamed=https://a.example/page#one".to_owned()), "another title is another bookmark: {shown:?}");
        assert_eq!(shown.len(), 4, "only the one copy that matches in all three and is not newer was dropped: {shown:?}");
        assert_eq!(c.bookmarks().items.values().filter(|i| !i.folder).count(), 4, "and the others were uploaded");
    }

    #[test]
    fn deletions_seen_before_a_restart_are_deletions_and_a_profile_wiped_across_the_restart_is_not() {
        let b = base();
        let mut chrome = Chrome::new();
        for n in 0..25 { chrome.add("1", &format!("site {n}"), Some(&format!("https://s{n}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        // The user deletes everything; the extension run that saw it (the same epoch) is observed, and the shadow keeps that.
        let mut deleted = chrome.clone();
        for id in deleted.nodes.iter().filter(|n| n.root.is_none()).map(|n| n.id.clone()).collect::<Vec<_>>() { deleted.remove(&id); }
        let observed = observe(&deleted.tree(), &shadow, b + 5_000).expect("the deletions are noted");
        assert_eq!(observed.gone.len(), 25);
        // Then Chrome restarts (another epoch). The deletions were seen, so this is no lost profile.
        deleted.epoch = "after the restart".into();
        let (plan, shadow2) = round(&mut c, &mut deleted, &observed, b + 60_000);
        assert_eq!((plan.staged, live(&c), plan.ops.len()), (25, 0, 0), "25 tombstones and nothing put back");
        assert!(shadow2.nodes.is_empty());
        // Seen going for a part only: the rest is not known to be a deletion, so a wiped profile brings everything back.
        let mut c = Client::detached().unwrap();
        let mut chrome = chrome.clone();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let mut some = chrome.clone();
        for id in some.nodes.iter().filter(|n| n.title.starts_with("site 1")).map(|n| n.id.clone()).collect::<Vec<_>>() { some.remove(&id); }
        let partial = observe(&some.tree(), &shadow, b + 5_000).expect("some are noted");
        let mut wiped = Chrome::new();
        wiped.epoch = "after the restart".into();
        let (plan, _) = round(&mut c, &mut wiped, &partial, b + 60_000);
        assert_eq!((plan.staged, live(&c), wiped.titles("bookmarks-bar").len()), (0, 25, 25));
    }

    #[test]
    fn a_deletion_is_dated_by_the_read_that_first_showed_the_node_gone() {
        let b = base();
        let (mut c, mut chrome, shadow, [_, keep, _]) = work_folder_with_two();
        // The user deletes `keep` at some time before the look; the previous look was long ago, and nothing else dates it.
        chrome.remove(&keep);
        let later = b + 600_000;
        let observed = observe(&chrome.tree(), &shadow, later).expect("noted");
        assert_eq!(observed.gone.get(&keep), Some(&later), "the time of the read that showed it gone");
        // A later read (nothing new gone) keeps that date.
        let again = observe(&chrome.tree(), &observed, later + 300_000).map_or(observed.clone(), |s| s);
        assert_eq!(again.gone.get(&keep), Some(&later));
        // A phone moved it out meanwhile (after the date): the bookmark survives.
        let uuid = shadow.nodes[&keep].uuid.clone();
        phone_set(&mut c, &uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": "V"}, "t": t(PHONE, later + 100_000)}));
        let (_, _) = round(&mut c, &mut chrome, &again, later + 400_000);
        assert!(!dead(&c.replica().rows[&format!("{PREFIX}{uuid}")].doc), "dated at the read, so the later move wins");
        // Dated by that read and not earlier: an edit made by another device between the last look and the read beats nothing it should lose to.
        let (mut c, mut chrome, shadow, [_, keep, _]) = work_folder_with_two();
        chrome.remove(&keep);
        let uuid = shadow.nodes[&keep].uuid.clone();
        let observed = observe(&chrome.tree(), &shadow, b + 600_000).unwrap();
        phone_set(&mut c, &uuid, |doc| doc["rec"]["title"] = json!({"v": "edited early", "t": t(PHONE, b + 300_000)}));
        round(&mut c, &mut chrome, &observed, b + 700_000);
        assert!(dead(&c.replica().rows[&format!("{PREFIX}{uuid}")].doc), "an edit older than the deletion does not keep the bookmark");
    }

    #[test]
    fn a_removal_that_does_not_go_through_keeps_the_first_merge_going_and_the_leftover_is_never_uploaded() {
        let b = base();
        let docs = bookmark("Docs", "https://docs.example/", &uid(1), "V", b);
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, docs)]);
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "Docs", Some("https://docs.example/"));
        let copy = chrome.add(&work, "Docs again", Some("https://docs.example/#else"));
        chrome.pinned.insert(copy.clone());
        // The first round matches both to the same record and asks to remove the second; Chrome refuses.
        let (plan, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        assert!(plan.ops.iter().any(|o| matches!(o, BookmarkOp::Remove { .. })));
        assert!(shadow.merging && shadow.merge_left.contains(&copy) && !shadow.merge_base.is_empty(), "the merge is not over while the duplicate is there");
        // The next rounds go on matching the same way: the leftover is asked again and never made a record of its own.
        let (plan2, shadow2) = round(&mut c, &mut chrome, &shadow, b + 2000);
        assert_eq!((plan2.staged, live(&c)), (0, 2), "nothing is uploaded for the leftover");
        assert!(shadow2.merging && shadow2.merge_tries == 1);
        // It goes once Chrome allows it, and the merge is over.
        chrome.pinned.clear();
        let (_, shadow3) = round(&mut c, &mut chrome, &shadow2, b + 3000);
        assert_eq!(chrome.titles("work"), ["Docs"]);
        assert!(!shadow3.merging && shadow3.merge_left.is_empty() && shadow3.merge_base.is_empty());
        assert_eq!(live(&c), 2);
    }

    #[test]
    fn a_duplicate_that_stays_for_several_rounds_is_given_up_on_without_an_upload_or_a_removal() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("Docs", "https://docs.example/", &uid(1), "V", b))]);
        let mut chrome = Chrome::new();
        let work = chrome.add("1", "work", None);
        chrome.add(&work, "Docs", Some("https://docs.example/"));
        let copy = chrome.add(&work, "Docs again", Some("https://docs.example/#else"));
        chrome.pinned.insert(copy.clone());
        let mut shadow = BookmarkShadow::default();
        for n in 0..8 {
            let (_, next) = round(&mut c, &mut chrome, &shadow, b + 1000 + n * 1000);
            shadow = next;
        }
        assert!(!shadow.merging, "settled: the state does not stay in the first merge forever");
        assert!(shadow.kept.contains(&copy));
        assert_eq!(live(&c), 2, "never uploaded");
        assert_eq!(chrome.titles("work"), ["Docs", "Docs again"], "and never removed");
        let (plan, _) = round(&mut c, &mut chrome, &shadow, b + 20_000);
        assert_eq!((plan.staged, plan.ops.len()), (0, 0), "a quiet round");
    }

    #[test]
    fn the_stand_in_folder_goes_back_under_other_bookmarks_before_a_folder_that_holds_it_is_removed() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("docs", "https://docs.example/", &uid(1), "V", b)), (3, bookmark("phone only", "https://m.example/", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        let stand_in = chrome.get(MOBILE_FOLDER).id.clone();
        let work = chrome.get("work").id.clone();
        // The user drags the stand-in folder into `work`; a phone deletes `work` and its bookmark.
        chrome.move_end(&stand_in, &work);
        for n in [1, 2] { phone_set(&mut c, &uid(n), |doc| doc["rec"]["deleted"] = json!(t(PHONE, b + 10_000))); }
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, b + 20_000);
        assert!(chrome.nodes.iter().all(|n| n.title != "work" && n.title != "docs"), "the folder went: {}", chrome.shape());
        assert_eq!(chrome.get(MOBILE_FOLDER).parent, "2", "the stand-in folder is back under Other bookmarks");
        assert_eq!(chrome.titles(MOBILE_FOLDER), ["phone only"], "with what it held");
        assert!(plan.ops.iter().any(|o| matches!(o, BookmarkOp::Move { .. })));
        assert_eq!(shadow2.mobile.as_deref(), Some(stand_in.as_str()));
        assert_eq!(round(&mut c, &mut chrome, &shadow2, b + 30_000).0.ops.len(), 0);
    }

    #[test]
    fn a_dead_folder_that_cannot_be_removed_is_not_asked_again_every_round() {
        let b = base();
        let mut c = client(&[(1, folder("work", TOOLBAR, "V", b)), (2, bookmark("docs", "https://docs.example/", &uid(1), "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        let work = chrome.get("work").id.clone();
        // The user keeps a bookmarklet in the folder, which sync never touches; a phone deletes the folder and its bookmark.
        chrome.add(&work, "tool", Some("javascript:void(0)"));
        for n in [1, 2] { phone_set(&mut c, &uid(n), |doc| doc["rec"]["deleted"] = json!(t(PHONE, b + 10_000))); }
        let (plan, shadow2) = round(&mut c, &mut chrome, &shadow, b + 20_000);
        assert_eq!(chrome.titles("work"), ["tool"], "the bookmark went and the bookmarklet, with its folder, stays");
        assert_eq!(plan.ops.iter().filter(|o| matches!(o, BookmarkOp::Remove { .. })).count(), 1, "only the bookmark was asked for");
        let (again, _) = round(&mut c, &mut chrome, &shadow2, b + 30_000);
        assert_eq!(again.ops.len(), 0, "the folder is not asked for again");
        // Once the bookmarklet is gone the folder goes.
        let tool = chrome.get("tool").id.clone();
        chrome.remove(&tool);
        let (last, _) = round(&mut c, &mut chrome, &shadow2, b + 40_000);
        assert_eq!(last.ops.len(), 1);
        assert!(chrome.nodes.iter().all(|n| n.title != "work"));
    }

    #[test]
    fn a_write_settles_only_the_fields_it_wrote_so_an_edit_made_to_the_other_one_is_still_an_edit() {
        let b = base();
        let mut chrome = Chrome::new();
        chrome.add("1", "news", Some("https://news.example/"));
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        let news = chrome.get("news").id.clone();
        let uuid = shadow.nodes[&news].uuid.clone();
        // A phone changes the title only; this Mac writes just the title.
        phone_set(&mut c, &uuid, |doc| doc["rec"]["title"] = json!({"v": "from the phone", "t": t(PHONE, b + 10_000)}));
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 20_000).unwrap();
        let [BookmarkOp::Update { title: Some(_), url: None, .. }] = &plan.ops[..] else { panic!("a title-only edit: {:?}", plan.ops) };
        // Between the write and its read-back the user changed the address: the read-back shows it.
        let back = ReadBack { parent: "1".into(), index: 0, title: "from the phone".into(), url: Some("https://news.example/mine".into()) };
        let kept = plan.settle(&[Applied::Done(Landed { id: news.clone(), node: Some(back) })]);
        assert_eq!(kept.nodes[&news].title, digest("from the phone"), "the field that was written is as Chrome holds it");
        assert_eq!(kept.nodes[&news].url, shadow.nodes[&news].url, "the other one stays what this round read");
        chrome.by_id(&news).title = "from the phone".into();
        chrome.by_id(&news).url = Some("https://news.example/mine".into());
        let (next, _) = round(&mut c, &mut chrome, &kept, b + 30_000);
        assert_eq!((next.staged, next.ops.len()), (1, 0), "the address change is a local edit now");
        assert_eq!(c.replica().rows[&format!("{PREFIX}{uuid}")].doc["rec"]["url"]["v"], "https://news.example/mine");
        assert_eq!(chrome.by_id(&news).url.as_deref(), Some("https://news.example/mine"), "and Chrome keeps it");
    }

    #[test]
    fn a_reorder_the_user_made_in_a_folder_with_a_lost_remote_reorder_still_counts() {
        let b = base();
        let mut chrome = Chrome::new();
        for name in ["a", "b", "c", "d"] { chrome.add("1", name, Some(&format!("https://{name}.example/"))); }
        let mut c = Client::detached().unwrap();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b);
        for (name, key) in ["a", "b", "c", "d"].iter().zip(["e", "d", "c", "b"]) {
            phone_set(&mut c, &shadow.nodes[&chrome.get(name).id].uuid, |doc| doc["rec"]["position"] = json!({"v": {"parent": TOOLBAR, "order": key}, "t": t(PHONE, b + 10_000)}));
        }
        let plan = c.plan_bookmarks(&chrome.tree(), &shadow, b + 20_000).unwrap();
        let partial = BookmarkPlan { ops: plan.ops[..2].to_vec(), ..plan.clone() };
        chrome.apply(&partial.edits_json());
        let half = plan.settle(&vec![Applied::Unknown; plan.ops.len()]);
        let mid = chrome.titles("bookmarks-bar");
        // The user then moves `b` to the front by hand: an order no prefix of the lost moves makes.
        let b_id = chrome.get("b").id.clone();
        chrome.by_id(&b_id).index = 0;
        for n in chrome.nodes.iter_mut().filter(|n| n.parent == "1" && n.id != b_id) { n.index += 1; }
        chrome.reindex("1");
        let now_order = chrome.titles("bookmarks-bar");
        assert_ne!(now_order, mid);
        let (plan2, _) = round(&mut c, &mut chrome, &half, b + 30_000);
        assert!(plan2.staged > 0, "the user's reorder is staged: {now_order:?}");
        let key = |title: &str| c.replica().rows.values().find(|r| r.doc["rec"]["title"]["v"] == title).map(|r| r.doc["rec"]["position"]["v"]["order"].as_str().unwrap().to_owned()).unwrap();
        assert!(key("b") < key("a"), "the records follow what the user did, not the remote order");
    }

    #[test]
    fn the_stand_in_folders_chrome_id_is_kept_in_the_shadow_it_seeds_and_its_children_are_never_ordinary_bookmarks() {
        let b = base();
        let mut c = client(&[(1, bookmark("phone only", "https://m.example/", MOBILE, "V", b))]);
        let mut chrome = Chrome::new();
        let (_, shadow) = round(&mut c, &mut chrome, &BookmarkShadow::default(), b + 1000);
        let stand_in = chrome.get(MOBILE_FOLDER).id.clone();
        assert_eq!(shadow.mobile.as_deref(), Some(stand_in.as_str()));
        // The user renamed it; the type was turned off and on again: the app seeds the shadow with the id it kept, and nothing else.
        chrome.by_id(&stand_in).title = "my phone things".into();
        chrome.add(&stand_in, "added here", Some("https://here.example/"));
        let seeded = BookmarkShadow { mobile: shadow.mobile.clone(), ..Default::default() };
        let (_, shadow2) = round(&mut c, &mut chrome, &seeded, b + 5000);
        assert_eq!(chrome.nodes.iter().filter(|n| n.url.is_none() && n.root.is_none()).count(), 1, "no second stand-in made");
        let tree = c.bookmarks();
        assert!(tree.items.values().all(|i| i.title != "my phone things"), "the stand-in folder is no record");
        assert_eq!(tree.children[MOBILE].iter().map(|u| tree.items[u].title.as_str()).collect::<Vec<_>>(), ["phone only", "added here"], "what is in it is the phones' list");
        assert_eq!(shadow2.mobile.as_deref(), Some(stand_in.as_str()));
        // Without the id (the old behaviour) a renamed stand-in would be taken for an ordinary folder of the user's.
        let mut lost = Client::detached().unwrap();
        for (id, row) in c.replica().rows.clone() { lost.inject_row(&id, row.doc); }
        let (_, _) = round(&mut lost, &mut chrome, &BookmarkShadow::default(), b + 9000);
        assert!(lost.bookmarks().items.values().any(|i| i.title == "my phone things"), "(control) the renamed stand-in is not found by title");
    }

    #[test]
    fn the_shadow_and_records_never_show_titles_in_debug_output() {
        let mut chrome = Chrome::new();
        chrome.add("1", "secret title", Some("https://secret.example/"));
        let mut c = Client::detached().unwrap();
        let plan = c.plan_bookmarks(&chrome.tree(), &BookmarkShadow::default(), base()).unwrap();
        let shadow = plan.settle(&[]);
        let text = format!("{plan:?} {shadow:?} {:?} {:?}", chrome.nodes, c.bookmarks().children);
        assert!(!text.contains("secret"), "{text}");
    }

    /// A tiny deterministic random source.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n.max(1)
        }
    }

    /// The server of a test: rows merged the way `flush_data` merges them.
    #[derive(Default)]
    struct Server(BTreeMap<String, Value>);
    impl Server {
        fn pull(&self, c: &mut Client) { for (id, doc) in &self.0 { c.inject_row(id, doc.clone()); } }
        fn push(&mut self, c: &mut Client) {
            for (id, doc) in std::mem::take(&mut c.replica.data_pending) {
                let merged = match self.0.get(&id) { Some(old) => merge(&doc, old).unwrap_or_else(|| old.clone()), None => doc };
                self.0.insert(id, merged);
            }
            self.pull(c);
        }
    }

    fn random_edit(chrome: &mut Chrome, rng: &mut Rng, counter: &mut u32) {
        let folders: Vec<String> = ["1".to_owned(), "2".to_owned()].into_iter().chain(chrome.nodes.iter().filter(|n| n.url.is_none() && n.root.is_none()).map(|n| n.id.clone())).collect();
        // Folders are made, renamed and filled but not moved or deleted here: a loop made by two Macs moving folders into each other, and a bookmark
        // put into a folder another Mac deleted, end up under the phones' top-level list (`mobile`), which has no place in Chrome.
        let inner: Vec<String> = chrome.nodes.iter().filter(|n| n.root.is_none() && n.url.is_some()).map(|n| n.id.clone()).collect();
        let renamable: Vec<String> = chrome.nodes.iter().filter(|n| n.root.is_none()).map(|n| n.id.clone()).collect();
        *counter += 1;
        let name = format!("n{counter}");
        match rng.next(10) {
            0..=2 => { let parent = folders[rng.next(folders.len())].clone(); chrome.add(&parent, &name, Some(&format!("https://{name}.example/"))); }
            3 => { let parent = folders[rng.next(folders.len())].clone(); chrome.add(&parent, &name, None); }
            4 | 5 if !renamable.is_empty() => { let id = renamable[rng.next(renamable.len())].clone(); chrome.by_id(&id).title = name; }
            6 if !inner.is_empty() => { let id = inner[rng.next(inner.len())].clone(); chrome.remove(&id); }
            7..=9 if !inner.is_empty() => {
                let id = inner[rng.next(inner.len())].clone();
                let parent = folders[rng.next(folders.len())].clone();
                let mut up = Some(parent.clone());
                while let Some(p) = up { if p == id { return } up = chrome.nodes.iter().find(|n| n.id == p).map(|n| n.parent.clone()); }
                chrome.move_end(&id, &parent);
                if rng.next(2) == 0 {
                    // ...and then to a random place among the siblings.
                    let at = rng.next(chrome.nodes.iter().filter(|n| n.parent == parent).count());
                    for n in chrome.nodes.iter_mut().filter(|n| n.parent == parent && n.id != id && n.index >= at) { n.index += 1; }
                    chrome.by_id(&id).index = at;
                    chrome.reindex(&parent);
                }
            }
            _ => {}
        }
    }

    /// What a world a first merge starts from has: the phones' records on the server (two folders, live bookmarks, bookmarks a phone deleted),
    /// and in each Mac's Chrome copies of them (exact ones, ones that differ in the fragment or the title), twin folders, and bookmarks only that
    /// Mac has. Returns (Mac, title, address) of every bookmark that is not a copy of anything the phones have or deleted: none may be lost.
    fn first_merge_world(server: &mut Server, macs: &mut [(Client, Chrome, BookmarkShadow)], rng: &mut Rng) -> Vec<(usize, String, String)> {
        let b = base();
        let keys = ["F", "V", "l", "t", "y"];
        let mut put = |n: u32, doc: Value| { server.0.insert(rid(n), doc); };
        put(1, folder("work", TOOLBAR, "V", b));
        put(2, folder("play", OTHER, "V", b));
        let parent_of = |i: usize| if i % 2 == 0 { uid(1) } else { uid(2) };
        for i in 0..3usize {
            put(10 + i as u32, bookmark(&format!("live{i}"), &format!("https://live{i}.example/#a"), &parent_of(i), keys[i], b));
            let mut dead = bookmark(&format!("dead{i}"), &format!("https://dead{i}.example/#a"), &parent_of(i + 1), keys[i + 1], b);
            dead["rec"]["deleted"] = json!(t(PHONE, b + 10_000));
            put(20 + i as u32, dead);
        }
        let mut must_survive = Vec::new();
        for (m, (_, chrome, _)) in macs.iter_mut().enumerate() {
            // One or two folders of each name.
            let mut folders: Vec<(usize, String)> = Vec::new();
            for (i, root) in [(0usize, "1"), (1, "2")] {
                let name = if i == 0 { "work" } else { "play" };
                for _ in 0..1 + rng.next(2) { folders.push((i, chrome.add(root, name, None))); }
            }
            let mut pick = |rng: &mut Rng, i: usize| { let list: Vec<&String> = folders.iter().filter(|(k, _)| *k == i % 2).map(|(_, id)| id).collect(); list[rng.next(list.len())].clone() };
            for i in 0..3usize {
                // A copy of a live bookmark, exact or with another fragment: the same page, so it is the phones' bookmark.
                if rng.next(2) == 0 { let at = pick(rng, i); let frag = if rng.next(2) == 0 { "a" } else { "b" }; chrome.add(&at, &format!("live{i} here"), Some(&format!("https://live{i}.example/#{frag}"))); }
                // The deleted bookmark: an exact copy (dropped), the same page with another fragment (another bookmark: kept), the same address
                // under another title (kept), and the same address in a folder it was never in (kept).
                let home = parent_of(i + 1);
                let home_idx = if home == uid(1) { 0 } else { 1 };
                if rng.next(2) == 0 { let at = pick(rng, home_idx); chrome.add(&at, &format!("dead{i}"), Some(&format!("https://dead{i}.example/#a"))); }
                if rng.next(3) == 0 { let at = pick(rng, home_idx); let title = format!("dead{i}"); let url = format!("https://dead{i}.example/#b"); chrome.add(&at, &title, Some(&url)); must_survive.push((m, title, url)); }
                if rng.next(3) == 0 { let at = pick(rng, home_idx); let title = format!("dead{i} renamed {m}"); let url = format!("https://dead{i}.example/#a"); chrome.add(&at, &title, Some(&url)); must_survive.push((m, title, url)); }
                if rng.next(3) == 0 { let at = pick(rng, home_idx + 1); let title = format!("dead{i}"); let url = format!("https://dead{i}.example/#a"); chrome.add(&at, &title, Some(&url)); must_survive.push((m, title, url)); }
            }
            for k in 0..rng.next(4) {
                let at = if rng.next(3) == 0 { "1".to_owned() } else { pick(rng, k) };
                let (title, url) = (format!("mac{m}-{k}"), format!("https://mac{m}-{k}.example/"));
                chrome.add(&at, &title, Some(&url));
                must_survive.push((m, title.clone(), url.clone()));
                // The same page again in another folder of the same name, and with another fragment: both stay (a copy only this Mac has is no copy of a phone's).
                if rng.next(2) == 0 { let other = pick(rng, k + 1); chrome.add(&other, &format!("{title} again"), Some(&format!("{url}#again"))); must_survive.push((m, format!("{title} again"), format!("{url}#again"))); }
            }
        }
        must_survive
    }

    /// One Mac's turn as the app runs it: fetch, plan and apply while edits land, upload.
    fn mac_turn(server: &mut Server, mac: &mut (Client, Chrome, BookmarkShadow), at: i64) {
        let (c, chrome, shadow) = mac;
        server.pull(c);
        for _ in 0..20 {
            let plan = c.plan_bookmarks(&chrome.tree(), shadow, at).unwrap();
            let results = parse_apply(&chrome.apply(&plan.edits_json()), plan.ops.len());
            *shadow = plan.settle(&results);
            if !(plan.truncated || plan.merging) || !results.iter().any(|r| matches!(r, Applied::Done(_))) { break }
        }
        server.push(c);
    }

    /// How many random worlds a convergence test runs: `default`, or `BOOKMARK_CONVERGE_SEEDS` (a long run before a release).
    fn seeds(default: u64) -> std::ops::Range<u64> { 0..std::env::var("BOOKMARK_CONVERGE_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(default) }

    fn converge(seeds: std::ops::Range<u64>, edit: fn(&mut Chrome, &mut Rng, &mut u32)) { converge_from(seeds, edit, false) }

    fn converge_from(seeds: std::ops::Range<u64>, edit: fn(&mut Chrome, &mut Rng, &mut u32), world: bool) {
        for seed in seeds {
            let (mut rng, mut counter) = (Rng(seed + 1), 0u32);
            let mut server = Server::default();
            let mut macs: Vec<(Client, Chrome, BookmarkShadow)> = (0..2).map(|_| (Client::detached().unwrap(), Chrome::new(), BookmarkShadow::default())).collect();
            // The second Mac has the bookmarks of the first from the start of the story: they meet through the server.
            let mut at = base();
            if world { first_merge_world(&mut server, &mut macs, &mut rng); }
            for _ in 0..4 { edit(&mut macs[0].1, &mut rng, &mut counter); }
            for step in 0..14 {
                for mac in 0..2 {
                    for _ in 0..rng.next(4) { edit(&mut macs[mac].1, &mut rng, &mut counter); }
                }
                for mac in [0usize, 1, 0, 1] {
                    at += 10_000;
                    let (c, chrome, shadow) = &mut macs[mac];
                    server.pull(c);
                    let plan = c.plan_bookmarks(&chrome.tree(), shadow, at).unwrap();
                    let answer = chrome.apply(&plan.edits_json());
                    *shadow = plan.settle(&parse_apply(&answer, plan.ops.len()));
                    server.push(c);
                }
                let _ = step;
            }
            // Settle: alternate until nothing moves.
            for _ in 0..8 {
                for mac in [0usize, 1] {
                    at += 10_000;
                    let (c, chrome, shadow) = &mut macs[mac];
                    server.pull(c);
                    let plan = c.plan_bookmarks(&chrome.tree(), shadow, at).unwrap();
                    let answer = chrome.apply(&plan.edits_json());
                    *shadow = plan.settle(&parse_apply(&answer, plan.ops.len()));
                    server.push(c);
                }
            }
            if macs[0].1.shape() != macs[1].1.shape() {
                server.pull(&mut macs[0].0);
                let tree = macs[0].0.bookmarks();
                let rows = macs[0].0.bookmark_rows();
                let title = |u: &str| rows[&format!("{PREFIX}{u}")].0.title.v.clone();
                for (parent, kids) in &tree.children {
                    let name = if matches!(parent.as_str(), TOOLBAR | OTHER | MOBILE) { parent.clone() } else { title(parent) };
                    eprintln!("RECORDS {name}: {:?}", kids.iter().map(|u| title(u)).collect::<Vec<_>>());
                }
                for (r, _) in rows.values().filter(|(r, _)| !r.is_alive()) { eprintln!("DEAD {}", r.title.v); }
                eprintln!("A {}\nB {}", macs[0].1.shape(), macs[1].1.shape());
            }
            assert_eq!(macs[0].1.shape(), macs[1].1.shape(), "seed {seed}: the two Chromes differ");
            for mac in [0usize, 1] {
                at += 10_000;
                let (c, chrome, shadow) = &mut macs[mac];
                server.pull(c);
                let plan = c.plan_bookmarks(&chrome.tree(), shadow, at).unwrap();
                assert_eq!((plan.staged, plan.ops.len()), (0, 0), "seed {seed}: a settled Mac is quiet");
            }
        }
    }

    #[test]
    fn two_macs_with_random_edits_end_with_the_same_tree_and_then_stay_quiet() { converge(0..40, random_edit); }

    /// Folders are moved and deleted with everything in them, and things are put into the phones' list's stand-in folder.
    fn random_edit_wide(chrome: &mut Chrome, rng: &mut Rng, counter: &mut u32) {
        let stand_in = chrome.nodes.iter().find(|n| n.title == MOBILE_FOLDER && n.root.is_none()).map(|n| n.id.clone());
        let folders: Vec<String> = ["1".to_owned(), "2".to_owned()].into_iter().chain(stand_in.clone()).chain(chrome.nodes.iter().filter(|n| n.url.is_none() && n.root.is_none() && n.title != MOBILE_FOLDER).map(|n| n.id.clone())).collect();
        let plain_folders: Vec<String> = chrome.nodes.iter().filter(|n| n.url.is_none() && n.root.is_none() && n.title != MOBILE_FOLDER).map(|n| n.id.clone()).collect();
        let bookmarks: Vec<String> = chrome.nodes.iter().filter(|n| n.url.is_some()).map(|n| n.id.clone()).collect();
        *counter += 1;
        let name = format!("w{counter}");
        let within = |chrome: &Chrome, id: &str, of: &str| { let mut up = Some(id.to_owned()); while let Some(p) = up { if p == of { return true } up = chrome.nodes.iter().find(|n| n.id == p).map(|n| n.parent.clone()); } false };
        match rng.next(12) {
            0..=2 => { let parent = folders[rng.next(folders.len())].clone(); chrome.add(&parent, &name, Some(&format!("https://{name}.example/"))); }
            3 => { let parent = folders[rng.next(folders.len())].clone(); chrome.add(&parent, &name, None); }
            4 if !plain_folders.is_empty() => { let id = plain_folders[rng.next(plain_folders.len())].clone(); chrome.by_id(&id).title = name; }
            5 if !bookmarks.is_empty() => { let id = bookmarks[rng.next(bookmarks.len())].clone(); chrome.remove(&id); }
            6 if !plain_folders.is_empty() => {
                // The folder with everything in it.
                let id = plain_folders[rng.next(plain_folders.len())].clone();
                let doomed: Vec<String> = chrome.nodes.iter().filter(|n| within(chrome, &n.id, &id)).map(|n| n.id.clone()).collect();
                for node in doomed.into_iter().rev() { chrome.nodes.retain(|n| n.id != node); }
                for parent in ["1", "2"].map(str::to_owned).into_iter().chain(chrome.nodes.iter().map(|n| n.id.clone()).collect::<Vec<_>>()) { chrome.reindex(&parent); }
            }
            7 | 8 if !plain_folders.is_empty() => {
                let id = plain_folders[rng.next(plain_folders.len())].clone();
                let parent = folders[rng.next(folders.len())].clone();
                if !within(chrome, &parent, &id) { chrome.move_end(&id, &parent); }
            }
            9 if !bookmarks.is_empty() => {
                let id = bookmarks[rng.next(bookmarks.len())].clone();
                let parent = folders[rng.next(folders.len())].clone();
                chrome.move_end(&id, &parent);
            }
            10 if !bookmarks.is_empty() => { let id = bookmarks[rng.next(bookmarks.len())].clone(); chrome.by_id(&id).title = name; }
            _ => {}
        }
    }

    #[test]
    fn two_macs_that_move_and_delete_folders_and_use_the_phones_list_end_with_the_same_tree() { converge(0..60, random_edit_wide); }

    #[test]
    fn two_macs_merging_a_first_time_with_phone_deletions_fragments_and_twin_folders_lose_nothing_and_end_alike() {
        for seed in seeds(100) {
            let mut rng = Rng(seed * 7 + 3);
            let mut server = Server::default();
            let mut macs: Vec<(Client, Chrome, BookmarkShadow)> = (0..2).map(|_| (Client::detached().unwrap(), Chrome::new(), BookmarkShadow::default())).collect();
            let must_survive = first_merge_world(&mut server, &mut macs, &mut rng);
            let at = base() + 60_000;
            for step in 0..6 { for mac in [0usize, 1] { mac_turn(&mut server, &mut macs[mac], at + (step * 2 + mac as i64) * 10_000); } }
            // What the first Mac had, no phone has and no phone deleted, is still there on both Macs exactly as it was. What the second Mac had is
            // there at least as a bookmark of the same page (a page the first Mac already uploaded is one bookmark, as on the phones).
            for (owner, title, url) in &must_survive {
                for (m, (_, chrome, _)) in macs.iter().enumerate() {
                    let found = chrome.nodes.iter().any(|n| if *owner == 0 { n.title == *title && n.url.as_deref().map(canon) == Some(canon(url)) } else { n.url.as_deref().is_some_and(|u| page_key(u) == page_key(url)) });
                    assert!(found, "seed {seed}: `{title}` {url} of Mac {owner} was lost on Mac {m}\n{}", chrome.shape());
                }
            }
            assert_eq!(macs[0].1.shape(), macs[1].1.shape(), "seed {seed}: the two Chromes differ");
            for (m, mac) in macs.iter_mut().enumerate() {
                server.pull(&mut mac.0);
                let plan = mac.0.plan_bookmarks(&mac.1.tree(), &mac.2, at + 1_000_000).unwrap();
                assert_eq!((plan.staged, plan.ops.len()), (0, 0), "seed {seed}: Mac {m} is quiet");
            }
        }
    }

    #[test]
    fn two_macs_that_start_from_a_first_merge_and_then_edit_at_random_end_with_the_same_tree() {
        converge_from(seeds(120), random_edit, true);
        converge_from(seeds(120), random_edit_wide, true);
    }

}
