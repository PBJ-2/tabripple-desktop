//! `tabripple`: TabRipple Desktop 제어 명령과 MCP 서버. 사용법은 `tabripple help`.
use std::io::Read;
use std::process::ExitCode;
use tabripple_agent::cli::{self, Command};
use tabripple_agent::mcp::{self, SocketBackend};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (global, command) = match cli::parse(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("tabripple: {e}");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Help => {
            print!("{}", cli::help_text());
            ExitCode::SUCCESS
        }
        Command::Tools => {
            println!("{}", serde_json::json!([tabripple_agent::script::tool()]));
            ExitCode::SUCCESS
        }
        Command::ToolsLegacy => {
            println!("{}", serde_json::to_string_pretty(&tabripple_agent::tools::mcp_tools()).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Command::Mcp => report((|| {
            let session = tabripple_agent::script::ScriptSession::new(global.socket_path(), None).map_err(|e| e.to_string())?;
            mcp::serve_compact(std::io::stdin().lock(), std::io::stdout(), &session).map_err(|e| e.to_string())
        })()),
        Command::Run { source, session } => report(run(&global, source, session.as_deref())),
        Command::McpLegacy => {
            let backend = SocketBackend::new(global.socket_path());
            // 표준 출력은 도구 호출을 처리하는 여러 스레드가 함께 쓴다(`serve`가 줄 단위로 잠근다)
            report(mcp::serve(std::io::stdin().lock(), std::io::stdout(), &backend).map_err(|e| e.to_string()))
        }
        Command::Activity(ws) => match cli::run_activity(&global, ws.as_deref()) {
            Ok(text) => {
                println!("{}", text.trim_end());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tabripple: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Clients | Command::Revoke(_) => match cli::run_clients(&global, &command) {
            Ok(text) => {
                println!("{}", text.trim_end());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tabripple: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Tool { tool, params } => match cli::run_tool(&global, tool, params) {
            Ok(text) => {
                println!("{}", text.trim_end());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tabripple: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run(global: &cli::Global, source: Option<String>, name: Option<&str>) -> Result<(), String> {
    use tabripple_agent::script::{API, MAX_SOURCE, ScriptSession};
    let source = match source {
        Some(s) => s,
        None => {
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                return Err(format!("pass -e SCRIPT or pipe JavaScript to stdin. {API}"));
            }
            let mut s = String::new();
            std::io::stdin().lock().take((MAX_SOURCE + 1) as u64).read_to_string(&mut s).map_err(|e| e.to_string())?;
            s
        }
    };
    let (session, one_shot) = ScriptSession::for_cli(global.socket_path(), name).map_err(|e| e.to_string())?;
    let result = session.run(&source);
    if one_shot {
        if let Err(e) = session.close() {
            if result.is_ok() {
                return Err(format!("could not close the workspace: {e}"));
            }
            eprintln!("tabripple: could not close the workspace: {e}");
        }
    }
    print!("{}", result.map_err(|e| tabripple_agent::script::cap_output(format!("{}: {}", e.kind.as_str(), e.message)))?);
    Ok(())
}

fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tabripple: {e}");
            ExitCode::FAILURE
        }
    }
}
