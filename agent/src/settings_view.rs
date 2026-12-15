//! 크롬 설정 화면(`chrome://settings`) 안의 탭리플 칸이 그릴 자료(JSON). 칸을 그리는 문서 스크립트(`chrome_settings`)는 이 자료를 그대로 그리기만 한다:
//! 무엇을 보이고 어떤 값을 고를 수 있는지는 모두 여기(와 `settings_page`의 목록 함수)에서 정한다. 그래서 설정 화면(HTML)과 같은 값, 같은 목록, 같은 문구다.
//!
//! 모양: `{ banners: [줄], cards: [{ id, title, rows: [줄] }] }`. 줄의 종류(`kind`):
//! - `note`(설명 글), `warn`(경고 글, `items`·`button`이 붙을 수 있다)
//! - `toggle`(켜고 끄기: `form`·`name`·`label`·`desc`·`on`), `select`(고르기: `form`·`name`·`label`·`desc`·`options`)
//! - `text`(여러 줄 사이트 목록: `form`·`name`·`label`·`desc`·`value`), `save`(그 양식을 지금 칸 값으로 저장하는 단추)
//! - `item`(목록 항목: `title`·`lines`·`button`, 상태만 보이는 항목은 `button`이 없다), `add`(입력 칸과 추가 단추: `action`·`name`·`placeholder`·`button`)
//! - `wipe`(지우기 단추와 확인 창의 문구)
//!
//! 단추(`button`)는 `{ action, fields, label }`이다: 누르면 `action`(양식 주소의 끝, `settings_page::Action`)으로 `fields`를 보낸다.
//! `form`이 붙은 칸은 바뀌면 그 칸 하나만 그 양식(`form`)으로 보낸다: 양식의 나머지 칸은 앱이 저장된 값 그대로 둔다(`SettingsSite::chrome_act`의 `only`).
//! `text` 칸은 그 칸 아래의 `save` 단추로만 보낸다(그 양식의 `text` 칸들만).
use crate::settings_page::{self as page, Action, Model, WipeView};
use crate::settings_strings as t;
use serde_json::{Value, json};
use tabripple_core::liveapp::Reason;

/// 변경 하나의 결과 알림을 보일 칸.
pub(crate) fn card_of(action: Action) -> &'static str {
    match action {
        Action::NeverAdd | Action::NeverRemove => "never",
        Action::LiveForget | Action::LiveDetect => "live",
        Action::Memory => "memory",
        Action::Ai | Action::AiReseal | Action::AiStrict => "ai",
        Action::ClientRevoke => "clients",
        Action::Wipe => "wipe",
    }
}

fn select(form: &str, f: page::NumberField, choices: page::Choices, cur: u64) -> Value {
    let mut options: Vec<_> = choices.into_iter().map(|(v, label)| json!({ "value": v.to_string(), "label": label, "selected": v == cur })).collect();
    options.push(json!({ "value": "custom", "label": t::CUSTOM }));
    json!({ "kind": "select", "form": form, "name": f.name, "label": f.label, "desc": f.desc, "options": options,
        "min": f.min, "max": f.max, "unit": f.unit, "rangeError": f.range_error(), "emptyError": t::CUSTOM_EMPTY })
}

fn note(text: &str) -> Value {
    json!({ "kind": "note", "text": text })
}

fn button(action: &str, fields: Value, label: &str) -> Value {
    json!({ "action": action, "fields": fields, "label": label })
}

pub(crate) fn view(m: &Model) -> Value {
    let mut banners = Vec::new();
    if m.keychain_down {
        let mut text = t::KEYCHAIN_DOWN.to_string();
        if m.keychain_ai_down {
            text = format!("{text} {}", t::KEYCHAIN_DOWN_AI);
        }
        banners.push(json!({ "kind": "warn", "text": text }));
    }
    let cards = vec![never(m), live(m), memory(m), ai(m), clients(m), security(m), wipe(m)];
    json!({ "banners": banners, "cards": cards })
}

