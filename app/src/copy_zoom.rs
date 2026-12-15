//! 확대한 사이트의 복사본 호스트 배율을 맞춘다.
//!
//! 크롬의 확대(Cmd +/-)는 호스트별이다. 110%로 보던 페이지의 복사본은 코어가 110% 단계의 호스트(`tabripple://frozen-z110/…`,
//! `tabripple_core::frozen_url::zoom_base`)에 열고, 이 모듈은 그 호스트의 배율을 이름의 배율로 맞춘다. 그러면 복사본이 살아 있던 탭과 같은
//! CSS 뷰포트·devicePixelRatio·스크롤 좌표로 그려지고, HTML 복사본을 검증하는 숨은 대상도 같은 호스트에서 열려 같은 배율로 견준다.
//!
//! 왜 이렇게 하는가: CEF 156의 `SetZoomLevel`은 크롬 방식에서 `ZoomController::SetZoomLevel`이라 지금 문서의 **호스트** 배율을 바꾸고(프로필 설정
//! `partition.per_host_zoom_levels`에 남는다) 탭별 배율 모드는 열어 주지 않는다. CDP에도 브라우저 배율을 바꾸는 명령이 없다. 화면 흉내
//! (`Emulation.setDeviceMetricsOverride`)로 탭 하나만 맞추는 길은 흉내가 살아 있는 페이지로 새어 나갈 수 있어(서비스 워커·bfcache·네트워크 없는 이동) 버렸다.
//! 그래서 단계마다 호스트를 두고 그 호스트를 보이는 탭에서 그 호스트의 배율을 한 번 맞춘다. 배율은 프로필에 남으므로 다음 실행부터는 맞출 일이 없다.
//!
//! 언제 맞추는가: 탭의 주 프레임 주소가 동결 화면으로 바뀔 때마다(`DisplayHandler::on_address_change`, 동결·복원·다시 열기·뒤로 가기)
//! 그 탭의 배율이 그 호스트의 배율과 다르면 맞춘다. 같은 단계의 처음 복사본이 아니면 이미 맞아 아무것도 하지 않는다.
//! 맞추는 일은 UI 스레드의 다음 작업으로 미루고(`EnforceZoom`), 그때 주 프레임이 **아직 그 호스트에 있을 때만** 한다: 그 사이 탭이 사이트로
//! 되살아났으면 맞추지 않는다(사이트의 배율을 바꾸지 않는다). 우리가 바꾸는 배율은 동결 화면 호스트의 것뿐이다.
//!
//! 사용자가 복사본에서 확대하면: Cmd +/-/0과 메뉴의 확대는 `frozen_cmd.rs`가 가로채 탭을 되살린 뒤 사이트에 한다(크롬에서 그 페이지를 확대한 것과 같다).
//! 그 밖의 길(주소창의 확대 말풍선 단추)로 복사본 호스트의 배율이 바뀌면 같은 단계의 복사본이 모두 그 배율이 되고, 그 단계의 복사본이 다음에 열릴 때
//! 이름의 배율로 되돌린다.
//!
//! 크롬 기본 배율(설정 > 모양 > 페이지 확대/축소)을 110%로 둔 사용자가 주된 경우다. 그 사용자는 항목이 없는 사이트를 모두 110%로 보고, 100%는 따로 고른 사이트다.
//! - CEF 156의 `SetZoomLevel(0.0)`은 100%가 아니라 "기본 배율로 되돌리기"다(`CefBrowserHostBase::SetZoomLevel`: 0.0이면 `GetDefaultZoomLevel()`로 바꾼다).
//!   그래서 100% 호스트(`frozen-z100`)에는 0이 아닌 아주 작은 수준(`frozen_url::EXACT_100_LEVEL`)을 건다. 크로미움은 그것을 100%로 그린다.
//! - 단계 호스트에 건 수준이 기본 배율과 같으면 크로미움은 그 호스트의 항목을 지운다(`HostZoomMap`): 기본 배율이 110%면 `frozen-z110`은 항목 없이 110%다.
//!   나중에 기본 배율을 바꾸면 그 호스트도 따라가고, 그 단계의 복사본이 다음에 열릴 때 다시 이름의 배율로 맞춘다.
//!
//! 기본 호스트(`frozen`: 단계를 모르는 예전 복사본, 단계가 아닌 배율, 자리표시 화면)는 크롬 기본 배율로 둔다(`SetZoomLevel(0.0)`, 항목이 지워진다).
//! 예전 복사본은 이 호스트가 기본 배율을 따를 때 찍혔고 대부분의 사이트도 기본 배율이라 그 배율이 가장 맞을 법하다(기본 배율 110%의 사용자에게 100%로 그리면
//! 대부분 작아 보인다). 예전 버전에서는 복사본을 보며 Cmd +를 누르면 이 호스트의 배율이 바뀌어 프로필에 남았고, 그 흔적도 다음 복사본이 열릴 때 거둔다.
//!
//! 크롬 설정의 "확대/축소 수준" 목록(chrome://settings/content/zoomLevels)에는 쓰인 단계마다 `frozen-z110` 같은 항목이 하나씩 남는다(단계는 16개뿐이다).
//! 크롬이 사이트마다 남기는 항목과 같은 것이고 복사본 화면에만 쓰인다. 사용자가 지워도 그 단계의 복사본이 다음에 열릴 때 다시 맞춘다.
//! 설정에서 지우는 것(시작할 때 `SetPreference`로 거두기)은 하지 않는다: 크로미움은 이 설정을 시작할 때만 읽어 실행 중에는 목록에서 사라지지 않고,
//! 다음 실행의 첫 복사본이 다시 배율 없이 열렸다가 맞춰지는 일만 늘어난다.

