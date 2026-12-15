//! 앱이 직접 시작하는 `tabripple://` 이동의 사전 등록.
//!
//! 컨트롤러가 `Target.createTarget`으로 여는 탭(보관함·설정 화면·세션 복원의 동결 탭)은, 이 크로미움에서 시작한 출처가 불투명 출처 `"null"`로 들어온다.
//! 샌드박스 iframe이나 `data:` 문서도 같은 `"null"`이라, 그 값이나 이동 종류만으로는 앱이 연 것인지 웹이 연 것인지 가를 수 없다.
//! 그래서 앱은 탭을 열기 직전에 "이 주소로 가는 이동을 내가 시작한다"고 적어 두고(`expect`), 앱의 요청 검사는 적힌 주소만 한 번 통과시킨다(`admit`).
//! 동결 화면 교체(`frozen_url::expect_navigation`)와 같은 방식이되, 웹 페이지 안이 아니라 브라우저가 시작하는 이동이라 한 번 쓰면 지운다.
//! 주소는 주소 전체(경로·조회 문자열 포함)가 같아야 하고, 짧은 시간이 지나면 저절로 지워진다.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 적힌 이동이 유효한 시간. 탭을 만드는 명령을 보내고 요청이 검사에 닿기까지는 보통 수십 밀리초다.
pub const TTL: Duration = Duration::from_secs(10);

/// 등록 표가 무한히 자라지 않게 하는 상한(만료로도 비워진다).
const MAX: usize = 64;

type Key = (String, Vec<(String, String)>);

/// 주소를 견주기 좋은 꼴로 바꾼다: 호스트·경로(빈 경로는 `/`)와, 퍼센트 인코딩을 푼 조회 문자열 쌍들. 조각(#)은 뺀다.
/// 크로미움이 주소를 정규화해도(`tabripple://archive` → `tabripple://archive/`, 인코딩 차이) 같은 주소로 본다.
/// `tabripple://`이 아니거나 호스트가 없으면 None(그 밖의 주소는 이 표의 대상이 아니다).
fn canon(url: &str) -> Option<Key> {
    let u = url::Url::parse(url).ok()?;
    if u.scheme() != "tabripple" || u.username() != "" || u.password().is_some() || u.port().is_some() {
        return None;
    }
    let host = u.host_str().filter(|h| !h.is_empty())?.to_ascii_lowercase();
    let path = if u.path().is_empty() { "/" } else { u.path() };
    let query = u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    Some((format!("{host}{path}"), query))
}

/// 앱이 곧 `url`(`tabripple://…`)로 가는 이동을 시작한다고 적는다. 다른 스킴이면 아무것도 하지 않는다.
pub fn expect(url: &str) {
    GLOBAL.expect_at(url, Instant::now());
}

/// 이동을 시작하지 못했다(탭 만들기가 실패했다): 적어 둔 것을 지운다.
pub fn forget(url: &str) {
    GLOBAL.forget(url);
}

/// `url`이 앱이 시작한다고 적어 둔 이동인가. 맞으면 적힌 것을 지운다(한 번만 통과한다).
pub fn admit(url: &str) -> bool {
    GLOBAL.admit_at(url, Instant::now())
}

/// 적어 둔 이동의 표. 제품은 아래 `GLOBAL` 하나를 쓰고, 시험은 서로 간섭하지 않게 따로 만든다.
struct Registry(Mutex<Vec<(Key, Instant)>>);

static GLOBAL: Registry = Registry(Mutex::new(Vec::new()));

