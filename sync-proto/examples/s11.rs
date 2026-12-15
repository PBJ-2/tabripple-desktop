//! 스파이크 S11 교차 열기(Rust 쪽). `scripts/s11-crosscheck.sh`가 세 언어를 차례로 부른다.
//!
//! s11 keygen  <폴더>  기기 키 쌍을 만들고 `rust.pub.json`(공개)·`rust.secret.json`(비밀)을 쓴다.
//! s11 produce <폴더>  새 난수로 레코드·페어링 블롭·HPKE 사본(모든 참가자 앞으로, 복구용, 벡터 기기 앞으로)을 만들어 `rust.out.json`에 쓴다.
//! s11 consume <폴더>  다른 참가자의 `*.out.json`을 모두 열어 확인한다.
//!
//! 파일 형식(세 하네스 공통)은 `scripts/s11-crosscheck.sh` 머리 주석에 적었다.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tabripple_sync_proto::crypto::*;

const ME: &str = "rust";
const ACCOUNT: &str = "acc_s11_crosscheck";

fn hex(b: &[u8]) -> String {
    hex::encode(b)
}
fn h(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().expect("hex")).expect("hex")
}
fn h32(v: &Value) -> [u8; 32] {
    h(v).try_into().expect("32바이트")
}
fn s(v: &Value) -> &str {
    v.as_str().expect("문자열")
}
fn read(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}
fn write(p: &Path, v: &Value) {
    std::fs::write(p, serde_json::to_string_pretty(v).unwrap()).unwrap();
}
fn fixtures() -> PathBuf {
    std::env::var_os("S11_FIXTURES")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/crypto"))
}
fn rand_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).unwrap();
    hex(&b)
}
fn participants(dir: &Path) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".pub.json").map(|p| (p.to_string(), read(&dir.join(&name))))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn keygen(dir: &Path) {
    let (sk, pk) = generate_x25519_keypair().unwrap();
    write(&dir.join(format!("{ME}.secret.json")), &json!({"privateKey": hex(&sk)}));
    write(&dir.join(format!("{ME}.pub.json")), &json!({"producer": ME, "deviceId": format!("dev_{ME}"), "publicKey": hex(&pk)}));
}

