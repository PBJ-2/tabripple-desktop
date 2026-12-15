//! 타이머·task·microtask 순서와 자원 한도. 근거: WHATWG HTML 8.1.7(타이머 초기화·중첩 4ms 하한), 8.1.7.3(이벤트 루프 처리 모델),
//! ECMAScript Promise job과 HTML microtask checkpoint.
mod common;
use common::*;
use std::time::{Duration, Instant};
use tabripple_read_session::{EvalError, Limit, Limits, LoopEnd, SessionConfig};

#[test]
fn order_of_sync_microtasks_and_timers() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = [];
         setTimeout(function(){ log.push('t0'); Promise.resolve().then(function(){ log.push('t0-micro'); }); }, 0);
         setTimeout(function(){ log.push('t0b'); }, 0);
         setTimeout(function(){ log.push('t10'); }, 10);
         setTimeout(function(){ log.push('t5'); }, 5);
         Promise.resolve().then(function(){ log.push('p1'); queueMicrotask(function(){ log.push('qm-in-p1'); }); });
         queueMicrotask(function(){ log.push('qm'); });
         log.push('sync');",
    );
    // 스크립트 뒤 checkpoint까지는 microtask만 돈다(타이머는 아직)
    assert_eq!(run(&mut s, "log.join()"), "sync,p1,qm,qm-in-p1");
    let r = settle(&mut s, 100);
    // 같은 시각의 타이머는 만든 순서, task마다 microtask checkpoint가 끼어든다, 다른 시각은 시각 순서
    assert_eq!(run(&mut s, "log.join()"), "sync,p1,qm,qm-in-p1,t0,t0-micro,t0b,t5,t10");
    assert_eq!(r.end, LoopEnd::Idle);
    assert_eq!(r.tasks, 4);
}

#[test]
fn clear_timers_and_arguments_and_string_handlers() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = [];
         var a = setTimeout(function(){ log.push('a'); }, 1); clearTimeout(a);
         setTimeout(function(x, y){ log.push('args:' + x + y + (this === window)); }, 1, 'X', 'Y');
         var n = 0; var iv = setInterval(function(){ log.push('iv' + (++n)); if (n === 3) clearInterval(iv); }, 10);
         setTimeout('log.push(\"str\")', 0);
         clearTimeout(99999); clearTimeout('nope'); clearTimeout(undefined);
         var t1 = setTimeout(function(){}, 1), t2 = setTimeout(function(){}, 1); log.push(typeof t1 + (t2 > t1));",
    );
    settle(&mut s, 500);
    assert_eq!(run(&mut s, "log.join()"), "numbertrue,str,args:XYtrue,iv1,iv2,iv3");
    assert_eq!(s.pending_timers(), 0);
    // 인자 없는 호출은 TypeError
    assert_eq!(run(&mut s, "try { setTimeout(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
}

#[test]
fn nested_timers_are_clamped_to_four_ms_after_level_five() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.stamps = []; (function tick(n){ stamps.push(Math.round(performance.now())); if (n < 12) setTimeout(function(){ tick(n + 1); }, 0); })(0);");
    settle(&mut s, 1000);
    let v = run(&mut s, "stamps.join()");
    let stamps: Vec<i64> = v.split(',').map(|x| x.parse().unwrap()).collect();
    assert_eq!(stamps.len(), 13);
    // 처음 몇 번은 지연 0이라 시계가 거의 가지 않고, 중첩 수준이 5를 넘으면 매번 4ms 이상 벌어진다
    let gaps: Vec<i64> = stamps.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[..4].iter().all(|&g| g == 0), "{gaps:?}");
    assert!(gaps[6..].iter().all(|&g| g >= 4), "{gaps:?}");
}

#[test]
fn interval_does_not_extend_the_settle_deadline_and_pending_work_is_reported() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.n = 0; setInterval(function(){ n++; }, 100);");
    let r = settle(&mut s, 1000);
    assert_eq!(r.end, LoopEnd::Deadline);
    let n: i32 = run(&mut s, "n").parse().unwrap();
    assert_eq!(n, 10);
    assert_eq!(r.pending_timers, 1);
    // 기한 밖의 단발 타이머는 실행하지 않고 남긴다
    let mut s2 = session(PAGE);
    run(&mut s2, "globalThis.late = false; setTimeout(function(){ late = true; }, 5000);");
    let r2 = settle(&mut s2, 1500);
    assert_eq!(r2.end, LoopEnd::Deadline);
    assert_eq!(run(&mut s2, "String(late)"), "false");
    // 기다릴 것이 없으면 기한을 다 쓰지 않고 곧바로 끝난다
    let mut s3 = session(PAGE);
    run(&mut s3, "Promise.resolve().then(function(){});");
    let r3 = settle(&mut s3, 10_000);
    assert_eq!(r3.end, LoopEnd::Idle);
    assert_eq!(r3.elapsed_us, 0);
}

#[test]
fn unresolved_promises_do_not_hold_the_loop() {
    let mut s = session(PAGE);
    run(&mut s, "new Promise(function(){}); (async function(){ await new Promise(function(){}); })();");
    let r = settle(&mut s, 100);
    assert_eq!(r.end, LoopEnd::Idle);
}

#[test]
fn request_animation_frame_runs_in_frame_tasks() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.log = []; var id = requestAnimationFrame(function(t){ log.push('f1:' + (typeof t)); requestAnimationFrame(function(){ log.push('f2'); }); }); var c = requestAnimationFrame(function(){ log.push('cancelled'); }); cancelAnimationFrame(c);");
    settle(&mut s, 100);
    assert_eq!(run(&mut s, "log.join()"), "f1:number,f2");
}

