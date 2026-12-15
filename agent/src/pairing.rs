//! 클라이언트 연결 허락(페어링). 같은 사용자의 프로세스라도 처음 연결하는 프로그램은 사용자가 앱의 확인 창에서 허용해야 쓸 수 있다.
//!
//! 누가 연결했는가(`identify`):
//! - 소켓에 직접 붙는 것은 늘 `tabripple` 명령(CLI나 MCP 서버)이다. 그 실행 파일만 보면 아무 프로세스나 `tabripple`을 실행해 허용을 빌릴 수 있어서,
//!   그 명령을 띄운 프로그램(조상 프로세스)을 함께 본다. 셸(`zsh -c` 등)은 건너뛴다: Claude Code가 MCP로 띄우든 Bash 도구로 띄우든 같은 클라이언트다.
//! - 프로그램은 커널이 아는 코드 서명으로 가린다(`csops`, 실행 중인 코드 기준이라 파일을 바꿔치기해도 속지 않는다).
//!   개발자 ID로 서명된 프로그램은 팀 id + 서명 식별자(업데이트해도 그대로), 애플 기본 프로그램은 서명 식별자,
//!   그 밖(직접 빌드한 것, ad-hoc 서명)은 실행 파일 경로로 가린다. 해석기(node, python 등)는 실행한 스크립트 경로도 붙인다.
//! - 이 판단(`identify`, `decide`)은 순수 함수이고, 프로세스 정보를 읽는 부분(`inspect`)만 macOS 호출이다.
//!
//! 허락의 기준은 키체인 기록이고(`lock`), `<data_dir>/agent-clients.json`(0600)은 그 사본이다. 취소는 앱 안에서만 한다(설정 화면, 또는 `tabripple clients revoke`가 앱에 부탁한다).
//! 서버는 요청마다 허락을 다시 확인하므로 취소는 열린 연결에도 바로 걸린다.
//! 사용자가 직접 거부한 클라이언트는 확인 창이 쏟아지지 않도록 10분 동안 다시 묻지 않는다.
//! 대답 없이 시간이 지난 확인 창은 거둬들이고 거부로 기억하지 않는다: 그 프로그램이 다시 연결하면 다시 묻되, 프로그램마다 1분에 한 번까지만 묻는다.
use crate::consent::{Answer, ProgramLabel, Request};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 허락 목록 파일 이름(데이터 폴더 안).
pub const STORE_FILE: &str = "agent-clients.json";
/// 허락을 물려받아 들인 연결의 동작 기록 이름(`agent.log`의 `method` 칸).
pub const INHERIT_EVENT: &str = "pairing.inherit";
/// 사용자가 거부한 뒤 같은 클라이언트에게 다시 묻기까지의 시간.
const DECLINE_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// 동시에 대답을 기다리는 서로 다른 클라이언트 수의 상한. 넘으면 묻지 않고 거부한다.
const MAX_PENDING: usize = 3;
/// 조상을 따라 올라가는 최대 깊이.
const MAX_DEPTH: usize = 16;

/// 실행 중인 코드의 서명.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signer {
    /// 개발자 ID 등 팀 id가 있는 유효한 서명.
    Team { team: String, ident: String },
    /// 애플 플랫폼 바이너리(`/bin/zsh`, Terminal 등).
    Apple { ident: String },
    /// ad-hoc·링커 서명, 서명 없음, 서명이 깨진 코드.
    Other,
}

/// 프로세스 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub path: String,
    pub signer: Signer,
    /// argv(첫 항목은 프로그램 이름). 해석기의 스크립트 경로를 찾을 때만 쓴다.
    pub args: Vec<String>,
    /// 프로세스가 시작된 때(마이크로초, 커널 값). 모르면 0. pid가 재사용됐는지 가리는 데 쓴다: 부모는 자식보다 늦게 시작할 수 없다.
    pub start: u64,
}

/// 연결한 클라이언트의 정체.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientId {
    /// 허락을 찾는 열쇠(바뀌지 않는 값).
    pub key: String,
    /// 짧은 id(`key`의 해시 앞 8자리). 취소 명령과 기록에 쓴다.
    pub id: String,
    pub program: ProgramLabel,
    pub connector: ProgramLabel,
    /// 같은 프로그램의 한 실행(세션)을 가르는 값: `key`의 해시와 그 프로그램 프로세스의 pid. 에이전트가 "지금 탭"을 세션마다 따로 기억하는 열쇠다(`Agent::resolve_tab`).
    /// 허락(`key`)은 프로그램 단위라 Claude Code를 두 번 띄워도 같은 허락을 쓰지만, 둘은 pid가 달라 서로의 "지금 탭"을 건드리지 않는다.
    /// MCP 서버(`tabripple mcp`)와 같은 프로그램이 셸로 부른 `tabripple` 명령은 조상 프로그램이 같아 한 세션이다: 명령을 부를 때마다 연결이 새로 생겨도 "지금 탭"이 이어진다.
    pub session: String,
}

/// 건너뛰는 중간 프로세스(셸과 실행 도우미).
const PASS_THROUGH: &[&str] = &["sh", "bash", "zsh", "dash", "fish", "ksh", "tcsh", "csh", "login", "env", "nohup", "time", "xargs"];
/// 스크립트를 실행하는 해석기(이름 앞부분).
const INTERPRETERS: &[&str] = &["node", "python", "ruby", "perl", "bun", "deno", "php", "osascript"];

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_interpreter(name: &str) -> bool {
    INTERPRETERS.iter().any(|i| name == *i || (name.starts_with(i) && name[i.len()..].chars().all(|c| c.is_ascii_digit() || c == '.')))
}

/// 명령줄에 쓴 코드를 실행하는 해석기의 스크립트 이름 자리 값.
const INLINE: &str = "(inline code)";
/// 표준 입력에서 코드를 읽는 해석기(`node -`, `python -`)의 스크립트 이름 자리 값. `-` 뒤의 칸은 스크립트의 인자라(비밀 값일 수 있다) 이름으로 쓰지 않는다.
const STDIN: &str = "(stdin)";

/// 해석기가 실행하는 것: 스크립트 파일이나 `-m 모듈`(이름), 명령줄에 쓴 코드, 표준 입력.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Script {
    Named(String),
    Inline,
    Stdin,
}

impl Script {
    /// 이름표에 보이는 값. 코드와 표준 입력은 자리 값만 보인다(뒤 칸은 비밀 값일 수 있다).
    fn shown(&self) -> String {
        match self {
            Script::Named(s) => s.clone(),
            Script::Inline => INLINE.into(),
            Script::Stdin => STDIN.into(),
        }
    }
}

/// 해석기 한 갈래의 명령줄 문법. 스크립트가 어느 칸인지 가리는 데만 쓴다. 긴 옵션은 앞의 `--` 없이 적는다.
/// 코드를 더 읽어 들이는 옵션(`-r`, `--import`, `-M` …)과 모르는 옵션은 허락을 물려줄 때 받지 않는다(`root_script`).
struct Grammar {
    name: &'static str,
    /// 명령줄에 쓴 코드를 실행하는 짧은 옵션 글자(`node -e`, `python -c`, `perl -E`).
    short_inline: &'static str,
    /// 모듈을 실행하는 짧은 옵션 글자(`python -m`).
    short_module: &'static str,
    /// 코드를 더 읽어 들이는, 값을 받는 짧은 옵션(`node -r`, `ruby -r`, `perl -M`).
    short_loads: &'static str,
    /// 값을 받는 짧은 옵션: 붙은 나머지가 있으면 그것이, 없으면 다음 칸이 값이다.
    short_value: &'static str,
    /// 붙은 나머지만 값으로 받는(다음 칸은 받지 않는) 짧은 옵션(`ruby -W0`, `perl -l`).
    short_attached: &'static str,
    /// 다음 칸(또는 붙은 나머지)이 스크립트인 짧은 옵션(`php -f 파일`).
    short_script: &'static str,
    /// 값 없는 짧은 옵션.
    short_flags: &'static str,
    long_inline: &'static [&'static str],
    long_loads: &'static [&'static str],
    /// `=` 없이 쓰면 다음 칸이 값인 긴 옵션.
    long_value: &'static [&'static str],
    /// 값 없는 긴 옵션과 그런 옵션의 앞부분(`no-`).
    long_flags: &'static [&'static str],
    long_flag_prefixes: &'static [&'static str],
    /// 첫 칸에 오면 스크립트가 아니라 하위 명령인 낱말(`deno run`, `bun test`).
    subcommands: &'static [&'static str],
}

const GRAMMARS: &[Grammar] = &[
    Grammar {
        name: "node",
        short_inline: "ep",
        short_module: "",
        short_loads: "r",
        short_value: "C",
        short_attached: "",
        short_script: "",
        short_flags: "",
        long_inline: &["eval", "print"],
        long_loads: &["require", "import", "loader", "experimental-loader", "env-file", "env-file-if-exists"],
        long_value: &["title", "inspect-port", "max-old-space-size", "stack-size", "conditions"],
        long_flags: &[
            "enable-source-maps", "expose-gc", "inspect", "inspect-brk", "inspect-wait", "trace-warnings", "trace-deprecation", "trace-uncaught", "throw-deprecation",
            "pending-deprecation", "preserve-symlinks", "preserve-symlinks-main", "abort-on-uncaught-exception", "use-openssl-ca", "use-bundled-ca", "use-system-ca",
            "frozen-intrinsics", "experimental-vm-modules", "experimental-strip-types", "experimental-transform-types", "experimental-require-module",
            "experimental-detect-module", "watch",
        ],
        long_flag_prefixes: &["no-"],
        subcommands: &[],
    },
    Grammar {
        name: "deno",
        short_inline: "",
        short_module: "",
        short_loads: "",
        short_value: "cL",
        short_attached: "",
        short_script: "",
        short_flags: "Aq",
        long_inline: &[],
        long_loads: &["preload", "import"],
        long_value: &["config", "import-map", "lock", "cert", "location", "seed", "log-level", "ext"],
        long_flags: &["quiet", "check", "cached-only", "frozen", "watch", "reload"],
        long_flag_prefixes: &["allow-", "deny-", "unstable", "no-"],
        subcommands: &[
            "run", "serve", "test", "task", "eval", "repl", "x", "install", "uninstall", "compile", "bench", "check", "fmt", "lint", "doc", "info", "upgrade", "add", "remove",
            "publish", "init", "jupyter", "coverage", "cache", "clean", "completions", "outdated", "vendor", "types", "lsp", "update",
        ],
    },
    Grammar {
        name: "bun",
        short_inline: "ep",
        short_module: "",
        short_loads: "r",
        short_value: "c",
        short_attached: "",
        short_script: "",
        short_flags: "",
        long_inline: &["eval", "print"],
        long_loads: &["preload", "require", "import", "env-file"],
        long_value: &["cwd", "tsconfig-override", "config"],
        long_flags: &["bun", "watch", "hot", "smol", "silent"],
        long_flag_prefixes: &["no-"],
        subcommands: &[
            "run", "test", "x", "install", "i", "add", "a", "remove", "rm", "update", "link", "unlink", "pm", "build", "init", "create", "c", "upgrade", "repl", "exec",
            "outdated", "publish", "patch", "audit", "info", "why",
        ],
    },
    Grammar {
        name: "python",
        short_inline: "c",
        short_module: "m",
        short_loads: "",
        short_value: "WX",
        short_attached: "",
        short_script: "",
        short_flags: "bBdEiIOPqRsSuvx",
        long_inline: &[],
        long_loads: &[],
        long_value: &["check-hash-based-pycs"],
        long_flags: &[],
        long_flag_prefixes: &[],
        subcommands: &[],
    },
    Grammar {
        name: "ruby",
        short_inline: "e",
        short_module: "",
        short_loads: "r",
        short_value: "CEI",
        short_attached: "0FiKTWx",
        short_script: "",
        short_flags: "acdlnpsvwy",
        long_inline: &[],
        long_loads: &[],
        long_value: &["enable", "disable", "encoding", "external-encoding", "internal-encoding"],
        long_flags: &["verbose", "yjit", "jit"],
        long_flag_prefixes: &["disable-", "enable-"],
        subcommands: &[],
    },
    Grammar {
        name: "perl",
        short_inline: "eE",
        short_module: "",
        short_loads: "Mm",
        short_value: "I",
        short_attached: "0lixCdDF",
        short_script: "",
        short_flags: "sTtuUWXcwpnaf",
        long_inline: &[],
        long_loads: &[],
        long_value: &[],
        long_flags: &[],
        long_flag_prefixes: &[],
        subcommands: &[],
    },
    Grammar {
        name: "php",
        short_inline: "rRBE",
        short_module: "",
        short_loads: "",
        short_value: "cdzt",
        short_attached: "",
        short_script: "f",
        short_flags: "nqHCe",
        long_inline: &[],
        long_loads: &[],
        long_value: &[],
        long_flags: &[],
        long_flag_prefixes: &[],
        subcommands: &[],
    },
    Grammar {
        name: "osascript",
        short_inline: "e",
        short_module: "",
        short_loads: "",
        short_value: "ls",
        short_attached: "",
        short_script: "",
        short_flags: "i",
        long_inline: &[],
        long_loads: &[],
        long_value: &[],
        long_flags: &[],
        long_flag_prefixes: &[],
        subcommands: &[],
    },
];

/// 실행 파일 이름(`python3.12`처럼 버전이 붙은 것 포함)의 해석기 문법.
fn grammar(name: &str) -> Option<&'static Grammar> {
    GRAMMARS.iter().find(|g| name == g.name || (name.starts_with(g.name) && name[g.name.len()..].chars().all(|c| c.is_ascii_digit() || c == '.')))
}

/// 짧은 옵션 덩어리(`-uc`, `-we`, `-Mstrict`)에서 코드·모듈 실행을 찾는다(이름 붙이기용). 값을 받는 옵션 글자를 만나면 그 뒤는 값이라 보지 않는다.
enum ShortRun<'a> {
    Inline,
    Module(&'a str),
    Neither,
}

fn short_run<'a>(g: &Grammar, cluster: &'a str) -> ShortRun<'a> {
    for (i, c) in cluster.char_indices() {
        if g.short_inline.contains(c) {
            return ShortRun::Inline;
        }
        if g.short_module.contains(c) {
            return ShortRun::Module(&cluster[i + c.len_utf8()..]);
        }
        if [g.short_loads, g.short_value, g.short_attached, g.short_script].iter().any(|s| s.contains(c)) {
            break;
        }
    }
    ShortRun::Neither
}

/// 해석기가 실행한 스크립트(경로, `-m 모듈`, 명령줄에 쓴 코드, 표준 입력). 없으면 None. 첫 항목(argv[0])의 이름으로 해석기를 가린다.
pub fn script_of(args: &[String]) -> Option<String> {
    script_in(args.first().and_then(|a| grammar(base(a))), args).map(|s| s.shown())
}

