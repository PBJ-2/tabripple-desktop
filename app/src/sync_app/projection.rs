//! Projects portable records into the existing default-profile data stores.
use super::{Command, SYNC, Worker};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use tabripple_core::{Controller, archive::Entry, cdp::SyncCdp, error::Error as CoreError, sync_cdp::Address, settings::{MAX_NEVER_FREEZE, UserPrefs}, vault::{Loaded, Vault}};
use tabripple_sync::{Client, address::{AddressOp, AddressShadow, LocalAddress}, bookmark::{self, Applied, BookmarkShadow, parse_apply, parse_tree}, data::{ArchiveDeletion, ArchiveRecord, archive_id}, password::{ChromeOp, PasswordShadow}, setting::{SearchShadow, plan_search}};

const ARCHIVE_AGE: u64 = 90 * 24 * 60 * 60 * 1000;
const ARCHIVE_MAX: usize = 2000;
pub(super) const SITES_FILE: &str = "sync-v2-sites";

/// What the last password reconcile left, sealed in the data vault (digests only, no values).
pub(super) const PASSWORDS_FILE: &str = "sync-v2-passwords";

fn load_shadow(vault: &Vault, dir: &std::path::Path, account: &str) -> Result<PasswordShadow> {
    match vault.read(&dir.join(PASSWORDS_FILE), &format!("{PASSWORDS_FILE}/{account}")) {
        Loaded::Opened(raw) => Ok(serde_json::from_slice(&raw)?),
        Loaded::Missing => Ok(PasswordShadow::default()),
        _ => anyhow::bail!("password projection cannot be opened"),
    }
}

/// Reconcile Chrome's profile password store (through the sync-only CDP handle) with the password records: stage record
/// edits for upload, apply the Chrome edits, and keep the shadow. An edit Chrome refuses (it cannot take the login, or the user changed
/// that login after this round read it) is skipped and its record keeps the shadow it had, so the next round sees the real state: a login
/// Chrome would not take is never mistaken for one the user deleted, and an edit the user just made is never overwritten. A broken
/// connection stops the round after the shadow of the edits that did go through was saved.
pub async fn sync_passwords(client: &mut Client, chrome: &SyncCdp, vault: &Vault, dir: &std::path::Path, replica: &std::path::Path, now: i64) -> Result<usize> {
    let local = chrome.get_logins().await?;
    let shadow = load_shadow(vault, dir, client.account_id())?;
    let plan = client.reconcile_passwords(&local, &shadow, now)?;
    // The staged edits (a tombstone for a login deleted in Chrome, for one) must be on disk before the shadow forgets the login:
    // otherwise a crash in between would bring the deleted password back from the other device's copy.
    client.checkpoint(vault, replica)?;
    let (done, broken) = apply_ops(chrome, &plan.ops).await;
    let kept = plan.settle(&shadow, &done);
    let saved = vault.write(&dir.join(PASSWORDS_FILE), &format!("{PASSWORDS_FILE}/{}", client.account_id()), &serde_json::to_vec(&kept)?)?;
    if let Some(error) = broken { return Err(error.into()) }
    ensure!(saved, "password projection was not saved");
    Ok(plan.staged)
}

/// Note which Chrome notes changed since the last projection and when this Mac first saw each (`PasswordShadow::observe_notes`), for a round
/// that cannot reach the server. Changes nothing in Chrome or in the replica.
pub async fn observe_passwords(client: &Client, chrome: &SyncCdp, vault: &Vault, dir: &std::path::Path, now: i64) -> Result<()> {
    let local = chrome.get_logins().await?;
    let shadow = load_shadow(vault, dir, client.account_id())?;
    if let Some(next) = shadow.observe_notes(&local, now) {
        ensure!(vault.write(&dir.join(PASSWORDS_FILE), &format!("{PASSWORDS_FILE}/{}", client.account_id()), &serde_json::to_vec(&next)?)?, "password projection was not saved");
    }
    Ok(())
}

/// Run the Chrome edits in order. `done[i]` is true when `ops[i]` took effect. A protocol error (Chrome refused that edit) skips it;
/// any other error stops the run, and the ops that did not run count as not done.
async fn apply_ops(chrome: &SyncCdp, ops: &[ChromeOp]) -> (Vec<bool>, Option<CoreError>) {
    let mut done = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let result = match op {
            ChromeOp::Add(login) => chrome.add_login(login).await,
            ChromeOp::Update { login, old, expect } => chrome.update_login(login, old, expect).await,
            ChromeOp::Remove { key, expect } => chrome.remove_login(key, expect).await.map(drop),
        };
        match result {
            Ok(()) => done[i] = true,
            Err(CoreError::Protocol { .. }) => tabripple_core::trace::log("sync passwords: Chrome skipped one edit; the next round will retry"),
            Err(error) => return (done, Some(error)),
        }
    }
    (done, None)
}

/// What the last search engine round left (a prepopulate id and a clock, no user data), sealed in the data vault.
pub(super) const SEARCH_FILE: &str = "sync-v2-search";

