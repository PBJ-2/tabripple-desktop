//! V8 시작 스냅샷(DESIGN 3.5): 스냅샷에서 시작한 세션이 소스를 평가해 시작한 세션과 같게 동작하고, 스냅샷에 페이지의 데이터가 없으며,
//! 맞지 않는 스냅샷은 쓰지 않는다.
//!
//! 스냅샷은 V8을 스냅샷 모드로 초기화하므로 이 시험 프로세스 안에서 만들지 않고, 같은 시험 실행 파일을 하위 프로세스로 다시 띄워 만든다
//! (`write_snapshot_file`: 환경변수 `TABRIPPLE_WRITE_SNAPSHOT`에 경로가 있을 때만 일한다). 같은 방법으로 전체 시험을 스냅샷 모드로 돌릴 수 있다:
//!   `TABRIPPLE_WRITE_SNAPSHOT=/경로/tl.snap cargo test -p tabripple-read-session --test snapshot -- write_snapshot_file`
//!   `TABRIPPLE_TEST_SNAPSHOT=/경로/tl.snap cargo test -p tabripple-read-session`
mod common;
use common::*;
use std::sync::OnceLock;
use tabripple_read_session::{create_startup_snapshot, startup_snapshot_fingerprint, SessionConfig, StartupSnapshot};

/// 하위 프로세스에서만 일한다: 스냅샷을 만들어 `TABRIPPLE_WRITE_SNAPSHOT`의 경로에 쓴다.
#[test]
fn write_snapshot_file() {
    let Some(path) = std::env::var_os("TABRIPPLE_WRITE_SNAPSHOT") else { return };
    let data = create_startup_snapshot().expect("the snapshot is built");
    std::fs::write(path, &data).expect("the snapshot file is written");
}

/// 하위 프로세스로 스냅샷을 한 번 만들어 이 프로세스가 끝날 때까지 쓴다.
fn snapshot() -> StartupSnapshot {
    static DATA: OnceLock<&'static [u8]> = OnceLock::new();
    let data = *DATA.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("tabripple-test-snapshot-{}.snap", std::process::id()));
        let status = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "write_snapshot_file", "--nocapture"])
            .env("TABRIPPLE_WRITE_SNAPSHOT", &path)
            .status()
            .expect("the snapshot process starts");
        assert!(status.success(), "the snapshot process failed: {status:?}");
        let bytes = std::fs::read(&path).expect("the snapshot file");
        let _ = std::fs::remove_file(&path);
        Box::leak(bytes.into_boxed_slice())
    });
    StartupSnapshot { fingerprint: startup_snapshot_fingerprint(), data }
}

fn with_snapshot() -> SessionConfig {
    SessionConfig { virtual_time: true, snapshot: Some(snapshot()), ..Default::default() }
}

fn without_snapshot() -> SessionConfig {
    // 프로세스 기본 스냅샷이 정해져 있어도 쓰지 않도록, 맞지 않는 지문을 준다
    SessionConfig { virtual_time: true, snapshot: Some(StartupSnapshot { fingerprint: "none", data: &[] }), ..Default::default() }
}

#[test]
fn a_snapshot_session_is_marked_and_an_evaluated_one_is_not() {
    let s = session_with(PAGE, with_snapshot());
    assert!(s.from_snapshot());
    let s = session_with(PAGE, without_snapshot());
    assert!(!s.from_snapshot());
}

