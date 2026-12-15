//! 도구 표: 이름, 설명, 매개변수. CLI 인자 해석과 MCP 도구 스키마가 모두 이 표에서 나온다.
//! 이름은 짧게 두었다(Claude Code에서는 `mcp__tabripple__<이름>`으로 보인다).
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ty {
    Str,
    Int,
    Bool,
    /// 글 목록(JSON 배열). 명령줄에서는 같은 옵션을 되풀이하거나 위치 인자를 여럿 준다.
    StrList,
}

#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub ty: Ty,
    pub desc: &'static str,
    pub required: bool,
    pub choices: &'static [&'static str],
}

#[derive(Debug)]
pub struct Tool {
    /// MCP 도구 이름. CLI에서는 `_`를 띄어쓰기로 읽는다(`workspace_create` → `tabripple workspace create`).
    pub name: &'static str,
    /// 소켓의 JSON-RPC 메서드.
    pub rpc: &'static str,
    pub description: &'static str,
    pub params: &'static [Param],
    /// 위치 인자로 받는 매개변수 이름(순서대로).
    pub positional: &'static [&'static str],
}

const fn p(name: &'static str, ty: Ty, required: bool, desc: &'static str) -> Param {
    Param { name, ty, desc, required, choices: &[] }
}

const fn pc(name: &'static str, ty: Ty, required: bool, desc: &'static str, choices: &'static [&'static str]) -> Param {
    Param { name, ty, desc, required, choices }
}

const TAB: Param = p(
    "tab",
    Ty::Str,
    false,
    "Tab id from `tabs` (a unique prefix is enough). Defaults to the tab this client session used last (each session and each workspace has its own current tab; other sessions' tabs are never picked implicitly).",
);
/// `tab`이 있는 모든 도구가 받는 `workspace`(표에 따로 적지 않는다, `Tool::param`).
static TAB_WORKSPACE: Param = p("workspace", Ty::Str, false, "When tab is not given: use this session's current tab in that agent workspace instead of the workspace it used last.");
const REF: Param = p("ref", Ty::Str, false, "Element ref from the latest `snapshot`, e.g. e12.");
const SELECTOR: Param = p("selector", Ty::Str, false, "CSS selector in the top document, as an alternative to ref.");
const TIMEOUT: Param = p("timeout_ms", Ty::Int, false, "Give up after this many milliseconds.");
/// 보이는 페이지 동작의 말풍선 글(`ui::Activity::label`).
const LABEL: Param = p(
    "label",
    Ty::Str,
    false,
    "Short description of this step for the user, in the user's language (e.g. \"검색창에 입력하는 중\"). The user watching the workspace sees it next to your cursor. Default: a generic label for the action.",
);
/// 작업공간이 쓸 사용자의 크롬 프로필(`profiles`, `open`·`workspace_create`).
const PROFILE: Param = p(
    "profile",
    Ty::Str,
    false,
    "One of the user's existing browser profiles for the workspace, by its exact display name (e.g. \"회사\") or folder name (e.g. \"Profile 1\"); list them with `profiles`. The user creates and manages profiles with the profile button in the browser toolbar; this never creates one, and an unknown name is refused with the available names. The workspace then uses that profile's own logins, cookies, site storage, saved passwords and permissions, kept on disk across app restarts: log in once (handoff to the user if needed) and the next run is already logged in. Only when the workspace is first opened; a workspace keeps its profile until workspace_close. The user's default profile means no profile. Default: no profile (the user's default profile, or a temporary isolated one with isolate_workspaces).",
);
/// 작업공간을 가리키는 `workspace`(조종권 도구).
const CONTROL_WORKSPACE: Param = p("workspace", Ty::Str, false, "Agent workspace name. Default: the workspace this client session used last, else default.");