impl Registry {
    fn expect_at(&self, url: &str, now: Instant) {
        let Some(key) = canon(url) else { return };
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(_, at)| now.duration_since(*at) < TTL);
        if list.len() >= MAX {
            list.remove(0);
        }
        list.push((key, now));
    }

    fn forget(&self, url: &str) {
        let Some(key) = canon(url) else { return };
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = list.iter().position(|(k, _)| *k == key) {
            list.remove(i);
        }
    }

    fn admit_at(&self, url: &str, now: Instant) -> bool {
        let Some(key) = canon(url) else { return false };
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|(_, at)| now.duration_since(*at) < TTL);
        match list.iter().position(|(k, _)| *k == key) {
            Some(i) => {
                list.remove(i);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 시험마다 따로 만든 표를 쓴다(주입한 시각으로 만료를 보는 시험이 다른 시험의 등록을 지우지 않게)
    fn reg() -> Registry {
        Registry(Mutex::new(Vec::new()))
    }

    #[test]
    fn a_registered_url_is_admitted_once() {
        let (r, u, t0) = (reg(), "tabripple://archive/", Instant::now());
        assert!(!r.admit_at(u, t0), "not registered yet");
        r.expect_at(u, t0);
        assert!(r.admit_at(u, t0));
        assert!(!r.admit_at(u, t0), "consumed by the first admission");
    }

    #[test]
    fn only_the_exact_url_is_admitted() {
        let (r, t0) = (reg(), Instant::now());
        r.expect_at("tabripple://settings/?confirm=wipe", t0);
        assert!(!r.admit_at("tabripple://settings/", t0));
        assert!(!r.admit_at("tabripple://settings/?confirm=wipe&x=1", t0));
        assert!(!r.admit_at("tabripple://settings/memory?confirm=wipe", t0));
        assert!(!r.admit_at("tabripple://archive/?confirm=wipe", t0));
        assert!(!r.admit_at("https://settings/?confirm=wipe", t0));
        // 크로미움식 정규화는 같은 주소로 본다(호스트 대소문자, 조각, 경로가 빈 주소)
        assert!(r.admit_at("TabRipple://SETTINGS/?confirm=wipe#frag", t0));
        r.expect_at("tabripple://archive", t0);
        assert!(r.admit_at("tabripple://archive/", t0));
    }

    #[test]
    fn encoding_differences_in_the_query_are_the_same_url() {
        let (r, t0) = (reg(), Instant::now());
        r.expect_at("tabripple://frozen/enc-x?u=https%3A%2F%2Fa.com%2F%3Fq%3D1+2&lz=1&t=%ED%95%9C", t0);
        assert!(r.admit_at("tabripple://frozen/enc-x?u=https%3A%2F%2Fa.com%2F%3Fq%3D1%202&lz=1&t=한", t0));
    }

    #[test]
    fn a_registration_expires() {
        let (r, u, t0) = (reg(), "tabripple://archive/", Instant::now());
        r.expect_at(u, t0);
        assert!(!r.admit_at(u, t0 + TTL + Duration::from_secs(1)), "expired");
        r.expect_at(u, t0);
        assert!(r.admit_at(u, t0 + TTL - Duration::from_secs(1)), "still valid just before the limit");
    }

    #[test]
    fn forget_removes_it_and_other_schemes_are_ignored() {
        let (r, u, t0) = (reg(), "tabripple://archive/", Instant::now());
        r.expect_at(u, t0);
        r.forget(u);
        assert!(!r.admit_at(u, t0));
        for other in ["https://a.com/", "data:text/html,x", "about:blank", "tabripple:///x", "tabripple://u@archive/x", "tabripple://archive:80/x"] {
            r.expect_at(other, t0);
            assert!(!r.admit_at(other, t0), "{other}");
        }
    }

    #[test]
    fn the_table_does_not_grow_without_bound() {
        let (r, t0) = (reg(), Instant::now());
        for i in 0..(MAX + 20) {
            r.expect_at(&format!("tabripple://archive/?n={i}"), t0);
        }
        assert!(r.0.lock().unwrap().len() <= MAX);
        // 오래된 것부터 밀려난다
        assert!(!r.admit_at("tabripple://archive/?n=0", t0));
        assert!(r.admit_at(&format!("tabripple://archive/?n={}", MAX + 19), t0));
    }
}
