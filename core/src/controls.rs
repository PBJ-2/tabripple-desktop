//! 동결할 때 적어 두는 "눌러 볼 수 있는 것들"(링크·단추·입력칸 …)과, 복사본 위에서 일어난 눌림이 그중 어느 것이었는지 가리는 일,
//! 되살린 페이지에서 같은 것을 확신 있게 찾았는지 판정하는 일. 페이지 쪽 읽기(`CAPTURE_CONTROLS`, `FIND_CONTROL`)는 격리 세계에서 돌고, 판정은 모두 여기(순수 함수)에서 한다.
//!
//! 원칙: 사용자가 누른 것은 사용자가 고른 것이다. 탭리플은 그 단추가 무엇을 하는지(취소·로그아웃·삭제·주문 …) 이름으로 따지지 않고,
//! 되살린 페이지에서 **같은 화면의 같은 것**을 확신 있게 찾았으면 누른다. 틀린 곳을 누르느니 아무것도 누르지 않는다: 확신이 없으면(없어졌다,
//! 같은 것이 여럿이다, 아주 다른 자리로 갔다, 다른 줄이다, 종류가 바뀌었다) 눌림을 버리고 되살리기만 한다.
//! - 줄: 동결 때 그 컨트롤이 놓인 줄(가까운 줄 상자의 키 속성·글자)을 알았으면, 되살린 페이지의 후보도 같은 줄일 때만 누른다.
//!   페이지에 하나뿐인 단추라도 같다(주문 A의 줄이 사라지고 같은 자리에 주문 B의 줄만 남았다). 같은 이름의 단추가 여럿인 목록은
//!   구조 경로나 자리가 아니라 줄로만 가리고, 그 줄을 알 수 없으면 누르지 않는다.
//! - 종류: 입력 칸의 type, 단추의 type(submit·button·reset·image)과 딸린 양식(보내는 방법·주소)이 동결 때와 같아야 한다
//!   (일반 단추가 전송 단추가 됐거나 다른 양식에 딸렸으면 다른 단추다: `Feat::btm`).
//! - 화면: 되살린 문서가 복사본의 그 문서가 아니면(리다이렉트 등) 모두 버린다. 해시로 화면을 고르는 앱의 길(`#/orders/A`, `#!/…`, `#orders/A`: `/`가 든 조각)도
//!   화면의 일부로 본다(`same_page`). 평범한 조각(`#top`)은 보지 않는다.
//! - 키보드: 복사본에서 친 키 가운데 되살린 페이지로 옮기지 못한 것이 하나라도 있으면(글자를 친 뒤 다른 데를 눌렀다, Tab·Enter·Esc,
//!   입력기 조합, 비밀 칸에 친 글자, 칸을 누르지 않고 친 키 …) 그 뒤의 눌림은 하나도 하지 않는다: 그 눌림은 도착하지 않은 입력을
//!   딛고 한 것이다(`decide`의 `typing_lost`). 되살리기만 한다.
//! - 비밀번호·카드·인증번호 칸에는 글자를 절대 옮기지 않는다.
//! - 글자는 되살린 칸을 알아본 그 자리에서 한 번에 확인하고(`TYPE_INTO`: 살아 있는 칸이 지금 초점을 갖고, 값이 복사본에서 그 칸을 누를 때의 값과 같고,
//!   비밀 칸이 아니고 종류가 같다) 누른 자리의 커서부터 친 차례대로 넣고 지운다. 엔터는 그 뒤에 진짜 키로 한 번 누른다.
use serde::{Deserialize, Serialize};

/// 비밀 칸으로 보는 이름·id·안내 글(동결 때 읽기와 글자를 넣기 직전 확인이 같은 식을 쓴다).
macro_rules! sens_re {
    () => {
        r"pass|pwd|card|cvc|cvv|ccnum|expir|otp|\bpin\b|ssn|security|secret|token|인증|비밀|카드|주민|계좌|보안"
    };
}

/// 비밀 칸으로 보는 자동완성 값(카드·일회용 코드·비밀번호). 동결 때 읽기와 글자를 넣기 직전 확인, 복사본의 HTML 판 정제(`hybrid`)가 같은 목록을 쓴다.
macro_rules! sens_ac_re {
    () => {
        r"cc-|one-time-code|password"
    };
}

/// 비밀 칸의 이름·id·안내 글인가(`sens_re!`와 같은 목록, 대소문자 무시). `\bpin\b`처럼 단어 경계가 붙은 항목은 경계를 지켜 찾는다.
pub fn sensitive_text(text: &str) -> bool {
    let low = text.to_lowercase();
    sens_re!().split('|').any(|alt| match alt.strip_prefix("\\b").and_then(|a| a.strip_suffix("\\b")) {
        Some(word) => low.match_indices(word).any(|(i, w)| {
            let before = low[..i].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let after = low[i + w.len()..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            before && after
        }),
        None => low.contains(alt),
    })
}

/// 자동완성 값이 카드·일회용 코드·비밀번호를 뜻하는가.
pub fn sensitive_autocomplete(ac: &str) -> bool {
    let low = ac.to_lowercase();
    sens_ac_re!().split('|').any(|alt| low.contains(alt))
}

/// 입력 칸의 값을 복사본에 남기면 안 되는가: 종류가 비밀번호·숨김·파일이거나, 자동완성이 비밀 값이거나, 이름·id·안내 글이 비밀 칸을 가리킨다.
/// 동결 때 칸을 읽는 규칙(`CAPTURE_CONTROLS`의 `sens`)과 같은 목록이다. `itype`은 소문자 종류(`input`이 아니면 빈 글).
pub fn sensitive_field(itype: &str, autocomplete: &str, name: &str, id: &str, placeholder: &str) -> bool {
    matches!(itype, "password" | "hidden" | "file") || sensitive_autocomplete(autocomplete) || sensitive_text(&format!("{name} {id} {placeholder}"))
}

/// 비밀 칸인가(`sensField(el)`): 종류가 비밀번호·숨김·파일이거나, 자동완성이 비밀 값이거나, 이름·id·안내 글·title·alt·라벨(`<label>`·`aria-label`·`aria-labelledby`가 가리키는 글)이
/// 비밀 칸을 가리킨다. 동결 때 칸 읽기(`CAPTURE_CONTROLS`의 `sens`)와 글자를 넣는 모든 길(`TYPE_INTO`·`TYPE_FOLLOW`·`follow_js!`)이 이 하나를 쓴다.
/// 예전의 두 판정(동결 때 읽기는 보이는 이름의 마지막 대안인 title·alt·안의 그림 alt까지, 글자 넣기는 라벨까지 봤다)이 본 것을 모두 본다:
/// 둘 중 하나라도 비밀 칸으로 본 칸은 지금도 비밀 칸이다(title로만 "Security code"라고 이름 붙인 칸).
macro_rules! sens_js {
    () => {
        concat!(
            r#"
  const SENS = /"#,
            sens_re!(),
            r#"/i, SENS_AC = /"#,
            sens_ac_re!(),
            r#"/;
  const sensLabel = (el) => {
    let t = '';
    try {
      t = (el.labels ? [...el.labels].map((l) => l.textContent).join(' ') : '') + ' ' + (el.getAttribute('aria-label') || '');
      const lb = el.getAttribute('aria-labelledby');
      if (lb) { const root = el.getRootNode(); t += ' ' + lb.split(/\s+/).map((i) => { const n = root.getElementById ? root.getElementById(i) : null; return n ? n.textContent : ''; }).join(' '); }
    } catch (e) {}
    return t;
  };
  const sensField = (el) => {
    const type = el.tagName.toLowerCase() === 'input' ? (el.type || 'text').toLowerCase() : '';
    // 안의 그림 alt는 예전 동결 때 읽기처럼 이름이 될 것(라벨·안내 글·title·alt)이 없을 때만 본다(편집 상자 안의 그림 설명을 늘 비밀 칸 표지로 읽지 않는다)
    const label = sensLabel(el), named = [label, el.getAttribute('placeholder'), el.getAttribute('title'), el.getAttribute('alt')].some((v) => v && v.trim());
    const img = named ? '' : ((el.querySelector && el.querySelector('img[alt]')) || {}).alt;
    return ['password', 'hidden', 'file'].includes(type) || SENS_AC.test((el.getAttribute('autocomplete') || '').toLowerCase()) ||
      SENS.test([el.getAttribute('name'), el.id, el.getAttribute('placeholder'), el.getAttribute('title'), el.getAttribute('alt'), img, label].join(' '));
  };"#
        )
    };
}

/// 단추가 놓인 줄(목록 항목·표 줄 …)을 알아보는 읽기: `rowOf(el)` → `{ key, text }`. 동결 때와 되살린 뒤가 같은 코드를 쓴다.
macro_rules! row_js {
    () => {
        r#"
  const ROWSEL = 'li,tr,[role=listitem],[role=row],[role=option],[role=article],article,[data-id],[data-key],[data-item-id],[data-row-id],[data-index],[itemscope]';
  // 줄 키 속성으로 줄을 찾지 않는 것: HTML 복사본은 `data-*` 속성을 지운 문서라 그 복사본에서 잰 줄(키가 빈 줄)은 이것으로 찾은 줄이다
  const ROWSEL_PLAIN = 'li,tr,[role=listitem],[role=row],[role=option],[role=article],article,[itemscope]';
  // `data-index`는 줄 자리 번호라 줄이 끼어들면 다른 줄로 옮겨 간다: 줄을 찾는 데만 쓰고 줄의 정체로는 쓰지 않는다(그런 줄은 글자로 맞춘다)
  const KEYATTRS = ['data-id', 'data-key', 'data-item-id', 'data-row-id', 'data-uid', 'itemid'];
  const rowText = (n) => { try { return String(n.innerText || n.textContent || '').replace(/\s+/g, ' ').trim(); } catch (e) { return ''; } };
  // 조상은 그림자 루트를 건너 그 주인(host)으로 이어진다: 줄 요소(사용자 정의 요소) 안의 그림자 루트에 든 단추도 그 줄의 것이다
  const rowUp = (n) => n.parentElement || (n.parentNode && n.parentNode.host) || null;
  const rowOf = (el, plain) => {
    let row = null;
    for (let p = rowUp(el), n = 0; p && n < 12 && p !== document.body && p !== document.documentElement; p = rowUp(p), n++) {
      if (p.matches(plain ? ROWSEL_PLAIN : ROWSEL)) { row = p; break; }
    }
    if (!row) {
      // 줄 표지가 없는 목록: 단추 자신의 글자보다 글자가 더 있는 가장 가까운 상자(너무 크면 줄이 아니다)
      const own = rowText(el).length;
      for (let p = rowUp(el), n = 0; p && n < 6 && p !== document.body && p !== document.documentElement; p = rowUp(p), n++) {
        const len = rowText(p).length;
        if (len > own + 3) { if (len <= 400) row = p; break; }
      }
    }
    if (!row) return { key: '', text: '' };
    let key = '';
    if (!plain) {
      for (const a of KEYATTRS) { const v = row.getAttribute(a); if (v) key += a + '=' + v.slice(0, 80) + ';'; }
      if (row.id && /^[A-Za-z][A-Za-z0-9_:.-]{0,80}$/.test(row.id)) key += 'id=' + row.id + ';';
    }
    return { key: key.slice(0, 200), text: rowText(row).slice(0, 120) };
  };"#
    };
}

/// 단추의 종류와 딸린 양식을 읽는 코드: `btOf(el)` → `<button>`·`input` 단추면 type(submit·button·reset·image)과, 양식에 딸렸으면
/// 그 양식(안정돼 보이는 id)과 보내는 방법·주소(단추의 formmethod·formaction이 앞선다). 단추가 아니면 빈 글. 동결 때와 되살린 뒤가 같은 코드를 쓴다.
/// (양식의 `action`·`method` 속성은 `getAttribute`로 읽는다: `form.action`은 name이 action인 칸이 있으면 그 칸을 돌려준다.)
macro_rules! bt_js {
    () => {
        r#"
  const btOf = (el) => {
    const tag = el.tagName.toLowerCase(), itype = tag === 'input' ? String(el.type || '').toLowerCase() : '';
    let t = '';
    if (tag === 'button') t = String(el.type || 'submit').toLowerCase();
    else if (['submit', 'image', 'reset', 'button'].includes(itype)) t = itype;
    else return '';
    const f = el.form;
    if (!f) return t;
    const get = (own, of) => (el.getAttribute(own) !== null ? el.getAttribute(own) : f.getAttribute(of)) || '';
    let to = '';
    try { const u = new URL(get('formaction', 'action'), document.baseURI); u.hash = ''; to = u.href; } catch (e) {}
    // 보내는 곳이 같은 두 양식(주소 없이 이 페이지로 보내는 양식 …)은 안정돼 보이는 양식 id로 가린다(실행마다 달라 보이는 id는 쓰지 않는다)
    const fid = f.getAttribute('id') || '';
    const fkey = /^[A-Za-z][A-Za-z0-9_-]{0,60}$/.test(fid) && !/\d{4,}/.test(fid) ? '#' + fid : '';
    return (t + ' form' + fkey + ' ' + (get('formmethod', 'method') || 'get').toLowerCase() + ' ' + to).slice(0, 300);
  };"#
    };
}

/// 눌림 상태를 읽는 코드: `stOf(el)` → `aria-pressed`·`aria-checked`와 체크 상자·라디오의 `checked`를 이은 글. 동결 때와 되살린 뒤가 같은 코드를 쓴다.
macro_rules! state_js {
    () => {
        r#"
  const stOf = (el) => {
    const type = el.tagName.toLowerCase() === 'input' ? String(el.type || '').toLowerCase() : '';
    return [el.getAttribute('aria-pressed') || '', el.getAttribute('aria-checked') || '', type === 'checkbox' || type === 'radio' ? (el.checked ? '1' : '0') : ''].join('|');
  };"#
    };
}

/// HTML 복사본에서 누른 자리의 맨 안쪽 요소를 알아보는 코드(복사본과 되살린 페이지가 같은 코드를 쓴다): `hitOf(n, copy)` → `Hit`의 모양
/// (태그, 제 글 `shownText`: 입력 칸은 값과 안내 글, 고르기 칸은 고른 항목, 그 밖에는 바로 아래 글 마디(자식 요소의 글은 넣지 않는다),
/// alt·aria-label·title, 그림 주소의 파일 이름, 링크 주소). 복사본(`copy`)에서는 복사본 서버의 주소(정제한 자원)는 비운다: 되살린 페이지에서 견주지 않는다.
macro_rules! hit_js {
    () => {
        r#"
  const hitFlat = (s) => String(s || '').replace(/\s+/g, ' ').trim();
  const shownText = (n) => {
    const tag = n.tagName.toLowerCase();
    if (tag === 'input' || tag === 'textarea') return hitFlat((n.value || '') + ' ' + (n.getAttribute('placeholder') || '')).slice(0, 200);
    if (tag === 'select') return hitFlat([...n.selectedOptions].map((o) => o.text).join(' ')).slice(0, 200);
    let t = '';
    for (const c of n.childNodes) if (c.nodeType === 3) t += c.data;
    return hitFlat(t).slice(0, 200);
  };
  const hitUrl = (v, copy) => {
    if (!v) return null;
    try { const u = new URL(v, document.baseURI); return /^https?:$/.test(u.protocol) && !(copy && u.origin === location.origin) ? u : null; } catch (e) { return null; }
  };
  const hitOf = (n, copy) => {
    const tag = n.tagName.toLowerCase(), g = (k) => hitFlat(n.getAttribute(k)).slice(0, 200);
    const src = hitUrl(n.getAttribute('src'), copy), href = tag === 'a' ? hitUrl(n.getAttribute('href'), copy) : null;
    if (href) href.hash = '';
    return { tag, name: shownText(n), alt: g('alt'), label: g('aria-label'), title: g('title'), src: src ? src.pathname.split('/').pop().slice(0, 200) : '', href: href ? href.href.slice(0, 400) : '' };
  };"#
    };
}
pub(crate) const HIT_JS: &str = hit_js!();

/// 목록 상자 항목의 글을 견준다(`sameOpt(live, rec)`): 공백을 모아 글 전체가 같아야 한다(`PREPARE_CLICK`, `cover::REPLAY_PRESS`).
/// 동결 때 적는 보이던 항목의 글(`Control::lo`, 이미지 복사본이 보낸다)은 80자에서 잘린다: 적은 글이 80자에 이르렀으면 잘렸을 수 있어
/// 앞 80자가 같은 다른 항목과 가를 수 없다. 그런 항목은 고르지 않는다(HTML 복사본이 보내는 200자 글도 같은 선으로 본다).
macro_rules! opt_key_js {
    () => {
        r#"
  const optFlat = (s) => String(s || '').replace(/\s+/g, ' ').trim();
  const sameOpt = (live, rec) => { const r = optFlat(rec); return r !== '' && r.length < 80 && optFlat(live).toLowerCase() === r.toLowerCase(); };"#
    };
}

/// 그려진 글자를 자리로 읽는 도구(이미지 복사본의 글자 층은 동결 때 글자 마디의 줄 상자마다 글자 상자 하나를 둔다: 되살린 페이지에서도 같은 단위로 잰다).
/// `frags(n, keep)` → 글자 마디 `n`의 줄 상자 가운데 `keep(사각형)`인 것과 그 조각의 글 `[{ r, s }]`(보이지 않는 글은 없다: visibility·opacity 0).
/// `eachText(root, each)` → `root` 안(열린 그림자 루트까지)의 글자 마디를 차례로 `each(n)`에 준다. `textAt(root, x, y)` → 그 자리를 덮은 줄 상자들의 글(없으면 빈 목록).
macro_rules! glyph_js {
    () => {
        r#"
  const glyphRange = document.createRange();
  const frags = (n, keep) => {
    const p = n.parentElement;
    if (!p || !n.data.trim()) return [];
    glyphRange.selectNodeContents(n);
    const rs = [...glyphRange.getClientRects()].filter((r) => r.width >= 1 && r.height >= 1);
    if (!rs.some(keep)) return [];
    if (getComputedStyle(p).visibility !== 'visible') return [];
    for (let e = p; e && e !== document.documentElement; e = e.parentElement || (e.parentNode && e.parentNode.host)) if (getComputedStyle(e).opacity === '0') return [];
    if (rs.length === 1) return [{ r: rs[0], s: n.data }];
    const out = rs.map((r) => ({ r, s: '' })), len = Math.min(n.data.length, 4000);
    for (let i = 0; i < len; i++) {
      glyphRange.setStart(n, i); glyphRange.setEnd(n, i + 1);
      const q = glyphRange.getClientRects()[0];
      if (!q) continue;
      const cx = q.left + q.width / 2, cy = q.top + q.height / 2;
      const f = out.find((o) => cx >= o.r.left - 1 && cx <= o.r.right + 1 && cy >= o.r.top - 1 && cy <= o.r.bottom + 1);
      if (f) f.s += n.data[i];
    }
    return out.filter((o) => keep(o.r));
  };
  const eachText = (root, each, budget = { n: 50000 }) => {
    const w = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    for (let n = w.nextNode(); n && budget.n-- > 0; n = w.nextNode()) {
      if (n.nodeType === 3) each(n);
      else if (n.shadowRoot) eachText(n.shadowRoot, each, budget);
    }
  };
  const textAt = (root, x, y) => {
    const out = [], on = (r) => x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    eachText(root, (n) => { for (const f of frags(n, on)) out.push(f.s); }, { n: 5000 });
    return out;
  };"#
    };
}

/// 복사본에서 컨트롤 안의 누른 자리에 있던 것(`PREPARE_CLICK`가 되살린 페이지의 그 자리에 같은 것이 있는지 본다).
/// HTML 복사본은 누른 맨 안쪽 요소의 모양(`hit_js!`의 `hitOf`)과 그것이 그 컨트롤 자신이었는지(`own`), 이미지 복사본(`text`)은 그 자리의 글자 층 글(`name`, 글자가 없던 자리면 빈 글)이다.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Hit {
    #[serde(default)]
    pub text: bool,
    #[serde(default)]
    pub own: bool,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub src: String,
    #[serde(default)]
    pub href: String,
}

