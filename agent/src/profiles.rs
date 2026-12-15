//! 작업공간이 쓸 브라우저 프로필 고르기(ego-lite처럼): 프로필은 **사용자의 크롬 프로필**이다. 사용자가 브라우저의 프로필 메뉴("프로필 추가")로 만들고 관리하며,
//! 에이전트·스킬은 프로필을 만들거나 지우지 않는다. `--profile <이름>`은 있는 프로필을 고를 뿐이다.
//!
//! - 자리: 크로미움 사용자 데이터 폴더(`root_cache_path` = `~/Library/Application Support/TabRipple Desktop`) 바로 아래의 `Default`, `Profile 1`, `Profile 2`….
//!   목록은 그 폴더의 `Local State` → `profile.info_cache`(폴더 이름 → {name, …})다. 앱이 있으면 앱이 살아 있는 값을 읽어 주고(`TabHost::user_profiles`:
//!   방금 추가한 프로필도 보인다), 없으면 파일을 읽는다(`read_local_state`).
//! - 고르기(`find`): 폴더 이름(`Profile 1`)과 꼭 같으면 그 프로필(폴더 이름은 겹치지 않는다). 아니면 표시 이름과 꼭 같은 프로필(한국어 이름도 그대로: "회사").
//!   없으면 있는 이름들을 알려 주며 거절하고, 표시 이름이 같은 프로필이 둘 이상이면 폴더 이름을 쓰라고 거절한다.
//!   사용자의 기본 프로필(`Default`, 앱의 전역 요청 문맥)이면 평소의(프로필 없는) 작업공간 길을 쓴다.
//! - 작업공간은 폴더 이름으로 묶는다(`State::bindings`, 저장 파일 `wspersist`도 폴더 이름: 사용자가 이름을 바꿔도 이어진다).
//! - 창은 앱이 그 폴더를 `cache_path`로 한 요청 문맥에 만든다(`TabHost::open_profile_window`, 앱의 `profiles.rs`). 앱은 폴더가 없으면 만들지 않고 거절한다.
//!   창을 만들 때마다 그 프로필이 아직 목록에 있는지 본다: 사용자가 지웠으면 거절하고 묶임을 푼다(`Agent::profile_gone`, 앱의 거절은 `PROFILE_GONE`).
//! - 프로필 없는 작업공간 창도 앱이 있으면 앱이 사용자의 `Default`에 만든다(`TabHost::opens_default_profile_windows`, `Agent::create_default_window_tab`).
use crate::agent::Agent;
use crate::error::{Res, RpcError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// 사용자의 기본 프로필 폴더 이름(앱의 전역 요청 문맥이 쓰는 프로필).
pub const DEFAULT_DIR: &str = "Default";
/// 크로미움 사용자 데이터 폴더의 전역 설정 파일(프로필 목록 `profile.info_cache`가 든다).
pub const LOCAL_STATE: &str = "Local State";
/// 앱이 그 프로필의 창을 만들지 않은 까닭이 "사용자의 목록에 없다(지웠다·지우는 중)"일 때 오류 글의 머리(`TabHost::open_profile_window`).
pub const PROFILE_GONE: &str = "profile_gone: ";

/// 사용자의 크롬 프로필 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserProfile {
    /// 데이터 폴더 바로 아래의 폴더 이름(`Default`, `Profile 1`). 바뀌지 않는다.
    pub dir: String,
    /// 사용자가 보는 표시 이름(바꿀 수 있다, 겹칠 수 있다).
    pub name: String,
}

impl UserProfile {
    /// 사용자의 기본 프로필(`Default`)인가.
    pub fn is_default(&self) -> bool {
        self.dir == DEFAULT_DIR
    }

    /// 사람이 읽을 이름: `회사 (Profile 1)`.
    pub fn label(&self) -> String {
        format!("{} ({})", self.name, self.dir)
    }
}

/// 데이터 폴더 바로 아래의 폴더 이름으로 쓸 수 있는가(경로 탈출 막기): 비지 않았고 `.`·`..`가 아니며 경로 구분자·NUL이 없다.
pub fn valid_dir_name(dir: &str) -> bool {
    !dir.is_empty() && dir.len() <= 255 && dir != "." && dir != ".." && !dir.contains(['/', '\\', '\0'])
}

