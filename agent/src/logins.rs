//! 로그인 허용 사이트(`login_sites`)의 쿠키를 작업공간의 격리된 브라우저 문맥에 복사한다.
//!
//! - 방향은 사용자 프로필 → 작업공간 하나뿐이다. 작업공간의 쿠키를 사용자 프로필로 되돌려 쓰지 않는다(에이전트가 사용자의 로그인을 바꿔치기하지 못하게).
//! - 사용자 프로필은 디스크의 `Default` 프로필이다(`Agent::owner_context`). CDP의 기본 문맥(크롬의 "마지막으로 쓴 프로필")은 작업공간 프로필이나
//!   크롬의 다른 프로필일 수 있어 그 쿠키를 읽지 않는다(`owner_cookies`). 사용자 프로필을 확인하지 못하면 아무것도 복사하지 않는다.
//! - 문맥을 만들 때 허용 사이트 전부를 넣고, 그 뒤에는 허용 사이트로 이동(`open`·`goto`)할 때 사용자 쪽 쿠키가 바뀌었으면(지문 비교) 다시 넣는다.
//!   작업공간에서 사이트가 쿠키를 바꿨더라도 사용자 쪽이 그대로면 덮어쓰지 않는다.
//! - 허용이 새로 생기면 다음 호출 때 넣고, 허용이 빠지면 그 작업공간의 쿠키를 모두 지운 뒤 남은 허용 사이트만 다시 넣는다.
//! - 쿠키 값은 기록·응답에 나오지 않는다.
use crate::agent::Agent;
use crate::privacy::{cookie_for_grant, covered, host_matches};
use serde_json::{Value, json};
use std::collections::HashSet;

/// 사용자 프로필의 쿠키(`Storage.getCookies`) 중 허용 사이트 `grant`에 필요한 것을 `Storage.setCookies`의 형태로 만든다.
/// 호스트 전용 쿠키(도메인이 점으로 시작하지 않음)는 `url`로 넣어 호스트 전용으로 남긴다. 분할 쿠키는 최상위 사이트도 허용 사이트일 때만 넣는다.
pub fn cookies_for_grant(all: &[Value], grant: &str, grants: &[String]) -> Vec<Value> {
    selected_for_grant(all, grant, grants).map(to_set_cookie).collect()
}

/// 사용자 프로필의 쿠키 중 허용 사이트 `grant`에 복사할 것(원본 그대로).
fn selected_for_grant<'a>(all: &'a [Value], grant: &'a str, grants: &'a [String]) -> impl Iterator<Item = &'a Value> {
    all.iter()
        .filter(|c| c.get("name").and_then(Value::as_str).is_some())
        .filter(move |c| cookie_for_grant(c.get("domain").and_then(Value::as_str).unwrap_or(""), grant))
        .filter(move |c| match c.get("partitionKey") {
            None | Some(Value::Null) => true,
            Some(k) => {
                let site = k.get("topLevelSite").and_then(Value::as_str).or_else(|| k.as_str()).unwrap_or("");
                url::Url::parse(site).ok().and_then(|u| u.host_str().map(String::from)).is_some_and(|h| covered(&h, grants).is_some())
            }
        })
}

/// `Storage.getCookies`의 쿠키 하나를 `Storage.setCookies` 항목으로 바꾼다.
fn to_set_cookie(c: &Value) -> Value {
    let domain = c["domain"].as_str().unwrap_or("");
    let path = c.get("path").and_then(Value::as_str).unwrap_or("/");
    let secure = c.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let mut p = json!({ "name": c["name"], "value": c["value"], "path": path, "secure": secure, "httpOnly": c.get("httpOnly").cloned().unwrap_or(json!(false)) });
    if domain.starts_with('.') {
        p["domain"] = json!(domain);
    } else {
        let host = if domain.contains(':') { format!("[{domain}]") } else { domain.to_string() };
        p["url"] = json!(format!("{}://{host}{path}", if secure { "https" } else { "http" }));
    }
    let session = c.get("session").and_then(Value::as_bool).unwrap_or(false);
    if let Some(e) = c.get("expires").and_then(Value::as_f64).filter(|e| !session && *e > 0.0) {
        p["expires"] = json!(e);
    }
    for k in ["sameSite", "priority", "sourceScheme", "sourcePort", "partitionKey"] {
        if let Some(v) = c.get(k).filter(|v| !v.is_null() && v.as_str() != Some("")) {
            p[k] = v.clone();
        }
    }
    p
}

