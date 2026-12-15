//! 동기화 2판의 종단 간 암호(설계 4.2~4.6).
//!
//! Swift(CryptoKit)·Kotlin(Tink·javax.crypto)과 바이트 단위로 같아야 한다. 공통 벡터는
//! `tests/fixtures/crypto/`에 있고, 세 구현이 모두 같은 파일을 돈다(스파이크 S11).
//!
//! 형식 요약:
//! - 레코드: `nonce(12) ‖ AES-256-GCM(K_rec, nonce, 평문, AAD) ‖ tag(16)`,
//!   `AAD = "tabripple/v2|" + 계정 id + "|" + type + "|" + 레코드 id + "|" + 에포크(10진수)`.
//! - 키 유도: HKDF-SHA256. salt가 없으면 RFC 5869대로 0으로 채운 32바이트와 같다. 출력은 32바이트.
//! - 키 전달: HPKE base mode, DHKEM(X25519, HKDF-SHA256) / HKDF-SHA256 / ChaCha20-Poly1305,
//!   aad는 비우고 전송 형식은 `enc(32) ‖ ciphertext`.
//! - 복구 키: 16바이트 난수 ‖ SHA-256(키)의 앞 2바이트를 Crockford Base32 29자로 쓴다.

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;
type HpkeKem = X25519HkdfSha256;

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
pub const KEY_LEN: usize = 32;
pub const X25519_LEN: usize = 32;
pub const RECOVERY_KEY_LEN: usize = 16;
/// 복구 키 문자 수: (128 + 16)비트를 5비트씩 끊으면 28자와 4비트가 남아 29자다(마지막 1비트는 0).
pub const RECOVERY_CODE_LEN: usize = 29;

pub const INFO_RECORD: &str = "tabripple/v2/record";
pub const INFO_KEYRING_MAC: &str = "tabripple/v2/keyring-mac";
pub const INFO_PAIR: &str = "tabripple/v2/pair";
pub const INFO_PAIR_AUTH: &str = "tabripple-sync v2 pair auth";
pub const INFO_RECOVERY_AUTH: &str = "tabripple-sync v2 recovery auth";
pub const INFO_REJOIN_AUTH: &str = "tabripple-sync v2 rejoin auth";
pub const INFO_REPLACE_AUTH: &str = "tabripple-sync v2 replace auth";
pub const INFO_REJOIN_MAC: &str = "tabripple-sync v2 rejoin request mac";
const REJOIN_REQUEST_DOMAIN: &[u8] = b"tabripple-sync v2 rejoin request";
pub const SALT_RECOVERY: &str = "tabripple/v2/recovery";
pub const INFO_RECOVERY_X25519: &str = "x25519";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// 키·공개 키·enc의 길이나 값이 맞지 않는다.
    InvalidKey,
    /// 인증 실패(다른 키, 다른 AAD·info, 바뀐 암호문).
    Decrypt,
    /// 암호문이 nonce·tag(또는 enc)보다 짧다.
    TooShort,
    Rng,
    RecoveryCode(RecoveryCodeError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryCodeError {
    /// 구분 문자(공백·하이픈)를 빼고 29자가 아니다.
    Length,
    /// Crockford Base32에 없는 문자(U 등).
    InvalidChar,
    /// 마지막 문자에 남는 1비트가 0이 아니다(같은 키를 두 가지로 쓸 수 없게).
    NonCanonical,
    /// 검사값이 맞지 않는다(오타).
    Checksum,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for CryptoError {}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|_| CryptoError::Rng)?;
    Ok(out)
}

// ---------------------------------------------------------------- 키 유도(4.3, 4.5, 4.6)

/// HKDF-SHA256. `salt`가 `None`이면 RFC 5869의 기본 salt(0 32바이트)다.
pub fn hkdf_sha256(ikm: &[u8], salt: Option<&[u8]>, info: &[u8], out: &mut [u8]) {
    Hkdf::<Sha256>::new(salt, ikm)
        .expand(info, out)
        .expect("HKDF-SHA256 출력은 255*32바이트 이하");
}

