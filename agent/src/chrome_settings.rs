//! 크롬 설정 화면(`chrome://settings`) 안의 탭리플 설정 칸과, 그 칸이 앱과 주고받는 길.
//!
//! 사용자는 ⌘,로 크롬 설정을 연다. 탭리플 설정은 따로 떨어진 화면이 아니라 그 화면의 한 칸으로 그려진다.
//! - 왼쪽 메뉴: 크롬의 "성능" 바로 아래에 "탭리플". 누르면 크롬의 다른 항목처럼 그 자리(같은 탭의 본문)에 탭리플 설정이 보이고 메뉴 항목이 선택된 모양이 된다.
//!   창이 좁아 메뉴가 서랍으로 들어가도(같은 메뉴가 하나 더 만들어진다) 그 메뉴에도 더한다.
//! - 주소: `chrome://settings/?tabripple`(칸 하나로 바로 가려면 `?tabripple=memory`처럼 그 칸의 id: `never`·`live`·`memory`·`ai`·`clients`·`security`·`wipe`,
//!   그리고 앱이 더하는 `sync`(기기 간 동기화). 칸의 id는 `tabripple-<id>`라는 요소 id로 그려져 어떤 칸이든 그 주소로 옮겨진다. 툴바 프로필 단추 메뉴의 "기기 간 동기화"가 `?tabripple=sync`를 연다).
//!   크롬 설정 화면의 라우터(크로미움 155~156 `Router`)는 모르는 경로(`/tabripple`)를 처음 불러올 때 `/`로 바꿔 버리지만(`initializeRouteFromUrl`),
//!   아는 경로의 조회 문자열은 그대로 두고 뒤로/앞으로 가기(`popstate`)에도 경로로 화면을 고르고 조회 문자열은 넘긴다. 그래서 첫 화면 경로(`/`)에
//!   크롬이 쓰지 않는 조회 이름(`tabripple`)을 붙인다: 새로 고침·직접 입력·뒤로/앞으로 가기·세션 복원에서 그대로 남고, 크롬의 다른 항목을 누르면
//!   크롬이 새 주소를 만들며 저절로 빠진다. 메뉴를 누르면 이 주소를 `pushState`로 넣고 `popstate`를 보내 크롬의 라우터가 직접 읽게 한다
//!   (라우터가 메뉴 선택을 풀고, 검색 칸을 비우고, 서랍을 닫는다). 이때 기록 상태는 크롬처럼 직전 경로다(`navigateToPreviousRoute`가 경로로 읽는다).
//! - 성능 화면의 "메모리" 칸: 크롬의 메모리 절약 모드 스위치와 그 강도 선택을 감추고, 그 자리에 탭리플이 탭 메모리를 관리한다는 안내 줄을 둔다
//!   (누르면 탭리플 칸의 메모리로 간다). "일반" 칸의 "항상 활성 상태로 유지할 사이트" 목록(크롬 메모리 절약 모드의 예외) 앞에는
//!   탭리플의 "재우지 않을 사이트"로 가는 줄을 두고, 그 목록이 비어 있으면 감춘다: 메모리 절약 모드가 꺼져 있으면 그 목록은 아무 일도 하지 않는데 탭리플은 그 목록을 읽지 않으므로,
//!   두면 사용자가 거기 넣은 사이트가 재워지지 않을 것으로 잘못 안다(앱은 그 목록의 사이트를 프로필이 열릴 때 한 번 탭리플 목록으로 옮긴다, `app/src/memsave.rs`).
//!   옮기지 못하고 남은 규칙이나 관리자 정책의 항목이 있으면 목록은 그대로 보인다(감추면 아직 뜻이 있는 것이 사라진다).
//!   두 기능이 같은 탭을 따로 버리거나 재우지 않게 앱은 크롬의 메모리 절약 모드를 시작할 때마다 끈다(`app/src/memsave.rs`).
//!   스위치가 켜져 있는 것으로 보이면(끄지 못했다) 아무것도 감추지 않고 안내 줄도 두지 않는다: 화면은 실제 상태와 같아야 한다. 찾는 구조가 없어도 감추지 않는다.
//! - 보안 화면의 세이프 브라우징(`script_with(false)`, 이 실행에 구글 API 키가 없을 때만): 크로미움 156 `settings-security-page`의 `#safeBrowsingRadioGroup` 위에
//!   키가 없어 보호가 동작하지 않는다는 안내 줄(누르면 탭리플 칸의 `security`)을 두고, "향상된 보호"(`#safeBrowsingEnhanced`)와 "표준 보호"(`#safeBrowsingStandard`)를
//!   누를 수 없게 한다. "보호 안함"(`#safeBrowsingDisabled`)은 그대로 둔다. 세 단추가 모두 있어야 손댄다.
//!   묶음 보안 설정(`BundledSecuritySettings`)이 켜져 크로미움 156이 `settings-security-page-v2`를 그리면 `#safeBrowsingRow` 위에 같은 안내 줄을 두고
//!   그 줄의 `#safeBrowsingRadioGroup` 안 "표준 보호"(`#standardProtectionButton`)와 "향상된 보호"(`#enhancedProtectionButton`)를 막는다. 줄의 켜고 끄는 스위치(보호 안함)는 그대로 둔다.
//!
//! 어떻게 심나: 컨트롤러가 모든 탭에 붙어 있으므로(CDP) `Page.addScriptToEvaluateOnNewDocument`로 격리 세계(`js::WORLD`)에 심는다(`Settings::page_scripts`).
//! 크롬 확장은 `chrome://` 화면에 스크립트를 넣을 수 없어(`--extensions-on-chrome-urls`는 모든 확장에 그 길을 여는 위험한 스위치다) 이 길을 쓴다.
//! - 새 문서마다 처음부터 돌므로 새로 고침, 다른 탭에서 설정 화면으로 이동, 붙을 때 이미 열려 있던 설정 화면(`runImmediately`)에서도 생긴다.
//! - 다른 주소의 문서와 iframe에서는 첫 줄에서 끝난다(모든 탭에 심기기 때문이다).
//! - 격리 세계는 DOM만 페이지와 같이 쓴다: 크롬 설정 화면의 스크립트는 이 스크립트의 값을 보지도 바꾸지도 못하고, 이 스크립트도 페이지의 JS 값에 손대지 않는다.
//!   크롬의 요소(`settings-section`, `settings-toggle-button`, `cr-button`, `cr-input`, `cr-textarea`, `cr-dialog`)는 만들어 넣으면 페이지 쪽에서
//!   정의대로 자라므로 그대로 쓴다. 값은 속성(`checked`, `label`, …)으로 주고 받는다(요소의 JS 속성은 세계마다 따로라 보이지 않는다).
//!   크롬 화면은 Trusted Types를 요구해 `innerHTML`은 막힌다: `createElement`·`textContent`만 쓴다.
//! - 크롬 설정 화면은 섀도 DOM 여러 겹으로 그려지고 화면을 고를 때 늦게 그려진다. 지나는 섀도 루트마다 변화 감시(`MutationObserver`)를 걸어 그려지는 즉시 넣는다.
//!   요소가 정의되며 섀도 루트가 생기는 순간은 변화로 잡히지 않으므로 처음 10초는 0.1초마다, 그 뒤로는 화면이 보이는 동안 2초마다 한 번 더 본다.
//! - 크롬 설정 검색: 크롬은 자기 화면들만 찾으므로 이 칸은 스스로 같은 방식(글자 강조 `search-highlight-hit`)으로 찾아, 맞는 칸만 크롬의 결과 아래에 보인다.
//!   맞는 것이 이 칸에만 있으면 크롬의 "검색 결과 없음"을 감춘다.
//!
//! 앱과 주고받는 길: 바인딩 `BINDING`(`Runtime.addBinding`, 격리 세계에만 놓인다: 페이지의 스크립트에는 없다)으로 요청을 보내고, 컨트롤러가 그 문맥에서
//! `REPLY` 함수를 불러 답한다. 받는 쪽(`serve`)은 스크립트가 무엇이라 말하든 믿지 않고 브라우저 쪽에서 확인한다(`verify`):
//! 부른 세션이 탭(최상위 문서)의 세션이고, 그 탭의 주 프레임 주소가 `chrome://settings`이고, 부른 실행 문맥이 그 주 프레임의 격리 세계와 같아야 한다.
//! 바꾸는 요청은 그 프레임에 사용자의 활성화(방금 누르거나 친 것, `navigator.userActivation.isActive`)가 있어야 받는다. 에이전트는 크롬 설정 화면에
//! 가지도 보지도 못하고(`urlcheck::is_settings_url`, 잠금을 기다린 동작도 보내기 직전에 다시 본다), 에이전트의 입력·평가가 만든 활성화도 사용자의 것으로
//! 치지 않는다: 에이전트가 그 탭에서 동작하는 중이거나 끝난 지 `AGENT_GRACE`가 지나지 않았으면 바꾸는 요청을 받지 않는다(`Controller::agent_acting`).
//! 바꾸는 일 자체는 설정 화면의 양식 전송과 같은 길(`SettingsSite::chrome_act` → `apply`)이라 값 검사, 설정 잠금(키체인 기록), 다른 변경과의 순서가 그대로다.
//! 켜고 끄기·고르기·목록 저장은 바꾼 칸만 보낸다(`only`): 양식의 나머지 칸은 저장된 값 그대로라 다른 창에서 바꾼 값을 이 창의 낡은 값으로 되돌리지 않는다.
use crate::settings_page::SettingsSite;
use crate::settings_strings as t;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tabripple_core::Controller;

