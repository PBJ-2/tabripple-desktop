//! 동기화 2판의 전송 형식(설계 5.2~5.5, 5.10). 서버(`sync-server/`)와 데스크톱이 함께 쓴다.
//!
//! JSON 필드 이름은 camelCase다. 바이트 값(`ct`, 키링 사본, 페어링 블롭)은 덧붙임 없는 base64url 문자열이다.
//! 시각은 유닉스 밀리초 정수다.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: &str = "2";
/// 요청마다 보내는 프로토콜 판 헤더(5.2).
pub const HEADER_SYNC: &str = "tabripple-sync";
/// `<플랫폼>/<버전>`
pub const HEADER_CLIENT: &str = "tabripple-client";

/// 상한 값(5.4, 5.10).
pub mod limits {
    pub const MAX_WRITES_PER_REQUEST: usize = 500;
    pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
    /// envelope 하나의 `ct` 바이트 상한. `session`은 더 크다.
    pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;
    pub const MAX_SESSION_ENVELOPE_BYTES: usize = 256 * 1024;
    pub const MAX_ACCOUNT_RECORDS: i64 = 250_000;
    pub const MAX_ACCOUNT_BYTES: i64 = 256 * 1024 * 1024;
    pub const MAX_DEVICES: i64 = 20;
    pub const MAX_FETCH_LIMIT: u32 = 500;
    /// Raw ciphertext per changes page, before base64 and envelope metadata.
    pub const MAX_FETCH_PAYLOAD_BYTES: i64 = 4 * 1024 * 1024;
    pub const PAIRINGS_PER_HOUR: i64 = 10;
    pub const RECOVERY_FETCHES_PER_HOUR: i64 = 5;
    pub const MAX_TYPE_LEN: usize = 32;
    pub const MAX_ID_LEN: usize = 128;
    /// 키링 사본과 페어링 블롭 하나의 상한. 기기 20대와 에포크 수백 개를 담고도 남는다.
    pub const MAX_KEY_BLOB_BYTES: usize = 1024 * 1024;
    /// 페어링이 열려 있는 시간(4.5).
    pub const PAIRING_TTL_SECS: i64 = 600;
    /// 액세스 토큰 수명(3.3).
    pub const ACCESS_TOKEN_SECS: i64 = 900;
}

/// 오류 응답 본문 `{"error": "<코드>", ...}`의 코드.
pub mod error_code {
    pub const BAD_REQUEST: &str = "badRequest";
    pub const UNAUTHORIZED: &str = "unauthorized";
    pub const FORBIDDEN: &str = "forbidden";
    pub const NOT_FOUND: &str = "notFound";
    pub const CONFLICT: &str = "conflict";
    pub const TOO_MANY_DEVICES: &str = "tooManyDevices";
    pub const KEYRING_VERSION: &str = "keyringVersion";
    pub const KEYRING_COVERAGE: &str = "keyringCoverage";
    /// 서버가 받는 현재 에포크로 다시 암호화해야 한다.
    pub const STALE_EPOCH: &str = "staleEpoch";
    pub const IDENTITY_IN_USE: &str = "identityInUse";
    /// 커서가 정리된 범위 안이다(5.8). 처음 동기화처럼 전체를 받는다.
    pub const RESYNC: &str = "resync";
    /// 기기가 아는 `storageGen`이 서버와 다르다(5.8).
    pub const STORAGE_GEN: &str = "storageGen";
    pub const EXPIRED: &str = "expired";
    pub const TOO_LARGE: &str = "tooLarge";
    pub const QUOTA: &str = "quota";
    pub const RATE_LIMITED: &str = "rateLimited";
    pub const UNAVAILABLE: &str = "unavailable";
    pub const UPGRADE_REQUIRED: &str = "upgradeRequired";
    pub const INTERNAL: &str = "internal";
}

// ---------------------------------------------------------------- 레코드(5.3~5.5)

/// 서버가 보는 레코드 형식(5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope {
    pub id: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub seq: i64,
    pub deleted: bool,
    pub epoch: u32,
    pub ct: String,
}

