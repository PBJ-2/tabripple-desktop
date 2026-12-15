#![cfg(feature = "simulator")]
use anyhow::{Context, Result};
use std::{sync::Arc, time::Duration};
use tabripple_core::session::SavedSession;
use tabripple_sync::{ApiError, Client, Endpoint, ListenerExit, RecoverySetup, RejoinRequired, session, store::MemoryStore};
use tabripple_sync_proto::wire::ServerMessage;
use tokio::sync::oneshot;

fn edit(c: &mut Client, tick: i64) -> Result<()> {
    let stamp = format!("{tick:015}-00000-{}", c.device_id());
    c.stage(session::build(&SavedSession::default(), &Default::default(), c.device_id(), "test", tick, &stamp)?)
}

/// The roundtrip script supplies a dedicated local database. These manipulations
/// model compaction, backup loss and reset, not HTTP operations available to apps.
fn database_query(sql:&str)->std::process::Command {
    let pg=std::env::var("PG17_BIN").unwrap_or_else(|_|"/opt/homebrew/opt/postgresql@17/bin".into());
    let mut command=std::process::Command::new(format!("{pg}/psql"));
    command.args(["-XqAt","-v","ON_ERROR_STOP=1","-h","127.0.0.1","-p",
        &std::env::var("SYNC_PG_PORT").unwrap_or_else(|_|"55441".into()),"-U","roundtrip","-d","postgres","-c",sql]);
    command
}
fn database(sql:&str)->Result<()> {
    anyhow::ensure!(database_query(sql).status()?.success(),"test database operation failed");
    Ok(())
}
fn database_value(sql:&str)->Result<String> {
    let output=database_query(sql).output()?;
    anyhow::ensure!(output.status.success(),"test database query failed");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
fn restore_device_rows(account:uuid::Uuid)->Result<()> {
    database(&format!("UPDATE accounts SET storage_gen='restored',gen_reason='restore' WHERE id='{account}'; \
        DELETE FROM devices WHERE account_id='{account}'; \
        DELETE FROM wraps WHERE account_id='{account}' AND holder <> 'recovery'"))
}

#[tokio::test]
#[ignore = "requires external sync-server binary"]
async fn recovery_after_the_only_active_device_turns_off() -> Result<()> {
    let endpoint = Endpoint::new(&std::env::var("SYNC_TEST_ORIGIN")?)?;
    let subject = uuid::Uuid::new_v4().to_string();
    let mut old = Client::register(endpoint.clone(), Arc::new(MemoryStore::default()), endpoint.test_login(&subject).await?, "Old").await?;
    let setup = RecoverySetup::generate()?;
    let code = setup.code();
    old.bootstrap(setup, code.rsplit('-').next().unwrap()).await?;
    let account = old.account_id().to_owned();
    let old_id = old.device_id().to_owned();
    old.retire_self().await?;
    let mut new = Client::register(endpoint.clone(), Arc::new(MemoryStore::default()), endpoint.test_login(&subject).await?, "New").await?;
    new.join_recovery(&code).await?;
    assert!(new.is_active());
    assert!(new.member_name(&old_id).is_none());
    assert_eq!(database_value(&format!("SELECT current_epoch FROM accounts WHERE id='{account}'"))?, "2");
    Ok(())
}

#[tokio::test]
#[ignore = "requires external sync-server binary"]
async fn restart_conflict_full_scan_and_reset_barrier() -> Result<()> {
    let endpoint = Endpoint::new(&std::env::var("SYNC_TEST_ORIGIN")?)?;
    let subject = uuid::Uuid::new_v4().to_string();
    let store = Arc::new(MemoryStore::default());
    let mut a = Client::register(endpoint.clone(), store.clone(), endpoint.test_login(&subject).await?, "A").await?;
    let setup = RecoverySetup::generate()?;
    let code = setup.code();
    a.bootstrap(setup, &code[code.len()-4..]).await?;
    a.refresh().await?;
    let mut stale = Client::resume(endpoint.clone(), store)?;
    edit(&mut a, 1)?; a.flush().await?;
    stale.fetch().await?;
    edit(&mut a, 2)?; a.flush().await?;
    edit(&mut stale, 3)?; stale.flush().await?; // stale base loses CAS, newer HLC wins
    a.fetch().await?;
    assert_eq!(a.replica().sessions().next().unwrap().1["updatedAt"], 3);

    let mut b = Client::register(endpoint.clone(), Arc::new(MemoryStore::default()), endpoint.test_login(&subject).await?, "B").await?;
    let qr = b.create_pairing().await?;
    assert!(!b.join_pairing(&qr).await?);
    a.approve_pairing(&qr).await?;
    assert!(b.join_pairing(&qr).await?);
    let archive = tabripple_sync::data::archive_id(&uuid::Uuid::new_v4().to_string()).unwrap();
    a.stage_archive(archive.clone(), tabripple_sync::data::ArchiveRecord {
        url: "https://example.org/".into(), title: "Archived".into(), archived_at: tabripple_core::util::now_ms(),
        device: a.device_id().to_owned(), deleted: None, delete_reason: None,
    });
    a.stage_site("mail.example.org", true)?;
    a.flush_data(tabripple_sync::data::DataKinds { sites: true, archive: true, ..Default::default() }).await?;
    b.fetch().await?;
    assert_eq!(b.sites().collect::<Vec<_>>(), [("mail.example.org".into(), true)]);
    assert_eq!(b.archives().next().map(|(id, e)| (id.to_owned(), e.url)), Some((archive.clone(), "https://example.org/".into())));
    b.delete_archive(&archive, tabripple_sync::data::ArchiveDeletion::User)?;
    b.stage_site("mail.example.org", false)?;
    b.flush_data(tabripple_sync::data::DataKinds { sites: true, archive: true, ..Default::default() }).await?;
    a.fetch().await?;
    assert_eq!(a.sites().collect::<Vec<_>>(), [("mail.example.org".into(), false)]);
    assert!(a.archives().any(|(id, record)| id == archive && record.deleted.is_some()));
    edit(&mut b, 4)?; b.flush().await?;
    let account: uuid::Uuid = a.account_id().parse()?;
    database(&format!("UPDATE accounts SET floor=head, reset_due_at=now()+interval '7 days' WHERE id='{account}'"))?;
    a.fetch_pages(1).await?; // delta 410; full page 2 is below the floor
    assert_eq!(a.replica().sessions().count(), 2);
    assert!(a.pending_reset().is_some());
    b.reset_status().await?;
    assert!(b.pending_reset().is_some());
    b.cancel_reset().await?;
    assert!(b.pending_reset().is_none());
    a.reset_status().await?;
    assert!(a.pending_reset().is_none());
    let cursor = a.replica().cursor();
    database(&format!("DELETE FROM records WHERE account_id='{account}'; UPDATE accounts SET storage_gen='restore1',gen_reason='restore',record_count=0, bytes=0, floor=0,head=0 WHERE id='{account}'"))?;
    a.fetch().await?; a.flush().await?; a.fetch().await?;
    assert!(a.replica().cursor() < cursor);
    assert_eq!(a.replica().sessions().count(), 1); // restore only our own session
    database(&format!("UPDATE accounts SET storage_gen='reset1',gen_reason='reset' WHERE id='{account}'"))?;
    edit(&mut a, 5)?;
    let failure = a.flush().await.unwrap_err();
    assert_eq!(failure.downcast_ref::<ApiError>().context("expected generation barrier")?.reason.as_deref(), Some("reset"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires external sync-server binary"]
async fn backup_restore_three_devices_converge_and_preserve_checkpoint() -> Result<()> {
    let ep = Endpoint::new(&std::env::var("SYNC_TEST_ORIGIN")?)?;
    let sub = uuid::Uuid::new_v4().to_string();
    let store = Arc::new(MemoryStore::default());
    let mut a = Client::register(ep.clone(), store.clone(), ep.test_login(&sub).await?, "A").await?;
    let setup = RecoverySetup::generate()?;
    let code = setup.code();
    a.bootstrap(setup, &code[code.len()-4..]).await?;
    let mut revoked = Client::register(ep.clone(), Arc::new(MemoryStore::default()), ep.test_login(&sub).await?, "B").await?;
    assert!(revoked.join_pairing(&a.create_pairing().await?).await?);
    let mut peer = Client::register(ep.clone(), Arc::new(MemoryStore::default()), ep.test_login(&sub).await?, "B").await?;
    assert!(peer.join_pairing(&a.create_pairing().await?).await?);
    let mut third = Client::register(ep.clone(), Arc::new(MemoryStore::default()), ep.test_login(&sub).await?, "C").await?;
    assert!(third.join_pairing(&a.create_pairing().await?).await?);
    a.revoke(revoked.device_id().parse()?).await?;
    edit(&mut peer, 2)?; peer.flush().await?;
    edit(&mut third, 3)?; third.flush().await?;
    edit(&mut a, 1)?; a.flush().await?;
    a.fetch().await?;
    let old_device = a.device_id().to_owned();
    let cursor = a.replica().cursor();
    let account: uuid::Uuid = a.account_id().parse()?;
    let path = std::path::Path::new(&std::env::var("SYNC_SCRATCH")?).join(format!("restore-{account}.checkpoint"));
    let vault = tabripple_core::vault::Vault::ephemeral();
    edit(&mut a, 4)?; // Offline edit must survive re-registration and restart.
    a.checkpoint(&vault, &path)?;
    let result = async {
        restore_device_rows(account)?;
        let failure = a.fetch().await.unwrap_err();
        assert_eq!(failure.downcast_ref::<RejoinRequired>(), Some(&RejoinRequired::DeviceAuthenticationLost));
        assert_eq!(a.replica().cursor(), cursor);
        a.rejoin_after_restore(Some(ep.test_login(&sub).await?)).await?;
        drop(a);
        let mut a = Client::resume(ep.clone(), store)?;
        a.load_checkpoint(&vault, &path)?;
        assert_ne!(a.device_id(), old_device);
        a.fetch().await?; a.flush().await?; a.fetch().await?;
        let sessions = a.replica().sessions().collect::<Vec<_>>();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].0, format!("se.{}", a.device_id()));
        assert_eq!(sessions[0].1["updatedAt"], 4);
        let login=ep.test_login(&sub).await?;
        // Keep A online: the WebSocket should wake it when B submits proof.
        tokio::time::timeout(Duration::from_secs(12),async {
            tokio::select! {
                joined=peer.rejoin_after_restore(Some(login))=>joined,
                stopped=a.listen(|_,_|true)=>anyhow::bail!("approver listener stopped: {:?}",stopped?),
            }
        }).await??;
        // Join C with no socket on the approver; HTTP catch-up drains the queue.
        let login=ep.test_login(&sub).await?;
        tokio::time::timeout(Duration::from_secs(12),async {
            let poll=async {loop {a.fetch().await?;tokio::time::sleep(Duration::from_millis(100)).await;}};
            tokio::select! {joined=third.rejoin_after_restore(Some(login))=>joined, failed=poll=>failed}
        }).await??;
        peer.fetch().await?;peer.flush().await?;
        third.fetch().await?;third.flush().await?;
        assert!(revoked.rejoin_after_restore(Some(ep.test_login(&sub).await?)).await.is_err());
        assert_eq!(revoked.fetch().await.unwrap_err().downcast_ref::<RejoinRequired>(), Some(&RejoinRequired::RestoredStorage));
        let expected=std::collections::BTreeMap::from([(format!("se.{}",a.device_id()),4),
            (format!("se.{}",peer.device_id()),2),(format!("se.{}",third.device_id()),3)]);
        for c in [&mut a,&mut peer,&mut third] {
            c.fetch_pages(1).await?;
            let values=c.replica().sessions().map(|(id,rec)|(id.to_owned(),rec["updatedAt"].as_i64().unwrap())).collect::<std::collections::BTreeMap<_,_>>();
            assert_eq!(values,expected);
        }
        Ok(())
    }.await;
    std::fs::remove_file(&path)?;
    result
}

#[tokio::test]
#[ignore = "requires external sync-server binary"]
async fn backup_restore_journal_blocks_post_backup_revocation() -> Result<()> {
    let ep=Endpoint::new(&std::env::var("SYNC_TEST_ORIGIN")?)?;
    let sub=uuid::Uuid::new_v4().to_string();
    let mut a=Client::register(ep.clone(),Arc::new(MemoryStore::default()),ep.test_login(&sub).await?,"A").await?;
    let mut victim=Client::register(ep.clone(),Arc::new(MemoryStore::default()),ep.test_login(&sub).await?,"B").await?;
    let setup=RecoverySetup::generate()?;
    let code=setup.code();
    a.bootstrap(setup,&code[code.len()-4..]).await?;
    assert!(victim.join_pairing(&a.create_pairing().await?).await?);
    let account:uuid::Uuid=a.account_id().parse()?;
    let device:uuid::Uuid=victim.device_id().parse()?;
    database(&format!("CREATE TABLE qa_restore_epoch AS SELECT id,keyring_version,current_epoch,rejoin_verifier \
        FROM accounts WHERE id='{account}';"))?;
    let backup_at=database_value(r#"SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#)?;
    a.revoke(device).await?;
    // Roll back the relevant auth metadata as a pre-revocation backup would.
    // The original journal is deliberately kept outside the restored database.
    database(&format!("UPDATE accounts a SET keyring_version=b.keyring_version,current_epoch=b.current_epoch, \
        rejoin_verifier=b.rejoin_verifier,rotation_pending=false FROM qa_restore_epoch b WHERE a.id=b.id; \
        UPDATE devices SET status='active' WHERE id='{device}'; DROP TABLE qa_restore_epoch;"))?;
    let server=std::path::Path::new(&std::env::var("CARGO_TARGET_DIR")?).join("debug/sync-server");
    let replay=std::process::Command::new(server).args(["restore-finish","--backup-time",&backup_at]).status()?;
    assert!(replay.success());
    assert_eq!(database_value(&format!("SELECT rejoin_disabled FROM accounts WHERE id='{account}'"))?,"t");
    restore_device_rows(account)?;
    let error=victim.rejoin_after_restore(Some(ep.test_login(&sub).await?)).await.unwrap_err();
    let api=error.downcast_ref::<ApiError>().context("journal should reject an otherwise valid proof")?;
    assert_eq!(api.status.as_u16(),403);
    assert_eq!(api.reason.as_deref(),Some("rejoinUnavailable"));
    assert_eq!(database_value(&format!("SELECT count(*) FROM devices WHERE account_id='{account}' AND status='active'"))?,"0");
    Ok(())
}

#[tokio::test]
#[ignore = "requires external sync-server binary"]
async fn listener_fetches_on_change_and_stops_on_revocation() -> Result<()> {
    let ep = Endpoint::new(&std::env::var("SYNC_TEST_ORIGIN")?)?;
    let sub = uuid::Uuid::new_v4().to_string();
    let mut a = Client::register(ep.clone(), Arc::new(MemoryStore::default()), ep.test_login(&sub).await?, "A").await?;
    let mut b = Client::register(ep.clone(), Arc::new(MemoryStore::default()), ep.test_login(&sub).await?, "B").await?;
    let setup = RecoverySetup::generate()?; let code = setup.code();
    a.bootstrap(setup, &code[code.len()-4..]).await?;
    b.join_recovery(&code).await?;
    let id = b.device_id().parse()?;
    let (ready, hello) = oneshot::channel(); let mut ready = Some(ready);
    let (seen, changed) = oneshot::channel(); let mut seen = Some(seen);
    let listen = tokio::spawn(async move {
        b.listen(|c, event| {
            if matches!(event, ServerMessage::Hello { .. }) {
                if let Some(tx) = ready.take() { tx.send(()).unwrap(); }
            } else if matches!(event, ServerMessage::Changed { .. }) && c.replica().sessions().count() == 1 && let Some(tx) = seen.take() { tx.send(()).unwrap(); }
            true
        }).await
    });
    let deadline = Duration::from_secs(8);
    tokio::time::timeout(deadline, hello).await??;
    edit(&mut a, 6)?; a.flush().await?;
    tokio::time::timeout(deadline, changed).await??;
    a.revoke(id).await?;
    assert_eq!(tokio::time::timeout(deadline, listen).await???, ListenerExit::Revoked);
    Ok(())
}