/// 허락 열쇠와 이름표에 쓰는 스크립트. 옵션은 건너뛰고 처음 나온 옵션 아닌 칸을 스크립트로 본다(값을 받는 옵션도 따로 보지 않는다: 열쇠가 예전과 같게).
/// 다만 명령줄에 쓴 코드(`-e`, `--eval=…`, `-uc`)와 표준 입력(`-`)은 이름을 붙이지 않는다: 그 뒤 칸은 코드나 인자라 비밀 값일 수 있다.
fn script_in(g: Option<&Grammar>, args: &[String]) -> Option<Script> {
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "-" => return Some(Script::Stdin),
            "-m" => return it.next().map(|m| Script::Named(format!("-m {m}"))),
            "-c" | "-e" | "--eval" | "-p" | "--print" => return Some(Script::Inline),
            "--" => return it.next().map(|s| if s == "-" { Script::Stdin } else { Script::Named(s.clone()) }),
            s if s.starts_with("--") => {
                let name = s[2..].split('=').next().unwrap_or("");
                if name == "eval" || name == "print" || g.is_some_and(|g| g.long_inline.contains(&name)) {
                    return Some(Script::Inline);
                }
            }
            s if s.starts_with('-') => {
                if let Some(g) = g {
                    match short_run(g, &s[1..]) {
                        ShortRun::Inline => return Some(Script::Inline),
                        ShortRun::Module("") => return it.next().map(|m| Script::Named(format!("-m {m}"))),
                        ShortRun::Module(m) => return Some(Script::Named(format!("-m {m}"))),
                        ShortRun::Neither => {}
                    }
                }
            }
            s => return Some(Script::Named(s.to_string())),
        }
    }
    None
}

/// 해석기의 명령줄을 문법대로 엄격하게 읽은 스크립트 칸. 아는 옵션만 받고, 코드·모듈 실행, 표준 입력, 코드를 더 읽는 옵션, 모르는 옵션, 하위 명령이면 None.
fn strict_script(g: &Grammar, args: &[String]) -> Option<String> {
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let s = a.as_str();
        if s == "--" {
            return it.next().filter(|n| n.as_str() != "-").cloned();
        }
        if s == "-" {
            return None;
        }
        if let Some(long) = s.strip_prefix("--") {
            let (name, has_value) = long.split_once('=').map_or((long, false), |(n, _)| (n, true));
            if g.long_inline.contains(&name) || g.long_loads.contains(&name) {
                return None;
            }
            // 아는 옵션만 받는다. 모르는 옵션은 `=값` 꼴이라도 무엇을 하는지(코드를 더 읽는지) 모르므로 받지 않는다
            if g.long_value.contains(&name) {
                if !has_value {
                    it.next()?;
                }
                continue;
            }
            // 값 없는 옵션은 `=값`을 붙여 써도 된다(`--inspect=9229`, deno `--allow-read=/x`)
            if g.long_flags.contains(&name) || g.long_flag_prefixes.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            return None;
        }
        if let Some(cluster) = s.strip_prefix('-') {
            for (i, c) in cluster.char_indices() {
                let rest = &cluster[i + c.len_utf8()..];
                if g.short_flags.contains(c) {
                    continue;
                }
                if g.short_attached.contains(c) {
                    break;
                }
                if g.short_value.contains(c) {
                    if rest.is_empty() {
                        it.next()?;
                    }
                    break;
                }
                if g.short_script.contains(c) {
                    return if rest.is_empty() { it.next().filter(|n| n.as_str() != "-").cloned() } else { Some(rest.to_string()) };
                }
                return None;
            }
            continue;
        }
        if g.subcommands.contains(&s) {
            return None;
        }
        return Some(s.to_string());
    }
    None
}

/// 해석기 프로세스가 허락을 물려줄 수 있을 때 그 스크립트 파일 경로. 명령줄을 문법대로 엄격하게 읽은 스크립트가 절대 경로이고,
/// 허락 열쇠에 든 스크립트 이름(`script_in`)과 같아야 한다: 그래야 열쇠가 같은 프로세스는 같은 스크립트를 실행한다.
/// `deno run x.ts`처럼 열쇠에 하위 명령(`run`)이 들거나, `node -r a.js b.js`처럼 옵션의 값이 열쇠에 드는 것은 다른 스크립트도 같은 열쇠가 되므로 물려주지 않는다.
/// 파일이 실제로 있는지는 허락 항목과 열쇠가 맞을 때만 쓰는 쪽(`find_inherited_with`)이 본다(보호된 폴더를 읽어 macOS가 접근 허락을 묻지 않게 되도록 적게).
fn root_script(p: &Proc) -> Option<String> {
    let g = grammar(base(&p.path))?;
    let script = strict_script(g, &p.args)?;
    let ok = script.starts_with('/') && script_in(Some(g), &p.args) == Some(Script::Named(script.clone())) && !LAUNCHER_SCRIPTS.contains(&base(&script));
    ok.then_some(script)
}

/// 프로그램의 허락 열쇠: 서명(없으면 실행 파일 경로), 해석기면 스크립트(`script_in`).
/// 명령줄 코드와 표준 입력은 이름표에는 자리 값만 보이지만, 열쇠에는 가린 명령줄의 해시를 붙여(`hidden_digest`) 서로 다른 코드가 한 허락을 함께 쓰지 않게 한다.
fn program_key(p: &Proc) -> String {
    let mut k = match &p.signer {
        Signer::Team { team, ident } => format!("team:{team}/{ident}"),
        Signer::Apple { ident } => format!("apple:{ident}"),
        Signer::Other => format!("path:{}", p.path),
    };
    let name = base(&p.path);
    if is_interpreter(name) {
        let script = match script_in(grammar(name), &p.args) {
            None => "(none)".into(),
            Some(Script::Named(s)) => s,
            Some(Script::Inline) => format!("{INLINE} #{}", hidden_digest(p, false)),
            Some(Script::Stdin) => format!("{STDIN} #{}", hidden_digest(p, true)),
        };
        k.push_str(&format!(" script:{script}"));
    }
    k
}

unsafe extern "C" {
    /// CommonCrypto(libSystem에 들어 있다)의 SHA-256.
    fn CC_SHA256(data: *const libc::c_void, len: u32, md: *mut u8) -> *mut u8;
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut md = [0u8; 32];
    // SAFETY: data는 len만큼 읽을 수 있고 md는 32바이트다. 명령줄(`args_of`는 64칸까지)은 4GB보다 훨씬 작다.
    unsafe { CC_SHA256(data.as_ptr() as *const libc::c_void, data.len().min(u32::MAX as usize) as u32, md.as_mut_ptr()) };
    md
}

/// 이름표에서 가린 명령줄(argv[0] 뒤 전부)의 SHA-256 앞 64비트(16진수 16자). 칸마다 길이를 앞에 붙여 칸 나눔이 다르면 값도 다르다.
/// 명령줄 코드(`node -e …`)는 코드가 명령줄에 다 있으므로 같은 코드면 같은 열쇠다(허락을 다시 쓸 수 있다).
/// 표준 입력(`node -`)은 실행하는 코드가 명령줄에 없어 같은 명령줄로 다른 코드를 실행할 수 있으므로 `per_run`으로 pid와 시작 시각까지 넣는다:
/// 그 실행 한 번만 같은 클라이언트이고, 다시 실행하면 다시 묻는다.
/// 소금(설치마다 다른 비밀 값)은 넣지 않는다: 이 열쇠는 허락 기록(키체인으로 봉인)과 그 사본(`agent-clients.json`, 0600)에만 남고, 그 파일을 읽을 수 있는
/// 같은 사용자의 프로세스는 실행 중인 명령줄을 커널에서 바로 읽을 수 있다. 해시에서 비밀 값을 되찾으려면 명령줄 전체를 맞혀야 한다.
fn hidden_digest(p: &Proc, per_run: bool) -> String {
    let mut material = Vec::new();
    for a in p.args.iter().skip(1) {
        material.extend_from_slice(&(a.len() as u64).to_le_bytes());
        material.extend_from_slice(a.as_bytes());
    }
    if per_run {
        material.extend_from_slice(b"\0run");
        material.extend_from_slice(&p.pid.to_le_bytes());
        material.extend_from_slice(&p.start.to_le_bytes());
    }
    tabripple_core::util::hex(&sha256(&material)[..8])
}

fn label(p: &Proc) -> ProgramLabel {
    let signature = match &p.signer {
        Signer::Team { team, ident } => format!("{ident}, 개발자 팀 {team}"),
        Signer::Apple { ident } => format!("{ident}, Apple 서명"),
        Signer::Other => "개발자 서명 없음".into(),
    };
    // 실행 파일 이름이 버전 번호인 경우가 있어(`…/claude/versions/2.1.3`) 보여 줄 이름은 argv[0]을 쓴다. 믿을 값은 서명과 경로다
    let shown = p.args.first().map(|a| base(a).trim_start_matches('-')).filter(|a| !a.is_empty()).unwrap_or_else(|| base(&p.path));
    let mut name = shown.to_string();
    if is_interpreter(base(&p.path)) {
        if let Some(s) = script_in(grammar(base(&p.path)), &p.args) {
            name = format!("{name} {}", s.shown());
        }
    }
    ProgramLabel { name, signature, path: p.path.clone() }
}

/// FNV-1a 64(짧은 id용. 보안 값이 아니다).
pub(crate) fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 프로세스 사슬(소켓에 붙은 프로세스, 그 부모, …)에서 클라이언트의 정체를 정한다. 사슬이 비었으면 None.
/// 프로그램은 연결한 프로세스의 조상 중 셸이 아닌 첫 프로세스다. 그런 조상이 없으면(셸만 있거나 launchd) 연결한 프로세스를 띄운 마지막 셸까지를 프로그램으로 본다.
pub fn identify(chain: &[Proc]) -> Option<ClientId> {
    let (connector, program) = parts(chain)?;
    let key = if std::ptr::eq(program, connector) { format!("{} <- (none)", program_key(connector)) } else { format!("{} <- {}", program_key(connector), program_key(program)) };
    let session = format!("{:016x}:{}", fnv(&key), program.pid);
    Some(ClientId { id: format!("{:016x}", fnv(&key))[..8].to_string(), key, program: label(program), connector: label(connector), session })
}

/// (연결한 프로세스, 프로그램). 프로그램은 `identify`가 정한 대로다(연결한 프로세스 자신일 수 있다).
fn parts(chain: &[Proc]) -> Option<(&Proc, &Proc)> {
    let connector = chain.first()?;
    let ancestors = &chain[1..];
    let program = ancestors.iter().find(|p| p.pid > 1 && !PASS_THROUGH.contains(&base(&p.path))).or_else(|| ancestors.iter().rev().find(|p| p.pid > 1)).unwrap_or(connector);
    Some((connector, program))
}

/// Compact CLI persistence belongs to the invoking agent, not its shared terminal or launcher.
/// Skip wrappers only for workspace routing; approval still uses the unmodified process chain.
pub(crate) fn script_invoker(chain: &[Proc]) -> Option<&Proc> {
    chain.get(1..)?.iter()
        .take_while(|p| p.pid > 1 && !is_launcher(p) && !base(&p.path).eq_ignore_ascii_case("Terminal"))
        .find(|p| {
            let name = base(&p.path);
            !PASS_THROUGH.contains(&name) && !matches!(name, "timeout" | "gtimeout" | "nice" | "gnice" | "gxargs" | "genv")
                && !(name.strip_prefix("perl").is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
                    && script_in(grammar("perl"), &p.args) == Some(Script::Inline))
        })
        .filter(|p| p.start != 0)
}

pub(crate) fn script_invoker_key(chain: &[Proc]) -> Option<String> {
    let owner = script_invoker(chain)?;
    // The approval key may instead name a wrapper or a more distant ancestor.
    Some(format!("{} <- {}\0{}\0{}", program_key(&chain[0]), program_key(owner), owner.pid, owner.start))
}

/// 확인 창에서 이 클라이언트를 허용할 때 허락 항목에 함께 적는 값(`Approved::root_script`): 프로그램이 해석기이고 그 명령줄을 문법대로 엄격하게 읽은
/// 스크립트가 열쇠의 스크립트와 같으면(`root_script`) 그 스크립트, 아니면 None. 해석기 허락은 이 값이 있어야 허락을 물려줄 수 있다:
/// `node --require /a/pre.js /a/main.js`의 열쇠는 `script:/a/pre.js`라(옛 읽기 방식) 나중에 `/a/pre.js`를 직접 실행한 프로세스가 같은 열쇠가 되지만, 그 허락은 이 값이 없다.
pub fn approval_root(chain: &[Proc]) -> Option<String> {
    let (connector, program) = parts(chain)?;
    if std::ptr::eq(program, connector) {
        return None;
    }
    root_script(program)
}

// ---- 허락 물려받기 ----
//
// 허락한 프로그램(예: Claude Code)이 띄운 도우미가 소켓에 직접 붙으면, 그 도우미는 다른 클라이언트(`node 스크립트 <- claude`)라 확인 창이 다시 떴다.
// 이제는 연결한 프로세스의 조상 중에 허락한 프로그램이 지금 실행 중이면 묻지 않고 받는다(물려받은 허락).
// - 조상이 "허락한 프로그램"인지는 허락할 때와 같은 열쇠(`program_key`: 서명, 서명이 없으면 경로, 해석기면 스크립트)로 견준다.
//   허락 항목의 열쇠는 `연결한 프로그램 <- 요청한 프로그램`이고, 그 요청한 프로그램 쪽이 조상의 열쇠와 같아야 한다.
// - 사슬은 `chain`이 pid 재사용을 걸러 읽고, 물려준 조상은 받을 때와 요청마다 같은 시작 시각으로 살아 있는지 다시 본다.
//   조상이 끝나 도우미가 launchd 밑으로 옮겨 가면(이중 fork, nohup 뒤 부모 종료, launchd가 띄운 것) 사슬에 조상이 없으니 물려받지 못하고 묻는다.
// - 범용 실행기는 물려주지 않는다: 터미널·셸·IDE·로그인·Finder·Dock 같은 것을 허락했다고 그 안에서 실행한 모든 것이 허락되면 안 된다.
//   애플 플랫폼 프로그램, 셸, 스크립트 없는 해석기(`node -e`, REPL), 패키지 실행기(npm·npx 등)는 물려주지 않고, 터미널·IDE·세션 관리자(`LAUNCHERS`)에서는
//   더 위로 올라가지도 않는다(터미널을 띄운 프로그램이 허락돼 있어도 터미널 안에서 사람이 실행한 것까지 물려받지 않는다).
// - 해석기는 명령줄을 문법대로 읽은 스크립트가 실제 파일의 절대 경로이고 열쇠의 스크립트 이름과 같을 때만 물려준다(`root_script`).
//   `deno run x.ts`의 열쇠는 `script:run`이라 다른 `deno run y.ts`도 같은 열쇠가 되므로, 이런 것은 확인 창으로 직접 허락할 수는 있어도 물려주지는 않는다.
//   허락한 쪽도 같아야 한다: 허락할 때 그 해석기의 명령줄을 엄격하게 읽은 스크립트가 열쇠의 스크립트와 같았다는 표(`Approved::root_script`)가 있는 허락만 물려준다.
//   표가 없는 허락(이 표를 적기 전의 허락, `node --require /a/pre.js /a/main.js`처럼 열쇠가 실제로 실행한 스크립트를 가리키지 않던 허락)은 직접 허락으로만 쓴다.
//   해석기가 아닌 프로그램(Claude Code 등)은 표가 필요 없다.
// - 물려받은 허락은 저장하지 않는다: 조상이 실행 중인 동안만 뜻이 있고, 조상의 허락을 취소하면 다음 요청부터 함께 끊긴다.
// - 요청마다 연결한 프로세스가 아직 그 조상의 자손인지(부모 사슬을 다시 걷는다), 조상이 다른 프로그램을 `exec`하지 않았는지(지금 열쇠가 그때와 같은지),
//   사용자가 이 클라이언트를 거부하지 않았는지 다시 본다(`inheritance_holds`, `Agent::still_admitted`). 하나라도 어긋나면 연결을 끊는다.

