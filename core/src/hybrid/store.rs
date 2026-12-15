//! 페이지가 불러올 때 이미 지나간 글꼴 바이트를 메모리에 잠깐 쥐어 두는 곳(HTML 복사본의 재료). **새 요청은 하나도 하지 않는다.**
//!
//! 웹 글꼴은 개발자 도구의 자원 캐시가 내주지 않고(실측), 다른 출처의 글꼴은 HTTP 캐시에서만 꺼내는 길(`js::HYBRID_CACHE_ONLY`)도 막혀 있으며, 같은 출처의 그 읽기도
//! 한 캐시 항목에 한 번뿐이라 같은 페이지를 두 번째 얼리면 글꼴이 빠졌다(1단계 측정). 그래서 앱이 응답이 지나가는 길(CEF의 응답 거르개, `desktop/app/src/fonttee.rs`)에서
//! 글꼴 응답의 바이트를 복사해 여기 넣고(`Recorder`), 동결이 그 탭의 최상위 출처로 꺼내 쓴다(`get`).
//!
//! - 열쇠는 (최상위 문서의 출처, 글꼴 주소)다: 한 사이트가 불러온 글꼴은 그 사이트의 복사본에만 쓰인다(브라우저 캐시의 분할과 같은 뜻, 더 좁게 출처 단위).
//! - 메모리 한도: 전체 상한(`Settings::hybrid_font_store_mb`, 기본 32MiB)을 넘으면 가장 오래 안 쓴 것부터 버린다(LRU). 상한에는 본문만이 아니라 열쇠(출처·주소)·종류 글과
//!   항목마다 드는 고정 몫(`ENTRY_OVERHEAD`)도 센다(열쇠는 한 번만 쥔다). 하나의 상한(`MAX_ENTRY`)을 넘는 응답은 담지 않고, 한 출처가 전체의 절반을 넘게 쥐지 못한다
//!   (한 사이트가 다른 사이트의 글꼴을 모두 밀어내지 않게). 하루 종일 써도 상한을 넘지 않는다.
//! - 디스크에 쓰지 않는다(복사본에 담기면 그때 다른 복사본 파일처럼 금고로 암호화돼 저장된다). 시크릿 창(저장 폴더가 없는 프로필)과 AI 작업공간 프로필의 응답은 앱이 넣지 않는다
//!   (열쇠에 프로필이 없으므로, 사용자 프로필의 글꼴만 담아 다른 프로필의 응답이 사용자 항목을 덮지 않게 한다).
//! - 글꼴 형식만 받는다: 앞 4바이트(`sanitize::sniff`)에 더해 머리의 구조(표 수·길이가 본문과 맞는가, `plausible_font`)를 보고, `MIN_FONT`보다 작은 것은 받지 않는다.
//!   `no-store` 응답은 앱이 넣지 않는다(HTTP 캐시가 쥐지 않는 것은 쥐지 않는다).
//! - 끄기: 상한 0이거나 HTML 복사본을 끄면(`Settings::hybrid_copy`) 받지 않고 비운다. 탭리플 기록 지우기(`wipe_all`)도 비운다. 비울 때마다 세대(`generation`)가 바뀌어,
//!   비우기 전에 받기 시작한 응답은 나중에 다 받아도 넣지 않는다.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 하나의 응답으로 담는 바이트 상한(캡처가 한 자원에 쓰는 상한과 같다).
pub const MAX_ENTRY: usize = 4 * 1024 * 1024;
/// 기본 전체 상한(MiB).
pub const DEFAULT_CAP_MB: u64 = 32;
/// 글꼴로 받는 가장 작은 크기. 가장 짧은 머리(WOFF2 48바이트)에 표 하나도 담지 못하는 바이트는 글꼴이 아니다.
pub const MIN_FONT: usize = 64;
/// 항목마다 본문·열쇠 글 밖에서 드는 몫(맵 칸·순서 칸·`Arc` 머리·출처별 수)을 넉넉히 잡은 값. 상한은 이것까지 센다.
pub const ENTRY_OVERHEAD: usize = 192;
/// 열쇠로 받는 글꼴 주소의 최대 길이(이보다 긴 주소의 응답은 담지 않는다).
pub const MAX_URL: usize = 8 * 1024;

/// (최상위 출처, 글꼴 주소). 맵과 순서표가 같은 하나를 함께 쥔다(열쇠 글을 두 번 쥐지 않는다).
type Key = Arc<(String, String)>;

struct Entry {
    mime: String,
    bytes: Arc<[u8]>,
    tick: u64,
    /// 이 항목이 상한에서 차지하는 몫(본문 + 열쇠·종류 글 + `ENTRY_OVERHEAD`).
    cost: usize,
}

