//! Test bundles only (`--test-switches`): a window-free run of the `TabRippleSync` CDP domain (Chromium patch 0004) over the app's own
//! `--remote-debugging-pipe`, for the desktop sync spikes S1 and S2 (`docs/sync-spikes-2026-12.md`). With `TABRIPPLE_SYNC_SPIKE=<scenario>`
//! the app opens no browser window and starts no controller: it only initializes CEF, runs the scenario on its own pipe client, writes one
//! JSON line per step to `TABRIPPLE_SYNC_SPIKE_OUT`, then ends the message loop.
//!
//! Step lines carry names, booleans and counts only, never usernames, passwords or notes. Every credential the scenarios use is fake.
use crate::pipe::Ends;
use cef::*;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tabripple_core::cdp::{Cdp, SyncCdp};
use tabripple_core::sync_cdp::{AddressField, Login, LoginKey, RowDigest, SyncEvent, SyncEvents};
use tabripple_sync::password::row_digest;
use tabripple_core::transport::{connect_ws, pipe_link};

const HOST: &str = "https://s2-spike.example";

/// A spike drives the real password store and history of the profile folder the app runs on, and S3 deletes all of that profile's history.
/// So it runs only in a folder made for it: one named on purpose (`TABRIPPLE_DATA_DIR`), under a temp or scratch location, never the
/// installed app's own data folder (or one holding it or inside it), and made by the runner itself (`claim_scratch_folder`).
/// This checks the location: `None` means the folder may be used; otherwise why not.
fn scratch_profile_problem(dir: &Path, named: bool, scratch_roots: &[PathBuf], installed: &Path) -> Option<&'static str> {
    if !named { return Some("no TABRIPPLE_DATA_DIR: a spike never runs on the default profile") }
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) { return Some("the data folder must be an absolute path without \"..\"") }
    let dir = resolve(dir);
    let installed = resolve(installed);
    if dir.starts_with(&installed) || installed.starts_with(&dir) { return Some("that is the installed app's data folder (or holds it)") }
    if !scratch_roots.iter().any(|root| dir.starts_with(resolve(root)) && dir != resolve(root)) { return Some("the data folder must be a new folder inside a temp or scratch location") }
    None
}

/// The path with symbolic links resolved as far as it exists (a folder not made yet resolves its nearest existing parent).
fn resolve(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut at = path.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&at) { return tail.iter().rev().fold(real, |acc, part| acc.join(part)) }
        match (at.file_name().map(|name| name.to_owned()), at.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => { tail.push(name); at = parent; }
            _ => return path.to_path_buf(),
        }
    }
}

/// Written into a folder by the runner that made it. A folder without it was made by someone else, whatever it holds.
const MARKER: &str = ".tabripple-sync-spike";
const MARKER_TEXT: &str = "made by the TabRipple sync spike runner (sync_spike.rs); a spike may delete everything in this profile's history\n";

/// A spike runs only in a folder the runner made itself, so it can never be a profile that already held someone's data: the folder is absent
/// before the first run, the runner creates it and writes the marker file, and a later run in the same folder (a restart check, a second
/// pass over one profile) finds that marker. A folder that exists without the marker (empty or not), a file, or a link in its place is refused.
fn claim_scratch_folder(dir: &Path) -> Result<(), String> {
    use std::io::ErrorKind;
    let marker = dir.join(MARKER);
    match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() { std::fs::create_dir_all(parent).map_err(|e| format!("cannot create the folder's parent: {e}"))?; }
            // `create_dir` fails if something appeared in the meantime, and `create_new` never writes over an existing file.
            std::fs::create_dir(dir).map_err(|e| format!("cannot create the folder: {e}"))?;
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&marker).map_err(|e| format!("cannot write the marker file: {e}"))?;
            file.write_all(MARKER_TEXT.as_bytes()).map_err(|e| format!("cannot write the marker file: {e}"))
        }
        Ok(meta) if meta.is_dir() => match std::fs::read_to_string(&marker) {
            Ok(text) if text == MARKER_TEXT => Ok(()),
            _ => Err("the folder exists but the runner did not make it (no marker file); name a folder that does not exist yet".into()),
        },
        Ok(_) => Err("the data folder path is a file or a link, not a folder the runner can make".into()),
        Err(error) => Err(format!("cannot look at the data folder: {error}")),
    }
}

/// Whether a step that deletes history may run: only in a folder the runner made (its marker is there) and only when the profile had no
/// history of its own before the scenario added any (`history_before`: how many entries a search found; `None` when it could not be asked).
fn history_deletes_allowed(dir: Option<&Path>, history_before: Option<u64>) -> Result<(), String> {
    let made_here = dir.is_some_and(|dir| std::fs::read_to_string(dir.join(MARKER)).is_ok_and(|text| text == MARKER_TEXT));
    if !made_here { return Err("the profile folder has no marker from the runner".into()) }
    match history_before {
        Some(0) => Ok(()),
        Some(n) => Err(format!("the profile already has {n} history entries that are not the spike's")),
        None => Err("could not tell whether the profile has history of its own".into()),
    }
}

/// Called before CEF starts: a spike on any other folder ends the process without touching it. A new folder is made here, with its marker.
pub fn require_scratch_profile(dir: &Path) -> Result<(), String> {
    let installed = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support/TabRipple Desktop")).unwrap_or_default();
    let roots = [PathBuf::from("/tmp"), PathBuf::from("/private/tmp"), PathBuf::from("/private/var/folders"), std::env::temp_dir()];
    match scratch_profile_problem(dir, crate::testenv::data_dir_override().is_some(), &roots, &installed) {
        None => claim_scratch_folder(dir).map_err(|why| format!("{why} (data folder {})", dir.display())),
        Some(why) => Err(format!("{why} (data folder {})", dir.display())),
    }
}

struct Report {
    out: std::fs::File,
    failed: u32,
}

impl Report {
    fn step(&mut self, name: &str, ok: bool, detail: impl Into<Value>) {
        if !ok {
            self.failed += 1;
        }
        let line = json!({ "step": name, "ok": ok, "detail": detail.into() });
        let _ = writeln!(self.out, "{line}");
        let _ = self.out.flush();
    }
}

pub fn start(ends: Ends, scenario: String, out: PathBuf) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
        runtime.block_on(async move {
            let Ok(file) = std::fs::File::create(&out) else { return };
            let mut report = Report { out: file, failed: 0 };
            let cdp = Cdp::start(pipe_link(ends.reader, ends.writer));
            match scenario.as_str() {
                "s1" => s1(&cdp, &mut report).await,
                "idle" => tokio::time::sleep(Duration::from_secs(90)).await,
                "s2" => s2(&cdp.sync_channel(), &mut report).await,
                "s4" => s4(&cdp, &mut report).await,
                "s4-roots" => s4_roots(&cdp, &mut report).await,
                "s4-engine" => s4_engine(&cdp, &mut report, out.parent().map(PathBuf::from).unwrap_or_default()).await,
                "s3" => s3(&cdp, &mut report).await,
                "s3-visits" => s3_visits(&cdp, &mut report).await,
                "s3-engine" => s3_engine(&cdp, &mut report, out.parent().map(PathBuf::from).unwrap_or_default()).await,
                "s2-engine" => engine(&cdp.sync_channel(), &mut report, out.parent().map(PathBuf::from).unwrap_or_default()).await,
                "s5" => s5(&cdp.sync_channel(), &mut report).await,
                "s5-engine" => s5_engine(&cdp.sync_channel(), &mut report, out.parent().map(PathBuf::from).unwrap_or_default()).await,
                "s6" => s6(&cdp.sync_channel(), &mut report).await,
                "s6-engine" => s6_engine(&cdp.sync_channel(), &mut report, out.parent().map(PathBuf::from).unwrap_or_default()).await,
                "s6-persist-add" => s6_persist(&cdp.sync_channel(), &mut report, true).await,
                "s6-persist-check" => s6_persist(&cdp.sync_channel(), &mut report, false).await,
                "s5-persist-set" => s5_persist(&cdp.sync_channel(), &mut report, true).await,
                "s5-persist-check" => s5_persist(&cdp.sync_channel(), &mut report, false).await,
                "s2-persist-add" => persist(&cdp.sync_channel(), &mut report, true).await,
                "s2-persist-check" => persist(&cdp.sync_channel(), &mut report, false).await,
                other => report.step("scenario", false, format!("unknown scenario {other}")),
            }
            let failed = report.failed;
            report.step("done", failed == 0, json!({ "failed": failed }));
        });
        quit_later();
    });
}

fn http_get(port: u16, path: &str) -> Option<String> {
    use std::io::Read;
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
    // The server keeps the connection open after a Content-Length reply, so stop reading at that length.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        raw.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()));
            if n == 0 || length.is_some_and(|len| body.len() >= len) {
                return Some(body.to_owned());
            }
        } else if n == 0 {
            return None;
        }
    }
}

async fn ws_call(link: &mut tabripple_core::transport::Link, id: u64, method: &str) -> Option<Value> {
    link.transport.send(json!({ "id": id, "method": method, "params": {} }).to_string()).ok()?;
    let wait = async {
        while let Some(text) = link.incoming.recv().await {
            let value: Value = serde_json::from_str(&text).ok()?;
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return Some(value);
            }
        }
        None
    };
    tokio::time::timeout(Duration::from_secs(10), wait).await.ok().flatten()
}

/// S1: the pipe client reaches the domain; a DevTools-style websocket client (browser target, same process) does not.
async fn s1(cdp: &Cdp, report: &mut Report) {
    let sync = cdp.sync_channel();
    match sync.login_count().await {
        Ok(count) => report.step("pipe-client getLogins count", true, json!({ "count": count })),
        Err(error) => report.step("pipe-client getLogins count", false, error.to_string()),
    }
    let general = cdp.browser("TabRippleSync.getLogins", json!({})).await;
    report.step("general Rust client is refused before the pipe", matches!(general, Err(tabripple_core::error::Error::Protocol { code: -32601, .. })), "");
    let Some(port) = crate::testenv::test_port() else { return report.step("websocket", false, "no TABRIPPLE_TEST_PORT") };
    let body = http_get(port, "/json/version");
    let version = body.as_deref().and_then(|body| serde_json::from_str::<Value>(body).ok());
    let Some(url) = version.as_ref().and_then(|v| v["webSocketDebuggerUrl"].as_str()).map(str::to_owned) else {
        return report.step("websocket browser endpoint", false, format!("no webSocketDebuggerUrl; reply began {:?}", body.as_deref().map(|b| b.chars().take(80).collect::<String>())));
    };
    let mut link = match connect_ws(&url).await {
        Ok(link) => link,
        Err(error) => return report.step("websocket connect", false, error.to_string()),
    };
    let control = ws_call(&mut link, 1, "Browser.getVersion").await;
    report.step("websocket control call works", control.as_ref().is_some_and(|v| v.get("result").is_some()), "");
    for (id, method) in [(2, "TabRippleSync.getLogins"), (3, "TabRippleSync.enable"), (4, "TabRippleSync.addLogin")] {
        let reply = ws_call(&mut link, id, method).await;
        let code = reply.as_ref().and_then(|v| v["error"]["code"].as_i64());
        report.step(&format!("websocket {method} is refused"), reply.as_ref().is_some_and(|v| v.get("result").is_none()) && code == Some(-32601), json!({ "code": code }));
    }
}

fn login(user: &str, secret: &str) -> Login {
    Login {
        signon_realm: format!("{HOST}/"),
        url: format!("{HOST}/login"),
        scheme: 0,
        username_element: "email".into(),
        username_value: user.into(),
        password_element: "pw".into(),
        password_value: secret.into(),
        date_created: 1_800_000_000_000.0,
        date_last_used: Some(1_800_000_001_000.0),
        date_password_modified: Some(1_800_000_002_000.0),
        action: Some(format!("{HOST}/session")),
        note: Some("fake note".into()),
        blocked_by_user: None,
    }
}

async fn find(sync: &SyncCdp, key: &LoginKey) -> Option<Login> {
    sync.get_logins().await.ok()?.into_iter().find(|l| &l.key() == key)
}

async fn event_seen(events: &mut SyncEvents, wanted: impl Fn(&SyncEvent) -> bool) -> bool {
    let wait = async {
        while let Some(event) = events.next().await {
            if event.as_ref().is_ok_and(&wanted) {
                return true;
            }
        }
        false
    };
    tokio::time::timeout(Duration::from_secs(5), wait).await.unwrap_or(false)
}

