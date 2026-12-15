//! `idle::pressure_pulse`가 실제 크로미움(헤드리스 Chrome for Testing, 파이프)에서 받아들여지고, 보낸 뒤에도 브라우저가 멀쩡히 답하는지.
//! 메모리가 얼마나 줄어드는지는 여기서 보지 않는다(헤드리스는 GPU가 달라 거의 줄지 않는다. `desktop/bench/README.md`).
mod support;

use serde_json::json;
use support::Chrome;
use tabripple_core::cdp::Cdp;
use tabripple_core::idle::{Level, pressure_pulse};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressure_pulse_is_accepted_and_the_browser_keeps_working() {
    let (_chrome, link) = Chrome::launch_pipe(&[]);
    let cdp = Cdp::start(link);
    // 파이프가 붙을 때까지
    let mut ok = false;
    for _ in 0..50 {
        if cdp.browser("Browser.getVersion", json!({})).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ok, "browser did not answer over the pipe");

    pressure_pulse(&cdp, Level::Moderate).await.expect("moderate pulse");
    pressure_pulse(&cdp, Level::Critical).await.expect("critical pulse");
    // 두 번 연달아 보내도(억제를 이미 풀었는데 다시 감싸도) 받아들인다
    pressure_pulse(&cdp, Level::Moderate).await.expect("second moderate pulse");

    // 브라우저가 계속 일한다: 새 탭을 열고 닫을 수 있다
    let r = cdp.browser("Target.createTarget", json!({ "url": "about:blank" })).await.expect("create target after pulse");
    let id = r["targetId"].as_str().expect("target id").to_string();
    cdp.browser("Target.closeTarget", json!({ "targetId": id })).await.expect("close target");
}
