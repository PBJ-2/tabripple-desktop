//! 헬퍼와 중개자 사이의 가져오기 프로토콜(버전 1). 헬퍼 쪽과 중개자 쪽이 같이 쓴다.
//!
//! 통로: 부모가 헬퍼를 띄울 때 파이프 두 개를 물려준다. 헬퍼는 fd 4에 요청을 쓰고 fd 3에서 답을 읽는다.
//! 틀 하나: `[머리 길이 u32 BE][본문 길이 u32 BE][머리: JSON][본문: 바이트]`. 길이는 읽기 전에 상한과 견준다.
//!
//! 요청 머리(헬퍼 → 중개자, 모르는 칸은 거부):
//! `{"v":1,"id":7,"method":"GET","url":"https://…","headers":[["accept","text/html"]],"credentials":true,"timeout_ms":30000}`
//! (선택 칸 `"max_bytes":2097152`: 이 응답 본문의 상한)
//! 답 머리(중개자 → 헬퍼): `{"v":1,"id":7,"status":200,"headers":[["content-type","text/html"]]}`,
//! 실패면 `{"v":1,"id":7,"status":0,"headers":[],"error":"…"}`. 리다이렉트는 따라가지 않고 그대로 돌려준다(헬퍼가 다음 걸음을 새로 요청한다).
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const VERSION: u32 = 1;

/// 헬퍼가 중개자의 답을 읽는 파일 기술자.
pub const HELPER_REPLY_FD: i32 = 3;
/// 헬퍼가 요청을 쓰는 파일 기술자.
pub const HELPER_REQUEST_FD: i32 = 4;

/// 요청 머리(JSON) 상한. 넘으면 틀 자체가 잘못된 것으로 보고 통로를 닫는다.
pub const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1024;
/// 요청 본문 상한(페이지의 POST 등).
pub const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
/// 답 머리 상한.
pub const MAX_REPLY_HEADER_BYTES: usize = 256 * 1024;
/// 답 본문 상한(요청 하나). 중개자의 한도가 이보다 작을 수 있다.
pub const MAX_REPLY_BODY_BYTES: usize = 32 * 1024 * 1024;

/// 요청 칸 하나하나의 상한. 넘으면 그 요청만 거절한다(통로는 그대로).
pub const MAX_URL_BYTES: usize = 8 * 1024;
pub const MAX_HEADERS: usize = 64;
pub const MAX_HEADER_NAME_BYTES: usize = 128;
pub const MAX_HEADER_VALUE_BYTES: usize = 8 * 1024;
/// 답의 오류 글 상한(글자 수).
pub const MAX_ERROR_CHARS: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FetchRequest {
    pub v: u32,
    /// 헬퍼가 고르는 번호. 답이 끝날 때까지 같은 번호를 다시 쓰면 통로를 닫는다.
    pub id: u32,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// 엔진의 규칙으로 이 요청에 쿠키를 실어도 되는가. 실을 쿠키는 중개자가 고른다.
    pub credentials: bool,
    pub timeout_ms: u64,
    /// 이 응답 본문의 상한(풀린 바이트). 있으면 중개자는 자기 한도와 이 값 가운데 작은 쪽에서 읽기를 멈추고 요청을 실패시킨다
    /// (헬퍼가 어차피 버릴 큰 본문을 끝까지 받거나 바이트 예산에서 빼지 않는다). 없으면 중개자 한도만 쓴다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FetchReply {
    pub v: u32,
    pub id: u32,
    /// 실패면 0.
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl FetchReply {
    pub fn failed(id: u32, message: impl Into<String>) -> FetchReply {
        let message: String = message.into();
        FetchReply { v: VERSION, id, status: 0, headers: Vec::new(), error: Some(message.chars().take(MAX_ERROR_CHARS).collect()) }
    }
}

#[derive(Debug)]
pub enum FrameError {
    /// 틀 경계에서 입력이 끝났다(정상 종료).
    Eof,
    Io(std::io::Error),
    /// 길이가 상한을 넘었다(읽기 전에 거절했다).
    TooLarge { what: &'static str, len: usize, max: usize },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Eof => f.write_str("end of input"),
            FrameError::Io(e) => write!(f, "read failed: {e}"),
            FrameError::TooLarge { what, len, max } => write!(f, "{what} of {len} bytes is over the {max} byte limit"),
        }
    }
}