/// 왼쪽 메뉴에 더하는 항목의 id(메뉴 섀도 루트 안).
pub const MENU_ID: &str = "tabrippleSettingsLink";
/// 성능 화면의 메모리 칸에 더하는 안내 줄의 id(메모리 화면 섀도 루트 안).
pub const CARD_ID: &str = "tabrippleMemoryCard";
/// 성능 화면의 "일반" 칸에서 크롬의 예외 목록 자리에 더하는 줄의 id(성능 화면 섀도 루트 안).
pub const KEEP_ID: &str = "tabrippleKeepCard";
/// 보안 화면의 세이프 브라우징 무리 위에 더하는 안내 줄의 id(`settings-security-page` 섀도 루트 안, 세이프 브라우징 키가 없는 실행에서만).
pub const SB_CARD_ID: &str = "tabrippleSafeBrowsingCard";
/// 본문에 더하는 탭리플 칸의 id(`settings-main` 섀도 루트 안).
pub const SECTION_ID: &str = "tabrippleSection";
/// 크롬의 메모리 절약 모드 설정 이름(로컬 상태, 크로미움 156 `performance_manager::user_tuning::prefs::kMemorySaverModeState`).
pub const MEMORY_SAVER_PREF: &str = "performance_tuning.high_efficiency_mode.state";
/// 크롬의 "항상 활성 상태로 유지할 사이트"(메모리 절약 모드의 예외) 목록. 프로필 설정이고 값은 `{ 규칙: 더한 때 }` 사전이다
/// (크로미움 155~156 `kTabDiscardingExceptionsWithTime`, 크롬 설정 화면의 `TAB_DISCARD_EXCEPTIONS_PREF`와 같은 이름).
pub const KEEP_ACTIVE_PREF: &str = "performance_tuning.tab_discarding.exceptions_with_time";
/// 탭리플 칸을 가리키는 조회 이름(`chrome://settings/?tabripple`).
pub const PARAM: &str = "tabripple";
/// 탭리플 칸 안의 칸들의 id(`?tabripple=<id>`, 그리는 차례). 예전 설정 화면의 칸 앵커(`#memory` 등)와 같다. `wipe`는 지우기 확인 창을 띄운다.
pub const CARD_IDS: [&str; 7] = ["never", "live", "memory", "ai", "clients", "security", "wipe"];
/// 지우기 칸으로 옮기기만 하는 주소의 값(`?tabripple=wipe-card`): `?tabripple=wipe`는 확인 창을 띄운다. 예전 화면의 `#wipe` 앵커가 쓴다.
pub const WIPE_CARD: &str = "wipe-card";
/// 스크립트가 앱을 부르는 바인딩 이름(격리 세계에만 있다). `Settings::page_bindings`로 놓는다.
pub const BINDING: &str = "__trSettings";
/// 앱이 답을 넘기는 격리 세계의 함수 이름.
const REPLY: &str = "__trSettingsReply";
/// 요청 하나의 최대 크기(설정 화면의 양식 본문 상한과 같은 크기에 여유를 둔다).
const MAX_PAYLOAD: usize = 128 * 1024;

/// 탭리플 칸의 주소. `sub`는 칸 하나(`memory` 등)나 지우기 확인(`wipe`).
pub fn section_url(sub: Option<&str>) -> String {
    match sub {
        Some(s) => format!("chrome://settings/?{PARAM}={s}"),
        None => format!("chrome://settings/?{PARAM}"),
    }
}

/// 안내 줄이 여는 곳: 탭리플 칸의 메모리.
pub fn memory_url() -> String {
    section_url(Some("memory"))
}

// 소문자로 둔다: 배포용 번들 검사(app/build.sh 5단계)는 실행 파일 안의 `TABRIPPLE_[A-Z0-9_]+`를 시험 환경 변수 이름으로 보고 빌드를 멈춘다
const CONFIG_SLOT: &str = "__tabripple_config__";

