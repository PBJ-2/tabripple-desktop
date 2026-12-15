//! 자원 한도 회귀 시험: settle 기한의 실행 상한, 네이티브 바이트 예산, 파싱 한도, 복제·조각 파싱의 사전 확인, 타이머 힙, 관찰자 횟수.
mod common;
use common::*;
use std::time::{Duration, Instant};
use tabripple_read_session::{EvalError, Limit, Limits, LoopEnd, SessionConfig};

fn real_clock() -> SessionConfig {
    SessionConfig { virtual_time: false, ..Default::default() }
}

fn limits(l: Limits) -> SessionConfig {
    SessionConfig { virtual_time: true, limits: l, ..Default::default() }
}

// ---- 1. settle 기한이 실행도 묶는다

#[test]
fn a_task_cannot_run_past_the_settle_deadline_even_with_a_long_sync_allowance() {
    let mut s = session_with(PAGE, real_clock());
    run(&mut s, "setTimeout(function(){ var t = Date.now(); while (Date.now() - t < 1500) {} globalThis.finished = true; }, 0);");
    let t = Instant::now();
    let r = settle(&mut s, 100);
    // 동기 상한(기본 10초)이 아니라 남은 settle 시간(약 100ms)이 이 task의 상한이다
    assert_eq!(r.end, LoopEnd::Halted(Limit::Wall));
    assert!(t.elapsed() < Duration::from_millis(800), "{:?}", t.elapsed());
}

#[test]
fn already_due_tasks_do_not_start_after_the_deadline() {
    let mut s = session_with(PAGE, real_clock());
    // 모두 지금 도래한 타이머 200개. 하나가 3ms씩 돈다. 예전에는 도래한 task가 기한 검사를 건너뛰어 600ms를 다 썼다
    run(&mut s, "globalThis.n = 0; for (var i = 0; i < 200; i++) setTimeout(function(){ var t = Date.now(); while (Date.now() - t < 3) {} n++; }, 0);");
    let t = Instant::now();
    let r = settle(&mut s, 30);
    assert!(matches!(r.end, LoopEnd::Deadline | LoopEnd::Halted(Limit::Wall)), "{:?}", r.end);
    assert!(t.elapsed() < Duration::from_millis(400), "{:?}", t.elapsed());
    assert!(r.tasks < 100, "{}", r.tasks);
}

// ---- 2. 네이티브 바이트 예산

fn budget(bytes: usize) -> SessionConfig {
    limits(Limits { max_native_bytes: bytes, ..Default::default() })
}

#[test]
fn text_attribute_and_comment_bytes_are_budgeted() {
    let mut s = session_with(PAGE, budget(1 << 20));
    let err = run_err(&mut s, "var s = 'x'.repeat(600000); var a = document.createTextNode(s); var b = document.createTextNode(s);");
    assert_eq!(err, EvalError::Halted(Limit::Memory));

    let mut s = session_with(PAGE, budget(1 << 20));
    let err = run_err(&mut s, "var e = document.createElement('div'); for (var i = 0; i < 8; i++) e.setAttribute('a' + i, 'x'.repeat(200000));");
    assert_eq!(err, EvalError::Halted(Limit::Memory));

    let mut s = session_with(PAGE, budget(1 << 20));
    let err = run_err(&mut s, "var s = 'x'.repeat(400000); for (var i = 0; i < 4; i++) document.body.appendChild(document.createComment(s));");
    assert_eq!(err, EvalError::Halted(Limit::Memory));

    // 글자 데이터를 키워 가는 길(data 대입·appendData·textContent)도 센다
    let mut s = session_with(PAGE, budget(1 << 20));
    let err = run_err(&mut s, "var t = document.createTextNode('a'); var c = 'x'.repeat(300000); for (var i = 0; i < 6; i++) t.appendData(c);");
    assert_eq!(err, EvalError::Halted(Limit::Memory));
    let mut s = session_with(PAGE, budget(1 << 20));
    let err = run_err(&mut s, "document.body.textContent = 'x'.repeat(2000000);");
    assert_eq!(err, EvalError::Halted(Limit::Memory));
}