fn derive32(ikm: &[u8], salt: Option<&[u8]>, info: &str) -> [u8; KEY_LEN] {
    let mut out = [0u8; KEY_LEN];
    hkdf_sha256(ikm, salt, info.as_bytes(), &mut out);
    out
}

/// `K_rec = HKDF(epochKey, info="tabripple/v2/record")`
pub fn record_key(epoch_key: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(epoch_key, None, INFO_RECORD)
}

/// `K_mac = HKDF(epochKey, info="tabripple/v2/keyring-mac")`
pub fn keyring_mac_key(epoch_key: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(epoch_key, None, INFO_KEYRING_MAC)
}

/// 페어링 블롭 키 `HKDF(S, info="tabripple/v2/pair")`
pub fn pair_key(secret: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(secret, None, INFO_PAIR)
}

/// 페어링 비밀을 알고 있다는 증명. 블롭을 여는 키와는 별개다.
pub fn pair_auth(secret: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(secret, None, INFO_PAIR_AUTH)
}

/// 복구 키(검사값을 뺀 16바이트)를 알고 있다는 증명.
pub fn recovery_auth(recovery_key: &[u8; RECOVERY_KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(recovery_key, None, INFO_RECOVERY_AUTH)
}

/// 복원된 서버에 합류할 때 현재 에포크 키를 가지고 있음을 증명한다.
pub fn rejoin_auth(epoch_key: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(epoch_key, None, INFO_REJOIN_AUTH)
}

/// Prove possession of the target device's local replacement secret.
pub fn replace_auth(device_secret: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    derive32(device_secret, None, INFO_REPLACE_AUTH)
}

/// Device-only key, distinct from the proof transmitted to the server.
pub struct RejoinMacKey([u8; KEY_LEN]);

pub fn rejoin_mac_key(epoch_key: &[u8; KEY_LEN]) -> RejoinMacKey {
    RejoinMacKey(derive32(epoch_key, None, INFO_REJOIN_MAC))
}

/// IDs are canonical lowercase UUID text; the public key is its raw 32-byte encoding.
fn rejoin_request_hmac(key: &RejoinMacKey, account_id: &str, device_id: &str, public_key: &[u8; X25519_LEN]) -> HmacSha256 {
    let mut mac = HmacSha256::new_from_slice(&key.0).expect("HMAC key");
    mac.update(REJOIN_REQUEST_DOMAIN);
    mac.update(account_id.as_bytes());
    mac.update(device_id.as_bytes());
    mac.update(public_key);
    mac
}

pub fn rejoin_request_mac(key: &RejoinMacKey, account_id: &str, device_id: &str, public_key: &[u8; X25519_LEN]) -> [u8; KEY_LEN] {
    rejoin_request_hmac(key, account_id, device_id, public_key).finalize().into_bytes().into()
}

pub fn verify_rejoin_request_mac(key: &RejoinMacKey, account_id: &str, device_id: &str, public_key: &[u8; X25519_LEN], mac: &[u8]) -> bool {
    rejoin_request_hmac(key, account_id, device_id, public_key).verify_slice(mac).is_ok()
}

/// 서버에는 증명 원문 대신 이 검증값을 저장한다.
pub fn auth_verifier(auth: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    Sha256::digest(auth).into()
}

/// 복구용 X25519 비밀 키 `HKDF(복구 키 16바이트, salt="tabripple/v2/recovery", info="x25519")`.
/// 검사값은 넣지 않는다. 비밀 키는 X25519 규칙대로 쓸 때 다듬어지므로(clamp) 그대로 저장한다.
pub fn recovery_private_key(recovery_key: &[u8; RECOVERY_KEY_LEN]) -> [u8; X25519_LEN] {
    derive32(recovery_key, Some(SALT_RECOVERY.as_bytes()), INFO_RECOVERY_X25519)
}

/// X25519 비밀 키(32바이트)의 공개 키.
pub fn x25519_public_key(private_key: &[u8; X25519_LEN]) -> Result<[u8; X25519_LEN], CryptoError> {
    let sk = <HpkeKem as Kem>::PrivateKey::from_bytes(private_key).map_err(|_| CryptoError::InvalidKey)?;
    to_array(&HpkeKem::sk_to_pk(&sk).to_bytes())
}

/// 새 기기 키 쌍(비밀, 공개).
pub fn generate_x25519_keypair() -> Result<([u8; X25519_LEN], [u8; X25519_LEN]), CryptoError> {
    let sk = random_bytes::<X25519_LEN>()?;
    let pk = x25519_public_key(&sk)?;
    Ok((sk, pk))
}

fn to_array<const N: usize>(bytes: &[u8]) -> Result<[u8; N], CryptoError> {
    bytes.try_into().map_err(|_| CryptoError::InvalidKey)
}

// ---------------------------------------------------------------- 레코드 암호화(4.4)

/// 채움 단위: `password`·`address`는 256바이트, 나머지는 64바이트.
pub fn pad_block(record_type: &str) -> usize {
    match record_type {
        "password" | "address" => 256,
        _ => 64,
    }
}

/// JSON 바이트 뒤에 공백(0x20)을 채워 `block`의 배수로 맞춘다. 이미 배수이면 그대로다.
pub fn pad_plaintext(json: &[u8], block: usize) -> Vec<u8> {
    let target = json.len().div_ceil(block) * block;
    let mut out = Vec::with_capacity(target);
    out.extend_from_slice(json);
    out.resize(target, b' ');
    out
}

pub fn record_aad(account: &str, record_type: &str, record_id: &str, epoch: u32) -> String {
    format!("tabripple/v2|{account}|{record_type}|{record_id}|{epoch}")
}

pub fn pair_aad(pairing_id: &str) -> String {
    format!("tabripple/v2/pair|{pairing_id}")
}

/// `nonce ‖ AES-256-GCM(key, nonce, plaintext, aad) ‖ tag`
pub fn aes_gcm_seal_with_nonce(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    plaintext: &[u8],
    aad: &[u8],
) -> Vec<u8> {
    let cipher = Aes256Gcm::new(key.into());
    let ct = cipher
        .encrypt(nonce.into(), Payload { msg: plaintext, aad })
        .expect("AES-GCM 암호화는 길이 한도 안에서 실패하지 않는다");
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    out
}

pub fn aes_gcm_seal(key: &[u8; KEY_LEN], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let nonce = random_bytes::<NONCE_LEN>()?;
    Ok(aes_gcm_seal_with_nonce(key, &nonce, plaintext, aad))
}

pub fn aes_gcm_open(key: &[u8; KEY_LEN], sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if sealed.len() < NONCE_LEN + TAG_LEN {
        return Err(CryptoError::TooShort);
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let nonce: &[u8; NONCE_LEN] = nonce.try_into().expect("길이 확인함");
    Aes256Gcm::new(key.into())
        .decrypt(nonce.into(), Payload { msg: ct, aad })
        .map_err(|_| CryptoError::Decrypt)
}

/// 레코드 내용 JSON을 채워서 암호화한다. 결과는 envelope의 `ct`(base64url로 싸기 전)다.
pub fn seal_record(
    epoch_key: &[u8; KEY_LEN],
    account: &str,
    record_type: &str,
    record_id: &str,
    epoch: u32,
    json: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let nonce = random_bytes::<NONCE_LEN>()?;
    Ok(seal_record_with_nonce(epoch_key, &nonce, account, record_type, record_id, epoch, json))
}

pub fn seal_record_with_nonce(
    epoch_key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    account: &str,
    record_type: &str,
    record_id: &str,
    epoch: u32,
    json: &[u8],
) -> Vec<u8> {
    let padded = pad_plaintext(json, pad_block(record_type));
    let aad = record_aad(account, record_type, record_id, epoch);
    aes_gcm_seal_with_nonce(&record_key(epoch_key), nonce, &padded, aad.as_bytes())
}

/// 채운 평문을 돌려준다(뒤의 공백은 JSON 해석기가 무시한다).
pub fn open_record(
    epoch_key: &[u8; KEY_LEN],
    account: &str,
    record_type: &str,
    record_id: &str,
    epoch: u32,
    sealed: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let aad = record_aad(account, record_type, record_id, epoch);
    aes_gcm_open(&record_key(epoch_key), sealed, aad.as_bytes())
}

/// 페어링 전달 블롭(4.5). 형식은 레코드와 같다(`nonce ‖ ct ‖ tag`).
pub fn seal_pair_blob(secret: &[u8; KEY_LEN], pairing_id: &str, keyring: &[u8]) -> Result<Vec<u8>, CryptoError> {
    aes_gcm_seal(&pair_key(secret), keyring, pair_aad(pairing_id).as_bytes())
}

pub fn open_pair_blob(secret: &[u8; KEY_LEN], pairing_id: &str, sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
    aes_gcm_open(&pair_key(secret), sealed, pair_aad(pairing_id).as_bytes())
}

// ---------------------------------------------------------------- HMAC id와 키링 MAC(4.3, 5.3)

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC은 어떤 길이의 키도 받는다");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

/// `hi.` + HMAC-SHA256(idKey, "history|" + pageKey)의 앞 16바이트(소문자 16진수 32자)
pub fn history_record_id(id_key: &[u8; KEY_LEN], page_key: &str) -> String {
    let mac = hmac_sha256(id_key, format!("history|{page_key}").as_bytes());
    format!("hi.{}", hex_lower(&mac[..16]))
}

/// `sl.` + HMAC-SHA256(idKey, 목록 + "|" + 도메인)의 앞 16바이트(소문자 16진수 32자)
pub fn site_list_record_id(id_key: &[u8; KEY_LEN], list: &str, domain: &str) -> String {
    let mac = hmac_sha256(id_key, format!("{list}|{domain}").as_bytes());
    format!("sl.{}", hex_lower(&mac[..16]))
}

/// 키링 MAC: `HMAC-SHA256(K_mac(epochKey), 본문 JSON 바이트)`
pub fn keyring_mac(epoch_key: &[u8; KEY_LEN], body: &[u8]) -> [u8; 32] {
    hmac_sha256(&keyring_mac_key(epoch_key), body)
}

pub fn verify_keyring_mac(epoch_key: &[u8; KEY_LEN], body: &[u8], mac: &[u8]) -> bool {
    let mut m = HmacSha256::new_from_slice(&keyring_mac_key(epoch_key)).expect("HMAC 키");
    m.update(body);
    m.verify_slice(mac).is_ok()
}

// ---------------------------------------------------------------- HPKE 키 전달(4.3)

pub fn wrap_info_device(account: &str, device_id: &str) -> String {
    format!("tabripple/v2/wrap|{account}|{device_id}")
}

pub fn wrap_info_recovery(account: &str) -> String {
    format!("tabripple/v2/wrap|{account}|recovery")
}

/// 정해진 바이트를 내주는 난수원. 벡터를 만들 때 HPKE의 임시 키(ikmE)를 고정하는 데만 쓴다.
/// `hpke`의 `gen_keypair_with_rng`는 32바이트를 받아 RFC 9180의 `DeriveKeyPair(ikmE)`를 하므로
/// RFC 벡터의 `enc`가 그대로 나온다.
#[doc(hidden)]
pub struct FixedIkm<'a>(pub &'a [u8]);

impl hpke::rand_core::TryRng for FixedIkm<'_> {
    type Error = core::convert::Infallible;
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        unimplemented!("FixedIkm은 fill_bytes만 쓴다")
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        unimplemented!("FixedIkm은 fill_bytes만 쓴다")
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        assert!(dst.len() <= self.0.len(), "ikmE가 모자란다");
        let (head, tail) = self.0.split_at(dst.len());
        dst.copy_from_slice(head);
        self.0 = tail;
        Ok(())
    }
}
impl hpke::rand_core::TryCryptoRng for FixedIkm<'_> {}