use crate::engine::FROZEN_BASE;
use cef::*;
use tabripple_core::frozen_url;

/// 확대 단계마다의 호스트 이름(`frozen-z25` … `frozen-z500`). 스킴 핸들러를 이 호스트들에도 건다(`scheme.rs`).
pub fn zoom_hosts() -> Vec<String> {
    frozen_url::ZOOM_STEPS
        .iter()
        .filter_map(|(step, _)| {
            let base = frozen_url::zoom_base(FROZEN_BASE, Some(*step));
            (base != FROZEN_BASE).then(|| base.trim_start_matches("tabripple://").trim_end_matches('/').to_string())
        })
        .collect()
}

/// 이 주소가 동결 화면이고 탭의 지금 배율(`current`, 크로미움의 확대 수준)이 그 호스트의 배율과 다르면 `CefBrowserHost::SetZoomLevel`에 줄 값:
/// 확대 단계 호스트는 그 단계의 수준(100%는 `frozen_url::EXACT_100_LEVEL`), 기본 호스트는 크롬 기본 배율(`default`)이 목표이고 0.0(CEF의 "기본 배율로 되돌리기")을 준다.
/// 동결 화면이 아닌 주소·이미 맞은 배율이면 None.
pub fn level_to_set(url: &str, current: f64, default: f64) -> Option<f64> {
    let (target, set) = match frozen_url::parse(FROZEN_BASE, url)?.zoom {
        Some(step) => (frozen_url::zoom_level(step)?, frozen_url::host_level(step)?),
        None => (default, 0.0),
    };
    // 크로미움이 같은 배율로 보는 차이(`blink::ZoomValuesEqual`: 0.001) 안이면 그대로 둔다
    ((current - target).abs() > 0.001).then_some(set)
}

/// 주 프레임 주소가 바뀌었다(`DisplayHandler::on_address_change`, UI 스레드). 동결 화면이면 배율 맞추기를 다음 작업으로 미룬다:
/// 이 알림은 이동이 커밋되는 중에 오므로 크롬의 배율 상태(`ZoomController`)가 새 문서로 바뀐 뒤에 보고 맞춘다.
pub fn on_address_change(browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
    let (Some(browser), Some(frame), Some(url)) = (browser, frame, url) else { return };
    if frame.is_main() != 1 || !frozen_url::is_frozen(FROZEN_BASE, &url.to_string()) {
        return;
    }
    post_task(ThreadId::UI, Some(&mut EnforceZoom::new(browser.clone())));
}

