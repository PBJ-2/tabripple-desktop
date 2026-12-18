//! 페이지 쪽에서 돌리는 작은 스크립트 문자열 모음. 전부 CDP로 **격리 세계**(`tabripple`)에 넣고, 동결 화면 HTML에는 스크립트가 없다.
//! 페이지 세계(페이지 스크립트가 도는 곳)에는 아무것도 심지 않는다: 격리 세계는 DOM만 같이 쓰고 전역·프로토타입은 따로라,
//! 페이지는 이 스크립트들을 볼 수도(전역 열거·`toString` 검사), 바꿀 수도(프로토타입 덮어쓰기) 없다.
//! 남은 이유:
//! - `METRICS`·`SCROLL_TO`·`REPLACE`·`REVIVE`: 스크롤 값·`location.replace`(기록 항목 교체)는 CDP 명령이 없다.
//! - `GUARD`·`TRACKER`: 입력 중인 폼은 DOM 값(사용자가 처음 건드리기 전의 값과의 차이)을 읽어야 안다. 닫힌 shadow root 안의 필드는
//!   JS로 찾을 수 없어 `input` 이벤트의 `composedPath()`로만 알 수 있다.
//! - `VIS_HOOK`: 탭 전환은 브라우저 수준 CDP 이벤트가 없어 문서가 알려 주는 `visibilitychange`를 격리 세계의 바인딩으로 받는다.
//! Web Audio·문서에 붙지 않은 미디어 요소·카메라 같은 캡처 스트림은 페이지 객체를 쥐지 않고 페이지 밖(CDP)에서 본다(`sense`).

/// 격리 세계 이름. `Page.createIsolatedWorld`와 `addScriptToEvaluateOnNewDocument`가 같은 이름을 써야 같은 세계다.
pub const WORLD: &str = "tabripple";
/// 보이기 상태가 바뀔 때 부르는 바인딩 이름. 격리 세계에만 놓인다(`Runtime.addBinding`의 `executionContextName`).
pub const VIS_BINDING: &str = "__trVis";

/// `us`: 사용자가 이 문서에서 스크롤·입력을 했다(`TRACKER`가 신뢰된 휠·터치·키·마우스 누름에서 켠다). 되살린 페이지의 스크롤 복원이 사용자와 다투지 않으려고 본다.
/// `ua`: 그중 컨트롤러가 되풀이한 눌림이 아닌 것만(덮개 아래에서 되풀이하는 눌림 `cover::REPLAY_PRESS`는 신뢰되지 않는 이벤트라 애초에 세지 않는다).
/// 되풀이한 뒤에 하는 일이 사용자와 다투지 않으려고 본다.
pub const METRICS: &str = "({href:location.href,x:Math.round(scrollX),y:Math.round(scrollY),vw:innerWidth,vh:innerHeight,\
dpr:devicePixelRatio,vis:document.visibilityState,ready:document.readyState,us:globalThis.__trUserScroll===true,ua:globalThis.__trUserActed===true})";

/// 창을 (x, y)로 옮긴다. 사이트가 `scroll-behavior: smooth`를 걸어 두어도(문서 사이트·부트스트랩) 애니메이션 없이 곧바로 간다:
/// 부드러운 스크롤은 그림이 그려져야 나아가므로 숨은 탭에서는 끝내 닿지 못하고, 보이는 탭에서도 로드가 끝난 뒤에야 닿았다.
pub const SCROLL_TO: &str = "((x,y)=>{scrollTo({left:x,top:y,behavior:'instant'});return {x:Math.round(scrollX),y:Math.round(scrollY)}})";

/// 동결 화면(우리 문서)에서 원래 주소·자리표시 주소로 옮긴다. 인자: `u`(갈 주소), `bases`(동결 화면 주소의 접두사 전부, `frozen_url::all_bases`).
/// 지금 최상위 문서가 동결 화면일 때만 옮기고 아니면 아무것도 하지 않고 `'navigated'`를 돌려준다: 이 스크립트는 컨트롤러가 정한 뒤 몇 ms 늦게 도착하므로
/// 그 사이 탭이 진짜 페이지로 갔으면(사용자·페이지의 이동) 그 페이지를 `u`로 덮어쓰면 안 된다. 확인과 이동이 한 스크립트 안이라 사이에 틈이 없다(`replace_script`와 같다).
pub const REVIVE: &str = "((u,bases)=>{const h=location.href;if(!Array.isArray(bases)||!bases.some((b)=>h.startsWith(b)))return 'navigated';location.replace(u);return 'ok'})";

/// `REVIVE`와 같되 우리 문서가 아닌 곳에서 옮긴다: 지금 주소가 `at` 그대로일 때만(양식 전송 결과의 GET이 오류여서 복사본으로 돌아올 때, 그 오류 문서에서).
pub const REVIVE_AT: &str = "((u,at)=>{if(location.href!==at)return 'navigated';location.replace(u);return 'ok'})";

/// 동결이 탭을 복사본으로 바꿀 때 새 복사본 문서에만 거는 새 문서 스크립트(격리 세계, `Inner::replace_with_swap`)의 본문.
/// 인자: `{ page, x, y, until, img, w, h }` — 복사본 화면 주소의 `?` 앞, 저장 위치, 이 시각(ms) 뒤에 만들어진 문서에서는 아무것도 하지 않는다,
/// 교체 직전에 찍은 뷰포트 그림(JPEG base64, 없으면 빈 문자열)과 그 CSS 크기.
///
/// 왜: 복사본 문서는 맨 위(스크롤 0)에서 그려지기 시작하고 그림(타일·오버레이)은 그 뒤에 하나씩 들어오며, 저장 위치로 가는 것은 로드가 끝난 뒤 컨트롤러가 한다(`go_home`).
/// 보이는 탭에서는 그 사이가 흰 화면·맨 위 화면으로 비쳤다(실측). `<html>`을 `visibility`로 숨겨 두면 그 대신 흰 화면이 한 번 나갔다(뿌리 배경은 숨지 않는다).
/// 그림이 다 올 때까지 첫 그림을 미루는 길도 없다: 렌더 차단(`<link rel=expect blocking=render>`)은 문서를 다 읽으면 풀리고 복사본 문서는 한 번에 온다(실측).
/// 어떻게: 파서가 `#p`(전체 페이지 판)를 만들자마자 저장 위치로 옮기고, 그림이 오기 전의 첫 그림부터 교체 직전의 뷰포트 그림을 맨 위에 붙여 둔다.
/// 그 그림은 `data:` 주소라 넣는 즉시 불러와진 상태이고(`decoding=sync`라 처음 그리는 프레임에 디코드되어 함께 그려진다), 사용자가 보던 화면과 같다.
/// 문서의 그림이 다 들어오면(`load`) 걷는다: 그 아래는 같은 자리의 같은 그림(오버레이)이다. 눌림·휠은 통과시킨다(입력 기록과 되살림 앵커가 받는다).
/// 그 전에 사용자가 스크롤·입력을 하면 바로 걷고, 그림이 끝내 다 오지 않아도 4초 뒤에는 걷는다. 걷을 때 창에 단 처리기와 타이머를 거두고 그림 데이터를 놓는다.
pub const SWAP_IN: &str = r#"((o) => {
  try {
    if (window !== top || location.href.split('?')[0] !== o.page || Date.now() > o.until) return;
    let cover = null, scrolled = false, done = false, bar = null, timer = 0;
    const place = () => {
      if (done) return;
      const de = document.documentElement;
      if (!scrolled && de && document.getElementById('p')) {
        scrolled = true;
        // 화면 위에 떠서 스크롤할 때만 보이는 스크롤 막대(맥 기본)는 이 스크롤에 한 번 나타났다 사라진다: 원래 페이지에는 없던 막대다. 옮기는 동안만 감춘다.
        // 늘 보이는 막대는 자리를 차지하므로 감추면 화면이 바뀐다: 그대로 둔다
        if (innerWidth - de.clientWidth === 0 && o.img) {
          bar = [de.style.getPropertyValue('scrollbar-width'), de.style.getPropertyPriority('scrollbar-width')];
          de.style.setProperty('scrollbar-width', 'none', 'important');
        }
        scrollTo({ left: o.x, top: o.y, behavior: 'instant' });
      }
      if (!o.img || !de) return;
      if (!cover) {
        cover = document.createElement('img');
        cover.alt = '';
        cover.decoding = 'sync';
        cover.draggable = false;
        cover.style.cssText = 'all:initial;display:block;position:fixed;left:0;top:0;width:' + o.w + 'px;height:' + o.h + 'px;z-index:2147483647;pointer-events:none;user-select:none';
        // 그림을 쓸 수 없으면(깨진 그림) 곧바로 걷는다: 깨진 그림 표시가 화면을 덮지 않게. 데이터도 놓아 다음 변경 때 다시 붙이지 않는다
        cover.addEventListener('error', () => { o.img = ''; if (cover) cover.remove(); }, { once: true });
        cover.src = 'data:image/jpeg;base64,' + o.img;
      }
      if (!cover.isConnected) de.appendChild(cover);
    };
    const mo = new MutationObserver(place);
    mo.observe(document, { childList: true, subtree: true });
    place();
    // 걷기: 문서의 그림이 다 들어왔다(`load`), 사용자가 먼저 스크롤·입력을 했다(고정된 그림이 움직이는 문서 위에 남지 않게), 또는 정해진 시간이 지났다
    const inputs = ['wheel', 'keydown', 'mousedown', 'touchstart'];
    const onInput = (e) => { if (e.isTrusted) end(false); };
    const onLoad = () => end(true);
    const end = (again) => {
      if (done) return;
      done = true;
      mo.disconnect();
      // 창에 단 처리기와 타이머를 거두고 그림을 놓는다: 남겨 두면 그 함수들이 떼어 낸 그림과 base64 데이터를 동결 화면이 열려 있는 내내 붙든다
      removeEventListener('load', onLoad);
      for (const t of inputs) removeEventListener(t, onInput, { capture: true });
      clearTimeout(timer);
      if (again) try { scrollTo({ left: o.x, top: o.y, behavior: 'instant' }); } catch (e) {}
      if (cover) cover.remove();
      cover = null;
      o.img = '';
      const de = document.documentElement;
      if (bar && de) { if (bar[0]) de.style.setProperty('scrollbar-width', bar[0], bar[1]); else de.style.removeProperty('scrollbar-width'); }
    };
    addEventListener('load', onLoad, { once: true });
    for (const t of inputs) addEventListener(t, onInput, { capture: true, passive: true });
    timer = setTimeout(() => end(false), 4000);
  } catch (e) {}
})"#;

/// 새 문서 스크립트로 걸 `SWAP_IN` 호출식. `img`: 뷰포트 그림(JPEG)과 그 CSS 크기(가로, 세로). 없으면 저장 위치로 옮기기만 한다.
pub fn swap_in_script(page: &str, x: i64, y: i64, until_ms: u64, img: Option<(&[u8], f64, f64)>) -> String {
    use base64::Engine;
    let (b64, w, h) = match img {
        Some((b, w, h)) => (base64::engine::general_purpose::STANDARD.encode(b), w, h),
        None => (String::new(), 0.0, 0.0),
    };
    let o = serde_json::json!({ "page": page, "x": x, "y": y, "until": until_ms, "img": b64, "w": w, "h": h });
    format!("({SWAP_IN})({o})")
}

/// HTML 복사본으로 연 동결 화면(`<base href>`가 있다)에서 안쪽 스크롤 상자들(`data-tr-sc`)을 동결 때의 자리로 맞춘다. 문서 스크롤은 `SCROLL_TO`가 맞춘다.
/// 이미지 복사본에는 그런 요소가 없어 아무 일도 하지 않는다. 맞춘 상자 수를 돌려준다.
pub const COPY_INNER_SCROLL: &str = r#"(() => {
  let n = 0;
  const walk = (root) => { for (const e of root.querySelectorAll('*')) { if (e.hasAttribute('data-tr-sc')) { const [sx, sy] = e.getAttribute('data-tr-sc').split(',').map(Number); e.scrollTo({ left: sx, top: sy, behavior: 'instant' }); n++; } if (e.shadowRoot) walk(e.shadowRoot); } };
  walk(document);
  return n;
})"#;

/// 요소를 다시 찾아갈 선택자: 안정돼 보이는 고유 id가 있으면 `#id`, 아니면 `:root > body:nth-of-type(1) > …` 구조 경로.
/// (React `useId`의 `:r1:`처럼 실행마다 달라지는 id는 쓰지 않는다.)
/// 열린 shadow root나 같은 출처 iframe 안의 요소는 바깥 요소의 선택자 뒤에 ` /shadow/ `(그 요소의 shadow root 안) 또는 ` /frame/ `(그 iframe의 문서 안)과
/// 그 안의 선택자를 잇는다(`#app /shadow/ main:nth-of-type(1)`, `:root > body:nth-of-type(1) > iframe:nth-of-type(1) /frame/ :root`). shadow root 안의 경로는
/// 그 root의 맨 위 요소부터 적고, id는 그 root 안에서 하나뿐일 때 쓴다. 되살린 문서에서는 `deepAt`이 같은 길을 따라간다(`pane_id_js`).
macro_rules! path_js {
    () => {
        r#"const path = (el) => {
    const local = (el, root) => {
      const parts = [];
      while (el && el.nodeType === 1 && el !== root.documentElement) {
        if (el.id && /^[A-Za-z][A-Za-z0-9_-]*$/.test(el.id) && root.querySelectorAll('#' + el.id).length === 1) { parts.unshift('#' + el.id); return parts.join(' > '); }
        let i = 1;
        for (let s = el.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === el.tagName) i++;
        parts.unshift(el.tagName.toLowerCase() + ':nth-of-type(' + i + ')');
        el = el.parentElement;
      }
      if (root.nodeType === 9) parts.unshift(':root');
      return parts.join(' > ');
    };
    let out = '';
    for (let n = 0; el && n < 8; n++) {
      const root = el.getRootNode();
      out = local(el, root) + out;
      if (root.host) { out = ' /shadow/ ' + out; el = root.host; continue; }
      let fe = null;
      try { fe = root !== document && root.defaultView ? root.defaultView.frameElement : null; } catch (e) {}
      if (!fe) break;
      out = ' /frame/ ' + out;
      el = fe;
    }
    return out;
  };"#
    };
}

/// 안쪽 스크롤 칸의 표지(`store::Pane::fp`: 태그·role·aria-label·앞 글자 48자를 섞은 FNV-1a 해시. 글자 자체는 밖으로 내지 않는다. `fk`: 태그·role만 섞은 해시)와,
/// 되살린 문서에서 그 칸 찾기(`findPane`): 고유한 id로 적힌 칸은 그 id가 지금도 하나뿐이고 크기(25% 또는 40px 안)와 종류(`fk`)가 맞으면 그것
/// (첫 글자는 새 항목이 붙으면 바뀌므로 보지 않는다). 구조 경로로 적힌 칸은 표지와 크기가 맞는 요소가 문서에 꼭 하나뿐일 때 그것(경로가 가리키는 요소든
/// 앞에 다른 요소가 끼어 자리를 옮긴 그 칸이든), 그 밖에는 null(건드리지 않는다). 동결 때 읽기와 되살린 뒤 찾기가 같은 코드를 쓴다.
/// 찾지 못한 까닭은 `paneWhy`에 남는다: `missing`(아직 없다: 늦게 그려지는 칸이면 기다려 볼 만하다)·`other`(그 id는 다른 요소다,
/// 똑같은 요소가 둘 이상이다, 문서가 너무 커 다 보지 못했다: 기다려도 소용없다).
/// shadow root·iframe 안의 칸(`path`)은 바깥 요소를 따라 그 뿌리를 찾은 뒤(`deepAt`: 아직 없으면 `missing`) 그 뿌리 안에서 같은 규칙으로 찾는다.
macro_rules! pane_id_js {
    () => {
        r#"const paneHash = (s) => {
    let h = 0x811c9dc5;
    for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193) >>> 0;
    return h.toString(16).padStart(8, '0');
  };
  const paneFp = (el) => {
    let t = '';
    try {
      // 글 마디마다 앞 256자만 이어 붙여 공백을 줄인다(한 마디가 아주 길어도 통째로 훑지 않는다. 쓰는 것은 앞 48자다)
      const w = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      for (let n = w.nextNode(), k = 0; n && t.length < 64 && k < 400; n = w.nextNode(), k++) t = (t + n.nodeValue.slice(0, 256)).replace(/\s+/g, ' ');
    } catch (e) {}
    return paneHash(el.tagName + '|' + (el.getAttribute('role') || '') + '|' + (el.getAttribute('aria-label') || '') + '|' + t.trim().slice(0, 48));
  };
  const paneKind = (el) => paneHash(el.tagName + '|' + (el.getAttribute('role') || ''));
  // 요소의 계산된 스타일(iframe 안의 요소는 그 문서의 창으로 계산한다)
  const gcs = (el) => (el.ownerDocument.defaultView || window).getComputedStyle(el);
  // 같은 출처 iframe의 문서 자체가 스크롤되는 것(그 iframe의 뷰포트): 그 문서의 `scrollingElement`. 크기는 요소의 상자가 아니라 iframe의 뷰포트다
  const frameRoot = (el) => { const d = el.ownerDocument; return d !== document && el === d.scrollingElement; };
  const box = (el) => {
    if (frameRoot(el)) { const w = el.ownerDocument.defaultView; return [w.innerWidth, w.innerHeight]; }
    const r = el.getBoundingClientRect();
    return [r.width, r.height];
  };
  // 선택자(`path`)가 가리키는 칸이 든 뿌리(문서·shadow root·iframe의 문서)와 그 안의 선택자. 바깥 요소나 그 shadow root·iframe 문서가 아직 없으면 null
  const deepAt = (s) => {
    const parts = String(s).split(/ \/(shadow|frame)\/ /);
    let root = document;
    for (let i = 0; i + 1 < parts.length; i += 2) {
      let host = null;
      try { host = root.querySelector(parts[i]); } catch (e) {}
      try { root = !host ? null : parts[i + 1] === 'shadow' ? host.shadowRoot : host.contentDocument; } catch (e) { root = null; }
      if (!root) return null;
    }
    return { root, sel: parts[parts.length - 1] };
  };
  const deepQ = (s) => { const at = deepAt(s); if (!at) return null; try { return at.root.querySelector(at.sel); } catch (e) { return null; } };
  let paneWhy = 'missing', paneLoose = false;
  const findPane = (p, loose) => {
    paneWhy = 'missing';
    paneLoose = false;
    const fit = (el) => {
      const [w, h] = box(el);
      return Math.abs(w - p.w) <= Math.max(40, p.w * 0.25) && Math.abs(h - p.h) <= Math.max(40, p.h * 0.25);
    };
    const same = (el) => !!el && !!p.fp && fit(el) && paneFp(el) === p.fp;
    const at = deepAt(p.sel);
    if (!at) return null;
    const root = at.root, sel = at.sel, doc = root.nodeType === 9 ? root : root.ownerDocument;
    let el = null;
    try { el = root.querySelector(sel); } catch (e) {}
    // body는 문서에 하나뿐이라 표지(앞 글자)를 보지 않고 크기만 본다(body 자신이 스크롤하는 앱 셸). 단 동결 때 body로 적힌 칸일 때만이다:
    // `#content` 같은 안쪽 칸의 id가 되살린 문서에서 body로 옮겨 갔다고 그 칸의 위치를 문서 전체에 적용하지 않는다(body로 적힌 칸은 body의 구조 경로이거나 종류 표지가 body다)
    if (el && el === document.body && fit(el) && (/^:root > body:nth-of-type\(\d+\)$/.test(p.sel) || (!!p.fk && p.fk === paneKind(el)))) return el;
    // iframe 문서의 스크롤도 그 문서에 하나뿐이다: 표지가 맞으면 그것이고, 달라졌으면(글이 바뀌는 문서) 문서를 다 불러온 뒤에야 대신 쓴다(`loose`).
    // iframe이 아직 처음의 빈 문서이면 표지가 달라 기다린다
    if (el && frameRoot(el) && fit(el)) {
      if (paneFp(el) === p.fp) return el;
      if (loose === true) { paneLoose = true; return el; }
      if (loose === false) paneWhy = 'later';
      return null;
    }
    const isId = /^#[A-Za-z][A-Za-z0-9_-]*$/.test(sel), byId = !!el && !!p.fp && !!p.fk && isId;
    if (byId && root.querySelectorAll(sel).length === 1 && fit(el) && paneKind(el) === p.fk) return el;
    if (isId && same(el)) return el;
    if (byId) paneWhy = 'other';
    const top = root.nodeType === 9 ? root.body : root;
    if (!p.fp || !top) return null;
    // 구조 경로로 적힌 칸(또는 id가 맞지 않는 칸): 표지와 크기가 맞는 요소가 문서에 꼭 하나뿐이어야 그 칸이다. 경로가 가리키는 요소가 맞아도,
    // 똑같은 요소가 하나 더 있으면(앞에 끼어든 같은 모양의 패널) 어느 것인지 알 수 없어 건드리지 않는다. 다 보지 못했으면(아주 큰 문서) 마찬가지다
    // 표지가 맞는 요소가 없고 경로가 가리키는 요소가 같은 종류(`fk`)·같은 크기의 스크롤 상자이면서 문서에 그런 것이 그것 하나뿐이면 그 칸이다: 앞 글자는 불러올 때마다
    // 달라질 수 있다(새 글이 위에 붙은 대화·소식 목록. 구조 경로로 적힌 칸의 앞 글자가 달라지면 칸을 못 찾아 위치가 맨 위로 돌아갔다).
    // 그런 요소가 둘 이상이면 어느 것인지 알 수 없어 건드리지 않는다(위의 "똑같은 요소가 둘" 규칙과 같다)
    // 실제로 스크롤할 범위가 있는 상자만 센다: 내용이 없는 빈 `overflow: auto` 패널은 스크롤러가 아니라서 다른 후보를 막지 않는다
    const scrolls = (c) => {
      const cs = gcs(c);
      return (/(auto|scroll|overlay)/.test(cs.overflowY) && c.scrollHeight > c.clientHeight + 1) || (/(auto|scroll|overlay)/.test(cs.overflowX) && c.scrollWidth > c.clientWidth + 1);
    };
    const kindFit = [];
    let hit = null;
    // 칸이 든 뿌리 안에서만 찾는다(shadow root·iframe 문서 안의 칸은 그 안에서 하나뿐이면 된다)
    const walk = doc.createTreeWalker(top, NodeFilter.SHOW_ELEMENT), t0 = performance.now();
    for (let c = walk.nextNode(), n = 1; c; c = walk.nextNode(), n++) {
      if (n > 20000 || ((n & 127) === 0 && performance.now() - t0 > 30)) { paneWhy = 'other'; return null; }
      if (!same(c)) {
        if (!isId && p.fk && paneKind(c) === p.fk && fit(c) && scrolls(c)) kindFit.push(c);
        continue;
      }
      if (hit) { paneWhy = 'other'; return null; }
      hit = c;
    }
    if (hit || isId || !p.fk || !el || !kindFit.includes(el)) return hit;
    if (kindFit.length > 1) { paneWhy = 'other'; return null; }
    // 같은 자리에 다른 요소가 잠깐 들어서 있을 수 있다(진짜 칸이 그리기 전에 같은 자리에 먼저 뜬 활동 목록): 문서를 다 불러온 뒤에야(`loose`) 대신 쓰고,
    // 쓴 뒤에도 `paneLoose`로 알려 호출한 쪽이 표지가 맞는 칸이 나타나는지 계속 찾게 한다. 아직이면 `later`(기다려 볼 만하다)
    if (loose === false) { paneWhy = 'later'; return null; }
    paneLoose = true;
    return el;
  };
  // 칸이 스크롤되는 범위 [가장 작은 값, 가장 큰 값]. 보통은 [0, 넘친 만큼]이고, 끝에서 시작하는 칸(새 글이 아래에 붙는 flex column-reverse 대화 목록,
  // 오른쪽에서 왼쪽으로 쓰는 글)은 [-넘친 만큼, 0]이다. 0에 있으면 -1로 옮겨 보아 어느 쪽인지 가린다(곧바로 되돌린다). 넘치지 않으면 null
  const paneSpan = (el, y) => {
    const k = y ? 'scrollTop' : 'scrollLeft', m = y ? el.scrollHeight - el.clientHeight : el.scrollWidth - el.clientWidth;
    if (!(m > 0)) return null;
    const v = el[k];
    let neg = v < 0;
    if (v === 0) {
      el.scrollTo(y ? { top: -1, behavior: 'instant' } : { left: -1, behavior: 'instant' });
      neg = el[k] < 0;
      if (neg) el.scrollTo(y ? { top: 0, behavior: 'instant' } : { left: 0, behavior: 'instant' });
    }
    return neg ? [-m, 0] : [0, m];
  };"#
    };
}

