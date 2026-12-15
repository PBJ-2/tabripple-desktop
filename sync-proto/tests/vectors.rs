//! 공통 암호 벡터(`tests/fixtures/crypto/`)를 모두 확인한다. Swift·Kotlin도 같은 파일을 돈다.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use serde_json::Value;
use tabripple_sync_proto::crypto::*;

fn fixtures() -> std::path::PathBuf {
    std::env::var_os("S11_FIXTURES").map(Into::into).unwrap_or_else(|| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/crypto")
    })
}

fn load(name: &str) -> Value {
    let path = fixtures().join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn h(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().expect("hex 문자열")).unwrap()
}

fn h32(v: &Value) -> [u8; 32] {
    h(v).try_into().unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().expect("문자열")
}

#[test]
fn reference_hkdf_hmac() {
    let v = load("reference.json");
    for c in v["hkdf"].as_array().unwrap() {
        let salt = h(&c["salt"]);
        let mut okm = vec![0u8; c["length"].as_u64().unwrap() as usize];
        hkdf_sha256(&h(&c["ikm"]), if salt.is_empty() { None } else { Some(&salt) }, &h(&c["info"]), &mut okm);
        assert_eq!(okm, h(&c["okm"]), "{}", c["source"]);
    }
    for c in v["hmac"].as_array().unwrap() {
        assert_eq!(hmac_sha256(&h(&c["key"]), &h(&c["data"])).to_vec(), h(&c["mac"]));
    }
}

#[test]
fn hpke_rfc9180_a21() {
    type K = X25519HkdfSha256;
    let v = load("hpke-rfc9180-a21.json");
    assert_eq!((v["mode"].as_u64(), v["kem_id"].as_u64(), v["kdf_id"].as_u64(), v["aead_id"].as_u64()), (Some(0), Some(32), Some(1), Some(3)));
    let info = h(&v["info"]);
    // `hpke`(x25519-dalek 3)는 비밀 키를 직렬화할 때 맨 윗비트를 지운다. X25519가 어차피 clamp하므로
    // 같은 키다. 다른 구현과 비밀 키 바이트를 주고받을 때는 clamp한 값으로 비교해야 한다.
    fn clamp(mut k: Vec<u8>) -> Vec<u8> {
        k[0] &= 248;
        k[31] &= 127;
        k[31] |= 64;
        k
    }
    let (sk_r, pk_r) = K::derive_keypair(&h(&v["ikmR"]));
    assert_eq!(clamp(sk_r.to_bytes().to_vec()), clamp(h(&v["skRm"])));
    assert_eq!(pk_r.to_bytes().to_vec(), h(&v["pkRm"]));
    let (sk_e, pk_e) = K::derive_keypair(&h(&v["ikmE"]));
    assert_eq!(clamp(sk_e.to_bytes().to_vec()), clamp(h(&v["skEm"])));
    assert_eq!(pk_e.to_bytes().to_vec(), h(&v["pkEm"]));
    // 우리 API의 공개 키 계산도 맞는지
    assert_eq!(x25519_public_key(&h32(&v["skRm"])).unwrap().to_vec(), h(&v["pkRm"]));

    // 보내는 쪽: ikmE를 고정하면 enc와 모든 암호문이 RFC와 같아야 한다.
    let ikm_e = h(&v["ikmE"]);
    let (enc, mut sender) = hpke::setup_sender_with_rng::<ChaCha20Poly1305, HkdfSha256, K>(
        &OpModeS::Base,
        &pk_r,
        &info,
        &mut FixedIkm(&ikm_e),
    )
    .unwrap();
    assert_eq!(enc.to_bytes().to_vec(), h(&v["enc"]));

    // 받는 쪽: 순서대로 연다.
    let sk = <K as Kem>::PrivateKey::from_bytes(&h(&v["skRm"])).unwrap();
    let enc_r = <K as Kem>::EncappedKey::from_bytes(&h(&v["enc"])).unwrap();
    let mut receiver = hpke::setup_receiver::<ChaCha20Poly1305, HkdfSha256, K>(&OpModeR::Base, &sk, &enc_r, &info).unwrap();
    let encs = v["encryptions"].as_array().unwrap();
    assert_eq!(encs.len(), 257);
    for e in encs {
        let ct = sender.seal(&h(&e["pt"]), &h(&e["aad"])).unwrap();
        assert_eq!(ct, h(&e["ct"]), "seq {}", e["seq"]);
        let pt = receiver.open(&h(&e["ct"]), &h(&e["aad"])).unwrap();
        assert_eq!(pt, h(&e["pt"]), "seq {}", e["seq"]);
    }
    for x in v["exports"].as_array().unwrap() {
        let mut out = vec![0u8; x["L"].as_u64().unwrap() as usize];
        receiver.export(&h(&x["exporter_context"]), &mut out).unwrap();
        assert_eq!(out, h(&x["exported_value"]));
        sender.export(&h(&x["exporter_context"]), &mut out).unwrap();
        assert_eq!(out, h(&x["exported_value"]));
    }
    // 한 번에 여는 API(enc ‖ ct 형식)로 첫 암호문을 연다.
    let mut sealed = h(&v["enc"]);
    sealed.extend(h(&encs[0]["ct"]));
    assert!(hpke_open(&h32(&v["skRm"]), &info, &sealed).is_err(), "RFC 암호문은 aad가 있어 빈 aad로는 열리지 않아야 한다");
}