#[test]
fn native_bytes_follow_removal_and_sweep() {
    let mut s = session_with(PAGE, budget(1 << 20));
    s.collect();
    let base = s.native_bytes();
    assert!(base > 0);
    // 속성 값을 바꾸고 지우면 그만큼 오르내린다
    run(&mut s, "document.body.setAttribute('data-big', 'x'.repeat(100000));");
    assert_eq!(s.native_bytes(), base + "data-big".len() + 100000);
    run(&mut s, "document.body.setAttribute('data-big', 'y');");
    assert_eq!(s.native_bytes(), base + "data-big".len() + 1);
    run(&mut s, "document.body.removeAttribute('data-big');");
    assert_eq!(s.native_bytes(), base);
    // 떼어 낸 노드는 회수되기 전까지 센다. `collect`가 줄인다
    run(&mut s, "(function(){ var t = document.createTextNode('z'.repeat(500000)); document.body.appendChild(t); t.remove(); })();");
    assert!(s.native_bytes() >= base + 500000);
    s.collect();
    assert_eq!(s.native_bytes(), base);
    // 만들고 떼어 회수하기를 한도보다 여러 번 더 되풀이해도 멈추지 않는다
    for _ in 0..6 {
        run(&mut s, "(function(){ var t = document.createTextNode('z'.repeat(500000)); document.body.appendChild(t); t.remove(); })();");
        s.collect();
    }
    assert_eq!(s.halted(), None);
    assert_eq!(s.native_bytes(), base);
}

// ---- 3. 문서 파싱도 세션 한도를 따른다

#[test]
fn from_html_applies_session_limits_and_reports_a_parse_stop() {
    let nodes = limits(Limits { max_nodes: 100, ..Default::default() });
    assert_eq!(try_session(&"<p>x</p>".repeat(1000), nodes).err(), Some(EvalError::Halted(Limit::Nodes)));
    let bytes = budget(1 << 20);
    assert_eq!(try_session(&format!("<p>{}</p>", "x".repeat(2_000_000)), bytes).err(), Some(EvalError::Halted(Limit::Memory)));
    // 중첩 한도로 멈춘 파싱도 일부만 담긴 문서로 성공하지 않는다
    let deep = try_session(&"<div>".repeat(5000), SessionConfig { virtual_time: true, ..Default::default() });
    assert!(matches!(deep.err(), Some(EvalError::Setup(m)) if m.contains("TooDeep")));
    // 한도 안의 문서는 그대로 열린다
    assert!(try_session(PAGE, budget(1 << 20)).is_ok());
}

// ---- 4. 깊은 복제는 할당하기 전에 한도를 본다

#[test]
fn deep_clone_checks_the_node_ceiling_before_allocating() {
    let mut s = session_with(PAGE, limits(Limits { max_nodes: 5_000, ..Default::default() }));
    run(&mut s, "var r = document.createElement('div'); for (var i = 0; i < 2000; i++) r.appendChild(document.createElement('i')); globalThis.r = r;");
    run(&mut s, "globalThis.c1 = r.cloneNode(true);");
    let before = s.live_nodes();
    assert!(before <= 5_000);
    let err = run_err(&mut s, "globalThis.c2 = r.cloneNode(true);");
    assert_eq!(err, EvalError::Halted(Limit::Nodes));
    // 예전에는 넘은 뒤에야 알아채 한도보다 많은 노드를 이미 만들어 둔 상태였다
    assert_eq!(s.live_nodes(), before);
    assert!(s.live_nodes() <= 5_000);
}

#[test]
fn deep_clone_checks_the_byte_budget_before_allocating() {
    let mut s = session_with(PAGE, budget(1 << 20));
    run(&mut s, "var r = document.createElement('div'); r.appendChild(document.createTextNode('x'.repeat(400000))); globalThis.r = r;");
    run(&mut s, "globalThis.c1 = r.cloneNode(true);");
    let before = s.native_bytes();
    let err = run_err(&mut s, "r.cloneNode(true); r.cloneNode(true);");
    assert_eq!(err, EvalError::Halted(Limit::Memory));
    assert!(s.native_bytes() <= (1 << 20), "{} > limit (before {before})", s.native_bytes());
}

// ---- 5. 조각 파싱의 한도는 절대 값