/// 동결 직전에 되살릴 때 돌려 놓을 상태를 읽는다(격리 세계). `store::Fidelity`와 같은 모양을 돌려준다.
/// - `history.state`: JSON으로 그대로 오가는 값(평범한 객체·배열·문자열·유한한 수·참거짓·null, 객체의 undefined 값은 빠진다)이고 256KB 이하일 때만.
///   Date·Map·클래스 객체처럼 JSON이 바꿔 버리는 값이 하나라도 있으면 통째로 버린다(틀린 값을 돌려 놓느니 안 돌려 놓는다).
/// - 안쪽 스크롤 요소: 스크롤된 요소 중 화면에 보이는 넓이가 가장 크고 화면의 1/4 이상을 차지하는 것 하나(창 스크롤은 따로 맞춘다).
/// - 안쪽 스크롤 칸들(`panes`, `store::Pane`): 스크롤 막대로 스크롤되고 보이는 부분이 40x40px 이상인 요소를 보이는 넓이가 큰 것부터 12개.
///   위치·문서에서 보이던 부분·더 스크롤할 수 있는 방향. 열린 shadow root 안의 요소와 같은 출처 iframe의 문서(그 문서 자체의 스크롤 포함)도 본다(`path`의 ` /shadow/ `·` /frame/ `).
/// - 멈춘 `<video>`·`<audio>`: 중간까지 보고 멈춘 것 4개까지. 주소가 http(s)이고 길이가 정해진 것만(MSE 플레이어의 `blob:` 주소는 로드마다 달라 맞출 수 없다).
///   맞출 수 없는 것이 중간에 멈춰 있으면 `GUARD`가 얼리지 않는다(`paused`): 여기서 기록하는 조건과 같아야 한다.
pub const CAPTURE_FIDELITY: &str = concat!(
    r#"(() => {
  "#,
    path_js!(),
    pane_id_js!(),
    r#"
  const out = { state: null, inner: null, videos: [], panes: [] };
  // 문서(뷰포트)가 아니라 body 자신이 스크롤하는 앱 셸이면 body. quirks 모드의 body는 문서 스크롤이라 아니다. `strict`: 실제로 스크롤 상자인지까지 본다
  // (뿌리 html의 overflow가 visible이면 body의 overflow는 뷰포트로 올라가 body는 스크롤 상자가 아니다: 높이가 100%인 보통 페이지가 칸으로 잡히지 않게)
  const scrollBody = (strict) => {
    const b = document.body;
    if (!b || b === document.scrollingElement) return null;
    if (strict) { const h = getComputedStyle(document.documentElement); if (h.overflowX === 'visible' && h.overflowY === 'visible') return null; }
    return b;
  };
  try {
    const plain = (v, d) => {
      if (d > 64) return false;
      if (v === null || typeof v === 'string' || typeof v === 'boolean') return true;
      if (typeof v === 'number') return Number.isFinite(v);
      if (Array.isArray(v)) { for (let i = 0; i < v.length; i++) if (!(i in v) || !plain(v[i], d + 1)) return false; return true; }
      if (typeof v !== 'object') return false;
      const p = Object.getPrototypeOf(v);
      if (p !== Object.prototype && p !== null) return false;
      return Object.keys(v).every((k) => v[k] === undefined || plain(v[k], d + 1));
    };
    const s = history.state;
    if (s !== null && s !== undefined && plain(s, 0)) {
      const j = JSON.stringify(s);
      if (j.length <= 262144) out.state = j;
    }
  } catch (e) {}
  try {
    const vw = innerWidth, vh = innerHeight;
    let best = null, area = 0;
    // 스크롤되는 것이 body 자체인 앱 셸(`html { overflow: hidden } body { height: 100%; overflow: auto }`)도 안쪽 칸이다. `body *`에는 body가 없어 빠졌다.
    // 문서가 스크롤되는 것(quirks 모드의 body 포함)은 창 스크롤이 맡는다: 그때는 body의 scrollTop이 창 스크롤이라 겹쳐 적지 않는다
    for (const el of [...(scrollBody(false) ? [document.body] : []), ...document.querySelectorAll('body *')]) {
      if (el.scrollTop <= 0 && el.scrollLeft <= 0) continue;
      const r = el.getBoundingClientRect();
      const a = Math.max(0, Math.min(r.right, vw) - Math.max(r.left, 0)) * Math.max(0, Math.min(r.bottom, vh) - Math.max(r.top, 0));
      if (a > area) { area = a; best = el; }
    }
    if (best && area >= vw * vh / 4) out.inner = { sel: path(best), x: Math.round(best.scrollLeft), y: Math.round(best.scrollTop) };
  } catch (e) {}
  try {
    // 안쪽 스크롤 칸(스크롤 막대로 스크롤되는 요소): 보이는 부분이 40x40px 이상인 것을 보이는 넓이가 큰 것부터 12개.
    // 보이는 부분: 칸을 자르는 조상(overflow가 visible이 아닌 것)들과 겹치는 곳, 그리고 고정 배치(fixed) 칸은 뷰포트, 아니면 문서 안. 잘려 안 보이는 부분이
    // 복사본에서 칸 자리(`frozen_page`의 `.pn`)가 되어 그 위를 지나는 페이지 스크롤을 가로채지 않게
    const vw = innerWidth, vh = innerHeight, de = document.documentElement;
    const docW = Math.max(de.scrollWidth, document.body ? document.body.scrollWidth : 0), docH = Math.max(de.scrollHeight, document.body ? document.body.scrollHeight : 0);
    // 부모 요소(shadow root의 맨 위 요소면 그 root의 주인)
    const up = (a) => a.parentElement || (a.parentNode && a.parentNode.host) || null;
    const frameOf = (d) => { try { return d.defaultView ? d.defaultView.frameElement : null; } catch (e) { return null; } };
    // 보이는 부분(이 문서의 뷰포트 좌표): 자르는 조상들과, 같은 출처 iframe 안이면 그 iframe의 뷰포트로 자르고 iframe 자리만큼 옮긴 뒤 바깥 문서에서 다시 본다
    const shown = (el, cs, r) => {
      let L = r.left, T = r.top, R = r.right, B = r.bottom, cur = el, fixed = cs.position === 'fixed';
      for (;;) {
        const d = cur.ownerDocument;
        // 고정 배치 요소는 그 위 조상의 overflow에 잘리지 않는다: 고정 배치 요소(자신이나 조상)까지만 본다
        for (let a = up(cur); a && !fixed && a !== d.body && a !== d.documentElement; a = up(a)) {
          const s = gcs(a);
          if (s.overflowX !== 'visible' || s.overflowY !== 'visible') {
            const q = a.getBoundingClientRect();
            if (s.overflowX !== 'visible') { L = Math.max(L, q.left); R = Math.min(R, q.right); }
            if (s.overflowY !== 'visible') { T = Math.max(T, q.top); B = Math.min(B, q.bottom); }
          }
          if (s.position === 'fixed') fixed = true;
        }
        if (d === document) break;
        const fe = frameOf(d), w = d.defaultView;
        if (!fe || !w) return [0, 0, 0, 0];
        L = Math.max(L, 0); T = Math.max(T, 0); R = Math.min(R, w.innerWidth); B = Math.min(B, w.innerHeight);
        const fr = fe.getBoundingClientRect(), ox = fr.left + fe.clientLeft, oy = fr.top + fe.clientTop;
        L += ox; R += ox; T += oy; B += oy;
        cur = fe;
        fixed = gcs(fe).position === 'fixed';
      }
      if (fixed) { L = Math.max(L, 0); T = Math.max(T, 0); R = Math.min(R, vw); B = Math.min(B, vh); }
      else { L = Math.max(L, -scrollX); T = Math.max(T, -scrollY); R = Math.min(R, docW - scrollX); B = Math.min(B, docH - scrollY); }
      return [L, T, R - L, B - T];
    };
    const found = [];
    // 렌더러를 동기로 붙잡는 일이라 양과 시간에 상한을 둔다: 요소 2만 개를 보거나 40ms가 지나면 그때까지 찾은 칸으로 끝낸다
    // (요소 목록을 통째로 만들지 않고 차례로 걷는다. 칸은 보통 문서 앞쪽의 배치 요소다).
    // 열린 shadow root와 같은 출처 iframe의 문서 안도 걷는다(앱이 주 스크롤 칸을 그 안에 두는 일이 많다). 상한은 모두 합쳐서다
    const walks = document.body ? [document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT)] : [];
    const t0 = performance.now();
    // body 자신이 스크롤 상자인 앱 셸이면 body가 첫 칸 후보다(걷기는 body의 자손부터 시작한다). iframe 문서 자체의 스크롤은 그 iframe 바로 뒤의 후보다
    let first = scrollBody(true);
    const next = () => {
      if (first) { const b = first; first = null; return b; }
      while (walks.length) {
        const el = walks[walks.length - 1].nextNode();
        if (!el) { walks.pop(); continue; }
        if (el.shadowRoot) walks.push(el.ownerDocument.createTreeWalker(el.shadowRoot, NodeFilter.SHOW_ELEMENT));
        if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
          let d = null;
          try { d = el.contentDocument; } catch (e) {}
          if (d && d.body) { walks.push(d.createTreeWalker(d.body, NodeFilter.SHOW_ELEMENT)); first = d.scrollingElement; }
        }
        return el;
      }
      return null;
    };
    for (let el = next(), n = 1; el; el = next(), n++) {
      if (n > 20000 || ((n & 127) === 0 && performance.now() - t0 > 40)) break;
      const sy = el.scrollHeight > el.clientHeight + 1, sx = el.scrollWidth > el.clientWidth + 1;
      if (!sy && !sx) continue;
      const cs = gcs(el), root = frameRoot(el);
      // iframe 문서 자체의 스크롤은 뷰포트라 overflow가 visible이어도 스크롤된다(뿌리 html이 visible이면 body의 값이 뷰포트로 올라간다). hidden·clip이면 사용자가 굴릴 수 없다
      const rootOvf = (k) => { const d = el.ownerDocument, h = gcs(d.documentElement)[k]; return h !== 'visible' || !d.body ? h : gcs(d.body)[k]; };
      const can = (k, s) => s && (root ? !/(hidden|clip)/.test(rootOvf(k)) : /(auto|scroll|overlay)/.test(cs[k]));
      const oy = can('overflowY', sy), ox = can('overflowX', sx);
      if ((!oy && !ox) || cs.visibility === 'hidden') continue;
      const [bw, bh] = box(el);
      const r = root ? { left: 0, top: 0, right: bw, bottom: bh, width: bw, height: bh } : el.getBoundingClientRect();
      if (r.width < 40 || r.height < 40) continue;
      const v = shown(el, cs, r);
      if (v[2] < 40 || v[3] < 40) continue;
      found.push({ el, r, v, oy, ox });
    }
    found.sort((a, b) => b.v[2] * b.v[3] - a.v[2] * a.v[3]);
    const d1 = (v) => (Number.isFinite(v) ? Math.round(v * 10) / 10 : 0);
    out.panes = found.slice(0, 12).map(({ el, r, v, oy, ox }) => ({
      sel: path(el), x: Math.round(el.scrollLeft), y: Math.round(el.scrollTop),
      rect: [d1(v[0] + scrollX), d1(v[1] + scrollY), d1(v[2]), d1(v[3])],
      // 위·아래·왼쪽·오른쪽으로 더 갈 수 있는가: 칸의 실제 범위로 본다(끝에서 시작하는 칸은 위·왼쪽이 음수 쪽이다)
      room: ((sx, sy) => [oy && !!sy && el.scrollTop > sy[0], oy && !!sy && el.scrollTop < sy[1] - 1, ox && !!sx && el.scrollLeft > sx[0], ox && !!sx && el.scrollLeft < sx[1] - 1])(paneSpan(el, false), paneSpan(el, true)),
      fp: paneFp(el), fk: paneKind(el), size: [d1(r.width), d1(r.height)],
    }));
  } catch (e) {}
  try {
    for (const v of document.querySelectorAll('video,audio')) {
      if (out.videos.length >= 4) break;
      const src = v.currentSrc || '';
      if (!v.paused || v.ended || !(v.currentTime > 0) || !Number.isFinite(v.duration) || v.srcObject || !/^https?:/.test(src)) continue;
      out.videos.push({ sel: path(v), src, t: v.currentTime });
    }
  } catch (e) {}
  return out;
})()"#
);

/// 네트워크 이벤트를 놓친 문서(새 탭의 첫 문서는 컨트롤러가 붙기 전에 요청이 나간다)가 디스크에 남겨도 되는 응답이었는지 브라우저 HTTP 캐시에 묻는다.
/// `only-if-cached`라 네트워크로 나가지 않는다. no-store 응답은 캐시에 저장되지 않으므로 캐시에 있으면 저장해도 되는 응답이다(`cached`).
/// 없으면 `miss`(모름), 서비스 워커가 있는 페이지는 요청이 워커를 거쳐 네트워크로 나갈 수 있어 묻지 않는다(`sw`).
pub const DOC_CACHE_PROBE: &str = r#"(async () => {
  if (navigator.serviceWorker && navigator.serviceWorker.controller) return 'sw';
  try {
    // 문서를 받아 온 주소(pushState로 주소가 바뀌었어도 캐시 항목은 처음 주소에 있다)
    const nav = performance.getEntriesByType('navigation')[0];
    const u = ((nav && nav.name) || location.href).split('#')[0];
    const r = await fetch(u, { cache: 'only-if-cached', mode: 'same-origin', credentials: 'include', redirect: 'manual' });
    const cc = r.headers.get('cache-control') || '';
    try { if (r.body) r.body.cancel(); } catch (e) {}
    if (!r.ok) return 'miss';
    return /(^|[\s,])no-store(\s*($|[,=]))/i.test(cc) ? 'no-store' : 'cached';
  } catch (e) { return 'miss'; }
})()"#;

/// 되살린 페이지에서 안쪽 스크롤과 멈춘 동영상 위치를 맞춘다(격리 세계, 맞을 때까지 여러 번 부른다). 각 항목의 결과를 돌려준다:
/// 안쪽 스크롤(`inner`와 안쪽 칸들 `panes`) `ok`(맞음)·`short`(아직 내용이 모자람)·`missing`(요소가 아직 없음)·`none`, 동영상 `ok`·`wait`·`missing`·`other`(다른 미디어)·`playing`(사용자가 이미 재생).
/// 사용자가 이 문서나 칸이 든 같은 출처 iframe 문서를 만졌으면 아무것도 맞추지 않고 `user: true`를 돌려준다.
/// 안쪽 칸(`store::Pane::find_json`)은 표지가 맞는 요소만 맞춘다(`findPane`): 맞는 요소가 없으면 `missing`이고 아무 요소도 건드리지 않는다.
/// `inner`도 표지가 있는 칸의 것이면(`find_json`의 모양) 같은 방법으로 찾고, 그 칸이라고 할 요소가 없으면 `other`다.
/// `loose`: 표지는 달라졌어도 경로가 가리키는 같은 종류·같은 크기의 칸을 대신 쓰는 것(`findPane`)을 허용하는가(문서를 다 불러온 뒤에만 참이다).
/// 아직이면 그런 칸은 건드리지 않고 `later`다. 대신 쓴 칸은 맞춰도 `ok`가 아니라 `loose`다: 표지가 맞는 칸이 나중에 나타날 수 있어 호출한 쪽이 계속 찾아야 한다.
pub const RESTORE_FIDELITY: &str = concat!(
    r#"((inner, videos, panes, loose) => {
  "#,
    pane_id_js!(),
    r#"
  const q = (s) => { try { return document.querySelector(s); } catch (e) { return null; } };
  const r = { inner: 'none', videos: [], panes: [], user: false };
  // 사용자가 이 문서나 같은 출처 iframe 안의 칸이 든 문서를 스크롤하거나 만졌으면(그 문서의 도구 `TRACKER`가 본다. iframe 문서의 입력은 이 문서의 도구가 보지 못한다)
  // 아무것도 쓰지 않고 알린다(`user`). 예전에는 칸을 먼저 맞춘 뒤에 읽어, 다시 맞추는 동안(`PANE_LATE`) iframe 안에서 사용자가 처음 굴린 것을 한 번 되돌렸다
  const frameUser = (sel) => {
    if (!/ \/frame\/ /.test(sel)) return false;
    const at = deepAt(sel), d = at && (at.root.nodeType === 9 ? at.root : at.root.ownerDocument);
    try { return !!(d && d.defaultView && d.defaultView.__trUserScroll === true); } catch (e) { return false; }
  };
  if (globalThis.__trUserScroll === true || (inner && frameUser(inner.sel)) || (panes || []).some((p) => frameUser(p.sel))) {
    r.user = true;
    return r;
  }
  const put = (el, p) => {
    if (!el) return 'missing';
    const off = () => Math.abs(el.scrollTop - p.y) > 2 || Math.abs(el.scrollLeft - p.x) > 2;
    if (off()) el.scrollTo({ left: p.x, top: p.y, behavior: 'instant' });
    return off() ? 'short' : 'ok';
  };
  // 안쪽 스크롤 요소가 표지가 있는 칸이기도 하면(`fp`) 선택자만 믿지 않고 그 표지로 찾는다(`findPane`): 구조 경로가 다른 요소를 가리키면 그 요소를 굴리지 않는다.
  // 그 칸이라고 할 요소가 없으면(`other`) 기다리지 않는다
  if (inner) {
    const el = inner.fp ? findPane(inner, loose === true) : deepQ(inner.sel);
    const s = !el && inner.fp && (paneWhy === 'other' || paneWhy === 'later') ? paneWhy : put(el, inner);
    r.inner = s === 'ok' && inner.fp && paneLoose ? 'loose' : s;
  }
  for (const p of panes || []) {
    const s = put(findPane(p, loose === true), p);
    r.panes.push(s === 'ok' && paneLoose ? 'loose' : paneWhy === 'later' ? 'later' : s);
  }
  for (const p of videos) {
    const v = q(p.sel);
    if (!v || (v.tagName !== 'VIDEO' && v.tagName !== 'AUDIO')) { r.videos.push('missing'); continue; }
    if (!v.currentSrc) { r.videos.push('wait'); continue; }
    if (v.currentSrc !== p.src) { r.videos.push('other'); continue; }
    if (!v.paused) { r.videos.push('playing'); continue; }
    if (Math.abs(v.currentTime - p.t) > 0.25) v.currentTime = p.t;
    r.videos.push(v.readyState >= 1 && Math.abs(v.currentTime - p.t) <= 0.25 ? 'ok' : 'wait');
  }
  return r;
})"#
);

/// 되살린 문서에서 안쪽 칸 하나(`store::Pane::find_json`, 표지가 맞는 것만: `findPane`)를 (x, y)로 맞춘다.
/// `ok`·`short`(내용이 모자라 거기까지 못 간다)·`missing`(아직 없다)·`other`(그 칸이라고 할 요소가 없다: 기다려도 소용없다).
/// (x, y)는 동결 때의 자리 + 휠이라 칸의 범위를 넘을 수 있다: 원점(0) 너머(내용이 생길 수 없는 쪽: 보통 칸은 음수, 끝에서 시작하는 칸은 양수)는 원점에 맞추고,
/// 반대쪽 끝 너머는 내용이 더 오면 닿을 수 있어 그대로 둔다(`short`). 칸이 아직 넘치지 않으면 어느 쪽인지 몰라 그대로 둔다.
/// `need`([x, y] 또는 null): (x, y)로 맞춘 뒤 칸이 이 자리까지도 갈 수 있어야 `ok`다(덮개가 떠 있는 동안 동결 때의 자리로 지키며, 휠이 간 자리에 닿을 만큼 내용이 왔는지 본다).
pub const PANE_PUT: &str = concat!(
    r#"((p, need) => {
  "#,
    pane_id_js!(),
    r#"
  const el = findPane(p);
  if (!el) return paneWhy;
  const aim =(t, s) => (!s ? t : s[0] < 0 ? Math.min(t, 0) : Math.max(t, 0));
  const sx = paneSpan(el, false), sy = paneSpan(el, true);
  const x = aim(p.x, sx), y = aim(p.y, sy);
  const off = () => Math.abs(el.scrollTop - y) > 2 || Math.abs(el.scrollLeft - x) > 2;
  if (off()) el.scrollTo({ left: x, top: y, behavior: 'instant' });
  if (off()) return 'short';
  const fits = (t, s) => { t = aim(t, s); return s ? t >= s[0] - 2 && t <= s[1] + 2 : Math.abs(t) <= 2; };
  if (need && (!fits(need[0], sx) || !fits(need[1], sy))) return 'short';
  return 'ok';
})"#
);

/// 되살린 문서의 첫 스크립트보다 먼저(격리 세계, `addScriptToEvaluateOnNewDocument`) 저장해 둔 `history.state`를 돌려 놓는 스크립트.
/// 기록 항목의 상태는 세계가 같이 쓴다: 격리 세계에서 `replaceState`해도 페이지의 첫 스크립트가 그 값을 읽는다(실측). 페이지 세계에는 흔적이 없다.
/// 원래 주소에 그대로 도착한 최상위 문서이고 아직 상태가 비어 있을 때만 한다(리다이렉트됐거나, 새로고침처럼 상태가 남아 있으면 건드리지 않는다).
pub fn restore_state_script(url: &str, state_json: &str) -> String {
    format!(
        "(()=>{{try{{if(window===top&&location.href==={}&&history.state===null)history.replaceState(JSON.parse({}),'')}}catch(e){{}}}})()",
        js_str(url),
        js_str(state_json)
    )
}

/// 필드의 지금 값을 문자열로: `GUARD`와 `TRACKER`가 같은 방식으로 비교하도록 한 곳에 둔다.
/// 비밀번호 칸(`<input type="password">`)은 값 대신 서명(`pwSig`: 길이와 서로 다른 32비트 해시 두 개)을 쓴다: 처음 값·마지막 값·전송 때 값·저장된 값으로
/// 격리 세계의 전역(`__trBase`·`__trLast`·`__trAct`·`__trSent`·`__trSaved`)에 남는 것이 비밀번호 그대로가 아니게 한다. 같은 값이면 같은 서명이라 비교는 그대로다.
/// 빈 값은 빈 문자열, 공백만 있는 값은 같은 길이의 공백이다(`trim()`으로 비었는지 가리는 비교가 그대로 맞는다).
/// "비밀번호 보기"가 칸의 `type`을 `text`로 바꿨다 되돌려도 같은 칸이다: 한 번이라도 `password`였던 칸은 창마다 하나인 `__trPw`에 기억해 두고(`TRACKER`가 문서를 불러올 때와 사용자가 누를 때
/// 미리 훑어 적는다) `type`이 바뀐 동안에도 서명으로 다룬다. 기억하지 않으면 보이는 동안의 값이 서명 대신 그대로 적혀, 바꾸지 않은 칸이 바뀐 것으로 보이고 평문이 남는다.
macro_rules! cur_js {
    () => {
        r#"const pwSig = (s) => {
    s = String(s == null ? '' : s);
    if (!s) return '';
    if (s.trim() === '') return ' '.repeat(s.length);
    let a = 0x811c9dc5, b = 5381;
    for (let i = 0; i < s.length; i++) { const c = s.charCodeAt(i); a = Math.imul(a ^ c, 0x01000193); b = Math.imul(b, 33) ^ c; }
    const hex = (h) => (h >>> 0).toString(16).padStart(8, '0');
    return 'pw:' + s.length + ':' + hex(a) + hex(b);
  };
  const pwFields = globalThis.__trPw || (globalThis.__trPw = new WeakSet());
  const isPw = (el) => {
    if (!el || el.tagName !== 'INPUT') return false;
    if (el.type === 'password') { pwFields.add(el); return true; }
    return pwFields.has(el);
  };
  const cur = (el) => {
    if (el.tagName === 'SELECT') return [...el.options].map((o) => o.selected).join();
    if (el.tagName === 'INPUT' && el.type === 'file') return [...(el.files || [])].map((f) => f.name + ':' + f.size).join();
    if (el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio')) return String(el.checked);
    if (isPw(el)) return pwSig(el.value);
    return 'value' in el ? el.value : (el.textContent || '');
  };"#
    };
}

