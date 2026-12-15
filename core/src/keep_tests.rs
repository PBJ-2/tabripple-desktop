//! "재우지 않기"(`keep`) 흐름 시험. 가짜 브라우저(`fakebrowser`) 위에서 컨트롤러를 돌려, 탭 하나·사이트 하나를 재우지 않기로 했을 때
//! 모든 동결 경로(직접 동결, 주기 계획, 보관, 세션 저장·복원)가 그 선택을 따르는지와, 동결 화면인 탭에 켜면 곧바로 되살아나는지를 본다.
use crate::controller::{Controller, Inner};
use crate::fakebrowser::FakeBrowser;
use crate::freeze::FreezeOutcome;
use crate::keep::KeepError;
use crate::page_server::{FETCH_BASE, FetchServer};
use crate::policy::Skip;
use crate::settings::Settings;
use crate::{frozen_url, util};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Rig {
    fb: FakeBrowser,
    ctl: Controller,
}

impl Rig {
    /// `(대상 id, 주소)` 탭들을 가진 가짜 브라우저에 컨트롤러를 붙인다. 주기 작업은 끄고(`auto: false`) 시험이 직접 계획·동결을 부른다.
    /// 설정은 쉬는 시간이 1초만 지나도 동결 대상이 되도록 느슨하게 둔다(그래야 "얼리지 않은 이유가 재우지 않기뿐"임을 가를 수 있다).
    async fn new(tabs: &[(&str, &str)]) -> Rig {
        Rig::new_with(tabs, |_| {}).await
    }

    /// `new`와 같되 시작 전에 설정을 더 고칠 수 있다(예: 키가 있는 금고).
    async fn new_with(tabs: &[(&str, &str)], tweak: impl FnOnce(&mut Settings)) -> Rig {
        let (fb, link) = FakeBrowser::new();
        for (id, url) in tabs {
            fb.add_page(id, url, "title");
        }
        let data = std::env::temp_dir().join(format!("trcore-keep-{}-{}", std::process::id(), util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let mut s = Settings {
            data_dir: data, auto: false, grace_ms: 0, live_recent: 0, recent_hold_ms: 0, freeze_after_ms: 1_000, tick_ms: 600_000, dwell_revive_ms: 0,
            never_freeze: Vec::new(), ..Settings::default()
        };
        tweak(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let rig = Rig { fb, ctl };
        for (id, _) in tabs {
            let id = id.to_string();
            assert!(rig.until(|| rig.ctl.list_tabs().iter().any(|t| t.id == id && t.attached)).await, "tab {id} did not attach");
        }
        rig
    }

    fn inner(&self) -> Arc<Inner> {
        self.ctl.0.clone()
    }

    async fn until(&self, f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f()
    }

    /// `id`를 가장 오래 쉰 탭으로 만든다(다른 탭은 더 최근이다. 가장 최근 탭은 "활성"으로 보고 계획에서 빠진다).
    fn idle(&self, id: &str) {
        let mut st = self.ctl.0.st.lock().unwrap();
        for (n, t) in st.tabs.list().into_iter().enumerate() {
            let last = if t.id == id { 1 } else { 1_000_000_000 + n as u64 };
            st.tabs.get_mut(&t.id).unwrap().last_active = last;
        }
    }

    fn planned(&self) -> Vec<String> {
        let mut v = self.inner().plan_freezes().freeze;
        v.sort();
        v
    }

    fn never(&self) -> Vec<String> {
        self.ctl.prefs().never_freeze
    }
}

/// 켜면 주기 계획(예산·시간·바닥 경로를 모두 거친다)과 직접 동결(`freeze_now`)이 모두 그 탭을 건너뛰고, 끄면 다시 대상이 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_tab_is_left_out_of_the_plan_and_of_a_direct_freeze_until_it_is_turned_off() {
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    rig.idle("A");
    assert_eq!(rig.planned(), ["A"], "precondition: nothing but the keep switch keeps A awake");

    rig.ctl.set_tab_keep("A", true).await.expect("keep on");
    assert!(rig.planned().is_empty(), "the plan skips the kept tab");
    assert_eq!(rig.ctl.freeze_now("A").await, FreezeOutcome::Skipped(Skip::KeepTab));
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::KeepTab), "the agent's tab list can say why it is awake");
    assert_eq!(rig.ctl.kept_tabs(), ["A"]);

    rig.ctl.set_tab_keep("A", false).await.expect("keep off");
    assert_eq!(rig.planned(), ["A"], "turning it off makes the tab eligible again");
    assert_eq!(rig.ctl.skip_reason("A"), None);
    assert!(rig.ctl.kept_tabs().is_empty());
}