/// S2: read, add, modify (password, note, username change), delete through the domain; events; blocked and basic-auth entries.
async fn s2(sync: &SyncCdp, report: &mut Report) {
    let mut events = sync.events();
    report.step("bridge reports the revision this app needs", sync.available().await.ok() == Some(true), "");
    match sync.enable().await {
        Ok(revision) => report.step("enable events", true, json!({ "revision": revision })),
        Err(error) => return report.step("enable events", false, error.to_string()),
    }
    let Ok(before) = sync.get_logins().await else { return report.step("baseline read", false, "") };
    let baseline = before.len();
    report.step("baseline read", true, json!({ "count": baseline }));

    let first = login("alice@example.test", "FAKE-PW-one");
    let key1 = first.key();
    report.step("add", sync.add_login(&first).await.is_ok(), "");
    let stored = find(sync, &key1).await;
    report.step("read back after add", stored.as_ref().is_some_and(|l| l == &first || (l.password_value == first.password_value && l.note == first.note && l.username_value == first.username_value)), "");
    report.step("count after add", sync.login_count().await.ok() == Some(baseline + 1), "");
    report.step("event: loginsChanged add", event_seen(&mut events, |e| matches!(e, SyncEvent::LoginsChanged(c) if c.iter().any(|c| c.kind == "add" && c.key == key1))).await, "");
    report.step("add of an existing key fails", sync.add_login(&first).await.is_err(), "");

    // Password only: same key.
    let mut changed = first.clone();
    changed.password_value = "FAKE-PW-two".into();
    changed.date_password_modified = Some(1_800_000_003_000.0);
    report.step("update password", sync.update_login(&changed, &key1, &row_digest(&first)).await.is_ok(), "");
    let stored = find(sync, &key1).await;
    report.step("password changed in store", stored.as_ref().is_some_and(|l| l.password_value == "FAKE-PW-two" && l.date_created == first.date_created), "");
    report.step("event: loginsChanged update with passwordChanged", event_seen(&mut events, |e| matches!(e, SyncEvent::LoginsChanged(c) if c.iter().any(|c| c.kind == "update" && c.key == key1 && c.password_changed))).await, "");

    // Note only.
    let mut noted = changed.clone();
    noted.note = Some("second fake note".into());
    report.step("update note", sync.update_login(&noted, &key1, &row_digest(&changed)).await.is_ok(), "");
    report.step("note changed, password kept", find(sync, &key1).await.is_some_and(|l| l.note.as_deref() == Some("second fake note") && l.password_value == "FAKE-PW-two"), "");

    // Username change: the primary key changes.
    let mut renamed = noted.clone();
    renamed.username_value = "bob@example.test".into();
    let key2 = renamed.key();
    report.step("update username (key change)", sync.update_login(&renamed, &key1, &row_digest(&noted)).await.is_ok(), "");
    report.step("old key is gone", find(sync, &key1).await.is_none(), "");
    report.step("new key holds the password and note", find(sync, &key2).await.is_some_and(|l| l.password_value == "FAKE-PW-two" && l.note.as_deref() == Some("second fake note")), "");
    report.step("count unchanged by the rename", sync.login_count().await.ok() == Some(baseline + 1), "");
    report.step("event: key-change update is visible", event_seen(&mut events, |e| matches!(e, SyncEvent::LoginsChanged(c) if c.iter().any(|c| c.key == key2))).await, "");

    // Failure cases.
    report.step("update of a missing login fails", sync.update_login(&changed, &key1, &row_digest(&changed)).await.is_err(), "");
    let other = login("carol@example.test", "FAKE-PW-three");
    report.step("add second login", sync.add_login(&other).await.is_ok(), "");
    let mut collide = renamed.clone();
    collide.username_value = other.username_value.clone();
    report.step("rename onto an existing key fails", sync.update_login(&collide, &key2, &row_digest(&renamed)).await.is_err(), "");
    report.step("failed rename left both untouched", find(sync, &key2).await.is_some() && find(sync, &other.key()).await.is_some(), "");

    // Blocked site and basic-auth entry.
    let blocked = Login { signon_realm: "https://blocked-spike.example/".into(), url: "https://blocked-spike.example/".into(), username_element: String::new(), username_value: String::new(), password_element: String::new(), password_value: String::new(), blocked_by_user: Some(true), ..login("", "") };
    report.step("add blocked-site entry", sync.add_login(&blocked).await.is_ok(), "");
    report.step("blocked entry is listed as blocked", find(sync, &blocked.key()).await.is_some_and(|l| l.blocked()), "");
    let basic = Login { signon_realm: format!("{HOST}/Spike Realm"), url: format!("{HOST}/"), scheme: 1, username_element: String::new(), password_element: String::new(), ..login("dave@example.test", "FAKE-PW-basic") };
    report.step("add basic-auth entry", sync.add_login(&basic).await.is_ok(), "");
    report.step("basic-auth scheme kept", find(sync, &basic.key()).await.is_some_and(|l| l.scheme == 1 && l.signon_realm.ends_with("Spike Realm")), "");

    // Row preconditions: a login changed after it was read is refused and nothing changes.
    let stale = RowDigest { password_sha256: "0".repeat(64), note_sha256: "0".repeat(64) };
    let refused = |r: tabripple_core::error::Result<()>| matches!(r, Err(tabripple_core::error::Error::Protocol { .. }));
    let overwrite = Login { password_value: "FAKE-PW-stale".into(), ..renamed.clone() };
    report.step("update with a stale digest is refused", refused(sync.update_login(&overwrite, &key2, &stale).await), "");
    report.step("the refused update changed nothing", find(sync, &key2).await.is_some_and(|l| l.password_value == renamed.password_value), "");
    report.step("remove with a stale digest is refused", refused(sync.remove_login(&key2, &stale).await.map(drop)), "");
    report.step("the refused remove left the login", find(sync, &key2).await.is_some(), "");
    let password_only = RowDigest { note_sha256: row_digest(&renamed).note_sha256, ..stale.clone() };
    report.step("a stale password digest alone is enough to refuse", refused(sync.update_login(&overwrite, &key2, &password_only).await), "");
    let note_only = RowDigest { password_sha256: row_digest(&renamed).password_sha256, ..stale.clone() };
    report.step("a stale note digest alone is enough to refuse", refused(sync.update_login(&overwrite, &key2, &note_only).await), "");

    // Limits: the largest note the other platforms accept (8,192 UTF-16 units, three bytes each here) goes through; more than the bridge limit does not.
    let big_note = "가".repeat(8192);
    let large = Login { note: Some(big_note.clone()), ..login("erin@example.test", "FAKE-PW-big") };
    report.step("a note of 8,192 three-byte characters is accepted", sync.add_login(&large).await.is_ok(), "");
    report.step("it reads back whole", find(sync, &large.key()).await.is_some_and(|l| l.note.as_deref() == Some(big_note.as_str())), "");
    let huge = Login { note: Some("x".repeat(tabripple_core::sync_cdp::MAX_TEXT_BYTES + 1)), ..login("frank@example.test", "FAKE-PW-huge") };
    report.step("a note over the bridge limit is refused", refused(sync.add_login(&huge).await), "");
    report.step("the refused add left nothing", find(sync, &huge.key()).await.is_none(), "");

    // Deletes: removed flag, absence from the full list, and the retained list hides them.
    for (name, key) in [("renamed login", key2.clone()), ("second login", other.key()), ("blocked entry", blocked.key()), ("basic-auth entry", basic.key()), ("large-note login", large.key())] {
        let expected = find(sync, &key).await.as_ref().map(row_digest).unwrap_or_else(|| stale.clone());
        let removed = sync.remove_login(&key, &expected).await;
        report.step(&format!("remove {name}"), removed.as_ref().is_ok_and(|r| *r), "");
        report.step(&format!("{name} is gone from the store"), find(sync, &key).await.is_none(), "");
        // Desktop's store reports removes in the change list (only Android's sends a retained list instead).
        let reported = event_seen(&mut events, |e| matches!(e, SyncEvent::LoginsChanged(c) if c.iter().any(|c| c.kind == "remove" && c.key == key))).await;
        report.step(&format!("loginsChanged reports the removal of {name}"), reported, "");
    }
    report.step("second remove of the same key reports nothing removed", sync.remove_login(&key2, &stale).await.ok() == Some(false), "");
    report.step("count back to the baseline", sync.login_count().await.ok() == Some(baseline), "");
    let _ = sync.disable().await;
}

/// The sync engine's password projection against the real store: a detached client (no server), remote records injected the way the
/// iOS and Android clients write them, and every Chrome edit going through the real `TabRippleSync` calls.
async fn engine(chrome: &SyncCdp, report: &mut Report, dir: PathBuf) {
    use tabripple_core::vault::Vault;
    use tabripple_sync::Client;
    const SITE: &str = "https://engine-spike.example";
    let now = tabripple_core::util::now_ms() as i64;
    let base = now - 3_600_000;
    let remote_node = "20000000-0000-4000-8000-0000000000aa";
    let t = |ms: i64| format!("{ms:015}-00000-{remote_node}");
    let remote_id = format!("pw.{}", uuid::Uuid::new_v4());
    let remote = |user: &str, secret: &str, user_t: i64, secret_t: i64, deleted: Option<i64>| {
        let mut rec = json!({"origin": SITE, "realm": format!("{SITE}/"), "scheme": "form", "formUrl": format!("{SITE}/"), "usernameField": "", "passwordField": "",
            "username": {"v": user, "t": t(user_t)}, "password": {"v": secret, "t": t(secret_t)}, "note": {"v": "", "t": t(0)}, "createdAt": base, "lastUsedAt": 0});
        if let Some(at) = deleted { rec["deleted"] = json!(t(at)); }
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec})
    };
    let (mut client, vault) = match Client::detached() { Ok(c) => (c, Vault::ephemeral()), Err(error) => return report.step("detached client", false, error.to_string()) };
    let replica = dir.join("engine.replica");
    macro_rules! sync {
        ($name:expr) => {{
            match crate::sync_app::sync_passwords(&mut client, chrome, &vault, &dir, &replica, now).await {
                Ok(staged) => { report.step(&format!("sync round: {}", $name), true, json!({ "staged": staged })); staged }
                Err(error) => { report.step(&format!("sync round: {}", $name), false, error.to_string()); return }
            }
        }};
    }
    let local_key = |user: &str| LoginKey { signon_realm: format!("{SITE}/"), url: format!("{SITE}/login"), username_element: "email".into(), username_value: user.into(), password_element: "pw".into() };
    let find_user = |logins: &[Login], user: &str| logins.iter().find(|l| l.signon_realm == format!("{SITE}/") && l.username_value == user).cloned();

    // 1. A login saved in Chrome becomes a staged record in the format the other platforms read.
    let mine = Login { signon_realm: format!("{SITE}/"), url: format!("{SITE}/login"), scheme: 0, username_element: "email".into(), username_value: "engine-local@example.test".into(),
        password_element: "pw".into(), password_value: "FAKE-PW-e1".into(), date_created: base as f64, date_last_used: None, date_password_modified: Some((base + 1000) as f64),
        action: None, note: Some("local note".into()), blocked_by_user: None };
    report.step("seed Chrome", chrome.add_login(&mine).await.is_ok(), "");
    let staged = sync!("local login");
    let pending: Vec<_> = client.pending_docs().iter().collect();
    let shaped = pending.len() == 1 && pending[0].0.starts_with("pw.") && {
        let r = &pending[0].1["rec"];
        r["origin"] == SITE && r["realm"] == format!("{SITE}/") && r["scheme"] == "form" && r["username"]["v"] == "engine-local@example.test"
            && r["password"]["v"] == "FAKE-PW-e1" && r["note"]["v"] == "local note" && r["formUrl"] == format!("{SITE}/login") && r["usernameField"] == "email"
            && pending[0].1["schema"] == 2 && pending[0].1["readMin"] == 2 && pending[0].1["writeMin"] == 2
    };
    report.step("staged record has the shared shape", staged == 1 && shaped, "");
    let mine_id = pending.first().map(|(id, _)| (*id).clone()).unwrap_or_default();

    // 2. A record from another device (written the iOS way) is added to Chrome.
    client.inject_row(&remote_id, remote("engine-remote@example.test", "FAKE-PW-r1", base + 2000, base + 2000, None));
    sync!("record from another device");
    let logins = chrome.get_logins().await.unwrap_or_default();
    let added = find_user(&logins, "engine-remote@example.test");
    report.step("Chrome got the remote login", added.as_ref().is_some_and(|l| l.password_value == "FAKE-PW-r1" && l.scheme == 0 && l.url == format!("{SITE}/") && l.signon_realm == format!("{SITE}/")), "");
    let quiet = sync!("no change");
    report.step("a quiet round changes nothing", quiet == 0 && chrome.login_count().await.ok() == Some(logins.len()), "");

    // 3. A newer remote password edit reaches Chrome.
    client.inject_row(&remote_id, remote("engine-remote@example.test", "FAKE-PW-r2", base + 2000, base + 5000, None));
    sync!("remote password edit");
    let logins = chrome.get_logins().await.unwrap_or_default();
    report.step("Chrome follows the remote password edit", find_user(&logins, "engine-remote@example.test").is_some_and(|l| l.password_value == "FAKE-PW-r2"), "");

    // 4. A password changed in Chrome reaches the staged record, with a newer clock.
    let before_t = client.pending_docs().get(&mine_id).map(|d| d["rec"]["password"]["t"].as_str().unwrap_or("").to_owned()).unwrap_or_default();
    let edited = Login { password_value: "FAKE-PW-e2".into(), date_password_modified: Some(now as f64), ..mine.clone() };
    report.step("edit in Chrome", chrome.update_login(&edited, &mine.key(), &row_digest(&mine)).await.is_ok(), "");
    sync!("local password edit");
    let rec = client.pending_docs().get(&mine_id).map(|d| d["rec"].clone()).unwrap_or(Value::Null);
    report.step("staged record has the new password and a newer clock", rec["password"]["v"] == "FAKE-PW-e2" && rec["password"]["t"].as_str().unwrap_or("") > before_t.as_str(), "");

    // 5. A remote rename moves the Chrome login to the new username in place.
    client.inject_row(&remote_id, remote("engine-renamed@example.test", "FAKE-PW-r2", base + 8000, base + 5000, None));
    sync!("remote rename");
    let logins = chrome.get_logins().await.unwrap_or_default();
    report.step("Chrome renamed the login in place", find_user(&logins, "engine-remote@example.test").is_none() && find_user(&logins, "engine-renamed@example.test").is_some_and(|l| l.password_value == "FAKE-PW-r2"), "");

    // 6. A remote tombstone removes it from Chrome.
    client.inject_row(&remote_id, remote("engine-renamed@example.test", "FAKE-PW-r2", base + 8000, base + 5000, Some(base + 9000)));
    sync!("remote delete");
    let logins = chrome.get_logins().await.unwrap_or_default();
    report.step("Chrome removed the remotely deleted login", find_user(&logins, "engine-renamed@example.test").is_none(), "");

    // 7. A login deleted in Chrome becomes a tombstone and does not come back.
    report.step("delete in Chrome", chrome.remove_login(&local_key("engine-local@example.test"), &row_digest(&edited)).await.unwrap_or(false), "");
    sync!("local delete");
    let dead = client.pending_docs().get(&mine_id).is_some_and(|d| d["rec"]["deleted"].is_string());
    report.step("a tombstone was staged", dead, "");
    sync!("after the delete");
    let logins = chrome.get_logins().await.unwrap_or_default();
    report.step("the deleted login did not come back", find_user(&logins, "engine-local@example.test").is_none() && client.passwords().is_empty(), "");

    // 8. A record Chrome refuses (a form URL that is not a URL) is tried again each round and never mistaken for a deletion.
    let odd_id = format!("pw.{}", uuid::Uuid::new_v4());
    let mut odd = remote("engine-odd@example.test", "FAKE-PW-o1", base + 2000, base + 2000, None);
    odd["rec"]["formUrl"] = json!("not a url");
    client.inject_row(&odd_id, odd);
    for round in ["record Chrome refuses", "the same again", "and a third time"] { sync!(round); }
    let logins = chrome.get_logins().await.unwrap_or_default();
    let alive = client.passwords().iter().any(|(id, _)| *id == odd_id);
    let tombstoned = client.pending_docs().get(&odd_id).is_some_and(|d| d["rec"]["deleted"].is_string());
    report.step("Chrome refused the record, which stayed alive and was never tombstoned", find_user(&logins, "engine-odd@example.test").is_none() && alive && !tombstoned, "");

    // 9. A rename made in Chrome is a deletion of the old record and a new record (as on Android), never a guess that merges logins.
    let ren_old = Login { username_value: "engine-ren-old@example.test".into(), password_value: "FAKE-PW-n1".into(), note: None, ..mine.clone() };
    report.step("seed a login to rename", chrome.add_login(&ren_old).await.is_ok(), "");
    sync!("login to rename");
    let old_id = client.passwords().into_iter().find(|(_, r)| r.username.v == "engine-ren-old@example.test").map(|(id, _)| id).unwrap_or_default();
    let ren_new = Login { username_value: "engine-ren-new@example.test".into(), ..ren_old.clone() };
    report.step("rename in Chrome (the key changes)", chrome.update_login(&ren_new, &ren_old.key(), &row_digest(&ren_old)).await.is_ok(), "");
    let renamed = sync!("rename in Chrome");
    let tombstoned = client.pending_docs().get(&old_id).is_some_and(|d| d["rec"]["deleted"].is_string());
    let created = client.passwords().into_iter().any(|(id, r)| id != old_id && r.username.v == "engine-ren-new@example.test" && r.password.v == "FAKE-PW-n1");
    report.step("the rename became a tombstone and a new record", renamed == 2 && tombstoned && created, json!({ "staged": renamed }));

    // 10. Two entries of one account with different passwords: no round copies one entry's values onto the other.
    let page_a = Login { url: format!("{SITE}/a"), username_value: "engine-two@example.test".into(), password_value: "FAKE-PW-a".into(), date_password_modified: Some((base + 3000) as f64), note: None, ..mine.clone() };
    let page_b = Login { url: format!("{SITE}/b"), password_value: "FAKE-PW-b".into(), date_password_modified: Some((base + 4000) as f64), ..page_a.clone() };
    report.step("seed two entries of one account", chrome.add_login(&page_a).await.is_ok() && chrome.add_login(&page_b).await.is_ok(), "");
    sync!("two entries of one account");
    let idle = sync!("idle round over two entries");
    let logins = chrome.get_logins().await.unwrap_or_default();
    let held = |url: &str| logins.iter().find(|l| l.url == url && l.username_value == "engine-two@example.test").map(|l| l.password_value.clone());
    report.step("an idle round leaves both entries as they are", idle == 0 && held(&page_a.url).as_deref() == Some("FAKE-PW-a") && held(&page_b.url).as_deref() == Some("FAKE-PW-b"), json!({ "staged": idle }));
    for l in logins.iter().filter(|l| l.signon_realm == format!("{SITE}/")) {
        let _ = chrome.remove_login(&l.key(), &row_digest(l)).await;
    }

    // 11. Nothing of ours is left in Chrome, and the sealed projection file holds no value.
    let leftovers = chrome.get_logins().await.unwrap_or_default().into_iter().filter(|l| l.signon_realm == format!("{SITE}/")).count();
    report.step("no test login left in Chrome", leftovers == 0, json!({ "left": leftovers }));
    let shadow = std::fs::read(dir.join("sync-v2-passwords")).unwrap_or_default();
    report.step("projection file is sealed and holds no value", !shadow.is_empty() && !shadow.windows(10).any(|w| w == b"FAKE-PW-e1" || w == b"engine-loc"), "");
}