/// 조건부 쓰기 하나(5.4). `base`는 기기가 마지막으로 합친 서버 순번(없으면 0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Write {
    pub id: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub base: i64,
    pub deleted: bool,
    pub epoch: u32,
    pub ct: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteRequest {
    pub writes: Vec<Write>,
    /// 기기가 아는 `storageGen`. 주면 서버의 값과 다를 때 410 `storageGen`으로 거절한다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteResult {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    /// 충돌(`ok: false`) 때 서버의 지금 envelope. 정리돼 없어진 레코드면 비어 있다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<Envelope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteResponse {
    pub results: Vec<WriteResult>,
    pub head: i64,
    pub pending_reset: Option<PendingReset>,
}

/// Query parameters for `GET /v2/changes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesQuery {
    #[serde(default)]
    pub after: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub types: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// `full=1` bypasses the tombstone floor. Start at `after=0` and keep `full=1`,
    /// the same type filter and `gen` while following `next` until `more=false`.
    /// Use only when rebuilding from scratch, never to advance a delta cursor after 410.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<u8>,
    /// Expected storage generation. Use the first page's `storageGen` for continuations.
    #[serde(rename = "gen", skip_serializing_if = "Option::is_none")]
    pub storage_gen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesResponse {
    pub changes: Vec<Envelope>,
    pub next: i64,
    pub more: bool,
    pub floor: i64,
    pub storage_gen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gen_reason: Option<String>,
    pub pending_reset: Option<PendingReset>,
    /// Active devices may fulfill these requests after verifying their MACs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejoin_requests: Vec<PendingRejoinRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_replacements: Vec<DeviceReplacement>,
}

// ---------------------------------------------------------------- 키링(4.3~4.7)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeysResponse {
    /// 키링 판. 0이면 키링이 아직 없다(첫 기기, 4.5).
    pub version: i32,
    /// 서버가 보관한 현재 에포크. 키링이 없으면 0이다.
    pub current_epoch: i32,
    /// 이 기기 앞으로 봉한 사본.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<String>,
    pub storage_gen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gen_reason: Option<String>,
    pub rotation_pending: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejoin_requests: Vec<PendingRejoinRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_replacements: Vec<DeviceReplacement>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wrap {
    /// 기기 id 또는 `recovery`.
    pub holder: String,
    pub blob: String,
}