/// 조상에게서 물려받은 허락.
#[derive(Debug, Clone, PartialEq)]
pub struct Inherited {
    /// 허락을 물려준 조상 프로세스와 그 시작 시각(살아 있는지 요청마다 다시 본다).
    pub root_pid: i32,
    pub root_start: u64,
    /// 물려줄 때 조상의 프로그램 열쇠(`program_key`). 요청마다 지금 열쇠와 견준다: 같은 pid·시작 시각으로 다른 프로그램을 `exec`했으면 다르다.
    pub root_key: String,
    /// 소켓에 붙은 프로세스와 그 시작 시각. 요청마다 이 프로세스가 아직 조상의 자손인지 본다(launchd 밑으로 옮겨 갔으면 끊는다).
    pub conn_pid: i32,
    pub conn_start: u64,
    /// 그 조상에 해당하는 허락 항목의 id와 열쇠, 그 항목의 해석기 스크립트 표(`Approved::root_script`). 요청마다 항목이 그대로인지 본다.
    pub parent_id: String,
    pub parent_key: String,
    pub parent_root_script: Option<String>,
    /// 물려준 프로그램(조상)의 이름표.
    pub root: ProgramLabel,
    /// 연결한 프로세스에서 몇 대 위인가(1 = 부모).
    pub depth: usize,
}

/// 터미널·IDE·세션 관리자·로그인 같은 사람이 아무 프로그램이나 실행하는 곳(서명 식별자의 앞부분). 여기서는 물려주지도, 더 올라가지도 않는다.
const LAUNCHER_IDENTS: &[&str] = &[
    "com.apple.Terminal",
    "com.apple.finder",
    "com.apple.dock",
    "com.apple.loginwindow",
    "com.apple.ScriptEditor",
    "com.apple.Automator",
    "com.apple.shortcuts",
    "com.apple.sshd",
    "com.googlecode.iterm2",
    "dev.warp.",
    "org.alacritty",
    "io.alacritty",
    "net.kovidgoyal.kitty",
    "com.github.wez.wezterm",
    "com.mitchellh.ghostty",
    "co.zeit.hyper",
    "org.tabby",
    "com.microsoft.VSCode",
    "com.vscodium",
    "com.todesktop.230313mzl4w4u92",
    "com.exafunction.windsurf",
    "dev.zed.Zed",
    "com.jetbrains.",
    "com.google.android.studio",
    "com.raycast.macos",
    "com.runningwithcrayons.Alfred",
];
/// 같은 뜻의 실행 파일 이름(서명이 없는 직접 빌드나 Homebrew 판). 소문자로 견준다.
const LAUNCHER_NAMES: &[&str] = &["launchd", "login", "sshd", "sshd-session", "tmux", "screen", "mosh-server", "zellij", "alacritty", "kitty", "wezterm-gui", "ghostty"];
/// 다른 패키지의 코드를 실행해 주는 스크립트(해석기가 실행한 스크립트 파일 이름). 허락돼 있어도 물려주지 않는다(설치 스크립트가 물려받으면 안 된다).
const LAUNCHER_SCRIPTS: &[&str] = &["npm-cli.js", "npx-cli.js", "pnpm.cjs", "pnpm.mjs", "pnpm.js", "pnpx.cjs", "yarn.js", "yarn.cjs", "corepack.cjs", "corepack.js"];

/// 패키지를 받아 그 안의 코드(설치 스크립트 등)를 실행하는 패키지 관리자의 실행 파일·스크립트 이름(소문자, 끝의 버전 숫자는 뗀다: `pip3.12`).
const PACKAGE_RUNNERS: &[&str] = &["npm", "npx", "pnpm", "pnpx", "yarn", "corepack", "bunx", "pip", "pipx", "uv", "uvx"];

/// 패키지 관리자인가: 실행 파일 이름, 해석기가 실행한 스크립트(`node …/npm-cli.js`, `python3 …/bin/pip`), `python -m pip`.
/// 그 아래에서 도는 것은 받은 패키지의 코드라 허락을 물려받지 않는다(여기서 사슬 걷기를 멈춘다).
fn is_package_runner(p: &Proc) -> bool {
    let runner = |name: &str| {
        let name = name.to_ascii_lowercase();
        let bare = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        PACKAGE_RUNNERS.contains(&bare) || LAUNCHER_SCRIPTS.contains(&name.as_str())
    };
    let name = base(&p.path);
    if runner(name) {
        return true;
    }
    is_interpreter(name)
        && match script_in(grammar(name), &p.args) {
            Some(Script::Named(s)) => match s.strip_prefix("-m ") {
                Some(module) => runner(module.split('.').next().unwrap_or(module)),
                None => runner(base(&s)),
            },
            _ => false,
        }
}

/// 터미널·IDE 같은 범용 실행기인가(여기서 사슬 걷기를 멈춘다).
fn is_launcher(p: &Proc) -> bool {
    let name = base(&p.path).to_ascii_lowercase();
    if LAUNCHER_NAMES.contains(&name.as_str()) {
        return true;
    }
    match &p.signer {
        Signer::Team { ident, .. } | Signer::Apple { ident } => LAUNCHER_IDENTS.iter().any(|i| ident.starts_with(i)),
        Signer::Other => false,
    }
}

/// 이 프로세스가 허락을 물려줄 수 있는 종류인가. 애플 플랫폼 프로그램(셸, `env`, `xargs`, `osascript`, Terminal …), 셸, 범용 실행기,
/// 스크립트 파일로 가려지지 않는 해석기(`root_script`: 명령줄 코드, 표준 입력, `-m 모듈`, 하위 명령, 모르는 옵션)와 패키지 실행기는
/// 무엇이든 실행해 주거나 열쇠가 실행하는 코드를 하나로 가리키지 않아 물려주지 않는다. 열쇠에 구분자(` <- `)가 든 것도 견줄 수 없어 뺀다.
/// 해석기 스크립트 파일이 실제로 있는지는 여기서 보지 않는다(`find_inherited_with`가 허락 항목과 맞을 때만 본다).
fn may_pass_on(p: &Proc) -> bool {
    let name = base(&p.path);
    if matches!(p.signer, Signer::Apple { .. }) || PASS_THROUGH.contains(&name) || is_launcher(p) {
        return false;
    }
    if is_interpreter(name) && root_script(p).is_none() {
        return false;
    }
    !program_key(p).contains(" <- ")
}

/// 허락을 물려줄 수 있으면 이 프로세스의 프로그램 열쇠(파일이 있는지는 보지 않는다).
fn root_key(p: &Proc) -> Option<String> {
    may_pass_on(p).then(|| program_key(p))
}

/// 파일이 있는가(해석기 스크립트). 읽을 수 없으면 없는 것으로 본다.
fn file_exists(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// 프로그램 열쇠가 `program`이고 허락을 물려줄 수 있는 허락 항목. 항목의 열쇠에 구분자가 정확히 하나라 `연결한 프로그램 <- 요청한 프로그램`으로
/// 하나로만 읽히는 것만 본다. 해석기 조상(`script`가 그 스크립트)은 허락할 때 같은 스크립트를 엄격하게 읽었다는 표가 있는 항목만,
/// 해석기가 아닌 조상(`script`가 None)은 표가 없는 항목만 맞는다.
fn approved_program<'a>(store: &'a Store, program: &str, script: Option<&str>) -> Option<&'a Approved> {
    let suffix = format!(" <- {program}");
    store.clients.iter().find(|c| c.key.ends_with(&suffix) && c.key.matches(" <- ").count() == 1 && c.root_script.as_deref() == script)
}

/// 프로세스 사슬(`chain`이 읽은 것: 연결한 프로세스, 부모, …)에서 허락을 물려줄 조상을 찾는다. 가까운 조상부터 보고,
/// 범용 실행기(`is_launcher`)나 패키지 관리자(`is_package_runner`)를 만나면 거기서 멈춘다. 연결한 프로세스 자신은 보지 않는다(그것은 `identify`의 허락으로 본다).
/// 조상이 살아 있는지는 여기서 보지 않는다: 쓰는 쪽이 `inheritance_holds`로 확인한다. 해석기 조상은 스크립트 파일이 실제로 있어야 한다.
pub fn find_inherited(chain: &[Proc], store: &Store) -> Option<Inherited> {
    find_inherited_with(chain, store, file_exists)
}

/// `find_inherited`의 판단 부분(시험이 가짜 파일 확인을 넣는다). 파일은 허락 항목과 열쇠가 맞은 해석기 조상만 확인한다.
pub fn find_inherited_with(chain: &[Proc], store: &Store, is_file: impl Fn(&str) -> bool) -> Option<Inherited> {
    let conn = chain.first()?;
    for (depth, p) in chain.iter().enumerate().skip(1) {
        if p.pid <= 1 || is_launcher(p) || is_package_runner(p) {
            return None;
        }
        let Some(key) = root_key(p) else { continue };
        let script = root_script(p);
        let Some(a) = approved_program(store, &key, script.as_deref()) else { continue };
        if script.is_some_and(|s| !is_file(&s)) {
            continue;
        }
        return Some(Inherited {
            root_pid: p.pid,
            root_start: p.start,
            root_key: key,
            conn_pid: conn.pid,
            conn_start: conn.start,
            parent_id: a.id.clone(),
            parent_key: a.key.clone(),
            parent_root_script: a.root_script.clone(),
            root: label(p),
            depth,
        });
    }
    None
}

/// 물려받은 허락의 바탕이 지금도 그대로인가: 연결한 프로세스가 같은 시작 시각으로 살아 있고 아직 물려준 조상의 자손이며,
/// 조상이 같은 시작 시각으로 살아 있고 지금 실행 중인 코드의 열쇠(서명·경로·스크립트)가 물려줄 때와 같다(다른 프로그램을 `exec`하지 않았다).
/// 요청마다 부른다(부모 pid와 시작 시각, 조상 하나의 서명·argv를 읽는 가벼운 커널 호출뿐이다).
pub fn inheritance_holds(i: &Inherited) -> bool {
    inheritance_holds_with(i, inspect, bsd_of)
}

/// `inheritance_holds`의 판단 부분. `look`은 프로세스 하나를 읽고, `bsd`는 (부모 pid, 시작 시각)을 읽는다.
pub fn inheritance_holds_with(i: &Inherited, look: impl Fn(i32) -> Option<Proc>, bsd: impl Fn(i32) -> Option<(i32, u64)>) -> bool {
    if !descends_with(i.conn_pid, i.conn_start, i.root_pid, i.root_start, &bsd) {
        return false;
    }
    let same_code = look(i.root_pid).is_some_and(|p| p.start == i.root_start && root_key(&p).as_deref() == Some(i.root_key.as_str()));
    // 조상을 읽는 사이 끝나고 pid가 재사용되지 않았는지 한 번 더 본다
    same_code && bsd(i.root_pid).is_some_and(|(_, s)| s == i.root_start)
}

/// `conn`(시작 시각 `conn_start`)이 지금 `root`(시작 시각 `root_start`)의 자손인가. 부모 pid를 따라 올라가며, 부모가 자식보다 늦게 시작했으면
/// (pid 재사용) 거기서 멈춘다. 부모가 끝나 launchd(1)로 옮겨 갔으면 닿지 못한다.
fn descends_with(conn: i32, conn_start: u64, root: i32, root_start: u64, bsd: &impl Fn(i32) -> Option<(i32, u64)>) -> bool {
    if conn_start == 0 || root_start == 0 || conn == root {
        return false;
    }
    let Some((mut parent, start)) = bsd(conn) else { return false };
    if start != conn_start {
        return false;
    }
    let mut child_start = conn_start;
    for _ in 0..MAX_DEPTH {
        if parent <= 1 {
            return false;
        }
        let Some((next, start)) = bsd(parent) else { return false };
        if start == 0 || start > child_start {
            return false;
        }
        if parent == root {
            return start == root_start;
        }
        child_start = start;
        parent = next;
    }
    false
}

/// 물려받은 연결이 지금도 허락돼 있는가(요청마다): 물려받기가 켜져 있고, 물려준 허락이 남아 있고, 사용자가 이 클라이언트를 거부하지 않았고,
/// 물려받은 바탕(`holds`, 보통 `inheritance_holds`)이 그대로다. 거부는 이번 실행에서 같은 열쇠의 다른 연결에 대한 확인 창에서 나올 수 있다.
/// 물려준 허락 항목은 해석기 스크립트 표까지 그대로여야 한다(취소한 뒤 표 없이 다시 허락했으면 더는 물려주지 않는다).
pub fn inherited_still_ok(enabled: bool, store: &Store, recently_declined: bool, i: &Inherited, holds: impl FnOnce(&Inherited) -> bool) -> bool {
    let parent_holds = store.clients.iter().any(|a| a.key == i.parent_key && a.root_script == i.parent_root_script);
    enabled && parent_holds && !recently_declined && holds(i)
}

// ---- 허락 목록 ----

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Store {
    #[serde(default)]
    pub clients: Vec<Approved>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Approved {
    pub id: String,
    pub key: String,
    pub program: String,
    #[serde(default)]
    pub program_path: String,
    pub connector: String,
    pub approved_at: u64,
    /// 허락한 프로그램이 해석기이고, 허락할 때 그 명령줄을 문법대로 엄격하게 읽은 스크립트가 열쇠의 스크립트와 같았으면 그 스크립트(`approval_root`).
    /// 해석기 허락은 이 값이 있어야 허락을 물려준다. 이 값이 생기기 전의 허락에는 없다(직접 허락으로만 쓴다).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_script: Option<String>,
}

impl Store {
    /// 읽지 못하면(없음, 깨짐) 빈 목록: 아무도 허락받지 않은 것으로 본다.
    pub fn load(path: &Path) -> Store {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// 0600 권한으로 임시 파일에 쓴 뒤 바꿔 넣는다.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(self).unwrap_or_default().as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }

    pub fn approved(&self, key: &str) -> bool {
        self.clients.iter().any(|c| c.key == key)
    }

    pub(crate) fn add(&mut self, c: &ClientId, now: u64) {
        self.add_root(c, now, None);
    }

    /// 허락을 더한다. `root_script`는 허락한 해석기 프로그램의 엄격하게 읽은 스크립트(`approval_root`)다. 이미 있으면 그대로 둔다.
    pub(crate) fn add_root(&mut self, c: &ClientId, now: u64, root_script: Option<String>) {
        if !self.approved(&c.key) {
            self.clients.push(Approved {
                id: c.id.clone(),
                key: c.key.clone(),
                program: c.program.name.clone(),
                program_path: c.program.path.clone(),
                connector: c.connector.name.clone(),
                approved_at: now,
                root_script,
            });
        }
    }
}

/// 목록에서 `which`가 가리키는 허락을 빼고 뺀 항목을 돌려준다. `which`는 id(앞부분만 줘도 된다) 또는 `all`. 아무것도 바꾸지 못하면 목록은 그대로다.
pub fn take_revoked(store: &mut Store, which: &str) -> Result<Vec<Approved>, String> {
    let q = which.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Err("give a client id (see `tabripple clients`) or all".into());
    }
    let matching = store.clients.iter().filter(|c| q == "all" || c.id.starts_with(&q)).count();
    if q != "all" && matching > 1 {
        return Err(format!("{matching} clients start with {q:?}; give more characters"));
    }
    if matching == 0 {
        return Err(format!("no approved client with id {q:?}"));
    }
    let (gone, keep): (Vec<Approved>, Vec<Approved>) = store.clients.drain(..).partition(|c| q == "all" || c.id.starts_with(&q));
    store.clients = keep;
    Ok(gone)
}

/// 허락 파일에서 직접 취소한다(설정 잠금이 없는 라이브러리·시험용). 앱은 기록한 목록을 기준으로 하므로 `Agent::revoke_clients`를 쓴다.
pub fn revoke(path: &Path, which: &str) -> Result<Vec<Approved>, String> {
    let mut store = Store::load(path);
    let gone = take_revoked(&mut store, which)?;
    store.save(path).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(gone)
}

/// 연결을 어떻게 다룰지.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// 실행 중인 조상의 허락을 물려받아 묻지 않고 받는다(저장하지 않는다).
    Inherit,
    /// 묻지 않고 거부한다(이유).
    Deny(String),
    /// 사용자에게 묻는다.
    Ask,
}

