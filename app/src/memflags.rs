//! 메모리 바닥을 낮추는 크로미움 기능 스위치. 브라우저 프로세스 명령줄에만, 이 파일 한 곳에서 더한다(`app.rs`가 부른다).
//!
//! 고른 기준: 웹 스토어 확장, 동영상·WebGL, 샌드박스, 사이트 격리가 그대로여야 한다. 그래서 프로세스를 합치는 스위치
//! (`--in-process-gpu`, 네트워크 서비스 프로세스 안으로, `--single-process`)와 보안 완화를 끄는 스위치
//! (PartitionAlloc 격리 대기열, BackupRefPtr)는 아꼈을 메모리가 있어도 쓰지 않는다. 후보별 측정·판단은 `desktop/bench/README.md`.
//! 예전에 넷(아래 두 가지와 최적화 가이드 둘)을 함께 끄면 헤드리스 Chrome for Testing 156에서 빈 탭 하나 290 → 262MB, 사이트 5개(40초 뒤) 427 → 387MB였다.
//!
//! - `SpareRendererForSitePerProcess` 끔: 탭이 쓰지 않는 "예비" 렌더러를 늘 하나(이 빌드는 둘까지) 띄워 두지 않는다.
//!   헤드리스 Chrome for Testing 156에서 렌더러 2개, 약 30MB가 줄었다(창이 있는 앱은 렌더러 바닥이 30MB라 더 크다).
//!   대가: 새 사이트로 처음 갈 때 프로세스를 그 자리에서 띄운다(빈 프로세스 준비 시간만큼 늦다). 주소창에 입력할 때처럼
//!   크롬이 따로 준비시키는 경우(`WarmupSpare`)는 그대로 돈다. `--renderer-process-limit`에 닿으면 원래도 예비 렌더러가 없다.
//! - `PreloadTopChromeWebUI` 끔: 창을 만들 때 탭 검색 같은 크롬 자체 WebUI를 숨은 렌더러에 미리 불러 두지 않는다.
//!   처음 열 때 조금 늦게 뜬다. 헤드리스에는 창 UI가 없어 재지 못했다(창이 있는 앱에서 렌더러 하나, 40~90MB로 추정).
//! 위 두 가지는 **강한 메모리 절약 모드**(설정 화면, 기본 꺼짐: `memsave.rs`)에서만 더한다. 평소에는 크로미움 기본 그대로다.
//! 최적화 가이드(`OptimizationHints`·`OptimizationGuideModelExecution`)는 더 이상 끄지 않는다: 언어 감지 모델(번역 제안)과 구글 쪽 힌트가 이쪽으로 온다.
//! 예전에 이 두 가지를 끄고 잰 값은 `desktop/bench/README.md`에 남아 있다(헤드리스에서 브라우저 프로세스가 약 33MB 적었다).
//!
//! 명령줄에 이미 `--disable-features`·`--enable-features`가 있으면(시험 구동기의 `TABRIPPLE_MEM_ARGS` 등) 그 값에 이어 붙인다.
//! 크로미움은 같은 스위치가 두 번 오면 마지막 것만 읽어 앞의 목록이 사라지기 때문이다. 사용자가 켜 둔 기능은 끄지 않는다.
//! 시험 번들에서 `TABRIPPLE_MEMFLAGS=0`이면 아무것도 더하지 않는다(대조 측정용, `testenv::memflags_enabled`).

use cef::*;

/// 강한 메모리 절약 모드에서 끄는 기능(크로미움 `BASE_FEATURE` 이름).
pub const DISABLE: &[&str] = &["SpareRendererForSitePerProcess", "PreloadTopChromeWebUI"];

const DISABLE_SWITCH: &str = "disable-features";
const ENABLE_SWITCH: &str = "enable-features";


/// 쉼표 목록 `existing`에 `add`를 이어 붙인다. 이미 있는 이름과 `keep`(반대쪽 목록에 있어 사용자가 정한 것)에 있는 이름은 넣지 않는다.
/// 기능 이름 뒤의 `:매개변수`·`<시험` 꼬리는 이름 비교에서 뺀다. 더할 것이 없으면 None.
pub fn merge(existing: &str, add: &[&str], keep: &str) -> Option<String> {
    let name = |s: &str| s.trim().split([':', '<']).next().unwrap_or("").trim_start_matches('*').to_string();
    let have: Vec<String> = existing.split(',').map(name).filter(|s| !s.is_empty()).collect();
    let kept: Vec<String> = keep.split(',').map(name).filter(|s| !s.is_empty()).collect();
    let extra: Vec<&str> = add.iter().copied().filter(|f| !have.iter().any(|h| h == f) && !kept.iter().any(|k| k == f)).collect();
    if extra.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = existing.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    parts.extend(extra);
    Some(parts.join(","))
}

fn switch_value(command_line: &CommandLine, name: &str) -> String {
    let key = CefString::from(name);
    if command_line.has_switch(Some(&key)) != 1 {
        return String::new();
    }
    let value: CefString = (&command_line.switch_value(Some(&key))).into();
    value.to_string()
}

/// 브라우저 프로세스 명령줄에 더한다(`App::on_before_command_line_processing`에서). 자식 프로세스는 브라우저가 기능 목록을 넘겨준다.
/// `strong`(강한 메모리 절약 모드)이 아니면 아무것도 더하지 않는다.
pub fn apply(command_line: &mut CommandLine, strong: bool) {
    if !strong {
        return;
    }
    if !crate::testenv::memflags_enabled() {
        tabripple_core::trace::log("memflags: off (test switch)");
        return;
    }
    let disabled = switch_value(command_line, DISABLE_SWITCH);
    let enabled = switch_value(command_line, ENABLE_SWITCH);
    if let Some(v) = merge(&disabled, DISABLE, &enabled) {
        tabripple_core::trace::log(format!("memflags: --{DISABLE_SWITCH}={v}"));
        // 먼저 지우고 더한다: 같은 스위치를 그냥 더하면 명령줄에 두 번 남아(첫 값은 낡은 목록) 보는 쪽마다 다른 값을 읽는다
        let key = CefString::from(DISABLE_SWITCH);
        command_line.remove_switch(Some(&key));
        command_line.append_switch_with_value(Some(&key), Some(&CefString::from(v.as_str())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_to_an_empty_list() {
        assert_eq!(merge("", &["A", "B"], "").as_deref(), Some("A,B"));
    }

    #[test]
    fn keeps_what_is_already_there_and_does_not_repeat() {
        assert_eq!(merge("X,A", &["A", "B"], "").as_deref(), Some("X,A,B"));
        assert_eq!(merge("A:p/1,B", &["A", "B"], ""), None);
    }

    #[test]
    fn never_disables_a_feature_the_command_line_enables() {
        // 시험 구동기가 `--enable-features=PreloadTopChromeWebUI`를 주면 그대로 둔다
        assert_eq!(merge("", &["A", "B"], "B:mode/2,C").as_deref(), Some("A"));
        assert_eq!(merge("", &["A"], "A<Trial"), None);
    }

    #[test]
    fn product_list_names_real_features() {
        // 이름은 크로미움 156 소스의 BASE_FEATURE 이름이다. 오타가 나면 크로미움은 조용히 무시한다.
        for f in DISABLE {
            assert!(!f.is_empty() && f.chars().all(|c| c.is_ascii_alphanumeric()), "{f}");
        }
    }
}