const SCRIPT: &str = r#"(() => {
  if (location.origin !== 'chrome://settings' || window !== top) return;
  const KEY = Symbol.for('tabripple.chromeSettings');
  if (globalThis[KEY]) return;
  globalThis[KEY] = true;
  const C = __tabripple_config__;
  const NS = 'http://www.w3.org/2000/svg';
  const STYLE_ID = 'tabrippleStyle';
  const HID = 'tr-hid';
  const TAB_ICON = 'M21 3H3c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h18c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zm0 16H3V5h10v4h8v10z';
  const NEXT_ICON = 'M10 6 8.59 7.41 13.17 12l-4.58 4.59L10 18l6-6z';
  const MENU_CSS = '.tr-wrap{display:contents}'
    + '.cr-nav-menu-item .tr-icon{flex-shrink:0;width:20px;height:20px;margin-inline-end:20px;fill:var(--iron-icon-fill-color,currentColor);pointer-events:none}'
    + ':host-context([settings-refresh-2026]) .cr-nav-menu-item .tr-icon{margin-inline-end:16px}'
    + ':host-context([settings-refresh-2026]) .cr-nav-menu-item:not([selected]) .tr-icon{fill:var(--cr-nav-menu-item-icon-color,currentColor)}';
  const LINK_CSS = '[' + HID + ']{display:none!important}'
    + 'a.tr-card[href]{display:flex;align-items:center;gap:20px;box-sizing:border-box;min-height:var(--cr-section-min-height,48px);'
    + 'padding:12px var(--cr-section-padding,20px);color:var(--cr-primary-text-color);text-decoration:none;cursor:pointer}'
    + '.tr-card:hover{background-color:var(--cr-hover-background-color)}'
    + '.tr-card:focus-visible{outline:2px solid var(--cr-focus-outline-color);outline-offset:-2px}'
    + '.tr-text{flex:1;min-width:0}'
    + '.tr-sub{color:var(--cr-secondary-text-color);font-weight:400;margin-top:4px}'
    + '.tr-open{flex-shrink:0;width:20px;height:20px;fill:var(--cr-secondary-text-color,currentColor)}';
  const MD_SELECT = '.md-select{--md-arrow-width:7px;--md-select-bg-color:transparent;--md-select-option-bg-color:white;--md-select-side-padding:10px;--md-select-text-color:inherit;-webkit-appearance:none;'
    + 'background:url(//resources/images/arrow_down.svg) calc(100% - var(--md-select-side-padding)) center no-repeat;background-color:var(--md-select-bg-color);background-size:var(--md-arrow-width);'
    + 'border:solid 1px var(--color-combobox-container-outline,var(--cr-fallback-color-neutral-outline));border-radius:8px;box-sizing:border-box;color:var(--md-select-text-color);cursor:pointer;font-family:inherit;font-size:12px;height:36px;max-width:100%;outline:none;'
    + 'padding-block:0;padding-inline-end:calc(var(--md-select-side-padding) + var(--md-arrow-width) + 3px);padding-inline-start:var(--md-select-side-padding);width:var(--md-select-width,200px)}'
    + '@media (prefers-color-scheme:dark){.md-select{--md-select-option-bg-color:var(--google-grey-900-white-4-percent);background-image:url(//resources/images/dark/arrow_down.svg)}}'
    + '.md-select:hover{background-color:var(--color-comboxbox-ink-drop-hovered,var(--cr-hover-on-subtle-background-color))}'
    + '.md-select :is(option,optgroup){background-color:var(--md-select-option-bg-color)}'
    + '.md-select[disabled]{opacity:.38;pointer-events:none}'
    + '.md-select:focus{outline:solid 2px var(--cr-focus-outline-color);outline-offset:-1px}';
  const SECTION_CSS = '[' + HID + ']{display:none!important}'
    + ':host([tr-hits]) #noSearchResults{display:none!important}'
    + '.tr-root{display:block;padding-bottom:24px}.tr-root[hidden]{display:none!important}'
    + '.tr-banner{box-sizing:border-box;margin-top:21px;padding:12px var(--cr-section-padding,20px);border-radius:var(--cr-card-border-radius,8px);'
    + 'background:var(--cr-card-background-color);box-shadow:var(--cr-card-shadow);color:var(--color-sys-error,var(--cr-fallback-color-error))}'
    + '.tr-banner.tr-info{color:var(--cr-primary-text-color)}'
    + '.tr-row{display:flex;align-items:center;gap:16px;box-sizing:border-box;min-height:var(--cr-section-min-height,48px);padding:0 var(--cr-section-padding,20px)}'
    + '.tr-row.tr-block{display:block;padding-block:12px}'
    + '.tr-text{flex:1;min-width:0;padding:12px 0;overflow-wrap:anywhere}'
    + '.tr-label{color:var(--cr-primary-text-color)}'
    + '.tr-sub{color:var(--cr-secondary-text-color);margin-top:4px}'
    + '.tr-note{color:var(--cr-secondary-text-color);padding:12px 0}'
    + '.tr-warn{color:var(--color-sys-error,var(--cr-fallback-color-error))}'
    + '.tr-flash{padding:12px 0}.tr-flash ul,.tr-done ul{margin:4px 0 0;padding-inline-start:20px}'
    + '.tr-ok{color:var(--cr-primary-text-color)}'
    + '.tr-field{flex:1;min-width:0}.tr-numbers{display:flex;align-items:flex-start;flex-wrap:wrap;gap:8px;max-width:65%;padding-block:6px}'
    + '.tr-number{width:7em;height:36px;box-sizing:border-box;border:1px solid var(--cr-secondary-text-color);border-radius:8px;background:transparent;color:inherit;padding-inline:8px}'
    + '.tr-textarea{display:block;margin-top:8px}'
    + '.tr-end{justify-content:flex-end}'
    + 'settings-section[inert]{opacity:.6}'
    + MD_SELECT;
  const WRAPPER = 'search-highlight-wrapper', ORIGINAL = 'search-highlight-original-content', HIT = 'search-highlight-hit';
  const IGNORED = new Set(['CONTENT', 'CR-ACTION-MENU', 'CR-DIALOG', 'CR-ICON', 'CR-ICON-BUTTON', 'CR-RIPPLE', 'CR-SLIDER', 'DIALOG', 'IMG', 'IRON-ICON', 'IRON-LIST',
    'PAPER-RIPPLE', 'PAPER-SPINNER-LITE', 'SLOT', 'STYLE', 'TEMPLATE', 'SELECT', 'OPTION', 'INPUT', 'TEXTAREA', 'svg']);

  const watched = new WeakSet();
  let queued = false;
  const schedule = () => {
    if (queued) return;
    queued = true;
    queueMicrotask(() => {
      queued = false;
      try { ensure(); } catch (_) {}
    });
  };
  const watch = (root) => {
    if (!root || watched.has(root)) return;
    watched.add(root);
    new MutationObserver(schedule).observe(root, { childList: true, subtree: true });
  };
  const shadow = (host) => {
    const root = host ? host.shadowRoot : null;
    if (root) watch(root);
    return root || null;
  };
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text) e.textContent = text;
    return e;
  };
  const icon = (d, cls) => {
    const s = document.createElementNS(NS, 'svg');
    s.setAttribute('viewBox', '0 0 24 24');
    s.setAttribute('aria-hidden', 'true');
    s.setAttribute('class', cls);
    const p = document.createElementNS(NS, 'path');
    p.setAttribute('d', d);
    s.appendChild(p);
    return s;
  };
  const addStyle = (root, css) => {
    if (root.getElementById(STYLE_ID)) return;
    const s = el('style');
    s.id = STYLE_ID;
    s.textContent = css;
    root.appendChild(s);
  };
  // 꾸밈 없는 왼쪽 누르기만 이 자리에서 연다: Cmd·가운데 누르기는 링크 그대로 새 탭에서 열린다(크롬 메뉴 항목과 같다)
  const plainClick = (e) => e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
  const sectionHref = (sub) => '/?' + C.param + (sub ? '=' + encodeURIComponent(sub) : '');
  const linkTo = (a, sub) => {
    a.href = sectionHref(sub);
    a.addEventListener('click', (e) => {
      // 크롬의 메뉴 처리기는 메뉴 안 링크를 크롬 화면의 경로로 다룬다: 올라가지 않게 하고 이 칸으로 간다
      e.stopPropagation();
      if (!plainClick(e)) return;
      e.preventDefault();
      go(sub);
    });
  };

  // ---- 주소 ----
  const params = () => new URLSearchParams(location.search);
  const wanted = () => location.pathname === '/' && params().has(C.param);
  const sub = () => params().get(C.param) || '';
  const query = () => (params().get('search') || '').trim();
  const go = (s) => {
    const url = sectionHref(s);
    if (location.pathname + location.search !== url) history.pushState(location.pathname, '', url);
    else history.replaceState(history.state, '', url);
    // 크롬의 라우터가 이 주소를 읽는다: 메뉴 선택을 풀고 검색 칸을 비우고 서랍과 대화 상자를 닫는다
    dispatchEvent(new PopStateEvent('popstate', { state: history.state }));
    scrollFor = s || 'top';
    schedule();
  };

  // ---- 왼쪽 메뉴 ----
  const ensureMenu = (host) => {
    const root = shadow(host);
    if (!root) return;
    let a = root.getElementById(C.menuId);
    if (!a) {
      const list = root.getElementById('menu');
      if (!list) return;
      addStyle(root, MENU_CSS);
      a = el('a', 'cr-nav-menu-item');
      a.id = C.menuId;
      a.setAttribute('role', 'menuitem');
      linkTo(a, '');
      a.append(icon(TAB_ICON, 'tr-icon'), el('span', 'menu-label', C.label));
      const wrap = el('div', 'tr-wrap');
      wrap.setAttribute('role', 'none');
      wrap.appendChild(a);
      const perf = root.getElementById('performance');
      const ext = root.getElementById('extensionsLink');
      const about = root.getElementById('about-menu');
      if (perf && perf.parentNode === list) perf.after(wrap);
      else if (ext && ext.parentNode === list) ext.after(wrap);
      else if (about && about.parentNode === list) about.before(wrap);
      else list.appendChild(wrap);
    }
    const on = mode === 'page';
    if (on !== a.hasAttribute('selected')) {
      a.toggleAttribute('selected', on);
      a.classList.toggle('selected', on);
      if (on) a.setAttribute('aria-current', 'page');
      else a.removeAttribute('aria-current');
    }
  };

  // ---- 성능 화면 ----
  const saverShownOn = (toggle) => {
    const r = toggle.shadowRoot;
    const c = r ? r.getElementById('control') : null;
    return !!(c && c.hasAttribute('checked'));
  };
  const hide = (e, on) => {
    if (!e || on === e.hasAttribute(HID)) return;
    if (on) {
      // 크롬 설정 검색도 감춘 요소를 찾지 않는다(`no-search`)
      e.setAttribute(HID, '');
      e.setAttribute('no-search', '');
    } else {
      e.removeAttribute(HID);
      e.removeAttribute('no-search');
    }
  };
  const linkCard = (id, sub, label, desc) => {
    const a = el('a', 'tr-card');
    a.id = id;
    linkTo(a, sub);
    const text = el('div', 'tr-text');
    text.append(el('div', 'tr-label', label), el('div', 'tr-sub', desc));
    a.append(text, icon(NEXT_ICON, 'tr-open'));
    return a;
  };
  // 크롬의 메모리 절약 모드가 꺼져 있다고 확인된 동안만 그 스위치·강도·예외 목록을 감추고 탭리플로 가는 줄을 둔다
  const ensurePerformance = (index) => {
    const ir = shadow(index);
    if (!ir) return;
    const memRoot = shadow(ir.querySelector('settings-memory-page'));
    const toggle = memRoot ? memRoot.getElementById('toggleButton') : null;
    const saverKnownOff = !!(toggle && toggle.getAttribute('pref-key') === C.saverPref && toggle.parentNode && !saverShownOn(toggle));
    if (memRoot) {
      const card = memRoot.getElementById(C.cardId);
      if (saverKnownOff && !card) {
        addStyle(memRoot, LINK_CSS);
        toggle.parentNode.insertBefore(linkCard(C.cardId, 'memory', C.perfLabel, C.perfDesc), toggle);
      } else if (!saverKnownOff && card) {
        card.remove();
      }
      hide(toggle, saverKnownOff);
      hide(memRoot.getElementById('radioGroupCollapse'), saverKnownOff);
    }
    const perfRoot = shadow(ir.querySelector('settings-performance-page'));
    if (perfRoot) {
      const list = perfRoot.querySelector('tab-discard-exception-list');
      const keep = perfRoot.getElementById(C.keepId);
      const on = saverKnownOff && !!(list && list.parentNode);
      if (on && !keep) {
        addStyle(perfRoot, LINK_CSS);
        list.parentNode.insertBefore(linkCard(C.keepId, 'never', C.keepLabel, C.keepDesc), list);
      } else if (!on && keep) {
        keep.remove();
      }
      // 크롬의 목록 자체는 비어 있다고 확인될 때만 감춘다("추가된 사이트 없음"이 보이고 항목이 하나도 없다). 옮기지 못하고 남은 규칙(탭리플 목록이 찼다,
      // 사이트로 읽을 수 없다)이나 관리자 정책으로 정한 항목이 있으면 그대로 보인다: 아직 뜻이 있는 것을 감추지 않는다
      const lr = list ? shadow(list) : null;
      const none = lr ? lr.getElementById('noSitesAdded') : null;
      const empty = !!(none && !none.hasAttribute('hidden') && !lr.querySelector('tab-discard-exception-entry'));
      hide(list, on && empty);
    }
  };

  // ---- 보안 화면(세이프 브라우징) ----
  // 이 실행에 세이프 브라우징 키가 없으면 크롬의 "향상된 보호"·"표준 보호"를 골라도 위협 목록을 받지 못해 아무것도 막지 못한다.
  // 그 두 단추를 누를 수 없게 하고 무리 위에 까닭과 탭리플 보안 칸으로 가는 줄을 둔다. "보호 안함"은 그대로 둔다(실제 상태다).
  // 찾는 구조(크로미움 156 `settings-security-page`의 `#safeBrowsingRadioGroup`와 세 단추)가 하나라도 없으면 아무것도 하지 않는다.
  const SB_OFF = 'tr-sb-off';
  const SB_CSS = '[' + SB_OFF + ']{pointer-events:none!important;opacity:.5}';
  const sbLocked = new WeakSet();
  const lockSb = (b) => {
    if (!b.hasAttribute(SB_OFF)) b.setAttribute(SB_OFF, '');
    if (!b.hasAttribute('disabled')) b.setAttribute('disabled', '');
    if (sbLocked.has(b)) return;
    sbLocked.add(b);
    // 크롬은 설정 값이 바뀔 때마다 단추의 `disabled`를 다시 계산해 지운다(정책으로 정한 값이 아니면 꺼짐): 지워지면 곧바로 다시 건다
    new MutationObserver(() => { if (b.isConnected) lockSb(b); }).observe(b, { attributes: true, attributeFilter: ['disabled'] });
  };
  const ensureSecurity = (index) => {
    if (C.safebrowsingAvailable) return;
    const ir = shadow(index);
    if (!ir) return;
    // 묶음 보안 설정(`BundledSecuritySettings`)이 켜지면 크로미움 156은 `settings-security-page` 대신 `settings-security-page-v2`를 그린다(둘이 함께 있지 않다)
    const secRoot = shadow(ir.querySelector('settings-security-page'));
    if (secRoot) {
      const group = secRoot.getElementById('safeBrowsingRadioGroup');
      if (!group || !group.parentNode) return;
      const enhanced = group.querySelector(':scope > #safeBrowsingEnhanced');
      const standard = group.querySelector(':scope > #safeBrowsingStandard');
      const none = group.querySelector(':scope > #safeBrowsingDisabled');
      if (!enhanced || !standard || !none) return;
      if (!secRoot.getElementById(C.sbCardId)) {
        addStyle(secRoot, LINK_CSS + SB_CSS);
        group.parentNode.insertBefore(linkCard(C.sbCardId, 'security', C.sbOffTitle, C.sbOffDesc), group);
      }
      lockSb(enhanced);
      lockSb(standard);
      return;
    }
    // v2: 세이프 브라우징 줄(`#safeBrowsingRow`)의 켜고 끄는 스위치는 "보호 안함"에 해당하므로 그대로 두고, 접히는 자리의 두 단추(`#standardProtectionButton`, `#enhancedProtectionButton`)만 막는다
    const v2Root = shadow(ir.querySelector('settings-security-page-v2'));
    if (!v2Root) return;
    const row = v2Root.getElementById('safeBrowsingRow');
    if (!row || !row.parentNode) return;
    const standard2 = row.querySelector('#safeBrowsingRadioGroup > #standardProtectionButton');
    const enhanced2 = row.querySelector('#safeBrowsingRadioGroup > #enhancedProtectionButton');
    if (!standard2 || !enhanced2) return;
    if (!v2Root.getElementById(C.sbCardId)) {
      addStyle(v2Root, LINK_CSS + SB_CSS);
      row.parentNode.insertBefore(linkCard(C.sbCardId, 'security', C.sbOffTitle, C.sbOffDesc), row);
    }
    lockSb(enhanced2);
    lockSb(standard2);
  };

  // ---- 앱과 주고받기 ----
  let seq = 0;
  const waiting = new Map();
  globalThis[C.reply] = (msg) => {
    const w = msg && waiting.get(msg.id);
    if (!w) return;
    waiting.delete(msg.id);
    clearTimeout(w.timer);
    w.resolve(msg);
  };
  const call = (op, extra, ms) => new Promise((resolve, reject) => {
    const id = ++seq;
    const timer = setTimeout(() => { waiting.delete(id); reject(new Error('timeout')); }, ms);
    waiting.set(id, { resolve, timer });
    const send = (tries) => {
      const b = globalThis[C.binding];
      if (typeof b === 'function') {
        try { b(JSON.stringify(Object.assign({ id, op }, extra || {}))); } catch (e) { clearTimeout(timer); waiting.delete(id); reject(e); }
        return;
      }
      // 바인딩은 컨트롤러가 새 문서마다 다시 놓는다(이 스크립트보다 늦을 수 있다)
      if (tries >= 50) { clearTimeout(timer); waiting.delete(id); reject(new Error('no binding')); return; }
      setTimeout(() => send(tries + 1), 100);
    };
    send(0);
  });

  let model = null;
  let loadFailed = false;
  let loading = null;
  let flash = null;
  let busyCard = null;
  let retry = null;
  let poll = null;
  let expire = null;
  const drafts = {};
  const load = () => {
    if (loading) return loading;
    loading = call('get', null, 5000).then((r) => {
      if (r && r.view) { model = r.view; loadFailed = false; }
    }).catch(() => { loadFailed = true; }).finally(() => {
      loading = null;
      schedule();
      // 앱이 아직 답하지 못한다(시작하는 중): 칸이 보이는 동안 다시 묻는다
      clearTimeout(retry);
      if (loadFailed) retry = setTimeout(() => { if (mode) load(); }, 3000);
      // 지우는 중이면 결과가 나올 때까지 다시 읽는다
      clearTimeout(poll);
      if (model && model.cards.some((c) => c.running || c.id === 'sync')) poll = setTimeout(() => { if (mode && !busyCard) load(); }, 2000);
      // 지우기 결과 줄은 앱이 정한 때(`until`)가 지나면 열어 둔 칸에서도 거둔다
      clearTimeout(expire);
      const until = model ? Math.min(...model.cards.flatMap((c) => c.rows).map((r) => r.until || Infinity)) : Infinity;
      if (until !== Infinity) expire = setTimeout(() => { lastKey = ''; schedule(); }, Math.max(0, until - Date.now()) + 50);
    });
    return loading;
  };
  // `only`: 바꾼 칸의 이름들(양식의 나머지 칸은 앱이 저장된 값 그대로 둔다). 양식이 없는 단추(추가·삭제 등)는 주지 않는다
  const act = (card, action, fields, clear, only) => {
    // 바꾸는 요청은 사용자가 방금 누르거나 친 뒤에만 보낸다(앱도 같은 것을 다시 확인한다)
    if (busyCard || !(navigator.userActivation && navigator.userActivation.isActive)) { lastKey = ''; schedule(); return Promise.resolve(false); }
    busyCard = card;
    lastKey = '';
    schedule();
    return call('act', only ? { action, form: fields, only } : { action, form: fields }, 120000).then((r) => {
      if (r && r.view) model = r.view;
      flash = r && r.flash ? { card: r.card || card, ok: !!r.flash.ok, text: r.flash.text, items: r.flash.items || [] } : null;
      if (r && r.refused) flash = { card, ok: false, text: C.badRequest, items: [] };
      // 저장한 입력은 칸에서도 거둔다(다시 그릴 때 남은 글을 저장하지 않은 입력으로 다시 줍지 않게)
      if (r && r.flash && r.flash.applied && clear) {
        for (const e of section.querySelectorAll('[data-tr-draft]')) if (clear.includes(e.dataset.trDraft)) setTextValue(e, e.dataset.trSaved);
        for (const k of clear) delete drafts[k];
      }
      return !!r && !r.refused;
    }).catch(() => {
      flash = { card, ok: false, text: C.saveFailed, items: [] };
      return false;
    }).finally(() => {
      busyCard = null;
      lastKey = '';
      load();
    });
  };

  // ---- 그리기 ----
  let mode = '';
  let lastKey = '';
  let scrollFor = '';
  let shownFor = '';
  let main = null, mainRoot = null, section = null;

  const strip = (s) => s.normalize('NFD').replace(/[̀-ͯ]/g, '').normalize('NFC').toLowerCase();
  const matcher = (q) => {
    const needle = strip(q).replace(/\s+/g, ' ');
    return needle ? needle : null;
  };
  const countIn = (text, needle) => {
    if (!needle || !text) return 0;
    const hay = strip(String(text));
    let n = 0, i = hay.indexOf(needle);
    while (i >= 0) { n++; i = hay.indexOf(needle, i + needle.length); }
    return n;
  };
  const rowTexts = (r) => [r.text, r.label, r.desc, r.title, r.value, ...(r.lines || []), ...(r.items || []), ...((r.options || []).map((o) => o.label)), r.button && r.button.label];
  const cardHits = (c, needle) => countIn(c.title, needle) + c.rows.reduce((n, r) => n + rowTexts(r).reduce((m, s) => m + countIn(s, needle), 0), 0);

  // 크롬 설정 검색과 같은 모양으로 글자를 감싼다(섀도 루트 안의 글자까지)
  const highlight = (node, needle) => {
    if (IGNORED.has(node.nodeName)) return;
    if (node instanceof HTMLElement && (node.hasAttribute('no-search') || node.hasAttribute('hidden') || node.style.display === 'none')) return;
    if (node.nodeType === Node.TEXT_NODE) {
      const text = node.nodeValue;
      if (!text || !text.trim() || strip(text).length !== text.toLowerCase().length || !node.parentNode) return;
      const hay = strip(text);
      let i = hay.indexOf(needle);
      if (i < 0) return;
      const wrapper = el('span', WRAPPER);
      const orig = el('span', ORIGINAL);
      orig.style.display = 'none';
      node.parentNode.replaceChild(wrapper, node);
      orig.appendChild(node);
      wrapper.appendChild(orig);
      let at = 0;
      while (i >= 0) {
        if (i > at) wrapper.appendChild(document.createTextNode(text.slice(at, i)));
        const hit = el('span', HIT, text.slice(i, i + needle.length));
        hit.style.backgroundColor = 'var(--search-highlight-hit-background-color, #ffeb3b)';
        hit.style.color = 'var(--search-highlight-hit-color, #202124)';
        hit.style.fontWeight = 'var(--search-highlight-hit-font-weight)';
        wrapper.appendChild(hit);
        at = i + needle.length;
        i = hay.indexOf(needle, at);
      }
      if (at < text.length) wrapper.appendChild(document.createTextNode(text.slice(at)));
      return;
    }
    for (let c = node.firstChild; c; ) { const next = c.nextSibling; highlight(c, needle); c = next; }
    if (node.shadowRoot) highlight(node.shadowRoot, needle);
  };

  const toggleRow = (r, card) => {
    const t = document.createElement('settings-toggle-button');
    t.setAttribute('label', r.label);
    if (r.desc) t.setAttribute('sub-label', r.desc);
    if (r.on) t.setAttribute('checked', '');
    if (r.disabled) t.setAttribute('disabled', '');
    t.dataset.trForm = r.form;
    t.dataset.trName = r.name;
    t.dataset.trKey = r.form + ':' + r.name;
    // 바꾼 이 칸 하나만 보낸다(꺼진 칸은 양식처럼 값을 싣지 않는다)
    t.addEventListener('change', () => act(card.id, r.form, t.hasAttribute('checked') ? [[r.name, '1']] : [], null, [r.name]));
    return t;
  };
  const selectRow = (r, card) => {
    const row = el('div', 'tr-row');
    const text = el('div', 'tr-text');
    text.append(el('div', 'tr-label', r.label));
    if (r.desc) text.append(el('div', 'tr-sub', r.desc));
    const s = el('select', 'md-select');
    s.setAttribute('aria-label', r.label);
    for (const o of r.options) {
      const opt = el('option', '', o.label);
      opt.value = o.value;
      if (o.selected) opt.selected = true;
      s.appendChild(opt);
    }
    s.dataset.trForm = r.form;
    s.dataset.trName = r.name;
    s.dataset.trKey = r.form + ':' + r.name;
    const key = s.dataset.trKey;
    const controls = el('div', 'tr-numbers');
    controls.append(s);
    row.append(text, controls);
    s.addEventListener('change', () => {
      if (s.value !== 'custom') {
        delete drafts[key];
        act(card.id, r.form, [[r.name, s.value]], null, [r.name]);
        return;
      }
      drafts[key] = { value: '', error: '' };
      lastKey = ''; render();
      section.querySelector('[data-tr-key="' + key + '_custom"]').focus();
    });
    if (drafts[key]) {
      s.value = 'custom';
      const draft = drafts[key];
      const box = el('div');
      const input = el('input', 'tr-number');
      input.type = 'number'; input.min = r.min; input.max = r.max; input.required = true;
      input.value = draft.value;
      input.dataset.trKey = key + '_custom';
      input.dataset.trCustom = r.form;
      input.name = r.name;
      input.setAttribute('aria-label', r.label + ' (' + r.unit + ')');
      const error = el('div', 'tr-warn', draft.error);
      error.id = r.name + '-error'; error.setAttribute('role', 'alert');
      input.setAttribute('aria-describedby', error.id);
      const validate = () => {
        draft.error = input.validity.badInput ? r.rangeError : !input.value ? r.emptyError : input.validity.valid ? '' : r.rangeError;
        error.textContent = draft.error;
        input.setAttribute('aria-invalid', String(!!draft.error));
      };
      input.addEventListener('invalid', validate);
      input.addEventListener('input', () => { draft.value = input.value; if (draft.error) validate(); });
      box.append(input, document.createTextNode(' ' + r.unit), error);
      controls.append(box);
    }
    return row;
  };
  const textValue = (host) => {
    const inner = host && host.shadowRoot && host.shadowRoot.querySelector('textarea, input');
    return inner ? inner.value : '';
  };
  const setTextValue = (host, v) => {
    const inner = host && host.shadowRoot && host.shadowRoot.querySelector('textarea, input');
    if (inner && inner.value !== v) { inner.value = v; inner.dispatchEvent(new Event('input', { bubbles: true, composed: true })); }
  };
  const textRow = (r) => {
    const row = el('div', 'tr-row tr-block');
    row.append(el('div', 'tr-label', r.label));
    if (r.desc) row.append(el('div', 'tr-sub', r.desc));
    const ta = document.createElement('cr-textarea');
    ta.className = 'tr-textarea';
    ta.setAttribute('rows', '3');
    ta.setAttribute('aria-label', r.label);
    ta.setAttribute('value', r.value);
    ta.dataset.trForm = r.form;
    ta.dataset.trName = r.name;
    ta.dataset.trKey = r.form + ':' + r.name;
    ta.dataset.trDraft = r.form + ':' + r.name;
    ta.dataset.trSaved = r.value;
    row.append(ta);
    return row;
  };
  const crButton = (label, cls, onClick) => {
    const b = document.createElement('cr-button');
    if (cls) b.className = cls;
    b.textContent = label;
    b.addEventListener('click', (e) => { if (e.isTrusted) onClick(e); });
    return b;
  };
  // Send only pending custom numbers and edited lists, not stale values from another window.
  const saveFields = (card, form) => {
    const boxes = [...section.querySelectorAll('cr-textarea[data-tr-form="' + form + '"]')].filter((e) => textValue(e) !== e.dataset.trSaved);
    const fields = boxes.map((e) => [e.dataset.trName, textValue(e)]);
    const clear = boxes.map((e) => e.dataset.trDraft);
    for (const input of section.querySelectorAll('input[data-tr-custom="' + form + '"]')) {
      if (!input.checkValidity()) { input.focus(); return; }
      fields.push([input.name, 'custom'], [input.name + '_custom', String(input.valueAsNumber)]);
      clear.push(form + ':' + input.name);
    }
    act(card, form, fields, clear, fields.map(([name]) => name));
  };
  const itemRow = (r, card) => {
    const row = el('div', 'tr-row');
    const text = el('div', 'tr-text');
    text.append(el('div', 'tr-label', r.title));
    for (const l of r.lines) text.append(el('div', 'tr-sub', l));
    row.append(text);
    // 상태만 보이는 항목(보안 칸 등)에는 단추가 없다
    const b = r.button;
    if (b) row.append(crButton(b.label, '', () => act(card.id, b.action, Object.entries(b.fields))));
    return row;
  };
  const addRow = (r, card) => {
    const row = el('div', 'tr-row');
    const input = document.createElement('cr-input');
    input.className = 'tr-field';
    input.setAttribute('placeholder', r.placeholder);
    input.setAttribute('aria-label', r.placeholder);
    input.setAttribute('maxlength', '300');
    input.setAttribute('spellcheck', 'false');
    const key = r.action + ':' + r.name;
    input.dataset.trKey = key;
    input.dataset.trDraft = key;
    input.dataset.trSaved = '';
    const submit = () => {
      const v = textValue(input).trim();
      if (!v) { const inner = input.shadowRoot && input.shadowRoot.querySelector('input'); if (inner) inner.focus(); return; }
      act(card.id, r.action, [[r.name, v]], [key]);
    };
    input.addEventListener('keydown', (e) => { if (e.isTrusted && e.key === 'Enter' && !e.isComposing) { e.preventDefault(); submit(); } });
    row.append(input, crButton(r.button, 'action-button', submit));
    return row;
  };
  const noteRow = (text, cls) => {
    const row = el('div', 'tr-row');
    row.append(el('div', 'tr-text ' + (cls || 'tr-note'), text));
    return row;
  };
  const listRow = (text, items, cls) => {
    const row = el('div', 'tr-row tr-block ' + cls);
    row.append(el('div', '', text));
    if (items && items.length) {
      const ul = el('ul');
      for (const i of items) ul.append(el('li', '', i));
      row.append(ul);
    }
    return row;
  };
  let dialog = null;
  const closeDialog = () => {
    if (!dialog) return;
    const d = dialog;
    dialog = null;
    const native = d.shadowRoot && d.shadowRoot.querySelector('dialog');
    if (native && native.open) native.close();
    d.remove();
    // 확인 창을 연 주소(`?tabripple=wipe`)는 칸 주소로 바꿔 둔다: 새로 고침이 창을 다시 열지 않는다
    if (wanted() && sub() === 'wipe') history.replaceState(history.state, '', sectionHref(''));
  };
  const openWipe = (r) => {
    if (dialog || !mainRoot) return;
    const c = r.confirm;
    const d = document.createElement('cr-dialog');
    d.id = 'tabrippleWipeDialog';
    d.setAttribute('show-on-attach', '');
    const title = el('div', '', c.title);
    title.slot = 'title';
    const body = el('div');
    body.slot = 'body';
    const ul = el('ul');
    for (const i of c.items) ul.append(el('li', '', i));
    body.append(ul, el('div', 'cr-secondary-text', c.note));
    const buttons = el('div');
    buttons.slot = 'button-container';
    buttons.append(crButton(c.no, 'cancel-button', closeDialog), crButton(c.yes, 'action-button', () => {
      act('wipe', r.button.action, Object.entries(r.button.fields));
      closeDialog();
    }));
    d.append(title, body, buttons);
    d.addEventListener('close', () => { if (dialog === d) closeDialog(); });
    dialog = d;
    mainRoot.appendChild(d);
  };
  const wipeRow = (r) => {
    const row = el('div', 'tr-row tr-end');
    const b = crButton(r.label, '', () => openWipe(r));
    if (r.disabled) b.setAttribute('disabled', '');
    row.append(b);
    return row;
  };
  const syncTime = (r) => {
    const hours = Math.round((r.at - Date.now()) / 3600000);
    const days = Math.round(hours / 24);
    const date = r.date || r.format.includes('서버') || r.format.includes('교체됨');
    const at = date ? new Date(r.at).toLocaleString() : new Intl.RelativeTimeFormat(undefined, {numeric:'auto'}).format(days || hours, days ? 'day' : 'hour');
    return r.format.replace('{time}', at);
  };
  let scanRow = null;
  let scanPicking = false;
  const syncScan = (r, card) => {
    if (scanRow) return scanRow;
    const row = scanRow = el('div', 'tr-row tr-block');
    const input = document.createElement('input');
    input.type = 'file'; input.accept = 'image/*'; input.hidden = true;
    const start = crButton(r.label, '', () => { scanPicking = true; input.click(); });
    input.addEventListener('cancel', () => { scanPicking = false; schedule(); });
    input.addEventListener('change', async () => {
      scanPicking = false;
      schedule();
      const file = input.files[0];
      if (!file) return;
      let image;
      try {
        image = await createImageBitmap(file);
        const scale = Math.min(256 / image.width, 256 / image.height);
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(image.width * scale));
        canvas.height = Math.max(1, Math.round(image.height * scale));
        const ctx = canvas.getContext('2d');
        ctx.fillStyle = 'white'; ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.drawImage(image, 0, 0, canvas.width, canvas.height);
        const {data} = ctx.getImageData(0, 0, canvas.width, canvas.height);
        let gray = '';
        for (let i = 0; i < data.length; i += 4) gray += String.fromCharCode((data[i] + data[i+1] + data[i+2]) / 3);
        const value = `${canvas.width}:${canvas.height}:${btoa(gray)}`;
        // The native picker does not preserve a browser user gesture. Require a new click.
        const discard = () => { scanRow = null; lastKey = ''; schedule(); };
        const submit = crButton(r.label, 'action-button', async () => {
          if (await act(card.id, 'sync:scan', [['value', value]])) discard();
        });
        row.replaceChildren(el('span', 'tr-text', file.name), submit, start, crButton('취소', '', discard), input);
      } catch (error) {
        const status = el('div', 'tr-warn', r.failure);
        status.setAttribute('role', 'alert');
        row.replaceChildren(status, start, input);
      } finally { if (image) image.close(); input.value = ''; }
    });
    row.append(start, input);
    return row;
  };
  const syncRow = (r, card) => {
    const row = el('div', 'tr-row');
    if (r.kind === 'sync-button') {
      row.append(crButton(r.label, '', () => {
        if (!r.confirm || globalThis.confirm(r.confirm)) act(card.id, r.action, [['value', r.value]]);
      }));
    } else if (r.kind === 'sync-time') return noteRow(syncTime(r));
    else if (r.kind === 'sync-device') {
      const text = el('div', 'tr-text');
      text.append(el('div', 'tr-label', r.title));
      for (const line of r.lines) text.append(el('div', 'tr-sub', typeof line === 'string' ? line : syncTime(line)));
      row.append(text);
      if (r.revoke) row.append(syncRow(r.revoke, card));
    } else if (r.kind === 'sync-link') {
      const link = el('a', '', r.label);
      link.href = r.url;
      row.append(link);
    } else if (r.kind === 'sync-disabled') {
      const b = crButton(r.label, '', () => {});
      b.setAttribute('disabled', ''); row.append(b);
    } else if (r.kind === 'sync-qr') {
      const [size, path] = r.path.split('|');
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      const ink = document.createElementNS(svg.namespaceURI, 'path');
      svg.setAttribute('viewBox', `0 0 ${size} ${size}`);
      svg.setAttribute('width', '220'); svg.setAttribute('height', '220');
      svg.style.backgroundColor = 'white'; svg.style.shapeRendering = 'crispEdges';
      ink.setAttribute('d', path); ink.setAttribute('fill', 'black'); svg.append(ink);
      row.append(svg);
    } else if (r.kind === 'sync-scan') return syncScan(r, card);
    else if (r.kind === 'sync-key') {
      const code = el('code', '', r.value);
      row.append(code);
      row.append(crButton(r.labels[0], '', () => act(card.id, 'sync:copy-key', [])));
      row.append(crButton(r.labels[1], '', () => {
        const url = URL.createObjectURL(new Blob([r.value + '\n'], {type:'text/plain'}));
        const link = el('a'); link.href = url; link.download = 'TabRipple-recovery-key.txt'; link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      }));
      row.append(crButton(r.labels[2], '', () => globalThis.print()));
    }
    return row;
  };
  const cardEl = (c) => {
    const s = document.createElement('settings-section');
    s.setAttribute('page-title', c.title);
    s.id = 'tabripple-' + c.id;
    // 저장하는 동안에는 모든 칸을 흐리게 하고 막는다(앱은 한 번에 하나씩 받는다): 다른 칸을 바꿨는데 받지 않고 되돌아가는 일이 없게
    if (busyCard) { s.setAttribute('inert', ''); s.setAttribute('aria-busy', 'true'); }
    if (flash && flash.card === c.id) s.append(listRow(flash.text, flash.items, 'tr-flash ' + (flash.ok ? 'tr-ok' : 'tr-warn')));
    for (const r of c.rows) {
      if (r.until && Date.now() >= r.until) continue;
      if (r.kind === 'note') s.append(noteRow(r.text));
      else if (r.kind === 'warn') {
        const row = noteRow(r.text, 'tr-warn');
        if (r.button) row.append(crButton(r.button.label, '', () => act(c.id, r.button.action, Object.entries(r.button.fields))));
        s.append(row);
      } else if (r.kind === 'done') s.append(listRow(r.text, r.items, 'tr-done tr-ok'));
      else if (r.kind === 'toggle') s.append(toggleRow(r, c));
      else if (r.kind === 'select') s.append(selectRow(r, c));
      else if (r.kind === 'text') s.append(textRow(r));
      else if (r.kind === 'save') {
        const row = el('div', 'tr-row tr-end');
        if (r.customOnly && !c.rows.some((item) => item.kind === 'select' && drafts[item.form + ':' + item.name])) continue;
        row.append(crButton(r.label, 'action-button', () => saveFields(c.id, r.form)));
        s.append(row);
      } else if (r.kind === 'item') s.append(itemRow(r, c));
      else if (r.kind === 'add') s.append(addRow(r, c));
      else if (r.kind === 'wipe') s.append(wipeRow(r));
      else if (r.kind.startsWith('sync-')) s.append(syncRow(r, c));
    }
    return s;
  };

  const render = () => {
    const q = mode === 'search' ? query() : '';
    const key = JSON.stringify([mode, q, model, loadFailed, flash, busyCard]);
    if (key === lastKey || (mode && scanPicking)) return;
    if (!mode || !model?.cards.some((c) => c.id === 'sync' && c.rows.some((r) => r.kind === 'sync-scan'))) scanRow = null;
    lastKey = key;
    // 아직 저장하지 않은 입력과 초점은 다시 그려도 남긴다
    for (const e of section.querySelectorAll('[data-tr-draft]')) {
      const v = textValue(e);
      if (v !== e.dataset.trSaved) drafts[e.dataset.trDraft] = v; else delete drafts[e.dataset.trDraft];
    }
    const active = mainRoot.activeElement;
    const focusKey = active && section.contains(active) ? (active.closest('[data-tr-key]') || active).dataset.trKey : null;
    section.replaceChildren();
    let hits = 0;
    if (!mode) { section.hidden = true; main.removeAttribute('tr-hits'); return; }
    if (!model) {
      if (mode === 'page' && loadFailed) section.append(listRow(C.starting, [], 'tr-banner tr-info'));
      section.hidden = mode !== 'page';
      main.removeAttribute('tr-hits');
      return;
    }
    const needle = q ? matcher(q) : null;
    for (const b of model.banners) if (!needle) section.append(listRow(b.text, [], 'tr-banner'));
    for (const c of model.cards) {
      const n = needle ? cardHits(c, needle) : 1;
      if (!n) continue;
      hits += needle ? n : 0;
      section.append(cardEl(c));
    }
    for (const e of section.querySelectorAll('[data-tr-draft]')) {
      const d = drafts[e.dataset.trDraft];
      if (d !== undefined) setTextValue(e, d);
    }
    if (needle) for (const c of section.children) highlight(c, needle);
    section.hidden = mode === 'search' && !hits;
    main.toggleAttribute('tr-hits', mode === 'search' && hits > 0);
    if (focusKey) {
      const f = section.querySelector('[data-tr-key="' + CSS.escape(focusKey) + '"]');
      const inner = f && f.shadowRoot && f.shadowRoot.querySelector('#control, input, textarea');
      if (inner) inner.focus(); else if (f) f.focus();
    }
  };

  const sync = () => {
    const was = mode;
    mode = wanted() ? 'page' : query() ? 'search' : '';
    // 이 칸만 보이는 동안 크롬의 다른 본문은 감춘다(나중에 생긴 것도)
    for (const c of mainRoot.children) {
      if (c === section || c === dialog || c.localName === 'style') continue;
      hide(c, mode === 'page');
    }
    if (mode && mode !== was) load();
    // 다른 화면에 갔다 돌아오면 지난 변경의 결과 줄은 보이지 않는다
    if (mode === 'page' && was !== 'page' && !busyCard) flash = null;
    if (mode !== 'page') closeDialog();
    if (was && !mode) call('sync-closed', null, 5000).catch(() => {});
    // 이 칸에 들어왔다(주소로 바로 열기, 새로 고침, 뒤로/앞으로 가기): 주소의 칸으로 옮긴다. 자료가 아직 없으면 처음 그린 뒤에 옮긴다
    if (mode === 'page' && was !== 'page' && !scrollFor) scrollFor = 'url';
    if (mode !== 'page') scrollFor = '';
    render();
    if (mode === 'page' && model) {
      const s = sub();
      const at = location.href;
      if (s === 'wipe' && shownFor !== at) {
        shownFor = at;
        const w = model.cards.find((c) => c.id === 'wipe');
        const r = w && w.rows.find((x) => x.kind === 'wipe');
        if (r && !r.disabled) openWipe(r);
      }
      if (scrollFor) {
        // 주소의 칸: `wipe`(확인 창)는 칸 처음, `wipe-card`는 지우기 칸으로 옮기기만 한다
        const target = scrollFor === 'url' ? (s === C.wipeCard ? 'wipe' : s && s !== 'wipe' ? s : '') : scrollFor === 'top' ? '' : scrollFor;
        scrollFor = '';
        const card = target ? section.querySelector('#tabripple-' + CSS.escape(target)) : null;
        if (card) card.scrollIntoView({ block: 'start' });
        else section.scrollIntoView({ block: 'start' });
      }
    }
  };

  const ensureSection = () => {
    if (!mainRoot) return;
    addStyle(mainRoot, SECTION_CSS);
    if (!section || section.parentNode !== mainRoot) {
      section = mainRoot.getElementById(C.sectionId) || el('div', 'cr-centered-card-container tr-root');
      section.id = C.sectionId;
      section.hidden = true;
      const switcher = mainRoot.getElementById('switcher');
      if (switcher && switcher.parentNode === mainRoot) switcher.after(section);
      else mainRoot.appendChild(section);
      lastKey = '';
    }
    sync();
  };

  const ensure = () => {
    watch(document);
    const ui = shadow(document.querySelector('settings-ui'));
    if (!ui) return;
    main = ui.querySelector('settings-main');
    mainRoot = shadow(main);
    if (mainRoot) ensureSection();
    for (const m of ui.querySelectorAll('settings-menu')) ensureMenu(m);
    if (mainRoot) {
      const perf = mainRoot.querySelector('settings-performance-page-index');
      if (perf) ensurePerformance(perf);
      const privacy = C.safebrowsingAvailable ? null : mainRoot.querySelector('settings-privacy-page-index');
      if (privacy) ensureSecurity(privacy);
    }
  };

  schedule();
  document.addEventListener('DOMContentLoaded', schedule);
  addEventListener('load', schedule);
  addEventListener('popstate', schedule);
  if (globalThis.navigation) navigation.addEventListener('currententrychange', schedule);
  // 다른 곳(메뉴 막대의 "이 사이트 재우지 않기" 등)에서 바뀐 값을 돌아올 때 다시 읽는다
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible' && mode) load(); });
  addEventListener('focus', () => { if (mode) load(); });
  let tries = 0;
  const early = setInterval(() => {
    schedule();
    if (++tries >= 100) clearInterval(early);
  }, 100);
  setInterval(() => {
    if (document.visibilityState === 'visible') schedule();
  }, 2000);
})()"#;

