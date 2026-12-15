//! 스크립트 가져오기와 모듈 로더.
//!
//! 근거(확인일 2026-11-17): WHATWG HTML 8.1.5.? "resolve a module specifier"(URL처럼 보이는 것만 허용, bare specifier는 오류, import map은 미구현),
//! 8.1.4.3 "fetch a classic script"·"fetch a module script graph"(요청 destination script, CORS 설정 속성, 모듈은 항상 cors 모드·
//! 엄격한 MIME 검사), "fetch a single module script"(모듈의 base URL은 응답의 최종 주소, 모듈 맵은 요청 주소와 모듈 종류가 키),
//! 4.12.1 "JavaScript MIME type", Fetch(`fetchcore`: script-like 목적지의 MIME 형식 차단과 nosniff는 내부 응답으로 판단한다).
//! 정적 import 그래프는 로더(`load.rs`)가 V8의 모듈 요청 목록으로 미리 가져와 `TlLoader::cache`에 넣고, deno_core의 모듈 맵은 그 캐시에서 동기로 읽는다.
//! 동적 `import()`는 캐시에 없으면 여기서 곧바로 가져온다(deno_core의 이벤트 루프가 그 future를 민다).
use crate::fetchcore::{mime_essence, Credentials, Dest, FetchCtx, FetchFail, FetchSpec, Mode, RedirectMode};
use crate::script::is_javascript_mime;
use deno_core::{ModuleLoadOptions, ModuleLoadReferrer, ModuleLoadResponse, ModuleLoader, ModuleResolveResponse, ModuleSource, ModuleSourceCode, ModuleSpecifier, ModuleType, RequestedModuleType, ResolutionKind};
use deno_error::JsErrorBox;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use url::Url;

/// 모듈 하나·그래프 하나가 가질 수 있는 한도(끝없는 import 사슬이 읽기를 붙잡지 않게 한다).
pub const MAX_MODULES_PER_GRAPH: usize = 500;
pub const MAX_SCRIPT_BYTES: usize = 32 * 1024 * 1024;

/// 모듈 맵의 키: 요청 주소와 모듈 종류(같은 주소를 JS와 JSON으로 따로 가져올 수 있다). 리다이렉트돼도 키는 요청 주소다.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModKey {
    pub url: String,
    pub json: bool,
}

impl ModKey {
    pub fn js(url: &str) -> ModKey {
        ModKey { url: url.to_owned(), json: false }
    }
}

/// 가져온 모듈 하나.
#[derive(Clone, Debug)]
pub struct CachedModule {
    pub text: String,
    /// 이 모듈의 상대 지정자를 푸는 기준 주소(HTML의 module script base URL)이자 `import.meta.url`. 가져온 모듈은 응답의 최종 주소, 인라인 모듈은 문서 base URL이다.
    /// deno_core에 알리는 모듈 이름은 이것이 아니라 모듈 맵의 키(요청 주소, 인라인 모듈은 모듈마다 다른 지정자)다.
    pub base: Url,
    /// 이 모듈을 가져올 때 쓴 credentials가 include인가. 자손 모듈은 뿌리의 가져오기 옵션을 이어받는다(HTML "fetch the descendants").
    pub include: bool,
}

pub type ModuleCache = Rc<RefCell<HashMap<ModKey, CachedModule>>>;

/// HTML "resolve a module specifier"(import map 없이): `/`·`./`·`../`로 시작하거나 절대 URL이면 `referrer` 기준으로 풀고, 그 밖의 이름(bare specifier)은 오류다.
/// 스킴은 http·https와 data만 쓴다.
pub fn resolve_specifier(specifier: &str, referrer: &str) -> Result<Url, String> {
    resolve_with_map(&ImportMap::default(), specifier, referrer)
}

/// import map(HTML 8.1.5.? "import maps"): `imports`와 `scopes`가 가리키는 주소. 값이 `None`인 항목은 막는다는 뜻이다(`null`이나 잘못된 값).
/// 키는 긴 것부터(코드 단위의 내림차순) 훑는다. 같은 키가 여러 지도에 있으면 먼저 등록된 것이 이긴다.
#[derive(Default, Debug)]
pub struct ImportMap {
    imports: Vec<(String, Option<Url>)>,
    scopes: Vec<(String, Vec<(String, Option<Url>)>)>,
    /// 모듈 지정자를 한 번이라도 풀었으면 새 import map은 받지 않는다(HTML "acquiring import maps").
    pub frozen: bool,
    /// 이 지도가 쥔 정규화된 키·주소의 바이트(항목마다 `ENTRY_OVERHEAD` 포함). 지도 본문은 문서에 있어 문서 장부가 세지만,
    /// 정규화한 주소는 본문보다 훨씬 커질 수 있어(`./a`가 기준 주소 전체로 풀린다) V8 밖의 메모리 장부(`Limits::max_native_bytes`)에 따로 더한다.
    bytes: usize,
}