/// 이 프레임의 입력·미디어 상태. 모든 프레임(iframe 포함)에서 프레임마다 따로 부른다(격리 세계: 요소의 값·재생 상태를 격리 세계의 게터로 읽어
/// 페이지가 프로토타입을 바꿔도 속지 않는다). 미디어는 이 프레임 문서(열린 shadow root 포함)에 붙은 `<audio>`·`<video>`만 본다:
/// 문서에 붙지 않은 요소와 Web Audio, 붙지 않은 캡처 스트림은 컨트롤러가 페이지 밖에서 본다(`sense`).
///
/// 입력: 사용자가 처음 건드리기 전의 값(`TRACKER`가 신뢰된 `beforeinput`·`keydown`·`paste`·`drop` 등에서 기록한다)과 지금 값이 다르면 입력 중이다.
/// `defaultValue`와 비교하지 않는다(React 같은 제어 컴포넌트는 `defaultValue`를 값에 맞춰 버리고, 미리 채워진 칸을 지운 것도 바뀐 것이다).
/// 전송(`submit`)은 그 뒤 문서가 다른 주소로 바뀌었는데(SPA 경로 전환) 칸이 전송 때 값 그대로일 때만 보낸 것으로 친다: 전송이 실패했을 수 있다.
///
/// 인자(`guard_opts`): `holdMs`(위치를 되돌릴 수 없는 멈춘 미디어를 이만큼 동안은 얼리지 않는다), `saves`(이 프레임의 쓰기 요청들, `writes::Writes::for_frame`).
/// 주소가 안 바뀌는 AJAX 저장은 저장이 확인될 때만 저장된 것으로 친다. 2xx 응답만으로는 분석 비콘·다른 프레임의 요청·200으로 오류를 알리는 서버를 가를 수 없으므로
/// 요청이 입력 중인 칸의 저장이라는 근거를 모두 요구한다: 같은 프레임·같은 출처에서 사용자의 마지막 편집 뒤에 나갔고, 응답이 2xx이고,
/// 본문(폼 인코딩·multipart·JSON)에 지금 입력 중인 칸의 값이 모두 실려 있다. 그 뒤 칸을 더 고치면 다시 입력 중이다. 근거가 하나라도 모자라면 지킨다.
///
/// 멈춘 미디어: 중간까지 보고 멈춘 `<video>`·`<audio>`는 `CAPTURE_FIDELITY`가 되돌릴 수 있는 것(최상위 문서의 일반 HTTP 주소, 길이가 정해진 것, 4개까지)만 얼려도 된다.
/// 나머지(`blob:`·MSE·라이브 스트림·iframe·shadow 안)는 멈춘 지 `holdMs`가 안 지났으면 얼리지 않는다(`paused`). 멈춘 시각은 `TRACKER`가 신뢰된 `pause` 이벤트에서 적고, 못 적었으면 처음 본 시각이다.
///
/// 재생 중인 미디어(`media`): 소리 나게 재생 중인 것, 살아 있는 스트림을 보여 주는 것, 그리고 소리 없이 재생 중인 영상(`watching`). 소리 없는 영상은
/// 탭이 숨어 크롬이 잠시 멈춘 것(탭이 다시 보이면 이어서 재생한다)도 재생 중으로 본다. 반복 재생·사용자가 건드린 적 없는 음소거 자동 재생·그려지지 않거나 아주 작은 영상은 꾸밈으로 보고 뺀다.
pub const GUARD: &str = concat!(
    r#"((opts) => {
  opts = opts || {};
  const holdMs = typeof opts.holdMs === 'number' ? opts.holdMs : 1800000;
  const base = globalThis.__trBase || new Map(), sent = globalThis.__trSent || new Map();
  const snap = globalThis.__trSnap, snapOn = globalThis.__trSnapOn === true;
  const SKIP = /^(button|submit|reset|image|range|color|hidden)$/;
  // `autosave`: 문서를 앱이 스스로 저장하는 편집기(`Settings::autosave_apps`). 면제는 편집기 자신의 문서(맨 위 프레임)에만 걸린다:
  // 부가 기능 창 같은 다른 프레임은 앱이 저장해 주는 내용이 아니므로 보통 규칙을 따른다.
  // `late`: 도구가 늦게 붙었고 그 전에 사용자가 이 문서를 만졌다(`LATE_ARM`).
  const autosave = opts.autosave === true && window === top, late = opts.late === true;
  const shown = (x) => x.getClientRects().length > 0;
  const textual = (el) => el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !/^(button|submit|reset|image|range|color|hidden|checkbox|radio|file)$/.test(el.type)) ||
    (el.isContentEditable && !('value' in el));
  // 사용자가 이 문서의 칸을 신뢰된 입력으로 고친 적이 있다(`TRACKER`의 `__trEditAt`). 단추나 링크를 눌러 사용자 활성만 생긴 것과 다르다
  const edited = (globalThis.__trEditAt || 0) > 0;
  const last = globalThis.__trLast || new WeakMap();
  const act = globalThis.__trAct;
  "#,
    cur_js!(),
    r#"
  // 이 문서를 연 탐색이 새로고침·뒤로/앞으로 가기인가: 크롬이 폼 값을 복원하는 건 이때뿐이다. 프레임마다 자기 탐색 종류가 있다(iframe도 따로 복원된다: 실측).
  // 탐색 항목이 없는 about:blank·srcdoc 프레임은 부모 문서를 따르고, 부모를 읽을 수 없으면 복원됐을 수 있다고 본다(입력을 놓치느니 막는다).
  let rest;
  const restorable = () => rest !== undefined ? rest : (rest = (() => {
    try {
      for (let w = window; ; w = w.parent) {
        const n = w.performance.getEntriesByType('navigation')[0];
        if (n) return n.type === 'reload' || n.type === 'back_forward';
        if (w === w.top) return false;
      }
    } catch (e) { return true; }
  })());
  // 사용자가 이 프레임을 건드린 적이 있다(끈적한 사용자 활성): 크롬은 이때만 이탈 확인 창을 띄운다. 처리기 유무는 컨트롤러가 CDP로 본다.
  // 신뢰된 입력으로만 켜지고 페이지는 켤 수 없다(페이지 세계에서 값을 꾸며도 격리 세계는 그대로 본다).
  const ua = navigator.userActivation;
  const active = !ua || ua.hasBeenActive;
  // 사용자가 이 문서에 글을 친 적이 있다(`TRACKER`의 `__trTyped`). 컨트롤러는 이때만 이탈 확인 처리기로 탭을 지킨다.
  // 도구가 늦게 붙었고 그 전에 사용자가 문서를 만졌으면(`late`) 그 사이에 쳤는지 알 수 없으므로 친 것으로 본다.
  const typed = globalThis.__trTyped === true || late;
  const saved = globalThis.__trSaved || (globalThis.__trSaved = new WeakMap());
  const fieldDirty = (el) => {
    // 저장이 확인된 뒤 값이 그대로다(`confirmed`): 입력 중이 아니다. 더 고치면 값이 달라져 다시 입력 중이 된다
    if (saved.has(el) && saved.get(el) === cur(el)) return false;
    const s = sent.get(el);
    if (s && s.url !== location.href && s.v === cur(el)) return false;
    if (el.tagName === 'INPUT' && el.type === 'file') return !!el.files && el.files.length > 0;
    // 문서를 앱이 스스로 저장하는 편집기(맨 위 프레임): 앱이 채운 칸(제목 칸·수식 입력줄·칸 편집기에 보이는 문서 내용)은 저장되는 내용이다. 입력 중인 것은 사용자가 친 글이
    // 아직 칸에 그대로 있고 처음 값과 다른 경우뿐이다(확정하면 앱이 칸을 다시 쓰거나 비워 마지막으로 친 값과 달라진다). 칸의 내용을 모두 지운 것도 처음 값과 다른 변경이다.
    // 보이지 않는 칸은 쓰는 중이 아니다(확정한 칸 편집기는 숨겨진다).
    if (autosave) {
      if (!base.has(el) || !shown(el)) return false;
      const l = last.get(el), v = cur(el);
      return l !== undefined && v === l && v !== base.get(el);
    }
    // 도구가 늦게 붙었고 그 전에 사용자가 문서를 만졌다: 그 사이에 친 글은 알 수 없다(제어 입력은 기본값도 따라 바뀐다). 그래서 보이는 글 칸에 글이 있으면(채워진 칸을 지운 것도) 입력 중으로 본다.
    // 늦게 붙은 도구가 적은 처음 값(`base`)은 깨끗하다는 증거가 못 된다: 사용자가 도구가 붙기 전에 쓴 글이 이미 들어 있는 칸을 도구가 붙은 뒤에 다시 누르면 그 글이 처음 값으로 적힌다.
    // 도구가 붙은 뒤 사용자가 칸을 건드려 처음 값(`base`)이 적혔다면, 지금 값이 그와 다른 것은(칸을 모두 지운 것 포함) 사용자의 변경이다: 비었다고 깨끗하게 보지 않는다.
    if (late && textual(el)) return shown(el) && ((base.has(el) && cur(el) !== base.get(el)) || String(cur(el)).trim() !== '' || ('defaultValue' in el && el.value !== el.defaultValue));
    if (base.has(el)) return cur(el) !== base.get(el);
    // 사용자가 처음 누르거나 키를 친 뒤(`TRACKER`의 `__trAct`가 그 순간의 값을 적어 둔다) 사이트가 바꾼 글 칸은 사용자가 고른 글일 수 있다(상용구 답장 단추).
    // 누르기 전에 사이트가 채운 값은 그대로 사이트의 것이다(검색 결과 화면의 검색칸).
    if (act && act.has(el) && textual(el)) { const v = String(cur(el)); if (v !== act.get(el) && v.trim() !== '') return true; }
    // 사용자가 건드린 적 없는 필드. `TRACKER`가 문서 시작부터 붙어 `load`까지 지켜봤으면(`snapOn`) 이벤트가 하나도 오지 않았다는 것이 믿을 만하므로
    // 이 필드의 기본값과의 차이는 사용자가 쓴 글이 아니다. 남는 경우는 세 가지다: 브라우저가 복원한 값, 사용자가 쓴 뒤 프레임워크가 필드를 새로 만들어 상태로 다시 채운 글,
    // 페이지 스크립트가 맞춘 상태(위키백과의 글꼴 설정 라디오, docs.python.org의 버전 선택 상자, reCAPTCHA가 채우는 숨은 응답 칸). 앞의 둘만 입력 중으로 본다.
    // 도구가 늦게 붙었거나 아직 불러오는 중이면(페이지가 먼저 이벤트를 막아 놨을 수 있다) 가리지 않고 모든 차이를 입력 중으로 본다.
    if (snapOn) {
      const choice = el.tagName === 'SELECT' || (el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio'));
      if (restorable() && snap.has(el)) {
        // 크롬은 autocomplete="off"인 칸(그런 폼의 칸 포함)을 복원하지 않는다: 이 칸의 값은 사이트가 채운 것이다(네이버 검색칸처럼)
        if (el.autocomplete === 'off' || (el.form && el.form.autocomplete === 'off')) return false;
        // 브라우저가 복원했을 수 있는 필드(새로고침·뒤로/앞으로 가기로 연 문서의, 파서가 만든 필드). 값은 비교하지 않는다: 복원이 `load` 직전·직후 어느 쪽에서 끝날지 정해져 있지 않다(실측으로 갈렸다).
        // 사용자가 보지도, 보이는 라벨로 누르지도 못하는 선택 상자·체크박스·라디오만 뺀다(스크립트가 맞춘 아마존의 숨은 재생 속도 선택 상자).
        // 숨겨 놓고 보이는 라벨로 고르게 한 라디오는 사용자가 고른 값이다. 글 칸과 달리 잃어도 클릭 한 번이지만 그 한 번도 사용자의 선택이다.
        if (choice && !shown(el) && ![...(el.labels || [])].some(shown)) return false;
      } else {
        // 브라우저가 복원할 수 없는 필드(복원 문서가 아니거나, `load` 뒤에 끼워 넣은 필드). 남는 건 사용자가 이 프레임을 건드린 뒤 쓴 글뿐이다:
        // 프레임워크는 필드를 새로 만들어 상태로 채운다(Vue `v-if`로 다음 단계에 갔다 돌아온 글 칸). 사용자 활성이 없으면 쓴 글일 수 없다.
        // 선택 상자·체크박스·라디오는 스크립트가 맞춘 값과 가를 수 없고(위키백과 라디오·docs.python 선택 상자), 보이지 않는 칸은 사용자가 쓸 수 없다(reCAPTCHA 숨은 칸·아마존 숨은 선택 상자).
        // 사용자 활성만으로는 부족하다: 단추나 링크를 누른 것은 칸에 글을 쓴 것이 아니다. 사이트가 스크립트로 채운 검색칸이 그 때문에 입력 중으로 보였다.
        // 이 문서에서 사용자가 칸을 고친 적이 있을 때(`edited`)만 칸을 새로 만들어 다시 채운 글일 수 있다.
        if (!active || !edited || choice || !shown(el)) return false;
      }
    } else if (!active && !restorable()) {
      // 도구가 문서 시작부터 지켜보지 못했어도: 사용자가 이 프레임을 건드린 적이 없고(신뢰된 입력이 한 번도 없었다) 복원된 문서도 아니면 글을 쓸 수 없었다.
      return false;
    }
    if (el.tagName === 'SELECT') {
      const o = [...el.options];
      if (!el.multiple && el.size <= 1 && !o.some((x) => x.defaultSelected)) { const f = o.find((x) => !x.disabled); return !!f && !f.selected; }
      return o.some((x) => x.selected !== x.defaultSelected);
    }
    if (el.tagName === 'INPUT') {
      if (el.type === 'checkbox' || el.type === 'radio') return el.checked !== el.defaultChecked;
      if (SKIP.test(el.type)) return false;
    }
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') return el.value !== el.defaultValue && el.value.trim() !== '';
    return el.isContentEditable && (el.textContent || '').trim() !== '';
  };
  // 소리가 나게 재생 중인 요소, 또는 살아 있는 스트림(카메라 미리보기·화상 통화 상대 화면)을 보여 주는 요소
  const audible = (m) => !m.paused && !m.ended && !m.muted && m.volume > 0 && m.readyState > 2 &&
    (m.tagName === 'AUDIO' || m.webkitAudioDecodedByteCount > 0);
  const liveSrc = (m) => { const s = m.srcObject; return !!s && typeof s.getTracks === 'function' && s.getTracks().some((t) => t.readyState === 'live'); };
  // 소리 없이 재생 중인 영상(음소거·볼륨 0·소리 트랙 없음): 강의·회의 녹화를 소리를 끄고 틀어 두는 사용자가 보고 있는 영상이다. 소리가 나지 않아도 재생 중인 영상은 지킨다.
  // 탭이 숨으면 크롬이 이런 영상을 멈췄다가 탭이 다시 보이면 이어서 재생한다(`TRACKER`의 `__trHidPause`): 그렇게 멈춘 영상도 재생 중이다.
  // 꾸밈 영상은 빼고 본다: 반복 재생(`loop`: 배경 영상·GIF 대신 쓰는 영상·화면 꺼짐 막기용 작은 영상), 사용자가 이 문서를 건드린 적 없이 음소거로 자동 재생된 것(광고·첫 화면 영상),
  // 화면에 그려지지 않거나 아주 작은 것.
  const hidPause = globalThis.__trHidPause;
  const playing = (m) => !m.paused && !m.ended && !m.error && m.readyState >= 1;
  const decorative = (m) => m.loop || (m.autoplay && m.muted && !active);
  const drawn = (m) => { const r = m.getBoundingClientRect(); return r.width >= 64 && r.height >= 36 && getComputedStyle(m).visibility !== 'hidden'; };
  const watching = (m) => m.tagName === 'VIDEO' && (playing(m) || (m.paused && !m.ended && !!hidPause && hidPause.get(m) === true)) && !decorative(m) && drawn(m);
  let dirty = globalThis.__trOpaque === true, media = false, paused = false, resumable = 0;
  const isTop = window === top, now = Date.now();
  const pauseAt = globalThis.__trPauseAt, seenAt = globalThis.__trPausedSeen || (globalThis.__trPausedSeen = new WeakMap());
  // 중간까지 보고 멈춘 미디어를 되살릴 때 위치를 되돌릴 수 있는가: `CAPTURE_FIDELITY`가 기록하는 조건과 같다(최상위 문서, 일반 HTTP 주소, 길이가 정해짐, 4개까지)
  const midway = (m, inDoc) => {
    if (!m.paused || m.ended || !(m.currentTime > 0)) return;
    if (inDoc && isTop && resumable < 4 && /^https?:/.test(m.currentSrc || '') && Number.isFinite(m.duration) && !m.srcObject) { resumable++; return; }
    const t = (pauseAt && pauseAt.get(m)) || seenAt.get(m) || (seenAt.set(m, now), now);
    if (now - t < holdMs) paused = true;
  };
  const dirtyEls = new Set();
  const walk = (root) => {
    for (const el of root.querySelectorAll('input,textarea,select')) if (fieldDirty(el)) { dirty = true; dirtyEls.add(el); }
    // 도구가 늦게 붙은 문서의 서식 편집기(contenteditable·role=textbox): 도구가 붙기 전에 쓴 글은 이벤트로도 알 수 없으므로 문서를 훑어 찾는다
    if (late) for (const el of root.querySelectorAll('[contenteditable],[role="textbox"]')) if (el.isContentEditable && fieldDirty(el)) { dirty = true; dirtyEls.add(el); }
    for (const el of root.querySelectorAll('video,audio')) { if (audible(el) || liveSrc(el) || watching(el)) media = true; midway(el, root === document); }
    for (const el of root.querySelectorAll('*')) if (el.shadowRoot) walk(el.shadowRoot);
  };
  walk(document);
  for (const el of [...base.keys()]) { if (!el.isConnected) base.delete(el); else if (fieldDirty(el)) { dirty = true; dirtyEls.add(el); } }
  // 이 프레임의 쓰기 요청(`opts.saves`: 같은 출처, 2xx 응답, 본문 포함)이 입력 중인 칸의 저장이었다고 믿을 만하면 칸을 저장된 것으로 적는다.
  // 믿을 근거는 모두 맞아야 한다: ① 사용자의 마지막 편집(`__trEditAt`)보다 늦게 나간 요청이다 ② 본문(폼 인코딩·multipart·JSON)에 지금 입력 중인 칸의 값이 모두 실려 있다
  // (값이 비어 있지 않은 칸이 하나도 없으면 맞출 것이 없어 믿지 않는다) ③ 문서가 닫힌 shadow root 입력을 가렸을 수 있다면(`__trOpaque`) 무엇이 저장됐는지 모른다.
  // 그 뒤 칸을 더 고치면 값이 달라져 다시 입력 중이 된다. 분석 요청은 칸의 값을 싣지 않으므로 풀지 못한다.
  const saves = Array.isArray(opts.saves) ? opts.saves : [];
  if (dirtyEls.size > 0 && saves.length > 0 && globalThis.__trOpaque !== true) {
    const norm = (x) => String(x).replace(/\r\n/g, '\n');
    // 본문을 값 조각으로 나눈다. 틀이 안 맞아 못 나누면 조각이 없어 믿지 않는다
    const pieces = (ct, body) => {
      const out = [];
      const add = (x) => { if (x !== undefined && x !== null) out.push(norm(x)); };
      const kind = String(ct || '').toLowerCase();
      const leaf = (v, d) => {
        if (d > 32) return;
        if (v !== null && typeof v === 'object') { for (const k of Object.keys(v)) leaf(v[k], d + 1); return; }
        add(v);
        // 값 안에 또 JSON이 든 경우(GraphQL variables 등)
        if (typeof v === 'string' && /^\s*[{[]/.test(v)) { try { leaf(JSON.parse(v), d + 1); } catch (e) {} }
      };
      try {
        if (kind.includes('json')) leaf(JSON.parse(body), 0);
        else if (kind.includes('multipart/form-data')) {
          const m = /boundary=("?)([^";]+)\1/i.exec(String(ct));
          if (m) for (const part of body.split('--' + m[2])) {
            const i = part.indexOf('\r\n\r\n');
            if (i < 0) continue;
            const fn = /filename="([^"]*)"/i.exec(part.slice(0, i));
            if (fn) { add(fn[1]); continue; }
            add(part.slice(i + 4).replace(/\r\n$/, ''));
          }
        } else if (kind.includes('x-www-form-urlencoded')) for (const kv of new URLSearchParams(body)) add(kv[1]);
        else add(body);
      } catch (e) {}
      return out;
    };
    // 칸마다 본문에 실려 있어야 하는 값: 목록의 각 항목은 "이 중 하나"
    const wanted = (el) => {
      if (el.tagName === 'SELECT') return [...el.options].filter((o) => o.selected && o.value !== '').map((o) => [o.value]);
      if (el.tagName === 'INPUT' && el.type === 'file') return [...(el.files || [])].map((f) => [f.name]);
      if (el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio')) return el.checked ? [[el.value, 'true']] : [];
      const v = 'value' in el ? el.value : (el.textContent || '');
      return v.trim() === '' ? [] : [[v]];
    };
    const need = [];
    for (const el of dirtyEls) need.push(...wanted(el));
    const editAt = globalThis.__trEditAt || 0;
    const has = (ps, alts) => alts.some((x) => ps.some((p) => p === norm(x) || p === norm(x).trim()));
    if (need.length > 0 && saves.some((s) => s && s.at >= editAt && s.origin === location.origin && need.every((alts) => has(pieces(s.ct, s.body), alts)))) {
      for (const el of dirtyEls) saved.set(el, cur(el));
      dirty = false;
    }
  }
  // 문서를 앱이 스스로 저장하는 편집기: 앱의 저장 표시(구글 문서 계열의 "저장 중…"·"저장되지 않은 변경사항"·"오프라인")가 아직 저장이 남았다고 하면 얼리지 않는다.
  // 표시를 찾지 못하면 판단하지 않는다(그때는 떠날 때 뜨는 이탈 확인 창이 막는다: 컨트롤러의 교체 확인).
  if (autosave && isTop) {
    const ind = document.querySelector('[id*="save-indicator"],[class*="save-indicator"],[class*="title-save"]');
    if (ind && /saving|unsaved|offline|저장 중|저장하는|저장되지|오프라인/i.test((ind.getAttribute('aria-label') || '') + ' ' + (ind.textContent || ''))) dirty = true;
  }
  // 편집기 iframe(designMode·contenteditable body)에 글이 있으면 이벤트를 놓쳤어도 입력 중으로 본다
  const b = document.body;
  if (window !== top && b && (document.designMode === 'on' || b.isContentEditable) && b.innerText.trim() !== '') dirty = true;
  // 앱·PWA 창(독립 창): 브라우저 탭이 아니다
  let app = false;
  try { app = isTop && matchMedia('(display-mode: standalone), (display-mode: minimal-ui), (display-mode: window-controls-overlay)').matches; } catch (e) {}
  return { dirty, media, active, typed, paused, app };
})"#
);

/// `GUARD`에 넘기는 인자(JSON): 멈춘 미디어를 붙들어 두는 시간(ms).
pub fn guard_opts(hold_ms: u64) -> String {
    serde_json::json!({ "holdMs": hold_ms }).to_string()
}

/// `guard_opts`와 같되 탭의 성격을 더한다: `autosave`(문서를 앱이 스스로 저장하는 편집기), `late`(도구가 늦게 붙었고 그 전에 사용자가 문서를 만졌다).
/// 둘 다 아니면 `guard_opts`와 같은 인자다.
pub fn guard_opts_for(hold_ms: u64, autosave: bool, late: bool) -> String {
    let mut o = serde_json::json!({ "holdMs": hold_ms });
    if autosave {
        o["autosave"] = true.into();
    }
    if late {
        o["late"] = true.into();
    }
    o.to_string()
}

/// `guard_opts`·`guard_opts_for`가 만든 인자에 `late`를 더한다(도구가 늦게 붙은 다른 프로세스 iframe).
pub fn guard_opts_late(opts: &str) -> String {
    let mut o: serde_json::Value = serde_json::from_str(opts).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(m) = o.as_object_mut() {
        m.insert("late".into(), true.into());
    }
    o.to_string()
}

/// 도구가 늦게 붙은 문서에서, 도구가 붙을 때까지 사용자가 이 문서를 만지지 않았는지 묻는다(격리 세계, `TRACKER`가 붙을 때 적어 둔 `__trFromStart`).
/// 사용자 활성은 신뢰된 입력으로만 켜지고 문서를 떠날 때까지 남으므로, 만진 적이 없으면 도구가 붙기 전에 친 글이 있을 수 없다.
/// (그래도 문서 시작부터 지켜본 것은 아니다: `snapOn`은 켜지지 않아 `GUARD`는 값의 차이를 가리지 않고 입력 중으로 본다.)
/// `from-start`(만진 적 없다)·`touched`(그 전에 만졌다: 그 사이에 친 글을 알 수 없다)·`nohook`(도구가 이 문서에 없다).
pub const FROM_START: &str = "(() => globalThis.__trBase ? (globalThis.__trFromStart === true ? 'from-start' : 'touched') : 'nohook')()";

/// 사용자가 이 문서를 누르거나 키를 친 횟수(격리 세계, `TRACKER`의 `__trInputs`). 도구가 이 문서에 없으면 null.
pub const INPUTS: &str = "(() => globalThis.__trBase && globalThis.__trDoc === document ? (globalThis.__trInputs || 0) : null)()";

/// 이 문서가 화면 대부분이 `<canvas>`인 편집기인가(`policy::editor_skip`): 보이는 캔버스가 뷰포트의 절반 넘게 덮고, 창 자체는 스크롤되지 않는다
/// (구글 시트·문서, 피그마처럼 앱이 안쪽에서 자리를 쥐는 화면). 창이 스크롤되는 페이지는 위쪽에 큰 캔버스 장식이 있어도 아니다.
/// 덮은 넓이는 뷰포트로 자른 보이는 캔버스 상자들의 합집합 넓이다(상자 가장자리로 좌표를 나눠 칸마다 더한다. 큰 것부터 32개까지만 본다).
/// 겹쳐 쌓은 캔버스(차트의 여러 층)를 넓이마다 더하면 뷰포트의 30%를 덮는 두 층이 60%로 셈해져 대시보드가 편집기가 됐고,
/// 그 뒤에 쓴 6×6 점 세기는 가운데 놓인 70%×80% 편집기 캔버스(56%)를 놓치고 위 55%를 패널이 차지한 아래의 차트(45%)를 편집기로 보았다.
/// 상자로만 보고 맞히기(`elementsFromPoint`)는 쓰지 않는다: 맞히기는 `pointer-events: none`인 캔버스(입력을 위의 칸이 받는 편집기)를 건너뛴다.
pub const CANVAS_APP: &str = r#"(() => {
  const vw = innerWidth, vh = innerHeight;
  if (!vw || !vh) return false;
  const se = document.scrollingElement || document.documentElement;
  if (!se || se.scrollHeight > vh * 1.05) return false;
  let boxes = [];
  for (const c of document.querySelectorAll('canvas')) {
    if (c.checkVisibility && !c.checkVisibility({ visibilityProperty: true, opacityProperty: true })) continue;
    const r = c.getBoundingClientRect();
    const l = Math.max(0, r.left), t = Math.max(0, r.top), rr = Math.min(vw, r.right), b = Math.min(vh, r.bottom);
    if (rr > l && b > t) boxes.push([l, t, rr, b]);
  }
  const size = (q) => (q[2] - q[0]) * (q[3] - q[1]);
  boxes = boxes.sort((p, q) => size(q) - size(p)).slice(0, 32);
  const xs = [...new Set(boxes.flatMap((q) => [q[0], q[2]]))].sort((p, q) => p - q);
  let area = 0;
  for (let i = 0; i + 1 < xs.length; i++) {
    const x0 = xs[i], x1 = xs[i + 1];
    const spans = boxes.filter((q) => q[0] <= x0 && x1 <= q[2]).map((q) => [q[1], q[3]]).sort((p, q) => p[0] - q[0]);
    let cov = 0, top = 0, bottom = 0;
    for (const [a, b] of spans) {
      if (a > bottom) { cov += bottom - top; top = a; bottom = b; }
      else if (b > bottom) bottom = b;
    }
    area += (cov + bottom - top) * (x1 - x0);
  }
  return area * 2 >= vw * vh;
})()"#;

/// `guard_opts`가 만든 인자에 프레임 `frame`의 쓰기 요청들(`saves`, 각 항목에 `frame`이 든 JSON)을 붙인 `GUARD` 호출식.
/// 요청이 없으면 인자를 그대로 쓴다.
pub fn guard_expr(opts: &str, saves: &[serde_json::Value], frame: &str) -> String {
    let mine: Vec<&serde_json::Value> = saves.iter().filter(|s| s.get("frame").and_then(serde_json::Value::as_str) == Some(frame)).collect();
    if mine.is_empty() {
        return format!("({GUARD})({opts})");
    }
    let mut o: serde_json::Value = serde_json::from_str(opts).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(m) = o.as_object_mut() {
        m.insert("saves".into(), serde_json::Value::Array(mine.into_iter().cloned().collect()));
    }
    format!("({GUARD})({o})")
}

/// 동결 직전 확인과 교체를 한 번에: 사이에 상태가 바뀔 틈이 없다.
/// 이탈 확인 처리기(beforeunload)는 페이지 안에서 알 수 없어 컨트롤러가 바로 앞에서 CDP로 확인한다(`Inner::guard_skip`, 사용자가 글을 친 문서만).
/// 그 사이에 생긴 처리기나 글을 치지 않았는데도 묻는 처리기가 창을 띄우면 컨트롤러가 "머물기"로 닫는다(`Inner::replace_with`).
///
/// `opts`: `guard_opts`가 만든 `GUARD` 인자. `assign`이면 기록 항목을 바꾸지 않고 새 항목으로 이동한다(양식 전송(POST)의 결과 문서: 원래 항목이 남아야
/// 되살릴 때 크롬의 "양식 다시 제출 확인"으로 돌아갈 수 있다).
pub fn replace_script(expect_url: &str, to: &str, opts: &str, assign: bool) -> String {
    let go = if assign { "location.assign(to)" } else { "location.replace(to)" };
    format!(
        "((expect,to)=>{{if(document.visibilityState!=='hidden')return 'became-active';if(location.href!==expect)return 'navigated';\
const g=({GUARD})({opts});if(g.media)return 'media';if(g.dirty)return 'form-input';if(g.paused)return 'paused-media';if(g.app)return 'app-window';\
{go};return 'ok'}})({},{})",
        js_str(expect_url),
        js_str(to)
    )
}

