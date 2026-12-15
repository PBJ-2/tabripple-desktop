//! `tabripple` 명령줄: 도구 표(`tools`)에서 하위 명령과 인자를 읽어 소켓으로 보낸다.
//!
//! ```text
//! tabripple open https://example.com --workspace research
//! tabripple snapshot
//! tabripple type e5 "hello" --submit
//! tabripple mcp                    # MCP 표준 입출력 서버
//! ```
use crate::client::{self, Client};
use crate::error::Kind;
use crate::tools::{self, Tool, Ty};
use serde_json::{Map, Value};
use std::path::PathBuf;

#[derive(Debug, Default)]
pub struct Global {
    pub socket: Option<PathBuf>,
    pub json: bool,
    /// `screenshot`의 그림을 저장할 파일(서버는 그림을 디스크에 남기지 않는다).
    pub out: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Command {
    Tool { tool: &'static Tool, params: Value },
    Mcp,
    McpLegacy,
    Tools,
    ToolsLegacy,
    Run { source: Option<String>, session: Option<String> },
    Help,
    /// 허락한 클라이언트 목록(`tabripple clients`).
    Clients,
    /// 허락 취소(`tabripple clients revoke <id|all>`).
    Revoke(String),
    /// 작업공간별 활동 요약(`tabripple activity [workspace]`).
    Activity(Option<String>),
}

impl Global {
    pub fn socket_path(&self) -> PathBuf {
        self.socket.clone().unwrap_or_else(client::default_socket)
    }

    /// 앱의 에이전트 데이터 폴더(소켓이 있는 폴더: 허락 목록과 기록이 여기 있다).
    pub fn agent_dir(&self) -> PathBuf {
        self.socket_path().parent().map(PathBuf::from).unwrap_or_default()
    }
}

fn find_tool(words: &[String]) -> Result<(&'static Tool, usize), String> {
    let first = words.first().ok_or("no command given; try `tabripple help`")?;
    let norm = first.replace('-', "_");
    let norm = if norm == "workspaces" { "workspace_list".to_string() } else { norm };
    // 두 낱말 이름이 먼저다: `wait control`은 `wait`(페이지 기다리기)가 아니라 `wait_control`이다
    if let Some(second) = words.get(1) {
        let two = format!("{norm}_{}", second.replace('-', "_"));
        if let Some(t) = tools::find(&two) {
            return Ok((t, 2));
        }
    }
    if let Some(t) = tools::find(&norm) {
        return Ok((t, 1));
    }
    Err(format!("unknown command {first:?}; try `tabripple help`"))
}

pub fn parse(args: &[String]) -> Result<(Global, Command), String> {
    let mut g = Global::default();
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.iter().peekable();
    let mut literal = false;
    while let Some(a) = it.next() {
        if literal {
            rest.push(a.clone());
            continue;
        }
        match a.as_str() {
            "-e" | "--eval" | "--session" if rest.first().is_some_and(|v| v == "run") => {
                rest.push(a.clone());
                rest.push(it.next().ok_or_else(|| format!("{a} needs a value"))?.clone());
            }
            "--" => {
                literal = true;
                rest.push(a.clone());
            }
            "--json" => g.json = true,
            "--socket" => g.socket = Some(PathBuf::from(it.next().ok_or("--socket needs a path")?)),
            "--out" => g.out = Some(PathBuf::from(it.next().ok_or("--out needs a file path")?)),
            _ => match (a.strip_prefix("--socket="), a.strip_prefix("--out=")) {
                (Some(p), _) => g.socket = Some(PathBuf::from(p)),
                (_, Some(p)) => g.out = Some(PathBuf::from(p)),
                _ => rest.push(a.clone()),
            },
        }
    }
    match rest.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => return Ok((g, Command::Help)),
        Some("mcp") => return match &rest[1..] {
            [] => Ok((g, Command::Mcp)),
            [flag] if flag == "--legacy" => Ok((g, Command::McpLegacy)),
            _ => Err("usage: tabripple mcp [--legacy]".into()),
        },
        Some("tools") => return match &rest[1..] {
            [] => Ok((g, Command::Tools)),
            [flag] if flag == "--legacy" => Ok((g, Command::ToolsLegacy)),
            _ => Err("usage: tabripple tools [--legacy]".into()),
        },
        Some("run") => {
            let (mut session, mut source) = (None, None);
            for pair in rest[1..].chunks(2) {
                match pair {
                    [flag, value] if (flag == "-e" || flag == "--eval") && source.is_none() => source = Some(value.clone()),
                    [flag, value] if flag == "--session" && session.is_none() => session = Some(value.clone()),
                    _ => return Err("usage: tabripple run [--session NAME] [-e SCRIPT] (otherwise reads stdin)".into()),
                }
            }
            if g.json || g.out.is_some() {
                return Err("run prints only its script output; --json and --out are not supported".into());
            }
            return Ok((g, Command::Run { source, session }));
        }
        Some("clients") => {
            return match (rest.get(1).map(String::as_str), rest.get(2)) {
                (None, _) => Ok((g, Command::Clients)),
                (Some("revoke"), Some(id)) if rest.len() == 3 => Ok((g, Command::Revoke(id.clone()))),
                (Some("revoke"), _) => Err("usage: tabripple clients revoke <id|all> (ids from `tabripple clients`)".into()),
                (Some(other), _) => Err(format!("unknown clients command {other:?}; use `tabripple clients` or `tabripple clients revoke <id|all>`")),
            };
        }
        Some("activity") if rest.len() <= 2 => return Ok((g, Command::Activity(rest.get(1).cloned()))),
        Some("activity") => return Err("usage: tabripple activity [workspace]".into()),
        _ => {}
    }
    let (tool, used) = find_tool(&rest)?;
    let params = parse_params(tool, &rest[used..])?;
    Ok((g, Command::Tool { tool, params }))
}

fn parse_params(tool: &'static Tool, args: &[String]) -> Result<Value, String> {
    let mut params = Map::new();
    let mut positional: Vec<&str> = Vec::new();
    let mut i = 0;
    let mut literal = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if literal || !a.starts_with("--") {
            positional.push(a);
            continue;
        }
        if a == "--" {
            literal = true;
            continue;
        }
        let body = &a[2..];
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (body, None),
        };
        let (name, negated) = match name.strip_prefix("no-") {
            Some(n) if tool.param(&n.replace('-', "_")).is_some_and(|p| p.ty == Ty::Bool) => (n, true),
            _ => (name, false),
        };
        let key = name.replace('-', "_");
        let p = tool.param(&key).ok_or_else(|| format!("{} has no option --{name}", tool.name.replace('_', " ")))?;
        let value = if p.ty == Ty::Bool {
            match inline {
                Some(v) => tools::coerce(p, &v)?,
                None => Value::Bool(!negated),
            }
        } else {
            let raw = match inline {
                Some(v) => v,
                None => {
                    let v = args.get(i).ok_or_else(|| format!("--{name} needs a value"))?;
                    i += 1;
                    v.clone()
                }
            };
            tools::coerce(p, &raw)?
        };
        insert_param(&mut params, p, value);
    }
    // `--selector`로 요소를 가리켰으면 위치 인자는 ref 자리를 건너뛴다(`type --selector '#a' hello`의 hello가 ref가 되지 않게)
    let selected = params.contains_key("selector");
    let is_list = |n: &str| tool.param(n).is_some_and(|p| p.ty == Ty::StrList);
    let mut slots: Vec<&str> = tool.positional.iter().copied().filter(|n| (!params.contains_key(*n) || is_list(n)) && !(selected && *n == "ref")).collect();
    slots.reverse();
    for v in positional {
        // 목록 자리는 마지막 자리일 때 남은 위치 인자를 모두 받는다
        let list_slot = slots.last().copied().filter(|n| tool.param(n).is_some_and(|p| p.ty == Ty::StrList));
        let name = match list_slot {
            Some(n) => n,
            None => slots.pop().ok_or_else(|| format!("unexpected argument {v:?} for {}", tool.name.replace('_', " ")))?,
        };
        let p = tool.param(name).expect("positional is a param");
        insert_param(&mut params, p, tools::coerce(p, v)?);
    }
    for p in tool.params.iter().filter(|p| p.required) {
        if !params.contains_key(p.name) {
            return Err(format!("{} needs {}: {}", tool.name.replace('_', " "), p.name, p.desc));
        }
    }
    for (k, v) in &params {
        let p = tool.param(k).expect("known param");
        if let (false, Some(s)) = (p.choices.is_empty(), v.as_str()) {
            if !p.choices.contains(&s) {
                return Err(format!("--{} must be one of: {}", p.name, p.choices.join(", ")));
            }
        }
    }
    let mut params = Value::Object(params);
    // 상대 경로는 이 명령을 부른 폴더 기준으로 절대 경로로 바꿔 보낸다(앱은 이 폴더를 모른다)
    tools::absolutize_paths(tool, &mut params);
    Ok(params)
}