fn never(m: &Model) -> Value {
    let mut rows = vec![note(t::NEVER_DESC), note(t::NEVER_TIP)];
    if m.prefs.never_freeze.is_empty() {
        rows.push(note(t::NEVER_EMPTY));
    }
    for d in &m.prefs.never_freeze {
        rows.push(json!({ "kind": "item", "title": d, "lines": [], "button": button("never-remove", json!({ "d": d }), t::NEVER_REMOVE) }));
    }
    rows.push(json!({ "kind": "add", "action": "never-add", "name": "d", "placeholder": t::NEVER_PLACEHOLDER, "button": t::NEVER_ADD }));
    json!({ "id": "never", "title": t::NEVER_TITLE, "rows": rows })
}

fn live(m: &Model) -> Value {
    let mut rows = vec![
        note(t::LIVE_DESC),
        json!({ "kind": "toggle", "form": "live-detect", "name": "detect", "label": t::LIVE_DETECT_LABEL, "desc": t::LIVE_DETECT_DESC, "on": m.prefs.detect_live_apps }),
    ];
    if !m.prefs.detect_live_apps && !m.live.is_empty() {
        rows.push(json!({ "kind": "warn", "text": t::LIVE_DETECT_OFF_NOTE }));
    }
    if m.live.is_empty() {
        rows.push(note(t::LIVE_EMPTY));
    }
    for (host, e) in &m.live {
        let reason = match e.reason {
            Reason::TitleWhileHidden => t::LIVE_REASON_TITLE,
            Reason::Notifications => t::LIVE_REASON_NOTIFICATIONS,
        };
        let line = format!("{reason} · {}", t::live_seen(&t::ago(m.now, e.seen)));
        rows.push(json!({ "kind": "item", "title": host, "lines": [line], "button": button("live-forget", json!({ "h": host }), t::LIVE_FORGET) }));
    }
    if !m.live.is_empty() {
        rows.push(note(t::LIVE_NOTE));
    }
    json!({ "id": "live", "title": t::LIVE_TITLE, "rows": rows })
}

fn memory(m: &Model) -> Value {
    let p = &m.prefs;
    let toggle = |name: &str, label: &str, desc: &str, on: bool| json!({ "kind": "toggle", "form": "memory", "name": name, "label": label, "desc": desc, "on": on });
    let rows = vec![
        select("memory", page::BUDGET, page::budget_choices(p.budget_mb), p.budget_mb),
        select("memory", page::FREEZE, page::freeze_after_choices(p.freeze_after_min), p.freeze_after_min),
        toggle("deep", t::DEEP_LABEL, t::DEEP_DESC, p.deep_sleep),
        toggle("archive", t::AUTO_ARCHIVE_LABEL, t::AUTO_ARCHIVE_DESC, p.auto_archive),
        select("memory", page::TABS, page::max_tabs_choices(p.max_tabs), p.max_tabs as u64),
        toggle("strong_mem", t::STRONG_MEM_LABEL, t::STRONG_MEM_DESC, p.strong_memory_saving),
        json!({ "kind": "save", "form": "memory", "label": t::SAVE, "customOnly": true }),
    ];
    json!({ "id": "memory", "title": t::MEMORY_TITLE, "rows": rows })
}

