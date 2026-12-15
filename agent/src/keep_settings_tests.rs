//! "이 사이트 재우지 않기"(탭 메뉴·오른쪽 클릭 메뉴)로 더한 사이트가 설정 화면의 "재우지 않을 사이트"에 그대로 나타나고, 거기서도 지울 수 있는지.
//! 가짜 브라우저 위의 컨트롤러와 진짜 설정 화면 응답기(`SettingsSite`)를 쓴다.
use crate::agent::Agent;
use crate::settings_page::{BASE, Request, SettingsSite};
use crate::settings_strings as t;
use std::sync::Arc;
use tabripple_core::fakebrowser::FakeBrowser;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::settings::Settings;
use tabripple_core::{Controller, util};

async fn world() -> (Controller, Arc<SettingsSite>, std::path::PathBuf) {
    let (fb, link) = FakeBrowser::new();
    fb.add_page("A", "https://www.shop.test/cart", "cart");
    let data = std::env::temp_dir().join(format!("trag-keep-{}-{}", std::process::id(), util::new_id()));
    std::fs::create_dir_all(&data).unwrap();
    let s = Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, ..Settings::default() };
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
    let agent = Agent::new(ctl.clone(), &data);
    (ctl, SettingsSite::new(BASE, agent), data)
}

fn page(site: &SettingsSite) -> String {
    String::from_utf8(site.respond(&Request { method: "GET", url: BASE, body: &[] }).body).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_site_kept_from_a_tab_appears_in_the_settings_list_and_leaves_it_when_switched_off() {
    let (ctl, site, data) = world().await;
    let start = std::time::Instant::now();
    while !ctl.list_tabs().iter().any(|t| t.id == "A" && t.attached) && start.elapsed().as_secs() < 5 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!page(&site).contains(">www.shop.test<"), "precondition: not in the list yet");

    let r = ctl.set_site_keep("A", true).await.expect("keep the site");
    assert_eq!(r.entries, ["www.shop.test"]);
    let html = page(&site);
    assert!(html.contains(">www.shop.test<"), "the entry is in the list the settings page draws");
    assert!(html.contains("name=\"d\" value=\"www.shop.test\""), "and it has the remove form the page already has for list entries");

    ctl.set_site_keep("A", false).await.expect("switch it off");
    assert!(!page(&site).contains(">www.shop.test<"), "removed from the list again");
    let _ = std::fs::remove_dir_all(data);
}

/// 설정 화면 목록의 한도와 "이 사이트 재우지 않기"의 한도는 같은 값이다. 안내 글(`NEVER_TIP`)이 메뉴 이름을 그대로 가리킨다.
#[test]
fn the_list_cap_and_the_menu_names_agree_everywhere() {
    assert_eq!(tabripple_core::settings::MAX_NEVER_FREEZE, 200);
    assert!(t::NEVER_TIP.contains(t::KEEP_SITE));
    assert_eq!(t::KEEP_TAB, tabripple_core::frozen_page::KEEP_CHIP, "the button on the copy page is named like the menu item");
}
