//! 재우지 않기: 사용자가 탭 하나(`Tab::keep`)나 사이트 하나(`Settings::never_freeze`)를 얼리지 않도록 정하는 일.
//!
//! - **이 탭**: 탭이 있는 동안 이어지고(탭을 닫으면 사라진다) 세션에 적혀 앱을 다시 켜도 이어진다(`SavedTab::keep`). 어떤 동결 경로도 이 탭을 얼리지 않는다(`policy::kept`).
//!   이미 동결 화면이거나 동결 중인 탭에 켜면 동결이 끝나기를 기다렸다가 되살린다: 한 번 눌러 "되살리고 앞으로 얼리지 않는다"가 된다.
//! - **이 사이트**: 설정 화면의 "재우지 않을 사이트" 목록에 도메인을 더하고 뺀다(`UserPrefs::never_freeze`). 설정 화면은 열 때마다 이 목록을 그대로 읽어 보여 주므로 따로 알릴 것이 없다.
//!   목록의 항목은 하위 도메인까지 덮으므로, 끌 때는 이 사이트를 덮는 항목을 모두 뺀다(위 도메인으로 들어 있었다면 그 항목이다).

use crate::controller::{Controller, Inner};
use crate::frozen_url;
use crate::policy::Skip;
use crate::settings::MAX_NEVER_FREEZE;
use crate::util::{canon_host, host_of_url, is_http, rule_covers};
use std::sync::Arc;
use std::time::Duration;

/// 동결 중인 탭이 끝나기를 기다려 주는 시간. 넘으면 기다리지 않고 지금 상태에서 되살린다(켜자마자 아무 반응이 없는 일이 없게).
const FREEZE_PATIENCE: Duration = Duration::from_secs(10);

/// 이 탭의 재우지 않기 상태(메뉴가 켜짐 표시를 그리는 데 쓴다).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepView {
    /// 이 탭에 켰다.
    pub tab: bool,
    /// 이 사이트가 "재우지 않을 사이트" 목록에 들어 있다(위 도메인 항목이 덮는 경우 포함).
    pub site: bool,
    /// "이 사이트"로 목록에 더할 항목(`site_entry`). 목록에 더할 수 있는 모양이 아니면 비어 있다.
    pub entry: String,
    /// 지금 이 사이트를 목록에 더할 수 있다(더할 항목이 있고 목록이 가득 차지 않았다). 이미 들어 있으면 끌 수 있으니 이 값과 상관없다.
    pub site_addable: bool,
}

/// 사이트 쪽을 바꾼 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteKeep {
    /// 바꾼 뒤의 상태: 이 사이트가 목록에 들어 있다.
    pub on: bool,
    /// 더한 항목(켤 때) 또는 이 사이트를 덮어서 뺀 항목들(끌 때).
    pub entries: Vec<String>,
    /// 디스크에 썼다(키가 없어 이번 실행 동안만 적용되면 false).
    pub saved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepError {
    /// 그런 탭이 없다.
    NoTab,
    /// 얼릴 수 있는 웹 페이지가 아니다(설정·확장 화면, 새 탭, 시크릿 창의 탭 등).
    NotWeb,
    /// 목록이 가득 찼다(`MAX_NEVER_FREEZE`).
    Full,
    /// 설정 파일에 쓰지 못했다: 바꾸지 않은 채로 남았다(적용했던 변경은 되돌렸다). 메뉴는 체크 표시를 바꾸지 않는다.
    SaveFailed,
}

/// 이 주소의 호스트(`canon_host`로 맞춘 것: 소문자, 끝의 점 없음, 국제 도메인은 punycode). 웹(http·https) 주소가 아니면 None.
fn host_of(url: &str) -> Option<String> {
    if !is_http(url) {
        return None;
    }
    host_of_url(url)
}

/// "이 사이트"로 목록에 더할 항목: 이 호스트 그대로다(`www.`도 떼지 않는다). `www.`를 떼면 `www.gov.uk`가 `gov.uk` 전체(모든 하위 사이트)를 덮게 된다:
/// 공개 접미사 목록이 없으면 `www.` 뒤가 한 사이트의 맨 위 도메인인지 알 수 없다. 그래서 `www.example.com`에서 켜도 `example.com`은 덮이지 않는다.
/// 설정 화면이 받는 모양(점이 있는 이름이나 `localhost`)이 아니면 None: 화면에서 지우거나 보여 줄 수 없는 항목을 만들지 않는다.
pub fn site_entry(url: &str) -> Option<String> {
    let entry = host_of(url)?;
    (entry.len() <= 253 && (entry.contains('.') || entry == "localhost")).then_some(entry)
}