fn produce(dir: &Path) {
    let nonce_tag = rand_hex(6);
    let epoch_key: [u8; 32] = random_bytes().unwrap();
    let id_key: [u8; 32] = random_bytes().unwrap();
    let epoch = 1 + (random_bytes::<1>().unwrap()[0] as u32);
    let page_key = format!("https://example.kr/{ME}/페이지?{nonce_tag}");
    let recs = [
        ("bookmark", format!("bm.{}", rand_hex(16)), format!(r#"{{"schema":2,"readMin":2,"writeMin":2,"rec":{{"by":"{ME}","title":"북마크 {nonce_tag}"}}}}"#)),
        ("password", format!("pw.{}", rand_hex(16)), format!(r#"{{"schema":2,"readMin":2,"writeMin":2,"rec":{{"by":"{ME}","pass":"p@ss-{nonce_tag}"}}}}"#)),
        ("history", history_record_id(&id_key, &page_key), format!(r#"{{"schema":2,"readMin":2,"writeMin":2,"rec":{{"by":"{ME}","url":"{page_key}"}}}}"#)),
    ];
    let records: Vec<Value> = recs
        .iter()
        .map(|(ty, id, js)| {
            let sealed = seal_record(&epoch_key, ACCOUNT, ty, id, epoch, js.as_bytes()).unwrap();
            json!({"type": ty, "id": id, "epoch": epoch, "epochKey": hex(&epoch_key), "json": js, "sealed": hex(&sealed)})
        })
        .collect();

    let secret: [u8; 32] = random_bytes().unwrap();
    let pairing_id = format!("pr_{}", rand_hex(8));
    let keyring = format!(r#"{{"body":"from-{ME}-{nonce_tag}","mac":""}}"#);
    let pair = json!({"pairingId": pairing_id, "secret": hex(&secret), "keyring": keyring,
                      "sealed": hex(&seal_pair_blob(&secret, &pairing_id, keyring.as_bytes()).unwrap())});

    let mut wraps = Vec::new();
    for (name, p) in participants(dir) {
        let pt = format!(r#"{{"keyring":"{ME}->{name}","n":"{nonce_tag}"}}"#);
        let info = wrap_info_device(ACCOUNT, s(&p["deviceId"]));
        let sealed = hpke_seal(&h32(&p["publicKey"]), info.as_bytes(), pt.as_bytes()).unwrap();
        wraps.push(json!({"to": name, "deviceId": p["deviceId"], "plaintext": pt, "sealed": hex(&sealed)}));
    }
    let rk: [u8; 16] = random_bytes().unwrap();
    let rpk = x25519_public_key(&recovery_private_key(&rk)).unwrap();
    let pt = format!(r#"{{"keyring":"{ME}->recovery","n":"{nonce_tag}"}}"#);
    let sealed = hpke_seal(&rpk, wrap_info_recovery(ACCOUNT).as_bytes(), pt.as_bytes()).unwrap();
    wraps.push(json!({"to": "recovery", "recoveryCode": display_recovery_code(&encode_recovery_code(&rk)), "plaintext": pt, "sealed": hex(&sealed)}));
    let fx = &read(&fixtures().join("hpke-wrap.json"))["wraps"][0];
    let pt = format!(r#"{{"keyring":"{ME}->fixture","n":"{nonce_tag}"}}"#);
    let info = wrap_info_device(ACCOUNT, "dev_fixture");
    let sealed = hpke_seal(&h32(&fx["recipientPublic"]), info.as_bytes(), pt.as_bytes()).unwrap();
    wraps.push(json!({"to": "fixture", "deviceId": "dev_fixture", "plaintext": pt, "sealed": hex(&sealed)}));

    let body = format!(r#"{{"v":1,"account":"{ACCOUNT}","version":2,"by":"{ME}"}}"#);
    let out = json!({
        "producer": ME, "account": ACCOUNT, "records": records, "pairBlobs": [pair], "wraps": wraps,
        "historyIds": [{"idKey": hex(&id_key), "pageKey": page_key, "id": history_record_id(&id_key, &page_key)}],
        "keyringMacs": [{"epochKey": hex(&epoch_key), "body": body, "mac": hex(&keyring_mac(&epoch_key, body.as_bytes()))}],
    });
    write(&dir.join(format!("{ME}.out.json")), &out);
}

fn consume(dir: &Path) -> Result<(), String> {
    let my_sk = h32(&read(&dir.join(format!("{ME}.secret.json")))["privateKey"]);
    let fixture_sk = h32(&read(&fixtures().join("hpke-wrap.json"))["wraps"][0]["recipientPrivate"]);
    let others: Vec<String> = participants(dir).into_iter().map(|p| p.0).filter(|p| p != ME).collect();
    if others.is_empty() {
        return Err("다른 참가자가 없다".into());
    }
    for producer in others {
        let o = read(&dir.join(format!("{producer}.out.json")));
        let acc = s(&o["account"]);
        let fail = |what: String| format!("{ME} <- {producer}: {what}");
        let mut n_rec = 0;
        for r in o["records"].as_array().unwrap() {
            let (ty, id) = (s(&r["type"]), s(&r["id"]));
            let pt = open_record(&h32(&r["epochKey"]), acc, ty, id, r["epoch"].as_u64().unwrap() as u32, &h(&r["sealed"]))
                .map_err(|e| fail(format!("record {id}: {e}")))?;
            if pt != pad_plaintext(s(&r["json"]).as_bytes(), pad_block(ty)) {
                return Err(fail(format!("record {id}: 평문·채움이 다르다")));
            }
            n_rec += 1;
        }
        for p in o["pairBlobs"].as_array().unwrap() {
            let pt = open_pair_blob(&h32(&p["secret"]), s(&p["pairingId"]), &h(&p["sealed"])).map_err(|e| fail(format!("pair: {e}")))?;
            if pt != s(&p["keyring"]).as_bytes() {
                return Err(fail("pair: 평문이 다르다".into()));
            }
        }
        let mut opened = Vec::new();
        for w in o["wraps"].as_array().unwrap() {
            let to = s(&w["to"]);
            let (sk, info) = match to {
                t if t == ME => (my_sk, wrap_info_device(acc, s(&w["deviceId"]))),
                "fixture" => (fixture_sk, wrap_info_device(acc, s(&w["deviceId"]))),
                "recovery" => {
                    let rk = parse_recovery_code(s(&w["recoveryCode"])).map_err(|e| fail(format!("recovery code: {e:?}")))?;
                    (recovery_private_key(&rk), wrap_info_recovery(acc))
                }
                _ => continue,
            };
            let pt = hpke_open(&sk, info.as_bytes(), &h(&w["sealed"])).map_err(|e| fail(format!("wrap to {to}: {e}")))?;
            if pt != s(&w["plaintext"]).as_bytes() {
                return Err(fail(format!("wrap to {to}: 평문이 다르다")));
            }
            opened.push(to.to_string());
        }
        for need in [ME, "recovery", "fixture"] {
            if !opened.iter().any(|t| t == need) {
                return Err(fail(format!("{need} 앞으로 된 사본이 없다")));
            }
        }
        for x in o["historyIds"].as_array().unwrap() {
            if history_record_id(&h32(&x["idKey"]), s(&x["pageKey"])) != s(&x["id"]) {
                return Err(fail("history id가 다르다".into()));
            }
        }
        for x in o["keyringMacs"].as_array().unwrap() {
            if !verify_keyring_mac(&h32(&x["epochKey"]), s(&x["body"]).as_bytes(), &h(&x["mac"])) {
                return Err(fail("keyring MAC이 다르다".into()));
            }
        }
        println!("OK {ME} <- {producer}: records={n_rec} pair=1 hpke=[{}] ids+mac ok", opened.join(","));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (cmd, dir) = match args.as_slice() {
        [_, c, d] => (c.as_str(), PathBuf::from(d)),
        _ => {
            eprintln!("usage: s11 keygen|produce|consume <dir>");
            std::process::exit(2);
        }
    };
    match cmd {
        "keygen" => keygen(&dir),
        "produce" => produce(&dir),
        "consume" => {
            if let Err(e) = consume(&dir) {
                eprintln!("FAIL {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("모르는 명령 {cmd}");
            std::process::exit(2);
        }
    }
}