#[test]
fn kdf_vectors() {
    let v = load("kdf.json");
    for c in v["epochKeys"].as_array().unwrap() {
        let ek = h32(&c["epochKey"]);
        assert_eq!(record_key(&ek).to_vec(), h(&c["recordKey"]));
        assert_eq!(keyring_mac_key(&ek).to_vec(), h(&c["keyringMacKey"]));
    }
    for c in v["pairSecrets"].as_array().unwrap() {
        assert_eq!(pair_key(&h32(&c["secret"])).to_vec(), h(&c["pairKey"]));
    }
    for c in v["recovery"].as_array().unwrap() {
        let rk: [u8; 16] = h(&c["recoveryKey"]).try_into().unwrap();
        let sk = recovery_private_key(&rk);
        assert_eq!(sk.to_vec(), h(&c["x25519Private"]));
        assert_eq!(x25519_public_key(&sk).unwrap().to_vec(), h(&c["x25519Public"]));
    }
}

#[test]
fn join_auth_vectors() {
    let v = load("join-auth.json");
    assert_eq!(v["pairInfo"], "tabripple-sync v2 pair auth");
    assert_eq!(v["recoveryInfo"], "tabripple-sync v2 recovery auth");
    assert_eq!(v["rejoinInfo"], INFO_REJOIN_AUTH);
    for c in v["rejoin"].as_array().unwrap() {
        let auth = rejoin_auth(&h32(&c["epochKey"]));
        assert_eq!(auth, h32(&c["auth"]));
        assert_eq!(auth_verifier(&auth), h32(&c["verifier"]));
    }
    let request = &v["rejoinRequest"];
    assert_eq!(request["macInfo"], INFO_REJOIN_MAC);
    let mac_key = rejoin_mac_key(&h32(&v["rejoin"][0]["epochKey"]));
    let (account, device, key) = (s(&request["accountId"]), s(&request["deviceId"]), h32(&request["publicKey"]));
    let mac = h32(&request["mac"]);
    assert_eq!(rejoin_request_mac(&mac_key, account, device, &key), mac);
    assert!(verify_rejoin_request_mac(&mac_key, account, device, &key, &mac));
    assert!(!verify_rejoin_request_mac(&mac_key, account, account, &key, &mac));
    let message = [b"tabripple-sync v2 rejoin request", account.as_bytes(), device.as_bytes(), key.as_slice()].concat();
    let old_mac = hmac_sha256(&h32(&v["rejoin"][0]["auth"]), &message);
    assert!(!verify_rejoin_request_mac(&mac_key, account, device, &key, &old_mac));
    for c in v["pairing"].as_array().unwrap() {
        let auth = pair_auth(&h32(&c["secret"]));
        assert_eq!(auth, h32(&c["auth"]));
        assert_eq!(auth_verifier(&auth), h32(&c["verifier"]));
    }
    for c in v["recovery"].as_array().unwrap() {
        let auth = recovery_auth(&h(&c["key"]).try_into().unwrap());
        assert_eq!(auth, h32(&c["auth"]));
        assert_eq!(auth_verifier(&auth), h32(&c["verifier"]));
    }
}