impl Hit {
    /// 복사본이 보낸 것이 그 모양(글마다 400자 안)인가.
    pub fn valid(&self) -> bool {
        [&self.tag, &self.name, &self.alt, &self.label, &self.title, &self.src, &self.href].iter().all(|s| s.chars().count() <= 400)
    }
}

/// 열린 그림자 루트를 건너 보는 도구(동결 때 읽기·되살린 뒤 찾기·누르기가 같은 코드를 쓴다):
/// `up(n)`(부모 요소, 그림자 루트의 맨 위면 그 주인), `holds(a, b)`(a가 b이거나 그림자 경계를 건너 b를 품는다),
/// `deepAt(x, y)`(뷰포트 자리의 맨 위 요소, 열린 그림자 루트 안까지), `deepActive()`(초점이 있는 요소, 열린 그림자 루트 안까지).
/// 그림자 루트 안의 단추를 문서에서 찾으면 그 주인(host)만 보이고(`elementFromPoint`·`activeElement`), `contains`는 그림자 경계를 넘지 않는다.
macro_rules! deep_js {
    () => {
        r#"
  const up = (n) => n.parentElement || (n.parentNode && n.parentNode.host) || null;
  const holds = (a, b) => { for (let n = b; n; n = up(n)) if (n === a) return true; return false; };
  const deepAt = (x, y) => { let t = document.elementFromPoint(x, y); while (t && t.shadowRoot) { const u = t.shadowRoot.elementFromPoint(x, y); if (!u || u === t) break; t = u; } return t; };
  const deepActive = () => { let a = document.activeElement; while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement; return a; };"#
    };
}

/// 글자 칸의 종류(`fieldKind(el)`): 한 줄 입력(글·검색은 같은 종류, 메일·주소·전화는 저마다), textarea, 편집 가능한 상자. 글자 칸이 아니면 빈 글.
/// 누를 때(`PREPARE_CLICK`) 잰 것과 초점을 따라갈 때(`follow_js!`) 잰 것을 견준다.
macro_rules! field_kind_js {
    () => {
        r#"
  const fieldKind = (n) => {
    const tag = n.tagName.toLowerCase();
    if (tag === 'input') { const t = (n.type || 'text').toLowerCase(); return ['text', 'search'].includes(t) ? 'line' : ['email', 'url', 'tel'].includes(t) ? 'line:' + t : ''; }
    if (tag === 'textarea') return 'area';
    return n.isContentEditable ? 'edit' : '';
  };"#
    };
}

/// 초점을 따라가는 도구(`deep_js!`·`sens_js!` 뒤에 둔다): 누른 글자 칸(`el`)을 페이지가 같은 자리의 새 칸으로 바꿔 끼웠으면(위키백과의 검색 칸) 그 새 칸.
/// `follow(el)` → `{ el }`(새 칸) 또는 `{ why }`(따라가지 않는 까닭). 진짜로 바꿔 끼운 것만 따라간다:
/// 누른 칸이 문서에서 떨어졌거나 더는 그려지지 않고(display none·크기 0·visibility hidden), 지금 초점이 있는 요소가 같은 문서의 같은 종류의 글자 칸이며
/// (`fieldKind`: 한 줄 입력에서 textarea·편집 상자로는 가지 않는다), 그 가운데가 누를 때 잰 그 칸의 문서 상자(`__trTargetRect`) 안에 있고 크기가 거의 같고
/// (가로·세로 각각 25% 또는 8px 안), 쓸 수 있고 비밀 칸이 아니다(`sensField`). 누른 칸이 그대로 있는데 다른 칸(덮어 열린 상담 창의 입력 칸 …)이 초점을 가져갔으면 따라가지 않는다.
macro_rules! follow_js {
    () => {
        concat!(
            field_kind_js!(),
            r#"
  const shown = (n) => {
    if (!n || !n.isConnected) return false;
    const r = n.getBoundingClientRect(), cs = getComputedStyle(n);
    return r.width >= 1 && r.height >= 1 && cs.display !== 'none' && cs.visibility !== 'hidden';
  };
  const follow = (el) => {
    const a = deepActive(), R = globalThis.__trTargetRect, K = globalThis.__trTargetKind;
    if (!a || a === el || !R || a === document.body) return { why: 'the focus is not on another field' };
    if (shown(el)) return { why: 'the field that was clicked is still there' };
    if (a.ownerDocument !== document) return { why: 'the focused field is in another document' };
    if (!K || fieldKind(a) !== K) return { why: 'the focused field is of another kind' };
    if (a.disabled || a.readOnly || a.getAttribute('aria-readonly') === 'true') return { why: 'the focused field is not writable' };
    if (sensField(a)) return { why: 'the focused field is sensitive' };
    const r = a.getBoundingClientRect(), cx = r.left + scrollX + r.width / 2, cy = r.top + scrollY + r.height / 2;
    const fits = (v, w) => Math.abs(v - w) <= Math.max(8, w * 0.25);
    if (cx < R.x || cx > R.x + R.w || cy < R.y || cy > R.y + R.h || !fits(r.width, R.w) || !fits(r.height, R.h)) return { why: 'the focused field is not where the clicked field was' };
    return { el: a };
  };"#
        )
    };
}

/// 구조 경로 `path(el)`(동결 때와 되살린 뒤가 같은 코드를 쓴다): `#id > …` 또는 `:root > body:nth-of-type(1) > …`.
/// 열린 그림자 루트 안의 요소는 그 주인의 경로 뒤에 ` >>> `를 두고 루트 안의 경로를 잇는다(id가 하나뿐인지도 그 루트 안에서 본다). 문서의 요소는 예전과 같은 글이다.
macro_rules! path_js {
    () => {
        r#"
  const path = (el) => {
    const root = el.getRootNode(), parts = [];
    let cut = false;
    while (el && el.nodeType === 1 && el !== document.documentElement) {
      if (el.id && /^[A-Za-z][A-Za-z0-9_-]*$/.test(el.id) && root.querySelectorAll('#' + el.id).length === 1) { parts.unshift('#' + el.id); cut = true; break; }
      let i = 1;
      for (let s = el.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === el.tagName) i++;
      parts.unshift(el.tagName.toLowerCase() + ':nth-of-type(' + i + ')');
      el = el.parentElement;
    }
    if (root.host) return path(root.host) + ' >>> ' + parts.join(' > ');
    if (!cut) parts.unshift(':root');
    return parts.join(' > ');
  };"#
    };
}

/// 손가락 커서가 시작되는 요소인가(`pointerTop(el)`): 계산된 커서가 `pointer`이고 부모는 아니다(커서는 물려받으므로 그 안의 글자·아이콘은 세지 않는다).
/// 역할·처리기 속성 없이 스크립트 처리기만 단 상자(React·Vue의 `div onClick`)를 동결 때 적고 되살린 뒤 찾는 데 같이 쓴다.
macro_rules! pointer_js {
    () => {
        r#"
  const pointerTop = (el) => { if (getComputedStyle(el).cursor !== 'pointer') return false; const p = up(el); return !p || getComputedStyle(p).cursor !== 'pointer'; };
  // `t`(누를 자리의 맨 위 것)에서 `el`(누를 것)까지 올라가며 그 사이에 다른 받는 것(단추·링크·입력 칸·처리기 속성·손가락 커서가 시작되는 상자)이 있는가: 있으면 사용자가 본 것과 다른 것을 누르게 된다
  const ACTIVE = 'a[href],button,input,select,textarea,summary,label,[role=button],[role=link],[role=checkbox],[role=switch],[role=tab],[role=menuitem],[role=option],[role=radio],[role=combobox],[onclick],[contenteditable=""],[contenteditable=true]';
  const otherAt = (t, el) => { for (let n = t; n && n !== el; n = up(n)) if (n.nodeType === 1 && (n.matches(ACTIVE) || pointerTop(n))) return true; return false; };"#
    };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Other,
    Link,
    Button,
    /// 글자를 쓰는 칸(input 글자 종류, textarea, contenteditable).
    Text,
    Select,
    /// 체크박스·라디오·스위치.
    Check,
}

/// 동결 때 본 눌러 볼 수 있는 것 하나. 좌표는 문서 좌표(CSS px).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Control {
    pub k: Kind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub tag: String,
    /// 보이는 이름(aria-label, 라벨, 글자, 값, placeholder, title 순). 80자까지.
    pub name: String,
    /// 안정돼 보이는 고유 id(실행마다 달라 보이는 id는 비운다).
    pub id: String,
    /// 양식 칸의 name 속성.
    pub fname: String,
    /// 구조 경로(`#id > …` 또는 `:root > body:nth-of-type(1) > …`).
    pub path: String,
    pub href: String,
    /// input의 type.
    pub itype: String,
    pub role: String,
    /// 링크가 평범한가: 같은 탭에서 그 주소로 가는 것 말고 할 일이 없어 보인다(스크립트 처리기·메뉴 열기·같은 문서 안 이동 표지가 없다).
    pub plain: bool,
    /// 비밀번호·카드·인증번호 같은 칸.
    pub sens: bool,
    /// 누르면 양식을 보낸다(양식 안의 전송·종류 없는 `button`, `input` 전송·그림 단추). 이름으로 따지지 않는다.
    /// `bt`를 적지 않은 예전 복사본에서 되살린 단추의 종류가 바뀌었는지 볼 때만 쓴다.
    /// (예전 복사본에 남은 `risky` 칸은 읽지 않는다: 이름으로 눌림을 막지 않는다.)
    pub submit: bool,
    /// 단추의 type과 딸린 양식(보내는 방법·주소. `bt_js!`의 `btOf`). 단추가 아니면 빈 글, 이 칸이 없던 예전 복사본이면 None.
    pub bt: Option<String>,
    /// 동결 때 값이 비어 있었다.
    pub empty: bool,
    /// 동결 때 글자 칸(비밀 칸이 아니다)의 값(1000자까지, 더 길면 None). 복사본에서 그 칸에 친 글자는 되살린 칸의 값이 이것과 같을 때만 넣는다
    /// (페이지가 그 사이 값을 바꾸지 않았다: 사용자가 본 글 위에서 친 것이다). 이 칸이 없던 예전 복사본은 비어 있던 칸(`empty`)에만 넣는다.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub val: Option<String>,
    /// 같은 종류·이름의 것이 이 화면에 또 있다(목록의 같은 단추들): 구조 경로와 자리만으로는 어느 것인지 알 수 없다.
    pub rep: bool,
    /// 이것이 놓인 줄의 키 속성(`data-id` · 줄 id …)과 글자. 둘 다 비면 줄을 알 수 없다.
    pub rkey: String,
    pub rtext: String,
    /// 글자 칸의 autocomplete·inputmode 속성(글자를 넣을 때 되살린 칸과 같은지 본다).
    pub ac: String,
    pub im: String,
    /// 역할·처리기 속성 없이 손가락 커서로만 눌러 볼 수 있던 것(`pointer_js!`의 `pointerTop`). 되살린 뒤에도 같은 태그의 손가락 커서 요소에서 찾는다.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cur: bool,
    /// 눌림 상태(`state_js!`의 `stOf`: aria-pressed·aria-checked·체크 상자의 checked). 이 칸이 없던 예전 복사본이면 None.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub st: Option<String>,
    /// 목록 상자(`select multiple`이거나 여러 줄을 보이는 것)면 동결 때 보이던 항목들: (글, 그 상자 위에서 항목 위까지, 항목 높이). 이미지 복사본의 글자 층에는
    /// 항목의 글이 없어, 누른 자리의 항목을 이것으로 안다(`Cover::cover_input`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lo: Vec<(String, f64, f64)>,
    /// 동결 때 적은 컨트롤이 아닌 곳을 복사본에서 누른 눌림(`Spot`): 되살린 페이지의 같은 자리에 같은 것이 있을 때만 누른다. 저장하지 않는다(눌림마다 더한다).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spot: Option<Spot>,
}

/// 복사본에서 누른, 동결 때 적지 못한 것의 모습(복사본이 누른 그 순간에 잰다). 되살린 페이지가 자리 잡은 뒤 같은 문서 좌표(`px`·`py`)에 있는 것이
/// 이 모습과 같을 때만 그 자리를 누른다(`FIND_SPOT`). 다른 것이면 누르지 않는다: 사용자가 본 것과 다른 것을 누르느니 되살리기만 한다.
/// - HTML 복사본(`text` 거짓): 누른 맨 안쪽 요소의 태그(`leaf`), 그것이나 가까운 조상 가운데 이름(aria-label·title·alt·짧은 글자)이 있는 것(`tag`·`name`·상자 `x`·`y`·`w`·`h`)과
///   그것이 놓인 줄(`rkey`·`rtext`, `row_js!`).
/// - 이미지 복사본(`text` 참): 누른 자리의 글자 상자(복사본의 글자 층 `.t`)의 글자(`name`)와 상자, 그 줄 띠에 함께 보이던 글자 조각(`rtext`, 줄바꿈으로 나눈다).
///   글자가 없는 자리는 모습을 알 수 없어 보내지 않는다.
/// 되살린 페이지에서 같은 것이 화면에 또 보이고 줄(조각)로도 가려지지 않으면 누르지 않는다.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Spot {
    pub px: f64,
    pub py: f64,
    pub text: bool,
    pub leaf: String,
    pub tag: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub rkey: String,
    pub rtext: String,
    /// 이미지 복사본의 글자 없는 자리: 그 자리를 덮은 손가락 커서 상자(커서 층)다. `name`은 그 안의 글자 조각, `rtext`는 바로 아래·옆(다음 커서 상자 앞까지)의 글자 조각이다
    /// (줄바꿈으로 나눈다). 둘을 합친 것이 그 상자의 카드 글이다. 같은 크기의 다른 상자의 카드 글과 가를 수 없으면 복사본이 보내지 않는다.
    pub hot: bool,
    /// `hot`일 때 그 상자의 커서(pointer).
    pub cur: String,
}

