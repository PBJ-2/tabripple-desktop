use crate::*;
use futures_util::{SinkExt, StreamExt};
use std::collections::{BTreeMap, HashSet};
use tokio::time::{Instant, interval_at, sleep, timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use tokio_tungstenite::tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig};

#[cfg(test)]
mod tests;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, PartialEq, Eq)]
pub enum ListenerExit { Revoked, Stopped }

enum Disconnect { Exit(ListenerExit), Restart, Retry }

fn socket_url(endpoint: &Endpoint) -> Result<Url> {
    let mut url = endpoint.base.join("v2/ws")?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme).map_err(|_| anyhow::anyhow!("invalid websocket scheme"))?;
    Ok(url)
}

async fn upgrade(url: &Url, token: &str) -> Result<Socket> {
    let mut req = url.as_str().into_client_request()?;
    let h = req.headers_mut();
    h.insert(w::HEADER_SYNC, w::PROTOCOL_VERSION.parse()?);
    h.insert(w::HEADER_CLIENT, AGENT.parse()?);
    h.insert("authorization", format!("Bearer {token}").parse()?);
    let cfg = WebSocketConfig::default().max_message_size(Some(8192)).max_frame_size(Some(8192));
    Ok(timeout(Duration::from_secs(30), connect_async_with_config(req, Some(cfg), false)).await??.0)
}

pub struct Notifications {
    ws: Socket,
    heartbeat: tokio::time::Interval,
    last: Instant,
}

impl Notifications {
    pub async fn next(&mut self) -> Result<w::ServerMessage> {
        loop {
            let frame = tokio::select! {
                _ = self.heartbeat.tick() => {
                    ensure!(self.last.elapsed() < Duration::from_secs(75), "sync socket heartbeat expired");
                    self.ws.send(Message::Ping(Default::default())).await?;
                    continue;
                }
                frame = self.ws.next() => frame.context("sync socket closed")??,
            };
            self.last = Instant::now();
            match frame {
                Message::Text(text) => return Ok(serde_json::from_str(&text)?),
                Message::Close(Some(frame)) if u16::from(frame.code) == w::WS_CLOSE_REVOKED => return Ok(w::ServerMessage::Revoked),
                Message::Close(_) => anyhow::bail!("sync socket closed"),
                _ => {}
            }
        }
    }
}

/// Equal jitter, capped at five minutes, while honoring a server retry hint.
pub fn retry_delay(attempt: u32, error: &anyhow::Error) -> Duration {
    let ms = (2000u64 << attempt.min(8)).min(300_000);
    let delay = jitter(ms / 2, ms).unwrap_or(Duration::from_millis(ms));
    let minimum = error.downcast_ref::<ApiError>().and_then(|e| e.retry_after).unwrap_or(0);
    delay.max(Duration::from_secs(minimum))
}

fn jitter(min: u64, max: u64) -> Result<Duration> {
    let n = u64::from_le_bytes(c::random_bytes()?);
    Ok(Duration::from_millis(min + n % (max - min + 1)))
}

impl Client {
    /// Share the WebSocket transport without giving it ownership of the replica.
    pub async fn connect_notifications(&mut self) -> Result<Notifications> {
        let url = socket_url(&self.endpoint)?;
        let ws = match upgrade(&url, self.token().await?).await {
            Err(e) if matches!(e.downcast_ref::<Error>(), Some(Error::Http(r)) if r.status() == StatusCode::UNAUTHORIZED) => {
                self.refresh().await?;
                upgrade(&url, self.token().await?).await?
            }
            result => result?,
        };
        let last = Instant::now();
        let period = Duration::from_secs(30);
        Ok(Notifications { ws, heartbeat: interval_at(last + period, period), last })
    }

    /// Drives an active or pending device. On hello, catch up before notifying
    /// the caller. Drop/cancel the future to stop even during reconnect waits.
    pub async fn listen(&mut self, mut callback: impl FnMut(&Self, &w::ServerMessage) -> bool) -> Result<ListenerExit> {
        // An old device ID can be replaced only once. Keep this set across reconnects.
        let mut seen = HashSet::new();
        let mut notify = |client: &Self, event: &w::ServerMessage| {
            if let w::ServerMessage::DeviceReplaced { replacement } = event
                && !seen.insert(replacement.replaces.clone())
            { return true; }
            callback(client, event)
        };
        let url = socket_url(&self.endpoint)?;
        let mut backoff = 1000u64;
        loop {
            if self.id.revoked { return Ok(ListenerExit::Revoked); }
            let delay = match self.connect_once(&url, &mut notify, &mut backoff).await {
                Ok(Disconnect::Exit(reason)) => return Ok(reason),
                Ok(Disconnect::Restart) => jitter(1000, 10_000)?,
                Ok(Disconnect::Retry) => jitter(0, backoff)?,
                Err(e) if self.id.revoked || e.downcast_ref::<RejoinRequired>().is_some() => return Err(e),
                Err(e) => {
                    if let Some(api) = e.downcast_ref::<ApiError>() {
                        eprintln!("sync listener reconnecting after HTTP {}", api.status);
                    } else {
                        eprintln!("sync listener reconnecting after connection or catch-up failure");
                    }
                    jitter(0, backoff)?
                }
            };
            sleep(delay).await;
            backoff = (backoff * 2).min(60_000);
        }
    }

