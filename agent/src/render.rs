//! 서버가 준 JSON 결과를 CLI·MCP가 보여 줄 글로 바꾼다. 스냅샷·본문은 글 그대로, 나머지는 짧은 줄로.
use serde_json::Value;

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

fn st<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn page_line(v: &Value) -> String {
    format!("{} {:?}", st(v, "url"), st(v, "title"))
}

/// `read`·`web_read` 결과의 링크 목록과 이어 읽을 자리.
fn push_links(s: &mut String, v: &Value) {
    let u = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let links = v.get("links").and_then(Value::as_array).cloned().unwrap_or_default();
    if !links.is_empty() {
        s.push_str("\nlinks:\n");
        for l in &links {
            s.push_str(&format!("- {} -> {}\n", st(l, "text"), st(l, "href")));
        }
    }
    let (link_offset, link_total) = (u("link_offset"), u("links_total"));
    let filtered = flag(v, "links_filtered");
    let all = if filtered { format!(" matching the filter (of {} links)", u("links_unfiltered_total")) } else { String::new() };
    if v.get("link_limit").and_then(Value::as_u64) == Some(0) {
        // 링크를 달라고 하지 않았다: 몇 개인지만 알린다
        if link_total > 0 {
            s.push_str(&format!("[{link_total} links{all}; none listed (link_limit=0)]\n"));
        }
    } else if let Some(next) = v.get("next_link_offset").and_then(Value::as_u64) {
        s.push_str(&format!("[links {}-{next} of {link_total}{all}; read on with link_offset={next}]\n", link_offset + 1));
    } else if link_total > 0 && links.is_empty() && link_offset > 0 {
        s.push_str(&format!("[no links at link_offset={link_offset}; there are {link_total}{all}]\n"));
    } else if filtered {
        s.push_str(&format!("[{link_total} links{all}]\n"));
    } else if link_offset + (links.len() as u64) < link_total {
        // 이어 읽을 자리를 알리지 않은 응답인데 끝까지 싣지 못했다
        s.push_str(&format!("[{} more links not shown]\n", link_total - link_offset - links.len() as u64));
    }
    if flag(v, "links_source_truncated") {
        s.push_str("[the page has more links than the reader's own limit; the rest are not included]\n");
    }
}

/// `read`·`snapshot`이 담지 못한 iframe 수: 읽지 못한 것과 사이트 규칙이 뺀 것.
fn push_frame_counts(s: &mut String, v: &Value) {
    if let Some(k) = v.get("frames_unread").and_then(Value::as_u64).filter(|k| *k > 0) {
        s.push_str(&format!("[{k} iframe(s) could not be read (too slow, too many, or no answer); the content may be incomplete]\n"));
    }
    if let Some(k) = v.get("frames_withheld").and_then(Value::as_u64).filter(|k| *k > 0) {
        s.push_str(&format!("[{k} iframe(s) left out by the agent's site rules (sites it may not open, or sites hidden from it)]\n"));
    }
}

/// `read` 결과의 iframe 머리와 알림(PDF 등).
fn push_frames_and_note(s: &mut String, v: &Value) {
    let frames = v.get("frames").and_then(Value::as_array).map_or(0, Vec::len);
    if frames > 0 {
        s.push_str(&format!("[the text includes {frames} iframe(s), each after a [frame N: \"title\" url] line]\n"));
    }
    push_frame_counts(s, v);
    if flag(v, "frames_shifted") {
        s.push_str("[an iframe whose text came before this offset in the previous read is missing now (it stopped answering or went away), so this text may not continue where the last one ended; read again from offset 0 if it does not line up]\n");
    }
    if flag(v, "frames_pending") {
        s.push_str("[iframe text, if any, comes after the page text and is read when you continue with offset; total_chars does not count it yet]\n");
    }
    if let Some(note) = v.get("note").and_then(Value::as_str) {
        s.push_str(&format!("[{note}]\n"));
    }
}