/// 복사본 문서가 보낸 눌림의 모습(`Spot`)을 되풀이할 컨트롤로 만든다. 값이 유한하지 않거나, 알아볼 이름이 없거나, HTML 복사본의 것인데 맨 안쪽 태그가 없으면 None.
/// 커서 상자(`hot`)는 그 안이나 줄 띠의 글자가 없으면 None.
/// 칸이 너무 길면(복사본 문서가 보낸 값이다: 복사본은 이름 200자·줄 키 200자·줄 글자 120자까지 보낸다) 받지 않는다. 이름은 되살린 페이지와 같은 글로 견주므로 고치지 않는다.
pub fn spot_from_copy(s: &Spot) -> Option<Control> {
    let finite = [s.px, s.py, s.x, s.y, s.w, s.h].iter().all(|v| v.is_finite() && v.abs() < 1e7);
    let long = |v: &str, n: usize| v.chars().count() > n;
    let named = if s.hot { !s.name.trim().is_empty() || !s.rtext.trim().is_empty() } else { !s.name.trim().is_empty() };
    if !finite || !named || long(&s.name, 200) || long(&s.leaf, 40) || long(&s.tag, 40) || long(&s.rkey, 200) || long(&s.rtext, 120) || long(&s.cur, 20) {
        return None;
    }
    if s.hot && (s.text || s.cur != "pointer") {
        return None;
    }
    if (!s.text && !s.hot && (s.leaf.is_empty() || s.tag.is_empty())) || s.w <= 0.0 || s.h <= 0.0 {
        return None;
    }
    let name = s.name.chars().take(80).collect();
    Some(Control { k: Kind::Other, x: s.x, y: s.y, w: s.w, h: s.h, tag: s.tag.clone(), name, spot: Some(s.clone()), ..Control::default() })
}

impl Control {
    fn area(&self) -> f64 {
        self.w.max(0.0) * self.h.max(0.0)
    }
}

/// 동결 때 적을 수 있는 최대 수. 화면 안의 것을 먼저 담는다(`CAPTURE_CONTROLS`의 마지막 자르기와 같은 수).
pub const MAX_CONTROLS: usize = 600;

/// 문서 좌표 (x, y)를 덮은 것 가운데 가장 안쪽(작은 것) 하나의 순번. 넓이가 같으면 나중 것(DOM에서 뒤, 보통 위에 그려진다).
pub fn hit(controls: &[Control], x: f64, y: f64) -> Option<usize> {
    controls
        .iter()
        .enumerate()
        .filter(|(_, c)| x >= c.x && x <= c.x + c.w && y >= c.y && y <= c.y + c.h)
        .min_by(|a, b| a.1.area().total_cmp(&b.1.area()).then(b.0.cmp(&a.0)))
        .map(|(i, _)| i)
}

/// 되살린 문서에서 찾은 후보 하나의 특징(`FIND_CONTROL`이 잰다).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Feat {
    pub idm: bool,
    pub pathm: bool,
    pub hrefm: bool,
    /// 이름 비교: 0 다름·없음, 1 한쪽이 다른 쪽을 품음, 2 같음.
    pub name: u8,
    pub fname: bool,
    pub typem: bool,
    /// 동결 때 자리와 지금 자리의 문서 좌표 거리(CSS px).
    pub dist: f64,
    pub dx: f64,
    pub dy: f64,
    /// 줄 비교: 0 동결 때 줄을 알 수 없었다, 1 같은 줄(키 속성이 있으면 키가, 없으면 글자가 같다), 2 다른 줄.
    pub row: u8,
    /// 되살린 문서에서 이 후보와 같은 줄로 읽히는 다른 후보 수(같은 줄이 둘이면 어느 것인지 모른다).
    pub rowdup: u32,
    /// 단추의 type과 딸린 양식이 동결 때와 같다(`Control::bt`. 예전 복사본이면 양식을 보내는지가 같다). 단추가 아니면 늘 true.
    pub btm: bool,
    /// 눌림 상태(`Control::st`)가 동결 때와 다르다(그것을 적지 않은 예전 복사본이면 false).
    pub stc: bool,
}

/// 화면 너비와 상관없이 "아주 다른 자리"로 보는 거리. 이보다 멀리 간 것은 같은 것이라 믿지 않는다.
pub const FAR: f64 = 420.0;

pub fn score(f: &Feat) -> i32 {
    let mut s = 0;
    if f.idm {
        s += 5;
    }
    if f.pathm {
        s += 4;
    }
    if f.hrefm {
        s += 4;
    }
    s += match f.name {
        2 => 3,
        1 => 1,
        _ => 0,
    };
    if f.fname {
        s += 2;
    }
    s += if f.typem { 1 } else { -3 };
    s += if f.dist <= 8.0 {
        2
    } else if f.dist <= 40.0 {
        1
    } else if f.dist <= 240.0 {
        0
    } else {
        -2
    };
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 후보 목록에서 이 순번이 같은 것이다.
    Go(usize),
    /// 누르지 않는다. 이유는 로그용.
    Skip(&'static str),
}

/// `decide`가 이 눌림을 버리는 까닭: 앞서 복사본에서 친 키를 되살린 페이지로 옮기지 못했다.
pub const AFTER_LOST_KEYS: &str = "it came after keyboard input on the copy that could not be carried over";

/// 동결 때의 `rec`와 같은 것이 되살린 문서에서 어느 후보인지 판정한다. 확신이 없으면 `Skip`.
/// 그 단추가 무엇을 하는지(이름)는 따지지 않는다: 사용자가 누른 것이다. 다만 `typing_lost`(이 눌림 앞에 복사본에서 친 키를
/// 옮기지 못했다)이면 무엇이든 누르지 않는다: 사용자는 그 키가 페이지에 닿은 화면을 보고 눌렀다.
pub fn decide(rec: &Control, cands: &[Feat], typing_lost: bool) -> Verdict {
    if typing_lost {
        return Verdict::Skip(AFTER_LOST_KEYS);
    }
    if cands.is_empty() {
        return Verdict::Skip("gone");
    }
    // 동결 때 그 컨트롤이 놓인 줄을 알았다: 되살린 문서의 후보도 같은 줄이어야 한다(하나뿐인 단추라도)
    let row_known = !rec.rkey.is_empty() || !rec.rtext.is_empty();
    // 같은 이름의 것이 여럿이면(동결 때부터, 또는 되살린 문서에 가까이 하나 더 생겼다) 구조 경로와 자리로는 어느 것인지 알 수 없다: 그 줄이 같은지로 가린다
    let by_row = rec.rep || cands.iter().filter(|f| f.name == 2 && f.dist <= 240.0).count() > 1;
    // 같은 줄이라고 점수를 더하는 것은 여럿 가운데 고를 때만이다(하나뿐인 것의 약한 맞춤을 줄 글자로 끌어올리지 않는다). 다른 줄은 늘 뒤로 민다
    let points = |f: &Feat| {
        score(f)
            + match f.row {
                1 if by_row => 6,
                2 if by_row || row_known => -6,
                _ => 0,
            }
    };
    let mut scored: Vec<(usize, i32)> = cands.iter().enumerate().map(|(i, f)| (i, points(f))).collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(cands[a.0].dist.total_cmp(&cands[b.0].dist)));
    let (bi, bs) = scored[0];
    let b = &cands[bi];
    if b.dist > FAR {
        return Verdict::Skip("moved far");
    }
    // 종류가 바뀐 것(글자 칸이 비밀번호 칸이 됐다, 글자 단추가 전송 단추가 됐다)은 같은 것이라 믿지 않는다
    if !b.typem {
        return Verdict::Skip("type changed");
    }
    // 일반 단추가 전송 단추가 됐다(또는 그 반대), 다른 양식에 딸렸다: 누르면 동결 때와 다른 일이 된다
    if !b.btm {
        return Verdict::Skip("button type or form changed");
    }
    // 동결 때 보이는 이름이 있던 것은 지금도 그 이름이어야 한다: id·경로가 같아도 "Save"가 "Remove from saved"가 된 단추는 누르면 다른 일이 된다
    // (고정 층의 것이든 아니든 같다). 고르기 칸은 라벨이 없으면 항목들의 글이 이름이라 항목이 바뀌면 이름도 바뀐다: 고르기 칸은 보지 않는다(누른 항목은 그 글로 맞춘다)
    if !rec.name.is_empty() && b.name != 2 && rec.k != Kind::Select {
        return Verdict::Skip("name changed");
    }
    // 눌림 상태(aria-pressed·aria-checked·체크 상자)가 동결 때와 다르다: 누르면 사용자가 본 것과 반대가 된다
    if b.stc {
        return Verdict::Skip("pressed or checked state changed");
    }
    // 동결 때 놓인 줄과 다른 줄의 것이다(그 줄이 사라지고 다른 레코드의 줄이 그 자리에 왔다 …)
    if row_known && b.row != 1 {
        return Verdict::Skip("another row");
    }
    // 이 식별 신호가 하나는 있어야 한다: id, 링크 주소, (이름 + 같은 경로나 가까운 자리), (양식 칸 이름 + 같은 종류 + 이름이나 경로)
    let strong = b.idm || b.hrefm || (b.name == 2 && (b.pathm || b.dist <= 120.0)) || (b.fname && b.typem && (b.name >= 1 || b.pathm));
    if !strong || bs < 6 {
        return Verdict::Skip("weak match");
    }
    let margin = scored.get(1).map(|s| bs - s.1);
    // 둘째와 점수가 비슷하면 같은 것이 여럿(같은 이름의 단추 목록 등)이라 어느 것인지 모른다
    if margin.is_some_and(|m| m < 3) {
        return Verdict::Skip("ambiguous");
    }
    // 같은 이름의 것이 여럿인 목록: 앞에 항목이 끼어 순번이 밀리면 구조 경로와 자리는 이웃 줄과 맞아 버린다. 같은 줄(키 속성이나 글자)이고 그 줄이 하나뿐일 때만 같은 것이다
    if by_row {
        if !row_known {
            return Verdict::Skip("repeated control, row unknown");
        }
        if b.rowdup > 0 {
            return Verdict::Skip("identical rows");
        }
    }
    Verdict::Go(bi)
}

/// 같은 문서인가: 출처·경로·질의가 같다(조각 `#`은 보지 않는다). 이동 알림의 주소(`Page.frameNavigated`의 `frame.url`, 요청 주소)에는
/// 조각이 없으니 문서가 왔는지만 볼 때 쓴다. 눌림·휠을 이어 줄지는 `same_page`로 본다.
pub fn same_document(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (url::Url::parse(a), url::Url::parse(b)) else { return false };
    a.origin() == b.origin() && a.path() == b.path() && a.query() == b.query()
}

/// 조각이 해시로 화면을 고르는 앱의 길(`#/orders/A`, `#!/…`, `#orders/A`처럼 `/`가 든 것)이면 그 길.
/// 평범한 조각(`#top`, `#section-2`)은 None.
fn hash_route(u: &url::Url) -> Option<&str> {
    u.fragment().filter(|f| f.contains('/'))
}

/// 같은 화면인가: 같은 문서이고(`same_document`), 조각이 길이면 그 길도 같다(`#/orders/A`와 `#/orders/B`는 다른 화면이다).
/// 평범한 조각은 보지 않는다. 리다이렉트로 다른 곳에 닿았거나 다른 화면이면 눌림을 모두 버린다.
pub fn same_page(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a), url::Url::parse(b)) else { return false };
    ua.origin() == ub.origin() && ua.path() == ub.path() && ua.query() == ub.query() && hash_route(&ua) == hash_route(&ub)
}

/// 링크 사각형 가운데 스크립트가 맡은 것(평범하지 않은 것)을 표시한다: 같은 주소이고 자리가 거의 같은 링크를 `controls`에서 찾는다.
/// 찾지 못한 링크는 예전처럼 평범한 것으로 둔다.
pub fn mark_links(links: &mut [crate::store::LinkRect], controls: &[Control]) {
    let norm = |s: &str| url::Url::parse(s).map(|u| u.to_string()).unwrap_or_else(|_| s.to_string());
    for l in links.iter_mut() {
        // mailto:·tel: 링크는 스크립트가 맡은 것이 아니다: 복사본의 앵커 그대로 둔다
        if !(l.href.starts_with("http://") || l.href.starts_with("https://")) {
            continue;
        }
        let want = norm(&l.href);
        if let Some(c) = controls.iter().find(|c| c.k == Kind::Link && (c.x - l.x).abs() <= 3.0 && (c.y - l.y).abs() <= 3.0 && norm(&c.href) == want) {
            l.plain = c.plain;
        }
    }
}

/// 눌러 이동만 하는 평범한 링크인가: 평범해 보이고 http(s)다. 덮개 위에서 누르면 단추 눌림으로 되풀이하지 않고 되살린 문서에서 그 링크를 누른다(`copy_link`).
pub fn followable(c: &Control) -> bool {
    c.k == Kind::Link && c.plain && (c.href.starts_with("http://") || c.href.starts_with("https://"))
}

/// 복사본 위에서 친 글자를 모아 두는 곳. 글자·지우기(Backspace·Delete)를 차례대로 모으고(되살린 칸에서 누른 자리의 커서부터 그대로 고친다:
/// `TYPE_INTO`), 엔터는 그 뒤에 진짜 키로 한 번 누른다(양식 전송). 엔터 뒤에 친 키는 모으지 않는다(`Cover::key_at`이 옮기지 못한 입력으로 적는다).
/// 그 밖의 키(탭·붙여넣기·Esc·입력기 밖의 조합)가 섞이면 통째로 버린다(탭은 다른 칸으로 옮기므로 앞뒤 글자가 어느 칸에 들어갔는지 알 수 없다).
/// 이동 키와 편집이 아닌 단축키(복사·전체 선택)는 칸의 내용을 바꾸지 않으니 그것만으로는 버리지 않고, 그 뒤에 글자·지우기·엔터가 오면 버린다(커서가 옮겨졌을 수 있다).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TypeBuf {
    ops: Vec<Edit>,
    tainted: bool,
    /// 칸의 내용은 바꾸지 않았지만 커서나 고른 범위가 옮겨졌을 수 있다(이동 키, 전체 선택·복사 같은 단축키):
    /// 그 뒤에 친 글자·지우기는 어디에 들어갈지 알 수 없다.
    moved: bool,
    /// 키 이벤트로 온 ASCII 밖의 글자가 있다(입력기 없이 받은 한글 낱자 …): 옮기지 않는다.
    raw: bool,
    /// 입력기가 아직 조합하는 글(마지막 `compositionupdate`). 확정되면 글자로 붙는다(`commit`).
    comp: String,
    /// 글자 뒤에 엔터를 쳤다: 글자를 넣은 뒤 진짜 엔터 키를 한 번 누른다.
    enter: bool,
    /// 그 엔터를 윗글쇠와 함께 쳤다(채팅 입력창에서 줄바꿈): 엔터를 누를 때 윗글쇠도 함께 보낸다.
    enter_shift: bool,
}

/// 칸에 한 편집 하나.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Char(char),
    Back,
    Del,
}

impl Edit {
    /// `TYPE_INTO`에 넘기는 꼴: 글자는 그 글자, 지우기는 `Backspace`·`Delete`.
    pub fn js(self) -> String {
        match self {
            Edit::Char(c) => c.to_string(),
            Edit::Back => "Backspace".into(),
            Edit::Del => "Delete".into(),
        }
    }
}

/// 옮길 글자의 최대 길이.
pub const MAX_TYPED: usize = 200;

impl TypeBuf {
    fn chars(&self) -> usize {
        self.ops.len()
    }

    /// `push_key`와 같되 윗글쇠가 눌린 채 친 엔터는 그렇게 적어 둔다(`enter_shift`).
    pub fn push_key_shifted(&mut self, key: &str, shift: bool) {
        let was = self.enter;
        self.push_key(key);
        if key == "Enter" && !was && self.enter {
            self.enter_shift = shift;
        }
    }

