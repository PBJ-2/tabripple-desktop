//! 가벼운 엔진(`tabripple-light`) 대 헤드리스 크로미움 탭: 페이지 10개의 메모리(phys_footprint)·시간·글 품질을 잰다.
//! 실행: `cargo run --release --example light_bench -- [--light PATH] [--only 이름일부]`
//! 크로미움은 페이지마다 새로 띄워 "빈 탭 상태 대비 늘어난 메모리"를 잰다(프로세스 트리 전체 합계). 가벼운 엔진은 요청마다 새 프로세스다.
#[path = "../../core/tests/support.rs"]
mod support;

use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, memory};
use tabripple_core::cdp::Cdp;
use tabripple_core::transport::connect_ws;

struct Page {
    name: &'static str,
    url: String,
}

fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 3).map(|w| w.to_lowercase()).collect()
}

fn light_read(bin: &PathBuf, url: &str, local: bool) -> Result<(Value, u128), String> {
    let t0 = Instant::now();
    let mut child = Command::new(bin).env_clear().envs(std::env::vars().filter(|(k, _)| k.to_ascii_lowercase().ends_with("_proxy"))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let req = json!({ "id": 1, "method": "read", "params": { "url": url, "max_chars": 5_000_000, "timeout_ms": 30000, "allow_private_network": local } });
    writeln!(stdin, "{req}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    loop {
        line.clear();
        if out.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("helper closed".into());
        }
        if !line.trim().is_empty() {
            break;
        }
    }
    let ms = t0.elapsed().as_millis();
    let _ = writeln!(stdin, r#"{{"id":2,"method":"shutdown"}}"#);
    drop(stdin);
    let _ = child.wait();
    let v: Value = serde_json::from_str(line.trim()).map_err(|e| e.to_string())?;
    if v["ok"] == true { Ok((v["result"].clone(), ms)) } else { Err(v["error"].to_string()) }
}

struct Chromium {
    ok: bool,
    err: String,
    load_ms: u128,
    base_mb: u64,
    after_mb: u64,
    text: String,
}

async fn chromium_read(url: &str) -> Chromium {
    let chrome = Chrome::launch(&["--disable-background-networking"]);
    let link = connect_ws(&chrome.ws_url).await.expect("ws");
    let cdp = Cdp::start(link);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let base = memory(chrome.pid).mb;
    let mut r = Chromium { ok: false, err: String::new(), load_ms: 0, base_mb: base, after_mb: 0, text: String::new() };
    let t = match cdp.browser("Target.createTarget", json!({ "url": "about:blank" })).await {
        Ok(t) => t,
        Err(e) => { r.err = e.to_string(); return r; }
    };
    let tid = t["targetId"].as_str().unwrap_or("").to_string();
    let a = match cdp.browser("Target.attachToTarget", json!({ "targetId": tid, "flatten": true })).await {
        Ok(a) => a,
        Err(e) => { r.err = e.to_string(); return r; }
    };
    let sess = a["sessionId"].as_str().unwrap_or("").to_string();
    let t0 = Instant::now();
    if let Err(e) = cdp.page(&sess, "Page.navigate", json!({ "url": url })).await {
        r.err = e.to_string();
        return r;
    }
    let end = Instant::now() + Duration::from_secs(40);
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let rs = cdp.page(&sess, "Runtime.evaluate", json!({ "expression": "document.readyState + '|' + location.href", "returnByValue": true })).await;
        if let Ok(v) = rs {
            let s = v["result"]["value"].as_str().unwrap_or("");
            if s.starts_with("complete|") && !s.contains("about:blank") {
                break;
            }
        }
        if Instant::now() > end {
            r.err = "load timeout".into();
            break;
        }
    }
    r.load_ms = t0.elapsed().as_millis();
    tokio::time::sleep(Duration::from_millis(1500)).await; // 스크립트가 잠잠해지기를 기다린다(가벼운 엔진의 settle과 같은 몫)
    if let Ok(v) = cdp.page(&sess, "Runtime.evaluate", json!({ "expression": "document.body ? document.body.innerText : ''", "returnByValue": true })).await {
        r.text = v["result"]["value"].as_str().unwrap_or("").to_string();
        r.ok = r.err.is_empty();
    }
    r.after_mb = memory(chrome.pid).mb;
    r
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let flag = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    let light = PathBuf::from(flag("--light").unwrap_or_else(|| format!("{}/../target/release/tabripple-light", env!("CARGO_MANIFEST_DIR"))));
    let only = flag("--only");
    let fx = Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    let pages = vec![
        Page { name: "local article", url: fx.url("light-article.html") },
        Page { name: "local form", url: fx.url("form.html") },
        Page { name: "local script-built list", url: fx.url("light-spa.html") },
        Page { name: "local heavy (4000 rows+canvas)", url: fx.url("heavy/1") },
        Page { name: "naver.com", url: "https://www.naver.com/".into() },
        Page { name: "news.naver.com", url: "https://news.naver.com/".into() },
        Page { name: "namu.wiki", url: "https://namu.wiki/w/Rust".into() },
        Page { name: "en.wikipedia", url: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into() },
        Page { name: "github.com", url: "https://github.com/rust-lang/rust".into() },
        Page { name: "news.ycombinator.com", url: "https://news.ycombinator.com/".into() },
    ];
    println!("| page | light ok | light ms | light MB | light chars | chromium ok | chromium load ms | chromium +MB (tab over blank) | chromium chars | word recall |");
    println!("|---|---|---|---|---|---|---|---|---|---|");
    let mut sum = (0f64, 0f64, 0usize);
    for p in &pages {
        if only.as_ref().is_some_and(|o| !p.name.contains(o.as_str())) {
            continue;
        }
        let local = p.url.starts_with("http://127.0.0.1");
        let l = light_read(&light, &p.url, local);
        let c = chromium_read(&p.url).await;
        let (lok, lms, lmb, lchars, ltext) = match &l {
            Ok((v, ms)) => (true, *ms as f64, v["peak_footprint_mb"].as_f64().unwrap_or(0.0), v["total_chars"].as_u64().unwrap_or(0), v["text"].as_str().unwrap_or("").to_string()),
            Err(_) => (false, 0.0, 0.0, 0, String::new()),
        };
        let cw = words(&c.text);
        let lw = words(&ltext);
        let recall = if cw.is_empty() { 0.0 } else { cw.intersection(&lw).count() as f64 / cw.len() as f64 };
        let dmb = c.after_mb.saturating_sub(c.base_mb);
        println!(
            "| {} | {} | {} | {:.1} | {} | {} | {} | {} (total {}) | {} | {:.0}% |",
            p.name,
            if lok { "yes".to_string() } else { format!("NO {}", l.as_ref().err().cloned().unwrap_or_default().chars().take(60).collect::<String>()) },
            lms as u64, lmb, lchars,
            if c.ok { "yes".to_string() } else { format!("NO {}", c.err) },
            c.load_ms, dmb, c.after_mb, c.text.chars().count(), recall * 100.0
        );
        if lok && c.ok {
            sum.0 += lmb;
            sum.1 += dmb as f64;
            sum.2 += 1;
        }
    }
    if sum.2 > 0 {
        println!("\nmean over {} pages both engines read: light {:.1} MB, chromium tab +{:.1} MB", sum.2, sum.0 / sum.2 as f64, sum.1 / sum.2 as f64);
    }
}
