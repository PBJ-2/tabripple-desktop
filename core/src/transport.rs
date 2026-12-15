//! CDP 전송로. 보내기는 `Transport`, 받기는 `Link::incoming` 채널로 갈라 두어
//! 테스트(WebSocket)와 제품(CEF 안의 DevTools 메시지)이 같은 코드 위에 얹힌다.
use crate::error::{Error, Result};
use std::sync::Arc;
use tokio::sync::mpsc;

/// JSON 메시지 한 건을 브라우저로 보낸다. 막지 않고 바로 돌아와야 한다.
pub trait Transport: Send + Sync + 'static {
    fn send(&self, msg: String) -> Result<()>;
}

/// 보내는 쪽 + 받는 쪽 한 쌍.
pub struct Link {
    pub transport: Arc<dyn Transport>,
    pub incoming: mpsc::UnboundedReceiver<String>,
}

struct ChannelTransport(mpsc::UnboundedSender<String>);

impl Transport for ChannelTransport {
    fn send(&self, msg: String) -> Result<()> {
        self.0.send(msg).map_err(|_| Error::Closed)
    }
}

struct CallbackTransport<F>(F);

impl<F: Fn(String) -> Result<()> + Send + Sync + 'static> Transport for CallbackTransport<F> {
    fn send(&self, msg: String) -> Result<()> {
        (self.0)(msg)
    }
}

/// 받은 메시지를 `Link`로 밀어 넣는 입구. 다른 스레드에서 불러도 된다.
#[derive(Clone)]
pub struct Incoming(mpsc::UnboundedSender<String>);

impl Incoming {
    pub fn push(&self, msg: String) {
        let _ = self.0.send(msg);
    }
}

/// 함수로 보내고 `Incoming::push`로 받는 전송로.
///
/// CEF 연결 자리(다음 단계): `send`는 `CefBrowserHost::send_dev_tools_message`(또는 파이프 쓰기)를 부르고,
/// `CefDevToolsMessageObserver::on_dev_tools_message`/`on_dev_tools_event`가 받은 JSON을 `Incoming::push`로 넘긴다.
pub fn callback_link<F>(send: F) -> (Link, Incoming)
where
    F: Fn(String) -> Result<()> + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    (Link { transport: Arc::new(CallbackTransport(send)), incoming: rx }, Incoming(tx))
}

/// 브라우저 수준 WebSocket(`--remote-debugging-port`)에 붙는다. 테스트용.
pub async fn connect_ws(url: &str) -> Result<Link> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
    let cfg = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
    let (ws, _) = tokio_tungstenite::connect_async_with_config(url, Some(cfg), false)
        .await
        .map_err(|e| Error::Io(e.to_string()))?;
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(Message::text(m)).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(Ok(m)) = stream.next().await {
            if let Message::Text(t) = m {
                if in_tx.send(t.to_string()).is_err() {
                    break;
                }
            }
        }
    });
    Ok(Link { transport: Arc::new(ChannelTransport(out_tx)), incoming: in_rx })
}

/// 파이프 전송로(`--remote-debugging-pipe`): 메시지는 UTF-8 JSON 한 건 + NUL 한 바이트. 읽기·쓰기는 각자 스레드가 맡는다.
///
/// CEF 안에서는 브라우저 프로세스가 자기 fd 3(읽기)·4(쓰기)에서 이 파이프를 열므로,
/// `CefInitialize` 전에 파이프 두 쌍을 만들어 fd 3·4로 `dup2`하고 `--remote-debugging-pipe`를 켠 뒤
/// 반대쪽 끝을 `pipe_link`에 넘기면 같은 프로세스 안에서 브라우저 수준 CDP가 된다.
pub fn pipe_link<R, W>(reader: R, mut writer: W) -> Link
where
    R: std::io::Read + Send + 'static,
    W: std::io::Write + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        while let Some(m) = out_rx.blocking_recv() {
            if writer.write_all(m.as_bytes()).and_then(|_| writer.write_all(&[0])).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        let mut r = std::io::BufReader::new(reader);
        let mut buf = Vec::with_capacity(PIPE_BUF_NORMAL);
        while let Some(msg) = next_message(&mut r, &mut buf) {
            if in_tx.send(msg).is_err() {
                break;
            }
        }
    });
    Link { transport: Arc::new(ChannelTransport(out_tx)), incoming: in_rx }
}