/// 사이트 쪽: 목록에 더하면 같은 사이트의 다른 탭도 계획에서 빠지고, 설정 화면이 읽는 `prefs()`에 항목이 나타난다. 끄면 항목이 사라지고 다시 대상이 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keeping_a_site_adds_it_to_the_settings_list_and_covers_every_tab_of_the_site() {
    let rig = Rig::new(&[("A", "https://www.shop.test/cart"), ("B", "https://news.test/"), ("C", "https://m.shop.test/"), ("D", "https://shop.test/"), ("E", "https://x.www.shop.test/")]).await;
    rig.idle("A");
    let before = rig.never();
    let view = rig.ctl.keep_view("A").expect("a web page");
    assert!(!view.tab && !view.site && view.entry == "www.shop.test", "{view:?}");

    let r = rig.ctl.set_site_keep("A", true).await.expect("site on");
    assert!(r.on && r.entries == ["www.shop.test"] && r.saved, "{r:?}");
    assert_eq!(rig.never().len(), before.len() + 1, "one entry was added to the list the settings page shows");
    assert!(rig.never().contains(&"www.shop.test".to_string()));
    // `www.`는 떼지 않는다: 이 호스트와 그 아래(`x.www.shop.test`)만 덮고, 맨 위 도메인(`shop.test`)이나 다른 하위 도메인으로 넓어지지 않는다
    assert!(rig.ctl.keep_view("A").unwrap().site && rig.ctl.keep_view("E").unwrap().site);
    assert!(!rig.ctl.keep_view("D").unwrap().site, "shop.test is not covered by a www.shop.test entry");
    assert!(!rig.ctl.keep_view("C").unwrap().site, "m.shop.test is a different subdomain of shop.test");
    assert!(!rig.ctl.keep_view("B").unwrap().site);
    assert_eq!(rig.ctl.freeze_now("A").await, FreezeOutcome::Skipped(Skip::NeverDomain));
    assert!(!rig.planned().contains(&"A".to_string()) && rig.planned().contains(&"D".to_string()) && rig.planned().contains(&"C".to_string()));

    // 이미 들어 있으면 또 더하지 않는다
    let again = rig.ctl.set_site_keep("E", true).await.unwrap();
    assert!(again.on && again.entries.is_empty());
    assert_eq!(rig.never().len(), before.len() + 1);

    // 맨 위 도메인에서 꺼도 사용자의 `www.` 항목은 빠지지 않는다(맨 위 도메인은 덮여 있지 않으니 꺼진 채 그대로다)
    let off = rig.ctl.set_site_keep("D", false).await.expect("site off at the apex");
    assert!(!off.on && off.entries.is_empty(), "{off:?}");
    assert!(rig.never().contains(&"www.shop.test".to_string()), "the www. entry stays");
    // 이 호스트에서 끄면 켰을 때 더한 항목만 빠진다
    let off = rig.ctl.set_site_keep("A", false).await.expect("site off");
    assert!(!off.on && off.entries == ["www.shop.test"] && off.saved, "{off:?}");
    assert_eq!(rig.never(), before, "the list is back to what it was");
    assert!(!rig.ctl.keep_view("A").unwrap().site);
    assert!(rig.planned().contains(&"A".to_string()));
}

/// 끌 때는 이 사이트를 켤 때 더했을 항목만 뺀다: 기본 목록의 `mail.google.com`은 메뉴에서 끌 수 있지만, 위 도메인 항목(`example.org`)이 덮는 하위 사이트는
/// 그 항목을 사용자가 따로 정한 규칙으로 보고 그대로 둔다(끈 뒤에도 덮여 있다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_a_site_off_removes_only_its_own_entry_and_never_a_broader_rule() {
    let rig = Rig::new(&[("A", "https://mail.google.com/mail/u/0"), ("B", "https://docs.example.org/"), ("C", "https://example.org/")]).await;
    let mut prefs = rig.ctl.prefs();
    prefs.never_freeze = vec!["mail.google.com".into(), "example.org".into(), "other.test".into()];
    rig.ctl.set_prefs(&prefs).unwrap();
    assert!(rig.ctl.keep_view("A").unwrap().site && rig.ctl.keep_view("B").unwrap().site);

    let off = rig.ctl.set_site_keep("A", false).await.unwrap();
    assert_eq!(off.entries, ["mail.google.com"]);
    assert!(!off.on);
    assert_eq!(rig.never(), ["example.org", "other.test"]);
    // docs.example.org를 덮는 것은 더 넓은 `example.org` 항목뿐이다: 건드리지 않고, 사이트는 계속 덮여 있다
    let off = rig.ctl.set_site_keep("B", false).await.unwrap();
    assert!(off.entries.is_empty() && off.on && off.saved, "{off:?}");
    assert_eq!(rig.never(), ["example.org", "other.test"]);
    assert!(rig.ctl.keep_view("B").unwrap().site);
    // 그 항목의 사이트 자체(example.org)에서 끄면 빠진다
    let off = rig.ctl.set_site_keep("C", false).await.unwrap();
    assert_eq!(off.entries, ["example.org"]);
    assert_eq!(rig.never(), ["other.test"]);
}