/// 허용 사이트 하나에 대해 마지막으로 복사한 상태.
#[derive(Clone, Debug, Default)]
pub struct Copied {
    /// 그때 사용자 쪽 쿠키의 지문.
    pub fp: u64,
    /// 그때 복사한 쿠키의 식별자(이름·도메인·경로·분할 키). 사용자 쪽에서 사라진 쿠키만 작업공간에서 지우려고 기억한다.
    pub ids: HashSet<String>,
}

/// 쿠키의 식별자(`Storage.getCookies`가 주는 이름·도메인·경로·분할 키). 값은 넣지 않는다.
fn cookie_id(c: &Value) -> String {
    format!("{}\0{}\0{}\0{}", c["name"], c["domain"], c.get("path").and_then(Value::as_str).unwrap_or("/"), c["partitionKey"])
}

/// 사용자 프로필의 쿠키 중 허용 사이트 `grant`에 복사할 것의 식별자.
pub fn copied_ids(all: &[Value], grant: &str, grants: &[String]) -> HashSet<String> {
    selected_for_grant(all, grant, grants).map(cookie_id).collect()
}

/// 작업공간의 쿠키(`Storage.getCookies` with `browserContextId`) 중 지난번에 복사했지만(`previous`) 이번에는 복사하지 않는(`current`) 것을 지우는
/// `Storage.setCookies` 항목(이미 지난 만료 시각)으로 만든다. 작업공간이 스스로 만든 쿠키와 이번에도 복사하는 쿠키(새 값으로 덮어쓴다)는 건드리지 않는다.
pub fn expired_cookies_for_grant(in_workspace: &[Value], previous: &HashSet<String>, current: &HashSet<String>) -> Vec<Value> {
    in_workspace
        .iter()
        .filter(|c| c.get("name").and_then(Value::as_str).is_some())
        .filter(|c| {
            let id = cookie_id(c);
            previous.contains(&id) && !current.contains(&id)
        })
        .map(|c| {
            let mut p = to_set_cookie(c);
            p["expires"] = json!(1.0);
            p
        })
        .collect()
}

/// 쿠키 묶음의 지문(순서와 무관). 사용자 쪽 쿠키가 바뀌었는지 볼 때만 쓴다.
pub fn fingerprint(cookies: &[Value]) -> u64 {
    let mut parts: Vec<String> = cookies.iter().map(|c| format!("{}\0{}\0{}\0{}\0{}\0{}", c["name"], c["domain"], c["url"], c["path"], c["value"], c["partitionKey"])).collect();
    parts.sort();
    crate::pairing::fnv(&parts.join("\u{1}"))
}