/// 컨트롤러가 `Runtime.evaluate`로 보낸 식의 이름(진단 로그용, `navlog`). 식의 내용은 남기지 않으려고 이름 표만 돌려준다: 아는 스크립트면 그 이름, 아니면 `other`.
/// 큰 글을 훑지 않도록 짧은 식은 앞머리로, 긴 식은 첫 몇 백 글자 안의 표지로 가른다.
pub fn script_name(expr: &str) -> &'static str {
    let head: &str = match expr.char_indices().nth(400) {
        Some((i, _)) => &expr[..i],
        None => expr,
    };
    // 함수식은 `call_top`이 `(f)(인자)`로 감싸 보내므로 앞머리의 괄호 수가 다르다: 표지는 `contains`로 본다
    if expr == METRICS {
        "metrics"
    } else if head.contains("(u,bases)=>{const h=location.href;") {
        "revive"
    } else if head.contains("(u,at)=>{if(location.href!==at)") {
        "revive-at"
    } else if head.contains("(expect,to)=>{") {
        "freeze-replace"
    } else if head.contains("(href, to) => { if (location.href !== href)") {
        "load-in-place"
    } else if head.contains("(x,y)=>{scrollTo(") {
        "scroll-to"
    } else {
        "other"
    }
}

pub fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// 격리 세계에서 문서마다 한 번: 사용자가 필드를 처음 건드리기 전의 값, 닫힌 shadow root 필드, 전송된 폼을 기억한다.
pub const TRACKER: &str = concat!(
    r#"(() => {
  const isField = (o) => o.tagName === 'INPUT' || o.tagName === 'TEXTAREA' || o.tagName === 'SELECT' || o.isContentEditable;
  "#,
    cur_js!(),
    r#"
  // 이 문서의 열린 shadow root(문서마다, `arm`). 누를 때마다 문서 전체를 `querySelectorAll('*')`로 훑어 찾지 않는다: 노드가 5만 5천 개인 페이지에서 누름마다 11ms 멈추고
  // 그 쓰레기 수거가 다음 휠을 24ms 늦췄다. 파서가 문서를 다 만들면(DOMContentLoaded, 늦게 붙었으면 붙을 때) 한 번 다 훑고(`watch`), 그 뒤로는 문서와 아는 shadow root마다 건
  // MutationObserver가 새로 들어온 노드의 갈래만 보고 그 안의 shadow root(와 그 안의 비밀번호 칸)를 더한다. 파서가 도는 동안에는 지켜보지 않는다: 파서가 넣는 노드마다 기록이 생겨
  // 큰 페이지의 DOMContentLoaded가 두 배로 늦어졌다(86→178ms). 그동안의 누름은 예전처럼 문서를 다 훑는다. 들어온 뒤에 붙인 shadow root는 그 안을 누를 때 이벤트 경로에서 더한다(`scanPw`).
  // 목록은 전역(`__trRoots`)에 둔다: 새 탭의 첫 문서는 빈 초기 문서의 창을 이어 써서, 앞서 건 리스너(앞선 실행의 닫힘)가 새 문서의 목록을 읽어야 한다.
  // `playing`: 재생을 시작한 영상(`videos`). 미디어 이벤트는 shadow root 밖으로 나오지 않으므로 아는 shadow root마다 듣는다
  const R = () => globalThis.__trRoots;
  const onPlay = (e) => { const v = e.target; if (e.isTrusted && v && v.tagName === 'VIDEO' && R()) R().playing.add(v); };
  const addRoot = (r) => {
    const { roots, mo } = R();
    if (roots.has(r)) return;
    roots.add(r);
    if (mo) mo.observe(r, { childList: true, subtree: true });
    r.addEventListener('play', onPlay, true);
    r.addEventListener('playing', onPlay, true);
    for (const el of r.querySelectorAll('input[type="password"]')) if (el.type === 'password') pwFields.add(el);
    for (const h of r.querySelectorAll('*')) if (h.shadowRoot) addRoot(h.shadowRoot);
  };
  // 새로 들어온 노드의 갈래: 비밀번호 칸과 shadow root를 적는다
  const added = (n) => {
    if (n.nodeType !== 1) return;
    if (n.shadowRoot) addRoot(n.shadowRoot);
    if (n.tagName === 'INPUT' && n.type === 'password') pwFields.add(n);
    if (!n.firstElementChild) return;
    for (const el of n.querySelectorAll('*')) {
      if (el.shadowRoot) addRoot(el.shadowRoot);
      else if (el.tagName === 'INPUT' && el.type === 'password') pwFields.add(el);
    }
  };
  // 지켜보기 시작: 문서를 한 번 다 훑어 shadow root와 재생 중인 영상(도구가 늦게 붙었을 수 있다)을 적고, 그 뒤로 들어오는 노드를 본다
  const watch = () => {
    const st = R();
    if (st.mo) return;
    // 이미 문서에 붙어 있는 요소에 나중에 `attachShadow`를 부르면 노드 추가 기록이 없다: 변화가 있을 때만 2초에 한 번, 페이지가 놀 때만(재촉하지 않는다) 문서를 다 훑어 그런 shadow root를 더한다. 누름 길에서는 훑지 않는다
    let walkAt = -1e9, walkWait = false;
    const walkAll = () => {
      walkWait = false; walkAt = performance.now();
      if (R() !== st) return;
      const walk = (r) => { for (const h of r.querySelectorAll('*')) if (h.shadowRoot) { addRoot(h.shadowRoot); walk(h.shadowRoot); } };
      walk(document);
    };
    const schedWalk = () => {
      if (walkWait) return;
      walkWait = true;
      setTimeout(() => { if (typeof requestIdleCallback === 'function') requestIdleCallback(walkAll); else walkAll(); }, Math.max(0, 2000 - (performance.now() - walkAt)));
    };
    st.mo = new MutationObserver((recs) => { for (const rec of recs) for (const n of rec.addedNodes) added(n); schedWalk(); });
    st.mo.observe(document, { childList: true, subtree: true });
    for (const r of st.roots) st.mo.observe(r, { childList: true, subtree: true });
    for (const h of document.querySelectorAll('*')) if (h.shadowRoot) addRoot(h.shadowRoot);
    for (const r of liveRoots()) for (const v of r.querySelectorAll('video')) if (!v.paused && !v.ended) st.playing.add(v);
  };
  // 문서와 아직 문서에 붙어 있는 shadow root(떨어진 것은 놓는다: 다시 붙으면 MutationObserver가 다시 더한다). 아직 지켜보지 않으면(파서가 도는 중) 문서를 다 훑는다
  const liveRoots = () => {
    const out = [document], st = R();
    if (!st.mo && document.readyState !== 'loading') watch();
    if (!st.mo) {
      const walk = (r) => { for (const h of r.querySelectorAll('*')) if (h.shadowRoot) { out.push(h.shadowRoot); walk(h.shadowRoot); } };
      walk(document);
      return out;
    }
    for (const r of st.roots) if (r.host.isConnected) out.push(r); else st.roots.delete(r);
    return out;
  };
  // 열린 shadow root 안까지 지금 있는 `type="password"` 칸을 기억한다(`isPw`). 이벤트(`e`)가 지나온 shadow root는 먼저 더한다
  const scanPw = (e) => {
    if (e) for (const n of e.composedPath()) if (n.nodeType === 11 && n.host) addRoot(n);
    for (const r of liveRoots()) for (const el of r.querySelectorAll('input[type="password"]')) if (el.type === 'password') pwFields.add(el);
  };
  // 문서가 다 불러와졌을 때 이미 있던 필드(열린 shadow root 포함): 브라우저는 파서가 만든 필드만 복원하므로 `GUARD`가 복원 대상을 가르는 데 쓴다.
  // 문서마다 새로 적는다: 첫 탐색은 빈 초기 문서의 창을 이어 써서 같은 세계의 전역이 남아 있을 수 있다(실측: 새 탭의 첫 문서에서 `load` 처리기가 안 걸렸다).
  // 도구가 이미 다 불러온 문서에 늦게 붙었는데 그 전에 사용자가 문서를 만졌다면(`__trFromStart`가 거짓) 그 사이의 입력을 알 수 없으므로 `__trSnapOn`을 켜지 않는다(`GUARD`는 그때 가리지 않는다).
  const arm = () => {
    const snap = new WeakSet();
    globalThis.__trSnap = snap; globalThis.__trSnapOn = false; globalThis.__trDoc = document; globalThis.__trUserScroll = false; globalThis.__trUserActed = false; globalThis.__trEditAt = 0; globalThis.__trAct = null;
    globalThis.__trTyped = false; globalThis.__trInputs = 0;
    const take = () => {
      for (const r of liveRoots()) for (const el of r.querySelectorAll('input,textarea,select')) snap.add(el);
      scanPw(null);
    };
    // 이 문서의 shadow root 목록: 파서가 끝나면(이미 끝났으면 지금) 지켜보기 시작한다
    if (R() && R().mo) R().mo.disconnect();
    const roots = { roots: new Set(), mo: null, playing: new Set() };
    globalThis.__trRoots = roots;
    if (document.readyState === 'loading') addEventListener('DOMContentLoaded', () => { if (R() === roots) watch(); }, true);
    else watch();
    // 이미 있는 비밀번호 칸을 지금 적어 둔다: 사용자가 쓰기도 전에 "비밀번호 보기"를 눌러 `type`이 바뀌어도 그 칸이 비밀번호 칸이었음을 안다
    scanPw(null);
    // 이 도구가 붙을 때까지 사용자가 문서를 만진 적이 없다(사용자 활성은 신뢰된 입력으로만 켜지고 문서를 떠날 때까지 남는다)면 그 전에 친 글이 있을 수 없다.
    // 컨트롤러가 늦게 붙은 탭의 표시를 풀지 가릴 때 읽는다(`FROM_START`). `snapOn`은 그래도 켜지 않는다: 늦게 붙은 도구는 페이지의 리스너보다 뒤에 걸려
    // 페이지가 입력 이벤트를 먼저 막을 수 있으므로(`stealth_tamper`) 이벤트가 하나도 안 왔다는 것을 믿을 수 없다.
    const ua = navigator.userActivation;
    globalThis.__trFromStart = !!ua && !ua.hasBeenActive;
    if (document.readyState !== 'complete') addEventListener('load', () => { if (globalThis.__trSnap === snap) { take(); globalThis.__trSnapOn = true; } }, true);
  };
  if (globalThis.__trBase) { if (globalThis.__trDoc !== document) arm(); return; }
  const base = new Map(), sent = new Map(), last = new WeakMap();
  globalThis.__trBase = base; globalThis.__trSent = sent; globalThis.__trLast = last;
  arm();
  // 이벤트가 가리키는 필드(라벨이면 그 라벨의 필드, 편집기 안쪽이면 편집 영역 전체)
  const fieldOf = (e) => {
    let o = e.composedPath()[0];
    if (!o || o.nodeType !== 1) return null;
    if (!isField(o)) { const l = o.closest && o.closest('label'); o = l && l.control && isField(l.control) ? l.control : null; }
    while (o && o.parentElement && o.parentElement.isContentEditable) o = o.parentElement;
    return o;
  };
  // 값이 바뀌기 전에 오는 신뢰된 이벤트마다: 처음 보는 필드면 지금 값을 처음 값으로 적어 둔다
  // 사용자가 필드를 마지막으로 건드린 시각(`__trEditAt`): 이보다 먼저 나간 요청은 지금 입력 중인 값의 저장일 수 없다(`GUARD`의 `saves`)
  // 누르기 전에도 훑는다: 나중에 생긴 비밀번호 칸의 "보기" 단추를 누르면 그 클릭이 `type`을 바꾸기 전에 칸을 적어 둔다
  // 훑는 것은 사용자의 누름 한 번(pointerdown과 뒤따르는 mousedown은 한 번으로 친다)과, 글 칸 밖에서 친 Enter·스페이스(단추·체크박스를 누르는 키)뿐이다.
  // 시간으로 건너뛰지 않는다: "보기" 단추가 칸과 다른 shadow root에 있고 칸이 방금 생겼어도 그 누름 때 찾는다. 문서 전체를 훑지 않고 아는 shadow root만 본다(`roots`)
  let pwScanAt = -1;
  const scanGesture = (e) => {
    if (e.type === 'mousedown' && e.timeStamp - pwScanAt < 50) return;
    pwScanAt = e.timeStamp;
    scanPw(e);
  };
  const typing = (o) => !!o && (o.tagName === 'TEXTAREA' || o.isContentEditable || (o.tagName === 'INPUT' && !/^(button|submit|reset|image|checkbox|radio|file|range|color)$/.test(o.type)));
  const pressKey = (e) => (e.key === 'Enter' || e.key === ' ') && !typing(e.composedPath()[0]);
  const seen = (e) => { if (!e.isTrusted) return; if (e.type === 'pointerdown' || e.type === 'mousedown' || (e.type === 'keydown' && pressKey(e))) scanGesture(e); const o = fieldOf(e); if (o) { globalThis.__trEditAt = Date.now(); if (!base.has(o)) base.set(o, cur(o)); } };
  for (const t of ['beforeinput', 'keydown', 'paste', 'cut', 'drop', 'compositionstart', 'pointerdown', 'mousedown']) addEventListener(t, seen, true);
  // 바뀌기 전 이벤트를 못 받은 채 값이 바뀐 경우의 대비: 기본값을 처음 값으로 쓴다
  const initial = (el) => {
    if (el.tagName === 'SELECT') return [...el.options].map((o) => o.defaultSelected).join();
    if (el.tagName === 'INPUT' && el.type === 'checkbox') return String(!el.checked);
    if (el.tagName === 'INPUT' && el.type === 'radio') return String(el.defaultChecked);
    if (el.tagName === 'INPUT' && el.type === 'file') return '';
    // 비밀번호 칸은 `cur`와 같은 서명으로(값 그대로 남기지 않는다)
    if (isPw(el)) return pwSig(el.defaultValue);
    return 'value' in el ? el.defaultValue : '';
  };
  // 닫힌 shadow root 안에서 일어난 입력은 경로에 호스트만 보여 어느 필드인지 모른다: 문서가 이동할 때까지 "입력 있음"으로 둔다
  const mark = (e) => {
    if (!e.isTrusted) return;
    const o = fieldOf(e);
    // 칸에 마지막으로 입력이 들어온 뒤의 값: 앱이 그 뒤에 칸을 다시 쓰면(확정·선택 바뀜) 값이 달라져 사용자가 친 글이 아니게 된다(`GUARD`의 `autosave`)
    if (o) { globalThis.__trEditAt = Date.now(); if (!base.has(o)) base.set(o, initial(o)); if (e.type === 'input') last.set(o, cur(o)); }
    else if (e.type === 'input') { const p = e.composedPath()[0]; if (p && p.nodeType === 1) globalThis.__trOpaque = true; }
  };
  addEventListener('input', mark, true);
  addEventListener('change', mark, true);
  // 사용자가 이 문서에 글을 쳤다(`__trTyped`, 문서마다 처음엔 거짓이고 문서를 떠날 때까지 남는다): 이탈 확인 처리기가 있는 문서는 이때만 지킨다(`GUARD`의 `typed`).
  // 누르거나 스크롤만 한 것은 세지 않는다(GitHub·Play Console처럼 처리기를 늘 걸어 두는 사이트를 둘러보기만 한 탭). 크롬 메모리 절약의 `kUserEdits`와 같은 생각이다.
  // 신뢰된 편집 이벤트만 센다: `beforeinput`(입력란·contenteditable에서만 뜬다), 글 칸의 `input`, 한글 같은 조합 입력의 시작, 편집할 수 있는 곳에
  // 글자를 넣거나 지우는 키, 편집할 수 있는 곳의 붙여 넣기·잘라 내기·끌어 놓기. 닫힌 shadow root 안의 편집은 호스트만 보여도 `beforeinput`·`input`으로 센다.
  // 되살림 덮개가 받는 입력은 페이지에 친 것이 아니다
  const CHOICE = /^(button|submit|reset|image|range|color|hidden|checkbox|radio|file)$/;
  const editable = (o) => document.designMode === 'on' || (!!o && o.nodeType === 1 &&
    (o.isContentEditable || ((o.tagName === 'TEXTAREA' || (o.tagName === 'INPUT' && !CHOICE.test(o.type))) && !o.readOnly && !o.disabled)));
  const typedKey = (e) => e.key === 'Process' || e.key === 'Backspace' || e.key === 'Delete' || (typeof e.key === 'string' && e.key.length === 1 && !e.ctrlKey && !e.metaKey);
  const typed = (e) => {
    if (!e.isTrusted || globalThis.__trCoverUp || globalThis.__trTyped) return;
    const o = e.composedPath()[0];
    let yes;
    if (e.type === 'beforeinput' || e.type === 'compositionstart') yes = true;
    else if (e.type === 'input') yes = !(o && (o.tagName === 'SELECT' || (o.tagName === 'INPUT' && CHOICE.test(o.type))));
    else if (e.type === 'keydown' || e.type === 'keypress') yes = typedKey(e) && editable(o);
    else yes = editable(o);
    if (yes) globalThis.__trTyped = true;
  };
  for (const t of ['beforeinput', 'input', 'compositionstart', 'keydown', 'keypress', 'paste', 'cut', 'drop']) addEventListener(t, typed, true);
  // 사용자가 이 문서에서 처음 누르거나 키를 친 순간의 글 칸 값(`GUARD`의 `act`): 그 뒤 사이트가 칸을 바꾸면 사용자가 고른 글일 수 있다(상용구 답장 단추).
  // 그 전에 사이트가 채운 값과 같은지만 비교하므로 페이지 스크립트가 값을 바꿔도 이 기록은 그대로다. 되살림 덮개가 받는 입력은 페이지에 한 입력이 아니다
  // 되살림 덮개 아래에서 사용자가 덮개 위에서 누른 것을 다시 누를 때(`cover::REPLAY_PRESS`, 그 이벤트는 신뢰되지 않는다)는 이벤트 없이 부른다: 사용자가 누른 것이다
  const takeAct = (e) => {
    if ((e && (!e.isTrusted || globalThis.__trCoverUp)) || globalThis.__trAct) return;
    const act = new WeakMap();
    const grab = (root) => {
      for (const el of root.querySelectorAll('input,textarea,[contenteditable],[role="textbox"]')) {
        if (el.tagName === 'INPUT' && /^(button|submit|reset|image|range|color|hidden|checkbox|radio|file)$/.test(el.type)) continue;
        if (el.tagName !== 'INPUT' && el.tagName !== 'TEXTAREA' && !el.isContentEditable) continue;
        act.set(el, String(cur(el)));
      }
    };
    try { for (const r of liveRoots()) grab(r); globalThis.__trAct = act; } catch (err) {}
  };
  for (const t of ['pointerdown', 'mousedown', 'keydown', 'touchstart']) addEventListener(t, takeAct, true);
  globalThis.__trTakeAct = () => takeAct(null);
  // 전송 때 값과 그때의 주소를 적어 둔다. 보낸 것으로 칠지는 `GUARD`가 그 뒤 주소가 바뀌었는지 보고 정한다
  addEventListener('submit', (e) => {
    const f = e.composedPath()[0];
    if (f && f.elements) for (const el of f.elements) sent.set(el, { v: cur(el), url: location.href });
  }, true);
  // 사용자가 이 문서를 스크롤하거나 만졌다(신뢰된 휠·터치·키·마우스 누름: 스크롤바 끌기 포함). 되살린 페이지의 스크롤 복원은 이때부터 손을 뗀다(`revive`).
  // 페이지가 지어낸 이벤트는 신뢰되지 않아 켤 수 없다
  // 되살림 덮개가 떠 있는 동안의 입력은 덮개가 받는다(`cover`): 페이지에 한 입력이 아니므로 사용자가 손댄 것으로 치지 않는다.
  // 덮개를 걷은 뒤 컨트롤러가 되풀이하는 눌림도 신뢰된 입력이다: 그동안(`__trSynth`) 온 것은 `__trUserActed`에 세지 않는다
  const touched = (e) => {
    if (!e.isTrusted || globalThis.__trCoverUp) return;
    globalThis.__trUserScroll = true;
    if (!globalThis.__trSynth) globalThis.__trUserActed = true;
  };
  for (const t of ['wheel', 'touchstart', 'keydown', 'mousedown', 'pointerdown']) addEventListener(t, touched, { capture: true, passive: true });
  // 사용자가 이 문서를 누르거나 키를 친 횟수(`INPUTS`): 동결은 떠나기를 물은 문서를 기억해 두고 사용자가 그 문서를 다시 만질 때까지 다시 캡처하지 않는다
  // (`Inner::asked_to_stay`). 스크롤은 세지 않는다. 컨트롤러가 되풀이하는 눌림(`__trSynth`)과 되살림 덮개가 받는 입력도 세지 않는다
  const input = (e) => { if (e.isTrusted && !globalThis.__trCoverUp && !globalThis.__trSynth) globalThis.__trInputs = (globalThis.__trInputs || 0) + 1; };
  for (const t of ['pointerdown', 'keydown', 'touchstart']) addEventListener(t, input, { capture: true, passive: true });
  // 멈춘 미디어의 멈춘 시각(`GUARD`의 `paused`): 미디어 이벤트는 거품이 일지 않아도 창의 캡처 단계에서 받는다
  globalThis.__trPauseAt = new WeakMap();
  // 탭이 숨겨져서 멈춘 영상(`GUARD`의 `watching`): 크롬은 소리 없이(음소거·볼륨 0·소리 트랙 없음) 재생하던 영상을 탭이 숨으면 멈추고
  // 탭이 다시 보이면 이어서 재생한다(`WebMediaPlayerImpl::ShouldPausePlaybackWhenHidden`, 이유 `kPageHidden`). 페이지에서는 사용자가 멈춘 것과 같은
  // 신뢰된 `pause`로 보이므로 그렇게 멈춘 영상을 따로 적어 둔다. 숨은 탭에서 사용자가 영상을 멈출 길은 소리 나는 미디어를 다루는 미디어 키·전역 미디어 조절뿐이라
  // 소리 나던 영상의 멈춤은 적지 않는다.
  // 탭이 숨을 때 페이지 스크립트가 스스로 멈춘 영상(visibilitychange·blur 처리기의 `pause()`)은 크롬이 멈춘 것이 아니다: 탭이 다시 보여도 이어서 재생되지 않으니
  // 멈춘 미디어로 다룬다(예전에는 이것도 적어 탭이 영영 재워지지 않았다). 크롬은 문서의 visibilitychange 알림이 모두 끝난 다음에 멈춘다(헤드리스 크롬 155 실측:
  // 창의 거품 단계 맨 뒤 처리기에서도 아직 재생 중이고, 페이지 처리기가 멈춘 영상은 거기서 이미 멈춰 있다). 그래서 숨기 시작할 때(이 도구의 첫 처리기)와
  // 알림이 끝날 때 모두 재생 중이던 영상만 후보로 두고, 그 뒤 곧바로(`HID_MS` 안) 온 신뢰된 `pause`만 적는다.
  // 알림의 끝은 시작할 때 다시 건 두 처리기로 본다: 문서(알림의 대상)의 맨 뒤 처리기와 창의 거품 단계 맨 뒤 처리기. 대상의 처리기는 페이지가 전파를 멈춰도(`stopPropagation`)
  // 돌므로, 페이지가 문서에서 알림을 멈추면(그러면 창의 거품 단계 처리기도 돌지 않는다) 문서의 처리기가 끝이다. 예전에는 창의 처리기만 걸어, 그런 페이지에서는 끝을 보지 못해
  // 크롬이 멈춘 영상을 사용자가 멈춘 것으로 보고 재웠다. 페이지가 창의 캡처 단계에서 멈추거나 문서에서 `stopImmediatePropagation`하면 끝을 볼 길이 없다:
  // 그때는 시작할 때 재생 중이던 영상을 후보로 둔다(재생 중일지 모르는 영상을 재우지 않는다).
  // 다시 재생하거나(`play`) 소스를 바꾸면(`emptied`·`loadstart`) 지운다: 그 영상은 더는 크롬이 멈춰 둔 그 재생이 아니다.
  globalThis.__trHidPause = new WeakMap();
  const HID_MS = 2000;
  let hidCand = new WeakSet(), hidAt = 0, hidStart = [];
  // 재생 중인 영상: 재생을 시작한 영상(`playing`) 가운데 아직 문서에 붙어 재생 중인 것. 문서를 훑지 않는다. 멈춘 것은 목록에서 놓는다
  const videos = () => {
    const { playing } = R();
    for (const v of playing) if (v.paused || v.ended || !v.isConnected) playing.delete(v);
    return [...playing];
  };
  // 알림이 끝날 때까지 재생 중인 후보: 문서의 처리기와 창의 처리기가 차례로 돌면 뒤의 것이 앞의 것을 덮어쓴다
  const hideEnd = (e) => {
    if (!e.isTrusted) return;
    hidCand = new WeakSet();
    for (const v of hidStart) if (!v.paused && !v.ended) hidCand.add(v);
    hidAt = Date.now();
  };
  const unhook = () => {
    document.removeEventListener('visibilitychange', hideEnd, false);
    removeEventListener('visibilitychange', hideEnd, false);
  };
  addEventListener('visibilitychange', (e) => {
    if (!e.isTrusted) return;
    unhook();
    hidCand = new WeakSet();
    hidStart = [];
    if (document.visibilityState !== 'hidden') return;
    try { hidStart = videos().filter((v) => !v.paused && !v.ended); } catch (err) {}
    if (!hidStart.length) return;
    // 끝을 보지 못할 때의 후보
    hidCand = new WeakSet(hidStart);
    hidAt = Date.now();
    // 이 알림의 처리기가 모두 돈 뒤에 돌도록 지금 다시 건다(대상에 이른 알림은 그때의 처리기 목록을 돈다)
    document.addEventListener('visibilitychange', hideEnd, false);
    addEventListener('visibilitychange', hideEnd, false);
  }, true);
  addEventListener('pause', (e) => {
    const m = e.target;
    if (!e.isTrusted || !m || (m.tagName !== 'VIDEO' && m.tagName !== 'AUDIO')) return;
    globalThis.__trPauseAt.set(m, Date.now());
    const silent = m.muted || m.volume === 0 || !(m.webkitAudioDecodedByteCount > 0);
    if (hidCand.has(m) && Date.now() - hidAt <= HID_MS && document.visibilityState === 'hidden' && !m.ended && silent) globalThis.__trHidPause.set(m, true);
    else globalThis.__trHidPause.delete(m);
    hidCand.delete(m);
  }, true);
  const unhid = (e) => { if (e.isTrusted && e.target) globalThis.__trHidPause.delete(e.target); };
  addEventListener('play', onPlay, true);
  addEventListener('playing', onPlay, true);
  for (const t of ['play', 'emptied', 'loadstart']) addEventListener(t, unhid, true);
})()"#
);

