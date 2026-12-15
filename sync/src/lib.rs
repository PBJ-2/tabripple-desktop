//! Stage-one desktop client. A profile owns one `Client` and one secret store;
//! mutating methods are serialized, including refresh-token rotation.
mod keys;
pub mod login;
mod records;
mod ring;
mod socket;
pub mod session;
pub mod store;
pub use records::{Replica, address, bookmark, data, fractional, history, history_path, password, setting};
pub use socket::{ListenerExit, Notifications, retry_delay};
pub use keys::{PairCode, RecoverySetup};
pub use anyhow::Result;
use anyhow::{Context, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::{Duration,SystemTime,UNIX_EPOCH}};
use tabripple_sync_proto::{crypto as c,wire as w};
use url::Url;

fn now()->Result<i64> { Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?) }
fn b64(v:impl AsRef<[u8]>)->String { B64.encode(v) }
fn bytes(s:&str)->Result<Vec<u8>> { Ok(B64.decode(s)?) }
fn fixed<const N:usize>(s:&str)->Result<[u8;N]> { bytes(s)?.try_into().map_err(|_|anyhow::anyhow!("incorrect key length")) }
const AGENT:&str=concat!("macos/",env!("CARGO_PKG_VERSION"));

#[derive(Clone)]
pub struct Endpoint { base:Url, http:reqwest::Client }
impl Endpoint {
    /// Accept an HTTPS origin, or a literal loopback HTTP origin for local testing.
    pub fn new(origin:&str)->Result<Self> {
        let base=Url::parse(origin)?;
        ensure!(base.path()=="/" && base.query().is_none() && base.fragment().is_none() && base.username().is_empty() && base.password().is_none(),"expected a bare origin");
        ensure!(base.scheme()=="https" || (base.scheme()=="http" && matches!(base.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())),"insecure sync origin");
        let http=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30)).build()?;
        Ok(Self { base,http })
    }
    fn req(&self, method:Method,path:&str)->reqwest::RequestBuilder {
        self.http.request(method,format!("{}v2/{path}",self.base)).header(w::HEADER_SYNC,w::PROTOCOL_VERSION).header(w::HEADER_CLIENT,AGENT)
    }
    #[cfg(feature="simulator")]
    pub async fn test_login(&self, subject:&str)->Result<w::LoginResponse> {
        ensure!(self.base.scheme()=="http","test auth requires loopback");
        checked(self.req(Method::POST,"auth/test").json(&serde_json::json!({"sub":subject})).send().await?).await?.limited_json().await
    }
}

#[derive(Debug)]
pub struct ApiError { pub status:StatusCode, pub code:String, pub reason:Option<String>, pub generation:Option<String>, pub retry_after:Option<u64> }
impl std::fmt::Display for ApiError { fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { write!(f,"sync server: {} ({})",self.status,self.code) } }
impl std::error::Error for ApiError {}
trait ResponseBody {
    async fn limited_json<T: serde::de::DeserializeOwned>(self) -> Result<T>;
}
impl ResponseBody for reqwest::Response {
    async fn limited_json<T: serde::de::DeserializeOwned>(mut self) -> Result<T> {
        const LIMIT: usize = 8 * 1024 * 1024;
        ensure!(self.content_length().is_none_or(|n| n <= LIMIT as u64), "oversized sync response");
        let mut data = Vec::new();
        while let Some(part) = self.chunk().await? {
            ensure!(part.len() <= LIMIT - data.len(), "oversized sync response");
            data.extend_from_slice(&part);
        }
        Ok(serde_json::from_slice(&data)?)
    }
}
async fn checked(resp:reqwest::Response)->Result<reqwest::Response> {
    let status=resp.status(); if status.is_success(){return Ok(resp)}
    let retry_after=resp.headers().get("retry-after").and_then(|v|v.to_str().ok()?.parse().ok());
    let v:serde_json::Value=resp.limited_json().await.unwrap_or_default();
    Err(ApiError { status, code:v["error"].as_str().unwrap_or("unknown").into(), reason:v["genReason"].as_str().or_else(||v["reason"].as_str()).map(String::from), generation:v["storageGen"].as_str().map(String::from),retry_after }.into())
}
/// Losing authentication does not prove a restore: a revoked device can also get HTTP 401.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejoinRequired { DeviceAuthenticationLost, Removed, RestoredStorage, AwaitingActivation }
impl std::fmt::Display for RejoinRequired {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        f.write_str(match self {
            Self::DeviceAuthenticationLost => "sync device authentication lost; sign in again",
            Self::Removed => "device was removed from sync",
            Self::RestoredStorage => "sync storage was restored and this device has no keyring wrap",
            Self::AwaitingActivation => "waiting for an active sync device to approve the restore request",
        })
    }
}
impl std::error::Error for RejoinRequired {}