/// 값을 넣는다. 목록 매개변수는 되풀이된 옵션·위치 인자를 이어 붙인다.
fn insert_param(params: &mut Map<String, Value>, p: &tools::Param, value: Value) {
    if p.ty == Ty::StrList {
        if let (Some(Value::Array(have)), Value::Array(more)) = (params.get_mut(p.name), &value) {
            have.extend(more.iter().cloned());
            return;
        }
    }
    params.insert(p.name.to_string(), value);
}

/// 설명의 첫 문장. 줄임 마침표("e.g. ", "i.e. ", "etc. ", "vs. ")에서는 끊지 않는다.
fn first_sentence(d: &str) -> &str {
    let mut from = 0;
    while let Some(i) = d[from..].find(". ").map(|i| from + i) {
        let before = &d[..i];
        if !["e.g", "i.e", "etc", "vs"].iter().any(|a| before.ends_with(a)) {
            return before;
        }
        from = i + 2;
    }
    d.trim_end_matches('.')
}

pub fn help_text() -> String {
    let mut s = String::from("tabripple: drive TabRipple Desktop from the command line or as an MCP server\n\nusage: tabripple <command> [args] [--json] [--socket PATH] [--out FILE]\n       tabripple run [--session NAME] [-e SCRIPT]   run JavaScript (-e or stdin)\n       tabripple mcp [--legacy]                    MCP stdio server (default: one run tool)\n       tabripple tools [--legacy]                  tool list as JSON\n");
    #[cfg(feature = "script")]
    s.push_str(&format!("\nrun: {}\n", crate::script::FINISH_GUIDANCE));
    s.push_str("\ncommands (also written with _ or -: `web_read`, `web-read`, `web read`):\n");
    for t in tools::TOOLS {
        let pos: Vec<String> = t.positional.iter().map(|n| if t.param(n).is_some_and(|p| p.required) { format!("<{n}>") } else { format!("[{n}]") }).collect();
        let opts: Vec<String> = t.all_params().filter(|p| !t.positional.contains(&p.name)).map(|p| if p.ty == Ty::Bool { format!("[--{}]", p.name.replace('_', "-")) } else { format!("[--{} X]", p.name.replace('_', "-")) }).collect();
        let first = first_sentence(t.description);
        s.push_str(&format!("  {} {} {}\n      {first}\n", t.name.replace('_', " "), pos.join(" "), opts.join(" ")));
    }
    s.push_str("\nfor the user:\n  clients                     approved agent programs (a dialog in the app approves new ones; while the app is off it lists the file, which may include unapproved entries)\n  clients revoke <id|all>     withdraw an approval through the running app; open connections of that client stop at their next request (the app must be running)\n  activity [workspace]        what agents did, per workspace (actions, results, sites; no typed values or URLs). The log is encrypted, so the app must be running\n");
    s.push_str("\nTabs are addressed by the id from `tabripple tabs` (a unique prefix works). Elements by the ref from `tabripple snapshot`.\nThe app must be running; the socket is in its data folder (override with TABRIPPLE_DATA_DIR or --socket).\n`screenshot` images are not kept on disk: pass --out FILE to save one.\n");
    s
}