/// 설정을 고치는 모든 길은 한 줄로 서고 지금 값 위에 고친다: 여러 곳에서 동시에 목록을 고쳐도 서로의 변경을 잃지 않고, 한 필드만 고치는 쪽이 다른 필드를 낡은 값으로 되돌리지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_prefs_edits_do_not_lose_each_others_changes() {
    let rig = Rig::new(&[("A", "https://a.test/")]).await;
    let before = rig.never().len();
    let mut threads = Vec::new();
    for w in 0..8 {
        let ctl = rig.ctl.clone();
        threads.push(std::thread::spawn(move || {
            for i in 0..10 {
                let (_, saved) = ctl.update_prefs(|p| p.never_freeze.push(format!("w{w}-{i}.test")));
                assert!(saved.is_ok());
                // 다른 필드를 고치는 쪽(설정 화면의 메모리 저장)도 섞는다: 목록은 되돌리지 않는다
                if i % 3 == 0 {
                    assert!(ctl.update_prefs(|p| p.budget_mb = 500 + w as u64).1.is_ok());
                }
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let list = rig.never();
    assert_eq!(list.len(), before + 80, "every addition survived");
    for w in 0..8 {
        for i in 0..10 {
            assert!(list.contains(&format!("w{w}-{i}.test")), "w{w}-{i} was lost");
        }
    }
    // 메뉴의 사이트 켜기도 같은 줄을 지나므로, 설정 화면이 읽는 목록과 정책이 보는 목록이 같다
    rig.ctl.set_site_keep("A", true).await.unwrap();
    assert_eq!(rig.ctl.settings().never_freeze, rig.ctl.prefs().never_freeze);
    assert!(rig.never().contains(&"a.test".to_string()));
}

/// 설정 파일에 쓰지 못하면 켜졌다고 보이지 않는다: 변경을 되돌리고 실패를 돌려주며, 목록·정책·메뉴가 보는 상태가 모두 원래대로다. 쓸 수 있게 되면 다시 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_save_rolls_the_site_change_back_and_reports_the_failure() {
    let rig = Rig::new_with(&[("A", "https://save.test/x")], |s| s.vault = crate::vault::Vault::with_key(&[7; 32])).await;
    let file = rig.ctl.settings().data_dir.join(crate::settings::PREFS_FILE);
    // 설정 파일 자리에 폴더를 두어 쓰기를 막는다
    std::fs::create_dir(&file).unwrap();
    let before = rig.never();
    assert_eq!(rig.ctl.set_site_keep("A", true).await.map(|_| ()), Err(KeepError::SaveFailed));
    assert_eq!(rig.never(), before, "the list shows what is really saved");
    assert_eq!(rig.ctl.settings().never_freeze, before, "the freeze policy does not see the change either");
    assert!(!rig.ctl.keep_view("A").unwrap().site, "so the menu check mark stays off");
    assert_eq!(rig.ctl.skip_reason("A"), None);
    // 다른 필드도 되돌아간다: 설정 화면의 저장이 실패하면 메모리 값은 그대로다
    let prefs = rig.ctl.prefs();
    assert!(rig.ctl.update_prefs(|p| p.budget_mb = prefs.budget_mb + 100).1.is_err());
    assert_eq!(rig.ctl.prefs(), prefs);
    // 쓸 수 있게 되면 된다
    std::fs::remove_dir(&file).unwrap();
    let r = rig.ctl.set_site_keep("A", true).await.expect("saved now");
    assert!(r.on && r.saved);
    assert!(rig.ctl.keep_view("A").unwrap().site && rig.never().contains(&"save.test".to_string()));
}

/// 사본 화면의 "이 탭 재우지 않기" 단추: 누른 요청(`<복사본>/keep`)이 그 사본을 보고 있는 탭에 켜짐을 남기고 되살린다. 한 번 눌러 둘 다 된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_button_on_a_frozen_copy_keeps_the_tab_and_revives_it() {
    use crate::store::{Layers, Meta, PageText, Tile};
    let orig = "https://copy.test/page";
    let rig = Rig::new(&[("T1", &frozen_url::build(FETCH_BASE, "c9", orig))]).await;
    let meta = Meta {
        id: "c9".into(), target_id: "T1".into(), url: orig.into(), title: "t".into(), favicon: String::new(), ts: 0, scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800,
        dpr: 1.0, page_w: 1000, page_h: 500, full_h: 500, tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(),
        no_store: false, post: false, retired: None, hybrid: None, zoom: None,
    };
    rig.inner().store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![1, 2, 3])]).unwrap();
    rig.ctl.0.st.lock().unwrap().frozen.insert(
        "T1".into(),
        crate::controller::FrozenRt { copy: "c9".into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None },
    );

    assert_eq!(rig.ctl.site().respond(&format!("{FETCH_BASE}c9/keep")).status, 204);
    assert!(rig.until(|| rig.ctl.kept_tabs() == ["T1"]).await, "the press turned the switch on for the tab that shows the copy");
    assert!(rig.until(|| rig.fb.calls("Runtime.evaluate").iter().any(|r| r.params.to_string().contains(orig))).await, "and sent the tab back to its real address");
}

/// 요청한 탭을 모르는 단추 요청은 요청이 온 때 그 복사본을 보는 탭이 하나뿐이었을 때만 적용한다: 둘이 보고 있었으면 아무 탭에도 켜지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_button_press_with_two_holders_at_request_time_changes_nothing() {
    use crate::store::{Layers, Meta, PageText, Tile};
    let orig = "https://copy.test/page";
    let u = frozen_url::build(FETCH_BASE, "c9", orig);
    let rig = Rig::new(&[("T1", &u), ("T2", &u)]).await;
    let meta = Meta {
        id: "c9".into(), target_id: "T1".into(), url: orig.into(), title: "t".into(), favicon: String::new(), ts: 0, scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800,
        dpr: 1.0, page_w: 1000, page_h: 500, full_h: 500, tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(),
        no_store: false, post: false, retired: None, hybrid: None, zoom: None,
    };
    rig.inner().store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![1, 2, 3])]).unwrap();
    for id in ["T1", "T2"] {
        rig.ctl.0.st.lock().unwrap().frozen.insert(id.into(), crate::controller::FrozenRt { copy: "c9".into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None });
    }
    assert_eq!(rig.ctl.site().respond(&format!("{FETCH_BASE}c9/keep")).status, 204);
    // 요청이 처리되기 전에 한 탭이 사라져 지금은 하나뿐이어도, 요청이 온 때는 둘이었으니 아무 일도 없다
    rig.ctl.0.st.lock().unwrap().frozen.remove("T2");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(rig.ctl.kept_tabs().is_empty(), "ambiguous at request time: nothing was kept");
}

/// 켤 수 없는 탭: 웹 페이지가 아니면(설정·크롬 화면) 사유를 돌려주고 아무것도 바꾸지 않는다. 없는 탭도 같다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_that_cannot_be_frozen_cannot_be_kept_and_nothing_changes() {
    let rig = Rig::new(&[("S", "tabripple://settings/"), ("C", "chrome://version/"), ("A", "https://a.test/")]).await;
    assert_eq!(rig.ctl.keep_view("S"), None);
    assert_eq!(rig.ctl.keep_view("C"), None);
    assert_eq!(rig.ctl.keep_view("nope"), None);
    assert_eq!(rig.ctl.set_tab_keep("S", true).await, Err(KeepError::NotWeb));
    assert_eq!(rig.ctl.set_tab_keep("nope", true).await, Err(KeepError::NotWeb));
    assert_eq!(rig.ctl.set_site_keep("C", true).await.map(|_| ()), Err(KeepError::NotWeb));
    assert!(rig.ctl.kept_tabs().is_empty());
    let before = rig.never();
    assert_eq!(rig.never(), before);
}

/// 목록이 가득 차면 더하지 않고 알린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_list_refuses_to_grow_and_says_so() {
    let rig = Rig::new(&[("A", "https://a.test/")]).await;
    let mut prefs = rig.ctl.prefs();
    prefs.never_freeze = (0..crate::settings::MAX_NEVER_FREEZE).map(|i| format!("s{i}.test")).collect();
    rig.ctl.set_prefs(&prefs).unwrap();
    assert!(!rig.ctl.keep_view("A").unwrap().site_addable, "the menu can grey the item out instead of failing silently");
    assert_eq!(rig.ctl.set_site_keep("A", true).await.map(|_| ()), Err(KeepError::Full));
    assert_eq!(rig.never().len(), crate::settings::MAX_NEVER_FREEZE);
}

