//! 공통 암호 벡터(`tests/fixtures/crypto/`)를 만든다. 입력은 모두 고정 값에서 나오므로
//! 다시 돌려도 같은 파일이 나온다. RFC 벡터 파일(`hpke-rfc9180-a21.json`)은 이 도구가 만들지 않는다.
//!
//! `cargo run --example gen_vectors -- <출력 폴더>`

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tabripple_sync_proto::crypto::*;

/// 이름에서 고정 바이트를 만든다: SHA-256("tabripple/s11/" + 이름)의 앞 N바이트.
fn seed<const N: usize>(label: &str) -> [u8; N] {
    let d = Sha256::digest(format!("tabripple/s11/{label}").as_bytes());
    d[..N].try_into().unwrap()
}

fn hex(b: &[u8]) -> String {
    hex::encode(b)
}

fn write(dir: &std::path::Path, name: &str, v: Value) {
    let mut s = serde_json::to_string_pretty(&v).unwrap();
    s.push('\n');
    std::fs::write(dir.join(name), s).unwrap();
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("출력 폴더"));
    std::fs::create_dir_all(&dir).unwrap();

    // ------------------------------------------------------------ reference.json
    write(
        &dir,
        "reference.json",
        json!({
            "description": "Published reference vectors for the building blocks. HKDF-SHA256 from RFC 5869 A.1 and A.3 (empty salt = no salt), HMAC-SHA256 from RFC 4231 4.3. Hex unless noted.",
            "hkdf": [
                {"source": "RFC 5869 A.1", "ikm": "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b", "salt": "000102030405060708090a0b0c", "info": "f0f1f2f3f4f5f6f7f8f9", "length": 42,
                 "okm": "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"},
                {"source": "RFC 5869 A.3", "ikm": "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b", "salt": "", "info": "", "length": 42,
                 "okm": "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"}
            ],
            "hmac": [
                {"source": "RFC 4231 4.3", "key": hex(b"Jefe"), "data": hex(b"what do ya want for nothing?"),
                 "mac": "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"}
            ]
        }),
    );

    // ------------------------------------------------------------ kdf.json
    let epoch_keys: Vec<[u8; 32]> = (1..=3).map(|i| seed(&format!("epochKey{i}"))).collect();
    let pair_secrets: Vec<[u8; 32]> = (1..=2).map(|i| seed(&format!("pairSecret{i}"))).collect();
    let recovery_keys: Vec<[u8; 16]> = vec![[0u8; 16], [0xffu8; 16], seed("recoveryKey1"), seed("recoveryKey2")];
    write(
        &dir,
        "kdf.json",
        json!({
            "description": "HKDF-SHA256 derivations of design 4.3/4.5/4.6. Output 32 bytes. recordKey = HKDF(ikm=epochKey, no salt, info=\"tabripple/v2/record\"); keyringMacKey = info \"tabripple/v2/keyring-mac\"; pairKey = HKDF(ikm=S, no salt, info=\"tabripple/v2/pair\"); x25519Private = HKDF(ikm=16-byte recovery key (no check value), salt=\"tabripple/v2/recovery\" (UTF-8), info=\"x25519\"), used as raw X25519 scalar (clamped by X25519 itself); x25519Public = X25519(x25519Private, 9). Hex.",
            "epochKeys": epoch_keys.iter().map(|k| json!({
                "epochKey": hex(k), "recordKey": hex(&record_key(k)), "keyringMacKey": hex(&keyring_mac_key(k))
            })).collect::<Vec<_>>(),
            "pairSecrets": pair_secrets.iter().map(|s| json!({"secret": hex(s), "pairKey": hex(&pair_key(s))})).collect::<Vec<_>>(),
            "recovery": recovery_keys.iter().map(|r| {
                let sk = recovery_private_key(r);
                json!({"recoveryKey": hex(r), "x25519Private": hex(&sk), "x25519Public": hex(&x25519_public_key(&sk).unwrap())})
            }).collect::<Vec<_>>(),
        }),
    );

    // ------------------------------------------------------------ join-auth.json
    let rejoin_epoch_key: [u8; KEY_LEN] = std::array::from_fn(|i| i as u8);
    let rejoin = rejoin_auth(&rejoin_epoch_key);
    let account = "11111111-1111-4111-8111-111111111111";
    let device = "22222222-2222-4222-8222-222222222222";
    let public_key: [u8; X25519_LEN] = std::array::from_fn(|i| (i + 32) as u8);
    write(
        &dir,
        "join-auth.json",
        json!({
            "description": "Join proofs (design 4.5/4.6): HKDF-SHA256 with no salt, UTF-8 info, 32-byte output. Verifier = SHA-256(auth). All byte values are hex.",
            "pairInfo": INFO_PAIR_AUTH,
            "recoveryInfo": INFO_RECOVERY_AUTH,
            "rejoinInfo": INFO_REJOIN_AUTH,
            "rejoin": [{"epochKey": hex(&rejoin_epoch_key), "auth": hex(&rejoin), "verifier": hex(&auth_verifier(&rejoin))}],
            "rejoinRequest": {"accountId": account, "deviceId": device, "publicKey": hex(&public_key), "macInfo": INFO_REJOIN_MAC,
                "mac": hex(&rejoin_request_mac(&rejoin_mac_key(&rejoin_epoch_key), account, device, &public_key))},
            "pairing": pair_secrets.iter().map(|s| {
                let auth = pair_auth(s);
                json!({"secret": hex(s), "auth": hex(&auth), "verifier": hex(&auth_verifier(&auth))})
            }).collect::<Vec<_>>(),
            "recovery": recovery_keys.iter().map(|k| {
                let auth = recovery_auth(k);
                json!({"key": hex(k), "auth": hex(&auth), "verifier": hex(&auth_verifier(&auth))})
            }).collect::<Vec<_>>(),
        }),
    );

    // ------------------------------------------------------------ record.json
    struct Rec {
        account: &'static str,
        rtype: &'static str,
        id: String,
        epoch: u32,
        key: usize,
        json: String,
    }
    let id_key: [u8; 32] = seed("idKey");
    let recs = [
        Rec { account: "acc_01J9ZK3Q7R", rtype: "bookmark", id: "bm.6f1c0e9a-2b4d-4c3e-9f10-1a2b3c4d5e6f".into(), epoch: 1, key: 0,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"url":"https://example.com/","title":"Example"}}"#.into() },
        // 정확히 64바이트: 채움이 붙지 않아야 한다.
        Rec { account: "acc_01J9ZK3Q7R", rtype: "session", id: "se.dev_mac_01".into(), epoch: 2, key: 1,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"tabs":[],"n":"xy"}}"#.into() },
        Rec { account: "acc_01J9ZK3Q7R", rtype: "password", id: "pw.0c7d2f8e-6a51-4b0e-8d3f-2e9a7b1c4d60".into(), epoch: 3, key: 2,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"origin":"https://login.example.com","user":"kim@example.com","pass":"correct horse battery staple"}}"#.into() },
        Rec { account: "acc_01J9ZK3Q7R", rtype: "address", id: "ad.9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d".into(), epoch: 3, key: 2,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"name":"홍길동","line1":"서울특별시 중구 세종대로 110","zip":"04524"}}"#.into() },
        Rec { account: "acc_01J9ZK3Q7R", rtype: "history", id: history_record_id(&id_key, "https://news.example.kr/기사/123"), epoch: 3, key: 2,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"url":"https://news.example.kr/기사/123","title":"오늘의 뉴스 — 요약","visits":[1800000000000]}}"#.into() },
        Rec { account: "acc_other", rtype: "setting", id: "st.freezeAfterMinutes".into(), epoch: 12345, key: 1,
              json: r#"{"schema":2,"readMin":2,"writeMin":2,"rec":{"value":30}}"#.into() },
    ];
    assert_eq!(recs[1].json.len(), 64, "경계 사례는 정확히 64바이트여야 한다");
    let records: Vec<Value> = recs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let nonce: [u8; 12] = seed(&format!("recordNonce{i}"));
            let ek = &epoch_keys[r.key];
            let sealed = seal_record_with_nonce(ek, &nonce, r.account, r.rtype, &r.id, r.epoch, r.json.as_bytes());
            let block = pad_block(r.rtype);
            json!({
                "account": r.account, "type": r.rtype, "id": r.id, "epoch": r.epoch,
                "epochKey": hex(ek), "nonce": hex(&nonce), "json": r.json,
                "padBlock": block, "paddedLength": pad_plaintext(r.json.as_bytes(), block).len(),
                "aad": record_aad(r.account, r.rtype, &r.id, r.epoch), "sealed": hex(&sealed)
            })
        })
        .collect();
    // 각 변조는 records[0]을 바꾼다. 열기가 실패해야 한다.
    let tamper = json!([
        {"field": "account", "value": "acc_01J9ZK3Q7S"},
        {"field": "type", "value": "archive"},
        {"field": "id", "value": "bm.6f1c0e9a-2b4d-4c3e-9f10-1a2b3c4d5e60"},
        {"field": "epoch", "value": 2},
        {"field": "epochKey", "value": hex(&epoch_keys[1])},
        {"field": "sealedFlipByte", "value": 20},
        {"field": "sealedTruncate", "value": 27}
    ]);
    let padding: Vec<Value> = [(1usize, 64usize), (63, 64), (64, 64), (65, 64), (200, 64), (1, 256), (256, 256), (257, 256)]
        .iter()
        .map(|&(len, block)| json!({"length": len, "block": block, "paddedLength": pad_plaintext(&vec![b'a'; len], block).len()}))
        .collect();
    let pairs: Vec<Value> = pair_secrets
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let pid = format!("pr_{:08x}", 0x5eed_0000u32 + i as u32);
            let nonce: [u8; 12] = seed(&format!("pairNonce{i}"));
            let keyring = format!(r#"{{"body":"eyJ2IjoxfQ","mac":"pair-vector-{i}"}}"#);
            let sealed = aes_gcm_seal_with_nonce(&pair_key(s), &nonce, keyring.as_bytes(), pair_aad(&pid).as_bytes());
            assert_eq!(open_pair_blob(s, &pid, &sealed).unwrap(), keyring.as_bytes());
            json!({"pairingId": pid, "secret": hex(s), "nonce": hex(&nonce), "keyring": keyring, "aad": pair_aad(&pid), "sealed": hex(&sealed)})
        })
        .collect();
    write(
        &dir,
        "record.json",
        json!({
            "description": "AES-256-GCM record encryption (design 4.4). plaintext = UTF-8 json + ASCII spaces up to a multiple of padBlock (256 for password/address, 64 otherwise; unchanged if already a multiple). sealed = nonce(12) || ciphertext || tag(16), key = recordKey(epochKey), aad = UTF-8 of \"tabripple/v2|\" + account + \"|\" + type + \"|\" + id + \"|\" + decimal epoch. tamper: apply each change to records[0] alone and opening must fail (sealedFlipByte: XOR byte at that index with 0x01; sealedTruncate: keep only that many leading bytes). pairBlobs: design 4.5, key = pairKey(secret), aad = \"tabripple/v2/pair|\" + pairingId, same sealed layout, plaintext not padded.",
            "records": records,
            "tamper": tamper,
            "padding": padding,
            "pairBlobs": pairs,
        }),
    );

    // ------------------------------------------------------------ record-id.json
    let page_keys = ["https://example.com/", "https://news.example.kr/기사/123", "https://example.com/a?b=c#d"];
    let sites = [("noFreeze", "example.com"), ("noFreeze", "mail.google.com"), ("alwaysFreeze", "유튜브.한국")];
    let bodies = [
        r#"{"v":1,"account":"acc_01J9ZK3Q7R","version":2,"current":1}"#.to_string(),
        r#"{"v":1,"account":"acc_01J9ZK3Q7R","version":8,"current":3,"devices":[{"id":"dev_mac_01","name":"사용자의 MacBook"}]}"#.to_string(),
    ];
    write(
        &dir,
        "record-id.json",
        json!({
            "description": "HMAC-SHA256 ids (design 5.3) and keyring MAC (design 4.3). history id = \"hi.\" + lowercase hex of the first 16 bytes of HMAC(idKey, UTF-8 \"history|\" + pageKey). siteList id = \"sl.\" + same over UTF-8 list + \"|\" + domain. keyringMac = HMAC(keyringMacKey(epochKey), UTF-8 body bytes), full 32 bytes. Hex.",
            "idKey": hex(&id_key),
            "history": page_keys.iter().map(|p| json!({"pageKey": p, "id": history_record_id(&id_key, p)})).collect::<Vec<_>>(),
            "siteList": sites.iter().map(|(l, d)| json!({"list": l, "domain": d, "id": site_list_record_id(&id_key, l, d)})).collect::<Vec<_>>(),
            "keyringMac": bodies.iter().enumerate().map(|(i, b)| {
                let ek = &epoch_keys[i];
                json!({"epochKey": hex(ek), "body": b, "mac": hex(&keyring_mac(ek, b.as_bytes()))})
            }).collect::<Vec<_>>(),
        }),
    );

    // ------------------------------------------------------------ hpke-wrap.json
    let device_sk: [u8; 32] = seed("deviceKey1");
    let device_pk = x25519_public_key(&device_sk).unwrap();
    let recovery_key = recovery_keys[2];
    let recovery_sk = recovery_private_key(&recovery_key);
    let recovery_pk = x25519_public_key(&recovery_sk).unwrap();
    let keyring_body = r#"{"v":1,"account":"acc_01J9ZK3Q7R","version":1,"idKey":"AAAA","current":1,"epochs":[{"n":1,"key":"AAAA"}],"recoveryPub":"AAAA","devices":[{"id":"dev_mac_01","pub":"AAAA","platform":"macos","name":"사용자의 MacBook","addedAt":1800000000000}]}"#;
    // (계정, 기기 id(없으면 복구용), 받는 쪽 비밀 키, 공개 키, 평문)
    type WrapInput<'a> = (&'a str, Option<&'a str>, [u8; 32], [u8; 32], String);
    let wraps_in: Vec<WrapInput> = vec![
        ("acc_01J9ZK3Q7R", Some("dev_mac_01"), device_sk, device_pk, keyring_body.to_string()),
        ("acc_01J9ZK3Q7R", Some("dev_ios_02"), device_sk, device_pk, "x".to_string()),
        ("acc_01J9ZK3Q7R", None, recovery_sk, recovery_pk, keyring_body.to_string()),
    ];
    let wraps: Vec<Value> = wraps_in
        .iter()
        .enumerate()
        .map(|(i, (acc, dev, sk, pk, pt))| {
            let info = match dev {
                Some(d) => wrap_info_device(acc, d),
                None => wrap_info_recovery(acc),
            };
            let ikm_e: [u8; 32] = seed(&format!("hpkeIkmE{i}"));
            let sealed = hpke_seal_deterministic(pk, info.as_bytes(), pt.as_bytes(), &ikm_e).unwrap();
            assert_eq!(hpke_open(sk, info.as_bytes(), &sealed).unwrap(), pt.as_bytes());
            let mut v = json!({
                "account": acc, "recipient": if dev.is_some() { "device" } else { "recovery" },
                "info": info, "recipientPrivate": hex(sk), "recipientPublic": hex(pk),
                "ikmE": hex(&ikm_e), "plaintext": pt, "sealed": hex(&sealed)
            });
            match dev {
                Some(d) => v["deviceId"] = json!(d),
                None => v["recoveryKey"] = json!(hex(&recovery_key)),
            }
            v
        })
        .collect();
    write(
        &dir,
        "hpke-wrap.json",
        json!({
            "description": "Keyring wraps (design 4.3): HPKE base mode, kem 0x0020 DHKEM(X25519, HKDF-SHA256), kdf 0x0001 HKDF-SHA256, aead 0x0003 ChaCha20Poly1305, empty aad. info = UTF-8 \"tabripple/v2/wrap|\" + account + \"|\" + deviceId, or + \"|recovery\". sealed = enc(32) || ciphertext. ikmE is the RFC 9180 DeriveKeyPair input of the ephemeral key, for implementations that can seal deterministically (Rust); others only open. Opening with another wrap's info must fail. Hex except info/plaintext (UTF-8).",
            "kemId": 32, "kdfId": 1, "aeadId": 3,
            "wraps": wraps,
        }),
    );

    // ------------------------------------------------------------ recovery-key.json
    // 마지막 키는 비트 "00001"이 되풀이되어 앞 25자가 모두 '1'이다(I·L 입력 사례용).
    let ones: [u8; 16] = [0x08, 0x42, 0x10, 0x84, 0x21, 0x08, 0x42, 0x10, 0x84, 0x21, 0x08, 0x42, 0x10, 0x84, 0x21, 0x08];
    let enc_keys: Vec<[u8; 16]> =
        vec![[0u8; 16], [0xffu8; 16], seed("recoveryKey1"), seed("recoveryKey2"), seed("recoveryKey3"), ones];
    let encode: Vec<Value> = enc_keys
        .iter()
        .map(|k| {
            let code = encode_recovery_code(k);
            json!({"key": hex(k), "check": hex(&recovery_check(k)), "code": code, "display": display_recovery_code(&code)})
        })
        .collect();
    let sample = encode_recovery_code(&enc_keys[2]);
    let sample_display = display_recovery_code(&sample);
    // 사람이 고쳐 적을 만한 입력: 소문자, O·o를 0 자리에, I·i·L·l을 1 자리에, 공백·하이픈 섞기.
    let confusable: String = sample
        .chars()
        .enumerate()
        .map(|(i, c)| match c {
            '0' => if i % 2 == 0 { 'O' } else { 'o' },
            '1' => ['I', 'i', 'L', 'l'][i % 4],
            c => c,
        })
        .collect();
    let mut decode = vec![
        json!({"input": sample, "key": hex(&enc_keys[2])}),
        json!({"input": sample_display, "key": hex(&enc_keys[2])}),
        json!({"input": sample_display.to_lowercase(), "key": hex(&enc_keys[2])}),
        json!({"input": display_recovery_code(&confusable).replace('-', " "), "key": hex(&enc_keys[2])}),
        json!({"input": format!("  {}  ", display_recovery_code(&encode_recovery_code(&enc_keys[3])).replace('-', " - ")), "key": hex(&enc_keys[3])}),
    ];
    // 0과 1이 실제로 섞였는지(벡터가 뜻을 갖는지) 확인한다. 들어 있지 않으면 다른 키를 고른다.
    let mut confusable_key = None;
    for (i, k) in enc_keys.iter().enumerate() {
        let c = encode_recovery_code(k);
        if c.contains('1') {
            let conf: String = c
                .chars()
                .enumerate()
                .map(|(j, ch)| match ch {
                    '0' => ['O', 'o'][j % 2],
                    '1' => ['I', 'i', 'L', 'l'][j % 4],
                    ch => ch,
                })
                .collect();
            confusable_key = Some((i, conf));
            break;
        }
    }
    if let Some((i, conf)) = confusable_key {
        decode.push(json!({"input": conf, "key": hex(&enc_keys[i])}));
    }
    for d in &decode {
        let parsed = parse_recovery_code(d["input"].as_str().unwrap()).unwrap();
        assert_eq!(hex(&parsed), d["key"].as_str().unwrap());
    }
    // 오류 사례: 하나의 결함만 넣는다.
    let mut wrong_check = sample.clone().into_bytes();
    wrong_check[3] = if wrong_check[3] == b'A' { b'B' } else { b'A' };
    let wrong_check = String::from_utf8(wrong_check).unwrap();
    let mut non_canonical = sample.clone().into_bytes();
    let last = CROCKFORD_ALPHABET.iter().position(|&a| a == non_canonical[28]).unwrap();
    non_canonical[28] = CROCKFORD_ALPHABET[last | 1];
    let non_canonical = String::from_utf8(non_canonical).unwrap();
    let mut with_u = sample.clone().into_bytes();
    with_u[5] = b'U';
    let with_u = String::from_utf8(with_u).unwrap();
    let invalid = vec![
        (wrong_check, RecoveryCodeError::Checksum),
        (non_canonical, RecoveryCodeError::NonCanonical),
        (with_u, RecoveryCodeError::InvalidChar),
        (sample[..28].to_string(), RecoveryCodeError::Length),
        (format!("{sample}0"), RecoveryCodeError::Length),
        (String::new(), RecoveryCodeError::Length),
    ];
    let invalid: Vec<Value> = invalid
        .into_iter()
        .map(|(input, err)| {
            assert_eq!(parse_recovery_code(&input), Err(err), "{input}");
            json!({"input": input, "error": format!("{err:?}")})
        })
        .collect();
    write(
        &dir,
        "recovery-key.json",
        json!({
            "description": "Recovery key (design 4.6). check = first 2 bytes of SHA-256(key). code = Crockford Base32 (alphabet 0123456789ABCDEFGHJKMNPQRSTVWXYZ) of key(16) || check(2), most significant bit first, 144 bits + one 0 pad bit = 29 uppercase chars. display = groups of 5 joined by '-' (last group 4). Parsing: skip '-' and whitespace, uppercase, O->0, I and L->1; then errors are checked in this order: InvalidChar (char not in alphabet, e.g. U), Length (not 29 symbols), NonCanonical (pad bit not 0), Checksum.",
            "alphabet": "0123456789ABCDEFGHJKMNPQRSTVWXYZ",
            "encode": encode,
            "decode": decode,
            "invalid": invalid,
        }),
    );
    eprintln!("wrote vectors to {}", dir.display());
}

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
