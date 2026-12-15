use crate::{*,ring::{Device,Ring,Signed}};
use anyhow::bail;

fn api_reason(error:&anyhow::Error,reason:&str)->bool {
    error.downcast_ref::<ApiError>().is_some_and(|e|e.reason.as_deref()==Some(reason))
}
fn keyring_race(error:&anyhow::Error)->bool {
    error.downcast_ref::<ApiError>().is_some_and(|e|e.status==StatusCode::CONFLICT
        && matches!(e.code.as_str(),w::error_code::KEYRING_VERSION|w::error_code::KEYRING_COVERAGE|w::error_code::STALE_EPOCH))
}
fn valid_rejoin_mac(key:&c::RejoinMacKey,account:&str,req:&w::RejoinJoinRequest)->bool {
    if !uuid::Uuid::parse_str(&req.device_id).is_ok_and(|id|id.to_string()==req.device_id) {return false}
    let (Ok(public),Ok(mac))=(fixed::<32>(&req.public_key),fixed::<32>(&req.mac)) else{return false};
    c::verify_rejoin_request_mac(key,account,&req.device_id,&public,&mac)
}

pub struct RecoverySetup([u8;16]);
impl RecoverySetup {
    pub fn generate()->Result<Self>{Ok(Self(c::random_bytes()?))}
    pub fn code(&self)->String{c::display_recovery_code(&c::encode_recovery_code(&self.0))}
}
pub struct PairCode { id:uuid::Uuid, secret:[u8;32] }
impl PairCode {
    pub fn parse(value:&str)->Result<Self>{
        let (id,s)=value.trim().strip_prefix("tabripple-pair:2:").context("unknown pairing format")?.split_once(':').context("missing pairing secret")?;
        Ok(Self{id:id.parse()?,secret:fixed(s)?})
    }
    pub fn payload(&self)->String{format!("tabripple-pair:2:{}:{}",self.id,b64(self.secret))}
    fn path(&self)->String{format!("pairings/{}",self.id)}
    fn verifier(&self)->String{b64(c::auth_verifier(&c::pair_auth(&self.secret)))}
}
impl Client {
    pub(crate) fn ring(&self)->Result<Ring>{ self.id.ring.as_ref().context("device has not joined")?.decode(&self.id.account) }
    fn member(&self)->Result<Device>{ Device::new(&self.id.device,&self.id.name,&self.id.private) }
    async fn publish(&mut self,r:Ring,old:Option<&Ring>)->Result<()> {
        self.publish_signed(r.sign(old)?).await
    }