/// 목록에서 "이 사이트"를 끌 때 뺄 항목들: 이 주소로 켰다면 더했을 항목(`site_entry`)과 같은 것뿐이다. 이 사이트를 덮더라도 더 넓은 다른 항목
/// (위 도메인 `example.com`이 `shop.example.com`을 덮는 경우)은 사용자가 따로 정한 규칙일 수 있어 건드리지 않는다. 그런 항목이 남아 있으면 끈 뒤에도 사이트는 덮여 있다.
/// `www.`를 붙이거나 떼지 않는다: `example.com`에서 끌 때 사용자가 따로 적어 둔 `www.example.com` 항목을 빼지 않는다.
pub fn own_entries(list: &[String], url: &str) -> Vec<String> {
    let Some(entry) = site_entry(url) else { return Vec::new() };
    list.iter().filter(|d| canon_host(d) == entry).cloned().collect()
}

/// 목록에서 이 주소의 호스트를 덮는 항목들(같은 도메인이거나 위 도메인).
pub fn covering(list: &[String], url: &str) -> Vec<String> {
    let Some(host) = host_of(url) else { return Vec::new() };
    list.iter().filter(|d| rule_covers(d, &host)).cloned().collect()
}

impl Inner {
    /// 이 탭을 동결하면 안 되는 사용자의 선택(탭 하나에 켠 것, 사이트 목록)이 있는가. 캡처하는 사이와 교체 직전에 다시 본다.
    pub(crate) fn kept_skip(&self, id: &str) -> Option<Skip> {
        let never = self.settings().never_freeze;
        let st = self.st.lock().unwrap();
        st.tabs.get(id).and_then(|t| self.exempt_skip(&st, t, &never))
    }

    /// 재우지 않기 대상인가: 동결·버리기·자동 보관의 모든 결정이 쓰는 하나의 기준. 탭 하나에 켠 것이거나, 탭의 진짜 주소가 사이트 목록(`never`)에 든 사이트다.
    /// 동결 화면(복사본)인 탭의 진짜 주소는 원래 주소다(`orig_url_locked`): 그래야 재우지 않을 사이트의 동결된 형제 탭도 버리기·보관에서 빠진다.
    /// 표(`st`)를 쥔 채 부른다.
    pub(crate) fn exempt_skip(&self, st: &crate::controller::State, t: &crate::tabs::Tab, never: &[String]) -> Option<Skip> {
        let url = if frozen_url::is_frozen(self.base(), &t.url) { self.orig_url_locked(st, &t.id, &t.url) } else { t.url.clone() };
        crate::policy::kept_at(t, &url, never)
    }

    /// 탭 하나의 재우지 않기를 켜고 끈다. 켤 때 이 탭이 동결 중이면 끝나기를 기다리고, 동결 화면이면 되살린다.
    /// 그런 탭이 없으면 false.
    pub(crate) async fn set_tab_keep(self: &Arc<Self>, id: &str, on: bool) -> bool {
        {
            let mut st = self.st.lock().unwrap();
            let Some(t) = st.tabs.get_mut(id) else { return false };
            t.keep = on;
            if on {
                st.skip.insert(id.to_string(), Skip::KeepTab);
                // 방금 동결하지 못해 쉬는 중이던 탭이어도 쉬는 시간은 필요 없다
                st.retry_after.remove(id);
            } else if st.skip.get(id) == Some(&Skip::KeepTab) {
                st.skip.remove(id);
            }
        }
        // 이 탭을 동결하는 중이면 끝나기를 기다린다: 교체 직전의 마지막 확인(`kept_skip`)이 막지 못한 아주 짧은 틈이 있더라도, 끝난 뒤에 동결 화면이면 되살린다
        if on {
            let _ = tokio::time::timeout(FREEZE_PATIENCE, self.claim_freeze(id)).await;
            self.revive_if_frozen(id).await;
        }
        self.save_session();
        true
    }

