//! 요청 처리 루프: 표준 입력에서 한 줄씩 읽고 표준 출력에 한 줄씩 답한다. 한 번에 요청 하나.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::Duration;

use crate::limits::Watchdog;
use crate::protocol::{ErrKind, ReadParams, Request, Response, MAX_REQUEST_BYTES, MAX_TIMEOUT_MS};

fn write_line(out: &mut impl Write, resp: &Response) -> bool {
    let mut l = resp.line();
    l.push('\n');
    out.write_all(l.as_bytes()).and_then(|_| out.flush()).is_ok()
}

/// 한 줄을 읽는다(상한 넘으면 오류). 입력이 끝났으면 None.
fn read_line(input: &mut impl BufRead) -> Option<Result<String, String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = match input.fill_buf() {
            Ok(c) => c,
            Err(_) => return None,
        };
        if chunk.is_empty() {
            return if buf.is_empty() { None } else { Some(Ok(String::from_utf8_lossy(&buf).into_owned())) };
        }
        if let Some(pos) = chunk.iter().position(|b| *b == b'\n') {
            buf.extend_from_slice(&chunk[..pos]);
            input.consume(pos + 1);
            return Some(Ok(String::from_utf8_lossy(&buf).into_owned()));
        }
        let n = chunk.len();
        buf.extend_from_slice(chunk);
        input.consume(n);
        if buf.len() > MAX_REQUEST_BYTES {
            // 나머지를 줄 끝까지 버린다
            loop {
                let chunk = match input.fill_buf() {
                    Ok(c) if !c.is_empty() => c,
                    _ => return Some(Err("request line too long".into())),
                };
                if let Some(pos) = chunk.iter().position(|b| *b == b'\n') {
                    input.consume(pos + 1);
                    return Some(Err("request line too long".into()));
                }
                let n = chunk.len();
                input.consume(n);
            }
        }
    }
}

/// 요청 루프. `read`가 `read` 요청 하나를 처리한다(`main.rs`가 가져오기 통로를 묶어 `engine::read`를 넘긴다).
pub async fn serve<F, Fut>(mut input: impl BufRead, mut output: impl Write, wd: Watchdog, read: F)
where
    F: Fn(ReadParams, Box<dyn Fn() -> f64>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, crate::protocol::ErrBody>>,
{
    while let Some(line) = read_line(&mut input) {
        let line = match line {
            Ok(l) => l,
            Err(m) => {
                write_line(&mut output, &Response::err(Value::Null, ErrKind::Invalid, m));
                continue;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                write_line(&mut output, &Response::err(Value::Null, ErrKind::Invalid, format!("bad request: {e}")));
                continue;
            }
        };
        let id = req.id.clone();
        let resp = match req.method.as_str() {
            "ping" => Response::ok(id, json!({ "pong": true, "version": env!("CARGO_PKG_VERSION"), "sandboxed": crate::sandbox_active() })),
            "selfcheck" => Response::ok(id, crate::selfcheck::run(&req.params)),
            "shutdown" => {
                write_line(&mut output, &Response::ok(id, json!({ "bye": true })));
                return;
            }
            "read" => match serde_json::from_value::<ReadParams>(req.params) {
                Err(e) => Response::err(id, ErrKind::Invalid, format!("bad params: {e}")),
                Ok(p) => {
                    // 시간 상한: 탐색 제한 + 정리 여유. 감시 스레드가 넘기면 프로세스를 끝낸다
                    let budget = p.timeout_ms.clamp(1_000, MAX_TIMEOUT_MS) + p.settle_ms.min(crate::protocol::MAX_SETTLE_MS) + 3_000;
                    wd.arm(id.clone(), Duration::from_millis(budget));
                    let peak = wd.clone();
                    let r = read(p, Box::new(move || peak.peak_mb())).await;
                    wd.disarm();
                    match r {
                        Ok(v) => Response::ok(id, v),
                        Err(e) => Response { id, ok: false, result: None, error: Some(e) },
                    }
                }
            },
            other => Response::err(id, ErrKind::Invalid, format!("unknown method {other:?}")),
        };
        if !write_line(&mut output, &resp) {
            return;
        }
    }
}