#[test]
fn fragment_parse_uses_the_absolute_node_ceiling() {
    let mut s = session_with(PAGE, limits(Limits { max_nodes: 1_000, ..Default::default() }));
    // 이미 600개가 살아 있다: 남은 몫(400)을 절대 값으로 넘기던 때는 작은 조각도 한도 초과로 끊었다
    run(&mut s, "for (var i = 0; i < 600; i++) document.body.appendChild(document.createElement('s'));");
    assert_eq!(run(&mut s, "var d = document.createElement('div'); d.innerHTML = '<b>x</b><i>y</i>'; d.childNodes.length + ':' + d.innerHTML"), "2:<b>x</b><i>y</i>");
    // 남은 몫을 넘는 조각은 여전히 멈춘다
    let err = run_err(&mut s, "document.createElement('div').innerHTML = '<p>x</p>'.repeat(2000);");
    assert_eq!(err, EvalError::Halted(Limit::Nodes));
}

// ---- 6. 지운 타이머는 쌓이지 않는다

#[test]
fn cancelled_timers_do_not_pile_up_in_the_heap() {
    let mut s = session(PAGE);
    run(&mut s, "for (var i = 0; i < 50000; i++) clearTimeout(setTimeout(function(){}, 1000000 + i));");
    assert_eq!(s.pending_timers(), 0);
    assert!(s.timer_queue_len() < 200, "{}", s.timer_queue_len());
    // 산 타이머와 섞여도 순서와 실행은 그대로다
    run(&mut s, "globalThis.log = []; var a = setTimeout(function(){ log.push('a'); }, 5); for (var i = 0; i < 1000; i++) clearTimeout(setTimeout(function(){}, 50 + i)); setTimeout(function(){ log.push('b'); }, 7);");
    assert!(s.timer_queue_len() < 300, "{}", s.timer_queue_len());
    settle(&mut s, 100);
    assert_eq!(run(&mut s, "log.join()"), "a,b");
    let _ = run(&mut s, "String(a)");
}

// ---- 10. 관찰자 알림 횟수는 실행마다 센다

#[test]
fn observer_round_budget_resets_for_each_eval() {
    let mut s = session_with(PAGE, limits(Limits { max_observer_rounds: 5, ..Default::default() }));
    run(&mut s, "globalThis.seen = 0; new MutationObserver(function(){ seen++; }).observe(document.body, { childList: true });");
    for _ in 0..20 {
        run(&mut s, "document.body.appendChild(document.createElement('p'));");
    }
    assert_eq!(s.halted(), None);
    assert_eq!(run(&mut s, "String(seen)"), "20");
    // 한 번의 checkpoint 안에서 끝없이 이어지는 연쇄는 여전히 끊는다
    let mut e = session_with(PAGE, limits(Limits { max_observer_rounds: 5, ..Default::default() }));
    let err = run_err(&mut e, "var o = new MutationObserver(function(){ document.body.appendChild(document.createElement('p')); }); o.observe(document.body, { childList: true }); document.body.appendChild(document.createElement('p'));");
    assert_eq!(err, EvalError::Halted(Limit::MutationLoop));
}

// ---- 18. 소수 타이머 id

#[test]
fn clearing_a_timer_with_a_fractional_id_releases_its_callback() {
    let mut s = session(PAGE);
    run(&mut s, "(function(){ var f = function(){}; globalThis.id = setTimeout(f, 1000000); globalThis.w = new WeakRef(f); })();");
    run(&mut s, "clearTimeout(id + 0.5);");
    assert_eq!(s.pending_timers(), 0);
    s.collect();
    s.force_gc();
    assert_eq!(run(&mut s, "String(w.deref() === undefined)"), "true");
}

// ---- 31. 중첩 하한은 수준 5를 넘은 task가 만든 타이머부터

#[test]
fn nested_clamp_starts_after_level_five_not_one_level_early() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.stamps = []; (function tick(n){ stamps.push(Math.round(performance.now())); if (n < 12) setTimeout(function(){ tick(n + 1); }, 0); })(0);");
    settle(&mut s, 1000);
    let v = run(&mut s, "stamps.join()");
    let stamps: Vec<i64> = v.split(',').map(|x| x.parse().unwrap()).collect();
    let gaps: Vec<i64> = stamps.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[..=5].iter().all(|&g| g == 0), "{gaps:?}");
    assert!(gaps[6..].iter().all(|&g| g >= 4), "{gaps:?}");
}

// ---- 41. 비운 글자 노드는 장부에 없는 큰 할당을 쥐지 않는다

