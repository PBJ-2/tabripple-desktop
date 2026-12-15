//! 페이지가 보낸 쓰기 요청(`fetch`·XHR의 POST·PUT·PATCH·DELETE) 가운데 같은 출처로 간 것의 본문과 응답 상태.
//! 같은 주소에서 하는 AJAX 저장이 입력 중인 칸을 저장했는지 믿을 만하게 가리는 데만 쓴다(`js::GUARD`의 `saves`).
//!
//! 본문은 메모리에만 두고, 탭마다 몇 건만 쥐며, 문서가 바뀌면 버린다. 디스크에 쓰지도, 기록(trace)에 남기지도 않는다.
//! 본문이 `MAX_BODY`를 넘거나 읽을 수 없으면 건을 만들지 않는다(근거가 없으니 입력 중 표시를 풀지 못한다).
//! 다른 출처로 간 요청은 그 폼의 저장일 수 없으므로 쥐지 않는다.
use crate::controller::Inner;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::VecDeque;

/// 요청 본문을 받을 한도(바이트): `Network.enable`의 `maxPostDataSize`와 같다.
pub const MAX_BODY: usize = 64 * 1024;
/// 탭마다 쥐는 건수.
const KEEP: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    pub request: String,
    pub frame: String,
    /// 요청이 나간 시각(ms, 벽시계).
    pub at: u64,
    /// 요청이 간 출처(`https://a.test`). 문서의 출처와 같아야 한다.
    pub origin: String,
    pub content_type: String,
    pub body: String,
    /// 응답 상태. 응답이 아직 안 왔으면 None.
    pub status: Option<u16>,
}

/// 탭 하나의 건들.
#[derive(Debug, Default)]
pub struct Writes {
    list: VecDeque<Write>,
}

impl Writes {
    /// `Network.requestWillBeSent`. 리다이렉트로 같은 요청이 다시 오면 새 내용으로 바꾼다(본문이 없어졌으면 건이 없어진다).
    pub fn sent(&mut self, w: Option<Write>, request: &str) {
        self.list.retain(|x| x.request != request);
        if let Some(w) = w {
            self.list.push_back(w);
            while self.list.len() > KEEP {
                self.list.pop_front();
            }
        }
    }

    /// `Network.responseReceived`.
    pub fn response(&mut self, request: &str, status: u16) {
        if let Some(w) = self.list.iter_mut().find(|x| x.request == request) {
            w.status = Some(status);
        }
    }

    /// 요청이 실패했거나 취소됐다.
    pub fn failed(&mut self, request: &str) {
        self.list.retain(|x| x.request != request);
    }

    /// 프레임이 새 문서로 갔다: 앞 문서의 요청은 지금 문서의 칸과 무관하다.
    pub fn forget_frame(&mut self, frame: &str) {
        self.list.retain(|x| x.frame != frame);
    }

    /// `GUARD`에 넘길 형태로: 2xx 응답을 받은 건만.
    pub fn saves(&self) -> Vec<Value> {
        self.list
            .iter()
            .filter(|w| w.status.is_some_and(|s| (200..300).contains(&s)))
            .map(|w| json!({ "frame": w.frame, "at": w.at, "origin": w.origin, "ct": w.content_type, "body": w.body }))
            .collect()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.list.len()
    }
}

fn is_write(method: &str) -> bool {
    ["POST", "PUT", "PATCH", "DELETE"].iter().any(|m| method.eq_ignore_ascii_case(m))
}

fn origin_of(u: &str) -> Option<String> {
    let u = url::Url::parse(u).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.origin().ascii_serialization())
}

/// 요청 본문 글. `postData`가 있으면 그것, 없으면 `postDataEntries`의 바이트를 이어 붙인다(바이너리 조각은 깨진 글자로 읽는다).
fn body_of(request: &Value) -> Option<String> {
    if let Some(s) = request.get("postData").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    let entries = request.get("postDataEntries")?.as_array()?;
    let mut out = Vec::new();
    for e in entries {
        if let Some(b) = e.get("bytes").and_then(Value::as_str) {
            out.extend(base64::engine::general_purpose::STANDARD.decode(b).ok()?);
        }
    }
    (!out.is_empty()).then(|| String::from_utf8_lossy(&out).into_owned())
}

fn header<'a>(request: &'a Value, name: &str) -> &'a str {
    request.get("headers").and_then(Value::as_object).and_then(|h| h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name))).and_then(|(_, v)| v.as_str()).unwrap_or("")
}