    pub fn push_key(&mut self, key: &str) {
        if self.enter {
            return;
        }
        let mut chars = key.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => {
                if self.moved || self.chars() >= MAX_TYPED {
                    self.tainted = true;
                } else {
                    self.raw |= !(' '..='~').contains(&c);
                    self.ops.push(Edit::Char(c));
                }
            }
            _ => match key {
                // 지우기와 엔터는 커서가 옮겨지지 않은 동안만 어디에 하는지 안다
                "Backspace" | "Delete" if self.moved || self.chars() >= MAX_TYPED => self.tainted = true,
                "Enter" if self.moved => self.tainted = true,
                "Backspace" => self.ops.push(Edit::Back),
                "Delete" => self.ops.push(Edit::Del),
                "Enter" => self.enter = true,
                // 윗글쇠·Caps Lock 같은 수정 키만 눌린 것은 글자가 아니다
                k if !Self::types(k) => {}
                // 이동 키·단축키(복사·전체 선택 …)는 칸의 내용을 바꾸지 않는다. 다만 그 뒤의 글자가 어디에 들어갈지는 알 수 없다
                k if !Self::edits(k) => self.moved = true,
                _ => self.tainted = true,
            },
        }
    }

    /// 이 키가 칸의 내용을 바꿀 수 있는가: 수정 키만 눌린 것, 커서만 옮기는 이동 키(화살표·Home·End·PageUp/PageDown),
    /// 편집이 아닌 단축키(`Shortcut`: 복사·전체 선택·찾기 …)가 아니다. 붙여넣기·잘라내기·실행 취소는 `Edit`로 와서 바꿀 수 있는 키다.
    pub fn edits(key: &str) -> bool {
        Self::types(key) && key != "Shortcut" && !crate::cover::SERVED_KEYS.contains(&key)
    }

    /// 입력기가 확정한 글(`compositionend`, 키 없이 들어온 글자: 받아쓰기·이모지 창). 조합 중이던 글은 이 글로 바뀐다.
    /// 커서가 옮겨진 뒤이거나 너무 길면 버린다(`push_key`와 같다). 줄바꿈 같은 제어 글자가 든 글은 옮기지 않는다.
    pub fn commit(&mut self, s: &str) {
        self.comp.clear();
        if s.is_empty() || self.enter {
            return;
        }
        if self.moved || self.chars() + s.chars().count() > MAX_TYPED || s.chars().any(char::is_control) {
            self.tainted = true;
        } else {
            self.ops.extend(s.chars().map(Edit::Char));
        }
    }

    /// 입력기가 조합하는 글(`compositionupdate`). 그 앞의 조합 글을 바꾼다. 커서가 옮겨진 뒤의 조합은 어디에 들어갈지 모른다.
    pub fn compose(&mut self, s: &str) {
        if self.enter {
            return;
        }
        if self.moved && !s.is_empty() {
            self.tainted = true;
        }
        self.comp = s.chars().take(MAX_TYPED).collect();
    }

    /// 조합 중이던 글을 확정한 것으로 둔다: 복사본이 바뀌어(되살린 문서가 들어섰다) 입력기의 조합이 거기서 끊겼다.
    pub fn seal(&mut self) {
        let comp = std::mem::take(&mut self.comp);
        self.commit(&comp);
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.comp.is_empty() && !self.enter
    }

    /// 칸에 무언가 했다: 글자·지우기·엔터가 쌓였거나(조합 중인 글 포함), 옮길 수 없는 키(탭 …)가 섞였다.
    pub fn touched(&self) -> bool {
        !self.is_empty() || self.tainted
    }

    /// 엔터를 쳤다(그 뒤의 키는 모으지 않는다).
    pub fn entered(&self) -> bool {
        self.enter
    }

    /// 그 엔터를 윗글쇠와 함께 쳤다.
    pub fn enter_shift(&self) -> bool {
        self.enter_shift
    }

    /// 이 키가 칸의 내용을 바꿀 수 있는가(윗글쇠·Caps Lock 같은 수정 키만 눌린 것이 아니다).
    pub fn types(key: &str) -> bool {
        !matches!(key, "Shift" | "CapsLock" | "Control" | "Alt" | "Meta")
    }

    /// 옮겨도 되는 편집: 확정한 글자·지우기 뒤에 조합 중인 글을 붙인 것. 키 이벤트로 온 글자는 인쇄 가능한 ASCII만 받는다(입력기 없이 받은 한글 낱자는
    /// 키 이벤트로 옮길 수 없어 틀린 글이 된다). ASCII 밖의 글은 입력기가 만든 것(`commit`·`compose`)만 받는다. 아니면 None.
    pub fn edits_to_carry(&self) -> Option<Vec<Edit>> {
        let mut all = self.ops.clone();
        all.extend(self.comp.chars().map(Edit::Char));
        (!self.tainted && !self.raw && !self.is_empty()).then_some(all)
    }

    /// 넣을 글자(지우기가 없을 때 그 글자를 이은 것). 시험·로그용.
    pub fn text(&self) -> Option<String> {
        self.edits_to_carry()?.into_iter().map(|e| if let Edit::Char(c) = e { Some(c) } else { None }).collect()
    }

    /// 쌓인 글자를 메모리에서 지운다.
    pub fn clear(&mut self) {
        self.ops.clear();
        self.comp.clear();
        self.tainted = false;
        self.moved = false;
        self.raw = false;
        self.enter = false;
        self.enter_shift = false;
    }
}

/// HTML 복사본에서 누른, 동결 때 적지 못한 `<details>` 요약 줄의 설명(`cover::copy_rec_script`의 `summaryDesc`)을 되풀이할 컨트롤로 만든다.
/// 복사본 문서가 보낸 값이라 요약 줄(`summary`, 단추 종류)인 것만 받고, 찾는 데 쓰는 칸(이름·id·구조 경로·자리·같은 이름이 또 있는가)만 길이를 줄여 남긴다.
/// 이름도 id도 없으면(무엇인지 알 수 없다) None. 되살린 페이지에서 찾는 것과 누를지는 다른 컨트롤과 같다(`FIND_CONTROL`·`decide`: 이름과 구조 경로가 맞아야 누른다).
pub fn summary_from_copy(d: &Control) -> Option<Control> {
    let finite = [d.x, d.y, d.w, d.h].iter().all(|v| v.is_finite() && v.abs() < 1e7);
    if d.tag != "summary" || !finite || (d.name.trim().is_empty() && d.id.is_empty()) || d.path.len() > 4000 || d.id.len() > 61 {
        return None;
    }
    let name: String = d.name.chars().take(80).collect();
    Some(Control { k: Kind::Button, x: d.x, y: d.y, w: d.w.max(0.0), h: d.h.max(0.0), tag: "summary".into(), name, id: d.id.clone(), path: d.path.clone(), rep: d.rep, ..Control::default() })
}

/// 이 칸에 글자를 옮겨도 되는가: 비밀 칸이 아닌 글자 칸이다. 넣을 곳에서는 되살린 칸의 값이 복사본에서 본 값(`typed_over`)과 같은지 본다(`TYPE_INTO`).
pub fn may_type_into(rec: &Control) -> bool {
    rec.k == Kind::Text && !rec.sens && !matches!(rec.itype.as_str(), "password" | "file" | "hidden" | "checkbox" | "radio")
}

/// 복사본에서 그 칸을 눌렀을 때 그 칸에 있던 값(사용자가 그 위에 친 글): 동결 때 적은 값, 그것이 없던 예전 복사본이면 비어 있던 칸만 빈 글. 모르면 None(넣지 않는다).
pub fn typed_over(rec: &Control) -> Option<String> {
    rec.val.clone().or_else(|| rec.empty.then(String::new))
}

// ---- 페이지 쪽 읽기(격리 세계) ----

/// 동결 직전에 눌러 볼 수 있는 것들을 읽는다(최상위 문서만). 인자: 문서 높이 상한(CSS px). `Control`과 같은 모양의 배열을 돌려준다.
pub const CAPTURE_CONTROLS: &str = concat!(
    r#"((maxY) => {
  const sx = scrollX, sy = scrollY, vw = innerWidth, vh = innerHeight;
  const out = [];"#,
    deep_js!(),
    path_js!(),
    pointer_js!(),
    r#"
  const norm = (s) => String(s || '').replace(/\s+/g, ' ').trim().slice(0, 80);
  const stableId = (el) => {
    const id = el.id;
    if (!id || !/^[A-Za-z][A-Za-z0-9_-]{0,60}$/.test(id) || /\d{4,}/.test(id)) return '';
    return el.getRootNode().querySelectorAll('#' + id).length === 1 ? id : '';
  };"#,
    sens_js!(),
    row_js!(),
    bt_js!(),
    state_js!(),
    r#"
  const TEXTTYPES = new Set(['text', 'search', 'email', 'url', 'tel', 'number', 'password', 'date', 'datetime-local', 'month', 'week', 'time', '']);
  // 목록 상자의 보이는 항목들(`Control::lo`): [글, 상자 위에서 항목 위까지, 항목 높이]
  const listRows = (el, r) => {
    if (el.tagName !== 'SELECT' || !(el.multiple || el.size > 1)) return [];
    const out = [];
    for (const o of el.options) {
      const q = o.getBoundingClientRect();
      if (q.height > 0 && q.bottom > r.top && q.top < r.bottom) out.push([norm(o.text).slice(0, 80), Math.round((q.top - r.top) * 10) / 10, Math.round(q.height * 10) / 10]);
      if (out.length >= 30) break;
    }
    return out;
  };
  const sel = 'a[href],button,input:not([type=hidden]),textarea,select,summary,label,[role=button],[role=link],[role=checkbox],[role=switch],[role=tab],[role=menuitem],[role=option],[role=radio],[role=combobox],[role=textbox],[role=searchbox],[contenteditable=""],[contenteditable=true],[onclick]';
  const labelOf = (el) => {
    try {
      const a = el.getAttribute('aria-label'); if (a) return a;
      const lb = el.getAttribute('aria-labelledby');
      if (lb) { const root = el.getRootNode(); const t = lb.split(/\s+/).map((i) => { const n = root.getElementById ? root.getElementById(i) : null; return n ? n.textContent : ''; }).join(' '); if (t.trim()) return t; }
      if (el.labels && el.labels.length) return [...el.labels].map((l) => l.textContent).join(' ');
    } catch (e) {}
    return '';
  };
  // 조상의 overflow는 담는 블록이 그 상자 안에 있는 자손만 자른다(`layers::ClipKids`와 같은 규칙): 절대 배치는 가장 가까운 배치된 조상까지,
  // 고정 배치는 변형된 조상까지 그 사이의 조상을 건너뛴다. 배치되지 않은 헤더 밖으로 펼친 계정 메뉴의 링크는 보이고 눌리니 버리지 않는다
  // `will-change`는 쉼표로 나눈 낱말 하나하나를 견준다: `--menu-transform` 같은 사용자 속성 이름 안의 글자는 담는 블록을 만들지 않는다(`layers::holds_fixed`와 같다)
  const holdsFixed = (o) => [o.transform, o.translate, o.scale, o.rotate].some((v) => v && v !== 'none') || o.filter !== 'none' || o.perspective !== 'none' ||
    /\b(layout|paint|strict|content)\b/.test(o.contain || '') ||
    (o.willChange || '').split(',').some((k) => ['transform', 'perspective', 'filter', 'translate', 'scale', 'rotate'].includes(k.trim()));
  const clipped = (el, r) => {
    const cx = (r.left + r.right) / 2, cy = (r.top + r.bottom) / 2;
    let pos = getComputedStyle(el).position;
    for (let p = up(el); p && p !== document.body && p !== document.documentElement; p = up(p)) {
      const o = getComputedStyle(p);
      const fixedCb = (pos === 'fixed' || pos === 'absolute') && holdsFixed(o);
      if (pos === 'fixed' && !fixedCb) continue;
      if (pos === 'absolute' && o.position === 'static' && !fixedCb) continue;
      pos = o.position;
      if ((o.overflowX !== 'visible' || o.overflowY !== 'visible') && p.clientHeight > 0) {
        const pr = p.getBoundingClientRect();
        if (cx < pr.left || cx > pr.right || cy < pr.top || cy > pr.bottom) return true;
      }
    }
    return false;
  };
  // 훑을 요소: 문서와 그 안의 열린 그림자 루트(루트 안의 단추는 문서의 `querySelectorAll`에 나오지 않는다). 받는 것(`sel`)과, 그것이 아니지만
  // 손가락 커서가 시작되는 상자(`pointerTop`: 스크립트 처리기만 단 React·Vue의 `div`)를 함께 모은다. 커서 읽기(`getComputedStyle`)는 요소마다 들므로
  // 300ms를 넘기면 커서 상자는 그만 찾는다. 받는 것은 6000개까지, 요소는 모두 15만 개까지 본다.
  // 두 번의 훑기(모으기와 하나하나 재기)는 함께 1초 안에 끝낸다(얼리기는 4초 넘게 답이 없으면 하나도 남기지 못한다): 화면에 가까운 것부터 재고,
  // 0.6초가 지나면 커서 상자는 건너뛰고(받는 것보다 덜 확실하고 많다) 1초가 지나면 그때까지 잰 것을 돌려준다
  const cands = [], roots = [document], t1 = performance.now();
  const late = (ms) => performance.now() - t1 > ms;
  let seen = 0, n = 0, visited = 0, curOn = true;
  scan: for (let ri = 0; ri < roots.length; ri++) {
    for (const el of roots[ri].querySelectorAll('*')) {
      if (++visited > 150000 || ((visited & 1023) === 0 && late(1000))) break scan;
      if (el.shadowRoot) roots.push(el.shadowRoot);
      if (el.matches(sel)) { if (++seen > 6000) break scan; cands.push([el, false]); continue; }
      if (curOn && (++n & 255) === 0 && late(300)) curOn = false;
      if (curOn && el !== document.body && el !== document.documentElement && pointerTop(el)) cands.push([el, true]);
    }
  }
  // 화면에 가까운 것부터(세로 거리). 적은 목록은 끝에 문서 차례로 되돌린다(넓이가 같으면 나중 것이 위에 그려진 것이다: `hit`)
  const away = (r) => (r.bottom < 0 ? -r.bottom : r.top > vh ? r.top - vh : 0);
  const order = cands.map(([el, cur], i) => ({ el, cur, i, r: el.getBoundingClientRect() }));
  order.sort((a, b) => away(a.r) - away(b.r) || a.i - b.i);
  for (const { el, cur, i: ord, r } of order) {
    if (late(1000)) break;
    if (cur && late(600)) continue;
    const tag = el.tagName.toLowerCase();
    if (el.disabled || el.getAttribute('aria-disabled') === 'true' || el.closest('[inert]')) continue;
    if (r.width < 4 || r.height < 4) continue;
    const top = r.top + sy;
    if (top + r.height < 0 || top > maxY) continue;
    // 손가락 커서 상자: 단추·라벨·입력 칸처럼 안의 것이 따로 눌리지 않는 받는 것 안의 것은 그 받는 것이 맡는다. 링크 카드나 처리기를 단 카드 안에서 커서가 다시 시작되는 상자는
    // 카드와 다른 단추다(카드 안의 '담기' 단추 …): 따로 적어 더 작은 그것이 그 자리의 눌림을 받는다(`hit`).
    // 화면의 4분의 1을 넘는 큰 상자(문서를 감싼 처리기 …)는 그 안의 모든 눌림을 단추 눌림으로 만드니 적지 않는다
    if (cur) {
      if (r.width * r.height > vw * vh / 4) continue;
      let inside = false;
      for (let p = up(el); p && !inside; p = up(p)) inside = p.nodeType === 1 && p.matches('button,label,summary,select,input,textarea');
      if (inside) continue;
    }
    const cs = getComputedStyle(el);
    // 숨은 탭에서는 애니메이션 시계가 멈춘다: 보이게 바뀌는 중인 전환(위키백과 목차의 펼침 단추 …)이 숨김에 멈춰 있어도 사용자가 보는 화면과 되살린 페이지에서는 보인다
    const showing = () => el.getAnimations().some((a) => a.playState === 'running' && (a.effect && a.effect.getKeyframes ? a.effect.getKeyframes() : []).slice(-1).some((k) => k.visibility === 'visible'));
    if ((cs.visibility === 'hidden' && !showing()) || cs.display === 'none' || cs.pointerEvents === 'none') continue;
    if (clipped(el, r)) continue;
    const cx = (r.left + r.right) / 2, cy = (r.top + r.bottom) / 2;
    const inview = r.bottom > 0 && r.top < vh && r.right > 0 && r.left < vw;
    const seenAt = inview && cx >= 0 && cx < vw && cy >= 0 && cy < vh;
    // 투명한 것(opacity 0)은 그 가운데에서 실제로 눌림을 받는 것일 때만 적는다: 꾸민 라벨이나 상자 위에 투명하게 얹은 입력 칸·펼침 목록은 사용자가 누르는 바로 그것이다.
    // 화면 밖이라 그 자리에서 눌림을 받는지 알 수 없는 투명한 것(닫힌 메뉴의 항목 …)은 예전처럼 적지 않는다
    if (cs.opacity === '0' && !seenAt) continue;
    if (seenAt) {
      const top = deepAt(cx, cy);
      if (top && !holds(el, top) && (cs.opacity === '0' || !holds(top, el))) continue;
    }
    const role = (el.getAttribute('role') || '').toLowerCase();
    const type = tag === 'input' ? (el.type || 'text').toLowerCase() : '';
    let k = 'other';
    if (cur) k = 'button';
    else if (tag === 'a' && role !== 'button') k = 'link';
    else if (tag === 'select' || role === 'combobox' && tag !== 'input') k = 'select';
    else if (tag === 'textarea' || role === 'textbox' || role === 'searchbox' || el.isContentEditable || (tag === 'input' && TEXTTYPES.has(type))) k = 'text';
    else if (type === 'checkbox' || type === 'radio' || role === 'checkbox' || role === 'switch' || role === 'radio') k = 'check';
    else if (tag === 'button' || tag === 'summary' || tag === 'label' || role === 'button' || role === 'tab' || role === 'menuitem' || role === 'option' || type === 'button' || type === 'submit' || type === 'reset' || type === 'image' || el.hasAttribute('onclick')) k = 'button';
    let name = labelOf(el);
    if (!name) name = tag === 'input' && ['button', 'submit', 'reset'].includes(type) ? el.value : '';
    if (!name && k !== 'text') name = el.innerText || el.textContent || '';
    if (!name) name = el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt') || (el.querySelector('img[alt]') || {}).alt || '';
    name = norm(name);
    const href = tag === 'a' ? el.href : '';
    const fname = norm(el.getAttribute('name') || '').slice(0, 60);
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    // 글자를 넣는 길과 같은 판정(`sensField`). 글자 칸이 아닌 것은 자동완성이 비밀 값일 때만
    // 한 번이라도 비밀번호 칸이었던 칸(보기 단추가 `type`을 `text`로 바꾼 것)도 비밀 칸이다: 추적기가 적은 `__trPw`
    const sens = k === 'text' ? sensField(el) || !!(globalThis.__trPw && globalThis.__trPw.has(el)) : SENS_AC.test(ac);
    const submit = (tag === 'button' && (el.type === 'submit' || !el.getAttribute('type')) && !!el.form) || (tag === 'input' && (type === 'submit' || type === 'image'));
    let plain = false;
    if (k === 'link') {
      const attrs = el.getAttributeNames();
      const jsy = attrs.some((n) => /^(on|aria-(expanded|haspopup|controls|pressed|selected)|data-(toggle|bs-toggle|action|target|trigger|click))/i.test(n)) || el.hasAttribute('download') || (role && role !== 'link');
      let same = false;
      try { const u = new URL(href); same = u.href.split('#')[0] === location.href.split('#')[0]; } catch (e) { same = true; }
      plain = !jsy && !same && /^https?:/i.test(href);
    }
    out.push({
      k, x: Math.round((r.left + sx) * 10) / 10, y: Math.round(top * 10) / 10, w: Math.round(r.width * 10) / 10, h: Math.round(r.height * 10) / 10,
      tag, name, id: stableId(el), fname, path: path(el), href: href.slice(0, 1000), itype: type, role, plain, sens: !!sens,
      submit, bt: btOf(el), empty: k === 'text' ? (('value' in el ? el.value : el.textContent) || '') === '' : false, inview,
      val: k === 'text' && !sens ? (((v) => (v.length <= 1000 ? v : undefined))(String(('value' in el ? el.value : el.textContent) || ''))) : undefined,
      ac: ac.slice(0, 60), im: (el.getAttribute('inputmode') || '').toLowerCase().slice(0, 20), cur, st: stOf(el), lo: listRows(el, r), _el: el, _ord: ord,
    });
    if (out.length >= 2000) break;
  }
  // 화면 안의 것을 먼저 남긴다(`MAX_CONTROLS`)
  out.sort((a, b) => a._ord - b._ord);
  const first = out.filter((c) => c.inview), rest = out.filter((c) => !c.inview);
  const list = first.concat(rest).slice(0, 600);
  // 같은 종류·이름의 것이 여럿인가(목록의 같은 단추들)
  const sig = (c) => c.k + '|' + c.tag + '|' + c.itype + '|' + c.name;
  const count = {};
  for (const c of list) count[sig(c)] = (count[sig(c)] || 0) + 1;
  // 놓인 줄(너무 오래 걸리면 그만둔다): 같은 것이 여럿일 때 어느 줄의 것인지로 가린다
  const t0 = performance.now();
  // 적은 요소를 이 순서대로 붙들어 둔다: 이어서 HTML 복사본을 만들 때 그 요소에 순번 표지(`data-tr-c`)를 달아(`js::HYBRID_CAPTURE`),
  // 복사본에서 누른 것이 어느 컨트롤인지 좌표가 아니라 요소로 가린다(복사본에서 스크롤한 안쪽 칸의 것은 동결 때의 자리에 있지 않다)
  globalThis.__trCtlEls = list.map((c) => new WeakRef(c._el));
  for (const c of list) {
    c.rep = count[sig(c)] > 1;
    if (performance.now() - t0 < 250) { const row = rowOf(c._el); c.rkey = row.key; c.rtext = row.text; }
    delete c._el; delete c.inview; delete c._ord;
  }
  // 키 없이 글자로만 알아보는 줄이 동결 때 이미 같은 글자로 둘 이상이면(같은 알림 두 개 …) 그 글자로는 어느 줄인지 모른다:
  // 되살린 뒤 하나가 사라지면 남은 줄이 홀로 맞아 버린다. 줄을 모르는 것으로 둔다(이어 누르지 않는다)
  const rowsig = {};
  for (const c of list) if (c.rep && !c.rkey && c.rtext) rowsig[sig(c) + '|' + c.rtext] = (rowsig[sig(c) + '|' + c.rtext] || 0) + 1;
  for (const c of list) if (c.rep && !c.rkey && c.rtext && rowsig[sig(c) + '|' + c.rtext] > 1) c.rtext = '';
  return list;
})"#
);

