use crate::{Result, b64, bytes, fixed};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use tabripple_sync_proto::{crypto as c, wire as w};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Signed {
    body: String,
    #[serde(skip_serializing_if="Option::is_none")]
    mac: Option<String>,
    #[serde(default, rename="epochMacs", skip_serializing_if="BTreeMap::is_empty")]
    epoch_macs: BTreeMap<u32, String>,
}

// Hash the body once instead of authenticating the increasingly large JSON N times.
fn continuity_body(body: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"tabripple/v2/keyring-continuity\0");
    hash.update(body);
    hash.finalize().into()
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
pub(crate) struct Ring {
    v: u8, pub account: String, pub version: i32, id_key: String, pub current: u32, epochs: Vec<Epoch>,
    recovery_pub: String, pub recovery_verifier: String, pub devices: Vec<Device>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Epoch { n: u32, key: String }
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
pub(crate) struct Device { pub id: String, #[serde(rename="pub")] pub public: String, platform: String, pub name: String, added_at: i64 }
impl Device {
    pub fn new(id: &str, name: &str, private: &[u8;32]) -> Result<Self> {
        Ok(Self::from_public(id,&b64(c::x25519_public_key(private)?),"macos",name,crate::now()?))
    }
    pub fn from_public(id:&str,public:&str,platform:&str,name:&str,added_at:i64)->Self {
        Self{id:id.into(),public:public.into(),platform:platform.into(),name:name.into(),added_at}
    }
}
impl Ring {
    pub fn first(account: &str, recovery: &[u8;16], device: Device) -> Result<Self> {
        Ok(Self { v:1, account:account.into(), version:1, id_key:b64(c::random_bytes::<32>()?), current:1,
            epochs:vec![Epoch { n:1, key:b64(c::random_bytes::<32>()?) }], recovery_pub:b64(c::x25519_public_key(&c::recovery_private_key(recovery))?),
            recovery_verifier:b64(c::auth_verifier(&c::recovery_auth(recovery))), devices:vec![device] })
    }
    pub fn replace_recovery(&mut self, recovery: &[u8;16]) -> Result<()> {
        self.recovery_pub = b64(c::x25519_public_key(&c::recovery_private_key(recovery))?);
        self.recovery_verifier = b64(c::auth_verifier(&c::recovery_auth(recovery)));
        Ok(())
    }
    pub fn rotate(&mut self) -> Result<()> {
        self.current = self.current.checked_add(1).context("epoch exhausted")?;
        self.epochs.push(Epoch { n:self.current, key:b64(c::random_bytes::<32>()?) }); Ok(())
    }
    pub fn id_key(&self) -> Result<[u8;32]> { fixed(&self.id_key) }
    pub fn key(&self, n:u32) -> Result<[u8;32]> { fixed(&self.epochs.iter().find(|e| e.n==n).context("unknown epoch")?.key) }
    pub fn sign(&self, previous: Option<&Ring>) -> Result<Signed> {
        let body=serde_json::to_vec(self)?;
        let Some(p) = previous else {
            return Ok(Signed { body:b64(body), mac:None, epoch_macs:BTreeMap::new() });
        };
        let mac = Some(b64(c::keyring_mac(&p.key(p.current)?, &body)));
        let digest = continuity_body(&body);
        let epoch_macs = p.epochs.iter().map(|e| Ok((e.n, b64(c::keyring_mac(&fixed(&e.key)?, &digest)))))
            .collect::<Result<_>>()?;
        Ok(Signed { body:b64(body), mac, epoch_macs })
    }
    pub fn wraps(&self, signed:&Signed) -> Result<w::PutKeysRequest> {
        let data=serde_json::to_vec(signed)?;
        let mut wraps=Vec::new();
        for (holder, public) in self.devices.iter().map(|d|(d.id.as_str(), &d.public)).chain(std::iter::once((w::RECOVERY_HOLDER,&self.recovery_pub))) {
            let info=c::wrap_info_device(&self.account,holder);
            wraps.push(w::Wrap { holder:holder.into(), blob:b64(c::hpke_seal(&fixed(public)?,info.as_bytes(),&data)?) });
        }
        Ok(w::PutKeysRequest { expect:self.version-1, version:self.version, wraps, recovery_verifier:self.recovery_verifier.clone(),
            rejoin_verifier:b64(c::auth_verifier(&c::rejoin_auth(&self.key(self.current)?))) })
    }
}
impl Ring {
    pub fn matches_recovery(&self,sk:&[u8;32])->Result<bool>{Ok(self.recovery_pub==b64(c::x25519_public_key(sk)?))}
}
impl Signed {
    pub fn same(&self,other:&Self)->bool{self.body==other.body && self.mac==other.mac}
    pub fn decode(&self, account:&str) -> Result<Ring> {
        let r:Ring=serde_json::from_slice(&bytes(&self.body)?)?;
        ensure!(r.account==account && r.v==1 && r.version>0 && r.current>0 && !r.devices.is_empty(),"invalid keyring identity");
        let _: [u8;32]=fixed(&r.id_key)?; let _=fixed::<32>(&r.recovery_pub)?; let _=fixed::<32>(&r.recovery_verifier)?;
        let mut unique=HashSet::new();
        for d in &r.devices { ensure!(uuid::Uuid::parse_str(&d.id).is_ok() && unique.insert(&d.id),"invalid device"); fixed::<32>(&d.public)?; }
        let mut epochs=HashSet::new();
        for e in &r.epochs { ensure!(e.n>0 && e.n<=r.current && epochs.insert(e.n),"invalid epochs"); fixed::<32>(&e.key)?; }
        r.key(r.current)?; Ok(r)
    }
    pub fn successor(&self,old:&Ring)->Result<Ring> {self.verify_successor(old,false)}
    pub fn restored_successor(&self,old:&Ring)->Result<Ring> {self.verify_successor(old,true)}