/// 글을 실어 보내지만 저장하지 않는 요청의 이름에 드는 낱말: 미리 보기·변환(마크다운 미리 보기), 검사(맞춤법·검증), 제안(자동 완성), 찾기.
/// 이런 요청은 입력 중인 칸의 값을 그대로 싣고 2xx로 끝나므로, 저장으로 믿으면 저장하지 않은 글이 든 탭을 얼려 그 글을 잃는다.
/// 긴 낱말은 이름 조각 안에 들어 있기만 해도(`previewMarkdown`, `wikixhtmlconverter`), 짧고 흔한 낱말은 조각 하나가 그 낱말일 때만 본다.
const NOT_SAVE_STEMS: [&str; 12] = ["preview", "render", "markdown", "validat", "lint", "spell", "grammar", "suggest", "autocomplete", "typeahead", "convert", "translat"];
const NOT_SAVE_WORDS: [&str; 10] = ["check", "search", "lookup", "format", "parse", "count", "complete", "completion", "completions", "verify"];

/// 이름(주소의 경로 조각·질의 이름, GraphQL 작업 이름)을 낱말 조각으로 나눈다: 글자·숫자가 아닌 것과 낙타 표기의 대문자 앞에서 끊고 소문자로.
fn name_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 이름이 저장이 아닌 일(미리 보기·검사·제안·찾기)을 가리키는가.
fn names_a_non_save(name: &str) -> bool {
    name_words(name).iter().any(|w| NOT_SAVE_WORDS.contains(&w.as_str()) || NOT_SAVE_STEMS.iter().any(|s| w.contains(s)))
}

/// 이름이 쓰기를 분명히 가리킨다고 볼 낱말(GraphQL 질의 글 없이 이름만 보내는 저장된 질의를 저장으로 볼 때).
const WRITE_WORDS: [&str; 20] =
    ["save", "update", "create", "upsert", "submit", "publish", "edit", "insert", "add", "set", "put", "patch", "write", "store", "commit", "modify", "change", "append", "replace", "rename"];

/// GraphQL 질의 글의 첫 낱말(주석 `#`과 공백을 건너뛴다): `query`·`mutation`·`subscription`·`fragment`, 이름 없는 질의면 `{`. 그 밖이면 GraphQL 글이 아니다(None).
fn graphql_head(q: &str) -> Option<&'static str> {
    let first = q.lines().map(|l| l.split('#').next().unwrap_or("").trim()).find(|l| !l.is_empty())?;
    if first.starts_with('{') {
        return Some("{");
    }
    let word: String = first.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    ["query", "mutation", "subscription", "fragment"].into_iter().find(|k| *k == word)
}

/// 본문의 한 항목이 GraphQL 작업처럼 보이는가: 작업 이름이 있거나 질의 글이 GraphQL 글이다(Redash처럼 SQL을 `query`에 싣는 요청은 아니다).
fn looks_like_op(v: &Value) -> bool {
    v.get("operationName").and_then(Value::as_str).is_some() || v.get("query").and_then(Value::as_str).and_then(graphql_head).is_some()
}

/// GraphQL 작업 하나가 저장인가: 질의 글이 있으면 변경(`mutation`)이고, 질의 글 없이 이름만 보내면(저장된 질의) 이름이 쓰기를 분명히 가리킨다.
fn op_saves(op: &Value) -> bool {
    match op.get("query").and_then(Value::as_str) {
        Some(q) => graphql_head(q) == Some("mutation"),
        None => op.get("operationName").and_then(Value::as_str).is_some_and(|n| name_words(n).iter().any(|w| WRITE_WORDS.contains(&w.as_str()))),
    }
}

/// 이 쓰기 요청이 입력 중인 칸의 저장 근거가 될 수 있는가. 주소의 경로와 질의 이름이 저장이 아닌 일(미리 보기·검사·제안·찾기)을 가리키면 아니다.
/// GraphQL 요청(주소에 `graphql`이 있거나 본문이 GraphQL 작업처럼 보인다)은 더 엄하게 본다: 작업 가운데 하나라도 이름이 저장이 아닌 일을 가리키면 아니고,
/// 저장인 작업(`op_saves`)이 하나는 있어야 한다. 묶음 안의 변경이 실패해도(200에 GraphQL 오류) 알 수 없으므로 의심스러우면 근거로 보지 않는다.
/// 질의 값과 본문의 다른 값은 이름으로 보지 않는다: 사용자가 쓴 글이 들어 있다. 틀리게 저장으로 보지 않으면 입력 중 표시가 남아 탭을 얼리지 않을 뿐이다(글을 잃지 않는다).
fn save_evidence(url: &str, content_type: &str, body: &str) -> bool {
    let path = url::Url::parse(url).ok();
    if let Some(u) = &path {
        if names_a_non_save(u.path()) || u.query_pairs().any(|(k, _)| names_a_non_save(&k)) {
            return false;
        }
    }
    let graphql_path = path.as_ref().is_some_and(|u| u.path().to_ascii_lowercase().contains("graphql"));
    let parsed = content_type.to_ascii_lowercase().contains("json").then(|| serde_json::from_str::<Value>(body).ok()).flatten();
    let ops: Vec<&Value> = match &parsed {
        Some(Value::Array(a)) if a.iter().any(looks_like_op) || (graphql_path && !a.is_empty()) => a.iter().collect(),
        Some(v @ Value::Object(_)) if looks_like_op(v) || graphql_path => vec![v],
        // GraphQL이 아닌 JSON(또는 다른 본문)은 주소만 본다. 주소에 graphql이 있는데 본문을 읽지 못하면 무엇을 보냈는지 모른다
        _ => return !graphql_path,
    };
    let named_non_save = ops.iter().any(|op| op.get("operationName").and_then(Value::as_str).is_some_and(names_a_non_save));
    !named_non_save && ops.iter().any(|op| op_saves(op))
}