fn ai(m: &Model) -> Value {
    let s = &m.ai.effective;
    let mut rows = vec![note(t::AI_DESC)];
    if !m.ai.ignored.is_empty() {
        let text = t::tampered_settings(&page::ignored_names(&m.ai.ignored));
        rows.push(json!({ "kind": "warn", "text": text, "button": button("ai-reseal", json!({}), t::TAMPERED_FIX) }));
    }
    if m.clients_ignored > 0 {
        rows.push(json!({ "kind": "warn", "text": t::tampered_clients(m.clients_ignored) }));
    }
    // 엄격한 AI 보안: 아직 아니면 한 번에 켜는 단추, 이미 그렇다면 단추 없는 항목
    if page::is_strict_ai(s) {
        rows.push(json!({ "kind": "item", "title": t::AI_STRICT_TITLE, "lines": [t::AI_STRICT_ON] }));
    } else {
        rows.push(json!({ "kind": "item", "title": t::AI_STRICT_TITLE, "lines": [t::AI_STRICT_DESC], "button": button("ai-strict", json!({}), t::AI_STRICT_BUTTON) }));
    }
    for (key, name, desc) in t::AI_TOGGLES {
        rows.push(json!({ "kind": "toggle", "form": "ai", "name": key, "label": name, "desc": desc, "on": page::ai_toggle_on(s, key),
            "disabled": key == "control_user_tabs" && !s.user_tabs_visible() }));
    }
    rows.push(select("ai", page::EGRESS, page::egress_choices(s.egress_lock_minutes), s.egress_lock_minutes));
    rows.push(select("ai", page::BUSY, page::busy_choices(s.busy_secs), s.busy_secs));
    for (name, label, desc, list) in [("sensitive_sites", t::SENSITIVE_LABEL, t::SENSITIVE_DESC, &s.sensitive_sites), ("login_sites", t::LOGIN_LABEL, t::LOGIN_DESC, &s.login_sites)] {
        rows.push(json!({ "kind": "text", "form": "ai", "name": name, "label": label, "desc": desc, "value": list.join("\n") }));
    }
    rows.push(json!({ "kind": "save", "form": "ai", "label": t::SAVE }));
    json!({ "id": "ai", "title": t::AI_TITLE, "rows": rows })
}

fn clients(m: &Model) -> Value {
    let mut rows = vec![note(t::PAIR_DESC)];
    if m.clients.is_empty() {
        rows.push(note(t::PAIR_EMPTY));
    }
    for c in &m.clients {
        let lines = [t::pair_signer(&page::signer_text(&c.key)), t::pair_path(&c.program_path), t::pair_when(&t::ago(m.now, c.approved_at))];
        rows.push(json!({ "kind": "item", "title": c.program, "lines": lines, "button": button("client-revoke", json!({ "id": c.id }), t::PAIR_REVOKE) }));
    }
    json!({ "id": "clients", "title": t::PAIR_TITLE, "rows": rows })
}

/// 상태만 보여 주는 칸: 단추 없는 항목들(`settings_page::security_items`, 설정 화면 HTML과 같은 줄).
fn security(m: &Model) -> Value {
    let mut rows = vec![note(t::SECURITY_DESC)];
    for (title, lines) in page::security_items(m) {
        rows.push(json!({ "kind": "item", "title": title, "lines": lines }));
    }
    json!({ "id": "security", "title": t::SECURITY_TITLE, "rows": rows })
}

fn wipe(m: &Model) -> Value {
    let mut rows = vec![note(t::WIPE_DESC)];
    match &m.wipe {
        WipeView::Idle => {}
        WipeView::Running => rows.push(json!({ "kind": "note", "text": t::WIPE_RUNNING, "running": true })),
        WipeView::Done(r) if r.incomplete => rows.push(json!({ "kind": "warn", "text": t::WIPE_FAILED, "until": m.wipe_until })),
        WipeView::Done(r) => rows.push(json!({
            "kind": "done",
            "text": t::WIPE_DONE,
            "items": [t::wipe_copies(r.copies), t::wipe_archived(r.archived), t::wipe_placeholders(r.placeholders), t::wipe_live_apps(r.live_apps)],
            // 이때가 지나면 열어 둔 칸도 이 줄을 거둔다(유닉스 ms)
            "until": m.wipe_until,
        })),
    }
    let running = matches!(m.wipe, WipeView::Running);
    rows.push(json!({
        "kind": "wipe",
        "label": t::WIPE_BUTTON,
        "disabled": running,
        "confirm": { "title": t::WIPE_CONFIRM_TITLE, "items": t::WIPE_CONFIRM_ITEMS, "note": t::WIPE_CONFIRM_NOTE, "yes": t::WIPE_CONFIRM_YES, "no": t::WIPE_CONFIRM_NO },
        "button": button("wipe", json!({ "confirm": "yes" }), t::WIPE_CONFIRM_YES),
    }));
    json!({ "id": "wipe", "title": t::WIPE_TITLE, "rows": rows, "running": running })
}
