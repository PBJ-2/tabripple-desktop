//! 헬퍼의 표준 입출력 프로토콜: 한 줄에 JSON 하나.
//!
//! 요청 `{"id":1,"method":"read","params":{...}}` → 응답 `{"id":1,"ok":true,"result":{...}}` 또는
//! `{"id":1,"ok":false,"error":{"kind":"timeout","message":"..."}}`.
//! 메서드: `ping`, `read`, `selfcheck`(샌드박스가 막는 일을 시도해 본 결과), `shutdown`.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 요청 한 줄의 최대 길이(주소 8 KiB와 작은 옵션들이 들어간다).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// 응답 한 줄의 최대 길이. 부모(에이전트)는 4 MiB에서 읽기를 끊고 헬퍼를 죽이므로 그 아래로 둔다.
pub const MAX_RESPONSE_BYTES: usize = 3 * 1024 * 1024;
/// 응답에 실리는 메타데이터 한도(글자 수). 본문·스냅샷은 `max_chars`가 따로 정한다.
pub const MAX_TITLE_CHARS: usize = 300;
pub const MAX_LINK_TEXT_CHARS: usize = 200;
pub const MAX_LINK_URL_CHARS: usize = 2_000;
/// 요청 주소·돌려주는 최종 주소의 최대 길이(바이트).
pub const MAX_URL_BYTES: usize = 8_192;
pub const MAX_ERROR_CHARS: usize = 2_000;
/// `max_chars`·`snapshot_max_chars`의 위쪽 한도.
pub const MAX_CONTENT_CHARS: usize = 400_000;

#[derive(Debug, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrKind {
    /// 요청이 틀렸다.
    Invalid,
    /// 정책이 막았다(http·https가 아닌 주소 등).
    Policy,
    /// 가져오기·탐색 실패.
    Network,
    /// 제한 시간을 넘겨 헬퍼가 스스로 끝냈다.
    Timeout,
    /// 메모리 상한을 넘겨 헬퍼가 스스로 끝냈다.
    Memory,
    Internal,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrBody {
    pub kind: ErrKind,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub id: Value,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrBody>,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Response {
        Response { id, ok: true, result: Some(result), error: None }
    }

    pub fn err(id: Value, kind: ErrKind, message: impl Into<String>) -> Response {
        Response { id, ok: false, result: None, error: Some(ErrBody { kind, message: message.into() }) }
    }

    pub fn line(&self) -> String {
        let capped;
        let resp = match &self.error {
            Some(e) if e.message.chars().count() > MAX_ERROR_CHARS => {
                capped = Response {
                    id: self.id.clone(),
                    ok: false,
                    result: None,
                    error: Some(ErrBody { kind: e.kind, message: e.message.chars().take(MAX_ERROR_CHARS).collect() }),
                };
                &capped
            }
            _ => self,
        };
        let line = serde_json::to_string(resp).unwrap_or_default();
        // 어떤 경로로든 상한을 넘는 응답은 보내지 않는다(부모가 그 줄을 읽다 헬퍼를 죽이게 하지 않는다)
        if line.is_empty() || line.len() > MAX_RESPONSE_BYTES {
            return r#"{"id":null,"ok":false,"error":{"kind":"internal","message":"response too large"}}"#.into();
        }
        line
    }
}

fn default_timeout() -> u64 {
    20_000
}
fn default_settle() -> u64 {
    1_500
}
fn default_max_chars() -> usize {
    20_000
}

/// 읽기 요청. 쿠키 칸은 없다: 사용자 쿠키는 부모의 가져오기 중개자에만 있고, 모르는 칸이 오면 요청을 받지 않는다.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    pub url: String,
    /// 사용자가 로컬 주소를 직접 열라고 한 경우에만 켠다(엔진의 검사용. 실제로 막는 곳은 중개자다).
    #[serde(default)]
    pub allow_private_network: bool,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// 로드 뒤 스크립트가 잠잠해지기를 기다리는 최대 시간.
    #[serde(default = "default_settle")]
    pub settle_ms: u64,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    #[serde(default)]
    pub snapshot: bool,
    #[serde(default = "default_max_chars")]
    pub snapshot_max_chars: usize,
    /// 돌려줄 링크의 시작 자리와 개수(`link_filter`로 거른 뒤의 차례). 개수의 위쪽 한도는 `MAX_LINKS_PER_RESPONSE`다.
    #[serde(default)]
    pub link_offset: usize,
    #[serde(default = "default_link_limit")]
    pub link_limit: usize,
    /// 글이나 주소에 이 글자가 든 링크만(대소문자 가리지 않음).
    #[serde(default)]
    pub link_filter: Option<String>,
}

fn default_link_limit() -> usize {
    150
}

/// 응답 하나에 싣는 링크 수의 상한(수집 상한 5,000은 추출기가 지킨다).
pub const MAX_LINKS_PER_RESPONSE: usize = 2_000;

pub const MAX_TIMEOUT_MS: u64 = 60_000;
pub const MAX_SETTLE_MS: u64 = 10_000;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_response_over_the_limit_is_replaced_by_a_small_error() {
        let big = Response::ok(json!(1), json!({ "text": "x".repeat(MAX_RESPONSE_BYTES + 1) }));
        let line = big.line();
        assert!(line.len() < 200, "{}", line.len());
        assert!(line.contains("\"ok\":false"));
        // 요청의 id가 터무니없이 커도 답은 작다
        let huge_id = Response::ok(json!("i".repeat(MAX_RESPONSE_BYTES)), json!({}));
        assert!(huge_id.line().len() < 200);
    }

    #[test]
    fn long_error_messages_are_capped() {
        let r = Response::err(json!(1), ErrKind::Network, "e".repeat(1_000_000));
        let line = r.line();
        assert!(line.len() < MAX_ERROR_CHARS + 200, "{}", line.len());
        assert!(line.contains("\"kind\":\"network\""));
    }
}