/// 탭마다 심을 스크립트(세이프 브라우징 키가 있는 실행과 같다: 보안 화면은 건드리지 않는다). 앱은 `script_with`로 키가 있는지 알린다.
pub fn script() -> String {
    script_with(true)
}

/// 탭마다 심을 스크립트. 크롬 설정 화면의 최상위 문서가 아니면 아무것도 하지 않는다.
/// `safebrowsing_available`이 false(이 실행에 세이프 브라우징 키가 없다)면 크롬 보안 화면의 "향상된 보호"·"표준 보호"를 누를 수 없게 하고 안내 줄을 둔다.
pub fn script_with(safebrowsing_available: bool) -> String {
    let config = json!({
        "binding": BINDING,
        "reply": REPLY,
        "param": PARAM,
        "label": t::CHROME_MENU_LABEL,
        "perfLabel": t::CHROME_PERF_LABEL,
        "perfDesc": t::CHROME_PERF_DESC,
        "keepLabel": t::CHROME_KEEP_TITLE,
        "keepDesc": t::NEVER_DESC,
        "starting": t::STARTING,
        "saveFailed": t::SAVE_FAILED,
        "badRequest": t::BAD_REQUEST,
        "menuId": MENU_ID,
        "cardId": CARD_ID,
        "keepId": KEEP_ID,
        "sectionId": SECTION_ID,
        "saverPref": MEMORY_SAVER_PREF,
        "wipeCard": WIPE_CARD,
        "safebrowsingAvailable": safebrowsing_available,
        "sbCardId": SB_CARD_ID,
        "sbOffTitle": t::CHROME_SB_OFF_TITLE,
        "sbOffDesc": t::CHROME_SB_OFF_DESC,
    });
    SCRIPT.replacen(CONFIG_SLOT, &config.to_string(), 1)
}