/// 지도 항목 하나의 고정 비용(벡터 칸·`Option<Url>`의 구조체). 키가 짧아도 항목 수만큼 메모리를 쓴다.
const ENTRY_OVERHEAD: usize = 96;

/// `ImportMap::add`가 지도를 받지 못한 까닭.
#[derive(Debug, PartialEq, Eq)]
pub enum AddError {
    /// 모양이 틀렸다(지도는 바뀌지 않는다).
    Invalid(String),
    /// 정규화한 항목이 남은 메모리 장부를 넘는다(지도는 바뀌지 않는다).
    OverBudget,
}

/// "parse a URL-like import specifier": `/`·`./`·`../`로 시작하면 base 기준으로, 아니면 절대 URL로 읽는다.
fn parse_url_like(specifier: &str, base: &Url) -> Option<Url> {
    let relative = ["/", "./", "../"].iter().any(|prefix| specifier.starts_with(prefix));
    if !relative {
        return Url::parse(specifier).ok();
    }
    base.join(specifier).ok()
}

/// `spent`에 정규화한 항목의 바이트를 더해 가며 `room`을 넘으면 중간에 멈춘다(넘는 항목을 끝까지 만들어 두지 않는다).
/// `taken`은 이미 지도에 있는 키다. 그 키와 이번 지도 안에서 앞서 나온 키(`./a`와 `/a`처럼 정규화하면 같아지는 것)는 합칠 때 버려지므로
/// 장부에 올리지 않는다: 쥐게 될 항목만 센다.
fn normalize_map(obj: &serde_json::Map<String, serde_json::Value>, base: &Url, taken: &HashSet<&str>, spent: &mut usize, room: usize) -> Result<Vec<(String, Option<Url>)>, AddError> {
    let mut out: Vec<(String, Option<Url>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (key, value) in obj {
        // "normalize a specifier key": URL처럼 보이면 직렬화한 주소가 키가 된다
        let normalized = parse_url_like(key, base).map_or_else(|| key.clone(), |u| u.to_string());
        if normalized.is_empty() || taken.contains(normalized.as_str()) || !seen.insert(normalized.clone()) {
            continue;
        }
        let address = value.as_str().and_then(|s| parse_url_like(s, base));
        // 끝이 `/`인 키(접두사 짝)는 값도 `/`로 끝나야 한다
        let address = address.filter(|a| !normalized.ends_with('/') || a.as_str().ends_with('/'));
        *spent = spent.saturating_add(ENTRY_OVERHEAD + normalized.len() + address.as_ref().map_or(0, |a| a.as_str().len()));
        if *spent > room {
            return Err(AddError::OverBudget);
        }
        out.push((normalized, address));
    }
    Ok(out)
}

/// 새 항목을 합친다. 겹치는 키는 `normalize_map`이 이미 걸렀다(먼저 등록된 것이 이긴다).
fn merge_sorted(into: &mut Vec<(String, Option<Url>)>, new: Vec<(String, Option<Url>)>) {
    into.extend(new);
    into.sort_by(|a, b| b.0.cmp(&a.0));
}

impl ImportMap {
    /// 지도가 쥔 정규화된 항목의 바이트(메모리 장부에 더해 센다).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// `<script type="importmap">`의 본문을 읽어 합친다. 모양이 틀리면 오류(지도는 바뀌지 않는다).
    /// `room`은 이 지도가 더 쥘 수 있는 바이트다(문서와 같은 메모리 장부의 남은 자리: 한도에서 `Document::native_bytes`를 뺀 값이고,
    /// 그 값은 지도가 이미 쥔 몫을 포함한다). 새로 쥘 항목만 센다: 이미 있는 키와 겹쳐 버려지는 항목은 올리지 않는다.
    /// 정규화한 항목이 넘으면 `OverBudget`이고 지도는 바뀌지 않는다.
    pub fn add(&mut self, text: &str, base: &Url, room: usize) -> Result<(), AddError> {
        let invalid = |m: &str| AddError::Invalid(m.to_owned());
        let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| AddError::Invalid(format!("invalid import map: {e}")))?;
        let top = parsed.as_object().ok_or_else(|| invalid("an import map must be a JSON object"))?;
        let imports = match top.get("imports") {
            None => None,
            Some(v) => Some(v.as_object().ok_or_else(|| invalid("the \"imports\" of an import map must be an object"))?),
        };
        let scopes = match top.get("scopes") {
            None => None,
            Some(v) => Some(v.as_object().ok_or_else(|| invalid("the \"scopes\" of an import map must be an object"))?),
        };
        // 정규화는 모두 끝낸 뒤에 합친다: 중간에 틀리거나 장부를 넘으면 지도는 그대로이다
        // `room`은 장부에서 이 지도가 이미 쥔 몫까지 뺀 남은 자리다(문서의 `native_bytes`가 그 몫을 포함한다)
        let mut spent = 0usize;
        let new_imports = match imports {
            Some(i) => {
                let taken: HashSet<&str> = self.imports.iter().map(|(k, _)| k.as_str()).collect();
                Some(normalize_map(i, base, &taken, &mut spent, room)?)
            }
            None => None,
        };
        let mut new_scopes: Vec<(String, Vec<(String, Option<Url>)>)> = Vec::new();
        if let Some(sc) = scopes {
            let existing_scopes: HashMap<&str, usize> = self.scopes.iter().enumerate().map(|(i, (p, _))| (p.as_str(), i)).collect();
            let mut new_index: HashMap<String, usize> = HashMap::new();
            for (prefix, value) in sc {
                let map = value.as_object().ok_or_else(|| invalid("each scope of an import map must be an object"))?;
                // 범위의 접두사는 base 기준으로 풀어 직렬화한다(풀 수 없으면 그 범위를 버린다)
                let Ok(prefix_url) = base.join(prefix) else { continue };
                let key = prefix_url.to_string();
                // 이미 지도에 있거나 이번 지도에서 앞서 나온 범위는 항목만 합친다: 범위 자체의 비용은 한 번만 올린다
                let old = existing_scopes.get(key.as_str()).copied();
                let earlier = new_index.get(&key).copied();
                let mut taken: HashSet<&str> = HashSet::new();
                if let Some(i) = old {
                    taken.extend(self.scopes[i].1.iter().map(|(k, _)| k.as_str()));
                }
                if let Some(i) = earlier {
                    taken.extend(new_scopes[i].1.iter().map(|(k, _)| k.as_str()));
                }
                let entries = normalize_map(map, base, &taken, &mut spent, room)?;
                if old.is_none() && earlier.is_none() {
                    spent = spent.saturating_add(ENTRY_OVERHEAD + key.len());
                    if spent > room {
                        return Err(AddError::OverBudget);
                    }
                }
                match earlier {
                    Some(i) => new_scopes[i].1.extend(entries),
                    None => {
                        new_index.insert(key.clone(), new_scopes.len());
                        new_scopes.push((key, entries));
                    }
                }
            }
        }
        self.bytes += spent;
        if let Some(n) = new_imports {
            merge_sorted(&mut self.imports, n);
        }
        if !new_scopes.is_empty() {
            for (key, entries) in new_scopes {
                match self.scopes.iter_mut().find(|(p, _)| *p == key) {
                    Some((_, existing)) => merge_sorted(existing, entries),
                    None => {
                        let mut v = Vec::new();
                        merge_sorted(&mut v, entries);
                        self.scopes.push((key, v));
                    }
                }
            }
            self.scopes.sort_by(|a, b| b.0.cmp(&a.0));
        }
        Ok(())
    }
}