#[test]
fn emptied_text_nodes_do_not_keep_allocations_the_ledger_does_not_count() {
    let mut s = session_with(PAGE, budget(1 << 20));
    s.collect();
    // 큰 글자를 담았다가 비우고 줄이는 노드 20개. 옛 할당을 재사용하면 장부는 0으로 돌아가도 힙은 10MB를 쥔 채 남는다
    run(&mut s, "globalThis.keep = []; for (var i = 0; i < 20; i++) { var t = document.createTextNode('x'.repeat(500000)); t.data = ''; keep.push(t); }");
    let (text_heap, ledger) = (s.with_doc(|d| d.memory().text_bytes), s.native_bytes());
    assert!(text_heap <= ledger + 4096, "text heap {text_heap} vs ledger {ledger}");
    run(&mut s, "for (var i = 0; i < 20; i++) { keep[i].appendData('x'.repeat(400000)); keep[i].data = 'y'; keep[i].deleteData(0, 1); }");
    let (text_heap, ledger) = (s.with_doc(|d| d.memory().text_bytes), s.native_bytes());
    assert!(text_heap <= ledger + 4096, "text heap {text_heap} vs ledger {ledger}");
}

// ---- 42. 입력 끝(EOF)에서 나오는 주석·글자도 바이트 예산을 지킨다

#[test]
fn eof_comments_and_text_obey_the_byte_budget_in_fragments_and_documents() {
    // 닫히지 않은 주석은 EOF에서야 한꺼번에 나온다(예전에는 파싱이 멈춘 뒤의 마무리 단계라 사후 검사가 놓쳤다)
    let mut s = session_with(PAGE, budget(64 * 1024));
    s.collect();
    let before = s.native_bytes();
    let err = run_err(&mut s, "document.createElement('div').innerHTML = '<!--' + 'c'.repeat(100000);");
    assert_eq!(err, EvalError::Halted(Limit::Memory));
    // 예산을 넘긴 내용은 문서에 담기지 않는다
    assert!(s.native_bytes() < before + 64 * 1024, "{} vs {before}", s.native_bytes());
    // 같은 길이의 닫힌 주석과 EOF 글자(</p> 없이 끝나는 글자)도 마찬가지다
    let mut t = session_with(PAGE, budget(64 * 1024));
    assert_eq!(run_err(&mut t, "document.createElement('div').innerHTML = '<p>' + 'c'.repeat(100000);"), EvalError::Halted(Limit::Memory));
    // 예산 안의 EOF 주석은 그대로 된다
    let mut u = session_with(PAGE, budget(64 * 1024));
    assert_eq!(run(&mut u, "var d = document.createElement('div'); d.innerHTML = '<!--abc'; d.firstChild.data"), "abc");
    // 문서 파싱(from_html)도 같다
    let page = format!("<!doctype html><p>x</p><!--{}", "c".repeat(100_000));
    assert_eq!(try_session(&page, budget(64 * 1024)).err(), Some(EvalError::Halted(Limit::Memory)));
    assert!(try_session("<!doctype html><p>x</p><!--abc", budget(64 * 1024)).is_ok());
}

// ---- 40. 늦게 깨어난 타이머는 기한을 넘기면 시작하지 않는다

#[test]
fn a_late_wake_past_the_settle_deadline_leaves_the_timer_queued_instead_of_halting() {
    // tokio의 sleep은 밀리초 단위로 올림하므로 1ms 타이머와 1ms settle은 거의 항상 기한을 넘겨 깨어난다.
    // 예전에는 남은 시간 1µs의 감시자로 콜백을 돌려 Halted(Wall)(영구 실패)이 됐다.
    for _ in 0..20 {
        let mut s = session_with(PAGE, real_clock());
        run(&mut s, "globalThis.fired = 0; setTimeout(function(){ fired++; }, 1);");
        let r = settle(&mut s, 1);
        assert!(matches!(r.end, LoopEnd::Deadline | LoopEnd::Idle), "{:?}", r.end);
        assert_eq!(s.halted(), None);
        if r.end == LoopEnd::Deadline {
            // 큐에 남았으므로 다음 settle에서 돈다
            assert_eq!(s.pending_timers(), 1);
            let r2 = settle(&mut s, 50);
            assert_eq!(r2.end, LoopEnd::Idle);
            assert_eq!(run(&mut s, "String(fired)"), "1");
        }
    }
}