/// 도구 하나를 실행해 (표준 출력 글, 오류 글)을 돌려준다.
pub fn run_tool(g: &Global, tool: &Tool, params: Value) -> Result<String, String> {
    let mut c = Client::connect(&g.socket_path()).map_err(|e| e.message)?;
    let mut v = c.call(tool.rpc, params).map_err(|e| format!("{} ({})", e.message, e.kind.as_str()))?;
    if tool.rpc == "page.screenshot" {
        save_screenshot(g, &mut v)?;
    }
    Ok(if g.json { serde_json::to_string_pretty(&v).unwrap_or_default() } else { crate::render::render(tool.rpc, &v) })
}

/// `--out`이 있으면 스크린샷을 그 파일(0600)에 쓴다. 그림 데이터는 `--json`일 때만 출력에 남긴다.
fn save_screenshot(g: &Global, v: &mut Value) -> Result<(), String> {
    use base64::Engine;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(out) = &g.out {
        let data = v.get("data").and_then(Value::as_str).ok_or("the app returned no image data")?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(out).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
        f.write_all(&bytes).map_err(|e| e.to_string())?;
        v["saved_to"] = Value::String(out.display().to_string());
    }
    if !g.json {
        if let Some(o) = v.as_object_mut() {
            o.remove("data");
        }
    }
    Ok(())
}

