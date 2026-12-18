//! 복사본 저장소: `<dir>/index.json`(작은 목록) + `<dir>/<id>/` 아래 파일(타일·오버레이·레이어·본문). 모두 `vault`로 암호화한다.
use crate::error::Result;
use crate::vault::{self, Loaded, Vault};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tile {
    pub y: u32,
    pub h: u32,
    pub ok: bool,
}

/// 마지막 활성 화면(뷰포트 이미지). 크기는 이미지 픽셀.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Overlay {
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub id: String,
    pub target_id: String,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub ts: u64,
    pub scroll_x: i64,
    pub scroll_y: i64,
    pub vw: i64,
    pub vh: i64,
    pub dpr: f64,
    pub page_w: u32,
    pub page_h: u32,
    pub full_h: u32,
    pub tiles: Vec<Tile>,
    pub overlay: Option<Overlay>,
    pub bytes: u64,
    /// 되살릴 때 돌려 놓을 페이지 상태(`history.state`, 안쪽 스크롤, 멈춘 동영상 위치). 옛 색인에는 없다.
    #[serde(default)]
    pub fid: Fidelity,
    /// 이 복사본의 문서가 `no-store`였거나 종류를 알 수 없었다. 복사본은 다른 복사본과 똑같이 암호화해 저장하지만,
    /// 에이전트가 사용자 탭을 보여도 되는지 가를 때(`Controller::doc_kind_now`)는 no-store 문서로 다룬다. 옛 색인에는 없다.
    #[serde(default)]
    pub no_store: bool,
    /// 이 복사본의 문서가 양식 전송(POST)의 결과였다. 되살릴 때 저절로 다시 전송하지 않는다(`revive`). 옛 색인에는 없다.
    #[serde(default)]
    pub post: bool,
    /// 이 복사본을 보여 주던 탭이 없어진 시각(ms): 탭이 닫혔거나 다른 곳으로 이동했다. 있으면 "최근 복사본"으로 남아 있다가
    /// 닫은 탭 다시 열기·뒤로/앞으로 가기가 이 복사본의 주소로 오면 다시 보여 준다. 크기와 나이 한도(`RECENT_BYTES`·`RECENT_AGE_MS`)를 넘으면 오래된 것부터 지운다. 옛 색인에는 없다.
    #[serde(default)]
    pub retired: Option<u64>,
    /// HTML 복사본(`hybrid`)의 판정. 문서와 자원과 목록을 모두 쓴 **뒤에** 적는다(`Store::publish_extra`): 없으면 이미지 복사본뿐이다. 옛 색인에는 없다.
    #[serde(default)]
    pub hybrid: Option<HybridMeta>,
    /// 살아 있던 탭의 확대 단계(`frozen_url::zoom_step`, 100%는 100): 복사본은 그 단계의 호스트에 열려 그 배율로 그려진다.
    /// 단계가 아닌 배율이면, 그리고 옛 색인에는 없다: 기본 호스트에 열리고 그 호스트는 크롬 기본 배율이다(`app/src/copy_zoom.rs`).
    /// 옛 복사본을 100%로 보지 않는 것은 그 복사본이 기본 배율을 따르던 호스트에서 찍혔기 때문이다(기본 배율이 110%면 대부분 110%로 찍혔다).
    #[serde(default)]
    pub zoom: Option<u32>,
}

/// 색인에 적는 HTML 복사본의 판정(자세한 수치와 파일 목록은 복사본 안의 목록 파일에 있다).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HybridMeta {
    /// 검증을 통과했고 파일이 모두 있다.
    pub accepted: bool,
    /// 통과하지 못한 이유(짧은 코드와 보충).
    pub reason: Option<String>,
    pub version: u32,
}

/// 되살릴 때 돌려 놓는 페이지 상태. 동결 직전에 페이지에서 읽는다(`js::CAPTURE_FIDELITY`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Fidelity {
    /// `history.state`를 JSON으로 적은 글. JSON으로 그대로 오가는 값(객체·배열·문자열·유한한 수·참거짓·null)이고 크기가 작을 때만 있다.
    #[serde(default)]
    pub state: Option<String>,
    /// 창이 아니라 안쪽 요소가 스크롤되는 페이지의 그 요소와 위치.
    #[serde(default)]
    pub inner: Option<InnerScroll>,
    /// 멈춘 채 중간까지 본 `<video>`들.
    #[serde(default)]
    pub videos: Vec<VideoPos>,
    /// 화면에 걸친 안쪽 스크롤 칸들(사이드바 메뉴 같은 것, `inner`가 아닌 것). 되살릴 때 위치를 돌려 놓고,
    /// 이미지 복사본에서는 그 칸 위의 휠을 복사본 대신 되살린 페이지의 그 칸에 이어 준다(`cover`). 옛 복사본에는 없다.
    #[serde(default)]
    pub panes: Vec<Pane>,
}

impl Fidelity {
    /// 되살릴 때 돌려 놓을 것이 없다(스크롤되지 않은 안쪽 칸은 돌려 놓을 것이 아니다).
    pub fn is_empty(&self) -> bool {
        self.state.is_none() && self.inner.is_none() && self.videos.is_empty() && self.panes.iter().all(|p| p.x == 0 && p.y == 0)
    }
}

/// 안쪽 스크롤 칸: 선택자, 동결 때의 위치(CSS px), 문서에서 보이던 부분(`rect`: 왼쪽·위·너비·높이, CSS px. 이미지 복사본이 그 칸을 그린 자리.
/// 자르는 조상·뷰포트(고정 배치)·문서 밖으로 잘린 부분은 뺀다),
/// 그때 더 스크롤할 수 있던 방향(`room`: 위·아래·왼쪽·오른쪽).
/// 되살린 문서에서 같은 칸인지 확인하는 표지: `fp`(태그·role·aria-label·앞 글자 48자를 섞은 해시. 글자 자체는 남기지 않는다), `fk`(태그·role만 섞은 해시)와 `size`(요소의 너비·높이).
/// 구조 경로(`:nth-of-type`)는 앞에 요소가 끼면 다른 요소를 가리키므로, 선택자로 찾은 요소가 이 표지와 맞을 때만 그 칸으로 본다(`js::RESTORE_FIDELITY`).
/// 고유한 id로 적힌 칸은 첫 글자가 바뀌어도(새 편지가 온 메일함) 같은 칸이다: id가 하나뿐이고 `fk`와 크기가 맞으면 된다(`fk`가 없는 옛 복사본은 `fp`로 본다).
/// 표지가 없는 칸(이 칸이 생기기 전의 복사본)은 확인할 수 없어 건드리지 않는다.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pane {
    pub sel: String,
    pub x: i64,
    pub y: i64,
    pub rect: [f64; 4],
    pub room: [bool; 4],
    #[serde(default)]
    pub fp: String,
    #[serde(default)]
    pub fk: String,
    #[serde(default)]
    pub size: [f64; 2],
}

impl Pane {
    /// 되살린 문서에서 이 칸을 찾아 (x, y)로 맞출 때 페이지에 넘기는 값(`js::RESTORE_FIDELITY`·`js::PANE_PUT`).
    pub fn find_json(&self, x: i64, y: i64) -> serde_json::Value {
        serde_json::json!({ "sel": self.sel, "fp": self.fp, "fk": self.fk, "w": self.size[0], "h": self.size[1], "x": x, "y": y })
    }
}

/// 안쪽 스크롤 요소: 문서에서 찾아갈 선택자(`#id` 또는 `body > div:nth-of-type(2) > …`)와 위치(CSS px).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InnerScroll {
    pub sel: String,
    pub x: i64,
    pub y: i64,
}

/// 멈춘 동영상: 선택자, 그때의 미디어 주소(`currentSrc`, 같은 미디어일 때만 맞춘다), 재생 위치(초).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoPos {
    pub sel: String,
    pub src: String,
    pub t: f64,
}

/// 최상위 문서의 iframe 상자(문서 좌표, CSS px)와 그 주소. 복사본에는 다른 사이트 프레임 안의 것이 적혀 있지 않다:
/// 그 자리의 눌림은 되살린 페이지의 같은 프레임 같은 자리에 진짜 눌림으로 보낸다(`cover::Inner::replay_frame_click`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FrameRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub src: String,
}

