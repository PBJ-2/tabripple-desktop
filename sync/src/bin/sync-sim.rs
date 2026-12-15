//! Local test-auth only. Never print tokens, the QR secret or recovery code.
use anyhow::{Context,Result,ensure};
use std::{collections::BTreeMap,fs::{self,OpenOptions},io::Write,os::unix::fs::OpenOptionsExt,path::Path,sync::Arc,time::{SystemTime,UNIX_EPOCH}};
use tabripple_core::session::{SavedSession,SavedWindow,SavedTab};
use tabripple_sync::{Client,Endpoint,PairCode,RecoverySetup,session,store::MemoryStore};

async fn register(ep:&Endpoint,subject:&str,name:&str)->Result<Client>{Client::register(ep.clone(),Arc::new(MemoryStore::default()),ep.test_login(subject).await?,name).await}
async fn publish(c:&mut Client,tag:&str)->Result<()> {
    let ms:i64=SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
    let tab=SavedTab{url:format!("https://roundtrip.invalid/{tag}"),title:format!("roundtrip-title-{tag}"),active:true,..Default::default()};
    let s=SavedSession{windows:vec![SavedWindow{tabs:vec![tab],..Default::default()}]};
    c.stage(session::build(&s,&Default::default(),c.device_id(),tag,ms,&format!("{ms:015}-00000-{}",c.device_id()))?)?;c.flush().await
}
fn snapshot(c:&Client)->BTreeMap<&str,&serde_json::Value>{c.replica().sessions().collect()}
fn qr_file(dir:&Path,name:&str,p:&PairCode)->Result<std::path::PathBuf>{let path=dir.join(name);let mut file=OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;file.write_all(p.payload().as_bytes())?;Ok(path)}
#[tokio::main] async fn main()->Result<()>{
    let origin=std::env::args().nth(1).context("usage: sync-sim ORIGIN PRIVATE-QR-DIRECTORY")?;
    let dir=std::env::args().nth(2).context("missing private QR directory")?;let dir=Path::new(&dir);
    let ep=Endpoint::new(&origin)?;let sub=uuid::Uuid::new_v4().to_string();let mut a=register(&ep,&sub,"A").await?;
    let setup=RecoverySetup::generate()?;let code=setup.code();a.bootstrap(setup,code.rsplit('-').next().unwrap()).await?;
    publish(&mut a,"device-a").await?;
    let mut b=register(&ep,&sub,"B").await?;let p=qr_file(dir,"device-a.qr",&a.create_pairing().await?)?;
    ensure!(b.join_pairing(&PairCode::parse(&fs::read_to_string(p)?)?).await?,"QR not ready");
    let mut c=register(&ep,&sub,"C").await?;c.join_recovery(&code).await?;
    publish(&mut b,"device-b").await?;publish(&mut c,"device-c").await?;
    // A mobile hook is an executable receiving origin, test identity and a fresh
    // single-use QR file. Finish its join/write before the next QR is created.
    for var in ["SYNC_ANDROID_HOOK","SYNC_IOS_HOOK"] {if let Some(exe)=std::env::var_os(var){
        let qr=qr_file(dir,var,&a.create_pairing().await?)?;ensure!(std::process::Command::new(exe).args([&origin,&sub]).arg(qr).status()?.success(),"mobile hook failed");
    }}
    a.fetch_pages(1).await?;b.fetch_pages(1).await?;c.fetch_pages(1).await?;
    ensure!(snapshot(&a).len()>=3 && snapshot(&a)==snapshot(&b) && snapshot(&b)==snapshot(&c),"session replicas differ");
    a.revoke(b.device_id().parse()?).await?;publish(&mut a,"after-rotation").await?;a.fetch().await?;c.fetch().await?;
    ensure!(b.fetch().await.is_err() && snapshot(&a)==snapshot(&c) && !snapshot(&a).contains_key(format!("se.{}",b.device_id()).as_str()),"revocation did not converge");
    println!("Rust roundtrip passed: pairing, recovery, paginated convergence and revocation.");Ok(())
}