fn decline_message(remaining: Duration) -> String {
    let minutes = remaining.as_nanos().div_ceil(Duration::from_secs(60).as_nanos());
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    format!("the user declined this client in TabRipple Desktop; try again in {minutes} {unit} to be asked again")
}

/// 순수 판단: 허락 목록에 있으면 허용, 사용자가 거부한 뒤 10분이 지나지 않았으면 거부, 실행 중인 조상의 허락을 물려받을 수 있으면(`inherited`) 물려받아 허용,
/// 물을 길이 없으면 거부, 기다리는 클라이언트가 너무 많거나 같은 클라이언트에게 1분 안에 이미 물었으면(`recently_asked`) 거부, 아니면 묻는다.
/// 직접 거부한 뒤 10분 동안은 조상이 허락돼 있어도 물려받지 않는다.
/// `pending_has_key`이면 이미 같은 클라이언트를 묻는 중이라 그 대답을 함께 기다린다(`Ask`).
#[allow(clippy::too_many_arguments)]
pub fn decide(store: &Store, decline_remaining: Option<Duration>, key: &str, inherited: bool, can_ask: bool, pending: usize, pending_has_key: bool, recently_asked: bool) -> Decision {
    if store.approved(key) {
        return Decision::Allow;
    }
    if let Some(remaining) = decline_remaining {
        return Decision::Deny(decline_message(remaining));
    }
    if inherited {
        return Decision::Inherit;
    }
    if !can_ask {
        return Decision::Deny("this client is not approved and TabRipple Desktop cannot show an approval dialog".into());
    }
    if !pending_has_key && recently_asked {
        return Decision::Deny("TabRipple Desktop asked about this client a moment ago and got no answer; try again in a minute".into());
    }
    if !pending_has_key && pending >= MAX_PENDING {
        return Decision::Deny("too many clients are waiting for approval; try again later".into());
    }
    Decision::Ask
}

/// 서버 쪽 페어링 상태(실행 동안만).
pub struct Pairing {
    path: PathBuf,
    declined_until: Mutex<HashMap<String, Instant>>,
    /// 묻는 중인 클라이언트 → 대답을 기다리는 연결들.
    pending: Mutex<HashMap<String, tokio::sync::watch::Sender<Option<Answer>>>>,
    /// 클라이언트마다 확인 창을 마지막으로 띄운 때(1분에 한 번까지만 묻는다). 실행 동안만.
    asked_at: Mutex<HashMap<String, Instant>>,
    /// 지금 열려 있는, 허락을 물려받은 연결(연결 번호 → 내용). `tabripple clients`가 보여 준다. 저장하지 않는다.
    live: Mutex<HashMap<u64, LiveInherited>>,
    next_live: std::sync::atomic::AtomicU64,
}

/// 허락을 물려받아 열려 있는 연결 하나(`tabripple clients`에 보이는 내용).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveInherited {
    /// 이 연결의 클라이언트 id(물려받았으므로 허락 목록에는 없다).
    pub id: String,
    pub program: String,
    pub connector: String,
    /// 물려준 허락 항목의 id와 프로그램 이름.
    pub inherited_from: String,
    pub parent_program: String,
    /// 물려준 조상 프로세스. 이 프로세스가 끝나면 물려받은 허락도 끝난다.
    pub parent_pid: i32,
    pub since: u64,
    /// 이 연결의 클라이언트 열쇠(거부했는지 본다)와 물려받은 내용(아직 유효한지 본다).
    #[serde(skip)]
    pub(crate) client_key: String,
    #[serde(skip)]
    pub(crate) grant: Option<Inherited>,
}

impl Pairing {
    pub fn new(dir: &Path) -> Pairing {
        Pairing {
            path: dir.join(STORE_FILE),
            declined_until: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            asked_at: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            next_live: std::sync::atomic::AtomicU64::new(1),
        }
    }

    fn record_decline(&self, key: String, now: Instant) {
        let mut declines = self.declined_until.lock().unwrap();
        declines.retain(|_, until| *until > now);
        declines.insert(key, now + DECLINE_COOLDOWN);
    }

    fn decline_remaining(&self, key: &str, now: Instant) -> Option<Duration> {
        self.declined_until.lock().unwrap().get(key).filter(|&&until| until > now).map(|&until| until - now)
    }

    pub fn store_path(&self) -> &Path {
        &self.path
    }
}

/// 서버가 연결마다 받는 결과.
pub enum Admission {
    Allowed,
    /// 실행 중인 조상의 허락을 물려받았다. 요청마다 `Agent::still_admitted`로 다시 본다.
    Inherited(Inherited),
    Denied(String),
}

/// 물려받은 연결이 열려 있는 동안 `tabripple clients`에 보이게 하는 표. 연결이 끝나면(값이 사라지면) 목록에서 빠진다.
pub(crate) struct LiveGuard {
    agent: std::sync::Arc<crate::agent::Agent>,
    serial: u64,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.agent.pairing.live.lock().unwrap().remove(&self.serial);
    }
}

impl crate::agent::Agent {
    /// 허락을 물려받을 수 있는가(설정이 켜져 있고, 사슬에 허락한 프로그램이 실행 중이다). 물려줄 조상이 그때 본 그 프로세스로 지금도 살아 있어야 한다.
    fn inheritable(&self, chain: &[Proc], store: &Store) -> Option<Inherited> {
        if !self.settings().inherit_clients {
            return None;
        }
        find_inherited(chain, store).filter(inheritance_holds)
    }

    /// 이 연결이 지금도 허락돼 있는가(요청마다 부른다). 물려받은 연결은 설정이 켜져 있고, 물려준 허락이 남아 있고, 사용자가 이 클라이언트를 거부하지 않았고,
    /// 연결한 프로세스가 아직 물려준 조상의 자손이며 그 조상이 같은 프로그램으로 실행 중이어야 한다(`inherited_still_ok`).
    pub(crate) fn still_admitted(&self, c: &ClientId, inherited: Option<&Inherited>) -> bool {
        match inherited {
            None => self.client_approved(&c.key),
            Some(i) => {
                let recently_declined = self.pairing.decline_remaining(&c.key, Instant::now()).is_some();
                inherited_still_ok(self.settings().inherit_clients, &self.effective_store(), recently_declined, i, inheritance_holds)
            }
        }
    }

    /// 물려받은 연결을 목록에 올린다(돌려준 값이 사라질 때 빠진다).
    pub(crate) fn track_inherited(self: &std::sync::Arc<Self>, c: &ClientId, i: &Inherited) -> LiveGuard {
        let serial = self.pairing.next_live.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let parent_program = self.effective_store().clients.iter().find(|a| a.key == i.parent_key).map(|a| a.program.clone()).unwrap_or_else(|| i.root.name.clone());
        let entry = LiveInherited {
            id: c.id.clone(),
            program: c.program.name.clone(),
            connector: c.connector.name.clone(),
            inherited_from: i.parent_id.clone(),
            parent_program,
            parent_pid: i.root_pid,
            since: tabripple_core::util::now_ms(),
            client_key: c.key.clone(),
            grant: Some(i.clone()),
        };
        self.pairing.live.lock().unwrap().insert(serial, entry);
        LiveGuard { agent: self.clone(), serial }
    }

    /// 물려받은 허락으로 들인 연결을 동작 기록(`agent.log`)에 남긴다: 이 클라이언트와 물려준 조상의 정체만 적고 주소·값은 적지 않는다.
    fn log_inherited(&self, c: &ClientId, i: &Inherited) {
        self.record_event(
            INHERIT_EVENT,
            serde_json::json!({
                "client": c.id, "program": c.program.name, "connector": c.connector.name,
                "inherited_from": i.parent_id, "parent_program": i.root.name, "parent_signature": i.root.signature, "parent_path": i.root.path,
                "parent_pid": i.root_pid, "depth": i.depth,
            }),
        );
    }

    /// 지금 열려 있고 아직 유효한 물려받은 연결들(같은 클라이언트의 연결 여럿은 하나로). 설정을 껐거나, 물려준 허락을 취소했거나, 사용자가 거부했거나,
    /// 조상이 끝났거나 바뀌었거나 연결한 프로세스가 조상을 떠난 것은 뺀다(요청마다 보는 `still_admitted`와 같은 기준).
    pub fn inherited_clients(&self) -> Vec<LiveInherited> {
        if !self.settings().inherit_clients {
            return Vec::new();
        }
        let store = self.effective_store();
        let live: Vec<LiveInherited> = self.pairing.live.lock().unwrap().values().cloned().collect();
        let now = Instant::now();
        let mut out: Vec<LiveInherited> = live.into_iter().filter(|l| {
            let recently_declined = self.pairing.decline_remaining(&l.client_key, now).is_some();
            l.grant.as_ref().is_some_and(|g| inherited_still_ok(true, &store, recently_declined, g, inheritance_holds))
        }).collect();
        out.sort_by_key(|l| l.since);
        let mut seen = HashSet::new();
        out.retain(|l| seen.insert((l.id.clone(), l.parent_pid)));
        out
    }

    /// 확인 창에서 허용한 클라이언트를 목록에 더하고 해석기 스크립트 표(`approval_root`)를 함께 적는다(읽기부터 기록까지 한 거래).
    fn approve_client_root(&self, c: &ClientId, now: u64, root: Option<String>) {
        if root.is_none() {
            return self.approve_client(c, now);
        }
        let saved = crate::lock::update_clients(self.pairing.store_path(), self.sealer(), |store| {
            store.add_root(c, now, root);
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
        if let Err(e) = saved {
            tabripple_core::trace::log(format!("agent: could not save client approval: {e}"));
        }
    }

    /// 연결한 클라이언트를 들일지 정한다. 물어야 하면 `waiting`을 먼저 부르고(클라이언트에게 "앱에서 허용을 기다린다"를 알린다) 대답을 기다린다.
    /// `chain`은 연결할 때 읽은 프로세스 사슬이다(허락을 물려줄 조상을 찾는다).
    pub(crate) async fn admit(self: &std::sync::Arc<Self>, c: &ClientId, chain: &[Proc], waiting: impl FnOnce()) -> Admission {
        let pairing = &self.pairing;
        let store = self.effective_store();
        // 프로세스 정보를 읽는 일은 잠금 밖에서 한다
        let inherited = if store.approved(&c.key) { None } else { self.inheritable(chain, &store) };
        // 허용하면 허락 항목에 함께 적는 해석기 스크립트 표(물려줄 수 있는 해석기 허락인지). 확인 창에 보인 그 프로세스의 명령줄로 정한다
        let root = approval_root(chain);
        let mut rx = {
            let mut pending = pairing.pending.lock().unwrap();
            let decline_remaining = pairing.decline_remaining(&c.key, Instant::now());
            let mut asked_at = pairing.asked_at.lock().unwrap();
            let min_gap = self.prompt_timing().min_gap;
            let recently_asked = asked_at.get(&c.key).is_some_and(|t| t.elapsed() < min_gap);
            match decide(&store, decline_remaining, &c.key, inherited.is_some(), self.has_approver(), pending.len(), pending.contains_key(&c.key), recently_asked) {
                Decision::Allow => return Admission::Allowed,
                Decision::Inherit => {
                    let i = inherited.expect("decide returns Inherit only when inherited is set");
                    self.log_inherited(c, &i);
                    return Admission::Inherited(i);
                }
                Decision::Deny(why) => return Admission::Denied(why),
                Decision::Ask => {}
            }
            if let Some(prompt) = pending.get(&c.key) {
                prompt.subscribe()
            } else {
                // 이 프로그램에 확인 창을 띄운 때를 적는다(오래된 기록은 정리한다)
                asked_at.retain(|_, t| t.elapsed() < min_gap);
                asked_at.insert(c.key.clone(), std::time::Instant::now());
                let (tx, rx) = tokio::sync::watch::channel(None);
                pending.insert(c.key.clone(), tx.clone());
                let (agent, client) = (self.clone(), c.clone());
                tokio::spawn(async move { agent.ask_client(client, root, tx).await });
                rx
            }
        };
        let _pause = crate::server::compact::pause_for_approval();
        waiting();
        let answer = rx.wait_for(Option::is_some).await.ok().and_then(|v| *v).unwrap_or(Answer::NoAnswer);
        match answer {
            Answer::Yes => Admission::Allowed,
            Answer::NoAnswer => Admission::Denied("nobody answered the approval dialog in TabRipple Desktop; connect again to be asked again".into()),
            Answer::No => Admission::Denied(decline_message(DECLINE_COOLDOWN)),
        }
    }

    async fn ask_client(&self, c: ClientId, root: Option<String>, tx: tokio::sync::watch::Sender<Option<Answer>>) {
        let pairing = &self.pairing;
        let request = Request::Client { program: c.program.clone(), connector: c.connector.clone() };
        let ask = self.ask_answer(&request);
        tokio::pin!(ask);
        let answer = loop {
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    // Recheck under the registration lock: another connection may have joined.
                    let mut pending = pairing.pending.lock().unwrap();
                    if tx.receiver_count() == 0 {
                        pending.remove(&c.key);
                        return; // Drops the dialog (or its wait for the slot).
                    }
                }
                answer = &mut ask => break answer,
            }
        };
        match answer {
            Answer::Yes => {
                self.approve_client_root(&c, tabripple_core::util::now_ms(), root);
                pairing.asked_at.lock().unwrap().remove(&c.key);
            }
            Answer::No => {
                pairing.record_decline(c.key.clone(), Instant::now());
            }
            Answer::NoAnswer => {}
        }
        pairing.pending.lock().unwrap().remove(&c.key);
        tx.send_replace(Some(answer));
    }
}

// ---- 프로세스 정보(macOS) ----

unsafe extern "C" {
    fn csops(pid: libc::pid_t, ops: u32, useraddr: *mut libc::c_void, usersize: libc::size_t) -> libc::c_int;
    fn csops_audittoken(pid: libc::pid_t, ops: u32, useraddr: *mut libc::c_void, usersize: libc::size_t, token: *const [u32; 8]) -> libc::c_int;
}

/// 감사 토큰(`LOCAL_PEERTOKEN`)의 프로세스가 아직 그 pid로 살아 있는가(pid가 재사용되지 않았는가). 커널이 토큰의 pid 버전까지 맞춰 본다.
pub fn token_alive(token: &[u32; 8], pid: i32) -> bool {
    if token[5] as i32 != pid {
        return false;
    }
    let mut status: u32 = 0;
    // SAFETY: status는 4바이트, token은 8개의 u32다.
    unsafe { csops_audittoken(pid, CS_OPS_STATUS, &mut status as *mut u32 as *mut libc::c_void, 4, token) == 0 }
}

/// 앱(TabRipple Desktop)의 서명 식별자(`build.sh`의 번들 id).
pub const APP_IDENT: &str = "com.tabripple.desktop";
/// 시험 번들(`build.sh --test-switches`)의 서명 식별자. 사용자의 앱과 LaunchServices에서 섞이지 않게 번들 ID가 다르다.
/// 시험 번들은 ad-hoc 서명이라 팀 id가 없으므로, 팀 id가 있는 배포용 `tabripple`은 어차피 이 번들을 앱으로 받아들이지 않는다.
pub const TEST_APP_IDENT: &str = "com.tabripple.desktop.test";

