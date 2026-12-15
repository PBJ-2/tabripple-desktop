//! 데이터 유출 억제(잠금). 프롬프트 주입의 흔한 길은 "로그인한 페이지에서 읽은 내용을 다른 사이트로 보내기"다
//! (주소에 실은 이동, 양식 전송, 다른 사이트 페이지에 입력한 글을 그 페이지의 스크립트가 보내기).
//!
//! - 잠금이 걸리는 때: 에이전트 탭이 로그인 허용 사이트의 페이지를 열었을 때, `web_read`가 사용자의 쿠키를 실어 읽었을 때, 사용자 탭을 읽었을 때.
//!   마지막으로 걸린 뒤 `egress_lock_minutes` 동안 이어진다. 기본은 0(잠금 끔)이고 사용자가 `agent.json`에서 분을 정해 켠다. 잠금은 작업공간 하나가 아니라 에이전트 전체에 걸린다:
//!   데이터를 나르는 것은 에이전트 자신이라 다른 작업공간이나 `web_read`로 옮겨 가도 같은 길이기 때문이다.
//! - 잠금 중에 허용 사이트가 아닌 곳으로 데이터를 실을 수 있는 동작(`privacy::needs_consent`)은 앱이 사용자에게 묻는다.
//!   허용하면 그 사이트는 잠금이 끝날 때까지 다시 묻지 않는다. 거부·무응답·물을 수 없음은 거부다.
//! - 막지 못하는 것: 에이전트 자신의 다른 도구(셸, 자체 웹 요청)로 보내기, 짧은 경로·하위 도메인에 몇 글자씩 나눠 싣기,
//!   페이지가 스스로 시작한 이동·요청(에이전트 동작 뒤에 일어나는 것). README의 "남는 위험" 참고.
use crate::agent::Agent;
use crate::consent::Request;
use crate::error::{Res, RpcError};
use crate::privacy::{Act, needs_consent, site_of};
use std::collections::HashSet;
use tabripple_core::util::now_ms;

#[derive(Debug, Default)]
pub(crate) struct Lock {
    /// 이 시각(ms)까지 잠겨 있다.
    pub until: u64,
    /// 이번 잠금 동안 사용자가 허용한 사이트.
    pub allowed: HashSet<String>,
}

impl Lock {
    pub fn active(&self, now: u64) -> bool {
        now < self.until
    }

    /// 잠금을 건다(이미 걸려 있으면 늘린다). 끝난 잠금 뒤에 새로 걸면 지난번에 허용한 사이트는 잊는다.
    pub fn engage(&mut self, now: u64, minutes: u64) {
        if minutes == 0 {
            return;
        }
        if !self.active(now) {
            self.allowed.clear();
        }
        self.until = self.until.max(now + minutes * 60_000);
    }
}

impl Agent {
    /// 로그인한 내용을 읽었다: 잠금을 건다. `why`는 진단 기록용(값·주소 없음).
    pub(crate) fn taint(&self, why: &str) {
        let minutes = self.settings().egress_lock_minutes;
        if minutes == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        let was = st.lock.active(now_ms());
        st.lock.engage(now_ms(), minutes);
        if !was {
            tabripple_core::trace::log(format!("agent: egress lock engaged ({why})"));
        }
    }

    /// 지금 잠겨 있는가(잠금을 쓰는 설정이고 잠금 시간 안이다). 잠겨 있지 않으면 `check_egress`는 아무것도 묻지 않는다.
    pub(crate) fn egress_locked(&self) -> bool {
        self.settings().egress_lock_minutes != 0 && self.state.lock().unwrap().lock.active(now_ms())
    }

    /// 이 동작이 잠금 중에 사용자의 확인이 필요한지 보고, 필요하면 묻는다. 거부되면 `denied`.
    pub(crate) async fn check_egress(&self, act: Act, raw_url: &str) -> Res<()> {
        let settings = self.settings();
        if settings.egress_lock_minutes == 0 || !self.state.lock().unwrap().lock.active(now_ms()) {
            return Ok(());
        }
        let Ok(u) = url::Url::parse(raw_url) else { return Ok(()) };
        let Some(why) = needs_consent(act, &u, &settings.grants()) else { return Ok(()) };
        let site = site_of(u.host_str().unwrap_or(""));
        if self.state.lock().unwrap().lock.allowed.contains(&site) {
            return Ok(());
        }
        let req = Request::Egress { site: site.clone(), action: act, program: crate::agent::current_program() };
        if self.ask(&req).await {
            self.state.lock().unwrap().lock.allowed.insert(site);
            return Ok(());
        }
        Err(RpcError::denied(format!(
            "egress lock: you read logged-in content (a login site's page, a cookie-carrying web_read, or a user tab) and {why} ({site}). \
             The user did not confirm this in TabRipple Desktop. Do not try to work around this; tell the user what you wanted to do"
        ))
        .with_log(format!("egress lock refused {}", act.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_extends_and_forgets_permissions_after_it_ends() {
        let mut l = Lock::default();
        assert!(!l.active(0));
        l.engage(1_000, 0);
        assert!(!l.active(1_000), "0 minutes means no lock");
        l.engage(1_000, 1);
        assert!(l.active(60_999) && !l.active(61_000));
        l.allowed.insert("evil.test".into());
        l.engage(30_000, 1);
        assert!(l.active(89_999) && l.allowed.contains("evil.test"), "extending keeps permissions");
        l.engage(200_000, 1);
        assert!(l.allowed.is_empty(), "a new lock asks again");
    }
}