/// 프로필 폴더(`root`는 크로미움 사용자 데이터 폴더, `dir`은 `valid_dir_name`을 지난 이름).
pub fn dir_for(root: &Path, dir: &str) -> PathBuf {
    root.join(dir)
}

/// 폴더 이름의 정렬 열쇠: `Default`가 먼저, 그다음 `Profile 2`가 `Profile 10`보다 앞(끝의 수를 수로 본다), 나머지는 이름순.
fn order_key(dir: &str) -> (u8, String, u64) {
    if dir == DEFAULT_DIR {
        return (0, String::new(), 0);
    }
    let digits = dir.len() - dir.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (stem, num) = dir.split_at(dir.len() - digits);
    (1, stem.to_string(), num.parse().unwrap_or(0))
}

/// `profile.info_cache` 값(폴더 이름 → {name, …})의 프로필들(`Default` 먼저, 그다음 폴더 번호순). 폴더 이름으로 쓸 수 없는 열쇠와,
/// 크롬이 목록에서 숨기는 항목(`is_omitted`)·끝날 때 지우는 임시 프로필(`is_ephemeral`)은 뺀다. 표시 이름이 없으면 폴더 이름을 쓴다.
pub fn from_info_cache(cache: &Value) -> Vec<UserProfile> {
    let Some(map) = cache.as_object() else { return Vec::new() };
    let flag = |e: &Value, k: &str| e.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut out: Vec<UserProfile> = map
        .iter()
        .filter(|(dir, e)| valid_dir_name(dir) && !flag(e, "is_omitted") && !flag(e, "is_ephemeral"))
        .map(|(dir, e)| {
            let name = e.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()).unwrap_or(dir);
            UserProfile { dir: dir.clone(), name: name.to_string() }
        })
        .collect();
    out.sort_by_key(|p| order_key(&p.dir));
    out
}

/// `Local State` 글에서 프로필 목록. JSON이 아니면 None, 목록이 없으면 빈 목록.
pub fn parse_local_state(text: &str) -> Option<Vec<UserProfile>> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(v.pointer("/profile/info_cache").map(from_info_cache).unwrap_or_default())
}

/// 데이터 폴더 `root`의 `Local State`에서 프로필 목록(파일이 없거나 읽지 못하면 None). 크롬은 이 파일을 몇 초 늦게 쓰므로 방금 추가한 프로필이 없을 수 있다.
pub fn read_local_state(root: &Path) -> Option<Vec<UserProfile>> {
    parse_local_state(&std::fs::read_to_string(root.join(LOCAL_STATE)).ok()?)
}

/// 목록 `profiles`에서 `wanted`를 고른다(모듈 설명). 폴더 이름과 꼭 같으면 그것, 아니면 표시 이름과 꼭 같은 하나. 없거나 둘 이상이면 까닭을 돌려준다.
pub fn find<'a>(profiles: &'a [UserProfile], wanted: &str) -> Result<&'a UserProfile, String> {
    if let Some(p) = profiles.iter().find(|p| p.dir == wanted) {
        return Ok(p);
    }
    let named: Vec<&UserProfile> = profiles.iter().filter(|p| p.name == wanted).collect();
    match named.as_slice() {
        [one] => Ok(one),
        [] if profiles.is_empty() => Err(format!("no browser profile named {wanted:?}: TabRipple lists no profiles yet")),
        [] => Err(format!(
            "no browser profile named {wanted:?}. The user's profiles: {}. Profiles are the user's own; the user adds one with the profile button in the browser toolbar",
            profiles.iter().map(UserProfile::label).collect::<Vec<_>>().join(", ")
        )),
        many => Err(format!(
            "{} browser profiles are named {wanted:?} ({}); pass the folder name instead, e.g. --profile {:?}",
            many.len(),
            many.iter().map(|p| p.dir.as_str()).collect::<Vec<_>>().join(", "),
            many[0].dir
        )),
    }
}

impl Agent {
    /// 크로미움의 사용자 데이터 폴더(`root_cache_path`): 에이전트 데이터 폴더(`<데이터>/tabripple`)의 부모.
    pub(crate) fn profiles_root(&self) -> PathBuf {
        self.dir.parent().map(Path::to_path_buf).unwrap_or_else(|| self.dir.clone())
    }