/// 동결 화면(자리표시)인 탭에 켜면 곧바로 되살린다: 한 번 눌러 "되살리고 앞으로 얼리지 않는다". 되살리라는 이동이 원래 주소로 나가고, 탭에는 켜짐이 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_keep_on_for_a_frozen_tab_revives_it_and_keeps_it_awake() {
    let orig = "https://frozen.test/page";
    let lazy = frozen_url::build_lazy(FETCH_BASE, "c0", orig, "title");
    let rig = Rig::new(&[("T1", &lazy)]).await;
    assert!(rig.ctl.is_frozen_url(&rig.ctl.0.st.lock().unwrap().tabs.get("T1").unwrap().url), "precondition: the tab shows a frozen screen");

    rig.ctl.set_tab_keep("T1", true).await.expect("keep on");
    let sent = |method: &str| rig.fb.calls(method).iter().any(|r| r.params.to_string().contains(orig));
    assert!(sent("Runtime.evaluate") || sent("Page.navigate"), "the revive sent the tab to its real address");
    assert_eq!(rig.ctl.kept_tabs(), ["T1"]);
    assert_eq!(rig.ctl.0.st.lock().unwrap().tabs.get("T1").map(|t| t.keep), Some(true));
}

/// 켜 둔 탭은 보관(자동 보관)에도 걸리지 않는다. 동결 화면이라도 되살리는 사이에는 닫지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_tab_is_not_an_archive_candidate_even_while_it_shows_a_frozen_screen() {
    let lazy = frozen_url::build_lazy(FETCH_BASE, "c0", "https://frozen.test/page", "title");
    let rig = Rig::new(&[("T1", &lazy)]).await;
    let victims = |rig: &Rig| {
        let st = rig.ctl.0.st.lock().unwrap();
        let never = rig.ctl.settings().never_freeze;
        crate::policy::archive_victims(&st.tabs.list(), true, 0, FETCH_BASE, &|t| rig.inner().exempt_skip(&st, t, &never).is_some())
    };
    assert_eq!(victims(&rig), ["T1"], "precondition");
    rig.ctl.0.st.lock().unwrap().tabs.get_mut("T1").unwrap().keep = true;
    assert!(victims(&rig).is_empty());
}

/// 재우지 않을 사이트의 동결된 형제 탭: 탭 주소는 앱 내부 동결 주소라서 사이트 목록에 걸리지 않던 것을, 원래 주소로 대어 버리기·자동 보관에서 모두 뺀다.
/// "이 사이트"를 켜도 다른 동결 탭을 되살리지는 않는다(놀랍지 않게): 되살리지 않은 채로 보호만 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frozen_sibling_of_a_kept_site_is_neither_discarded_nor_archived_and_stays_frozen() {
    let lazy_sib = frozen_url::build_lazy(FETCH_BASE, "c1", "https://sub.shop.test/p", "title");
    let lazy_other = frozen_url::build_lazy(FETCH_BASE, "c2", "https://other.test/p", "title");
    let rig = Rig::new(&[("A", "https://shop.test/live"), ("S", &lazy_sib), ("O", &lazy_other)]).await;
    for id in ["S", "O"] {
        let mut st = rig.ctl.0.st.lock().unwrap();
        st.discard_since.insert(id.into(), 0);
        let t = st.tabs.get_mut(id).unwrap();
        t.last_active = 0;
        t.visible = false;
    }
    let victims = |rig: &Rig| {
        let st = rig.ctl.0.st.lock().unwrap();
        let never = rig.ctl.settings().never_freeze;
        let mut v = crate::policy::archive_victims(&st.tabs.list(), true, 0, FETCH_BASE, &|t| rig.inner().exempt_skip(&st, t, &never).is_some());
        v.sort();
        v
    };
    assert_eq!(victims(&rig), ["O", "S"], "precondition: both frozen tabs are archive candidates");

    rig.ctl.set_site_keep("A", true).await.expect("site on");
    assert_eq!(victims(&rig), ["O"], "the sibling of the kept site is protected, the unrelated one is not");
    assert_eq!(rig.inner().claim_discard().as_deref(), Some("O"), "the renderer discard skips the sibling too");
    let still_frozen = rig.ctl.0.st.lock().unwrap().tabs.get("S").is_some_and(|t| frozen_url::is_frozen(FETCH_BASE, &t.url));
    assert!(still_frozen, "turning the site on does not revive its other frozen tabs");
}

/// 렌더러 버리기: 동결 화면이어도 켜 둔 탭은 버릴 탭으로 맡지 않는다(켜기 직전에 이미 동결 화면이던 탭이 되살아나기 전에 버려지지 않게). 끄면 다시 맡는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_tab_is_never_picked_for_discarding() {
    let lazy = frozen_url::build_lazy(FETCH_BASE, "c0", "https://frozen.test/page", "title");
    // 다음에 열릴 탭의 렌더러 살려 두기(`keep_next`)는 끈다: 하나뿐인 탭은 최근에 본 탭이라 그 기능이 버리지 않게 지킨다. 이 시험은 재우지 않기만 본다
    let rig = Rig::new_with(&[("T1", &lazy)], |s| s.keep_next_copies = 0).await;
    {
        let mut st = rig.ctl.0.st.lock().unwrap();
        st.discard_since.insert("T1".into(), 0);
        let t = st.tabs.get_mut("T1").unwrap();
        t.last_active = 0;
        t.visible = false;
        t.keep = true;
    }
    assert_eq!(rig.inner().claim_discard(), None, "the kept tab is not picked");
    {
        // 맡지 않은 탭은 "보이지 않은 지 얼마" 기록에서 빠진다: 다시 오래 보이지 않은 것으로 만든다
        let mut st = rig.ctl.0.st.lock().unwrap();
        st.tabs.get_mut("T1").unwrap().keep = false;
        st.discard_since.insert("T1".into(), 0);
    }
    assert_eq!(rig.inner().claim_discard().as_deref(), Some("T1"), "precondition: without the switch it is picked");
}