// ---- 한도: 끝나지 않는 실행은 제한 시간 안에 실패하고, 어떤 한도였는지 알 수 있다

fn limited(wall_ms: u64) -> SessionConfig {
    SessionConfig { virtual_time: true, limits: Limits { sync_wall: Some(Duration::from_millis(wall_ms)), ..Default::default() }, ..Default::default() }
}

#[test]
fn infinite_synchronous_loop_is_terminated() {
    let mut s = session_with(PAGE, limited(300));
    let t = Instant::now();
    let err = run_err(&mut s, "while (true) {}");
    assert_eq!(err, EvalError::Halted(Limit::Wall));
    assert!(t.elapsed() < Duration::from_secs(5));
    // 멈춘 세션은 이후 호출도 같은 오류를 돌려준다(성공으로 위장하지 않는다)
    assert_eq!(run_err(&mut s, "1 + 1"), EvalError::Halted(Limit::Wall));
    assert_eq!(s.halted(), Some(Limit::Wall));
}

#[test]
fn endless_promise_chain_is_terminated() {
    let mut s = session_with(PAGE, limited(300));
    let t = Instant::now();
    let err = run_err(&mut s, "(function f(){ Promise.resolve().then(f); })();");
    assert_eq!(err, EvalError::Halted(Limit::Wall));
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn endless_microtask_queue_via_queue_microtask_is_terminated() {
    let mut s = session_with(PAGE, limited(300));
    let err = run_err(&mut s, "var c = 0; (function f(){ c++; queueMicrotask(f); })();");
    assert_eq!(err, EvalError::Halted(Limit::Wall));
}

#[test]
fn guarded_entry_for_long_scripts_and_promises_takes_a_per_call_wall() {
    // helper의 시간 한도에 연결할 전용 진입점: 호출마다 상한을 줄 수 있다
    let mut s = session(PAGE);
    let t = Instant::now();
    let e = s.eval_with_wall("loop.js", "for (;;) {}", Duration::from_millis(200));
    assert_eq!(e, Err(EvalError::Halted(Limit::Wall)));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    let mut p = session(PAGE);
    let e = p.eval_with_wall("promise.js", "(async function spin(){ for (;;) { await null; } })();", Duration::from_millis(200));
    assert_eq!(e, Err(EvalError::Halted(Limit::Wall)));
    // 상한 안에 끝나는 일은 그대로 성공한다
    let mut ok = session(PAGE);
    assert_eq!(ok.eval_with_wall("ok.js", "(async function(){ for (var i = 0; i < 1000; i++) await null; globalThis.done = true; })(); 'started'", Duration::from_secs(5)), Ok("started".to_string()));
    assert_eq!(run(&mut ok, "String(done)"), "true");
}

#[test]
fn runaway_timer_task_is_terminated_inside_the_loop() {
    let mut s = session_with(PAGE, limited(300));
    run(&mut s, "setTimeout(function(){ while (true) {} }, 10);");
    let r = settle(&mut s, 1000);
    assert_eq!(r.end, LoopEnd::Halted(Limit::Wall));
}

#[test]
fn too_many_timers_halts_the_session() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_timers: 100, ..Default::default() }, ..Default::default() });
    let err = run_err(&mut s, "for (var i = 0; i < 1000; i++) setTimeout(function(){}, 1000000);");
    assert_eq!(err, EvalError::Halted(Limit::Timers));
}

#[test]
fn task_count_limit_stops_a_zero_delay_storm_that_finishes_instantly_in_virtual_time() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_tasks: 50, ..Default::default() }, ..Default::default() });
    run(&mut s, "(function f(){ setTimeout(f, 0); })();");
    let r = settle(&mut s, 60_000);
    assert_eq!(r.end, LoopEnd::Halted(Limit::Tasks));
}

#[test]
fn node_limit_halts_a_dom_bomb() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_nodes: 5_000, ..Default::default() }, ..Default::default() });
    let err = run_err(&mut s, "var f = document.createDocumentFragment(); for (var i = 0; i < 100000; i++) f.appendChild(document.createElement('div'));");
    assert_eq!(err, EvalError::Halted(Limit::Nodes));
}

#[test]
fn inner_html_bomb_is_stopped() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_nodes: 20_000, ..Default::default() }, ..Default::default() });
    let err = run_err(&mut s, "document.body.innerHTML = '<p>x</p>'.repeat(100000);");
    assert_eq!(err, EvalError::Halted(Limit::Nodes));
}

#[test]
fn heap_limit_stops_a_memory_bomb() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_heap_bytes: Some(64 * 1024 * 1024), sync_wall: Some(Duration::from_secs(20)), ..Default::default() }, ..Default::default() });
    let err = run_err(&mut s, "var a = []; for (;;) a.push(new Array(1000000).fill(1));");
    assert_eq!(err, EvalError::Halted(Limit::Heap));
}

#[test]
fn script_errors_are_task_failures_not_session_failures() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.after = []; setTimeout(function(){ throw new TypeError('bad task'); }, 1); setTimeout(function(){ after.push('still runs'); }, 2); Promise.reject(new Error('rej')).catch(function(){});");
    let r = settle(&mut s, 50);
    assert_eq!(r.end, LoopEnd::Idle);
    assert_eq!(run(&mut s, "after.join()"), "still runs");
    assert!(s.script_errors().iter().any(|e| e.message == "bad task"));
    // eval 자체의 예외는 오류로 돌아온다
    assert!(matches!(run_err(&mut s, "throw new Error('direct')"), EvalError::Script(m) if m.contains("direct")));
    // 그래도 세션은 계속 쓸 수 있다
    assert_eq!(run(&mut s, "1 + 1"), "2");
}