/// Reconcile Chrome's default search engine with the `search.engine` setting record (`setting::plan_search`): stage a choice made in Chrome,
/// apply a record a phone changed, and keep the shadow. Chrome is told what the default was when this round read it, and a refusal (the user
/// changed it meanwhile, a policy or extension took over) leaves the shadow as it was, so the next round sees the real state. A default
/// controlled by a policy or an extension, or none at all, is left alone.
pub async fn sync_search(client: &mut Client, chrome: &SyncCdp, vault: &Vault, dir: &std::path::Path, replica: &std::path::Path) -> Result<()> {
    let engine = chrome.get_default_search().await?;
    let Some(local) = engine.prepopulate_id.filter(|_| !engine.managed) else { return Ok(()) };
    let path = dir.join(SEARCH_FILE);
    let label = format!("{SEARCH_FILE}/{}", client.account_id());
    let shadow: Option<SearchShadow> = match vault.read(&path, &label) {
        Loaded::Opened(raw) => Some(serde_json::from_slice(&raw)?),
        Loaded::Missing => None,
        _ => anyhow::bail!("search projection cannot be opened"),
    };
    let plan = plan_search(local, client.search_engine().as_ref(), shadow.as_ref());
    if let Some(name) = plan.stage {
        client.stage_search_engine(name)?;
        // On disk before the shadow records the choice as accounted for: a crash in between must not lose it.
        client.checkpoint(vault, replica)?;
    }
    if let Some(id) = plan.apply {
        match chrome.set_default_search(id, Some(local)).await {
            Ok(()) => {}
            Err(CoreError::Protocol { .. }) => {
                tabripple_core::trace::log("sync search: Chrome did not take the engine; the next round will look again");
                // The first round has no shadow. Without one the next round would apply the record again on top of whatever the user picks in the
                // meantime (the refusal may be that very pick). So the default read this round is kept as what this Mac saw, with no record
                // accounted for: a different default next round is the user's choice (staged, clocked now, wins over the older record), and an
                // unchanged one is tried again.
                if shadow.is_none() {
                    let seen = SearchShadow { seen: local, applied_t: None };
                    ensure!(vault.write(&path, &label, &serde_json::to_vec(&seen)?)?, "search projection was not saved");
                }
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
    if shadow.as_ref() != Some(&plan.shadow) {
        ensure!(vault.write(&path, &label, &serde_json::to_vec(&plan.shadow)?)?, "search projection was not saved");
    }
    Ok(())
}

/// What the last address plan left (digests and clocks, no values), sealed in the data vault.
pub(super) const ADDRESSES_FILE: &str = "sync-v2-addresses";

/// Reconcile Chrome's address profiles with the `address` records (`Client::plan_addresses`): stage the record edits, make the Chrome edits, and
/// keep the shadow. The staged edits (a tombstone for a profile deleted in Chrome, for one) reach the disk before the shadow forgets the profile.
/// A Chrome edit Chrome refuses (autofill is off, the profile changed since this round read it) is skipped and its profile keeps the shadow it
/// had, so the next round sees the real state; a profile Chrome would not take is never mistaken for one the user deleted. A broken connection
/// stops the round after the shadow of the edits that did go through was saved.
pub async fn sync_addresses(client: &mut Client, chrome: &SyncCdp, vault: &Vault, dir: &std::path::Path, replica: &std::path::Path, now: i64) -> Result<usize> {
    let local: Vec<LocalAddress> = chrome.get_addresses().await?.iter().map(LocalAddress::from_chrome).collect();
    let path = dir.join(ADDRESSES_FILE);
    let label = format!("{ADDRESSES_FILE}/{}", client.account_id());
    let shadow: AddressShadow = match vault.read(&path, &label) {
        Loaded::Opened(raw) => serde_json::from_slice(&raw)?,
        Loaded::Missing => AddressShadow::default(),
        _ => anyhow::bail!("address projection cannot be opened"),
    };
    let plan = client.plan_addresses(&local, &shadow, now)?;
    client.checkpoint(vault, replica)?;
    let (done, broken) = apply_address_ops(chrome, &plan.ops).await;
    let kept = plan.settle(&shadow, &done);
    let saved = vault.write(&path, &label, &serde_json::to_vec(&kept)?)?;
    if let Some(error) = broken { return Err(error.into()) }
    ensure!(saved, "address projection was not saved");
    Ok(plan.staged)
}

/// Run the Chrome edits in order (removals first). `done[i]` is `Some(None)` for a removal that took effect, `Some(Some(profile))` for a save with the
/// profile as Chrome read it back, `None` for an edit Chrome refused (a protocol error) or that never ran (a broken connection stops the run).
async fn apply_address_ops(chrome: &SyncCdp, ops: &[AddressOp]) -> (Vec<Option<Option<Address>>>, Option<CoreError>) {
    let mut done = vec![None; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let result = match op {
            AddressOp::Save { guid, values, expected, .. } => {
                let expected = expected.as_ref().map(|e| AddressOp::save_fields(e));
                chrome.save_address(guid, &AddressOp::save_fields(values), expected.as_deref()).await.map(Some)
            }
            AddressOp::Remove { guid, expected, .. } => chrome.remove_address(guid, Some(&AddressOp::save_fields(expected))).await.map(|_| None),
        };
        match result {
            Ok(outcome) => done[i] = Some(outcome),
            Err(CoreError::Protocol { .. }) => tabripple_core::trace::log("sync addresses: Chrome skipped one edit; the next round will retry"),
            Err(error) => return (done, Some(error)),
        }
    }
    (done, None)
}

/// What the last bookmark round left (Chrome ids, record ids and digests, no titles or addresses), sealed in the data vault.
pub(super) const BOOKMARKS_FILE: &str = "sync-v2-bookmarks";

/// The Chrome id of the folder that stands for the phones' top-level list, kept apart from the shadow: turning the type off forgets the shadow
/// (so the two sides are merged anew when it is turned on again), and that must not make this Mac forget which folder of Chrome's is the phones'
/// list, or a renamed one would be taken for an ordinary folder and uploaded with what is in it.
pub(super) const STAND_IN_FILE: &str = "sync-v2-bookmarks-mobile";

/// The file a Chrome-backed type keeps its shadow in (the toggle's name), `None` for a type with no shadow of that kind. A type turned off forgets it.
pub(super) fn shadow_file(toggle: &str) -> Option<&'static str> {
    match toggle {
        "history" => Some(tabripple_sync::history::SHADOW_FILE),
        "password" => Some(PASSWORDS_FILE),
        "search" => Some(SEARCH_FILE),
        "address" => Some(ADDRESSES_FILE),
        "bookmark" => Some(BOOKMARKS_FILE),
        _ => None,
    }
}
/// The browser as a history round sees it: the sync channel, and the deletions the user made that the engine has heard (the worker's pending list and
/// the events not read yet). The round takes them before every write into Chrome.
pub(super) struct LiveChrome<'a> {
    cdp: SyncCdp,
    events: std::sync::Mutex<&'a mut Option<tabripple_core::sync_cdp::SyncEvents>>,
    pending: std::sync::Mutex<&'a mut Vec<tabripple_core::sync_cdp::HistoryDeletion>>,
    /// An event that is not a history deletion was heard (the other types' changes wake the engine): the worker must still hear of it.
    other_heard: std::sync::atomic::AtomicBool,
}

impl<'a> LiveChrome<'a> {
    pub(super) fn new(cdp: SyncCdp, events: &'a mut Option<tabripple_core::sync_cdp::SyncEvents>, pending: &'a mut Vec<tabripple_core::sync_cdp::HistoryDeletion>) -> Self {
        Self { cdp, events: std::sync::Mutex::new(events), pending: std::sync::Mutex::new(pending), other_heard: false.into() }
    }

    /// Whether an event other than a history deletion was taken during the round.
    pub(super) fn other_heard(&self) -> bool { self.other_heard.load(std::sync::atomic::Ordering::Relaxed) }
}

impl tabripple_sync::history::HistoryChrome for LiveChrome<'_> {
    async fn visits(&self, begin_ms: f64, end_ms: Option<f64>, scope: tabripple_sync::history::Scope, after_us: Option<f64>) -> tabripple_core::error::Result<tabripple_core::sync_cdp::Visits> {
        use tabripple_sync::history::Scope;
        self.cdp.get_visits(Some(begin_ms), end_ms, scope == Scope::Own, after_us, scope == Scope::Every).await
    }
    async fn delete(&self, from_ms: Option<f64>, to_ms: f64, pages: Option<&[String]>, synced_only: bool) -> tabripple_core::error::Result<usize> { self.cdp.delete_visits(from_ms, Some(to_ms), pages, synced_only).await }
    async fn add(&self, pages: &[tabripple_core::sync_cdp::SyncedPage]) -> tabripple_core::error::Result<Vec<i64>> { self.cdp.add_synced_pages(pages).await }
    fn heard_deletions(&self) -> Vec<tabripple_core::sync_cdp::HistoryDeletion> {
        let mut out = std::mem::take(&mut **self.pending.lock().unwrap());
        if let Some(events) = self.events.lock().unwrap().as_mut() {
            let (heard, lost) = events.drain();
            for event in heard {
                match event {
                    tabripple_core::sync_cdp::SyncEvent::HistoryDeleted(deletion) => out.push(deletion),
                    _ => self.other_heard.store(true, std::sync::atomic::Ordering::Relaxed),
                }
            }
            if lost { self.other_heard.store(true, std::sync::atomic::Ordering::Relaxed); tabripple_core::trace::log("sync history: the browser's events were not all read in time; a deletion may have been missed"); }
        }
        out
    }
}