// ---- 앱 쪽: 바인딩으로 온 요청 받기 ----

/// 크롬 설정 화면의 칸이 보낸 요청을 받기 시작한다(앱: 설정 화면 응답기가 선 뒤 한 번). 받는 일은 컨트롤러의 CDP 이벤트를 따라간다.
pub trait SyncCard: Send + Sync {
    fn view(&self) -> Value;
    fn action(&self, action: &str, form: Vec<(String, String)>, only: Option<Vec<String>>) -> bool;
    fn copy_recovery_key(&self, _session: &str, _context: i64) -> bool { false }
    fn settings_closed(&self, _session: &str) {}
}

pub fn serve(ctl: Controller, site: Arc<SettingsSite>) -> tokio::task::JoinHandle<()> {
    serve_with_sync(ctl, site, None)
}

pub fn serve_with_sync(ctl: Controller, site: Arc<SettingsSite>, sync: Option<Arc<dyn SyncCard>>) -> tokio::task::JoinHandle<()> {
    let mut rx = ctl.cdp().subscribe();
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            if let Some(sync) = &sync {
                let closed = match ev.method.as_str() {
                    "Target.detachedFromTarget" => ev.params["sessionId"].as_str(),
                    "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null()
                        && ev.params["frame"]["url"].as_str().is_some_and(|url| !is_chrome_settings(url)) => ev.session.as_deref(),
                    _ => None,
                };
                if let Some(session) = closed { sync.settings_closed(session); }
            }
            if ev.method != "Runtime.bindingCalled" || ev.params.get("name").and_then(Value::as_str) != Some(BINDING) {
                continue;
            }
            let (Some(session), Some(ctx), Some(payload)) = (ev.session.clone(), ev.params.get("executionContextId").and_then(Value::as_i64), ev.params.get("payload").and_then(Value::as_str).map(String::from)) else {
                continue;
            };
            let (ctl, site, sync) = (ctl.clone(), site.clone(), sync.clone());
            tokio::spawn(async move { handle(&ctl, &site, sync.as_deref(), &session, ctx, &payload).await });
        }
    })
}