    /// 복원이 새로 만들지 않고 이미 열려 있는 탭과 짝지은 저장된 탭이 "이 탭 재우지 않기"였으면 그 열린 탭에 이어 준다(새로 복원한 탭처럼 켜 둔 탭은 진짜 페이지다).
    /// 그 탭이 이미 동결 화면이면 켜기만 하고 복사본으로 두지 않고 진짜 주소로 되살린다. 저장된 탭이 양식 전송(POST) 결과였거나 열린 탭이 그 복사본이면 켜기만 한다
    /// (주소를 GET으로 다시 열면 결과가 아니다). 켜 두지 않았던 저장된 탭은 아무것도 바꾸지 않는다.
    pub(crate) async fn carry_saved_keep(self: &Arc<Self>, id: &str, saved: &crate::session::SavedTab) {
        if !saved.keep {
            return;
        }
        {
            let mut st = self.st.lock().unwrap();
            let Some(t) = st.tabs.get_mut(id) else { return };
            t.keep = true;
            st.skip.insert(id.to_string(), Skip::KeepTab);
            st.retry_after.remove(id);
        }
        if !saved.post && !self.post_held(id) {
            let _ = tokio::time::timeout(FREEZE_PATIENCE, self.claim_freeze(id)).await;
            self.revive_if_frozen(id).await;
        }
        self.save_session();
    }

    /// 동결 화면(복사본·자리표시)인 탭이면 사용자가 되살린 것으로 되살린다.
    pub(crate) async fn revive_if_frozen(self: &Arc<Self>, id: &str) {
        let id = self.follow_rekey(id);
        let frozen = self.st.lock().unwrap().tabs.get(&id).is_some_and(|t| frozen_url::is_frozen(self.base(), &t.url));
        if frozen {
            if let Err(e) = self.user_revive(&id).await {
                crate::trace::log(format!("keep: revive of {id} failed: {e}"));
            }
        }
    }

    /// 탭의 원래 주소(동결 화면이면 복사본의 주소). 탭이 없으면 None.
    fn web_url_of(&self, id: &str) -> Option<String> {
        let st = self.st.lock().unwrap();
        let t = st.tabs.get(id)?;
        let url = if frozen_url::is_frozen(self.base(), &t.url) { self.orig_url_locked(&st, id, &t.url) } else { t.url.clone() };
        (is_http(&url) && !st.private.contains(id)).then_some(url)
    }
}

impl Controller {
    /// 이 탭의 재우지 않기 상태. 얼릴 수 있는 웹 페이지가 아니면(설정·확장 화면, 새 탭, 시크릿 창의 탭) None: 메뉴는 이때 항목을 꺼 둔다.
    pub fn keep_view(&self, id: &str) -> Option<KeepView> {
        let url = self.0.web_url_of(id)?;
        let list = self.settings().never_freeze;
        let tab = self.0.st.lock().unwrap().tabs.get(id).is_some_and(|t| t.keep);
        let entry = site_entry(&url).unwrap_or_default();
        let site_addable = !entry.is_empty() && list.len() < MAX_NEVER_FREEZE;
        Some(KeepView { tab, site: !covering(&list, &url).is_empty(), entry, site_addable })
    }

    /// 복원이 새로 만들지 않고 이미 열려 있는 탭 `tab`과 짝지은 저장된 탭 `saved`의 재우지 않기 표시를 그 탭에 이어 준다(에이전트 작업공간의 복원이 쓴다).
    pub async fn carry_saved_keep(&self, tab: &str, saved: &crate::session::SavedTab) {
        self.0.carry_saved_keep(tab, saved).await;
    }

    /// 이 탭의 재우지 않기를 켜고 끈다. 켜면 동결 화면인 탭은 곧바로 되살아난다. 켜고 끄는 일은 돌아오기 전에 끝난다.
    pub async fn set_tab_keep(&self, id: &str, on: bool) -> std::result::Result<(), KeepError> {
        let id = self.0.follow_rekey(id);
        self.0.web_url_of(&id).ok_or(KeepError::NotWeb)?;
        if self.0.set_tab_keep(&id, on).await { Ok(()) } else { Err(KeepError::NoTab) }
    }