/// "resolve an imports match": 정확히 같은 키, 아니면 `/`로 끝나는 가장 긴 접두사 키.
fn imports_match(normalized: &str, as_url: Option<&Url>, entries: &[(String, Option<Url>)]) -> Result<Option<Url>, String> {
    for (key, address) in entries {
        if key == normalized {
            return match address {
                Some(a) => Ok(Some(a.clone())),
                None => Err(format!("Blocked by a null entry in the import map for {key:?}")),
            };
        }
        let special = as_url.is_none_or(|u| matches!(u.scheme(), "http" | "https" | "ftp" | "ws" | "wss" | "file"));
        if key.ends_with('/') && normalized.starts_with(key.as_str()) && special {
            let Some(base) = address else { return Err(format!("Blocked by a null entry in the import map for {key:?}")) };
            let url = base.join(&normalized[key.len()..]).map_err(|e| format!("The import map entry {key:?} cannot resolve {normalized:?}: {e}"))?;
            // 접두사 밖으로 거슬러 올라가는 `../`는 허용하지 않는다
            if !url.as_str().starts_with(base.as_str()) {
                return Err(format!("{normalized:?} backtracks out of the import map entry {key:?}"));
            }
            return Ok(Some(url));
        }
    }
    Ok(None)
}

/// HTML "resolve a module specifier": import map(범위 → 전체 → URL 자체) 순으로 푼다. `referrer`는 참조하는 스크립트의 base URL이다.
pub fn resolve_with_map(map: &ImportMap, specifier: &str, referrer: &str) -> Result<Url, String> {
    // 절대 주소 지정자는 기준 주소가 필요 없다(deno_core가 동적 import의 뿌리에 "."를 넘기기도 한다)
    let as_url = match Url::parse(referrer) {
        Ok(base) => parse_url_like(specifier, &base),
        Err(_) if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") => return Err(format!("invalid referrer {referrer:?}")),
        Err(_) => Url::parse(specifier).ok(),
    };
    let normalized = as_url.as_ref().map_or_else(|| specifier.to_owned(), |u| u.to_string());
    let mut found: Option<Url> = None;
    for (prefix, entries) in &map.scopes {
        if prefix == referrer || (prefix.ends_with('/') && referrer.starts_with(prefix.as_str())) {
            if let Some(u) = imports_match(&normalized, as_url.as_ref(), entries)? {
                found = Some(u);
                break;
            }
        }
    }
    if found.is_none() {
        found = imports_match(&normalized, as_url.as_ref(), &map.imports)?;
    }
    let Some(resolved) = found.or(as_url) else {
        return Err(format!("Failed to resolve module specifier {specifier:?}. Relative references must start with either \"/\", \"./\", or \"../\"."));
    };
    // data: 모듈은 허용한다(HTML은 fetch 가능한 스킴이면 받는다). 그 모듈 안의 상대 지정자는 기준 주소가 없어 풀리지 않는다
    if !matches!(resolved.scheme(), "http" | "https" | "data") {
        return Err(format!("module specifier {specifier:?} uses the unsupported scheme {:?}", resolved.scheme()));
    }
    Ok(resolved)
}