    /// 작업공간이 쓰는 프로필의 폴더 이름(없으면 None: 사용자의 기본 프로필이나 `isolate_workspaces`의 임시 문맥).
    pub fn profile_of(&self, workspace: &str) -> Option<String> {
        self.state.lock().unwrap().bindings.get(workspace).cloned()
    }

    /// 사용자의 크롬 프로필 목록: 앱이 읽어 준 살아 있는 값, 앱이 없거나 답하지 않으면 `Local State` 파일. 둘 다 없으면 unavailable.
    /// 알게 된 표시 이름을 적어 둔다(응답에 폴더 이름과 함께 싣는다).
    pub(crate) async fn user_profiles(&self) -> Res<Vec<UserProfile>> {
        let host = self.host();
        let live = match host {
            Some(h) => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                h.user_profiles(Box::new(move |r| {
                    let _ = tx.send(r);
                }));
                tokio::time::timeout(std::time::Duration::from_secs(3), rx).await.ok().and_then(Result::ok).flatten()
            }
            None => None,
        };
        let list = live.or_else(|| read_local_state(&self.profiles_root())).ok_or_else(|| {
            RpcError::new(crate::error::Kind::Unavailable, "TabRipple could not read the browser's profile list (Local State); try again in a moment")
        })?;
        let mut st = self.state.lock().unwrap();
        for p in &list {
            st.profile_names.insert(p.dir.clone(), p.name.clone());
        }
        Ok(list)
    }

    /// 호출의 `profile`(표시 이름이나 폴더 이름)을 사용자의 프로필로 푼다. 주지 않았으면 None. 없는 이름·겹치는 이름은 invalid.
    /// 사용자의 기본 프로필이면 `Some(DEFAULT_DIR)`: 묶기(`bind_profile`)가 그것을 "프로필 없음"(평소의 작업공간)으로 다룬다.
    /// 작업공간 `ws`가 이미 그 폴더 이름에 묶여 있으면 목록을 다시 읽지 않는다(web_read의 `fallback`이 묶인 폴더 이름을 그대로 넘긴다).
    pub(crate) async fn requested_profile(&self, p: &Value, ws: Option<&str>) -> Res<Option<String>> {
        let Some(wanted) = p.get("profile").and_then(Value::as_str) else { return Ok(None) };
        if ws.is_some_and(|w| self.profile_of(w).as_deref() == Some(wanted)) {
            return Ok(Some(wanted.to_string()));
        }
        let list = self.user_profiles().await?;
        let found = find(&list, wanted).map_err(RpcError::invalid)?;
        Ok(Some(found.dir.clone()))
    }

    /// 프로필 폴더 `dir`이 지금 사용자의 프로필 목록에 있는가(목록을 읽지 못하면 Err).
    pub(crate) async fn profile_exists(&self, dir: &str) -> Res<bool> {
        Ok(self.user_profiles().await?.iter().any(|p| p.dir == dir))
    }

    /// 응답에 싣는 프로필 칸: (`profile`: 표시 이름, `profile_dir`: 폴더 이름). 묶이지 않았으면 둘 다 null. 표시 이름을 모르면 폴더 이름을 쓴다.
    pub(crate) fn profile_fields(&self, dir: Option<&str>) -> (Value, Value) {
        match dir {
            None => (Value::Null, Value::Null),
            Some(d) => {
                let name = self.state.lock().unwrap().profile_names.get(d).cloned().unwrap_or_else(|| d.to_string());
                (json!(name), json!(d))
            }
        }
    }

    /// 묶인 프로필을 사람이 읽을 이름으로(`회사 (Profile 1)`, 표시 이름을 모르면 폴더 이름). 장부 잠금을 쥔 채 부른다.
    pub(crate) fn profile_label(st: &crate::agent::State, dir: &str) -> String {
        match st.profile_names.get(dir) {
            Some(n) if n != dir => format!("{n:?} ({dir})"),
            _ => format!("{dir:?}"),
        }
    }

    /// 작업공간 `ws`에 프로필 폴더 `requested`(`requested_profile`로 푼 값)를 묶는다(주지 않았으면 이미 묶인 프로필을 돌려준다). 묶은 프로필은 작업공간을 닫을 때까지 바뀌지 않는다:
    /// 다른 프로필을 달라고 하거나, 프로필 없이 이미 열린 작업공간에 프로필을 달라고 하면 거절한다(한 작업공간의 탭이 두 프로필에 섞이지 않게).
    /// 사용자의 기본 프로필(`DEFAULT_DIR`)을 달라고 하면 묶지 않는다(평소의 작업공간): 다른 프로필에 묶인 작업공간이면 거절한다.
    /// 그 작업공간의 만들기 잠금(`Agent::lock_creation`)을 쥔 채 부른다: 묶기와 첫 탭 만들기가 한 덩어리여야 동시에 온 다른 호출(프로필 없이 여는 호출,
    /// 작업공간 닫기)이 그 사이에 끼어 탭이 다른 프로필에 열리거나 풀린 묶임으로 열리지 않는다. 잠금 밖에서는 `check_profile_request`로 미리 살피기만 한다.
    pub(crate) fn bind_profile(&self, ws: &str, requested: Option<&str>) -> Res<Option<String>> {
        self.bind_profile_inner(ws, requested, true)
    }

    /// `bind_profile`이 거절할 요청인지 미리 본다(묶지 않는다). 잠금을 잡기 전에 사용자에게 묻는 일(데이터 유출 잠금) 같은 것을 하기 전에 쓴다.
    pub(crate) fn check_profile_request(&self, ws: &str, requested: Option<&str>) -> Res<()> {
        self.bind_profile_inner(ws, requested, false).map(|_| ())
    }

    fn bind_profile_inner(&self, ws: &str, requested: Option<&str>, commit: bool) -> Res<Option<String>> {
        if let Some(p) = requested {
            if !valid_dir_name(p) {
                return Err(RpcError::invalid(format!("{p:?} is not a profile folder name")));
            }
        }
        let mut st = self.state.lock().unwrap();
        let current = st.bindings.get(ws).cloned();
        match (requested, current) {
            (None, c) => Ok(c),
            (Some(DEFAULT_DIR), None) => Ok(None),
            (Some(p), Some(c)) if p == c => Ok(Some(c)),
            (Some(p), Some(c)) => Err(RpcError::invalid(format!(
                "workspace {ws:?} uses profile {}, not {}. Use another workspace name for that profile, or close {ws:?} first (workspace_close)",
                Self::profile_label(&st, &c),
                Self::profile_label(&st, p)
            ))),
            (Some(p), None) => {
                let open = st.workspaces.contains_key(ws) || st.contexts.contains_key(ws) || st.agent_tabs.values().any(|w| w.as_deref() == Some(ws));
                if open {
                    let uses = if st.contexts.contains_key(ws) { "a temporary isolated context" } else { "the user's default profile" };
                    return Err(RpcError::invalid(format!(
                        "workspace {ws:?} is already open without a profile (it uses {uses}). Use another workspace name for profile {}, or close {ws:?} first (workspace_close)",
                        Self::profile_label(&st, p)
                    )));
                }
                if commit {
                    st.bindings.insert(ws.to_string(), p.to_string());
                }
                Ok(Some(p.to_string()))
            }
        }
    }

    /// `profile.list`: 사용자의 크롬 프로필들(표시 이름, 폴더 이름, 기본 프로필인가, 그 프로필을 쓰는 열린 작업공간). 프로필을 만들거나 지우지 않는다.
    pub(crate) async fn profile_list(&self) -> Res<Value> {
        let list = self.user_profiles().await?;
        let bindings = self.state.lock().unwrap().bindings.clone();
        let rows: Vec<Value> = list
            .iter()
            .map(|p| {
                let mut used: Vec<&String> = bindings.iter().filter(|(_, d)| **d == p.dir).map(|(w, _)| w).collect();
                used.sort();
                json!({ "name": p.name, "dir": p.dir, "default": p.is_default(), "workspaces": used })
            })
            .collect();
        Ok(json!({ "profiles": rows }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profiles(v: &[(&str, &str)]) -> Vec<UserProfile> {
        v.iter().map(|(d, n)| UserProfile { dir: d.to_string(), name: n.to_string() }).collect()
    }

    /// 크롬의 `Local State`에서 프로필 목록을 읽는다: 폴더 이름과 표시 이름(한국어 그대로), `Default` 먼저, 번호순. 숨김·임시 항목과 쓸 수 없는 폴더 이름은 뺀다.
    #[test]
    fn local_state_lists_the_users_chrome_profiles() {
        let text = r#"{
            "browser": { "enabled_labs_experiments": [] },
            "profile": {
                "last_used": "Profile 1",
                "info_cache": {
                    "Profile 10": { "name": "업무", "avatar_icon": "chrome://theme/IDR_PROFILE_AVATAR_26" },
                    "Profile 2": { "name": "회사" },
                    "Default": { "name": "사용자 1", "is_using_default_name": true },
                    "Profile 1": { "name": "" },
                    "Profile 3": { "name": "temp", "is_ephemeral": true },
                    "Profile 4": { "name": "hidden", "is_omitted": true },
                    "../evil": { "name": "evil" },
                    "a/b": { "name": "x" }
                }
            }
        }"#;
        let got = parse_local_state(text).unwrap();
        assert_eq!(got, profiles(&[("Default", "사용자 1"), ("Profile 1", "Profile 1"), ("Profile 2", "회사"), ("Profile 10", "업무")]));
        assert!(got[0].is_default() && !got[2].is_default());
        assert_eq!(got[2].label(), "회사 (Profile 2)");
        // 목록이 없는 Local State는 빈 목록, JSON이 아니면 모른다
        assert_eq!(parse_local_state(r#"{"profile": {}}"#), Some(Vec::new()));
        assert_eq!(parse_local_state("{"), None);
        // 파일에서
        let root = std::env::temp_dir().join(format!("tr-profiles-ls-{}", tabripple_core::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(read_local_state(&root), None, "no file");
        std::fs::write(root.join(LOCAL_STATE), text).unwrap();
        assert_eq!(read_local_state(&root).map(|l| l.len()), Some(4));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 고르기: 표시 이름(한국어 그대로)이나 폴더 이름과 꼭 같아야 한다. 없으면 있는 이름들을 알려 주고, 표시 이름이 겹치면 폴더 이름을 쓰라고 한다.
    #[test]
    fn a_profile_is_picked_by_display_name_or_folder_name() {
        let list = profiles(&[("Default", "사용자 1"), ("Profile 1", "회사"), ("Profile 2", "업무"), ("Profile 3", "업무")]);
        assert_eq!(find(&list, "회사").unwrap().dir, "Profile 1");
        assert_eq!(find(&list, "Profile 1").unwrap().dir, "Profile 1");
        assert_eq!(find(&list, "Profile 3").unwrap().dir, "Profile 3", "a folder name resolves a duplicated display name");
        // 기본 프로필도 이름이나 폴더로 고를 수 있다(부른 쪽이 평소의 작업공간으로 다룬다)
        assert!(find(&list, "사용자 1").unwrap().is_default());
        assert!(find(&list, "Default").unwrap().is_default());
        // 꼭 같아야 한다(대소문자·앞뒤 공백도)
        for miss in ["acme", "회사 ", "profile 1", ""] {
            let e = find(&list, miss).unwrap_err();
            assert!(e.contains("no browser profile named") && e.contains("회사 (Profile 1)") && e.contains("사용자 1 (Default)"), "{miss:?}: {e}");
        }
        let e = find(&list, "업무").unwrap_err();
        assert!(e.contains("2 browser profiles are named") && e.contains("Profile 2, Profile 3") && e.contains("folder name"), "{e}");
        assert!(find(&[], "회사").unwrap_err().contains("lists no profiles"));
        // 폴더 이름이 다른 프로필의 표시 이름과 같으면 폴더 이름이 먼저다(폴더 이름은 겹치지 않는다)
        let tricky = profiles(&[("Profile 1", "Profile 2"), ("Profile 2", "work")]);
        assert_eq!(find(&tricky, "Profile 2").unwrap().name, "work");
    }

    #[test]
    fn folder_names_never_leave_the_data_folder() {
        for ok in ["Default", "Profile 1", "Profile 12", "회사"] {
            assert!(valid_dir_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../Default", "a/b", "a\\b", "a\0b", &"x".repeat(256)] {
            assert!(!valid_dir_name(bad), "{bad:?}");
        }
        assert_eq!(dir_for(Path::new("/data/TabRipple Desktop"), "Profile 1"), Path::new("/data/TabRipple Desktop/Profile 1"));
    }
}
