//! 메모리 측정: V8 isolate 기본 비용과 노드당 wrapper 비용(phys_footprint, macOS).
//! 사용: `cargo run --release -p tabripple-read-session --example memprobe`
use std::time::Instant;
use tabripple_read_session::{Limits, Session, SessionConfig};

fn footprint_mb() -> f64 {
    #[cfg(target_os = "macos")]
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let r = libc::proc_pid_rusage(std::process::id() as i32, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut _);
        assert_eq!(r, 0, "proc_pid_rusage");
        info.ri_phys_footprint as f64 / 1048576.0
    }
    #[cfg(not(target_os = "macos"))]
    {
        0.0
    }
}

fn deno_core_flags(args: Vec<String>) {
    deno_core::v8_set_flags(args);
}

fn session(html: &str) -> Session {
    let cfg = SessionConfig { virtual_time: true, limits: Limits { max_nodes: 4_000_000, ..Default::default() }, ..Default::default() };
    Session::from_html("https://example.test/", html, cfg).expect("session")
}

fn main() {
    // 실험용: `TL_V8_FLAGS="--max-semi-space-size=2"`처럼 V8 플래그를 넣어 메모리 영향을 본다
    if let Ok(f) = std::env::var("TL_V8_FLAGS") {
        let mut args = vec!["memprobe".to_string()];
        args.extend(f.split_whitespace().map(str::to_owned));
        deno_core_flags(args);
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _g = rt.enter();
    let base = footprint_mb();
    println!("process baseline (no V8)            : {base:7.1} MB");

    let t = Instant::now();
    let mut a = session("<!doctype html><p>x");
    let first = footprint_mb();
    println!("first session (V8 init + env)       : {first:7.1} MB  (+{:.1})  {:?}", first - base, t.elapsed());
    let t = Instant::now();
    let b = session("<!doctype html><p>x");
    let second = footprint_mb();
    println!("second isolate + env                : {second:7.1} MB  (+{:.1})  {:?}", second - first, t.elapsed());
    drop(b);
    let after_drop = footprint_mb();
    println!("after dropping the second           : {after_drop:7.1} MB");

    // 노드당 비용: 같은 수의 노드를 (1) wrapper 없이 innerHTML로, (2) 모두 JS로 만들어 wrapper와 함께
    const N: usize = 50_000;
    let mut plain = session("<!doctype html><body></body>");
    let before = footprint_mb();
    plain.eval("p.js", &format!("document.body.innerHTML = '<i></i>'.repeat({N}); 0")).unwrap();
    plain.collect();
    let plain_cost = footprint_mb() - before;
    let plain_heap = plain.heap_used();
    println!("{N} nodes via innerHTML (no wrapper) : +{plain_cost:6.1} MB  -> {:.0} B/node  (V8 heap total {:.1} MB)", plain_cost * 1048576.0 / N as f64, plain_heap as f64 / 1048576.0);

    let mut wrapped = session("<!doctype html><body></body>");
    let before = footprint_mb();
    wrapped.eval("w.js", &format!("var f = document.createDocumentFragment(); for (var i = 0; i < {N}; i++) f.appendChild(document.createElement('i')); document.body.appendChild(f); 0")).unwrap();
    wrapped.collect();
    let wrapped_cost = footprint_mb() - before;
    let wrapped_heap = wrapped.heap_used();
    println!("   (V8 heap committed {:.1} MB, used {:.1} MB; arena {:.1} MB)", wrapped.heap_total() as f64 / 1048576.0, wrapped_heap as f64 / 1048576.0, wrapped.with_doc(|d| d.memory().total_bytes()) as f64 / 1048576.0);
    let st = wrapped.js_stats();
    println!("{N} nodes created by JS (wrappers)   : +{wrapped_cost:6.1} MB  -> {:.0} B/node  (V8 heap total {:.1} MB)  wrappers cached/live/pinned = {}/{}/{}", wrapped_cost * 1048576.0 / N as f64, wrapped_heap as f64 / 1048576.0, st.cached, st.live, st.root_members);
    println!("per-node wrapper cost (difference)  : ~{:.0} B/node  (V8 heap {:.0} B/node)", (wrapped_cost - plain_cost) * 1048576.0 / N as f64, (wrapped_heap as f64 - plain_heap as f64) / N as f64);
    let _ = &mut a;
}