/// Evaluates in the extension's service worker session and returns the value.
async fn eval(cdp: &Cdp, session: &str, expression: &str, secs: u64) -> Option<Value> {
    let params = json!({ "expression": expression, "awaitPromise": true, "returnByValue": true });
    let reply = tokio::time::timeout(Duration::from_secs(secs), cdp.page(session, "Runtime.evaluate", params)).await.ok()?.ok()?;
    if reply.get("exceptionDetails").is_some() { return Some(json!({ "exception": reply["exceptionDetails"]["exception"]["description"] })) }
    reply["result"].get("value").cloned()
}

/// S4: the bundled extension (loaded with `--load-extension`) with the `bookmarks` permission added to its manifest. Reports whether the extension
/// still runs and whether the API is there, the roots, the events, and `getTree` time with 50,000 bookmarks. Run twice in one profile
/// (before and after the manifest change) to see whether adding the permission disables the extension or asks the user.
/// The bundled extension's service worker (waiting up to 30 s for it), attached; its session id.
async fn bridge_worker(cdp: &Cdp, report: &mut Report) -> Option<String> {
    let mut target = None;
    for _ in 0..60 {
        let reply = cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "service_worker" }] })).await.unwrap_or(Value::Null);
        target = reply["targetInfos"].as_array().and_then(|list| list.iter().find(|i| i["url"].as_str().is_some_and(|u| u.starts_with("chrome-extension://") && u.ends_with("bridge.js")))).and_then(|i| i["targetId"].as_str().map(str::to_owned));
        if target.is_some() { break }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let Some(target) = target else { report.step("extension service worker is running", false, "not listed within 30s"); return None };
    report.step("extension service worker is running", true, "");
    let session = cdp.browser("Target.attachToTarget", json!({ "targetId": target, "flatten": true })).await.ok().and_then(|v| v["sessionId"].as_str().map(str::to_owned));
    if session.is_none() { report.step("attach", false, "") }
    session
}

async fn s4(cdp: &Cdp, report: &mut Report) {
    let Some(session) = bridge_worker(cdp, report).await else { return };
    let kind = eval(cdp, &session, "typeof chrome.bookmarks", 10).await;
    report.step("chrome.bookmarks is available", kind == Some(json!("object")), json!({ "typeof": kind }));
    if kind != Some(json!("object")) { return }
    let roots = eval(cdp, &session, "(async()=>{const t=await chrome.bookmarks.getTree();return t[0].children.map(c=>({id:c.id,folderType:c.folderType||null,children:(c.children||[]).length}))})()", 20).await;
    report.step("getTree roots carry folderType", roots.as_ref().and_then(Value::as_array).is_some_and(|r| r.iter().any(|c| c["folderType"] == "bookmarks-bar") && r.iter().any(|c| c["folderType"] == "other")), json!({ "roots": roots }));
    eval(cdp, &session, "globalThis.__bm=[];for(const n of ['onCreated','onChanged','onMoved','onRemoved','onChildrenReordered','onImportEnded'])chrome.bookmarks[n].addListener(()=>globalThis.__bm.push(n));true", 10).await;
    let events = eval(cdp, &session, "(async()=>{const root=(await chrome.bookmarks.getTree())[0].children.find(c=>c.folderType==='other');const f=await chrome.bookmarks.create({parentId:root.id,title:'spike-folder'});const b=await chrome.bookmarks.create({parentId:f.id,title:'t',url:'https://spike.example/'});await chrome.bookmarks.update(b.id,{title:'t2'});await chrome.bookmarks.create({parentId:f.id,title:'u',url:'https://spike2.example/'});await chrome.bookmarks.move(b.id,{index:2});await chrome.bookmarks.removeTree(f.id);await new Promise(r=>setTimeout(r,500));return globalThis.__bm})()", 20).await;
    let seen: Vec<String> = events.as_ref().and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    report.step("create, update, move and remove events reach the worker", ["onCreated", "onChanged", "onMoved", "onRemoved"].iter().all(|n| seen.iter().any(|s| s == n)), json!({ "seen": seen }));
    // 50,000 bookmarks: build them in chunks, then time getTree.
    let folder = eval(cdp, &session, "(async()=>{const root=(await chrome.bookmarks.getTree())[0].children.find(c=>c.folderType==='other');return (await chrome.bookmarks.create({parentId:root.id,title:'spike-50k'})).id})()", 10).await;
    let Some(folder) = folder.as_ref().and_then(Value::as_str).map(str::to_owned) else { return report.step("create 50k folder", false, "") };
    let started = std::time::Instant::now();
    for chunk in 0..10 {
        let expression = format!("(async()=>{{for(let b=0;b<5;b++){{const jobs=[];for(let i=0;i<1000;i++){{const n={chunk}*5000+b*1000+i;jobs.push(chrome.bookmarks.create({{parentId:'{folder}',title:'bookmark '+n,url:'https://spike.example/page/'+n}}))}}await Promise.all(jobs)}}return true}})()");
        if eval(cdp, &session, &expression, 25).await != Some(json!(true)) { return report.step("create 50,000 bookmarks", false, json!({ "chunk": chunk })) }
    }
    report.step("create 50,000 bookmarks", true, json!({ "seconds": started.elapsed().as_secs_f64() }));
    let timing = eval(cdp, &session, "(async()=>{const count=n=>1+(n.children||[]).reduce((a,c)=>a+count(c),0);const t0=performance.now();const tree=await chrome.bookmarks.getTree();const t1=performance.now();return {getTreeMs:Math.round(t1-t0),nodes:count(tree[0])}})()", 25).await;
    let nodes = timing.as_ref().and_then(|t| t["nodes"].as_u64()).unwrap_or(0);
    report.step("getTree with 50,000 bookmarks", nodes >= 50_000, json!({ "timing": timing }));
    let removed = eval(cdp, &session, &format!("(async()=>{{await chrome.bookmarks.removeTree('{folder}');return true}})()"), 25).await;
    report.step("remove the 50k folder", removed == Some(json!(true)), "");
}

/// S4 follow-up: the bridge's bookmark calls against the real browser, and the roots (is there a Mobile bookmarks root to put the phones' top-level
/// list in, and can the extension API create under it). Needs the repository's extension (`--load-extension=<desktop/core/bridge-ext>`).
async fn s4_roots(cdp: &Cdp, report: &mut Report) {
    let Some(session) = bridge_worker(cdp, report).await else { return };
    let has = eval(cdp, &session, "typeof self.trBridge.bookmarkTree", 10).await;
    report.step("the bridge has bookmarkTree", has == Some(json!("function")), json!({ "typeof": has }));
    let tree = eval(cdp, &session, "self.trBridge.bookmarkTree()", 20).await;
    let parsed: Option<Value> = tree.as_ref().and_then(Value::as_str).and_then(|t| serde_json::from_str(t).ok());
    let nodes = parsed.as_ref().and_then(|p| p["nodes"].as_array()).cloned().unwrap_or_default();
    let roots: Vec<_> = nodes.iter().filter(|n| n[1] == "0").map(|n| json!({ "id": n[0], "folderType": n[5] })).collect();
    report.step("the roots of a fresh profile", roots.iter().any(|r| r["folderType"] == "bookmarks-bar") && roots.iter().any(|r| r["folderType"] == "other"), json!({ "roots": roots }));
    let mobile = eval(cdp, &session, "(async()=>{try{const n=await chrome.bookmarks.create({parentId:'3',title:'spike-mobile',url:'https://spike-mobile.example/'});return {ok:true,id:n.id,parent:n.parentId}}catch(e){return {ok:false,error:String(e.message||e).slice(0,100)}}})()", 10).await;
    report.step("create under the mobile root id 3", true, json!({ "result": mobile }));
    let after = eval(cdp, &session, "self.trBridge.bookmarkTree()", 20).await;
    let after: Option<Value> = after.as_ref().and_then(Value::as_str).and_then(|t| serde_json::from_str(t).ok());
    let mobile_root = after.as_ref().and_then(|p| p["nodes"].as_array()).and_then(|n| n.iter().find(|n| n[5] == "mobile")).cloned();
    report.step("a mobile root shows in the tree once it has an item", true, json!({ "mobileRoot": mobile_root }));
    // The apply call: a folder with a bookmark made through refs, an update with a stale expectation, a move to the end, removals (folder only when empty).
    let edits = json!([
        {"op": "create", "ref": "f", "parent": "2", "title": "tr-folder"},
        {"op": "create", "ref": "b1", "parent": {"ref": "f"}, "title": "one", "url": "https://one.example/"},
        {"op": "create", "ref": "b2", "parent": {"ref": "f"}, "title": "two", "url": "https://two.example/"},
        {"op": "update", "id": {"ref": "b1"}, "title": "one-new", "expect": {"title": "one", "url": "https://one.example/"}},
        {"op": "update", "id": {"ref": "b1"}, "title": "stale", "expect": {"title": "one", "url": "https://one.example/"}},
        {"op": "moveEnd", "id": {"ref": "b1"}, "parent": {"ref": "f"}},
        {"op": "remove", "id": {"ref": "f"}, "expect": {"title": "tr-folder", "url": null}},
    ]);
    let applied = eval(cdp, &session, &format!("self.trBridge.bookmarkApply({})", Value::String(edits.to_string())), 20).await;
    let results: Vec<Value> = applied.as_ref().and_then(Value::as_str).and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    report.step("apply: creates through refs work", results.len() == 7 && results[..3].iter().all(|r| r["ok"] == true), json!({ "ok": results.iter().map(|r| r["ok"].clone()).collect::<Vec<_>>() }));
    report.step("apply: an update with a matching expectation works, a stale one is refused", results.get(3).is_some_and(|r| r["ok"] == true) && results.get(4).is_some_and(|r| r["ok"] == false && r["error"] == "changed"), "");
    report.step("apply: a non-empty folder is not removed", results.get(6).is_some_and(|r| r["ok"] == false), json!({ "error": results.get(6).map(|r| r["error"].clone()) }));
    let order = eval(cdp, &session, "(async()=>{const t=await chrome.bookmarks.search({title:'tr-folder'});const kids=await chrome.bookmarks.getChildren(t[0].id);return kids.map(k=>k.title)})()", 10).await;
    report.step("apply: move to the end puts one-new last", order == Some(json!(["two", "one-new"])), json!({ "order": order }));
    // Clean up what the scenario made.
    eval(cdp, &session, "(async()=>{for(const t of await chrome.bookmarks.search({title:'tr-folder'}))await chrome.bookmarks.removeTree(t.id);for(const t of await chrome.bookmarks.search({title:'spike-mobile'}))await chrome.bookmarks.remove(t.id);return true})()", 10).await;
}

/// The extension's worker as the bookmark rounds see the browser.
struct WorkerBridge<'a> {
    cdp: &'a Cdp,
    session: String,
}

impl crate::sync_app::BookmarkChrome for WorkerBridge<'_> {
    async fn tree(&self) -> Option<String> { eval(self.cdp, &self.session, "self.trBridge.bookmarkTree()", 30).await?.as_str().map(str::to_owned) }
    async fn apply(&self, edits: &str) -> Option<String> {
        eval(self.cdp, &self.session, &format!("self.trBridge.bookmarkApply({})", Value::String(edits.to_string())), 30).await?.as_str().map(str::to_owned)
    }
}