#[test]
fn record_vectors() {
    let v = load("record.json");
    let records = v["records"].as_array().unwrap();
    for r in records {
        let ek = h32(&r["epochKey"]);
        let nonce: [u8; 12] = h(&r["nonce"]).try_into().unwrap();
        let (acc, ty, id) = (s(&r["account"]), s(&r["type"]), s(&r["id"]));
        let epoch = r["epoch"].as_u64().unwrap() as u32;
        assert_eq!(pad_block(ty), r["padBlock"].as_u64().unwrap() as usize);
        assert_eq!(record_aad(acc, ty, id, epoch), s(&r["aad"]));
        let sealed = seal_record_with_nonce(&ek, &nonce, acc, ty, id, epoch, s(&r["json"]).as_bytes());
        assert_eq!(sealed, h(&r["sealed"]), "{id}");
        let pt = open_record(&ek, acc, ty, id, epoch, &sealed).unwrap();
        assert_eq!(pt.len(), r["paddedLength"].as_u64().unwrap() as usize);
        assert_eq!(pt, pad_plaintext(s(&r["json"]).as_bytes(), pad_block(ty)));
        // 채움 뒤에도 JSON으로 읽힌다.
        let _: Value = serde_json::from_slice(&pt).unwrap();
    }
    let base = &records[0];
    for t in v["tamper"].as_array().unwrap() {
        let mut acc = s(&base["account"]).to_string();
        let mut ty = s(&base["type"]).to_string();
        let mut id = s(&base["id"]).to_string();
        let mut epoch = base["epoch"].as_u64().unwrap() as u32;
        let mut ek = h32(&base["epochKey"]);
        let mut sealed = h(&base["sealed"]);
        match s(&t["field"]) {
            "account" => acc = s(&t["value"]).into(),
            "type" => ty = s(&t["value"]).into(),
            "id" => id = s(&t["value"]).into(),
            "epoch" => epoch = t["value"].as_u64().unwrap() as u32,
            "epochKey" => ek = h32(&t["value"]),
            "sealedFlipByte" => sealed[t["value"].as_u64().unwrap() as usize] ^= 1,
            "sealedTruncate" => sealed.truncate(t["value"].as_u64().unwrap() as usize),
            other => panic!("모르는 변조 {other}"),
        }
        assert!(open_record(&ek, &acc, &ty, &id, epoch, &sealed).is_err(), "{t}");
    }
    for p in v["padding"].as_array().unwrap() {
        let len = p["length"].as_u64().unwrap() as usize;
        let block = p["block"].as_u64().unwrap() as usize;
        assert_eq!(pad_plaintext(&vec![b'a'; len], block).len(), p["paddedLength"].as_u64().unwrap() as usize);
    }
    for p in v["pairBlobs"].as_array().unwrap() {
        let secret = h32(&p["secret"]);
        let pid = s(&p["pairingId"]);
        assert_eq!(pair_aad(pid), s(&p["aad"]));
        let nonce: [u8; 12] = h(&p["nonce"]).try_into().unwrap();
        let sealed = aes_gcm_seal_with_nonce(&pair_key(&secret), &nonce, s(&p["keyring"]).as_bytes(), pair_aad(pid).as_bytes());
        assert_eq!(sealed, h(&p["sealed"]));
        assert_eq!(open_pair_blob(&secret, pid, &sealed).unwrap(), s(&p["keyring"]).as_bytes());
        assert!(open_pair_blob(&secret, "pr_other", &sealed).is_err());
    }
}