/// 링크 사각형(문서 좌표, CSS px).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub href: String,
    pub new_tab: bool,
    /// 눌러 이동만 하는 평범한 링크인가. 아니면(스크립트가 맡은 링크 …) 복사본에서 앵커로 두지 않고 눌림을 되살린 페이지에 넘긴다(`controls`). 옛 복사본에는 없다.
    #[serde(default = "yes")]
    pub plain: bool,
    /// 동결 때 그 링크의 `rel`·`referrerpolicy` 속성(없으면 빈 글). 복사본에서 누른 링크를 되살린 페이지에서 찾지 못해 같은 링크를 만들어 누를 때
    /// 크롬이 그 링크로 보냈을 Referer·연 쪽을 그대로 지키는 데 쓴다(`copy_link`). 이 칸이 없던 옛 복사본이면 None(그때는 Referer를 보내지 않는다).
    #[serde(default)]
    pub rel: Option<String>,
    #[serde(default)]
    pub rp: Option<String>,
    /// 동결 때 그 링크의 `target` 속성(없으면 빈 글). 되살린 페이지에서 같은 주소의 링크를 고를 때 같은 창에 여는 링크만 그 링크로 본다(`copy_link`).
    /// 이 칸이 없던 복사본이면 None(그때는 `new_tab`만 견준다).
    #[serde(default)]
    pub target: Option<String>,
    /// 같은 출처의 iframe 안 링크다(`layers::frame_links`): 되살린 페이지에서 그 링크를 찾지 못하면 만들어 누르지 않는다(최상위 문서에서 만든 링크는 그 프레임이 아니라 탭을 옮긴다).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frame: bool,
    /// 프레임 안 링크의 그 프레임 문서 주소(`documentURL`). 되살린 페이지에서 그 주소의 프레임 문서가 하나뿐이면 자리가 아니라 그 프레임으로 고른다(`copy_link`):
    /// 프레임 위에 줄이 끼어 자리가 밀려도 같은 프레임이다. 이 칸이 없던 복사본은 빈 글(자리로만 가린다).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fu: String,
    /// 그 링크(또는 가장 가까운 조상)의 `title`: 이미지 복사본의 링크 앵커에도 달아 마우스를 올리면 같은 풍선 도움말이 뜬다. 없으면 빈 글.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub text: String,
    /// 동결 때 이 글자 위의 마우스 커서가 I자가 아니었다(손 모양 링크·단추의 글자, 고를 수 없는 글자 …). 이미지 복사본은 이 글자 위에서 I자 커서를 보이지 않는다.
    /// 거의 모든 글자가 false라 true일 때만 적는다. 이 칸이 없던 옛 복사본은 모두 I자다(눌러 볼 수 있는 것은 그 위에 놓인 자리가 손 모양을 보인다).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub arrow: bool,
    /// 앞 글자 상자와 같은 찾기 단위(살아 있는 페이지에서 찾기가 이어 읽는 블록 안의 한 흐름)에 이어지는가: 0 새로 시작, 1 바로 이어짐, 2 공백 하나를 두고 이어짐.
    /// 이미지 복사본은 이어지는 상자들을 한 줄글로 그려 찾기가 줄과 요소 경계를 넘는 낱말·구절도 찾는다(`frozen_page::render`). 이 칸이 없던 옛 복사본은 상자마다 따로다.
    #[serde(default, skip_serializing_if = "no_join")]
    pub join: u8,
    /// 동결 때 이 글자를 고를 수 없었다(`user-select: none`: 단추·메뉴의 이름 …). 이미지 복사본에서도 끌어 고르거나 더블클릭해도 고르지 않는다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nosel: bool,
    /// 앞 글자 상자와 이어지지 않을 때(`join` 0) 크롬이 고른 글을 옮기며 둘 사이에 넣는 글: 블록 사이 "\n", 문단·제목 뒤 "\n\n", 표 칸 사이 "\t", `<br>`마다 "\n".
    /// 이미지 복사본은 이것을 크기 없는 글로 두어 고르고 복사한 글이 살아 있는 페이지와 같다(`frozen_page::text_layer`). 이 칸이 없던 옛 복사본은 상자 사이에 아무것도 없다.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sep: String,
    /// 그 글의 가장 가까운 조상의 `title`(없으면 빈 글): 이미지 복사본의 글자 상자에 달아 같은 풍선 도움말이 뜬다.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

fn no_join(v: &u8) -> bool {
    *v == 0
}

/// 동결 때 마우스 커서가 둘레와 달랐던 자리(문서 좌표, CSS px): 손 모양의 링크·단추·카드, I자의 글자 칸, 화살표인 단추 …
/// 이미지 복사본이 같은 자리에서 같은 커서를 보이고, 눌러 볼 수 있는 것이면 마우스를 올렸을 때 살짝 반응한다(`frozen_page::render`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Hot {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// CSS `cursor` 키워드(pointer, text, default, grab …).
    pub cur: String,
    /// 눌러 볼 수 있는 것(손 모양인 것, 단추·고르기 칸·체크 상자): 마우스를 올리면 반응을 보인다.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cue: bool,
    /// 줄 안에 흐르는 링크 글자의 한 줄이고 밑줄이 없었다: 그 글자 색. 반응으로 그 색의 밑줄을 긋는다(아니면 자리를 옅게 칠한다).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// 모서리 둥근 정도(CSS px): 옅게 칠할 때 그 모양을 따른다.
    #[serde(skip_serializing_if = "is_zero")]
    pub round: f64,
    /// 그 자리의 바탕이 어둡다: 반응으로 어둡게 칠하면 보이지 않으니 밝게 칠한다.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dark: bool,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// Document-space rectangle cropped from the saved viewport. For a stuck element,
/// `sticky` holds its natural top, viewport inset and containing block's bottom.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pin {
    pub rect: [f64; 4],
    pub sticky: Option<[f64; 3]>,
    #[serde(default)]
    pub pass: bool,
    /// Stable image number assigned before paint ordering or rejected masks are removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<usize>,
    pub radius: f64,
    #[serde(default)]
    pub panes: Vec<usize>,
    #[serde(default)]
    pub links: Vec<usize>,
    #[serde(default)]
    pub texts: Vec<usize>,
    #[serde(default)]
    pub hot: Vec<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Layers {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<Pin>,
    pub links: Vec<LinkRect>,
    pub texts: Vec<TextRect>,
    /// 동결 때 본, 눌러 볼 수 있는 것들(링크·단추·입력칸). 복사본 위의 눌림이 어느 것이었는지 가리는 데 쓴다. 옛 복사본에는 없다.
    #[serde(default)]
    pub controls: Vec<crate::controls::Control>,
    /// 커서가 둘레와 달랐던 자리(`Hot`). 이 칸이 없던 옛 복사본이면 None: 그때는 `controls`의 자리로 커서와 반응을 어림한다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot: Option<Vec<Hot>>,
    /// 최상위 문서의 iframe 상자들(`FrameRect`). 옛 복사본에는 없다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<FrameRect>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiLink {
    pub href: String,
    pub text: String,
}

/// 나중에 AI가 읽을 본문과 링크.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PageText {
    pub text: String,
    pub links: Vec<AiLink>,
}

/// 복사본 저장소. 금고(`vault`)에 키가 있으면 파일마다 따로 암호화해 디스크에 두고(타일 하나를 내줄 때 그 타일만 푼다),
/// 키가 없으면(키체인 거부·잠김) 이번 실행 동안 메모리에만 둔다.
pub struct Store {
    dir: PathBuf,
    vault: Vault,
    index: Mutex<HashMap<String, Meta>>,
    /// 메모리 전용일 때의 복사본 파일: id → (파일 이름 → 내용). 키를 늦게 받으면(`unlock`) 디스크로 옮기고 None이 된다.
    /// 잠금 순서: 이 잠금을 쥔 채 `index` 잠금을 잡을 수 있지만 거꾸로는 잡지 않는다.
    mem: Mutex<Option<MemFiles>>,
    /// 마지막 `unlock`이 실패한 이유(메모리의 복사본을 디스크로 옮기지 못했다). 성공하면 비운다. 키는 받았는데 복사본이 아직 메모리에만 있는 상태를 알리는 데 쓴다(`unsaved_reason`).
    unlock_error: Mutex<Option<String>>,
    /// 사본 추가 공개·삭제·디스크 이전을 직렬화한다. 다른 잠금보다 먼저 잡는다.
    publishing: Mutex<Publication>,
}