/// 작업공간별 활동 요약(`tabripple activity [workspace]`). 기록(`agent.log`)은 앱의 키로 암호화되어 있어 앱에 소켓으로 물어 받는다.
pub fn run_activity(g: &Global, ws: Option<&str>) -> Result<String, String> {
    let params = match ws {
        Some(w) => serde_json::json!({ "workspace": w }),
        None => serde_json::json!({}),
    };
    let mut c = Client::connect(&g.socket_path())
        .map_err(|e| format!("{} (the activity log is encrypted with the app's key, so the app must be running to read it)", e.message))?;
    let v = c.call(crate::agent::ACTIVITY, params).map_err(|e| format!("{} ({})", e.message, e.kind.as_str()))?;
    Ok(if g.json { serde_json::to_string_pretty(&v["workspaces"]).unwrap_or_default() } else { v["text"].as_str().unwrap_or_default().to_string() })
}

/// 앱이 꺼져 있을 때 허용 취소를 거절하는 글. 취소의 기준은 앱이 키체인에 둔 기록이라 파일만 고쳐서는 취소되지 않는다.
pub const REVOKE_NEEDS_APP: &str = "탭리플 앱이 실행 중이 아니어서 허용을 취소하지 못했습니다. 앱을 실행한 뒤 다시 시도하거나, 앱의 설정 화면에서 직접 취소해 주세요.";
/// 앱이 꺼져 있어 파일의 목록을 보여 줄 때 붙이는 안내.
pub const LIST_FROM_FILE: &str = "탭리플 앱이 실행 중이 아니어서 파일에 저장된 목록을 표시합니다. 이 목록에는 앱에서 허용하지 않은 항목이 포함되어 있을 수 있으니, 정확한 목록은 앱을 실행한 뒤 다시 확인해 주세요.";

fn client_lines(clients: &[crate::pairing::Approved]) -> String {
    clients.iter().map(|c| format!("{}  {}  via {}  ({})", c.id, c.program, c.connector, c.program_path)).collect::<Vec<_>>().join("\n")
}

/// 지금 열려 있는, 허락을 물려받은 연결들(저장된 허락이 아니다). 물려받기를 끈 앱이면 그렇다고 적는다. 예전 앱(칸 없음)이면 아무것도 붙이지 않는다.
fn inherited_lines(inherited: &[crate::pairing::LiveInherited], enabled: Option<bool>) -> String {
    match enabled {
        None => String::new(),
        Some(false) => "\ninheritance is off: programs started by an approved program are asked like any other".into(),
        Some(true) if inherited.is_empty() => String::new(),
        Some(true) => {
            let mut s = "\ninherited (running now, not saved; ends when the parent exits or its approval is revoked):".to_string();
            for l in inherited {
                s.push_str(&format!("\n{}  {}  via {}  inherited from {} {} (pid {})", l.id, l.program, l.connector, l.inherited_from, l.parent_program, l.parent_pid));
            }
            s
        }
    }
}