/// Where the agent worked, from its action log (`agent.log`): per run of activity (calls less than 15 minutes apart), the sites it logged, over the time
/// of the run with 10 minutes more on each side. The log has the site (registrable domain), not the address. Nothing when there is no readable log.
pub(super) fn agent_windows(dir: &std::path::Path, vault: &Vault) -> tabripple_sync::history::AgentWindows {
    const GAP_MS: u64 = 15 * 60_000;
    const MARGIN_MS: i64 = 10 * 60_000;
    let log = tabripple_agent::actionlog::ActionLog::reader(dir.join("agent.log"), vault.clone());
    let mut calls: Vec<(u64, Option<String>)> = log.read_all_lines().iter().filter_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        let at = v.get("ts")?.as_u64()?;
        Some((at, v.pointer("/params/site").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty() && !s.ends_with(':')).map(str::to_owned)))
    }).collect();
    calls.sort_by_key(|(at, _)| *at);
    let mut spans: Vec<(String, i64, i64)> = Vec::new();
    let mut run: Vec<(u64, Option<String>)> = Vec::new();
    let mut flush = |run: &mut Vec<(u64, Option<String>)>| {
        let (Some(first), Some(last)) = (run.first().map(|c| c.0), run.last().map(|c| c.0)) else { return };
        let sites: BTreeSet<&String> = run.iter().filter_map(|(_, s)| s.as_ref()).collect();
        for site in sites { spans.push((site.clone(), first as i64 - MARGIN_MS, last as i64 + MARGIN_MS)); }
        run.clear();
    };
    for call in calls {
        if run.last().is_some_and(|last| call.0.saturating_sub(last.0) > GAP_MS) { flush(&mut run); }
        run.push(call);
    }
    flush(&mut run);
    tabripple_sync::history::AgentWindows::new(spans, |host| tabripple_agent::privacy::site_of(host))
}

