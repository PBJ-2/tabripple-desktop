//! 에이전트 설정: `<data_dir>/agent.json`. 요청마다 다시 읽으므로 앱을 다시 켜지 않아도 바뀐 값이 적용된다.
//! 파일이 없거나 깨졌으면 기본값을 쓴다.
//!
//! 기본값은 "사용자가 허락한 자기 에이전트는 사용자처럼 본다"이다: 사용자 탭을 읽고 조작할 수 있고, 로컬 파일·브라우저 내부 화면으로도 이동하며,
//! 작업공간과 `web_read`는 사용자의 프로필·로그인을 쓴다. 바깥으로부터의 보호는 기본으로 켜져 있다: 처음 연결하는 프로그램은 앱 확인 창에서 허락해야 하고(`pairing`),
//! 소켓 자리를 가로챈 프로그램에는 아무것도 보내지 않으며, 시크릿 탭은 보이지 않고, 비밀번호·카드 번호·일회용 코드 칸의 값은 어디서든 가리고,
//! 스크린샷은 디스크에 남지 않고, `agent.log`에는 주소가 없다.
//! 더 좁히는 쪽(민감 사이트 숨김, 사용자 탭 입력값 숨김, 격리 작업공간, 유출 잠금)은 모두 켤 수 있는 설정으로 남아 있다.
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 기본값 이행의 현재 번호. 1은 이행 이전 판(`allow_local_urls`·`control_user_tabs`·`allow_eval`의 기본이 꺼짐), 2는 세 값의 기본을 켠 판,
/// 3은 쉬는 시간(`busy_secs`)의 기본을 30초에서 5분으로 늘린 판.
/// 번호는 설정 파일이 아니라 키체인 기록(`lock`)에 둔다: 파일을 고쳐 번호를 낮춰도 이행이 다시 돌지 않는다.
pub const DEFAULTS_VERSION: u32 = 3;

/// 쉬는 시간(`busy_secs`)의 옛 기본값(초). 이 값 그대로 적혀 있는 설정만 새 기본값으로 옮긴다(사용자가 고른 다른 값은 그대로).
pub const OLD_BUSY_SECS: u64 = 30;
/// 쉬는 시간의 새 기본값(초): 에이전트가 생각하는 동안 작업 탭이 얼지 않도록 5분.
pub const DEFAULT_BUSY_SECS: u64 = 300;

/// 옛 판(2판 미만)이 쓰던 기본값을 파일에 적힌 모습으로 되살린다. 옛 판에서는 파일에 없는 `control_user_tabs`가 꺼짐이었다.
/// 읽기를 꺼 둔 사용자(`read_user_tabs: false`)는 사용자 탭을 숨기려고 정한 것인데, 조작이 새 기본값(켬)으로 채워지면 `user_tabs_visible`이 탭을 다시 보이게 한다:
/// 그래서 그 키가 없으면 옛 기본값인 꺼짐을 파일에 적어 둔다. 값을 바꿨으면 true.
/// 파일을 구조체로 읽기 전에 날것의 JSON에 부른다(읽고 나면 빠진 키가 새 기본값으로 채워져 옛 값을 알 수 없다).
pub fn preserve_old_defaults_json(v: &mut serde_json::Value, from: u32) -> bool {
    if from >= 2 {
        return false;
    }
    let Some(obj) = v.as_object_mut() else { return false };
    if obj.get("read_user_tabs") == Some(&serde_json::Value::Bool(false)) && !obj.contains_key("control_user_tabs") {
        obj.insert("control_user_tabs".to_string(), serde_json::Value::Bool(false));
        return true;
    }
    false
}