/// 격리 세계에서 문서마다 한 번: 최상위 문서의 보이기 상태가 바뀌면 바인딩(`VIS_BINDING`, 격리 세계에만 있다)으로 알린다.
/// 창의 캡처 단계에 페이지 스크립트보다 먼저 걸리므로 페이지가 전파를 멈춰도 받는다. 페이지가 지어낸 이벤트(신뢰되지 않음)는 무시하고,
/// 상태는 격리 세계의 게터로 읽는다. 바인딩은 문서가 바뀔 때마다 컨트롤러가 다시 놓으므로 아직 없을 수 있다.
pub const VIS_HOOK: &str = r#"(() => {
  if (globalThis.__trVisOn) return;
  globalThis.__trVisOn = true;
  addEventListener('visibilitychange', (e) => {
    if (e.isTrusted && window === top && typeof globalThis.__trVis === 'function') globalThis.__trVis(document.visibilityState);
  }, true);
})()"#;

// ---- 메모리 예산·라이브 앱(`budget`·`liveapp`·`focus`) ----

/// 앱이 오래 뒤에 있을 때 보이는 탭을 동결하는 교체: `replace_script`에서 "숨겨졌는가" 확인만 뺀다(사용자가 돌아왔는지는 컨트롤러가 앱 상태로 본다).
pub fn replace_script_even_if_visible(expect_url: &str, to: &str, opts: &str, assign: bool) -> String {
    replace_script(expect_url, to, opts, assign).replacen(VISIBLE_CHECK, "", 1)
}

const VISIBLE_CHECK: &str = "if(document.visibilityState!=='hidden')return 'became-active';";

/// 이 사이트가 웹 푸시를 구독해 두었는가(서비스 워커 등록의 `pushManager`). 읽기만 하며 아무것도 구독하거나 등록하지 않는다. 알 수 없으면 거짓.
/// 푸시 구독이 있으면 알림은 탭이 없어도 브라우저가 서비스 워커로 띄우므로, 알림 허용만으로 탭을 살려 둘 까닭이 없다.
/// 서비스 워커를 쓸 수 없는 페이지는 구독이 없다고 확정(거짓)이지만, 조회가 거부되면(`getRegistration`·`getSubscription`) 모르는 것이라 `null`을 돌려준다
/// (부른 쪽이 시간 초과와 같게 `Unknown`으로 다룬다).
pub const PUSH_SUBSCRIBED: &str = "(async () => { try { if (!navigator.serviceWorker) return false; const r = await navigator.serviceWorker.getRegistration(); \
const s = r && r.pushManager ? await r.pushManager.getSubscription() : null; return !!s; } catch (e) { return null; } })()";

/// 사용자가 이 사이트에 알림을 허용했는가(격리 세계에서도 같은 값이 보인다).
pub const NOTIFY_GRANTED: &str = "(()=>{try{return typeof Notification!=='undefined'&&Notification.permission==='granted'}catch(e){return false}})()";

/// 보이는 글(`innerText`)의 줄마다 짧은 해시(공백을 하나로 줄이고 빈 줄은 뺀다, 2만 줄까지). `HYBRID_CAPTURE`(`lines`)와 검증(`HYBRID_TEXT_LINES`)이 같은 식을 쓴다.
macro_rules! text_lines_js {
    () => {
        r#"((root) => {
    const out = [];
    const t = root ? root.innerText || '' : '';
    for (const l of t.split('\n')) {
      const s = l.replace(/\s+/g, ' ').trim();
      if (!s) continue;
      let h = 0x811c9dc5;
      for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 0x01000193); }
      out.push((h >>> 0).toString(36) + s.length.toString(36));
      if (out.length >= 20000) break;
    }
    return out;
  })"#
    };
}