/// 세션: 켜 둔 탭은 저장되고(옛 파일은 꺼진 것으로 읽힌다), 켜 둔 탭은 보고 있지 않아도 진짜 주소로 다시 열린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_remembers_which_tabs_are_kept_and_reopens_them_as_real_pages() {
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    rig.ctl.set_tab_keep("A", true).await.unwrap();
    let saved = rig.inner().snapshot();
    let tabs: Vec<_> = saved.windows.iter().flat_map(|w| w.tabs.iter()).collect();
    let a = tabs.iter().find(|t| t.url.contains("a.test")).expect("A is saved");
    let b = tabs.iter().find(|t| t.url.contains("b.test")).expect("B is saved");
    assert!(a.keep && !b.keep);
    // 파일을 거쳐도 이어진다
    let json = serde_json::to_string(&saved).unwrap();
    let back: crate::session::SavedSession = serde_json::from_str(&json).unwrap();
    assert!(back.windows.iter().flat_map(|w| w.tabs.iter()).any(|t| t.url.contains("a.test") && t.keep));
    // 안 켠 탭은 칸 자체를 적지 않는다(옛 판과 같은 모양)
    assert_eq!(json.matches("\"keep\":true").count(), 1);
    assert!(!json.contains("\"keep\":false"));

    // 복원: 보고 있지 않은 탭은 복사본이 없으면 자리표시 화면으로 열리지만, 켜 둔 탭은 진짜 주소다
    let mut inactive = (*a).clone();
    inactive.active = false;
    inactive.copy = None;
    assert_eq!(crate::session::open_url(FETCH_BASE, &inactive, false), "https://a.test/x");
    inactive.keep = false;
    assert!(frozen_url::is_frozen(FETCH_BASE, &crate::session::open_url(FETCH_BASE, &inactive, false)));
}

/// 복원이 새로 만들지 않고 이미 열려 있는 탭과 짝지은 저장된 탭(크롬이 직접 복원했거나 주소를 줘서 시작한 탭)도 저장된 재우지 않기를 이어 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_tab_matched_to_an_already_open_tab_hands_over_its_keep_flag() {
    use crate::session::{SavedSession, SavedTab, SavedWindow};
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    let saved_tab = |url: &str, keep: bool| SavedTab { url: url.into(), title: "t".into(), keep, ..Default::default() };
    let saved = SavedSession { windows: vec![SavedWindow { tabs: vec![saved_tab("https://a.test/x", true), saved_tab("https://b.test/y", false)], ..Default::default() }] };
    rig.inner().restore_saved(&saved).await;
    assert_eq!(rig.ctl.kept_tabs(), ["A"], "the already open tab that matches the kept saved tab is kept, the other is not");
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::KeepTab));
    assert!(rig.fb.calls("Target.createTarget").is_empty(), "nothing was opened twice");
}

/// 같은 주소가 여럿 열려 있으면 탭 줄 자리 차례로 저장된 탭과 짝지어, 표시가 엇갈리지 않는다(열린 순서가 줄 순서와 달라도).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_urls_are_matched_in_strip_order_so_the_keep_flag_lands_on_the_right_tab() {
    use crate::session::{SavedSession, SavedTab, SavedWindow};
    let rig = Rig::new(&[("X1", "https://dup.test/x"), ("X2", "https://dup.test/x")]).await;
    {
        // 탭 표에는 X1이 먼저지만 줄에서는 X2가 앞이다
        let mut st = rig.ctl.0.st.lock().unwrap();
        st.tabs.get_mut("X1").unwrap().strip = Some(1);
        st.tabs.get_mut("X2").unwrap().strip = Some(0);
    }
    let saved_tab = |keep: bool| SavedTab { url: "https://dup.test/x".into(), title: "t".into(), keep, ..Default::default() };
    let saved = SavedSession { windows: vec![SavedWindow { tabs: vec![saved_tab(true), saved_tab(false)], ..Default::default() }] };
    rig.inner().restore_saved(&saved).await;
    assert_eq!(rig.ctl.kept_tabs(), ["X2"], "the first saved tab pairs with the first tab in the strip");
    assert!(rig.fb.calls("Target.createTarget").is_empty(), "nothing was opened twice");
}

/// 같은 주소가 두 창에 하나씩 열려 있으면 저장된 탭은 같은 차례의 창에 있는 탭과 짝이 된다.
#[test]
fn duplicate_urls_prefer_the_open_tab_of_the_same_window() {
    use crate::session::{SavedTab, SavedWindow};
    let t = |u: &str| SavedTab { url: u.into(), title: "t".into(), ..Default::default() };
    let w0 = SavedWindow { tabs: vec![t("https://a/"), t("https://b/")], ..Default::default() };
    let w1 = SavedWindow { tabs: vec![t("https://a/")], ..Default::default() };
    // 열린 탭: 창 0에는 b뿐이고, 창 1에 a가 둘이다
    let open = ["https://b/".to_string(), "https://a/".to_string(), "https://a/".to_string()];
    let pairs = crate::session::match_open_pairs(&[&w0, &w1], &open, &[0, 1, 1]);
    // 같은 창끼리 먼저: (0,1) b는 0번, (1,0) a는 창 1의 첫 a(1번). 짝을 못 찾은 (0,0) a는 남은 a(2번)와 짝이 된다
    assert_eq!(pairs, vec![((0, 0), 2), ((0, 1), 0), ((1, 0), 1)]);
    // 창 정보가 없으면 앞에서부터
    let pairs = crate::session::match_open_pairs(&[&w0, &w1], &open, &[]);
    assert_eq!(pairs, vec![((0, 0), 1), ((0, 1), 0), ((1, 0), 2)]);
}