/// 알림 수만 바뀐 이름을 견주는 코드(같은 요소라는 것이 이미 서 있을 때만 쓴다: 같은 구조 경로·자리). 숫자를 모두 빼지 않는다
/// ("Delete 12 items"와 "Delete 2 items", "Seat 14"와 "Seat 41"은 다른 이름이다): 괄호 안의 수 "(3)"와, 이름 끝의 배지 요소(글이 수뿐이고
/// 배지처럼 보이는 자식: 이름에 badge·count·unread …, 또는 둥근 바탕)만 수로 본다. 수를 뺀 나머지에 글자가 있어야 한다.
/// `countKey(s)`: 괄호 안의 수를 뺀 이름. `sameButCount(el, live, rec)`: `el`의 지금 이름 `live`와 동결 때 이름 `rec`가 그 수만 다르면 수를 뺀 이름(아니면 빈 글).
macro_rules! count_js {
    () => {
        r#"
  const countKey = (s) => String(s || '').replace(/\s*\(\d{1,4}\+?\)/g, '').replace(/\s+/g, ' ').trim();
  const sameButCount = (el, live, rec) => {
    const letters = (s) => /\p{L}/u.test(s);
    const a = countKey(live), b = countKey(rec);
    if (a === b && letters(a) && (a !== live || b !== rec)) return a;
    const badge = (c) => {
      const cls = typeof c.className === 'string' ? c.className : '';
      if (/badge|count|notif|unread/i.test(cls + ' ' + c.id)) return true;
      const cs = getComputedStyle(c);
      return !/^(transparent|rgba\(0, 0, 0, 0\))$/.test(cs.backgroundColor) && parseFloat(cs.borderTopLeftRadius) > 0;
    };
    for (const c of el.querySelectorAll('*')) {
      const t = (c.textContent || '').trim();
      if (!/^\d{1,4}\+?$/.test(t) || !live.endsWith(t) || !badge(c)) continue;
      const base = live.slice(0, -t.length).trim();
      if (letters(base) && (rec === base || (rec.startsWith(base) && /^ ?\d{1,4}\+?$/.test(rec.slice(base.length))))) return base;
    }
    return '';
  };"#
    };
}

/// 되살린 문서에서 `rec`(동결 때 읽은 것)와 닮은 후보를 찾아 특징을 돌려준다. 가장 닮은 셋까지. 맨 앞 후보를 `globalThis.__trPick`에 붙들어 둔다(다음 단계가 같은 요소를 쓴다).
/// 인자: `rec`(Control 모양). 돌려주는 값: `{ cands: [Feat…], n }`(점수는 여기서 가늠하지 않고 `decide`가 낸다. 순서만 거친 점수로 추린다).
pub const FIND_CONTROL: &str = concat!(
    r#"((rec) => {"#,
    row_js!(),
    bt_js!(),
    state_js!(),
    deep_js!(),
    path_js!(),
    pointer_js!(),
    count_js!(),
    r#"
  const norm = (s) => String(s || '').replace(/\s+/g, ' ').trim().slice(0, 80);
  // `other`의 `input`: 파일·색·범위 칸처럼 글자·체크 칸이 아닌 입력 칸(동결 때 `other`로 적었다)
  const SEL = {
    link: 'a[href]',
    button: 'button,input[type=button],input[type=submit],input[type=reset],input[type=image],[role=button],[role=tab],[role=menuitem],[role=option],summary,label,[onclick]',
    text: 'input,textarea,[contenteditable=""],[contenteditable=true],[role=textbox],[role=searchbox],[role=combobox]',
    select: 'select,[role=combobox]',
    check: 'input[type=checkbox],input[type=radio],[role=checkbox],[role=switch],[role=radio]',
    other: '[onclick],[tabindex],[role],input',
  };
  const labelOf = (el) => {
    try {
      const a = el.getAttribute('aria-label'); if (a) return a;
      const lb = el.getAttribute('aria-labelledby');
      if (lb) { const root = el.getRootNode(); const t = lb.split(/\s+/).map((i) => { const n = root.getElementById ? root.getElementById(i) : null; return n ? n.textContent : ''; }).join(' '); if (t.trim()) return t; }
      if (el.labels && el.labels.length) return [...el.labels].map((l) => l.textContent).join(' ');
    } catch (e) {}
    return '';
  };
  const nameOf = (el, k) => {
    const tag = el.tagName.toLowerCase(), type = tag === 'input' ? (el.type || 'text').toLowerCase() : '';
    let name = labelOf(el);
    if (!name) name = tag === 'input' && ['button', 'submit', 'reset'].includes(type) ? el.value : '';
    if (!name && k !== 'text') name = el.innerText || el.textContent || '';
    if (!name) name = el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt') || (el.querySelector('img[alt]') || {}).alt || '';
    return norm(name);
  };
  const sy = scrollY, sx = scrollX;
  const rc = { x: rec.x + rec.w / 2, y: rec.y + rec.h / 2 };
  const feats = [];
  // 이름에서 알림 수만 뺀 것(`sameButCount`와 같은 규칙: 괄호 안의 수와 배지 요소의 수): 이름에 든 다른 수("Inbox 2025")는 남는다
  const bare = (e) => { const n = nameOf(e, rec.k); return sameButCount(e, n, n) || countKey(n); };
  let sameRole = null;
  const onlyOne = (b) => {
    if (!sameRole) sameRole = roots.flatMap((r) => [...r.querySelectorAll(sel)]).filter((e) => {
      if (e.tagName.toLowerCase() !== rec.tag && (e.getAttribute('role') || '') !== rec.role) return false;
      const r = e.getBoundingClientRect(), cs = getComputedStyle(e);
      return r.width >= 4 && r.height >= 4 && cs.visibility !== 'hidden' && cs.display !== 'none';
    }).map(bare);
    return sameRole.filter((n) => n === b).length === 1;
  };
  const hasRow = !!(rec.rkey || rec.rtext), t0 = performance.now();
  // 그림자 루트 안에서 적은 것(경로에 ` >>> `)은 열린 그림자 루트 안까지 찾는다. 손가락 커서로만 적은 것(`cur`)은 같은 태그의 손가락 커서 상자에서 찾는다
  const roots = [document];
  if (String(rec.path || '').includes(' >>> ')) for (let i = 0; i < roots.length; i++) for (const h of roots[i].querySelectorAll('*')) if (h.shadowRoot) roots.push(h.shadowRoot);
  const sel = rec.cur ? (/^[a-z][a-z0-9-]*$/.test(rec.tag || '') ? rec.tag : '*') : (SEL[rec.k] || SEL.other);
  for (const el of roots.flatMap((r) => [...r.querySelectorAll(sel)])) {
    if (el.tagName.toLowerCase() !== rec.tag && (el.getAttribute('role') || '') !== rec.role) continue;
    if (rec.cur && !pointerTop(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) continue;
    const cs = getComputedStyle(el);
    if (cs.visibility === 'hidden' || cs.display === 'none' || cs.pointerEvents === 'none') continue;
    const cx = r.left + sx + r.width / 2, cy = r.top + sy + r.height / 2;
    const tag = el.tagName.toLowerCase(), type = tag === 'input' ? (el.type || 'text').toLowerCase() : '';
    const nm = nameOf(el, rec.k);
    let name = 0;
    if (rec.name && nm) name = nm === rec.name ? 2 : ((nm.includes(rec.name) || rec.name.includes(nm)) && Math.min(nm.length, rec.name.length) >= 3 ? 1 : 0);
    let hrefm = false;
    if (rec.href && tag === 'a') { try { hrefm = new URL(el.href).href === new URL(rec.href).href; } catch (e) {} }
    const f = {
      idm: !!rec.id && el.id === rec.id,
      pathm: path(el) === rec.path,
      hrefm,
      name,
      fname: !!rec.fname && norm(el.getAttribute('name')) === rec.fname,
      typem: type === rec.itype,
      dist: Math.hypot(cx - rc.x, cy - rc.y),
      dx: cx - rc.x, dy: cy - rc.y,
      row: 0, rowdup: 0,
      // 단추의 type과 딸린 양식이 동결 때와 같은가. 그것을 적지 않은 예전 복사본(`bt`가 null)이면 양식을 보내는지(`submit`)가 같은가
      btm: rec.bt == null
        ? ((tag === 'button' && (el.type === 'submit' || !el.getAttribute('type')) && !!el.form) || (tag === 'input' && (type === 'submit' || type === 'image'))) === !!rec.submit
        : btOf(el) === rec.bt,
      stc: rec.st != null && stOf(el) !== rec.st,
    };
    // 같은 자리·구조 경로의 같은 요소인데 이름이 알림 수만 다르다("Inbox (3)" → "(4)"): 같은 이름이다(`count_js!`)
    // 다만 수를 뺀 이름이 이 페이지의 같은 종류 컨트롤 가운데 하나뿐일 때만이다: 좌석 고르기·번호 목록의 "Seat 14" → "Seat 41"은 알림 수가 아니라 다른 항목이다
    if (f.name !== 2 && rec.name && nm && f.pathm && f.dist <= 24) {
      const bs = sameButCount(el, nm, rec.name);
      if (bs && onlyOne(bs)) f.name = 2;
    }
    let sigr = '';
    if (hasRow && performance.now() - t0 < 300) {
      const row = rowOf(el);
      sigr = rec.rkey ? row.key : row.text;
      f.row = (rec.rkey ? row.key === rec.rkey : row.text === rec.rtext) ? 1 : 2;
    } else if (hasRow) {
      f.row = 2;
    }
    const rough = (f.idm ? 5 : 0) + (f.pathm ? 4 : 0) + (f.hrefm ? 4 : 0) + f.name * 2 + (f.fname ? 2 : 0) - Math.min(f.dist, 600) / 100 + (f.row === 1 ? 6 : 0);
    feats.push({ f, el, rough, sigr });
  }
  // 같은 줄로 읽히는, 이름이 닮은 후보가 또 있는가(같은 줄에 같은 단추가 둘이면 어느 것인지 모른다. 같은 줄의 다른 단추는 세지 않는다)
  if (hasRow) {
    const same = {};
    for (const t of feats) if (t.f.row === 1 && t.f.name > 0) same[t.sigr] = (same[t.sigr] || 0) + 1;
    for (const t of feats) if (t.f.row === 1 && t.f.name > 0) t.f.rowdup = same[t.sigr] - 1;
  }
  feats.sort((a, b) => b.rough - a.rough);
  const top = feats.slice(0, 3);
  globalThis.__trPicks = top.map((t) => t.el);
  return { n: feats.length, cands: top.map((t) => t.f) };
})"#
);