pub static TOOLS: &[Tool] = &[
    Tool { name: "status", rpc: "status", description: "Show the app status: tab counts, workspaces, settings, log path.", params: &[], positional: &[] },
    Tool {
        name: "tabs",
        rpc: "tabs.list",
        description: "List the tabs you may see with id, url, title, active, frozen (saved copy, no memory), loading, agent/workspace ownership and busy state. `current` marks the tab this client session uses when you give no tab; `dialog` shows an open JavaScript dialog (type, message) that blocks the tab until you answer it with `dialog`; `held_secs` shows an active `hold`. The user's own tabs are listed too (you may operate them unless the user turned off control_user_tabs); incognito tabs never appear, and the user can hide more in agent.json (read_user_tabs, sensitive_sites, hide_sensitive_sites). Frozen tabs can be read without waking them.",
        params: &[p("workspace", Ty::Str, false, "Only tabs of this agent workspace.")],
        positional: &[],
    },
    Tool {
        name: "open",
        rpc: "tabs.open",
        description: "Open a URL in a new tab and wait for it to load. By default it opens in the agent workspace `default`: a separate browser window that uses the user's browser profile and logins. If the user turned on isolate_workspaces, the window has its own isolated profile with only the cookies of sites listed in login_sites. http(s), file:// and browser pages work by default (allow_local_urls in agent.json); the TabRipple settings page never does. URLs of other apps (zoommtg:, slack:, tel:) are handed to the browser's own external-protocol handling, which asks the user to confirm; the page stays as it was.",
        params: &[
            p("url", Ty::Str, true, "Absolute URL, e.g. https://example.com."),
            p("workspace", Ty::Str, false, "Agent workspace name (created on first use). Default: default."),
            PROFILE,
            p("user_window", Ty::Bool, false, "Open in the user's own window and profile instead of an agent workspace. Refused when the user turned on isolate_workspaces."),
            p("foreground", Ty::Bool, false, "Show the new tab to the user: bring it (and its window) to the front. Only for user_window=true. Workspace windows are hidden and only the user can show them (hover or click the indicator at the top right of the browser window), so this is ignored for them. Default false."),
            TIMEOUT,
            LABEL,
        ],
        positional: &["url"],
    },
    Tool {
        name: "activate",
        rpc: "tabs.activate",
        description: "Select a tab in its window. A tab in an agent workspace is only selected inside its hidden window: nothing is shown, raised or activated. A tab in the user's own window is brought to the front and the app is activated (only for showing something to the user).",
        params: &[p("tab", Ty::Str, true, "Tab id.")],
        positional: &["tab"],
    },
    Tool {
        name: "hold",
        rpc: "tabs.hold",
        description: "Keep a tab from being frozen for a while (default 30 minutes, renewed by using the tab), e.g. while you think or wait for the user. Every tool call already keeps its tab alive for the whole call and for busy_secs after it (5 minutes by default); use hold when you need longer. Undo it with `release`.",
        params: &[TAB, p("minutes", Ty::Int, false, "How long to hold the tab, 1-1440 (default 30).")],
        positional: &[],
    },
    Tool {
        name: "release",
        rpc: "tabs.release",
        description: "End a `hold`: the tab may be frozen again once its normal idle time (busy_secs) has passed.",
        params: &[TAB],
        positional: &[],
    },
    Tool {
        name: "close",
        rpc: "tabs.close",
        description: "Close a tab. The user's own tabs can be closed too unless the user turned off control_user_tabs (incognito and hidden sites are never shown, so never closed).",
        params: &[p("tab", Ty::Str, true, "Tab id.")],
        positional: &["tab"],
    },
    Tool {
        name: "workspace_create",
        rpc: "workspace.create",
        description: "Create (or reuse) an agent workspace: a separate browser window for your tabs. Returns its first blank tab. The window is hidden: it never appears on screen by itself and never takes the user's focus. The user can look at it from the indicator at the top right of their browser window.",
        params: &[
            p("name", Ty::Str, false, "Workspace name (letters, digits, - _ .). Default: default."),
            PROFILE,
            p("foreground", Ty::Bool, false, "Ignored: workspace windows are hidden and only the user can show them."),
        ],
        positional: &["name"],
    },
    Tool { name: "workspace_list", rpc: "workspace.list", description: "List agent workspaces, their tabs and the browser profile each uses.", params: &[], positional: &[] },
    Tool {
        name: "workspace_close",
        rpc: "workspace.close",
        description: "Close an agent workspace: closes its window and all its tabs. A browser profile it used is the user's and stays as it is, with its logins. Refused with user_in_control while the user has control of it (stopped after Stop).",
        params: &[p("name", Ty::Str, false, "Workspace name. Default: default.")],
        positional: &["name"],
    },
    Tool {
        name: "profiles",
        rpc: "profile.list",
        description: "List the user's browser profiles (to pass as `profile` on open and workspace_create): display name, folder name, whether it is the user's default profile, and which workspaces use it. The user creates, renames and deletes profiles in the browser; agents cannot.",
        params: &[],
        positional: &[],
    },
    Tool {
        name: "web_read",
        rpc: "web.read",
        description: "Read a web page's text, links and (optionally) a compact snapshot WITHOUT opening a browser tab, using the light engine (a sandboxed helper process; scripts run, about 20-50 MB, no window). Prefer it for plain reading and research. Same URL policy as `open`. The result says `engine: light`. It cannot click or type; for logins that need interaction, for pages that need a real browser (JS-heavy apps, canvas, bot walls) or when the result has `needs_tab`, use `open` instead. If the light engine fails it says so and suggests `open`; with fallback=true it reads the page in an agent workspace tab instead (`engine: chromium-tab`). Sends the user's browser cookies for that URL (only those cookies) unless the user turned on isolate_workspaces; then only URLs on sites listed in login_sites get their cookies. Without `workspace` it always reads with the logins of the user's default profile, even when the `default` workspace uses another browser profile. With `workspace` naming a workspace that uses a browser profile (`profile`), it sends that profile's cookies for the URL instead of the user's (taken from an open tab of that workspace; none if it has no open tab), and the fallback tab opens in that profile. If the workspace is closed or reopened with other logins while web_read runs, it fails instead of reading with them. Pass cookies=false to read anonymously.",
        params: &[
            p("url", Ty::Str, true, "Absolute http(s) URL."),
            p("max_chars", Ty::Int, false, "Text size limit in characters (default 20000)."),
            p(
                "offset",
                Ty::Int,
                false,
                "Start the text at this character: continue a cut reply with its next_offset, or skip the site navigation with main_offset (where the page's <main> content starts). Each call reads the page again.",
            ),
            p("snapshot", Ty::Bool, false, "Also return a compact outline of headings, links, buttons and fields (no refs: the light engine is read-only)."),
            p("link_limit", Ty::Int, false, "How many links to return (default 150, at most 2000; 0 for none, links_total still counts them)."),
            p("link_offset", Ty::Int, false, "Skip this many links (the next_link_offset of the previous result). Each call reads the page again."),
            p("link_filter", Ty::Str, false, "Only links whose text or URL contains this string (case-insensitive); links_total then counts the matches."),
            p("cookies", Ty::Bool, false, "Send the browser cookies for this URL (default true; with isolate_workspaces only for login_sites URLs). Nothing is kept."),
            p(
                "fallback",
                Ty::Bool,
                false,
                "If the light engine fails or the page is an empty JS shell, read it in an agent workspace tab instead of just reporting it. The tab gets what is left of timeout_ms; if the page is still loading then, the call fails with timeout and names the tab. If a JavaScript dialog blocks the page, it fails with blocked and names the tab (answer it with dialog).",
            ),
            p(
                "workspace",
                Ty::Str,
                false,
                "Workspace whose logins to read with and where the fallback tab opens. If it uses a browser profile (`profile`), that profile's cookies are sent instead of the user's. Without it: the logins of the user's default profile, and the fallback tab opens in `default`; if `default` uses another browser profile, the fallback is refused (invalid) rather than opened with that profile's logins.",
            ),
            p(
                "timeout_ms",
                Ty::Int,
                false,
                "Deadline for the whole call in milliseconds (default 20000, 1000-60000), counted from its start: the light engine and a fallback tab's opening, loading and reading all share it.",
            ),
        ],
        positional: &["url"],
    },
    Tool {
        name: "snapshot",
        rpc: "page.snapshot",
        description: "Compact accessibility snapshot of the page, including visible iframes (the same site rules as read: frames_withheld counts iframes they leave out, frames_unread iframes that did not answer in time): roles, names, values, link targets, and a stable [ref=eN] on every actionable element. Use refs with click/type/select/scroll/press. Refs stay the same for the same element across snapshots and go stale when the page navigates. A tab that is frozen is woken up first (use `read` to avoid that).",
        params: &[
            TAB,
            p("root", Ty::Str, false, "Snapshot only the subtree under this ref."),
            p("interactive", Ty::Bool, false, "Only controls and headings (much smaller)."),
            p("max_chars", Ty::Int, false, "Output size limit in characters (default 20000)."),
        ],
        positional: &[],
    },
    Tool {
        name: "click",
        rpc: "page.click",
        description: "Click an element (real mouse events at its center, scrolled into view). Fails if another element covers it. Reports whether the page navigated (including same-page URL changes such as pushState or #fragment) and, in opened_tabs, the ids of any new tabs the click opened (target=_blank, window.open): pass one as tab to continue there.",
        params: &[TAB, REF, SELECTOR, p("double", Ty::Bool, false, "Double click."), p("force", Ty::Bool, false, "Click even if the element looks covered."), LABEL],
        positional: &["ref"],
    },
    Tool {
        name: "type",
        rpc: "page.type",
        description: "Type text into a text field (replaces its content unless append). Optionally press Enter afterwards (submit). Returns the field's value afterwards (hidden for password fields; after submit it is the value after Enter, with submitted_value the value Enter was pressed with, and submitted_value_chars/submitted_value_truncated); the first 200 characters, with value_chars and value_truncated when longer; value_matches=false when the field changed the text; consumed_by_page=true when the page took the text and cleared the field (a scanner or chat box): do not type it again; submit_skipped=true when the field never held the text and the page only reacted elsewhere, so Enter was not pressed: check the page first. Fails, without pressing Enter, when the field drops the text (e.g. letters in a number field).",
        params: &[TAB, REF, SELECTOR, p("text", Ty::Str, true, "Text to type; an empty string clears the field."), p("submit", Ty::Bool, false, "Press Enter after typing."), p("append", Ty::Bool, false, "Keep the existing content and type at the end."), LABEL],
        positional: &["ref", "text"],
    },
    Tool {
        name: "press",
        rpc: "page.press",
        description: "Press a key or chord, e.g. Enter, Tab, Escape, ArrowDown, Control+a, Shift+Tab. Optionally focus an element first (fails if it cannot take focus, e.g. a disabled field).",
        params: &[TAB, p("key", Ty::Str, true, "Key name or chord joined with +."), REF, SELECTOR, LABEL],
        positional: &["key"],
    },
    Tool {
        name: "select",
        rpc: "page.select",
        description: "Choose an option in a <select> element by value, visible label, or index.",
        params: &[TAB, REF, SELECTOR, p("value", Ty::Str, true, "Option value, visible label, or index (with by=index)."), pc("by", Ty::Str, false, "How to match value. Default auto (value, then label).", &["auto", "value", "label", "index"]), LABEL],
        positional: &["ref", "value"],
    },
    Tool {
        name: "scroll",
        rpc: "page.scroll",
        description: "Scroll the page (up/down by a screenful or amount, or to top/bottom), or scroll an element into view. Returns the scroll position.",
        params: &[TAB, pc("direction", Ty::Str, false, "Default down.", &["down", "up", "top", "bottom"]), p("amount", Ty::Int, false, "Pixels for up/down (default 80% of the viewport)."), REF, SELECTOR, LABEL],
        positional: &["direction"],
    },
    Tool {
        name: "wait",
        rpc: "page.wait",
        description: "Wait for a condition instead of sleeping: text appears, a selector is visible, the URL contains a string, the page finishes loading, or a new navigation completes.",
        params: &[
            TAB,
            pc("for", Ty::Str, true, "What to wait for.", &["text", "selector", "url", "load", "navigation"]),
            p("value", Ty::Str, false, "The text, selector, or URL fragment (not needed for load/navigation)."),
            pc("state", Ty::Str, false, "For selector: visible (default) or attached.", &["visible", "attached"]),
            p("timeout_ms", Ty::Int, false, "Default 10000, max 120000."),
        ],
        positional: &["for", "value"],
    },
    Tool {
        name: "goto",
        rpc: "page.goto",
        description: "Navigate the tab to a URL and wait for it to load. http(s), file:// and browser pages work by default (allow_local_urls in agent.json); the TabRipple settings page never does. URLs of other apps (zoommtg:, slack:, tel:) are handed to the browser's own external-protocol handling, which asks the user to confirm; the page stays as it was.",
        params: &[TAB, p("url", Ty::Str, true, "Absolute URL."), TIMEOUT, LABEL],
        positional: &["url"],
    },
    Tool { name: "back", rpc: "page.back", description: "Go back one page in the tab's history (pushState and #fragment entries count). Fails when there is no earlier page (a new tab's first page). Reports navigated.", params: &[TAB], positional: &[] },
    Tool {
        name: "read",
        rpc: "page.read",
        description: "Readable text and links of the page. For a frozen tab it reads the saved copy without waking the tab (cheap). Use snapshot when you need to act on elements. Nothing is cut silently: when the text is longer than max_chars the result says `truncated` with the true total_chars and a next_offset to continue from (pass it as offset); links come link_limit at a time (default 150) with links_total and next_link_offset, and link_filter keeps only links whose text or URL contains a string. `source_truncated` means the page was longer than even the reader's own limit (6 MB of text, 30000 links). Text of visible iframes and frames follows the page's own text, each after a `[frame N: \"title\" url]` line (`frames` lists them; links are the top page's only); frames are read only as far as the requested text needs (`frames_pending`: continue with offset), `frames_unread` counts frames that did not answer in time, `frames_withheld` frames the site rules leave out; `frames_shifted` means an iframe returned by the previous read of this page is missing now, so offsets may not line up. A PDF tab comes back with pdf=true and a note: the browser's PDF viewer does not expose the text.",
        params: &[
            TAB,
            p("max_chars", Ty::Int, false, "Text size limit in characters per call (default 20000)."),
            p("offset", Ty::Int, false, "Start the text at this character (the next_offset of the previous result)."),
            p("link_limit", Ty::Int, false, "How many links to return (default 150, at most 2000)."),
            p("link_offset", Ty::Int, false, "Skip this many links (the next_link_offset of the previous result)."),
            p("link_filter", Ty::Str, false, "Only links whose text or URL contains this string (case-insensitive); links_total then counts the matches."),
        ],
        positional: &[],
    },
    Tool {
        name: "screenshot",
        rpc: "page.screenshot",
        description: "Screenshot of the viewport (or the whole page with full, or a band of it with y and height), returned as an image (not saved on disk); the size is bounded (long side at most max_px, default 1568). One image covers at most 16000 CSS px of height: a taller page comes back with `cropped`, captured_css and next_y (the y to continue from), so you can capture a long page band by band; `downscaled`/scale tell you when the image was shrunk (scale is relative to device pixels); px_per_css is image pixels per CSS px (text becomes unreadable below about 0.5: use bands). It works on a tab that is hidden behind another tab of its window without bringing it forward; if Chromium draws no frames for such a tab the call fails and says so unless you pass foreground. An image that is too large to return fails instead of being left out.",
        params: &[
            TAB,
            p("full", Ty::Bool, false, "Whole page (up to 16000 CSS px tall) instead of the viewport."),
            p("y", Ty::Int, false, "Capture a band of the page starting at this y (CSS px from the top of the page)."),
            p("height", Ty::Int, false, "Height of the band in CSS px (default and maximum 16000)."),
            p("max_px", Ty::Int, false, "Longest side in pixels (200-4000)."),
            pc("format", Ty::Str, false, "jpeg (default) or png.", &["jpeg", "png"]),
            p("foreground", Ty::Bool, false, "Allow bringing a hidden tab behind another tab of the user's own window to the front when it cannot be captured otherwise. Never applies to workspace tabs (their windows are hidden and stay hidden). Default false."),
        ],
        positional: &[],
    },
    Tool {
        name: "eval",
        rpc: "page.eval",
        description: "Run a JavaScript expression in the page and return its value. On by default; the user can turn it off with allow_eval in agent.json. The result is NOT masked: anything page JavaScript can see (tokens, cookies, form values, storage) can come back in it, so do not return or log secrets you do not need. A result longer than max_chars (default 20000) is not cut silently: it comes back as the first slice of its JSON text with `truncated`, total_chars and next_offset; read the rest with offset (and no expression: the expression is not run again, the tab's last result is read on).",
        params: &[
            TAB,
            p("expression", Ty::Str, false, "JavaScript expression. Leave it out with offset to continue reading the previous result."),
            p("max_chars", Ty::Int, false, "Result size limit in characters per call (default 20000)."),
            p("offset", Ty::Int, false, "Continue the previous result of this tab from this character (the next_offset of the previous call)."),
        ],
        positional: &["expression"],
    },
    Tool {
        name: "dialog",
        rpc: "page.dialog",
        description: "JavaScript dialogs (alert, confirm, prompt, beforeunload). While one is open the page is frozen and every other tool on that tab fails with kind `blocked` naming the dialog. `list` shows it (type, message, default prompt text); `accept` presses OK (for a prompt, text is the answer, default the page's own default text) and `dismiss` presses Cancel. They are never answered automatically: you decide. For beforeunload, accept leaves the page and dismiss stays.",
        params: &[
            TAB,
            pc("action", Ty::Str, false, "list (default), accept or dismiss.", &["list", "accept", "dismiss"]),
            p("text", Ty::Str, false, "Answer for a prompt dialog (with action=accept)."),
        ],
        positional: &["action", "text"],
    },
    Tool {
        name: "upload",
        rpc: "page.upload",
        description: "Attach local files to a file input. Give the ref/selector of an <input type=file> (hidden ones work), or of the button or label that opens the page's file chooser: it is clicked and the chooser (which never appears on screen) is answered with your files. Paths must be absolute (the command line makes them absolute from its folder), regular files that exist, and outside TabRipple's data folder; the result lists what was attached and re-reads the page's own file list (`attached`). Uploading sends the file contents to the page, like submitting a form.",
        params: &[
            TAB,
            REF,
            SELECTOR,
            p("paths", Ty::StrList, true, "Absolute paths of the files to attach (one or more)."),
            p("force", Ty::Bool, false, "Click the opener even if it looks covered (chooser buttons only)."),
            LABEL,
        ],
        positional: &["ref", "paths"],
    },
    Tool {
        name: "handoff",
        rpc: crate::control::HANDOFF,
        description: "Hand control of a workspace to the user for a step you cannot or must not do yourself: a login without credentials the user gave you, a CAPTCHA or other human check, 2FA, a payment confirmation, or any other manual step. `message` is shown to the user as is in the control bar over the workspace (short, in the user's language, e.g. \"로그인이 필요합니다. 로그인한 뒤 돌려주세요.\"). Returns at once. Then tell the user what to do and call `wait_control`. While the user has control every page or tab command on that workspace fails with `user_in_control`.",
        params: &[CONTROL_WORKSPACE, p("message", Ty::Str, true, "What the user should do, shown verbatim (short).")],
        positional: &["message"],
    },
    Tool {
        name: "wait_control",
        rpc: crate::control::WAIT_CONTROL,
        description: "Wait until the user returns control of a workspace (after `handoff`, after the user took over, or after a permission prompt). Does not count as a running command and keeps the workspace's tabs from freezing while it waits. Returns the workspace's current tab, URL and title: the user may have navigated, signed in or changed the page, so take a new `snapshot` before acting. Fails with `stopped` if the user stopped the task (end it and report), or `timeout` (control stays with the user; ask the user, or call it again).",
        params: &[CONTROL_WORKSPACE, p("timeout_secs", Ty::Int, false, "How long to wait, in seconds (default 600, at most 1800).")],
        positional: &[],
    },
];

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