/// 로그인·인증·결제를 가리키는 주소 낱말(경로 조각·질의 이름). 이런 곳으로 가는 본문은 비밀번호·인증 코드·카드 번호일 수 있어 메모리에도 쥐지 않는다.
/// 낱말 조각 하나가 그대로 이 낱말이거나, 이웃한 두 조각을 이은 것이 이 낱말일 때만 본다(`sign-in`·`signIn` → `signin`, `credit_card` → `creditcard`).
/// `session`·`reset`·`card`처럼 보통 저장에도 흔한 낱말은 넣지 않는다(초안 세션, 필터 초기화, 칸반 카드).
const SENSITIVE_PATH_WORDS: [&str; 37] = [
    "login", "logon", "signin", "auth", "oauth", "oidc", "sso", "saml", "password", "passwd", "passcode", "passkey", "webauthn", "fido", "otp", "totp", "mfa", "2fa",
    "unlock", "recover", "recovery", "iforgot", "challenge", "token", "checkout", "payment", "billing", "srp", "appleauth", "credential", "credentials", "creditcard",
    "cardnumber", "cvv", "cvc", "payments", "passwords",
];

/// 낱말 조각들과 이웃한 두 조각을 이은 것.
fn words_and_pairs(name: &str) -> Vec<String> {
    let w = name_words(name);
    let pairs = w.windows(2).map(|p| format!("{}{}", p[0], p[1]));
    w.iter().cloned().chain(pairs).collect()
}

/// 주소가 로그인·인증·결제 쪽을 가리키는가: 경로 조각이나 질의 이름에 그런 낱말이 있다. 질의 값은 보지 않는다(사용자가 쓴 글일 수 있다).
/// 질의 이름 `token`은 빼고 본다: 보통 저장 요청도 CSRF 토큰(`?atl_token=`)을 질의에 싣고, 그 본문은 사용자가 쓴 글이지 자격 증명이 아니다.
fn names_a_sensitive_endpoint(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    // 판 번호가 붙은 낱말(`oauth2`, `login2`)도 같은 낱말로 본다
    let hit = |name: &str, skip_token: bool| {
        words_and_pairs(name).iter().any(|w| {
            let bare = w.trim_end_matches(|c: char| c.is_ascii_digit());
            let named = |x: &str| SENSITIVE_PATH_WORDS.contains(&x) && !(skip_token && x == "token");
            named(w) || named(bare) || has_password_stem(w)
        })
    };
    hit(u.path(), false) || u.query_pairs().any(|(k, _)| hit(&k, true))
}

/// 본문 항목 이름 가운데 자격 증명·결제 정보를 가리키는 낱말(낱말 조각 하나 또는 이웃한 두 조각을 이은 것).
const SENSITIVE_KEY_WORDS: [&str; 26] = [
    "password", "passwd", "passcode", "pwd", "secret", "clientsecret", "totp", "otp", "mfa", "cvv", "cvc", "csc", "cardnumber", "creditcard", "passkey", "credential",
    "credentials", "privatekey", "accesstoken", "refreshtoken", "idtoken", "authcode", "securitycode", "newpassword", "currentpassword", "oldpassword",
];
/// 이름 전체가 이것일 때만 보는 짧은 이름: 다른 뜻으로도 흔해서(고정 표시 `pin`, 지도 이동 `pan`) 값이 숫자일 때만 비밀로 본다.
const SENSITIVE_DIGIT_KEYS: [&str; 2] = ["pin", "pan"];
/// JSON 본문을 들여다보는 깊이.
const SENSITIVE_DEPTH: usize = 6;

/// 항목 이름과 값이 자격 증명·결제 정보처럼 보이는가. 값이 비었거나(바꾸지 않은 비밀번호 칸) 참·거짓·null이면(`mfa_enabled: true`) 비밀이 실려 있지 않다.
fn sensitive_field(key: &str, value: &Value) -> bool {
    let carries = match value {
        Value::String(s) => !s.is_empty(),
        Value::Number(_) | Value::Array(_) | Value::Object(_) => true,
        Value::Bool(_) | Value::Null => false,
    };
    if !carries {
        return false;
    }
    let flat: String = key.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    if SENSITIVE_DIGIT_KEYS.contains(&flat.as_str()) {
        return match value {
            Value::Number(_) => true,
            Value::String(s) => s.chars().filter(|c| !matches!(c, ' ' | '-')).all(|c| c.is_ascii_digit()),
            _ => false,
        };
    }
    SENSITIVE_KEY_WORDS.contains(&flat.as_str()) || has_password_stem(&flat) || words_and_pairs(key).iter().any(|w| SENSITIVE_KEY_WORDS.contains(&w.as_str()))
}