    /// 이 탭이 있는 사이트를 "재우지 않을 사이트"에 더하거나(`on`) 뺀다. 켜면 이 탭이 동결 화면인 경우 되살린다.
    pub async fn set_site_keep(&self, id: &str, on: bool) -> std::result::Result<SiteKeep, KeepError> {
        let id = self.0.follow_rekey(id);
        let url = self.0.web_url_of(&id).ok_or(KeepError::NotWeb)?;
        // 지금 목록을 읽어 고치고 쓰는 일을 설정을 고치는 다른 길(설정 화면의 저장, 다른 탭의 같은 메뉴)과 한 줄로 세운다: 낡은 사본으로 덮어써 남의 변경을 잃지 않는다
        let (edited, saved) = self.update_prefs(|prefs| -> std::result::Result<SiteKeep, KeepError> {
            let covered = covering(&prefs.never_freeze, &url);
            Ok(if on {
                if !covered.is_empty() {
                    SiteKeep { on: true, entries: Vec::new(), saved: true }
                } else {
                    let entry = site_entry(&url).ok_or(KeepError::NotWeb)?;
                    if prefs.never_freeze.len() >= MAX_NEVER_FREEZE {
                        return Err(KeepError::Full);
                    }
                    prefs.never_freeze.push(entry.clone());
                    SiteKeep { on: true, entries: vec![entry], saved: true }
                }
            } else if covered.is_empty() {
                SiteKeep { on: false, entries: Vec::new(), saved: true }
            } else {
                // 끌 때는 이 사이트를 켤 때 더했을 항목만 뺀다. 더 넓은 항목(위 도메인)이 덮고 있다면 사용자가 따로 정한 규칙이므로 그대로 두고, 사이트는 계속 덮여 있다
                let own = own_entries(&prefs.never_freeze, &url);
                if own.is_empty() {
                    crate::trace::log(format!("keep: the site of {id} is covered by broader list entries {covered:?}; they are not removed here (change them in Settings)"));
                } else {
                    prefs.never_freeze.retain(|d| !own.contains(d));
                }
                SiteKeep { on: !covering(&prefs.never_freeze, &url).is_empty(), entries: own, saved: true }
            })
        });
        let mut result = edited?;
        // 디스크에 쓰지 못했다(오류): 목록은 이미 되돌려졌다(`update_prefs`). 켜졌다고 알리거나 이 탭을 되살리지 않고 실패로 돌려준다
        result.saved = match saved {
            Ok(saved) => saved,
            Err(e) => {
                crate::trace::log(format!("keep: could not save the site list for {id}; the site was not turned {}: {e}", if on { "on" } else { "off" }));
                return Err(KeepError::SaveFailed);
            }
        };
        if on {
            self.0.st.lock().unwrap().skip.insert(id.clone(), Skip::NeverDomain);
            // 이 탭을 동결하는 중이면 끝나기를 기다린다(탭에 켤 때와 같다): 교체 명령이 이미 나간 뒤라면 끝난 뒤에 동결 화면이므로 되살린다
            let _ = tokio::time::timeout(FREEZE_PATIENCE, self.0.claim_freeze(&id)).await;
            self.0.revive_if_frozen(&id).await;
        } else if !result.on {
            let mut st = self.0.st.lock().unwrap();
            if st.skip.get(&id) == Some(&Skip::NeverDomain) {
                st.skip.remove(&id);
            }
        }
        Ok(result)
    }

    /// 이 탭에서 "이 사이트"를 켰는지 꺼졌는지만 간단히 알고 싶을 때(오류를 구분하지 않는다).
    pub fn site_kept(&self, id: &str) -> bool {
        self.keep_view(id).is_some_and(|v| v.site)
    }