/// S4 end to end: the bookmark engine (`Client::plan_bookmarks` through `sync_app::sync_bookmarks`) against the real browser through the bundled
/// extension, on a scratch profile with fake bookmarks. A bookmark made and edited and deleted in Chrome reaches the records in the shared shape;
/// records a phone made, renamed, moved and reordered reach Chrome; the phones' top-level list goes into a stand-in folder of Other bookmarks (never uploaded as a folder);
/// the extension checks the place of a moved or removed node; a quiet round changes nothing.
async fn s4_engine(cdp: &Cdp, report: &mut Report, dir: PathBuf) {
    use crate::sync_app::BookmarkChrome;
    use tabripple_core::vault::Vault;
    use tabripple_sync::{Client, bookmark::{self, parse_tree}};
    let Some(session) = bridge_worker(cdp, report).await else { return };
    let bridge = WorkerBridge { cdp, session: session.clone() };
    let now = tabripple_core::util::now_ms() as i64;
    let phone = "20000000-0000-4000-8000-0000000000bb";
    let stamp = |ms: i64| format!("{ms:015}-00000-{phone}");
    let record = |kind: &str, title: &str, url: &str, parent: &str, order: &str, ms: i64| json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {
        "kind": kind, "createdAt": 1_700_000_000_000i64, "title": {"v": title, "t": stamp(ms)}, "url": {"v": url, "t": stamp(ms)},
        "position": {"v": {"parent": parent, "order": order}, "t": stamp(ms)}}});
    let (mut client, vault) = match Client::detached() { Ok(c) => (c, Vault::ephemeral()), Err(error) => return report.step("detached client", false, error.to_string()) };
    let replica = dir.join("engine-bookmarks.replica");
    // The shadow of an earlier run was sealed with that run's own throwaway key: it cannot be opened now, so it is cleared first (and again at the end).
    let shadow_file = dir.join("sync-v2-bookmarks");
    let stand_in_file = dir.join("sync-v2-bookmarks-mobile");
    let _ = std::fs::remove_file(&shadow_file);
    let _ = std::fs::remove_file(&stand_in_file);
    macro_rules! round {
        ($name:expr) => {{
            match crate::sync_app::sync_bookmarks(&mut client, &bridge, &vault, &dir, &replica, now + 1_000).await {
                Ok(staged) => { report.step(&format!("round: {}", $name), true, json!({ "staged": staged })); staged }
                Err(error) => { report.step(&format!("round: {}", $name), false, error.to_string()); return }
            }
        }};
    }
    // Chrome's tree as titles: `(title, parent title)` pairs, for the nodes the scenario made.
    let titles = || async {
        let tree = bridge.tree().await.and_then(|t| parse_tree(&t).ok()).unwrap_or_default();
        let name = |id: &str| tree.nodes.iter().find(|n| n.id == id).map(|n| n.title.clone()).unwrap_or_default();
        let mut nodes: Vec<_> = tree.nodes.iter().filter(|n| n.root.is_none() && n.title.starts_with("sp-")).map(|n| (n.parent.clone(), n.index, n.title.clone(), n.url.clone())).collect();
        nodes.sort();
        nodes.into_iter().map(|(parent, _, title, url)| (name(&parent), title, url)).collect::<Vec<_>>()
    };
    let children_of = |list: &[(String, String, Option<String>)], parent: &str| list.iter().filter(|(p, _, _)| p == parent).map(|(_, t, _)| t.clone()).collect::<Vec<_>>();
    let run = |code: &str| { let (code, session) = (code.to_owned(), session.clone()); async move { eval(cdp, &session, &code, 20).await } };

    // Nothing of the scenario's is there yet; make a small fake tree through the extension.
    let seed = run("(async()=>{const t=await chrome.bookmarks.getTree();const bar=t[0].children.find(c=>c.folderType==='bookmarks-bar').id;const other=t[0].children.find(c=>c.folderType==='other').id;const f=await chrome.bookmarks.create({parentId:bar,title:'sp-work'});await chrome.bookmarks.create({parentId:f.id,title:'sp-docs',url:'https://docs.spike.example/'});await chrome.bookmarks.create({parentId:bar,title:'sp-news',url:'https://news.spike.example/'});await chrome.bookmarks.create({parentId:other,title:'sp-later',url:'https://later.spike.example/'});await chrome.bookmarks.create({parentId:bar,title:'sp-script',url:'javascript:void(0)'});return true})()").await;
    report.step("seed a fake tree", seed == Some(json!(true)), "");

    // 1. The first round makes records in the shared shape; a quiet round after it changes nothing.
    let staged = round!("first round");
    report.step("four web nodes became records (the bookmarklet stayed out)", staged == 4, json!({ "staged": staged }));
    let pending = client.pending_docs().clone();
    let shape_ok = pending.values().all(|d| d["schema"] == 2 && d["readMin"] == 2 && d["writeMin"] == 2 && matches!(d["rec"]["kind"].as_str(), Some("bookmark" | "folder"))
        && d["rec"]["title"]["t"].is_string() && d["rec"]["position"]["v"]["order"].is_string())
        && pending.keys().all(|k| k.starts_with("bm.")) && pending.values().any(|d| d["rec"]["position"]["v"]["parent"] == "toolbar") && pending.values().any(|d| d["rec"]["position"]["v"]["parent"] == "other");
    report.step("records carry the shared fields and the root names", shape_ok, "");
    client.accept_pending();
    let quiet = round!("quiet");
    report.step("a quiet round stages nothing", quiet == 0 && client.pending_docs().is_empty(), "");
    let id_of = |client: &Client, title: &str| client.row_docs().find(|(_, d)| d["rec"]["title"]["v"] == title).map(|(id, _)| id.clone());

    // 2. A phone renames `sp-news`, moves `sp-docs` out of the folder and adds a folder with a bookmark and a bookmark in its top-level list.
    let mut phone_ms = now + 60_000;
    let news = id_of(&client, "sp-news");
    let docs = id_of(&client, "sp-docs");
    let work = id_of(&client, "sp-work");
    let (Some(news), Some(docs), Some(work)) = (news, docs, work) else { return report.step("records found", false, "") };
    let mut doc = client.row_docs().find(|(id, _)| *id == &news).map(|(_, d)| d.clone()).unwrap_or(Value::Null);
    doc["rec"]["title"] = json!({"v": "sp-news-phone", "t": stamp(phone_ms)});
    client.inject_row(&news, doc);
    let mut doc = client.row_docs().find(|(id, _)| *id == &docs).map(|(_, d)| d.clone()).unwrap_or(Value::Null);
    doc["rec"]["position"] = json!({"v": {"parent": "toolbar", "order": "zz"}, "t": stamp(phone_ms)});
    client.inject_row(&docs, doc);
    client.inject_row("bm.30000000-0000-4000-8000-0000000000b1", record("folder", "sp-box", "", "toolbar", "zzz", phone_ms));
    client.inject_row("bm.30000000-0000-4000-8000-0000000000b2", record("bookmark", "sp-boxed", "https://boxed.spike.example/", "30000000-0000-4000-8000-0000000000b1", "V", phone_ms));
    client.inject_row("bm.30000000-0000-4000-8000-0000000000b3", record("bookmark", "sp-phone-top", "https://phone-top.spike.example/", "mobile", "V", phone_ms));
    round!("a phone's changes");
    let list = titles().await;
    report.step("the rename reached Chrome", children_of(&list, "Bookmarks bar").contains(&"sp-news-phone".to_owned()) || list.iter().any(|(_, t, _)| t == "sp-news-phone"), json!({ "titles": list.iter().map(|(p, t, _)| format!("{p}/{t}")).collect::<Vec<_>>() }));
    report.step("the move out of the folder reached Chrome", list.iter().any(|(p, t, _)| t == "sp-docs" && p != "sp-work"), "");
    report.step("the phone's new folder and its bookmark were made", list.iter().any(|(_, t, _)| t == "sp-box") && list.iter().any(|(p, t, _)| t == "sp-boxed" && p == "sp-box"), "");
    report.step("the phones' top-level list is in its stand-in folder of Other bookmarks", list.iter().any(|(p, t, _)| t == "sp-phone-top" && p == bookmark::MOBILE_FOLDER), json!({ "titles": list.iter().map(|(p, t, _)| format!("{p}/{t}")).collect::<Vec<_>>() }));
    let own_mobile = run("(async()=>{const t=await chrome.bookmarks.getTree();const m=t[0].children.find(c=>c.folderType==='mobile');return m?(m.children||[]).length:-1})()").await;
    report.step("Chrome's own Mobile bookmarks root stays empty", matches!(own_mobile, Some(ref v) if *v == json!(0) || *v == json!(-1)), json!({ "children": own_mobile }));
    report.step("nothing was staged for what only came from the phone", client.pending_docs().is_empty(), json!({ "pending": client.pending_docs().len() }));
    let quiet = round!("quiet again");
    report.step("a quiet round after the apply stages nothing", quiet == 0, "");

    // 3. The user renames and deletes in Chrome: only the changed field is staged, and a delete becomes a tombstone.
    run("(async()=>{const [n]=await chrome.bookmarks.search({title:'sp-news-phone'});await chrome.bookmarks.update(n.id,{title:'sp-news-mine'});const [l]=await chrome.bookmarks.search({title:'sp-later'});await chrome.bookmarks.remove(l.id);return true})()").await;
    let staged = round!("the user's edits");
    let before = client.row_docs().find(|(id, _)| *id == &news).map(|(_, d)| d.clone()).unwrap_or(Value::Null)["rec"].clone();
    let staged_news = client.pending_docs().get(&news).map(|d| d["rec"].clone());
    report.step("a rename stages only the title", staged_news.as_ref().is_some_and(|r| r["title"]["v"] == "sp-news-mine" && r["url"] == before["url"] && r["position"] == before["position"]), "");
    let later = id_of(&client, "sp-later");
    report.step("a deleted bookmark gets a tombstone", staged == 2 && later.as_ref().and_then(|id| client.pending_docs().get(id)).is_some_and(|d| d["rec"]["deleted"].is_string()), json!({ "staged": staged }));
    client.accept_pending();

    // 4. A phone reorders (the box before the news) and deletes `sp-boxed`; the folder is not removed while the user's new bookmark is in it.
    phone_ms += 60_000;
    let mut doc = client.row_docs().find(|(id, _)| *id == &news).map(|(_, d)| d.clone()).unwrap_or(Value::Null);
    doc["rec"]["position"] = json!({"v": {"parent": "toolbar", "order": "zzzz"}, "t": stamp(phone_ms)});
    client.inject_row(&news, doc);
    let mut doc = client.row_docs().find(|(id, _)| *id == &work).map(|(_, d)| d.clone()).unwrap_or(Value::Null);
    doc["rec"]["position"] = json!({"v": {"parent": "toolbar", "order": "0V"}, "t": stamp(phone_ms)});
    client.inject_row(&work, doc);
    round!("a phone reorders");
    let order = run("(async()=>{const t=await chrome.bookmarks.getTree();const bar=t[0].children.find(c=>c.folderType==='bookmarks-bar');return bar.children.map(c=>c.title).filter(x=>x.startsWith('sp-'))})()").await;
    // The bookmarklet is not a synced kind of node: it stays where it was and is never touched.
    let order_synced = order.as_ref().and_then(Value::as_array).map(|a| a.iter().filter(|t| *t != "sp-script").cloned().collect::<Vec<_>>());
    report.step("Chrome follows the new order", order_synced == Some(vec![json!("sp-work"), json!("sp-docs"), json!("sp-box"), json!("sp-news-mine")]), json!({ "order": order }));
    report.step("the bookmarklet was never touched", order.as_ref().and_then(Value::as_array).is_some_and(|a| a.iter().filter(|t| *t == "sp-script").count() == 1) && client.row_docs().all(|(_, d)| d["rec"]["title"]["v"] != "sp-script"), "");

    // 5. The record of a node the user deleted is not made again by a later round, and the shadow file is where the next run finds it.
    round!("last");
    report.step("the deleted bookmark did not come back", titles().await.iter().all(|(_, t, _)| t != "sp-later"), "");
    let shadow_saved = std::fs::read_dir(&dir).map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("sync-v2-bookmarks"))).unwrap_or(false);
    report.step("the shadow was sealed in the data folder", shadow_saved, "");

    // 6. The stand-in folder: renamed it is still the phones' list (and the name stays here); what is put in it goes up as the phones' top-level list;
    //    deleted, nothing of the phones' is deleted and the next round makes it again.
    client.accept_pending();
    run(&format!("(async()=>{{const [f]=await chrome.bookmarks.search({{title:'{}'}});await chrome.bookmarks.update(f.id,{{title:'sp-my-phone-list'}});await chrome.bookmarks.create({{parentId:f.id,title:'sp-in-mobile',url:'https://in-mobile.spike.example/'}});return true}})()", bookmark::MOBILE_FOLDER)).await;
    let staged = round!("the stand-in folder renamed and filled");
    let in_mobile = client.pending_docs().values().filter(|d| d["rec"]["title"]["v"] == "sp-in-mobile").map(|d| d["rec"]["position"]["v"]["parent"].clone()).collect::<Vec<_>>();
    report.step("a bookmark put into the renamed stand-in folder is one record in the phones' top-level list", staged == 1 && in_mobile == vec![json!("mobile")], json!({ "staged": staged, "parents": in_mobile }));
    report.step("the stand-in folder was never uploaded as a folder", client.pending_docs().values().chain(client.row_docs().map(|(_, d)| d)).all(|d| d["rec"]["title"]["v"] != "sp-my-phone-list" && d["rec"]["title"]["v"] != bookmark::MOBILE_FOLDER), "");
    client.accept_pending();
    run("(async()=>{const [f]=await chrome.bookmarks.search({title:'sp-my-phone-list'});await chrome.bookmarks.removeTree(f.id);return true})()").await;
    let staged = round!("the stand-in folder deleted");
    let list = titles().await;
    report.step("deleting the stand-in folder tombstones nothing", staged == 0 && client.pending_docs().is_empty(), json!({ "staged": staged }));
    report.step("the next round made the folder and the phones' bookmarks again", list.iter().any(|(p, t, _)| t == "sp-phone-top" && p == bookmark::MOBILE_FOLDER) && list.iter().any(|(p, t, _)| t == "sp-in-mobile" && p == bookmark::MOBILE_FOLDER), json!({ "titles": list.iter().map(|(p, t, _)| format!("{p}/{t}")).collect::<Vec<_>>() }));
    let quiet = round!("quiet after the stand-in was made again");
    report.step("and then it is quiet", quiet == 0, "");

    // 7. The extension checks the place a node had: a move or removal that names another parent or index is refused, the right one goes through and
    //    comes back with the node read back.
    run("(async()=>{const t=await chrome.bookmarks.getTree();const bar=t[0].children.find(c=>c.folderType==='bookmarks-bar').id;const f=await chrome.bookmarks.create({parentId:bar,title:'sp-pre'});for(const n of ['sp-pre-a','sp-pre-b','sp-pre-c'])await chrome.bookmarks.create({parentId:f.id,title:n,url:'https://'+n+'.spike.example/'});return true})()").await;
    round!("a folder to move things in");
    client.accept_pending();
    let tree = bridge.tree().await.and_then(|t| parse_tree(&t).ok()).unwrap_or_default();
    let node = |title: &str| tree.nodes.iter().find(|n| n.title == title).cloned();
    let (Some(pre), Some(a), Some(c_node)) = (node("sp-pre"), node("sp-pre-a"), node("sp-pre-c")) else { return report.step("the folder to move things in is there", false, "") };
    report.step("the tree answer names the extension's epoch", !tree.epoch.is_empty(), "");
    let wrong = json!([{"op": "moveEnd", "id": a.id, "parent": pre.id, "expect": {"parent": pre.id, "index": 2}}, {"op": "moveEnd", "id": a.id, "parent": pre.id, "expect": {"parent": "1", "index": 0}},
        {"op": "remove", "id": c_node.id, "expect": {"title": c_node.title, "url": c_node.url, "parent": pre.id, "index": 0}}]).to_string();
    let answer = bridge.apply(&wrong).await.unwrap_or_default();
    let refused = bookmark::parse_apply(&answer, 3);
    report.step("a move or removal with another place than the node's is refused", refused.iter().all(|r| *r == bookmark::Applied::Refused), json!({ "answer": answer }));
    let right = json!([{"op": "moveEnd", "id": a.id, "parent": pre.id, "expect": {"parent": pre.id, "index": a.index}}]).to_string();
    let answer = bridge.apply(&right).await.unwrap_or_default();
    let landed = bookmark::parse_apply(&answer, 1);
    report.step("the right place goes through and the node is read back", matches!(&landed[..], [bookmark::Applied::Done(l)] if l.node.as_ref().is_some_and(|n| n.parent == pre.id && n.index == 2)), json!({ "answer": answer }));
    round!("after the moves");

    // 8. A folder that holds every tracked bookmark (more than twenty) deleted by the user is a deletion: the extension's epoch is the same, so it is not a
    //    lost profile. The records get tombstones and nothing is made again.
    run("(async()=>{const t=await chrome.bookmarks.getTree();const bar=t[0].children.find(c=>c.folderType==='bookmarks-bar').id;const f=await chrome.bookmarks.create({parentId:bar,title:'sp-big'});for(let i=0;i<22;i+=1)await chrome.bookmarks.create({parentId:f.id,title:'sp-big-'+i,url:'https://big'+i+'.spike.example/'});return true})()").await;
    round!("a folder of twenty-two bookmarks");
    client.accept_pending();
    let live_before = client.bookmarks().items.len();
    run("(async()=>{const [f]=await chrome.bookmarks.search({title:'sp-big'});await chrome.bookmarks.removeTree(f.id);return true})()").await;
    let staged = round!("that folder deleted");
    let list = titles().await;
    report.step("the deleted folder and its bookmarks got tombstones and did not come back", staged == 23 && list.iter().all(|(_, t, _)| !t.starts_with("sp-big")), json!({ "staged": staged, "live_before": live_before }));
    client.accept_pending();

    // Clean up what the scenario made.
    run("(async()=>{const t=await chrome.bookmarks.getTree();for(const root of t[0].children)for(const c of (root.children||[]))if(c.title.startsWith('sp-')||c.title==='모바일 북마크'){if(c.children)await chrome.bookmarks.removeTree(c.id);else await chrome.bookmarks.remove(c.id)}return true})()").await;
    let left = titles().await;
    report.step("the scenario's bookmarks are gone", left.is_empty(), json!({ "left": left.len() }));
    let _ = std::fs::remove_file(&shadow_file);
    let _ = std::fs::remove_file(&stand_in_file);
    let _ = bookmark::MAX_OPS;
}