/// 허락한 프로그램 목록과 취소(`tabripple clients`, `tabripple clients revoke`). 허락과 취소의 기준은 앱이 키체인에 둔 기록이라 실행 중인 앱에 소켓으로 묻는다.
/// 파일만 고쳐서는 취소되지 않으므로 앱이 꺼져 있으면 취소는 거절한다. 목록은 앱이 꺼져 있을 때 파일을 보여 주되 정확하지 않을 수 있다고 알린다(표준 오류).
pub fn run_clients(g: &Global, cmd: &Command) -> Result<String, String> {
    let connected = Client::connect(&g.socket_path());
    match (cmd, connected) {
        (Command::Revoke(which), Ok(mut c)) => {
            let v = c.call(crate::agent::CLIENTS_REVOKE, serde_json::json!({ "which": which })).map_err(|e| e.message)?;
            let gone: Vec<crate::pairing::Approved> = serde_json::from_value(v["revoked"].clone()).map_err(|e| format!("bad reply: {e}"))?;
            Ok(gone.iter().map(|c| format!("revoked {}  {}", c.id, c.program)).collect::<Vec<_>>().join("\n"))
        }
        (Command::Revoke(_), Err(e)) if e.kind == Kind::Unavailable => Err(REVOKE_NEEDS_APP.into()),
        (Command::Clients, Ok(mut c)) => {
            let v = c.call(crate::agent::CLIENTS, serde_json::json!({})).map_err(|e| e.message)?;
            if g.json {
                return Ok(serde_json::to_string_pretty(&v).unwrap_or_default());
            }
            let clients: Vec<crate::pairing::Approved> = serde_json::from_value(v["clients"].clone()).map_err(|e| format!("bad reply: {e}"))?;
            // 예전 앱은 이 칸을 보내지 않는다
            let inherited: Vec<crate::pairing::LiveInherited> = serde_json::from_value(v["inherited"].clone()).unwrap_or_default();
            let mut out = if clients.is_empty() { "no approved clients".to_string() } else { client_lines(&clients) };
            out.push_str(&inherited_lines(&inherited, v["inherit_enabled"].as_bool()));
            Ok(out)
        }
        (Command::Clients, Err(e)) if e.kind == Kind::Unavailable => {
            let store = g.agent_dir().join(crate::pairing::STORE_FILE);
            let s = crate::pairing::Store::load(&store);
            eprintln!("tabripple: {LIST_FROM_FILE}");
            if g.json {
                return Ok(serde_json::to_string_pretty(&s).unwrap_or_default());
            }
            Ok(if s.clients.is_empty() { format!("no approved clients ({})", store.display()) } else { client_lines(&s.clients) })
        }
        (Command::Clients | Command::Revoke(_), Err(e)) => Err(e.message),
        _ => Err("not a clients command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_args(a: &[&str]) -> Result<(Global, Command), String> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    fn params(a: &[&str]) -> Value {
        match parse_args(a).unwrap().1 {
            Command::Tool { params, .. } => params,
            other => panic!("not a tool: {other:?}"),
        }
    }

    #[test]
    fn positionals_flags_and_types() {
        assert_eq!(params(&["open", "https://a.com", "--workspace", "w1", "--timeout-ms=500"]), json!({ "url": "https://a.com", "workspace": "w1", "timeout_ms": 500 }));
        assert_eq!(params(&["type", "e5", "hello world", "--submit"]), json!({ "ref": "e5", "text": "hello world", "submit": true }));
        assert_eq!(params(&["type", "--ref", "e5", "--", "--not-a-flag"]), json!({ "ref": "e5", "text": "--not-a-flag" }));
        assert_eq!(params(&["wait", "text", "Done", "--timeout-ms", "2000"]), json!({ "for": "text", "value": "Done", "timeout_ms": 2000 }));
        assert_eq!(params(&["snapshot", "--no-interactive"]), json!({ "interactive": false }));
        assert_eq!(params(&["scroll", "bottom"]), json!({ "direction": "bottom" }));
    }

    /// `upload`: 위치 인자 여럿과 되풀이된 옵션이 하나의 목록이 되고, 상대 경로는 이 폴더 기준 절대 경로가 된다. `--selector`가 있으면 ref 자리를 건너뛴다.
    #[test]
    fn upload_takes_several_paths_and_selector_skips_the_ref_slot() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(params(&["upload", "e12", "/a.txt", "/b.txt"]), json!({ "ref": "e12", "paths": ["/a.txt", "/b.txt"] }));
        assert_eq!(params(&["upload", "--selector", "#f", "/a.txt", "/b.txt"]), json!({ "selector": "#f", "paths": ["/a.txt", "/b.txt"] }));
        assert_eq!(params(&["upload", "--ref", "e1", "--paths", "/a", "--paths", "/b", "/c"]), json!({ "ref": "e1", "paths": ["/a", "/b", "/c"] }));
        let rel = params(&["upload", "--selector", "input", "data/x.csv"]);
        assert_eq!(rel["paths"][0], cwd.join("data/x.csv").to_string_lossy().to_string());
        assert!(parse_args(&["upload", "e1"]).unwrap_err().contains("needs paths"));
        // 그 밖의 도구도 `--selector` 뒤의 위치 인자가 본래 자리로 간다
        assert_eq!(params(&["type", "--selector", "#a", "hello"]), json!({ "selector": "#a", "text": "hello" }));
        // 새 도구들
        assert_eq!(params(&["dialog", "accept", "Ada"]), json!({ "action": "accept", "text": "Ada" }));
        assert_eq!(params(&["dialog"]), json!({}));
        assert_eq!(params(&["hold", "--minutes", "10"]), json!({ "minutes": 10 }));
        assert_eq!(params(&["read", "--offset", "20000", "--link-filter", "docs", "--link-limit", "5"]), json!({ "offset": 20000, "link_filter": "docs", "link_limit": 5 }));
        assert_eq!(params(&["screenshot", "--y", "16000", "--height", "1500"]), json!({ "y": 16000, "height": 1500 }));
        assert_eq!(params(&["eval", "--offset", "100"]), json!({ "offset": 100 }));
        // `tab`이 있는 도구는 `--workspace`로 그 작업공간의 지금 탭을 고를 수 있다
        assert_eq!(params(&["snapshot", "--workspace", "research"]), json!({ "workspace": "research" }));
    }

    #[test]
    fn multi_word_commands_and_aliases() {
        for a in [&["workspace", "create", "r"][..], &["workspace-create", "r"], &["workspace_create", "r"]] {
            match parse_args(a).unwrap().1 {
                Command::Tool { tool, params } => assert_eq!((tool.name, params), ("workspace_create", json!({ "name": "r" }))),
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(parse_args(&["workspaces"]).unwrap().1, Command::Tool { tool, .. } if tool.name == "workspace_list"));
        assert!(matches!(parse_args(&["mcp"]).unwrap().1, Command::Mcp));
        assert!(matches!(parse_args(&[]).unwrap().1, Command::Help));
    }

    #[test]
    fn compact_cli_consumes_script_as_a_single_literal_argument() {
        let (g, c) = parse_args(&["run", "--session", "notes", "-e", "--socket", "--socket", "test.sock"]).unwrap();
        assert_eq!(g.socket, Some(PathBuf::from("test.sock")));
        assert!(matches!(c, Command::Run { source: Some(s), session: Some(n) } if s == "--socket" && n == "notes"));
        assert!(matches!(parse_args(&["run"]).unwrap().1, Command::Run { source: None, session: None }));
        assert!(matches!(parse_args(&["mcp", "--legacy"]).unwrap().1, Command::McpLegacy));
        assert!(parse_args(&["run", "-e"]).is_err());
        assert!(parse_args(&["mcp", "--legaci"]).is_err());
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(parse_args(&["open"]).unwrap_err().contains("needs url"));
        assert!(parse_args(&["click", "e1", "e2"]).unwrap_err().contains("unexpected argument"));
        assert!(parse_args(&["click", "--bogus"]).unwrap_err().contains("no option --bogus"));
        assert!(parse_args(&["scroll", "sideways"]).unwrap_err().contains("must be one of"));
        assert!(parse_args(&["fly"]).unwrap_err().contains("unknown command"));
        assert!(parse_args(&["goto", "https://a", "--timeout-ms", "x"]).unwrap_err().contains("whole number"));
    }

    #[test]
    fn user_commands_parse_and_work_on_the_data_folder() {
        assert!(matches!(parse_args(&["clients"]).unwrap().1, Command::Clients));
        assert!(matches!(parse_args(&["clients", "revoke", "ab12"]).unwrap().1, Command::Revoke(ref s) if s == "ab12"));
        assert!(parse_args(&["clients", "revoke"]).is_err() && parse_args(&["clients", "nuke"]).is_err());
        assert!(matches!(parse_args(&["activity", "w1"]).unwrap().1, Command::Activity(Some(ref w)) if w == "w1"));
        let (g, _) = parse_args(&["screenshot", "--out", "/tmp/x.jpg"]).unwrap();
        assert_eq!(g.out, Some(PathBuf::from("/tmp/x.jpg")));
        // 허락 목록은 소켓 폴더에서 직접 읽는다. 활동 기록은 암호화되어 있어 앱에 묻는다: 앱이 없으면 그렇다고 알린다
        let dir = std::env::temp_dir().join(format!("tra-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let g = Global { socket: Some(dir.join("agent.sock")), ..Global::default() };
        assert!(run_clients(&g, &Command::Clients).unwrap().starts_with("no approved clients"));
        // 앱이 꺼져 있으면 취소는 거절하고(파일만 고쳐서는 취소되지 않는다) 파일은 그대로 둔다
        let file = dir.join(crate::pairing::STORE_FILE);
        let mut one = crate::pairing::Store::default();
        one.clients.push(crate::pairing::Approved { id: "1a2b3c4d".into(), key: "k".into(), program: "claude".into(), program_path: "/bin/claude".into(), connector: "tabripple".into(), approved_at: 1, root_script: None });
        one.save(&file).unwrap();
        assert_eq!(run_clients(&g, &Command::Revoke("1a2b3c4d".into())).unwrap_err(), REVOKE_NEEDS_APP);
        assert_eq!(run_clients(&g, &Command::Revoke("all".into())).unwrap_err(), REVOKE_NEEDS_APP);
        assert_eq!(crate::pairing::Store::load(&file), one, "the file must not be edited by the command line");
        assert!(run_clients(&g, &Command::Clients).unwrap().contains("1a2b3c4d  claude"));
        assert!(run_clients(&g, &Command::Activity(None)).is_err());
        let off = run_activity(&g, None).unwrap_err();
        assert!(off.contains("encrypted") && off.contains("must be running"), "{off}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_flags_can_sit_anywhere() {
        let (g, _) = parse_args(&["--json", "tabs", "--socket", "/tmp/x.sock"]).unwrap();
        assert!(g.json);
        assert_eq!(g.socket, Some(PathBuf::from("/tmp/x.sock")));
    }

    #[test]
    fn help_lists_every_tool() {
        let h = help_text();
        for t in tools::TOOLS {
            assert!(h.contains(&t.name.replace('_', " ")), "{}", t.name);
        }
    }

    /// 도움말의 한 줄 설명은 "e.g." 같은 줄임 마침표에서 끊기지 않는다(예전: "Press a key or chord, e.g"). `--out`도 사용법에 있다.
    #[test]
    fn help_summaries_are_whole_sentences() {
        let h = help_text();
        for line in h.lines().filter(|l| l.starts_with("      ")) {
            let l = line.trim();
            assert!(!l.ends_with(" e.g") && !l.ends_with(" i.e") && !l.ends_with(" etc"), "cut summary: {l:?}");
        }
        assert!(h.contains("Press a key or chord, e.g. Enter"), "{h}");
        assert!(h.contains("--out FILE"), "{h}");
    }

    /// `tabripple clients`: 물려받은 연결은 저장된 허락 아래에 따로, 물려준 허락과 함께 보인다. 끈 앱은 그렇다고 적고, 예전 앱은 아무것도 붙이지 않는다.
    #[test]
    fn inherited_connections_are_listed_apart() {
        let l: crate::pairing::LiveInherited = serde_json::from_value(json!({
            "id": "a1b2c3d4", "program": "claude", "connector": "node /x/example.mjs", "inherited_from": "0f0f0f0f", "parent_program": "claude", "parent_pid": 4242, "since": 1
        }))
        .unwrap();
        let s = inherited_lines(&[l], Some(true));
        assert!(s.contains("inherited (running now, not saved") && s.contains("a1b2c3d4  claude  via node /x/example.mjs  inherited from 0f0f0f0f claude (pid 4242)"), "{s}");
        assert!(inherited_lines(&[], Some(true)).is_empty());
        assert!(inherited_lines(&[], Some(false)).contains("inheritance is off"));
        assert!(inherited_lines(&[], None).is_empty());
    }
}