/// 도구 이름(rpc 메서드)과 결과로 사람이 읽을 글을 만든다. 정책이 막은 일(`notice`)은 글 끝에 붙인다.
pub fn render(rpc: &str, v: &Value) -> String {
    let mut text = render_body(rpc, v);
    let mut notices: Vec<String> = v.get("notice").and_then(Value::as_array).into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect();
    // 명령이 잠든 탭을 깨웠다(`pageops::mark_woken`): 결과는 그대로이고 알림만 붙인다
    notices.extend(v.get("woken_note").and_then(Value::as_str).map(String::from));
    for t in v.get("tabs").and_then(Value::as_array).into_iter().flatten() {
        for n in t.get("notice").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            notices.push(format!("tab {}: {n}", short(st(t, "id"))));
        }
    }
    for n in notices {
        text.push_str(&format!("\n[notice] {n}"));
    }
    text
}

fn render_body(rpc: &str, v: &Value) -> String {
    match rpc {
        "tabs.list" => {
            let tabs = v.get("tabs").and_then(Value::as_array).cloned().unwrap_or_default();
            let hidden_note = if st(v, "user_tabs") == "hidden" { "\n(the user's own tabs are hidden from agents)" } else { "" };
            if tabs.is_empty() {
                return format!("no tabs{hidden_note}");
            }
            let list = tabs
                .iter()
                .map(|t| {
                    let mut tags = Vec::new();
                    if flag(t, "active") {
                        tags.push("active".to_string());
                    }
                    if flag(t, "frozen") {
                        tags.push("frozen".to_string());
                    }
                    if flag(t, "loading") {
                        tags.push("loading".to_string());
                    }
                    if flag(t, "pinned") {
                        tags.push("pinned".to_string());
                    }
                    if flag(t, "busy") {
                        tags.push("busy".to_string());
                    }
                    if flag(t, "current") {
                        tags.push("current".to_string());
                    }
                    if let Some(h) = t.get("held_secs").and_then(Value::as_u64) {
                        tags.push(format!("held:{}m", h.div_ceil(60)));
                    }
                    if let Some(d) = t.get("dialog") {
                        tags.push(format!("BLOCKED by {} dialog {:?}", st(d, "type"), st(d, "message")));
                    }
                    match t.get("workspace").and_then(Value::as_str) {
                        Some(w) => tags.push(format!("workspace:{w}")),
                        None if flag(t, "agent") => tags.push("agent:user-window".to_string()),
                        None => {}
                    }
                    format!("{}  {:?}  {}  [{}]", short(st(t, "id")), st(t, "title"), st(t, "url"), tags.join(" "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{list}{hidden_note}")
        }
        "tabs.open" => format!(
            "opened tab {} in {}{}{}\n{}",
            short(st(v, "tab")),
            v.get("workspace").and_then(Value::as_str).map(|w| format!("workspace {w}")).unwrap_or_else(|| "the user's window".into()),
            if flag(v, "loaded") {
                ""
            } else if st(v, "ready_state") == "interactive" {
                " (readable; images or other resources still loading)"
            } else {
                " (still loading)"
            },
            if flag(v, "foreground") { " (brought to the front)" } else { "" },
            page_line(v)
        ),
        "tabs.activate" => format!("activated tab {}", short(st(v, "tab"))),
        "tabs.close" => format!("closed tab {}", short(st(v, "closed"))),
        "workspace.create" => format!(
            "workspace {}{} {} (window {}); first tab {}",
            st(v, "workspace"),
            v.get("profile").and_then(Value::as_str).map(|p| format!(" (profile {p})")).unwrap_or_default(),
            if flag(v, "created") { "created" } else { "already open" },
            v.get("window").and_then(Value::as_i64).unwrap_or(0),
            short(st(v, "tab"))
        ),
        "workspace.list" => {
            let l = v.get("workspaces").and_then(Value::as_array).cloned().unwrap_or_default();
            if l.is_empty() {
                return "no workspaces".into();
            }
            l.iter()
                .map(|w| {
                    let tabs: Vec<&str> = w.get("tabs").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(short).collect()).unwrap_or_default();
                    let profile = w.get("profile").and_then(Value::as_str).map(|p| format!("  profile {p}")).unwrap_or_default();
                    format!("{}{profile}  window {}  tabs: {}", st(w, "name"), w.get("window").and_then(Value::as_i64).unwrap_or(0), tabs.join(" "))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "profile.list" => {
            let l = v.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
            if l.is_empty() {
                return "no browser profiles".into();
            }
            l.iter()
                .map(|p| {
                    let open = p.get("workspaces").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")).unwrap_or_default();
                    let mut line = format!("{}  ({})", st(p, "name"), st(p, "dir"));
                    if flag(p, "default") {
                        line.push_str("  default");
                    }
                    if !open.is_empty() {
                        line.push_str(&format!("  used by {open}"));
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "workspace.close" => format!("closed workspace {} ({} tabs)", st(v, "workspace"), v.get("closed_tabs").and_then(Value::as_u64).unwrap_or(0)),
        "workspace.handoff" => format!("the user now has control of workspace {}. {}", st(v, "workspace"), st(v, "next")),
        "workspace.wait_control" => format!("control is back with you in workspace {}; current tab {} at {}. {}", st(v, "workspace"), short(st(v, "tab")), page_line(v), st(v, "note")),
        "page.snapshot" => {
            let mut s = format!("tab {}\n{}", short(st(v, "tab")), st(v, "text"));
            if !s.ends_with('\n') {
                s.push('\n');
            }
            push_frame_counts(&mut s, v);
            s
        }
        "page.read" => {
            let mut s = format!("tab {}  {}{}\n\n{}\n", short(st(v, "tab")), page_line(v), if flag(v, "from_copy") { "  [read from the saved copy; tab not woken]" } else { "" }, st(v, "text"));
            let u = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
            let (offset, total) = (u("offset"), u("total_chars"));
            if flag(v, "truncated") {
                let shown = st(v, "text").chars().count() as u64;
                s.push_str(&format!(
                    "[text cut: characters {offset}-{} of {total}; read on with offset={}]\n",
                    offset + shown,
                    v.get("next_offset").and_then(Value::as_u64).unwrap_or(offset + shown)
                ));
            } else if offset > 0 {
                s.push_str(&format!("[text from character {offset} to the end ({total} in total)]\n"));
            }
            if flag(v, "source_truncated") {
                s.push_str("[the page has more text than the reader's own limit; the end of the page is not included]\n");
            }
            push_frames_and_note(&mut s, v);
            push_links(&mut s, v);
            s
        }
        "web.read" => {
            let engine = st(v, "engine");
            let mut s = if engine == "chromium-tab" {
                format!("engine: chromium-tab (the light engine could not read it: {})\ntab {}  {}\n\n{}\n", st(v, "fallback_reason"), short(st(v, "tab")), page_line(v), st(v, "text"))
            } else {
                let final_url = st(v, "final_url");
                let moved = if !final_url.is_empty() && final_url != st(v, "url") { format!("  (redirected to {final_url})") } else { String::new() };
                format!("engine: light  {}{}\n\n{}\n", page_line(v), moved, st(v, "text"))
            };
            let u = |k: &str| v.get(k).and_then(Value::as_u64);
            let (offset, total) = (u("offset").unwrap_or(0), u("total_chars").unwrap_or(0));
            if flag(v, "truncated") {
                let shown = st(v, "text").chars().count() as u64;
                match u("next_offset") {
                    Some(next) => s.push_str(&format!("[text cut: characters {offset}-{} of {total}; read on with offset={next}]\n", offset + shown)),
                    None => s.push_str(&format!("[text cut: characters {offset}-{} of {total}; the light engine keeps no more of this page: open it in a tab and use read with offset]\n", offset + shown)),
                }
            } else if offset > 0 {
                s.push_str(&format!("[text from character {offset} to the end ({total} in total)]\n"));
            }
            // 앞의 사이트 메뉴를 건너뛸 자리(본문 영역의 시작). 이미 그 뒤를 읽는 중이면 말하지 않는다
            if let Some(m) = u("main_offset").filter(|m| *m > offset) {
                s.push_str(&format!("[the page's main content starts at character {m}; skip the site navigation with offset={m}]\n"));
            }
            if flag(v, "needs_tab") {
                s.push_str(&format!("[needs a tab] {}\n", st(v, "suggestion")));
            }
            push_frames_and_note(&mut s, v);
            if let Some(snap) = v.get("snapshot").and_then(Value::as_str) {
                s.push_str(&format!("\nsnapshot:\n{snap}\n"));
                if flag(v, "snapshot_truncated") {
                    s.push_str("[snapshot cut: the outline is longer than max_chars and its end is not shown; raise max_chars, or open the page and use snapshot there]\n");
                }
            }
            push_links(&mut s, v);
            s
        }
        "page.click" => {
            let mut s = format!("clicked {}; {}{}", st(v, "clicked"), if flag(v, "navigated") { "page navigated to " } else { "page is at " }, page_line(v));
            let opened: Vec<&str> = v.get("opened_tabs").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            if !opened.is_empty() {
                s.push_str(&format!("\nthe click opened {} new tab(s): {} (this tab stayed where it was; pass tab=<id> to use the new one)", opened.len(), opened.join(" ")));
            }
            s
        }
        "page.type" => {
            let value = Value::String(st(v, "value").to_string());
            let chars = v.get("value_chars").and_then(Value::as_u64);
            let cut = if flag(v, "value_truncated") { format!(" (first {} of {} chars)", st(v, "value").chars().count(), chars.unwrap_or(0)) } else { String::new() };
            // Enter 뒤에 값이 바뀌었으면(제출하면 칸을 비우는 페이지) Enter를 누를 때의 값도 보인다
            let at_enter = match v.get("submitted_value").and_then(Value::as_str) {
                Some(was) if flag(v, "submitted") && (was != st(v, "value") || flag(v, "submitted_value_truncated")) => {
                    // Enter를 누를 때의 값도 200글자까지만 실려 온다: 잘렸으면 그렇다고 적는다
                    let was_cut = if flag(v, "submitted_value_truncated") {
                        format!(", first {} of {} chars", was.chars().count(), v.get("submitted_value_chars").and_then(Value::as_u64).unwrap_or(0))
                    } else {
                        String::new()
                    };
                    format!(" (it was {}{was_cut} when Enter was pressed)", Value::String(was.to_string()))
                }
                _ => String::new(),
            };
            let changed = if flag(v, "consumed_by_page") {
                " (the page took the text: the field held it or the page handled the typing itself, and the field no longer shows it. Do not type it again unless the page shows it was not handled)"
            } else if v.get("value_matches") == Some(&Value::Bool(false)) {
                " (the field changed the text you typed)"
            } else {
                ""
            };
            let skipped = if flag(v, "submit_skipped") {
                "\nEnter was NOT pressed: the page blocked the typing and changed something else on the page, but the field never held the text, so it is not clear the input was accepted. Look at the page (snapshot) and press Enter yourself only if it was"
            } else {
                ""
            };
            format!(
                "typed {} chars{}; field value now {value}{cut}{at_enter}{}{changed}{skipped}\npage is at {}",
                v.get("typed_chars").and_then(Value::as_u64).unwrap_or(0),
                if flag(v, "submitted") { " and pressed Enter" } else { "" },
                if st(v, "via") == "script" { " (set via script: the field ignored keyboard input)" } else { "" },
                page_line(v)
            )
        }
        "page.press" => format!("pressed {}; {}{}", st(v, "pressed"), if flag(v, "navigated") { "page navigated to " } else { "page is at " }, page_line(v)),
        "page.select" => format!("selected {}; page is at {}", v.get("selected").map(|s| s.to_string()).unwrap_or_default(), page_line(v)),
        "page.scroll" => format!(
            "scroll position {} of {}{}{}",
            v.get("scroll_y").and_then(Value::as_i64).unwrap_or(0),
            v.get("max_scroll_y").and_then(Value::as_i64).unwrap_or(0),
            if flag(v, "at_top") { " (top)" } else { "" },
            if flag(v, "at_bottom") { " (bottom)" } else { "" }
        ),
        "page.wait" => format!("condition met after {} ms; page is at {}", v.get("waited_ms").and_then(Value::as_u64).unwrap_or(0), page_line(v)),
        "page.goto" => format!(
            "{}{}",
            if flag(v, "loaded") {
                "loaded "
            } else if st(v, "ready_state") == "interactive" {
                "readable (images or other resources still loading) "
            } else {
                "navigating (not finished yet) "
            },
            page_line(v)
        ),
        "page.back" => format!("went back{}; page is at {}", if flag(v, "navigated") { "" } else { " (the page did not change yet)" }, page_line(v)),
        "page.screenshot" => {
            let bytes = v.get("bytes").and_then(Value::as_u64).unwrap_or(0);
            let mut s = match v.get("saved_to").and_then(Value::as_str) {
                Some(p) => format!("screenshot saved to {p} ({bytes} bytes, {})", st(v, "format")),
                None => format!("screenshot taken ({bytes} bytes, {}); it is not kept on disk: pass --out FILE to save it", st(v, "format")),
            };
            let f = |k: &str| v.pointer(&format!("/captured_css/{k}")).and_then(Value::as_u64).unwrap_or(0);
            let page_h = v.pointer("/page_css_size/1").and_then(Value::as_u64).unwrap_or(0);
            if flag(v, "cropped") {
                s.push_str(&format!("\n[cropped: the image shows y={}-{} of the page's {page_h} CSS px", f("y"), f("y") + f("height")));
                match v.get("next_y").and_then(Value::as_u64) {
                    Some(next) => s.push_str(&format!("; capture the next band with y={next}]")),
                    None => s.push_str("; that is the end of the page]"),
                }
            }
            if flag(v, "downscaled") {
                // `scale`은 기기 픽셀에 대한 비율이다. 읽을 수 있는지는 CSS px 하나가 그림 픽셀 몇 개인가(`px_per_css`)로 가른다: 화면 배율 2.2인 탭은 45%로 줄여도 1:1이다
                let scale = v.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
                let per_css = v.get("px_per_css").and_then(Value::as_f64);
                let legible = per_css.unwrap_or(scale);
                s.push_str(&format!(
                    "\n[downscaled to {:.0}% to fit max_px{}{}]",
                    scale * 100.0,
                    per_css.map(|p| format!(" ({p:.2} image px per CSS px)")).unwrap_or_default(),
                    if legible < 0.5 { "; small text will be unreadable, capture bands with y/height or raise max_px" } else { "" }
                ));
            }
            if flag(v, "fallback_view") {
                s.push_str("\n[the tab did not draw a frame in time, so this is the browser view as it is now: the visible part of the page, at its own scale. Pass foreground=true to capture exactly what you asked for]");
            }
            if flag(v, "brought_to_front") {
                s.push_str("\n[the tab was brought to the front to capture it (foreground)]");
            }
            s
        }
        "page.eval" => {
            let mut s = match v.get("value") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "undefined".into(),
            };
            let u = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
            if flag(v, "partial") {
                let shown = match v.get("value") {
                    Some(Value::String(t)) => t.chars().count() as u64,
                    _ => 0,
                };
                let offset = u("offset");
                s.push_str(&format!("\n[result cut: characters {offset}-{} of {} (JSON text)", offset + shown, u("total_chars")));
                match v.get("next_offset").and_then(Value::as_u64) {
                    Some(next) => s.push_str(&format!("; read on with offset={next} and no expression]")),
                    None => s.push_str("; that is the end]"),
                }
            }
            if flag(v, "source_truncated") {
                s.push_str("\n[the result was larger than the 8 MB kept for reading on; its end is not available]");
            }
            s
        }
        "page.dialog" => {
            if v.get("handled").is_some() {
                let ty = v.get("type").and_then(Value::as_str).unwrap_or("JavaScript");
                let msg = v.get("message").and_then(Value::as_str).map(|m| format!(" {m:?}")).unwrap_or_default();
                return format!(
                    "{} the {ty} dialog{msg}{}",
                    if st(v, "handled") == "accept" { "accepted" } else { "dismissed" },
                    v.get("answer").and_then(Value::as_str).map(|a| format!(" with the answer {a:?}")).unwrap_or_default()
                );
            }
            let list = v.get("dialogs").and_then(Value::as_array).cloned().unwrap_or_default();
            if list.is_empty() {
                return "no JavaScript dialog is open on this tab".into();
            }
            list.iter()
                .map(|d| {
                    let default = d.get("default_prompt").and_then(Value::as_str).map(|t| format!(", default text {t:?}")).unwrap_or_default();
                    format!("{} dialog open: {:?}{default}. Answer it with dialog accept (optionally text=...) or dialog dismiss.", st(d, "type"), st(d, "message"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "page.upload" => {
            let files = v.get("uploaded").and_then(Value::as_array).cloned().unwrap_or_default();
            let names: Vec<String> = files.iter().map(|f| format!("{} ({} bytes)", st(f, "name"), f.get("bytes").and_then(Value::as_u64).unwrap_or(0))).collect();
            let seen: Vec<String> = v.get("page_sees").and_then(Value::as_array).map(|a| a.iter().map(|f| st(f, "name").to_string()).collect()).unwrap_or_default();
            let mut s = format!("attached {} file(s) via {}: {}", files.len(), if st(v, "via") == "chooser" { "the page's file chooser" } else { "the file input" }, names.join(", "));
            if flag(v, "attached") {
                s.push_str(&format!("\nthe page's file list now shows: {}", seen.join(", ")));
            } else {
                s.push_str(&format!("\n[the page's own file list shows {} file(s) ({}), not the {} sent; check the page]", seen.len(), seen.join(", "), files.len()));
            }
            if let Some(a) = v.get("accept").and_then(Value::as_str) {
                s.push_str(&format!("\n(the input accepts: {a})"));
            }
            s.push_str(&format!("\npage is at {}", page_line(v)));
            s
        }
        "tabs.hold" => format!("holding tab {} for {} minutes: it will not be frozen until then or until release", short(st(v, "tab")), v.get("minutes").and_then(Value::as_u64).unwrap_or(0)),
        "tabs.release" => format!(
            "released tab {}{}; it may be frozen after {} idle seconds",
            short(st(v, "tab")),
            if flag(v, "was_held") { "" } else { " (it was not held)" },
            v.get("idle_secs_before_freezing").and_then(Value::as_u64).unwrap_or(0)
        ),
        "status" => {
            format!(
                "TabRipple Desktop {}: {} tabs visible to agents ({} frozen), {} agent tabs, workspaces: [{}], user tabs {}{}\nsettings: {}\nsettings file: {}\nlog: {}",
                st(v, "version"),
                v.get("tabs").and_then(Value::as_u64).unwrap_or(0),
                v.get("frozen_tabs").and_then(Value::as_u64).unwrap_or(0),
                v.get("agent_tabs").and_then(Value::as_u64).unwrap_or(0),
                v.get("workspaces").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
                st(v, "user_tabs"),
                if flag(v, "egress_locked") { ", egress lock on" } else { "" },
                v.get("settings").map(|s| s.to_string()).unwrap_or_default(),
                st(v, "settings_file"),
                st(v, "log")
            )
        }
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_notices_are_printed_after_the_result() {
        let click = json!({ "tab": "ABCDEF0123456789", "url": "https://a/", "title": "A", "clicked": "link", "navigated": false, "notice": ["blocked: went to blob:x"] });
        assert!(render("page.click", &click).ends_with("\n[notice] blocked: went to blob:x"));
        let list = json!({ "tabs": [{ "id": "1234567890ABCDEF", "title": "T", "url": "https://t/", "notice": ["blocked: x"] }] });
        assert!(render("tabs.list", &list).contains("[notice] tab 12345678: blocked: x"));
        let woken = json!({ "tab": "ABCDEF0123456789", "activated": true, "woken": true, "woken_note": "this tab was asleep" });
        assert!(render("tabs.activate", &woken).ends_with("\n[notice] this tab was asleep"));
    }

    #[test]
    fn tab_lines_show_state_at_a_glance() {
        let v = json!({ "tabs": [
            { "id": "ABCDEF0123456789", "title": "Mail", "url": "https://m/", "active": true, "frozen": false, "workspace": null, "agent": false },
            { "id": "1234567890ABCDEF", "title": "Docs", "url": "https://d/", "frozen": true, "workspace": "default", "agent": true, "busy": false },
        ] });
        let t = render("tabs.list", &v);
        assert!(t.lines().next().unwrap().starts_with("ABCDEF01  \"Mail\"") && t.contains("[active]"));
        assert!(t.contains("[frozen workspace:default]"), "{t}");
    }

    #[test]
    fn snapshots_and_reads_print_their_text() {
        let s = render("page.snapshot", &json!({ "tab": "abcdef0123", "text": "- button \"Go\" [ref=e1]" }));
        assert_eq!(s, "tab abcdef01\n- button \"Go\" [ref=e1]\n");
        let r = render("page.read", &json!({ "tab": "abcdef0123", "url": "https://x/", "title": "X", "text": "hello", "from_copy": true, "links": [{ "text": "a", "href": "https://a/" }], "links_total": 3, "next_link_offset": 1 }));
        assert!(r.contains("saved copy") && r.contains("- a -> https://a/") && r.contains("[links 1-1 of 3; read on with link_offset=1]"), "{r}");
    }

    /// 잘린 것은 어디까지 보여 줬고 어디서 이어 읽는지 글에 적힌다(본문, 링크, 화면 그림, eval 결과).
    #[test]
    fn cuts_say_where_to_continue() {
        let read = render("page.read", &json!({ "tab": "abcdef0123", "url": "https://x/", "title": "X", "text": "abcde", "truncated": true, "offset": 10, "next_offset": 15, "total_chars": 99 }));
        assert!(read.contains("[text cut: characters 10-15 of 99; read on with offset=15]"), "{read}");
        let tail = render("page.read", &json!({ "tab": "abcdef0123", "text": "z", "offset": 98, "total_chars": 99 }));
        assert!(tail.contains("from character 98 to the end (99 in total)"), "{tail}");
        let filtered = render("page.read", &json!({ "tab": "abcdef0123", "text": "", "links": [], "links_total": 4, "links_unfiltered_total": 90, "links_filtered": true }));
        assert!(filtered.contains("[4 links matching the filter (of 90 links)]"), "{filtered}");
        // 링크를 달라고 하지 않았으면(link_limit=0) 범위도 이어 읽을 자리도 적지 않는다(예전: "[links 4-3 of 14; read on with link_offset=3]")
        let none = render("page.read", &json!({ "tab": "abcdef0123", "text": "", "links": [], "links_total": 14, "link_offset": 3, "link_limit": 0 }));
        assert!(none.contains("[14 links; none listed (link_limit=0)]") && !none.contains("read on with link_offset"), "{none}");
        let snap = render("web.read", &json!({ "engine": "light", "text": "t", "snapshot": "- heading \"A\"", "snapshot_truncated": true }));
        assert!(snap.contains("[snapshot cut:"), "{snap}");
        let shot = render(
            "page.screenshot",
            &json!({ "bytes": 10, "format": "jpeg", "cropped": true, "captured_css": { "x": 0, "y": 0, "width": 1000, "height": 16000 }, "page_css_size": [1000, 41000], "next_y": 16000, "scale": 0.09, "downscaled": true }),
        );
        assert!(shot.contains("y=0-16000 of the page's 41000 CSS px") && shot.contains("y=16000]") && shot.contains("downscaled to 9%") && shot.contains("unreadable"), "{shot}");
        // 화면 배율이 높은 탭(dpr 2.2)은 기기 픽셀의 45%로 줄여도 CSS px 하나가 그림 픽셀 하나다: 읽을 수 없다고 하지 않는다
        let hidpi = render("page.screenshot", &json!({ "bytes": 10, "format": "jpeg", "captured_css": { "x": 0, "y": 0, "width": 1571, "height": 844 }, "scale": 0.454, "px_per_css": 0.999, "downscaled": true }));
        assert!(hidpi.contains("downscaled to 45%") && hidpi.contains("1.00 image px per CSS px") && !hidpi.contains("unreadable"), "{hidpi}");
        let small = render("page.screenshot", &json!({ "bytes": 10, "format": "jpeg", "scale": 0.2, "px_per_css": 0.44, "downscaled": true }));
        assert!(small.contains("0.44 image px per CSS px") && small.contains("unreadable"), "{small}");
        // web_read도 이어 읽을 자리와 본문 영역의 시작을 알린다
        let web = render("web.read", &json!({ "engine": "light", "url": "https://w/", "title": "W", "text": "Main page Random", "truncated": true, "offset": 0, "next_offset": 16, "total_chars": 5000, "main_offset": 640 }));
        assert!(web.contains("[text cut: characters 0-16 of 5000; read on with offset=16]") && web.contains("main content starts at character 640; skip the site navigation with offset=640]"), "{web}");
        let inside = render("web.read", &json!({ "engine": "light", "text": "HTTP", "truncated": false, "offset": 640, "total_chars": 644, "main_offset": 640 }));
        assert!(inside.contains("[text from character 640 to the end (644 in total)]") && !inside.contains("main content starts"), "{inside}");
        let eval = render("page.eval", &json!({ "value": "[1,2", "partial": true, "truncated": true, "offset": 0, "next_offset": 4, "total_chars": 10 }));
        assert!(eval.contains("[result cut: characters 0-4 of 10 (JSON text); read on with offset=4 and no expression]"), "{eval}");
    }

    #[test]
    fn dialogs_and_uploads_read_clearly() {
        let list = json!({ "tabs": [{ "id": "ABCDEF0123456789", "title": "T", "url": "https://t/", "dialog": { "type": "confirm", "message": "Sure?" }, "current": true }] });
        let t = render("tabs.list", &list);
        assert!(t.contains("BLOCKED by confirm dialog \"Sure?\"") && t.contains("current"), "{t}");
        let d = render("page.dialog", &json!({ "tab": "abcdef0123", "pending": true, "dialogs": [{ "type": "prompt", "message": "Name?", "default_prompt": "Ada" }] }));
        assert!(d.contains("prompt dialog open: \"Name?\", default text \"Ada\"") && d.contains("dialog accept"), "{d}");
        assert_eq!(render("page.dialog", &json!({ "tab": "x", "pending": false, "dialogs": [] })), "no JavaScript dialog is open on this tab");
        let done = render("page.dialog", &json!({ "tab": "x", "handled": "accept", "type": "prompt", "message": "Name?", "answer": "Bob" }));
        assert_eq!(done, "accepted the prompt dialog \"Name?\" with the answer \"Bob\"");
        let up = render("page.upload", &json!({ "tab": "x", "via": "chooser", "uploaded": [{ "name": "a.txt", "bytes": 3 }], "page_sees": [{ "name": "a.txt" }], "attached": true, "url": "https://u/", "title": "U" }));
        assert!(up.contains("via the page's file chooser: a.txt (3 bytes)") && up.contains("file list now shows: a.txt"), "{up}");
    }
}