/// 항목 하나가 상한에서 차지하는 몫.
fn cost_of(origin: &str, url: &str, mime: &str, body: usize) -> usize {
    body + origin.len() + url.len() + mime.len() + ENTRY_OVERHEAD
}

#[derive(Default)]
struct Inner {
    map: HashMap<Key, Entry>,
    /// 마지막으로 쓴 순서(작을수록 오래 안 썼다) → 열쇠.
    order: BTreeMap<u64, Key>,
    by_origin: HashMap<String, usize>,
    total: usize,
    tick: u64,
}

impl Inner {
    fn remove(&mut self, key: &(String, String)) {
        if let Some(e) = self.map.remove(key) {
            self.order.remove(&e.tick);
            self.total -= e.cost;
            if let Some(n) = self.by_origin.get_mut(&key.0) {
                *n -= e.cost;
                if *n == 0 {
                    self.by_origin.remove(&key.0);
                }
            }
        }
    }

    /// 가장 오래 안 쓴 것부터 버린다. `origin`이 주어지면 그 출처의 것만.
    fn evict_oldest(&mut self, origin: Option<&str>) -> bool {
        let key = match origin {
            None => self.order.values().next().cloned(),
            Some(o) => self.order.values().find(|k| k.0 == o).cloned(),
        };
        match key {
            Some(k) => {
                self.remove(&k);
                true
            }
            None => false,
        }
    }
}

/// 출처·주소별 글꼴 바이트(메모리 전용, 상한 있음).
pub struct FontStore {
    inner: Mutex<Inner>,
    cap: AtomicU64,
    on: AtomicBool,
    /// 비울 때마다 하나씩 는다(`inner`의 자물쇠를 쥔 채 바꾸고 읽는다). 받기 시작할 때의 세대가 다르면 다 받은 응답도 넣지 않는다.
    generation: AtomicU64,
    /// 받은 응답·담은 응답·버린 바이트(진단).
    seen: AtomicU64,
    kept: AtomicU64,
    evicted: AtomicU64,
}

/// 진단용 수치.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    pub entries: usize,
    pub bytes: usize,
    pub cap: usize,
    pub seen: u64,
    pub kept: u64,
    pub evicted: u64,
}

/// 설정의 상한·HTML 복사본 켜기를 앱 전체의 저장소에 건다(컨트롤러가 시작할 때와 설정을 바꿀 때).
pub fn configure_from(s: &crate::settings::Settings) {
    FontStore::global().configure(s.hybrid_font_store_mb.saturating_mul(1024 * 1024), s.hybrid_copy);
}

/// 최상위 문서 주소의 출처(`https://a.example`). http(s)가 아니면 None(우리 화면·파일·확장은 담지 않는다).
pub fn origin_of(top_url: &str) -> Option<String> {
    let u = url::Url::parse(top_url).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.origin().ascii_serialization())
}