/// `FIND_CONTROL`이 붙들어 둔 후보(`i`번)를 화면 가운데로 가져와 누를 자리(뷰포트 좌표)를 돌려준다. 누를 자리는 복사본에서 사용자가 그 상자 안에서 누른 자리(`f`:
/// 왼쪽 위에서 너비·높이에 대한 비율)이고, 모르면 가운데다. 그 자리에서 맨 위에 보이는 것이 그 요소(나 그 안·밖 짝)가 아니면 null(가려졌다).
/// 그 자리의 맨 위 것이 그 요소 안의 다른 받는 것(단추·링크·입력 칸·처리기 속성·손가락 커서가 시작되는 상자)이면 `{ why }`: 사용자가 누른 것과 다른 것을 누르게 된다.
/// 복사본에서 그 자리에 있던 것(`h`: `Hit`, 모르면 null)이 지금 그 자리에 없어도 `{ why }`다(그 안의 다른 자리로 옮겨 간 그것을 찾아 누르지 않는다).
pub const PREPARE_CLICK: &str = concat!(
    r#"((i, f, h) => {"#,
    deep_js!(),
    pointer_js!(),
    field_kind_js!(),
    hit_js!(),
    glyph_js!(),
    opt_key_js!(),
    count_js!(),
    r#"
  const el = (globalThis.__trPicks || [])[i];
  globalThis.__trAt = null;
  if (!el || !el.isConnected) return null;
  el.scrollIntoView({ block: 'center', inline: 'nearest' });
  const r = el.getBoundingClientRect();
  const fx = f ? Math.min(Math.max(f[0], 0), 1) : 0.5, fy = f ? Math.min(Math.max(f[1], 0), 1) : 0.5;
  const x = Math.min(Math.max(r.left + r.width * fx, 1), innerWidth - 1), y = Math.min(Math.max(r.top + r.height * fy, 1), innerHeight - 1);
  const t = deepAt(x, y);
  if (!t || (!holds(el, t) && !holds(t, el))) return null;
  // 복사본에서 그 컨트롤 안의 누른 자리에 있던 것(`h`, `Hit`)이 지금 그 자리에 있어야 한다: 카드 안의 배치가 바뀌어 그 자리에 다른 것("Remove")이 오면
  // 누르지 않는다. 다른 데로 옮겨 간 그것을 찾아 누르지도 않는다: 사용자가 누른 것의 글이 바뀌었으면("Edit" → "Edit name") 같은 글의 이웃("Edit")을 누르게 된다.
  // 컨트롤 자신의 빈 곳을 눌렀던 것이면 그 컨트롤에 바로 보낸다(`__trAt`: `cover::REPLAY_PRESS`).
  // 두 쪽을 같은 자로 잰다. HTML 복사본은 그 자리의 맨 안쪽 요소의 모양(`hitOf`), 이미지 복사본은 그 자리를 덮은 글자 상자의 글(글자 층의 글자 상자는 동결 때 글자 마디의
  // 줄 상자다: 되살린 페이지에서도 컨트롤 안의 글자 마디의 줄 상자로 잰다. 덮은 것이 없으면 글자 없음). 아이콘 위를 누른 것은 지금도 글자 없는 자리이고 그 자리의 요소에 글이 없을 때 누른다
  if (h && holds(el, t)) {
    const name = h.text ? hitFlat(h.name).toLowerCase() : '';
    const same = (n) => { const m = hitOf(n, false); return m.tag === h.tag && m.name === h.name && m.alt === h.alt && m.label === h.label && m.title === h.title && (!h.src || m.src === h.src) && (!h.href || m.href === h.href); };
    let ok;
    if (!h.text) ok = h.own ? t === el : same(t);
    else {
      const opt = t.closest('option');
      // 목록 상자의 항목: 글자 층에 항목의 글이 없어 동결 때 적은 보이던 항목의 글(`Control::lo`)로 안다. 글 전체가 같아야 하고, 80자에서 잘렸을 수 있는 글이면 고르지 않는다(`sameOpt`)
      if (opt) ok = !!name && sameOpt(opt.text, h.name);
      // 입력 칸·고르기 칸의 글도 글자 층에 없다: 글자 없는 자리로 온 눌림만 그 자리를 누른다(무엇을 눌렀는지 글로 모른다)
      else if (t.closest('input,textarea,select')) ok = !name;
      // 글자 없는 자리를 눌렀던 것은 지금도 그 자리에 글자가 없고, 그 자리의 맨 안쪽 요소가 그 컨트롤 자신이거나 글이 없는 것일 때만 누른다
      // (글자 사이·여백을 눌러도 그 요소의 글이 있으면 그것이 무엇인지 모른다: 넓은 "Settings" 단추의 이름 블록 오른쪽도 누르지 않는다)
      // (그 컨트롤은 이미 같은 것으로 골랐다: 그 안의 글은 괄호 안의 알림 수를 빼고 견준다, `countKey`)
      else { const at = textAt(el, x, y).map((s) => countKey(hitFlat(s).slice(0, 200).toLowerCase())); ok = name ? at.includes(countKey(name)) : !at.length && (t === el || !hitFlat(t.innerText)); }
    }
    if (!ok && !h.text && h.own) globalThis.__trAt = el;
    else if (!ok) return { why: 'what the user clicked is not at that point any more' };
  }
  if (holds(el, t) && globalThis.__trAt !== el && otherAt(t, el)) return { why: 'another control at the point' };
  // 누를 요소를 붙들어 둔다: 글자는 목록의 순번이 아니라 이 요소에 넣는다(`TYPE_INTO`). 그 문서 상자와 글자 칸 종류는 초점을 받으며 바뀌어 끼운 칸을 알아볼 때 쓴다(`follow_js!`)
  globalThis.__trTarget = el;
  globalThis.__trTargetRect = { x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height };
  globalThis.__trTargetKind = fieldKind(el);
  return { x, y, tag: el.tagName.toLowerCase() };
})"#
);

/// 누른 뒤: 그 요소에 초점이 있는가(글자 칸에 글자를 옮기기 전 확인). 그림자 루트 안의 칸이면 그 루트 안의 초점을 본다.
/// 있으면 true, 없으면 그 까닭(초점이 간 곳을 따라가지 않는 까닭 `follow_js!`).
pub const IS_FOCUSED: &str = concat!(
    r#"((i) => {"#,
    deep_js!(),
    sens_js!(),
    follow_js!(),
    r#"
  const el = (globalThis.__trPicks || [])[i], a = deepActive();
  if (!el || !a) return 'no focus';
  if (holds(el, a)) return true;
  // 초점을 받으며 같은 자리의 새 칸으로 바뀌어 끼웠으면 그 새 칸이 받는다
  const fw = follow(el);
  return fw.el ? true : fw.why;
})"#
);

/// 줄 읽기(`row_js!`)를 다른 파일의 스크립트에 넣을 때 쓰는 글(`cover::copy_rec_script`).
pub(crate) const ROW_JS: &str = row_js!();

/// HTML 복사본에서 누른 것의 모습(`Spot`)을 재는 코드: `spotOf(leaf)` → 누른 맨 안쪽 요소 `leaf`나 가까운 조상(여섯 단계, body 밖으로는 가지 않는다) 가운데
/// 이름(aria-label·title·alt, 아니면 200자 이하의 보이는 글자)이 있는 가장 가까운 것의 `{ el, tag, name, x, y, w, h, rkey, rtext }`(문서 좌표). 글자가 200자를 넘는
/// 큰 상자에 먼저 닿으면 무엇을 눌렀는지 알 수 없어 null. 복사본(`copy_rec_script`)과 되살린 페이지(`FIND_SPOT`)가 같은 코드를 쓴다(`rowOf`가 앞에 있어야 한다).
macro_rules! spot_js {
    () => {
        r#"
  const spotUp = (n) => n.parentElement || (n.parentNode && n.parentNode.host) || null;
  const spotNorm = (s) => String(s || '').replace(/\s+/g, ' ').trim();
  const spotOf = (leaf, plain) => {
    for (let n = leaf, i = 0; n && n.nodeType === 1 && i < 6 && n !== document.body && n !== document.documentElement; n = spotUp(n), i++) {
      const label = spotNorm(n.getAttribute('aria-label') || n.getAttribute('title') || n.getAttribute('alt') || '');
      const text = label ? '' : spotNorm(n.innerText || '');
      if (!label && text.length > 200) return null;
      const name = label || text;
      if (!name) continue;
      const r = n.getBoundingClientRect(), row = rowOf(n, plain);
      return { el: n, tag: n.tagName.toLowerCase(), name, x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height, rkey: row.key, rtext: row.text };
    }
    return null;
  };"#
    };
}
pub(crate) const SPOT_JS: &str = spot_js!();

/// 되살린 페이지(덮개 아래, 위치 맞추기가 끝난 뒤)에서 복사본의 눌림 모습(`Spot`)과 같은 것이 같은 문서 좌표에 있는지 본다. 같으면 그것을 누를 요소로 붙들고
/// (`__trTarget`: `cover::REPLAY_PRESS`가 그 자리에서 누른다) `{ ok: true, x, y }`(누를 뷰포트 자리), 아니면 `{ ok: false, why }`.
/// - HTML 복사본의 모습: 그 자리의 맨 안쪽 요소가 같은 태그이고, 그 이름 있는 조상(`spotOf`)이 같은 태그·이름·줄이며 상자가 8px 안에서 같다.
/// - 이미지 복사본의 모습: 그 자리의 글자(`caretRangeFromPoint`)가 그 글자 상자의 글자를 품고, 그 글자 노드의 줄 상자 하나가 그 글자 상자와 4px(크기 6px) 안에서 같다.
/// - 이미지 복사본의 글자 없는 자리(`hot`): 그 자리에서 올라가 만난 요소의 상자가 그 커서 상자와 4px(크기 6px) 안에서 같고, 커서가 같고, 그 사이에 다른 받는 것이 없고,
///   복사본과 같은 자로 잰 그 상자의 카드 글(상자 안에 든 글자 상자의 글 `name`, 바로 아래·옆의 띠에 든 글자 상자의 글 `rtext`)이 복사본의 것과 같다.
///   화면에 보이는 같은 크기·커서의 다른 상자를 같은 자로 잰 카드 글도 같으면 누르지 않는다.
/// 그 자리가 화면 밖이면 누르지 않는다(사용자는 화면에서 본 것을 눌렀다).
pub const FIND_SPOT: &str = concat!(
    r#"((s) => {"#,
    row_js!(),
    deep_js!(),
    spot_js!(),
    pointer_js!(),
    glyph_js!(),
    r#"
  const no = (why) => ({ ok: false, why });
  const near = (a, b, tol) => Math.abs(a - b) <= tol;
  const flat = (v) => String(v || '').replace(/\s+/g, ' ').trim().toLowerCase();
  const x = s.px - scrollX, y = s.py - scrollY;
  if (!(x >= 0 && y >= 0 && x < innerWidth && y < innerHeight)) return no('off screen');
  const t = deepAt(x, y);
  if (!t) return no('nothing there');
  const seen = (r) => r.width > 0 && r.height > 0 && r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth;
  // 복사본에서 그것의 줄을 키 없이 쟀다(HTML 복사본은 `data-*` 속성을 지운 문서다): 되살린 페이지에서도 키 속성으로 줄을 찾지 않고 줄 글자로만 맞춘다
  const plain = !s.rkey;
  let el = t;
  if (s.text) {
    const cr = document.caretRangeFromPoint ? document.caretRangeFromPoint(x, y) : null, node = cr && cr.startContainer;
    if (!node || node.nodeType !== 3) return no('no text there');
    const name = flat(s.name);
    if (!flat(node.data).includes(name)) return no('other text there');
    const rg = document.createRange();
    rg.selectNodeContents(node);
    const bx = s.x - scrollX, by = s.y - scrollY;
    if (![...rg.getClientRects()].some((r) => near(r.left, bx, 4) && near(r.top, by, 4) && near(r.width, s.w, 6) && near(r.height, s.h, 6))) return no('the text moved');
    el = node.parentElement;
    if (!el || (!holds(el, t) && !holds(t, el))) return no('covered');
    // 같은 글자가 화면에 또 보이면(목록마다 있는 "답글" …) 복사본에서 그 줄에 함께 보이던 글자(`rtext`: 글자 층의 같은 줄 띠, 줄바꿈으로 나눈 조각)를 품은 가까운 조상이
    // 있는 것만 센다. 그런 것이 하나뿐이고 그것이 이 자리의 것일 때만 누른다(줄이 밀려 다른 줄의 같은 글자가 이 자리에 왔으면 누르지 않는다)
    const pieces = String(s.rtext || '').split('\n').map(flat).filter(Boolean);
    // 조상을 올라가며 조각을 모두 품은 것을 찾는다. 그 글자를 둘 이상 품은 조상(여러 줄을 감싼 목록)에 이르면 그 줄에는 조각이 없는 것이다
    const fits = (n) => {
      if (!pieces.length) return true;
      for (let p = n.parentElement, i = 0; p && i < 8 && p !== document.documentElement; p = rowUp(p), i++) {
        if ((p.textContent || '').length > 4000) return false;
        const tx = flat(rowText(p));
        if (tx.split(name).length > 2) return false;
        if (pieces.every((q) => tx.includes(q))) return true;
      }
      return false;
    };
    if (!fits(node)) return no('another row there');
    const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(), k = 0; n && k < 50000; n = walk.nextNode(), k++) {
      if (n === node || !flat(n.data).includes(name)) continue;
      const q = document.createRange();
      q.selectNodeContents(n);
      if ([...q.getClientRects()].some(seen) && fits(n)) return no('the same text shows elsewhere and its row does not tell them apart');
    }
  } else if (s.hot) {
    // 그 자리에서 올라가며 상자가 복사본의 커서 상자와 4px(크기 6px) 안에서 같은 가장 가까운 요소. 그 커서가 같고, 그 자리와 그 요소 사이에 다른 받는 것이 없어야 한다
    const bx = s.x - scrollX, by = s.y - scrollY;
    const same = (n) => { const r = n.getBoundingClientRect(); return near(r.left, bx, 4) && near(r.top, by, 4) && near(r.width, s.w, 6) && near(r.height, s.h, 6); };
    let m = null;
    for (let n = t; n && n !== document.body && n !== document.documentElement && !m; n = up(n)) if (n.nodeType === 1 && same(n)) m = n;
    if (!m) return no('the element moved');
    if (getComputedStyle(m).cursor !== s.cur) return no('another element there');
    if (otherAt(t, m)) return no('another control at the point');
    const split = (v) => String(v || '').split('\n').map(flat).filter(Boolean);
    if (!split(s.name).length && !split(s.rtext).length) return no('nothing to recognise there');
    // 그 상자의 카드 글을 복사본과 같은 자로 잰다(`cover::copy_rec_script`의 `hotSpot`): 상자 안에 든 글자 상자(글자 마디의 줄 상자)의 글 앞 셋과,
    // 바로 아래(가로로 겹친다)·바로 오른쪽(세로로 겹친다)으로 다음 손가락 커서 상자 앞까지(아래로는 상자 높이와 80px 가운데 큰 만큼, 옆으로는 400px까지) 든 글자 상자의 글
    // 가까운 셋(글마다 앞 38자). 둘 다 복사본의 것과 같아야 누른다. 조상을 올라가 카드를 찾지 않는다: 크기가 하나뿐인 미리보기가 그 자리에 오면
    // 목록 전체까지 올라가 다른 카드로 옮겨 간 옛 제목을 찾았다
    const key = (l) => l.slice().sort().join('\n');
    const card = (box) => {
      const b = box.getBoundingClientRect(), down = b.bottom + Math.max(b.height, 80), side = b.right + 400;
      // 그 띠에 걸친 다른 손가락 커서 상자(커서가 시작되는 요소의 줄 상자들: 복사본의 커서 층과 같은 단위)
      const others = [];
      let scanned = 0;
      for (const o of document.querySelectorAll('body *')) {
        if (++scanned > 30000) break;
        if (o === box) continue;
        const q = o.getBoundingClientRect();
        if (q.width <= 0 || q.right < b.left || q.left > side || q.bottom < b.top || q.top > down) continue;
        if (getComputedStyle(o).cursor === 'pointer' && pointerTop(o)) others.push(...o.getClientRects());
      }
      const below = Math.min(down, ...others.filter((o) => o.top >= b.bottom - 1 && o.left < b.right && o.right > b.left).map((o) => o.top));
      const right = Math.min(side, ...others.filter((o) => o.left >= b.right - 1 && o.top < b.bottom && o.bottom > b.top).map((o) => o.left));
      const inner = [], band = [];
      const reach = (q) => q.right >= b.left - 1 && q.left <= right + 1 && q.bottom >= b.top - 1 && q.top <= below + 1;
      eachText(document.body, (n) => {
        for (const { r: q, s: raw } of frags(n, reach)) {
          const p = flat(raw.replace(/\s+/g, ' ').trim().slice(0, 38));
          if (!p) continue;
          if (q.left >= b.left - 1 && q.right <= b.right + 1 && q.top >= b.top - 1 && q.bottom <= b.bottom + 1) { inner.push(p); continue; }
          const under = q.top >= b.bottom - 1 && q.bottom <= below + 1 && q.left < b.right && q.right > b.left;
          const beside = q.left >= b.right - 1 && q.right <= right + 1 && q.top < b.bottom && q.bottom > b.top;
          if (under || beside) band.push([under ? q.top - b.bottom : q.left - b.right, p]);
        }
      });
      band.sort((a, c) => a[0] - c[0]);
      return [key(inner.slice(0, 3)), key(band.slice(0, 3).map((x) => x[1]))];
    };
    const want = [key(split(s.name)), key(split(s.rtext))];
    const sameCard = (box) => { const c = card(box); return c[0] === want[0] && c[1] === want[1]; };
    if (!sameCard(m)) return no('another row there');
    // 화면에 보이는 같은 크기·커서의 다른 상자(목록의 다른 미리보기)를 같은 자로 잰 카드 글도 같으면 어느 것인지 알 수 없다: 누르지 않는다
    const mr = m.getBoundingClientRect();
    let scanned = 0;
    for (const o of document.querySelectorAll(m.tagName)) {
      if (++scanned > 20000) break;
      if (o === m) continue;
      const r = o.getBoundingClientRect();
      if (seen(r) && near(r.width, mr.width, 6) && near(r.height, mr.height, 6) && getComputedStyle(o).cursor === s.cur && pointerTop(o) && sameCard(o)) {
        return no('the same box shows elsewhere and its card does not tell them apart');
      }
    }
    el = m;
  } else {
    if (t.tagName.toLowerCase() !== s.leaf) return no('another element there');
    const m = spotOf(t, plain);
    if (!m) return no('nothing to recognise there');
    if (m.tag !== s.tag || m.name !== s.name || m.rkey !== s.rkey || m.rtext !== s.rtext) return no('another element there');
    if (!near(m.x, s.x, 8) || !near(m.y, s.y, 8) || !near(m.w, s.w, 8) || !near(m.h, s.h, 8)) return no('the element moved');
    // 같은 태그·이름·줄의 것이 화면에 또 보이면 어느 것인지 알 수 없다: 누르지 않는다
    for (const o of document.querySelectorAll(s.tag)) {
      if (o === m.el || !seen(o.getBoundingClientRect())) continue;
      const k = spotOf(o, plain);
      if (k && k.el === o && k.name === s.name && k.rkey === s.rkey && k.rtext === s.rtext) return no('the same element shows elsewhere and its row does not tell them apart');
    }
  }
  globalThis.__trTarget = el;
  return { ok: true, x, y };
})"#
);