    fn verify_successor(&self,old:&Ring,restored:bool)->Result<Ring> {
        let r=self.decode(&old.account)?;
        // The restored backup may have an older version. Its current epoch
        // must still authenticate the replacement wrap, not just any history.
        ensure!((restored || r.version>old.version) && r.current>=old.current && old.id_key==r.id_key,"keyring rollback or id key change");
        let incoming: HashMap<_, _> = r.epochs.iter().map(|e| (e.n, &e.key)).collect();
        let body = bytes(&self.body)?;
        let digest = continuity_body(&body);
        let mut verified = false;
        for e in &old.epochs {
            let Some(key) = incoming.get(&e.n) else { continue };
            ensure!(*key == &e.key, "known epoch replaced");
            if restored && e.n!=old.current {continue}
            let key = fixed(&e.key)?;
            let valid = |tag: Option<&String>, payload: &[u8]| {
                tag.and_then(|tag| bytes(tag).ok()).is_some_and(|tag| c::verify_keyring_mac(&key, payload, &tag))
            };
            verified |= valid(self.epoch_macs.get(&e.n), &digest)
                || (e.n == old.current && valid(self.mac.as_ref(), &body));
        }
        ensure!(verified, "untrusted keyring update; pair again");
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_needs_previous_mac_and_immutable_history() -> Result<()> {
        let me = Device::new(&uuid::Uuid::new_v4().to_string(), "A", &[1;32])?;
        let old = Ring::first("account", &[2;16], me)?;
        let mut next = old.clone(); next.version += 1; next.rotate()?;
        let signed = next.sign(Some(&old))?;
        assert_eq!(signed.successor(&old)?.current, 2);
        assert!(signed.decode("another account").is_err());
        let mut unknown_mac = next.sign(Some(&next))?;
        unknown_mac.epoch_macs.remove(&old.current);
        assert!(unknown_mac.successor(&old).is_err());
        next.epochs[0].key = b64([9;32]);
        assert!(next.sign(Some(&old))?.successor(&old).is_err());
        assert!(old.sign(None)?.successor(&old).is_err());
        let mut legacy = signed.clone();
        legacy.epoch_macs.clear();
        assert_eq!(legacy.successor(&old)?.current, 2);
        Ok(())
    }

    #[test]
    fn keyring_authenticates_across_missed_rotations() -> Result<()> {
        let me = Device::new(&uuid::Uuid::new_v4().to_string(), "A", &[1;32])?;
        let old = Ring::first("account", &[2;16], me)?;
        let mut latest = old.clone();
        latest.version += 1;
        latest.rotate()?;
        let middle = latest.clone();
        latest.version += 1;
        latest.rotate()?;
        let signed = latest.sign(Some(&middle))?;
        assert_eq!(signed.successor(&old)?.current, 3);
        assert_eq!(signed.successor(&middle)?.current, 3);
        let mut tampered = signed;
        let mut changed = latest.clone();
        changed.version += 1;
        tampered.body = b64(serde_json::to_vec(&changed)?);
        assert!(tampered.successor(&old).is_err());
        latest.epochs.remove(0);
        assert!(latest.sign(Some(&middle))?.successor(&old).is_err());
        Ok(())
    }
}