fn ty_name(t: Ty) -> &'static str {
    match t {
        Ty::Str => "string",
        Ty::Int => "integer",
        Ty::Bool => "boolean",
        Ty::StrList => "array",
    }
}

impl Tool {
    /// 표에 적은 매개변수에 더해, `tab`이 있는 도구는 모두 `workspace`(그 작업공간에서 이 세션이 쓰던 탭)도 받는다.
    pub fn all_params(&self) -> impl Iterator<Item = &Param> {
        let extra = (self.params.iter().any(|p| p.name == "tab") && self.params.iter().all(|p| p.name != "workspace")).then_some(&TAB_WORKSPACE);
        self.params.iter().chain(extra)
    }

    pub fn input_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in self.all_params() {
            let mut o = json!({ "type": ty_name(p.ty), "description": p.desc });
            if p.ty == Ty::StrList {
                // 목록이나 글 하나(`check_types`가 받는 형식 그대로 알린다)
                o = json!({ "anyOf": [{ "type": "array", "items": { "type": "string" }, "minItems": 1 }, { "type": "string" }], "description": p.desc });
            }
            if !p.choices.is_empty() {
                o["enum"] = json!(p.choices);
            }
            props.insert(p.name.to_string(), o);
            if p.required {
                required.push(p.name);
            }
        }
        json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
    }

    pub fn param(&self, name: &str) -> Option<&Param> {
        self.all_params().find(|p| p.name == name)
    }
}