#[derive(Default)]
struct Publication {
    /// 전체 삭제에 실패한 뒤 이전 색인을 다시 합치지 않는다. 새 색인을 저장할 때까지 유지한다.
    discard_prior: bool,
}

/// 메모리 전용 저장소의 복사본 파일: id → (파일 이름 → 내용).
type MemFiles = HashMap<String, HashMap<String, Vec<u8>>>;

/// 복사본 안에 두는 사이트 아이콘 파일의 이름(`frozen_icon`이 동결 화면의 탭 아이콘으로 쓴다).
pub const ICON_FILE: &str = "icon";

/// 복사본 안에 두는 `history.state` 파일의 이름. 색인에는 싣지 않고(색인은 복사본마다 다시 쓴다) 복사본의 다른 파일처럼 따로 암호화한다.
pub const STATE_FILE: &str = "state";

/// 저장하는 `history.state`의 최대 크기. 페이지 쪽도 같은 한도로 읽는다(`js::CAPTURE_FIDELITY`). 넘으면 상태 없이 저장한다.
pub const MAX_STATE_BYTES: usize = 256 * 1024;

/// 최근 복사본(탭이 없어졌지만 남겨 둔 복사본)의 총 크기 한도: 500MB.
/// 닫은 탭 다시 열기를 몇 번 해도 모자라지 않고, 하루 종일 탭을 열고 닫아도 디스크를 더 먹지 않는 크기다(복사본 하나는 보통 1~10MB).
pub const RECENT_BYTES: u64 = 500 * 1024 * 1024;

/// 최근 복사본을 남겨 두는 기간: 7일. 이보다 오래된 복사본은 보여 줘도 옛 모습이라 쓸모가 줄고, 그 안에 닫은 탭을 다시 여는 일이 대부분이다.
pub const RECENT_AGE_MS: u64 = 7 * 24 * 3600 * 1000;

const INDEX: &str = "index.json";
const INDEX_LABEL: &str = "copy-index";

/// 복사본 파일의 암호 이름(AAD): 다른 복사본·다른 파일 자리로 옮긴 파일은 열리지 않는다.
fn file_label(id: &str, name: &str) -> String {
    format!("copy/{id}/{name}")
}

/// id·name은 주소에서 온다: 경로 이탈을 막는다.
/// 복사본 파일 하나를 읽은 결과(`Store::read_file`).
#[derive(Debug, PartialEq, Eq)]
pub enum FileRead {
    Found(Vec<u8>),
    /// 파일이 없다.
    Missing,
    /// 있지만 열리지 않는다(잘렸다, 바뀌었다, 다른 키로 썼다).
    Corrupt,
    /// 지금은 읽지 못했다(파일 시스템 읽기 오류, 키가 없다). 파일이 깨졌다는 뜻이 아니다.
    Unreadable,
}