/// 요청 하나: `{ id, op: "get" }` 또는 `{ id, op: "act", action, form: [[이름, 값], …] }`.
async fn handle(ctl: &Controller, site: &Arc<SettingsSite>, sync: Option<&dyn SyncCard>, session: &str, ctx: i64, payload: &str) {
    if payload.len() > MAX_PAYLOAD {
        return;
    }
    let Ok(req) = serde_json::from_str::<Value>(payload) else { return };
    let Some(id) = req.get("id").and_then(Value::as_u64) else { return };
    if let Err(why) = verify(ctl, session, ctx).await {
        // 크롬 설정 화면의 격리 세계가 아닌 곳에서 왔다: 답하지 않는다(주소와 값은 남기지 않는다)
        tabripple_core::trace::log(format!("chrome settings: refused a call: {why}"));
        return;
    }
    let sync = sync.filter(|_| ctl.tab_of_session(session).is_some_and(|tab| !ctl.is_private_tab(&tab)));
    let reply = match req.get("op").and_then(Value::as_str) {
        Some("get") => {
            let site = site.clone();
            let mut view = tokio::task::spawn_blocking(move || site.chrome_view()).await.ok();
            if let Some((sync, cards)) = sync.zip(view.as_mut().and_then(|v| v["cards"].as_array_mut())) {
                cards.push(sync.view());
            }
            json!({ "id": id, "view": view })
        }
        Some("sync-closed") => {
            if let Some(sync) = sync { sync.settings_closed(session); }
            json!({"id":id})
        }
        Some("act") => {
            if agent_touched(ctl, session) {
                // 에이전트가 이 탭에서 동작하는 중이거나 방금 끝냈다: 지금 있는 사용자 활성화는 에이전트의 입력·평가가 만든 것일 수 있다
                tabripple_core::trace::log("chrome settings: refused a change while an agent was acting on this tab");
                json!({ "id": id, "refused": true })
            } else if !user_activated(ctl, session, ctx).await || agent_touched(ctl, session) {
                tabripple_core::trace::log("chrome settings: refused a change without a user gesture");
                json!({ "id": id, "refused": true })
            } else {
                let action = req.get("action").and_then(Value::as_str).unwrap_or("").to_string();
                let form: Vec<(String, String)> = req
                    .get("form")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string()))).collect())
                    .unwrap_or_default();
                // 바꾼 칸의 이름들(있으면 그 칸만 바꾸고 나머지는 저장된 값 그대로 둔다, `SettingsSite::chrome_act`)
                let only: Option<Vec<String>> = req.get("only").and_then(Value::as_array).map(|a| a.iter().filter_map(|n| n.as_str().map(String::from)).collect());
                if action.starts_with("sync:") {
                    let refused = !sync.is_some_and(|sync| {
                        if action == "sync:copy-key" { sync.copy_recovery_key(session, ctx) }
                        else { sync.action(&action, form, only) }
                    });
                    let reply = json!({ "id": id, "refused": refused });
                    let expr = format!("globalThis.{REPLY} && globalThis.{REPLY}({reply})");
                    let _ = ctl.cdp().page(session, "Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true })).await;
                    return;
                }
                let site = site.clone();
                // 저장은 키체인·파일을 쓰므로 막히는 스레드에서 한다
                match tokio::task::spawn_blocking(move || site.chrome_act(&action, form, only)).await {
                    Ok(mut v) => {
                        v["id"] = json!(id);
                        v
                    }
                    Err(_) => json!({ "id": id }),
                }
            }
        }
        _ => return,
    };
    let expr = format!("globalThis.{REPLY} && globalThis.{REPLY}({reply})");
    let _ = ctl.cdp().page(session, "Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true })).await;
}