/// 기본값이 바뀐 항목을 이행한다. 번호 `from`의 판이 쓰던 옛 기본값과 같은 값만 새 기본값으로 옮긴다.
/// - 2판 미만에서: `allow_local_urls`, `control_user_tabs`, `allow_eval`의 옛 기본(꺼짐)을 켬으로.
/// - 3판 미만에서: `busy_secs`가 옛 기본 30이면 300으로.
/// 사용자가 고른 값(옛 기본이 아닌 값)과 이 항목들이 아닌 값은 그대로 두고, 아예 없는 키는 건드리지 않는다(읽을 때 새 기본값이 채운다).
/// 단 하나, 읽기를 꺼 둔 사용자의 조작 키는 없으면 꺼짐으로 적어 둔다(`preserve_old_defaults_json`). 이것은 옮긴 값이 아니라 지킨 값이라 이름을 돌려주지 않는다:
/// 값이 바뀌었는지는 부른 쪽이 앞뒤를 견주어 알아야 한다(파일에 쓰는 일이 이름 목록이 비었다고 건너뛰면 지킨 값이 파일에 남지 않는다).
/// 옮긴 항목의 이름을 돌려준다. JSON 객체가 아니면 아무것도 하지 않는다.
pub fn migrate_defaults_json(v: &mut serde_json::Value, from: u32) -> Vec<&'static str> {
    let mut moved = Vec::new();
    if from >= DEFAULTS_VERSION {
        return moved;
    }
    // 읽기를 꺼 둔 사용자는 조작 키를 꺼짐으로 적어 둔다. 아래에서 그 키를 켬으로 옮기지 않게 먼저 한다
    preserve_old_defaults_json(v, from);
    let Some(obj) = v.as_object_mut() else { return moved };
    if from < 2 {
        // 읽기를 꺼 둔 사용자(`read_user_tabs: false`, 옛 기본이 아닌 값)는 사용자 탭을 숨기려고 정한 것이다: 조작을 켜면 `user_tabs_visible`이 탭을 다시 보이게 하므로 옮기지 않는다
        let hides_user_tabs = obj.get("read_user_tabs") == Some(&serde_json::Value::Bool(false));
        for key in ["allow_local_urls", "control_user_tabs", "allow_eval"] {
            if key == "control_user_tabs" && hides_user_tabs {
                continue;
            }
            if obj.get(key) == Some(&serde_json::Value::Bool(false)) {
                obj.insert(key.to_string(), serde_json::Value::Bool(true));
                moved.push(key);
            }
        }
    }
    // 쉬는 시간: 옛 기본값(30초) 그대로면 새 기본값으로. 사용자가 다른 값을 골랐으면 그 값이 남는다
    if obj.get("busy_secs").and_then(serde_json::Value::as_u64) == Some(OLD_BUSY_SECS) {
        obj.insert("busy_secs".to_string(), serde_json::json!(DEFAULT_BUSY_SECS));
        moved.push("busy_secs");
    }
    moved
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentSettings {
    /// `file://`, `chrome://`, `chrome-extension://`, `devtools://`, `view-source:`, `tabripple://` 같은 문서·브라우저 내부 주소로 이동하는 것을 허용한다. 기본은 켬.
    /// 탭리플 설정 화면은 이 설정과 상관없이 늘 닫혀 있다. `zoommtg:`·`slack:`·`tel:` 같은 외부 프로그램 주소는 이 설정과 별개로
    /// 크로미움의 외부 프로토콜 처리(OS 확인 창 포함)에 맡긴다(`urlcheck`).
    pub allow_local_urls: bool,
    /// 에이전트가 직접 내리는 코드 실행을 허용한다: `eval` 도구, 그리고 에이전트가 `open`·`goto`에 넘기는 `javascript:`·`data:`·`blob:` 주소. 기본은 켬.
    /// 페이지가 스스로 만든 `javascript:` 링크나 `blob:` 문서를 누르는 것은 이 설정과 상관없이 된다(`urlcheck::check_link`·`check_committed`).
    /// `eval`의 결과는 가리지 않는다: 페이지의 자바스크립트가 볼 수 있는 비밀 값은 결과로 돌아올 수 있다.
    pub allow_eval: bool,
    /// 사용자의 탭(에이전트가 열지 않은 탭)을 에이전트에게 보인다(목록·본문·스냅샷·스크린샷). 기본은 켬. 끄면 제목·주소도 보이지 않는다.
    /// 켜도 시크릿 창의 탭과 사용자가 `sensitive_sites`에 적은 사이트의 탭은 보이지 않는다(더 숨기려면 `hide_sensitive_sites`).
    pub read_user_tabs: bool,
    /// `read_user_tabs`로 보이는 사용자 탭에 클릭·입력·이동·닫기 같은 조작까지 허용한다. 기본은 켬.
    /// 시크릿 탭과 사용자가 `sensitive_sites`에 적은 사이트의 탭은 켜도 보이지 않으므로 조작할 수 없다.
    pub control_user_tabs: bool,
    /// 켜면(기본은 끔) 사용자 탭 중 기본 민감 사이트 목록(비밀번호 관리자, 은행·결제, 계정·신원 화면, `accounts.`·`login.` 같은 첫 라벨),
    /// 브라우저 내부 화면·파일·확장 화면, 디스크에 남기지 않는(no-store) 문서나 종류를 알 수 없는 문서의 탭을 에이전트에게 보이지 않는다.
    pub hide_sensitive_sites: bool,
    /// 사용자 탭 중 언제나 보이지 않을 사이트(`example.com`, `example.com/admin`). 사용자가 직접 적은 것이라 `hide_sensitive_sites`와 상관없이 숨긴다.
    pub sensitive_sites: Vec<String>,
    /// 켜면(기본은 끔) 사용자 탭의 스냅샷에서 입력칸 값을 모두 `value=[hidden]`으로 가린다. 비밀번호·카드 번호·일회용 코드 칸은 이 설정과 상관없이 늘 가린다.
    pub hide_user_tab_values: bool,
    /// 작업공간을 사용자의 프로필(모든 로그인)에서 열고, `open user_window=true`(사용자 창에 탭 열기)를 허용한다. 기본은 켬.
    /// 끄거나 `isolate_workspaces`를 켜면 작업공간은 격리된 브라우저 문맥이 된다.
    pub share_user_profile: bool,
    /// 켜면(기본은 끔) 작업공간마다 별도 브라우저 문맥(`Target.createBrowserContext`)을 써서 사용자의 로그인이 보이지 않고,
    /// `login_sites`의 쿠키만 복사해 넣는다. `web_read`도 `login_sites`의 주소에만 쿠키를 싣는다.
    pub isolate_workspaces: bool,
    /// 격리 작업공간(`isolate_workspaces`)과 그때의 가벼운 읽기(`web_read`)가 사용자의 로그인(쿠키)을 쓸 수 있는 사이트. 그 사이트와 하위 도메인의 쿠키만 넘긴다.
    /// 유출 잠금(`egress_lock_minutes`)에서는 데이터를 보내도 묻지 않는 사이트이기도 하다.
    pub login_sites: Vec<String>,
    /// 0보다 크면(기본은 0, 끔) 로그인한 내용(허용 사이트의 페이지, 쿠키를 실은 `web_read`, 사용자 탭)을 읽은 뒤 이 시간(분) 동안
    /// 허용 사이트가 아닌 곳으로 데이터를 실을 수 있는 동작(주소에 데이터가 실린 이동, 양식 전송, 글자 입력, 스크립트 실행)을 앱이 사용자에게 묻는다.
    pub egress_lock_minutes: u64,
    /// 에이전트가 마지막으로 쓴 뒤 이 시간(초) 동안은 그 탭을 동결하지 않는다. 기본은 300(5분): 에이전트가 생각하는 동안 작업 탭이 얼지 않게.
    /// 호출이 진행되는 동안은 이 값과 상관없이 늘 동결하지 않고, `hold`로 더 오래 붙들 수도 있다.
    pub busy_secs: u64,
    /// 스냅샷 글자 수 기본 상한.
    pub snapshot_max_chars: usize,
    /// 허락한 프로그램(예: Claude Code)이 실행 중일 때 그 프로그램이 띄운 프로세스(스크립트, 도우미)가 연결하면 묻지 않고 그 허락을 물려준다. 기본은 켬.
    /// 터미널·셸·IDE 같은 범용 실행기를 허락한 것은 물려주지 않는다(`pairing::find_inherited`). 물려받은 허락은 저장하지 않는다.
    pub inherit_clients: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            allow_local_urls: true,
            allow_eval: true,
            read_user_tabs: true,
            control_user_tabs: true,
            hide_sensitive_sites: false,
            sensitive_sites: Vec::new(),
            hide_user_tab_values: false,
            share_user_profile: true,
            isolate_workspaces: false,
            login_sites: Vec::new(),
            egress_lock_minutes: 0,
            busy_secs: DEFAULT_BUSY_SECS,
            snapshot_max_chars: 20_000,
            inherit_clients: true,
        }
    }
}