#[test]
fn record_id_vectors() {
    let v = load("record-id.json");
    let id_key = h32(&v["idKey"]);
    for c in v["history"].as_array().unwrap() {
        assert_eq!(history_record_id(&id_key, s(&c["pageKey"])), s(&c["id"]));
    }
    for c in v["siteList"].as_array().unwrap() {
        assert_eq!(site_list_record_id(&id_key, s(&c["list"]), s(&c["domain"])), s(&c["id"]));
    }
    for c in v["keyringMac"].as_array().unwrap() {
        let ek = h32(&c["epochKey"]);
        assert_eq!(keyring_mac(&ek, s(&c["body"]).as_bytes()).to_vec(), h(&c["mac"]));
        assert!(verify_keyring_mac(&ek, s(&c["body"]).as_bytes(), &h(&c["mac"])));
        assert!(!verify_keyring_mac(&ek, format!("{} ", s(&c["body"])).as_bytes(), &h(&c["mac"])));
    }
}

#[test]
fn hpke_wrap_vectors() {
    let v = load("hpke-wrap.json");
    let wraps = v["wraps"].as_array().unwrap();
    for (i, w) in wraps.iter().enumerate() {
        let acc = s(&w["account"]);
        let info = match s(&w["recipient"]) {
            "device" => wrap_info_device(acc, s(&w["deviceId"])),
            "recovery" => {
                let rk: [u8; 16] = h(&w["recoveryKey"]).try_into().unwrap();
                assert_eq!(recovery_private_key(&rk).to_vec(), h(&w["recipientPrivate"]));
                wrap_info_recovery(acc)
            }
            other => panic!("{other}"),
        };
        assert_eq!(info, s(&w["info"]));
        let sk = h32(&w["recipientPrivate"]);
        assert_eq!(x25519_public_key(&sk).unwrap().to_vec(), h(&w["recipientPublic"]));
        let sealed = hpke_seal_deterministic(&h32(&w["recipientPublic"]), info.as_bytes(), s(&w["plaintext"]).as_bytes(), &h(&w["ikmE"])).unwrap();
        assert_eq!(sealed, h(&w["sealed"]));
        assert_eq!(hpke_open(&sk, info.as_bytes(), &sealed).unwrap(), s(&w["plaintext"]).as_bytes());
        // 다른 사본의 info로는 열리지 않는다.
        let other = s(&wraps[(i + 1) % wraps.len()]["info"]);
        assert!(hpke_open(&sk, other.as_bytes(), &sealed).is_err());
    }
}

#[test]
fn recovery_key_vectors() {
    let v = load("recovery-key.json");
    for c in v["encode"].as_array().unwrap() {
        let key: [u8; 16] = h(&c["key"]).try_into().unwrap();
        assert_eq!(recovery_check(&key).to_vec(), h(&c["check"]));
        let code = encode_recovery_code(&key);
        assert_eq!(code, s(&c["code"]));
        assert_eq!(display_recovery_code(&code), s(&c["display"]));
        assert_eq!(parse_recovery_code(s(&c["display"])).unwrap(), key);
    }
    for c in v["decode"].as_array().unwrap() {
        assert_eq!(parse_recovery_code(s(&c["input"])).unwrap().to_vec(), h(&c["key"]), "{}", c["input"]);
    }
    for c in v["invalid"].as_array().unwrap() {
        let err = parse_recovery_code(s(&c["input"])).unwrap_err();
        assert_eq!(format!("{err:?}"), s(&c["error"]), "{}", c["input"]);
    }
}