/// 파일 경로를 받는 도구(`upload`)의 상대 경로를 지금 폴더 기준 절대 경로로 바꾼다(명령줄과 MCP 서버가 부른다: 앱은 이 폴더를 모른다).
pub fn absolutize_paths(tool: &Tool, args: &mut Value) {
    if tool.name != "upload" {
        return;
    }
    let Some(list) = args.get_mut("paths") else { return };
    let fix = |v: &mut Value| {
        if let Some(s) = v.as_str().filter(|s| !s.starts_with('/')) {
            if let Ok(abs) = std::path::absolute(s) {
                *v = Value::String(abs.to_string_lossy().to_string());
            }
        }
    };
    match list {
        Value::Array(a) => a.iter_mut().for_each(fix),
        other => fix(other),
    }
}

/// 인자들의 값이 알린 스키마의 형식(`input_schema`)과 맞는지 본다. 표에 없는 이름은 여기서 보지 않는다(MCP는 따로 거절한다).
/// 형식이 틀린 값을 조용히 버리면 기본값으로 실행돼, `"max_chars":"16"`을 준 호출이 2만 글자를 받고도 성공으로 보였다.
/// null은 값을 주지 않은 것으로 본다.
pub fn check_types(tool: &Tool, args: &Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else { return Ok(()) };
    for (k, v) in obj {
        let Some(p) = tool.param(k) else { continue };
        if v.is_null() {
            continue;
        }
        let ok = match p.ty {
            Ty::Str => v.is_string(),
            Ty::Int => v.is_u64(),
            Ty::Bool => v.is_boolean(),
            // 목록 자리에 글 하나도 받는다(`"paths":"/a.txt"`): 백엔드는 처음부터 글 하나를 파일 하나로 받았고(`pick_files`) 경로 바꾸기도 그렇다
            // (`absolutize_paths`). 스키마는 목록만 알리지만, 그 형식으로 부르던 호출을 형식 검사가 새로 막지 않는다
            Ty::StrList => v.is_string() || v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
        };
        if !ok {
            let want = match p.ty {
                Ty::Str => "a string",
                Ty::Int => "a whole number (JSON integer, 0 or more)",
                Ty::Bool => "true or false (JSON boolean)",
                Ty::StrList => "an array of strings",
            };
            let got = match v {
                Value::String(s) => format!("the string {s:?}"),
                Value::Number(n) => format!("the number {n}"),
                Value::Bool(b) => format!("{b}"),
                Value::Array(_) => "an array".into(),
                _ => "an object".into(),
            };
            return Err(format!("{}: {k} must be {want}, not {got}", tool.name));
        }
        if !p.choices.is_empty() && !v.as_str().is_some_and(|s| p.choices.contains(&s)) {
            return Err(format!("{}: {k} must be one of {}, not {v}", tool.name, p.choices.join(", ")));
        }
    }
    Ok(())
}