/// 되살린 환경이 소스를 평가해 만든 환경과 같은 답을 낸다: 전역 이름, 문서·주소·기록, 표준 객체 몇 가지의 동작.
#[test]
fn a_session_from_the_snapshot_answers_like_one_that_evaluated_the_sources() {
    let probes = [
        "location.href",
        "document.URL + '|' + document.readyState + '|' + document.title",
        "String(history.length) + '|' + JSON.stringify(history.state)",
        "String(navigation.entries().length) + '|' + navigation.currentEntry.url + '|' + navigation.currentEntry.index",
        "Object.getOwnPropertyNames(globalThis).filter((n) => !n.startsWith('__')).sort().join()",
        "typeof Deno + '|' + typeof __tl_entry",
        "String(performance.timeOrigin > 1.6e12 && performance.timeOrigin <= Date.now())",
        "String(performance.now() >= 0)",
        "new URL('../a?b=1#c', location.href).href + '|' + new URLSearchParams('x=1&y=2').get('y')",
        "new TextDecoder().decode(new TextEncoder().encode('한글')) + '|' + btoa('abc') + '|' + String(crypto.randomUUID().length)",
        "localStorage.setItem('k', 'v'), localStorage.getItem('k') + '|' + localStorage.length",
        "document.cookie = 'a=1; path=/', document.cookie",
        "(() => { const d = document.createElement('div'); d.innerHTML = '<b>x</b>'; document.body.append(d); return d.firstChild.tagName + '|' + document.querySelectorAll('div').length; })()",
        "(() => { const out = []; new MutationObserver((r) => out.push(r.length)).observe(document.body, { childList: true }); document.body.append(document.createElement('i')); return String(out.length); })()",
        "(() => { class E extends HTMLElement {} customElements.define('x-snap', E); return String(document.createElement('x-snap') instanceof E); })()",
        "(() => { const h = document.createElement('div'); const r = h.attachShadow({ mode: 'open' }); r.innerHTML = '<slot></slot>'; return r.mode + '|' + (h.shadowRoot === r); })()",
        "(() => { try { null.x; } catch (e) { return e.constructor.name; } })()",
        "new Event('x').type + '|' + (new CustomEvent('y', { detail: 3 }).detail) + '|' + new Blob(['ab']).size",
        "String(typeof structuredClone({ a: [1, 2] }).a.length) + '|' + typeof ReadableStream + '|' + typeof fetch + '|' + typeof XMLHttpRequest",
    ];
    // 세션 둘을 한 스레드에서 동시에 번갈아 쓸 수 없으므로(기존 한계) 하나씩 만들어 답을 모은 뒤 견준다
    let answers = |cfg: SessionConfig| -> Vec<String> {
        let mut s = session_with(PAGE, cfg);
        probes.iter().map(|p| run(&mut s, p)).collect()
    };
    let (from_snapshot, evaluated) = (answers(with_snapshot()), answers(without_snapshot()));
    for ((p, a), b) in probes.iter().zip(&from_snapshot).zip(&evaluated) {
        assert_eq!(a, b, "probe differs: {p}");
    }
}

/// 마이크로태스크·타이머 순서도 같다.
#[test]
fn task_and_microtask_order_is_the_same_from_the_snapshot() {
    let src = "globalThis.__order = []; setTimeout(() => __order.push('timeout'), 0); Promise.resolve().then(() => __order.push('micro')); queueMicrotask(() => __order.push('queue')); __order.push('sync'); 0";
    let order = |cfg: SessionConfig| {
        let mut s = session_with(PAGE, cfg);
        run(&mut s, src);
        settle(&mut s, 50);
        run(&mut s, "__order.join()")
    };
    let (a, b) = (order(with_snapshot()), order(without_snapshot()));
    assert_eq!(a, "sync,micro,queue,timeout");
    assert_eq!(a, b);
}

/// 스냅샷은 페이지 데이터를 담지 않는다: 같은 스냅샷에서 시작한 두 세션은 서로의 주소·쿠키·저장소·기록을 보지 못하고,
/// 스냅샷 파일에는 첫 세션이 쓴 값이 없다.
#[test]
fn the_snapshot_carries_no_page_state_between_sessions() {
    let snap = snapshot();
    let marker = "SNAPSHOT-MARKER-7f3a91";
    {
        let mut first = session_with(PAGE, SessionConfig { virtual_time: true, snapshot: Some(snap), ..Default::default() });
        run(&mut first, &format!("localStorage.setItem('{marker}', '{marker}'); document.cookie = '{marker}={marker}; path=/'; history.pushState({{ m: '{marker}' }}, '', '/{marker}'); globalThis.leak = '{marker}'; 0"));
        assert!(run(&mut first, "location.href").contains(marker));
    }
    let mut second = session_with("<!doctype html><title>other</title>", SessionConfig { virtual_time: true, snapshot: Some(snap), ..Default::default() });
    assert_eq!(run(&mut second, "location.href"), "https://example.test/dir/page.html?q=1");
    assert_eq!(run(&mut second, "String(localStorage.length) + '|' + document.cookie + '|' + history.length + '|' + String(history.state) + '|' + typeof leak"), "0||1|null|undefined");
    assert!(!snap.data.windows(marker.len()).any(|w| w == marker.as_bytes()), "the snapshot file holds page data");
    assert!(!snap.data.windows(b"example.test".len()).any(|w| w == b"example.test"), "the snapshot file holds a page address");
}

/// 지문이 맞지 않는 스냅샷은 쓰지 않고 소스를 평가해 시작한다(V8이 낯선 스냅샷을 검사하다 프로세스를 끝내는 일이 없다).
#[test]
fn a_snapshot_with_another_fingerprint_is_ignored() {
    let cfg = SessionConfig { virtual_time: true, snapshot: Some(StartupSnapshot { fingerprint: "tl-snapshot-1 v8=other", data: &[1, 2, 3, 4] }), ..Default::default() };
    let mut s = session_with(PAGE, cfg);
    assert!(!s.from_snapshot());
    assert_eq!(run(&mut s, "document.getElementById('a').textContent"), "hello");
}