impl Agent {
    /// 사용자 프로필(디스크의 `Default` 프로필, `owner_context`)의 쿠키 전부. 문맥을 늘 밝혀 읽는다: 문맥을 주지 않은 `Storage.getCookies`는
    /// 크롬의 "마지막으로 쓴 프로필"(작업공간 프로필이나 크롬의 다른 프로필일 수 있다)의 쿠키를 준다.
    /// 먼저 그 문맥을 밝힌 `Storage.getCookies`로 읽고(크로미움이 그 문맥을 찾지 못하면 실패한다: 다른 문맥의 쿠키를 주지 않는다),
    /// 안 되면 그 문맥의 열린 탭에 묻는다(`Network.getAllCookies`: 그 탭의 프로필의 쿠키 전부). 사용자 프로필을 확인하지 못했거나 읽지 못하면 그 까닭으로 Err.
    pub(crate) async fn owner_cookies(&self) -> Result<Vec<Value>, String> {
        let Some(owner) = self.owner_context().await else {
            return Err("TabRipple could not confirm which browser profile is the user's (open a window of the user's own profile, then retry)".to_string());
        };
        let cdp = self.ctl.cdp();
        let cookies = |r: Value| r.get("cookies").and_then(Value::as_array).cloned().unwrap_or_default();
        if let Ok(r) = cdp.browser("Storage.getCookies", json!({ "browserContextId": owner })).await {
            return Ok(cookies(r));
        }
        let unread = || "the user's cookies could not be read".to_string();
        let live: Vec<String> = self.ctl.list_tabs().into_iter().filter(|t| t.attached && !t.frozen).map(|t| t.id).collect();
        let session = self.session_in_context(live, &owner).await.ok_or_else(unread)?;
        cdp.page(&session, "Network.getAllCookies", json!({})).await.map(cookies).map_err(|_| unread())
    }

    /// `sync_logins`가 돌려준 알림(이동할 허용 사이트의 로그인을 넣지 못했다)을 탭 `tab`의 다음 응답에 싣는다(같은 글은 한 번만).
    pub(crate) fn note_logins(&self, tab: &str, note: Option<String>) {
        let Some(note) = note else { return };
        let mut st = self.state.lock().unwrap();
        let list = st.notices.entry(tab.to_string()).or_default();
        if !list.contains(&note) {
            list.push(note);
        }
    }