/// `agent_windows`, read again only when the log files changed (their sizes and times are the key).
pub(super) fn agent_windows_cached(cache: &mut Option<((u64, u64), tabripple_sync::history::AgentWindows)>, dir: &std::path::Path, vault: &Vault) -> tabripple_sync::history::AgentWindows {
    let stamp = |name: &str| std::fs::metadata(dir.join(name)).map(|m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64))).unwrap_or((0, 0));
    let (a, b) = (stamp("agent.log"), stamp("agent.log.1"));
    let key = (a.0.wrapping_add(b.0.rotate_left(17)), a.1 ^ b.1.rotate_left(7));
    match cache {
        Some((known, windows)) if *known == key => windows.clone(),
        _ => { let windows = agent_windows(dir, vault); *cache = Some((key, windows.clone())); windows }
    }
}

/// One batch of a history round against Chrome (`tabripple_sync::history::sync_history`): clears received are put into Chrome, Chrome's own visits become
/// this Mac's slots, the other devices' visits go into Chrome as synced visits. The key of the record ids is the account's. `scan` keeps the read of
/// Chrome's visits for the batches of one round.
pub(super) async fn sync_history(client: &mut Client, chrome: &LiveChrome<'_>, vault: &Vault, dir: &std::path::Path, replica: &std::path::Path, now: i64, scan: &mut Option<Vec<tabripple_sync::history::LocalPage>>, agent: &tabripple_sync::history::AgentWindows) -> Result<tabripple_sync::history::Batch> {
    let key = client.history_id_key()?;
    tabripple_sync::history::sync_history(client, chrome, vault, dir, replica, &key, now, scan, agent).await
}

/// Turns history sync off for this account: what the last round left stays (so a Mac that joined is not a new one when it is turned on again), with the time.
pub(super) fn pause_history(client: &Client, vault: &Vault, dir: &std::path::Path, now: i64) -> Result<()> {
    tabripple_sync::history::pause(vault, dir, client.account_id(), now)
}

/// Stages the clears for deletions the user made in Chrome. The shadow already counts them as in Chrome (the user did it there); they reach the disk
/// before the call returns, so a crash right after cannot lose the user's deletion.
pub fn stage_history_clears(client: &mut Client, specs: &[tabripple_sync::history::ClearSpec], vault: &Vault, dir: &std::path::Path, replica: &std::path::Path, now: i64) -> Result<()> {
    if specs.is_empty() { return Ok(()) }
    let (path, label) = (dir.join(tabripple_sync::history::SHADOW_FILE), format!("{}/{}", tabripple_sync::history::SHADOW_FILE, client.account_id()));
    let mut shadow: tabripple_sync::history::HistoryShadow = match vault.read(&path, &label) {
        Loaded::Opened(raw) => serde_json::from_slice(&raw)?,
        Loaded::Missing => Default::default(),
        _ => anyhow::bail!("history projection cannot be opened"),
    };
    client.stage_history_clears(specs, &mut shadow, now)?;
    client.checkpoint(vault, replica)?;
    ensure!(vault.write(&path, &label, &serde_json::to_vec(&shadow)?)?, "history projection was not saved");
    Ok(())
}

/// A round carries at most `bookmark::MAX_OPS` Chrome edits; a big first merge takes a few rounds.
const BOOKMARK_ROUNDS: usize = 20;

/// The browser side of a bookmark round: the bundled extension's `bookmarkTree` and `bookmarkApply`.
pub(crate) trait BookmarkChrome {
    /// Every bookmark and folder as JSON, `None` when the extension did not answer.
    async fn tree(&self) -> Option<String>;
    /// The answer of an edit list, `None` when the extension did not answer (the edits that ran stay done).
    async fn apply(&self, edits: &str) -> Option<String>;
}

impl BookmarkChrome for Controller {
    async fn tree(&self) -> Option<String> { self.bookmark_tree().await }
    async fn apply(&self, edits: &str) -> Option<String> { self.bookmark_apply(edits).await }
}

/// Reconcile Chrome's bookmarks (through the extension) with the `bookmark` records (`Client::plan_bookmarks`): stage the record edits, make the
/// Chrome edits, and keep the shadow. The staged edits (a tombstone for a bookmark deleted in Chrome, for one) reach the disk before the shadow
/// forgets the bookmark. An edit Chrome refuses (the node changed since this round read it, a folder that is not empty) is skipped and its node
/// keeps the shadow it had, so the next round sees the real state; a node Chrome would not take is never mistaken for one the user deleted. A
/// broken bridge stops the round after the shadow of the edits that did go through was saved.
pub async fn sync_bookmarks(client: &mut Client, chrome: &impl BookmarkChrome, vault: &Vault, dir: &std::path::Path, replica: &std::path::Path, now: i64) -> Result<usize> {
    let (path, label) = (dir.join(BOOKMARKS_FILE), format!("{BOOKMARKS_FILE}/{}", client.account_id()));
    let mut shadow = load_bookmark_shadow(vault, dir, client.account_id())?;
    let mut staged = 0;
    for _ in 0..BOOKMARK_ROUNDS {
        let tree = parse_tree(&chrome.tree().await.context("the bookmark bridge did not answer")?)?;
        let plan = client.plan_bookmarks(&tree, &shadow, now)?;
        staged += plan.staged;
        client.checkpoint(vault, replica)?;
        let (results, answered) = if plan.ops.is_empty() { (Vec::new(), true) } else {
            match chrome.apply(&plan.edits_json()).await {
                Some(text) => (parse_apply(&text, plan.ops.len()), true),
                None => (vec![Applied::Unknown; plan.ops.len()], false),
            }
        };
        let kept = plan.settle(&results);
        if kept != shadow { ensure!(vault.write(&path, &label, &serde_json::to_vec(&kept)?)?, "bookmark projection was not saved"); }
        keep_stand_in(vault, dir, client.account_id(), kept.mobile.as_deref())?;
        shadow = kept;
        ensure!(answered, "the bookmark bridge did not answer");
        // More edits are due than one round carries, or a duplicate folder is being merged: go on while edits land.
        if !(plan.truncated || plan.merging) || !results.iter().any(|r| matches!(r, Applied::Done(_))) { break }
    }
    Ok(staged)
}