/// 틀 하나를 만든다.
pub fn encode_frame(header: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + header.len() + body.len());
    out.extend_from_slice(&(header.len() as u32).to_be_bytes());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(header);
    out.extend_from_slice(body);
    out
}

/// 길이 앞머리 8바이트를 풀고 상한과 견준다.
pub fn check_lengths(prefix: [u8; 8], max_header: usize, max_body: usize) -> Result<(usize, usize), FrameError> {
    let h = u32::from_be_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]) as usize;
    let b = u32::from_be_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]) as usize;
    if h == 0 || h > max_header {
        return Err(FrameError::TooLarge { what: "frame header", len: h, max: max_header });
    }
    if b > max_body {
        return Err(FrameError::TooLarge { what: "frame body", len: b, max: max_body });
    }
    Ok((h, b))
}

/// 틀 하나를 동기로 읽는다(헬퍼 쪽). 상한을 넘는 길이는 메모리를 잡기 전에 거절한다.
pub fn read_frame<R: Read>(r: &mut R, max_header: usize, max_body: usize) -> Result<(Vec<u8>, Vec<u8>), FrameError> {
    let mut prefix = [0u8; 8];
    let mut got = 0;
    while got < prefix.len() {
        match r.read(&mut prefix[got..]) {
            Ok(0) if got == 0 => return Err(FrameError::Eof),
            Ok(0) => return Err(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let (h, b) = check_lengths(prefix, max_header, max_body)?;
    let mut header = vec![0u8; h];
    r.read_exact(&mut header).map_err(FrameError::Io)?;
    let mut body = vec![0u8; b];
    r.read_exact(&mut body).map_err(FrameError::Io)?;
    Ok((header, body))
}

#[cfg(feature = "broker")]
/// 틀 하나를 비동기로 읽는다(중개자 쪽).
pub async fn read_frame_async<R: tokio::io::AsyncRead + Unpin>(r: &mut R, max_header: usize, max_body: usize) -> Result<(Vec<u8>, Vec<u8>), FrameError> {
    use tokio::io::AsyncReadExt;
    let mut prefix = [0u8; 8];
    let mut got = 0;
    while got < prefix.len() {
        match r.read(&mut prefix[got..]).await {
            Ok(0) if got == 0 => return Err(FrameError::Eof),
            Ok(0) => return Err(FrameError::Io(std::io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let (h, b) = check_lengths(prefix, max_header, max_body)?;
    let mut header = vec![0u8; h];
    r.read_exact(&mut header).await.map_err(FrameError::Io)?;
    let mut body = vec![0u8; b];
    r.read_exact(&mut body).await.map_err(FrameError::Io)?;
    Ok((header, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_lengths_are_checked_before_reading() {
        let req = FetchRequest { v: 1, id: 9, method: "GET".into(), url: "https://a.test/".into(), headers: vec![("accept".into(), "*/*".into())], credentials: true, timeout_ms: 5, max_bytes: Some(64) };
        let frame = encode_frame(&serde_json::to_vec(&req).unwrap(), b"body");
        let (h, b) = read_frame(&mut &frame[..], 1024, 1024).unwrap();
        assert_eq!(serde_json::from_slice::<FetchRequest>(&h).unwrap(), req);
        assert_eq!(b, b"body");
        // 상한을 넘는 길이: 본문을 읽지 않고 거절
        let mut huge = Vec::new();
        huge.extend_from_slice(&10u32.to_be_bytes());
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(read_frame(&mut &huge[..], 1024, 1024), Err(FrameError::TooLarge { .. })));
        // 빈 머리, 잘린 틀, 빈 입력
        assert!(matches!(read_frame(&mut &encode_frame(b"", b"")[..], 1024, 1024), Err(FrameError::TooLarge { .. })));
        assert!(matches!(read_frame(&mut &frame[..frame.len() - 1], 1024, 1024), Err(FrameError::Io(_))));
        assert!(matches!(read_frame(&mut &b""[..], 1024, 1024), Err(FrameError::Eof)));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let bad = br#"{"v":1,"id":1,"method":"GET","url":"https://a.test/","headers":[],"credentials":false,"timeout_ms":1,"cookies":"x"}"#;
        assert!(serde_json::from_slice::<FetchRequest>(bad).is_err());
        let bad_header = br#"{"v":1,"id":1,"method":"GET","url":"https://a.test/","headers":[["a","b","c"]],"credentials":false,"timeout_ms":1}"#;
        assert!(serde_json::from_slice::<FetchRequest>(bad_header).is_err());
    }
}