    /// 작업공간 `ws`의 문맥에 로그인 허용 사이트의 쿠키를 맞춘다(격리된 문맥이 없으면 아무것도 안 한다).
    /// `nav`가 있으면 그 주소를 덮는 허용 사이트의 쿠키를 사용자 쪽이 바뀌었을 때 다시 넣는다. 실패해도 동작은 이어 간다(로그인 없이 열린다).
    /// 사용자의 쿠키는 사용자 프로필의 문맥을 밝혀 읽는다(`owner_cookies`). 그 프로필을 확인하지 못했거나 읽지 못했으면 아무것도 복사하지 않고,
    /// `nav`가 허용 사이트로 가면 그 사실을 알릴 글을 돌려준다(부른 쪽이 그 탭의 응답에 싣는다, `note_logins`).
    /// 이름 붙은 프로필(`profiles`)의 문맥은 건드리지 않는다: 그 프로필은 자기 로그인을 쓰고, 사용자의 쿠키를 넣거나 지우지 않는다.
    pub(crate) async fn sync_logins(&self, ws: &str, nav: Option<&str>) -> Option<String> {
        let grants = self.settings().grants();
        let (ctx, mut copied) = self.state.lock().unwrap().contexts.get(ws).filter(|c| c.profile.is_none()).map(|c| (c.id.clone(), c.logins.clone()))?;
        let cdp = self.ctl.cdp();
        let revoked = copied.keys().any(|g| !grants.contains(g));
        let mut want: Vec<String> = grants.iter().filter(|g| !copied.contains_key(*g)).cloned().collect();
        if revoked {
            // 허용이 빠졌다: 이 작업공간의 쿠키를 모두 버리고 남은 허용만 다시 넣는다
            if cdp.browser("Storage.clearCookies", json!({ "browserContextId": ctx })).await.is_err() {
                tabripple_core::trace::log(format!("agent: could not clear cookies of workspace {ws} after a login site was removed"));
            }
            copied.clear();
            want = grants.clone();
        }
        let nav_grant = nav.and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().and_then(|h| covered(h, &grants)).map(String::from));
        if let Some(g) = &nav_grant {
            if !want.contains(g) {
                want.push(g.clone());
            }
        }
        let mut note = None;
        if !want.is_empty() {
            match self.owner_cookies().await {
                Ok(all) => {
                    let mut in_ws: Option<Vec<Value>> = None;
                    for g in &want {
                        let cookies = cookies_for_grant(&all, g, &grants);
                        let fp = fingerprint(&cookies);
                        if copied.get(g).is_some_and(|c| c.fp == fp) {
                            continue;
                        }
                        let ids = copied_ids(&all, g, &grants);
                        if let Some(prev) = copied.get(g) {
                            // 이미 복사했던 허용 사이트의 쿠키가 바뀌었다: 지난번에 복사했는데 사용자 쪽에서 사라진 쿠키만 작업공간에서 먼저 지우고 새로 넣는다
                            // (작업공간이 스스로 만든 쿠키는 같은 상위 도메인이어도 지우지 않는다)
                            if in_ws.is_none() {
                                let r = cdp.browser("Storage.getCookies", json!({ "browserContextId": ctx })).await;
                                in_ws = r.ok().map(|r| r.get("cookies").and_then(Value::as_array).cloned().unwrap_or_default());
                            }
                            let stale = in_ws.as_deref().map(|ws_all| expired_cookies_for_grant(ws_all, &prev.ids, &ids));
                            match stale {
                                Some(stale) if stale.is_empty() || cdp.browser("Storage.setCookies", json!({ "cookies": stale, "browserContextId": ctx })).await.is_ok() => {}
                                _ => {
                                    tabripple_core::trace::log(format!("agent: could not remove outdated login cookies from workspace {ws}"));
                                    continue;
                                }
                            }
                        }
                        if !cookies.is_empty() && cdp.browser("Storage.setCookies", json!({ "cookies": cookies, "browserContextId": ctx })).await.is_err() {
                            tabripple_core::trace::log(format!("agent: could not copy login cookies into workspace {ws}"));
                            continue;
                        }
                        copied.insert(g.clone(), Copied { fp, ids });
                    }
                }
                Err(why) => {
                    tabripple_core::trace::log(format!("agent: login_sites cookies were not copied into workspace {ws}: {why}"));
                    // 앞서 복사해 둔 사이트면 그때의 로그인이 남아 있다(바뀐 것만 못 넣었다): 로그인이 없다고 알리지 않는다
                    note = nav_grant.filter(|g| !copied.contains_key(g)).map(|g| format!("login_sites: the user's login for {g} was not copied into workspace {ws:?}, so this tab is not signed in to it: {why}"));
                }
            }
        }
        if let Some(c) = self.state.lock().unwrap().contexts.get_mut(ws) {
            c.logins = copied;
        }
        note
    }
}