    async fn publish_signed(&mut self,signed:Signed)->Result<()> {
        let r=signed.decode(&self.id.account)?;
        #[derive(Serialize)]
        #[serde(rename_all="camelCase")]
        struct Publication { #[serde(flatten)] keys:w::PutKeysRequest, current_epoch:u32 }
        let request=self.endpoint.req(Method::PUT,"keys").json(&Publication{keys:r.wraps(&signed)?,current_epoch:r.current});
        // A response can be lost after commit. Pin what we proposed before the request,
        // so resuming never trusts a first wrap just because HPKE opened it.
        let mut next=self.id.clone(); next.candidate=Some(signed.clone()); self.replace_identity(next)?;
        self.send(request).await?;
        self.accept_keys(signed)
    }

    fn accept_keys(&mut self,signed:Signed)->Result<()> {
        let mut next=self.id.clone();next.ring=Some(signed);next.candidate=None;
        next.removed_at=None;next.retired_ring=None;
        if let Some(binding)=next.restore.as_mut() {binding.completed=true;}
        self.replace_identity(next)?;
        self.rebind_checkpoint();
        Ok(())
    }

    /// Resume a first join whose publication may already have activated this device.
    pub async fn resume_join(&mut self)->Result<bool> {
        if self.id.revoked || self.id.ring.is_some() {return Ok(false)}
        let Some(signed)=self.id.candidate.clone() else{return Ok(false)};
        let state:w::KeysResponse=self.get("keys").await?;
        if state.wrap.is_some() {
            self.sync_keys().await?;
        } else {
            self.publish_signed(signed).await?;
            self.sync_keys().await?;
        }
        Ok(true)
    }

    /// Fresh sign-in may replace an eligible device, or obtain a pending registration.
    pub async fn rejoin_after_sign_in(&mut self, login:w::LoginResponse)->Result<()> {
        ensure!(login.account_id==self.id.account,"login must match the existing sync account");
        match self.resume_join().await {
            Ok(true)=>return Ok(()),
            Err(e) if matches!(e.downcast_ref::<RejoinRequired>(),
                Some(RejoinRequired::DeviceAuthenticationLost | RejoinRequired::Removed))=>{},
            Err(e)=>return Err(e),
            Ok(false)=>{},
        }
        if !self.id.revoked && self.id.restore.as_ref().is_some_and(|b|!b.completed) {
            match self.get::<w::KeysResponse>("keys").await {
                Ok(state) if self.check_restore_generation(&state).is_ok() => {
                    if state.wrap.is_some() {return self.sync_keys().await}
                    if !state.rotation_pending && u32::try_from(state.current_epoch)==Ok(self.ring()?.current) {
                        return self.rejoin_after_restore(None).await
                    }
                }
                Ok(_) => {},
                Err(e) if matches!(e.downcast_ref::<RejoinRequired>(),
                    Some(RejoinRequired::DeviceAuthenticationLost | RejoinRequired::Removed)) => {},
                Err(e) => return Err(e),
            }
        }
        let prior=self.id.clone();
        let secret=c::random_bytes()?;
        let registered=Self::register_device(&self.endpoint,&login,&secret).await?;
        let mut next=prior.clone();
        next.device=registered.device_id;next.access=registered.access_token;next.refresh=registered.refresh_token;
        next.expires=now()?+registered.expires_in*1000;next.refresh_started=None;
        next.device_secret=Some(secret);next.revoked=false;next.candidate=None;
        next.restore=(!prior.revoked && prior.ring.is_some()).then(||RestoreBinding {
            previous_device:prior.restore.as_ref().filter(|b|!b.completed)
                .map_or_else(||prior.device.clone(),|b|b.previous_device.clone()),
            completed:false,requested_until:None,
        });
        if next.restore.is_none() {
            if prior.revoked && next.ring.is_some() {next.retired_ring=next.ring.take();}
            next.ring=None;
            next.private=c::random_bytes()?;
        }
        self.replace_identity(next)?;
        if self.id.restore.is_none() {
            self.replica=Replica::default();
            return Ok(())
        }

        let state:w::KeysResponse=self.get("keys").await?;
        let from=self.id.restore.as_ref().unwrap().previous_device.clone();
        if self.check_restore_generation(&state).is_ok() {
            let devices=self.devices().await?;
            if !devices.devices.iter().any(|d|d.id==from) {return self.rejoin_after_restore(None).await}
        }
        let ring=self.ring()?;
        if let Some(secret)=prior.device_secret.filter(|_| prior.device==from)
            && !state.rotation_pending && state.version==ring.version && u32::try_from(state.current_epoch)==Ok(ring.current) {
            let proof=w::RejoinRequest {rejoin_auth:None,replaces:Some(from.clone()),replace_auth:Some(b64(c::replace_auth(&secret)))};
            let result=self.send(self.endpoint.req(Method::POST,"keys/rejoin").json(&proof)).await;
            if result.is_ok() {
                let mut updated=ring.clone();
                updated.devices.retain(|d|d.id!=from);
                updated.devices.push(self.member()?);
                updated.version=updated.version.checked_add(1).context("version exhausted")?;
                match self.publish(updated,Some(&ring)).await {
                    Ok(())=>return Ok(()),
                    Err(e) if keyring_race(&e) || api_reason(&e,"replacementUnavailable")=>{},
                    Err(e)=>return Err(e),
                }
            } else if let Err(e)=result && !e.downcast_ref::<ApiError>().is_some_and(|e|e.status==StatusCode::FORBIDDEN) {
                return Err(e);
            }
        }
        let mut next=self.id.clone();next.ring=None;next.candidate=None;next.restore=None;
        next.private=c::random_bytes()?;
        self.replace_identity(next)?;
        self.replica=Replica::default();
        Ok(())
    }

    /// Resume sync after fresh sign-in. `None` resumes a saved registration or
    /// waits again after `AwaitingActivation`, without charging another proof.
    pub async fn rejoin_after_restore(&mut self,login:Option<w::LoginResponse>)->Result<()> {
        ensure!(!self.id.revoked,"device revoked");
        let old=self.ring()?;
        if let Some(login)=&login {ensure!(login.account_id==self.id.account,"restore login belongs to another account");}
        if self.id.restore.as_ref().is_none_or(|b|b.completed) {
            self.register_replacement(login.context("restore requires fresh sign-in")?).await?;
        }
        let member=self.member()?;
        let from=self.id.restore.as_ref().context("missing replacement registration")?.previous_device.clone();
        ensure!(old.devices.iter().any(|d|d.id==from && d.public==member.public),"old device is not in the trusted keyring");
        let epoch_key=old.key(old.current)?;
        let auth=c::rejoin_auth(&epoch_key);
        let mac_key=c::rejoin_mac_key(&epoch_key);
        for _ in 0..3 {
            let state:w::KeysResponse=self.get("keys").await?;
            self.check_restore_generation(&state)?;
            if state.wrap.is_some() {return self.sync_keys().await}
            ensure!(!state.rotation_pending && u32::try_from(state.current_epoch)==Ok(old.current),"restored epoch does not match the trusted current epoch");
            let started=now()?;
            if self.id.restore.as_ref().and_then(|b|b.requested_until).is_some_and(|until|until>started) {
                return self.wait_for_activation(&state.storage_gen).await;
            }
            let devices:w::DevicesResponse=self.get("devices").await?;
            ensure!(!devices.devices.iter().any(|d|d.id==from),"old device was not removed by restore");
            let proof=w::RejoinRequest{rejoin_auth:Some(b64(auth)),replaces:None,replace_auth:None};
            self.send(self.endpoint.req(Method::POST,"keys/rejoin").json(&proof)).await?;
            let result=if devices.devices.iter().any(|d|d.status=="active") {
                self.submit_rejoin_request(&member,&mac_key,started).await
            } else {
                let mut next=old.clone();
                next.devices=vec![member.clone()];
                next.version=state.version.checked_add(1).context("version exhausted")?;
                self.publish(next,Some(&old)).await
            };
            match result {
                Err(e) if keyring_race(&e) || api_reason(&e,"joinProofRequired") || api_reason(&e,"rejoinProofRequired")=>continue,
                Err(e)=>return Err(e),
                Ok(()) if self.id.restore.as_ref().is_some_and(|b|b.completed)=>return Ok(()),
                Ok(())=>return self.wait_for_activation(&state.storage_gen).await,
            }
        }
        bail!("keyring changed repeatedly during restore")
    }

    async fn register_replacement(&mut self,login:w::LoginResponse)->Result<()> {
        match self.get::<w::KeysResponse>("keys").await {
            Err(e) if e.downcast_ref::<RejoinRequired>()==Some(&RejoinRequired::DeviceAuthenticationLost)=>{},
            Err(e)=>return Err(e),
            Ok(_)=>bail!("existing device credentials still work"),
        }
        let secret=c::random_bytes()?;
        let d=Self::register_device(&self.endpoint,&login,&secret).await?;
        let mut next=self.id.clone();
        next.device_secret=Some(secret);
        next.restore=Some(RestoreBinding{previous_device:next.device.clone(),completed:false,requested_until:None});
        next.device=d.device_id;next.access=d.access_token;next.refresh=d.refresh_token;
        next.expires=now()?+d.expires_in*1000;next.refresh_started=None;next.candidate=None;
        self.replace_identity(next)
    }

    fn check_restore_generation(&self,state:&w::KeysResponse)->Result<()> {
        ensure!(state.gen_reason.as_deref()==Some("restore"),"server did not report a restore");
        ensure!(self.replica.generation().is_none_or(|generation|generation!=state.storage_gen),"storage generation did not change");
        Ok(())
    }

    async fn submit_rejoin_request(&mut self,member:&Device,key:&c::RejoinMacKey,started:i64)->Result<()> {
        const GRANT_MS:i64=10*60*1000;
        let mac=c::rejoin_request_mac(key,self.account_id(),&member.id,&fixed(&member.public)?);
        let req=w::RejoinJoinRequest{device_id:member.id.clone(),public_key:member.public.clone(),mac:b64(mac)};
        self.send(self.endpoint.req(Method::POST,"keys/rejoin/request").json(&req)).await?;
        let mut next=self.id.clone();
        next.restore.as_mut().context("missing replacement registration")?.requested_until=Some(started+GRANT_MS);
        self.replace_identity(next)
    }

    async fn wait_for_activation(&mut self,generation:&str)->Result<()> {
        tokio::time::timeout(Duration::from_secs(60),async {
            loop {
                let state:w::KeysResponse=self.get("keys").await?;
                ensure!(state.storage_gen==generation,"storage generation changed while waiting for activation");
                if state.wrap.is_some() {return self.sync_keys().await}
                ensure!(!state.rotation_pending && u32::try_from(state.current_epoch)==Ok(self.ring()?.current),"restore grant invalidated by epoch rotation");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }).await.context(RejoinRequired::AwaitingActivation)?
    }
    pub async fn bootstrap(&mut self,setup:RecoverySetup,last_group:&str)->Result<()> {
        ensure!(setup.code().rsplit('-').next()==Some(last_group),"recovery code confirmation failed");
        let state:w::KeysResponse=self.get("keys").await?;
        ensure!(state.version==0 && self.id.ring.is_none(),"account already has a keyring");
        self.publish(Ring::first(&self.id.account,&setup.0,self.member()?)?,None).await
    }
    pub async fn replace_recovery(&mut self, setup: RecoverySetup, last_group: &str) -> Result<()> {
        ensure!(setup.code().rsplit('-').next() == Some(last_group), "recovery code confirmation failed");
        self.sync_keys().await?;
        let old = self.ring()?;
        let mut next = old.clone();
        next.version = next.version.checked_add(1).context("version exhausted")?;
        next.rotate()?;
        next.replace_recovery(&setup.0)?;
        self.publish(next, Some(&old)).await
    }

    pub async fn sync_keys(&mut self)->Result<()> {
        self.sync_keys_with_notices(&mut |_| {}).await
    }

    pub(crate) async fn sync_keys_with_notices(&mut self, on_notice:&mut impl FnMut(w::DeviceReplacement))->Result<()> {
        for _ in 0..5 {
            let mut state:w::KeysResponse=self.get("keys").await?;
            let incoming=self.accept_server_wrap(&state)?;
            for notice in std::mem::take(&mut state.device_replacements) {on_notice(notice);}
            let mut next=incoming.clone();
            if state.rotation_pending {
                let devices:w::DevicesResponse=self.get("devices").await?;
                next.devices.retain(|d|devices.devices.iter().any(|m|m.id==d.id && m.status=="active"));
                next.rotate()?;
            } else if !self.add_rejoin_members(&mut next,&state).await? {
                return Ok(())
            }
            next.version=next.version.checked_add(1).context("version exhausted")?;
            match self.publish(next,Some(&incoming)).await {
                Err(e) if keyring_race(&e) || api_reason(&e,"rejoinRequestRequired")=>continue,
                result=>return result,
            }
        }
        bail!("keyring changed repeatedly")
    }

    fn accept_server_wrap(&mut self,state:&w::KeysResponse)->Result<Ring> {
        let restoring=self.id.restore.as_ref().is_some_and(|b|!b.completed);
        if state.wrap.is_none() && self.id.ring.is_some() && self.check_restore_generation(state).is_ok() {
            let waiting=self.id.restore.as_ref().filter(|b|!b.completed).and_then(|b|b.requested_until);
            return Err(if waiting.is_some_and(|until|now().is_ok_and(|at|at<until)) {
                RejoinRequired::AwaitingActivation
            } else { RejoinRequired::RestoredStorage }.into());
        }
        if restoring {self.check_restore_generation(state)?;}
        let wrap=state.wrap.as_ref().context("device has no wrap; pairing or recovery required")?;
        let info=c::wrap_info_device(&self.id.account,&self.id.device);
        let signed:Signed=serde_json::from_slice(&c::hpke_open(&self.id.private,info.as_bytes(),&bytes(wrap)?)?)?;
        let incoming=signed.decode(&self.id.account)?;
        let member=self.member()?;
        ensure!(incoming.version==state.version && u32::try_from(state.current_epoch)==Ok(incoming.current)
            && incoming.devices.iter().any(|d|d.id==member.id && d.public==member.public),"inconsistent device wrap");
        let known=self.id.ring.as_ref();
        let proposed=self.id.candidate.as_ref().is_some_and(|k|k.same(&signed));
        if !known.is_some_and(|k|k.same(&signed)) && !proposed {
            // After a lost publication response other members may already have joined.
            let pin=known.or(self.id.candidate.as_ref()).context("no trusted keyring")?.decode(&self.id.account)?;
            if restoring {signed.restored_successor(&pin)?;} else {signed.successor(&pin)?;}
        }
        if let Some(pin)=known {
            let pin=pin.decode(&self.id.account)?;
            ensure!((restoring || incoming.version>=pin.version) && incoming.current>=pin.current,"keyring rollback");
        }
        self.accept_keys(signed)?;
        Ok(incoming)
    }

    async fn add_rejoin_members(&mut self,ring:&mut Ring,state:&w::KeysResponse)->Result<bool> {
        if state.gen_reason.as_deref()!=Some("restore") || state.rejoin_requests.is_empty() {return Ok(false)}
        let key=c::rejoin_mac_key(&ring.key(ring.current)?);
        let at=now()?;
        let valid:Vec<_>=state.rejoin_requests.iter().filter_map(|pending| {
            if u32::try_from(pending.epoch)!=Ok(ring.current) || pending.expires_at<=at {return None}
            if !valid_rejoin_mac(&key,&ring.account,&pending.request) {
                eprintln!("sync ignored invalid restore join request");
                return None
            }
            Some(&pending.request)
        }).collect();
        if valid.is_empty() {return Ok(false)}
        let devices:w::DevicesResponse=self.get("devices").await?;
        let mut added=false;
        for r in valid {
            let Some(d)=devices.devices.iter().find(|d|d.id==r.device_id && d.status=="pending") else {continue};
            if ring.devices.iter().any(|m|m.id==r.device_id) {continue}
            let platform=d.platform.as_deref().context("pending device has no platform")?;
            ring.devices.push(Device::from_public(&r.device_id,&r.public_key,platform,"",d.created_at));
            added=true;
        }
        Ok(added)
    }
    pub async fn revoke(&mut self,id:uuid::Uuid)->Result<()> {
        ensure!(id.to_string()!=self.id.device,"cannot rotate after self-revocation");
        self.send(self.endpoint.req(Method::DELETE,&format!("devices/{id}"))).await?;self.sync_keys().await
    }
    pub async fn create_pairing(&mut self)->Result<PairCode>{
        let active=self.id.ring.is_some();let secret=c::random_bytes()?;
        let req=w::CreatePairingRequest{blob:None,pair_verifier:active.then(||b64(c::auth_verifier(&c::pair_auth(&secret))))};
        let p:w::PairingCreated=self.send(self.endpoint.req(Method::POST,"pairings").json(&req)).await?.limited_json().await?;
        let code=PairCode{id:p.id.parse()?,secret};if active{self.approve_pairing(&code).await?;}Ok(code)
    }
    pub async fn pairing_platform(&mut self,code:&PairCode)->Result<String> {
        let info:w::PairingInfo=self.get(&code.path()).await?;
        Ok(info.platform)
    }
    /// Call only after the existing device has approved the new device.
    pub async fn approve_pairing(&mut self,code:&PairCode)->Result<()> {
        self.sync_keys().await?;
        let ring=serde_json::to_vec(self.id.ring.as_ref().context("no keyring")?)?;
        let blob=b64(c::seal_pair_blob(&code.secret,&code.id.to_string(),&ring)?);
        self.send(self.endpoint.req(Method::PUT,&code.path()).json(&w::PutPairingRequest{blob,pair_verifier:code.verifier()})).await?;Ok(())
    }
    async fn join(&mut self,ring:Ring,devices:w::DevicesResponse)->Result<()> {
        ensure!(self.id.ring.is_none() && !ring.devices.iter().any(|d|d.id==self.id.device),"device already joined");
        let mut next=ring.clone();
        next.devices.retain(|member|devices.devices.iter().any(|d|d.id==member.id && d.status=="active"));
        next.devices.push(self.member()?);
        next.version=next.version.checked_add(1).context("version exhausted")?;
        // Only active devices can rotate. A pending join leaves rotationPending intact.
        self.publish(next,Some(&ring)).await?;
        self.sync_keys().await
    }
    /// False: the pending device's QR has not been approved yet. On stale CAS,
    /// the single-use slot has been consumed; request a fresh QR, never rebase blind.
    pub async fn join_pairing(&mut self,code:&PairCode)->Result<bool>{
        let devices=self.devices().await?;
        let req=w::ClaimPairingRequest{pair_auth:b64(c::pair_auth(&code.secret))};
        let p:w::PairingResponse=self.send(self.endpoint.req(Method::POST,&code.path()).json(&req)).await?.limited_json().await?;
        if !p.ready{return Ok(false)} let data=c::open_pair_blob(&code.secret,&code.id.to_string(),&bytes(&p.blob.context("missing pairing blob")?)?)?;
        let signed:Signed=serde_json::from_slice(&data)?;self.join(signed.decode(&self.id.account)?,devices).await?;Ok(true)
    }
    pub async fn join_recovery(&mut self,code:&str)->Result<()> {
        let key=c::parse_recovery_code(code).map_err(c::CryptoError::RecoveryCode)?;
        let devices=self.devices().await?;
        let auth=c::recovery_auth(&key);let req=w::RecoveryRequest{recovery_auth:b64(auth)};
        let r:w::RecoveryResponse=self.send(self.endpoint.req(Method::POST,"keys/recovery").json(&req)).await?.limited_json().await?;
        let sk=c::recovery_private_key(&key);
        let data=c::hpke_open(&sk,c::wrap_info_recovery(&self.id.account).as_bytes(),&bytes(&r.blob)?)?;
        let signed:Signed=serde_json::from_slice(&data)?;let ring=signed.decode(&self.id.account)?;
        ensure!(ring.version==r.version && ring.recovery_verifier==b64(c::auth_verifier(&auth)) && ring.matches_recovery(&sk)?,"invalid recovery wrap");self.join(ring,devices).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_test::{client,keys,reply,ring};
    use serde_json::json;

    #[tokio::test]
    async fn lost_pair_join_publication_resumes_without_registering_a_device() -> Result<()> {
        for committed in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let mut saved = client(&listener)?;
            let device = saved.device_id().to_owned();
            let peer = Device::new(&uuid::Uuid::new_v4().to_string(), "peer", &[3;32])?;
            let old = Ring::first(saved.account_id(), &[2;16], peer.clone())?;
            let code = PairCode { id: uuid::Uuid::new_v4(), secret: [4;32] };
            let blob = b64(c::seal_pair_blob(&code.secret, &code.id.to_string(), &serde_json::to_vec(&old.sign(None)?)?)?);
            let private = saved.id.private;
            let account = saved.account_id().to_owned();
            let server = async {
                reply(&listener, "GET /v2/devices", 200, json!({"devices":[{
                    "id":peer.id,"platform":"macos","status":"active","createdAt":1,"current":false
                }]})).await?;
                reply(&listener, &format!("POST /v2/{}", code.path()), 200, json!({"ready":true,"blob":blob,"expiresAt":now()? + 60_000})).await?;
                let write = reply(&listener, "PUT /v2/keys", 0, ()).await?;
                let publication: w::PutKeysRequest = serde_json::from_slice(&write)?;
                let wrap = &publication.wraps.iter().find(|w| w.holder == device).unwrap().blob;
                let signed: Signed = serde_json::from_slice(&c::hpke_open(&private,
                    c::wrap_info_device(&account, &device).as_bytes(), &bytes(wrap)?)?)?;
                signed.decode(&account)
            };
            let (published, joined) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(server, saved.join_pairing(&code))
            }).await?;
            assert!(joined.is_err());
            let published = published?;
            let mut activated = keys(&published, Some(&old), "gen")?;
            activated.wrap = published.wraps(&published.sign(Some(&old))?)?.wraps.into_iter()
                .find(|w| w.holder == device).map(|w| w.blob);
            let mut resumed = Client::resume(saved.endpoint.clone(), saved.store.clone())?;
            let server = async {
                if !committed {
                    reply(&listener, "GET /v2/keys", 200, w::KeysResponse { wrap: None, ..keys(&old, None, "gen")? }).await?;
                    let write = reply(&listener, "PUT /v2/keys", 204, ()).await?;
                    assert_eq!(serde_json::from_slice::<w::PutKeysRequest>(&write)?.version, published.version);
                } else {
                    reply(&listener, "GET /v2/keys", 200, &activated).await?;
                }
                reply(&listener, "GET /v2/keys", 200, &activated).await?;
                Ok::<(), anyhow::Error>(())
            };
            let resume = async {
                if committed {
                    resumed.rejoin_after_sign_in(w::LoginResponse { account_id: account, login_token: "unused".into(), expires_in: 60, new_account: false }).await
                } else {
                    assert!(resumed.resume_join().await?);
                    Ok(())
                }
            };
            tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, resume) }).await??;
            let reopened = Client::resume(resumed.endpoint.clone(), resumed.store.clone())?;
            assert!(reopened.is_active());
            assert_eq!(reopened.device_id(), device);
        }
        Ok(())
    }

    #[tokio::test]
    async fn fresh_sign_in_finishes_an_approved_saved_restore_registration() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut saved = client(&listener)?;
        let old = ring(&mut saved)?;
        let previous_device = saved.id.device.clone();
        saved.id.device = uuid::Uuid::new_v4().to_string();
        let device = saved.id.device.clone();
        saved.id.restore = Some(RestoreBinding { previous_device, completed: false, requested_until: Some(now()? + 60_000) });
        saved.save()?;
        let mut saved = Client::resume(saved.endpoint.clone(), saved.store.clone())?;
        let mut approved = old.clone();
        approved.version += 1;
        approved.devices = vec![saved.member()?];
        let login = w::LoginResponse { account_id: saved.account_id().into(), login_token: "unused".into(), expires_in: 60, new_account: false };
        let server = async {
            for _ in 0..2 {
                let mut state = keys(&approved, Some(&old), "restored")?;
                state.gen_reason = Some("restore".into());
                reply(&listener, "GET /v2/keys", 200, state).await?;
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(server, saved.rejoin_after_sign_in(login))
        }).await??;
        assert!(saved.is_active());
        assert_eq!(saved.device_id(), device);
        Ok(())
    }

    #[tokio::test]
    async fn replacing_recovery_publishes_the_next_epoch() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut active = client(&listener)?;
        let first = ring(&mut active)?;
        let setup = RecoverySetup::generate()?;
        let code = setup.code();
        let server = async {
            reply(&listener, "GET /v2/keys", 200, keys(&first, None, "gen")?).await?;
            let write = reply(&listener, "PUT /v2/keys", 204, ()).await?;
            let doc: serde_json::Value = serde_json::from_slice(&write)?;
            assert_eq!(doc["currentEpoch"], first.current + 1);
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(server, active.replace_recovery(setup, code.rsplit('-').next().unwrap()))
        }).await??;
        assert_eq!(active.ring()?.key(first.current)?, first.key(first.current)?);
        Ok(())
    }

    #[tokio::test]
    async fn approves_only_verified_rejoin_requests_after_cas_conflict()->Result<()> {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut active=client(&listener)?;
        let first=ring(&mut active)?;
        let mut concurrent=first.clone();concurrent.version+=1;
        let good=uuid::Uuid::new_v4().to_string();
        let bad=uuid::Uuid::new_v4().to_string();
        let public=c::x25519_public_key(&[9;32])?;
        let key=c::rejoin_mac_key(&first.key(first.current)?);
        let mac=b64(c::rejoin_request_mac(&key,&first.account,&good,&public));
        let expires_at=now()?+60_000;
        let request=|id:&str|w::PendingRejoinRequest {
            request:w::RejoinJoinRequest{device_id:id.into(),public_key:b64(public),mac:mac.clone()},
            epoch:1,expires_at,
        };
        let me=active.device_id().to_owned();
        let server=async {
            for (r,old) in [(&first,None),(&concurrent,Some(&first))] {
                let mut state=keys(r,old,"restored")?;
                state.gen_reason=Some("restore".into());
                state.rejoin_requests=vec![request(&bad),request(&good)];
                reply(&listener,"GET /v2/keys",200,state).await?;
                let profile=|id:&str|json!({"id":id,"platform":"macos","status":"pending","createdAt":1,"current":false});
                reply(&listener,"GET /v2/devices",200,json!({"devices":[profile(&good),profile(&bad)]})).await?;
                let (status,body)=if old.is_none(){(409,json!({"error":w::error_code::KEYRING_VERSION}))}else{(204,json!(null))};
                let write=reply(&listener,"PUT /v2/keys",status,body).await?;
                let publication:w::PutKeysRequest=serde_json::from_slice(&write)?;
                assert_eq!(publication.expect,r.version);
                assert_eq!(publication.wraps.iter().map(|w|w.holder.as_str()).collect::<Vec<_>>(),[me.as_str(),good.as_str(),w::RECOVERY_HOLDER]);
            }
            Ok::<(),anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5),async {tokio::try_join!(server,active.sync_keys())}).await??;
        assert_eq!(active.ring()?.version,3);
        Ok(())
    }
}