#[derive(Clone,Default,Serialize,Deserialize)]
struct CheckpointBinding { local_id:String, legacy_device:Option<String> }
impl CheckpointBinding {
    fn new(legacy_device:Option<String>)->Self {
        Self {local_id:uuid::Uuid::new_v4().to_string(),legacy_device}
    }
}
#[derive(Clone,Serialize,Deserialize)]
struct RestoreBinding {
    previous_device:String,
    completed:bool,
    #[serde(default)] requested_until:Option<i64>,
}

#[derive(Clone,Serialize,Deserialize)]
struct Identity {
    origin:String, account:String, device:String, name:String, access:String, refresh:String, expires:i64,
    private:[u8;32], ring:Option<ring::Signed>, candidate:Option<ring::Signed>, revoked:bool,
    #[serde(default)] checkpoint:CheckpointBinding,
    #[serde(default)] refresh_started:Option<i64>,
    #[serde(default)] restore:Option<RestoreBinding>,
    #[serde(default)] device_secret:Option<[u8; c::KEY_LEN]>,
    #[serde(default)] removed_at:Option<i64>,
    #[serde(default)] retired_ring:Option<ring::Signed>,
}
pub struct Client { endpoint:Endpoint, id:Identity, store:Arc<dyn store::SecretStore>, pub(crate) replica:Replica, pending_reset:Option<w::PendingReset> }
impl Client {
    /// Consume the short-lived login result from the platform's login flow.
    pub async fn register(endpoint:Endpoint, store:Arc<dyn store::SecretStore>, login:w::LoginResponse, name:&str)->Result<Self> {
        ensure!(store.load()?.is_none(),"profile already registered");
        uuid::Uuid::parse_str(&login.account_id)?;
        let secret=c::random_bytes()?;
        let d=Self::register_device(&endpoint,&login,&secret).await?;
        let id=Identity {origin:endpoint.base.to_string(),account:login.account_id,device:d.device_id,name:name.into(),access:d.access_token,refresh:d.refresh_token,expires:now()? + d.expires_in*1000,private:c::random_bytes()?,ring:None,candidate:None,revoked:false,checkpoint:CheckpointBinding::new(None),refresh_started:None,restore:None,device_secret:Some(secret),removed_at:None,retired_ring:None};
        let client=Self{endpoint,id,store,replica:Replica::default(),pending_reset:None}; client.save()?; Ok(client)
    }
    async fn register_device(endpoint:&Endpoint,login:&w::LoginResponse,secret:&[u8; c::KEY_LEN])->Result<w::DeviceRegistered> {
        let req=w::RegisterDeviceRequest { platform:"macos".into(),app_version:env!("CARGO_PKG_VERSION").into(),push_kind:None,push_token:None,
            replace_verifier:Some(b64(c::auth_verifier(&c::replace_auth(secret)))) };
        let d:w::DeviceRegistered=checked(endpoint.req(Method::POST,"devices").bearer_auth(&login.login_token).json(&req).send().await?).await?.limited_json().await?;
        uuid::Uuid::parse_str(&d.device_id)?;
        Ok(d)
    }
    pub fn resume(endpoint:Endpoint,store:Arc<dyn store::SecretStore>)->Result<Self>{
        let id:Identity=serde_json::from_slice(&store.load()?.context("profile not registered")?)?;
        ensure!(id.origin==endpoint.base.as_str(),"profile belongs to a different origin");
        let mut client=Self {endpoint,id,store,replica:Replica::default(),pending_reset:None};
        if client.id.checkpoint.local_id.is_empty() {
            client.id.checkpoint=CheckpointBinding::new(Some(client.id.device.clone()));
            client.save()?;
        }
        if client.id.revoked && client.id.removed_at.is_none() { client.mark_removed(now()?)?; }
        Ok(client)
    }
    fn save(&self)->Result<()> {self.store.replace(&serde_json::to_vec(&self.id)?)}
    pub fn device_id(&self)->&str {&self.id.device}
    pub fn account_id(&self)->&str {&self.id.account}
    pub fn pending_reset(&self)->Option<w::PendingReset>{self.pending_reset}
    pub fn replica(&self)->&Replica {&self.replica}
    pub fn device_name(&self)->&str { &self.id.name }
    pub fn is_active(&self)->bool { self.id.ring.is_some() && !self.id.revoked && self.id.restore.as_ref().is_none_or(|b|b.completed) }
    pub fn is_removed(&self)->bool { self.id.revoked }
    pub fn key_expiry(&self)->Option<i64> { self.id.removed_at.map(|at|at+30*24*60*60*1000) }
    pub fn mark_removed(&mut self, at:i64)->Result<()> {
        if self.id.revoked && self.id.removed_at.is_some() {return Ok(())}
        let mut next=self.id.clone();next.revoked=true;next.removed_at.get_or_insert(at);
        next.access.clear();next.refresh.clear();
        self.replace_identity(next)
    }
    pub fn expire_removed_keys(&mut self, at:i64)->Result<bool> {
        if self.key_expiry().is_none_or(|expiry|at<expiry) {return Ok(false)}
        if self.is_removed() {return Ok(true)} // No current registration to keep.
        let mut next=self.id.clone();next.retired_ring=None;next.removed_at=None;
        self.replace_identity(next)?;
        Ok(false)
    }
    pub async fn retire_self(&mut self)->Result<()> {
        if self.is_removed() {return Ok(())}
        let request=self.endpoint.req(Method::DELETE,&format!("devices/{}",self.device_id()));
        self.send(request).await?;
        Ok(())
    }
    pub async fn needs_bootstrap(&mut self)->Result<bool> {
        let state:w::KeysResponse=self.get("keys").await?;
        Ok(state.version==0)
    }
    pub async fn devices(&mut self)->Result<w::DevicesResponse> { self.get("devices").await }
    pub fn member_name(&self,id:&str)->Option<String> {
        self.ring().ok()?.devices.into_iter().find(|d|d.id==id).map(|d|d.name).filter(|name|!name.is_empty())
    }
    async fn token(&mut self)->Result<&str> {
        ensure!(!self.id.revoked, RejoinRequired::Removed);
        if now()?+30_000>=self.id.expires {self.refresh().await?;} Ok(&self.id.access)
    }
    pub async fn refresh(&mut self)->Result<()> {
        ensure!(!self.id.revoked, RejoinRequired::Removed);
        const RETRY_WINDOW_MS:i64=24*60*60*1000;
        let at=now()?;
        if let Some(started)=self.id.refresh_started {
            (0..RETRY_WINDOW_MS).contains(&(at.saturating_sub(started)))
                .then_some(()).context("refresh retry window elapsed").context(RejoinRequired::DeviceAuthenticationLost)?;
        } else {
            let mut next=self.id.clone(); next.refresh_started=Some(at);
            self.replace_identity(next)?;
        }
        let req=w::RefreshRequest {refresh_token:self.id.refresh.clone()};
        let t=match self.refresh_once(&req).await {
            Err(e) if e.downcast_ref::<ApiError>().is_none_or(|e|e.status.is_server_error()) => {
                let started=self.id.refresh_started.context("missing refresh start")?;
                if !(0..RETRY_WINDOW_MS).contains(&now()?.saturating_sub(started)) {return Err(e)}
                self.refresh_once(&req).await?
            }
            result=>result?,
        };
        let mut next=self.id.clone();
        next.access=t.access_token;next.refresh=t.refresh_token;next.expires=now()?+t.expires_in*1000;
        next.refresh_started=None;
        self.replace_identity(next)
    }
    async fn refresh_once(&mut self,req:&w::RefreshRequest)->Result<w::TokenResponse> {
        let response=self.endpoint.req(Method::POST,"auth/refresh").json(req).send().await?;
        self.check_device_auth(response).await?.limited_json().await
    }
    fn replace_identity(&mut self,next:Identity)->Result<()> {
        self.store.replace(&serde_json::to_vec(&next)?)?;
        self.id=next;
        Ok(())
    }
    async fn send(&mut self, req:reqwest::RequestBuilder)->Result<reqwest::Response> {
        let copy=req.try_clone().context("unrepeatable sync request")?;
        let resp=req.bearer_auth(self.token().await?).send().await?;
        match self.check_device_auth(resp).await {
            Err(e) if e.downcast_ref::<RejoinRequired>() == Some(&RejoinRequired::DeviceAuthenticationLost) => {
                self.refresh().await?;
                let response=copy.bearer_auth(&self.id.access).send().await?;
                self.check_device_auth(response).await
            }
            result=>result,
        }
    }
    async fn check_device_auth(&mut self,resp:reqwest::Response)->Result<reqwest::Response> {
        let unauthorized=resp.status()==StatusCode::UNAUTHORIZED;
        match checked(resp).await {
            Err(e) if unauthorized => {
                if e.downcast_ref::<ApiError>().is_some_and(|e|e.reason.as_deref()==Some("deviceRevoked")) {
                    self.mark_removed(now()?)?;
                    return Err(e.context(RejoinRequired::Removed));
                }
                Err(e.context(RejoinRequired::DeviceAuthenticationLost))
            }
            result=>result,
        }
    }
    async fn get<T:serde::de::DeserializeOwned>(&mut self,path:&str)->Result<T> {
        self.send(self.endpoint.req(Method::GET,path)).await?.limited_json().await
    }
    pub async fn reset_status(&mut self)->Result<w::ResetStatus>{let s:w::ResetStatus=self.get("reset").await?; self.pending_reset=s.execute_at.map(|execute_at|w::PendingReset{execute_at});Ok(s)}
    pub async fn delete_account(&mut self, proof: w::WebReauthProof) -> Result<()> {
        let body = w::ResetRequest { reauth: w::FreshAuth::Web(proof) };
        self.send(self.endpoint.req(Method::DELETE, "account").json(&body)).await?;
        Ok(())
    }
    pub async fn request_reset(&mut self, proof: w::WebReauthProof) -> Result<w::ResetStatus> {
        let body = w::ResetRequest { reauth: w::FreshAuth::Web(proof) };
        let status: w::ResetStatus = self.send(self.endpoint.req(Method::POST, "reset").json(&body)).await?.limited_json().await?;
        self.pending_reset = status.execute_at.map(|execute_at| w::PendingReset { execute_at });
        Ok(status)
    }
    pub async fn cancel_reset(&mut self)->Result<()> {
        self.send(self.endpoint.req(Method::DELETE,"reset")).await?;
        self.pending_reset=None;
        Ok(())
    }
}