/// 낱말로 끊기지 않게 붙여 쓴 이름(`confirmpassword`, `userpasswd`)도 잡는 비밀번호 줄기. 다른 뜻으로 쓰일 일이 거의 없는 긴 줄기만 둔다.
fn has_password_stem(flat: &str) -> bool {
    ["password", "passwd", "passcode", "passphrase"].iter().any(|s| flat.contains(s))
}

fn json_has_sensitive_key(v: &Value, depth: usize) -> bool {
    if depth > SENSITIVE_DEPTH {
        return false;
    }
    match v {
        Value::Object(m) => m.iter().any(|(k, x)| sensitive_field(k, x) || json_has_sensitive_key(x, depth + 1)),
        Value::Array(a) => a.iter().any(|x| json_has_sensitive_key(x, depth + 1)),
        _ => false,
    }
}

/// 본문에 자격 증명·결제 정보 항목(비밀번호, 인증 코드, 카드 번호 …)이 실려 있는가. JSON(객체·객체의 배열, 안쪽까지)과 폼 인코딩 본문의 항목 이름을 본다.
/// 사용자가 쓴 값은 이름으로 보지 않는다.
fn body_looks_sensitive(content_type: &str, body: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    let t = body.trim_start();
    if ct.contains("json") || t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(body) {
            return json_has_sensitive_key(&v, 0);
        }
    }
    if ct.contains("x-www-form-urlencoded") {
        return url::form_urlencoded::parse(body.as_bytes()).any(|(k, v)| sensitive_field(&k, &Value::String(v.into_owned())));
    }
    false
}

/// `requestWillBeSent` 이벤트에서 건을 만든다. 쓰기 요청이 아니거나, `fetch`·XHR이 아니거나, 다른 출처로 갔거나, 본문이 없거나 한도를 넘거나,
/// 이름으로 보아 저장이 아니면(미리 보기·검사·제안·찾기, `save_evidence`) None.
/// 로그인·인증·결제 주소로 갔거나 본문에 자격 증명·결제 항목이 있어도 None: 그런 본문은 메모리에도 쥐지 않는다(입력 중 표시가 남아 탭을 얼리지 않을 뿐이다).
pub fn from_event(p: &Value) -> Option<Write> {
    if !matches!(p.get("type").and_then(Value::as_str)?, "XHR" | "Fetch") {
        return None;
    }
    let request = p.get("request")?;
    if !is_write(request.get("method").and_then(Value::as_str)?) {
        return None;
    }
    let url = request.get("url").and_then(Value::as_str)?;
    let origin = origin_of(url)?;
    // 문서와 같은 출처로 간 요청만(다른 사이트로 간 분석 요청은 이 폼의 저장이 아니다)
    if origin_of(p.get("documentURL").and_then(Value::as_str)?)? != origin {
        return None;
    }
    let body = body_of(request)?;
    if body.len() > MAX_BODY {
        return None;
    }
    if names_a_sensitive_endpoint(url) || body_looks_sensitive(header(request, "content-type"), &body) {
        return None;
    }
    // 글을 그대로 싣고 200으로 끝나도 저장이 아닌 요청(마크다운 미리 보기, 검증, 자동 완성 …)은 근거가 되지 않는다. GraphQL은 저장인 작업이 있어야 한다
    if !save_evidence(url, header(request, "content-type"), &body) {
        return None;
    }
    let at = p.get("wallTime").and_then(Value::as_f64).map(|s| (s * 1000.0) as u64).unwrap_or_else(crate::util::now_ms);
    Some(Write {
        request: p.get("requestId")?.as_str()?.to_string(),
        frame: p.get("frameId")?.as_str()?.to_string(),
        at,
        origin,
        content_type: header(request, "content-type").to_string(),
        body,
        status: None,
    })
}

/// 탭의 지금 주 프레임 문서가 `no-store` 응답이었다(`doc::note_network`가 적은 것). 응답을 아직 못 봤거나 모르면 아니다.
fn current_doc_is_no_store(st: &crate::controller::State, tab: &str) -> bool {
    let Some(loader) = st.cur_loader.get(tab) else { return false };
    st.docs.get(tab).and_then(|d| d.iter().find(|(l, _)| l == loader)).is_some_and(|(_, i)| i.no_store == Some(true))
}