/// HTML 복사본(`hybrid`)을 위한 살아 있는 DOM 직렬화. 인자: `{ maxNodes, maxCanvasBytes, maxCanvasPixels, maxCssRules, maxHtmlBytes, maxMs, maxCssomCheck, maxAnimated, maxAnimScanMs, maxPatches, maxAttrMs, maxAttrEls, arNonce, fullH }`. 문자열(JSON)을 돌려준다.
/// 이 스크립트는 렌더러를 동기로 붙잡으므로 일의 양과 시간에 스스로 상한이 있다: 캔버스는 읽기 전에 화소 수를 합쳐 예산(`maxCanvasPixels`)을 넘으면 그 캔버스는 읽지 않고(기준 화면의 조각이 대신한다),
/// 노드(`maxNodes`)·스타일 규칙(`maxCssRules`)·걸린 시간(`maxMs`)도 넘으면 `too_many_nodes`·`css_budget`·`script_budget`으로 접는다.
/// 직렬화는 중간에 끊을 수 없으므로 시작하기 전에 결과 글의 크기를 어림하고(속성·글자 노드·표지의 길이 합) `maxHtmlBytes`를 넘을 것 같으면 `html_budget`으로 접는다.
/// 살아 있는 문서는 읽기만 한다(속성 하나 달거나 떼지 않는다: 되돌려도 페이지의 MutationObserver가 바뀜으로 받는다). 아래의 표지(`data-tr-*`)와 입력 칸의 값은
/// 옆 표에 적어 두었다가 직렬화가 복사본 글에만 끼워 넣고, 페이지가 스스로 단 `data-tr-*`는 복사본 글에서 뺀다.
/// - 열린 그림자 루트는 `<template shadowrootmode>`로 직렬화되고, 그 안의 `<style>`도 함께 담긴다.
/// - `adoptedStyleSheets`(문서·그림자 루트)는 규칙 글을 `<style>`로 만들어 직렬화한 글에만 덧붙인다.
/// - 캔버스는 읽을 수 있으면 PNG(`data-tr-cv`), 프레임·객체·비디오·오디오·읽을 수 없는 캔버스는 잰 크기와 `display`(`data-tr-box`).
///   프레임·객체·비디오·캔버스는 기준 화면에서 오릴 자리(`data-tr-pt`, `cands`)도 적는다(`hybrid::patch`). 기준 화면이 담는 자리(뷰포트, 문서 위쪽 `fullH` CSS px까지)의
///   불러온 그림도 움직이는 그림일 수 있어 같은 표지를 단다(움직이는지는 정제기가 바이트로 가린다).
/// - 안쪽 스크롤 상자의 위치(`data-tr-sc`), 그림이 실제로 고른 주소(`currentSrc`, `data-tr-src`), 입력 칸의 현재 값·체크·선택(속성으로 옮긴다. 비밀 칸은 읽지 않는다).
/// - 글과 살아 있는 규칙이 다른 `<style>`(CSS-in-JS의 `insertRule`)은 살아 있는 규칙 글을 `css[n]`으로 돌려주고 요소에 `data-tr-css=n`을 단다.
/// - 애니메이션이 있는 대상 요소는 `anim[n]`(`속성:값 !important;` 이어붙임)을 돌려주고 `data-tr-an=n`을 단다: CSS 애니메이션은 그 순간부터 이어 돌게 하는 시작 시각
///   (`animation-delay`), 그려진 요소의 끝난 CSS 애니메이션은 다시 돌지 않게 하는 시작 시각, 스크립트 애니메이션은 움직이는 속성의 지금 값이다(`freezeAnimations`).
///   끝난 애니메이션을 찾는 일이 한도(`maxAnimScanMs`·`maxAnimated`)에 걸리면 `animCut`을 참으로 알린다. 시작 시각은 복사본이 자리 잡는 동안만 걸린다(`sanitize::FREEZE_CSS`).
/// - 복사본 안에서 펼치고 접어도 되는 `<details>`(안에 스크립트가 맡는 것이 없다)에는 `data-tr-dt=1`을 단다(`plainDetails`).
/// - `attr()`가 읽는 속성 값이 실제로 쓰이는 그려진 요소에는 그 이름들을 `data-tr-ar`로 단다(정제기는 그 요소에서만 실제 값을 남긴다).
/// - 보이는 글의 줄(`innerText`)마다 짧은 해시(`lines`), 정의된 사용자 정의 요소 이름(`defined`), 그려진 글이 쓰는 불러온 웹 글꼴 이름(`fonts`),
///   복사본에서 빈 상자가 될 `blob:` 그림의 자리(`blanks`: [종류, x, y, w, h]), `<use>`가 가리키는 같은 출처의 바깥 SVG 파일 주소(`sprites`)도 돌려준다.
/// 닫힌 그림자 루트 안은 JS로 찾을 수 없어 담기지 않는다(그런 페이지는 동결의 스냅샷이 걸러 HTML 복사본을 만들지 않는다).
pub const HYBRID_CAPTURE: &str = concat!(
    r#"((opts) => {
  const textLines = "#,
    text_lines_js!(),
    r#";
  const t0 = performance.now();"#,
    r#"
  const fail = (why, extra) => JSON.stringify(Object.assign({ ok: false, why }, extra || {}));
  const de = document.documentElement;
  if (!de || typeof de.getHTML !== 'function') return fail('no-gethtml');
  const quick = document.getElementsByTagName('*').length;
  if (quick > opts.maxNodes) return fail('too_many_nodes', { nodes: quick });
  // 살아 있는 문서는 읽기만 한다: 속성을 달거나 떼면(되돌려도) 페이지의 MutationObserver가 진짜 바뀜으로 받고 컴포넌트가 다시 그리거나 무너질 수 있다.
  // 우리 표지와 복사본에서 바꿀 속성은 옆 표(`ov`: 요소 → 이름 → 값, null이면 뺀다)에, 덧붙일 `<style>`(adoptedStyleSheets)은 `tail`(부모 → 글)에 두고
  // 직렬화(`serialize`)가 끼워 넣는다. 페이지가 스스로 단 `data-tr-*`(우리 표지와 같은 이름)는 복사본에 담지 않는다: 정제기가 그것을 우리 표지로 읽지 않게.
  // 옆 표에 적힌 요소와 그 조상(`dirty`)만 스크립트로 직렬화하고, 나머지 가지는 브라우저의 직렬화(`getHTML`)에 맡긴다.
  const ov = new Map(), tail = new Map(), dirty = new Set();
  const soil = (e) => { for (let a = e; a && !dirty.has(a); a = parentOf(a)) dirty.add(a); };
  const setAttr = (e, n, v) => { let m = ov.get(e); if (!m) { m = new Map(); ov.set(e, m); soil(e); } m.set(n, v); };
  const delAttr = (e, n) => { if (e.hasAttribute(n)) setAttr(e, n, null); };
  const roots = [];
  // 글을 담은 요소의 계산된 `font-family`들(`fonts`), 정의된 사용자 정의 요소 이름(`defined`: 복사본에는 정의가 없어 `:defined`가 맞지 않는다),
  // 복사본에서 빈 상자가 될 `blob:` 그림(`blanks`: 정제기는 `blob:` 주소를 담지 못한다)
  const families = new Set(), defined = [], defSeen = new Set(), blanks = [], sprites = new Set();
  let fontLast = null;
  const fontRange = document.createRange();
  const stat = { nodes: 0, canvases: 0, unreadable: 0, big: 0, canvasArea: 0, canvasUnread: 0, frames: 0, frameArea: 0, videos: 0, scrolls: 0, adopted: 0, cssom: 0, animated: 0 };
  // CSS 객체 모델로만 넣은 규칙(`insertRule`: emotion·styled-components·JSS)을 가진 `<style>`의 살아 있는 규칙 글(번호 = `data-tr-css`). 글(`textContent`)에는 없는 규칙이다
  const live = [];
  // 돌고 있거나 끝나 값을 쥔(fill) CSS 애니메이션·전환의 지금 값(번호 = `data-tr-an`): 복사본은 애니메이션을 끄고 이 값으로 그린다
  const animCss = [];
  let cssomChecked = 0;
  const SECRET_INPUT = new Set(['password', 'hidden', 'file']);
  const box = (e) => {
    const r = e.getBoundingClientRect(), cs = getComputedStyle(e);
    const f = (n) => Math.round(n * 100) / 100;
    return { w: f(r.width), h: f(r.height), d: cs.display };
  };
  const rules = (s) => {
    try {
      const list = s.cssRules;
      ruleCount += list.length;
      if (ruleCount > opts.maxCssRules) throw new Error('css_budget');
      let out = '';
      for (let i = 0; i < list.length; i++) { out += list[i].cssText + '\n'; if (i % 64 === 0) tick(); if (out.length > opts.maxHtmlBytes) throw new Error('html_budget'); }
      return out;
    } catch (e) { if (e && /_budget$/.test(e.message)) throw e; return ''; }
  };
  // 렌더러는 이 스크립트가 도는 동안 다른 일을 못 한다(마감은 기다리는 쪽만 멈춘다). 그래서 스크립트가 스스로 일의 양(노드·캔버스 화소·스타일 규칙)과 시간을 제한한다.
  const tick = () => { if (performance.now() - t0 > opts.maxMs) throw new Error('script_budget'); };
  // 글을 다시 읽은 규칙(`tmp`)과 살아 있는 규칙(`list`)이 다른가: 수가 다르거나, 같은 자리의 규칙 글이 다르다(`rule.style.display = 'none'`처럼 자리에서 고친 규칙).
  // `@import`는 다시 읽기가 버리므로 빼고 견준다
  const rulesDiffer = (tmp, list) => {
    const own = [];
    for (let i = 0; i < list.length; i++) if (list[i].type !== 3) own.push(list[i]);
    if (tmp.length !== own.length) return true;
    for (let i = 0; i < own.length; i++) { if (tmp[i].cssText !== own[i].cssText) return true; if (i % 64 === 0) tick(); }
    return false;
  };
  // `<style>`의 살아 있는 규칙이 글과 다른가: 글이 비었는데 규칙이 있거나(`insertRule`만 쓰는 CSS-in-JS), 글을 다시 읽은 규칙과 다르다(`rulesDiffer`).
  // 다시 읽기는 글 크기에 비례하므로 합한 글 크기(`maxCssomCheck`)까지만 본다. 다르면 살아 있는 규칙을 글로 옮겨 복사본이 그 글을 쓴다(글을 바꾸면 페이지의 규칙이 날아가므로 표지만 단다)
  const liveRules = (e) => {
    const sh = e.sheet;
    if (!sh) return;
    let list = null;
    try { list = sh.cssRules; } catch (_) { return; }
    if (!list || !list.length) return;
    const text = e.textContent || '';
    let differ = !text.trim();
    if (!differ && text.length <= opts.maxCssomCheck - cssomChecked) {
      cssomChecked += text.length;
      try {
        const tmp = new CSSStyleSheet();
        tmp.replaceSync(text);
        differ = rulesDiffer(tmp.cssRules, list);
      } catch (_) {}
      tick();
    }
    if (!differ) return;
    const css = rules(sh);
    if (!css.trim()) return;
    grow(css.length + 16);
    setAttr(e, 'data-tr-css', String(live.length));
    live.push(css);
    stat.cssom++;
  };
  // 기준 화면에서 조각을 오릴 수 있는 요소(프레임·객체·비디오·캔버스): 뷰포트 기준 테두리 상자, 고정·sticky 여부, 오린 그림을 그대로 둘 수 있는 모양인지(`hybrid::patch`).
  // 변형(회전·확대)이 걸리면 테두리 상자가 배치 크기와 달라지고, 요소나 조상의 투명도·필터·섞기는 오린 그림에 이미 들어 있어 복사본에서 두 번 걸리므로 그대로 둘 수 없다.
  // 숨은 요소와 너무 작은 요소는 적지 않는다. 요소마다 조상을 거슬러 올라가므로 `maxPatches`개까지만 본다. [종류, x, y, w, h, 고정, 그대로]를 `cands`로 돌려준다
  const cands = [];
  // 쌓임 순서를 어림한 값: 자기부터 조상으로 올라가며 처음 만나는, z-index가 정해진 위치 잡힌 요소의 z-index(없으면 0)
  const parentOf = (a) => a.parentElement || (a.parentNode && a.parentNode.host) || null;
  const zOf = (el) => {
    for (let a = el, d = 0; a && d < 64; a = parentOf(a), d++) {
      const cs = getComputedStyle(a);
      if (cs.position !== 'static' && cs.zIndex !== 'auto') return parseInt(cs.zIndex, 10) || 0;
    }
    return 0;
  };
  // 그려지는가: 요소나 조상의 투명도가 0이 아니다(조상까지 곱한다)
  const seen = (el) => {
    for (let a = el, d = 0; a && d < 64; a = parentOf(a), d++) if (parseFloat(getComputedStyle(a).opacity) === 0) return false;
    return true;
  };
  // 고정·sticky 요소(처음 조각 후보가 나올 때 한 번 모은다: 후보가 없는 페이지는 이 비용이 없다). [요소, 뷰포트 상자, fixed인가, z-index가 음수인가, 누르기를 받지 않는가(pointer-events: none)]
  // 보이지 않는 것(visibility·display·크기 0·투명도 0, 조상의 투명도 0 포함)은 그려지지 않으므로 뺀다
  let fixedEls = null;
  const fixedList = () => {
    if (fixedEls) return fixedEls;
    fixedEls = [];
    let k = 0;
    const scan = (root) => {
      const tw = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let f = tw.nextNode(); f && fixedEls.length < 256; f = tw.nextNode()) {
        if ((++k & 255) === 0) tick();
        if (f.shadowRoot) scan(f.shadowRoot);
        const cs = getComputedStyle(f);
        if (cs.position !== 'fixed' && cs.position !== 'sticky') continue;
        const fr = f.getBoundingClientRect();
        if (fr.width < 1 || fr.height < 1 || cs.visibility !== 'visible' || cs.display === 'none' || !seen(f)) continue;
        fixedEls.push([f, fr, cs.position === 'fixed', parseInt(cs.zIndex, 10) < 0, cs.pointerEvents === 'none']);
      }
    };
    scan(document);
    return fixedEls;
  };
  const meets = (a0, a1, b0, b1) => Math.min(a1, b1) - Math.max(a0, b0) >= 1;
  // 무언가를 그리는 상자인가(배경색·배경 그림·그림자·테두리·바깥선, 그림·캔버스 같은 대체 요소, 바로 아래 글자). 투명한 감싸개(토스트 자리 등)는 아니다
  const PAINT_TAGS = new Set(['IMG', 'SVG', 'CANVAS', 'VIDEO', 'IFRAME', 'OBJECT', 'EMBED', 'INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'PICTURE']);
  const paints = (d, cs) => {
    if (PAINT_TAGS.has(d.tagName.toUpperCase())) return true;
    if (cs.backgroundImage !== 'none' || cs.boxShadow !== 'none') return true;
    const bg = cs.backgroundColor;
    if (bg && bg !== 'transparent' && !/,\s*0\)$/.test(bg) && !/\/\s*0\)$/.test(bg)) return true;
    for (const s of ['Top', 'Right', 'Bottom', 'Left']) if (parseFloat(cs['border' + s + 'Width']) > 0 && cs['border' + s + 'Style'] !== 'none') return true;
    if (parseFloat(cs.outlineWidth) > 0 && cs.outlineStyle !== 'none') return true;
    for (let c = d.firstChild; c; c = c.nextSibling) if (c.nodeType === 3 && c.data.trim()) return true;
    return false;
  };
  // 누르기를 받지 않는 고정 요소(pointer-events: none)는 맨 위를 묻는 길(`elementFromPoint`)에 잡히지 않는다: 그 요소와 안쪽에서 무언가를 그리고 보이는 상자가
  // 이 자리(`x0..x1`, `y0..y1`)와 겹치는지 직접 본다(안쪽은 128개까지, 넘으면 겹친다고 본다)
  const paintsOver = (f, x0, x1, y0, y1) => {
    const tw = document.createTreeWalker(f, NodeFilter.SHOW_ELEMENT);
    let n = 0;
    for (let d = f; d; d = tw.nextNode()) {
      if (++n > 128) return true;
      const cs = getComputedStyle(d);
      if (cs.display === 'none') continue;
      if (cs.visibility !== 'visible' || parseFloat(cs.opacity) === 0) continue;
      const dr = d.getBoundingClientRect();
      if (!meets(x0, x1, dr.left, dr.right) || !meets(y0, y1, dr.top, dr.bottom)) continue;
      if (paints(d, cs)) return true;
    }
    return false;
  };
  // 고정·sticky 요소가 이 자리 위에 그려지는가: 기준 화면에서 오린 그림에 그 요소(도구 막대)가 구워지고, 복사본에서 화면을 움직이면 구워진 막대가 따로 남는다.
  // 뷰포트 안에서 겹치면 겹친 곳의 몇 점에서 맨 위 요소가 그 요소(안)인지 본다(뒤에 깔린 고정 배경은 빼려고). 전체 페이지 화면에서 오릴 수도 있는 후보(뷰포트를 벗어난다)는
  // 그 화면에서 고정 요소가 놓일 띠(문서 위쪽 같은 자리와 문서 아래쪽 같은 거리)와도 견준다(그 화면에는 맨 위를 물을 수 없어, z-index가 음수가 아니면 위로 본다)
  const overlaid = (e, r) => {
    const vw = innerWidth, vh = innerHeight, docH = Math.max(de.scrollHeight, document.body ? document.body.scrollHeight : 0);
    const inView = r.left >= 0 && r.top >= 0 && r.right <= vw && r.bottom <= vh;
    for (const [f, fr, isFixed, below, noHit] of fixedList()) {
      if (f === e || f.contains(e) || e.contains(f) || !meets(r.left, r.right, fr.left, fr.right)) continue;
      if (meets(r.top, r.bottom, fr.top, fr.bottom)) {
        const x0 = Math.max(r.left, fr.left, 0), x1 = Math.min(r.right, fr.right, vw), y0 = Math.max(r.top, fr.top, 0), y1 = Math.min(r.bottom, fr.bottom, vh);
        if (x1 - x0 >= 1 && y1 - y0 >= 1) {
          for (const [px, py] of [[0.5, 0.5], [0.1, 0.1], [0.9, 0.1], [0.1, 0.9], [0.9, 0.9]]) {
            const top = document.elementFromPoint(x0 + (x1 - x0) * px, y0 + (y1 - y0) * py);
            if (top && (top === f || f.contains(top))) return 1;
          }
          // 맨 위를 물어 볼 수 없는 요소: 쌓임 순서(z-index)가 이 요소보다 아래가 아니고, 겹친 자리에 그리는 상자가 있으면 위에 그려진다고 본다
          if (noHit && !below && zOf(f) >= zOf(e) && paintsOver(f, x0, x1, y0, y1)) return 1;
        }
      }
      if (!inView && isFixed && !below) {
        const dy0 = r.top + scrollY, dy1 = r.bottom + scrollY;
        if (meets(dy0, dy1, fr.top, fr.bottom) || meets(dy0, dy1, docH - (vh - fr.top), docH - (vh - fr.bottom))) return 1;
      }
    }
    return 0;
  };
  // 그림 후보(`i`)는 프레임·비디오·캔버스와 따로 센다: 그림이 많은 페이지에서 그림이 한도를 다 써 프레임이 조각을 못 얻는 일이 없게
  let boxCands = 0, imgCands = 0;
  const cand = (e, kind, r) => {
    if (kind === 'i' ? imgCands >= opts.maxPatches : boxCands >= opts.maxPatches) return;
    r = r || e.getBoundingClientRect();
    if (!(r.width >= 4 && r.height >= 4)) return;
    const own = getComputedStyle(e);
    if (own.visibility !== 'visible') return;
    let fixed = 0, plain = Math.abs(r.width - e.offsetWidth) <= 1 && Math.abs(r.height - e.offsetHeight) <= 1 ? 1 : 0;
    for (let a = e, d = 0; a && d < 64; d++) {
      const cs = a === e ? own : getComputedStyle(a);
      if (cs.position === 'fixed' || cs.position === 'sticky') fixed = 1;
      if (cs.opacity !== '1' || cs.filter !== 'none' || cs.mixBlendMode !== 'normal') plain = 0;
      a = parentOf(a);
    }
    const f = (n) => Math.round(n * 100) / 100;
    const g = [f(r.left), f(r.top), f(r.width), f(r.height), fixed, plain, plain ? overlaid(e, r) : 0];
    setAttr(e, 'data-tr-pt', g.join('|'));
    // 프레임은 기준 화면 밖이면 살아 있는 상자를 찍어 볼 수 있다(`hybrid::capture`의 `painted`): 그 결과를 이 요소의 빈 상자에 줄 표지(`f` + 후보 번호)
    if (kind === 'f') setAttr(e, 'data-tr-bk', 'f' + cands.length);
    cands.push([kind].concat(g));
    if (kind === 'i') imgCands++; else boxCands++;
  };
  // 움직이는 그림(GIF·APNG·움직이는 WebP·AVIF)은 복사본에서 첫 장면부터 다시 돌아, 동결 때 보이던 장면과 다르다(GitHub README의 데모 그림이 전체 페이지 비교에서 어긋났다).
  // 그림이 움직이는지는 바이트를 봐야 알므로(정제기가 가린다) 여기서는 기준 화면이 담는 자리(뷰포트, 문서 위쪽 `fullH`까지)의 불러온 그림에 오릴 자리만 적는다.
  // 움직일 수 없는 형식으로 보이는 것(JPEG·SVG 주소)은 적지 않는다. 움직이지 않는 그림은 정제기가 표지를 버리고 예전 그대로 둔다
  const STILL = /\.(?:jpe?g|svg)(?:[?#]|$)|^data:image\/(?:jpeg|svg)/i;
  // 변형이 옮기기(translate)뿐인가: 화소를 뒤집거나(scaleX(-1)) 돌리거나 늘리지 않는다. 오린 장면에는 그 변형이 이미 들어 있어, 복사본에서 다시 걸리면 두 번 뒤집힌다
  const onlyMoves = (cs) => {
    if ((cs.scale && cs.scale !== 'none') || (cs.rotate && cs.rotate !== 'none')) return false;
    const t = cs.transform;
    if (!t || t === 'none') return true;
    try {
      const m = new DOMMatrixReadOnly(t);
      return m.m11 === 1 && m.m12 === 0 && m.m13 === 0 && m.m14 === 0 && m.m21 === 0 && m.m22 === 1 && m.m23 === 0 && m.m24 === 0
        && m.m31 === 0 && m.m32 === 0 && m.m33 === 1 && m.m34 === 0 && m.m44 === 1;
    } catch (_) { return false; }
  };
  // 그림 상자 전체가 그대로 보였는가: 오린 장면은 상자 전체를 덮으므로, 상자의 일부가 넘침을 자르는 조상(갤러리·캐러셀처럼 스크롤되는 칸)에 가려 있었다면
  // 조각에 칸 밖의 화소가 들어가 복사본에서 칸을 스크롤하면 엉뚱한 화소가 드러난다. 그림이나 조상에 옮기기 아닌 변형·마스크가 걸려도 오린 장면에 그 효과가 이미 들어 있다.
  // 뷰포트 안의 부분은 몇 점에서 맨 위에 그려지는 것이 그림(또는 누르기를 받지 않는 그림의 조상)인지도 본다: 다른 것이 위에 그려지면(보이는 것만) 그 화소가 조각에 구워진다.
  // 뷰포트 밖(전체 페이지 화면에서 오리는 부분)은 맨 위를 물을 수 없어 넘침 자르기만 본다. 하나라도 걸리면 오리지 않는다(정제기가 예전처럼 원본 그림을 담는다)
  const masked = (cs) => (cs.maskImage || cs.webkitMaskImage || 'none') !== 'none';
  // `top`이 `e`이거나 그 조상인가(그림자 루트의 경계를 넘어): 누르기를 받지 않는 그림(pointer-events: none)은 맨 위를 물으면 그 조상이 나온다
  const atOrAbove = (top, e) => {
    for (let a = e, d = 0; a && d < 64; a = parentOf(a), d++) if (a === top) return true;
    return false;
  };
  const wholeImage = (e, r) => {
    const own = getComputedStyle(e);
    if (!onlyMoves(own) || masked(own)) return false;
    const dcs = getComputedStyle(de);
    const propagated = dcs.overflowX === 'visible' && dcs.overflowY === 'visible';
    let l = r.left, t = r.top, rt = r.right, b = r.bottom;
    for (let a = parentOf(e), d = 0; a && d < 64; a = parentOf(a), d++) {
      const cs = a === de ? dcs : getComputedStyle(a);
      if (!onlyMoves(cs) || masked(cs)) return false;
      // 문서 요소의 넘침은 뷰포트가 쓴다(기준 화면의 범위는 `hybrid::patch::plan`이 본다). `body`의 넘침도 문서 요소가 보이게 두면 뷰포트로 넘어간다
      if (a === de || (a === document.body && propagated)) continue;
      const clipX = cs.overflowX !== 'visible', clipY = cs.overflowY !== 'visible';
      const paint = /\b(?:paint|strict|content)\b/.test(cs.contain || '');
      if (!clipX && !clipY && !paint) continue;
      const ar = a.getBoundingClientRect();
      const x0 = ar.left + a.clientLeft, y0 = ar.top + a.clientTop;
      if (clipX || paint) { l = Math.max(l, x0); rt = Math.min(rt, x0 + a.clientWidth); }
      if (clipY || paint) { t = Math.max(t, y0); b = Math.min(b, y0 + a.clientHeight); }
    }
    if (l > r.left + 0.5 || t > r.top + 0.5 || rt < r.right - 0.5 || b < r.bottom - 0.5) return false;
    const x0 = Math.max(r.left, 0), x1 = Math.min(r.right, innerWidth), y0 = Math.max(r.top, 0), y1 = Math.min(r.bottom, innerHeight);
    if (x1 - x0 >= 1 && y1 - y0 >= 1) {
      const root = e.getRootNode && e.getRootNode().elementFromPoint ? e.getRootNode() : document;
      for (const [px, py] of [[0.5, 0.5], [0.1, 0.1], [0.9, 0.1], [0.1, 0.9], [0.9, 0.9]]) {
        const top = root.elementFromPoint(x0 + (x1 - x0) * px, y0 + (y1 - y0) * py);
        if (!top || atOrAbove(top, e)) continue;
        if (seen(top) && paints(top, getComputedStyle(top))) return false;
      }
    }
    return true;
  };
  const imgCand = (e) => {
    if (imgCands >= opts.maxPatches) return;
    const u = e.currentSrc || '';
    if (!u || STILL.test(u) || !e.complete || !e.naturalWidth) return;
    const r = e.getBoundingClientRect();
    if (!(r.width >= 4 && r.height >= 4)) return;
    const inView = r.right > 0 && r.bottom > 0 && r.left < innerWidth && r.top < innerHeight;
    if (!inView && !(r.bottom + scrollY > 0 && r.top + scrollY < opts.fullH)) return;
    if (!wholeImage(e, r)) return;
    // 복사본의 자리 그림은 이 그림의 고유 크기(밀도를 반영한 `naturalWidth`)를 가져 `height:auto`·`max-width` 같은 페이지의 규칙이 살아 있던 그림처럼 상자를 정한다
    const nat = e.naturalWidth + '|' + e.naturalHeight;
    grow(nat.length + 16);
    setAttr(e, 'data-tr-nat', nat);
    cand(e, 'i', r);
  };
  // 애니메이션·전환이 움직이는 속성 이름(`getKeyframes`의 낙타 표기 → CSS 이름)
  const kebab = (p) => p.startsWith('--') ? p : p === 'cssFloat' ? 'float' : p === 'cssOffset' ? 'offset' : p.replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());
  // 복사본은 애니메이션·전환을 끄지 않는다(마우스를 올리면 바뀌는 것과 그 전환·애니메이션이 살아 있는 페이지처럼 돈다). 그 대신 동결 때 돌던 CSS 애니메이션은
  // 그 순간부터 이어 돌게 시작 시각만 옮기고(`animation-delay` = 원래 지연 - 지금 시각: 복사본을 여는 순간 이미 그만큼 돈 것이 된다), 값은 박지 않는다
  // (예전에는 움직이는 속성의 지금 값을 `!important`로 박아 그 속성은 `:hover`로도 바뀌지 않았다).
  // 동결 때 그려진 요소의 CSS 애니메이션 가운데 끝나서 남은 것이 없는 것(값을 쥐지 않고 끝났다)은 아주 오래전에 시작한 것으로 둬 복사본에서 다시 돌지 않는다(`FINISHED`).
  // 스크립트가 만든 애니메이션(Web Animations)은 복사본에서 다시 만들 길이 없어 예전처럼 지금 값을 박는다. 전환은 끝 값으로 간다(박지 않는다: 복사본은 자리 잡는 동안 전환을 끄고 끝 값으로 그린다).
  // 스크롤에 묶인 애니메이션(`animation-timeline: scroll()`)은 복사본에서도 스크롤을 따라 돈다(손대지 않는다).
  // 시작 시각 표지는 복사본이 자리 잡는 동안만 걸린다(정제기가 `<html data-tr-settle>` 아래의 규칙으로 옮긴다, `sanitize::FREEZE_CSS`). 자리를 잡으면 복사본의 입력 기록이
  // 그때 있는 애니메이션 객체에 그 시작 시각을 옮겨 쥐고 표지를 거두므로(`cover::copy_rec_script`의 `settle`), 그 뒤 상태(마우스 올림 등)에 따라 새로 붙는 애니메이션은
  // 표지가 있던 요소에서도 살아 있는 페이지처럼 처음부터 돈다.
  const FINISHED = '-1000000s';
  // 애니메이션 표지를 단 요소(끝난 애니메이션을 찾는 걸음이 다시 보지 않는다)
  const pinned = new Set();
  // 그려진 요소의 끝난 애니메이션을 찾는 일이 시간·개수 한도에 걸렸다: 정제기가 모든 요소에 `FINISHED`를 거는 예전에 가까운 안전한 길로 간다(`animCut`)
  let animCut = false, animScanMs = 0, animPinned = 0;
  // 한 대상(요소, 또는 요소와 가상 요소)의 CSS 애니메이션 시작 시각 표지. `anims`: 그 대상의 문서 시간선 CSS 애니메이션(그 대상의 `animation-name` 차례)
  const timingPin = (cs, anims) => {
    // 따옴표로 쓴 이름(`animation-name: "fade"`)은 계산값에 따옴표가 남지만 애니메이션 객체의 이름(`animationName`)에는 없다
    const names = cs.animationName.split(',').map((s) => s.trim().replace(/^"(.*)"$/, '$1'));
    if (names.length === 1 && names[0] === 'none') return '';
    const delays = cs.animationDelay.split(',').map((s) => s.trim()), states = cs.animationPlayState.split(',').map((s) => s.trim());
    const used = new Set(), outD = [], outS = [];
    let pinState = false;
    names.forEach((n, i) => {
      const own = states[i % states.length];
      const a = anims.find((x) => !used.has(x) && x.animationName === n);
      const ct = a ? a.currentTime : null;
      if (!a || typeof ct !== 'number' || !isFinite(ct)) {
        // 남은 것이 없다(끝났다, 같은 이름의 @keyframes가 없다): 다시 돌지 않게. 시간을 읽을 수 없는 것은 원래 지연 그대로
        outD.push(a ? delays[i % delays.length] : FINISHED);
        outS.push(own);
        return;
      }
      used.add(a);
      let d = 0;
      try { d = a.effect.getTiming().delay || 0; } catch (_) {}
      outD.push(Math.round((d - ct) * 1000) / 1000 + 'ms');
      // 스크립트가 멈추거나 다시 튼 것(CSS의 재생 상태와 다르다)만 상태를 적는다: CSS가 정한 상태는 복사본에서도 같은 규칙이 정한다(`:hover`로 멈추는 띠)
      const st = a.playState === 'paused' ? 'paused' : 'running';
      if (st !== own) pinState = true;
      outS.push(st);
    });
    return 'animation-delay:' + outD.join(',') + ' !important;' + (pinState ? 'animation-play-state:' + outS.join(',') + ' !important;' : '');
  };
  const freezeAnimations = () => {
    let list = [];
    try { list = document.getAnimations(); } catch (_) { return; }
    // 대상마다 { css: 문서 시간선 CSS 애니메이션들, props: 스크립트 애니메이션이 움직이는 속성들 }. 열쇠: 요소, 가상 요소는 요소 → 'b'|'a' → 같은 모양
    const byEl = new Map(), byPseudo = new Map();
    const slot = () => ({ css: [], props: new Set() });
    for (let i = 0; i < list.length; i++) {
      const a = list[i], eff = a.effect;
      if ((i & 31) === 0) tick();
      if (!eff || !eff.target || a.playState === 'idle') continue;
      if (typeof CSSTransition !== 'undefined' && a instanceof CSSTransition) continue;
      if (a.timeline && a.timeline !== document.timeline) continue;
      if (byEl.size + byPseudo.size >= opts.maxAnimated) { animCut = true; break; }
      let s;
      if (eff.pseudoElement) {
        // ::before·::after는 복사본의 멈춤 스타일에 그 요소만 고르는 규칙으로 옮긴다(`data-tr-pa`). 다른 가상 요소는 옮기지 않는다
        const which = /^::?before$/i.test(eff.pseudoElement) ? 'b' : /^::?after$/i.test(eff.pseudoElement) ? 'a' : '';
        if (!which) continue;
        let m = byPseudo.get(eff.target);
        if (!m) { m = new Map(); byPseudo.set(eff.target, m); }
        s = m.get(which);
        if (!s) { s = slot(); m.set(which, s); }
      } else {
        s = byEl.get(eff.target);
        if (!s) { s = slot(); byEl.set(eff.target, s); }
      }
      if (typeof CSSAnimation !== 'undefined' && a instanceof CSSAnimation) { s.css.push(a); continue; }
      try { for (const k of eff.getKeyframes()) for (const p in k) if (p !== 'offset' && p !== 'easing' && p !== 'composite' && p !== 'computedOffset') s.props.add(kebab(p)); } catch (_) {}
    }
    const decls = (cs, props) => { let css = ''; for (const p of props) { if (/^animation/.test(p)) continue; const v = cs.getPropertyValue(p); if (v) css += p + ':' + v + ' !important;'; } return css; };
    const pinOf = (cs, s) => (s.css.length ? timingPin(cs, s.css) : '') + decls(cs, s.props);
    let n = 0;
    for (const [el, s] of byEl) {
      if ((++n & 31) === 0) tick();
      const css = pinOf(getComputedStyle(el), s);
      if (!css) continue;
      grow(css.length + 24);
      setAttr(el, 'data-tr-an', String(animCss.length));
      animCss.push(css);
      pinned.add(el);
      stat.animated++;
    }
    // 가상 요소: `data-tr-pa="b:3 a:4"`(::before는 anim[3], ::after는 anim[4])
    for (const [el, m] of byPseudo) {
      if ((++n & 31) === 0) tick();
      const refs = [];
      for (const [which, s] of m) {
        const css = pinOf(getComputedStyle(el, which === 'b' ? '::before' : '::after'), s);
        if (!css) continue;
        grow(css.length + 24);
        refs.push(which + ':' + animCss.length);
        animCss.push(css);
      }
      if (refs.length) { setAttr(el, 'data-tr-pa', refs.join(' ')); stat.animated++; }
    }
  };
  // 걸음(`walk`)이 요소마다 부른다: 그려진 요소의 CSS 애니메이션이 하나도 남지 않았으면(값을 쥐지 않고 끝났다) 복사본에서 다시 돌지 않게 표지를 단다.
  // 그려지지 않은 요소(`display: none` 안)의 애니메이션은 복사본에서 그 요소가 보이게 될 때(마우스를 올려 연 메뉴) 살아 있는 페이지처럼 처음부터 돈다.
  // 시간(`maxAnimScanMs`)·개수(`maxAnimated`) 한도를 넘으면 그만 보고 `animCut`을 알린다
  const markFinished = (e) => {
    if (animCut || pinned.has(e)) return;
    const t = performance.now();
    try {
      const cs = getComputedStyle(e);
      if (cs.animationName === 'none' || !(typeof e.checkVisibility === 'function' ? e.checkVisibility() : e.getClientRects().length > 0)) return;
      if (animPinned >= opts.maxAnimated) { animCut = true; return; }
      const css = timingPin(cs, []);
      if (!css) return;
      grow(css.length + 24);
      setAttr(e, 'data-tr-an', String(animCss.length));
      animCss.push(css);
      animPinned++;
    } finally {
      animScanMs += performance.now() - t;
      if (animScanMs > opts.maxAnimScanMs) animCut = true;
    }
  };
  // 걸음이 `<details>`마다 부른다: 복사본 안에서 펼치고 접어도 되는 것이면 `data-tr-dt=1`을 단다(복사본 기록이 그 요약 줄 눌림을 되살리지 않는다, `cover::copy_rec_script`).
  // 그런 것은 안(요약 줄 포함)에 스크립트가 맡는 것이 없다: 처리기 속성(`on…`)·스크립트 위젯 속성, 복사본이 받아 줄 수 없는 컨트롤(단추·입력 칸 …)·역할·`tabindex`,
  // 사용자 정의 요소·그림자 루트, 링크와 요약 줄 밖에서 손 모양 커서인 것이 없다. 링크는 복사본에서도 되살린 페이지의 그 링크로 간다(`copy_link`).
  // 그 밖의 것(요약 줄에 처리기가 있다, 닫혀 있어 동결 때 적지 못한 "코드 복사" 단추가 안에 있다 …)은 표지가 없어 예전처럼 되살리고 요약 줄 눌림을 되풀이한다.
  // 요소가 많거나(300) 시간(`DETAILS_MS`)을 넘기면 표지를 달지 않는다(예전처럼 되살린다)
  const DETAILS_MS = 30, DETAILS_MAX = 300;
  const ACTIVE = 'button,input,select,textarea,label,iframe,object,embed,video,audio,dialog,[contenteditable],[tabindex],[popover],[popovertarget],[commandfor]';
  const ACTIVE_ROLE = /^(button|link|menuitem|menuitemcheckbox|menuitemradio|tab|checkbox|switch|option|combobox|radio|slider|spinbutton|textbox|searchbox|listbox|menu|menubar|tree|treeitem|grid|dialog)$/i;
  const SCRIPTED = /^(on|data-(toggle|bs-toggle|action|target|trigger|click|controller|turbo|hx-|on))|^hx-|^x-|^@|^v-on|^ng-click$/i;
  let detailsMs = 0;
  const scripted = (el) => { for (const a of el.attributes) if (SCRIPTED.test(a.name)) return true; const r = el.getAttribute('role'); return !!r && ACTIVE_ROLE.test(r.trim()); };
  const plainDetails = (d) => {
    if (detailsMs > DETAILS_MS) return;
    const t = performance.now();
    let plain = false;
    try {
      const els = d.getElementsByTagName('*');
      plain = !scripted(d) && els.length <= DETAILS_MAX;
      for (let i = 0; plain && i < els.length; i++) {
        const el = els[i];
        if (el.localName.includes('-') || el.shadowRoot || scripted(el) || el.matches(ACTIVE)) plain = false;
        else if (!el.closest('a[href],summary') && getComputedStyle(el).cursor === 'pointer') plain = false;
      }
    } catch (_) {
      plain = false;
    }
    detailsMs += performance.now() - t;
    if (!plain) return;
    grow(16);
    setAttr(d, 'data-tr-dt', '1');
  };
  // `attr()`가 값을 읽어 화면에 쓰는 속성(`data-*`·선택자가 고르는 의미 속성)을, 그 값이 실제로 쓰이는 그려진 요소에만 적는다(`data-tr-ar` = 이름들, 정제기는 적힌 요소에서만 실제 값을 남긴다).
  // 쓰인다고 보는 것: (1) ::before·::after의 계산된 `content`에 그 값이 들어 있다(`attr()`는 계산값에서 풀리므로 읽을 수 없는 다른 출처 시트의 규칙도 된다),
  // (2) 읽을 수 있는 시트에서 `attr(이름`을 쓰는 규칙의 선택자(가상 요소를 뗀 것)가 요소와 맞고, 그 규칙이 그 이름을 읽는 속성(`width: attr(data-w px)` 같은 다른 속성도)의
  //     계산값(규칙이 그리는 가상 요소나 요소 자신의)에 값이 실제로 풀려 있다. 더 센 규칙이 `content: none` 등으로 덮었으면 적지 않는다. 미디어 조건이 맞지 않는 묶음은 뺀다.
  // 표지는 `data-tr-ar="<nonce> 이름…"`이다: 맨 앞은 이번 재료 모으기만의 무작위 값(`opts.arNonce`)이라 페이지가 미리 단 같은 이름의 속성은 정제기가 믿지 않는다
  // (게다가 페이지가 단 `data-tr-*`는 복사본에 담지 않는다, `serialize`).
  // 덜 담는 쪽으로 접는다: 시간(`maxAttrMs`)·요소 수(`maxAttrEls`)를 넘으면 남은 요소는 적지 않는다(그 값은 남지 않고, 복사본은 포기하지 않는다)
  const ATTR_SEL = new Set(['typeof', 'property', 'itemprop', 'itemtype', 'itemscope']);
  const attrRulesByRoot = new Map();
  let attrRuleBudget = opts.maxCssRules, attrEls = 0, attrMs = 0;
  const attrName = (n) => (n.startsWith('data-') && n.length > 5 && !n.startsWith('data-tr-')) || ATTR_SEL.has(n);
  const stripPseudo = (sel) => sel.replace(/::?(before|after|marker|first-line|first-letter)\b/gi, '').replace(/::[\w-]+(\([^)]*\))?/g, '');
  const attrRules = (root) => {
    let out = attrRulesByRoot.get(root);
    if (out) return out;
    out = [];
    attrRulesByRoot.set(root, out);
    const visit = (list, d) => {
      if (!list || d > 8) return;
      for (let i = 0; i < list.length && attrRuleBudget > 0; i++) {
        const r = list[i];
        attrRuleBudget--;
        if (r.media && r.media.mediaText && !matchMedia(r.media.mediaText).matches) continue;
        if (r.styleSheet) { try { visit(r.styleSheet.cssRules, d + 1); } catch (_) {} continue; }
        if (r.type !== 1) { if (r.cssRules) visit(r.cssRules, d + 1); continue; }
        const txt = r.style ? r.style.cssText : '';
        if (txt.indexOf('attr(') >= 0) {
          // 이름 → 그 이름을 attr()로 읽는 속성들(계산값에서 그 값이 실제로 풀렸는지 본다)
          const names = new Map();
          for (const decl of txt.toLowerCase().split(';')) {
            const c = decl.indexOf(':');
            if (c < 0) continue;
            const prop = decl.slice(0, c).trim(), val = decl.slice(c + 1);
            for (const m of val.matchAll(/(?:^|[^\w\\-])attr\(\s*([a-z_][\w-]*)/g)) if (prop && attrName(m[1])) (names.get(m[1]) || names.set(m[1], new Set()).get(m[1])).add(prop);
          }
          const raw = r.selectorText || '';
          const sel = stripPseudo(raw);
          // 규칙이 그리는 곳: 가상 요소(::before·::after·::marker)와, 가상 요소가 없는 선택자 갈래가 있으면 요소 자신('')
          const where = [];
          if (/::?before\b/i.test(raw)) where.push('::before');
          if (/::?after\b/i.test(raw)) where.push('::after');
          if (/::marker\b/i.test(raw)) where.push('::marker');
          if (!where.length || raw.split(',').some((p) => !/::?(before|after|marker)\b/i.test(p))) where.push('');
          if (names.size && sel.trim()) out.push([sel, names, where]);
        }
        if (r.cssRules && r.cssRules.length) visit(r.cssRules, d + 1);
      }
    };
    const sheets = [];
    try { for (const s of root.styleSheets || []) sheets.push(s); } catch (_) {}
    try { for (const s of root.adoptedStyleSheets || []) if (s !== globalThis.__trQuiet?.sheet) sheets.push(s); } catch (_) {}
    for (const s of sheets) {
      try {
        if (s.disabled || (s.media && s.media.mediaText && !matchMedia(s.media.mediaText).matches)) continue;
        visit(s.cssRules, 0);
      } catch (_) {}
    }
    return out;
  };
  const markAttrRead = (e) => {
    if (attrEls >= opts.maxAttrEls || attrMs >= opts.maxAttrMs) return;
    const at = e.attributes;
    let cand = null;
    for (let i = 0; i < at.length; i++) {
      const n = at[i].name, v = at[i].value;
      if (v && v.length <= 256 && attrName(n)) (cand || (cand = [])).push([n, v]);
    }
    if (!cand) return;
    const t = performance.now();
    attrEls++;
    try {
      if (!e.getClientRects().length) return;
      const rs = attrRules(e.getRootNode());
      const csOf = new Map();
      const cs = (p) => { let s = csOf.get(p); if (!s) { s = p ? getComputedStyle(e, p) : getComputedStyle(e); csOf.set(p, s); } return s; };
      let pc = null;
      const keep = [];
      for (const [n, v] of cand) {
        let hit = false;
        // (2) 이름을 읽는 규칙이 요소와 맞고, 그 규칙이 쓰는 속성의 계산값에 값이 실제로 풀려 있다(이긴 규칙이 `content: none` 등으로 덮었으면 없다)
        for (const [sel, names, where] of rs) {
          const props = names.get(n);
          if (!props) continue;
          try { if (!e.matches(sel)) continue; } catch (_) { continue; }
          for (const p of where) {
            for (const prop of props) { const c = cs(p).getPropertyValue(prop); if (c && c !== 'none' && c !== 'normal' && c.includes(v)) { hit = true; break; } }
            if (hit) break;
          }
          if (hit) break;
        }
        // (1) ::before·::after의 계산된 `content`에 값이 들어 있다(읽을 수 없는 다른 출처 시트의 규칙도 된다)
        if (!hit) {
          if (pc === null) {
            pc = '';
            for (const p of ['::before', '::after']) { const c = cs(p).content; if (c && c !== 'none' && c !== 'normal') pc += c; }
          }
          hit = pc !== '' && pc.includes(v);
        }
        if (hit) keep.push(n);
      }
      // 맨 앞은 이번 재료 모으기만의 nonce(`opts.arNonce`): 정제기는 이 값으로 시작하는 표지만 믿는다
      if (keep.length && opts.arNonce) { const mark = opts.arNonce + ' ' + keep.join(' '); grow(mark.length + 16); setAttr(e, 'data-tr-ar', mark); }
    } finally { attrMs += performance.now() - t; }
  };
  let pixels = 0, ruleCount = 0;
  // 직렬화(`getHTML`)와 `JSON.stringify`는 중간에 끊을 수 없고 글의 크기에 비례해 렌더러를 붙잡는다. 그래서 시작하기 전에 결과 글의 크기를 값싸게 어림해(속성 이름·값, 글자 노드, 우리가 다는 표지의 길이 합)
  // 한도(`maxHtmlBytes`)를 넘을 것 같으면 직렬화를 시작하지 않는다. 노드가 적어도 `data:` 그림·큰 인라인 글이 문서를 부풀릴 수 있다.
  let est = 0, texts = 0;
  const grow = (n) => { est += n; if (est > opts.maxHtmlBytes) throw new Error('html_budget'); };
  const walk = (root) => {
    // querySelectorAll은 그림자 루트 안의 노드까지 한꺼번에 목록으로 만들 수 있어, 노드 한도에서 멈추는 TreeWalker로 걷는다
    const tw = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    for (let e = tw.nextNode(); e; e = tw.nextNode()) {
      if (e.nodeType === 3) {
        grow(e.data.length);
        if ((++texts & 255) === 0) tick();
        const p = e.parentNode;
        // 글꼴은 보이게 그려진 글만 센다(숨긴 상자·보이지 않음·불투명도 0·크기 없음·문서 밖으로 밀어낸 글은 빼서, 그런 글만 쓰는 글꼴이 없어도 복사본은 같아 보인다)
        // 그려졌는지는 글 노드로 본다: 상자 없는 부모(`display: contents`)는 `checkVisibility()`가 늘 거짓이지만 그 안의 글은 그려진다.
        // 보이기(`visibility`)는 글이 물려받는 부모의 계산값, 숨김·불투명도는 상자가 있는 가장 가까운 조상과 그 위에서 본다
        if (p !== fontLast && p && p.nodeType === 1 && families.size < 256 && /\S/.test(e.data)) {
          fontLast = p;
          const ps = getComputedStyle(p), fam = ps.fontFamily;
          let b = p;
          while (b && b.nodeType === 1 && getComputedStyle(b).display === 'contents') b = b.parentElement;
          if (!families.has(fam) && ps.visibility === 'visible' && (!b || b.nodeType !== 1 || b.checkVisibility({ opacityProperty: true }))) {
            fontRange.selectNodeContents(e);
            const r = fontRange.getBoundingClientRect(), dx = scrollX, dy = scrollY, de = document.documentElement;
            if (r.width > 0 && r.height > 0 && r.right + dx > 0 && r.bottom + dy > 0 && r.left + dx < de.scrollWidth && r.top + dy < de.scrollHeight) families.add(fam);
          }
        }
        continue;
      }
      stat.nodes++;
      if (stat.nodes > opts.maxNodes) throw new Error('too_many_nodes');
      tick();
      const tag = e.tagName;
      const ln = e.localName;
      if (ln.includes('-') && !defSeen.has(ln) && defSeen.size < 256) { defSeen.add(ln); try { if (e.matches(':defined')) defined.push(ln); } catch (_) {} }
      // 바깥 SVG 파일의 아이콘 모음을 가리키는 `<use href="sprite.svg#id">`: 그 파일은 MHTML에 담기지 않아 따로 꺼낸다(`sprites`, 같은 출처만: 브라우저도 다른 출처의 것은 그리지 않는다)
      if (ln === 'use' && sprites.size < 16) {
        const h = e.getAttribute('href') || e.getAttribute('xlink:href') || '';
        if (h.includes('#') && !h.startsWith('#')) { try { const u = new URL(h, document.baseURI); if (u.origin === location.origin) { u.hash = ''; sprites.add(u.href); } } catch (_) {} }
      }
      // 페이지가 스스로 단 `data-tr-*`(우리 표지와 같은 이름)가 있는 요소는 스크립트로 직렬화해 그 속성을 뺀다(`serialize`): 정제기가 우리 표지로 읽지 않게.
      // `<template>`의 내용은 이 걸음이 들어가지 않으므로 늘 스크립트로 직렬화한다(그 안의 페이지 표지도 빼도록)
      const at = e.attributes;
      if (tag === 'TEMPLATE') soil(e);
      grow(tag.length * 2 + 5);
      for (let i = 0; i < at.length; i++) { const an = at[i].name; if (isTr(an)) soil(e); grow(an.length + at[i].value.length + 4); }
      markAttrRead(e);
      markFinished(e);
      if (tag === 'DETAILS') plainDetails(e);
      if ((e.scrollTop || e.scrollLeft) && e !== document.scrollingElement && e !== document.body && e !== de) {
        setAttr(e, 'data-tr-sc', Math.round(e.scrollLeft) + ',' + Math.round(e.scrollTop));
        stat.scrolls++;
      }
      if (tag === 'CANVAS') {
        const b = box(e); stat.canvases++; stat.canvasArea += b.w * b.h;
        setAttr(e, 'data-tr-box', b.d + '|' + b.w + '|' + b.h);
        // 인코딩(toDataURL)은 화소 수에 비례해 렌더러를 붙잡으므로, 읽기 전에 크기를 보고 화소 예산을 넘는 캔버스는 읽지 않는다(기준 화면에서 오린 조각이 대신한다)
        const px = (e.width || 0) * (e.height || 0);
        let read = false;
        if (pixels + px > opts.maxCanvasPixels) { stat.big++; }
        else {
          pixels += px;
          try {
            const u = e.width > 0 && e.height > 0 ? e.toDataURL('image/png') : '';
            if (!u) { stat.unreadable++; }
            else if (u.length > opts.maxCanvasBytes) { stat.big++; }
            else { grow(u.length); setAttr(e, 'data-tr-cv', u); read = true; }
          } catch (_) { stat.unreadable++; }
        }
        if (!read) stat.canvasUnread += b.w * b.h;
        cand(e, read ? 'r' : 'c');
      } else if (tag === 'IFRAME' || tag === 'OBJECT' || tag === 'EMBED' || tag === 'FRAME') {
        const b = box(e); stat.frames++; stat.frameArea += b.w * b.h;
        setAttr(e, 'data-tr-box', b.d + '|' + b.w + '|' + b.h);
        cand(e, 'f');
      } else if (tag === 'VIDEO' || tag === 'AUDIO') {
        const b = box(e); stat.videos++;
        setAttr(e, 'data-tr-box', b.d + '|' + b.w + '|' + b.h);
        if (tag === 'VIDEO') cand(e, 'v');
      } else if (tag === 'IMG') {
        if (e.currentSrc) { grow(e.currentSrc.length + 16); setAttr(e, 'data-tr-src', e.currentSrc); }
        imgCand(e);
        if (e.currentSrc.startsWith('blob:') && blanks.length < 64) {
          const r = e.getBoundingClientRect();
          if (r.width * r.height >= 1 && getComputedStyle(e).visibility === 'visible') { setAttr(e, 'data-tr-bk', 'b' + blanks.length); blanks.push(['b', r.left, r.top, r.width, r.height]); }
        }
      } else if (tag === 'INPUT') {
        const ty = (e.type || 'text').toLowerCase();
        if (ty === 'checkbox' || ty === 'radio') { if (e.checked) setAttr(e, 'checked', ''); else delAttr(e, 'checked'); }
        else if (!SECRET_INPUT.has(ty) && !(globalThis.__trPw && globalThis.__trPw.has(e)) && ty !== 'submit' && ty !== 'button' && ty !== 'reset' && ty !== 'image' && e.value !== (e.getAttribute('value') || '')) { grow(e.value.length + 8); setAttr(e, 'value', e.value); }
      } else if (tag === 'OPTION') {
        if (e.selected) setAttr(e, 'selected', ''); else delAttr(e, 'selected');
      } else if (e.localName === 'style') {
        liveRules(e);
      }
      const sr = e.shadowRoot;
      if (sr) { roots.push(sr); walk(sr); }
    }
  };
  // 직렬화(HTML 조각 직렬화 규칙): 옆 표(`ov`)의 속성을 끼워 넣고 페이지가 단 `data-tr-*`는 뺀다. 표에 없는 가지(`dirty`가 아닌 요소)의 안쪽은 `getHTML`이 쓴다.
  // 그림자 루트는 이 걸음이 찾은 열린 루트(`roots`)만 담는다(닫힌 루트는 스크립트로 안을 볼 수 없어 표지를 가를 수 없다).
  const NS_H = 'http://www.w3.org/1999/xhtml', NS_S = 'http://www.w3.org/2000/svg', NS_M = 'http://www.w3.org/1998/Math/MathML';
  const VOID = new Set(['area', 'base', 'basefont', 'bgsound', 'br', 'col', 'embed', 'frame', 'hr', 'img', 'input', 'keygen', 'link', 'meta', 'param', 'source', 'track', 'wbr']);
  const RAW = new Set(['style', 'script', 'xmp', 'iframe', 'noembed', 'noframes', 'plaintext', 'noscript']);
  const isTr = (n) => n.length > 8 && (n.charCodeAt(0) | 32) === 100 && n.slice(0, 8).toLowerCase() === 'data-tr-';
  const escA = (s) => /[&"<>\xa0]/.test(s) ? s.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/\xa0/g, '&nbsp;') : s;
  const escT = (s) => /[&<>\xa0]/.test(s) ? s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/\xa0/g, '&nbsp;') : s;
  const attrOut = (a) => {
    const ns = a.namespaceURI, l = a.localName;
    return !ns ? l : ns === 'http://www.w3.org/XML/1998/namespace' ? 'xml:' + l : ns === 'http://www.w3.org/2000/xmlns/' ? (l === 'xmlns' ? 'xmlns' : 'xmlns:' + l) : ns === 'http://www.w3.org/1999/xlink' ? 'xlink:' + l : a.name;
  };
  const GH = { serializableShadowRoots: false, shadowRoots: roots };
  let rootSet = null, serN = 0;
  const startTag = (e, tag) => {
    const m = ov.get(e);
    let s = '<' + tag;
    const at = e.attributes;
    for (let i = 0; i < at.length; i++) {
      const a = at[i], n = attrOut(a);
      if (isTr(n)) continue;
      let v = a.value;
      if (m && !a.namespaceURI && m.has(n)) { v = m.get(n); if (v === null) continue; }
      s += ' ' + n + '="' + escA(v) + '"';
    }
    // 새로 다는 표지는 뒤에(우리 `data-tr-*`는 페이지가 같은 이름을 달았어도 우리 값으로)
    if (m) for (const [n, v] of m) if (v !== null && (isTr(n) || !e.hasAttribute(n))) s += ' ' + n + '="' + escA(v) + '"';
    return s + '>';
  };
  const kids = (p, js) => { let s = ''; for (let c = p.firstChild; c; c = c.nextSibling) s += node(c, p, js); return s; };
  const node = (c, p, js) => {
    const t = c.nodeType;
    if (t === 3) return p.nodeType === 1 && p.namespaceURI === NS_H && RAW.has(p.localName) ? c.data : escT(c.data);
    if (t === 8) return '<!--' + c.data + '-->';
    if (t === 7) return '<?' + c.target + ' ' + c.data + '>';
    if (t !== 1) return '';
    if ((++serN & 255) === 0) tick();
    const ns = c.namespaceURI, html = ns === NS_H;
    const tag = html || ns === NS_S || ns === NS_M ? c.localName : c.tagName;
    let s = startTag(c, tag);
    if (html && VOID.has(c.localName)) return s;
    const tpl = html && c.localName === 'template';
    // 표에 없는 가지: 안쪽은 브라우저가 직렬화한다(`<template>`의 내용 안은 `js`: 그 안의 페이지 표지도 빼도록 끝까지 스크립트로)
    if (!js && !tpl && !dirty.has(c)) return s + c.getHTML(GH) + '</' + tag + '>';
    const sr = c.shadowRoot;
    if (sr && rootSet.has(sr)) {
      s += '<template shadowrootmode="' + sr.mode + '"' + (sr.delegatesFocus ? ' shadowrootdelegatesfocus=""' : '') + (sr.serializable ? ' shadowrootserializable=""' : '') + (sr.clonable ? ' shadowrootclonable=""' : '') + '>';
      s += kids(sr, js) + (tail.get(sr) || '') + '</template>';
    }
    return s + kids(tpl ? c.content : c, js || tpl) + (tail.get(c) || '') + '</' + tag + '>';
  };
  let html = '';
  // 동결 때 적은 컨트롤(`controls::CAPTURE_CONTROLS`가 붙들어 둔 요소)에 그 순번을 단다(`data-tr-c`): HTML 복사본에서 누른 것이 어느 컨트롤인지 요소로 가린다.
  // 한 번만 쓴다(다음 동결은 컨트롤을 새로 읽는다). 사이트가 스스로 단 같은 이름의 속성은 복사본에 담지 않는다(다른 컨트롤로 읽히지 않게)
  const ctl = globalThis.__trCtlEls;
  globalThis.__trCtlEls = null;
  const marked = new Set();
  try {
    if (Array.isArray(ctl)) ctl.forEach((w, i) => { const el = w && w.deref ? w.deref() : null; if (el && el.isConnected && !marked.has(el)) { marked.add(el); setAttr(el, 'data-tr-c', String(i)); } });
    freezeAnimations();
    walk(document);
    // adoptedStyleSheets: 규칙 글을 `<style>`로 그 부모(문서는 `<head>`, 그림자 루트는 루트)의 끝에 덧붙여 직렬화한다(살아 있는 문서에는 넣지 않는다).
    // 글 안의 `</style`은 CSS 이스케이프(`<\/style`)로 바꿔 요소를 일찍 닫지 않게 한다
    const adopt = (root, host) => {
      const sheets = root.adoptedStyleSheets || [];
      if (!sheets.length) return;
      let css = '';
      // 뷰포트 밖까지 찍는 동안 잠깐 붙인 우리 시트(`freeze::quiet`)는 페이지의 것이 아니라 뺀다
      for (const s of sheets) if (s !== globalThis.__trQuiet?.sheet) css += rules(s) + '\n';
      if (!css.trim()) return;
      grow(css.length + 16);
      tail.set(host, (tail.get(host) || '') + '<style>' + css.replace(/<\/(style)/gi, '<\\/$1') + '</style>');
      soil(host.nodeType === 11 ? host.host : host);
      stat.adopted++;
    };
    adopt(document, document.head || de);
    for (const r of roots) adopt(r, r);
    tick();
    // 문서 유형 선언은 배치 방식(표준·제한적 호환·호환)을 정한다: 살아 있던 문서와 같은 방식이 되도록 선언을 같은 모양으로 쓴다(선언이 없거나 호환 방식이면 선언을 쓰지 않는다)
    const dt = document.doctype;
    const pub = dt ? (dt.publicId || '').toLowerCase() : '';
    const limited = document.compatMode === 'CSS1Compat' && (pub.startsWith('-//w3c//dtd xhtml 1.0 transitional//') || pub.startsWith('-//w3c//dtd xhtml 1.0 frameset//') || (!!dt.systemId && (pub.startsWith('-//w3c//dtd html 4.01 transitional//') || pub.startsWith('-//w3c//dtd html 4.01 frameset//'))));
    const doctype = document.compatMode === 'BackCompat' || !dt ? '' : limited ? '<!doctype html public "-//W3C//DTD XHTML 1.0 Transitional//EN">' : '<!doctype html>';
    rootSet = new Set(roots);
    soil(de);
    html = doctype + node(de, document, false);
  } catch (e) {
    return fail(String(e && e.message || e).slice(0, 60), stat);
  }
  const vv = window.visualViewport;
  // 보이게 그려진 글이 쓰는 웹 글꼴: 그 글(`families`)의 글꼴 목록의 첫 이름이 불러온(`loaded`) 웹 글꼴인 것. 스크립트로 불러왔어도 숨은 글만 쓰는 글꼴은 들지 않는다
  const fonts = [];
  try {
    const norm = (f) => f.trim().replace(/^["']|["']$/g, '').toLowerCase();
    const loaded = new Set();
    for (const f of document.fonts) if (f.status === 'loaded') loaded.add(norm(f.family));
    for (const fam of families) { const first = norm(fam.split(',')[0]); if (loaded.has(first) && !fonts.includes(first)) fonts.push(first); }
  } catch (_) {}
  return JSON.stringify({
    ok: true, base: document.baseURI, html, css: live, anim: animCss, animCut, cands, stat, shadow: roots.length,
    dark: matchMedia('(prefers-color-scheme: dark)').matches, p3: matchMedia('(color-gamut: p3)').matches, zoom: vv ? vv.scale : 1,
    doc: { w: Math.max(de.scrollWidth, document.body ? document.body.scrollWidth : 0), h: Math.max(de.scrollHeight, document.body ? document.body.scrollHeight : 0) },
    lines: textLines(document.body), defined, fonts, blanks, sprites: [...sprites],
    ms: Math.round(performance.now() - t0),
  });
})"#
);