/// The shadow the last round left. With none (the type was off, or it is the first round) it still knows the stand-in folder's Chrome id.
fn load_bookmark_shadow(vault: &Vault, dir: &std::path::Path, account: &str) -> Result<BookmarkShadow> {
    match vault.read(&dir.join(BOOKMARKS_FILE), &format!("{BOOKMARKS_FILE}/{account}")) {
        Loaded::Opened(raw) => Ok(serde_json::from_slice(&raw)?),
        Loaded::Missing => Ok(BookmarkShadow { mobile: stand_in_id(vault, dir, account), ..Default::default() }),
        _ => anyhow::bail!("bookmark projection cannot be opened"),
    }
}

fn stand_in_id(vault: &Vault, dir: &std::path::Path, account: &str) -> Option<String> {
    match vault.read(&dir.join(STAND_IN_FILE), &format!("{STAND_IN_FILE}/{account}")) {
        Loaded::Opened(raw) => String::from_utf8(raw).ok().filter(|id| !id.is_empty()),
        _ => None,
    }
}

/// Keep the stand-in folder's Chrome id (`None`: there is no such folder now) next to the shadow, written only when it changed.
fn keep_stand_in(vault: &Vault, dir: &std::path::Path, account: &str, id: Option<&str>) -> Result<()> {
    if stand_in_id(vault, dir, account).as_deref() == id { return Ok(()) }
    match id {
        Some(id) => ensure!(vault.write(&dir.join(STAND_IN_FILE), &format!("{STAND_IN_FILE}/{account}"), id.as_bytes())?, "bookmark projection was not saved"),
        None => super::forget_file(&dir.join(STAND_IN_FILE))?,
    }
    Ok(())
}

/// Note what Chrome's bookmark tree shows (`bookmark::observe`) without changing anything in Chrome or in the records: which bookmarks the last
/// round knew are gone, and when this Mac first saw them gone. Run at the start of every round, also one that then cannot reach the server, so
/// a deletion is dated by the read that first showed it gone and not by the round that finally gets through.
pub async fn observe_bookmarks(client: &Client, chrome: &impl BookmarkChrome, vault: &Vault, dir: &std::path::Path, now: i64) -> Result<()> {
    let path = dir.join(BOOKMARKS_FILE);
    let label = format!("{BOOKMARKS_FILE}/{}", client.account_id());
    let tree = parse_tree(&chrome.tree().await.context("the bookmark bridge did not answer")?)?;
    let shadow = load_bookmark_shadow(vault, dir, client.account_id())?;
    if let Some(next) = bookmark::observe(&tree, &shadow, now) {
        ensure!(vault.write(&path, &label, &serde_json::to_vec(&next)?)?, "bookmark projection was not saved");
    }
    Ok(())
}

pub fn stage_sites(client: &mut Client, local: &UserPrefs, vault: &Vault, dir: &std::path::Path) -> Result<()> {
    let path = dir.join(SITES_FILE);
    let label = format!("{SITES_FILE}/{}", client.account_id());
    let previous: BTreeSet<String> = match vault.read(&path, &label) {
        Loaded::Opened(raw) => serde_json::from_slice(&raw)?,
        Loaded::Missing => BTreeSet::new(),
        _ => anyhow::bail!("site projection cannot be opened"),
    };
    let current: BTreeSet<String> = local.never_freeze.iter().cloned().collect();
    for domain in current.symmetric_difference(&previous) {
        // Unclocked pre-sync values can seed a missing row but never replace a server decision.
        client.stage_site_at(domain, current.contains(domain), local.never_freeze_edits.get(domain).copied().unwrap_or(0))?;
    }
    Ok(())
}

pub fn apply_sites(client: &Client, ctl: &Controller, local: &UserPrefs, vault: &Vault, dir: &std::path::Path) -> Result<()> {
    let mut received = 0;
    let remote: BTreeMap<String, bool> = client.clocked_sites().map(|(domain, on, ms)| {
        // Outbound site clocks use counter zero, so step past the received millisecond.
        received = received.max(ms.saturating_add(1));
        (domain, on)
    }).collect();
    let mut next = local.never_freeze.clone();
    next.retain(|s| remote.get(s) != Some(&false));
    for (domain, _) in remote.iter().filter(|(_, on)| **on) {
        if next.len() >= MAX_NEVER_FREEZE { break }
        if !next.contains(domain) { next.push(domain.clone()); }
    }
    let (applied, saved) = ctl.apply_synced_prefs(|prefs| {
        if prefs.never_freeze != local.never_freeze || prefs.never_freeze_edits != local.never_freeze_edits { return false }
        prefs.never_freeze = next.clone();
        prefs.never_freeze_clock = prefs.never_freeze_clock.max(received);
        true
    });
    if applied {
        ensure!(saved?, "synced sites were not saved");
        let label = format!("{SITES_FILE}/{}", client.account_id());
        ensure!(vault.write(&dir.join(SITES_FILE), &label, &serde_json::to_vec(&next)?)?, "site projection was not saved");
    }
    Ok(())
}