/// S3: visits from another device, and deletion events with their range. The extension's `chrome.history` is the independent view of the history
/// database (its `isLocal` is "no originator"); address-bar suggestions, agent-window visits and frozen restores need a window and are not covered.
async fn s3(cdp: &Cdp, report: &mut Report) {
    const URL: &str = "https://s3-spike.example/page";
    let sync = cdp.sync_channel();
    let Some(session) = bridge_worker(cdp, report).await else { return };
    // This scenario deletes history (a range, a URL, everything): only in the folder the runner made, and only if the profile has none of its own.
    let own = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'',startTime:0,maxResults:100})).length)()", 10).await.and_then(|v| v.as_u64());
    let allowed = history_deletes_allowed(crate::testenv::data_dir_override().as_deref(), own);
    report.step("history deletes run only in the runner's own empty profile", allowed.is_ok(), json!({ "refused": allowed.as_ref().err() }));
    if allowed.is_err() { return }
    let mut events = sync.events();
    report.step("enable events", sync.enable().await.is_ok(), "");
    let base = (tabripple_core::util::now_ms() as f64 - 7_200_000.0).floor();
    let times = [base, base + 60_000.0, base + 120_000.0];
    let added = sync.add_synced_visits(URL, "S3 spike page", "remote-device-1", &times).await;
    report.step("addSyncedVisits adds the visits", added.as_ref().is_ok_and(|n| *n == 3), json!({ "added": added.as_ref().ok() }));
    let visits = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{URL}'}})).map(v=>({{local:v.isLocal,t:v.visitTime,transition:v.transition}})))()"), 10).await;
    let list = visits.as_ref().and_then(Value::as_array).cloned().unwrap_or_default();
    report.step("the visits are not local", list.len() == 3 && list.iter().all(|v| v["local"] == false), json!({ "visits": list.len(), "local": list.iter().filter(|v| v["local"] == true).count() }));
    report.step("visit times are the given ones", { let mut got: Vec<f64> = list.iter().filter_map(|v| v["t"].as_f64()).collect(); got.sort_by(f64::total_cmp); got == times }, "");
    let found = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3-spike.example',startTime:0,maxResults:10})).map(h=>({title:h.title,visits:h.visitCount})))()", 10).await;
    report.step("chrome.history.search finds the page with its title", found.as_ref().and_then(Value::as_array).is_some_and(|f| f.iter().any(|h| h["title"] == "S3 spike page")), json!({ "found": found }));
    eval(cdp, &session, "chrome.history.addUrl({url:'https://s3-local.example/'}).then(()=>true)", 10).await;
    let local = eval(cdp, &session, "(async()=>(await chrome.history.getVisits({url:'https://s3-local.example/'})).map(v=>v.isLocal))()", 10).await;
    report.step("a visit made on this device is local (control)", local == Some(json!([true])), json!({ "isLocal": local }));

    // A range deletion carries its range.
    let (start, end) = (base - 1000.0, base + 90_000.0);
    eval(cdp, &session, &format!("chrome.history.deleteRange({{startTime:{start},endTime:{end}}}).then(()=>true)"), 10).await;
    let mut range = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let tabripple_core::sync_cdp::SyncEvent::HistoryDeleted(d) = event { if !d.all_history && !d.restricted { range = Some(d); break } } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("a range deletion event carries begin and end", range.as_ref().is_some_and(|d| (d.begin - start).abs() < 2.0 && (d.end - end).abs() < 2.0 && !d.all_history && !d.expired), json!({ "begin_off": range.as_ref().map(|d| d.begin - start), "end_off": range.as_ref().map(|d| d.end - end), "urls_gone": range.as_ref().map(|d| d.urls.len()) }));
    let left = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{URL}'}})).length)()"), 10).await;
    report.step("only the visits outside the range remain", left == Some(json!(1)), json!({ "left": left }));

    // deleteUrl names the URL; deleteAll says all history.
    eval(cdp, &session, &format!("chrome.history.deleteUrl({{url:'{URL}'}}).then(()=>true)"), 10).await;
    let mut url_event = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let tabripple_core::sync_cdp::SyncEvent::HistoryDeleted(d) = event { if d.restricted || d.urls.iter().any(|u| u == URL) { url_event = Some(d); break } } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("a deleteUrl event names the URL", url_event.as_ref().is_some_and(|d| d.restrict_urls.iter().chain(d.urls.iter()).any(|u| u == URL)), json!({ "restricted": url_event.as_ref().map(|d| d.restricted), "in_urls": url_event.as_ref().map(|d| d.urls.iter().any(|u| u == URL)) }));
    eval(cdp, &session, "chrome.history.deleteAll().then(()=>true)", 10).await;
    let mut all = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let tabripple_core::sync_cdp::SyncEvent::HistoryDeleted(d) = event { if d.all_history { all = Some(d); break } } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("a deleteAll event says all history", all.is_some(), "");
    let _ = sync.disable().await;
}

/// Whether this scenario may delete history: only in the runner's own folder, and only when the profile has none of its own.
async fn history_allowed(cdp: &Cdp, session: &str, report: &mut Report) -> bool {
    let own = eval(cdp, session, "(async()=>(await chrome.history.search({text:'',startTime:0,maxResults:100})).length)()", 10).await.and_then(|v| v.as_u64());
    let allowed = history_deletes_allowed(crate::testenv::data_dir_override().as_deref(), own);
    report.step("history deletes run only in the runner's own empty profile", allowed.is_ok(), json!({ "refused": allowed.as_ref().err() }));
    allowed.is_ok()
}