/// 이 주소가 로그인 허용 사이트인가(정리한 허용 목록으로).
pub fn is_login_site(url: &str, grants: &[String]) -> bool {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| grants.iter().any(|g| host_matches(h, g)))).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ck(name: &str, domain: &str, extra: Value) -> Value {
        let mut c = json!({ "name": name, "value": format!("v-{name}"), "domain": domain, "path": "/", "secure": false, "httpOnly": true, "session": true, "expires": -1 });
        for (k, v) in extra.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    }

    #[test]
    fn only_the_granted_sites_cookies_are_copied() {
        let grants = vec!["mail.example.com".to_string()];
        let all = vec![
            ck("sid", ".example.com", json!({})),
            ck("mail", "mail.example.com", json!({ "secure": true, "sameSite": "Lax", "session": false, "expires": 2.0e9 })),
            ck("acct", "accounts.example.com", json!({})),
            ck("other", ".other.test", json!({})),
            ck("part-ok", ".example.com", json!({ "partitionKey": { "topLevelSite": "https://mail.example.com", "hasCrossSiteAncestor": false } })),
            ck("part-no", ".example.com", json!({ "partitionKey": { "topLevelSite": "https://evil.test", "hasCrossSiteAncestor": false } })),
        ];
        let got = cookies_for_grant(&all, "mail.example.com", &grants);
        let names: Vec<&str> = got.iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["sid", "mail", "part-ok"]);
        // 도메인 쿠키는 domain으로, 호스트 전용 쿠키는 url로(호스트 전용으로 남는다)
        assert_eq!(got[0]["domain"], ".example.com");
        assert!(got[0].get("url").is_none() && got[0].get("expires").is_none());
        assert_eq!(got[1]["url"], "https://mail.example.com/");
        assert!(got[1].get("domain").is_none());
        assert_eq!((got[1]["sameSite"].as_str(), got[1]["expires"].as_f64()), (Some("Lax"), Some(2.0e9)));
        assert_eq!(got[2]["partitionKey"]["topLevelSite"], "https://mail.example.com");
        assert!(cookies_for_grant(&all, "nothing.test", &grants).is_empty());
    }

    #[test]
    fn host_only_parent_cookie_is_not_copied_for_a_subdomain_grant() {
        let grants = vec!["mail.example.com".to_string()];
        let all = vec![ck("parent-host-only", "example.com", json!({})), ck("parent-domain", ".example.com", json!({}))];
        let got = cookies_for_grant(&all, "mail.example.com", &grants);
        let names: Vec<&str> = got.iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["parent-domain"]);
    }

    #[test]
    fn only_cookies_copied_earlier_and_gone_now_are_expired() {
        let grants = vec!["mail.example.com".to_string(), "docs.example.com".to_string()];
        let profile_before = vec![ck("sid", "mail.example.com", json!({})), ck("pref", "mail.example.com", json!({})), ck("shared", ".example.com", json!({}))];
        let prev = copied_ids(&profile_before, "mail.example.com", &grants);
        assert_eq!(prev.len(), 3);
        // 사용자가 pref를 지우고 sid 값을 바꿨다. 작업공간에는 Docs 로그인으로 생긴 .example.com 쿠키가 더 있다.
        let mut sid = ck("sid", "mail.example.com", json!({}));
        sid["value"] = json!("rotated");
        let profile_now = vec![sid, ck("shared", ".example.com", json!({}))];
        let now = copied_ids(&profile_now, "mail.example.com", &grants);
        let in_ws = vec![ck("sid", "mail.example.com", json!({})), ck("pref", "mail.example.com", json!({})), ck("shared", ".example.com", json!({})), ck("ws-session", ".example.com", json!({})), ck("docs-host", "docs.example.com", json!({}))];
        let got = expired_cookies_for_grant(&in_ws, &prev, &now);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0]["name"].as_str(), got[0]["expires"].as_f64()), (Some("pref"), Some(1.0)));
        assert_eq!(got[0]["url"], "http://mail.example.com/");
        // 바뀐 것이 없으면 아무것도 지우지 않고, 값이 달라도 식별자가 같으면 지우지 않는다(덮어쓴다)
        assert!(expired_cookies_for_grant(&in_ws, &prev, &prev).is_empty());
        assert!(expired_cookies_for_grant(&in_ws, &HashSet::new(), &now).is_empty());
    }

    #[test]
    fn fingerprints_change_with_values_not_order() {
        let a = vec![ck("a", "x.test", json!({})), ck("b", "x.test", json!({}))];
        let b = vec![a[1].clone(), a[0].clone()];
        assert_eq!(fingerprint(&cookies_for_grant(&a, "x.test", &[])), fingerprint(&cookies_for_grant(&b, "x.test", &[])));
        let mut c = a.clone();
        c[0]["value"] = json!("rotated");
        assert_ne!(fingerprint(&cookies_for_grant(&a, "x.test", &[])), fingerprint(&cookies_for_grant(&c, "x.test", &[])));
        assert!(is_login_site("https://x.mail.example.com/a", &["mail.example.com".to_string()]));
        assert!(!is_login_site("https://example.com/", &["mail.example.com".to_string()]));
    }
}