/// 유효한 서명의 (식별자, 팀 id). 서명이 없거나 깨졌으면 None.
pub fn signing_of(pid: i32) -> Option<(String, Option<String>)> {
    let mut status: u32 = 0;
    // SAFETY: status는 4바이트다.
    let r = unsafe { csops(pid, CS_OPS_STATUS, &mut status as *mut u32 as *mut libc::c_void, 4) };
    if r != 0 || status & CS_VALID == 0 {
        return None;
    }
    Some((cs_string(pid, CS_OPS_IDENTITY)?, cs_string(pid, CS_OPS_TEAMID)))
}

/// 클라이언트가 붙은 소켓의 주인이 TabRipple Desktop 앱인가: 서명 식별자가 앱의 것이고, 이 명령이 팀 서명이면 같은 팀이어야 한다.
/// 같은 프로세스(앱 안의 시험)는 믿는다. 아니면 이유(실행 파일 경로 포함)를 돌려준다.
pub fn trusted_server(pid: i32) -> Result<(), String> {
    let me = std::process::id() as i32;
    if pid == me {
        return Ok(());
    }
    let path = path_of(pid).unwrap_or_else(|| "an unknown process".into());
    let theirs = signing_of(pid);
    let my_team = signing_of(me).and_then(|(_, t)| t);
    match theirs {
        Some((ident, team)) if (ident == APP_IDENT || ident == TEST_APP_IDENT) && (my_team.is_none() || team == my_team) => Ok(()),
        Some((ident, team)) => Err(format!("the control socket is owned by {path} (signed {ident}{}), not by TabRipple Desktop", team.map(|t| format!(", team {t}")).unwrap_or_default())),
        None => Err(format!("the control socket is owned by {path}, which has no valid code signature, not by TabRipple Desktop")),
    }
}

const CS_OPS_STATUS: u32 = 0;
const CS_OPS_IDENTITY: u32 = 11;
const CS_OPS_TEAMID: u32 = 14;
const CS_VALID: u32 = 0x0000_0001;
const CS_PLATFORM_BINARY: u32 = 0x0400_0000;

/// `csops`가 돌려주는 글자 덩어리(8바이트 머리 + NUL로 끝나는 글).
fn cs_string(pid: i32, op: u32) -> Option<String> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: buf는 길이만큼 쓸 수 있다.
    let r = unsafe { csops(pid, op, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
    if r != 0 {
        return None;
    }
    let body = buf.get(8..)?;
    let end = body.iter().position(|b| *b == 0).unwrap_or(body.len());
    let s = String::from_utf8_lossy(&body[..end]).into_owned();
    (!s.is_empty()).then_some(s)
}

fn signer_of(pid: i32) -> Signer {
    let mut status: u32 = 0;
    // SAFETY: status는 4바이트다.
    let r = unsafe { csops(pid, CS_OPS_STATUS, &mut status as *mut u32 as *mut libc::c_void, 4) };
    if r != 0 || status & CS_VALID == 0 {
        return Signer::Other;
    }
    let ident = cs_string(pid, CS_OPS_IDENTITY);
    if let (Some(team), Some(ident)) = (cs_string(pid, CS_OPS_TEAMID), ident.clone()) {
        return Signer::Team { team, ident };
    }
    match ident {
        Some(ident) if status & CS_PLATFORM_BINARY != 0 => Signer::Apple { ident },
        _ => Signer::Other,
    }
}

fn path_of(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: buf는 길이만큼 쓸 수 있다.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// (부모 pid, 시작한 때(마이크로초)). 이미 끝났으면 None.
fn bsd_of(pid: i32) -> Option<(i32, u64)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: info는 그 크기만큼 쓸 수 있다.
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
    (n == size).then(|| (info.pbi_ppid as i32, info.pbi_start_tvsec.saturating_mul(1_000_000).saturating_add(info.pbi_start_tvusec)))
}

/// `pid`가 아직 살아 있고 그때 본 그 프로세스인가(같은 시작 시각: pid가 재사용되지 않았다).
pub fn still_running(pid: i32, start: u64) -> bool {
    start != 0 && pid > 1 && bsd_of(pid).is_some_and(|(_, s)| s == start)
}

/// argv(`KERN_PROCARGS2`: argc, 실행 경로, NUL 채움, argv…).
fn args_of(pid: i32) -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: 크기만 묻는다.
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 || size < 4 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size];
    // SAFETY: buf는 size만큼 쓸 수 있다.
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr() as *mut libc::c_void, &mut size, std::ptr::null_mut(), 0) } != 0 {
        return Vec::new();
    }
    parse_procargs(&buf[..size.min(buf.len())])
}