/// 이 쓰기 요청을 보낸 프레임의 문서가 `no-store` 응답이었는가. 프레임마다 그 프레임 문서의 응답이 가른다(`State::frame_no_store`):
/// 캐시되는 페이지 안의 no-store iframe은 쥐지 않고, no-store 페이지 안의 캐시되는 편집기 iframe의 저장은 쥔다.
/// 탭의 주 프레임은 로더 id로 찾은 지금 문서의 기록이 더 정확하다(뒤로-앞으로 캐시에서 돌아온 문서는 새 응답이 없다). 모르는 하위 프레임은 탭 세션이 보낸 것만 주 문서를 따르고,
/// 다른 프로세스 iframe 세션이 보낸 것은 주 문서와 무관하니 no-store가 아니다.
fn write_is_no_store(st: &crate::controller::State, tab: &str, session: &str, frame: Option<&str>) -> bool {
    let top = st.tab_of_session.contains_key(session);
    match frame {
        Some(f) if f != tab => match st.frame_no_store.get(&(tab.to_string(), f.to_string())) {
            Some(&no_store) => no_store,
            None => top && current_doc_is_no_store(st, tab),
        },
        _ => top && current_doc_is_no_store(st, tab),
    }
}

impl Inner {
    /// 탭 세션(또는 그 iframe 세션)의 `Network` 이벤트 하나를 쓰기 요청 표에 반영한다.
    pub(crate) fn note_write(&self, session: Option<&str>, method: &str, p: &Value) {
        let Some(request) = p.get("requestId").and_then(Value::as_str) else { return };
        let mut st = self.st.lock().unwrap();
        let Some((sess, tab)) = session.and_then(|s| Some((s, st.tab_of_session.get(s).or_else(|| st.child_sessions.get(s))?.clone()))) else { return };
        match method {
            "Network.requestWillBeSent" => {
                // `no-store` 문서(은행·결제·계정 화면이 흔히 그렇다)에서 나간 본문은 쥐지 않는다. 같은 요청 id의 앞선 건은 그래도 지운다(`sent(None)`)
                let w = if write_is_no_store(&st, &tab, sess, p.get("frameId").and_then(Value::as_str)) { None } else { from_event(p) };
                // 쥘 것도 지울 것도 없으면 표를 만들지 않는다(요청 대부분이 GET이다)
                if w.is_some() || st.writes.contains_key(&tab) {
                    st.writes.entry(tab).or_default().sent(w, request);
                }
            }
            "Network.responseReceived" => {
                let status = p.pointer("/response/status").and_then(Value::as_f64).unwrap_or(0.0) as u16;
                if let Some(t) = st.writes.get_mut(&tab) {
                    t.response(request, status);
                }
            }
            "Network.loadingFailed" => {
                if let Some(t) = st.writes.get_mut(&tab) {
                    t.failed(request);
                }
            }
            _ => {}
        }
    }

    /// 이 탭의 2xx 쓰기 요청들(`js::guard_expr`에 넘긴다).
    pub(crate) fn tab_saves(&self, id: &str) -> Vec<Value> {
        self.st.lock().unwrap().writes.get(id).map(Writes::saves).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, ty: &str, method: &str, url: &str, doc: &str, body: Option<&str>) -> Value {
        let mut request = json!({ "url": url, "method": method, "headers": { "Content-Type": "application/json" } });
        if let Some(b) = body {
            request["postData"] = json!(b);
        }
        json!({ "requestId": id, "frameId": "F", "type": ty, "documentURL": doc, "wallTime": 1700000000.5, "request": request })
    }

    #[test]
    fn only_same_origin_fetch_and_xhr_writes_with_a_readable_body_are_kept() {
        let ok = from_event(&event("1", "Fetch", "POST", "https://a.test/api/save", "https://a.test/settings", Some("{\"x\":1}"))).unwrap();
        assert_eq!((ok.frame.as_str(), ok.origin.as_str(), ok.at, ok.content_type.as_str()), ("F", "https://a.test", 1_700_000_000_500, "application/json"));
        assert!(from_event(&event("2", "Fetch", "GET", "https://a.test/api", "https://a.test/", Some("x"))).is_none(), "a read");
        assert!(from_event(&event("3", "Document", "POST", "https://a.test/", "https://a.test/", Some("x"))).is_none(), "a navigation");
        assert!(from_event(&event("4", "Fetch", "POST", "https://stats.test/p", "https://a.test/", Some("x"))).is_none(), "another origin");
        assert!(from_event(&event("5", "Fetch", "POST", "https://a.test:8443/p", "https://a.test/", Some("x"))).is_none(), "another port");
        assert!(from_event(&event("6", "Fetch", "POST", "https://a.test/p", "https://a.test/", None)).is_none(), "no body to read");
        let big = "x".repeat(MAX_BODY + 1);
        assert!(from_event(&event("7", "XHR", "PUT", "https://a.test/p", "https://a.test/", Some(&big))).is_none(), "too big to read");
        // 바이너리 조각으로 온 본문
        let mut e = event("8", "XHR", "POST", "https://a.test/p", "https://a.test/", None);
        e["request"]["postDataEntries"] = json!([{ "bytes": base64::engine::general_purpose::STANDARD.encode("name=abc") }]);
        assert_eq!(from_event(&e).unwrap().body, "name=abc");
    }