#[cfg(test)]
mod http_test {
    use super::*;
    use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::TcpListener};

    pub async fn reply(listener: &TcpListener, request_line: &str, status: u16, body: impl Serialize) -> Result<Vec<u8>> {
        let body = serde_json::to_value(body)?;
        reply_with(listener, request_line, |_| (status, body.clone())).await
    }

    /// Like `reply`, but the answer is made from the request body (status 0: a lost response).
    pub async fn reply_with(listener: &TcpListener, request_line: &str, answer: impl FnOnce(&[u8]) -> (u16, serde_json::Value)) -> Result<Vec<u8>> {
        let (mut stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let (actual, _) = line.trim_end().rsplit_once(' ').context("missing HTTP version")?;
        assert_eq!(actual, request_line);
        let mut len = 0;
        loop {
            line.clear();
            ensure!(reader.read_line(&mut line).await? != 0, "incomplete HTTP headers");
            let line = line.trim_end();
            if line.is_empty() { break; }
            if let Some((name, value)) = line.split_once(':') && name.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse()?;
            }
        }
        let mut request = vec![0;len];
        reader.read_exact(&mut request).await?;
        let (status, body) = answer(&request);
        if status==0 {return Ok(request)} // Simulate a lost response after reading the request.
        let body = serde_json::to_vec(&body)?;
        stream.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await?;
        stream.write_all(&body).await?;
        Ok(request)
    }

    pub fn client(listener: &TcpListener) -> Result<Client> {
        let endpoint = Endpoint::new(&format!("http://{}", listener.local_addr()?))?;
        let id = Identity {
            origin: endpoint.base.to_string(), account: uuid::Uuid::new_v4().to_string(),
            device: uuid::Uuid::new_v4().to_string(), name: "test".into(),
            access: b64(c::random_bytes::<32>()?), refresh: b64(c::random_bytes::<32>()?),
            expires: now()? + 900_000, private: c::random_bytes()?, ring: None, candidate: None, revoked: false,
            checkpoint: CheckpointBinding::new(None), refresh_started: None, restore: None, device_secret: None,
            removed_at: None, retired_ring: None,
        };
        Ok(Client { endpoint, id, store: Arc::new(store::MemoryStore::default()), replica: Replica::default(), pending_reset: None })
    }

    pub fn ring(client: &mut Client) -> Result<ring::Ring> {
        let r = ring::Ring::first(client.account_id(), &[2;16], ring::Device::new(client.device_id(), &client.id.name, &client.id.private)?)?;
        client.id.ring = Some(r.sign(None)?);
        Ok(r)
    }

    #[tokio::test]
    async fn removal_deadline_survives_restart_without_extension() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let keys = ring(&mut client)?;
        client.mark_removed(1234)?;
        let mut resumed = Client::resume(client.endpoint.clone(), client.store.clone())?;
        resumed.mark_removed(2345)?;
        let expiry = 1234 + 30 * 86_400_000i64;
        assert_eq!(resumed.key_expiry(), Some(expiry));
        assert!(!resumed.is_active() && !resumed.expire_removed_keys(expiry - 1)?);
        assert_eq!(resumed.ring()?.key(1)?, keys.key(1)?);
        assert!(resumed.expire_removed_keys(expiry)?);
        Ok(())
    }

    #[tokio::test]
    async fn lost_refresh_response_reuses_predecessor_and_persists_successor() -> Result<()> {
        let listener=TcpListener::bind("127.0.0.1:0").await?;
        let mut client=client(&listener)?;
        let old=client.id.refresh.clone();
        let successor=b64([9;32]);
        let server=async {
            let first=reply(&listener,"POST /v2/auth/refresh",0,()).await?;
            let second=reply(&listener,"POST /v2/auth/refresh",200,serde_json::json!({
                "accessToken":b64([7;32]),"refreshToken":successor,"expiresIn":900
            })).await?;
            assert_eq!(first,second);
            assert!(serde_json::from_slice::<w::RefreshRequest>(&second)?.refresh_token==old);
            Ok::<(),anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5),async {tokio::try_join!(server,client.refresh())}).await??;
        let mut resumed=Client::resume(client.endpoint.clone(),client.store.clone())?;
        assert!(resumed.id.refresh==successor && resumed.id.refresh_started.is_none());
        // A restarted client must not replay a possibly spent predecessor after 24h.
        resumed.id.refresh_started=Some(now()? - 24*60*60*1000);
        resumed.save()?;
        let mut resumed=Client::resume(resumed.endpoint,resumed.store)?;
        let e=tokio::time::timeout(Duration::from_secs(1),resumed.refresh()).await?.unwrap_err();
        assert_eq!(e.downcast_ref::<RejoinRequired>(),Some(&RejoinRequired::DeviceAuthenticationLost));
        Ok(())
    }

    pub fn keys(ring: &ring::Ring, old: Option<&ring::Ring>, generation: &str) -> Result<w::KeysResponse> {
        Ok(w::KeysResponse { version: ring.version, current_epoch: ring.current.try_into()?, wrap: Some(ring.wraps(&ring.sign(old)?)?.wraps.remove(0).blob),
            storage_gen: generation.into(), gen_reason: None, rotation_pending: false, rejoin_requests: vec![], device_replacements: vec![] })
    }
}