/// 파이프 읽기 버퍼의 평소 크기. 이보다 큰 메시지(MHTML 같은 수십 MB)를 받고 나면 버퍼를 이 크기로 되돌린다.
const PIPE_BUF_NORMAL: usize = 64 * 1024;
/// 이 크기를 넘게 자란 버퍼는 메시지 하나를 받은 뒤 붙들고 있지 않는다.
const PIPE_BUF_KEEP: usize = 1024 * 1024;

/// 파이프에서 메시지 한 건(NUL까지)을 읽는다. 끝나거나 읽기 오류면 None.
/// 큰 메시지를 받아 버퍼가 `PIPE_BUF_KEEP`보다 커졌으면 그 버퍼를 통째로 메시지 글로 넘기고(복사하지 않는다) 새 평소 크기 버퍼로 바꾼다:
/// 한 번의 큰 응답 때문에 읽기 스레드가 수십 MB를 영영 쥐고 있지 않게 한다.
fn next_message(r: &mut impl std::io::BufRead, buf: &mut Vec<u8>) -> Option<String> {
    buf.clear();
    match r.read_until(0, buf) {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    if buf.last() == Some(&0) {
        buf.pop();
    }
    if buf.capacity() > PIPE_BUF_KEEP {
        let big = std::mem::replace(buf, Vec::with_capacity(PIPE_BUF_NORMAL));
        return Some(String::from_utf8(big).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()));
    }
    Some(String::from_utf8_lossy(buf).into_owned())
}

#[cfg(test)]
mod pipe_tests {
    use super::*;

    #[test]
    fn a_large_message_does_not_leave_a_large_buffer_behind() {
        let big = "x".repeat(20 * 1024 * 1024);
        let mut wire = Vec::new();
        wire.extend_from_slice(b"{\"id\":1}\0");
        wire.extend_from_slice(big.as_bytes());
        wire.push(0);
        wire.extend_from_slice("{\"id\":2,\"v\":\"é\"}".as_bytes());
        wire.push(0);
        let mut r = std::io::BufReader::new(std::io::Cursor::new(wire));
        let mut buf = Vec::with_capacity(PIPE_BUF_NORMAL);
        assert_eq!(next_message(&mut r, &mut buf).as_deref(), Some("{\"id\":1}"));
        assert!(buf.capacity() <= PIPE_BUF_KEEP, "a small message keeps the buffer small");
        let m = next_message(&mut r, &mut buf).unwrap();
        assert_eq!(m.len(), big.len());
        assert!(buf.capacity() <= PIPE_BUF_NORMAL, "the 20 MiB buffer was handed to the message, not kept: {}", buf.capacity());
        assert_eq!(next_message(&mut r, &mut buf).as_deref(), Some("{\"id\":2,\"v\":\"é\"}"));
        assert!(buf.capacity() <= PIPE_BUF_KEEP);
        assert_eq!(next_message(&mut r, &mut buf), None);
    }

    #[test]
    fn invalid_utf8_is_replaced_not_dropped_even_for_a_large_message() {
        let mut wire = vec![b'a'; 2 * 1024 * 1024];
        wire.push(0xff);
        wire.push(0);
        let mut r = std::io::BufReader::new(std::io::Cursor::new(wire));
        let mut buf = Vec::new();
        let m = next_message(&mut r, &mut buf).unwrap();
        assert!(m.ends_with('\u{fffd}') && m.len() > 2 * 1024 * 1024);
    }
}