/// 복사본을 검증하는 숨은 대상에서 보이는 글의 줄 해시(`HYBRID_CAPTURE`의 `lines`와 견준다, `hybrid::verify`).
pub const HYBRID_TEXT_LINES: &str = concat!(text_lines_js!(), "(document.body)");

/// 이 창이 지금 P3 색역 디스플레이에 있는가(`HYBRID_CAPTURE`의 `p3`와 같은 질문). 기준 화면을 찍은 뒤에 다시 물어 창이 디스플레이를 옮겼는지 본다.
/// 문서의 스타일시트 주소들(`@import`로 들어온 것 포함, 깊이 4·64개까지). 인라인 `<style>`은 주소가 없어 뺀다. 다른 출처 시트의 안쪽은 읽을 수 없어 그 시트의 주소까지만 담긴다.
pub const HYBRID_SHEETS: &str = "(() => { const out = []; const seen = new Set(); const walk = (s, d) => { if (!s || d > 4 || out.length >= 64) return; try { const h = s.href; if (h && !seen.has(h)) { seen.add(h); out.push(h); } for (const r of s.cssRules) { if (r.styleSheet) walk(r.styleSheet, d + 1); } } catch (_) {} }; for (const s of document.styleSheets) walk(s, 0); return out; })()";

/// 원본 글로 다시 받은 스타일시트 가운데 페이지가 CSS 객체 모델로 고친 것(`insertRule`로 넣은 규칙, `rule.style.display='none'`처럼 자리에서 고친 규칙)과 그 고친 글: [[주소, 글]].
/// 고친 글은 바뀌지 않은 규칙은 원본 글 그대로, 고치거나 넣은 규칙만 살아 있는 규칙의 글로 쓰고 지운 규칙은 뺀 것이다(브라우저가 다시 쓴 글은 `var()`가 든 약식 속성을 빈 값으로 뺀다).
/// 인자: [[주소, 원본 글]]. 같은 주소의 살아 있는 스타일시트(`@import`로 들어온 것 포함)의 규칙을 원본 글을 다시 읽은 규칙과 견준다(`@import` 규칙은 빼고).
/// 다른 출처라 규칙을 못 읽는 스타일시트는 페이지도 고칠 수 없으므로 견주지 않는다.
pub const HYBRID_SHEET_EDITED: &str = r#"(pairs) => {
  const live = new Map();
  const walk = (s, d) => { if (!s || d > 4) return; try { if (s.href && !live.has(s.href)) live.set(s.href, s); for (const r of s.cssRules) if (r.styleSheet) walk(r.styleSheet, d + 1); } catch (_) {} };
  for (const s of document.styleSheets) walk(s, 0);
  // The source text's top-level rules, in order (strings, comments and nested blocks kept whole).
  const split = (t) => {
    const parts = []; let depth = 0, start = 0, q = null;
    for (let i = 0; i < t.length; i++) {
      const c = t[i];
      if (q) { if (c === '\\') i++; else if (c === q) q = null; }
      else if (c === '/' && t[i + 1] === '*') { const e = t.indexOf('*/', i + 2); i = e < 0 ? t.length : e + 1; }
      else if (c === '"' || c === "'") q = c;
      else if (c === '{') depth++;
      else if (c === '}') { if (--depth <= 0) { depth = 0; parts.push(t.slice(start, i + 1)); start = i + 1; } }
      else if (c === ';' && depth === 0) { parts.push(t.slice(start, i + 1)); start = i + 1; }
    }
    if (t.slice(start).trim()) parts.push(t.slice(start));
    return parts.filter((p) => p.trim());
  };
  const out = [];
  for (const [href, text] of pairs) {
    const s = live.get(href);
    if (!s) continue;
    try {
      const own = [...s.cssRules].filter((r) => r.type !== 3);
      const tmp = new CSSStyleSheet();
      tmp.replaceSync(text);
      const re = tmp.cssRules;
      if (re.length === own.length && own.every((r, i) => r.cssText === re[i].cssText)) continue;
      // Edited: keep each unchanged rule's source text (the browser's own serialization drops shorthands written with var()),
      // and use the live text only for rules the page edited or inserted. Rules it deleted are left out.
      // Everything follows the live order, @import rules included: a rule inserted right after an @import stays after it (the imported sheet is inlined there).
      // An @import chunk is matched by the sheet it loads, its layer and its media (the same sheet imported for screen and for print are two rules);
      // one the page deleted is left out. A constructed sheet ignores @import, so the media text is normalized by reading it back as an @media rule.
      const one = new CSSStyleSheet();
      const imported = (c) => {
        const t = c.replace(/\/\*[\s\S]*?\*\//g, '').trim();
        const m = /^@import\s+(?:url\(\s*)?(["']?)([^"')\s]+)\1\s*\)?/i.exec(t);
        if (!m) return null;
        let url; try { url = new URL(m[2], href).href; } catch (_) { return null; }
        let rest = t.slice(m[0].length).replace(/;\s*$/, '').trim(), layer = null;
        const l = /^layer(?:\(\s*([^)]*?)\s*\))?/i.exec(rest);
        if (l) { layer = l[1] || ''; rest = rest.slice(l[0].length).trim(); }
        if (/^supports\(/i.test(rest)) { let d = 0, i = 0; for (; i < rest.length; i++) { if (rest[i] === '(') d++; else if (rest[i] === ')' && --d === 0) break; } rest = rest.slice(i + 1).trim(); }
        let media = '';
        if (rest) try { one.replaceSync('@media ' + rest + '{}'); media = one.cssRules[0].media.mediaText; } catch (_) { media = rest; }
        return url + '|' + layer + '|' + media;
      };
      const chunks = split(text).map((c) => { let key = null; const imp = imported(c); if (imp) key = '@import ' + imp; else try { one.replaceSync(c); if (one.cssRules.length === 1 && one.cssRules[0].type !== 3) key = one.cssRules[0].cssText; } catch (_) {} return { c, key, imp }; });
      const at = new Map();
      chunks.forEach((x, j) => { if (x.key !== null) { if (!at.has(x.key)) at.set(x.key, []); at.get(x.key).push(j); } });
      const merged = []; let j = 0;
      const upTo = (k) => { for (; j < k; j++) if (chunks[j].key === null) merged.push(chunks[j].c); };
      const keyOf = (r) => { if (r.type !== 3) return r.cssText; try { return '@import ' + (r.styleSheet && r.styleSheet.href || new URL(r.href, href).href) + '|' + r.layerName + '|' + r.media.mediaText; } catch (_) { return r.cssText; } };
      for (const r of s.cssRules) {
        const list = at.get(keyOf(r)) || [];
        while (list.length && list[0] < j) list.shift();
        if (list.length) { const k = list.shift(); upTo(k); merged.push(chunks[k].c); j = k + 1; }
        else merged.push(r.cssText);
      }
      upTo(chunks.length);
      out.push([href, merged.join('\n')]);
    } catch (_) {}
  }
  return out;
}"#;

/// 이미 불러온 같은 출처의 글꼴·그림을 **브라우저의 HTTP 캐시에서만** 꺼낸다(`fetch`의 `cache:'only-if-cached'`는 캐시에 없으면 네트워크로 가지 않고 실패한다). 인자: (주소들, 하나의 한도 바이트, 합 한도 바이트).
/// 다른 출처는 이 방식이 허용되지 않아 건너뛴다. 돌려주는 것은 [[주소, 응답의 콘텐츠 유형, base64 본문]]이다. 네트워크 요청이 일어나지 않으므로 동결이 새로 무언가를 받아 오지 않는다.
pub const HYBRID_CACHE_ONLY: &str = r#"(async (urls, one, total) => {
  const out = []; let sum = 0;
  const b64 = (buf) => { const u = new Uint8Array(buf); let s = ''; for (let i = 0; i < u.length; i += 0x8000) s += String.fromCharCode.apply(null, u.subarray(i, i + 0x8000)); return btoa(s); };
  for (const u of urls) {
    if (sum >= total) break;
    try {
      if (new URL(u).origin !== location.origin) continue;
      const r = await fetch(u, { cache: 'only-if-cached', mode: 'same-origin', credentials: 'omit' });
      if (!r.ok) continue;
      const len = Number(r.headers.get('content-length')) || 0;
      if (len > one) continue;
      const buf = await r.arrayBuffer();
      if (buf.byteLength === 0 || buf.byteLength > one || sum + buf.byteLength > total) continue;
      sum += buf.byteLength;
      out.push([u, r.headers.get('content-type') || '', b64(buf)]);
    } catch (_) {}
  }
  return out;
})"#;

pub const HYBRID_GAMUT: &str = "matchMedia('(color-gamut: p3)').matches";

/// 안쪽 스크롤 상자에서 늘 보이는 스크롤 막대(마우스를 쓰는 맥)가 자리를 차지한 띠(`hybrid::compare::Strips`). 기준 화면과 같은 상태(문서 뿌리의 막대를 숨겼다)에서 잰다.
/// 막대가 자리를 차지한 상자(`overflow`가 `auto`·`scroll`이고 테두리를 뺀 크기가 안쪽 크기보다 2 CSS px 이상 크다. 양쪽 가장자리에 자리를 남기는 상자는 뺀다)의 막대 자리만, 보이고 조상이 잘라 낸 곳을 뺀 만큼 적는다.
/// 상자마다 검증하는 숨은 대상에 붙일 규칙(`room`)도 만든다: 그 대상은 안쪽 막대가 겹치는 막대로 바뀌면 자리를 차지하지 않으므로, 살아 있던 테두리 상자 크기에 막대 두께만큼 안쪽 여백을 더해
/// 같은 내용 영역으로 배치한다(선택자는 문서 뿌리부터 같은 이름 형제 순번으로 적는다. 복사본에서 다른 요소를 가리키면 배치가 어긋나 검증이 떨어진다).
/// 돌려준다: 뷰포트 폭(CSS px) `vw`, 스크롤 위치 `x`·`y`, 띠 `strips`(문서 CSS px: x, y, 폭, 높이, 400개까지), 상자마다의 규칙 글 `room`과 상자 `boxes`(같은 순서).
pub const HYBRID_SCROLLBAR_STRIPS: &str = r#"(() => {
  const strips = [], rules = [], boxes = [], se = document.scrollingElement, px = (v) => parseFloat(v) || 0;
  // offset·client 크기는 정수로 반올림되고 테두리는 소수다(확대한 페이지에서 1px 테두리가 0.8px): 그 차이(2px 안)는 막대가 아니다
  const bar = (d) => (d >= 2 ? d : 0);
  const path = (el) => {
    const parts = [];
    for (let e = el; e !== document.documentElement; e = e.parentElement) {
      let i = 1;
      for (let s = e.previousElementSibling; s; s = s.previousElementSibling) if (s.localName === e.localName) i++;
      parts.unshift(`${CSS.escape(e.localName)}:nth-of-type(${i})`);
    }
    return ':root>' + parts.join('>');
  };
  const scrolls = (v) => v === 'auto' || v === 'scroll';
  // 조상의 잘라 내는 상자(안쪽 크기)와 겹치는 만큼만 남긴다
  const clip = (el, r) => {
    for (let p = el.parentElement; p && p !== se && p !== document.documentElement; p = p.parentElement) {
      const s = getComputedStyle(p);
      if (s.overflowX === 'visible' && s.overflowY === 'visible') continue;
      const b = p.getBoundingClientRect(), kx = p.offsetWidth ? b.width / p.offsetWidth : 1, ky = p.offsetHeight ? b.height / p.offsetHeight : 1;
      const x0 = b.left + p.clientLeft * kx, y0 = b.top + p.clientTop * ky, x1 = x0 + p.clientWidth * kx, y1 = y0 + p.clientHeight * ky;
      r = [Math.max(r[0], x0), Math.max(r[1], y0), Math.min(r[2], x1), Math.min(r[3], y1)];
      if (r[0] >= r[2] || r[1] >= r[3]) return null;
    }
    return r;
  };
  const add = (el, x0, y0, x1, y1) => {
    const r = clip(el, [x0, y0, x1, y1]);
    if (r) strips.push([r[0] + scrollX, r[1] + scrollY, r[2] - r[0], r[3] - r[1]]);
  };
  for (const el of document.querySelectorAll('*')) {
    if (strips.length >= 400) break;
    if (el === se || el === document.documentElement || el === document.body) continue;
    const ow = el.offsetWidth, oh = el.offsetHeight, cw = el.clientWidth, ch = el.clientHeight;
    if (!ow || !oh || (ow <= cw && oh <= ch)) continue;
    const s = getComputedStyle(el);
    if (!scrolls(s.overflowX) && !scrolls(s.overflowY)) continue;
    const bl = px(s.borderLeftWidth), br = px(s.borderRightWidth), bt = px(s.borderTopWidth), bb = px(s.borderBottomWidth);
    const v = bar(ow - cw - bl - br), h = bar(oh - ch - bt - bb);
    // 양쪽 가장자리에 자리를 남기는 상자(`scrollbar-gutter: stable both-edges`)는 맞추지 않는다: 복사본이 다르게 배치되면 검증이 떨어진다
    if ((v <= 0 && h <= 0) || s.scrollbarGutter.includes('both-edges') || el.getRootNode() !== document || !el.checkVisibility({ visibilityProperty: true, opacityProperty: true })) continue;
    const b = el.getBoundingClientRect(), kx = b.width / ow, ky = b.height / oh;
    // 오른쪽에서 왼쪽으로 쓰는 상자는 막대가 왼쪽에 있다(`clientLeft`가 왼쪽 테두리보다 크다. 정수로 반올림되므로 125%의 0.8px 테두리에서는 1이다)
    const leftBar = bar(el.clientLeft - bl) > 0;
    // 테두리 상자 크기로 재므로 두 축을 모두 묶는다(한 축만 묶으면 `box-sizing`이 바뀐 다른 축이 테두리·여백만큼 줄어든다)
    let room = `box-sizing:border-box!important;width:${ow}px!important;min-width:0!important;max-width:none!important;height:${oh}px!important;min-height:0!important;max-height:none!important;`;
    if (v > 0) room += `padding-${leftBar ? 'left' : 'right'}:${px(s['padding' + (leftBar ? 'Left' : 'Right')]) + v}px!important;`;
    if (h > 0) room += `padding-bottom:${px(s.paddingBottom) + h}px!important;`;
    const sel = path(el);
    rules.push(`${sel}{${room}}`);
    boxes.push([sel, ow, oh, v > 0, h > 0, [px(s.paddingTop), px(s.paddingRight), px(s.paddingBottom), px(s.paddingLeft)], s.boxSizing]);
    if (v > 0) {
      const x0 = leftBar ? b.left + bl * kx : b.left + (bl + cw) * kx;
      add(el, x0, b.top + bt * ky, x0 + v * kx, b.bottom - bb * ky);
    }
    if (h > 0) add(el, b.left + bl * kx, b.top + (bt + ch) * ky, b.right - br * kx, b.top + (bt + ch + h) * ky);
  }
  return { vw: innerWidth, x: scrollX, y: scrollY, strips, room: rules, boxes };
})()"#;