wrap_task! {
    struct EnforceZoom {
        browser: Browser,
    }

    impl Task {
        fn execute(&self) {
            // 지금 커밋된 주소로 다시 본다: 그 사이 사이트로 되살아났거나 다른 곳으로 갔으면 맞추지 않는다(사이트의 배율은 건드리지 않는다)
            let Some(url) = self.browser.main_frame().map(|f| CefString::from(&f.url()).to_string()) else { return };
            let Some(host) = self.browser.host() else { return };
            let (current, default) = (host.zoom_level(), host.default_zoom_level());
            let Some(level) = level_to_set(&url, current, default) else { return };
            // (로그는 주소를 가리므로 단계 숫자만 적는다)
            let which = match frozen_url::parse(FROZEN_BASE, &url).and_then(|p| p.zoom) {
                Some(step) => format!("the {step}% copy host to zoom level {level:.4}"),
                None => format!("the default frozen host to the browser default zoom level {default:.4}"),
            };
            tabripple_core::trace::log(format!("copy zoom: setting {which} (was {current:.4}, browser default {default:.4})"));
            host.set_zoom_level(level);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 스킴 핸들러를 거는 호스트는 크롬의 확대 단계마다 하나다(100% 포함 17개). 코어가 복사본을 여는 호스트와 같다.
    #[test]
    fn every_zoom_step_has_a_host_and_the_core_opens_copies_there() {
        let hosts = zoom_hosts();
        assert_eq!(hosts.len(), 17);
        assert!(hosts.contains(&"frozen-z110".to_string()) && hosts.contains(&"frozen-z125".to_string()) && hosts.contains(&"frozen-z33".to_string()));
        assert!(hosts.contains(&"frozen-z100".to_string()));
        assert!(!hosts.iter().any(|h| h == "frozen" || h.contains('/')));
        for h in &hosts {
            assert!(frozen_url::is_frozen(FROZEN_BASE, &format!("tabripple://{h}/abc?u=https%3A%2F%2Fa.com%2F")), "{h}");
        }
    }

    /// 동결 화면의 배율이 그 호스트의 배율(확대 단계 호스트는 이름의 배율, 기본 호스트는 크롬 기본 배율)과 다를 때만 맞춘다. 사이트·이미 맞은 배율은 그대로다.
    #[test]
    fn only_a_copy_at_a_different_level_than_its_host_is_set() {
        let z110 = frozen_url::build(&frozen_url::zoom_base(FROZEN_BASE, Some(110)), "abc", "https://a.com/");
        let l110 = frozen_url::zoom_level(110).unwrap();
        for default in [0.0, l110, 1.2239] {
            assert_eq!(level_to_set(&z110, 0.0, default), Some(l110));
            assert_eq!(level_to_set(&z110, 1.2239, default), Some(l110), "someone zoomed the shared host: put it back");
            assert_eq!(level_to_set(&z110, l110, default), None);
            assert_eq!(level_to_set(&z110, l110 + 0.0005, default), None);
        }
        assert_eq!(level_to_set(&frozen_url::resource(&frozen_url::zoom_base(FROZEN_BASE, Some(90)), "abc", "h/index"), 0.0, 0.0), frozen_url::zoom_level(90));
        // 사이트와 동결 화면이 아닌 주소는 맞추지 않는다
        assert_eq!(level_to_set("https://a.com/", 0.0, 0.0), None);
        assert_eq!(level_to_set("https://a.com/", 2.0, l110), None);
        assert_eq!(level_to_set("tabripple://frozen-z111/abc", 0.0, l110), None);
        assert_eq!(level_to_set("tabripple://archive/", 1.0, 0.0), None);
    }

    /// 크롬 기본 배율이 110%여도 100% 호스트는 정확히 100%로 맞춘다: CEF의 `SetZoomLevel(0.0)`은 기본 배율(110%)로 되돌리므로 0이 아닌 아주 작은 수준을 준다.
    /// 기본 배율이 100%면 그 호스트는 이미 100%라 아무것도 하지 않는다.
    #[test]
    fn the_100_percent_host_is_set_to_exactly_100_percent_under_a_110_percent_default() {
        let z100 = frozen_url::build(&frozen_url::zoom_base(FROZEN_BASE, Some(100)), "abc", "https://a.com/");
        let l110 = frozen_url::zoom_level(110).unwrap();
        assert_eq!(level_to_set(&z100, l110, l110), Some(frozen_url::EXACT_100_LEVEL));
        assert_ne!(level_to_set(&z100, l110, l110), Some(0.0), "0.0 would reset it to the 110% default");
        assert_eq!(level_to_set(&z100, frozen_url::EXACT_100_LEVEL, l110), None, "already at 100%");
        assert_eq!(level_to_set(&z100, 0.0, 0.0), None);
        assert_eq!(level_to_set(&z100, 0.5, 0.0), Some(frozen_url::EXACT_100_LEVEL));
    }

    /// 기본 호스트(단계를 모르는 예전 복사본, 단계가 아닌 배율, 자리표시 화면)는 크롬 기본 배율로 둔다(0.0: CEF의 "기본 배율로 되돌리기", 항목이 지워진다).
    /// 기본 배율이 110%면 예전 복사본은 110%로 그려진다(그 배율로 찍혔을 법하다). 예전 버전에서 그 호스트에 남은 다른 배율은 거둔다.
    #[test]
    fn the_default_host_follows_the_browser_default_zoom() {
        let plain = frozen_url::build(FROZEN_BASE, "abc", "https://a.com/");
        let l110 = frozen_url::zoom_level(110).unwrap();
        // 기본 배율 110%: 그 호스트가 110%면 그대로, 100%·125%로 남아 있으면 기본 배율로 되돌린다
        assert_eq!(level_to_set(&plain, l110, l110), None);
        assert_eq!(level_to_set(&plain, 0.0, l110), Some(0.0));
        assert_eq!(level_to_set(&plain, 1.2239, l110), Some(0.0));
        // 기본 배율 100%: 예전 버전에서 복사본을 확대해 남은 110%를 거둔다
        assert_eq!(level_to_set(&plain, l110, 0.0), Some(0.0));
        assert_eq!(level_to_set(&plain, 0.0, 0.0), None);
        assert_eq!(level_to_set(&frozen_url::build_lazy(FROZEN_BASE, "abc", "https://a.com/", "t"), -1.0, 0.0), Some(0.0));
    }
}