/// 이미 열려 있는 탭이 동결 화면(복사본)이어도 저장된 탭이 "재우지 않기"였으면 켜면서 진짜 주소로 되살린다. 양식 전송(POST) 결과였던 저장된 탭은 켜기만 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_matched_open_tab_that_is_a_frozen_copy_is_revived_when_the_saved_tab_was_kept() {
    use crate::session::{SavedSession, SavedTab, SavedWindow};
    use crate::store::{Layers, Meta, PageText, Tile};
    for post in [false, true] {
        let orig = "https://copy.test/page";
        let rig = Rig::new(&[("T1", &frozen_url::build(FETCH_BASE, "c9", orig))]).await;
        let meta = Meta {
            id: "c9".into(), target_id: "T1".into(), url: orig.into(), title: "t".into(), favicon: String::new(), ts: 0, scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800,
            dpr: 1.0, page_w: 1000, page_h: 500, full_h: 500, tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(),
            no_store: false, post, retired: None, hybrid: None, zoom: None,
        };
        rig.inner().store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![1, 2, 3])]).unwrap();
        rig.ctl.0.st.lock().unwrap().frozen.insert("T1".into(), crate::controller::FrozenRt { copy: "c9".into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None });
        let saved_tab = SavedTab { url: orig.into(), title: "t".into(), keep: true, post, copy: Some("c9".into()), ..Default::default() };
        rig.inner().restore_saved(&SavedSession { windows: vec![SavedWindow { tabs: vec![saved_tab], ..Default::default() }] }).await;
        assert_eq!(rig.ctl.kept_tabs(), ["T1"], "post={post}");
        let revived = rig.until(|| rig.fb.calls("Runtime.evaluate").iter().any(|r| r.params.to_string().contains(orig))).await;
        assert_eq!(revived, !post, "the copy is sent back to its real address unless the saved tab was a form result (post={post})");
    }
}

/// 에이전트 작업공간 복원(`restore_tab`)도 저장된 재우지 않기를 이어 받는다. 켜지 않은 저장된 탭은 켜지지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_a_workspace_tab_restores_its_keep_flag() {
    use crate::session::SavedTab;
    let rig = Rig::new(&[("A", "about:blank"), ("B", "about:blank")]).await;
    let saved = |url: &str, keep: bool| SavedTab { url: url.into(), title: "t".into(), keep, ..Default::default() };
    rig.fb.set_hook(|r| {
        (r.method == "Page.getNavigationHistory").then(|| crate::fakebrowser::Reply::Ok(serde_json::json!({ "currentIndex": 0, "entries": [{ "id": 1, "url": "x", "title": "t" }] })))
    });
    assert!(rig.ctl.restore_tab("A", &saved("https://a.test/x", true)).await > 0);
    assert!(rig.ctl.restore_tab("B", &saved("https://b.test/y", false)).await > 0);
    assert_eq!(rig.ctl.kept_tabs(), ["A"]);
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::KeepTab));
    // 켜 둔 탭은 진짜 주소로 열린다
    assert!(rig.fb.calls("Page.navigate").iter().any(|r| r.params["url"] == "https://a.test/x"));
}

/// 옛 세션 파일에는 `keep` 칸이 없다: 꺼진 것으로 읽는다.
#[test]
fn a_saved_tab_without_the_keep_field_reads_as_off() {
    let t: crate::session::SavedTab = serde_json::from_str(r#"{"url":"https://a.com/","title":"t","copy":null,"active":false,"pinned":false,"scroll":null}"#).unwrap();
    assert!(!t.keep);
}

/// 틈: 교체 직전의 확인을 통과한 뒤 실행 문맥을 기다리는 사이에 사용자가 재우지 않기(탭 하나·사이트)를 켜면, 명령을 보내기 직전에 다시 보고 깔끔하게 그만둔다
/// (교체 명령은 나가지 않고, 이유는 켠 것이다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keep_turned_on_while_the_freeze_awaits_its_execution_context_stops_the_swap() {
    use crate::fakebrowser::Reply;
    for site in [false, true] {
        let rig = Rig::new(&[("A", "https://race.test/x"), ("B", "https://b.test/y")]).await;
        let inner = rig.inner();
        let me = inner.clone();
        // 실행 문맥을 만드는 첫 요청이 교체 직전 확인과 명령 사이의 틈이다: 거기서 켠다
        let done = std::sync::atomic::AtomicBool::new(false);
        rig.fb.set_hook(move |r| {
            if r.method == "Page.createIsolatedWorld" && !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let mut st = me.st.lock().unwrap();
                if site {
                    drop(st);
                    let mut s = me.settings.write().unwrap();
                    s.never_freeze.push("race.test".into());
                } else {
                    st.tabs.get_mut("A").unwrap().keep = true;
                }
                return Some(Reply::Ok(serde_json::json!({ "executionContextId": 7 })));
            }
            None
        });
        let session = inner.session_of("A").unwrap();
        let to = format!("{FETCH_BASE}zz/view");
        let r = inner.replace_with("A", &session, "https://race.test/x", &to, 0, inner.media_asks("A"), false, false).await;
        let want = if site { Skip::NeverDomain } else { Skip::KeepTab };
        assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(sk))) if sk == want), "site={site}: {r:?}");
        assert!(rig.fb.calls("Runtime.evaluate").iter().all(|c| !c.params.to_string().contains("zz/view")), "no swap command was sent (site={site})");
    }
}

