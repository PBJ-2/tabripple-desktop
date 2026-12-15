use super::*;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::protocol::CloseFrame};

#[tokio::test]
async fn key_fetch_failure_reconnects_and_catches_up() -> Result<()> {
    use crate::http_test::{client, keys, reply, ring};
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let mut client = client(&tcp)?;
    let ring = ring(&mut client)?;
    let hello = w::ServerMessage::Hello { pending_reset: None };
    let server = async {
        for failed in [true, false] {
            let (stream, _) = tcp.accept().await?;
            let mut ws = accept_async(stream).await?;
            ws.send(Message::Text(serde_json::to_string(&hello)?.into())).await?;
            if failed {
                reply(&tcp, "GET /v2/keys", 503, serde_json::json!({"error":"unavailable"})).await?;
                continue;
            }
            reply(&tcp, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
            reply(&tcp, "GET /v2/changes?after=0&limit=500&full=1", 200,
                serde_json::json!({"changes":[],"next":7,"more":false,"floor":0,"storageGen":"gen"})).await?;
            reply(&tcp, "GET /v2/reset", 200, serde_json::json!({"storageGen":"gen"})).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let listen = client.listen(|c, event| {
        assert_eq!(event, &hello);
        assert_eq!(c.replica().cursor(), 7);
        false
    });
    let (_, exit) = timeout(Duration::from_secs(5), async { tokio::try_join!(server, listen) }).await??;
    assert_eq!(exit, ListenerExit::Stopped);
    Ok(())
}

#[tokio::test]
async fn listener_delivers_http_and_live_replacements_once() -> Result<()> {
    use crate::http_test::{client, keys, reply, ring};
    use serde_json::json;
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let mut client = client(&tcp)?;
    let ring = ring(&mut client)?;
    let notice = |n| w::DeviceReplacement {
        replaces: uuid::Uuid::new_v4().to_string(), device_id: uuid::Uuid::new_v4().to_string(), replaced_at: n,
    };
    let (keys_only, changes_only, live_first) = (notice(1), notice(2), notice(3));
    let server = async {
        let (stream, _) = tcp.accept().await?;
        let mut ws = accept_async(stream).await?;
        ws.send(Message::Text(r#"{"t":"hello"}"#.into())).await?;
        let mut snapshot = keys(&ring, None, "gen")?;
        snapshot.device_replacements = vec![keys_only.clone()];
        reply(&tcp, "GET /v2/keys", 200, &snapshot).await?;
        reply(&tcp, "GET /v2/changes?after=0&limit=500&full=1", 200, json!({
            "changes":[],"next":7,"more":false,"floor":0,"storageGen":"gen","deviceReplacements":[changes_only],
        })).await?;
        reply(&tcp, "GET /v2/reset", 200, json!({"storageGen":"gen"})).await?;
        for replacement in [&changes_only, &live_first] {
            let event = w::ServerMessage::DeviceReplaced { replacement: replacement.clone() };
            ws.send(Message::Text(serde_json::to_string(&event)?.into())).await?;
        }
        ws.send(Message::Text(r#"{"t":"changed","head":8,"types":[]}"#.into())).await?;
        snapshot.device_replacements.push(live_first.clone());
        reply(&tcp, "GET /v2/keys", 200, &snapshot).await?;
        reply(&tcp, "GET /v2/changes?after=7&limit=500&gen=gen", 200, json!({
            "changes":[],"next":8,"more":false,"floor":0,"storageGen":"gen","deviceReplacements":[changes_only,live_first],
        })).await?;
        ws.send(Message::Text(r#"{"t":"recoveryAttempt"}"#.into())).await?;
        Ok::<(), anyhow::Error>(())
    };
    let mut received = Vec::new();
    let listen = client.listen(|c, event| match event {
        w::ServerMessage::DeviceReplaced { replacement } => {
            assert_eq!(c.replica().cursor(), 7);
            received.push(replacement.clone());
            true
        }
        w::ServerMessage::Hello { .. } => { assert!(received.is_empty()); true }
        w::ServerMessage::Changed { .. } => { assert_eq!(c.replica().cursor(), 8); true }
        w::ServerMessage::RecoveryAttempt => false,
        _ => panic!("unexpected listener event: {event:?}"),
    });
    let (_, exit) = timeout(Duration::from_secs(5), async { tokio::try_join!(server, listen) }).await??;
    assert_eq!(exit, ListenerExit::Stopped);
    assert_eq!(received, vec![keys_only, changes_only, live_first]);
    Ok(())
}

#[tokio::test]
async fn listener_observes_reset_cancelled_without_a_socket_event() -> Result<()> {
    use crate::http_test::{client, keys, reply, ring};
    use serde_json::json;
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let mut client = client(&tcp)?;
    let ring = ring(&mut client)?;
    let server = async {
        let (stream, _) = tcp.accept().await?;
        let mut ws = accept_async(stream).await?;
        ws.send(Message::Text(r#"{"t":"hello"}"#.into())).await?;
        reply(&tcp, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
        reply(&tcp, "GET /v2/changes?after=0&limit=500&full=1", 200,
            json!({"changes":[],"next":0,"more":false,"floor":0,"storageGen":"gen"})).await?;
        reply(&tcp, "GET /v2/reset", 200, json!({"storageGen":"gen","executeAt":123})).await?;
        // No push when another device cancels; the next heartbeat polls the new state.
        assert!(matches!(ws.next().await.transpose()?, Some(Message::Ping(_))));
        reply(&tcp, "GET /v2/reset", 200, json!({"storageGen":"gen"})).await?;
        Ok::<(), anyhow::Error>(())
    };
    let listen = client.listen(|c, event| match event {
        w::ServerMessage::Hello { .. } => { assert_eq!(c.pending_reset().unwrap().execute_at, 123); true }
        w::ServerMessage::ResetCleared => { assert!(c.pending_reset().is_none()); false }
        _ => panic!("unexpected listener event"),
    });
    let (_, exit) = timeout(Duration::from_secs(40), async { tokio::try_join!(server, listen) }).await??;
    assert_eq!(exit, ListenerExit::Stopped);
    Ok(())
}

#[tokio::test]
async fn restart_reconnects_but_revocation_is_terminal() -> Result<()> {
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = Endpoint::new(&format!("http://{}", tcp.local_addr()?))?;
    let server = tokio::spawn(async move {
        for code in [w::WS_CLOSE_RESTART, w::WS_CLOSE_REVOKED] {
            let (stream, _) = tcp.accept().await?;
            let mut ws = accept_async(stream).await?;
            ws.send(Message::Close(Some(CloseFrame { code: code.into(), reason: Default::default() }))).await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let store = Arc::new(store::MemoryStore::default());
    let id = Identity {
        origin: endpoint.base.to_string(), account: "test".into(), device: "pending".into(), name: "test".into(),
        access: b64(c::random_bytes::<32>()?), refresh: b64(c::random_bytes::<32>()?), expires: now()? + 60_000,
        private: c::random_bytes()?, ring: None, candidate: None, revoked: false,
        checkpoint: CheckpointBinding::new(None), refresh_started: None, restore: None, device_secret: None,
        removed_at: None, retired_ring: None,
    };
    let mut client = Client { endpoint: endpoint.clone(), id, store: store.clone(), replica: Replica::default(), pending_reset: None };
    let start = Instant::now();
    let reason = timeout(Duration::from_secs(15), client.listen(|_, _| true)).await??;
    assert_eq!(reason, ListenerExit::Revoked);
    assert!(start.elapsed() >= Duration::from_secs(1));
    let mut resumed = Client::resume(endpoint, store)?;
    assert!(resumed.token().await.is_err());
    server.await??;
    Ok(())
}