    /// 글을 그대로 싣고 2xx로 끝나도 이름으로 보아 저장이 아닌 요청(마크다운 미리 보기·검증·자동 완성·찾기)은 저장의 근거로 쥐지 않는다:
    /// 예전에는 이런 요청이 입력 중 표시를 풀어 저장하지 않은 글이 든 탭을 얼렸다. 이름은 경로·질의 이름·GraphQL 작업 이름만 보고, 사용자가 쓴 값은 보지 않는다.
    #[test]
    fn requests_named_as_previews_checks_or_suggestions_are_not_taken_for_saves() {
        let doc = "https://a.test/issues/1";
        for url in [
            "https://a.test/preview?markdown_unsupported=false",
            "https://a.test/group/project/preview_markdown",
            "https://a.test/api/v1/drafts/validate",
            "https://a.test/rest/api/1.0/render",
            "https://a.test/api/spellcheck",
            "https://a.test/check",
            "https://a.test/api/autocomplete/users",
            "https://a.test/post-result?preview",
            "https://a.test/rest/tinymce/1/wikixhtmlconverter",
        ] {
            assert!(from_event(&event("1", "Fetch", "POST", url, doc, Some("my unsaved draft"))).is_none(), "{url}");
        }
        let mut gql = event("2", "Fetch", "POST", "https://a.test/graphql", doc, Some("{\"operationName\":\"PreviewMarkdown\",\"variables\":{\"text\":\"my unsaved draft\"}}"));
        assert!(from_event(&gql).is_none(), "a GraphQL preview");
        gql["request"]["postData"] = json!("{\"operationName\":\"UpdateIssueBody\",\"variables\":{\"text\":\"preview check search\"}}");
        assert!(from_event(&gql).is_some(), "a GraphQL save, even when the typed text has words like preview");
        for url in ["https://a.test/api/save", "https://a.test/post-result", "https://a.test/issues/1/comments", "https://a.test/account/update?draft=preview", "https://a.test/api/documents/42"] {
            assert!(from_event(&event("3", "XHR", "PUT", url, doc, Some("x"))).is_some(), "{url}");
        }
        assert_eq!(name_words("/api/previewMarkdown_v2?x"), ["api", "preview", "markdown", "v2", "x"]);
    }

    /// GraphQL은 의심스러우면 근거로 보지 않는다: 묶음 안에 찾기·미리 보기 같은 작업이 하나라도 있으면 근거가 아니고(묶음 안의 변경이 200에 GraphQL 오류로
    /// 실패해도 알 수 없다), 저장인 작업이 있어야 한다. 질의 글이 있으면 변경이어야 하고, 질의 글 없이 이름만 보내는 저장된 질의는 이름이 쓰기를 분명히 가리켜야 한다
    /// (예전에는 이름만 보내는 읽기 질의도 근거가 됐다). SQL을 `query`에 싣는 GraphQL 아닌 요청(Redash)은 GraphQL로 보지 않는다.
    #[test]
    fn graphql_counts_as_a_save_only_when_it_clearly_is_one() {
        let doc = "https://a.test/issues/1";
        let post = |url: &str, body: Value| {
            let mut e = event("g", "Fetch", "POST", url, doc, Some(&body.to_string()));
            e["request"]["headers"]["Content-Type"] = json!("application/json");
            from_event(&e)
        };
        let gql = "https://a.test/api/graphql";
        let search = json!({ "operationName": "SearchUsers", "query": "query SearchUsers($q: String!) { users(q: $q) { id } }", "variables": { "q": "decoy" } });
        let save = json!({ "operationName": "UpdateIssue", "query": "# body\nmutation UpdateIssue($b: String!) { update(body: $b) { id } }", "variables": { "b": "my draft" } });
        assert!(post(gql, save.clone()).is_some(), "a save mutation");
        assert!(post(gql, json!([save.clone(), save.clone()])).is_some(), "a batch of save mutations");
        assert!(post(gql, json!([search.clone(), save.clone()])).is_none(), "a batch with a search operation is not evidence");
        let read = json!({ "operationName": "GetIssue", "query": "query GetIssue($t: String) { issue(t: $t) { id } }", "variables": { "t": "my draft" } });
        assert!(post(gql, read).is_none(), "a read query is not a save");
        let preview = json!({ "operationName": "PreviewMarkdown", "query": "mutation PreviewMarkdown($t: String!) { preview(text: $t) }" });
        assert!(post(gql, preview).is_none(), "a mutation named as a preview");
        // 질의 글 없이 이름과 해시만 보내는 저장된 질의
        let persisted = |name: &str| json!({ "operationName": name, "variables": { "t": "my draft" }, "extensions": { "persistedQuery": { "version": 1, "sha256Hash": "ab" } } });
        assert!(post(gql, persisted("IssueBody")).is_none(), "a hash-only named read");
        assert!(post(gql, persisted("UpdateIssueBody")).is_some(), "a hash-only operation whose name reads as a write");
        assert!(post(gql, json!({ "variables": { "t": "x" } })).is_none(), "a graphql path whose body names no saving operation");
        // GraphQL이 아니다: SQL을 `query`에 싣는다
        assert!(post("https://a.test/api/queries/42", json!({ "query": "select * from t where note = 'my draft'", "name": "q" })).is_some(), "a Redash query save");
        assert_eq!(graphql_head("  {\n issue { id } }"), Some("{"));
        assert_eq!(graphql_head("# c\n fragment F on T { id }"), Some("fragment"));
        assert_eq!(graphql_head("select 1"), None);
    }