/// rpc 메서드의 도구(같은 메서드를 쓰는 도구가 여럿이면 첫 것). 소켓으로 온 요청의 인자 형식을 볼 때 쓴다.
pub fn by_rpc(rpc: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.rpc == rpc)
}

/// MCP `tools/list`의 `tools` 배열. `eval`은 설정에서 꺼져 있어도 목록에는 둔다(호출하면 왜 막혔는지 알려 준다).
pub fn mcp_tools() -> Value {
    Value::Array(TOOLS.iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema() })).collect())
}

/// 값을 매개변수 형식에 맞춰 JSON으로 바꾼다.
pub fn coerce(p: &Param, raw: &str) -> Result<Value, String> {
    match p.ty {
        Ty::Str => Ok(Value::String(raw.to_string())),
        // 목록은 한 항목짜리 배열로 만들고, 되풀이된 옵션은 부르는 쪽(`cli`)이 이어 붙인다
        Ty::StrList => Ok(json!([raw])),
        Ty::Int => raw.parse::<u64>().map(|n| json!(n)).map_err(|_| format!("--{} expects a whole number, got {raw:?}", p.name)),
        Ty::Bool => match raw {
            "true" | "1" | "yes" => Ok(json!(true)),
            "false" | "0" | "no" => Ok(json!(false)),
            _ => Err(format!("--{} expects true or false, got {raw:?}", p.name)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_valid_mcp_names_and_schemas_are_objects() {
        let mut seen = std::collections::HashSet::new();
        for t in TOOLS {
            assert!(seen.insert(t.name), "duplicate {}", t.name);
            assert!(t.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && t.name.len() <= 64);
            let s = t.input_schema();
            assert_eq!(s["type"], "object");
            for r in s["required"].as_array().unwrap() {
                assert!(s["properties"].get(r.as_str().unwrap()).is_some());
            }
            for pos in t.positional {
                assert!(t.param(pos).is_some(), "{}: positional {pos} is not a param", t.name);
            }
            assert!(t.rpc == "status" || t.rpc.starts_with("tabs.") || t.rpc.starts_with("workspace.") || t.rpc.starts_with("page.") || t.rpc.starts_with("web.") || t.rpc.starts_with("profile."));
        }
        assert!(find("snapshot").is_some() && find("nope").is_none());
    }

    #[test]
    fn every_tab_tool_takes_a_workspace_and_lists_have_array_schemas() {
        for t in TOOLS.iter().filter(|t| t.params.iter().any(|p| p.name == "tab")) {
            let schema = t.input_schema();
            assert_eq!(schema["properties"]["workspace"]["type"], "string", "{}", t.name);
            assert!(t.param("workspace").is_some());
        }
        // 이미 자기 `workspace`가 있는 도구는 그대로, `tab`이 없는 도구에는 붙지 않는다
        assert!(find("open").unwrap().param("workspace").unwrap().desc.contains("Agent workspace name"));
        assert!(find("tabs").unwrap().input_schema()["properties"].get("tab").is_none());
        let up = find("upload").unwrap().input_schema();
        // 목록이나 글 하나(검사가 받는 형식과 같게 알린다)
        assert_eq!(up["properties"]["paths"]["anyOf"][0]["type"], "array");
        assert_eq!(up["properties"]["paths"]["anyOf"][0]["items"]["type"], "string");
        assert_eq!(up["properties"]["paths"]["anyOf"][1]["type"], "string");
        assert!(up["properties"]["paths"]["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(up["required"].as_array().unwrap().contains(&json!("paths")));
        for name in ["dialog", "upload", "hold", "release"] {
            assert!(find(name).is_some(), "{name}");
        }
        assert!(find("eval").unwrap().input_schema()["required"].as_array().unwrap().is_empty(), "eval continues a result without an expression");
        // 상대 경로는 절대 경로가 된다(upload만)
        let mut args = json!({ "paths": ["a.txt", "/abs/b.txt"] });
        absolutize_paths(find("upload").unwrap(), &mut args);
        assert!(args["paths"][0].as_str().unwrap().starts_with('/') && args["paths"][0].as_str().unwrap().ends_with("/a.txt") && args["paths"][1] == "/abs/b.txt");
        let mut other = json!({ "paths": ["a.txt"] });
        absolutize_paths(find("type").unwrap(), &mut other);
        assert_eq!(other["paths"][0], "a.txt");
    }

    #[test]
    fn visible_page_actions_take_a_label_and_the_control_tools_exist() {
        for name in ["click", "type", "press", "select", "scroll", "goto", "open", "upload"] {
            let s = find(name).unwrap().input_schema();
            assert_eq!(s["properties"]["label"]["type"], "string", "{name}");
            assert!(!s["required"].as_array().unwrap().contains(&json!("label")));
        }
        let handoff = find("handoff").unwrap().input_schema();
        assert_eq!(handoff["required"], json!(["message"]));
        assert_eq!(handoff["properties"]["workspace"]["type"], "string");
        let wait = find("wait_control").unwrap();
        assert_eq!(wait.rpc, crate::control::WAIT_CONTROL);
        assert_eq!(wait.input_schema()["properties"]["timeout_secs"]["type"], "integer");
        // 명령줄: `wait control`은 페이지 기다리기(`wait`)가 아니라 조종권 기다리기다
        let args: Vec<String> = ["wait", "control", "--timeout-secs", "60"].iter().map(|s| s.to_string()).collect();
        match crate::cli::parse(&args).unwrap().1 {
            crate::cli::Command::Tool { tool, params } => assert_eq!((tool.name, params["timeout_secs"].as_u64()), ("wait_control", Some(60))),
            other => panic!("{other:?}"),
        }
        let args: Vec<String> = ["wait", "text", "Done"].iter().map(|s| s.to_string()).collect();
        match crate::cli::parse(&args).unwrap().1 {
            crate::cli::Command::Tool { tool, .. } => assert_eq!(tool.name, "wait"),
            other => panic!("{other:?}"),
        }
        let args: Vec<String> = ["handoff", "로그인해 주세요", "--workspace", "w"].iter().map(|s| s.to_string()).collect();
        match crate::cli::parse(&args).unwrap().1 {
            crate::cli::Command::Tool { tool, params } => assert_eq!((tool.name, params["message"].as_str()), ("handoff", Some("로그인해 주세요"))),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn coercion_follows_the_declared_type() {
        let tool = find("wait").unwrap();
        assert_eq!(coerce(tool.param("timeout_ms").unwrap(), "250").unwrap(), json!(250));
        assert!(coerce(tool.param("timeout_ms").unwrap(), "-1").is_err());
        let shot = find("screenshot").unwrap();
        assert_eq!(coerce(shot.param("full").unwrap(), "true").unwrap(), json!(true));
        assert!(coerce(shot.param("full").unwrap(), "maybe").is_err());
    }
}
