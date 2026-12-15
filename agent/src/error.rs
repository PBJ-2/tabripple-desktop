//! 에이전트 API 오류: 종류와 사람이 읽을 메시지. 소켓 위에서는 JSON-RPC 오류의 `data.kind`로 실린다.
use serde_json::{Value, json};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 매개변수가 틀렸다.
    Invalid,
    /// 없는 탭·작업공간.
    NotFound,
    /// 설정·정책이 막았다.
    Denied,
    /// 요소 번호가 낡았다(페이지가 바뀌었다): 새 스냅샷이 필요하다.
    Stale,
    Timeout,
    /// 그 밖의 실패(요소가 안 보임, 가려짐, 이동 실패 등).
    Failed,
    /// 브라우저와의 연결이 끊겼다.
    Unavailable,
    /// 그 탭이 자바스크립트 대화 상자(`alert`·`confirm`·`prompt`·`beforeunload`)에 막혀 있다: `dialog` 도구로 답해야 한다.
    Blocked,
    /// 사용자가 그 작업공간의 조종권을 쥐고 있다: 다른 길을 찾지 말고 `wait_control`로 기다린다.
    UserInControl,
    /// 사용자가 그 작업공간의 작업을 중지했다: 작업을 끝내고 사용자에게 알린다.
    Stopped,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Invalid => "invalid",
            Kind::NotFound => "not_found",
            Kind::Denied => "denied",
            Kind::Stale => "stale",
            Kind::Timeout => "timeout",
            Kind::Failed => "failed",
            Kind::Unavailable => "unavailable",
            Kind::Blocked => "blocked",
            Kind::UserInControl => "user_in_control",
            Kind::Stopped => "stopped",
        }
    }

    pub fn code(self) -> i64 {
        match self {
            Kind::Invalid => -32602,
            _ => -32000,
        }
    }

    pub fn parse(s: &str) -> Kind {
        [Kind::Invalid, Kind::NotFound, Kind::Denied, Kind::Stale, Kind::Timeout, Kind::Failed, Kind::Unavailable, Kind::Blocked, Kind::UserInControl, Kind::Stopped]
            .into_iter()
            .find(|k| k.as_str() == s)
            .unwrap_or(Kind::Failed)
    }
}

#[derive(Debug, Clone)]
pub struct RpcError {
    pub kind: Kind,
    /// 호출한 쪽에 돌려주는 전체 메시지. 요청한 값(기다린 글자, 고른 값, 페이지 오류 글)이 들어갈 수 있다.
    pub message: String,
    /// 기록(`agent.log`)에 남길 값이 빠진 메시지. 없으면 `message`를 남긴다(그 경우에도 입력 값은 기록기가 가린다).
    pub log: Option<String>,
}

pub type Res<T> = Result<T, RpcError>;

impl RpcError {
    pub fn new(kind: Kind, message: impl Into<String>) -> RpcError {
        RpcError { kind, message: message.into(), log: None }
    }

    /// 기록에는 이 메시지를 남긴다(전체 메시지는 호출한 쪽에만 간다).
    pub fn with_log(mut self, log: impl Into<String>) -> RpcError {
        self.log = Some(log.into());
        self
    }

    /// 기록에 남길 메시지.
    pub fn log_message(&self) -> &str {
        self.log.as_deref().unwrap_or(&self.message)
    }
    pub fn invalid(m: impl Into<String>) -> RpcError {
        RpcError::new(Kind::Invalid, m)
    }
    pub fn failed(m: impl Into<String>) -> RpcError {
        RpcError::new(Kind::Failed, m)
    }
    pub fn denied(m: impl Into<String>) -> RpcError {
        RpcError::new(Kind::Denied, m)
    }
    pub fn not_found(m: impl Into<String>) -> RpcError {
        RpcError::new(Kind::NotFound, m)
    }
    pub fn stale(m: impl Into<String>) -> RpcError {
        RpcError::new(Kind::Stale, m)
    }

    pub fn to_json(&self) -> Value {
        json!({ "code": self.kind.code(), "message": self.message, "data": { "kind": self.kind.as_str() } })
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RpcError {}

/// 노드가 사라졌다는 CDP 메시지인가.
pub fn is_gone_message(m: &str) -> bool {
    ["No node with given id", "Could not find node", "does not belong to the document", "Cannot find context", "No frame for given id", "Node is detached", "No object with given id"]
        .iter()
        .any(|p| m.contains(p))
}

impl From<tabripple_core::error::Error> for RpcError {
    fn from(e: tabripple_core::error::Error) -> Self {
        use tabripple_core::error::Error as E;
        match e {
            E::Timeout(w) => RpcError::new(Kind::Timeout, format!("timed out: {w}")),
            E::Closed => RpcError::new(Kind::Unavailable, "the browser connection is closed"),
            E::Protocol { message, .. } if is_gone_message(&message) => RpcError::stale(format!("the element is gone from the page ({message}); take a new snapshot")),
            // 페이지 스크립트가 던진 글에는 페이지가 정한 값이 들어갈 수 있다: 기록에는 남기지 않는다
            E::Other(m) if m.starts_with("eval failed") => RpcError::failed(m).with_log("a page script threw an error"),
            other => RpcError::failed(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_and_map_core_errors() {
        for k in [Kind::Invalid, Kind::NotFound, Kind::Denied, Kind::Stale, Kind::Timeout, Kind::Failed, Kind::Unavailable, Kind::Blocked, Kind::UserInControl, Kind::Stopped] {
            assert_eq!(Kind::parse(k.as_str()), k);
        }
        let gone: RpcError = tabripple_core::error::Error::Protocol { code: -32000, message: "No node with given id found".into() }.into();
        assert_eq!(gone.kind, Kind::Stale);
        let other: RpcError = tabripple_core::error::Error::Protocol { code: -32000, message: "Something else".into() }.into();
        assert_eq!(other.kind, Kind::Failed);
        assert_eq!(RpcError::invalid("x").to_json()["data"]["kind"], "invalid");
    }
}