pub fn stage_archive(client: &mut Client, ctl: &Controller, now: u64) -> Result<std::collections::HashSet<String>> {
    let device = client.device_id().to_owned();
    let (entries, deleted) = ctl.sync_archive_snapshot();
    let user_deleted: BTreeSet<_> = deleted.iter().filter_map(|id| archive_id(id)).collect();
    let local: BTreeMap<_, _> = entries.into_iter().filter(|e| !deleted.contains(&e.id)).filter_map(|e| Some((archive_id(&e.id)?, e))).collect();
    let mut recent: Vec<_> = local.iter().filter(|(_, e)| e.archived_at >= now.saturating_sub(ARCHIVE_AGE)).filter_map(|(id, e)| {
        Some((id, ArchiveRecord::from_entry(e, &device)?))
    }).collect();
    recent.sort_by_key(|(_, e)| std::cmp::Reverse(e.archived_at));
    let recent_ids: BTreeSet<_> = recent.iter().take(ARCHIVE_MAX).map(|(id, _)| id.as_str()).collect();
    let changes: Vec<_> = client.archives().filter(|(id, e)| e.device == device || local.contains_key(*id) || user_deleted.contains(*id))
        .map(|(id, e)| (id.to_owned(), e)).collect();
    let mut removed = BTreeSet::new();
    for (id, record) in changes {
        if record.deleted_by_user() {
            if let Some(entry) = local.get(&id) { ctl.remove_synced_archive(&entry.id)?; }
            removed.insert(id);
        } else if user_deleted.contains(&id) || record.deleted.is_none() && !recent_ids.contains(id.as_str()) {
            if let Some(reason) = record.local_deletion(&device, user_deleted.contains(&id)) {
                client.delete_archive(&id, reason)?;
            }
        }
    }
    for (id, entry) in recent.into_iter().filter(|(id, _)| !removed.contains(*id)).take(ARCHIVE_MAX) { client.stage_archive(id.clone(), entry); }
    Ok(deleted)
}

pub fn remote_archive(client: &Client, now: u64) -> BTreeMap<String, (Entry, String)> {
    let mut names = BTreeMap::new();
    client.archives().filter_map(|(id, e)| {
        if e.device == client.device_id() || e.deleted.is_some() || e.archived_at < now.saturating_sub(ARCHIVE_AGE) { return None }
        let name = names.entry(e.device.clone()).or_insert_with(|| client.member_name(&e.device).unwrap_or(e.device));
        let entry = Entry { id: id.into(), url: e.url, title: e.title, favicon: String::new(), archived_at: e.archived_at, post: false, copy: None, history: Vec::new(), index: 0 };
        Some((id.into(), (entry, name.clone())))
    }).collect()
}

pub fn archive_entries(query: &str) -> Vec<Entry> {
    let Some(app) = SYNC.get() else { return vec![] };
    let state = app.state.lock().unwrap();
    let query = query.trim().to_lowercase();
    state.remote_archive.iter().filter(|(id, (e, _))| !state.reopening.contains(*id) && (e.title.to_lowercase().contains(&query) || e.url.to_lowercase().contains(&query)))
        .map(|(_, (e, _))| e.clone()).collect()
}

pub fn archive_label(id: &str) -> Option<String> { SYNC.get()?.state.lock().unwrap().remote_archive.get(id).map(|(_, name)| name.clone()) }
pub fn archive_opening() -> bool { SYNC.get().is_some_and(|app| !app.state.lock().unwrap().reopening.is_empty()) }

pub fn archive_open(id: &str) {
    let Some(app) = SYNC.get() else { return };
    let mut state = app.state.lock().unwrap();
    if !state.remote_archive.contains_key(id) || state.reopening.contains(id) { return }
    if app.tx.try_send(Command::ArchiveOpen(id.into())).is_ok() { state.reopening.insert(id.into()); }
}

impl Worker {
    pub async fn open_archive(&mut self, id: &str) -> Result<()> {
        let entry = self.state().remote_archive.get(id).map(|(e, _)| e.clone());
        let result = async {
            let Some(entry) = entry else { return Ok(()) };
            self.ctl.open_archived(&entry).await?;
            let path = self.replica_path();
            let vault = self.ctl.vault();
            self.client()?.delete_archive(id, ArchiveDeletion::User)?;
            self.client()?.checkpoint(&vault, &path)?;
            self.state().remote_archive.remove(id);
            Ok(())
        }.await;
        self.state().reopening.remove(id);
        result
    }
}