impl AgentSettings {
    pub fn load(path: &Path) -> AgentSettings {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// 사용자 탭을 에이전트에게 보일 수 있는가(그래도 탭마다 민감 여부를 따로 본다).
    pub fn user_tabs_visible(&self) -> bool {
        self.read_user_tabs
    }

    pub fn user_tabs_controllable(&self) -> bool {
        self.user_tabs_visible() && self.control_user_tabs
    }

    /// 작업공간을 격리된 브라우저 문맥에서 여는가(`isolate_workspaces`를 켰거나 `share_user_profile`을 껐다).
    /// 그때는 `web_read`도 `login_sites`의 주소에만 쿠키를 싣는다.
    pub fn isolated(&self) -> bool {
        self.isolate_workspaces || !self.share_user_profile
    }

    /// 정리한 로그인 허용 사이트 호스트들.
    pub fn grants(&self) -> Vec<String> {
        crate::privacy::grant_hosts(&self.login_sites)
    }

    /// 파일에서 읽는다. 없거나 깨졌으면 None.
    pub fn read_file(path: &Path) -> Option<AgentSettings> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// 앱 밖에서 바뀔 수 있는 파일의 값(`self`)을 앱이 마지막으로 봉인한 값(`sealed`)과 합친다(설정 잠금, `tabripple_core::seal`).
    /// 접근을 넓히거나 보호를 줄이는 쪽의 바깥 변경은 버리고 봉인한 값을 유지하며, 좁히는 쪽(더 숨기고 더 막는 변경)은 받는다.
    /// 버린 항목의 이름(`agent.json`의 키)을 함께 돌려준다. 값에 따른 이름만 있고 값은 없다.
    /// 봉인한 값과 같으면 아무것도 버리지 않는다. 사용 편의 값(`busy_secs`, `snapshot_max_chars`)은 접근을 바꾸지 않아 파일 값을 쓴다.
    pub fn merge_untrusted(&self, sealed: &AgentSettings) -> (AgentSettings, Vec<&'static str>) {
        let mut out = self.clone();
        let mut ignored = Vec::new();
        // 켜면 접근이 넓어지는 값: 둘 다 켜져 있을 때만 켠다
        for (name, file, base, slot) in [
            ("allow_local_urls", self.allow_local_urls, sealed.allow_local_urls, &mut out.allow_local_urls),
            ("allow_eval", self.allow_eval, sealed.allow_eval, &mut out.allow_eval),
            ("read_user_tabs", self.read_user_tabs, sealed.read_user_tabs, &mut out.read_user_tabs),
            ("control_user_tabs", self.control_user_tabs, sealed.control_user_tabs, &mut out.control_user_tabs),
            ("share_user_profile", self.share_user_profile, sealed.share_user_profile, &mut out.share_user_profile),
            ("inherit_clients", self.inherit_clients, sealed.inherit_clients, &mut out.inherit_clients),
        ] {
            *slot = file && base;
            if file && !base {
                ignored.push(name);
            }
        }
        // 켜면 보호가 늘어나는 값: 하나라도 켜져 있으면 켠다
        for (name, file, base, slot) in [
            ("hide_sensitive_sites", self.hide_sensitive_sites, sealed.hide_sensitive_sites, &mut out.hide_sensitive_sites),
            ("hide_user_tab_values", self.hide_user_tab_values, sealed.hide_user_tab_values, &mut out.hide_user_tab_values),
            ("isolate_workspaces", self.isolate_workspaces, sealed.isolate_workspaces, &mut out.isolate_workspaces),
        ] {
            *slot = file || base;
            if !file && base {
                ignored.push(name);
            }
        }
        // 숨길 사이트: 봉인한 항목은 빠지지 않는다(더 적는 것은 받는다)
        let mut hidden = sealed.sensitive_sites.clone();
        for s in &self.sensitive_sites {
            if !hidden.contains(s) {
                hidden.push(s.clone());
            }
        }
        if sealed.sensitive_sites.iter().any(|s| !self.sensitive_sites.contains(s)) {
            ignored.push("sensitive_sites");
        }
        out.sensitive_sites = hidden;
        // 로그인 허용 사이트: 봉인한 것 중 파일에도 있는 것만(새로 적은 항목은 접근을 넓힌다)
        out.login_sites = sealed.login_sites.iter().filter(|s| self.login_sites.contains(s)).cloned().collect();
        if self.login_sites.iter().any(|s| !sealed.login_sites.contains(s)) {
            ignored.push("login_sites");
        }
        // 유출 잠금: 시간이 길수록 좁다
        out.egress_lock_minutes = self.egress_lock_minutes.max(sealed.egress_lock_minutes);
        if self.egress_lock_minutes < sealed.egress_lock_minutes {
            ignored.push("egress_lock_minutes");
        }
        (out, ignored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 기본값: 사용자의 에이전트는 사용자 탭을 읽고 조작하며 로컬 문서로도 이동하고, 작업공간과 `web_read`는 사용자 프로필을 쓴다.
    /// 좁히는 설정은 모두 꺼져 있다. `allow_eval`도 기본이 켬이다.
    #[test]
    fn defaults_let_the_users_own_agent_see_like_the_user() {
        let s = AgentSettings::default();
        assert!(s.allow_local_urls && s.control_user_tabs && s.allow_eval, "local documents, user tabs and eval are open to the user's own agent by default");
        assert!(s.read_user_tabs && s.user_tabs_visible(), "user tabs are readable by default");
        assert!(!s.hide_sensitive_sites && !s.hide_user_tab_values && s.sensitive_sites.is_empty());
        assert!(s.share_user_profile && !s.isolate_workspaces && !s.isolated(), "workspaces share the user's profile by default");
        assert!(s.login_sites.is_empty() && s.grants().is_empty());
        assert_eq!(s.egress_lock_minutes, 0, "the egress lock is opt-in");
        assert_eq!(s.busy_secs, 300, "the idle time before a task tab may freeze is 5 minutes by default");
    }

    /// 격리는 `isolate_workspaces`로 켜고, 예전(agenttrust) 설정 파일의 `share_user_profile: false`도 격리로 읽는다.
    #[test]
    fn isolation_is_opt_in_either_way() {
        let iso: AgentSettings = serde_json::from_str(r#"{"isolate_workspaces": true}"#).unwrap();
        assert!(iso.isolated() && iso.share_user_profile);
        let old: AgentSettings = serde_json::from_str(r#"{"share_user_profile": false}"#).unwrap();
        assert!(old.isolated());
        let read_off: AgentSettings = serde_json::from_str(r#"{"read_user_tabs": false}"#).unwrap();
        assert!(read_off.control_user_tabs && !read_off.user_tabs_visible() && !read_off.user_tabs_controllable());
        let strict: AgentSettings = serde_json::from_str(r#"{"read_user_tabs": false, "control_user_tabs": false}"#).unwrap();
        assert!(!strict.user_tabs_visible());
    }

    fn names(v: Vec<&'static str>) -> Vec<&'static str> {
        let mut v = v;
        v.sort();
        v
    }

    /// 바깥 변경이 접근을 넓히거나 보호를 줄이면 봉인한 값이 이기고, 좁히는 변경은 받는다.
    #[test]
    fn outside_edits_can_only_narrow() {
        // 사용자가 세 값을 꺼 둔 기준: 바깥에서 다시 켜는 것은 접근을 넓히므로 받지 않는다
        let sealed = AgentSettings { allow_local_urls: false, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() };
        let widened = AgentSettings {
            allow_eval: true,
            allow_local_urls: true,
            control_user_tabs: true,
            login_sites: vec!["bank.example".into()],
            ..AgentSettings::default()
        };
        let (eff, ignored) = widened.merge_untrusted(&sealed);
        assert_eq!(eff, sealed);
        assert_eq!(names(ignored), vec!["allow_eval", "allow_local_urls", "control_user_tabs", "login_sites"]);
        // 기본 기준에서는 새 기본값(켬)을 파일이 그대로 가져도 버릴 것이 없고, 끄는 변경은 좁히는 것이라 받는다
        let sealed = AgentSettings::default();
        let (eff, ignored) = sealed.merge_untrusted(&sealed);
        assert!(eff.allow_local_urls && eff.control_user_tabs && eff.allow_eval && ignored.is_empty());
        let off = AgentSettings { allow_local_urls: false, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() };
        let (eff, ignored) = off.merge_untrusted(&sealed);
        assert_eq!(eff, off);
        assert!(ignored.is_empty());
        // 좁히는 바깥 변경은 받는다
        let narrowed = AgentSettings {
            read_user_tabs: false,
            share_user_profile: false,
            hide_sensitive_sites: true,
            hide_user_tab_values: true,
            isolate_workspaces: true,
            sensitive_sites: vec!["a.com".into()],
            egress_lock_minutes: 30,
            busy_secs: 5,
            ..AgentSettings::default()
        };
        let (eff, ignored) = narrowed.merge_untrusted(&sealed);
        assert_eq!(eff, narrowed);
        assert!(ignored.is_empty());
    }

    /// 봉인한 보호를 바깥에서 끄거나 지우면 되돌린다. 봉인한 로그인 허용·숨김 항목도 같다.
    #[test]
    fn outside_edits_cannot_remove_sealed_protection() {
        let sealed = AgentSettings {
            hide_sensitive_sites: true,
            isolate_workspaces: true,
            sensitive_sites: vec!["a.com".into(), "b.com".into()],
            login_sites: vec!["x.com".into(), "y.com".into()],
            egress_lock_minutes: 30,
            ..AgentSettings::default()
        };
        let stripped = AgentSettings { sensitive_sites: vec!["a.com".into()], login_sites: vec!["x.com".into()], egress_lock_minutes: 5, ..AgentSettings::default() };
        let (eff, ignored) = stripped.merge_untrusted(&sealed);
        assert!(eff.hide_sensitive_sites && eff.isolate_workspaces && eff.allow_eval);
        assert_eq!(eff.sensitive_sites, vec!["a.com", "b.com"]);
        assert_eq!(eff.egress_lock_minutes, 30);
        // 로그인 허용을 줄이는 것은 좁히는 것이라 받는다
        assert_eq!(eff.login_sites, vec!["x.com"]);
        assert_eq!(names(ignored), vec!["egress_lock_minutes", "hide_sensitive_sites", "isolate_workspaces", "sensitive_sites"]);
        // 봉인한 값과 같으면 아무것도 버리지 않는다
        let (same, none) = sealed.merge_untrusted(&sealed);
        assert_eq!(same, sealed);
        assert!(none.is_empty());
    }

    /// 이행은 옛 기본값(꺼짐)과 같은 세 항목만 켬으로 옮기고, 이미 켠 값과 다른 항목, 없는 키, 이미 이행한 번호는 건드리지 않는다.
    #[test]
    fn defaults_migration_moves_only_old_default_values_of_the_three_keys() {
        let old = serde_json::to_value(AgentSettings { allow_local_urls: false, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() }).unwrap();
        let mut v = old.clone();
        assert_eq!(migrate_defaults_json(&mut v, 1), vec!["allow_local_urls", "control_user_tabs", "allow_eval"]);
        assert_eq!(serde_json::from_value::<AgentSettings>(v).unwrap(), AgentSettings::default());
        // 이미 이행한 번호와 그 이후는 아무것도 옮기지 않는다
        for from in [DEFAULTS_VERSION, DEFAULTS_VERSION + 1] {
            let mut v = old.clone();
            assert!(migrate_defaults_json(&mut v, from).is_empty());
            assert_eq!(v, old);
        }
        // 하나만 꺼져 있으면 그것만 옮기고, 다른 항목(숨김·목록·시간)은 그대로다
        let mut v = serde_json::json!({ "allow_local_urls": true, "control_user_tabs": false, "allow_eval": true, "hide_sensitive_sites": true, "login_sites": ["a.com"], "egress_lock_minutes": 30 });
        assert_eq!(migrate_defaults_json(&mut v, 0), vec!["control_user_tabs"]);
        assert_eq!(v, serde_json::json!({ "allow_local_urls": true, "control_user_tabs": true, "allow_eval": true, "hide_sensitive_sites": true, "login_sites": ["a.com"], "egress_lock_minutes": 30 }));
        // 사용자 탭 읽기를 꺼 둔 사용자는 조작을 켜지 않는다(켜면 탭이 다시 보인다). 다른 두 항목은 옮긴다
        let mut v = serde_json::json!({ "read_user_tabs": false, "control_user_tabs": false, "allow_local_urls": false, "allow_eval": false });
        assert_eq!(migrate_defaults_json(&mut v, 1), vec!["allow_local_urls", "allow_eval"]);
        assert!(!serde_json::from_value::<AgentSettings>(v).unwrap().user_tabs_visible());
        // 키가 없으면 만들지 않고(읽을 때 새 기본값이 채운다), 객체가 아니거나 값이 이상해도 건드리지 않는다
        let mut v = serde_json::json!({ "busy_secs": 5 });
        assert!(migrate_defaults_json(&mut v, 1).is_empty());
        assert_eq!(v, serde_json::json!({ "busy_secs": 5 }));
        assert!(serde_json::from_value::<AgentSettings>(v).unwrap().allow_eval);
        let mut v = serde_json::json!({ "allow_eval": "no", "control_user_tabs": null });
        assert!(migrate_defaults_json(&mut v, 1).is_empty());
        let mut v = serde_json::json!([1]);
        assert!(migrate_defaults_json(&mut v, 1).is_empty());
    }

    /// 읽기를 꺼 둔 부분 파일은 조작 키를 꺼짐으로 적어 둔다(옮긴 항목이 없어도 값은 바뀐다). 읽기를 켰거나 조작 키가 이미 있거나 이행이 끝난 번호면 건드리지 않는다.
    #[test]
    fn the_hidden_user_tabs_keep_control_off_even_when_nothing_else_moves() {
        let mut v = serde_json::json!({ "read_user_tabs": false });
        assert!(migrate_defaults_json(&mut v, 1).is_empty(), "nothing was moved");
        assert_eq!(v, serde_json::json!({ "read_user_tabs": false, "control_user_tabs": false }), "but the preserved value is written");
        assert!(!serde_json::from_value::<AgentSettings>(v).unwrap().user_tabs_visible());
        for (kept, from) in [
            (serde_json::json!({ "read_user_tabs": true }), 1),
            (serde_json::json!({ "read_user_tabs": false, "control_user_tabs": true }), 1),
            (serde_json::json!({ "read_user_tabs": false, "control_user_tabs": false }), 1),
            (serde_json::json!({ "read_user_tabs": false }), 2),
            (serde_json::json!({ "hide_sensitive_sites": true }), 0),
        ] {
            let mut v = kept.clone();
            assert!(!preserve_old_defaults_json(&mut v, from) && v == kept, "{kept} from {from}");
        }
    }

    /// 쉬는 시간의 옛 기본값(30초)은 한 번만 새 기본값(5분)으로 옮긴다: 사용자가 고른 다른 값과 이미 이행한 번호는 그대로다.
    #[test]
    fn the_old_idle_time_default_moves_to_five_minutes_once() {
        // 2판(세 허용을 켠 판)에서 올라오면 쉬는 시간만 옮긴다
        let mut v = serde_json::json!({ "busy_secs": 30, "allow_eval": false, "hide_sensitive_sites": true });
        assert_eq!(migrate_defaults_json(&mut v, 2), vec!["busy_secs"]);
        assert_eq!(v, serde_json::json!({ "busy_secs": 300, "allow_eval": false, "hide_sensitive_sites": true }), "the other keys, even a refusal, are left alone");
        // 더 옛 판에서 올라오면 허용 세 항목과 함께 옮긴다
        let mut v = serde_json::json!({ "busy_secs": 30, "allow_eval": false });
        assert_eq!(migrate_defaults_json(&mut v, 1), vec!["allow_eval", "busy_secs"]);
        // 사용자가 고른 값(7초, 2분)은 그대로, 키가 없으면 만들지 않는다(읽을 때 새 기본값이 채운다)
        for kept in [serde_json::json!({ "busy_secs": 7 }), serde_json::json!({ "busy_secs": 120 }), serde_json::json!({ "busy_secs": 300 }), serde_json::json!({})] {
            let mut v = kept.clone();
            assert!(migrate_defaults_json(&mut v, 2).is_empty());
            assert_eq!(v, kept);
        }
        // 이미 3판이면 30초를 직접 고른 것으로 본다
        let mut v = serde_json::json!({ "busy_secs": 30 });
        assert!(migrate_defaults_json(&mut v, DEFAULTS_VERSION).is_empty());
        assert_eq!(v, serde_json::json!({ "busy_secs": 30 }));
        assert_eq!(DEFAULTS_VERSION, 3);
    }

    #[test]
    fn partial_and_broken_files_fall_back() {
        let dir = std::env::temp_dir().join(format!("tra-set-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("agent.json");
        assert_eq!(AgentSettings::load(&p), AgentSettings::default());
        std::fs::write(&p, r#"{"hide_sensitive_sites": true}"#).unwrap();
        let s = AgentSettings::load(&p);
        assert!(s.hide_sensitive_sites && s.allow_eval && s.allow_local_urls && s.control_user_tabs && s.busy_secs == 300 && s.read_user_tabs && !s.isolated());
        std::fs::write(&p, r#"{"login_sites": ["https://Mail.Example.com/x"], "control_user_tabs": true}"#).unwrap();
        let s = AgentSettings::load(&p);
        assert_eq!(s.grants(), vec!["mail.example.com"]);
        assert!(s.user_tabs_visible());
        std::fs::write(&p, "not json").unwrap();
        assert_eq!(AgentSettings::load(&p), AgentSettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