/// S3 (revision 6): `getVisits`, `deleteVisits`, the extended `historyDeleted` event and the `addSyncedVisits` dedupe, against the real history
/// database. Fake addresses only (`*.example`).
async fn s3_visits(cdp: &Cdp, report: &mut Report) {
    const LOCAL: &str = "https://s3v-local.example/a";
    const SYNCED: &str = "https://s3v-synced.example/b";
    const OTHER: &str = "https://s3v-other.example/c";
    let sync = cdp.sync_channel();
    let Some(session) = bridge_worker(cdp, report).await else { return };
    if !history_allowed(cdp, &session, report).await { return }
    let refused = |r: tabripple_core::error::Result<usize>| matches!(r, Err(tabripple_core::error::Error::Protocol { .. }));
    report.step("bridge has the history revision", sync.revision().await.ok().flatten().is_some_and(|r| r >= tabripple_core::sync_cdp::REVISION_HISTORY), "");
    let mut events = sync.events();
    report.step("enable events", sync.enable().await.is_ok(), "");
    let now = tabripple_core::util::now_ms() as f64;
    let base = (now - 7_200_000.0).floor();
    // Two local visits of one page (a fragment apart), one local visit of another, and a phone's three visits of a third.
    for url in [LOCAL, &format!("{LOCAL}#y"), OTHER] { eval(cdp, &session, &format!("chrome.history.addUrl({{url:'{url}'}}).then(()=>true)"), 10).await; }
    let times = [base, base + 60_000.0, base + 120_000.0];
    let added = sync.add_synced_visits(SYNCED, "Synced page", "remote-device-1", &times).await.ok();
    report.step("addSyncedVisits adds the visits", added == Some(3), json!({ "added": added }));
    let again = sync.add_synced_visits(SYNCED, "Synced page", "remote-device-1", &times).await.ok();
    report.step("the same visits again add nothing (no double count)", again == Some(0), json!({ "added": again }));
    let more = sync.add_synced_visits(SYNCED, "Synced page", "remote-device-1", &[times[0], base + 180_000.0]).await.ok();
    report.step("a call with one known and one new visit adds only the new one", more == Some(1), json!({ "added": more }));
    let other_device = sync.add_synced_visits(SYNCED, "Synced page", "remote-device-2", &[times[0]]).await.ok();
    report.step("another device's visit at the same time is its own visit", other_device == Some(1), json!({ "added": other_device }));
    let count = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{SYNCED}'}})).length)()"), 10).await;
    report.step("Chrome holds each of them once", count == Some(json!(5)), json!({ "visits": count }));
    // The same visits under another fragment of the page are the same visits (a page whose address changed its fragment is not put in twice).
    let variant = sync.add_synced_visits(&format!("{SYNCED}#moved"), "Synced page", "remote-device-1", &times).await.ok();
    report.step("the same visits under another fragment add nothing", variant == Some(0), json!({ "added": variant }));
    // Pages in one call: one answer per page, -1 for a page that is refused, a known visit counted as not new.
    let pages = [
        tabripple_core::sync_cdp::SyncedPage { url: "https://s3v-batch-a.example/".into(), title: "A".into(), originator: "remote-device-1".into(), visit_times: vec![base, base + 1_000.0] },
        tabripple_core::sync_cdp::SyncedPage { url: "file:///not-a-web-page".into(), title: "B".into(), originator: "remote-device-1".into(), visit_times: vec![base] },
        tabripple_core::sync_cdp::SyncedPage { url: SYNCED.into(), title: "Synced page".into(), originator: "remote-device-1".into(), visit_times: vec![times[0], base + 240_000.0] },
    ];
    let batch = sync.add_synced_pages(&pages).await.ok();
    report.step("addSyncedPages answers per page: new visits, refused, one known one new", batch == Some(vec![2, -1, 1]), json!({ "added": batch }));
    let batch_again = sync.add_synced_pages(&pages).await.ok();
    report.step("the same pages again add nothing (the refused one stays refused)", batch_again == Some(vec![0, -1, 0]), json!({ "added": batch_again }));
    report.step("an agent mark for a tab that does not exist is refused", sync.mark_agent_tab("NO-SUCH-TARGET", 1000).await.is_err(), "");
    // Put the scenario back as the steps below expect it: the batch's own page and its extra synced visit go (synced visits only).
    let removed = sync.delete_visits(None, None, Some(&["https://s3v-batch-a.example/".to_owned()]), true).await.ok();
    report.step("syncedOnly deletes the synced visits of a page and counts them", removed == Some(2), json!({ "deleted": removed }));
    let removed = sync.delete_visits(Some(base + 239_000.0), Some(base + 241_000.0), None, false).await.ok();
    report.step("a range of two seconds deletes exactly the one visit inside", removed == Some(1), json!({ "deleted": removed }));
    // The deletion events of the steps above are not the ones the steps below wait for.
    let _ = events.drain();

    // Reading.
    let own = sync.get_visits(None, None, true, None, false).await;
    let pages: Vec<_> = own.as_ref().map(|v| v.pages.iter().map(|p| (p.url.clone(), p.times.len())).collect()).unwrap_or_default();
    report.step("localOnly reads this device's visits, fragments apart, and not the phone's",
        pages.contains(&(LOCAL.to_owned(), 1)) && pages.contains(&(format!("{LOCAL}#y"), 1)) && pages.contains(&(OTHER.to_owned(), 1)) && !pages.iter().any(|(u, _)| u == SYNCED), json!({ "pages": pages.len(), "examined": own.as_ref().ok().map(|v| v.examined) }));
    let all = sync.get_visits(None, None, false, None, false).await;
    report.step("without localOnly the phone's visits are read too", all.as_ref().is_ok_and(|v| v.pages.iter().any(|p| p.url == SYNCED && p.times.len() == 5 && (p.times[0] - base).abs() < 1.0)), "");
    // Every stored visit of a page counts (a redirect parent or a hidden row would too; a window-free profile has none, so the answer is the same here).
    let every = sync.get_visits(None, None, false, None, true).await;
    report.step("everyVisit reads every stored visit, the phone's and this device's", every.as_ref().is_ok_and(|v| v.pages.iter().any(|p| p.url == SYNCED && p.times.len() == 5) && v.pages.iter().any(|p| p.url == LOCAL) && v.pages.iter().any(|p| p.url == format!("{LOCAL}#y"))), json!({ "pages": every.as_ref().ok().map(|v| v.pages.len()) }));
    let titled = all.as_ref().ok().and_then(|v| v.pages.iter().find(|p| p.url == SYNCED).map(|p| p.title.clone()));
    report.step("the title comes with the page", titled.as_deref() == Some("Synced page"), "");
    let local_time = own.as_ref().ok().and_then(|v| v.pages.iter().find(|p| p.url == OTHER)).and_then(|p| p.times.first().copied()).unwrap_or(0.0);
    report.step("a local visit's time is now", (local_time - now).abs() < 60_000.0, json!({ "off_ms": local_time - now }));
    let late = sync.get_visits(Some(local_time + 10_000.0), None, true, None, false).await;
    report.step("a lower bound after the visits leaves them out", late.as_ref().is_ok_and(|v| v.pages.is_empty()), "");
    let early = sync.get_visits(Some(base - 1000.0), Some(base + 90_000.0), false, None, false).await;
    report.step("both bounds cut the range (end exclusive)", early.as_ref().is_ok_and(|v| v.pages.iter().all(|p| p.url == SYNCED) && v.pages.iter().map(|p| p.times.len()).sum::<usize>() == 3), json!({ "got": early.as_ref().ok().map(|v| v.pages.iter().map(|p| p.times.len()).sum::<usize>()) }));

    // Deleting: an empty list is refused, a list that matches nothing deletes nothing, a page takes every fragment variant.
    report.step("an empty page list is refused", refused(sync.delete_visits(None, None, Some(&[]), false).await), "");
    report.step("a page list with a non-web address is refused", refused(sync.delete_visits(None, None, Some(&["file:///etc/hosts".to_owned()]), false).await), "");
    report.step("an empty range is refused", refused(sync.delete_visits(Some(5000.0), Some(5000.0), None, false).await), "");
    report.step("a page nobody visited deletes nothing and succeeds", sync.delete_visits(None, None, Some(&["https://s3v-nobody.example/".to_owned()]), false).await.ok() == Some(0), "");
    let still = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3v-',startTime:0,maxResults:100})).length)()", 10).await;
    report.step("so nothing went", still == Some(json!(4)), json!({ "pages": still }));
    let gone = sync.delete_visits(None, None, Some(&[LOCAL.to_owned()]), false).await;
    let mut page_event = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { page_event = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    let after = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3v-',startTime:0,maxResults:100})).map(h=>h.url))()", 10).await;
    let left: Vec<String> = after.as_ref().and_then(Value::as_array).map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    report.step("a page deletion takes the page with its fragment variant and nothing else", gone.as_ref().ok() == Some(&2) && left.len() == 2 && left.iter().any(|u| u == SYNCED) && left.iter().any(|u| u == OTHER), json!({ "left": left.len() }));
    report.step("its event is marked as the app's own", page_event.as_ref().is_some_and(|d| d.echo && !d.requested), json!({ "event": page_event.as_ref().map(|d| (d.echo, d.restricted, d.rangeless, d.restrict_urls.len())) }));
    report.step("the event says when it happened", page_event.as_ref().is_some_and(|d| (d.at - now).abs() < 120_000.0), json!({ "off_ms": page_event.as_ref().map(|d| d.at - now) }));

    // A range: the phone's first two visits.
    let (start, end) = (base - 1000.0, base + 90_000.0);
    let ranged = sync.delete_visits(Some(start), Some(end), None, false).await;
    let mut range_event = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { range_event = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    let rest = sync.get_visits(None, None, false, None, false).await.ok().and_then(|v| v.pages.into_iter().find(|p| p.url == SYNCED)).map(|p| p.times.len());
    report.step("a range deletion takes the visits inside and keeps those outside", ranged.as_ref().is_ok_and(|n| *n == 3) && rest == Some(2), json!({ "left": rest, "deleted": ranged.as_ref().ok() }));
    // The deletion names the visits it took (never a time range), so its event has no range to check; what matters is that it is the app's own.
    report.step("its event is the app's own too, not a request", range_event.as_ref().is_some_and(|d| d.echo && !d.requested), json!({ "event": range_event.as_ref().map(|d| (d.echo, d.requested)) }));

    // What the user does is not marked: deleteUrl (a deletion by address) and deleteRange.
    eval(cdp, &session, &format!("chrome.history.deleteUrl({{url:'{OTHER}'}}).then(()=>true)"), 10).await;
    let mut user_url = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { user_url = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("the user's deleteUrl is rangeless, lists the address and is not the app's own", user_url.as_ref().is_some_and(|d| d.rangeless && !d.echo && !d.expired && d.urls.iter().any(|u| u == OTHER)), json!({ "event": user_url.as_ref().map(|d| (d.rangeless, d.echo, d.urls.len())) }));
    eval(cdp, &session, &format!("chrome.history.deleteRange({{startTime:{},endTime:{}}}).then(()=>true)", base + 100_000.0, base + 200_000.0), 10).await;
    let mut user_range = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { user_range = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("the user's range deletion is not the app's own", user_range.as_ref().is_some_and(|d| !d.echo && !d.rangeless && !d.all_history), json!({ "event": user_range.as_ref().map(|d| (d.echo, d.rangeless, d.all_history)) }));
    report.step("and it is the request for the range (reported when it is made)", user_range.as_ref().is_some_and(|d| d.requested), "");
    // The deletion that follows the request for the same range is not reported again.
    let mut again = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { again = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(2), wait).await;
    report.step("the deletion that follows is not reported a second time", again.is_none(), json!({ "event": again.as_ref().map(|d| (d.requested, d.echo)) }));
    // A request for a range with nothing in it is reported all the same (nothing is deleted, so the history service would say nothing).
    eval(cdp, &session, &format!("chrome.history.deleteRange({{startTime:{},endTime:{}}}).then(()=>true)", base - 900_000_000.0, base - 800_000_000.0), 10).await;
    let mut empty_range = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { empty_range = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("a request to clear a range with no visits is reported, with the range", empty_range.as_ref().is_some_and(|d| d.requested && !d.echo && (d.begin - (base - 900_000_000.0)).abs() < 2.0 && (d.end - (base - 800_000_000.0)).abs() < 2.0), json!({ "event": empty_range.as_ref().map(|d| (d.requested, d.begin - (base - 900_000_000.0))) }));
    report.step("which is a clear of that range for the phones", empty_range.as_ref().map(tabripple_sync::history::clears_for).is_some_and(|c| c.len() == 1 && c[0].pages.is_none()), "");
    let clears = user_range.as_ref().map(tabripple_sync::history::clears_for).unwrap_or_default();
    report.step("which becomes one clear of that range", clears.len() == 1 && clears[0].pages.is_none() && clears[0].from.is_some_and(|f| (f as f64 - (base + 100_000.0)).abs() < 2.0) && clears[0].to as f64 <= base + 200_000.0, json!({ "clears": clears.len(), "to_off": clears.first().map(|c| c.to as f64 - (base + 200_000.0)) }));

    // Everything (the steps above left nothing, and a deletion that finds no visit is not an event: put one visit back).
    eval(cdp, &session, &format!("chrome.history.addUrl({{url:'{OTHER}'}}).then(()=>true)"), 10).await;
    let _ = events.drain();
    report.step("deleting everything succeeds and counts the visit", sync.delete_visits(None, None, None, false).await.ok() == Some(1), "");
    let mut all_event = None;
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { all_event = Some(d); break } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    report.step("and its event is the app's own", all_event.as_ref().is_some_and(|d| d.echo && !d.requested), json!({ "event": all_event.as_ref().map(|d| (d.echo, d.requested, d.all_history, d.rangeless, d.expired)) }));
    let empty = sync.get_visits(None, None, false, None, false).await;
    let every_empty = sync.get_visits(None, None, false, None, true).await;
    report.step("nothing is left", empty.as_ref().is_ok_and(|v| v.pages.is_empty()), "");
    report.step("and a read of every visit finds nothing either", every_empty.as_ref().is_ok_and(|v| v.pages.is_empty()), "");
    let _ = sync.disable().await;
}

/// A whole history round against the real browser: a detached client (no server), a phone's records injected the way a phone writes them, every
/// change to Chrome going through the real `TabRippleSync` calls. Fake addresses only.
async fn s3_engine(cdp: &Cdp, report: &mut Report, dir: PathBuf) {
    use tabripple_core::vault::Vault;
    use tabripple_sync::{Client, history::HistoryShadow};
    let sync = cdp.sync_channel();
    let Some(session) = bridge_worker(cdp, report).await else { return };
    if !history_allowed(cdp, &session, report).await { return }
    let now = tabripple_core::util::now_ms() as i64;
    let phone = "20000000-0000-4000-8000-0000000000aa";
    let (mut client, vault) = match Client::detached() { Ok(c) => (c, Vault::ephemeral()), Err(error) => return report.step("detached client", false, error.to_string()) };
    let replica = dir.join("engine.replica");
    // A detached client has no keyring: the record ids of this scenario are made with a fixed key (the records are injected, never validated).
    let key = [7u8; 32];
    let mut scan = None;
    let agent = tabripple_sync::history::AgentWindows::default();
    macro_rules! round {
        ($name:expr, $at:expr) => {{
            // A round is batches until nothing is left, as the worker runs them.
            let mut staged = 0;
            let mut batches = 0;
            loop {
                match tabripple_sync::history::sync_history(&mut client, &sync, &vault, &dir, &replica, &key, $at, &mut scan, &agent).await {
                    Ok(batch) => { staged += batch.staged; batches += 1; if !batch.more || batches > 40 { break } }
                    Err(error) => { report.step(&format!("round: {}", $name), false, error.to_string()); return }
                }
            }
            report.step(&format!("round: {}", $name), true, json!({ "staged": staged, "batches": batches }));
            staged
        }};
    }
    let mine = "https://s3e-mine.example/page";
    let theirs = "https://s3e-phone.example/read";
    let t = |ms: i64| format!("{ms:015}-00000-{phone}");
    let phone_visits = [now - 7_200_000, now - 3_600_000];
    let rec = tabripple_sync::history::phone_record_for_tests(&key, phone, theirs, &phone_visits, 9, &t(now - 60_000));
    client.inject_row(&rec.0, rec.1);
    // Two local visits of this Mac (made now, through the extension's API: real history rows).
    for url in [mine, &format!("{mine}#top")] { eval(cdp, &session, &format!("chrome.history.addUrl({{url:'{url}'}}).then(()=>true)"), 10).await; }
    // The very first round joins: the phone's visits come in, this Mac's go up.
    let staged = round!("first round", now);
    report.step("this Mac's visits are one staged record", staged == 1, "");
    let slot = client.history_records().values().find(|r| r.page == mine).and_then(|r| r.slots.get(client.device_id()).cloned());
    report.step("with the count of its own visits, fragments together", slot.as_ref().is_some_and(|s| s.count == 2 && s.visits.len() == 2), json!({ "slot": slot.as_ref().map(|s| (s.count, s.visits.len())) }));
    let foreign = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{theirs}'}})).map(v=>v.isLocal))()"), 10).await;
    report.step("the phone's visits are in Chrome and are not local", foreign == Some(json!([false, false])), json!({ "isLocal": foreign }));
    let found = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3e-phone',startTime:0,maxResults:10})).length)()", 10).await;
    report.step("and the history search finds the page", found == Some(json!(1)), "");
    client.accept_pending();
    // Rounds on an unchanged world write nothing and add nothing.
    let before = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3e-',startTime:0,maxResults:100})).map(h=>h.visitCount))()", 10).await;
    for i in 1..=3 { let quiet = round!(format!("quiet {i}"), now + i * 60_000); report.step(&format!("quiet {i} stages nothing"), quiet == 0 && client.pending_docs().is_empty(), ""); }
    let after = eval(cdp, &session, "(async()=>(await chrome.history.search({text:'s3e-',startTime:0,maxResults:100})).map(h=>h.visitCount))()", 10).await;
    report.step("and Chrome's visit counts did not move", before == after && before.is_some(), json!({ "before": before, "after": after }));
    // A phone's clear of its older visit: only that synced visit goes; this Mac's visits and the phone's later visit stay.
    let clear = tabripple_sync::history::phone_clear_for_tests(phone, None, now - 5_400_000, now - 1_000, &t(now - 1_000));
    client.inject_row(&clear.0, clear.1);
    round!("a phone's clear arrives", now + 300_000);
    let left = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{theirs}'}})).length)()"), 10).await;
    let mine_left = eval(cdp, &session, &format!("(async()=>(await chrome.history.getVisits({{url:'{mine}'}})).length)()"), 10).await;
    report.step("the clear took the phone's older visit and kept the later one", left == Some(json!(1)), json!({ "left": left }));
    report.step("and none of this Mac's visits (they are after the range)", mine_left == Some(json!(1)) || mine_left == Some(json!(2)), json!({ "left": mine_left }));
    // The user deletes a page in Chrome: the event becomes a clear, the slot empties, the record is a tombstone.
    let mut events = sync.events();
    let _ = sync.enable().await;
    eval(cdp, &session, &format!("chrome.history.deleteUrl({{url:'{mine}'}}).then(()=>true)"), 10).await;
    eval(cdp, &session, &format!("chrome.history.deleteUrl({{url:'{mine}#top'}}).then(()=>true)"), 10).await;
    // The events are read once both addresses are gone: the page is named only when no variant of it is left.
    let mut deletions = Vec::new();
    let wait = async { while let Some(Ok(event)) = events.next().await { if let SyncEvent::HistoryDeleted(d) = event { deletions.push(d); if deletions.len() == 2 { break } } } };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
    let _ = sync.disable().await;
    let mut specs = Vec::new();
    for d in &deletions { specs.extend(tabripple_sync::history::clears_from(&sync, d, now + 600_000, &Default::default()).await); }
    report.step("the user's deletion of the page and its fragment variant is one clear of the page, and not of the variant", specs.len() == 1 && specs[0].pages.as_deref() == Some(&[mine.to_owned()][..]), json!({ "clears": specs.len(), "events": deletions.len() }));
    let mut shadow = HistoryShadow::default();
    let _ = client.stage_history_clears(&specs, &mut shadow, now + 600_000);
    round!("after the user's deletion", now + 600_000);
    let record = client.history_records().into_values().find(|r| r.page == mine);
    report.step("this Mac's slot of the page is empty and the record is a tombstone", record.as_ref().is_some_and(|r| r.is_dead() && r.slots.get(client.device_id()).is_none_or(|s| s.count == 0)), "");
    report.step("the phone's record is untouched", client.history_records().values().any(|r| r.page == theirs && !r.is_dead()), "");
}

/// Writes one fake login and leaves it for a restart (`add`), or reads it back after a restart and removes it (`!add`).
async fn persist(sync: &SyncCdp, report: &mut Report, add: bool) {
    let entry = login("persist@example.test", "FAKE-PW-persisted");
    if add {
        report.step("add before quit", sync.add_login(&entry).await.is_ok(), "");
    } else {
        let found = find(sync, &entry.key()).await;
        report.step("login survived the restart with its password", found.as_ref().is_some_and(|l| l.password_value == "FAKE-PW-persisted" && l.note == entry.note), "");
        report.step("remove after restart", sync.remove_login(&entry.key(), &row_digest(&entry)).await.is_ok_and(|r| r), "");
    }
}

/// S5: the default search engine through `TemplateURLService`: read, set by prepopulate id (the profile's own list and engines only the full list
/// has), the precondition, an unknown id, and the `defaultSearchChanged` event. Engine names are public product names, not user data.
async fn s5(sync: &SyncCdp, report: &mut Report) {
    let refused = |r: tabripple_core::error::Result<()>| matches!(r, Err(tabripple_core::error::Error::Protocol { .. }));
    report.step("bridge has the search revision", sync.revision().await.ok().flatten().is_some_and(|r| r >= tabripple_core::sync_cdp::REVISION_SEARCH), "");
    let mut events = sync.events();
    if let Err(error) = sync.enable().await { return report.step("enable events", false, error.to_string()) }
    let start = match sync.get_default_search().await {
        Ok(engine) => engine,
        Err(error) => return report.step("read the default engine", false, error.to_string()),
    };
    report.step("read the default engine", true, json!({ "id": start.prepopulate_id, "name": start.name, "keyword": start.keyword, "managed": start.managed }));
    report.step("a fresh profile's default is not managed", !start.managed, "");
    let mut current = start.prepopulate_id;
    // Google 1, Naver 67, Daum 68, Bing 3, Brave 109 are the Korean list; DuckDuckGo 92 and Ecosia 101 are not in it.
    for (name, id) in [("Naver", 67), ("Daum", 68), ("Bing", 3), ("Brave", 109), ("DuckDuckGo", 92), ("Ecosia", 101), ("Google", 1)] {
        let set = sync.set_default_search(id, current).await;
        let set_ok = set.is_ok();
        let after = sync.get_default_search().await.ok();
        report.step(&format!("set {name} ({id})"), set_ok && after.as_ref().and_then(|e| e.prepopulate_id) == Some(id),
            json!({ "result": set.err().map(|e| e.to_string()), "now": after.as_ref().and_then(|e| e.prepopulate_id), "name": after.as_ref().and_then(|e| e.name.clone()) }));
        if set_ok && current != Some(id) {
            report.step(&format!("event: defaultSearchChanged {name}"), event_seen(&mut events, |e| matches!(e, SyncEvent::DefaultSearchChanged { prepopulate_id: Some(got), .. } if *got == id)).await, "");
        }
        current = after.and_then(|e| e.prepopulate_id);
    }
    // Same value again: a success and no change.
    report.step("setting the current default again succeeds", sync.set_default_search(1, Some(1)).await.is_ok(), "");
    // Precondition: the caller read another default than the one in place.
    let refused_change = sync.set_default_search(68, Some(67)).await;
    report.step("a stale expectation is refused", refused(refused_change), "");
    report.step("the refused write changed nothing", sync.get_default_search().await.ok().and_then(|e| e.prepopulate_id) == Some(1), "");
    report.step("an unknown id is refused", refused(sync.set_default_search(99_999, None).await), "");
    report.step("an invalid id is refused", refused(sync.set_default_search(0, None).await), "");
    report.step("the refused writes changed nothing", sync.get_default_search().await.ok().and_then(|e| e.prepopulate_id) == Some(1), "");
    let _ = sync.disable().await;
}

/// The default search engine projection against the real browser: a detached client (no server), records injected the way a phone writes them,
/// and every Chrome change going through the real `TabRippleSync` calls.
async fn s5_engine(chrome: &SyncCdp, report: &mut Report, dir: PathBuf) {
    use tabripple_core::vault::Vault;
    use tabripple_sync::{Client, setting::SEARCH_ENGINE_ID};
    let now = tabripple_core::util::now_ms() as i64;
    let phone = "20000000-0000-4000-8000-0000000000aa";
    let record = |value: &str, ms: i64| json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"key": "search.engine", "value": {"v": value, "t": format!("{ms:015}-00000-{phone}")}}});
    let (mut client, vault) = match Client::detached() { Ok(c) => (c, Vault::ephemeral()), Err(error) => return report.step("detached client", false, error.to_string()) };
    let replica = dir.join("engine.replica");
    macro_rules! round {
        ($name:expr) => {{
            match crate::sync_app::sync_search(&mut client, chrome, &vault, &dir, &replica).await {
                Ok(()) => report.step(&format!("round: {}", $name), true, ""),
                Err(error) => { report.step(&format!("round: {}", $name), false, error.to_string()); return }
            }
        }};
    }
    let local = || async { chrome.get_default_search().await.ok().and_then(|e| e.prepopulate_id) };
    let pending_value = |client: &Client| client.pending_docs().get(SEARCH_ENGINE_ID).map(|d| d["rec"]["value"]["v"].as_str().unwrap_or("").to_owned());
    let start = local().await;
    report.step("start", start.is_some(), json!({ "id": start }));
    let start = start.unwrap_or(1);
    if start != 1 { let _ = chrome.set_default_search(1, Some(start)).await; }

    // 1. No record: Chrome's Google is staged in the shared shape.
    round!("first round, no record");
    let doc = client.pending_docs().get(SEARCH_ENGINE_ID).cloned().unwrap_or(Value::Null);
    report.step("Google is staged as the shared shape", doc["rec"]["key"] == "search.engine" && doc["rec"]["value"]["v"] == "google" && doc["readMin"] == 2 && doc["writeMin"] == 2, "");
    client.accept_pending();
    round!("quiet");
    report.step("a quiet round stages and changes nothing", pending_value(&client).is_none() && local().await == Some(1), "");

    // 2. A phone picks Naver: Chrome follows.
    client.inject_row(SEARCH_ENGINE_ID, record("naver", now + 60_000));
    round!("a phone picks Naver");
    report.step("Chrome follows the phone to Naver", local().await == Some(67) && pending_value(&client).is_none(), "");

    // 3. The user picks Daum in Chrome: it is staged with a later clock than the phone's.
    report.step("the user picks Daum in Chrome", chrome.set_default_search(68, Some(67)).await.is_ok(), "");
    round!("the user's choice");
    let staged = client.pending_docs().get(SEARCH_ENGINE_ID).cloned().unwrap_or(Value::Null);
    report.step("Daum is staged and clocked after the phone's record", staged["rec"]["value"]["v"] == "daum"
        && staged["rec"]["value"]["t"].as_str().unwrap_or("") > format!("{:015}-00000-{phone}", now + 60_000).as_str(), "");
    client.accept_pending();

    // 4. Brave is not a shared engine: nothing is staged, the record keeps Daum, Chrome keeps Brave across rounds.
    report.step("the user picks Brave in Chrome", chrome.set_default_search(109, Some(68)).await.is_ok(), "");
    round!("Brave");
    round!("Brave again");
    report.step("Brave is never staged over the phone's engine", pending_value(&client).is_none() && client.search_engine().is_some_and(|e| e.value == "daum") && local().await == Some(109), "");

    // 5. A later phone choice still reaches a Mac that is on Brave.
    client.inject_row(SEARCH_ENGINE_ID, record("bing", now + 120_000));
    round!("a phone picks Bing");
    report.step("Chrome follows the phone from Brave to Bing", local().await == Some(3), "");

    // 6. A record that says `other` or an unknown value changes nothing.
    client.inject_row(SEARCH_ENGINE_ID, record("other", now + 180_000));
    round!("a phone says other");
    client.inject_row(SEARCH_ENGINE_ID, record("future-engine", now + 240_000));
    round!("a value this client does not know");
    report.step("neither moved Chrome", local().await == Some(3), "");

    // 7. A managed default is left alone: nothing to test here without a policy; the bridge reports `managed` (checked in `s5`).
    let _ = chrome.set_default_search(1, Some(3)).await;
}

const PERSIST_GUID: &str = "0b5f7c1e-6a1d-4c47-9f0a-3d1b2c4e5f60";
const KOREAN_ADDRESS: [(&str, &str); 6] = [
    ("ADDRESS_HOME_COUNTRY", "KR"), ("NAME_FULL", "홍길동"), ("ADDRESS_HOME_STREET_ADDRESS", "서울특별시 강남구 테헤란로 123 4층"),
    ("ADDRESS_HOME_ZIP", "06236"), ("PHONE_HOME_WHOLE_NUMBER", "010-1234-5678"), ("EMAIL_ADDRESS", "hong@example.test"),
];

fn address_fields(pairs: &[(&str, &str)]) -> Vec<AddressField> { pairs.iter().map(|(n, v)| AddressField::new(n, v)).collect() }

/// S6: the address store through `AddressDataManager`: read, add (a Korean address), edit only some fields, the precondition, clearing a field, a
/// second profile without a country, text normalization (decomposed Hangul, spaces), limits, removal, events. Every value is fake.
/// Step lines carry booleans and field names, never values.
async fn s6(sync: &SyncCdp, report: &mut Report) {
    let refused = |r: tabripple_core::error::Result<tabripple_core::sync_cdp::Address>| matches!(r, Err(tabripple_core::error::Error::Protocol { .. }));
    report.step("bridge has the address revision", sync.revision().await.ok().flatten().is_some_and(|r| r >= tabripple_core::sync_cdp::REVISION_ADDRESS), "");
    let mut events = sync.events();
    if let Err(error) = sync.enable().await { return report.step("enable events", false, error.to_string()) }
    let baseline = match sync.get_addresses().await {
        Ok(list) => list.len(),
        Err(error) => return report.step("baseline read", false, error.to_string()),
    };
    report.step("baseline read", true, json!({ "count": baseline }));
    let guid = "6f1c0e9a-1111-4222-8333-444455556666";
    let find = |list: Vec<tabripple_core::sync_cdp::Address>, guid: &str| list.into_iter().find(|a| a.guid == guid);

    // Add a Korean address with all six fields and see what reads back.
    let saved = sync.save_address(guid, &address_fields(&KOREAN_ADDRESS), None).await;
    report.step("add a Korean address", saved.is_ok(), saved.as_ref().err().map(|e| e.to_string()));
    let Ok(saved) = saved else { return };
    let same: Vec<_> = KOREAN_ADDRESS.iter().map(|(name, value)| json!({ "field": name, "readsBackExactly": saved.get(name) == *value })).collect();
    report.step("every field reads back exactly as written", KOREAN_ADDRESS.iter().all(|(name, value)| saved.get(name) == *value), same);
    report.step("the profile is listed with its guid", sync.get_addresses().await.ok().and_then(|l| find(l, guid)).is_some_and(|a| a.get("NAME_FULL") == "홍길동"), "");
    report.step("event: addressesChanged after the add", event_seen(&mut events, |e| matches!(e, SyncEvent::AddressesChanged)).await, "");
    report.step("count after add", sync.get_addresses().await.ok().map(|l| l.len()) == Some(baseline + 1), "");
    report.step("modification date is set", saved.date_modified > 1_700_000_000_000.0, "");

    // Edit only the phone: the other five fields are untouched, and the precondition names the old value.
    let phone_old = address_fields(&[("PHONE_HOME_WHOLE_NUMBER", "010-1234-5678")]);
    let edited = sync.save_address(guid, &address_fields(&[("PHONE_HOME_WHOLE_NUMBER", "010-9999-0000")]), Some(&phone_old)).await;
    report.step("edit only the phone", edited.as_ref().is_ok_and(|a| a.get("PHONE_HOME_WHOLE_NUMBER") == "010-9999-0000"), edited.as_ref().err().map(|e| e.to_string()));
    let after = sync.get_addresses().await.ok().and_then(|l| find(l, guid));
    report.step("the other fields were kept", after.as_ref().is_some_and(|a| KOREAN_ADDRESS.iter().filter(|(n, _)| *n != "PHONE_HOME_WHOLE_NUMBER").all(|(n, v)| a.get(n) == *v)), "");
    report.step("a stale expectation is refused", refused(sync.save_address(guid, &address_fields(&[("PHONE_HOME_WHOLE_NUMBER", "010-1111-1111")]), Some(&phone_old)).await), "");
    report.step("the refused edit changed nothing", sync.get_addresses().await.ok().and_then(|l| find(l, guid)).is_some_and(|a| a.get("PHONE_HOME_WHOLE_NUMBER") == "010-9999-0000"), "");
    report.step("an expectation for a missing profile is refused", refused(sync.save_address("6f1c0e9a-9999-4222-8333-444455556666", &address_fields(&[("ADDRESS_HOME_ZIP", "1")]), Some(&phone_old)).await), "");

    // Clear a field.
    let cleared = sync.save_address(guid, &address_fields(&[("EMAIL_ADDRESS", "")]), None).await;
    report.step("clear the email", cleared.as_ref().is_ok_and(|a| a.get("EMAIL_ADDRESS").is_empty() && a.get("NAME_FULL") == "홍길동"), cleared.as_ref().err().map(|e| e.to_string()));

    // Changing the country of an existing profile keeps the other fields.
    let moved = sync.save_address(guid, &address_fields(&[("ADDRESS_HOME_COUNTRY", "US")]), None).await;
    report.step("change the country", moved.as_ref().is_ok_and(|a| a.get("ADDRESS_HOME_COUNTRY") == "US" && a.get("ADDRESS_HOME_ZIP") == "06236"), moved.as_ref().err().map(|e| e.to_string()));
    let back = sync.save_address(guid, &address_fields(&[("ADDRESS_HOME_COUNTRY", "KR")]), None).await;
    report.step("change the country back", back.as_ref().is_ok_and(|a| a.get("ADDRESS_HOME_COUNTRY") == "KR"), "");

    // A profile without a country (the settings page's legacy model) and with fewer fields.
    let second = "6f1c0e9a-2222-4222-8333-444455556666";
    let bare = sync.save_address(second, &address_fields(&[("NAME_FULL", "김 철수"), ("PHONE_HOME_WHOLE_NUMBER", "+82 10 5555 6666")]), None).await;
    report.step("add a profile without a country", bare.as_ref().is_ok_and(|a| a.get("NAME_FULL") == "김 철수" && a.get("PHONE_HOME_WHOLE_NUMBER") == "+82 10 5555 6666"), json!({ "country": bare.as_ref().ok().map(|a| a.get("ADDRESS_HOME_COUNTRY").to_owned()) }));

    // Text: decomposed Hangul and surrounding spaces. The bridge trims; it must not otherwise change the text.
    let third = "6f1c0e9a-3333-4222-8333-444455556666";
    let decomposed = "\u{1112}\u{1169}\u{11BC}\u{1100}\u{1175}\u{11AF}\u{1103}\u{1169}\u{11BC}";
    let name = sync.save_address(third, &address_fields(&[("NAME_FULL", &format!("  {decomposed}  ")), ("ADDRESS_HOME_STREET_ADDRESS", "A  B\nC")]), None).await;
    report.step("surrounding spaces are trimmed", name.as_ref().is_ok_and(|a| a.get("NAME_FULL") == decomposed), "");
    report.step("decomposed Hangul is stored as given (no NFC)", name.as_ref().is_ok_and(|a| a.get("NAME_FULL").chars().count() == decomposed.chars().count()), "");
    report.step("inner spaces and a line break are kept", name.as_ref().is_ok_and(|a| a.get("ADDRESS_HOME_STREET_ADDRESS") == "A  B\nC"), json!({ "street": name.as_ref().ok().map(|a| a.get("ADDRESS_HOME_STREET_ADDRESS").escape_debug().to_string()) }));
    // The same content under another guid: autofill drops an identical add.
    let twin = sync.save_address("6f1c0e9a-4444-4222-8333-444455556666", &address_fields(&KOREAN_ADDRESS.map(|(n, v)| if n == "PHONE_HOME_WHOLE_NUMBER" { (n, "010-9999-0000") } else if n == "EMAIL_ADDRESS" { (n, "") } else { (n, v) })), None).await;
    report.step("an identical profile under another guid", true, json!({ "result": if twin.is_ok() { "added" } else { "refused" }, "error": twin.as_ref().err().map(|e| e.to_string()) }));

    // Refusals.
    let long = "가".repeat(1500);
    report.step("a 1,500-character (4,500-byte) value is refused", refused(sync.save_address("6f1c0e9a-5555-4222-8333-444455556666", &address_fields(&[("NAME_FULL", &long)]), None).await), "");
    let kb = "a".repeat(1024);
    let ok = sync.save_address("6f1c0e9a-6666-4222-8333-444455556666", &address_fields(&[("NAME_FULL", "긴 값"), ("ADDRESS_HOME_STREET_ADDRESS", &kb)]), None).await;
    report.step("a 1,024-byte value is accepted and read back whole", ok.as_ref().is_ok_and(|a| a.get("ADDRESS_HOME_STREET_ADDRESS") == kb), ok.as_ref().err().map(|e| e.to_string()));
    report.step("an unknown field name is refused", refused(sync.save_address("6f1c0e9a-7777-4222-8333-444455556666", &address_fields(&[("NAME_FIRST", "x")]), None).await), "");
    report.step("a bad guid is refused", refused(sync.save_address("not-a-uuid", &address_fields(&[("NAME_FULL", "x")]), None).await), "");
    report.step("a bad country is refused", refused(sync.save_address("6f1c0e9a-8888-4222-8333-444455556666", &address_fields(&[("ADDRESS_HOME_COUNTRY", "KOR")]), None).await), "");

    // Removal.
    for (label, id) in [("Korean profile", guid), ("profile without a country", second), ("text profile", third), ("1,024-byte profile", "6f1c0e9a-6666-4222-8333-444455556666")] {
        let listed = sync.get_addresses().await.ok().and_then(|l| find(l, id));
        let current = listed.as_ref().map(|a| address_fields(&[("NAME_FULL", a.get("NAME_FULL"))]));
        let stale = address_fields(&[("NAME_FULL", "someone else")]);
        if id == guid {
            report.step("remove with a stale expectation is refused", sync.remove_address(id, Some(&stale)).await.is_err(), "");
            report.step("the refused remove left the profile", sync.get_addresses().await.ok().and_then(|l| find(l, id)).is_some(), "");
        }
        let removed = sync.remove_address(id, current.as_deref()).await;
        report.step(&format!("remove {label}"), removed.as_ref().is_ok_and(|r| *r), removed.as_ref().err().map(|e| e.to_string()));
        report.step(&format!("{label} is gone"), sync.get_addresses().await.ok().and_then(|l| find(l, id)).is_none(), "");
    }
    report.step("a second remove reports nothing removed", sync.remove_address(guid, None).await.ok() == Some(false), "");
    // The twin (if autofill took it) and any other leftovers.
    for leftover in sync.get_addresses().await.unwrap_or_default().into_iter().filter(|a| a.guid.starts_with("6f1c0e9a-")) { let _ = sync.remove_address(&leftover.guid, None).await; }
    report.step("count back to the baseline", sync.get_addresses().await.ok().map(|l| l.len()) == Some(baseline), "");
    let _ = sync.disable().await;
}

/// The address projection against the real browser: a detached client (no server), records injected the way a phone writes them, and every
/// Chrome change going through the real `TabRippleSync` calls. Every value is fake.
async fn s6_engine(chrome: &SyncCdp, report: &mut Report, dir: PathBuf) {
    use tabripple_core::vault::Vault;
    use tabripple_sync::Client;
    let now = tabripple_core::util::now_ms() as i64;
    let phone = "20000000-0000-4000-8000-0000000000aa";
    let t = |ms: i64| format!("{ms:015}-00000-{phone}");
    let record = |fields: &[(&str, &str, i64)], deleted: Option<i64>| {
        let mut rec = json!({"fields": fields.iter().map(|(n, v, at)| (n.to_string(), json!({"v": v, "t": t(*at)}))).collect::<serde_json::Map<_, _>>(), "lastUsedAt": 0});
        if let Some(at) = deleted { rec["deleted"] = json!(t(at)); }
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": rec})
    };
    let (mut client, vault) = match Client::detached() { Ok(c) => (c, Vault::ephemeral()), Err(error) => return report.step("detached client", false, error.to_string()) };
    let replica = dir.join("engine.replica");
    macro_rules! round {
        ($name:expr, $at:expr) => {{
            match crate::sync_app::sync_addresses(&mut client, chrome, &vault, &dir, &replica, $at).await {
                Ok(staged) => { report.step(&format!("round: {}", $name), true, json!({ "staged": staged })); staged }
                Err(error) => { report.step(&format!("round: {}", $name), false, error.to_string()); return }
            }
        }};
    }
    let profile = |guid: &str| { let guid = guid.to_owned(); async move { chrome.get_addresses().await.ok().and_then(|l| l.into_iter().find(|a| a.guid == guid)) } };
    let (g1, g2, g3) = ("5e000000-0000-4000-8000-000000000001", "5e000000-0000-4000-8000-000000000002", "5e000000-0000-4000-8000-000000000003");
    let r4 = "5e000000-0000-4000-8000-000000000004";
    let base = now - 3_600_000;

    // 1. A Korean address saved in Chrome becomes a staged record in the shared shape.
    report.step("seed Chrome", chrome.save_address(g1, &address_fields(&KOREAN_ADDRESS), None).await.is_ok(), "");
    round!("a Chrome address", base);
    let rec = client.pending_docs().get(&format!("ad.{g1}")).map(|d| d["rec"].clone()).unwrap_or(Value::Null);
    report.step("staged record has the shared shape", rec["fields"].as_object().is_some_and(|f| f.len() == 6) && rec["fields"]["NAME_FULL"]["v"] == "홍길동" && rec["fields"]["ADDRESS_HOME_COUNTRY"]["v"] == "KR"
        && rec["fields"]["PHONE_HOME_WHOLE_NUMBER"]["v"] == "010-1234-5678" && rec["lastUsedAt"].is_i64() && rec.get("deleted").is_none(), "");
    client.accept_pending();
    let quiet = round!("quiet", base + 300_000);
    report.step("a quiet round stages nothing and changes nothing", quiet == 0 && client.pending_docs().is_empty(), "");

    // 2. An address from a phone is added to Chrome with its guid.
    client.inject_row(&format!("ad.{g2}"), record(&[("NAME_FULL", "김철수", now - 60_000), ("PHONE_HOME_WHOLE_NUMBER", "+82 10 5555 6666", now - 60_000), ("ADDRESS_HOME_STREET_ADDRESS", "부산광역시 해운대구", now - 60_000)], None));
    round!("an address from a phone", now);
    let got = profile(g2).await;
    report.step("Chrome got the phone's address as written", got.as_ref().is_some_and(|a| a.get("NAME_FULL") == "김철수" && a.get("PHONE_HOME_WHOLE_NUMBER") == "+82 10 5555 6666" && a.get("ADDRESS_HOME_STREET_ADDRESS") == "부산광역시 해운대구" && a.get("EMAIL_ADDRESS").is_empty()), "");
    let quiet = round!("quiet after the add", now + 1000);
    report.step("and the next round is quiet", quiet == 0 && client.pending_docs().is_empty(), "");

    // 3. A phone changes only the zip: Chrome changes only the zip.
    let mut doc = record(&KOREAN_ADDRESS.map(|(n, v)| (n, v, now - 3_000_000)), None);
    doc["rec"]["fields"]["ADDRESS_HOME_ZIP"] = json!({"v": "13529", "t": t(now + 60_000)});
    client.inject_row(&format!("ad.{g1}"), doc);
    round!("a phone changes the zip", now + 70_000);
    let got = profile(g1).await;
    report.step("Chrome follows the zip and keeps every other field", got.as_ref().is_some_and(|a| a.get("ADDRESS_HOME_ZIP") == "13529" && KOREAN_ADDRESS.iter().filter(|(n, _)| *n != "ADDRESS_HOME_ZIP").all(|(n, v)| a.get(n) == *v)), "");

    // 4. The user edits the phone in Chrome: only the phone's clock moves in the staged record.
    report.step("the user edits the phone in Chrome", chrome.save_address(g1, &address_fields(&[("PHONE_HOME_WHOLE_NUMBER", "010-9999-0000")]), Some(&address_fields(&[("PHONE_HOME_WHOLE_NUMBER", "010-1234-5678")]))).await.is_ok(), "");
    round!("the user's edit", now + 140_000);
    let rec = client.pending_docs().get(&format!("ad.{g1}")).map(|d| d["rec"].clone()).unwrap_or(Value::Null);
    let clock = |name: &str| rec["fields"][name]["t"].as_str().unwrap_or("").to_owned();
    report.step("only the phone was restamped", rec["fields"]["PHONE_HOME_WHOLE_NUMBER"]["v"] == "010-9999-0000" && clock("PHONE_HOME_WHOLE_NUMBER") > t(now + 70_000)
        && clock("NAME_FULL") == t(now - 3_000_000) && clock("ADDRESS_HOME_ZIP") == t(now + 60_000), "");
    client.accept_pending();

    // 5. A phone deletes the second address: Chrome removes it.
    client.inject_row(&format!("ad.{g2}"), record(&[("NAME_FULL", "김철수", now - 60_000), ("PHONE_HOME_WHOLE_NUMBER", "+82 10 5555 6666", now - 60_000), ("ADDRESS_HOME_STREET_ADDRESS", "부산광역시 해운대구", now - 60_000)], Some(now + 200_000)));
    round!("a phone deletes an address", now + 210_000);
    report.step("Chrome removed it", profile(g2).await.is_none(), "");

    // 6. The user deletes the first address in Chrome: a tombstone is staged.
    report.step("the user deletes the address in Chrome", chrome.remove_address(g1, None).await.ok() == Some(true), "");
    round!("the user's deletion", now + 280_000);
    let tomb = client.pending_docs().get(&format!("ad.{g1}")).map(|d| d["rec"]["deleted"].is_string()).unwrap_or(false);
    report.step("a tombstone is staged", tomb, "");
    client.accept_pending();

    // 7. An address saved in Chrome that is the same as a phone's record after normalization is that address, not a second one.
    client.inject_row(&format!("ad.{r4}"), record(&[("NAME_FULL", "박영희", now - 30_000), ("EMAIL_ADDRESS", "PARK@EXAMPLE.TEST", now - 30_000), ("PHONE_HOME_WHOLE_NUMBER", "010 2222 3333", now - 30_000)], None));
    report.step("the same address saved in Chrome, written a little differently", chrome.save_address(g3, &address_fields(&[("NAME_FULL", "박영희"), ("EMAIL_ADDRESS", "park@example.test"), ("PHONE_HOME_WHOLE_NUMBER", "010-2222-3333")]), None).await.is_ok(), "");
    let before = chrome.get_addresses().await.map(|l| l.len()).ok();
    round!("the same address", now + 300_000);
    report.step("no second record and no second Chrome profile", client.pending_docs().is_empty() && chrome.get_addresses().await.map(|l| l.len()).ok() == before, "");

    // 8. A phone's free-text country: a known name is written as its two-letter code and one that is no country is left out; the address is never refused as a whole.
    let (r5, r6) = ("5e000000-0000-4000-8000-000000000005", "5e000000-0000-4000-8000-000000000006");
    client.inject_row(&format!("ad.{r5}"), record(&[("NAME_FULL", "이영희", now - 20_000), ("ADDRESS_HOME_COUNTRY", "South Korea", now - 20_000), ("ADDRESS_HOME_ZIP", "06236", now - 20_000)], None));
    client.inject_row(&format!("ad.{r6}"), record(&[("NAME_FULL", "최민수", now - 20_000), ("ADDRESS_HOME_COUNTRY", "Narnia", now - 20_000), ("ADDRESS_HOME_ZIP", "13529", now - 20_000)], None));
    round!("free-text countries", now + 400_000);
    let (a5, a6) = (profile(r5).await, profile(r6).await);
    report.step("a known country name was written as its code", a5.as_ref().is_some_and(|a| a.get("ADDRESS_HOME_COUNTRY") == "KR" && a.get("NAME_FULL") == "이영희" && a.get("ADDRESS_HOME_ZIP") == "06236"), "");
    report.step("a country that is no country was left out and the rest of the address went in", a6.as_ref().is_some_and(|a| a.get("NAME_FULL") == "최민수" && a.get("ADDRESS_HOME_ZIP") == "13529"), json!({ "country": a6.as_ref().map(|a| a.get("ADDRESS_HOME_COUNTRY").to_owned()) }));
    let quiet = round!("quiet after the countries", now + 500_000);
    report.step("and the next round is quiet (the records keep the phone's text)", quiet == 0 && client.pending_docs().is_empty(), "");

    // Cleanup.
    for guid in [g1, g2, g3, r4, r5, r6] { let _ = chrome.remove_address(guid, None).await; }
}

/// S6 across a restart: add a profile, quit; the next run reads it back whole and removes it.
async fn s6_persist(sync: &SyncCdp, report: &mut Report, add: bool) {
    if add {
        let saved = sync.save_address(PERSIST_GUID, &address_fields(&KOREAN_ADDRESS), None).await;
        report.step("add before quit", saved.is_ok(), saved.err().map(|e| e.to_string()));
    } else {
        let found = sync.get_addresses().await.ok().and_then(|l| l.into_iter().find(|a| a.guid == PERSIST_GUID));
        report.step("the profile survived the restart with every field", found.as_ref().is_some_and(|a| KOREAN_ADDRESS.iter().all(|(n, v)| a.get(n) == *v)), "");
        report.step("remove after restart", sync.remove_address(PERSIST_GUID, None).await.ok() == Some(true), "");
    }
}

/// S5 across a restart: set Naver, quit; the next run reads it back and restores Google.
async fn s5_persist(sync: &SyncCdp, report: &mut Report, set: bool) {
    if set {
        let current = sync.get_default_search().await.ok().and_then(|e| e.prepopulate_id);
        report.step("set Naver before quit", sync.set_default_search(67, current).await.is_ok(), "");
    } else {
        let now = sync.get_default_search().await.ok().and_then(|e| e.prepopulate_id);
        report.step("Naver is still the default after the restart", now == Some(67), json!({ "id": now }));
        report.step("restore Google", sync.set_default_search(1, now).await.is_ok(), "");
    }
}

wrap_task! {
    struct QuitLoop;

    impl Task {
        fn execute(&self) {
            quit_message_loop();
        }
    }
}

fn quit_later() {
    // Give the last store write a moment before the loop ends.
    std::thread::sleep(Duration::from_millis(1500));
    let mut task = QuitLoop::new();
    post_task(ThreadId::UI, Some(&mut task));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spike_runs_only_on_a_named_scratch_folder_and_never_on_the_installed_profile() {
        let tmp = std::env::temp_dir().join(format!("spike-guard-{}", std::process::id()));
        let home = tmp.join("home");
        let installed = home.join("Library/Application Support/TabRipple Desktop");
        std::fs::create_dir_all(&installed).unwrap();
        let roots = [tmp.clone(), PathBuf::from("/private/tmp")];
        let ok = tmp.join("scratch-profile");
        assert_eq!(scratch_profile_problem(&ok, true, &roots, &installed), None);
        // Not named on purpose: the default profile is the installed one.
        assert!(scratch_profile_problem(&ok, false, &roots, &installed).is_some());
        // The installed app's folder, a folder inside it, and one that holds it.
        assert!(scratch_profile_problem(&installed, true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(&installed.join("Default"), true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(&home, true, &roots, &installed).is_some());
        // Outside every scratch root, the root itself, a relative path, a `..` escape.
        assert!(scratch_profile_problem(Path::new("/Users/someone/Documents/profile"), true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(&tmp, true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(Path::new("scratch"), true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(&tmp.join("scratch/../../escape"), true, &roots, &installed).is_some());
        // A symbolic link in a scratch folder that points at the installed profile is the installed profile.
        let link = tmp.join("link-to-installed");
        std::os::unix::fs::symlink(&installed, &link).unwrap();
        assert!(scratch_profile_problem(&link, true, &roots, &installed).is_some());
        assert!(scratch_profile_problem(&link.join("Default"), true, &roots, &installed).is_some());
        // And a link out of the scratch area to a folder elsewhere is not scratch either.
        let elsewhere = home.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let out = tmp.join("link-out");
        std::os::unix::fs::symlink(&elsewhere, &out).unwrap();
        let roots_inner = [tmp.join("only-here")];
        std::fs::create_dir_all(&roots_inner[0]).unwrap();
        std::os::unix::fs::symlink(&elsewhere, roots_inner[0].join("sneaky")).unwrap();
        assert!(scratch_profile_problem(&roots_inner[0].join("sneaky"), true, &roots_inner, &installed.join("nowhere")).is_some());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_spike_folder_is_one_the_runner_made_and_marked() {
        let tmp = std::env::temp_dir().join(format!("spike-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fresh = tmp.join("a/b/profile");
        // Absent: made now, with the marker; the same folder is accepted again (a restart check in one profile).
        claim_scratch_folder(&fresh).unwrap();
        assert!(fresh.join(MARKER).is_file());
        claim_scratch_folder(&fresh).unwrap();
        // A folder someone else made is refused, empty or full.
        let empty = tmp.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(claim_scratch_folder(&empty).is_err());
        let full = tmp.join("full");
        std::fs::create_dir_all(full.join("Default")).unwrap();
        assert!(claim_scratch_folder(&full).is_err());
        assert!(!full.join(MARKER).exists() && !empty.join(MARKER).exists(), "a refused folder is left untouched");
        // A marker with other content is not the runner's.
        let forged = tmp.join("forged");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(forged.join(MARKER), "anything").unwrap();
        assert!(claim_scratch_folder(&forged).is_err());
        // A file or a link where the folder should be.
        let file = tmp.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(claim_scratch_folder(&file).is_err());
        let link = tmp.join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(claim_scratch_folder(&link).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn history_is_deleted_only_in_a_marked_profile_with_no_history_of_its_own() {
        let tmp = std::env::temp_dir().join(format!("spike-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let made = tmp.join("made");
        claim_scratch_folder(&made).unwrap();
        let unmarked = tmp.join("unmarked");
        std::fs::create_dir_all(&unmarked).unwrap();
        assert!(history_deletes_allowed(Some(&made), Some(0)).is_ok());
        assert!(history_deletes_allowed(Some(&made), Some(3)).is_err(), "someone's history is there");
        assert!(history_deletes_allowed(Some(&made), None).is_err(), "not known to be empty");
        assert!(history_deletes_allowed(Some(&unmarked), Some(0)).is_err(), "no marker");
        assert!(history_deletes_allowed(None, Some(0)).is_err(), "no folder named");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
