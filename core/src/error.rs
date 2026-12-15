//! 크레이트 공용 오류.
use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// 전송로가 닫혔다.
    Closed,
    /// 브라우저가 돌려준 프로토콜 오류.
    Protocol { code: i64, message: String },
    Timeout(String),
    Io(String),
    /// 그 밖(예: 없는 탭, 응답 모양이 다름).
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Closed => write!(f, "connection closed"),
            Error::Protocol { code, message } => write!(f, "protocol error {code}: {message}"),
            Error::Timeout(what) => write!(f, "timeout: {what}"),
            Error::Io(m) => write!(f, "io: {m}"),
            Error::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Other(format!("json: {e}"))
    }
}

pub fn other(msg: impl Into<String>) -> Error {
    Error::Other(msg.into())
}