    /// 로그인·인증·결제 주소로 간 본문은 저장 근거로도 쥐지 않는다(메모리에 비밀번호·인증 코드·카드 번호를 남기지 않는다).
    #[test]
    fn auth_and_payment_endpoints_are_never_kept() {
        let post = |url: &str, doc: &str| from_event(&event("1", "Fetch", "POST", url, doc, Some("{\"note\":\"x\"}")));
        for (url, doc) in [
            ("https://idmsa.apple.com/appleauth/auth/signin?isRememberMeEnabled=true", "https://idmsa.apple.com/appleauth/auth/authorize/signin"),
            ("https://idmsa.apple.com/appleauth/auth/signin/init", "https://idmsa.apple.com/"),
            ("https://idmsa.apple.com/appleauth/auth/verify/trusteddevice/securitycode", "https://idmsa.apple.com/"),
            ("https://a.test/oauth/authorize", "https://a.test/"),
            ("https://a.test/oauth2/token", "https://a.test/"),
            ("https://a.test/api/login", "https://a.test/"),
            ("https://a.test/users/sign-in", "https://a.test/"),
            ("https://a.test/users/sign_in", "https://a.test/"),
            ("https://a.test/session/new?signIn=1", "https://a.test/"),
            ("https://a.test/account/password/change", "https://a.test/"),
            ("https://a.test/account/resetPassword", "https://a.test/"),
            ("https://a.test/api/auth/srp/complete", "https://a.test/"),
            ("https://a.test/api/2fa/verify", "https://a.test/"),
            ("https://a.test/mfa/totp", "https://a.test/"),
            ("https://a.test/webauthn/assertion", "https://a.test/"),
            ("https://a.test/iforgot/verify/phone", "https://a.test/"),
            ("https://a.test/checkout/complete", "https://a.test/"),
            ("https://a.test/api/payment-methods", "https://a.test/"),
            ("https://a.test/billing/update", "https://a.test/"),
            ("https://a.test/api/creditCard/add", "https://a.test/"),
            ("https://a.test/oauth2/authorize", "https://a.test/"),
            ("https://a.test/api/save?password=x", "https://a.test/"),
        ] {
            assert!(post(url, doc).is_none(), "{url}");
        }
        // 질의 이름의 `token`(CSRF 토큰)만으로는 막지 않는다. 질의 값은 이름이 아니다
        assert!(post("https://a.test/rest/api/save?atl_token=abc", "https://a.test/").is_some());
        assert!(post("https://a.test/api/notes/save?title=login%20password", "https://a.test/").is_some());
    }

