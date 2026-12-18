//! Owns the default profile's sync engine. Settings and internal pages consume snapshots;
//! a single task serializes keychain writes, user actions and network operations.
// Without `device-sync` (public alpha) no entry point reaches this module (engine.rs, menu.rs and reply.rs gate them), so only the dead code is silenced.
#![cfg_attr(not(feature = "device-sync"), allow(dead_code, unused_imports))]
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant}};
use tabripple_agent::chrome_settings::SyncCard;
use tabripple_core::Controller;
use tabripple_sync::{Client, Endpoint, PairCode, RecoverySetup, RejoinRequired, login::{Provider, WebLogin}, session::{self, Session}, store::{KeychainStore, SecretStore}};
use tabripple_sync_proto::wire::{DeviceInfo, ServerMessage};
use tokio::{sync::{mpsc, oneshot}, time::{Instant as WorkerTime, timeout_at}};
use url::Url;

mod projection;
mod view;
pub use projection::{archive_entries, archive_label, archive_open, archive_opening};
#[cfg(feature = "test-switches")]
pub(crate) use projection::{BookmarkChrome, observe_bookmarks, sync_addresses, sync_bookmarks, sync_passwords, sync_search};
pub use view::{DEVICES, DEVICES_TITLE, respond};

const ORIGIN: &str = match option_env!("TABRIPPLE_SYNC_ORIGIN") {
    Some(origin) => origin,
    None => "https://sync.example.invalid",
};
const OPTIONS: &str = "sync-v2-options";
const MAX_SESSION_AGE: i64 = 30 * 24 * 60 * 60 * 1000;
const EDIT_DEBOUNCE: Duration = Duration::from_secs(3);
const QUIT_FLUSH: Duration = Duration::from_secs(3);
static SYNC: OnceLock<Arc<DesktopSync>> = OnceLock::new();

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
struct Options {
    tabs: bool,
    settings: bool,
    archive: bool,
    /// Off until the user turns it on: it moves the passwords Chrome saved.
    passwords: bool,
    /// Off until the user turns it on: it changes Chrome's default search engine.
    search: bool,
    /// Off until the user turns it on: it moves the addresses Chrome saved.
    addresses: bool,
    /// Off until the user turns it on: it changes the bookmarks in Chrome.
    bookmarks: bool,
    /// Off until the user turns it on: it adds the other devices' visits to Chrome's history and deletes what they cleared.
    history: bool,
}
impl Default for Options {
    fn default() -> Self { Self { tabs: true, settings: true, archive: true, passwords: false, search: false, addresses: false, bookmarks: false, history: false } }
}

#[derive(Serialize, Deserialize)]
struct SavedOptions {
    #[serde(default)]
    account: Option<String>,
    #[serde(flatten)]
    options: Options,
}

impl SavedOptions {
    fn for_account(self, account: &str, vault: &tabripple_core::vault::Vault, dir: &Path, at: i64) -> Result<Options> {
        let mut options = self.options;
        // Old files have no proof of which account opted in. Apply the same projection
        // changes as an explicit opt-out before a toggle can save the new account.
        if self.account.as_deref() != Some(account) {
            use tabripple_sync::history::{SHADOW_FILE, pause};
            // Sign-out may have stopped before removing the previous account's shadow.
            // Only its authenticated label proves ownership; otherwise pause the current one.
            let history = dir.join(SHADOW_FILE);
            if let Some(previous) = self.account.as_deref()
                && matches!(vault.read_io(&history, &format!("{SHADOW_FILE}/{previous}"))?, tabripple_core::vault::Loaded::Opened(_)) {
                forget_file(&history)?;
            } else {
                pause(vault, dir, account, at)?;
            }
            for kind in ["password", "address", "bookmark", "search"] { forget_type_shadow(dir, kind)?; }
            options.passwords = false;
            options.addresses = false;
            options.bookmarks = false;
            options.history = false;
            options.search = false;
        }
        Ok(options)
    }
}

#[derive(Clone, Copy)]
enum Reauth { Delete, Reset }

struct PendingLogin {
    flow: Option<WebLogin>,
    target: String,
    expires: Instant,
    reauth: Option<(Reauth, String)>,
    cancelled: bool,
}

impl PendingLogin {
    fn is_current(&self, target: &str) -> bool {
        self.target == target && !self.cancelled && self.expires > Instant::now()
    }
}

fn take_login(login: &mut Option<PendingLogin>, target: &str) -> Option<PendingLogin> {
    login.take_if(|p| p.target == target).filter(|p| p.is_current(target))
}

#[derive(Default)]
struct State {
    phase: Phase,
    notice: &'static str,
    recovery: Option<String>,
    confirm_recovery: bool,
    qr: Option<String>,
    scanned: Option<&'static str>,
    devices: Vec<(DeviceInfo, String)>,
    sessions: Vec<Session>,
    options: Options,
    /// Whether this browser has the patched bridge, and which revision. A type that needs the bridge is shown off and disabled unless the browser
    /// has the revision it needs (`bridge.has(...)`).
    bridge: Domain,
    /// A question about the bridge is on its way (see `probe_bridge`), and when the last one started.
    probing: bool,
    probe_at: Option<WorkerTime>,
    /// Whether the bundled extension answers the bookmark calls (asked in the background, `probe_bookmarks`; it has nothing to do with `bridge`).
    bookmarks: Ext,
    bookmarks_probing: bool,
    bookmarks_probe_at: Option<WorkerTime>,
    last_sync: Option<i64>,
    failed_types: Vec<&'static str>,
    reset_at: Option<i64>,
    reauth: Option<Reauth>,
    reauth_committed: bool,
    keys_expire_at: Option<i64>,
    remote_archive: std::collections::BTreeMap<String, (tabripple_core::archive::Entry, String)>,
    reopening: std::collections::HashSet<String>,
    remote_open: RemoteOpen,
}