/// 스크립트 본문을 글자로: 고전 스크립트는 BOM·응답의 charset·UTF-8 순서, 모듈은 항상 UTF-8이다.
fn decode_script(bytes: &[u8], content_type: Option<&str>, module: bool) -> String {
    if !module {
        if let Some(label) = content_type.and_then(tabripple_read_model::decode::charset_of_content_type) {
            if !label.eq_ignore_ascii_case("utf-8") && !label.eq_ignore_ascii_case("utf8") {
                return tabripple_read_model::decode::decode_html(bytes, content_type).text;
            }
        }
    }
    let b = bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(bytes);
    String::from_utf8_lossy(b).into_owned()
}

/// 가져온 스크립트의 글자와 응답의 최종 주소(리다이렉트를 따른 뒤의 마지막 걸음).
pub struct ScriptText {
    pub text: String,
    pub url: Url,
}

/// 외부 스크립트(고전·모듈)를 가져와 글자로 돌려준다. 실패 사유는 문자열이다(요소의 `error` 이벤트와 콘솔 진단용).
/// script-like 목적지의 MIME 형식 차단과 nosniff 검사는 `fetchcore`가 내부 응답으로 이미 했다.
pub async fn fetch_script_text(ctx: &FetchCtx, url: &Url, module: bool, crossorigin: Option<bool>) -> Result<ScriptText, String> {
    fetch_script_text_as(ctx, url, module, crossorigin, false).await
}