/// 마지막으로 누른 요소(`PREPARE_CLICK`가 붙들었다)에 글자를 넣는다. 확인과 넣기를 한 번에 해서 그 사이에 초점이 옮겨 갈 틈이 없다.
/// 인자: `rec`(동결 때 읽은 것), `text`, `prev`(앞서 넣은 글, 없으면 빈 글). 돌려주는 값: `{ ok, why }`. 살아 있는 칸이 아래 조건을 모두 채울 때만 넣는다:
/// 같은 문서에 붙어 있고, 보이고 가려지지 않았고, 지금 초점이 있고, 비어 있고(`prev`가 있으면 그 글 그대로이고: 그 뒤에 잇는다), 쓸 수 있고,
/// 비밀 칸이 아니며(종류·autocomplete·이름·id·안내 글), 동결 때와 태그·종류·autocomplete·inputmode가 같다.
/// 페이지가 초점을 받으며 그 칸을 같은 자리의 새 칸으로 바꿔 끼웠으면(`follow_js!`: 누른 칸이 사라졌고 같은 종류의 칸이 같은 상자에 왔다) 새 칸에 넣는다:
/// 태그·autocomplete·inputmode는 견주지 않고 나머지 조건은 같다. 따라가지 않으면 그 까닭을 `why`에 붙인다.
/// 넣으면 그 칸을 붙들어 둔다(뒤에 더 친 글자도 그 칸에 잇는다).
/// 입력·텍스트 칸은 원래 값 설정자와 `input` 이벤트로, 편집 가능한 요소는 편집 명령으로 넣는다.
pub const TYPE_INTO: &str = concat!(
    r#"((rec, ops, prev) => {
  prev = typeof prev === 'string' ? prev : '';"#,
    deep_js!(),
    sens_js!(),
    follow_js!(),
    r#"
  const no = (why) => ({ ok: false, why });
  const was = globalThis.__trTarget;
  const fw = !was || !was.isConnected || deepActive() !== was ? follow(was) : {};
  const moved = fw.el || null, also = fw.why ? ' (' + fw.why + ')' : '';
  const el = moved || was;
  if (!el || !el.isConnected || el.ownerDocument !== document) return no('gone' + also);
  const tag = el.tagName.toLowerCase();
  const type = tag === 'input' ? (el.type || 'text').toLowerCase() : '';
  const ac = (el.getAttribute('autocomplete') || '').toLowerCase().slice(0, 60), im = (el.getAttribute('inputmode') || '').toLowerCase().slice(0, 20);
  if (!moved && (tag !== rec.tag || type !== (rec.itype || ''))) return no('the field changed kind');
  if (!moved && (ac !== (rec.ac || '') || im !== (rec.im || ''))) return no('autocomplete or inputmode changed');
  globalThis.__trTarget = el;
  const input = tag === 'input', area = tag === 'textarea', edit = !input && !area && el.isContentEditable;
  if (input && !['text', 'search', 'email', 'url', 'tel'].includes(type)) return no('not a plain text field');
  if (!input && !area && !edit) return no('not a text field');
  if (el.disabled || el.readOnly || el.getAttribute('aria-disabled') === 'true' || el.getAttribute('aria-readonly') === 'true' || el.closest('[inert]')) return no('not writable');
  // 동결 때 읽기·초점 따라가기와 같은 판정(`aria-labelledby`가 가리키는 라벨까지: 라벨만 "보안 코드"로 바뀐 칸에 글자를 넣지 않는다)
  if (sensField(el)) return no('sensitive field');
  if (deepActive() !== el) return no('the field has no focus' + also);
  const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
  if (r.width < 4 || r.height < 4 || cs.visibility === 'hidden' || cs.display === 'none') return no('not visible');
  const cx = Math.min(Math.max(r.left + r.width / 2, 0), innerWidth - 1), cy = Math.min(Math.max(r.top + r.height / 2, 0), innerHeight - 1);
  const top = deepAt(cx, cy);
  if (!top || (!holds(el, top) && !holds(top, el))) return no('covered');
  // 사용자가 복사본에서 본 값(처음이면 그 칸을 누를 때 있던 값, 그 뒤면 앞서 넣은 뒤의 값) 위에서 친 것이다: 페이지가 그 사이 값을 바꿨으면 넣지 않는다
  const now = () => (input || area ? el.value : el.textContent);
  if (now() !== prev) return no(prev ? 'the field changed' : 'not empty');
  if (!ops.length) return { ok: true, v: now() };
  if (input || area) {
    // 커서(고른 범위)에서부터 친 차례대로 고친다. 커서는 되살린 칸을 누른 자리에 있다(`cover::REPLAY_PRESS`). 고를 수 없는 종류(email …)는 끝이다
    let v = el.value, s = v.length, e = v.length;
    try { if (typeof el.selectionStart === 'number') { s = el.selectionStart; e = el.selectionEnd; } } catch (x) {}
    const max = el.maxLength >= 0 ? el.maxLength : Infinity;
    let typed = '';
    for (const op of ops) {
      if (op === 'Backspace' || op === 'Delete') {
        // 글자 하나(코드 포인트)를 지운다: 대리쌍(이모지 …)은 두 단위를 함께 지운다
        const hi = (i) => { const c = v.charCodeAt(i); return c >= 0xd800 && c < 0xdc00; }, lo = (i) => { const c = v.charCodeAt(i); return c >= 0xdc00 && c < 0xe000; };
        if (s === e) {
          if (op === 'Backspace' && s > 0) { s--; if (s > 0 && lo(s) && hi(s - 1)) s--; }
          else if (op === 'Delete' && e < v.length) { e++; if (hi(e - 1) && lo(e)) e++; }
        }
        v = v.slice(0, s) + v.slice(e); e = s;
      } else {
        // 크롬은 maxlength를 넘는 글자를 받지 않는다
        const room = Math.max(0, max - (v.length - (e - s)));
        const t = op.slice(0, room);
        v = v.slice(0, s) + t + v.slice(e); s += t.length; e = s; typed += t;
      }
    }
    if (v === el.value) return prev && ops.every((o) => o.length === 1) ? no('the field is full') : { ok: true, v };
    Object.getOwnPropertyDescriptor(input ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype, 'value').set.call(el, v);
    try { el.setSelectionRange(s, s); } catch (x) {}
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: typed && ops.every((o) => o.length === 1) ? 'insertText' : 'insertReplacementText', data: typed || null }));
    return { ok: true, v };
  }
  for (let i = 0; i < ops.length; ) {
    if (ops[i] === 'Backspace' || ops[i] === 'Delete') { document.execCommand(ops[i] === 'Backspace' ? 'delete' : 'forwardDelete'); i++; continue; }
    let t = '';
    while (i < ops.length && ops[i] !== 'Backspace' && ops[i] !== 'Delete') t += ops[i++];
    if (!document.execCommand('insertText', false, t)) return no('the editor refused the text');
  }
  return { ok: true, v: now() };
})"#
);

/// 글자를 넣은 뒤(`TYPE_INTO`) 페이지가 그 칸을 같은 자리의 새 칸으로 바꿔 끼웠는지 본다(`follow_js!`). 인자: `all`(그 칸에 넣은 글 전부).
/// 돌려주는 값: `same`(그 칸에 아직 초점이 있다), `not followed: …`(초점이 다른 데로 갔는데 바꿔 끼운 새 칸이 아니다: 그 까닭), `kept`(새 칸에 그 글이 그대로 있다), `changed`(새 칸에 다른 글이 있다: 넣지 않는다),
/// `moved`(비어 있던 새 칸에 그 글을 한 번 넣었다). 새 칸을 찾았으면 그 칸을 붙들어 둔다(뒤에 더 친 글자도 그 칸에 잇는다).
pub const TYPE_FOLLOW: &str = concat!(
    r#"((all) => {"#,
    deep_js!(),
    sens_js!(),
    follow_js!(),
    r#"
  const was = globalThis.__trTarget;
  if (was && was.isConnected && deepActive() === was) return 'same';
  const fw = follow(was), f = fw.el;
  if (!f) return 'not followed: ' + fw.why;
  globalThis.__trTarget = f;
  const v = 'value' in f && f.localName !== 'button' ? f.value : f.textContent;
  if (v === all) return 'kept';
  if (v !== '') return 'changed';
  if (f.localName === 'input' || f.localName === 'textarea') {
    const t = f.maxLength >= 0 ? all.slice(0, f.maxLength) : all;
    Object.getOwnPropertyDescriptor(f.localName === 'input' ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype, 'value').set.call(f, t);
    try { f.setSelectionRange(t.length, t.length); } catch (e) {}
    f.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: t }));
  } else if (!document.execCommand('insertText', false, all)) return 'changed';
  return 'moved';
})"#
);

#[cfg(test)]
mod tests {
    use super::*;

    fn c(k: Kind, x: f64, y: f64, w: f64, h: f64) -> Control {
        Control { k, x, y, w, h, ..Default::default() }
    }

    /// 비밀 칸 판정은 페이지 쪽 정규식과 같은 목록을 쓴다(`sens_re!`·`sens_ac_re!`): 복사본의 HTML 판 정제가 이 함수를 그대로 부른다.
    #[test]
    fn the_sensitive_field_policy_is_shared_with_the_page_side_lists() {
        for yes in ["password", "user_pwd", "Card Number", "cvc", "otp-code", "your PIN", "security question", "api token", "인증번호", "카드 번호", "주민등록번호", "계좌"] {
            assert!(sensitive_text(yes), "{yes}");
        }
        for no in ["search", "title", "pinterest", "shipping", "spinning", "comment", "email"] {
            assert!(!sensitive_text(no), "{no}");
        }
        assert!(sensitive_autocomplete("cc-number") && sensitive_autocomplete("One-Time-Code") && sensitive_autocomplete("current-password") && !sensitive_autocomplete("email"));
        assert!(sensitive_field("password", "", "", "", "") && sensitive_field("hidden", "", "", "", "") && sensitive_field("file", "", "", "", ""));
        assert!(sensitive_field("text", "cc-csc", "", "", "") && sensitive_field("text", "", "card_no", "", ""));
        assert!(!sensitive_field("text", "", "q", "search", "Search"));
        // 글자 상수와 정규식 원문이 같은 목록에서 나온다
        assert!(CAPTURE_CONTROLS.contains(sens_ac_re!()) && TYPE_INTO.contains(sens_ac_re!()) && CAPTURE_CONTROLS.contains(sens_re!()));
    }

    #[test]
    fn the_innermost_control_under_the_point_wins() {
        let list = vec![c(Kind::Other, 0.0, 0.0, 500.0, 500.0), c(Kind::Button, 100.0, 100.0, 80.0, 30.0), c(Kind::Link, 110.0, 105.0, 20.0, 10.0)];
        assert_eq!(hit(&list, 115.0, 108.0), Some(2));
        assert_eq!(hit(&list, 150.0, 120.0), Some(1));
        assert_eq!(hit(&list, 400.0, 400.0), Some(0));
        assert_eq!(hit(&list, 600.0, 10.0), None);
        // 넓이가 같으면 뒤에 있는 것
        let twin = vec![c(Kind::Button, 0.0, 0.0, 10.0, 10.0), c(Kind::Button, 0.0, 0.0, 10.0, 10.0)];
        assert_eq!(hit(&twin, 5.0, 5.0), Some(1));
    }

    fn feat() -> Feat {
        Feat { typem: true, btm: true, dist: 0.0, ..Default::default() }
    }

    #[test]
    fn a_unique_exact_match_is_clicked_and_a_missing_one_is_not() {
        let rec = c(Kind::Button, 100.0, 100.0, 80.0, 30.0);
        assert_eq!(decide(&rec, &[], false), Verdict::Skip("gone"));
        let f = Feat { name: 2, pathm: true, ..feat() };
        assert_eq!(decide(&rec, &[f], false), Verdict::Go(0));
    }

    #[test]
    fn identical_looking_candidates_are_ambiguous() {
        let rec = c(Kind::Button, 100.0, 100.0, 80.0, 30.0);
        // 같은 이름의 단추가 둘이고 경로가 모두 달라졌다(앞에 항목이 생겨 순번이 밀렸다)
        let a = Feat { name: 2, dist: 20.0, ..feat() };
        let b = Feat { name: 2, dist: 60.0, ..feat() };
        assert!(matches!(decide(&rec, &[a.clone(), b], false), Verdict::Skip(_)));
        // 둘 다 경로와 이름이 맞고 자리도 비슷하면 어느 것인지 가릴 수 없다
        let p = Feat { name: 2, pathm: true, dist: 4.0, ..feat() };
        let q = Feat { name: 2, pathm: true, dist: 6.0, ..feat() };
        assert_eq!(decide(&rec, &[p, q], false), Verdict::Skip("ambiguous"));
        // 이름만 같고 자리와 경로가 달라 확신하지 못한다
        let lone = Feat { name: 2, dist: 300.0, ..feat() };
        assert_eq!(decide(&rec, &[lone], false), Verdict::Skip("weak match"));
        // 같은 이름의 이웃이 가까이 있는데 줄을 알 수 없다: 경로와 자리가 그대로여도 어느 것인지 모른다
        let exact = Feat { name: 2, pathm: true, dist: 4.0, ..feat() };
        assert_eq!(decide(&rec, &[a, exact.clone()], false), Verdict::Skip("repeated control, row unknown"));
        // 목록 앞에 항목이 끼어 순번이 밀렸다: 경로가 맞는 것은 이웃 항목이다(40px 옮겨 앉았다)
        let slid = Feat { name: 2, pathm: true, dist: 40.0, ..feat() };
        let other = Feat { name: 2, dist: 40.0, ..feat() };
        assert!(matches!(decide(&rec, &[slid, other], false), Verdict::Skip(_)));
        // 같은 이름의 이웃이 아주 멀리 있으면 상관없다
        let far_twin = Feat { name: 2, dist: 300.0, ..feat() };
        assert_eq!(decide(&rec, &[exact, far_twin], false), Verdict::Go(0));
    }

    #[test]
    fn repeated_controls_are_matched_by_their_row_not_by_path_or_position() {
        // 줄 A의 Star를 눌렀다. 되살린 문서에는 맨 위에 새 줄 X가 끼어 모든 줄이 밀렸다: X의 Star가 A의 옛 경로·자리에 와 있다
        let rec = Control { rep: true, rtext: "Item A Delete Star".into(), ..c(Kind::Button, 260.0, 1510.0, 110.0, 40.0) };
        let x = Feat { name: 2, pathm: true, dist: 0.0, row: 2, ..feat() };
        let a = Feat { name: 2, dist: 60.0, row: 1, ..feat() };
        let b = Feat { name: 2, dist: 120.0, row: 2, ..feat() };
        assert_eq!(decide(&rec, &[x.clone(), a.clone(), b.clone()], false), Verdict::Go(1), "the same row wins over the neighbour that sits at the old position");
        // 그 줄이 없어졌다(경로·자리만 닮은 이웃뿐): 누르지 않는다
        assert!(matches!(decide(&rec, &[x.clone(), b.clone()], false), Verdict::Skip(_)));
        // (닮은 후보가 이웃 줄 하나뿐이고 그 이웃의 점수가 충분해도 줄이 다르면 누르지 않는다)
        let loud = Feat { idm: true, hrefm: true, ..x.clone() };
        assert_eq!(decide(&rec, &[loud], false), Verdict::Skip("another row"));
        // 같은 내용의 줄이 둘이면 어느 것인지 모른다
        let twin = Feat { row: 1, rowdup: 1, ..a.clone() };
        assert_eq!(decide(&rec, &[twin], false), Verdict::Skip("identical rows"));
        // 동결 때부터 같은 것이 여럿이었는데 줄을 알아내지 못했다: 누르지 않는다
        let blind = Control { rtext: String::new(), ..rec.clone() };
        assert_eq!(decide(&blind, &[a], false), Verdict::Skip("repeated control, row unknown"));
        // 키 속성이 있는 줄도 같은 길이다(글자는 달라져도 키가 같으면 같은 줄이다)
        let keyed = Control { rkey: "data-id=7;".into(), rtext: String::new(), ..rec };
        let same = Feat { name: 2, dist: 60.0, row: 1, ..feat() };
        assert_eq!(decide(&keyed, &[same], false), Verdict::Go(0));
    }