#[cfg(all(test, feature = "test-switches"))]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::Mutex;

    /// A browser with the two roots and the nodes the test sets, whose answer to an edit list is scripted.
    struct Fake { nodes: Mutex<Vec<Value>>, answers: Mutex<Vec<Option<String>>>, seen: Mutex<Vec<String>> }
    impl Fake {
        fn new(answers: Vec<Option<String>>) -> Self { Fake { nodes: Mutex::new(Vec::new()), answers: Mutex::new(answers), seen: Mutex::new(Vec::new()) } }
    }
    impl BookmarkChrome for Fake {
        async fn tree(&self) -> Option<String> {
            let mut nodes = vec![json!(["1", "0", 0, "", null, "bookmarks-bar", 0]), json!(["2", "0", 1, "", null, "other", 0])];
            nodes.extend(self.nodes.lock().unwrap().iter().cloned());
            Some(json!({"seq": 1, "epoch": "e1", "nodes": nodes}).to_string())
        }
        async fn apply(&self, edits: &str) -> Option<String> {
            self.seen.lock().unwrap().push(edits.to_owned());
            let count = serde_json::from_str::<Vec<Value>>(edits).unwrap().len();
            match self.answers.lock().unwrap().pop() {
                Some(answer) => answer,
                None => Some(Value::Array((0..count).map(|i| json!({"ok": true, "id": format!("1{i}")})).collect()).to_string()),
            }
        }
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sync-bookmarks-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn clock(ms: i64) -> String { format!("{ms:015}-00000-20000000-0000-4000-8000-000000000002") }

    fn record(title: &str) -> Value { record_at(title, tabripple_core::util::now_ms() as i64 - 60_000) }

    fn record_at(title: &str, ms: i64) -> Value {
        let t = clock(ms);
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"kind": "bookmark", "createdAt": 1, "title": {"v": title, "t": t}, "url": {"v": "https://a.example/", "t": t},
            "position": {"v": {"parent": "toolbar", "order": "V"}, "t": t}}})
    }

    fn shadow_of(vault: &Vault, dir: &std::path::Path, client: &Client) -> BookmarkShadow {
        match vault.read(&dir.join(BOOKMARKS_FILE), &format!("{BOOKMARKS_FILE}/{}", client.account_id())) { Loaded::Opened(raw) => serde_json::from_slice(&raw).unwrap(), _ => panic!("no shadow") }
    }

    #[tokio::test]
    async fn a_broken_bridge_keeps_the_shadow_of_what_was_accounted_for_and_the_next_round_adopts_the_nodes() {
        let (dir, vault) = (temp_dir(), Vault::ephemeral());
        let mut client = Client::detached().unwrap();
        client.inject_row("bm.30000000-0000-4000-8000-000000000001", record("a"));
        let replica = dir.join("replica");
        let now = tabripple_core::util::now_ms() as i64;
        // The extension never answers the edit list: the round fails, no node is accounted for, nothing is staged.
        let broken = Fake::new(vec![None]);
        let error = sync_bookmarks(&mut client, &broken, &vault, &dir, &replica, now).await.unwrap_err();
        assert!(error.to_string().contains("did not answer"), "{error}");
        assert_eq!(broken.seen.lock().unwrap().len(), 1, "the one edit list was sent");
        assert!(client.pending_docs().is_empty());
        assert!(shadow_of(&vault, &dir, &client).nodes.is_empty(), "no node is accounted for");
        // The next round sends it again and the shadow then knows the node.
        let ok = Fake::new(Vec::new());
        assert_eq!(sync_bookmarks(&mut client, &ok, &vault, &dir, &replica, now).await.unwrap(), 0);
        let raw = match vault.read(&dir.join(BOOKMARKS_FILE), &format!("{BOOKMARKS_FILE}/{}", client.account_id())) { Loaded::Opened(raw) => raw, _ => panic!("no shadow") };
        let shadow: BookmarkShadow = serde_json::from_slice(&raw).unwrap();
        assert_eq!(shadow.nodes.len(), 1, "the created node is accounted for: {}", String::from_utf8_lossy(&raw).len());
        assert!(!String::from_utf8_lossy(&raw).contains("a.example"), "the sealed shadow keeps digests, not addresses");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_unparsable_answer_is_an_error_and_counts_as_no_edit_done() {
        let (dir, vault) = (temp_dir(), Vault::ephemeral());
        let mut client = Client::detached().unwrap();
        client.inject_row("bm.30000000-0000-4000-8000-000000000001", record("a"));
        let replica = dir.join("replica");
        let now = tabripple_core::util::now_ms() as i64;
        let garbled = Fake::new(vec![Some("not json".into())]);
        // An answer that does not fit the edits: not an error of the round, but nothing counts as done, so the edit is planned again.
        assert!(sync_bookmarks(&mut client, &garbled, &vault, &dir, &replica, now).await.is_ok());
        assert!(shadow_of(&vault, &dir, &client).nodes.is_empty(), "no node counts as made");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_deletion_seen_while_offline_is_dated_when_it_was_seen_so_a_later_phone_edit_survives_it() {
        let (dir, vault) = (temp_dir(), Vault::ephemeral());
        let mut client = Client::detached().unwrap();
        let id = "bm.30000000-0000-4000-8000-000000000001";
        let now = tabripple_core::util::now_ms() as i64;
        client.inject_row(id, record_at("a", now - 7_200_000));
        let replica = dir.join("replica");
        let fake = Fake::new(Vec::new());
        // Round 1 makes the node (its id is `10`); the shadow knows it.
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now - 3_600_000).await.unwrap();
        fake.nodes.lock().unwrap().push(json!(["10", "1", 0, "a", "https://a.example/", null, 1]));
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now - 3_000_000).await.unwrap();
        assert_eq!(shadow_of(&vault, &dir, &client).nodes.len(), 1);
        // The user deletes it while the Mac is offline; a round that cannot reach the server still observes it, an hour before the phone's edit.
        fake.nodes.lock().unwrap().clear();
        observe_bookmarks(&client, &fake, &vault, &dir, now - 2_300_000).await.unwrap();
        assert_eq!(shadow_of(&vault, &dir, &client).gone.get("10"), Some(&(now - 2_300_000)), "dated by the read that first showed it gone");
        // The phone edits the title after that.
        let mut doc = client.row_docs().find(|(k, _)| *k == id).map(|(_, d)| d.clone()).unwrap();
        doc["rec"]["title"] = json!({"v": "a (phone)", "t": clock(now - 1_800_000)});
        client.inject_row(id, doc);
        // The round that finally gets through: the tombstone is older than the phone's edit, so the bookmark lives and Chrome gets it back.
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now).await.unwrap();
        assert_eq!(client.bookmarks().items.len(), 1, "the later edit wins over the older deletion");
        assert!(fake.seen.lock().unwrap().last().unwrap().contains("a (phone)"), "and the node is made again");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_stand_in_folders_chrome_id_survives_the_type_being_turned_off_and_on() {
        let (dir, vault) = (temp_dir(), Vault::ephemeral());
        let mut client = Client::detached().unwrap();
        let now = tabripple_core::util::now_ms() as i64;
        // The phones' top-level list has a bookmark; round 1 makes the stand-in folder (its id is `10`) and the bookmark (`11`).
        client.inject_row("bm.30000000-0000-4000-8000-000000000001", { let mut d = record("phone only"); d["rec"]["position"]["v"]["parent"] = json!("mobile"); d });
        let replica = dir.join("replica");
        let fake = Fake::new(Vec::new());
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now - 3_600_000).await.unwrap();
        assert_eq!(shadow_of(&vault, &dir, &client).mobile.as_deref(), Some("10"));
        // The user renames the folder and puts a bookmark in it, then the type is turned off: the shadow is forgotten, the folder's id is not.
        {
            let mut nodes = fake.nodes.lock().unwrap();
            nodes.push(json!(["10", "2", 0, "my phone things", null, null, 1]));
            nodes.push(json!(["11", "10", 0, "phone only", "https://a.example/", null, 1]));
            nodes.push(json!(["12", "10", 1, "added here", "https://added.example/", null, 1]));
        }
        super::super::forget_type_shadow(&dir, "bookmark").unwrap();
        assert!(!dir.join(BOOKMARKS_FILE).exists() && dir.join(STAND_IN_FILE).exists());
        // Turned on again: the first round is a merge, and the renamed folder is still the phones' list, never an ordinary folder.
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now - 3_000_000).await.unwrap();
        let tree = client.bookmarks();
        assert!(tree.items.values().all(|i| i.title != "my phone things"), "the stand-in folder is no record");
        assert_eq!(tree.children["mobile"].iter().map(|u| tree.items[u].title.as_str()).collect::<Vec<_>>(), ["phone only", "added here"]);
        assert_eq!(tree.items.len(), 2);
        assert_eq!(shadow_of(&vault, &dir, &client).mobile.as_deref(), Some("10"));
        // The folder gone for good: the id is forgotten with it.
        fake.nodes.lock().unwrap().clear();
        sync_bookmarks(&mut client, &fake, &vault, &dir, &replica, now - 2_000_000).await.unwrap();
        assert_eq!(stand_in_id(&vault, &dir, client.account_id()), shadow_of(&vault, &dir, &client).mobile);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_extension_is_asked_for_its_bookmark_calls_before_the_toggle_is_on() {
        // The toggle is disabled until the extension answered, so the question cannot wait for the option: with the option off (the default) and
        // nothing asked yet, a question is due.
        let mut state = super::super::State::default();
        assert!(!state.options.bookmarks && super::super::begin_bookmark_probe(&mut state));
        assert!(!super::super::begin_bookmark_probe(&mut state), "one question at a time");
        state.bookmarks_probing = false;
        state.bookmarks = super::super::Ext::Ready;
        assert!(!super::super::begin_bookmark_probe(&mut state), "a known answer is not asked again");
        state.phase = super::super::Phase::Active;
        let card = super::super::view::card(&state);
        let toggle = card.to_string();
        assert!(toggle.contains("\"name\":\"bookmark\"") && toggle.contains("\"disabled\":false"), "the toggle is usable once the extension answered, with the option off");
    }

    /// A browser whose default search engine is Google (prepopulate id 1) and that refuses to change it.
    #[tokio::test]
    async fn a_refused_first_write_remembers_the_default_so_the_users_next_choice_wins_over_the_older_record() {
        use tabripple_core::{cdp::Cdp, fakebrowser::{FakeBrowser, Reply}};
        let (dir, vault) = (temp_dir(), Vault::ephemeral());
        let mut client = Client::detached().unwrap();
        let t = clock(tabripple_core::util::now_ms() as i64 - 600_000);
        client.inject_row("st.search.engine", json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"key": "search.engine", "value": {"v": "naver", "t": t}}}));
        let replica = dir.join("replica");
        let (browser, link) = FakeBrowser::new();
        let default = std::sync::Arc::new(Mutex::new(1));
        let seen = default.clone();
        browser.set_hook(move |r| match r.method.as_str() {
            "TabRippleSync.getDefaultSearch" => Some(Reply::Ok(json!({"managed": false, "prepopulateId": *seen.lock().unwrap()}))),
            // The user is changing the engine right now: the write finds another default than it expected and is refused.
            "TabRippleSync.setDefaultSearch" => Some(Reply::Err("Search changed".into())),
            _ => None,
        });
        let chrome = Cdp::start(link).sync_channel();
        // First round, no shadow: the record says Naver, Chrome says Google; the write is refused.
        sync_search(&mut client, &chrome, &vault, &dir, &replica).await.unwrap();
        let label = format!("{SEARCH_FILE}/{}", client.account_id());
        let Loaded::Opened(raw) = vault.read(&dir.join(SEARCH_FILE), &label) else { panic!("a shadow is kept after a refused first write") };
        let shadow: SearchShadow = serde_json::from_slice(&raw).unwrap();
        assert_eq!((shadow.seen, shadow.applied_t), (1, None), "the default read is remembered; the record is not accounted for");
        // The user picks Bing (3) before the next round: that is a local edit, staged and clocked now, and it wins over the older record.
        *default.lock().unwrap() = 3;
        sync_search(&mut client, &chrome, &vault, &dir, &replica).await.unwrap();
        assert_eq!(client.search_engine().unwrap().value, "bing", "the user's new choice is not overridden by Naver");
        assert!(client.search_engine().unwrap().t > t);
        assert_eq!(browser.calls("TabRippleSync.setDefaultSearch").len(), 1, "Naver was not written again");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