/// 크롬 설정 화면이 보낸 것인지 브라우저 쪽에서 확인한다(스크립트가 보낸 내용은 보지 않는다):
/// 세션이 탭(최상위 문서)의 것이고, 그 탭의 주 프레임 주소가 `chrome://settings`이고, 부른 실행 문맥이 그 주 프레임의 격리 세계(`js::WORLD`)다.
/// 격리 세계의 문맥 id는 문서마다 새로 생기므로, 부른 뒤 이동했으면 맞지 않아 거절된다.
pub async fn verify(ctl: &Controller, session: &str, ctx: i64) -> Result<(), &'static str> {
    if ctl.tab_of_session(session).is_none() {
        return Err("not a tab session");
    }
    let cdp = ctl.cdp();
    let tree = cdp.page(session, "Page.getFrameTree", json!({})).await.map_err(|_| "no frame tree")?;
    let frame = tree.pointer("/frameTree/frame").ok_or("no main frame")?;
    if frame.get("parentId").is_some() {
        return Err("not a main frame");
    }
    let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
    if !is_chrome_settings(url) {
        return Err("not chrome://settings");
    }
    let frame_id = frame.get("id").and_then(Value::as_str).ok_or("no frame id")?;
    let world = cdp.page(session, "Page.createIsolatedWorld", json!({ "frameId": frame_id, "worldName": tabripple_core::js::WORLD })).await.map_err(|_| "no world")?;
    if world.get("executionContextId").and_then(Value::as_i64) != Some(ctx) {
        return Err("not the main frame's isolated world");
    }
    Ok(())
}

/// 주소가 크롬 설정 화면(`chrome://settings/…`)인가. 사용자 정보·포트가 붙은 꼴은 크로미움이 만들지 않으므로 받지 않는다.
pub fn is_chrome_settings(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| u.scheme() == "chrome" && u.host_str() == Some("settings") && u.username().is_empty() && u.password().is_none() && u.port().is_none())
}

/// 에이전트의 동작이 끝난 뒤에도 그 동작이 남긴 사용자 활성화를 사용자의 것으로 치지 않는 시간. 크로미움의 일시 활성화는 5초 뒤에 끝난다
/// (`blink::UserActivationState`의 `kActivationLifespan`): 그보다 길게 둔다.
pub const AGENT_GRACE: Duration = Duration::from_secs(8);