/// 자동 보관은 닫기 직전마다 다시 본다: 첫 탭을 닫는 사이 사용자가 다음 탭에 재우지 않기를 켜면(또는 그 탭으로 와서 보면) 그 탭은 닫지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_archive_rechecks_each_tab_right_before_closing_it() {
    use crate::fakebrowser::Reply;
    let l1 = frozen_url::build_lazy(FETCH_BASE, "c1", "https://one.test/p", "one");
    let l2 = frozen_url::build_lazy(FETCH_BASE, "c2", "https://two.test/p", "two");
    let l3 = frozen_url::build_lazy(FETCH_BASE, "c3", "https://three.test/p", "three");
    let rig = Rig::new(&[("T1", &l1), ("T2", &l2), ("T3", &l3)]).await;
    {
        let mut s = rig.ctl.settings();
        s.auto_archive = true;
        s.max_tabs = 0;
        rig.ctl.set_settings(s);
        let mut st = rig.ctl.0.st.lock().unwrap();
        for (n, id) in ["T1", "T2", "T3"].iter().enumerate() {
            let t = st.tabs.get_mut(id).unwrap();
            t.visible = false;
            t.last_active = 10 + n as u64;
        }
    }
    // T1을 닫는 순간 사용자가 T2에 재우지 않기를 켜고 T3으로 와서 본다
    let me = rig.inner();
    rig.fb.set_hook(move |r| {
        if r.method == "Target.closeTarget" && r.params["targetId"] == "T1" {
            let mut st = me.st.lock().unwrap();
            st.tabs.get_mut("T2").unwrap().keep = true;
            st.tabs.get_mut("T3").unwrap().visible = true;
            return Some(Reply::Ok(serde_json::json!({ "success": true })));
        }
        None
    });
    let done = rig.inner().archive_pass().await;
    assert_eq!(done, ["T1"], "only the tab that was still archivable was closed");
    let closed: Vec<String> = rig.fb.calls("Target.closeTarget").iter().map(|c| c.params["targetId"].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(closed, ["T1"], "the tab kept awake and the tab being viewed were not closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_tab_reopens_at_its_current_entry_with_back_forward_and_post_protection() {
    use crate::fakebrowser::Reply;
    use serde_json::{Value, json};
    const A: &str = "https://archive.test/receipt";
    const B: &str = "https://archive.test/current";
    const C: &str = "https://archive.test/next";
    let frozen = frozen_url::build_lazy(FETCH_BASE, "f1", B, "current");
    let rig = Rig::new_with(&[("old", &frozen)], |s| {
        s.auto_archive = true;
        s.max_tabs = 0;
        s.vault = crate::vault::Vault::ephemeral();
    }).await;
    rig.ctl.0.st.lock().unwrap().tabs.get_mut("old").unwrap().last_active = 1;
    let old_history = json!({ "currentIndex": 1, "entries": [
        { "url": A, "title": "receipt", "transitionType": "form_submit" },
        { "url": frozen, "title": "current" },
        { "url": C, "title": "next" }
    ] });
    let reopened = Arc::new(std::sync::Mutex::new((Vec::<Value>::new(), 0usize)));
    let (fb, state) = (rig.fb.clone(), reopened.clone());
    rig.fb.set_hook(move |r| {
        let mut nav = state.lock().unwrap();
        match r.method.as_str() {
            "Page.getNavigationHistory" if r.session.as_deref().and_then(|s| fb.target_of(s)).as_deref() == Some("old") => Some(Reply::Ok(old_history.clone())),
            "Target.createTarget" => {
                fb.created("restored", r.params["url"].as_str().unwrap(), "");
                Some(Reply::Ok(json!({ "targetId": "restored" })))
            }
            "Page.navigate" => {
                let index = nav.0.len();
                nav.0.push(json!({ "id": index, "url": r.params["url"] }));
                nav.1 = index;
                Some(Reply::Ok(json!({})))
            }
            "Page.getNavigationHistory" => Some(Reply::Ok(json!({ "currentIndex": nav.1, "entries": nav.0 }))),
            "Page.navigateToHistoryEntry" => {
                nav.1 = r.params["entryId"].as_u64().unwrap() as usize;
                Some(Reply::Ok(json!({})))
            }
            _ => None,
        }
    });
    assert_eq!(rig.inner().archive_pass().await, ["old"]);
    let s = rig.ctl.settings();
    let entry = crate::archive::load(&s.vault, &s.data_dir.join("archive.json")).pop().unwrap();
    assert_eq!(rig.ctl.open_archived(&entry).await.unwrap(), "restored");
    let (entries, current) = &*reopened.lock().unwrap();
    assert_eq!((*current, entries.len()), (1, 3));
    assert_eq!(entries[1]["url"], B);
    let read = |i: usize| frozen_url::parse(FETCH_BASE, entries[i]["url"].as_str().unwrap()).unwrap();
    let back = read(0);
    assert!(back.lazy && back.post && back.orig.as_deref() == Some(A) && back.title.as_deref() == Some("receipt"));
    let forward = read(2);
    assert!(forward.lazy && !forward.post && forward.orig.as_deref() == Some(C) && forward.title.as_deref() == Some("next"));
}

/// 앞의 탭을 닫는 사이 자동 보관이 꺼졌거나 열린 탭 수가 상한 아래로 내려오면 남은 대상은 닫지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_archive_stops_when_it_is_no_longer_needed() {
    use crate::fakebrowser::Reply;
    for turn_off in [true, false] {
        let l1 = frozen_url::build_lazy(FETCH_BASE, "c1", "https://one.test/p", "one");
        let l2 = frozen_url::build_lazy(FETCH_BASE, "c2", "https://two.test/p", "two");
        let l3 = frozen_url::build_lazy(FETCH_BASE, "c3", "https://three.test/p", "three");
        let rig = Rig::new(&[("T1", &l1), ("T2", &l2), ("T3", &l3)]).await;
        {
            let mut s = rig.ctl.settings();
            s.auto_archive = true;
            s.max_tabs = 1;
            rig.ctl.set_settings(s);
            let mut st = rig.ctl.0.st.lock().unwrap();
            for (n, id) in ["T1", "T2", "T3"].iter().enumerate() {
                let t = st.tabs.get_mut(id).unwrap();
                t.visible = false;
                t.last_active = 10 + n as u64;
            }
        }
        // T1을 닫는 순간: 자동 보관을 끄거나, 사용자가 T3을 닫아 상한(1) 아래가 된다
        let me = rig.inner();
        rig.fb.set_hook(move |r| {
            if r.method == "Target.closeTarget" && r.params["targetId"] == "T1" {
                if turn_off {
                    let mut s = me.settings();
                    s.auto_archive = false;
                    *me.settings.write().unwrap() = s;
                } else {
                    me.st.lock().unwrap().tabs.remove("T3");
                }
                return Some(Reply::Ok(serde_json::json!({ "success": true })));
            }
            None
        });
        let done = rig.inner().archive_pass().await;
        assert_eq!(done, ["T1"], "turn_off={turn_off}");
        let closed: Vec<String> = rig.fb.calls("Target.closeTarget").iter().map(|c| c.params["targetId"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(closed, ["T1"], "no more tabs were closed once archiving was not needed (turn_off={turn_off})");
    }
}

/// 자동 보관은 세션에 적히는 사용자 탭만 세고 고른다: 에이전트 작업공간의 탭과 시크릿 탭은 상한을 채우지도, 보관 목록에 들어가지도 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_archive_counts_and_takes_only_tabs_the_session_keeps() {
    let l1 = frozen_url::build_lazy(FETCH_BASE, "c1", "https://one.test/p", "one");
    let l2 = frozen_url::build_lazy(FETCH_BASE, "c2", "https://two.test/p", "two");
    let la = frozen_url::build_lazy(FETCH_BASE, "ca", "https://agent.test/p", "agent");
    let rig = Rig::new(&[("T1", &l1), ("T2", &l2), ("A", &la), ("P", "https://private.test/")]).await;
    {
        let mut s = rig.ctl.settings();
        s.auto_archive = true;
        s.max_tabs = 1;
        rig.ctl.set_settings(s);
        let mut st = rig.ctl.0.st.lock().unwrap();
        // 가장 오래 쉰 것은 에이전트 탭이다
        for (n, id) in ["A", "T1", "T2", "P"].iter().enumerate() {
            let t = st.tabs.get_mut(id).unwrap();
            t.visible = false;
            t.last_active = 10 + n as u64;
        }
        st.no_session.insert("A".into());
        st.private.insert("P".into());
    }
    let done = rig.inner().archive_pass().await;
    assert_eq!(done, ["T1"], "two user tabs over a limit of one: only the older user tab is archived");
    assert!(rig.inner().archive.lock().unwrap().all().iter().all(|e| !e.url.contains("agent.test")), "the agent page is not in the archive");
}

/// 키가 없던 실행에서 바꾼 설정(기본값에서 시작한 변경)은 키를 받아 저장된 설정을 되살릴 때 그 위에 다시 얹힌다: 되살린 설정을 덮어쓰지도, 변경이 사라지지도 않고, 합친 값이 디스크에도 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prefs_edited_without_the_key_are_laid_over_the_recovered_prefs() {
    use crate::settings::UserPrefs;
    use crate::vault::{KeyBytes, KeyError, KeyProvider, Vault};
    struct Fixed;
    impl KeyProvider for Fixed {
        fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
            Ok(crate::vault::key_from(&[7; crate::vault::KEY_LEN]))
        }
    }
    let data = std::env::temp_dir().join(format!("trcore-keep-prefs-{}-{}", std::process::id(), util::new_id()));
    std::fs::create_dir_all(&data).unwrap();
    // 지난 실행이 저장해 둔 설정
    let disk_key = Vault::with_key(&[7; crate::vault::KEY_LEN]);
    let saved = UserPrefs { never_freeze: vec!["saved.test".into()], budget_mb: 1234, ..UserPrefs::default() };
    assert!(saved.save(&disk_key, &data).unwrap());
    let vault = Vault::memory_only();
    let (d, v) = (data.clone(), vault.clone());
    let rig = Rig::new_with(&[("A", "https://mine.test/x")], move |s| {
        s.data_dir = d;
        s.vault = v;
    })
    .await;
    // 키가 없는 동안 이 사이트를 더한다(이번 실행 동안만 적용된다)
    let r = rig.ctl.set_site_keep("A", true).await.expect("applied for this run");
    assert!(r.on && !r.saved, "{r:?}");
    assert_eq!(rig.never(), ["mine.test"]);
    // 키를 받아 되살린다
    assert!(vault.retry_held(&Fixed));
    rig.ctl.vault_unlocked().await;
    let after = rig.ctl.prefs();
    assert_eq!(after.never_freeze, ["saved.test", "mine.test"], "the saved list and the edit made without the key both stand");
    assert_eq!(after.budget_mb, 1234, "a field nobody edited takes the saved value");
    assert_eq!(UserPrefs::load(&disk_key, &data), Some(after), "and the merged settings are on disk");
    let _ = std::fs::remove_dir_all(data);
}