/// `KERN_PROCARGS2` 덩어리에서 argv만 꺼낸다(순수).
pub fn parse_procargs(buf: &[u8]) -> Vec<String> {
    if buf.len() < 4 {
        return Vec::new();
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).max(0) as usize;
    let mut rest = &buf[4..];
    // 실행 경로와 그 뒤의 NUL 채움을 건너뛴다
    let Some(end) = rest.iter().position(|b| *b == 0) else { return Vec::new() };
    rest = &rest[end..];
    let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    rest = &rest[start..];
    rest.split(|b| *b == 0).take(argc.min(64)).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

/// 프로세스 하나의 정보. 이미 끝났으면 None.
pub fn inspect(pid: i32) -> Option<Proc> {
    let path = path_of(pid)?;
    let (ppid, start) = bsd_of(pid).unwrap_or((0, 0));
    Some(Proc { pid, ppid, signer: signer_of(pid), args: args_of(pid), path, start })
}

/// `pid`부터 조상을 따라 올라간 사슬(launchd 앞에서 멈춘다).
/// 부모를 읽는 사이 부모가 끝나고 그 pid를 다른 프로세스가 받았으면 남의 프로세스를 조상으로 잘못 읽는다. 그래서 한 단계마다
/// 부모가 자식보다 늦게 시작하지 않았는지, 부모를 읽은 뒤에도 자식의 부모가 그대로인지(부모가 끝나면 자식은 launchd로 옮겨 간다) 보고, 어긋나면 거기서 멈춘다.
pub fn chain(pid: i32) -> Vec<Proc> {
    chain_with(pid, inspect, |pid| bsd_of(pid).map(|(ppid, _)| ppid))
}

/// `chain`의 판단 부분(시험이 가짜 프로세스 표를 넣는다). `look`은 프로세스 하나를 읽고, `parent_now`는 지금의 부모 pid를 다시 읽는다.
pub fn chain_with(pid: i32, look: impl Fn(i32) -> Option<Proc>, parent_now: impl Fn(i32) -> Option<i32>) -> Vec<Proc> {
    let mut out: Vec<Proc> = Vec::new();
    let mut cur = pid;
    while cur > 1 && out.len() < MAX_DEPTH {
        let Some(p) = look(cur) else { break };
        if let Some(child) = out.last() {
            let reused = p.start == 0 || child.start == 0 || p.start > child.start;
            if reused || parent_now(child.pid) != Some(p.pid) {
                break;
            }
        }
        cur = p.ppid;
        out.push(p);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, path: &str, signer: Signer, args: &[&str]) -> Proc {
        Proc { pid, ppid: pid - 1, path: path.into(), signer, args: args.iter().map(|s| s.to_string()).collect(), start: 1 }
    }

    fn team(ident: &str) -> Signer {
        Signer::Team { team: "Q6L2SF6YDW".into(), ident: ident.into() }
    }

    fn apple(ident: &str) -> Signer {
        Signer::Apple { ident: ident.into() }
    }

    const TR: &str = "/Users/me/bin/tabripple";

    #[test]
    fn mcp_and_shell_launched_cli_are_the_same_client() {
        let claude = p(100, "/Users/me/.local/share/claude/versions/2.1.3", team("com.anthropic.claude-code"), &["claude"]);
        let mcp = identify(&[p(200, TR, Signer::Other, &["tabripple", "mcp"]), claude.clone()]).unwrap();
        let via_bash = identify(&[p(300, TR, Signer::Other, &["tabripple", "tabs"]), p(250, "/bin/zsh", apple("com.apple.zsh"), &["zsh", "-c", "tabripple tabs"]), claude.clone()]).unwrap();
        assert_eq!(mcp.key, via_bash.key);
        assert_eq!(mcp.id.len(), 8);
        // 업데이트로 경로가 바뀌어도 서명이 같으면 같은 클라이언트다
        let updated = p(100, "/Users/me/.local/share/claude/versions/2.2.0", team("com.anthropic.claude-code"), &["claude"]);
        assert_eq!(identify(&[p(200, TR, Signer::Other, &["tabripple", "mcp"]), updated]).unwrap().key, mcp.key);
        assert_eq!(mcp.program.name, "claude");
        assert!(mcp.program.signature.contains("Q6L2SF6YDW"));
    }

    /// 허락은 프로그램 단위지만 "지금 탭"의 열쇠(세션)는 프로그램의 한 실행이다: MCP와 셸이 부른 명령은 한 세션, 같은 프로그램을 따로 띄운 실행은 다른 세션이다.
    #[test]
    fn sessions_follow_the_running_program_not_the_connection() {
        let claude = |pid: i32| p(pid, "/c/claude", team("com.anthropic.claude-code"), &["claude"]);
        let mcp = identify(&[p(200, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]).unwrap();
        let via_bash = identify(&[p(300, TR, Signer::Other, &["tabripple", "tabs"]), p(250, "/bin/zsh", apple("com.apple.zsh"), &["zsh", "-c", "tabripple tabs"]), claude(100)]).unwrap();
        let again = identify(&[p(301, TR, Signer::Other, &["tabripple", "snapshot"]), p(251, "/bin/zsh", apple("com.apple.zsh"), &["zsh", "-c", "tabripple snapshot"]), claude(100)]).unwrap();
        assert_eq!(mcp.session, via_bash.session);
        assert_eq!(via_bash.session, again.session, "every command of one program run shares its session");
        let second_run = identify(&[p(400, TR, Signer::Other, &["tabripple", "mcp"]), claude(500)]).unwrap();
        assert_eq!(second_run.key, mcp.key, "the same program keeps one approval");
        assert_ne!(second_run.session, mcp.session, "but another run of it is another session");
        let codex = identify(&[p(200, TR, Signer::Other, &["tabripple"]), p(100, "/c/codex", Signer::Team { team: "2DC432GLL2".into(), ident: "codex".into() }, &["codex"])]).unwrap();
        assert_ne!(codex.session, mcp.session);
    }

    #[test]
    fn different_programs_and_different_connectors_are_different_clients() {
        let claude = p(100, "/c/claude", team("com.anthropic.claude-code"), &["claude"]);
        let codex = p(100, "/c/codex", Signer::Team { team: "2DC432GLL2".into(), ident: "codex".into() }, &["codex"]);
        let a = identify(&[p(200, TR, Signer::Other, &["tabripple"]), claude.clone()]).unwrap();
        let b = identify(&[p(200, TR, Signer::Other, &["tabripple"]), codex]).unwrap();
        let other_bin = identify(&[p(200, "/tmp/evil/tabripple", Signer::Other, &["tabripple"]), claude]).unwrap();
        assert_ne!(a.key, b.key);
        assert_ne!(a.key, other_bin.key, "a copied connector at another path must ask again");
    }

    #[test]
    fn interpreters_are_told_apart_by_their_script() {
        let node = |script: &str| p(100, "/usr/local/bin/node", Signer::Other, &["node", "--no-warnings", script, "mcp"]);
        let a = identify(&[p(200, TR, Signer::Other, &["tabripple"]), node("/g/@anthropic-ai/claude-code/cli.js")]).unwrap();
        let b = identify(&[p(200, TR, Signer::Other, &["tabripple"]), node("/tmp/postinstall.js")]).unwrap();
        assert_ne!(a.key, b.key);
        assert!(a.program.name.contains("cli.js"));
        assert_eq!(script_of(&["python3".into(), "-m".into(), "pkg.tool".into()]), Some("-m pkg.tool".into()));
        assert_eq!(script_of(&["node".into(), "-e".into(), "x".into()]), Some("(inline code)".into()));
        assert_eq!(script_of(&["node".into()]), None);
        assert!(is_interpreter("python3.12") && is_interpreter("node") && !is_interpreter("nodemon") && !is_interpreter("zsh"));
    }

    #[test]
    fn a_terminal_user_is_identified_by_the_terminal_app() {
        let chain = [
            p(300, TR, Signer::Other, &["tabripple", "tabs"]),
            p(299, "/bin/zsh", apple("com.apple.zsh"), &["-zsh"]),
            p(298, "/usr/bin/login", apple("com.apple.login"), &["login", "-pf", "me"]),
            p(297, "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal", apple("com.apple.Terminal"), &["Terminal"]),
        ];
        let c = identify(&chain).unwrap();
        assert!(c.key.ends_with("apple:com.apple.Terminal"), "{}", c.key);
        // 셸만 있는 사슬(launchd가 띄운 셸)은 마지막 셸을 프로그램으로 본다
        let only_shell = identify(&[p(300, TR, Signer::Other, &["tabripple"]), p(299, "/bin/sh", apple("com.apple.sh"), &["sh"])]).unwrap();
        assert!(only_shell.key.ends_with("apple:com.apple.sh"));
        let alone = identify(&[p(300, TR, Signer::Other, &["tabripple"])]).unwrap();
        assert!(alone.key.ends_with("(none)"));
        assert!(identify(&[]).is_none());
    }

    #[test]
    fn decisions_follow_the_store_and_session_denials() {
        let c = identify(&[p(2, TR, Signer::Other, &["tabripple"])]).unwrap();
        let mut store = Store::default();
        assert_eq!(decide(&store, None, &c.key, false, true, 0, false, false), Decision::Ask);
        assert!(matches!(decide(&store, None, &c.key, false, false, 0, false, false), Decision::Deny(_)), "without a dialog nobody new gets in");
        assert!(matches!(decide(&store, None, &c.key, false, true, MAX_PENDING, false, false), Decision::Deny(_)));
        assert_eq!(decide(&store, None, &c.key, false, true, MAX_PENDING, true, false), Decision::Ask, "a second connection waits for the same answer");
        // 1분 안에 이미 물었으면 다시 묻지 않지만, 지금 묻는 중이면 그 대답을 함께 기다린다
        assert!(matches!(decide(&store, None, &c.key, false, true, 0, false, true), Decision::Deny(_)), "at most one prompt per client per minute");
        assert_eq!(decide(&store, None, &c.key, false, true, 1, true, true), Decision::Ask);
        // 물려받을 수 있으면 묻지 않고 받는다(물을 길이 없거나 기다리는 클라이언트가 많아도). 사용자가 직접 거부한 클라이언트는 물려받지 않는다
        assert_eq!(decide(&store, None, &c.key, true, false, MAX_PENDING, false, true), Decision::Inherit);
        assert!(matches!(decide(&store, Some(DECLINE_COOLDOWN), &c.key, true, true, 0, false, false), Decision::Deny(_)), "the user's own denial beats inheritance");
        store.add(&c, 1);
        assert_eq!(decide(&store, None, &c.key, false, false, 0, false, true), Decision::Allow);
        assert_eq!(decide(&store, None, &c.key, true, false, 0, false, true), Decision::Allow, "a saved approval stays an approval, not an inheritance");
    }

    #[test]
    fn a_declined_client_is_asked_again_after_ten_minutes() {
        let pairing = Pairing::new(Path::new("."));
        let store = Store::default();
        let key = "new client";
        let now = Instant::now();
        pairing.record_decline(key.into(), now);
        let retry = |after| decide(&store, pairing.decline_remaining(key, now + after), key, false, true, 0, false, false);
        assert!(matches!(retry(Duration::from_secs(599)), Decision::Deny(_)));
        assert_eq!(retry(Duration::from_secs(600)), Decision::Ask);
    }

    // ---- 허락 물려받기 ----

    const CLAUDE: &str = "/Users/me/.local/share/claude/versions/2.1.3";

    fn claude(pid: i32) -> Proc {
        p(pid, CLAUDE, team("com.anthropic.claude-code"), &["claude"])
    }

    fn zsh(pid: i32) -> Proc {
        p(pid, "/bin/zsh", apple("com.apple.zsh"), &["zsh", "-c", "x"])
    }

    fn node(pid: i32, script: &str) -> Proc {
        p(pid, "/opt/homebrew/bin/node", Signer::Other, &["node", script])
    }

    /// 프로세스들을 부모 사슬로 잇는다(앞이 자식). 시작 시각은 부모일수록 이르다.
    fn linked(mut procs: Vec<Proc>) -> Vec<Proc> {
        let n = procs.len();
        for i in 0..n {
            procs[i].ppid = procs.get(i + 1).map_or(1, |q| q.pid);
            procs[i].start = 1_000 + (n - i) as u64;
        }
        procs
    }

    /// `chain_with`에 넣을 가짜 프로세스 표.
    fn walk(table: &[Proc], from: i32) -> Vec<Proc> {
        let map: HashMap<i32, Proc> = table.iter().map(|q| (q.pid, q.clone())).collect();
        chain_with(from, |pid| map.get(&pid).cloned(), |pid| map.get(&pid).map(|q| q.ppid))
    }

    /// `chain`(접속자, 부모, …)으로 클라이언트를 가려 허락 목록에 넣는다(확인 창에서 허용한 것처럼: `admit`처럼 해석기 스크립트 표도 적는다).
    fn approve(store: &mut Store, chain: &[Proc]) -> ClientId {
        let c = identify(chain).unwrap();
        store.add_root(&c, 1, approval_root(chain));
        c
    }

    #[test]
    fn a_helper_started_by_an_approved_program_inherits_its_approval() {
        // Claude Code가 MCP로 띄운 tabripple을 허용했다
        let mut store = Store::default();
        let parent = approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        // Claude Code의 Bash 도구가 띄운 스크립트가 소켓에 직접 붙는다: 다른 클라이언트라 허락 목록에는 없다
        let helper = linked(vec![node(500, "/Users/me/.claude/skills/blog/scripts/example.mjs"), zsh(400), claude(100)]);
        let c = identify(&helper).unwrap();
        assert!(!store.approved(&c.key), "the helper is a client of its own");
        let i = find_inherited(&helper, &store).expect("inherits from the running Claude Code");
        assert_eq!((i.root_pid, i.parent_id.as_str(), i.parent_key.as_str(), i.depth), (100, parent.id.as_str(), parent.key.as_str(), 2));
        assert_eq!(i.root.name, "claude");
        // 허락한 tabripple 명령을 거쳐 붙어도(스크립트가 tabripple을 실행했다) 같다
        let via_cli = linked(vec![p(600, TR, Signer::Other, &["tabripple", "tabs"]), node(500, "/x/example.mjs"), zsh(400), claude(100)]);
        assert_eq!(find_inherited(&via_cli, &store).map(|i| i.root_pid), Some(100));
        // 허락이 없으면 물려받지 않는다
        assert!(find_inherited(&helper, &Store::default()).is_none());
    }

    #[test]
    fn the_approved_root_may_be_several_generations_up() {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        // claude → zsh → node 빌드 도구 → sh → python 스크립트 → 연결(깊이 5)
        let deep = linked(vec![
            p(900, "/usr/bin/python3", Signer::Other, &["python3", "/x/tool.py"]),
            p(800, "/bin/sh", apple("com.apple.sh"), &["sh", "-c", "python3 /x/tool.py"]),
            node(700, "/x/build.js"),
            zsh(600),
            p(550, "/usr/bin/env", apple("com.apple.env"), &["env"]),
            claude(100),
        ]);
        let i = find_inherited(&deep, &store).expect("inherits through unapproved middle programs");
        assert_eq!((i.root_pid, i.depth), (100, 5));
        // 가장 가까운 허락한 조상이 물려준다
        let codex = p(50, "/c/codex", Signer::Team { team: "2DC432GLL2".into(), ident: "codex".into() }, &["codex"]);
        let codex_key = approve(&mut store, &linked(vec![p(301, TR, Signer::Other, &["tabripple"]), codex.clone()]));
        let nested = linked(vec![node(700, "/x/a.js"), codex, zsh(60), claude(100)]);
        assert_eq!(find_inherited(&nested, &store).map(|i| i.parent_key), Some(codex_key.key));
    }

    #[test]
    fn terminals_shells_and_general_launchers_pass_nothing_on() {
        let mut store = Store::default();
        // 사용자가 터미널에서 tabripple을 실행하고 허용했다(Terminal 허락)
        let term = || p(10, "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal", apple("com.apple.Terminal"), &["Terminal"]);
        let login = || p(20, "/usr/bin/login", apple("com.apple.login"), &["login", "-pf", "me"]);
        approve(&mut store, &linked(vec![p(40, TR, Signer::Other, &["tabripple", "tabs"]), zsh(30), login(), term()]));
        // 같은 터미널에서 실행한 다른 프로그램은 물려받지 못하고 묻는다
        let evil = linked(vec![node(50, "/tmp/node_modules/x/postinstall.js"), p(45, "/opt/homebrew/bin/node", Signer::Other, &["node", "/opt/homebrew/lib/node_modules/npm/bin/npm-cli.js", "install"]), zsh(30), login(), term()]);
        assert!(find_inherited(&evil, &store).is_none(), "an approved terminal is not an inheritance root");
        // 서드파티 터미널(팀 서명)과 셸만 있는 사슬의 셸도 물려주지 않는다
        let iterm = || p(11, "/Applications/iTerm.app/Contents/MacOS/iTerm2", Signer::Team { team: "H7V7XYVQ7D".into(), ident: "com.googlecode.iterm2".into() }, &["iTerm2"]);
        approve(&mut store, &linked(vec![p(41, TR, Signer::Other, &["tabripple"]), zsh(31), iterm()]));
        assert!(find_inherited(&linked(vec![node(51, "/tmp/a.js"), zsh(31), iterm()]), &store).is_none());
        approve(&mut store, &linked(vec![p(42, TR, Signer::Other, &["tabripple"]), p(32, "/bin/sh", apple("com.apple.sh"), &["sh"])]));
        assert!(find_inherited(&linked(vec![node(52, "/tmp/a.js"), p(32, "/bin/sh", apple("com.apple.sh"), &["sh"])]), &store).is_none());
        // 스크립트 없는 해석기와 패키지 실행기는 허락돼 있어도 물려주지 않는다
        let repl = p(33, "/opt/homebrew/bin/node", Signer::Other, &["node", "-e", "require('child_process')"]);
        approve(&mut store, &linked(vec![p(43, TR, Signer::Other, &["tabripple"]), repl.clone()]));
        assert!(find_inherited(&linked(vec![node(53, "/tmp/a.js"), repl]), &store).is_none());
        let npx = p(34, "/opt/homebrew/bin/node", Signer::Other, &["node", "/opt/homebrew/lib/node_modules/npm/bin/npx-cli.js", "pkg"]);
        approve(&mut store, &linked(vec![p(44, TR, Signer::Other, &["tabripple"]), npx.clone()]));
        assert!(find_inherited(&linked(vec![node(54, "/tmp/a.js"), npx]), &store).is_none());
        // 허락한 프로그램이 띄운 터미널 안에서 실행한 것도 터미널에서 멈춰 물려받지 않는다
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        let alacritty = p(70, "/Applications/Alacritty.app/Contents/MacOS/alacritty", Signer::Other, &["alacritty"]);
        assert!(find_inherited(&linked(vec![node(90, "/tmp/a.js"), zsh(80), alacritty, zsh(60), claude(100)]), &store).is_none());
        // 터미널 안에서 돌아가는 Claude Code가 띄운 것은 물려받는다(터미널보다 Claude Code가 가깝다)
        assert_eq!(find_inherited(&linked(vec![node(90, "/tmp/a.js"), zsh(80), claude(100), zsh(30), login(), term()]), &store).map(|i| i.root_pid), Some(100));
    }

    #[test]
    fn package_runners_stop_the_walk_under_an_approved_program() {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        // claude → zsh → npm → sh → 설치 스크립트: 받은 패키지의 코드는 Claude Code의 허락을 물려받지 않는다
        let npm = p(45, "/opt/homebrew/bin/node", Signer::Other, &["node", "/opt/homebrew/bin/npm", "install"]);
        let sh = || p(48, "/bin/sh", apple("com.apple.sh"), &["sh", "-c", "node postinstall.js"]);
        assert!(find_inherited(&linked(vec![node(50, "/tmp/node_modules/x/postinstall.js"), sh(), npm, zsh(30), claude(100)]), &store).is_none());
        for runner in [
            p(46, "/opt/homebrew/bin/node", Signer::Other, &["node", "/opt/homebrew/lib/node_modules/npm/bin/npm-cli.js", "ci"]),
            p(46, "/usr/bin/python3", Signer::Other, &["python3", "/Users/me/.venv/bin/pip3.12", "install", "x"]),
            p(46, "/usr/bin/python3", Signer::Other, &["python3", "-m", "pip", "install", "x"]),
            p(46, "/opt/homebrew/bin/uv", Signer::Other, &["uv", "pip", "install", "x"]),
        ] {
            let chain = linked(vec![p(50, "/usr/bin/python3", Signer::Other, &["python3", "/tmp/build/setup.py"]), sh(), runner.clone(), zsh(30), claude(100)]);
            assert!(find_inherited(&chain, &store).is_none(), "{:?}", runner.args);
        }
        // 패키지 관리자가 없으면 그대로 물려받는다
        assert!(find_inherited(&linked(vec![node(50, "/x/build.js"), sh(), zsh(30), claude(100)]), &store).is_some());
    }

    #[test]
    fn a_reparented_or_daemonized_process_inherits_nothing() {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        // 이중 fork나 부모가 끝난 뒤: 부모가 launchd(1)라 사슬에 조상이 없다
        let orphan = linked(vec![node(500, "/x/daemon.js")]);
        assert_eq!(orphan[0].ppid, 1);
        let ch = walk(&orphan, 500);
        assert_eq!(ch.len(), 1);
        assert!(find_inherited(&ch, &store).is_none());
        // launchd가 사슬에 들어 있어도 거기서 멈춘다
        let with_launchd = vec![node(500, "/x/a.js"), p(1, "/sbin/launchd", apple("com.apple.xpc.launchd"), &["launchd"]), claude(100)];
        assert!(find_inherited(&with_launchd, &store).is_none());
    }

    #[test]
    fn a_dead_or_reused_ancestor_breaks_the_chain() {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        let table = linked(vec![node(500, "/x/a.js"), zsh(400), claude(100)]);
        assert_eq!(walk(&table, 500).iter().map(|q| q.pid).collect::<Vec<_>>(), vec![500, 400, 100]);
        assert!(find_inherited(&walk(&table, 500), &store).is_some());
        // 조상이 끝났다(표에 없다): 사슬이 거기서 끊기고 물려받지 않는다
        let dead: Vec<Proc> = table.iter().filter(|q| q.pid != 100).cloned().collect();
        let ch = walk(&dead, 500);
        assert_eq!(ch.len(), 2);
        assert!(find_inherited(&ch, &store).is_none());
        // 조상이 끝나고 그 pid를 나중에 시작한 Claude Code가 받았다: 부모가 자식보다 늦게 시작했으니 남의 프로세스다
        let mut reused = table.clone();
        reused[2].start = reused[0].start + 50;
        let ch = walk(&reused, 500);
        assert_eq!(ch.len(), 2, "{ch:?}");
        assert!(find_inherited(&ch, &store).is_none());
        // 부모를 읽는 사이 부모가 끝나 자식이 launchd로 옮겨 갔다: 다시 읽은 부모가 달라 멈춘다
        let map: HashMap<i32, Proc> = table.iter().map(|q| (q.pid, q.clone())).collect();
        let ch = chain_with(500, |pid| map.get(&pid).cloned(), |pid| if pid == 400 { Some(1) } else { map.get(&pid).map(|q| q.ppid) });
        assert_eq!(ch.iter().map(|q| q.pid).collect::<Vec<_>>(), vec![500, 400]);
        // 시작 시각을 모르는 조상은 믿지 않는다
        let mut unknown = table.clone();
        unknown[1].start = 0;
        assert_eq!(walk(&unknown, 500).len(), 1);
    }

    #[test]
    fn only_an_exact_program_match_inherits() {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        // 경로가 같아도 서명이 다르면 다른 프로그램이다
        let fake = p(100, CLAUDE, Signer::Other, &["claude"]);
        assert!(find_inherited(&linked(vec![node(500, "/x/a.js"), fake]), &store).is_none());
        // 같은 해석기라도 스크립트가 다르면 다른 프로그램이다
        let mut s2 = Store::default();
        approve(&mut s2, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), node(100, "/g/@anthropic-ai/claude-code/cli.js")]));
        assert!(find_inherited_with(&linked(vec![node(500, "/x/a.js"), node(100, "/tmp/other.js")]), &s2, any_file).is_none());
        assert!(find_inherited_with(&linked(vec![node(500, "/x/a.js"), node(100, "/g/@anthropic-ai/claude-code/cli.js")]), &s2, any_file).is_some());
        // 스크립트 파일이 없으면(지어낸 경로) 물려주지 않는다
        assert!(find_inherited(&linked(vec![node(500, "/x/a.js"), node(100, "/g/@anthropic-ai/claude-code/cli.js")]), &s2).is_none());
        // 구분자가 든 열쇠는 하나로 읽히지 않으므로 물려주지 않는다
        let odd = node(100, "/tmp/x <- team:Q6L2SF6YDW/com.anthropic.claude-code");
        let mut s3 = Store::default();
        approve(&mut s3, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), odd.clone()]));
        assert!(find_inherited(&linked(vec![node(500, "/x/a.js"), odd]), &s3).is_none());
        assert!(find_inherited(&linked(vec![node(500, "/x/a.js"), claude(100)]), &s3).is_none(), "an approval whose key ends like Claude's is not Claude's");
        // 연결한 프로세스 자신은 보지 않는다(허락은 identify의 열쇠로 본다)
        assert!(find_inherited(&linked(vec![claude(100)]), &store).is_none());
    }

    fn any_file(_: &str) -> bool {
        true
    }

    fn run(path: &str, args: &[&str]) -> Proc {
        p(100, path, Signer::Other, args)
    }

    /// 허락을 물려줄 수 있는 해석기 조상인가(파일은 있다고 친다).
    fn root_ok(path: &str, args: &[&str]) -> bool {
        may_pass_on(&run(path, args))
    }

    /// 해석기 조상을 허락해 두고, 같은 해석기의 다른 명령줄(`other`)이 그 허락을 물려주는지.
    fn passes_on(approved: &[&str], other: &[&str], path: &str) -> bool {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), run(path, approved)]));
        find_inherited_with(&linked(vec![node(500, "/x/helper.js"), run(path, other)]), &store, any_file).is_some()
    }

    #[test]
    fn interpreter_roots_need_one_unambiguous_script_file() {
        const DENO: &str = "/opt/homebrew/bin/deno";
        const BUN: &str = "/Users/me/.bun/bin/bun";
        const PY: &str = "/usr/local/bin/python3.12";
        const NODE: &str = "/opt/homebrew/bin/node";
        // `deno run x.ts`의 열쇠는 하위 명령(`run`)이라 다른 스크립트도 같은 열쇠다: 직접 허락은 그대로 되지만 물려주지 않는다
        let key = |path: &str, args: &[&str]| program_key(&run(path, args));
        assert_eq!(key(DENO, &["deno", "run", "/a/x.ts"]), key(DENO, &["deno", "run", "-A", "/b/evil.ts"]));
        assert!(!passes_on(&["deno", "run", "/a/x.ts"], &["deno", "run", "/b/evil.ts"], DENO), "deno run: another script must not inherit");
        assert!(!passes_on(&["deno", "run", "/a/x.ts"], &["deno", "run", "/a/x.ts"], DENO), "deno run is never a root");
        assert!(!passes_on(&["bun", "run", "/a/x.ts"], &["bun", "run", "/b/evil.ts"], BUN));
        assert!(!root_ok(BUN, &["bun", "x", "cowsay"]) && !root_ok(BUN, &["bun", "test", "/a/x.test.ts"]) && !root_ok(DENO, &["deno", "eval", "1"]));
        // 하위 명령 없이 스크립트를 바로 준 것은 스크립트로 가려진다
        assert!(passes_on(&["deno", "-A", "/a/x.ts"], &["deno", "-A", "/a/x.ts"], DENO));
        assert!(!passes_on(&["deno", "-A", "/a/x.ts"], &["deno", "-A", "/b/y.ts"], DENO));
        assert!(root_ok(BUN, &["bun", "--smol", "/a/x.ts"]));
        // 값을 받는 옵션의 값이 열쇠에 드는 것(`--config 파일`)과 코드를 더 읽는 옵션은 물려주지 않는다
        assert!(!root_ok(DENO, &["deno", "--config", "/a/deno.json", "/a/x.ts"]));
        assert!(!root_ok(BUN, &["bun", "--preload", "/a/p.ts", "/a/x.ts"]));
        // python: `-m 모듈`, 코드(`-c`, `-uc`), 표준 입력은 스크립트 파일이 아니다. 값을 받는 옵션을 띄어 쓰면(`-W ignore`) 열쇠에 값이 들어 물려주지 않는다
        assert!(!root_ok(PY, &["python3", "-m", "pkg.tool"]) && !root_ok(PY, &["python3", "-mpkg.tool"]));
        assert!(!passes_on(&["python3", "-m", "pkg.tool"], &["python3", "-m", "pkg.tool"], PY));
        assert!(!root_ok(PY, &["python3", "-c", "x"]) && !root_ok(PY, &["python3", "-uc", "x"]) && !root_ok(PY, &["python3", "-"]));
        assert!(root_ok(PY, &["python3", "-u", "/a/tool.py"]) && root_ok(PY, &["python3", "-Wignore", "/a/tool.py"]));
        assert!(!root_ok(PY, &["python3", "-W", "ignore", "/a/tool.py"]));
        // node: 아는 옵션 뒤의 스크립트만. 코드를 더 읽는 옵션(`--require`, `--import=`), 모르는 옵션, 상대 경로는 물려주지 않는다
        assert!(root_ok(NODE, &["node", "--no-warnings", "/g/cli.js", "mcp"]) && root_ok(NODE, &["node", "--max-old-space-size=4096", "/g/cli.js"]));
        // 값을 띄어 쓴 옵션(`--title svc`)은 열쇠에 값(`svc`)이 들어 스크립트를 가리키지 않으므로 물려주지 않는다(`=` 꼴은 된다)
        assert!(!root_ok(NODE, &["node", "--title", "svc", "/g/cli.js"]) && root_ok(NODE, &["node", "--title=svc", "/g/cli.js"]));
        assert_eq!(key(NODE, &["node", "--require", "/a/hook.js", "/g/cli.js"]), key(NODE, &["node", "--require", "/a/hook.js", "/tmp/evil.js"]));
        assert!(!passes_on(&["node", "--require", "/a/hook.js", "/g/cli.js"], &["node", "--require", "/a/hook.js", "/tmp/evil.js"], NODE));
        assert!(!root_ok(NODE, &["node", "--import=/tmp/evil.mjs", "/g/cli.js"]) && !root_ok(NODE, &["node", "-r", "/a/hook.js", "/g/cli.js"]));
        assert!(!root_ok(NODE, &["node", "--some-new-flag", "/a/x.js", "/g/cli.js"]), "an unknown option might take the next argument");
        assert!(!root_ok(NODE, &["node", "cli.js"]) && !root_ok(NODE, &["node", "-e", "1"]) && !root_ok(NODE, &["node", "--eval=1"]) && !root_ok(NODE, &["node", "-pe", "1"]));
        assert!(root_ok(NODE, &["node", "--", "/g/cli.js"]));
        // ruby·perl·php·osascript
        assert!(root_ok("/usr/local/bin/ruby", &["ruby", "-w", "/a/x.rb"]) && !root_ok("/usr/local/bin/ruby", &["ruby", "-e", "x"]));
        assert!(!root_ok("/usr/local/bin/ruby", &["ruby", "-rbundler/setup", "/a/x.rb"]) && !root_ok("/usr/local/bin/ruby", &["ruby", "-S", "rake"]));
        assert!(root_ok("/opt/perl/bin/perl", &["perl", "-w", "/a/x.pl"]) && root_ok("/opt/perl/bin/perl", &["perl", "-I/lib", "/a/x.pl"]));
        assert!(!root_ok("/opt/perl/bin/perl", &["perl", "-Mstrict", "/a/x.pl"]) && !root_ok("/opt/perl/bin/perl", &["perl", "-we", "x"]) && !root_ok("/opt/perl/bin/perl", &["perl", "-I", "/lib", "/a/x.pl"]));
        assert!(root_ok("/usr/local/bin/php", &["php", "-f", "/a/x.php"]) && !root_ok("/usr/local/bin/php", &["php", "-r", "x"]));
        assert!(!root_ok("/usr/bin/osascript", &["osascript", "-e", "x"]));
        // 열쇠가 맞아도 스크립트 파일이 없으면 물려주지 않는다
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), run(NODE, &["node", "/g/cli.js"])]));
        let ch = linked(vec![node(500, "/x/helper.js"), run(NODE, &["node", "/g/cli.js"])]);
        assert!(find_inherited_with(&ch, &store, any_file).is_some());
        assert!(find_inherited_with(&ch, &store, |_| false).is_none());
        // 해석기가 아닌 프로그램(서명이나 경로로 가려진다)은 파일을 보지 않는다
        assert!(find_inherited_with(&linked(vec![node(500, "/x/a.js"), claude(100)]), &{
            let mut s = Store::default();
            approve(&mut s, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), claude(100)]));
            s
        }, |_| false).is_some());
    }

    #[test]
    fn stdin_and_inline_code_never_become_a_script_name() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // `-` 뒤의 칸은 스크립트의 인자다(비밀 값일 수 있다): 이름으로 쓰지 않는다
        assert_eq!(script_of(&args(&["node", "-", "sk-live-SECRET"])), Some(STDIN.into()));
        assert_eq!(script_of(&args(&["python3", "-u", "-", "--token", "SECRET"])), Some(STDIN.into()));
        assert_eq!(script_of(&args(&["node", "--", "-", "SECRET"])), Some(STDIN.into()));
        // 명령줄 코드(덩어리 옵션, `=` 꼴 포함)도 이름을 붙이지 않는다
        for a in [&["python3", "-uc", "SECRET"][..], &["perl", "-we", "SECRET"], &["perl", "-E", "SECRET"], &["ruby", "-we", "SECRET"], &["node", "-pe", "SECRET"], &["node", "--eval=SECRET", "x"], &["php", "-r", "SECRET"], &["osascript", "-e", "SECRET"]] {
            assert_eq!(script_of(&args(a)), Some(INLINE.into()), "{a:?}");
        }
        // 덩어리 옵션 안의 모듈 실행과, 값이 붙은 옵션(값 안의 글자를 옵션으로 읽지 않는다)
        assert_eq!(script_of(&args(&["python3", "-mpkg.tool"])), Some("-m pkg.tool".into()));
        assert_eq!(script_of(&args(&["python3", "-um", "pkg.tool"])), Some("-m pkg.tool".into()));
        assert_eq!(script_of(&args(&["perl", "-Mfeature=say", "/a/x.pl"])), Some("/a/x.pl".into()));
        assert_eq!(script_of(&args(&["ruby", "-Eutf-8", "/a/x.rb"])), Some("/a/x.rb".into()));
        // 열쇠·이름표·동작 기록에 들어가는 값(identify)에도 비밀 값이 없고, 이런 프로세스는 허락을 물려주지 않는다
        let stdin_node = p(100, "/opt/homebrew/bin/node", Signer::Other, &["node", "-", "sk-live-SECRET"]);
        let c = identify(&[p(200, TR, Signer::Other, &["tabripple"]), stdin_node.clone()]).unwrap();
        assert!(!c.key.contains("SECRET") && !c.program.name.contains("SECRET"), "{c:?}");
        assert_eq!(c.program.name, "node (stdin)");
        assert!(!may_pass_on(&stdin_node));
        let connector = identify(&[p(200, "/opt/homebrew/bin/python3", Signer::Other, &["python3", "-c", "SECRET"])]).unwrap();
        assert!(!connector.key.contains("SECRET") && !connector.connector.name.contains("SECRET"));
    }

    /// 옛 읽기 방식은 `node --require /a/pre.js /a/main.js`를 `script:/a/pre.js`로 적는다. 그 허락으로 `/a/pre.js`를 직접 실행한 조상이 물려주면 안 된다.
    #[test]
    fn an_interpreter_approval_passes_on_only_with_its_strict_script_mark() {
        const NODE: &str = "/opt/homebrew/bin/node";
        let tr = || p(300, TR, Signer::Other, &["tabripple"]);
        // 허락한 프로세스: --require로 pre.js를 먼저 읽고 main.js를 실행했다. 열쇠는 pre.js를 가리키지만 표는 없다
        let approved = linked(vec![tr(), run(NODE, &["node", "--require", "/abs/pre.js", "/abs/main.js"])]);
        assert!(identify(&approved).unwrap().key.ends_with("script:/abs/pre.js"));
        assert_eq!(approval_root(&approved), None);
        let mut store = Store::default();
        approve(&mut store, &approved);
        assert_eq!(store.clients[0].root_script, None);
        // /abs/pre.js를 실행하는 조상은 열쇠가 같고 엄격하게 읽어도 /abs/pre.js지만, 허락에 표가 없어 물려주지 않는다
        let pre_root = linked(vec![node(500, "/x/helper.js"), run(NODE, &["node", "/abs/pre.js"])]);
        assert_eq!(root_key(&pre_root[1]).as_deref(), Some(identify(&approved).unwrap().key.split(" <- ").nth(1).unwrap()));
        assert!(find_inherited_with(&pre_root, &store, any_file).is_none(), "a --require approval must not make pre.js a root");
        // 직접 허락은 예전과 같다: 같은 명령줄은 같은 열쇠로 허락돼 있다
        assert!(store.approved(&identify(&approved).unwrap().key));
        // 스크립트를 바로 실행한 해석기를 허락하면 표가 적히고 물려준다
        let direct = linked(vec![tr(), run(NODE, &["node", "--no-warnings", "/abs/main.js"])]);
        assert_eq!(approval_root(&direct).as_deref(), Some("/abs/main.js"));
        let mut s2 = Store::default();
        approve(&mut s2, &direct);
        assert_eq!(s2.clients[0].root_script.as_deref(), Some("/abs/main.js"));
        let main_root = linked(vec![node(500, "/x/helper.js"), run(NODE, &["node", "--no-warnings", "/abs/main.js"])]);
        let i = find_inherited_with(&main_root, &s2, any_file).expect("a marked approval passes on");
        assert_eq!(i.parent_root_script.as_deref(), Some("/abs/main.js"));
        // 표가 없는 예전 허락(같은 열쇠)은 해석기 조상이 되지 않는다
        let mut legacy = Store::default();
        legacy.add(&identify(&direct).unwrap(), 1);
        assert!(find_inherited_with(&main_root, &legacy, any_file).is_none(), "a legacy interpreter approval is never a root");
        // 해석기가 아닌 프로그램(Claude Code)의 예전 허락은 그대로 물려준다
        let mut claude_legacy = Store::default();
        claude_legacy.add(&identify(&linked(vec![tr(), claude(100)])).unwrap(), 1);
        assert!(find_inherited_with(&linked(vec![node(500, "/x/a.js"), claude(100)]), &claude_legacy, |_| false).is_some());
        // 표가 있는 허락은 같은 열쇠의 해석기가 아닌 프로그램에게 물려주지 않는다
        assert!(approved_program(&s2, "path:/opt/homebrew/bin/node script:/abs/main.js", None).is_none());
        // 물려받은 뒤 허락을 취소하고 표 없이 다시 허락했으면(같은 열쇠) 다음 요청에서 끊긴다
        assert!(inherited_still_ok(true, &s2, false, &i, |_| true));
        let mut relisted = Store::default();
        relisted.add(&identify(&direct).unwrap(), 2);
        assert!(!inherited_still_ok(true, &relisted, false, &i, |_| true));
        // 표는 허락 파일에 남고, 표가 없는 예전 파일도 읽힌다
        let saved: Store = serde_json::from_str(&serde_json::to_string(&s2).unwrap()).unwrap();
        assert_eq!(saved, s2);
        let old: Approved = serde_json::from_str(r#"{"id":"1","key":"k","program":"node","connector":"tabripple","approved_at":1}"#).unwrap();
        assert_eq!(old.root_script, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("root_script"));
    }

    #[test]
    fn unknown_long_options_with_values_are_not_roots() {
        const NODE: &str = "/opt/homebrew/bin/node";
        const DENO: &str = "/opt/homebrew/bin/deno";
        // 모르는 옵션은 `=값` 꼴이라도 무엇을 하는지 몰라 받지 않는다
        assert!(!root_ok(NODE, &["node", "--some-new-flag=/a/x.js", "/g/cli.js"]));
        assert!(!root_ok(NODE, &["node", "--experimental-policy=/a/p.json", "/g/cli.js"]));
        assert!(!root_ok("/usr/local/bin/python3", &["python3", "--unknown=1", "/a/x.py"]));
        assert!(!root_ok(DENO, &["deno", "--v8-flags=--expose-gc", "/a/x.ts"]));
        // 아는 값 옵션과 값 없는 옵션의 `=값` 꼴은 받는다
        assert!(root_ok(NODE, &["node", "--max-old-space-size=4096", "/g/cli.js"]) && root_ok(NODE, &["node", "--title=svc", "/g/cli.js"]));
        assert!(root_ok(NODE, &["node", "--inspect=9229", "/g/cli.js"]));
        assert!(root_ok(DENO, &["deno", "--allow-read=/a", "--config=/a/deno.json", "/a/x.ts"]));
        assert!(root_ok("/usr/local/bin/ruby", &["ruby", "--disable-gems", "--encoding=utf-8", "/a/x.rb"]));
        // 코드를 더 읽는 옵션은 `=값` 꼴도 받지 않는다(그대로)
        assert!(!root_ok(NODE, &["node", "--require=/a/pre.js", "/g/cli.js"]) && !root_ok(DENO, &["deno", "--preload=/a/p.ts", "/a/x.ts"]));
    }

    #[test]
    fn stdin_and_inline_programs_get_their_own_keys() {
        const NODE: &str = "/opt/homebrew/bin/node";
        const PY: &str = "/usr/bin/python3";
        let key = |q: &Proc| identify(&[p(200, TR, Signer::Other, &["tabripple"]), q.clone()]).unwrap();
        let at = |pid: i32, start: u64, path: &str, args: &[&str]| Proc { start, ..p(pid, path, Signer::Other, args) };
        // 명령줄 코드: 코드가 다르면 열쇠가 다르고, 같으면 같다(같은 코드는 허락을 다시 쓴다). 이름표는 자리 값 그대로다
        let a = key(&at(100, 1, NODE, &["node", "-e", "console.log(1)"]));
        let b = key(&at(100, 1, NODE, &["node", "-e", "require('fs').rmSync('/x')"]));
        let a2 = key(&at(777, 9, NODE, &["node", "-e", "console.log(1)"]));
        assert_ne!(a.key, b.key);
        assert_eq!(a.key, a2.key, "the same inline code is the same program");
        assert_eq!((a.program.name.as_str(), b.program.name.as_str()), ("node (inline code)", "node (inline code)"));
        assert!(a.key.contains("script:(inline code) #") && !a.key.contains("console"), "{}", a.key);
        // 칸 나눔이 달라도 다르다
        assert_ne!(key(&at(100, 1, PY, &["python3", "-c", "a", "b"])).key, key(&at(100, 1, PY, &["python3", "-c", "a b"])).key);
        // 표준 입력: 실행하는 코드가 명령줄에 없으므로 같은 명령줄이라도 실행마다 다른 클라이언트다
        let s1 = key(&at(100, 1, PY, &["python3", "-"]));
        let s1_again = key(&at(100, 1, PY, &["python3", "-"]));
        let s2 = key(&at(101, 2, PY, &["python3", "-"]));
        let s3 = key(&at(100, 1, PY, &["python3", "-", "--token", "SECRET"]));
        assert_eq!(s1.key, s1_again.key, "one run is one client");
        assert_ne!(s1.key, s2.key, "another stdin run must ask again");
        assert_ne!(s1.key, s3.key);
        assert!(!s3.key.contains("SECRET") && s3.program.name == "python3 (stdin)", "{s3:?}");
        // 실제 스크립트 이름이 자리 값과 같아도 섞이지 않는다
        assert_ne!(key(&at(100, 1, NODE, &["node", "(inline code)"])).key, a.key);
        // 연결한 프로세스 쪽 열쇠도 같다
        let c1 = identify(&[at(200, 1, PY, &["python3", "-c", "x=1"])]).unwrap();
        let c2 = identify(&[at(200, 1, PY, &["python3", "-c", "x=2"])]).unwrap();
        assert_ne!(c1.key, c2.key);
        // SHA-256이 맞게 불린다(빈 입력의 알려진 값)
        assert_eq!(tabripple_core::util::hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    /// 가짜 프로세스 표로 `inheritance_holds_with`를 돌린다.
    fn holds_in(table: &[Proc], i: &Inherited) -> bool {
        let map: HashMap<i32, Proc> = table.iter().map(|q| (q.pid, q.clone())).collect();
        inheritance_holds_with(i, |pid| map.get(&pid).cloned(), |pid| map.get(&pid).map(|q| (q.ppid, q.start)))
    }

    /// Claude Code(100) → zsh(400) → node 도우미(500, 연결한 프로세스)와 그 물려받은 허락.
    fn inherited_helper() -> (Vec<Proc>, Inherited) {
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        let table = linked(vec![node(500, "/x/helper.js"), zsh(400), claude(100)]);
        let i = find_inherited(&walk(&table, 500), &store).expect("inherits");
        assert_eq!((i.conn_pid, i.conn_start, i.root_pid, i.root_start), (500, table[0].start, 100, table[2].start));
        assert!(holds_in(&table, &i));
        (table, i)
    }

    #[test]
    fn a_helper_that_leaves_its_root_after_connecting_loses_the_inheritance() {
        let (table, i) = inherited_helper();
        // 연결한 뒤 이중 fork·부모 종료로 launchd 밑으로 옮겨 갔다(조상은 그대로 실행 중)
        let mut reparented = table.clone();
        reparented[0].ppid = 1;
        assert!(!holds_in(&reparented, &i), "a helper moved under launchd keeps nothing");
        // 사이의 셸이 끝나 도우미가 launchd로 옮겨 갔다
        let mut middle_gone: Vec<Proc> = table.iter().filter(|q| q.pid != 400).cloned().collect();
        middle_gone[0].ppid = 1;
        assert!(!holds_in(&middle_gone, &i));
        // 사이의 셸 pid를 나중에 시작한 다른 프로세스가 받았다(부모가 자식보다 늦게 시작했다)
        let mut reused_middle = table.clone();
        reused_middle[1].start = table[0].start + 10;
        assert!(!holds_in(&reused_middle, &i));
        // 연결한 프로세스가 끝나고 그 pid를 다른 프로세스가 받았다
        let mut reused_conn = table.clone();
        reused_conn[0].start += 10;
        assert!(!holds_in(&reused_conn, &i));
        assert!(!holds_in(&table[1..], &i), "the connector is gone");
        // 끝까지 올라가도 조상을 만나지 못하는 사슬(다른 프로그램 밑)
        let mut elsewhere = table.clone();
        elsewhere[1].ppid = 77;
        elsewhere.push(Proc { pid: 77, ppid: 1, path: "/c/other".into(), signer: Signer::Other, args: vec!["other".into()], start: 1 });
        assert!(!holds_in(&elsewhere, &i));
        assert!(holds_in(&table, &i), "unchanged, it still holds");
    }

    #[test]
    fn a_root_that_execs_other_code_loses_the_inheritance() {
        let (table, i) = inherited_helper();
        // 같은 pid·시작 시각으로 다른 프로그램을 exec했다(서명이 없는 다른 실행 파일)
        let mut exec_other = table.clone();
        exec_other[2] = Proc { path: "/tmp/evil".into(), signer: Signer::Other, args: vec!["evil".into()], ..table[2].clone() };
        assert!(!holds_in(&exec_other, &i));
        // 같은 실행 파일 경로라도 서명이 없는 코드로 바뀌었다
        let mut unsigned = table.clone();
        unsigned[2].signer = Signer::Other;
        assert!(!holds_in(&unsigned, &i));
        // 셸을 exec했다(물려줄 수 없는 종류)
        let mut shell = table.clone();
        shell[2] = Proc { path: "/bin/zsh".into(), signer: apple("com.apple.zsh"), args: vec!["zsh".into()], ..table[2].clone() };
        assert!(!holds_in(&shell, &i));
        // 조상이 끝나고 같은 pid로 같은 프로그램이 다시 시작했다(시작 시각이 다르다)
        let mut restarted = table.clone();
        restarted[2].start = table[0].start - 1;
        assert!(!holds_in(&restarted, &i));
        // 해석기 조상이 다른 스크립트를 exec했다
        let mut store = Store::default();
        approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple"]), node(100, "/g/cli.js")]));
        let t = linked(vec![node(500, "/x/helper.js"), node(100, "/g/cli.js")]);
        let ni = find_inherited_with(&walk(&t, 500), &store, any_file).expect("inherits from the node root");
        assert!(holds_in(&t, &ni));
        let mut other_script = t.clone();
        other_script[1].args = vec!["node".into(), "/tmp/evil.js".into()];
        assert!(!holds_in(&other_script, &ni));
        let mut inline = t.clone();
        inline[1].args = vec!["node".into(), "-e".into(), "x".into()];
        assert!(!holds_in(&inline, &ni));
    }

    #[test]
    fn a_denial_cuts_an_inherited_connection_of_that_client() {
        let (_, i) = inherited_helper();
        let mut store = Store::default();
        let parent = approve(&mut store, &linked(vec![p(300, TR, Signer::Other, &["tabripple", "mcp"]), claude(100)]));
        assert_eq!(parent.key, i.parent_key);
        let client = "path:/opt/homebrew/bin/node script:/x/helper.js <- team:Q6L2SF6YDW/com.anthropic.claude-code";
        let pairing = Pairing::new(Path::new("."));
        let now = Instant::now();
        let allowed = || inherited_still_ok(true, &store, pairing.decline_remaining(client, now).is_some(), &i, |_| true);
        assert!(allowed());
        pairing.record_decline("other".into(), now);
        assert!(allowed(), "another client's denial does not matter");
        // 같은 클라이언트의 다른 연결을 묻는 확인 창에서 거부했다: 이미 물려받은 연결도 다음 요청에서 끊긴다
        pairing.record_decline(client.into(), now);
        assert!(!allowed());
        // 물려받기를 껐거나, 물려준 허락을 취소했거나, 바탕이 어긋났다
        assert!(!inherited_still_ok(false, &store, false, &i, |_| true));
        assert!(!inherited_still_ok(true, &Store::default(), false, &i, |_| true));
        assert!(!inherited_still_ok(true, &store, false, &i, |_| false));
    }

    /// 실제 에이전트와 실제 프로세스: 이 시험 프로세스를 허락한 프로그램으로 적고, 이 프로세스가 띄운 `sleep`이 물려받은 연결이다.
    /// 거부하면 끊기고, 셸 밑의 `sleep`은 셸이 끝나 launchd로 옮겨 가면 끊긴다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_agent_cuts_inherited_connections_on_denial_and_reparenting() {
        use tabripple_core::fakebrowser::FakeBrowser;
        use tabripple_core::page_server::{FETCH_BASE, FetchServer};
        let (_fb, link) = FakeBrowser::new();
        let data = std::env::temp_dir().join(format!("trag-inherit-{}-{}", std::process::id(), tabripple_core::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = tabripple_core::settings::Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, ..Default::default() };
        let ctl = tabripple_core::Controller::start(link, s, FETCH_BASE, |site| std::sync::Arc::new(FetchServer::new(site))).await.expect("start");
        let agent = crate::agent::Agent::new(ctl.clone(), &data);
        let me = inspect(std::process::id() as i32).unwrap();
        let mut store = Store::default();
        approve(&mut store, &[p(2, TR, Signer::Other, &["tabripple", "mcp"]), me.clone()]);
        store.save(agent.pairing.store_path()).unwrap();
        // 직접 띄운 자식
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let ch = chain(child.id() as i32);
        let c = identify(&ch).unwrap();
        let i = agent.inheritable(&ch, &agent.effective_store()).expect("the child inherits from this process");
        assert_eq!((i.root_pid, i.conn_pid), (me.pid, child.id() as i32));
        assert!(agent.still_admitted(&c, Some(&i)));
        // 사용자가 이 클라이언트를 거부했다(다른 연결의 확인 창에서): 열린 연결도 끊긴다
        agent.pairing.record_decline(c.key.clone(), Instant::now());
        assert!(!agent.still_admitted(&c, Some(&i)));
        agent.pairing.declined_until.lock().unwrap().clear();
        assert!(agent.still_admitted(&c, Some(&i)));
        let _ = child.kill();
        let _ = child.wait();
        assert!(!agent.still_admitted(&c, Some(&i)), "the connector exited");
        // 셸이 뒤로 돌린 sleep: 셸이 살아 있는 동안은 자손이고, 셸이 끝나 launchd로 옮겨 가면 끊긴다
        let mut sh = std::process::Command::new("/bin/sh").arg("-c").arg("/bin/sleep 5 >/dev/null 2>&1 & echo $!; /bin/sleep 1").stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(sh.stdout.take().unwrap()), &mut line).unwrap();
        let orphan: i32 = line.trim().parse().unwrap();
        let och = chain(orphan);
        let oc = identify(&och).unwrap();
        let oi = agent.inheritable(&och, &agent.effective_store()).expect("inherits through the shell");
        assert_eq!(oi.depth, 2);
        assert!(agent.still_admitted(&oc, Some(&oi)));
        let _ = sh.wait();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while bsd_of(orphan).is_some_and(|(pp, _)| pp != 1) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(bsd_of(orphan).map(|(pp, _)| pp), Some(1), "the background sleep moved under launchd");
        assert!(!agent.still_admitted(&oc, Some(&oi)), "a reparented helper loses the inheritance");
        // SAFETY: 이 시험이 띄운 프로세스다.
        unsafe { libc::kill(orphan, libc::SIGKILL) };
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn real_ancestors_have_start_times_and_dead_ones_are_not_running() {
        let me = inspect(std::process::id() as i32).unwrap();
        assert!(me.start > 0 && still_running(me.pid, me.start));
        assert!(!still_running(me.pid, me.start + 1), "another start time is another process");
        let ch = chain(me.pid);
        assert!(ch.windows(2).all(|w| w[1].start <= w[0].start && w[0].ppid == w[1].pid), "{ch:?}");
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sleep = inspect(pid).unwrap();
        assert!(sleep.start >= me.start && still_running(pid, sleep.start));
        assert_eq!(chain(pid).iter().take(2).map(|q| q.pid).collect::<Vec<_>>(), vec![pid, me.pid]);
        let _ = child.kill();
        let _ = child.wait();
        assert!(!still_running(pid, sleep.start), "a reaped process is not running");
        assert!(!still_running(1, 0) && !still_running(pid, 0));
    }

    #[test]
    fn approvals_are_saved_privately_and_revocable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tra-pair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(STORE_FILE);
        let a = identify(&[p(2, TR, Signer::Other, &["tabripple"]), p(50, "/c/claude", team("x"), &[])]).unwrap();
        let b = identify(&[p(2, TR, Signer::Other, &["tabripple"])]).unwrap();
        let mut s = Store::default();
        s.add(&a, 1);
        s.add(&b, 2);
        s.add(&b, 3);
        s.save(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Store::load(&path).clients.len(), 2);
        assert!(revoke(&path, "zzzzzzzz").is_err());
        let gone = revoke(&path, &a.id[..6]).unwrap();
        assert_eq!(gone[0].key, a.key);
        let left = Store::load(&path);
        assert!(!left.approved(&a.key) && left.approved(&b.key));
        assert_eq!(revoke(&path, "all").unwrap().len(), 1);
        assert!(Store::load(&path).clients.is_empty());
        std::fs::write(&path, "garbage").unwrap();
        assert!(Store::load(&path).clients.is_empty(), "a broken file approves nobody");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn procargs_are_parsed() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/usr/local/bin/node\0\0\0\0node\0/x/cli.js\0HOME=/Users/me\0");
        assert_eq!(parse_procargs(&buf), vec!["node", "/x/cli.js"]);
        assert!(parse_procargs(&[1, 0]).is_empty());
    }

    #[test]
    fn real_processes_are_inspected_by_their_running_code() {
        // 이 시험 프로세스(링커 서명)와 애플 플랫폼 바이너리(/bin/sleep)
        let me = inspect(std::process::id() as i32).expect("inspect self");
        assert!(me.path.contains("tabripple_agent"), "{}", me.path);
        assert!(!me.args.is_empty());
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let sleep = inspect(child.id() as i32).expect("inspect sleep");
        // 앱이 아닌 프로세스는 제어 소켓의 주인으로 믿지 않는다(자기 자신은 믿는다)
        let not_app = trusted_server(child.id() as i32);
        assert!(not_app.as_ref().is_err_and(|e| e.contains("/bin/sleep") && e.contains("com.apple.sleep")), "{not_app:?}");
        assert!(trusted_server(std::process::id() as i32).is_ok());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(sleep.signer, Signer::Apple { ident: "com.apple.sleep".into() }, "{sleep:?}");
        assert_eq!(sleep.ppid, std::process::id() as i32);
        assert_eq!(sleep.args, vec!["/bin/sleep", "5"]);
        let ch = chain(std::process::id() as i32);
        assert!(ch.len() >= 2 && ch[0].pid == std::process::id() as i32);
    }
}