/// 이 세션의 탭에서 에이전트가 동작하는 중이거나 끝난 지 `AGENT_GRACE`가 지나지 않았는가(`Controller::agent_acting`).
/// 브라우저의 사용자 활성화는 진짜 누르기와 에이전트가 CDP로 보낸 입력(`Input.*`)·`userGesture` 평가를 구별하지 않는다: 에이전트의 입력은 모두
/// 컨트롤러의 장부에 적힌 동작 안에서 나가므로, 그 동안과 그 뒤 잠시 이 탭의 변경을 받지 않는다. 탭을 모르면 받지 않는 쪽으로 본다.
fn agent_touched(ctl: &Controller, session: &str) -> bool {
    match ctl.tab_of_session(session) {
        Some(tab) => ctl.agent_acted_within(&tab, AGENT_GRACE),
        None => true,
    }
}

/// 그 프레임에 지금 사용자의 활성화(방금 누르거나 친 것)가 있는가. CDP 평가는 활성화를 만들지 않는다(`userGesture` 끔).
/// 활성화가 에이전트의 것이 아닌지는 `agent_touched`가 따로 본다.
async fn user_activated(ctl: &Controller, session: &str, ctx: i64) -> bool {
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        ctl.cdp().page(session, "Runtime.evaluate", json!({ "expression": "!!(navigator.userActivation && navigator.userActivation.isActive)", "contextId": ctx, "returnByValue": true, "userGesture": false })),
    )
    .await;
    matches!(r, Ok(Ok(v)) if v.pointer("/result/value") == Some(&Value::Bool(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 모든 탭에 심기므로 첫 줄에서 크롬 설정 화면의 최상위 문서가 아니면 끝난다.
    #[test]
    fn the_script_only_acts_on_chrome_settings() {
        let s = script();
        let first = s.lines().nth(1).unwrap().trim();
        assert_eq!(first, "if (location.origin !== 'chrome://settings' || window !== top) return;");
        assert!(s.starts_with("(() => {") && s.ends_with("})()"));
    }

    /// 설정 값과 문구는 JSON으로 한 번만 들어가고, 자리 표시는 남지 않는다.
    #[test]
    fn the_config_carries_the_names_and_the_korean_strings() {
        let s = script();
        assert!(!s.contains(CONFIG_SLOT));
        let start = s.find("const C = ").unwrap() + "const C = ".len();
        let end = start + s[start..].find(";\n").unwrap();
        let config: serde_json::Value = serde_json::from_str(&s[start..end]).expect("the config is a JSON object literal");
        assert_eq!(config["binding"], BINDING);
        assert_eq!(config["param"], "tabripple");
        assert_eq!(config["saverPref"], MEMORY_SAVER_PREF);
        for (k, v) in [
            ("label", t::CHROME_MENU_LABEL),
            ("perfLabel", t::CHROME_PERF_LABEL),
            ("perfDesc", t::CHROME_PERF_DESC),
            ("keepLabel", t::CHROME_KEEP_TITLE),
            ("keepDesc", t::NEVER_DESC),
            ("starting", t::STARTING),
            ("saveFailed", t::SAVE_FAILED),
            ("badRequest", t::BAD_REQUEST),
        ] {
            assert_eq!(config[k], v, "{k}");
        }
        // 바인딩 이름은 배포 번들 검사(대문자 `TABRIPPLE_`)에 걸리지 않는다
        assert!(!s.contains("TABRIPPLE_"));
    }

    /// 크롬 설정 화면은 Trusted Types를 요구한다: HTML 글로 요소를 만드는 길이나 글을 코드로 돌리는 길을 쓰지 않는다. 페이지 세계에도 닿지 않는다.
    #[test]
    fn the_script_builds_nodes_without_html_strings_or_code_strings() {
        let s = script();
        for banned in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function", "setTimeout('", "wrappedJSObject", "<script"] {
            assert!(!s.contains(banned), "{banned}");
        }
        assert!(s.contains("createElement(") && s.contains("textContent"));
    }

    /// 세이프 브라우징 키가 없는 실행만 보안 화면에 손댄다: 설정 값으로 알리고, 크로미움 156 보안 화면의 구조(세 단추가 모두 있어야)를 찾아 두 단추만 막는다.
    #[test]
    fn the_safe_browsing_notice_is_driven_by_the_key_and_the_exact_security_page_structure() {
        let config = |s: &str| -> serde_json::Value {
            let start = s.find("const C = ").unwrap() + "const C = ".len();
            let end = start + s[start..].find(";\n").unwrap();
            serde_json::from_str(&s[start..end]).unwrap()
        };
        assert_eq!(config(&script())["safebrowsingAvailable"], true);
        let off = script_with(false);
        let c = config(&off);
        assert_eq!((&c["safebrowsingAvailable"], &c["sbCardId"]), (&json!(false), &json!(SB_CARD_ID)));
        assert_eq!((&c["sbOffTitle"], &c["sbOffDesc"]), (&json!(t::CHROME_SB_OFF_TITLE), &json!(t::CHROME_SB_OFF_DESC)));
        for want in ["querySelector('settings-privacy-page-index')", "querySelector('settings-security-page')", "getElementById('safeBrowsingRadioGroup')", "#safeBrowsingEnhanced", "#safeBrowsingStandard", "#safeBrowsingDisabled"] {
            assert!(off.contains(want), "{want}");
        }
        assert!(off.contains("if (C.safebrowsingAvailable) return;") && off.contains("linkCard(C.sbCardId, 'security'"));
        assert!(!off.contains("lockSb(none)"), "the no-protection button stays usable");
        // 상태만 보이는 항목(보안 칸)은 단추 없이 그린다
        assert!(SCRIPT.contains("if (b) row.append(crButton("));
    }

    /// 묶음 보안 설정이 켜진 크로미움 156(`settings-security-page-v2`)에서도 같은 안내 줄과 두 단추 막기가 적용되고, 켜고 끄는 스위치는 건드리지 않으며, HTML 글로 만들지 않는다.
    #[test]
    fn the_safe_browsing_guard_covers_both_legacy_and_bundled_security_pages() {
        let off = script_with(false);
        let guard = &off[off.find("const ensureSecurity = (index) => {").unwrap()..off.find("// ---- 앱과 주고받기 ----").unwrap()];
        for want in [
            "querySelector('settings-security-page')",
            "querySelector('settings-security-page-v2')",
            "getElementById('safeBrowsingRadioGroup')",
            "getElementById('safeBrowsingRow')",
            "#safeBrowsingRadioGroup > #standardProtectionButton",
            "#safeBrowsingRadioGroup > #enhancedProtectionButton",
            "if (C.safebrowsingAvailable) return;",
        ] {
            assert!(guard.contains(want), "{want}");
        }
        // 안내 줄은 두 화면 모두 같은 함수로 만든다(createElement + textContent, 이 파일 전체에 innerHTML이 없다)
        assert_eq!(guard.matches("linkCard(C.sbCardId, 'security', C.sbOffTitle, C.sbOffDesc)").count(), 2);
        assert_eq!(guard.matches("lockSb(").count(), 4);
        assert!(!guard.contains("innerHTML") && !off.contains("innerHTML"));
        // 켜고 끄는 스위치(`toggleButton`)와 묶음 라디오는 건드리지 않는다
        assert!(!guard.contains("toggleButton") && !guard.contains("securitySettingsBundle"));
        // 키가 있는 실행은 두 화면 모두 손대지 않는다: 함수가 첫 줄에서 끝난다
        assert!(guard.find("if (C.safebrowsingAvailable) return;").unwrap() < guard.find("settings-security-page-v2").unwrap());
    }

    /// 메뉴 항목과 안내 줄은 새 탭이 아니라 이 자리(크롬 설정 화면의 주소)로 간다.
    #[test]
    fn links_stay_in_place_and_out_of_chromes_menu_selector() {
        let s = script();
        assert!(!s.contains("_blank") && !s.contains("tabripple://"));
        assert!(s.contains("e.stopPropagation()") && s.contains("history.pushState(location.pathname"));
        assert!(s.contains("wrap.appendChild(a)") && s.contains("display:contents"));
        assert!(s.contains("setAttribute('role', 'menuitem')"));
    }

    #[test]
    fn section_urls() {
        assert_eq!(section_url(None), "chrome://settings/?tabripple");
        assert_eq!(memory_url(), "chrome://settings/?tabripple=memory");
        assert_eq!(section_url(Some("wipe")), "chrome://settings/?tabripple=wipe");
        // 툴바 프로필 단추 메뉴의 "기기 간 동기화"(크로미움 패치 0003)가 여는 주소
        assert_eq!(section_url(Some("sync")), "chrome://settings/?tabripple=sync");
        assert_eq!(section_url(Some("security")), "chrome://settings/?tabripple=security");
        assert!(is_chrome_settings(&section_url(Some("sync"))));
    }

    /// 칸 주소(`?tabripple=<id>`)는 칸 id 목록이 아니라 그려진 칸의 요소 id(`tabripple-<id>`)로 옮겨진다: 앱이 더하는 `sync` 칸도 같다.
    #[test]
    fn any_card_id_scrolls_to_its_card_element() {
        assert!(SCRIPT.contains("s.id = 'tabripple-' + c.id;"));
        assert!(SCRIPT.contains("section.querySelector('#tabripple-' + CSS.escape(target))"));
        assert!(SCRIPT.contains("s && s !== 'wipe' ? s : ''"));
    }

    /// 확인하는 주소는 크롬 설정 화면뿐이다.
    #[test]
    fn only_chrome_settings_urls_pass_the_frame_check() {
        for ok in ["chrome://settings/", "chrome://settings/?tabripple", "chrome://settings/performance", "chrome://settings/?search=x"] {
            assert!(is_chrome_settings(ok), "{ok}");
        }
        for bad in ["chrome://settings.evil/", "chrome://history/", "https://settings/", "tabripple://settings/", "chrome-untrusted://settings/", "chrome://user@settings/", "chrome://settings:1/", "", "about:settings"] {
            assert!(!is_chrome_settings(bad), "{bad}");
        }
    }
}