/// `enc(32) ‖ ciphertext`
pub fn hpke_seal(recipient_public: &[u8; X25519_LEN], info: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    hpke_seal_inner(recipient_public, info, plaintext, None)
}

/// 시험 벡터 전용: 임시 키를 `ikm_e`(32바이트)에서 유도한다. 실제 봉인에 쓰면 안 된다.
#[doc(hidden)]
pub fn hpke_seal_deterministic(
    recipient_public: &[u8; X25519_LEN],
    info: &[u8],
    plaintext: &[u8],
    ikm_e: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    hpke_seal_inner(recipient_public, info, plaintext, Some(ikm_e))
}

fn hpke_seal_inner(
    recipient_public: &[u8; X25519_LEN],
    info: &[u8],
    plaintext: &[u8],
    ikm_e: Option<&[u8]>,
) -> Result<Vec<u8>, CryptoError> {
    let pk = <HpkeKem as Kem>::PublicKey::from_bytes(recipient_public).map_err(|_| CryptoError::InvalidKey)?;
    let (enc, ct) = match ikm_e {
        Some(ikm) => hpke::single_shot_seal_with_rng::<ChaCha20Poly1305, HkdfSha256, HpkeKem>(
            &OpModeS::Base,
            &pk,
            info,
            plaintext,
            b"",
            &mut FixedIkm(ikm),
        ),
        None => hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, HpkeKem>(&OpModeS::Base, &pk, info, plaintext, b""),
    }
    .map_err(|_| CryptoError::InvalidKey)?;
    let enc = enc.to_bytes();
    let mut out = Vec::with_capacity(enc.len() + ct.len());
    out.extend_from_slice(&enc);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn hpke_open(recipient_private: &[u8; X25519_LEN], info: &[u8], sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if sealed.len() < X25519_LEN + TAG_LEN {
        return Err(CryptoError::TooShort);
    }
    let (enc, ct) = sealed.split_at(X25519_LEN);
    let sk = <HpkeKem as Kem>::PrivateKey::from_bytes(recipient_private).map_err(|_| CryptoError::InvalidKey)?;
    let enc = <HpkeKem as Kem>::EncappedKey::from_bytes(enc).map_err(|_| CryptoError::InvalidKey)?;
    hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, HpkeKem>(&OpModeR::Base, &sk, &enc, info, ct, b"")
        .map_err(|_| CryptoError::Decrypt)
}

// ---------------------------------------------------------------- 복구 키(4.6)

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 검사값: SHA-256(복구 키 16바이트)의 앞 2바이트.
pub fn recovery_check(key: &[u8; RECOVERY_KEY_LEN]) -> [u8; 2] {
    let digest = Sha256::digest(key);
    [digest[0], digest[1]]
}

/// 복구 키 ‖ 검사값(18바이트, 144비트)을 앞 비트부터 5비트씩 Crockford Base32로 쓴다. 대문자 29자.
pub fn encode_recovery_code(key: &[u8; RECOVERY_KEY_LEN]) -> String {
    let mut bytes = [0u8; RECOVERY_KEY_LEN + 2];
    bytes[..RECOVERY_KEY_LEN].copy_from_slice(key);
    bytes[RECOVERY_KEY_LEN..].copy_from_slice(&recovery_check(key));
    let mut out = String::with_capacity(RECOVERY_CODE_LEN);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for b in bytes {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(CROCKFORD[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(CROCKFORD[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// 보여 줄 때는 5자씩 하이픈으로 끊는다(마지막 묶음은 4자).
pub fn display_recovery_code(code: &str) -> String {
    code.as_bytes()
        .chunks(5)
        .map(|c| std::str::from_utf8(c).expect("ASCII"))
        .collect::<Vec<_>>()
        .join("-")
}

/// 입력을 읽는다. 공백·하이픈은 건너뛰고, 대소문자와 O→0, I·L→1을 같게 본다.
pub fn parse_recovery_code(input: &str) -> Result<[u8; RECOVERY_KEY_LEN], RecoveryCodeError> {
    let mut values = Vec::with_capacity(RECOVERY_CODE_LEN);
    for ch in input.chars() {
        if ch == '-' || ch.is_whitespace() {
            continue;
        }
        let c = match ch.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let v = CROCKFORD
            .iter()
            .position(|&a| a as char == c)
            .ok_or(RecoveryCodeError::InvalidChar)?;
        values.push(v as u32);
    }
    if values.len() != RECOVERY_CODE_LEN {
        return Err(RecoveryCodeError::Length);
    }
    let mut bytes = [0u8; RECOVERY_KEY_LEN + 2];
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut n = 0;
    for v in values {
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes[n] = (acc >> bits) as u8;
            n += 1;
            acc &= (1 << bits) - 1;
        }
    }
    // 145비트를 읽었으니 1비트가 남는다.
    if bits != 1 || n != bytes.len() {
        return Err(RecoveryCodeError::Length);
    }
    if acc != 0 {
        return Err(RecoveryCodeError::NonCanonical);
    }
    let key: [u8; RECOVERY_KEY_LEN] = bytes[..RECOVERY_KEY_LEN].try_into().expect("16");
    if recovery_check(&key) != bytes[RECOVERY_KEY_LEN..] {
        return Err(RecoveryCodeError::Checksum);
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_derivation_vector() {
        let secret = std::array::from_fn(|i| i as u8);
        let auth = replace_auth(&secret);
        assert_eq!(hex_lower(&auth), "1088d9510c698ae7a9c64e7c35e113e87478d9ed7cce534aee1f4efd4c05312d");
        assert_eq!(hex_lower(&auth_verifier(&auth)), "0e0e5a6138ccc55dccb22d2ba4a4a360c0ed2b587faca29a705790a18f1c0c4b");
    }

    #[test]
    fn recovery_code_roundtrip_random() {
        for _ in 0..200 {
            let key = random_bytes::<16>().unwrap();
            let code = encode_recovery_code(&key);
            assert_eq!(code.len(), RECOVERY_CODE_LEN);
            assert_eq!(parse_recovery_code(&code).unwrap(), key);
            assert_eq!(parse_recovery_code(&display_recovery_code(&code).to_lowercase()).unwrap(), key);
        }
    }

    #[test]
    fn record_roundtrip_and_aad_binding() {
        let ek = random_bytes::<32>().unwrap();
        let ct = seal_record(&ek, "acc", "bookmark", "bm.1", 3, b"{}").unwrap();
        assert_eq!(ct.len(), NONCE_LEN + 64 + TAG_LEN);
        assert!(open_record(&ek, "acc", "bookmark", "bm.1", 3, &ct).is_ok());
        assert_eq!(open_record(&ek, "acc", "bookmark", "bm.1", 4, &ct), Err(CryptoError::Decrypt));
    }

    #[test]
    fn hpke_roundtrip() {
        let (sk, pk) = generate_x25519_keypair().unwrap();
        let info = wrap_info_device("a", "d");
        let sealed = hpke_seal(&pk, info.as_bytes(), b"keyring").unwrap();
        assert_eq!(hpke_open(&sk, info.as_bytes(), &sealed).unwrap(), b"keyring");
        assert!(hpke_open(&sk, wrap_info_recovery("a").as_bytes(), &sealed).is_err());
    }
}
