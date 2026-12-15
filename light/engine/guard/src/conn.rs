//! 연결 계층: TCP 연결, 평문/TLS 스트림 하나로 합치기, HTTP 프록시의 CONNECT 터널.
//! 근거: RFC 9110 9.3.6(CONNECT: 응답이 2xx이면 그 연결은 터널이고, 터널이 열리기 전에 서버가 먼저 말하지 않는다), RFC 7235 3.2(407). 확인일 2026-11-17.
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// 연결 하나에 쓰는 시간 상한(한 주소당). 전체 요청 시간은 호출자가 따로 지킨다.
const CONNECT_ATTEMPT: Duration = Duration::from_secs(10);
/// CONNECT 응답 머리의 최대 크기.
const MAX_CONNECT_REPLY: usize = 16 * 1024;

/// 평문 또는 TLS로 감싼 TCP 연결.
pub enum Conn {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Conn {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_write(cx, data),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, data),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_flush(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// 주소 목록을 차례로 시도해 처음 연결되는 것을 쓴다. 모두 실패하면 마지막 오류.
pub async fn connect_any(ips: &[IpAddr], port: u16) -> Result<TcpStream, String> {
    let mut last = "no addresses to connect to".to_string();
    for ip in ips {
        match tokio::time::timeout(CONNECT_ATTEMPT, TcpStream::connect((*ip, port))).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Ok(Err(e)) => last = format!("could not connect to {ip}:{port}: {e}"),
            Err(_) => last = format!("connecting to {ip}:{port} timed out"),
        }
    }
    Err(last)
}

/// `host:port` 꼴(IPv6는 대괄호).
pub fn authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// 프록시에 CONNECT를 보내 `authority`로 가는 터널을 연다. 2xx가 아니면 오류(407은 인증 실패로 알린다).
pub async fn establish_tunnel(stream: &mut TcpStream, authority: &str, authorization: Option<&str>) -> Result<(), String> {
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(a) = authorization {
        req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.map_err(|e| format!("could not send CONNECT to the proxy: {e}"))?;
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let end = loop {
        let n = stream.read(&mut chunk).await.map_err(|e| format!("the proxy connection failed during CONNECT: {e}"))?;
        if n == 0 {
            return Err("the proxy closed the connection during CONNECT".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_CONNECT_REPLY {
            return Err("the proxy's CONNECT reply is too large".into());
        }
    };
    if buf.len() > end {
        return Err("the proxy sent data before the tunnel was ready".into());
    }
    let first = buf.split(|b| *b == b'\r').next().unwrap_or(&[]);
    let first = String::from_utf8_lossy(first);
    let code: u16 = first.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| "the proxy's CONNECT reply is not HTTP".to_string())?;
    match code {
        200..=299 => Ok(()),
        407 => Err("the proxy requires authentication, or rejected the credentials (407)".into()),
        other => Err(format!("the proxy refused CONNECT with status {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorities_bracket_ipv6() {
        assert_eq!(authority("1.2.3.4", 443), "1.2.3.4:443");
        assert_eq!(authority("::1", 443), "[::1]:443");
        assert_eq!(authority("example.com", 8443), "example.com:8443");
    }
}
