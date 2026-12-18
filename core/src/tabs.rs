//! 탭 표: 열린 탭, 최근 사용 순서(MRU), 연 탭(opener), 마지막 활성 시각. CDP를 모르는 순수 코드.
use std::collections::{HashMap, HashSet};

/// 개발자 도구 화면의 주소인가.
pub(crate) fn is_devtools_url(url: &str) -> bool {
    url.starts_with("devtools://")
}

/// 개발자 도구 화면 주소가 가리키는 탭 번호(`ws=127.0.0.1:9222/devtools/page/<번호>`). 알려 주지 않으면 None.
fn inspected_target(url: &str) -> Option<String> {
    let at = url.find("/devtools/page/")? + "/devtools/page/".len();
    let id: String = url[at..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    (!id.is_empty()).then_some(id)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    /// CDP 대상 id.
    pub id: String,
    pub url: String,
    pub title: String,
    /// 이 탭을 연 탭(링크로 열렸을 때).
    pub opener: Option<String>,
    pub window_id: i64,
    pub pinned: bool,
    /// 엔진이 알려 주는 소리 상태(CEF `OnAudioStateChanged` 등). CDP만으로는 알 수 없다.
    pub audible: bool,
    /// 엔진이 알려 주는 카메라·마이크·화면 공유 상태.
    pub capturing: bool,
    /// 창에서 지금 보이는(활성) 탭.
    pub visible: bool,
    pub loading: bool,
    /// 대상에 CDP 세션이 붙어 있다.
    pub attached: bool,
    pub last_active: u64,
    /// 창의 탭 줄에서의 자리(크로미움이 탭 대상의 `embedderData.tabStripIndex`로 알려 준다). 아직 모르면 None.
    pub strip: Option<i64>,
    /// 숨겨져 있어도 계속 바뀌는 사이트의 탭(`liveapp`). 컨트롤러가 주기마다 맞춘다.
    pub live_app: bool,
    /// 이 탭에 개발자 도구가 열려 있다(`events`가 `devtools://` 화면 대상을 보고 맞춘다). 개발자 도구가 보는 탭은 얼리지 않는다.
    pub devtools: bool,
    /// 사용자가 "이 탭 재우지 않기"를 켠 탭(`keep`): 어떤 경로로도 얼리거나 버리지 않는다. 탭이 있는 동안 이어지고 세션에도 남는다.
    pub keep: bool,
    /// 이 탭의 페이지를 그리던 렌더러가 죽었다(크롬의 "앗, 이런!" 화면, `Target.targetCrashed`). 사용자가 새로고침하거나 다른 곳으로 가면 풀린다.
    /// 죽은 페이지는 복사본을 만들 수 없으므로 얼리지 않고 그대로 둔다(`Skip::Crashed`).
    pub crashed: bool,
    /// 이 탭이 새 탭·빈 탭이 아닌 주소를 한 번이라도 보였다(`session::is_pristine`이 아니다). 크로미움은 기록이 새 탭 페이지 하나뿐인 탭을
    /// 닫은 탭 목록에 넣지 않는다(`session::recorded_on_close`).
    pub visited: bool,
}

#[derive(Default)]
pub struct TabTable {
    tabs: HashMap<String, Tab>,
    /// 열린 순서.
    order: Vec<String>,
    /// 최근 사용 순서. 맨 앞이 가장 최근에 활성이던 탭.
    mru: Vec<String>,
    /// 주소가 보는 탭을 알려 주지 않는 개발자 도구 화면 → 도구가 보는 탭(`mark_devtools`).
    devtools_of: HashMap<String, String>,
    /// 앱이 "개발자 도구를 이 탭에서 연다"고 알린 것(탭, 알린 시각). 그 뒤 처음 나타나는 이름 없는 도구 화면의 짝이 된다(`hint_inspected`).
    inspect_hint: Option<(String, u64)>,
}

/// 키 창(사용자가 지금 쓰는 창)의 활성 탭을 아는 곳. 앱이 자기 창 추적으로 답한다: 그 창이 보여 주는 브라우저의 대상 id. 모르면 None.
/// 앱의 UI 스레드를 거쳐야 할 수 있어 비동기다.
pub trait KeyTabSource: Send + Sync {
    fn key_tab(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>;
}

/// 탭이 든 창이 지금 화면에 보이는가를 아는 곳(앱의 창 추적: 창이 화면에 있고 다른 창에 다 가려지지 않았고, 내려 두거나 다른 데스크톱(Space)에 있지 않다).
/// 크로미움의 보이기 상태로는 알 수 없다: 앱은 가려진 창의 탭도 보이는 것으로 둔다(`disable-backgrounding-occluded-windows`).
/// 앱의 UI 스레드를 거쳐야 할 수 있어 비동기다. 모르면 None(탭이 없다, 창을 못 찾았다, 답이 늦다).
pub trait OnScreenSource: Send + Sync {
    fn on_screen(&self, target: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<bool>> + Send>>;
}

/// 앱이 도구를 연다고 알린 뒤 도구 화면이 나타나기를 기다려 주는 시간(ms). 명령을 받고 화면이 나타나기까지는 보통 수백 ms다.
pub const HINT_TTL_MS: u64 = 10_000;

/// `mark_devtools`가 이름 없는 도구 화면을 어떻게 짝지었는가.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DevtoolsPairing {
    /// 앱이 알려 준 탭으로 짝지은 도구 화면: 확실하다.
    pub by_hint: Vec<String>,
    /// 앞에 있던 탭(MRU)으로 짐작해 짝지은 도구 화면: 앱의 창 추적으로 확인할 수 있으면 확인한다(`repair_devtools`).
    pub guessed: Vec<String>,
}

impl TabTable {
    /// 새 탭이면 true. 이미 있으면 주소·제목·opener만 갱신한다.
    pub fn upsert(&mut self, id: &str, url: &str, title: &str, opener: Option<&str>, now: u64) -> bool {
        let visited = !crate::session::is_pristine(url);
        if let Some(t) = self.tabs.get_mut(id) {
            t.url = url.to_string();
            t.title = title.to_string();
            t.visited |= visited;
            return false;
        }
        self.tabs.insert(
            id.to_string(),
            Tab {
                id: id.to_string(), url: url.to_string(), title: title.to_string(), opener: opener.map(String::from),
                window_id: 0, pinned: false, audible: false, capturing: false, visible: false, loading: false,
                attached: false, last_active: now, strip: None, live_app: false, devtools: false, keep: false, crashed: false, visited,
            },
        );
        self.order.push(id.to_string());
        self.mru.push(id.to_string());
        true
    }

    /// 탭을 지운다. 이 탭이 연 탭들의 opener는 비운다.
    pub fn remove(&mut self, id: &str) -> Option<Tab> {
        let t = self.tabs.remove(id)?;
        self.order.retain(|x| x != id);
        self.mru.retain(|x| x != id);
        for o in self.tabs.values_mut() {
            if o.opener.as_deref() == Some(id) {
                o.opener = None;
            }
        }
        Some(t)
    }

    /// 탭의 대상 id를 `new`로 바꾼다(열린 순서·최근 사용 순서·이 탭을 연 탭 표시는 그대로). 이미 `new` 탭이 있으면 그 줄은 버린다. `old` 탭이 없으면 false.
    pub fn rename(&mut self, old: &str, new: &str) -> bool {
        let Some(mut tab) = self.tabs.remove(old) else { return false };
        if self.tabs.remove(new).is_some() {
            self.order.retain(|x| x != new);
            self.mru.retain(|x| x != new);
        }
        tab.id = new.to_string();
        // 이 탭의 보임은 새 화면이 알려 준다(버려진 탭은 보이지 않던 탭이다)
        tab.visible = false;
        tab.attached = false;
        self.tabs.insert(new.to_string(), tab);
        for list in [&mut self.order, &mut self.mru] {
            for x in list.iter_mut().filter(|x| x.as_str() == old) {
                *x = new.to_string();
            }
        }
        for o in self.tabs.values_mut().filter(|o| o.opener.as_deref() == Some(old)) {
            o.opener = Some(new.to_string());
        }
        true
    }

    pub fn get(&self, id: &str) -> Option<&Tab> {
        self.tabs.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Tab> {
        self.tabs.get_mut(id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.tabs.contains_key(id)
    }

    /// 열린 순서대로.
    pub fn list(&self) -> Vec<Tab> {
        self.order.iter().filter_map(|i| self.tabs.get(i).cloned()).collect()
    }

    pub fn mru(&self) -> &[String] {
        &self.mru
    }

    /// 이 탭이 창에서 활성이 됐다: 같은 창의 이전 활성 탭은 지금부터 비활성.
    pub fn activate(&mut self, id: &str, now: u64) {
        let Some(win) = self.tabs.get(id).map(|t| t.window_id) else { return };
        for t in self.tabs.values_mut() {
            if t.window_id == win && t.visible && t.id != id {
                t.visible = false;
                t.last_active = now;
            }
        }
        if let Some(t) = self.tabs.get_mut(id) {
            t.visible = true;
            t.last_active = now;
        }
        self.mru.retain(|x| x != id);
        self.mru.insert(0, id.to_string());
    }

    /// 보이지 않게 됐다(전환 이벤트의 hidden 쪽).
    pub fn hide(&mut self, id: &str, now: u64) {
        if let Some(t) = self.tabs.get_mut(id) {
            if t.visible {
                t.visible = false;
                t.last_active = now;
            }
        }
    }

    /// 앱이 개발자 도구를 `tab`에서 연다고 알렸다(크롬 명령이 어느 브라우저에 내려졌는지는 앱이 안다). 그 뒤 처음 나타나는 이름 없는 도구 화면이 이 탭을 본다.
    /// 앞서 알린 것은 덮는다(마지막으로 연 쪽이 곧 나타날 화면이다).
    pub fn hint_inspected(&mut self, tab: &str, now: u64) {
        if self.tabs.get(tab).is_some_and(|t| !is_devtools_url(&t.url)) {
            self.inspect_hint = Some((tab.to_string(), now));
        }
    }

    /// 개발자 도구 화면(`devtools://` 대상)을 보고, 도구가 열린 탭을 `devtools`로 표시한다.
    /// 화면 주소가 보는 탭을 알려 주면(`ws=…/devtools/page/<id>`) 그 탭이다. 알려 주지 않으면(크롬 안에서 여는 도구는 탭 번호를 주소에 싣지 않고,
    /// 대상 정보에도 연 탭이 없다) 우선 앱이 알려 준 탭이다(`hint_inspected`: 도구를 연 명령이 내려진 브라우저). 앱도 모르면 도구 화면이 처음 나타났을 때 앞에 있던 탭으로 짐작한다
    /// (MRU: 창이 둘이고 창을 옮긴 일이 탭 보임 신호로 오지 않았다면 틀릴 수 있어, 앱이 창 추적으로 확인할 수 있게 `guessed`로 알린다).
    /// 그 짝을 도구 화면이 사라질 때까지 기억한다(다른 탭으로 옮겨 가도 도구는 원래 탭을 보고 있다). 그때 앞에 있던 탭이 없으면 짝을 모르는 채로 아무 탭도 표시하지 않는다: 모든 탭을 막지 않는다.
    pub fn mark_devtools(&mut self) -> DevtoolsPairing {
        self.mark_devtools_at(crate::util::now_ms())
    }

    /// `mark_devtools`와 같되 지금 시각(앱이 알린 탭의 유효 시간을 가른다)을 직접 받는다.
    pub fn mark_devtools_at(&mut self, now: u64) -> DevtoolsPairing {
        // 사라진 도구 화면, 사라진 탭의 짝은 버린다
        self.devtools_of.retain(|dev, tab| self.tabs.get(dev).is_some_and(|t| is_devtools_url(&t.url)) && self.tabs.contains_key(tab));
        if self.inspect_hint.as_ref().is_some_and(|(tab, at)| now.saturating_sub(*at) > HINT_TTL_MS || !self.tabs.contains_key(tab)) {
            self.inspect_hint = None;
        }
        let mut pairing = DevtoolsPairing::default();
        let mut inspected: HashSet<String> = HashSet::new();
        let screens: Vec<(String, Option<String>)> =
            self.tabs.values().filter(|t| is_devtools_url(&t.url)).map(|t| (t.id.clone(), inspected_target(&t.url).filter(|id| self.tabs.contains_key(id)))).collect();
        for (dev, named) in screens {
            let tab = match named {
                Some(id) => Some(id),
                None => match self.devtools_of.get(&dev) {
                    Some(id) => Some(id.clone()),
                    None => match self.inspect_hint.take() {
                        Some((id, _)) => {
                            self.devtools_of.insert(dev.clone(), id.clone());
                            pairing.by_hint.push(dev.clone());
                            Some(id)
                        }
                        None => {
                            let front = self.front_tab();
                            if let Some(id) = &front {
                                self.devtools_of.insert(dev.clone(), id.clone());
                                pairing.guessed.push(dev.clone());
                            }
                            front
                        }
                    },
                },
            };
            inspected.extend(tab);
        }
        for t in self.tabs.values_mut() {
            t.devtools = !is_devtools_url(&t.url) && inspected.contains(&t.id);
        }
        pairing
    }

    /// 앱의 창 추적이 알려 준 탭(`tab`: 그때 키 창의 활성 탭)으로 짐작해 짝지은 도구 화면의 짝을 바로잡는다. 도구 화면이나 탭이 없어졌으면 아무것도 하지 않는다.
    pub fn repair_devtools(&mut self, screen: &str, tab: &str, now: u64) {
        let unnamed = self.tabs.get(screen).is_some_and(|t| is_devtools_url(&t.url) && inspected_target(&t.url).is_none_or(|id| !self.tabs.contains_key(&id)));
        if unnamed && self.tabs.get(tab).is_some_and(|t| !is_devtools_url(&t.url)) {
            self.devtools_of.insert(screen.to_string(), tab.to_string());
            self.mark_devtools_at(now);
        }
    }

    /// 지금 앞에 있는(가장 최근에 활성이 된) 탭. 개발자 도구 화면은 세지 않는다.
    fn front_tab(&self) -> Option<String> {
        self.mru.iter().filter_map(|i| self.tabs.get(i)).find(|t| t.visible && !is_devtools_url(&t.url)).map(|t| t.id.clone())
    }

    /// 직전에 쓰던 탭: `from` 다음으로 최근에 활성이던 탭.
    pub fn previous(&self, from: &str) -> Option<String> {
        self.mru.iter().find(|i| i.as_str() != from && self.tabs.contains_key(*i)).cloned()
    }

    /// 창에서 지금 활성인 탭(여러 창이면 가장 최근에 활성이던 것).
    pub fn active(&self) -> Option<&Tab> {
        self.mru.iter().filter_map(|i| self.tabs.get(i)).find(|t| t.visible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TabTable {
        let mut t = TabTable::default();
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            t.upsert(id, &format!("https://{id}.com/"), id, None, 100 + i as u64);
        }
        t
    }

    #[test]
    fn activation_orders_mru_and_toggles_previous() {
        let mut t = table();
        t.activate("a", 200);
        t.activate("b", 300);
        assert_eq!(t.mru(), ["b", "a", "c"]);
        assert_eq!(t.previous("b").as_deref(), Some("a"));
        t.activate("a", 400);
        assert_eq!(t.previous("a").as_deref(), Some("b")); // 토글: 다시 b로
        assert!(t.get("a").unwrap().visible && !t.get("b").unwrap().visible);
        assert_eq!(t.get("b").unwrap().last_active, 400);
    }

    #[test]
    fn remove_clears_opener_and_mru() {
        let mut t = table();
        t.upsert("d", "https://d.com/", "d", Some("a"), 500);
        t.remove("a");
        assert_eq!(t.get("d").unwrap().opener, None);
        assert!(!t.mru().contains(&"a".to_string()));
        assert_eq!(t.list().len(), 3);
    }

    /// 크로미움이 버린 탭은 대상 id가 바뀐다: 열린 순서·최근 사용 순서·연 탭 표시·고정 같은 탭의 값은 그대로 새 id로 옮겨진다.
    #[test]
    fn rename_keeps_the_place_in_order_mru_and_openers() {
        let mut t = table();
        t.upsert("d", "https://d.com/", "d", Some("b"), 500);
        t.activate("c", 200);
        t.get_mut("b").unwrap().pinned = true;
        assert!(t.rename("b", "b2"));
        assert!(!t.contains("b") && t.contains("b2"));
        assert_eq!(t.list().iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["a", "b2", "c", "d"]);
        assert_eq!(t.mru(), ["c", "a", "b2", "d"]);
        assert_eq!(t.get("d").unwrap().opener.as_deref(), Some("b2"));
        let b = t.get("b2").unwrap();
        assert!(b.pinned && b.id == "b2" && !b.visible && !b.attached);
        assert!(!t.rename("nope", "x"));
    }

    /// 새 대상이 먼저 표에 올라 있어도(이벤트 순서) 옛 탭의 자리가 이긴다.
    #[test]
    fn rename_replaces_a_row_already_made_for_the_new_id() {
        let mut t = table();
        t.upsert("b2", "https://b.com/", "b", None, 900);
        assert!(t.rename("b", "b2"));
        assert_eq!(t.list().iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["a", "b2", "c"]);
        assert_eq!(t.mru().iter().filter(|x| x.as_str() == "b2").count(), 1);
    }

    fn marked(t: &TabTable) -> Vec<String> {
        t.list().iter().filter(|x| x.devtools).map(|x| x.id.clone()).collect()
    }

    const UNNAMED: &str = "devtools://devtools/bundled/devtools_app.html?remoteBase=x&targetType=tab&can_dock=true";

    /// 도구 화면 주소가 탭 번호를 알려 주면 그 탭만 표시하고, 화면이 사라지면 푼다.
    #[test]
    fn devtools_marks_the_tab_its_address_names() {
        let mut t = table();
        t.mark_devtools();
        assert!(t.list().iter().all(|x| !x.devtools));
        t.upsert("dt", "devtools://devtools/bundled/devtools_app.html?ws=127.0.0.1:9222/devtools/page/b&dockSide=right", "DevTools", None, 1);
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["b"]);
        assert!(!t.get("dt").unwrap().devtools, "the tools window itself is not a tab to protect");
        t.remove("dt");
        t.mark_devtools();
        assert!(marked(&t).is_empty());
    }

    /// 탭 번호를 알려 주지 않는 도구 화면(크롬 안에서 여는 도구) 하나가 모든 탭의 동결을 끄지 않는다: 처음 나타났을 때 앞에 있던 탭만 표시하고,
    /// 다른 탭으로 옮겨 가도 그 짝을 기억한다. 짝을 모르면(앞에 있던 탭이 없다) 아무 탭도 표시하지 않는다.
    #[test]
    fn an_unnamed_devtools_window_protects_only_the_tab_that_was_in_front() {
        let mut t = table();
        t.activate("a", 10);
        t.upsert("dt", UNNAMED, "DevTools", None, 11);
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["a"], "only the tab in front when the tools appeared");
        // 다른 탭으로 옮겨 가도 도구는 원래 탭을 본다
        t.activate("b", 20);
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["a"]);
        // 두 번째 도구 화면은 그때 앞에 있던 탭을 더한다
        t.upsert("dt2", UNNAMED, "DevTools", None, 21);
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["a", "b"]);
        // 도구를 닫으면 그 짝만 풀린다. 같은 번호의 새 도구 화면은 새로 짝을 정한다
        t.remove("dt");
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["b"]);
        t.activate("c", 30);
        t.upsert("dt", UNNAMED, "DevTools", None, 31);
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["b", "c"]);
        // 짝이 된 탭이 닫히면 표시도 사라진다
        t.remove("b");
        t.mark_devtools();
        assert_eq!(marked(&t), vec!["c"]);
        t.remove("dt");
        t.remove("dt2");
        t.mark_devtools();
        assert!(marked(&t).is_empty());
    }

    #[test]
    fn an_unnamed_devtools_window_with_no_tab_in_front_protects_nothing() {
        let mut t = table();
        t.upsert("dt", UNNAMED, "DevTools", None, 1);
        t.mark_devtools();
        assert!(marked(&t).is_empty(), "no tab was in front: protect none rather than every tab");
        // 도구 화면 자신은 앞에 있는 탭으로 세지 않는다
        t.activate("dt", 5);
        t.mark_devtools();
        assert!(marked(&t).is_empty());
    }

    /// 창이 둘일 때 창 A로 옮겨 가 도구를 열었는데 B의 탭이 MRU 맨 앞인 채로 남은 경우(창을 옮긴 일이 탭 보임 신호로 오지 않았다):
    /// 앱이 도구를 연 명령이 내려진 탭을 알리면 그 탭만 지키고, 앱이 몰라도 앱의 창 추적(키 창의 활성 탭)이 짐작을 바로잡는다.
    #[test]
    fn devtools_in_one_of_two_windows_protects_that_windows_tab_not_the_mru_one() {
        let mk = || {
            let mut t = TabTable::default();
            t.upsert("a", "https://a.com/", "a", None, 1);
            t.upsert("b", "https://b.com/", "b", None, 2);
            t.get_mut("b").unwrap().window_id = 2;
            // 창 A로 옮겨 갔지만 A의 탭은 보임 신호를 받지 못했다: 보임/MRU는 여전히 B가 앞이다
            t.activate("a", 10);
            t.activate("b", 20);
            assert_eq!(t.front_tab().as_deref(), Some("b"));
            t
        };
        // 앱이 도구를 연 명령이 A의 브라우저에 내려졌다고 알린다
        let mut t = mk();
        t.hint_inspected("a", 100);
        t.upsert("dt", UNNAMED, "DevTools", None, 101);
        let p = t.mark_devtools_at(110);
        assert_eq!(marked(&t), vec!["a"], "the tab the command was run on, not the most recently visible one");
        assert_eq!((p.by_hint, p.guessed), (vec!["dt".to_string()], vec![]));
        // 도구 화면이 사라질 때까지 짝은 그대로다
        t.activate("b", 130);
        t.mark_devtools_at(140);
        assert_eq!(marked(&t), vec!["a"]);

        // 오래된 알림은 쓰지 않는다: 앞에 있던 탭으로 짐작하고, 짐작했다고 알린다
        let mut t = mk();
        t.hint_inspected("a", 100);
        t.upsert("dt", UNNAMED, "DevTools", None, 101);
        let p = t.mark_devtools_at(100 + HINT_TTL_MS + 1);
        assert_eq!(marked(&t), vec!["b"]);
        assert_eq!((p.by_hint, p.guessed), (vec![], vec!["dt".to_string()]));

        // 앱이 모르면(맥락 메뉴의 검사 등) 짐작으로 짝지은 뒤 앱의 창 추적이 알려 준 키 창의 활성 탭으로 바로잡는다
        let mut t = mk();
        t.upsert("dt", UNNAMED, "DevTools", None, 101);
        let p = t.mark_devtools_at(110);
        assert_eq!((marked(&t), p.guessed), (vec!["b".to_string()], vec!["dt".to_string()]));
        t.repair_devtools("dt", "a", 120);
        assert_eq!(marked(&t), vec!["a"], "the key window's tab, not the MRU one");
        // 주소가 탭을 알려 주는 화면, 사라진 화면·탭은 바로잡지 않는다
        t.repair_devtools("dt", "gone", 121);
        t.repair_devtools("nope", "b", 121);
        assert_eq!(marked(&t), vec!["a"]);
        t.upsert("named", "devtools://devtools/bundled/devtools_app.html?ws=127.0.0.1:9222/devtools/page/b", "DevTools", None, 130);
        t.repair_devtools("named", "a", 131);
        t.mark_devtools_at(132);
        assert_eq!(marked(&t), vec!["a", "b"], "a screen whose address names its tab keeps that tab");

        // 알린 탭이 도구 화면이거나 없는 탭이면 받지 않는다
        let mut t = mk();
        t.upsert("dt", UNNAMED, "DevTools", None, 101);
        t.hint_inspected("dt", 102);
        t.hint_inspected("gone", 102);
        let p = t.mark_devtools_at(103);
        assert_eq!(p.guessed, vec!["dt".to_string()]);
    }

    #[test]
    fn upsert_updates_without_duplicating() {
        let mut t = table();
        assert!(!t.upsert("a", "https://new/", "n", None, 999));
        assert_eq!(t.list().len(), 3);
        assert_eq!(t.get("a").unwrap().url, "https://new/");
    }

    #[test]
    fn windows_have_one_active_tab_each() {
        let mut t = table();
        t.get_mut("c").unwrap().window_id = 2;
        t.activate("a", 10);
        t.activate("c", 20);
        assert!(t.get("a").unwrap().visible && t.get("c").unwrap().visible);
        assert_eq!(t.active().unwrap().id, "c");
    }
}