/// `fetch_script_text`와 같되 `speculative`이면 앞서 가져오기의 추측 요청으로 보낸다(통로의 마지막 자리를 쓰지 않고, 읽기를 붙들지 않는다).
pub async fn fetch_script_text_as(ctx: &FetchCtx, url: &Url, module: bool, crossorigin: Option<bool>, speculative: bool) -> Result<ScriptText, String> {
    let (mode, credentials) = if module {
        (Mode::Cors, if crossorigin == Some(true) { Credentials::Include } else { Credentials::SameOrigin })
    } else {
        match crossorigin {
            None => (Mode::NoCors, Credentials::Include),
            Some(true) => (Mode::Cors, Credentials::Include),
            Some(false) => (Mode::Cors, Credentials::SameOrigin),
        }
    };
    let spec = FetchSpec {
        url: url.clone(),
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
        mode,
        credentials,
        redirect: RedirectMode::Follow,
        dest: Dest::Script,
        expose_opaque_body: !module,
        use_preflight: false,
        speculative,
        max_bytes: None,
    };
    let out = ctx.fetch(spec).await.map_err(|e| match e {
        FetchFail::Network(m) | FetchFail::Channel(m) => m,
    })?;
    if !(200..=299).contains(&out.status) {
        return Err(format!("{url}: HTTP status {}", out.status));
    }
    if out.body.len() > MAX_SCRIPT_BYTES {
        return Err(format!("{url}: the script is over the {MAX_SCRIPT_BYTES} byte limit"));
    }
    let ct = out.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.as_str());
    let essence = ct.map(mime_essence).unwrap_or_default();
    // 모듈은 항상 엄격하게 JavaScript MIME 형식이어야 한다(HTML "fetch a single module script"). 고전 스크립트의 nosniff는 Fetch가 따진다
    if module && !is_javascript_mime(&essence) {
        return Err(format!("{url}: expected a JavaScript MIME type but the server responded with {:?}", if essence.is_empty() { "no Content-Type" } else { &essence }));
    }
    Ok(ScriptText { text: decode_script(&out.body, ct, module), url: out.url })
}

/// `import x from "./a.json" with { type: "json" }`의 본문: JSON MIME(`application/json` 또는 `+json`)만 받는다.
pub async fn fetch_json_text(ctx: &FetchCtx, url: &Url, include: bool) -> Result<ScriptText, String> {
    let spec = FetchSpec {
        url: url.clone(),
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
        mode: Mode::Cors,
        credentials: if include { Credentials::Include } else { Credentials::SameOrigin },
        redirect: RedirectMode::Follow,
        dest: Dest::Json,
        expose_opaque_body: false,
        use_preflight: false,
        speculative: false,
        max_bytes: None,
    };
    let out = ctx.fetch(spec).await.map_err(|e| match e {
        FetchFail::Network(m) | FetchFail::Channel(m) => m,
    })?;
    if !(200..=299).contains(&out.status) {
        return Err(format!("{url}: HTTP status {}", out.status));
    }
    let essence = out.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| mime_essence(v)).unwrap_or_default();
    if essence != "application/json" && !essence.ends_with("+json") {
        return Err(format!("{url}: expected a JSON MIME type but the server responded with {essence:?}"));
    }
    Ok(ScriptText { text: decode_script(&out.body, None, true), url: out.url })
}

/// 모듈 하나를 가져온다(JS 또는 JSON). `include`는 뿌리 모듈에서 이어받은 credentials 옵션이다.
pub async fn fetch_module(ctx: &FetchCtx, key: &ModKey, include: bool) -> Result<CachedModule, String> {
    let url = Url::parse(&key.url).map_err(|e| e.to_string())?;
    let got = if key.json { fetch_json_text(ctx, &url, include).await? } else { fetch_script_text(ctx, &url, true, Some(include)).await? };
    Ok(CachedModule { text: got.text, base: got.url, include })
}

/// deno_core의 모듈 로더. 캐시는 로더(`load.rs`)가 미리 가져온 모듈의 소스이고, 없는 것은 곧바로 가져온다.
pub struct TlLoader {
    pub ctx: Rc<FetchCtx>,
    pub cache: ModuleCache,
    /// 동적 `import()`가 풀어 낸 주소 -> import한 모듈의 credentials 옵션. deno_core는 동적 import의 뿌리를 `load`에 부른 모듈 없이 넘기므로
    /// (`referrer`가 없다) 지정자를 풀 때(`resolve`) 기억해 둔다.
    pub dynamic_origin: RefCell<HashMap<String, bool>>,
    /// 문서의 import map(세션의 `State`와 같은 지도다).
    pub import_map: Rc<RefCell<ImportMap>>,
}

impl TlLoader {
    pub fn new(ctx: Rc<FetchCtx>, cache: ModuleCache, import_map: Rc<RefCell<ImportMap>>) -> TlLoader {
        TlLoader { ctx, cache, dynamic_origin: RefCell::new(HashMap::new()), import_map }
    }
}