impl State {
    fn finish_round(&mut self, at: i64, more: bool, results: impl IntoIterator<Item = (&'static str, Option<anyhow::Error>)>) -> Result<()> {
        self.failed_types.clear();
        let mut first = None;
        for (kind, error) in results {
            if let Some(error) = error {
                self.failed_types.push(kind);
                first.get_or_insert(error);
            }
        }
        if let Some(error) = first { return Err(error) }
        if !more { self.last_sync = Some(at); }
        if self.notice == view::ACTIVATED { self.notice = ""; }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Domain {
    /// Not asked yet, or the question failed (a connection problem): asked again before the next use.
    #[default]
    Unknown,
    /// The browser answered with this bridge revision.
    Ready(u32),
    /// A stock CEF (no `TabRippleSync` domain).
    Missing,
}

impl Domain {
    /// Whether the browser's bridge has at least this revision (the revision a type needs: `sync_cdp::REVISION` for passwords, `REVISION_SEARCH`).
    fn has(self, revision: u32) -> bool { matches!(self, Domain::Ready(have) if have >= revision) }
}

/// What is known about the bundled extension's bookmark calls.
#[derive(Clone, Copy, Default, PartialEq)]
enum Ext {
    #[default]
    Unknown,
    Ready,
    /// It did not answer (the extension is not loaded yet, or not at all): asked again a while later.
    Missing,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum RemoteOpen {
    #[default]
    Idle,
    Working,
    Failed,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    SignedOut,
    Login,
    Bootstrap,
    Pending,
    Active,
    Expired,
    Removed,
}

pub struct DesktopSync {
    state: Mutex<State>,
    login: Mutex<Option<PendingLogin>>,
    copy: Mutex<Option<clipboard::Ticket>>,
    tx: mpsc::Sender<Command>,
}

enum Command {
    Action(String, String, bool),
    Callback { target: String, flow: WebLogin, callback: Url },
    Open { device: String, version: String, window: usize, tab: Option<usize>, shown: Option<view::ShownTab> },
    ArchiveOpen(String),
    CopyKey { ticket: clipboard::Ticket, context: i64 },
    /// The background question about the password bridge was answered.
    BridgeKnown,
    /// The bookmark change count moved: Chrome's bookmarks changed.
    BookmarkChanged,
    Flush { deadline: WorkerTime, done: oneshot::Sender<Result<()>> },
}

pub async fn flush_on_quit(budget: Duration) {
    if budget.is_zero() { return }
    let Some(app) = SYNC.get().filter(|app| app.state.lock().unwrap().phase == Phase::Active) else { return };
    if let Err(error) = app.flush(budget.min(QUIT_FLUSH)).await {
        if error.is::<tokio::time::error::Elapsed>() {
            tabripple_core::trace::log("desktop sync quit flush reached its time limit");
        } else {
            tabripple_core::trace::log("desktop sync quit flush did not complete");
        }
    }
}

impl DesktopSync {
    async fn flush(&self, budget: Duration) -> Result<()> {
        let deadline = WorkerTime::now() + budget;
        timeout_at(deadline, async {
            let (done, result) = oneshot::channel();
            self.tx.send(Command::Flush { deadline, done }).await?;
            result.await?
        }).await?
    }
}

/// When the worker runs its next round. A history batch that left more to do (`more`, taken) brings it forward to a moment from now, whichever path ran
/// the batch: the periodic round sets its own delay, but a round the toggle that turned history on ran, or a flush, has no one else to schedule the rest of a
/// large first sync, which would otherwise wait for the next periodic round after its first batch.
fn after_history_batch(next: WorkerTime, more: &mut bool, now: WorkerTime) -> WorkerTime {
    if std::mem::take(more) { next.min(now + Duration::from_millis(50)) } else { next }
}

fn edit_sync_deadline(next: WorkerTime, failures: u32) -> WorkerTime {
    if failures == 0 { WorkerTime::now() } else { next }
}

/// How soon a question about the bridge that got no answer is asked again.
const PROBE_RETRY: Duration = Duration::from_secs(5);
/// How often Chrome's bookmark change count is read while bookmarks are synced, and how soon the extension is asked again when it did not answer.
const BOOKMARK_WATCH: Duration = Duration::from_secs(4);
const BOOKMARK_PROBE_RETRY: Duration = Duration::from_secs(30);

/// Whether to ask the extension about the bookmark calls now (see `begin_probe`).
fn begin_bookmark_probe(state: &mut State) -> bool {
    if state.bookmarks == Ext::Ready || state.bookmarks_probing || state.bookmarks_probe_at.is_some_and(|at| at.elapsed() < BOOKMARK_PROBE_RETRY) { return false }
    state.bookmarks_probing = true;
    state.bookmarks_probe_at = Some(WorkerTime::now());
    true
}

/// Asks the extension in a task of its own (a slow answer never holds up the worker) and wakes the worker when the answer changed.
fn probe_bookmarks(app: Arc<DesktopSync>, ctl: Controller) {
    tokio::spawn(async move {
        let ready = ctl.bookmark_seq().await.is_some();
        let changed = {
            let mut state = app.state.lock().unwrap();
            state.bookmarks_probing = false;
            let next = if ready { Ext::Ready } else { Ext::Missing };
            std::mem::replace(&mut state.bookmarks, next) != next
        };
        if changed { let _ = app.tx.try_send(Command::BridgeKnown); }
    });
}

/// While bookmarks are synced: read Chrome's bookmark change count now and then and tell the worker when it moved. The periodic round still
/// catches a change this misses (the count starts over when the extension's worker restarts, which also reads as a change).
async fn watch_bookmarks(app: Arc<DesktopSync>, ctl: Controller) {
    let mut last: Option<String> = None;
    loop {
        tokio::time::sleep(BOOKMARK_WATCH).await;
        let watching = { let state = app.state.lock().unwrap(); state.options.bookmarks && state.phase == Phase::Active && state.bookmarks == Ext::Ready };
        if !watching { last = None; continue }
        let Some(seq) = ctl.bookmark_seq().await else { continue };
        if last.as_deref().is_some_and(|l| l != seq) { let _ = app.tx.try_send(Command::BookmarkChanged); }
        last = Some(seq);
    }
}

/// Whether to ask the browser about the password bridge now: its answer is not known, no question is on its way, and the last one was not
/// just now. Marks the question as started.
fn begin_probe(state: &mut State) -> bool {
    if state.bridge != Domain::Unknown || state.probing || state.probe_at.is_some_and(|at| at.elapsed() < PROBE_RETRY) { return false }
    state.probing = true;
    state.probe_at = Some(WorkerTime::now());
    true
}

/// Asks the browser in a task of its own, so a browser that is slow to answer (it can take up to the call's time limit while it starts)
/// never holds up the worker's other commands. The answer is kept in the state (which the settings card and every round read) and the
/// worker is woken when there is one.
fn probe_bridge(app: Arc<DesktopSync>, chrome: tabripple_core::cdp::SyncCdp) {
    tokio::spawn(async move {
        let answer = chrome.revision().await;
        let known = {
            let mut state = app.state.lock().unwrap();
            state.probing = false;
            match answer {
                Ok(ready) => {
                    state.bridge = ready.map_or(Domain::Missing, Domain::Ready);
                    true
                }
                Err(_) => {
                    tabripple_core::trace::log("sync: could not ask the browser for the bridge; will ask again");
                    false
                }
            }
        };
        if known { let _ = app.tx.try_send(Command::BridgeKnown); }
    });
}

struct SocketRetry {
    next: WorkerTime,
    failures: u32,
}

impl Default for SocketRetry {
    fn default() -> Self { Self { next: WorkerTime::now(), failures: 0 } }
}

impl SocketRetry {
    fn failed(&mut self, error: &anyhow::Error) {
        self.next = WorkerTime::now() + tabripple_sync::retry_delay(self.failures, error);
        self.failures = self.failures.saturating_add(1);
    }

    fn received(&mut self, event: &ServerMessage) {
        if matches!(event, ServerMessage::Hello { .. }) { self.failures = 0; }
    }
}

struct Worker {
    app: Arc<DesktopSync>,
    ctl: Controller,
    dir: PathBuf,
    endpoint: Endpoint,
    store: Arc<dyn SecretStore>,
    client: Option<Client>,
    checkpoint_loaded: bool,
    /// Deletions the user made in Chrome that could not be staged yet (the replica is not loaded, or the sync is not signed in); staged by the next round.
    deletions: Vec<tabripple_core::sync_cdp::HistoryDeletion>,
    /// The browser's events (history deletions, changes of passwords, search and addresses), while a type that listens to them is on. It lives here and not in
    /// the loop: a history round takes the deletions that come in while it runs (before every write into Chrome), and the listener is there before the first round.
    chrome_events: Option<tabripple_core::sync_cdp::SyncEvents>,
    /// Chrome's visits as one history round read them, kept for its next batch (a large first sync is many batches, and reads once).
    history_scan: Option<Vec<tabripple_sync::history::LocalPage>>,
    /// The last batch left more to do: the next one runs as soon as the loop has handled what came in.
    history_more: bool,
    /// The agent's windows read from its log, with the files' sizes and times they were read at.
    agent_windows: Option<((u64, u64), tabripple_sync::history::AgentWindows)>,
    /// An event other than a history deletion was taken by a history round: the engine must run again.
    events_heard: bool,
    /// `state.options` holds the stored options, not the defaults. A toggle writes the whole object, so it must not start before this.
    options_loaded: bool,
    recovery: Option<RecoverySetup>,
    qr: Option<(PairCode, Instant)>,
    scanned: Option<PairCode>,
    retry: Option<(String, String, bool)>,
}

pub fn start(ctl: Controller, dir: &Path) -> Arc<DesktopSync> {
    let (tx, rx) = mpsc::channel(8);
    let app = Arc::new(DesktopSync { state: Mutex::new(State::default()), login: Mutex::new(None), copy: Mutex::new(None), tx });
    let _ = SYNC.set(app.clone());
    let dir = dir.to_path_buf();
    let store = Arc::new(KeychainStore(dir.to_string_lossy().into_owned()));
    let worker = Worker { app: app.clone(), ctl, dir, store, endpoint: Endpoint::new(ORIGIN).expect("built-in sync origin"), client: None, checkpoint_loaded: false, deletions: Vec::new(), chrome_events: None, history_scan: None, history_more: false, agent_windows: None, events_heard: false, options_loaded: false, recovery: None, qr: None, scanned: None, retry: None };
    tokio::spawn(worker.run(rx));
    app
}

/// Called only for a main-frame navigation. Keep the fragment out of the renderer,
/// the session snapshot and Chromium history by canceling the navigation here.
pub fn intercept(target: &str, callback: &str) -> bool {
    let Some(app) = SYNC.get() else { return false };
    let Ok(callback) = Url::parse(callback) else { return false };
    let mut pending = app.login.lock().unwrap();
    let Some(p) = pending.as_mut().filter(|p| p.target == target && p.expires > Instant::now()) else { return false };
    let Some(flow) = p.flow.as_ref() else { return false };
    if !flow.accepts_callback(&callback) { return false }
    if !p.cancelled {
        if let Ok(permit) = app.tx.try_reserve() {
            permit.send(Command::Callback { target: target.into(), flow: p.flow.take().unwrap(), callback });
        } else {
            drop(pending);
            app.state.lock().unwrap().notice = view::LOGIN_FAILED;
        }
    }
    true
}

impl SyncCard for DesktopSync {
    fn view(&self) -> Value { view::card(&self.state.lock().unwrap()) }

    fn settings_closed(&self, session: &str) {
        if let Some(ticket) = self.copy.lock().unwrap().take_if(|ticket| ticket.session == session) {
            ticket.cancel();
        }
        clipboard::post(clipboard::Action::Clear(Some(session.into())));
    }

    fn copy_recovery_key(&self, session: &str, context: i64) -> bool {
        let Ok(permit) = self.tx.try_reserve() else { return false };
        let ticket = clipboard::Ticket::new(session);
        let mut copy = self.copy.lock().unwrap();
        if let Some(previous) = copy.replace(ticket.clone()) { previous.cancel(); }
        permit.send(Command::CopyKey { ticket, context });
        true
    }

    fn action(&self, action: &str, form: Vec<(String, String)>, only: Option<Vec<String>>) -> bool {
        let value = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("");
        if action == "sync:toggle" {
            let Some([kind]) = only.as_deref() else { return false };
            return self.tx.try_send(Command::Action(action.into(), kind.clone(), value(kind) == "1")).is_ok();
        }
        if action == "sync:cancel-reauth" {
            // Invalidate on receipt, not when the worker reaches the cancellation command.
            let mut login = self.login.lock().unwrap();
            if self.state.lock().unwrap().reauth_committed { return false }
            if let Some(p) = login.as_mut().filter(|p| p.reauth.is_some()) {
                p.cancelled = true;
            }
        }
        self.tx.try_send(Command::Action(action.into(), value("value").into(), false)).is_ok()
    }
}

impl Worker {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        if let Err(error) = self.resume() {
            self.report(error, view::EXPIRED);
        }
        let mut next = tokio::time::Instant::now();
        let mut socket = None::<tabripple_sync::Notifications>;
        let mut socket_device = None;
        let mut failures: u32 = 0;
        let mut reconnect = SocketRetry::default();
        let mut edit_at = None;
        let ctl = self.ctl.clone();
        let watcher = tokio::spawn(watch_bookmarks(self.app.clone(), ctl.clone()));
        loop {
            let device = self.client.as_ref().filter(|c| c.is_active()).map(|c| c.device_id().to_owned());
            let active = device.is_some() && self.state().phase == Phase::Active;
            if device.is_some() { next = after_history_batch(next, &mut self.history_more, WorkerTime::now()); }
            // Chrome's password and search engine changes wake the engine while those types are on (the periodic round still catches a missed one).
            // The bridge is asked about whenever sync is active, not only when a type is on: the toggles stay disabled until it is known.
            self.watch_chrome(active).await;
            // The bundled extension is asked about the bookmark calls the same way, whether or not the bookmark type is on: its toggle stays disabled
            // until the extension answered, so the answer cannot wait for the toggle.
            if active { let _ = self.bookmarks_possible(); }
            let notification_device = device.as_ref().filter(|_| active);
            if socket_device.as_ref() != notification_device {
                socket = None;
                socket_device = notification_device.cloned();
                reconnect = SocketRetry::default();
                failures = 0;
                next = WorkerTime::now();
            }
            let (result, message) = tokio::select! {
                _ = ctl.sync_edits().notified() => {
                    if active { edit_at.get_or_insert(WorkerTime::now() + EDIT_DEBOUNCE); }
                    continue;
                }
                event = async {
                    match &mut self.chrome_events { Some(events) => events.next().await, None => std::future::pending().await }
                } => {
                    // A lagged receiver still just means "reconcile again": every round reads the whole list.
                    if event.is_none() { self.chrome_events = None; }
                    else if active {
                        // A deletion the user made is the one thing a round cannot read back from Chrome: it is kept the moment it is heard.
                        if let Some(Ok(tabripple_core::sync_cdp::SyncEvent::HistoryDeleted(deletion))) = event { self.note_deletion(deletion).await; }
                        edit_at.get_or_insert(WorkerTime::now() + EDIT_DEBOUNCE);
                    }
                    continue;
                }
                _ = async {
                    match edit_at { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await }
                } => {
                    edit_at = None;
                    if active { next = edit_sync_deadline(next, failures); }
                    continue;
                }
                _ = tokio::time::sleep_until(next) => {
                    edit_at = None;
                    let result = self.tick().await;
                    let delay = match &result {
                        Ok(()) => {
                            failures = 0;
                            if self.retry.is_none() {
                                let mut state = self.state();
                                if state.notice == view::SYNC_FAILED { state.notice = ""; }
                            }
                            // What a round heard that it did not handle (a change of passwords or search while a history batch ran) is a round soon.
                            if std::mem::take(&mut self.events_heard) { edit_at.get_or_insert(WorkerTime::now() + EDIT_DEBOUNCE); }
                            if self.qr.is_some() && device.is_none() { Duration::from_secs(10) }
                            // A large history is put in a batch at a time: the next batch runs when the loop has handled the commands and events that came in.
                            else if std::mem::take(&mut self.history_more) && device.is_some() { Duration::from_millis(50) }
                            else if device.is_some() { Duration::from_secs(300) }
                            else { Duration::from_secs(30) }
                        }
                        Err(error) => {
                            let delay = tabripple_sync::retry_delay(failures, error);
                            failures = failures.saturating_add(1);
                            delay
                        }
                    };
                    next = tokio::time::Instant::now() + delay;
                    (result, view::SYNC_FAILED)
                }
                _ = tokio::time::sleep_until(reconnect.next), if active && socket.is_none() => {
                    match self.client().unwrap().connect_notifications().await {
                        Ok(ws) => { socket = Some(ws); continue; }
                        Err(error) => {
                            reconnect.failed(&error);
                            (Err(error), view::SYNC_FAILED)
                        }
                    }
                }
                event = async {
                    match &mut socket { Some(ws) => ws.next().await, None => std::future::pending().await }
                } => {
                    match event {
                        Ok(ServerMessage::Revoked) => {
                            socket = None;
                            (self.client().and_then(|c| c.mark_removed(now())).and_then(|_| Err(RejoinRequired::Removed.into())), view::SYNC_FAILED)
                        }
                        Ok(ServerMessage::ResetPending { .. }) => {
                            let status = match self.client() {
                                Ok(client) => client.reset_status().await,
                                Err(error) => Err(error),
                            };
                            match status {
                                Ok(status) => {
                                    self.state().reset_at = status.execute_at;
                                    continue;
                                }
                                Err(error) => (Err(error), view::SYNC_FAILED),
                            }
                        }
                        Ok(event) => {
                            reconnect.received(&event);
                            match event {
                                ServerMessage::Hello { pending_reset } => {
                                    self.state().reset_at = pending_reset.map(|p| p.execute_at);
                                }
                                ServerMessage::ResetCleared => {
                                    self.state().reset_at = None;
                                    continue;
                                }
                                _ => {}
                            }
                            if failures == 0 { next = WorkerTime::now(); }
                            continue;
                        }
                        Err(error) => {
                            socket = None;
                            reconnect.failed(&error);
                            (Err(error), view::SYNC_FAILED)
                        }
                    }
                }
                command = rx.recv() => match command {
                    Some(Command::Callback { target, flow, callback }) => (self.finish(target, flow, callback).await, view::LOGIN_FAILED),
                    Some(Command::Action(action, value, on)) => {
                        self.run_action(action, value, on).await;
                        continue;
                    }
                    Some(Command::Open { device, version, window, tab, shown }) => {
                        let result = self.open(&device, &version, window, tab, shown.as_ref()).await;
                        self.state().remote_open = if result.is_ok() { RemoteOpen::Idle } else { RemoteOpen::Failed };
                        (result, "")
                    }
                    Some(Command::ArchiveOpen(id)) => {
                        let result = self.open_archive(&id).await;
                        if result.is_ok() { edit_at.get_or_insert(WorkerTime::now() + EDIT_DEBOUNCE); }
                        (result, view::SYNC_FAILED)
                    }
                    Some(Command::CopyKey { ticket, context }) => {
                        (self.copy_key(ticket, context).await, view::SYNC_FAILED)
                    }
                    Some(Command::BridgeKnown) => {
                        // A type was waiting for the answer: start its first round now.
                        let options = self.state().options;
                        if options.passwords || options.search || options.addresses || options.bookmarks || options.history { next = WorkerTime::now(); }
                        continue;
                    }
                    Some(Command::BookmarkChanged) => {
                        if active {
                            edit_at.get_or_insert(WorkerTime::now() + EDIT_DEBOUNCE);
                        }
                        continue;
                    }
                    Some(Command::Flush { deadline, done }) => {
                        if deadline > WorkerTime::now() && !done.is_closed() {
                            edit_at = None;
                            let result = timeout_at(deadline, self.sync_local()).await;
                            let _ = done.send(result.map_err(anyhow::Error::from).and_then(|r| r));
                        }
                        continue;
                    }
                    None => break,
                }
            };
            if let Err(error) = result { self.report(error, message); }
        }
        watcher.abort();
    }

    async fn run_action(&mut self, action: String, value: String, on: bool) {
        let next = if action == "sync:retry" {
            self.retry.take().unwrap_or_else(|| ("sync:refresh".into(), String::new(), false))
        } else { (action, value, on) };
        self.retry = None;
        self.state().notice = "";
        let (action, value, on) = next;
        if let Err(error) = self.action(&action, &value, on).await {
            let message = match action.as_str() {
                "sync:apple" | "sync:google" => view::LOGIN_FAILED,
                "sync:recover" if error.is::<tabripple_sync_proto::crypto::CryptoError>() => view::KEY_BAD,
                _ => view::SYNC_FAILED,
            };
            // Do not keep recovery-key input or QR image data for retry.
            if message == view::SYNC_FAILED && matches!(action.as_str(),
                "sync:pair" | "sync:approve-pair" | "sync:revoke" | "sync:cancel-reset" | "sync:toggle" | "sync:delete") {
                self.retry = Some((action, value, on));
            }
            self.report(error, message);
        } else if action == "sync:toggle" {
            // The preference is already durable. Retry the round, not the toggle (which
            // would also leave an obsolete retry notice after a successful auto-retry).
            if let Err(error) = self.sync_once().await { self.report(error, view::SYNC_FAILED); }
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> { self.app.state.lock().unwrap() }
    fn client(&mut self) -> Result<&mut Client> { self.client.as_mut().context("device not registered") }
    fn replica_path(&self) -> PathBuf { self.dir.join("sync-v2.replica") }
    fn signed_out_phase(&self) -> Phase {
        match &self.client {
            Some(client) if client.is_removed() => Phase::Removed,
            Some(_) => Phase::Expired,
            None => Phase::SignedOut,
        }
    }

    fn clear_local_sync(&mut self, notice: &'static str) -> Result<()> {
        clipboard::post(clipboard::Action::Clear(None));
        self.store.clear()?;
        self.client = None;
        self.ctl.set_archive_sync_enabled(false);
        self.checkpoint_loaded = false;
        self.options_loaded = false;
        self.recovery = None;
        self.qr = None;
        self.scanned = None;
        self.retry = None;
        self.app.login.lock().unwrap().take();
        *self.state() = State { notice, ..Default::default() };
        self.clear_projection_files()
    }

    fn clear_projection_files(&self) -> Result<()> {
        for path in [self.replica_path(), self.dir.join(projection::SITES_FILE), self.dir.join(projection::PASSWORDS_FILE), self.dir.join(projection::SEARCH_FILE), self.dir.join(projection::ADDRESSES_FILE), self.dir.join(projection::BOOKMARKS_FILE), self.dir.join(tabripple_sync::history::SHADOW_FILE), tabripple_sync::history_path(&self.replica_path())] {
            match std::fs::remove_file(path) {
                Ok(()) => {},
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if self.store.load()?.is_some() {
            let client = Client::resume(self.endpoint.clone(), self.store.clone())?;
            if client.is_removed() {
                let mut state = self.state();
                state.phase = Phase::Removed;
                state.keys_expire_at = client.key_expiry();
            } else if client.is_active() {
                // Signed in already: the first sync may fail (offline) and must not show the sign-in screen meanwhile.
                // A device still joining stays SignedOut so `tick` prepares its recovery key or pairing code.
                // The type toggles show from now on: give them the stored options, not the defaults (a toggle saves the whole object).
                if let Err(error) = self.load_options(client.account_id()) {
                    tabripple_core::trace::log(format!("sync options could not be loaded at start: {error:#}"));
                }
                self.state().phase = Phase::Active;
            }
            self.client = Some(client);
        }
        Ok(())
    }

    fn load_current_options(&mut self) -> Result<()> {
        let account = self.client()?.account_id().to_owned();
        self.load_options(&account)
    }

    fn load_options(&mut self, account: &str) -> Result<()> {
        let vault = self.ctl.vault();
        let saved = match vault.read_io(&self.dir.join(OPTIONS), OPTIONS)? {
            tabripple_core::vault::Loaded::Missing => SavedOptions { account: None, options: Options::default() },
            tabripple_core::vault::Loaded::Opened(bytes) => serde_json::from_slice::<SavedOptions>(&bytes)?,
            _ => bail!("sync options could not be opened"),
        };
        let options = saved.for_account(account, &vault, &self.dir, now())?;
        if !options.history {
            self.deletions.clear();
            self.history_scan = None;
            self.history_more = false;
        }
        self.state().options = options;
        self.options_loaded = true;
        Ok(())
    }

    async fn tick(&mut self) -> Result<()> {
        let expired = self.app.login.lock().unwrap().as_ref().is_some_and(|p| p.expires <= Instant::now());
        if expired {
            self.app.login.lock().unwrap().take();
            let mut state = self.state();
            if state.phase == Phase::Login {
                state.phase = self.signed_out_phase();
            }
            state.notice = view::LOGIN_FAILED;
        }
        if let Some(client) = &mut self.client && client.expire_removed_keys(now())? {
            return self.clear_local_sync(view::REMOVED);
        }
        if matches!(self.state().phase, Phase::Login | Phase::Expired | Phase::Removed) || self.client.is_none() { return Ok(()) }
        if self.qr.as_ref().is_some_and(|(_, until)| *until <= Instant::now()) {
            self.qr = None;
            self.state().qr = None;
            self.state().notice = view::QR_EXPIRED;
        }
        if !self.client()?.is_active() {
            if self.client()?.resume_join().await? { return self.activated().await }
            if self.state().phase == Phase::SignedOut { self.prepare().await?; }
            else if self.qr.is_none() && self.state().phase == Phase::Pending { self.client()?.needs_bootstrap().await?; }
            if let Some((code, until)) = self.qr.take() {
                let joined = self.client()?.join_pairing(&code).await;
                self.qr = Some((code, until));
                if joined? { self.activated().await?; }
            }
            return Ok(());
        }
        self.sync_once().await
    }

    async fn begin(&mut self, provider: Provider) -> Result<()> {
        let requested = self.state().reauth;
        let (flow, reauth) = if let Some(action) = requested {
            ensure!(self.state().phase == Phase::Active, "inactive device");
            let device = self.client()?.device_id().to_owned();
            (WebLogin::begin_reauth(self.endpoint.clone(), provider)?, Some((action, device)))
        } else {
            ensure!(matches!(self.state().phase, Phase::SignedOut | Phase::Expired | Phase::Removed | Phase::Login), "already signed in");
            (WebLogin::begin(self.endpoint.clone(), provider)?, None)
        };
        let target = self.ctl.open("about:blank", false).await?;
        self.ctl.keep_out_of_session(&target);
        let url = flow.start_url().as_str().to_owned();
        let signing_in = reauth.is_none();
        let old = self.app.login.lock().unwrap().replace(PendingLogin { flow: Some(flow), target: target.clone(), expires: Instant::now() + Duration::from_secs(600), reauth, cancelled: false });
        if let Some(old) = old { let _ = self.ctl.close(&old.target).await; }
        {
            let mut state = self.state();
            if signing_in { state.phase = Phase::Login; }
            state.notice = view::LOGIN_TAB;
        }
        let result = self.navigate_login(&target, &url).await;
        if result.is_err() {
            self.app.login.lock().unwrap().take();
            if signing_in { self.state().phase = self.signed_out_phase(); }
            let _ = self.ctl.close(&target).await;
        }
        result
    }

    async fn navigate_login(&self, target: &str, url: &str) -> Result<()> {
        let session = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(session) = self.ctl.session_of(target) { break session }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await?;
        ensure!(!self.ctl.is_private_tab(target), "login tab is not in the default profile");
        let nav = self.ctl.cdp().page(&session, "Page.navigate", json!({"url":url})).await?;
        ensure!(nav.get("errorText").is_none(), "could not start web login");
        Ok(())
    }

    async fn finish(&mut self, target: String, flow: WebLogin, callback: Url) -> Result<()> {
        let reauth = {
            let pending = self.app.login.lock().unwrap();
            let Some(p) = pending.as_ref().filter(|p| p.is_current(&target)) else { return Ok(()) };
            p.reauth.clone()
        };
        if self.ctl.close_quietly(&target).await.is_err() {
            self.ctl.close(&target).await?;
        }
        if let Some((action, device)) = reauth {
            ensure!(self.state().phase == Phase::Active && self.client()?.device_id() == device, "sync device changed during reauthentication");
            let proof = flow.finish_reauth(&callback).await;
            // This is the commit point: no cancelled or superseded flow can issue the request.
            {
                let mut login = self.app.login.lock().unwrap();
                if take_login(&mut login, &target).is_none() { return Ok(()) }
                self.state().reauth_committed = proof.is_ok();
            }
            let proof = proof?;
            let result: Result<()> = async {
                match action {
                    Reauth::Delete => {
                        self.client()?.delete_account(proof).await?;
                        self.clear_local_sync(view::DELETED)?;
                    }
                    Reauth::Reset => {
                        let status = self.client()?.request_reset(proof).await?;
                        if let Some(at) = status.execute_at {
                            let mut state = self.state();
                            state.reset_at = Some(at);
                            state.notice = "";
                        } else {
                            self.clear_local_sync(view::RESET_DONE)?;
                        }
                    }
                }
                Ok(())
            }.await.map_err(refused_fresh_login);
            self.state().reauth_committed = false;
            self.state().reauth = None;
            return result;
        }
        if take_login(&mut self.app.login.lock().unwrap(), &target).is_none() { return Ok(()) }
        self.state().phase = self.signed_out_phase();
        let login = flow.finish(&callback).await?;
        if let Some(client) = &mut self.client {
            client.rejoin_after_sign_in(login).await?;
            self.checkpoint_loaded = false;
            if client.is_active() { return self.activated().await; }
            self.clear_projection_files()?;
        } else {
            self.client = Some(Client::register(self.endpoint.clone(), self.store.clone(), login, &device_name()).await?);
        }
        self.prepare().await
    }

    async fn prepare(&mut self) -> Result<()> {
        if self.client()?.needs_bootstrap().await? {
            let setup = RecoverySetup::generate()?;
            {
                let mut state = self.state();
                state.phase = Phase::Bootstrap;
                state.notice = "";
                state.recovery = Some(setup.code());
            }
            self.recovery = Some(setup);
        } else {
            self.state().phase = Phase::Pending;
            self.show_pairing().await?;
        }
        Ok(())
    }

    async fn copy_key(&self, ticket: clipboard::Ticket, context: i64) -> Result<()> {
        if !ticket.is_live() || tabripple_agent::chrome_settings::verify(&self.ctl, &ticket.session, context).await.is_err() {
            return Ok(());
        }
        let code = self.recovery.as_ref().context("no recovery key to copy")?.code();
        clipboard::post(clipboard::Action::Copy(ticket, code));
        Ok(())
    }

    async fn action(&mut self, action: &str, value: &str, on: bool) -> Result<()> {
        match action {
            "sync:refresh" => return self.tick().await,
            "sync:apple" => return self.begin(Provider::Apple).await,
            "sync:google" => return self.begin(Provider::Google).await,
            "sync:saved-key" => { self.state().confirm_recovery = true; return Ok(()) }
            "sync:confirm-key" => {
                let code = self.recovery.as_ref().context("no recovery key to confirm")?.code();
                if !code.rsplit('-').next().is_some_and(|last| last.eq_ignore_ascii_case(value)) {
                    self.state().notice = view::KEY_MISMATCH;
                    return Ok(());
                }
                let setup = self.recovery.take().unwrap();
                let last = code.rsplit('-').next().unwrap();
                let result = if self.client()?.is_active() { self.client()?.replace_recovery(setup, last).await } else { self.client()?.bootstrap(setup, last).await };
                if let Err(e) = result {
                    self.state().recovery = None;
                    if self.client()?.is_active() { self.state().phase = Phase::Active; }
                    else { self.prepare().await?; }
                    return Err(e);
                }
                return self.activated().await;
            }
            "sync:new-key" => {
                ensure!(self.client()?.is_active(), "inactive device");
                let setup = RecoverySetup::generate()?;
                let mut state = self.state();
                state.recovery = Some(setup.code());
                state.confirm_recovery = false;
                drop(state);
                self.recovery = Some(setup);
                return Ok(());
            }
            "sync:pair" => return self.show_pairing().await,
            "sync:scan" => {
                let code = match view::decode_qr(value) {
                    Ok(code) => code,
                    Err(error) => { self.report(error, view::SCAN_FAILED); return Ok(()) }
                };
                if self.client()?.is_active() {
                    let platform = match self.client()?.pairing_platform(&code).await {
                        Ok(platform) => match platform.as_str() { "macos" => "Mac", "ios" => "iPhone", "android" => "Android", _ => "" },
                        Err(error) if error.downcast_ref::<RejoinRequired>().is_some() => return Err(error),
                        Err(_) => "",
                    };
                    self.scanned = Some(code);
                    self.state().scanned = Some(platform);
                } else if self.client()?.join_pairing(&code).await? {
                    return self.activated().await;
                } else { bail!("pairing not ready") }
                return Ok(());
            }
            "sync:approve-pair" => {
                let code = self.scanned.take().context("no pairing to approve")?;
                if let Err(error) = self.client()?.approve_pairing(&code).await {
                    self.scanned = Some(code);
                    return Err(error);
                }
                self.state().scanned = None;
            }
            "sync:cancel-pair" => { self.scanned = None; self.state().scanned = None; return Ok(()) }
            "sync:recover" => { self.client()?.join_recovery(value).await?; return self.activated().await; }
            "sync:revoke" => self.client()?.revoke(value.parse()?).await?,
            "sync:cancel-reset" => {
                self.client()?.cancel_reset().await?;
                self.state().reset_at = None;
                self.state().notice = view::RESET_CANCELLED;
                return Ok(());
            }
            "sync:delete" | "sync:reset" => {
                ensure!(self.state().phase == Phase::Active, "inactive device");
                self.state().reauth = Some(if action == "sync:delete" { Reauth::Delete } else { Reauth::Reset });
                return Ok(());
            }
            "sync:cancel-reauth" => {
                self.state().reauth = None;
                let pending = self.app.login.lock().unwrap().take();
                if let Some(pending) = pending { self.ctl.close(&pending.target).await?; }
                return Ok(());
            }
            "sync:off" => {
                let result = tokio::time::timeout(Duration::from_secs(5), self.client()?.retire_self()).await;
                if !matches!(result, Ok(Ok(()))) {
                    tabripple_core::trace::log("sync device could not retire on the server; removing local keys anyway");
                }
                return self.clear_local_sync("");
            }
            "sync:toggle" => {
                if !self.options_loaded { self.load_current_options()?; }
                let mut opts = self.state().options;
                match value {
                    "tabs" => opts.tabs = on,
                    "settings" => opts.settings = on,
                    "archive" => opts.archive = on,
                    "password" => {
                        ensure!(!on || self.passwords_possible(), "this browser cannot sync passwords");
                        opts.passwords = on;
                    }
                    "search" => {
                        ensure!(!on || self.search_possible(), "this browser cannot sync the search engine");
                        opts.search = on;
                    }
                    "address" => {
                        ensure!(!on || self.addresses_possible(), "this browser cannot sync addresses");
                        opts.addresses = on;
                    }
                    "bookmark" => {
                        ensure!(!on || self.bookmarks_possible(), "this browser cannot sync bookmarks");
                        opts.bookmarks = on;
                    }
                    "history" => {
                        ensure!(!on || self.history_possible(), "this browser cannot sync history");
                        opts.history = on;
                        // What the user deletes while the type is off is not synced, and not kept for later.
                        if !on { self.deletions.clear(); }
                    }
                    _ => bail!("unsupported sync type"),
                }
                // A type turned off forgets what its last round left (the shadow). Turned on again later, the two sides are merged anew, as in a first
                // sync: an item deleted while the type was off is not read as a deletion made now and is never tombstoned for the other devices.
                // History keeps its shadow: a Mac that joined is not a new one when it is turned on again, and the clears made while it was off take
                // the synced visits it projected (not its own history). It keeps no scan and no more-to-do either.
                if !on && value == "history" {
                    if let Some(client) = &self.client { projection::pause_history(client, &self.ctl.vault(), &self.dir, now())?; }
                    self.history_scan = None;
                    self.history_more = false;
                } else if !on { forget_type_shadow(&self.dir, value)?; }
                let account = self.client()?.account_id().to_owned();
                let saved = SavedOptions { account: Some(account.clone()), options: opts };
                let at = now();
                ensure!(self.ctl.vault().write(&self.dir.join(OPTIONS), OPTIONS, &serde_json::to_vec(&saved)?)?, "sync options were not saved");
                let mut state = self.state();
                state.options = opts;
                if !opts.tabs { state.sessions.clear(); }
                if !opts.archive { state.remote_archive.clear(); }
                drop(state);
                if on && value == "history" {
                    tabripple_sync::history::resume(&self.ctl.vault(), &self.dir, &account, at)?;
                }
                return Ok(())
            }
            _ => bail!("unknown sync action"),
        }
        self.sync_once().await
    }

    /// Whether the browser has a bridge of at least this revision, as far as it is known. Never waits: while the answer is not known (the
    /// question is asked in the background, `probe_bridge`) it counts as no, and `Command::BridgeKnown` brings the worker back when it is.
    /// A question that cannot be asked (the connection is down) leaves the answer unknown and is asked again a little later.
    fn bridge_has(&self, revision: u32) -> bool {
        if begin_probe(&mut self.state()) { probe_bridge(self.app.clone(), self.ctl.cdp().sync_channel()); }
        self.state().bridge.has(revision)
    }

    fn passwords_possible(&self) -> bool { self.bridge_has(tabripple_core::sync_cdp::REVISION) }
    fn search_possible(&self) -> bool { self.bridge_has(tabripple_core::sync_cdp::REVISION_SEARCH) }
    fn addresses_possible(&self) -> bool { self.bridge_has(tabripple_core::sync_cdp::REVISION_ADDRESS) }
    fn history_possible(&self) -> bool { self.bridge_has(tabripple_core::sync_cdp::REVISION_HISTORY) }

    /// Starts or stops listening to the browser's events: while a type that hears them is on (history deletions, changes of passwords, search and addresses)
    /// and the sync is active. Called at the top of the loop and before every round, so the listener is there before the first round of a type that was just
    /// turned on: a deletion the user makes while that round runs is heard, not lost.
    async fn watch_chrome(&mut self, active: bool) {
        let (passwords_on, search_on, addresses_on, history_on) = { let o = self.state().options; (o.passwords, o.search, o.addresses, o.history) };
        let watch = active && ((self.passwords_possible() && passwords_on) || (self.search_possible() && search_on) || (self.addresses_possible() && addresses_on) || (self.history_possible() && history_on));
        if watch && self.chrome_events.is_none() {
            let chrome = self.ctl.cdp().sync_channel();
            let events = chrome.events();
            if chrome.enable().await.is_ok() { self.chrome_events = Some(events); }
        } else if !watch && self.chrome_events.take().is_some() {
            let _ = self.ctl.cdp().sync_channel().disable().await;
        }
    }

    /// A deletion the user made in Chrome while history is synced. Staged as clears at once when the replica is loaded (and made safe on disk),
    /// else kept for the next round.
    async fn note_deletion(&mut self, deletion: tabripple_core::sync_cdp::HistoryDeletion) {
        let on = { let state = self.state(); state.options.history && state.phase == Phase::Active };
        if !on || !self.history_possible() { return }
        self.deletions.push(deletion);
        // The kept read of a large first sync may still hold what was just deleted: the next batch reads Chrome again
        self.history_scan = None;
        if self.checkpoint_loaded {
            if let Err(error) = self.stage_deletions().await { tabripple_core::trace::log(format!("sync history: a deletion could not be recorded now ({error:#}); the next round will")); }
        }
    }

    /// Stages the kept deletions as clears, and records them as already in Chrome. A page is named only when Chrome deleted exactly that page
    /// (`prepare_deletions` checks what is left and saves failed checks for the next round).
    async fn stage_deletions(&mut self) -> Result<()> {
        if self.deletions.is_empty() { return Ok(()) }
        let (vault, path, dir) = (self.ctl.vault(), self.replica_path(), self.dir.clone());
        let chrome = self.ctl.cdp().sync_channel();
        let at = now();
        let client = self.client.as_mut().context("device not registered")?;
        let specs = tabripple_sync::history::prepare_deletions(&chrome, &self.deletions, &vault, &dir, client.account_id(), at).await?;
        projection::stage_history_clears(client, &specs, &vault, &dir, &path, at)?;
        self.deletions.clear();
        Ok(())
    }

    /// Whether the bundled extension answers the bookmark calls, as far as it is known (never waits, like `bridge_has`).
    fn bookmarks_possible(&self) -> bool {
        if begin_bookmark_probe(&mut self.state()) { probe_bookmarks(self.app.clone(), self.ctl.clone()); }
        self.state().bookmarks == Ext::Ready
    }

    async fn show_pairing(&mut self) -> Result<()> {
        let code = self.client()?.create_pairing().await?;
        let qr = view::qr(&code.payload())?;
        let until = Instant::now() + Duration::from_secs(600);
        self.qr = Some((code, until));
        self.state().notice = "";
        self.state().qr = Some(qr);
        Ok(())
    }

    async fn activated(&mut self) -> Result<()> {
        clipboard::post(clipboard::Action::Clear(None));
        {
            let mut state = self.state();
            state.phase = Phase::Active;
            state.recovery = None;
            state.confirm_recovery = false;
            state.qr = None;
            state.notice = view::ACTIVATED;
        }
        self.qr = None;
        self.sync_once().await
    }

    async fn sync_local(&mut self) -> Result<()> {
        if self.state().phase != Phase::Active || self.ctl.is_shutting_down() { return Ok(()) }
        self.sync_once().await
    }

    async fn sync_once(&mut self) -> Result<()> {
        let path = self.replica_path();
        let vault = self.ctl.vault();
        ensure!(vault.persistent() && !vault.writes_held(), "sync vault is locked");
        if !self.checkpoint_loaded {
            self.load_current_options()?;
            self.client()?.load_checkpoint(&vault, &path)?;
            self.checkpoint_loaded = true;
        }
        let mut opts = self.state().options;
        let withdrawal = if opts.tabs { None } else { Some(self.client()?.disable_sessions(&vault, &path)?) };
        // A saved "on" does nothing while the browser has no bridge (the toggle shows off and disabled, and no round reads or writes it).
        let (passwords_ok, search_ok, addresses_ok) = (self.passwords_possible(), self.search_possible(), self.addresses_possible());
        let passwords_paused = opts.passwords && !passwords_ok;
        opts.passwords = opts.passwords && passwords_ok;
        opts.search = opts.search && search_ok;
        opts.addresses = opts.addresses && addresses_ok;
        // Asked in the background whether the type is on or not (`bookmarks_possible` never waits), like the bridge above.
        let bookmarks_ok = self.bookmarks_possible();
        opts.bookmarks = opts.bookmarks && bookmarks_ok;
        opts.history = opts.history && self.history_possible();
        self.history_more = false;
        // The listener is there before the round: a deletion the user makes while a first round runs is heard, not lost.
        let listening = self.client.as_ref().is_some_and(Client::is_active) && self.state().phase == Phase::Active;
        self.watch_chrome(listening).await;
        // The agent's tabs are marked in any window only while history is synced: their visits never reach the phones.
        self.ctl.set_agent_tab_marks(opts.history);
        if opts.history { self.stage_deletions().await?; } else { self.deletions.clear(); }
        self.ctl.set_archive_sync_enabled(self.client.as_ref().is_some_and(Client::is_active) && opts.archive);
        let snapshot = (opts.tabs && !self.ctl.is_shutting_down()).then(|| self.ctl.sync_session_snapshot());
        let ctl = self.ctl.clone();
        let dir = self.dir.clone();
        // The fields are borrowed one by one (not through `client()`): the history round also needs the browser's events and its kept read of Chrome.
        let client = self.client.as_mut().context("device not registered")?;
        // Before anything that can fail: note which bookmarks are gone and when this Mac first saw them gone (a round that cannot reach the server
        // still does), so a deletion is dated by the read that showed it and never by the round that finally gets through.
        if opts.bookmarks { let _ = projection::observe_bookmarks(client, &ctl, &vault, &dir, now()).await; }
        let types: Vec<_> = [(opts.tabs, "session"), (opts.settings, "siteList"), (opts.archive, "archive"), (opts.passwords, "password"), (opts.search, "setting"), (opts.addresses, "address"), (opts.bookmarks, "bookmark"), (opts.history, "history"), (opts.history, "historyClear")]
            .into_iter().filter_map(|(enabled, kind)| enabled.then_some(kind)).collect();
        let generation = match client.fetch_browser_types(&types, passwords_paused).await {
            Ok(generation) => generation,
            Err(error) => {
                // Keep the edit date even offline, before another device can delete the login.
                if opts.passwords { let _ = projection::observe_passwords(client, &ctl.cdp().sync_channel(), &vault, &dir, now()).await; }
                return Err(error);
            }
        };
        if let Some(base) = withdrawal {
            if let Err(error) = client.withdraw_session(generation, base).await {
                self.state().failed_types = vec!["tabs"];
                return Err(error);
            }
        }
        let now = now();
        let sites = opts.settings.then(|| ctl.prefs());
        if let Some(sites) = &sites { projection::stage_sites(client, sites, &vault, &dir)?; }
        let archive_deletions = if opts.archive { projection::stage_archive(client, &ctl, now as u64)? } else { Default::default() };
        // A failure here must not hold back the other types: keep it and report it after they were sent.
        let passwords = if opts.passwords { Some(projection::sync_passwords(client, &ctl.cdp().sync_channel(), &vault, &dir, &path, now).await) } else { None };
        let search = if opts.search { Some(projection::sync_search(client, &ctl.cdp().sync_channel(), &vault, &dir, &path).await) } else { None };
        let addresses = if opts.addresses { Some(projection::sync_addresses(client, &ctl.cdp().sync_channel(), &vault, &dir, &path, now).await) } else { None };
        let bookmarks = if opts.bookmarks { Some(projection::sync_bookmarks(client, &ctl, &vault, &dir, &path, now).await) } else { None };
        let history = if opts.history {
            let agent = projection::agent_windows_cached(&mut self.agent_windows, &dir, &vault);
            let chrome = projection::LiveChrome::new(ctl.cdp().sync_channel(), &mut self.chrome_events, &mut self.deletions);
            let batch = projection::sync_history(client, &chrome, &vault, &dir, &path, now, &mut self.history_scan, &agent).await;
            self.events_heard |= chrome.other_heard();
            if batch.is_err() { self.history_scan = None; }
            Some(batch)
        } else { self.history_scan = None; None };
        if let Some(snapshot) = snapshot {
            let device = client.device_id();
            let record = session::build(&snapshot, &session::Activity::default(), device, client.device_name(), now, &format!("{now:015}-00000-{device}"))?;
            client.stage_if_changed(record)?;
            client.checkpoint(&vault, &path)?;
            client.flush().await?;
        }
        client.checkpoint(&vault, &path)?;
        client.flush_data(tabripple_sync::data::DataKinds { sites: opts.settings, archive: opts.archive, passwords: opts.passwords, search: opts.search, addresses: opts.addresses, bookmarks: opts.bookmarks, history: opts.history }).await?;
        client.checkpoint(&vault, &path)?;
        ctl.acknowledge_archive_deletions(&archive_deletions)?;
        if let Some(sites) = &sites { projection::apply_sites(client, &ctl, sites, &vault, &dir)?; }
        let remote_archive = if opts.archive { projection::remote_archive(client, now as u64) } else { Default::default() };
        let sessions = if opts.tabs { client.replica().sessions().filter_map(|(_, rec)| serde_json::from_value::<Session>(rec.clone()).ok()).filter(|s| s.device != client.device_id() && s.updated_at >= now - MAX_SESSION_AGE).collect() } else { vec![] };
        let devices = client.devices().await?.devices.into_iter().filter(|d| d.current || d.status == "active" || d.status == "replaced").map(|d| {
            let label = client.member_name(&d.id).unwrap_or_else(|| d.platform.clone().unwrap_or_else(|| d.id.clone()));
            (d, label)
        }).collect();
        let reset_at = client.pending_reset().map(|p| p.execute_at);
        let more = matches!(&history, Some(Ok(batch)) if batch.more);
        let mut state = self.state();
        state.phase = Phase::Active;
        state.sessions = sessions;
        state.remote_archive = remote_archive;
        state.devices = devices;
        state.reset_at = reset_at;
        state.finish_round(now, more, [
            ("password", passwords.and_then(Result::err)),
            ("search", search.and_then(Result::err)),
            ("address", addresses.and_then(Result::err)),
            ("bookmark", bookmarks.and_then(Result::err)),
            ("history", history.and_then(Result::err)),
        ])?;
        drop(state);
        self.history_more = more;
        Ok(())
    }

    async fn open(&mut self, device: &str, version: &str, window: usize, tab: Option<usize>, shown: Option<&view::ShownTab>) -> Result<()> {
        let window = {
            let state = self.state();
            let source = state.sessions.iter().find(|s| s.device == device).context("remote device not found")?;
            view::remote_window(source, version, window, tab, shown).context("remote window or tab not found")?
        };
        self.ctl.open_synced_window(window).await?;
        Ok(())
    }

    fn report(&self, error: anyhow::Error, message: &'static str) {
        let mut state = self.state();
        if let Some(reason) = error.downcast_ref::<RejoinRequired>() {
            let removed = *reason == RejoinRequired::Removed;
            state.phase = if removed { Phase::Removed } else { Phase::Expired };
            self.ctl.set_archive_sync_enabled(false);
            state.notice = if removed { "" } else { view::EXPIRED };
            state.keys_expire_at = self.client.as_ref().and_then(Client::key_expiry);
            state.reauth = None;
            state.reset_at = None;
            state.recovery = None;
            state.qr = None;
            state.scanned = None;
            state.sessions.clear();
            state.remote_archive.clear();
            state.devices.clear();
        } else if error.is::<ReauthAccountRefused>() {
            state.notice = view::REAUTH_ACCOUNT;
        } else if !message.is_empty() {
            state.notice = message;
        }
        // URLs, tokens and user data can appear in lower-level errors.
        tabripple_core::trace::log("desktop sync operation did not complete");
    }
}

mod clipboard {
    use cef::*;
    use objc2::{class, msg_send, rc::Retained, runtime::{AnyObject, Bool}};
    use objc2_foundation::NSString;
    use std::{cell::RefCell, sync::{Arc, Mutex}};

    #[derive(Clone)]
    pub struct Ticket {
        pub session: String,
        live: Arc<Mutex<bool>>,
    }

    impl Ticket {
        pub fn new(session: &str) -> Self { Self { session: session.into(), live: Arc::new(Mutex::new(true)) } }
        pub fn cancel(&self) { *self.live.lock().unwrap() = false; }
        pub fn is_live(&self) -> bool { *self.live.lock().unwrap() }
        pub fn write_if_live(&self, write: impl FnOnce()) {
            let live = self.live.lock().unwrap();
            if *live { write(); }
        }
    }

    #[derive(Clone)]
    pub enum Action { Copy(Ticket, String), Clear(Option<String>) }
    thread_local! { static COPIED: RefCell<Option<(String, String)>> = const { RefCell::new(None) }; }

    wrap_task! {
        struct PasteboardTask { action: Action }
        impl Task {
            fn execute(&self) {
                let kind = NSString::from_str("public.utf8-plain-text");
                // SAFETY: the task runs on CEF's macOS UI thread.
                unsafe {
                    let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
                    let Some(pb) = pb.as_ref() else { return };
                    COPIED.with_borrow_mut(|copied| match &self.action {
                        Action::Copy(ticket, key) => ticket.write_if_live(|| {
                            let _: isize = msg_send![pb, clearContents];
                            let text = NSString::from_str(key);
                            let ok: Bool = msg_send![pb, setString: &*text, forType: &*kind];
                            *copied = ok.as_bool().then(|| (ticket.session.clone(), key.clone()));
                        }),
                        Action::Clear(session) => {
                            if copied.as_ref().is_none_or(|(owner, _)| session.as_ref().is_some_and(|s| s != owner)) { return }
                            let (_, key) = copied.take().unwrap();
                            let text: Option<Retained<NSString>> = msg_send![pb, stringForType: &*kind];
                            if text.is_some_and(|text| *text == *NSString::from_str(&key)) {
                                let _: isize = msg_send![pb, clearContents];
                            }
                        }
                    });
                }
            }
        }
    }

    pub fn post(action: Action) {
        if post_task(ThreadId::UI, Some(&mut PasteboardTask::new(action))) == 0 {
            tabripple_core::trace::log("sync could not schedule a recovery key clipboard operation");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_settings_drops_a_copy_already_queued_for_the_pasteboard() {
        let ticket = clipboard::Ticket::new("settings-tab");
        let queued = ticket.clone();
        ticket.cancel();
        queued.write_if_live(|| panic!("closed settings copied a recovery key"));
    }

    #[test]
    fn turning_a_chrome_backed_type_off_forgets_its_shadow_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("sync-shadow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = [projection::PASSWORDS_FILE, projection::SEARCH_FILE, projection::ADDRESSES_FILE, projection::BOOKMARKS_FILE, tabripple_sync::history::SHADOW_FILE, projection::SITES_FILE];
        for file in files { std::fs::write(dir.join(file), b"sealed").unwrap(); }
        let present = |file: &str| dir.join(file).exists();
        forget_type_shadow(&dir, "address").unwrap();
        assert!(!present(projection::ADDRESSES_FILE) && [projection::PASSWORDS_FILE, projection::SEARCH_FILE, projection::BOOKMARKS_FILE, projection::SITES_FILE].into_iter().all(present),
            "turning addresses off forgets the address shadow: turned on again, a profile deleted meanwhile is not read as deleted now");
        for toggle in ["password", "search", "bookmark", "history", "tabs", "settings", "archive"] { forget_type_shadow(&dir, toggle).unwrap(); }
        assert!(files.iter().filter(|f| **f != projection::SITES_FILE).all(|f| !present(f)), "every Chrome-backed type forgets its own");
        assert!(present(projection::SITES_FILE), "the types without such a shadow leave the files alone");
        forget_type_shadow(&dir, "password").unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_round_shows_failed_types_without_advancing_last_success() {
        let mut state = State { phase: Phase::Active, last_sync: Some(10), bridge: Domain::Ready(tabripple_core::sync_cdp::REVISION_ADDRESS), ..Default::default() };
        state.options.passwords = true;
        state.options.addresses = true;
        let partial = state.finish_round(20, false, [
            ("password", Some(anyhow::anyhow!("synthetic password error"))),
            ("address", Some(anyhow::anyhow!("synthetic address error"))),
            ("history", None),
        ]);
        assert!(partial.is_err());
        state.notice = view::SYNC_FAILED;
        let card = view::card(&state);
        let rows = card["rows"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["kind"] == "sync-time" && row["at"] == 10));
        for kind in ["password", "address"] {
            assert!(rows.iter().any(|row| row["name"] == kind && row["desc"] == view::SYNC_FAILED));
        }
        assert!(!card.to_string().contains("synthetic"));
        state.finish_round(30, true, []).unwrap();
        assert_eq!(state.last_sync, Some(10));
        state.finish_round(40, false, []).unwrap();
        assert!(state.failed_types.is_empty());
        assert_eq!(state.last_sync, Some(40));
    }

    #[test]
    fn sensitive_options_require_the_same_account() -> Result<()> {
        use tabripple_core::vault::{Loaded, Vault};
        use tabripple_sync::history::{HistoryShadow, OffSpan, SHADOW_FILE};
        let dir = std::env::temp_dir().join(format!("sync-consent-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let vault = Vault::ephemeral();
        let opts = Options { passwords: true, addresses: true, history: true, tabs: false, ..Default::default() };
        let saved = serde_json::to_vec(&SavedOptions { account: Some("A".into()), options: opts })?;
        let read = |bytes: &[u8], account: &str, at| serde_json::from_slice::<SavedOptions>(bytes)?.for_account(account, &vault, &dir, at);
        let password = dir.join(projection::PASSWORDS_FILE);
        let history = dir.join(SHADOW_FILE);
        let legacy = serde_json::to_vec(&opts)?;
        for (bytes, account, same) in [(&saved, "A", true), (&saved, "B", false), (&legacy, "A", false)] {
            std::fs::write(&password, b"sealed")?;
            let label = format!("{SHADOW_FILE}/{account}");
            let joined = HistoryShadow { merged: true, ..Default::default() };
            assert!(vault.write(&history, &label, &serde_json::to_vec(&joined)?)?);
            let loaded = read(bytes, account, 7)?;
            read(bytes, account, 9)?; // startup and the first round both read options
            let Loaded::Opened(raw) = vault.read(&history, &label) else { bail!("missing history shadow") };
            let kept: HistoryShadow = serde_json::from_slice(&raw)?;
            assert_eq!((loaded.passwords, loaded.addresses, loaded.history, loaded.tabs), (same, same, same, false));
            assert_eq!(password.exists(), same);
            assert!(kept.merged && if same { kept.off.is_empty() } else { kept.off == [OffSpan { from: 7, to: None }] });
        }
        // A's history survived sign-out. Without a saved owner it must stay untouched.
        let sealed = std::fs::read(&history)?;
        assert!(read(&legacy, "B", 10).is_err());
        assert_eq!(std::fs::read(&history)?, sealed);
        assert!(!read(&saved, "B", 10)?.history);
        assert!(!history.exists());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn options_saved_before_password_sync_existed_keep_it_off() {
        let old: Options = serde_json::from_str(r#"{"tabs":true,"settings":false,"archive":true}"#).unwrap();
        assert!(old.tabs && !old.settings && old.archive && !old.passwords);
        assert!(!Options::default().passwords, "moving Chrome's saved passwords needs the user's choice");
        assert!(!old.history && !Options::default().history, "an options file from before history sync reads as off");
    }

    fn app_for_tests() -> (Arc<DesktopSync>, mpsc::Receiver<Command>) {
        let (tx, rx) = mpsc::channel(8);
        (Arc::new(DesktopSync { state: Mutex::new(State::default()), login: Mutex::new(None), copy: Mutex::new(None), tx }), rx)
    }

    fn worker_for_tests(ctl: Controller, app: Arc<DesktopSync>, dir: PathBuf) -> Worker {
        Worker {
            app, ctl, dir, store: Arc::new(tabripple_sync::store::MemoryStore::default()), endpoint: Endpoint::new(ORIGIN).unwrap(), client: None, checkpoint_loaded: false,
            deletions: Vec::new(), chrome_events: None, history_scan: None, history_more: false, agent_windows: None, events_heard: false, options_loaded: false,
            recovery: None, qr: None, scanned: None, retry: None,
        }
    }

    async fn controller_for_tests(browser_setup: impl FnOnce(&tabripple_core::fakebrowser::FakeBrowser)) -> (tabripple_core::fakebrowser::FakeBrowser, Controller, PathBuf) {
        use tabripple_core::{fakebrowser::FakeBrowser, page_server::{FETCH_BASE, FetchServer}};
        let (browser, link) = FakeBrowser::new();
        browser_setup(&browser);
        let dir = std::env::temp_dir().join(format!("sync-app-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = tabripple_core::Settings { data_dir: dir.clone(), auto: false, ..Default::default() };
        let ctl = Controller::start(link, settings, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        (browser, ctl, dir)
    }

    /// The browser's events are listened to as soon as history is on and the bridge is known (`sync_once` asks before the first round), and the
    /// deletions a round takes are the ones heard, with the other types' changes left to wake the engine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_listener_is_there_before_the_first_round_and_a_round_takes_the_deletions_it_heard() {
        use tabripple_core::{fakebrowser::Reply, sync_cdp::{REVISION_HISTORY, SyncEvent}};
        use tabripple_sync::history::HistoryChrome;
        let (browser, ctl, dir) = controller_for_tests(|b| b.set_hook(|r| (r.method == "TabRippleSync.enable").then(|| Reply::Ok(json!({ "revision": REVISION_HISTORY }))))).await;
        let (app, _rx) = app_for_tests();
        {
            let mut state = app.state.lock().unwrap();
            state.options.history = true;
            state.bridge = Domain::Ready(REVISION_HISTORY);
            state.phase = Phase::Active;
        }
        let mut worker = worker_for_tests(ctl.clone(), app.clone(), dir.clone());
        assert!(worker.chrome_events.is_none());
        worker.watch_chrome(true).await;
        assert!(worker.chrome_events.is_some() && browser.calls("TabRippleSync.enable").len() == 1, "listening before any round");
        worker.watch_chrome(true).await;
        assert_eq!(browser.calls("TabRippleSync.enable").len(), 1, "once");
        // A deletion and a change of passwords are heard while a round runs; the round takes the deletion (before its next write), the other wakes the engine.
        let user = json!({"allHistory": false, "expired": false, "begin": 1.0, "end": 2.0, "restricted": false, "restrictUrls": [], "urls": [], "at": 5.0, "requested": true});
        browser.emit(None, "TabRippleSync.historyDeleted", user);
        browser.emit(None, "TabRippleSync.loginsChanged", json!({"changes": []}));
        worker.deletions.push(tabripple_core::sync_cdp::HistoryDeletion { all_history: true, expired: false, begin: 0.0, end: 0.0, restricted: false, restrict_urls: vec![], urls: vec![], at: 9.0, echo: false, rangeless: false, requested: false });
        let mut heard = Vec::new();
        for _ in 0..100 {
            let live = projection::LiveChrome::new(ctl.cdp().sync_channel(), &mut worker.chrome_events, &mut worker.deletions);
            heard.extend(live.heard_deletions());
            if live.other_heard() { break }
            drop(live);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(heard.iter().map(|d| (d.at as i64, d.requested)).collect::<Vec<_>>(), vec![(9, false), (5, true)], "the kept one and the heard one, in that order");
        assert!(worker.deletions.is_empty());
        // Turned off, the listener goes.
        app.state.lock().unwrap().options.history = false;
        worker.watch_chrome(true).await;
        assert!(worker.chrome_events.is_none() && browser.calls("TabRippleSync.disable").len() == 1);
        let _ = SyncEvent::AddressesChanged;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Mac that joined keeps what its last round left when history is turned off (and a new Mac has nothing to keep).
    #[cfg(feature = "test-switches")]
    #[test]
    fn turning_history_off_keeps_the_shadow_and_notes_when() {
        use tabripple_sync::history::{HistoryShadow, SHADOW_FILE};
        let dir = std::env::temp_dir().join(format!("sync-pause-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (client, vault) = (Client::detached().unwrap(), tabripple_core::vault::Vault::ephemeral());
        let label = format!("{SHADOW_FILE}/{}", client.account_id());
        let read = || match vault.read(&dir.join(SHADOW_FILE), &label) { tabripple_core::vault::Loaded::Opened(raw) => Some(serde_json::from_slice::<HistoryShadow>(&raw).unwrap()), _ => None };
        projection::pause_history(&client, &vault, &dir, 5).unwrap();
        assert!(read().is_none(), "a Mac that never ran has no shadow to keep");
        let joined = HistoryShadow { merged: true, applied: ["hc.a".to_owned()].into(), ..Default::default() };
        assert!(vault.write(&dir.join(SHADOW_FILE), &label, &serde_json::to_vec(&joined).unwrap()).unwrap());
        projection::pause_history(&client, &vault, &dir, 7).unwrap();
        projection::pause_history(&client, &vault, &dir, 9).unwrap();
        let kept = read().unwrap();
        assert!(kept.merged && kept.applied.contains("hc.a") && kept.off == vec![tabripple_sync::history::OffSpan { from: 7, to: None }]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A large first sync started by the toggle (or a flush) goes on after its first batch: the worker brings its next round forward, and only once.
    #[tokio::test(start_paused = true)]
    async fn a_history_batch_with_more_to_do_brings_the_next_round_forward_whichever_path_ran_it() {
        let now = WorkerTime::now();
        let periodic = now + Duration::from_secs(300);
        let mut more = true;
        assert_eq!(after_history_batch(periodic, &mut more, now), now + Duration::from_millis(50));
        assert!(!more, "taken: the next round is not brought forward again");
        assert_eq!(after_history_batch(periodic, &mut more, now), periodic);
        let mut more = true;
        assert_eq!(after_history_batch(now, &mut more, now), now, "a round that is due sooner stays");
    }

    /// Where the agent worked comes out of its action log by run of activity, with a margin, and decides which visits stay home.
    #[test]
    fn the_agents_action_log_tells_which_visits_of_which_site_were_the_agents() {
        use tabripple_agent::actionlog::ActionLog;
        let dir = std::env::temp_dir().join(format!("sync-agentlog-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault = tabripple_core::vault::Vault::default();
        let log = ActionLog::new(dir.join("agent.log"), vault.clone());
        log.record("tabs.open", &json!({"url": "https://news.agent.example/a"}), "ok", 1, json!({"ws": "w"}));
        log.record("page.click", &json!({"ref": "e1"}), "ok", 1, json!({"ws": "w"}));
        let windows = projection::agent_windows(&dir, &vault);
        let now = tabripple_core::util::now_ms() as i64;
        let page = |url: &str, ms: i64| tabripple_core::sync_cdp::VisitedPage { url: url.into(), title: "t".into(), times: vec![ms as f64] };
        let pages = [page("https://agent.example/x", now + 60_000), page("https://agent.example/y", now + 3 * 3_600_000), page("https://mine.example/", now + 60_000), page("https://agent.example/old", now - 3 * 3_600_000)];
        let local = tabripple_sync::history::local_pages(&pages, 0, &windows);
        let kept: Vec<&str> = local.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(kept, vec!["https://agent.example/old", "https://agent.example/y", "https://mine.example/"], "the site's visits inside the run (and its margin) are out, an hour away or another site are not: {kept:?}");
        // Without a log nothing is excluded, and reading it removes nothing.
        let none = projection::agent_windows(&dir.join("nowhere"), &vault);
        assert!(none.is_empty());
        assert!(dir.join("agent.log").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn asking_the_browser_about_the_bridge_never_holds_up_the_worker() {
        use tabripple_core::{cdp::Cdp, fakebrowser::{FakeBrowser, Reply}};
        let (browser, link) = FakeBrowser::new();
        // The browser does not answer `enable` until the test lets it (a browser that is still starting).
        browser.set_hook(|r| (r.method == "TabRippleSync.enable").then_some(Reply::Pending));
        let chrome = Cdp::start(link).sync_channel();
        let (app, mut rx) = app_for_tests();

        // The worker asks: the question goes out and the call returns at once, with the answer still unknown.
        assert!(begin_probe(&mut app.state.lock().unwrap()));
        probe_bridge(app.clone(), chrome);
        tokio::task::yield_now().await;
        assert!(app.state.lock().unwrap().bridge == Domain::Unknown && app.state.lock().unwrap().probing);
        // While it is out, the worker's loop asks again and again without starting more questions, and other commands go through.
        for _ in 0..5 { assert!(!begin_probe(&mut app.state.lock().unwrap())); }
        assert!(app.tx.try_send(Command::Action("sync:refresh".into(), String::new(), false)).is_ok());
        assert!(matches!(rx.recv().await, Some(Command::Action(..))), "an unrelated command was not stuck behind the question");
        assert_eq!(browser.calls("TabRippleSync.enable").len(), 1);

        // The answer arrives: it is kept and the worker is woken.
        let id = browser.calls("TabRippleSync.enable")[0].id;
        browser.complete(id, Reply::Ok(json!({ "revision": tabripple_core::sync_cdp::REVISION })));
        assert!(matches!(rx.recv().await, Some(Command::BridgeKnown)));
        let state = app.state.lock().unwrap();
        assert!(state.bridge == Domain::Ready(tabripple_core::sync_cdp::REVISION) && !state.probing);
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_that_got_no_answer_is_asked_again_later_and_a_known_answer_is_never_asked_again() {
        use tabripple_core::{cdp::Cdp, fakebrowser::{FakeBrowser, Reply}};
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| (r.method == "TabRippleSync.enable").then_some(Reply::Err("busy".into())));
        let chrome = Cdp::start(link).sync_channel();
        let (app, mut rx) = app_for_tests();
        assert!(begin_probe(&mut app.state.lock().unwrap()));
        probe_bridge(app.clone(), chrome.clone());
        for _ in 0..5 { tokio::task::yield_now().await; }
        {
            let state = app.state.lock().unwrap();
            assert!(state.bridge == Domain::Unknown && !state.probing, "no answer is not an answer");
        }
        assert!(rx.try_recv().is_err(), "nothing to wake the worker for");
        assert!(!begin_probe(&mut app.state.lock().unwrap()), "not again right away");
        tokio::time::sleep(PROBE_RETRY + Duration::from_millis(1)).await;
        assert!(begin_probe(&mut app.state.lock().unwrap()), "again after a while");

        app.state.lock().unwrap().bridge = Domain::Missing;
        tokio::time::sleep(PROBE_RETRY * 10).await;
        assert!(!begin_probe(&mut app.state.lock().unwrap()), "a browser without the bridge stays without it");
    }

    #[tokio::test(start_paused = true)]
    async fn pin_and_reorder_without_navigation_wake_tab_sync() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tabripple_core::fakebrowser::Reply;

        let edit = Arc::new(AtomicUsize::new(0));
        let (browser, ctl, dir) = controller_for_tests(|browser| {
            browser.add_page("a", "https://a.test/", "A");
            browser.add_page("b", "https://b.test/", "B");
            let edit = edit.clone();
            browser.set_hook(move |r| {
                if r.method != "Target.getTargets" { return None }
                // 주기 작업은 모든 대상(`filter: [{}]`)을 한 번 읽어 페이지와 탭을 함께 쓴다: 그때는 페이지도 함께 답한다
                let all = match r.params.pointer("/filter/0/type").and_then(Value::as_str) {
                    Some("tab") => false,
                    None if r.params.pointer("/filter/0").is_some() => true,
                    _ => return None,
                };
                let edit = edit.load(Ordering::Relaxed);
                let mut infos = vec![
                    json!({"type": "tab", "url": "https://a.test/", "embedderData": {"tabPinned": edit > 0, "tabStripIndex": if edit == 2 { 0 } else { 1 }}}),
                    json!({"type": "tab", "url": "https://b.test/", "embedderData": {"tabPinned": true, "tabStripIndex": if edit == 2 { 1 } else { 0 }}}),
                ];
                if all {
                    for (id, url, title) in [("a", "https://a.test/", "A"), ("b", "https://b.test/", "B")] {
                        infos.push(json!({ "targetId": id, "type": "page", "title": title, "url": url, "attached": false, "canAccessOpener": false, "browserContextId": "DEFAULT" }));
                    }
                }
                Some(Reply::Ok(json!({ "targetInfos": infos })))
            });
        }).await;
        ctl.set_settings(tabripple_core::Settings { restore_session: true, ..ctl.settings() });
        let rows = || ctl.sync_session_snapshot().windows.into_iter().flat_map(|w| w.tabs).map(|t| (t.url, t.pinned)).collect::<Vec<_>>();
        let initial = [("https://b.test/".to_string(), true), ("https://a.test/".to_string(), false)];
        // Let the startup poll establish the order and discard startup notifications.
        for _ in 0..30 {
            if rows() == initial { break }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(rows(), initial);
        while tokio::time::timeout(Duration::ZERO, ctl.sync_edits().notified()).await.is_ok() {}

        for (change, expected) in [
            (1, [("https://b.test/", true), ("https://a.test/", true)]),
            (2, [("https://a.test/", true), ("https://b.test/", true)]),
        ] {
            edit.store(change, Ordering::Relaxed);
            let fallback = WorkerTime::now() + Duration::from_secs(300);
            tokio::time::timeout(Duration::from_secs(3), ctl.sync_edits().notified()).await.expect("edit wakes sync after the tab-strip poll");
            tokio::time::sleep(EDIT_DEBOUNCE).await;
            assert!(edit_sync_deadline(fallback, 0) < fallback);
            assert_eq!(rows(), expected.map(|(url, pinned)| (url.to_string(), pinned)));
        }
        assert!(browser.calls("Page.navigate").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn debounced_edit_waits_for_rest_retry_after() {
        let error = tabripple_sync::ApiError {
            status: 429.try_into().unwrap(), code: "rateLimited".into(),
            reason: None, generation: None, retry_after: Some(60),
        }.into();
        let start = WorkerTime::now();
        let retry = start + tabripple_sync::retry_delay(0, &error);
        tokio::time::sleep(EDIT_DEBOUNCE).await;
        let due = edit_sync_deadline(retry, 1);
        assert_eq!(due, retry);
        tokio::time::sleep_until(due).await;
        assert!(WorkerTime::now() >= start + Duration::from_secs(60));
        assert_eq!(edit_sync_deadline(WorkerTime::now() + Duration::from_secs(300), 0), WorkerTime::now());
    }

    #[test]
    fn refused_fresh_login_in_account_deletion_asks_to_sign_in_again_with_the_account() {
        let refusal = |status: u16, reason: Option<&str>| anyhow::Error::from(tabripple_sync::ApiError {
            status: status.try_into().unwrap(), code: "forbidden".into(), reason: reason.map(String::from), generation: None, retry_after: None,
        });
        assert!(refused_fresh_login(refusal(403, Some("freshAuthRequired"))).is::<ReauthAccountRefused>());
        assert!(!refused_fresh_login(refusal(403, Some("deviceNotActive"))).is::<ReauthAccountRefused>());
        assert!(!refused_fresh_login(refusal(429, None)).is::<ReauthAccountRefused>());
        assert!(!refused_fresh_login(anyhow::anyhow!("connection refused")).is::<ReauthAccountRefused>());
    }

    #[tokio::test(start_paused = true)]
    async fn only_hello_resets_notification_backoff() {
        let mut retry = SocketRetry::default();
        let closed = anyhow::anyhow!("socket closed before hello");
        for _ in 0..3 { retry.failed(&closed); }
        assert!(retry.next - WorkerTime::now() >= Duration::from_secs(4));
        retry.received(&ServerMessage::Hello { pending_reset: None });
        retry.failed(&closed);
        assert!(retry.next - WorkerTime::now() <= Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn quit_flush_cannot_wait_indefinitely_for_a_busy_worker() {
        let (tx, mut rx) = mpsc::channel(1);
        let app = DesktopSync { state: Mutex::new(State::default()), login: Mutex::new(None), copy: Mutex::new(None), tx };
        let start = WorkerTime::now();
        assert!(app.flush(QUIT_FLUSH).await.unwrap_err().is::<tokio::time::error::Elapsed>());
        let Command::Flush { deadline, done } = rx.try_recv().unwrap() else { panic!("quit did not request a flush") };
        assert_eq!(deadline, start + QUIT_FLUSH);
        assert!(done.is_closed());
    }

    #[test]
    fn reauth_cancel_invalidates_an_already_queued_callback() {
        let (tx, _rx) = mpsc::channel(8);
        let app = DesktopSync {
            state: Mutex::new(State::default()),
            login: Mutex::new(Some(PendingLogin {
                flow: None, // The callback already owns the OAuth flow.
                target: "login-tab".into(),
                expires: Instant::now() + Duration::from_secs(60),
                reauth: Some((Reauth::Delete, "device".into())),
                cancelled: false,
            })),
            copy: Mutex::new(None),
            tx,
        };
        assert!(app.action("sync:cancel-reauth", vec![], None));
        assert!(take_login(&mut app.login.lock().unwrap(), "login-tab").is_none());
    }
}

/// A fresh re-login for account deletion or data reset that the server refused: the identity is not linked to this
/// account or the proof is stale. Only these flows turn it into the re-login notice.
#[derive(Debug)]
struct ReauthAccountRefused;
impl std::fmt::Display for ReauthAccountRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("fresh login refused") }
}
impl std::error::Error for ReauthAccountRefused {}

fn refused_fresh_login(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<tabripple_sync::ApiError>() {
        Some(api) if api.status.as_u16() == 403 && api.reason.as_deref() == Some("freshAuthRequired") => ReauthAccountRefused.into(),
        _ => error,
    }
}

fn now() -> i64 { tabripple_core::util::now_ms() as i64 }

/// A type turned off forgets the shadow its last round left (the types that move Chrome's own data have one), so that turned on again it is merged
/// as in a first sync.
fn forget_type_shadow(dir: &Path, toggle: &str) -> Result<()> {
    match projection::shadow_file(toggle) { Some(file) => forget_file(&dir.join(file)), None => Ok(()) }
}

/// Removes a projection file; one that is not there is as good.
fn forget_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn device_name() -> String {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
        let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..len]);
        if !name.is_empty() { return name.chars().take(64).collect(); }
    }
    "Mac".to_owned()
}