pub const RECOVERY_HOLDER: &str = "recovery";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutKeysRequest {
    /// 기기가 아는 지금 판. 서버의 판과 다르면 409.
    pub expect: i32,
    /// 새 판. `expect + 1`이어야 한다.
    pub version: i32,
    /// 모든 사본. 활성 기기 전부와 `recovery`를 덮어야 한다.
    pub wraps: Vec<Wrap>,
    /// SHA-256 of the derived recovery proof, unpadded base64url.
    pub recovery_verifier: String,
    /// SHA-256 of the current epoch's rejoin proof, unpadded base64url.
    pub rejoin_verifier: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejoinRequest {
    /// Only used after server restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejoin_auth: Option<String>,
    /// The old device ID for token-loss replacement; omit for server restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// Proof derived from the target device's private replacement secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_auth: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejoinJoinRequest {
    pub device_id: String,
    pub public_key: String,
    pub mac: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRejoinRequest {
    #[serde(flatten)]
    pub request: RejoinJoinRequest,
    pub epoch: i32,
    pub expires_at: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryRequest {
    pub recovery_auth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryResponse {
    pub version: i32,
    pub blob: String,
}

// ---------------------------------------------------------------- 페어링(4.5)

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePairingRequest {
    /// 방향 1(기존 기기가 먼저 올림)에서만 준다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    /// SHA-256 of the derived pairing proof. Only an active device can set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_verifier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCreated {
    pub id: String,
    pub expires_at: i64,
}

/// The pending QR creator's registered platform, visible before approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingInfo {
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutPairingRequest {
    pub blob: String,
    pub pair_verifier: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimPairingRequest {
    pub pair_auth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingResponse {
    /// 블롭이 아직 없으면 거짓이다(방향 2에서 기존 기기가 올리기 전).
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    pub expires_at: i64,
}

// ---------------------------------------------------------------- 로그인과 기기(3.2~3.4)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeLoginRequest {
    /// `apple` | `google`
    pub provider: String,
    pub id_token: String,
    pub nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_code: Option<String>,
}

/// 로그인 결과. `loginToken`은 기기가 없는 액세스 토큰이라 `POST /devices`에만 쓸 수 있다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub account_id: String,
    pub login_token: String,
    pub expires_in: i64,
    pub new_account: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterDeviceRequest {
    pub platform: String,
    pub app_version: String,
    /// SHA-256 of this device's replacement proof; usable only after activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_verifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRegistered {
    pub device_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchDeviceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    /// `pending` | `active` | `revoked` | `replaced`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_at: Option<i64>,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    /// 요청한 기기 자신이면 참.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesResponse {
    pub devices: Vec<DeviceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkRequest {
    pub provider: String,
    pub id_token: String,
    pub nonce: String,
    /// Required when linking Apple; the server exchanges it for a revocable credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_code: Option<String>,
    pub reauth: FreshAuth,
}

/// Single-use proof from an identity already on the account, based on a provider ID
/// token issued within five minutes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum FreshAuth {
    Native { provider: String, id_token: String, nonce: String },
    Web(WebReauthProof),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReauthProof {
    pub web_proof: String,
}

impl std::fmt::Debug for FreshAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FreshAuth([redacted])")
    }
}

/// Exchange a web reauth code with the PKCE verifier, not a regular login code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebReauthFinishRequest {
    pub reauth_code: String,
    pub verifier: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebReauthFinishResponse {
    pub reauth: WebReauthProof,
}

/// `POST /v2/reset` accepts a login or device token with fresh provider proof.
/// An active device can reset immediately; other callers may schedule a reset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetRequest {
    pub reauth: FreshAuth,
}

/// Pending reset deadline (if any), alongside the current storage generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetStatus {
    pub execute_at: Option<i64>,
    pub storage_gen: String,
    pub gen_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingReset {
    pub execute_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceReplacement {
    pub replaces: String,
    pub device_id: String,
    pub replaced_at: i64,
}

// ---------------------------------------------------------------- WebSocket(5.5)

/// 서버가 WebSocket으로 보내는 신호. 동기화 레코드 본문은 보내지 않는다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMessage {
    /// Current reset state on connect. Only active devices receive a pending deadline.
    Hello { #[serde(rename = "pendingReset")] pending_reset: Option<PendingReset> },
    /// 레코드가 바뀌었다. `GET /changes`로 받는다. `LISTEN`을 다시 붙인 뒤의 신호는 `types`가 비어 있다.
    Changed { head: i64, types: Vec<String> },
    /// 키링 새 판.
    Keys { version: i32 },
    /// 이 기기가 해지됐다. 서버가 곧 연결을 닫는다.
    Revoked,
    /// The old ID's credentials are invalid; the new device can publish its keyring.
    DeviceReplaced { #[serde(flatten)] replacement: DeviceReplacement },
    /// 페어링에 블롭이 올라왔다(방향 2의 새 기기가 받는다).
    Pairing { id: String },
    /// Five proof failures invalidated this slot. Sent only to its creator.
    PairingExpired { id: String },
    /// 복구 키 증명 시도(4.6). 횟수 상한을 넘긴 요청은 제외한다.
    RecoveryAttempt,
    /// 복구 키 증명이 통과해 복구용 사본을 돌려줬다(4.6).
    Recovery,
    /// A device attempted to rejoin after a server restore.
    RejoinAttempt,
    /// A device proved possession of the restored epoch key.
    Rejoin,
    /// An active device can verify and fulfill this pending request.
    RejoinRequest { request: PendingRejoinRequest },
    /// A reset has been scheduled. Active devices can cancel it until it runs.
    ResetPending { #[serde(rename = "executeAt")] execute_at: i64 },
    /// The desktop listener also emits this when polling confirms cancellation.
    ResetCleared,
}

/// 같은 기기의 새 연결이 옛 연결을 대신할 때 옛 연결을 닫는 코드.
pub const WS_CLOSE_REPLACED: u16 = 4000;
/// 해지된 기기의 연결을 닫는 코드.
pub const WS_CLOSE_REVOKED: u16 = 4001;
/// 서비스 재시작(2.8).
pub const WS_CLOSE_RESTART: u16 = 1012;
/// The notification queue filled; reconnect and fetch from the last cursor.
pub const WS_CLOSE_SLOW_CONSUMER: u16 = 1013;

// ---------------------------------------------------------------- 종류·id 형식(5.3)

/// 레코드 종류: 영문자로 시작하는 영문자·숫자 32자 이하.
///
/// 설계 5.3은 "영문 소문자·숫자"라고 적지만 정해진 종류 `historyClear`·`siteList`에 대문자가 있어 대문자도 받는다.
pub fn valid_record_type(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty() && b.len() <= limits::MAX_TYPE_LEN && b[0].is_ascii_alphabetic() && b.iter().all(u8::is_ascii_alphanumeric)
}

/// 레코드 id: 1~128바이트의 보이는 ASCII(공백 제외), AAD 구분자 `|`는 쓰지 않는다(4.2).
/// 아는 종류는 5.3 표의 접두사와 형식을 지켜야 한다. `se.` 접두사는 `session`만 쓴다.
pub fn valid_record_id(record_type: &str, id: &str) -> bool {
    let b = id.as_bytes();
    if b.is_empty() || b.len() > limits::MAX_ID_LEN || !b.iter().all(|&c| (0x21..=0x7e).contains(&c) && c != b'|') {
        return false;
    }
    if id.starts_with(SESSION_RECORD_PREFIX) && record_type != "session" {
        return false;
    }
    let rest = |prefix: &str| id.strip_prefix(prefix).filter(|r| !r.is_empty());
    let hex32 = |r: &str| r.len() == 32 && r.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    match record_type {
        "bookmark" => rest("bm.").is_some(),
        "history" => rest("hi.").is_some_and(hex32),
        "historyClear" => rest("hc.").is_some(),
        "session" => rest(SESSION_RECORD_PREFIX).is_some(),
        "password" => rest("pw.").is_some(),
        "address" => rest("ad.").is_some(),
        "setting" => rest("st.").is_some(),
        "siteList" => rest("sl.").is_some_and(hex32),
        "archive" => rest("ar.").is_some(),
        _ => true,
    }
}

/// envelope 하나의 `ct` 바이트 상한(5.10).
pub fn max_envelope_bytes(record_type: &str) -> usize {
    if record_type == "session" { limits::MAX_SESSION_ENVELOPE_BYTES } else { limits::MAX_ENVELOPE_BYTES }
}

pub const SESSION_RECORD_PREFIX: &str = "se.";

/// `session` 레코드 id(5.3): `se.<기기 id>`.
pub fn session_record_id(device_id: &str) -> String {
    format!("{SESSION_RECORD_PREFIX}{device_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_types() {
        for t in ["bookmark", "historyClear", "siteList", "x1", "a"] {
            assert!(valid_record_type(t), "{t}");
        }
        for t in ["", "1abc", "has-dash", "has space", "émoji", &"a".repeat(33)] {
            assert!(!valid_record_type(t), "{t}");
        }
    }

    #[test]
    fn record_ids() {
        assert!(valid_record_id("bookmark", "bm.6f1c0e9a-0000-4000-8000-000000000000"));
        assert!(!valid_record_id("bookmark", "pw.6f1c"));
        assert!(!valid_record_id("bookmark", "bm."));
        assert!(valid_record_id("history", &format!("hi.{}", "0a".repeat(16))));
        assert!(!valid_record_id("history", &format!("hi.{}", "0A".repeat(16))));
        assert!(!valid_record_id("history", "hi.abc"));
        assert!(valid_record_id("setting", "st.search.engine"));
        assert!(!valid_record_id("setting", "st.a|b"));
        assert!(!valid_record_id("future", "has space"));
        assert!(valid_record_id("future", "anything.goes"));
        assert!(!valid_record_id("future", "se.device"));
        assert!(valid_record_id("session", "se.device"));
        assert!(!valid_record_id("future", &"x".repeat(129)));
    }

    #[test]
    fn server_message_json() {
        let m = ServerMessage::Changed { head: 1501, types: vec!["bookmark".into()] };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"changed","head":1501,"types":["bookmark"]}"#);
        assert_eq!(serde_json::to_string(&ServerMessage::Revoked).unwrap(), r#"{"t":"revoked"}"#);
        let w: WriteRequest = serde_json::from_str(
            r#"{"writes":[{"id":"bm.1","type":"bookmark","base":0,"deleted":false,"epoch":3,"ct":"AA"}]}"#,
        )
        .unwrap();
        assert_eq!(w.writes[0].record_type, "bookmark");
        assert_eq!(w.storage_gen, None);
    }
}