    /// 재우지 않기를 켠 탭이 지금 몇 개인가(진단·시험용).
    pub fn kept_tabs(&self) -> Vec<String> {
        self.0.st.lock().unwrap().tabs.list().into_iter().filter(|t| t.keep).map(|t| t.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_site_entry_keeps_the_host_as_is_and_needs_a_dotted_name() {
        // `www.`를 떼지 않는다: 떼면 `www.gov.uk`가 `gov.uk` 전체를 덮는다
        assert_eq!(site_entry("https://www.example.com/a?b=1").as_deref(), Some("www.example.com"));
        assert_eq!(site_entry("https://www.gov.uk/").as_deref(), Some("www.gov.uk"));
        assert_eq!(site_entry("https://mail.google.com/mail").as_deref(), Some("mail.google.com"));
        assert_eq!(site_entry("https://Docs.Example.CO.kr:8443/x").as_deref(), Some("docs.example.co.kr"));
        assert_eq!(site_entry("http://127.0.0.1:8000/").as_deref(), Some("127.0.0.1"));
        assert_eq!(site_entry("http://localhost:3000/").as_deref(), Some("localhost"));
        // 점이 없는 이름과 웹이 아닌 주소는 설정 화면이 받지 않는 모양이라 만들지 않는다
        assert_eq!(site_entry("http://intranet/"), None);
        assert_eq!(site_entry("chrome://settings/"), None);
        assert_eq!(site_entry("tabripple://settings/"), None);
        assert_eq!(site_entry("about:blank"), None);
        // `www`만 있는 이름도 그대로다
        assert_eq!(site_entry("https://www.com/").as_deref(), Some("www.com"));
    }

    /// `www.gov.uk` 항목은 `www.` 아래만 덮고 `gov.uk` 자체나 `gov.uk` 전체(`nhs.gov.uk` 같은 다른 사이트)로 넓어지지 않는다(항목의 뜻은 `www.`가 없는 항목과 같다).
    /// 끌 때 뺄 항목은 이 주소로 켰다면 더했을 것뿐이라, 맨 위 도메인에서 끌어도 사용자의 `www.` 항목은 그대로다.
    #[test]
    fn a_www_entry_covers_only_its_own_host_and_below_and_the_off_switch_removes_only_its_own() {
        let list = vec!["www.gov.uk".to_string()];
        assert_eq!(covering(&list, "https://www.gov.uk/"), ["www.gov.uk"]);
        assert!(covering(&list, "https://gov.uk/").is_empty(), "no apex extension");
        assert_eq!(covering(&list, "https://sub.www.gov.uk/"), ["www.gov.uk"]);
        assert!(covering(&list, "https://nhs.gov.uk/").is_empty());
        assert!(covering(&list, "https://x.gov.uk/").is_empty());
        assert!(covering(&list, "https://sub.gov.uk/").is_empty());
        assert!(!crate::util::host_in_list("https://nhs.gov.uk/", &list));
        // 맨 위 도메인 항목은 그대로 아래 전체를 덮는다
        let apex = vec!["gov.uk".to_string()];
        assert_eq!(covering(&apex, "https://nhs.gov.uk/"), ["gov.uk"]);
        // 끌 때: 더 넓은 항목(gov.uk)은 건드리지 않고, 이 주소로 켰다면 더했을 항목만 뺀다(맨 위 도메인에서 끌어도 사용자의 www. 항목은 그대로)
        let all = vec!["gov.uk".to_string(), "www.gov.uk".to_string(), "other.test".to_string(), "x.www.gov.uk".to_string()];
        assert_eq!(own_entries(&all, "https://www.gov.uk/"), ["www.gov.uk"]);
        assert_eq!(own_entries(&all, "https://gov.uk/"), ["gov.uk"]);
        assert!(own_entries(&["www.gov.uk".to_string()], "https://gov.uk/").is_empty());
        assert!(own_entries(&all, "https://nhs.gov.uk/").is_empty(), "only the broader rule covers nhs.gov.uk");
        assert!(own_entries(&all, "chrome://version/").is_empty());
    }

    #[test]
    fn covering_finds_the_same_and_the_parent_domains_but_not_look_alikes() {
        let list: Vec<String> = ["mail.google.com", "*.bank.kr", "example.com"].iter().map(|s| s.to_string()).collect();
        assert_eq!(covering(&list, "https://mail.google.com/x"), ["mail.google.com"]);
        assert_eq!(covering(&list, "https://m.mail.google.com/"), ["mail.google.com"]);
        assert_eq!(covering(&list, "https://www.example.com/"), ["example.com"]);
        assert_eq!(covering(&list, "https://bank.kr/"), ["*.bank.kr"]);
        assert!(covering(&list, "https://google.com/").is_empty());
        assert!(covering(&list, "https://notexample.com/").is_empty());
        assert!(covering(&list, "chrome://version/").is_empty());
        // 끝에 점이 붙은 호스트와 항목도 같은 사이트다
        assert_eq!(covering(&list, "https://mail.google.com./x"), ["mail.google.com"]);
        assert_eq!(covering(&["example.com.".to_string()], "https://example.com/"), ["example.com."]);
        assert_eq!(site_entry("https://Example.com./p").as_deref(), Some("example.com"));
        // 두 항목이 함께 덮으면 모두 돌려준다(끌 때 모두 빼야 한다)
        let both = vec!["a.example.com".to_string(), "example.com".to_string()];
        assert_eq!(covering(&both, "https://a.example.com/"), both);
    }
}