    /// 본문 항목 이름이 비밀번호·인증 코드·카드 번호를 가리키면(안쪽 객체·배열, 폼 인코딩 포함) 쥐지 않는다. 사용자가 쓴 값에 그런 낱말이 있는 것은 상관없다.
    #[test]
    fn bodies_carrying_credentials_or_card_data_are_never_kept() {
        let doc = "https://a.test/settings";
        let json_post = |body: &str| from_event(&event("1", "Fetch", "POST", "https://a.test/api/profile", doc, Some(body)));
        for body in [
            r#"{"email":"a@b.c","password":"hunter2"}"#,
            r#"{"user":{"name":"x","password":"hunter2"}}"#,
            r#"[{"op":"x","data":{"newPassword":"n","currentPassword":"o"}}]"#,
            r#"{"confirmpassword":"hunter2"}"#,
            r#"{"code":{"totp":"123456"}}"#,
            r#"{"card_number":"4111111111111111","exp":"12/30"}"#,
            r#"{"payment":{"cvc":"123"}}"#,
            r#"{"client_secret":"s"}"#,
            r#"{"refresh_token":"r"}"#,
            r#"{"pin":"1234"}"#,
            r#"{"operationName":"Login","variables":{"input":{"username":"u","password":"p"}},"query":"mutation Login { x }"}"#,
        ] {
            assert!(json_post(body).is_none(), "{body}");
        }
        // JSON을 `text/plain`으로 보내도 본문을 본다
        let mut e = event("1", "Fetch", "POST", "https://a.test/api/profile", doc, Some(r#"{"password":"hunter2"}"#));
        e["request"]["headers"]["Content-Type"] = json!("text/plain;charset=UTF-8");
        assert!(from_event(&e).is_none(), "a JSON body sent as text");
        let form = |body: &str| {
            let mut e = event("1", "XHR", "POST", "https://a.test/api/profile", doc, Some(body));
            e["request"]["headers"]["Content-Type"] = json!("application/x-www-form-urlencoded; charset=UTF-8");
            from_event(&e)
        };
        for body in ["user=a&password=hunter2", "user%5Bpassword%5D=hunter2", "otp=123456", "card_number=4111111111111111", "cvv=123"] {
            assert!(form(body).is_none(), "{body}");
        }
        // 비밀이 실려 있지 않은 항목(바꾸지 않은 비밀번호 칸, 설정 토글)과 비슷한 다른 뜻의 이름, 값에만 든 낱말
        assert!(json_post(r#"{"name":"x","password":"","mfa_enabled":true,"pin":true,"pinned":true,"csrf_token":"t"}"#).is_some());
        assert!(json_post(r#"{"title":"my password notes","body":"the login page needs a new card"}"#).is_some());
        assert!(form("title=password+ideas&csrf_token=abc&pin=on").is_some());
    }

    /// 보통의 초안·문서 저장은 그대로 근거가 된다.
    #[test]
    fn ordinary_document_saves_are_still_kept() {
        let doc = "https://a.test/notes/1";
        for url in [
            "https://a.test/api/drafts",
            "https://a.test/api/notes/save",
            "https://a.test/api/boards/3/cards/9",
            "https://a.test/api/session/draft",
            "https://a.test/api/filters/reset",
            "https://a.test/api/authors/7",
            "https://a.test/blog/info/save",
        ] {
            assert!(from_event(&event("1", "Fetch", "POST", url, doc, Some(r#"{"title":"t","body":"my draft"}"#))).is_some(), "{url}");
        }
        let gql = r#"{"operationName":"SaveNote","query":"mutation SaveNote($b: String!) { save(body: $b) { id } }","variables":{"b":"my draft","noteId":"1"}}"#;
        assert!(from_event(&event("2", "Fetch", "POST", "https://a.test/graphql", doc, Some(gql))).is_some(), "a GraphQL SaveNote");
    }

    #[test]
    fn the_current_document_no_store_mark_is_read_from_the_tab_docs() {
        let mut st = crate::controller::State::default();
        assert!(!current_doc_is_no_store(&st, "A"), "unknown document");
        let info = |no_store| crate::doc::DocInfo { post: false, no_store, status: Some(200) };
        st.docs.insert("A".into(), vec![("L1".into(), info(Some(true))), ("L2".into(), info(Some(false))), ("L3".into(), info(None))]);
        st.cur_loader.insert("A".into(), "L1".into());
        assert!(current_doc_is_no_store(&st, "A"));
        st.cur_loader.insert("A".into(), "L2".into());
        assert!(!current_doc_is_no_store(&st, "A"));
        st.cur_loader.insert("A".into(), "L3".into());
        assert!(!current_doc_is_no_store(&st, "A"), "no response seen yet");
    }

    #[test]
    fn only_requests_with_a_2xx_response_are_offered_and_a_new_document_forgets_them() {
        let mut t = Writes::default();
        let w = |id: &str, frame: &str| Write { request: id.into(), frame: frame.into(), at: 5, origin: "https://a.test".into(), content_type: String::new(), body: "b".into(), status: None };
        t.sent(Some(w("1", "F")), "1");
        assert!(t.saves().is_empty(), "no response yet");
        t.response("1", 200);
        assert_eq!(t.saves().len(), 1);
        t.sent(Some(w("2", "F")), "2");
        t.response("2", 404);
        t.sent(Some(w("3", "G")), "3");
        t.response("3", 204);
        assert_eq!(t.saves().len(), 2, "a rejected save is not offered");
        // 리다이렉트가 본문 없는 요청으로 바뀌었다
        t.sent(None, "1");
        assert_eq!(t.saves().len(), 1);
        t.failed("3");
        assert!(t.saves().is_empty());
        for i in 0..20 {
            t.sent(Some(w(&format!("n{i}"), "F")), &format!("n{i}"));
        }
        assert_eq!(t.len(), KEEP, "only a few are held");
        t.forget_frame("F");
        assert_eq!(t.len(), 0);
    }
}