/// 글꼴 주소의 열쇠: 조각(`#…`)을 뗀 주소. http(s)가 아니거나 `MAX_URL`보다 길면 None.
fn url_key(url: &str) -> Option<String> {
    if url.len() > MAX_URL {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.as_str().split('#').next().unwrap_or("").to_string()).filter(|k| k.len() <= MAX_URL)
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// 글꼴 머리의 구조가 본문과 맞는가(앞 4바이트만 맞춘 아무 바이트를 글꼴로 쥐지 않게). 표를 풀지는 않고 머리가 말하는 수와 길이만 본다.
/// - sfnt(`00 01 00 00`·`true`·`OTTO`): 표 수 1~1024, 표 목록이 본문 안이고 표마다 (위치 + 길이)가 본문 안이다.
/// - `ttcf`: 글꼴 수 1~256, 위치 목록이 본문 안이고 위치마다 본문 안이다.
/// - `wOFF`(머리 44바이트)·`wOF2`(48바이트): 머리의 전체 길이가 본문 길이와 같고, 표 수가 1 이상이며, 예약 칸이 0이다. WOFF는 표 목록(20바이트씩)도 본문 안이다.
pub fn plausible_font(b: &[u8]) -> bool {
    if b.len() < MIN_FONT {
        return false;
    }
    let sfnt = |b: &[u8]| -> Option<bool> {
        let n = be16(b, 4)?;
        if n == 0 || n > 1024 || 12 + 16 * n > b.len() {
            return Some(false);
        }
        Some((0..n).all(|i| {
            let rec = 12 + 16 * i;
            matches!((be32(b, rec + 8), be32(b, rec + 12)), (Some(off), Some(len)) if off.checked_add(len).is_some_and(|end| end <= b.len()))
        }))
    };
    let check = || -> Option<bool> {
        match &b[..4] {
            [0, 1, 0, 0] | b"true" | b"OTTO" => sfnt(b),
            b"ttcf" => {
                let n = be32(b, 8)?;
                if n == 0 || n > 256 || 12 + 4 * n > b.len() {
                    return Some(false);
                }
                Some((0..n).all(|i| be32(b, 12 + 4 * i).is_some_and(|off| off + 12 <= b.len())))
            }
            b"wOFF" => {
                let n = be16(b, 12)?;
                Some(be32(b, 8)? == b.len() && n >= 1 && be16(b, 14)? == 0 && 44 + 20 * n <= b.len())
            }
            b"wOF2" => {
                let n = be16(b, 12)?;
                Some(be32(b, 8)? == b.len() && n >= 1 && be16(b, 14)? == 0 && 48 + n <= b.len())
            }
            _ => Some(false),
        }
    };
    check().unwrap_or(false)
}

impl Default for FontStore {
    fn default() -> Self {
        FontStore::new(DEFAULT_CAP_MB * 1024 * 1024)
    }
}

impl FontStore {
    pub fn new(cap_bytes: u64) -> FontStore {
        FontStore { inner: Mutex::new(Inner::default()), cap: AtomicU64::new(cap_bytes), on: AtomicBool::new(cap_bytes > 0), generation: AtomicU64::new(0), seen: AtomicU64::new(0), kept: AtomicU64::new(0), evicted: AtomicU64::new(0) }
    }

    /// 지금 세대(받기 시작할 때 쥐어 두고 넣을 때 견준다).
    pub fn generation(&self) -> u64 {
        let _st = self.inner.lock().unwrap();
        self.generation.load(Ordering::SeqCst)
    }

    /// 자물쇠를 쥔 채 모두 버리고 세대를 바꾼다.
    fn reset(&self, st: &mut Inner) {
        *st = Inner::default();
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// 앱 전체가 함께 쓰는 하나(앱의 응답 거르개가 넣고 컨트롤러가 꺼낸다). 컨트롤러가 시작하며 설정의 상한을 건다(`configure`).
    pub fn global() -> &'static FontStore {
        static G: OnceLock<FontStore> = OnceLock::new();
        G.get_or_init(FontStore::default)
    }

    /// 상한을 바꾼다. `on`이 거짓이거나 상한이 0이면 받지 않고 비운다. 줄였으면 넘는 만큼 오래된 것부터 버린다.
    pub fn configure(&self, cap_bytes: u64, on: bool) {
        let on = on && cap_bytes > 0;
        self.cap.store(if on { cap_bytes } else { 0 }, Ordering::SeqCst);
        self.on.store(on, Ordering::SeqCst);
        let mut st = self.inner.lock().unwrap();
        if !on {
            self.reset(&mut st);
            return;
        }
        while st.total as u64 > cap_bytes && st.evict_oldest(None) {}
    }

    /// 지금 받는가(앱의 거르개가 요청마다 먼저 묻는다: 받지 않으면 거르개를 달지 않는다).
    pub fn accepting(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// 다 받은 응답 하나를 넣는다. 글꼴 바이트가 아니거나, 하나의 상한을 넘거나, 받지 않는 중이면 넣지 않고 false.
    pub fn put(&self, top_url: &str, url: &str, mime: &str, bytes: Vec<u8>) -> bool {
        self.put_in(None, top_url, url, mime, bytes)
    }

    /// `generation`이 주어지면 그 세대일 때만 넣는다(받는 사이에 비웠으면 버린다). 세대는 자물쇠를 쥔 채 견주므로 비우기와 넣기가 엇갈리지 않는다.
    fn put_in(&self, generation: Option<u64>, top_url: &str, url: &str, mime: &str, bytes: Vec<u8>) -> bool {
        self.seen.fetch_add(1, Ordering::Relaxed);
        if !self.accepting() || bytes.len() > MAX_ENTRY || !super::sanitize::sniff(&bytes).is_some_and(|m| m.starts_with("font/")) || !plausible_font(&bytes) {
            return false;
        }
        let (Some(origin), Some(u)) = (origin_of(top_url), url_key(url)) else { return false };
        let mime: String = mime.chars().take(64).collect();
        let cost = cost_of(&origin, &u, &mime, bytes.len());
        let cap = self.cap.load(Ordering::SeqCst) as usize;
        let per_origin = cap / 2;
        if cost > per_origin {
            return false;
        }
        let key = (origin.clone(), u);
        let mut st = self.inner.lock().unwrap();
        // 자물쇠를 쥔 뒤 다시 본다: 그사이 끄거나 비웠으면 넣지 않는다
        if !self.accepting() || generation.is_some_and(|g| g != self.generation.load(Ordering::SeqCst)) {
            return false;
        }
        st.remove(&key);
        // 한 출처가 절반을 넘지 않게 그 출처의 오래된 것부터, 그다음 전체 상한을 넘지 않게 가장 오래된 것부터 버린다
        let mut evicted = 0u64;
        while st.by_origin.get(&origin).copied().unwrap_or(0) + cost > per_origin {
            let before = st.total;
            if !st.evict_oldest(Some(&origin)) {
                break;
            }
            evicted += (before - st.total) as u64;
        }
        while st.total + cost > cap {
            let before = st.total;
            if !st.evict_oldest(None) {
                break;
            }
            evicted += (before - st.total) as u64;
        }
        st.tick += 1;
        let tick = st.tick;
        st.total += cost;
        *st.by_origin.entry(origin).or_default() += cost;
        let key: Key = Arc::new(key);
        st.order.insert(tick, key.clone());
        st.map.insert(key, Entry { mime, bytes: Arc::from(bytes), tick, cost });
        drop(st);
        self.kept.fetch_add(1, Ordering::Relaxed);
        self.evicted.fetch_add(evicted, Ordering::Relaxed);
        true
    }

    /// (응답의 종류, 바이트). 꺼내면 가장 최근에 쓴 것이 된다.
    pub fn get(&self, top_url: &str, url: &str) -> Option<(String, Arc<[u8]>)> {
        let key = (origin_of(top_url)?, url_key(url)?);
        let mut st = self.inner.lock().unwrap();
        let (shared, old) = st.map.get_key_value(&key).map(|(k, e)| (k.clone(), e.tick))?;
        st.tick += 1;
        let tick = st.tick;
        st.order.remove(&old);
        st.order.insert(tick, shared);
        let e = st.map.get_mut(&key)?;
        e.tick = tick;
        Some((e.mime.clone(), e.bytes.clone()))
    }

    /// 모두 버린다(기록 지우기). 세대가 바뀌어 지금 받는 중인 응답도 넣지 않는다.
    pub fn clear(&self) {
        let mut st = self.inner.lock().unwrap();
        self.reset(&mut st);
    }

    pub fn stats(&self) -> StoreStats {
        let st = self.inner.lock().unwrap();
        StoreStats { entries: st.map.len(), bytes: st.total, cap: self.cap.load(Ordering::Relaxed) as usize, seen: self.seen.load(Ordering::Relaxed), kept: self.kept.load(Ordering::Relaxed), evicted: self.evicted.load(Ordering::Relaxed) }
    }
}

/// 거르개를 건 응답들의 알려진 길이 합의 상한. 거르개를 걸 때 그 응답의 길이를 먼저 잡아 두고(`Recorder::start`), 넘으면 거르개를 걸지 않는다(응답은 거르개 없이 지나간다).
/// 우리가 모으는 바이트만이 아니라 CEF가 거르개 뒤에서 쥐는 바이트도 이 합으로 묶인다: CEF의 거르개 감싸개(`response_filter_wrapper.cc`)는 렌더러가 읽든 말든
/// 위쪽 본문을 읽어 거르개에 넘기고, 내보낼 조각을 렌더러가 비울 때까지 자기 줄(`pending_data_`)에 쌓는다. 그래서 길이를 모르는 응답에는 거르개를 걸지 않고
/// (`Transfer-Encoding`이 있거나 `Content-Length`가 여럿이면 틀이 길이를 따르지 않을 수 있어 걸지 않는다), 그래도 길이를 넘는 조각이 오면 거르개가 그 조각을 내보내지 않고
/// 응답을 멈춘다(`Recorder::feed`). 잡아 둔 몫은 거르개가 놓일 때(`Recorder`가 버려질 때) 놓는다.
pub const MAX_INFLIGHT: usize = 16 * 1024 * 1024;
static INFLIGHT: AtomicUsize = AtomicUsize::new(0);

/// 지금 거르개를 건 응답들이 잡아 둔 바이트(진단·시험).
pub fn inflight_bytes() -> usize {
    INFLIGHT.load(Ordering::Relaxed)
}

/// `n`바이트를 잡는다(합이 `MAX_INFLIGHT`를 넘으면 잡지 않는다).
fn reserve(n: usize) -> bool {
    INFLIGHT.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| cur.checked_add(n).filter(|&t| t <= MAX_INFLIGHT)).is_ok()
}

/// 응답 하나를 지나가는 대로 모으는 것(앱의 응답 거르개가 조각마다 `feed`, 본문이 끝나면 `finish`). 길이(`Content-Length`)를 아는 응답에만 만든다:
/// 받은 바이트가 그 길이와 꼭 같을 때만 넣고, 모자란 채 버려지면(요청 취소·끊긴 본문) 넣지 않는다.
/// 길이를 넘는 조각은 위반이다(`feed`가 false): 받지 않고 모으기를 그만두며, 거르개는 그 조각을 내보내지 않고 응답을 멈춘다.
/// 그래서 거르개를 지나 CEF 쪽에 쌓이는 바이트는 잡아 둔 몫(알려진 길이)을 넘지 않는다.
/// 받기 시작할 때의 저장소 세대가 넣을 때와 다르면(그사이 비웠다) 넣지 않는다.
pub struct Recorder {
    top: String,
    url: String,
    mime: String,
    expected: usize,
    generation: u64,
    buf: Vec<u8>,
    /// 지금까지 받아들인 바이트(넣은 뒤에도 센다: 넣은 뒤 더 오는 것도 위반이다).
    received: usize,
    /// 길이를 넘는 조각이 왔다(위반): 그 뒤의 조각도 받지 않는다.
    overrun: bool,
    /// 길이를 넘었거나 이미 넣었다: 더 모으지 않는다.
    closed: bool,
    reserved: usize,
}

/// 길이를 넘는 본문을 처음 본 때만 진단 로그에 한 줄 남긴다(같은 일이 되풀이돼도 로그를 채우지 않게).
static VIOLATION_LOGGED: AtomicBool = AtomicBool::new(false);

impl Drop for Recorder {
    fn drop(&mut self) {
        INFLIGHT.fetch_sub(self.reserved, Ordering::SeqCst);
    }
}

impl Recorder {
    /// 담을 만한 응답이면 모으기를 시작한다: 받는 중이고, 최상위 문서가 http(s)이고, 길이를 알며 `MIN_FONT`~`MAX_ENTRY` 안이고, 받는 중인 응답 합의 상한 안이다.
    /// 아니면 `None`이고, 앱은 거르개를 걸지 않는다.
    pub fn start(top_url: &str, url: &str, mime: &str, content_length: Option<u64>) -> Option<Recorder> {
        Self::start_in(FontStore::global(), top_url, url, mime, content_length)
    }

    fn start_in(store: &FontStore, top_url: &str, url: &str, mime: &str, content_length: Option<u64>) -> Option<Recorder> {
        let expected = usize::try_from(content_length?).ok().filter(|n| (MIN_FONT..=MAX_ENTRY).contains(n))?;
        if !store.accepting() || origin_of(top_url).is_none() || url_key(url).is_none() || !reserve(expected) {
            return None;
        }
        Some(Recorder { top: top_url.to_string(), url: url.to_string(), mime: mime.to_string(), expected, generation: store.generation(), buf: Vec::new(), received: 0, overrun: false, closed: false, reserved: expected })
    }

    /// 조각 하나를 받아들인다. 받아들인 바이트가 알려진 길이를 넘게 되면 위반이다: 그 조각은 받지 않고(false), 모으기를 그만두며, 처음 한 번 로그에 남긴다.
    /// 앱의 거르개는 이것을 조각을 내보내기 **전에** 부르고, false면 그 조각을 내보내지 않고 응답을 멈춘다(받아들인 합이 잡아 둔 몫을 넘지 않는다).
    #[must_use]
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.overrun {
            return false;
        }
        if chunk.is_empty() {
            return true;
        }
        if self.received + chunk.len() > self.expected {
            // 알려진 길이보다 많이 온다(틀(framing)이 `Content-Length`를 따르지 않는다): 이 응답은 담지 않는다
            self.overrun = true;
            self.closed = true;
            self.buf = Vec::new();
            if !VIOLATION_LOGGED.swap(true, Ordering::Relaxed) {
                crate::trace::log(format!("font store: a filtered response ran past its Content-Length ({} > {}), stopping it", self.received + chunk.len(), self.expected));
            }
            return false;
        }
        self.received += chunk.len();
        if self.closed {
            return true;
        }
        if self.buf.capacity() == 0 {
            self.buf.reserve_exact(self.expected);
        }
        self.buf.extend_from_slice(chunk);
        true
    }

    /// 알려진 길이만큼 다 받았는가.
    pub fn complete(&self) -> bool {
        !self.closed && self.buf.len() == self.expected
    }

    /// 길이를 넘는 조각을 본 적이 있는가(위반한 응답은 거르개가 멈춘다).
    pub fn violated(&self) -> bool {
        self.overrun
    }

    /// 본문이 끝났다: 길이만큼 다 받았으면 `store`에 넣는다(한 번만). 모자라면 아무것도 하지 않고 false(더 올 수 있다). 잡아 둔 몫은 버려질 때 놓는다.
    pub fn finish(&mut self, store: &FontStore) -> bool {
        if !self.complete() {
            return false;
        }
        self.closed = true;
        let buf = std::mem::take(&mut self.buf);
        store.put_in(Some(self.generation), &self.top, &self.url, &self.mime, buf)
    }
}