    /// 하나뿐인 단추도 동결 때 놓인 줄을 알았으면 같은 줄일 때만 누른다: 주문 A의 줄이 사라지고 같은 자리에 주문 B의 줄만 남았다.
    #[test]
    fn a_unique_control_on_another_row_is_not_clicked() {
        let rec = Control { name: "Cancel order".into(), rkey: "data-id=A;".into(), ..c(Kind::Button, 100.0, 100.0, 120.0, 30.0) };
        // 같은 자리·경로·이름이고 페이지에 하나뿐인데 줄의 키가 다르다
        let b = Feat { name: 2, pathm: true, dist: 0.0, row: 2, ..feat() };
        assert_eq!(decide(&rec, std::slice::from_ref(&b), false), Verdict::Skip("another row"));
        // id·주소까지 맞아도 다른 줄이면 누르지 않는다
        let loud = Feat { idm: true, hrefm: true, ..b.clone() };
        assert_eq!(decide(&rec, &[loud], false), Verdict::Skip("another row"));
        // 글자로만 알아본 줄도 같다
        let by_text = Control { rkey: String::new(), rtext: "Order A 2 items Cancel order".into(), ..rec.clone() };
        assert_eq!(decide(&by_text, std::slice::from_ref(&b), false), Verdict::Skip("another row"));
        // 같은 줄이면 누른다
        let a = Feat { row: 1, ..b.clone() };
        assert_eq!(decide(&rec, std::slice::from_ref(&a), false), Verdict::Go(0));
        // 다른 줄의 것이 경로·자리가 더 맞아도 같은 줄의 것을 고른다
        let moved = Feat { name: 2, dist: 30.0, row: 1, ..feat() };
        assert_eq!(decide(&rec, &[b.clone(), moved], false), Verdict::Go(1));
        // 같은 줄이라는 것만으로 약한 맞춤을 누르지는 않는다(이름만 같고 멀다)
        let weak = Feat { name: 2, dist: 300.0, row: 1, ..feat() };
        assert_eq!(decide(&rec, &[weak], false), Verdict::Skip("weak match"));
        // 동결 때 줄을 알 수 없었으면 예전처럼 경로·자리로 가린다
        let rowless = Control { rkey: String::new(), ..rec };
        assert_eq!(decide(&rowless, &[Feat { row: 0, ..b }], false), Verdict::Go(0));
    }

    #[test]
    fn a_control_whose_kind_changed_is_not_clicked() {
        let rec = Control { itype: "text".into(), ..c(Kind::Text, 100.0, 100.0, 200.0, 30.0) };
        // 글자 칸이 비밀번호 칸이 됐다: id와 이름이 같아도 같은 것이라 믿지 않는다
        let pw = Feat { name: 2, idm: true, pathm: true, fname: true, typem: false, ..feat() };
        assert_eq!(decide(&rec, &[pw], false), Verdict::Skip("type changed"));
        // 일반 단추가 전송 단추가 됐다(또는 다른 양식에 딸렸다): 같은 단추라 믿지 않는다
        let btn = Control { bt: Some("button".into()), ..c(Kind::Button, 100.0, 100.0, 80.0, 30.0) };
        let became_submit = Feat { name: 2, idm: true, pathm: true, btm: false, ..feat() };
        assert_eq!(decide(&btn, &[became_submit], false), Verdict::Skip("button type or form changed"));
        // 같은 id·경로의 단추가 다른 이름("Save" → "Remove from saved")이 됐거나 눌림 상태가 바뀌었다: 누르지 않는다
        let save = Control { name: "Save".into(), st: Some("false||".into()), ..btn.clone() };
        assert_eq!(decide(&save, &[Feat { name: 0, idm: true, pathm: true, ..feat() }], false), Verdict::Skip("name changed"));
        assert_eq!(decide(&save, &[Feat { name: 1, idm: true, pathm: true, ..feat() }], false), Verdict::Skip("name changed"));
        assert_eq!(decide(&save, &[Feat { name: 2, idm: true, pathm: true, stc: true, ..feat() }], false), Verdict::Skip("pressed or checked state changed"));
        assert_eq!(decide(&save, &[Feat { name: 2, idm: true, pathm: true, ..feat() }], false), Verdict::Go(0));
        // 라벨 없는 고르기 칸의 이름은 항목들의 글이다: 항목이 바뀌어도 같은 고르기 칸이다(누른 항목은 그 글로 맞춘다)
        let list = Control { k: Kind::Select, tag: "select".into(), name: "Alpha Bravo Charlie".into(), ..btn.clone() };
        assert_eq!(decide(&list, &[Feat { name: 0, idm: true, pathm: true, ..feat() }], false), Verdict::Go(0));
        assert!(CAPTURE_CONTROLS.contains("st: stOf(el)") && FIND_CONTROL.contains("stOf(el) !== rec.st"));
        // 페이지 쪽 읽기는 동결 때와 되살린 뒤가 같은 `btOf`를 쓰고, `bt`가 없는 예전 복사본은 `submit`으로 견준다
        assert!(CAPTURE_CONTROLS.contains("bt: btOf(el)") && FIND_CONTROL.contains("btOf(el) === rec.bt") && FIND_CONTROL.contains("rec.bt == null"));
        let old: Control = serde_json::from_value(serde_json::json!({ "k": "button", "submit": true })).unwrap();
        assert_eq!(old.bt, None);
        assert_eq!(serde_json::to_value(&old).unwrap()["bt"], serde_json::Value::Null);
        let new: Control = serde_json::from_value(serde_json::json!({ "k": "button", "bt": "submit form post https://a.com/orders/A/cancel" })).unwrap();
        assert_eq!(new.bt.as_deref(), Some("submit form post https://a.com/orders/A/cancel"));
    }

    #[test]
    fn a_control_that_moved_far_is_not_clicked() {
        let rec = c(Kind::Button, 100.0, 100.0, 80.0, 30.0);
        let far = Feat { name: 2, idm: true, pathm: true, dist: 900.0, dy: 900.0, ..feat() };
        assert_eq!(decide(&rec, &[far], false), Verdict::Skip("moved far"));
        let shifted = Feat { name: 2, idm: true, dist: 90.0, dy: 90.0, ..feat() };
        assert_eq!(decide(&rec, &[shifted], false), Verdict::Go(0));
    }

    #[test]
    fn what_a_control_does_is_not_judged_by_its_label() {
        // 사용자가 누른 것이다: 취소·로그아웃·주문 취소·삭제 …이름이든 전송 단추든, 같은 것을 확신 있게 찾았으면 누른다
        let sure = Feat { name: 2, idm: true, pathm: true, dist: 0.0, ..feat() };
        let btn = |name: &str| Control { name: name.into(), ..c(Kind::Button, 100.0, 100.0, 80.0, 30.0) };
        for name in ["취소", "Cancel", "로그아웃", "신뢰 및 로그아웃", "주문 취소", "Cancel subscription", "Delete account", "확인", "결제"] {
            assert_eq!(decide(&btn(name), std::slice::from_ref(&sure), false), Verdict::Go(0), "{name}");
        }
        let sub = Control { submit: true, bt: Some("submit form get https://a.com/".into()), ..btn("로그인") };
        assert_eq!(decide(&sub, std::slice::from_ref(&sure), false), Verdict::Go(0));
        // 예전 복사본에 남은 `risky` 표시는 읽지 않는다
        let old: Control = serde_json::from_value(serde_json::json!({ "k": "button", "name": "취소", "risky": true, "id": "c" })).unwrap();
        assert_eq!(decide(&old, std::slice::from_ref(&sure), false), Verdict::Go(0));
        // 이름이 무엇이든 확신이 없으면(없어졌다, 멀리 갔다, 같은 것이 둘이다) 누르지 않는다
        assert_eq!(decide(&btn("로그아웃"), &[], false), Verdict::Skip("gone"));
        assert_eq!(decide(&btn("주문 취소"), &[Feat { dist: 900.0, ..sure.clone() }], false), Verdict::Skip("moved far"));
        let twin = Feat { name: 2, pathm: true, dist: 4.0, ..feat() };
        assert_eq!(decide(&btn("취소"), &[twin.clone(), Feat { dist: 6.0, ..twin }], false), Verdict::Skip("ambiguous"));
        // 페이지 쪽 읽기에 이름으로 막는 목록이 남아 있지 않다
        for js in [CAPTURE_CONTROLS, FIND_CONTROL] {
            assert!(!js.contains("RISK") && !js.contains("risky") && js.contains("submit"));
        }
    }

    /// 복사본에서 친 키를 옮기지 못했으면(`typing_lost`) 그 뒤의 눌림은 무엇이든(전송 단추든 아니든, 확신이 있든) 누르지 않는다.
    #[test]
    fn no_click_is_pressed_after_keyboard_input_that_could_not_be_carried() {
        let sure = Feat { name: 2, idm: true, pathm: true, dist: 0.0, ..feat() };
        let sub = Control { name: "로그인".into(), submit: true, bt: Some("submit form post https://a.com/login".into()), ..c(Kind::Button, 100.0, 100.0, 80.0, 30.0) };
        let plain = Control { name: "Next".into(), submit: false, bt: Some("button".into()), ..sub.clone() };
        let link = Control { name: "Orders".into(), href: "https://a.com/orders".into(), ..c(Kind::Link, 100.0, 100.0, 80.0, 30.0) };
        let field = Control { name: "Search".into(), itype: "text".into(), ..c(Kind::Text, 100.0, 100.0, 80.0, 30.0) };
        for rec in [&sub, &plain, &link, &field] {
            assert_eq!(decide(rec, std::slice::from_ref(&sure), true), Verdict::Skip(AFTER_LOST_KEYS), "{}", rec.name);
            assert_eq!(decide(rec, std::slice::from_ref(&sure), false), Verdict::Go(0), "{}", rec.name);
        }
    }

    #[test]
    fn a_redirect_to_another_page_drops_everything() {
        assert!(same_page("https://a.com/x?y=1#top", "https://a.com/x?y=1"));
        assert!(!same_page("https://a.com/x", "https://a.com/login"));
        assert!(!same_page("https://a.com/x", "https://b.com/x"));
        assert!(!same_page("https://a.com/x?y=1", "https://a.com/x?y=2"));
        assert!(!same_page("not a url", "https://a.com/"));
    }

    /// 해시로 화면을 고르는 앱(`#/…`, `#!/…`)의 길은 화면의 일부다. 평범한 조각은 보지 않는다. 문서가 왔는지만 볼 때는 조각을 보지 않는다.
    #[test]
    fn a_hash_route_is_part_of_the_page() {
        assert!(!same_page("https://a.com/app#/orders/A", "https://a.com/app#/orders/B"));
        assert!(!same_page("https://a.com/app#!/orders/A", "https://a.com/app#!/orders/B"));
        assert!(!same_page("https://a.com/app#/orders/A", "https://a.com/app"));
        assert!(!same_page("https://a.com/app#/orders/A", "https://a.com/app#top"));
        assert!(!same_page("https://a.com/app#/orders/A", "https://a.com/app#!/orders/A"));
        assert!(same_page("https://a.com/app#/orders/A", "https://a.com/app#/orders/A"));
        assert!(same_page("https://a.com/app#!/inbox", "https://a.com/app#!/inbox"));
        // 앞에 `/`가 없어도 `/`가 든 조각은 길이다
        assert!(!same_page("https://a.com/app#orders/A", "https://a.com/app#orders/B"));
        assert!(!same_page("https://a.com/app#orders/A", "https://a.com/app"));
        assert!(!same_page("https://a.com/app#orders/A", "https://a.com/app#top"));
        assert!(same_page("https://a.com/app#orders/A", "https://a.com/app#orders/A"));
        // 평범한 조각(목차 이동)은 화면을 바꾸지 않는다
        assert!(same_page("https://a.com/doc#top", "https://a.com/doc#section-2"));
        assert!(same_page("https://a.com/doc#top", "https://a.com/doc"));
        assert!(same_page("https://a.com/doc#!", "https://a.com/doc"));
        // 이동 알림(조각이 없는 주소)과 견줄 때
        assert!(same_document("https://a.com/app#/orders/A", "https://a.com/app"));
        assert!(!same_document("https://a.com/app#/orders/A", "https://a.com/other"));
    }

    #[test]
    fn mark_links_leaves_mailto_and_tel_anchors_alone() {
        use crate::store::LinkRect;
        let rect = |href: &str, plain| LinkRect { x: 10.0, y: 20.0, w: 50.0, h: 10.0, href: href.into(), new_tab: false, plain, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() };
        let ctl = |href: &str, plain| Control { k: Kind::Link, x: 10.0, y: 20.0, href: href.into(), plain, ..Default::default() };
        let mut links = vec![rect("mailto:a@b.c", true), rect("https://a.com/menu", true), rect("https://a.com/x", true)];
        mark_links(&mut links, &[ctl("mailto:a@b.c", false), ctl("https://a.com/menu", false), ctl("https://a.com/x", true)]);
        assert_eq!(links.iter().map(|l| l.plain).collect::<Vec<_>>(), vec![true, false, true]);
    }

    #[test]
    fn only_plain_http_links_are_followed_without_the_live_page() {
        let mut l = Control { k: Kind::Link, plain: true, href: "https://a.com/x".into(), ..Default::default() };
        assert!(followable(&l));
        l.plain = false;
        assert!(!followable(&l));
        l.plain = true;
        l.href = "mailto:a@b.c".into();
        assert!(!followable(&l));
    }

    #[test]
    fn typed_text_is_only_replayed_when_it_is_plain_and_safe() {
        let mut t = TypeBuf::default();
        for k in ["h", "i", "x", "Backspace", "!"] {
            t.push_key(k);
        }
        assert_eq!(t.text(), None, "a Backspace is carried as an edit, not folded into the text");
        assert_eq!(t.edits_to_carry().map(|v| v.len()), Some(5));
        // 엔터는 글자 뒤에 한 번 누른다. 그 뒤의 키는 모으지 않는다
        let mut e = TypeBuf::default();
        for k in ["a", "b", "Enter", "c"] {
            e.push_key(k);
        }
        assert_eq!((e.text().as_deref(), e.entered()), (Some("ab"), true));
        // 탭은 다른 칸으로 옮긴다: 탭 앞뒤 글자가 한 칸에 합쳐져서는 안 된다
        let mut tab = TypeBuf::default();
        for k in ["a", "b", "Tab", "c", "d"] {
            tab.push_key(k);
        }
        assert_eq!(tab.text(), None, "text typed around a Tab is dropped, not merged");
        // 편집 단축키(붙여넣기 …)와 입력기 조합이 섞여도 같다
        for k in ["Edit", "Process", "Escape", "Dead"] {
            let mut m = TypeBuf::default();
            m.push_key("x");
            m.push_key(k);
            assert_eq!(m.text(), None, "{k} drops the typed text");
        }
        // 이동 키·편집이 아닌 단축키(복사·전체 선택)는 칸을 바꾸지 않는다: 그것만으로는 버리지 않는다
        for k in ["Shortcut", "Home", "End", "ArrowLeft", "PageUp"] {
            let mut m = TypeBuf::default();
            m.push_key(k);
            assert!(!m.touched(), "{k} alone touches nothing");
            m.push_key("x");
            assert_eq!(m.text(), None, "a letter after {k} may land anywhere");
            let mut n = TypeBuf::default();
            n.push_key("x");
            n.push_key(k);
            assert_eq!(n.text().as_deref(), Some("x"), "{k} after typing keeps the text");
            n.push_key("Backspace");
            assert_eq!(n.text(), None, "Backspace after {k} may delete anything");
        }
        // 이동 키 뒤에 친 글자는 어디에 들어갈지 모른다
        let mut t = TypeBuf::default();
        t.push_key("h");
        t.push_key("ArrowLeft");
        assert_eq!(t.text().as_deref(), Some("h"));
        t.push_key("y");
        assert_eq!(t.text(), None);
        let mut k = TypeBuf::default();
        for c in ["ㅎ", "ㅏ"] {
            k.push_key(c);
        }
        assert_eq!(k.text(), None, "composed-input letters are not replayed");
        // 입력기가 확정한 글과 조합 중인 글은 옮긴다(조합 중인 글은 마지막 것만, 끊기면 확정한 것으로 둔다)
        let mut j = TypeBuf::default();
        j.push_key("a");
        j.commit("안");
        j.compose("ㄴ");
        j.compose("녀");
        assert_eq!(j.text().as_deref(), Some("a안녀"));
        j.seal();
        j.compose("ㅎ");
        assert_eq!(j.text().as_deref(), Some("a안녀ㅎ"));
        // 칸의 원래 글자를 지우는 것도 편집으로 옮긴다(되살린 칸의 값이 복사본의 값과 같을 때만 넣는다)
        let mut b = TypeBuf::default();
        b.push_key("Backspace");
        b.push_key("Delete");
        b.push_key("a");
        assert_eq!(b.edits_to_carry(), Some(vec![Edit::Back, Edit::Del, Edit::Char('a')]));
        let mut m = TypeBuf::default();
        m.push_key("Shift");
        m.push_key("A");
        assert_eq!(m.text().as_deref(), Some("A"));
        m.clear();
        assert!(m.is_empty() && m.text().is_none());
    }

    #[test]
    fn secrets_never_receive_text_and_the_copy_value_is_what_it_is_typed_over() {
        let mut f = Control { k: Kind::Text, itype: "text".into(), empty: true, ..Default::default() };
        assert!(may_type_into(&f));
        assert_eq!(typed_over(&f).as_deref(), Some(""));
        f.empty = false;
        assert_eq!(typed_over(&f), None, "an old copy without the value: only empty fields receive text");
        f.val = Some("hello".into());
        assert_eq!(typed_over(&f).as_deref(), Some("hello"));
        f.sens = true;
        assert!(!may_type_into(&f));
        f.sens = false;
        f.itype = "password".into();
        assert!(!may_type_into(&f));
        f.itype = "text".into();
        f.k = Kind::Button;
        assert!(!may_type_into(&f));
    }
}