impl ModuleLoader for TlLoader {
    fn resolve(&self, specifier: &str, referrer: &str, kind: ResolutionKind) -> ModuleResolveResponse {
        // 모듈 이름은 모듈 맵의 키(요청 주소, 인라인 모듈은 모듈마다 다른 지정자)이므로 importer를 그 키로 찾는다.
        // 상대 지정자는 그 모듈의 base URL(응답의 최종 주소, 인라인 모듈은 문서 base URL)로 푼다
        let importer = self.cache.borrow().get(&ModKey::js(referrer)).map(|m| (m.base.as_str().to_owned(), m.include));
        let resolved = {
            let mut map = self.import_map.borrow_mut();
            map.frozen = true;
            resolve_with_map(&map, specifier, importer.as_ref().map_or(referrer, |(b, _)| b.as_str())).map_err(JsErrorBox::type_error)?
        };
        if matches!(kind, ResolutionKind::DynamicImport) {
            self.dynamic_origin.borrow_mut().insert(resolved.as_str().to_owned(), importer.is_some_and(|(_, i)| i));
        }
        Ok(resolved)
    }

    fn import_meta_url(&self, module_name: &str) -> Option<String> {
        self.cache.borrow().get(&ModKey::js(module_name)).map(|m| m.base.as_str().to_owned())
    }

    fn load(&self, module_specifier: &ModuleSpecifier, referrer: Option<&ModuleLoadReferrer>, options: ModuleLoadOptions) -> ModuleLoadResponse {
        let json = matches!(options.requested_module_type, RequestedModuleType::Json);
        let ty = if json { ModuleType::Json } else { ModuleType::JavaScript };
        if !matches!(options.requested_module_type, RequestedModuleType::None | RequestedModuleType::Json) {
            return ModuleLoadResponse::Sync(Err(JsErrorBox::type_error("unsupported module type")));
        }
        let key = ModKey { url: module_specifier.as_str().to_owned(), json };
        // 모듈은 요청 주소(`module_specifier`)의 이름으로 등록한다. 리다이렉트로 합치는 `new_with_redirect`를 쓰면 서로 다른 요청 주소가
        // 같은 모듈 레코드가 되어, 요청 주소가 키인 HTML 모듈 맵과 달라진다. `import.meta.url`은 `import_meta_url`이 최종 주소로 돌려준다.
        if let Some(m) = self.cache.borrow().get(&key) {
            return ModuleLoadResponse::Sync(Ok(ModuleSource::new(ty, ModuleSourceCode::String(m.text.clone().into()), module_specifier, None)));
        }
        // 동적 import: 가져오기 옵션은 import한 모듈에서 이어받는다
        let include = match referrer {
            Some(r) => self.cache.borrow().get(&ModKey::js(r.specifier.as_str())).is_some_and(|m| m.include),
            None => self.dynamic_origin.borrow().get(module_specifier.as_str()).copied().unwrap_or(false),
        };
        let ctx = self.ctx.clone();
        let cache = self.cache.clone();
        let requested = module_specifier.clone();
        ModuleLoadResponse::Async(Box::pin(async move {
            let m = fetch_module(&ctx, &key, include).await.map_err(JsErrorBox::generic)?;
            let source = ModuleSource::new(ty, ModuleSourceCode::String(m.text.clone().into()), &requested, None);
            cache.borrow_mut().insert(key, m);
            Ok(source)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specifiers_resolve_like_the_html_standard() {
        let r = "https://a.test/js/main.js";
        assert_eq!(resolve_specifier("./x.js", r).unwrap().as_str(), "https://a.test/js/x.js");
        assert_eq!(resolve_specifier("../y.js", r).unwrap().as_str(), "https://a.test/y.js");
        assert_eq!(resolve_specifier("/z.js", r).unwrap().as_str(), "https://a.test/z.js");
        assert_eq!(resolve_specifier("https://b.test/q.js", r).unwrap().as_str(), "https://b.test/q.js");
        assert!(resolve_specifier("react", r).is_err(), "bare specifiers need an import map");
        // data: 모듈은 풀린다. 그 안의 상대 지정자와 file:은 아니다
        assert_eq!(resolve_specifier("data:text/javascript,1", r).unwrap().scheme(), "data");
        assert!(resolve_specifier("./x.js", "data:text/javascript,1").is_err());
        assert!(resolve_specifier("file:///etc/passwd", r).is_err());
    }
}