    async fn connect_once(&mut self, url: &Url, notify: &mut impl FnMut(&Self, &w::ServerMessage) -> bool, backoff: &mut u64) -> Result<Disconnect> {
        match upgrade(url, self.token().await?).await {
            Ok(ws) => self.connected(ws, notify, backoff).await,
            Err(e) if matches!(e.downcast_ref::<Error>(), Some(Error::Http(r)) if r.status() == StatusCode::UNAUTHORIZED) => {
                self.refresh().await?;
                Ok(Disconnect::Retry)
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn connected(&mut self, mut ws: Socket, notify: &mut impl FnMut(&Self, &w::ServerMessage) -> bool, backoff: &mut u64) -> Result<Disconnect> {
        let period = Duration::from_secs(30);
        let mut last = Instant::now();
        let mut heartbeat = interval_at(last + period, period);
        let mut greeted = false;
        loop {
            let frame = tokio::select! {
                _ = heartbeat.tick() => {
                    if last.elapsed() > Duration::from_secs(75) || ws.send(Message::Ping(Default::default())).await.is_err() {
                        return Ok(Disconnect::Retry);
                    }
                    if greeted && self.id.ring.is_some() {
                        let previous = self.pending_reset;
                        self.reset_status().await?;
                        if previous != self.pending_reset {
                            let event = match self.pending_reset {
                                Some(reset) => w::ServerMessage::ResetPending { execute_at: reset.execute_at },
                                None => w::ServerMessage::ResetCleared,
                            };
                            if !notify(self, &event) { return Ok(Disconnect::Exit(ListenerExit::Stopped)); }
                        }
                    }
                    continue;
                }
                frame = ws.next() => frame,
            };
            last = Instant::now();
            match frame {
                Some(Ok(Message::Text(text))) => {
                    let event = serde_json::from_str(&text)?;
                    let mut notices = BTreeMap::new();
                    let mut collect = |notice: w::DeviceReplacement| {
                        notices.insert((notice.replaced_at, notice.replaces.clone()), notice);
                    };
                    match &event {
                        w::ServerMessage::Hello { pending_reset } => {
                            self.pending_reset = *pending_reset;
                            if self.id.ring.is_some() {
                                self.fetch_pages_with_notices(w::limits::MAX_FETCH_LIMIT, &mut collect).await?;
                                self.reset_status().await?;
                            }
                            greeted = true;
                            *backoff = 1000;
                        }
                        w::ServerMessage::Changed { .. } | w::ServerMessage::Keys { .. } if self.id.ring.is_some() => {
                            self.fetch_pages_with_notices(w::limits::MAX_FETCH_LIMIT, &mut collect).await?;
                        }
                        // Treat the frame as a wake-up; the current keyring response has the live queue.
                        w::ServerMessage::RejoinRequest { .. } => {
                            if self.id.ring.is_some() {self.sync_keys_with_notices(&mut collect).await?;}
                        }
                        w::ServerMessage::ResetPending { execute_at } => self.pending_reset = Some(w::PendingReset { execute_at: *execute_at }),
                        w::ServerMessage::ResetCleared => self.pending_reset = None,
                        w::ServerMessage::Revoked => {
                            let exit = self.stop_revoked()?;
                            notify(self, &event);
                            return Ok(exit);
                        }
                        _ => {}
                    }
                    // Preserve the original frame's callback order; restore requests stay private.
                    if !matches!(event, w::ServerMessage::RejoinRequest { .. }) && !notify(self, &event) {
                        return Ok(Disconnect::Exit(ListenerExit::Stopped));
                    }
                    for replacement in notices.into_values() {
                        if !notify(self, &w::ServerMessage::DeviceReplaced { replacement }) {
                            return Ok(Disconnect::Exit(ListenerExit::Stopped));
                        }
                    }
                }
                Some(Ok(Message::Close(frame))) => return match frame.map(|f| u16::from(f.code)) {
                    Some(w::WS_CLOSE_REVOKED) => self.stop_revoked(),
                    Some(w::WS_CLOSE_RESTART) => Ok(Disconnect::Restart),
                    _ => Ok(Disconnect::Retry),
                },
                None | Some(Err(_)) => return Ok(Disconnect::Retry),
                _ => {}
            }
        }
    }

    fn stop_revoked(&mut self) -> Result<Disconnect> {
        self.mark_removed(now()?)?;
        Ok(Disconnect::Exit(ListenerExit::Revoked))
    }
}