/// 규칙이 묶을 상자들의 지금 막대 두께(`[세로 막대 폭, 가로 막대 높이]`, CSS px. 요소가 없으면 `null`). 인자: `boxes`(`HYBRID_SCROLLBAR_STRIPS`).
pub const HYBRID_SCROLLER_BARS: &str = r#"((boxes) => boxes.map(([sel]) => {
  const el = document.querySelector(sel);
  if (!el) return null;
  const s = getComputedStyle(el), px = (v) => parseFloat(v) || 0, bar = (d) => (d >= 2 ? d : 0);
  return [bar(el.offsetWidth - el.clientWidth - px(s.borderLeftWidth) - px(s.borderRightWidth)), bar(el.offsetHeight - el.clientHeight - px(s.borderTopWidth) - px(s.borderBottomWidth))];
}))"#;

/// 규칙(`HYBRID_SCROLLBAR_STRIPS`의 `room`)을 붙이기 전에, 규칙이 묶을 상자들이 검증하는 숨은 대상에서 저절로 살아 있던 크기로 배치되는지 본다.
/// 규칙은 상자를 살아 있던 크기로 묶으므로, 복사본에서 상자가 다른 크기로 배치되는 차이(빠진 크기 규칙 …)를 가린다. 선택자가 꼭 한 요소를 가리키고,
/// 테두리 상자 크기와 네 안쪽 여백이 1 CSS px 안에서 같고, `box-sizing`이 같고, 같은 축에 늘 보이는 막대가 자리를 차지해야 한다(뷰포트 밖까지 찍기 전이라 이 대상도 아직 막대가 자리를 차지한다).
/// 인자: `boxes`(`HYBRID_SCROLLBAR_STRIPS`의 `[선택자, 폭, 높이, 세로 막대, 가로 막대, [위, 오른쪽, 아래, 왼쪽 안쪽 여백], box-sizing]`). 돌려준다: 처음 어긋난 상자의 순번, 모두 맞으면 -1.
pub const HYBRID_SCROLLER_CHECK: &str = r#"((boxes) => {
  const px = (v) => parseFloat(v) || 0;
  for (let i = 0; i < boxes.length; i++) {
    const [sel, w, h, v, hb, pad, sizing] = boxes[i];
    let els;
    try { els = document.querySelectorAll(sel); } catch (_) { return i; }
    if (els.length !== 1) return i;
    const el = els[0], s = getComputedStyle(el);
    if (Math.abs(el.offsetWidth - w) > 1 || Math.abs(el.offsetHeight - h) > 1) return i;
    // 규칙은 안쪽 여백을 살아 있던 값으로 놓는다: 복사본의 여백이 다르면(빠진 규칙) 그 차이를 가리므로 같아야 한다
    if (s.boxSizing !== sizing || ['Top', 'Right', 'Bottom', 'Left'].some((k, j) => Math.abs(px(s['padding' + k]) - pad[j]) > 1)) return i;
    if (v && el.offsetWidth - el.clientWidth - px(s.borderLeftWidth) - px(s.borderRightWidth) < 2) return i;
    if (hb && el.offsetHeight - el.clientHeight - px(s.borderTopWidth) - px(s.borderBottomWidth) < 2) return i;
  }
  return -1;
})"#;

/// MHTML(`Page.captureSnapshot`)을 만들기 전에 이 문서가 이미 불러온 자원의 크기(바이트)를 어림한다. 자원 시간 기록의 `decodedBodySize`·`encodedBodySize`·`transferSize` 중 가장 큰 값을 더하고
/// (스크립트·데이터 요청은 MHTML에 담기지 않으므로 뺀다), 출처가 달라 크기를 알려 주지 않는 그림은 자연 크기의 화소 수(화소당 1바이트)로 어림한다. 숫자 하나를 돌려준다.
pub const HYBRID_SIZE_ESTIMATE: &str = r#"(() => {
  const SKIP = new Set(['script', 'fetch', 'xmlhttprequest', 'beacon', 'ping', 'navigation', 'iframe', 'frame']);
  const known = new Map();
  let total = 0;
  for (const e of performance.getEntriesByType('resource')) {
    if (SKIP.has(e.initiatorType)) continue;
    const n = Math.max(e.decodedBodySize || 0, e.encodedBodySize || 0, e.transferSize || 0);
    // 같은 주소를 여러 번 불러 기록이 여러 개여도 MHTML에는 한 번만 담긴다: 주소마다 가장 큰 값 하나만 센다
    const prev = known.get(e.name) || 0;
    if (n > prev) total += n - prev;
    known.set(e.name, Math.max(n, prev));
  }
  const seen = new Set();
  for (const i of document.images) {
    const u = i.currentSrc;
    if (!u || seen.has(u)) continue;
    seen.add(u);
    if (!(known.get(u) > 0)) total += Math.min((i.naturalWidth || 0) * (i.naturalHeight || 0), 64 * 1024 * 1024);
  }
  return total;
})"#;

/// HTML 복사본의 검증 대상(숨은 대상, 스크립트가 꺼진 정제본)이 다 그려질 때까지 기다린다: 글꼴 준비와 모든 그림 해독(그림자 루트 안 포함).
pub const HYBRID_SETTLE: &str = r#"(async () => {
  const imgs = [];
  const walk = (root) => { for (const e of root.querySelectorAll('*')) { if (e.tagName === 'IMG') imgs.push(e); if (e.shadowRoot) walk(e.shadowRoot); } };
  walk(document);
  await Promise.all([document.fonts ? document.fonts.ready : 0, ...imgs.map((i) => (i.decode ? i.decode().catch(() => 0) : 0))]);
  return { ready: document.readyState, imgs: imgs.length, broken: imgs.filter((i) => i.complete && i.naturalWidth === 0).length };
})()"#;

/// 검증 대상에서 안쪽 스크롤 상자들(`data-tr-sc`)과 문서 스크롤을 동결 때의 자리로 맞추고, 실제로 닿은 자리와 문서 크기를 돌려준다.
pub const HYBRID_APPLY_SCROLL: &str = r#"((x, y) => {
  const all = [];
  const walk = (root) => { for (const e of root.querySelectorAll('*')) { if (e.hasAttribute('data-tr-sc')) all.push(e); if (e.shadowRoot) walk(e.shadowRoot); } };
  walk(document);
  for (const e of all) { const [sx, sy] = e.getAttribute('data-tr-sc').split(',').map(Number); e.scrollTo({ left: sx, top: sy, behavior: 'instant' }); }
  scrollTo({ left: x, top: y, behavior: 'instant' });
  const de = document.documentElement;
  return { x: Math.round(scrollX), y: Math.round(scrollY), h: Math.max(de.scrollHeight, document.body ? document.body.scrollHeight : 0), boxes: all.length };
})"#;

#[cfg(test)]
mod budget_tests {
    use super::*;

    /// HTML 복사본 캡처는 살아 있는 문서를 바꾸지 않고(표지는 직렬화한 글에만 들어간다), 비밀 칸의 값은 읽지 않는다.
    #[test]
    fn the_hybrid_capture_never_mutates_the_live_page_and_never_reads_secret_inputs() {
        for call in ["setAttribute(", "removeAttribute(", "appendChild(", ".remove()", "insertBefore(", ".append(", "createElement(", "toggleAttribute(", "innerHTML =", "textContent ="] {
            assert!(!HYBRID_CAPTURE.contains(call), "the capture script mutates the page: {call}");
        }
        assert!(HYBRID_CAPTURE.contains("SECRET_INPUT = new Set(['password', 'hidden', 'file'])"));
        assert!(HYBRID_CAPTURE.contains("shadowRoots: roots") && HYBRID_CAPTURE.contains("adoptedStyleSheets"));
    }

    /// 구독 조회가 거부된 것은 모르는 것이다: 거짓(구독 없음 확정)이 아니라 `null`로 알려, 부른 쪽(`notifications_granted`)이 `Unknown`으로 다루게 한다.
    #[test]
    fn a_rejected_push_lookup_is_null_not_false() {
        let catch = PUSH_SUBSCRIBED.split("catch (e) {").nth(1).expect("catch block");
        assert!(catch.contains("return null;") && !catch.contains("return false"), "{catch}");
        // 서비스 워커를 쓸 수 없는 페이지는 구독 없음이 확정이다
        assert!(PUSH_SUBSCRIBED.contains("if (!navigator.serviceWorker) return false;"));
    }

    #[test]
    fn the_deep_freeze_replace_drops_only_the_visibility_check() {
        let opts = guard_opts(1_800_000);
        let normal = replace_script("https://a/", "tabripple://frozen/x", &opts, false);
        let deep = replace_script_even_if_visible("https://a/", "tabripple://frozen/x", &opts, false);
        assert!(normal.contains(VISIBLE_CHECK), "replace_script changed: update VISIBLE_CHECK");
        assert!(!deep.contains("visibilityState") && deep.contains("location.replace(to)") && deep.contains("'form-input'") && deep.contains("'paused-media'"));
        assert_eq!(normal.len() - deep.len(), VISIBLE_CHECK.len());
    }

    /// 복사본으로 바꿀 때의 새 문서 스크립트는 그 복사본 문서의 주소·저장 위치·시한을 싣고, 보이는 탭이면 교체 직전의 화면을 `data:` 그림으로 싣는다.
    #[test]
    fn the_swap_script_carries_the_place_and_the_screen_only_when_shown() {
        let page = "tabripple://frozen/f/abc";
        let hidden = swap_in_script(page, 0, 2400, 99, None);
        assert!(hidden.contains("\"page\":\"tabripple://frozen/f/abc\"") && hidden.contains("\"y\":2400") && hidden.contains("\"until\":99") && hidden.contains("\"img\":\"\""));
        let shown = swap_in_script(page, 0, 2400, 99, Some((&[0xFF, 0xD8, 0xFF], 1280.0, 800.0)));
        assert!(shown.contains("\"img\":\"/9j/\"") && shown.contains("\"w\":1280.0") && shown.contains("\"h\":800.0"));
        // 그림이 없으면 덮지 않는다(저장 위치로만 옮긴다)
        assert!(SWAP_IN.contains("if (!o.img || !de) return;"));
    }

    /// 양식 전송(POST)의 결과 문서는 기록 항목을 바꾸지 않고 새 항목으로 이동한다(원래 항목이 있어야 크롬의 다시 제출 확인으로 돌아갈 수 있다).
    #[test]
    fn a_post_result_navigates_instead_of_replacing() {
        let assign = replace_script("https://a/", "tabripple://frozen/x", &guard_opts(1), true);
        assert!(assign.contains("location.assign(to)") && !assign.contains("location.replace"));
    }

    /// 진단 로그(`navlog`)가 컨트롤러의 이동 스크립트를 이름으로 알아본다: `call_top`이 감싸 보낸 식도, 식의 내용은 이름에 새지 않는다.
    #[test]
    fn navigating_scripts_are_named_for_the_diagnostic_log() {
        let wrapped = |f: &str| format!("({f})({})", serde_json::json!(["https://secret.example/x", ["tabripple://frozen/"]]).to_string().trim_matches(['[', ']']));
        assert_eq!(script_name(&wrapped(REVIVE)), "revive");
        assert_eq!(script_name(&wrapped(REVIVE_AT)), "revive-at");
        assert_eq!(script_name(METRICS), "metrics");
        assert_eq!(script_name(&wrapped(SCROLL_TO)), "scroll-to");
        assert_eq!(script_name(&replace_script("https://a/", "tabripple://frozen/x", &guard_opts(1), false)), "freeze-replace");
        assert_eq!(script_name("document.title"), "other");
        assert!(!script_name(&wrapped(REVIVE)).contains("secret"));
    }

    /// 입력 중 표시는 2xx 쓰기 요청만으로 풀리지 않는다: 가드 스크립트는 요청이 입력 중인 칸의 저장이라는 근거(편집 뒤에 나감, 같은 출처, 본문에 값이 실림)를 모두 따진다.
    /// 요청은 프레임별로만 넘어간다.
    #[test]
    fn a_write_clears_the_in_progress_mark_only_with_proof_it_saved_the_fields() {
        assert!(GUARD.contains("s.at >= editAt") && GUARD.contains("s.origin === location.origin") && GUARD.contains("need.every"), "the proof checks changed");
        assert!(GUARD.contains("need.length > 0"), "a save with nothing to match must not clear the mark");
        assert!(TRACKER.contains("__trEditAt = Date.now()"), "the last edit time is what a request is matched against");
        assert_eq!(guard_opts(5), "{\"holdMs\":5}");
        let saves = vec![serde_json::json!({ "frame": "A", "at": 1 }), serde_json::json!({ "frame": "B", "at": 2 })];
        assert_eq!(guard_expr("{\"holdMs\":5}", &saves, "C"), format!("({GUARD})({{\"holdMs\":5}})"), "a frame with no requests gets the plain options");
        let a = guard_expr("{\"holdMs\":5}", &saves, "A");
        assert!(a.contains("\"saves\":[{\"at\":1,\"frame\":\"A\"}]") && !a.contains("\"B\""), "{a}");
    }

    /// 비밀번호 칸의 값은 `GUARD`·`TRACKER`가 기억하는 어디에도(`__trBase`·`__trLast`·`__trAct`·`__trSent`·`__trSaved`) 그대로 남지 않는다: 서명(`pwSig`)만 남는다.
    #[test]
    fn password_values_are_kept_only_as_signatures() {
        for script in [GUARD, TRACKER] {
            assert!(script.contains("if (isPw(el)) return pwSig(el.value);"), "cur() reads a password field verbatim");
            assert!(script.contains("const pwSig = (s) =>"));
        }
        assert!(TRACKER.contains("if (isPw(el)) return pwSig(el.defaultValue);"), "initial() reads a password field's default verbatim");
        // `cur`의 비밀번호 분기는 일반 값 분기보다 앞에 있어야 한다
        let c = TRACKER.find("const cur = (el) =>").unwrap();
        assert!(TRACKER[c..].find("isPw(el)").unwrap() < TRACKER[c..].find("'value' in el").unwrap());
    }

    /// 실제로 돌려 본다(노드가 있을 때): 사용자가 비밀번호 칸에 친 글·칸의 기본값이 도구의 전역 어디에도 그대로 남지 않고, 입력 중 판정은 그대로다
    /// (고치면 입력 중, 처음 값으로 되돌리거나 다시 비우면 아니다, 저장 근거가 맞으면 저장된 것으로 적힌다).
    #[test]
    fn password_fields_are_tracked_without_their_plaintext() {
        let node = ["node", "/usr/local/bin/node", "/opt/homebrew/bin/node"]
            .into_iter()
            .find(|n| std::process::Command::new(n).arg("--version").output().is_ok_and(|o| o.status.success()));
        let Some(node) = node else {
            eprintln!("node not found: skipping the run of the tracker script");
            return;
        };
        let harness = format!("{PW_HARNESS_PRE}\n{TRACKER};\nconst GUARD = {GUARD};\n{PW_HARNESS_POST}");
        let path = std::env::temp_dir().join(format!("trcore-pw-{}-{}.js", std::process::id(), crate::util::new_id()));
        std::fs::write(&path, harness).unwrap();
        let out = std::process::Command::new(node).arg(&path).output().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
    }

    const PW_HARNESS_PRE: &str = r#"
const handlers = {};
globalThis.addEventListener = (t, f) => { (handlers[t] = handlers[t] || []).push(f); };
globalThis.removeEventListener = () => {};
globalThis.ShadowRoot = class ShadowRoot {};
globalThis.MutationObserver = class MutationObserver { observe() {} disconnect() {} };
const field = (type, value, defaultValue) => ({ tagName: 'INPUT', type, value, defaultValue, nodeType: 1, parentElement: null, isConnected: true, readOnly: false, disabled: false,
  autocomplete: '', form: null, labels: [], isContentEditable: false, getClientRects: () => [1], closest: () => null });
const pw = field('password', '', 'preset-secret'), pw2 = field('password', '', ''), text = field('text', '', '');
// "비밀번호 보기" 시험용: 미리 채워진 칸(`pw3`)과, 사용자가 건드리기 전에 이미 보이게 바뀌는 칸(`pw4`)
const pw3 = field('password', 'toggle-secret', 'toggle-secret'), pw4 = field('password', 'pre-shown-secret', 'pre-shown-secret');
const fields = [pw, pw2, text, pw3, pw4];
globalThis.document = { readyState: 'complete', designMode: 'off', visibilityState: 'visible', body: null, querySelector: () => null,
  querySelectorAll: (s) => s.includes('input') ? fields : [], addEventListener() {}, removeEventListener() {} };
Object.defineProperty(globalThis, 'navigator', { value: { userActivation: { hasBeenActive: true } }, configurable: true });
globalThis.window = globalThis; globalThis.top = globalThis;
globalThis.location = { href: 'https://a.test/login', origin: 'https://a.test' };
const fire = (type, target) => (handlers[type] || []).forEach((f) => f({ isTrusted: true, type, key: 'a', composedPath: () => [target] }));
"#;

    const PW_HARNESS_POST: &str = r#"
const fail = (m) => { console.log('FAIL ' + m); process.exit(1); };
const secrets = ['hunter2', 'preset-secret', 's3cret!', 'toggle-secret', 'edited-secret', 'pre-shown-secret', 'late-secret'];
const leaks = (v) => typeof v === 'string' && secrets.some((s) => v.includes(s));
const stored = () => {
  const out = [];
  for (const [k, v] of globalThis.__trBase) if (fields.includes(k)) out.push(v);
  for (const [k, v] of globalThis.__trSent) out.push(v.v);
  for (const f of fields) for (const m of [globalThis.__trLast, globalThis.__trAct, globalThis.__trSaved]) if (m && m.has(f)) out.push(m.get(f));
  return out;
};
// 1) 앞선 키 없이 값이 바뀌었다: 처음 값은 기본값의 서명이다
pw.value = 'hunter2';
fire('input', pw);
const b = globalThis.__trBase.get(pw);
if (!/^pw:13:[0-9a-f]{16}$/.test(b)) fail('base of a changed password field is not a signature: ' + b);
if (!/^pw:7:[0-9a-f]{16}$/.test(globalThis.__trLast.get(pw))) fail('last value is not a signature');
// 2) 빈 칸을 누르고 친다(누를 때 `__trAct`가 적힌다), 그리고 폼을 보낸다
fire('keydown', pw2);
if (globalThis.__trBase.get(pw2) !== '') fail('an empty password field must sign as empty');
pw2.value = 's3cret!';
fire('input', pw2);
fire('submit', { elements: fields });
if (stored().some(leaks)) fail('a password was stored verbatim');
// 3) 입력 중 판정은 그대로다
if (GUARD({}).dirty !== true) fail('edited password fields are not dirty');
pw.value = 'preset-secret'; pw2.value = '';
if (GUARD({}).dirty !== false) fail('password fields restored to their first values are dirty');
pw2.value = '   ';
if (GUARD({}).dirty !== true) fail('a whitespace-only change is not dirty');
pw2.value = 's3cret!';
// 4) 저장 근거가 맞으면 저장된 것으로 적되 서명으로 적는다
const saves = [{ frame: 'F', at: Date.now() + 1000, origin: 'https://a.test', ct: 'application/json', body: JSON.stringify({ a: 's3cret!' }) }];
if (GUARD({ saves }).dirty !== false) fail('a matching save did not clear the mark');
if (!/^pw:7:/.test(globalThis.__trSaved.get(pw2))) fail('the saved value is not a signature');
if (stored().some(leaks)) fail('a password was stored verbatim after a save');
pw2.value = 's3cret!x';
if (GUARD({}).dirty !== true) fail('editing after a save is not dirty');
// 서로 다른 값은 서로 다른 서명이다
pw2.value = 's3cret!y';
fire('input', pw2);
if (globalThis.__trLast.get(pw2) === globalThis.__trLast.get(pw)) fail('signatures collide');
// 5) "비밀번호 보기": 칸의 type이 password → text → password로 바뀌어도 같은 비밀번호 칸이다
pw.value = 'preset-secret'; pw2.value = '';
if (GUARD({}).dirty !== false) fail('baseline is dirty before the show-password cases');
fire('keydown', pw3);
if (!/^pw:13:/.test(globalThis.__trBase.get(pw3))) fail('the pre-filled password field was not signed: ' + globalThis.__trBase.get(pw3));
pw3.type = 'text';
if (GUARD({}).dirty !== false) fail('revealing an unchanged password made it look edited');
// 보이는 동안 고치고 보낸다: 평문은 어디에도 남지 않는다
pw3.value = 'edited-secret';
fire('input', pw3);
fire('submit', { elements: [pw3] });
if (GUARD({}).dirty !== true) fail('editing a revealed password is not dirty');
if (!/^pw:13:/.test(globalThis.__trLast.get(pw3)) || !/^pw:13:/.test(globalThis.__trSent.get(pw3).v)) fail('a revealed password was not stored as a signature');
if (stored().some(leaks)) fail('a revealed password was stored verbatim');
// 다시 가리고 처음 값으로 되돌리면 맞게 가려낸다
pw3.type = 'password';
if (GUARD({}).dirty !== true) fail('the edit was forgotten after hiding the password again');
pw3.value = 'toggle-secret';
if (GUARD({}).dirty !== false) fail('restoring a hidden password to its first value is dirty');
if (stored().some(leaks)) fail('a password was stored verbatim after toggling back');
// 사용자가 건드리기 전에 이미 보이게 바뀐 칸도 비밀번호 칸으로 기억돼 있다(문서를 불러올 때 적어 둔다)
pw4.type = 'text';
fire('keydown', pw4);
if (!/^pw:16:/.test(globalThis.__trBase.get(pw4))) fail('a field revealed before the first touch was not signed: ' + globalThis.__trBase.get(pw4));
if (GUARD({}).dirty !== false) fail('a field revealed before the first touch looks edited');
pw4.value = 'edited-secret';
fire('input', pw4);
if (GUARD({}).dirty !== true) fail('editing a pre-revealed password is not dirty');
if (stored().some(leaks)) fail('a pre-revealed password was stored verbatim');
pw4.value = 'pre-shown-secret';
// 나중에 생긴 비밀번호 칸은 사용자가 누를 때 적어 둔다(누른 단추가 type을 바꾸기 전에)
const pw5 = field('password', 'late-secret', 'late-secret');
fields.push(pw5);
fire('pointerdown', { tagName: 'BUTTON', nodeType: 1, parentElement: null, closest: () => null, isContentEditable: false });
pw5.type = 'text';
fire('keydown', pw5);
if (!/^pw:11:/.test(globalThis.__trBase.get(pw5))) fail('a late password field revealed after a click was not signed: ' + globalThis.__trBase.get(pw5));
if (stored().some(leaks)) fail('a late password field was stored verbatim');
console.log('ok');
"#;
}