/// 방문 기록 동기화가 켜져 있으면, 에이전트가 쓰는 탭은 브라우저에 표시되어(어느 창의 탭이든) 그 탭의 방문이 사용자의 기록으로 올라가지 않는다.
/// 쓸 때마다 알리지 않고, 꺼져 있으면 알리지 않으며, 모르는 탭은 알리지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tab_the_agent_drives_is_marked_in_the_browser_only_while_history_is_synced() {
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    let marks = |rig: &Rig| rig.fb.calls("TabRippleSync.markAgentTab");
    rig.ctl.mark_busy("A", 5_000);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(marks(&rig).is_empty(), "history sync is off: the browser is not told");
    rig.ctl.set_agent_tab_marks(true);
    rig.ctl.mark_busy("A", 5_000);
    assert!(rig.until(|| marks(&rig).len() == 1).await, "the first use of a tab marks it at once");
    let sent = &marks(&rig)[0].params;
    assert_eq!((sent["targetId"].as_str(), sent["ttlMs"].as_u64()), (Some("A"), Some(60_000)));
    for _ in 0..5 { rig.ctl.mark_busy("A", 5_000); }
    rig.ctl.mark_busy("NO-SUCH-TAB", 5_000);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(marks(&rig).len(), 1, "a tab in use is renewed every few seconds, not on every use; an unknown tab is not marked");
    rig.ctl.mark_busy("B", 5_000);
    assert!(rig.until(|| marks(&rig).len() == 2).await && marks(&rig)[1].params["targetId"] == "B", "every tab the agent uses, in any window");
    rig.ctl.set_agent_tab_marks(false);
    rig.ctl.mark_busy("A", 5_000);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(marks(&rig).len(), 2, "turned off again: nothing more is sent");
}