/// 시험용 글꼴 바이트: 머리가 맞는 `n`바이트 WOFF2(표 하나).
#[cfg(test)]
pub(crate) fn test_font(n: usize, fill: u8) -> Vec<u8> {
    assert!(n >= MIN_FONT);
    let mut b = b"wOF2\0\x01\0\0".to_vec();
    b.extend_from_slice(&(n as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0, 0]);
    b.resize(n, fill);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(n: usize, fill: u8) -> Vec<u8> {
        test_font(n, fill)
    }

    /// 상한에서 차지하는 몫(본문 + 열쇠·종류 글 + 고정 몫).
    fn cost(top: &str, url: &str, body: usize) -> usize {
        cost_of(&origin_of(top).unwrap(), &url_key(url).unwrap(), "", body)
    }

    /// 앞 4바이트만 맞춘 바이트나, 머리가 말하는 길이·표가 본문과 맞지 않는 바이트는 글꼴로 받지 않는다.
    #[test]
    fn only_bytes_with_a_consistent_font_header_are_fonts() {
        assert!(plausible_font(&font(64, 0)) && plausible_font(&font(5000, 7)));
        assert!(!plausible_font(b"wOF2"), "four bytes are not a font");
        assert!(!plausible_font(&[b"wOF2".as_slice(), &[0; 200]].concat()), "a WOFF2 header that does not state the body's length");
        let mut short = font(200, 0);
        short.truncate(150);
        assert!(!plausible_font(&short), "a truncated body");
        let mut no_tables = font(200, 0);
        no_tables[12..14].copy_from_slice(&[0, 0]);
        assert!(!plausible_font(&no_tables));
        // WOFF: 머리 44바이트 + 표 목록 20바이트씩
        let woff = |n: usize, tables: u16| {
            let mut b = b"wOFF\0\x01\0\0".to_vec();
            b.extend_from_slice(&(n as u32).to_be_bytes());
            b.extend_from_slice(&tables.to_be_bytes());
            b.resize(n, 0);
            b
        };
        assert!(plausible_font(&woff(100, 2)) && !plausible_font(&woff(100, 3)), "three table records do not fit in 100 bytes");
        // sfnt: 표마다 (위치 + 길이)가 본문 안이어야 한다
        let sfnt = |off: u32, len: u32| {
            let mut b = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            b.extend_from_slice(b"glyf\0\0\0\0");
            b.extend_from_slice(&off.to_be_bytes());
            b.extend_from_slice(&len.to_be_bytes());
            b.resize(128, 0);
            b
        };
        assert!(plausible_font(&sfnt(28, 100)) && !plausible_font(&sfnt(28, 101)) && !plausible_font(&sfnt(u32::MAX, 2)));
        let mut otto = sfnt(28, 100);
        otto[..4].copy_from_slice(b"OTTO");
        assert!(plausible_font(&otto));
        assert!(!plausible_font(&[b"true".as_slice(), &[0xff; 100]].concat()), "a table count far beyond the body");
    }

    #[test]
    fn fonts_are_kept_per_top_level_origin_and_only_fonts() {
        let s = FontStore::new(1024 * 1024);
        assert!(s.put("https://news.example/a?x=1", "https://cdn.example/f.woff2#x", "font/woff2", font(100, 1)));
        let (mime, b) = s.get("https://news.example/other", "https://cdn.example/f.woff2").expect("same origin, any page");
        assert_eq!((mime.as_str(), b.len()), ("font/woff2", 100));
        assert!(s.get("https://other.example/", "https://cdn.example/f.woff2").is_none(), "another site never sees it");
        assert!(s.get("http://news.example/", "https://cdn.example/f.woff2").is_none(), "the scheme is part of the origin");
        assert!(!s.put("https://news.example/", "https://cdn.example/x.png", "image/png", b"\x89PNG\r\n\x1a\nxxxx".to_vec()), "not a font");
        assert!(!s.put("https://news.example/", "https://cdn.example/x.js", "font/woff2", b"alert(1)".to_vec()), "declared types are not trusted");
        assert!(!s.put("tabripple://frozen/x", "https://cdn.example/f.woff2", "font/woff2", font(64, 1)), "our own pages keep nothing");
        assert!(!s.put("https://news.example/", "data:font/woff2;base64,AA", "font/woff2", font(64, 1)));
        assert!(!s.put("https://news.example/", "https://cdn.example/big.woff2", "font/woff2", font(MAX_ENTRY + 1, 1)), "one entry cap");
        assert!(!s.put("https://news.example/", "https://cdn.example/tiny.woff2", "font/woff2", b"wOF2".to_vec()), "four bytes are not a font");
        assert!(!s.put("https://news.example/", &format!("https://cdn.example/{}.woff2", "a".repeat(MAX_URL)), "font/woff2", font(100, 1)), "an overlong key");
        assert_eq!(s.stats().entries, 1);
    }

    /// 전체 상한을 넘으면 가장 오래 안 쓴 것부터 버린다(꺼내 쓴 것은 새것이 된다). 한 출처는 절반을 넘게 쥐지 못한다. 몇 번을 넣어도 상한을 넘지 않는다.
    #[test]
    fn the_store_is_an_lru_with_a_total_and_a_per_origin_cap() {
        // 출처·주소 길이가 같아 항목마다 몫이 800이다: 상한 2600은 셋을 담고 넷째에서 하나를 버리며, 한 출처는 1300까지다
        let body = 800 - cost("https://a.test/", "https://a.test/1", 0);
        assert_eq!(cost("https://a.test/", "https://a.test/1", body), 800);
        let s = FontStore::new(2600);
        assert!(s.put("https://a.test/", "https://a.test/1", "", font(body, 1)));
        assert!(s.put("https://b.test/", "https://b.test/1", "", font(body, 2)));
        assert!(s.put("https://c.test/", "https://c.test/1", "", font(body, 3)));
        assert_eq!(s.stats().bytes, 2400, "keys and per-entry overhead count against the cap, not only bodies");
        assert!(s.get("https://a.test/", "https://a.test/1").is_some());
        // 넣으면 3200 > 2600: 가장 오래 안 쓴 b가 나간다(a는 방금 썼다)
        assert!(s.put("https://d.test/", "https://d.test/1", "", font(body, 4)));
        assert!(s.get("https://b.test/", "https://b.test/1").is_none() && s.get("https://a.test/", "https://a.test/1").is_some());
        assert!(s.stats().bytes <= 2600);
        // 한 출처는 절반(1300)까지: a의 두 번째 800은 a의 첫 것을 밀어낸다
        assert!(s.put("https://a.test/", "https://a.test/2", "", font(body, 5)));
        assert!(s.get("https://a.test/", "https://a.test/1").is_none() && s.get("https://a.test/", "https://a.test/2").is_some());
        assert!(!s.put("https://a.test/", "https://a.test/huge", "", font(1200, 6)), "bigger than one origin's share once its key is counted");
        // 같은 열쇠를 다시 넣으면 바꾼다(두 번 세지 않는다)
        assert!(s.put("https://c.test/", "https://c.test/1", "", font(200, 7)));
        {
            let bytes = s.stats().bytes;
            let inner = s.inner.lock().unwrap();
            assert_eq!(bytes, inner.map.values().map(|e| e.cost).sum::<usize>());
            // 열쇠는 맵과 순서표가 하나를 함께 쥔다
            assert!(inner.order.values().all(|k| Arc::strong_count(k) == 2 && inner.map.get_key_value(&**k).is_some_and(|(mk, _)| Arc::ptr_eq(mk, k))));
        }
        // 하루 종일 넣어도(만 번) 상한 안이다
        for i in 0..10_000 {
            s.put(&format!("https://s{}.test/", i % 37), &format!("https://cdn.test/{i}.woff2"), "", font(64 + i % 400, 9));
            assert!(s.stats().bytes <= 2600);
        }
        let inner = s.inner.lock().unwrap();
        assert_eq!(inner.map.len(), inner.order.len());
        assert_eq!(inner.total, inner.by_origin.values().sum::<usize>());
    }

    #[test]
    fn turning_it_off_or_shrinking_it_releases_memory() {
        let s = FontStore::new(3000);
        for i in 0..3 {
            assert!(s.put(&format!("https://{i}.test/"), "https://cdn.test/f", "", font(300, 1)));
        }
        let one = cost("https://0.test/", "https://cdn.test/f", 300);
        s.configure(one as u64 + 10, true);
        assert!(s.stats().bytes <= one + 10 && s.stats().entries == 1);
        let g = s.generation();
        s.configure(400, false);
        assert_eq!((s.stats().bytes, s.accepting()), (0, false));
        assert!(s.generation() > g, "turning it off is a wipe");
        assert!(!s.put("https://a.test/", "https://cdn.test/f", "", font(64, 1)), "off: nothing is kept");
        s.configure(0, true);
        assert!(!s.accepting(), "a zero cap is off");
        s.configure(3000, true);
        assert!(s.put("https://a.test/", "https://cdn.test/f", "", font(64, 1)));
        let g = s.generation();
        s.clear();
        assert_eq!(s.stats().entries, 0);
        assert!(s.generation() > g);
    }

    /// 길이를 아는 응답만 모으고, 받은 바이트가 그 길이와 꼭 같을 때만 넣는다. 넘으면 그 자리에서 버리고, 모자라면(본문 끝 전의 빈 호출·끊긴 본문) 넣지 않는다.
    /// 받는 사이에 비우면(기록 지우기) 다 받아도 넣지 않는다. 거르개를 건 응답들의 길이 합에는 상한이 있다.
    /// (이 모듈에서 `Recorder`를 쓰는 시험은 이것 하나라 `inflight_bytes`를 그대로 본다.)
    #[test]
    fn the_recorder_publishes_only_a_complete_response_of_the_current_generation() {
        let s = FontStore::new(16 * 1024 * 1024);
        let (top, url) = ("https://a.test/", "https://a.test/f.woff2");
        let body = font(300, 3);
        let mut r = Recorder::start_in(&s, top, url, "font/woff2", Some(300)).expect("a known length in range");
        assert_eq!(inflight_bytes(), 300, "the declared length is reserved while the filter is installed");
        assert!(r.feed(&body[..100]));
        assert!(!r.finish(&s), "an empty call before the end is not the end: a prefix is never published");
        assert!(s.get(top, url).is_none());
        assert!(r.feed(&body[100..]));
        assert!(r.complete() && r.finish(&s));
        assert_eq!(s.get(top, url).unwrap().1.as_ref(), body.as_slice());
        assert!(!r.finish(&s), "published once");
        drop(r);
        assert_eq!(inflight_bytes(), 0);

        // 끊긴 본문: 버려질 때 넣지 않는다
        let mut cut = Recorder::start_in(&s, top, "https://a.test/cut.woff2", "", Some(300)).unwrap();
        assert!(cut.feed(&body[..299]));
        drop(cut);
        assert!(s.get(top, "https://a.test/cut.woff2").is_none());
        // 길이보다 많이 온다: 그 자리에서 버린다
        // 그 조각은 받지 않고(거르개는 내보내지 않고 응답을 멈춘다) 위반으로 남으며, 그 뒤의 조각도 받지 않는다
        let mut over = Recorder::start_in(&s, top, "https://a.test/over.woff2", "", Some(200)).unwrap();
        assert!(over.feed(&body[..150]) && !over.violated());
        assert!(!over.feed(&body[150..]), "a chunk past the declared length is refused");
        assert!(over.violated() && over.received == 150, "the refused chunk is not counted as passed through");
        assert!(over.closed && over.buf.capacity() == 0 && !over.complete() && !over.finish(&s));
        assert!(!over.feed(&body[150..151]) && !over.feed(&[]), "nothing more is accepted after a violation");
        drop(over);
        // 다 넣은 뒤에 더 오는 것도 위반이다(넣은 항목은 그대로 둔다)
        let mut after = Recorder::start_in(&s, top, "https://a.test/after.woff2", "", Some(300)).unwrap();
        assert!(after.feed(&body) && after.finish(&s));
        assert!(!after.feed(&body[..1]) && after.violated());
        drop(after);
        // 길이를 모르거나, 너무 작거나 크거나, 우리 화면이면 거르개를 걸지 않는다
        assert!(Recorder::start_in(&s, top, url, "", None).is_none(), "unknown length");
        assert!(Recorder::start_in(&s, top, url, "", Some(4)).is_none() && Recorder::start_in(&s, top, url, "", Some(MAX_ENTRY as u64 + 1)).is_none());
        assert!(Recorder::start_in(&s, "file:///x", url, "", Some(300)).is_none());

        // 받는 사이에 비웠다: 다 받아도 넣지 않는다
        let mut stale = Recorder::start_in(&s, top, "https://a.test/stale.woff2", "", Some(300)).unwrap();
        assert!(stale.feed(&body));
        s.clear();
        assert!(stale.complete() && !stale.finish(&s), "a recorder from before the wipe does not repopulate the store");
        assert_eq!(s.stats().entries, 0);
        drop(stale);
        assert_eq!(inflight_bytes(), 0, "finished and abandoned responses hold nothing");

        // 거르개를 건 응답들의 길이 합에도 상한이 있다: 16MiB에 3MiB 다섯 개, 여섯째는 거르개를 걸지 않는다
        let three = 3 * 1024 * 1024;
        let many: Vec<Option<Recorder>> = (0..6).map(|i| Recorder::start_in(&s, top, &format!("https://a.test/{i}.woff2"), "", Some(three as u64))).collect();
        assert_eq!(many.iter().filter(|r| r.is_some()).count(), 5);
        assert_eq!(inflight_bytes(), 5 * three);
        drop(many);
        assert_eq!(inflight_bytes(), 0);
    }
}