fn safe_name(id: &str, name: &str) -> bool {
    !(id.is_empty() || id.contains(['/', '\\', '.']) || name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.'))
}

impl Store {
    /// 폴더를 만들고 색인을 읽는다. 파일이 없는 항목은 버리고, 색인에 없는 폴더(쓰다 끊긴 복사본)는 지운다.
    /// 암호화 이전 판이 남긴 평문 복사본, 열리지 않는 색인(깨졌거나 다른 키)의 복사본도 지운다.
    /// 메모리 전용 금고면 디스크의 암호 복사본은 열 수 없으니 그대로 두고(다음에 키가 있는 실행이 쓴다) 빈 저장소로 시작한다.
    pub fn open(dir: &Path, vault: Vault) -> Result<Store> {
        vault::prepare_dir(dir)?;
        let memory_only = |vault: Vault, why: Option<String>| Store {
            dir: dir.to_path_buf(),
            vault,
            index: Mutex::new(HashMap::new()),
            mem: Mutex::new(Some(HashMap::new())),
            unlock_error: Mutex::new(why),
            publishing: Mutex::default(),
        };
        let loaded = load_index(dir, &vault);
        if !vault.persistent() {
            if matches!(loaded, Ok(Loaded::Legacy(_))) {
                crate::trace::log("store: removed plaintext copies left by an older version");
                remove_children(dir);
            }
            return Ok(memory_only(vault, None));
        }
        let loaded = match loaded {
            Ok(l) => l,
            // 색인을 읽지 못했다(없는 것이 아니다): 빈 색인으로 보고 옛 복사본 폴더를 지우지 않는다. 메모리 전용으로 시작하고 읽을 수 있게 되면 `unlock`이 합친다
            Err(e) => {
                crate::trace::log(format!("store: the copy index could not be read ({e}); the old copies are left in place and this run keeps new copies in memory until it can"));
                return Ok(memory_only(vault, Some(e.to_string())));
            }
        };
        let index = read_disk_index(dir, &vault, loaded);
        sweep_unindexed(dir, &index)?;
        let s = Store { dir: dir.to_path_buf(), vault, index: Mutex::new(index), mem: Mutex::new(None), unlock_error: Mutex::new(None), publishing: Mutex::default() };
        s.write_index_now()?;
        Ok(s)
    }

    /// 키는 받았는데 복사본을 아직 디스크에 남기지 못하는 이유(메모리의 복사본을 디스크로 옮기지 못했거나, 디스크의 색인을 읽지 못했다). 문제가 없거나 아직 키가 없으면 None.
    pub fn unsaved_reason(&self) -> Option<String> {
        if !self.vault.persistent() || self.mem.lock().unwrap().is_none() {
            return None;
        }
        Some(self.unlock_error.lock().unwrap().clone().unwrap_or_else(|| "copies are still in memory".to_string()))
    }

    /// 키를 늦게 받았다(`Vault::retry_held`로 받은 뒤): 메모리에만 두던 복사본을 디스크로 옮기고 이 뒤로는 디스크에 쓴다.
    /// 디스크의 옛 색인을 읽어 메모리 복사본과 합친다(메모리 전용으로 도는 동안 디스크의 옛 복사본에는 손대지 않았다). 옮긴 복사본 수를 돌려준다.
    /// 옮기다 실패하면 메모리 전용으로 남고(복사본은 잃지 않는다) 오류를 돌려준다. 쓰기가 아직 막혀 있으면(`Vault::writes_held`) 아무것도 하지 않는다.
    pub fn unlock(&self) -> Result<usize> {
        if !self.vault.persistent() || self.vault.writes_held() {
            return Ok(0);
        }
        let mut publication = self.publishing.lock().unwrap();
        let mut mem = self.mem.lock().unwrap();
        let Some(files) = mem.take() else { return Ok(0) };
        let moved = (|| -> Result<usize> {
            // 색인을 읽지 못했다면(없는 것이 아니라 입출력 오류) 빈 색인으로 보지 않는다: 합친 색인이 옛 색인을 바꾸고 `sweep_unindexed`가 옛 복사본 폴더를 지운다.
            // 오류로 돌려 메모리 전용으로 남기고, 나중에 다시 해 본다
            let disk = if publication.discard_prior {
                HashMap::new()
            } else {
                let loaded = load_index(&self.dir, &self.vault)?;
                read_disk_index(&self.dir, &self.vault, loaded)
            };
            for (id, parts) in &files {
                let d = self.dir.join(id);
                vault::private_dir(&d)?;
                for (name, data) in parts {
                    self.vault.write(&d.join(name), &file_label(id, name), data)?;
                }
            }
            // 같은 id가 양쪽에 있으면 메모리 쪽(이번 실행의 것)이 이긴다. 디스크에 다 쓴 뒤에야 색인을 바꾼다(실패하면 메모리 전용 그대로)
            let mut merged = self.index.lock().unwrap().clone();
            for (id, m) in disk {
                merged.entry(id).or_insert(m);
            }
            sweep_unindexed(&self.dir, &merged)?;
            self.write_index_of(&merged)?;
            publication.discard_prior = false;
            *self.index.lock().unwrap() = merged;
            Ok(files.len())
        })();
        match moved {
            Ok(n) => {
                crate::trace::log(format!("store: {n} in-memory copies moved to disk after the key arrived"));
                *self.unlock_error.lock().unwrap() = None;
                Ok(n)
            }
            Err(e) => {
                *mem = Some(files);
                // 주기마다 다시 해 보므로 같은 이유가 이어지면 처음 한 번만 적는다
                let why = e.to_string();
                if self.unlock_error.lock().unwrap().replace(why.clone()).as_deref() != Some(why.as_str()) {
                    crate::trace::log(format!("store: could not move the in-memory copies to disk ({why}); they stay in memory and the move is retried"));
                }
                Err(e)
            }
        }
    }

    /// 이 저장소의 금고(세션·보관 목록도 같은 금고로 쓴다).
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// 복사본을 디스크에 남기는가(아니면 메모리 전용).
    pub fn persistent(&self) -> bool {
        self.mem.lock().unwrap().is_none()
    }

    fn write_index(&self) -> Result<()> {
        if self.mem.lock().unwrap().is_some() {
            return Ok(());
        }
        self.write_index_now()
    }

    /// 메모리 전용인지 보지 않고 색인을 디스크에 쓴다(`open`과 `unlock`이 부른다).
    fn write_index_now(&self) -> Result<()> {
        let idx = self.index.lock().unwrap();
        self.write_index_of(&idx)
    }

    fn write_index_of(&self, idx: &HashMap<String, Meta>) -> Result<()> {
        // 페이지의 `history.state`(최대 256KB)는 색인에 싣지 않는다: 복사본마다 따로 암호화한 상태 파일(`STATE_FILE`)에 있고 열 때 읽어 채운다
        let on_disk: HashMap<&String, Meta> = idx
            .iter()
            .map(|(id, m)| {
                let mut m = m.clone();
                m.fid.state = None;
                (id, m)
            })
            .collect();
        self.vault.write(&self.dir.join(INDEX), INDEX_LABEL, &serde_json::to_vec(&on_disk)?)?;
        Ok(())
    }

    /// 복사본 저장. `files`는 (파일 이름, 내용). 파일은 저마다 따로 암호화한다.
    pub fn save(&self, meta: Meta, layers: &Layers, text: &PageText, files: &[(String, Vec<u8>)]) -> Result<()> {
        if !files.iter().all(|(name, _)| safe_name(&meta.id, name)) {
            return Err(crate::error::other("unsafe copy file name"));
        }
        let mut meta = meta;
        let mut all: Vec<(String, Vec<u8>)> = files.to_vec();
        all.push(("layers.json".into(), serde_json::to_vec(layers)?));
        all.push(("text.json".into(), serde_json::to_vec(text)?));
        // `history.state`: 한도를 넘으면 상태 없이 저장한다. 크기는 복사본 크기에 더한다
        meta.fid.state = meta.fid.state.take().filter(|s| s.len() <= MAX_STATE_BYTES);
        if let Some(state) = &meta.fid.state {
            meta.bytes += state.len() as u64;
            all.push((STATE_FILE.into(), state.clone().into_bytes()));
        }
        {
            // 메모리 전용이면 잠금을 쥔 채 색인까지 올린다: 그 사이에 `unlock`이 끼면 색인에 없는 파일을 옮기게 된다
            let mut mem = self.mem.lock().unwrap();
            if let Some(files) = mem.as_mut() {
                files.insert(meta.id.clone(), all.into_iter().collect());
                self.index.lock().unwrap().insert(meta.id.clone(), meta);
                return Ok(());
            }
        }
        let d = self.dir.join(&meta.id);
        vault::private_dir(&d)?;
        for (name, data) in &all {
            self.vault.write(&d.join(name), &file_label(&meta.id, name), data)?;
        }
        self.index.lock().unwrap().insert(meta.id.clone(), meta);
        self.write_index()
    }

    /// 이미 저장한 복사본에 파일을 덧붙이고(`files`: 파일 이름과 내용, 순서대로 쓴다) **모두 쓴 뒤에** 색인의 항목을 `update`로 바꾼다.
    /// 파일을 쓰는 동안 색인이 아직 옛 모습이라 읽는 쪽은 덧붙이는 파일을 쓰지 않는다(공개는 마지막 한 번).
    /// 복사본이 없거나 그 사이 지워졌으면 아무것도 남기지 않고 false. 파일을 쓰다 실패하면 이미 쓴 것을 치우고 오류를 돌려준다. 큰 파일을 복제하지 않도록 내용은 넘겨받는다.
    pub fn publish_extra(&self, id: &str, files: Vec<(String, Vec<u8>)>, update: impl FnOnce(&mut Meta)) -> Result<bool> {
        let _turn = self.publishing.lock().unwrap();
        if !safe_name(id, INDEX) || !files.iter().all(|(name, _)| safe_name(id, name)) {
            return Err(crate::error::other("unsafe copy file name"));
        }
        if !self.index.lock().unwrap().contains_key(id) {
            return Ok(false);
        }
        {
            // 메모리 전용이면 잠금을 쥔 채 색인까지 바꾼다(`save`와 같은 이유)
            let mut mem = self.mem.lock().unwrap();
            if let Some(all) = mem.as_mut() {
                let Some(copy) = all.get_mut(id) else { return Ok(false) };
                copy.extend(files);
                if let Some(m) = self.index.lock().unwrap().get_mut(id) {
                    update(m);
                }
                return Ok(true);
            }
        }
        let d = self.dir.join(id);
        if !d.is_dir() {
            return Ok(false);
        }
        let mut written: Vec<&String> = Vec::new();
        for (name, data) in &files {
            match self.vault.write(&d.join(name), &file_label(id, name), data) {
                Ok(_) => written.push(name),
                Err(e) => {
                    for n in written {
                        let _ = fs::remove_file(d.join(n));
                    }
                    return Err(e.into());
                }
            }
        }
        let updated = match self.index.lock().unwrap().get_mut(id) {
            Some(m) => {
                update(m);
                true
            }
            None => false,
        };
        if !updated {
            for n in written {
                let _ = fs::remove_file(d.join(n));
            }
            return Ok(false);
        }
        self.write_index()?;
        Ok(true)
    }

    /// 시험용: 색인을 바꾸지 않고 복사본에 파일 하나를 더한다(쓰다 끊긴 공개를 흉내 낸다).
    #[cfg(test)]
    pub(crate) fn add_file_for_test(&self, id: &str, name: &str, data: Vec<u8>) {
        if let Some(all) = self.mem.lock().unwrap().as_mut() {
            all.entry(id.to_string()).or_default().insert(name.to_string(), data);
            return;
        }
        self.vault.write(&self.dir.join(id).join(name), &file_label(id, name), &data).unwrap();
    }

    pub fn meta(&self, id: &str) -> Option<Meta> {
        self.index.lock().unwrap().get(id).cloned()
    }

    pub fn list(&self) -> Vec<Meta> {
        self.index.lock().unwrap().values().cloned().collect()
    }

    /// 복사본 파일 하나를 풀어 돌려준다. 없거나 열리지 않으면(깨졌다) None.
    pub fn file(&self, id: &str, name: &str) -> Option<Vec<u8>> {
        match self.read_file(id, name) {
            FileRead::Found(b) => Some(b),
            _ => None,
        }
    }

    /// `file`과 같되 못 읽은 까닭을 가른다: 정말 없거나(`Missing`) 열리지 않는(`Corrupt`: 잘렸다, 바뀌었다, 다른 키) 것과,
    /// 지금 읽지 못했을 뿐인 것(`Unreadable`: 파일 시스템 읽기 오류, 키가 아직 없다)은 다르다. 뒤의 것으로 복사본을 깨진 것으로 적으면 안 된다.
    pub fn read_file(&self, id: &str, name: &str) -> FileRead {
        if !safe_name(id, name) {
            return FileRead::Missing;
        }
        // 메모리 전용이면 파일은 여기 있다(디스크로 옮기는 중에는 잠금이 끝날 때까지 기다린다)
        if let Some(files) = self.mem.lock().unwrap().as_ref() {
            return match files.get(id).and_then(|f| f.get(name)) {
                Some(b) => FileRead::Found(b.clone()),
                None => FileRead::Missing,
            };
        }
        // 삭제에 실패한 폴더가 남아 있어도 이전 사본의 주소나 HTML 목록으로 파일을 열 수 없어야 한다.
        if !self.index.lock().unwrap().contains_key(id) {
            return FileRead::Missing;
        }
        let label = file_label(id, name);
        match self.vault.read_io(&self.dir.join(id).join(name), &label) {
            Ok(Loaded::Opened(b)) => FileRead::Found(b),
            Ok(Loaded::Missing) => FileRead::Missing,
            // 암호 파일이 아닌 평문이 있는 것도 우리가 쓴 파일이 아니다
            Ok(Loaded::Corrupt | Loaded::Legacy(_)) => FileRead::Corrupt,
            Ok(Loaded::Locked) => FileRead::Unreadable,
            Err(e) => {
                crate::trace::log(format!("{label}: file could not be read ({}); left in place", e.kind()));
                FileRead::Unreadable
            }
        }
    }

    pub fn layers(&self, id: &str) -> Option<Layers> {
        serde_json::from_slice(&self.file(id, "layers.json")?).ok()
    }

    pub fn text(&self, id: &str) -> Option<PageText> {
        serde_json::from_slice(&self.file(id, "text.json")?).ok()
    }

    /// 복사본의 사이트 아이콘(없으면 None).
    pub fn icon(&self, id: &str) -> Option<Vec<u8>> {
        self.file(id, ICON_FILE)
    }

    pub fn by_target(&self, target_id: &str) -> Vec<String> {
        self.index.lock().unwrap().values().filter(|m| m.target_id == target_id).map(|m| m.id.clone()).collect()
    }

    pub fn delete(&self, id: &str) {
        if !safe_name(id, INDEX) {
            return;
        }
        self.remove_files(id);
        self.index.lock().unwrap().remove(id);
        let _ = self.write_index();
    }

    /// 복사본 하나의 파일을 지운다(메모리 전용이면 메모리의 것, 아니면 디스크의 폴더).
    fn remove_files(&self, id: &str) {
        let _turn = self.publishing.lock().unwrap();
        match self.mem.lock().unwrap().as_mut() {
            Some(files) => {
                files.remove(id);
            }
            None => {
                let _ = fs::remove_dir_all(self.dir.join(id));
            }
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.index.lock().unwrap().values().map(|m| m.bytes).sum()
    }

    /// 최근 복사본(`Meta::retired`)의 총 크기.
    pub fn recent_bytes(&self) -> u64 {
        self.index.lock().unwrap().values().filter(|m| m.retired.is_some()).map(|m| m.bytes).sum()
    }

    /// 이 복사본을 보여 주던 탭이 없어졌다(닫혔거나 다른 곳으로 이동했다): 지우지 않고 최근 복사본으로 남긴다. 이미 그렇다면 시각을 새로 적지 않는다.
    pub fn retire(&self, id: &str, now: u64) {
        let changed = match self.index.lock().unwrap().get_mut(id) {
            Some(m) if m.retired.is_none() => {
                m.retired = Some(now);
                true
            }
            _ => false,
        };
        if changed {
            let _ = self.write_index();
        }
    }

    /// 탭이 이 복사본을 다시 보여 준다(닫은 탭 다시 열기·뒤로/앞으로 가기): 최근 복사본에서 뺀다.
    pub fn adopt(&self, id: &str) {
        let changed = self.index.lock().unwrap().get_mut(id).is_some_and(|m| m.retired.take().is_some());
        if changed {
            let _ = self.write_index();
        }
    }

    /// 탭의 대상 id가 바뀌었다(크로미움이 버린 탭의 화면을 새 대상으로 바꿔 끼웠다, `discard`): `old`가 만든 복사본을 `new`가 만든 것으로 고친다.
    pub fn retarget(&self, old: &str, new: &str) {
        let mut changed = false;
        for m in self.index.lock().unwrap().values_mut().filter(|m| m.target_id == old) {
            m.target_id = new.to_string();
            changed = true;
        }
        if changed {
            let _ = self.write_index();
        }
    }

    /// 최근 복사본 중 나이(`max_age_ms`)를 넘은 것을 지우고, 남은 것의 총 크기가 `max_bytes`를 넘으면 오래된(먼저 없어진) 것부터 지운다. 지운 수를 돌려준다.
    /// 탭이 보여 주는 복사본(`retired`가 없는 것)과 `keep`에 든 복사본(보관 항목이 다시 열 때 보여 주려고 쥔 것)은 건드리지 않고, 크기에도 넣지 않는다.
    pub fn trim(&self, now: u64, max_bytes: u64, max_age_ms: u64, keep: &std::collections::HashSet<String>) -> usize {
        let victims: Vec<String> = {
            let idx = self.index.lock().unwrap();
            let mut recent: Vec<(&String, u64, u64)> =
                idx.iter().filter(|(id, _)| !keep.contains(*id)).filter_map(|(id, m)| m.retired.map(|t| (id, t, m.bytes))).collect();
            recent.sort_by_key(|(_, t, _)| *t);
            let mut total: u64 = recent.iter().map(|(_, _, b)| *b).sum();
            let mut out = Vec::new();
            for (id, t, bytes) in recent {
                if now.saturating_sub(t) > max_age_ms || total > max_bytes {
                    total = total.saturating_sub(bytes);
                    out.push(id.clone());
                }
            }
            out
        };
        for id in &victims {
            self.remove_files(id);
            self.index.lock().unwrap().remove(id);
        }
        if !victims.is_empty() {
            let _ = self.write_index();
        }
        victims.len()
    }

    /// 복사본을 모두 지운다(메모리와 디스크, 키가 없어 열지 못한 옛 암호 복사본까지). 지운 수를 돌려준다.
    pub fn wipe(&self) -> usize {
        self.wipe_checked().0
    }

    pub(crate) fn wipe_checked(&self) -> (usize, bool) {
        let mut publication = self.publishing.lock().unwrap();
        let n = {
            let mut idx = self.index.lock().unwrap();
            let n = idx.len();
            idx.clear();
            n
        };
        if let Some(files) = self.mem.lock().unwrap().as_mut() {
            files.clear();
        }
        // 폴더 목록조차 읽지 못하더라도 색인 삭제와 실패 표시를 먼저 시도한다.
        let index_cleared = crate::wipe::remove_record(&self.dir.join(INDEX));
        let cleared = remove_children(&self.dir) && index_cleared;
        publication.discard_prior = !cleared;
        let _ = self.write_index();
        (n, cleared)
    }
}

/// 삭제 요청이 기록된 색인만 없는 것으로 본다. 일반 읽기 오류는 원본을 보존하고 재시도한다.
fn load_index(dir: &Path, vault: &Vault) -> std::io::Result<Loaded> {
    let path = dir.join(INDEX);
    if crate::wipe::was_wiped(&path) {
        return Ok(Loaded::Missing);
    }
    vault.read_io(&path, INDEX_LABEL)
}

/// 열어 본 색인(`vault.read`의 결과)에서 복사본 목록을 만든다. 열리지 않는 색인이나 옛 평문 색인은 빈 목록이고, 폴더가 없는 항목은 버린다.
/// 색인에는 `history.state`를 싣지 않는다: 복사본의 상태 파일에서 읽어 채운다(열리지 않으면 상태 없이 둔다).
fn read_disk_index(dir: &Path, vault: &Vault, loaded: Loaded) -> HashMap<String, Meta> {
    let mut index: HashMap<String, Meta> = match loaded {
        Loaded::Opened(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
            crate::trace::log("store: copy index unreadable; copies discarded");
            HashMap::new()
        }),
        Loaded::Legacy(_) => {
            crate::trace::log("store: removed plaintext copies left by an older version");
            HashMap::new()
        }
        Loaded::Corrupt => {
            crate::trace::log("store: copy index could not be decrypted; copies discarded");
            HashMap::new()
        }
        Loaded::Missing | Loaded::Locked => HashMap::new(),
    };
    index.retain(|id, _| safe_name(id, INDEX) && dir.join(id).is_dir());
    for (id, m) in index.iter_mut() {
        m.fid.state = match vault.read(&dir.join(id).join(STATE_FILE), &file_label(id, STATE_FILE)) {
            Loaded::Opened(b) => String::from_utf8(b).ok().filter(|s| s.len() <= MAX_STATE_BYTES),
            _ => None,
        };
    }
    index
}

/// 색인에 없는 폴더(쓰다 끊긴 복사본)와 색인 말고는 이 폴더에 둘 일이 없는 파일(옛 판의 임시 파일 등)을 지우고, 남는 복사본 폴더는 소유자 전용으로 맞춘다.
fn sweep_unindexed(dir: &Path, index: &HashMap<String, Meta>) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == INDEX {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() && index.contains_key(&name) => {
                let _ = vault::private_dir(&e.path());
            }
            Ok(t) if t.is_dir() => {
                let _ = fs::remove_dir_all(e.path());
            }
            _ => {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(())
}

/// 폴더 안을 모두 지운다(폴더 자체는 남긴다).
fn remove_children(dir: &Path) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut cleared = true;
    for entry in entries {
        let Ok(e) = entry else {
            cleared = false;
            continue;
        };
        let p = e.path();
        let result = if e.file_type().is_ok_and(|t| t.is_dir()) { fs::remove_dir_all(p) } else { fs::remove_file(p) };
        cleared &= crate::wipe::removed(result);
    }
    cleared
}

/// 소유자 전용(0600) 임시 파일에 쓰고 이름을 바꿔, 쓰다 끊겨도 옛 파일이 남게 한다. **평문으로 쓴다**:
/// 주소·제목·페이지 내용처럼 사용자 데이터가 든 것은 이 함수가 아니라 `Vault::write`로 쓴다.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    vault::write_private(path, data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, target: &str) -> Meta {
        Meta {
            id: id.into(), target_id: target.into(), url: "https://a.com/".into(), title: "t".into(), favicon: String::new(),
            ts: 1, scroll_x: 0, scroll_y: 5, vw: 1280, vh: 800, dpr: 1.0, page_w: 1280, page_h: 3000, full_h: 3000,
            tiles: vec![Tile { y: 0, h: 3000, ok: true }], overlay: None, bytes: 10, fid: Fidelity::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
        }
    }

    /// 상태 칸이 없던 옛 색인도 읽히고, 상태는 다시 읽어도 그대로다.
    #[test]
    fn old_index_without_fidelity_still_loads() {
        let mut v = serde_json::to_value(meta("a1", "T1")).unwrap();
        v.as_object_mut().unwrap().remove("fid");
        v.as_object_mut().unwrap().remove("no_store");
        let m: Meta = serde_json::from_value(v).unwrap();
        assert!(m.fid.is_empty() && !m.no_store);
        let mut full = meta("a2", "T1");
        full.fid = Fidelity {
            state: Some("{\"k\":1}".into()),
            inner: Some(InnerScroll { sel: "#main".into(), x: 0, y: 1500 }),
            videos: vec![VideoPos { sel: "#v".into(), src: "http://a/v.mp4".into(), t: 4.2 }],
            panes: vec![Pane {
                sel: "#side".into(),
                x: 0,
                y: 300,
                rect: [0.0, 1500.0, 270.0, 800.0],
                room: [true, true, false, false],
                fp: "0badf00d".into(),
                fk: "1234abcd".into(),
                size: [270.0, 800.0],
            }],
        };
        // no-store 문서의 복사본도 다른 복사본과 같은 색인에 같은 모양으로 저장되고, 문서 종류는 그대로 돌아온다
        full.no_store = true;
        let back: Meta = serde_json::from_slice(&serde_json::to_vec(&full).unwrap()).unwrap();
        assert_eq!(back, full);
        assert!(back.no_store);
    }

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("trcore-store-{}", crate::util::new_id()))
    }

    const MARKER: &str = "zq-marker-8841";

    /// 표지 글자가 주소·제목·글자 층·본문·타일 바이트에 모두 든 복사본.
    fn marked_copy(s: &Store, id: &str) {
        let mut m = meta(id, "T1");
        m.url = format!("https://bank.example/{MARKER}");
        m.title = format!("title {MARKER}");
        let layers = Layers { pins: Vec::new(), texts: vec![TextRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, text: MARKER.into(), arrow: false, join: 0, nosel: false, sep: String::new(), title: String::new() }], links: vec![], controls: vec![], hot: None, frames: vec![] };
        let text = PageText { text: format!("body {MARKER}"), links: vec![AiLink { href: format!("https://x/{MARKER}"), text: MARKER.into() }] };
        s.save(m, &layers, &text, &[("t0".into(), format!("RIFF{MARKER}").into_bytes())]).unwrap();
    }

    fn files_with(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
        let mut hits = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)) {
                    hits.push(p);
                }
            }
        }
        hits.sort();
        hits
    }

    /// 키 없이 시작해 메모리에만 두던 복사본은 키를 받으면(`unlock`) 디스크로 옮겨 암호화되고, 디스크의 옛 복사본은 그대로 다시 보인다.
    /// 옮기기 전에는 디스크에 이번 실행의 복사본이 없고, 옮긴 뒤에는 다시 열어도 둘 다 있다.
    #[test]
    fn copies_made_without_a_key_move_to_disk_when_the_key_arrives() {
        use crate::vault::tests::FixedKey;
        let key = [4u8; vault::KEY_LEN];
        let dir = temp();
        let old = Store::open(&dir, Vault::with_key(&key)).unwrap();
        old.save(meta("old1", "T0"), &Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9])]).unwrap();
        drop(old);

        let v = Vault::open(&vault::Unavailable("denied"));
        let s = Store::open(&dir, v.clone()).unwrap();
        assert!(!s.persistent() && s.meta("old1").is_none(), "a keyless run does not see the old copies");
        marked_copy(&s, "mem1");
        assert!(s.file("mem1", "t0").is_some() && files_with(&dir, MARKER.as_bytes()).is_empty() && !dir.join("mem1").exists());
        // 쓰기가 막힌 동안에는 옮기지 않는다
        assert!(v.retry_held(&FixedKey(key)));
        assert_eq!(s.unlock().unwrap(), 0);
        assert!(!s.persistent());
        v.release_writes();
        assert_eq!(s.unlock().unwrap(), 1);
        assert!(s.persistent());
        // 옛 복사본과 이번 실행의 복사본이 한 색인에 있고, 파일은 암호화되어 있다
        assert!(s.meta("old1").is_some() && s.meta("mem1").is_some());
        assert_eq!(s.file("old1", "t0"), Some(vec![9, 9]));
        assert!(s.file("mem1", "t0").is_some() && s.layers("mem1").is_some());
        assert!(dir.join("mem1").is_dir() && files_with(&dir, MARKER.as_bytes()).is_empty(), "the moved copy is encrypted on disk");
        // 이 뒤의 저장은 디스크로 간다
        s.save(meta("after", "T2"), &Layers::default(), &PageText::default(), &[("t0".into(), vec![1])]).unwrap();
        assert!(dir.join("after").is_dir());
        assert_eq!(s.unlock().unwrap(), 0, "a second unlock does nothing");
        drop(s);
        let again = Store::open(&dir, Vault::with_key(&key)).unwrap();
        for id in ["old1", "mem1", "after"] {
            assert!(again.meta(id).is_some(), "{id} must survive a restart");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// 디스크의 색인을 읽다가 입출력 오류가 나면(권한·일시적 잠김, 없는 것과 다르다) 빈 색인으로 보고 옛 복사본 폴더를 지우거나 색인을 바꿔 쓰지 않는다.
    /// 메모리의 복사본은 그대로 메모리에 남고, 읽을 수 있게 되면 다시 옮겨진다. 옮기지 못하는 동안은 이유가 보고된다(`unsaved_reason`).
    #[test]
    fn an_unreadable_index_never_sweeps_or_replaces_the_old_copies() {
        use crate::vault::tests::FixedKey;
        use std::os::unix::fs::PermissionsExt;
        let key = [4u8; vault::KEY_LEN];
        let dir = temp();
        let old = Store::open(&dir, Vault::with_key(&key)).unwrap();
        old.save(meta("old1", "T0"), &Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9])]).unwrap();
        drop(old);
        let index = dir.join(INDEX);
        let before = fs::read(&index).unwrap();

        let v = Vault::open(&vault::Unavailable("denied"));
        let s = Store::open(&dir, v.clone()).unwrap();
        marked_copy(&s, "mem1");
        assert!(v.retry_held(&FixedKey(key)));
        v.release_writes();
        // 색인이 지금은 읽히지 않는다
        fs::set_permissions(&index, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(s.unlock().is_err(), "an unreadable index must fail the move, not look empty");
        assert!(dir.join("old1").is_dir(), "the old copy directory was swept after an index read failure");
        assert!(!s.persistent() && s.file("mem1", "t0").is_some(), "the in-memory copy must stay in memory");
        assert!(s.unsaved_reason().is_some(), "the failed move must be reported");
        fs::set_permissions(&index, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&index).unwrap(), before, "the old index was replaced");
        // 읽을 수 있게 되면 합쳐 옮긴다
        assert_eq!(s.unlock().unwrap(), 1);
        assert!(s.persistent() && s.unsaved_reason().is_none());
        assert!(s.meta("old1").is_some() && s.meta("mem1").is_some());
        assert_eq!(s.file("old1", "t0"), Some(vec![9, 9]));
        drop(s);

        // 키가 있는 채로 열 때도 같다: 색인을 읽지 못하면 옛 폴더를 지우지 않고 메모리 전용으로 시작한다
        fs::set_permissions(&index, fs::Permissions::from_mode(0o000)).unwrap();
        let s = Store::open(&dir, Vault::with_key(&key)).unwrap();
        assert!(dir.join("old1").is_dir() && dir.join("mem1").is_dir(), "opening with an unreadable index swept the copies");
        assert!(!s.persistent() && s.unsaved_reason().is_some());
        fs::set_permissions(&index, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(s.unlock().unwrap(), 0);
        assert!(s.persistent() && s.meta("old1").is_some() && s.meta("mem1").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 복사본 폴더에 쓸 수 없어 옮기지 못하면 오류로 남고 복사본은 메모리에 그대로다. 쓸 수 있게 되면 다시 해서 옮긴다.
    #[test]
    fn a_failed_move_keeps_the_copies_in_memory_and_can_be_retried() {
        use crate::vault::tests::FixedKey;
        use std::os::unix::fs::PermissionsExt;
        let key = [4u8; vault::KEY_LEN];
        let dir = temp();
        let v = Vault::open(&vault::Unavailable("denied"));
        let s = Store::open(&dir, v.clone()).unwrap();
        marked_copy(&s, "mem1");
        assert!(v.retry_held(&FixedKey(key)));
        v.release_writes();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(s.unlock().is_err());
        assert!(!s.persistent() && s.file("mem1", "t0").is_some());
        let why = s.unsaved_reason().expect("a failed move is reported");
        assert!(!why.is_empty());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(s.unlock().unwrap(), 1);
        assert!(s.persistent() && s.unsaved_reason().is_none() && dir.join("mem1").is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_reload_delete() {
        let dir = temp();
        let s = Store::open(&dir, Vault::default()).unwrap();
        s.save(meta("a1", "T1"), &Layers::default(), &PageText::default(), &[("t0".into(), vec![1, 2, 3])]).unwrap();
        assert_eq!(s.file("a1", "t0"), Some(vec![1, 2, 3]));
        assert_eq!(s.by_target("T1"), vec!["a1".to_string()]);
        drop(s);
        let s = Store::open(&dir, Vault::default()).unwrap();
        assert_eq!(s.meta("a1").unwrap().scroll_y, 5);
        assert_eq!(s.total_bytes(), 10);
        s.delete("a1");
        assert!(s.meta("a1").is_none() && !dir.join("a1").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retarget_moves_the_copies_to_the_new_target_and_survives_reopen() {
        let dir = temp();
        let s = Store::open(&dir, Vault::default()).unwrap();
        s.save(meta("a1", "T1"), &Layers::default(), &PageText::default(), &[]).unwrap();
        s.save(meta("b1", "T2"), &Layers::default(), &PageText::default(), &[]).unwrap();
        s.retarget("T1", "T9");
        assert!(s.by_target("T1").is_empty());
        assert_eq!(s.by_target("T9"), vec!["a1".to_string()]);
        assert_eq!(s.by_target("T2"), vec!["b1".to_string()]);
        drop(s);
        let s = Store::open(&dir, Vault::default()).unwrap();
        assert_eq!(s.by_target("T9"), vec!["a1".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_escape() {
        let dir = temp();
        let s = Store::open(&dir, Vault::default()).unwrap();
        assert!(s.file("..", "index.json").is_none());
        assert!(s.file("a", "../index.json").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 디스크의 어느 파일에도 표지 글자가 평문으로 없고, 같은 키로는 그대로 읽힌다. 폴더는 0700, 파일은 0600이다.
    #[test]
    fn copies_on_disk_hold_no_plaintext_and_are_private() {
        let dir = temp();
        let v = Vault::with_key(&[9; vault::KEY_LEN]);
        let s = Store::open(&dir, v.clone()).unwrap();
        marked_copy(&s, "c1");
        assert!(files_with(&dir, MARKER.as_bytes()).is_empty(), "plaintext on disk: {:?}", files_with(&dir, MARKER.as_bytes()));
        assert!(files_with(&dir, b"bank.example").is_empty());
        use crate::vault::tests::mode;
        assert_eq!((mode(&dir), mode(&dir.join("c1"))), (0o700, 0o700));
        for f in ["index.json", "c1/t0", "c1/layers.json", "c1/text.json"] {
            assert_eq!(mode(&dir.join(f)), 0o600, "{f}");
        }
        drop(s);
        let s = Store::open(&dir, v).unwrap();
        assert!(s.meta("c1").unwrap().title.contains(MARKER));
        assert_eq!(s.file("c1", "t0").unwrap(), format!("RIFF{MARKER}").into_bytes());
        assert_eq!(s.layers("c1").unwrap().texts[0].text, MARKER);
        assert!(s.text("c1").unwrap().text.contains(MARKER));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 페이지의 `history.state`는 암호화한 상태 파일에 남아 앱을 다시 켜도 돌아온다(평문으로는 디스크 어디에도 없고, 색인에도 없다). 한도를 넘는 상태는 저장하지 않는다.
    /// `wipe`는 메모리와 디스크의 복사본을 모두 지운다.
    #[test]
    fn history_state_survives_a_restart_encrypted_and_wipe_clears_everything() {
        let dir = temp();
        let v = Vault::with_key(&[3; vault::KEY_LEN]);
        let s = Store::open(&dir, v.clone()).unwrap();
        let mut m = meta("h1", "T");
        m.fid = Fidelity { state: Some(format!("{{\"token\":\"{MARKER}\"}}")), inner: Some(InnerScroll { sel: "#m".into(), x: 0, y: 9 }), videos: vec![], panes: vec![] };
        s.save(m, &Layers::default(), &PageText::default(), &[]).unwrap();
        assert!(s.meta("h1").unwrap().fid.state.is_some());
        assert!(files_with(&dir, MARKER.as_bytes()).is_empty(), "history.state must not be on disk in plain text");
        assert!(dir.join("h1").join(STATE_FILE).is_file());
        // 색인(모든 복사본의 목록)에는 상태를 싣지 않는다: 상태가 큰 복사본이 쌓여도 색인을 다시 쓰는 비용이 늘지 않는다
        let idx = vault::Vault::read(&v, &dir.join(INDEX), INDEX_LABEL);
        let Loaded::Opened(idx) = idx else { panic!("index not readable") };
        assert!(!idx.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()));
        drop(s);
        let s = Store::open(&dir, v.clone()).unwrap();
        let back = s.meta("h1").unwrap();
        assert_eq!(back.fid.state.as_deref(), Some(format!("{{\"token\":\"{MARKER}\"}}").as_str()));
        assert!(back.fid.inner.is_some());
        // 한도를 넘는 상태는 버리고 나머지는 저장한다
        let mut big = meta("h2", "T");
        big.fid.state = Some("x".repeat(MAX_STATE_BYTES + 1));
        s.save(big, &Layers::default(), &PageText::default(), &[]).unwrap();
        assert!(s.meta("h2").unwrap().fid.state.is_none() && !dir.join("h2").join(STATE_FILE).exists());
        let mut edge = meta("h3", "T");
        edge.fid.state = Some("y".repeat(MAX_STATE_BYTES));
        s.save(edge, &Layers::default(), &PageText::default(), &[]).unwrap();
        assert_eq!(s.meta("h3").unwrap().fid.state.map(|x| x.len()), Some(MAX_STATE_BYTES));
        s.delete("h2");
        s.delete("h3");
        marked_copy(&s, "c1");
        assert_eq!(s.wipe(), 2);
        assert!(s.list().is_empty() && s.file("c1", "t0").is_none());
        assert_eq!(fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>(), ["index.json"]);
        let mem = Store::open(&temp(), Vault::memory_only()).unwrap();
        marked_copy(&mem, "m1");
        assert_eq!(mem.wipe(), 1);
        assert!(mem.file("m1", "t0").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 탭이 없어진 복사본은 지우지 않고 최근 복사본으로 남는다. 나이 한도와 크기 한도를 넘으면 오래된 것부터 지우고, 탭이 보여 주는 복사본은 건드리지 않는다.
    /// 최근 복사본이라는 표시도 앱을 다시 켜도 이어진다. 다시 보여 주면 최근 복사본에서 빠진다.
    #[test]
    fn retired_copies_are_kept_and_trimmed_oldest_first_by_age_and_size() {
        let dir = temp();
        let v = Vault::with_key(&[4; vault::KEY_LEN]);
        let s = Store::open(&dir, v.clone()).unwrap();
        for (id, bytes) in [("old", 100u64), ("mid", 100), ("new", 100), ("live", 100)] {
            let mut m = meta(id, "T");
            m.bytes = bytes;
            s.save(m, &Layers::default(), &PageText::default(), &[("t0".into(), vec![1])]).unwrap();
        }
        let day = 24 * 3600 * 1000u64;
        s.retire("old", 1_000);
        s.retire("mid", 1_000 + day);
        s.retire("new", 1_000 + 2 * day);
        s.retire("old", 9_999_999);
        assert_eq!(s.meta("old").unwrap().retired, Some(1_000), "retiring twice keeps the first time");
        assert_eq!(s.recent_bytes(), 300);
        assert!(s.file("old", "t0").is_some(), "a retired copy is still served");
        // 나이: 7일 넘은 것만 지운다
        let now = 1_000 + 7 * day + 1;
        let none = std::collections::HashSet::new();
        assert_eq!(s.trim(now, u64::MAX, RECENT_AGE_MS, &none), 1);
        assert!(s.meta("old").is_none() && !dir.join("old").exists() && s.meta("mid").is_some());
        // 보관 항목이 쥔 복사본은 나이·크기 한도를 넘어도 남고, 크기에도 넣지 않는다
        let keep: std::collections::HashSet<String> = ["mid".to_string()].into();
        assert_eq!(s.trim(u64::MAX, 0, 0, &keep), 1, "only the unkept recent copy went");
        assert!(s.meta("new").is_none() && s.meta("mid").is_some() && dir.join("mid").exists(), "a kept copy survives any limit");
        assert_eq!(s.trim(now, 150, RECENT_AGE_MS, &keep), 0, "a kept copy does not count toward the size limit");
        // 크기: 총 크기가 한도를 넘으면 먼저 없어진 것부터 지운다
        assert_eq!(s.trim(now, 50, RECENT_AGE_MS, &none), 1);
        assert!(s.meta("mid").is_none(), "once released it is an ordinary recent copy");
        // 탭이 보여 주는 복사본은 한도와 상관없이 남는다
        assert_eq!(s.trim(now, 0, 0, &none), 0);
        assert!(s.meta("new").is_none() && s.meta("live").is_some() && s.meta("live").unwrap().retired.is_none());
        s.retire("live", 5);
        drop(s);
        let s = Store::open(&dir, v).unwrap();
        assert_eq!(s.meta("live").unwrap().retired, Some(5), "the mark survives a restart");
        s.adopt("live");
        assert!(s.meta("live").unwrap().retired.is_none() && s.recent_bytes() == 0);
        assert_eq!(s.trim(u64::MAX, 0, 0, &none), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 바뀐 타일·다른 복사본에서 옮겨 온 타일은 열리지 않는다(패닉 없이 없는 것으로). 다른 키로 연 저장소는 깨진 복사본을 모두 지운다.
    #[test]
    fn tampered_or_foreign_copies_are_dropped() {
        let dir = temp();
        let v = Vault::with_key(&[5; vault::KEY_LEN]);
        let s = Store::open(&dir, v.clone()).unwrap();
        marked_copy(&s, "c1");
        marked_copy(&s, "c2");
        let mut t = fs::read(dir.join("c1/t0")).unwrap();
        let last = t.len() - 1;
        t[last] ^= 1;
        fs::write(dir.join("c1/t0"), &t).unwrap();
        assert!(s.file("c1", "t0").is_none());
        fs::copy(dir.join("c2/text.json"), dir.join("c2/layers.json")).unwrap();
        assert!(s.layers("c2").is_none() && s.text("c2").is_some());
        drop(s);
        let s = Store::open(&dir, Vault::with_key(&[6; vault::KEY_LEN])).unwrap();
        assert!(s.list().is_empty() && !dir.join("c1").exists() && !dir.join("c2").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 암호화 이전 판이 남긴 평문 복사본(색인·타일·글자)은 열 때 모두 지운다. 쓰다 끊긴 옛 임시 파일도 지운다.
    #[test]
    fn plaintext_copies_from_an_older_version_are_removed() {
        let dir = temp();
        fs::create_dir_all(dir.join("old1")).unwrap();
        fs::write(dir.join("old1/t0"), MARKER).unwrap();
        fs::write(dir.join("old1/text.json"), format!("{{\"text\":\"{MARKER}\",\"links\":[]}}")).unwrap();
        let idx: HashMap<String, Meta> = HashMap::from([("old1".to_string(), meta("old1", "T"))]);
        fs::write(dir.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap();
        fs::write(dir.join("index.tmp"), MARKER).unwrap();
        let s = Store::open(&dir, Vault::default()).unwrap();
        assert!(s.list().is_empty() && !dir.join("old1").exists() && !dir.join("index.tmp").exists());
        assert!(files_with(&dir, MARKER.as_bytes()).is_empty());
        assert!(files_with(&dir, b"a.com").is_empty(), "the index was rewritten encrypted");
        // 키가 없는 실행도 평문 복사본은 지운다
        fs::create_dir_all(dir.join("old2")).unwrap();
        fs::write(dir.join("old2/t0"), MARKER).unwrap();
        fs::write(dir.join("index.json"), serde_json::to_vec(&idx).unwrap()).unwrap();
        let _ = Store::open(&dir, Vault::memory_only()).unwrap();
        assert!(files_with(&dir, MARKER.as_bytes()).is_empty() && !dir.join("old2").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 키를 받지 못한 실행: 복사본은 메모리에만 있어 그대로 내줄 수 있고, 디스크에는 아무것도 쓰지 않으며, 이미 있던 암호 복사본은 지우지 않는다.
    #[test]
    fn without_a_key_copies_live_in_memory_and_disk_is_untouched() {
        let dir = temp();
        let v = Vault::with_key(&[8; vault::KEY_LEN]);
        let s = Store::open(&dir, v.clone()).unwrap();
        marked_copy(&s, "kept");
        drop(s);
        let before: Vec<PathBuf> = files_with(&dir, b"TRV1");
        let s = Store::open(&dir, Vault::open(&crate::vault::Unavailable("keychain locked"))).unwrap();
        assert!(!s.persistent() && s.meta("kept").is_none());
        marked_copy(&s, "m1");
        assert_eq!(s.file("m1", "t0").unwrap(), format!("RIFF{MARKER}").into_bytes());
        assert!(s.text("m1").unwrap().text.contains(MARKER));
        assert!(!dir.join("m1").exists() && files_with(&dir, b"TRV1") == before);
        s.delete("m1");
        assert!(s.file("m1", "t0").is_none() && s.meta("m1").is_none());
        drop(s);
        // 키가 돌아오면 옛 복사본이 그대로 열린다
        let s = Store::open(&dir, v).unwrap();
        assert!(s.file("kept", "t0").is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
