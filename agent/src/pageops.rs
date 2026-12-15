//! 페이지 도구(`page.*`): 스냅샷, 클릭, 입력, 키, 선택, 스크롤, 기다리기, 이동, 뒤로, 읽기, 스크린샷, 평가.
//! 요소는 스냅샷이 준 ref(또는 CSS 선택자)로 가리키고, 그 노드의 백엔드 id로 CDP를 부른다.
//! 입력은 신뢰된 마우스·키 이벤트(`Input.*`)로 보낸다. 모든 호출은 그 탭을 "사용 중"으로 표시해 쓰는 동안 동결되지 않게 한다.
use crate::agent::{Agent, EvalCache, b, n, s, until};
use crate::cdpx::{self, call, call_fn, call_fn_with_object, eval_main, frame_tree, object_of, root_loader};
use crate::error::{Kind, Res, RpcError};
use crate::keys;
use crate::refs::{NodeKey, RefError};
use crate::snapshot::{self, FrameDump, Options};
use crate::ui::ActivityKind;
use base64::Engine;
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tabripple_core::cdp::Cdp;

/// 잠든 탭을 명령이 깨웠다는 안내(`mark_woken`).
const WOKEN: &str = "this tab was asleep to save memory and was reloaded to run this command; page state may have changed (form results, opened panels, scroll position, element refs). Check the page again before relying on what you saw earlier.";

/// 명령이 잠든 탭을 깨웠다고 그 명령의 응답에 싣는다: 성공이면 `woken`·`woken_note` 칸(정책이 막은 일을 알리는 `notice`와 달리 실행을 멈출 일이 아니다),
/// 실패면 오류 글 끝에 붙인다(잠들기 전 스냅샷의 요소 번호는 깨운 페이지에서 `stale`이다).
pub(crate) fn mark_woken(r: Res<Value>) -> Res<Value> {
    match r {
        Ok(mut v) => {
            if let Some(o) = v.as_object_mut() {
                o.insert("woken".into(), json!(true));
                o.insert("woken_note".into(), json!(WOKEN));
            }
            Ok(v)
        }
        Err(mut e) => {
            e.message = format!("{} [{WOKEN}]", e.message);
            Err(e)
        }
    }
}

/// 눌러 볼 자리가 가려졌는지 보려고 쓰는 두 노드의 관계(같거나, 조상·자손 관계거나, 같은 그림자 트리 안).
const RELATED: &str = "function(o){const anc=(n)=>{const a=[];for(let i=0;n&&i<200;i++){a.push(n);let p=n.parentNode||n.host;if(!p&&n.defaultView){try{p=n.defaultView.frameElement}catch(e){}}n=p}return a};return this===o||anc(o).includes(this)||anc(this).includes(o)}";

const FOCUS: &str = "function(clear){this.focus();const t=this;if(clear){if(typeof t.select==='function'){try{t.select()}catch(e){}}else if(t.isContentEditable){const r=document.createRange();r.selectNodeContents(t);const s=getSelection();s.removeAllRanges();s.addRange(r)}}else if(typeof t.setSelectionRange==='function'&&typeof t.value==='string'){try{t.setSelectionRange(t.value.length,t.value.length)}catch(e){}}else if(t.isContentEditable){const s=getSelection();s.selectAllChildren(t);s.collapseToEnd()}return document.activeElement===t||t.contains(document.activeElement)}";

/// 누르면 이동하곤 하는 요소인가: 링크 안, 폼 안, 폼에 딸린 요소(`form=` 속성의 제출 단추 등), 단추 안(폼 밖의 단추도: 앱은 저장한 뒤
/// `pushState`로 경로를 바꾸곤 한다). 글자 노드면 그 부모에서, 그림자 트리 안이면 그 호스트 밖까지 본다.
const NAV_PRONE: &str = "function(){for(let e=this.nodeType===1?this:this.parentElement;e;){\
if(e.closest('a[href],area[href],form,[role=link],button,[role=button],input[type=button],input[type=submit],input[type=image]')||e.form)return true;const r=e.getRootNode();e=r&&r.host||null}return false}";

/// 이 요소(iframe)가 편집 영역(contenteditable·designMode, 그림자 트리의 호스트 밖까지) 안에 있는가(`UNTYPED`가 `[hidden]`으로 가리는 자리).
const IN_EDITABLE: &str = "function(){if(this.ownerDocument&&this.ownerDocument.designMode==='on')return true;\
for(let n=this;n;n=n.parentNode||n.host||null)if(n.nodeType===1&&n.isContentEditable)return true;return false}";

/// 초점만 옮기고, 실제로 이 요소(또는 그 안: 그림자 트리·contenteditable의 자식)가 초점을 가졌는지 돌려준다.
const FOCUS_ONLY: &str ="function(){this.focus();const r=this.getRootNode();const a=(r&&r.activeElement)||document.activeElement;return a===this||(!!a&&this.contains(a))}";

const READ_VALUE: &str = "function(){return {v:'value' in this?String(this.value):(this.textContent||''),type:String(this.type||'')}}";

/// `type`이 글을 넣는 동안 칸에 일어난 일을 지켜본다(창의 붙잡기 단계 듣개라 페이지의 듣개보다 먼저 본다).
/// `seen`: input 이벤트가 왔을 때 칸의 값이 넣은 글과 맞았다(그 뒤 페이지가 비웠어도 칸은 글을 받았다).
/// `prevented`: 페이지가 키·beforeinput 이벤트를 막았다. `dom`: 칸 밖의 문서가 바뀌었다(노드·글이 더해지거나 바뀜: 막은 글을 페이지가 제 화면에 옮겼다).
/// `PROBE_PEEK`가 그때까지의 값을 돌려주고(키보드로 넣은 직후, 스크립트로 넣기 전), `PROBE_END`가 듣개와 관찰자를 뗀다.
const PROBE_START: &str = "function(want,clear,key){const t=this,st={seen:false,inputs:0,evs:[],dom:0};\
const val=()=>'value' in t?String(t.value):(t.textContent||'');\
const mine=e=>(e.composedPath?e.composedPath():[e.target]).includes(t);\
const onIn=e=>{if(!mine(e))return;st.inputs++;const v=val();if(clear?v===want:v.includes(want))st.seen=true};\
const onEv=e=>{if(mine(e)&&st.evs.length<4096)st.evs.push(e)};const names=['beforeinput','keydown','keypress','textInput'];\
const count=rs=>{for(const r of rs){if(!(r.target===t||t.contains(r.target)))st.dom++}};\
const mo=new MutationObserver(count);mo.observe(document,{childList:true,characterData:true,subtree:true});\
window.addEventListener('input',onIn,true);for(const n of names)window.addEventListener(n,onEv,true);\
st.peek=()=>{count(mo.takeRecords());return {seen:st.seen,inputs:st.inputs,prevented:st.evs.some(e=>e.defaultPrevented),dom:st.dom>0}};\
st.end=()=>{mo.disconnect();window.removeEventListener('input',onIn,true);for(const n of names)window.removeEventListener(n,onEv,true);return true};\
Object.defineProperty(t,key,{value:st,configurable:true});return true}";

const PROBE_END: &str = "function(key){const st=this[key];if(!st)return null;delete this[key];return st.end()}";

const PROBE_PEEK: &str = "function(key){const st=this[key];return st?st.peek():null}";

/// `type`의 지켜보기를 끝내지 못하고 명령이 끝났을 때(오류·취소) 듣개와 관찰자를 뗀다(`PROBE_END`는 여러 번 불러도 된다).
/// 명령의 요소 핸들은 그때 이미 놓였을 수 있어 요소를 따로 찾아 부른다.
struct ProbeEnd {
    cdp: Cdp,
    session: String,
    backend: i64,
    key: String,
    armed: bool,
}

impl Drop for ProbeEnd {
    fn drop(&mut self) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if !self.armed {
            return;
        }
        let (cdp, session, backend, key) = (self.cdp.clone(), self.session.clone(), self.backend, self.key.clone());
        rt.spawn(async move {
            const GROUP: &str = "tabripple-probe-end";
            if let Ok(r) = cdp.page(&session, "DOM.resolveNode", json!({ "backendNodeId": backend, "objectGroup": GROUP })).await {
                if let Some(oid) = r.pointer("/object/objectId").and_then(Value::as_str) {
                    let args = json!([{ "value": key }]);
                    let _ = cdp.page(&session, "Runtime.callFunctionOn", json!({ "objectId": oid, "functionDeclaration": PROBE_END, "arguments": args, "silent": true })).await;
                }
            }
            let _ = cdp.page(&session, "Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP })).await;
        });
    }
}

const SET_VALUE: &str = "function(v){const d=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(this),'value');if(d&&d.set)d.set.call(this,v);else this.textContent=v;this.dispatchEvent(new Event('input',{bubbles:true}));this.dispatchEvent(new Event('change',{bubbles:true}))}";

const SELECT_OPTION: &str = "function(v,mode){if(this.tagName!=='SELECT')throw new Error('not a <select> element');const o=[...this.options];const lab=(x)=>(x.label||x.textContent||'').trim();let i=-1;if(mode==='index')i=+v;else if(mode==='label')i=o.findIndex(x=>lab(x)===v);else if(mode==='value')i=o.findIndex(x=>x.value===v);else{i=o.findIndex(x=>x.value===v);if(i<0)i=o.findIndex(x=>lab(x)===v)}if(!o[i])throw new Error('no option matching '+JSON.stringify(v)+' (options: '+o.slice(0,12).map(lab).join(' | ')+')');o[i].selected=true;this.dispatchEvent(new Event('input',{bubbles:true}));this.dispatchEvent(new Event('change',{bubbles:true}));return {value:this.value,label:lab(o[i])}}";

/// 요소가 파일 선택칸인지와 그 성질.
const FILE_PROBE: &str = "function(){const t=this;return {file:t.tagName==='INPUT'&&t.type==='file',multiple:!!t.multiple,accept:String(t.accept||''),disabled:!!t.disabled}}";

/// 파일 선택칸이 지금 들고 있는 파일 목록(페이지가 보는 값).
const FILE_READ: &str = "function(){return [...(this.files||[])].map(f=>({name:f.name,size:f.size}))}";

/// 한 번에 올릴 수 있는 파일 수의 상한.
const MAX_UPLOAD_FILES: usize = 50;

/// 같은 출처 iframe까지 훑어 글자·요소를 찾는 식의 머리.
const DOCS: &str = "const docs=[document];for(let i=0;i<docs.length;i++){for(const f of docs[i].querySelectorAll('iframe,frame')){try{if(f.contentDocument)docs.push(f.contentDocument)}catch(e){}}}";

fn text_probe(t: &str) -> String {
    format!("(()=>{{{DOCS}return docs.some(d=>d.body&&d.body.innerText.includes({}))}})()", Value::String(t.into()))
}

/// 선택자에 맞는 요소가 있는가(`visible`이면 그중 하나라도 보이는가). 첫 요소만 보면, 숨은 모바일용 짝이 보이는 데스크톱 단추보다 앞에 있는 페이지에서 끝까지 기다렸다.
/// 보인다는 것은 상자가 있고(`getClientRects`) 계산된 스타일로도 숨지 않은 것이다(`checkVisibility`: 조상의 display:none, content-visibility,
/// 자신의 visibility:hidden). 상자만 보면 자리는 차지하지만 보이지 않는 `visibility:hidden` 요소에서 기다리기가 끝났다.
fn selector_probe(sel: &str, visible: bool) -> String {
    let sel = Value::String(sel.into());
    if visible {
        format!(
            "(()=>{{{DOCS}return docs.some(d=>[...d.querySelectorAll({sel})].some(e=>e.getClientRects().length>0&&(typeof e.checkVisibility!=='function'||e.checkVisibility({{visibilityProperty:true}}))))}})()"
        )
    } else {
        format!("(()=>{{{DOCS}return docs.some(d=>!!d.querySelector({sel}))}})()")
    }
}

/// 페이지에 입력(`Input.*`)·사용자 활성화(`userGesture` 평가)를 남기거나 이벤트를 보내는 페이지 도구인가. 이 도구만 컨트롤러의 에이전트 동작 장부에 적는다
/// (`Controller::agent_acting`). 읽기·스크린샷·기다리기·이동은 페이지에 활성화를 남기지 않는다.
pub(crate) fn makes_input(method: &str) -> bool {
    matches!(method, "page.click" | "page.type" | "page.press" | "page.select" | "page.scroll" | "page.eval" | "page.upload")
}

fn truncate_chars(t: &str, max: usize) -> (String, bool) {
    if t.chars().count() <= max {
        return (t.to_string(), false);
    }
    (t.chars().take(max).collect(), true)
}

/// `read`가 본문 읽기 밖에서 더 보는 것(`Agent::read_extras`).
struct ReadExtras {
    content_type: Option<String>,
    frames: Vec<FrameText>,
    /// 읽지 못하고 넘긴 프레임 수(시간·개수 한도에 걸렸거나, 답하지 않았거나, 보이는지·어느 사이트인지 확인하지 못했다).
    unread: usize,
    /// 정책으로 뺀 프레임 수(에이전트 탭이 갈 수 없는 주소, 사용자 탭에서 숨기는 사이트).
    withheld: usize,
    /// 돌려줄 글자 범위가 이미 차서 뒤의 프레임은 보지 않았다(다음 offset으로 읽으면 읽는다).
    pending: bool,
    /// 프레임 글의 합이 상한(`MAX_FRAME_TEXT_CHARS`)에 닿아 잘렸다.
    cut: bool,
    /// 담은 프레임 중 로그인 허용 사이트의 문서가 있다(부른 쪽이 유출 잠금을 건다).
    login_site: bool,
    /// 이어 읽기인데 지난번에 담은 프레임을 이번에 담지 못했다: 지금 offset 앞의 글이 지난번과 다를 수 있다.
    shifted: bool,
}

/// `read`가 한 탭에서 iframe 글을 이어 붙인 차례(`State::read_layouts`). 같은 문서(`top_loader`)를 이어 읽을 때 이 차례를 먼저 지킨다.
pub(crate) struct ReadLayout {
    top_loader: String,
    /// 담은 프레임 id(담은 차례).
    emitted: Vec<String>,
}

/// 프레임 `id`부터 최상위까지 모든 프레임이 `now`(세션마다 지금의 프레임 트리)에서도 승인할 때(`map`)와 같은 로더·주소인가.
/// 사슬을 모르거나 한 세션의 지금 트리가 없으면 아니라고 본다.
fn chain_unchanged(map: &FrameMap, id: &str, now: &std::collections::HashMap<String, Vec<cdpx::FrameNode>>) -> bool {
    frame_chain(&map.nodes, id).is_some_and(|chain| {
        chain.iter().all(|n| map.home.get(&n.id).and_then(|s| now.get(s)).is_some_and(|list| list.iter().any(|c| c.id == n.id && c.loader == n.loader && c.url == n.url)))
    })
}

/// 주소에서 `#조각`을 뗀다(CDP의 프레임 주소에는 조각이 없다).
fn without_fragment(u: &str) -> &str {
    u.split('#').next().unwrap_or(u)
}

/// 탭의 프레임들과 각 프레임이 사는 세션, 그리고 한 번 읽는 동안 모은 것(격리된 세계, 보이는지, 품은 iframe 요소). `Agent::frame_map`.
#[derive(Default)]
struct FrameMap {
    nodes: Vec<cdpx::FrameNode>,
    home: std::collections::HashMap<String, String>,
    /// 최상위 문서를 뺀 프레임 id(최상위 세션의 트리 차례, 그다음 다른 프로세스 iframe 세션들).
    cands: Vec<String>,
    /// 프레임 트리를 읽지 못한 다른 프로세스 iframe 세션 수(그 안의 프레임은 모른다).
    unread_sessions: usize,
    worlds: std::collections::HashMap<String, i64>,
    shown: std::collections::HashMap<String, bool>,
    owners: std::collections::HashMap<String, (String, i64)>,
}

/// 스냅샷이 iframe에서 담지 못한 것(`Agent::collect_dumps`).
#[derive(Default)]
struct SnapFrames {
    /// 답하지 않았거나 시간·개수 한도에 걸렸거나 확인하지 못한 iframe 수.
    unread: usize,
    /// 사이트 규칙이 뺀 iframe 수.
    withheld: usize,
    /// 담은 iframe 중 로그인 허용 사이트의 문서가 있다.
    login_site: bool,
    /// iframe을 묻는 기한(비밀 칸 찾기도 이 기한을 쓴다).
    deadline: Option<Instant>,
    /// 프레임을 고를 때의 지도(승인한 문서의 로더·주소). 비밀 칸까지 찾은 뒤 문서가 그대로인지 볼 때 쓴다.
    map: FrameMap,
}

/// 프레임 하나를 어떻게 다룰까(`Agent::frame_verdict`).
enum FrameVerdict {
    /// 내용을 돌려줘도 된다. `login`: 로그인 허용 사이트의 문서다(돌려주면 유출 잠금을 건다).
    Take { login: bool },
    /// 보이지 않거나 브라우저의 프레임이다: 알리지 않고 넘긴다.
    Skip,
    /// 사이트 규칙이 뺀다.
    Withheld,
    /// 보이는지·어느 사이트인지 확인하지 못했다.
    Unread,
}

/// `snapshot`이 iframe의 접근성 트리를 받는 데 기다리는 시간: 호출 하나와 iframe 모두를 합친 상한(ms). 트리는 글보다 무거워 `read`보다 길다.
const SNAPSHOT_FRAME_CALL_MS: u64 = 3_000;
const SNAPSHOT_FRAME_BUDGET_MS: u64 = 8_000;

/// `read`가 iframe을 읽는 데 기다리는 시간: CDP 호출 하나와 모두 합친 상한(ms). 느린 iframe 하나가 `read`(와 `web_read`의 fallback)를 묶지 않게 한다.
const FRAME_CALL_MS: u64 = 1_500;
const FRAME_READ_BUDGET_MS: u64 = 4_000;

/// iframe 요소가 부모 문서에서 보이는가: 계산된 스타일(자신과 조상의 display·opacity, 자신의 visibility), 넓이, 문서 안의 자리,
/// 넘친 부분을 자르는 조상(overflow:hidden·clip) 밖으로 밀려나지 않았는가.
const FRAME_OWNER_SHOWN: &str = "function(){const e=this;\
if(typeof e.checkVisibility==='function'&&!e.checkVisibility({opacityProperty:true,visibilityProperty:true}))return false;\
const s=getComputedStyle(e);if(s.visibility!=='visible'||s.display==='none'||Number(s.opacity)===0)return false;\
const r=e.getBoundingClientRect();if(r.width<2||r.height<2)return false;\
const d=document.documentElement,W=Math.max(d.scrollWidth,innerWidth),H=Math.max(d.scrollHeight,innerHeight),L=r.left+scrollX,T=r.top+scrollY;\
if(L+r.width<=0||T+r.height<=0||L>=W||T>=H)return false;\
for(let a=e.parentElement||(e.getRootNode()&&e.getRootNode().host);a&&a!==d;a=a.parentElement||(a.getRootNode()&&a.getRootNode().host)){\
const c=getComputedStyle(a);if(['hidden','clip'].includes(c.overflowX)||['hidden','clip'].includes(c.overflowY)){const q=a.getBoundingClientRect();\
if(Math.min(r.right,q.right)-Math.max(r.left,q.left)<2||Math.min(r.bottom,q.bottom)-Math.max(r.top,q.top)<2)return false}}\
return true}";

/// `fut`를 `deadline`까지, 길어도 `FRAME_CALL_MS` 동안만 기다린다. 넘기거나 실패하면 None.
async fn within<T>(deadline: Instant, fut: impl std::future::Future<Output = Res<T>>) -> Option<T> {
    within_for(deadline, FRAME_CALL_MS, fut).await
}

/// `limit`이 있으면 `within_for`처럼 기한까지만, 없으면 CDP 호출 한도까지 기다린다. 실패하면 None.
async fn bounded<T>(limit: Option<Instant>, max_ms: u64, fut: impl std::future::Future<Output = Res<T>>) -> Option<T> {
    match limit {
        Some(d) => within_for(d, max_ms, fut).await,
        None => fut.await.ok(),
    }
}

/// `within`과 같되 호출 하나의 상한을 `max_ms`로 정한다.
async fn within_for<T>(deadline: Instant, max_ms: u64, fut: impl std::future::Future<Output = Res<T>>) -> Option<T> {
    let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(max_ms));
    if left.is_zero() {
        return None;
    }
    tokio::time::timeout(left, fut).await.ok()?.ok()
}

/// 프레임 `frame`(세션 `sess`)에 `read`용 격리된 세계를 만들고(한 번 읽는 동안 한 번만) 그 실행 문맥 id를 돌려준다.
async fn read_world(cdp: &Cdp, sess: &str, frame: &str, worlds: &mut std::collections::HashMap<String, i64>, deadline: Instant) -> Option<i64> {
    if let Some(c) = worlds.get(frame) {
        return Some(*c);
    }
    let ctx = create_world(cdp, sess, frame, deadline).await?;
    worlds.insert(frame.to_string(), ctx);
    Some(ctx)
}

/// 프레임 `frame`(세션 `sess`)에 `read`용 격리된 세계를 새로 만들어 그 실행 문맥 id를 돌려준다.
async fn create_world(cdp: &Cdp, sess: &str, frame: &str, deadline: Instant) -> Option<i64> {
    let w = within(deadline, call(cdp, sess, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": "tabripple-read" }))).await?;
    w.get("executionContextId").and_then(Value::as_i64)
}

/// 프레임 `frame`을 품은 iframe 요소(부모 프레임의 세션 `sess`, 그 격리된 세계 `ctx`)의 백엔드 id와, 그 요소가 부모 문서에서 보이는가(`FRAME_OWNER_SHOWN`).
async fn owner_shown(cdp: &Cdp, sess: &str, frame: &str, ctx: i64, deadline: Instant) -> Option<(i64, bool)> {
    let owner = within(deadline, call(cdp, sess, "DOM.getFrameOwner", json!({ "frameId": frame }))).await?.get("backendNodeId").and_then(Value::as_i64)?;
    let obj = within(deadline, call(cdp, sess, "DOM.resolveNode", crate::cdpx::grouped(sess, json!({ "backendNodeId": owner, "executionContextId": ctx })))).await?;
    let obj = obj.pointer("/object/objectId").and_then(Value::as_str)?.to_string();
    let vis = within(deadline, call_fn(cdp, sess, &obj, FRAME_OWNER_SHOWN, &[])).await? == json!(true);
    Some((owner, vis))
}

/// `frame`부터 최상위 프레임까지(자기 자신이 먼저). 프레임이나 그 조상 하나라도 `nodes`에 없으면 None. 고리가 있어도 끝난다.
fn frame_chain<'a>(nodes: &'a [cdpx::FrameNode], frame: &str) -> Option<Vec<&'a cdpx::FrameNode>> {
    let mut out = Vec::new();
    let mut cur = frame;
    for _ in 0..64 {
        let n = nodes.iter().find(|n| n.id == cur)?;
        out.push(n);
        match n.parent.as_deref() {
            Some(p) => cur = p,
            None => return Some(out),
        }
    }
    None
}

/// 여러 프레임이 함께 기다리는, 한 번만 묻는 물음(`collect_dumps`).
type Memo<'a, T> = futures_util::future::Shared<futures_util::future::BoxFuture<'a, Option<T>>>;

/// 브라우저의 프레임(PDF 보기 같은 chrome-extension: 등)인가: 읽지 않고 소리 없이 뺀다.
fn browser_ui_frame(chain: &[&cdpx::FrameNode]) -> bool {
    ["chrome-extension:", "chrome:", "devtools:"].iter().any(|p| chain[0].url.starts_with(p))
}

/// 프레임 사슬(`frame_chain`)에서 정책을 볼 주소들: 각 프레임의 문서 주소(빈 문서 `about:`·`javascript:`는 만든 쪽을 이어받으므로 빼고),
/// 브라우저가 알려 준 http(s) 보안 출처, `blob:` 주소의 안쪽 출처. 위 프레임까지 모두 보므로 어느 사이트가 글을 만들었든 걸린다
/// (`data:` 문서·샌드박스 프레임처럼 출처가 불투명해도 그 문서를 넣은 부모와 그 문서를 내준 주소가 들어 있다).
fn frame_policy_urls(chain: &[&cdpx::FrameNode]) -> Vec<String> {
    fn web_origin(s: &str) -> Option<String> {
        let u = url::Url::parse(s.trim()).ok()?;
        (matches!(u.scheme(), "http" | "https") && u.host_str().is_some()).then(|| format!("{}/", u.origin().ascii_serialization()))
    }
    let mut out: Vec<String> = Vec::new();
    let mut add = |u: String| {
        if !out.contains(&u) {
            out.push(u);
        }
    };
    for n in chain {
        let url = n.url.trim();
        let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
        if !url.is_empty() && !matches!(scheme.as_str(), "about" | "javascript") {
            add(url.to_string());
        }
        if let Some(o) = url.strip_prefix("blob:").and_then(web_origin) {
            add(o);
        }
        if let Some(o) = web_origin(&n.origin) {
            add(o);
        }
    }
    out
}

struct FrameText {
    url: String,
    title: String,
    text: String,
}

/// `read`가 iframe에서 담는 프레임 수와 글자 수의 상한(모든 프레임을 합쳐).
const MAX_READ_FRAMES: usize = 40;
const MAX_FRAME_TEXT_CHARS: usize = 2_000_000;

/// 이동한 문서가 어디까지 왔는가(`Agent::navigate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ready {
    /// 시간 안에 새 문서를 읽을 수 있게 되지 않았다(아직 이동 중).
    Loading,
    /// 문서는 다 읽혔고(DOMContentLoaded) 이미지 같은 하위 자원이 아직 오는 중이다: 읽고 조작할 수 있다.
    Interactive,
    /// 로드가 끝났다(load 이벤트).
    Complete,
}

impl Ready {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Ready::Loading => "loading",
            Ready::Interactive => "interactive",
            Ready::Complete => "complete",
        }
    }
}

/// 문서가 어디까지 왔는가(`Agent::wait_ready`): `complete`, DOMContentLoaded가 끝났으면(지연·모듈 스크립트가 돈 뒤) `parsed`, 아니면 `readyState`.
/// 탐색 시간 기록(`domContentLoadedEventEnd`)은 문서마다 따로라 앞 문서의 값이 섞이지 않는다.
const READY_PROBE: &str = "(()=>{const s=document.readyState;if(s==='complete')return s;\
const n=performance.getEntriesByType('navigation')[0];return n&&n.domContentLoadedEventEnd>0?'parsed':s})()";

/// 주 프레임의 이 알림이 지금 문서(`loader`)를 떠나 다른 문서로 가는 이동의 시작인가(같은 문서 안의 이동은 아니다).
/// 새 이동의 로더를 싣는 `Page.frameStartedNavigating`만 본다(`frameRequestedNavigation`은 같은 문서 안의 이동과 가르지 못한다).
fn starts_new_document(ev: &tabripple_core::cdp::Event, loader: Option<&str>) -> bool {
    ev.method == "Page.frameStartedNavigating"
        && !matches!(ev.params.get("navigationType").and_then(Value::as_str), Some("sameDocument" | "historySameDocument"))
        && ev.params.get("loaderId").and_then(Value::as_str).is_some_and(|l| Some(l) != loader)
}

/// 문서를 읽을 수 있게 된 뒤 로드가 끝나기를 더 기다리는 시간(ms). 보통 페이지는 그 안에 끝나 `loaded`로 알리고, 느린 자원이 있는 페이지는 기다리지 않는다.
const READY_GRACE_MS: u64 = 300;

/// 동작 뒤 이동이 시작되기를 기다리는 시간(ms, `Agent::settle`): 아무 알림이 없을 때, 그리고 페이지가 이동·새 창을 요청했을 때.
const SETTLE_GRACE_MS: u64 = 150;
const SETTLE_REQUESTED_MS: u64 = 600;
/// 탭 문서가 이동하기 시작했거나 이동을 요청했거나 불러오기를 멈췄다는 알림(`Agent::settle`이 이것을 받으면 다시 본다).
const SETTLE_EVENTS: &[&str] = &[
    "Page.frameRequestedNavigation",
    "Page.frameStartedNavigating",
    "Page.frameStartedLoading",
    "Page.frameStoppedLoading",
    "Page.frameNavigated",
    "Page.navigatedWithinDocument",
    "Page.windowOpen",
];

/// `scroll`이 고른 안쪽 영역을 쥐는 객체 묶음(끝나면 놓는다).
const SCROLL_GROUP: &str = "tabripple-scroll";
/// `scroll`이 움직이고 자리를 알리는 대상(`scroller()`): 창이 스크롤하면 null(창), 아니면 안쪽에서 스크롤하는 요소. 화면 한가운데의 요소에서
/// 위로 올라가며 처음 만나는 스크롤 요소, 없으면 화면에 가장 넓게 보이는 스크롤 요소다(앱 화면처럼 문서는 고정하고 안쪽 영역이 스크롤하는 페이지).
/// 예전에는 늘 창의 자리를 알려 그런 페이지에서 "0 of 0 (top) (bottom)"이라 했고 top·bottom이 아무것도 하지 않았다.
const SCROLLER: &str = "const scroller=()=>{const d=document.documentElement,b=document.body,st=e=>e?getComputedStyle(e).overflowY:'',lock=v=>v==='hidden'||v==='clip';\
if(d.scrollHeight-innerHeight>1&&!lock(st(d))&&!lock(st(b)))return null;\
const can=e=>e.scrollHeight-e.clientHeight>1&&e.clientHeight>0&&/(auto|scroll|overlay)/.test(st(e));\
for(let e=document.elementFromPoint(innerWidth/2,innerHeight/2);e&&e!==d;e=e.parentElement||e.getRootNode().host||null)if(can(e))return e;\
let best=null,area=0;for(const e of document.querySelectorAll('*')){if(!can(e))continue;const r=e.getBoundingClientRect();\
const a=Math.max(0,Math.min(r.right,innerWidth)-Math.max(r.left,0))*Math.max(0,Math.min(r.bottom,innerHeight)-Math.max(r.top,0));if(a>area){area=a;best=e}}return best};";

/// 사용자가 쓰던 값을 뺀 문서 글(`untyped()`: `{text, links}`). `innerText`에는 입력칸·글 상자의 값이 들지 않는다. 편집 영역(contenteditable,
/// designMode, 열린 shadow root 안까지)은 자리째 `[hidden]` 하나로 바꾼다: 편집 영역을 품은 요소들만 직접 걸어(보이는 자식마다 줄바꿈 수를 매겨
/// `innerText`처럼 잇는다) 그 밖의 요소는 그대로 `innerText`로 읽는다. 예전에는 편집 영역의 글과 같은 글을 문서 전체에서 지워, 한 글자짜리 초안이
/// 그 글자를 모두 지우고 초안과 같은 이름의 공개 링크·글도 지웠다.
/// `untyped(true)`면 같은 걸음에서 본 문서의 링크도 모은다(`links`, `links_total`): 편집 영역 밖이고 편집 영역을 품지 않은(그 글에 초안이 든다)
/// 보이는 `a[href]`만, 코어의 링크 목록처럼
/// (`layers::extract_with`) `javascript:`·빈 주소와 글이 없는 링크는 빼고 주소와 글이 같은 것은 하나로, 글은 160자까지, `LINK_CAP`개까지 담고 수는 끝까지 센다.
/// 편집 영역 안의 링크는 요소로 가른다: 예전에는 화면 글자 상자로 모은 코어의 목록에서 주소·글이 같은 것을 따로 읽어 지워, 두 번 읽는 사이 바뀐 초안의
/// 링크나 글을 잇는 방식이 달라 어긋난 링크가 남았다. 격리된 세계에서 부른다.
const UNTYPED: &str = "const untyped=(wl)=>{const b=document.body;if(!b)return {text:'',links:[],links_total:0};const roots=[],anchors=[];\
const walk=r=>{for(const e of r.querySelectorAll('*')){if(e.isContentEditable&&!(e.parentElement&&e.parentElement.isContentEditable))roots.push(e);\
if(e.localName==='a'&&e.hasAttribute('href')&&typeof e.href==='string')anchors.push(e);if(e.shadowRoot)walk(e.shadowRoot)}};walk(document);\
const set=new Set(roots),up=n=>n.parentNode||n.host||null,inRoot=n=>{for(;n;n=up(n))if(set.has(n))return true;return false};\
const anc=new Set();for(const r of roots)for(let n=up(r);n&&!anc.has(n);n=up(n))anc.add(n);\
const out=[],kids=e=>e.shadowRoot?[e.shadowRoot]:e.localName==='slot'&&e.assignedNodes().length?e.assignedNodes():e.childNodes;\
const emit=n=>{if(n.nodeType===3){const cs=n.parentElement&&getComputedStyle(n.parentElement);if(cs&&cs.visibility!=='visible')return;\
const pre=!!cs&&/^(pre|pre-wrap|break-spaces)$/.test(cs.whiteSpace);out.push({t:pre?n.data:n.data.replace(/[\\t\\n\\r ]+/g,' '),soft:!pre});return}\
if(n.nodeType===11){for(const c of n.childNodes)emit(c);return}if(n.nodeType!==1)return;const cs=getComputedStyle(n);if(cs.display==='none')return;\
if(n.localName==='br'){out.push({t:'\\n'});return}if(n.localName==='input'||n.localName==='textarea')return;\
const k=n.localName==='p'?2:/^(inline|contents|table-cell)/.test(cs.display)?0:1;out.push(k);\
if(set.has(n)){if((n.innerText||n.textContent||'').trim())out.push({t:'[hidden]'})}\
else if(anc.has(n)||cs.display==='contents'||n.localName==='slot'){for(const c of kids(n))emit(c)}\
else if(n instanceof HTMLElement)out.push({t:n.innerText});out.push(k);if(cs.display==='table-cell')out.push({t:'\\t'})};\
let text='';if(inRoot(b)){text=(b.innerText||'').trim()?'[hidden]':''}else{emit(b);let br=0;\
for(const x of out){if(typeof x==='number'){br=Math.max(br,x);continue}let t=x.t;if(!t)continue;\
if(br&&text){text=text.replace(/ +$/,'');const have=text.length-text.replace(/\\n+$/,'').length;text+='\\n'.repeat(Math.max(0,br-have))}br=0;\
if(x.soft&&(!text||/[\\n ]$/.test(text)))t=t.replace(/^ +/,'');text+=t}text=text.replace(/\\s+$/,'')}\
const links=[],seen=new Set();let total=0;if(wl)for(const a of anchors){if(inRoot(a)||anc.has(a))continue;const h=a.getAttribute('href');\
if(!h||/^\\s*javascript:/i.test(h)||!a.getClientRects().length)continue;const t=(a.innerText||'').replace(/\\s+/g,' ').trim();if(!t)continue;\
const k=a.href+'\\n'+t;if(seen.has(k))continue;seen.add(k);total++;if(links.length<LINK_CAP)links.push({href:a.href,text:Array.from(t).slice(0,160).join('')})}\
return {text,links,links_total:total}};";

/// 사용자가 쓰던 값을 뺀 최상위 문서(`UNTYPED`의 `untyped(true)`).
#[derive(serde::Deserialize)]
struct Untyped {
    text: String,
    /// 편집 영역 밖의 링크(`LINK_CAP`개까지).
    links: Vec<UntypedLink>,
    /// 중복을 뺀 그런 링크 전체의 수.
    links_total: usize,
}

#[derive(serde::Deserialize)]
struct UntypedLink {
    href: String,
    text: String,
}

/// 동작 전의 최상위 문서 로더와 주소와 불러오는 중이었는가, 그리고 동작 전부터 받기 시작한 브라우저 알림(`Agent::before`, `Agent::settle`).
struct Before {
    loader: Option<String>,
    url: Option<String>,
    /// 동작 전에 이미 불러오는 중이었다(`open`이 하위 자원을 기다리지 않고 돌아온 뒤): 그 표시는 동작이 시작한 이동이 아니다.
    loading: bool,
    events: tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>,
}

/// 해결된 요소: 노드를 가진 세션과 백엔드 id.
pub(crate) struct Target {
    pub session: String,
    pub backend: i64,
    /// 이 노드를 가진 프레임(스냅샷 번호로 가린 요소만 안다). 선택자로 가린 요소는 최상위 문서에 있으므로 None.
    pub frame: Option<String>,
    pub role: String,
    pub name: String,
}

/// 파일 선택 창 가로채기를 켠 동안 쥐는 표. 가로채기가 남으면 사용자가 나중에 손으로 고르는 파일 선택 창이 뜨지 않고 삼켜진다.
/// 끝나면 `end`가 끄고(끈 것을 기다린다), 호출이 도중에 버려지면(대화 상자가 떠서 취소된 때 등) 떨어질 때 따로 일을 띄워 끈다.
pub(crate) struct ChooserIntercept {
    pub cdp: Cdp,
    pub session: String,
    /// 아직 꺼지지 않았다.
    pub on: bool,
}

impl ChooserIntercept {
    const OFF: &'static str = "Page.setInterceptFileChooserDialog";

    async fn end(mut self) {
        self.on = false;
        let _ = call(&self.cdp, &self.session, Self::OFF, json!({ "enabled": false })).await;
    }
}

impl Drop for ChooserIntercept {
    fn drop(&mut self) {
        if !self.on {
            return;
        }
        // 떨어지는 자리에서는 기다릴 수 없다: 끄는 호출은 따로 보낸다(탭이 대화 상자로 멈춰 있으면 풀린 뒤에 처리된다)
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (cdp, session) = (self.cdp.clone(), self.session.clone());
        rt.spawn(async move {
            let _ = call(&cdp, &session, Self::OFF, json!({ "enabled": false })).await;
        });
    }
}

impl Agent {
    pub(crate) async fn page_op(&self, method: &str, p: &Value) -> Res<Value> {
        let tab = self.resolve_tab(p)?;
        // 보이지 않는 사용자 탭(설정, 시크릿, no-store 문서, 민감 사이트)은 없는 탭처럼 다룬다
        self.check_visible(&tab).await?;
        self.check_isolation(&tab)?;
        // 대화 상자는 보기만 하는 `list`가 아니면 조작이다
        let controls = match method {
            "page.click" | "page.type" | "page.press" | "page.select" | "page.scroll" | "page.goto" | "page.back" | "page.eval" | "page.upload" => true,
            "page.dialog" => s(p, "action").is_some_and(|a| a != "list"),
            _ => false,
        };
        if controls {
            self.check_control(&tab)?;
        }
        let user_tab = self.is_user_tab(&tab);
        // 작업공간의 탭이면 로그인 허용 사이트의 변화(빠진 허용은 지우고 새 허용은 넣는다)를 먼저 맞춘다
        let ws = self.state.lock().unwrap().agent_tabs.get(&tab).cloned().flatten();
        if let Some(ws) = ws {
            self.sync_logins(&ws, None).await;
        }
        let r = if method == "page.dialog" {
            // 대화 상자에 답하는 일은 탭 잠금을 기다리지 않는다: 막힌 호출이 잠금을 쥔 채 대화 상자를 기다리고 있을 수 있다
            self.note_used(&tab);
            self.touch(&tab);
            self.op_dialog(&tab, p).await
        } else {
            self.page_op_on(&tab, method, p, user_tab).await
        };
        if user_tab && r.is_ok() {
            // 그 사이 사용자가 민감한 곳으로 옮겼으면 결과를 버린다(읽는 동안의 이동은 다시 확인해 막는다)
            self.check_visible(&tab).await?;
            if matches!(method, "page.snapshot" | "page.read" | "page.screenshot" | "page.wait") {
                self.taint("an agent read a user tab");
            }
        } else if !user_tab && r.is_ok() && matches!(method, "page.snapshot" | "page.read" | "page.screenshot" | "page.wait") {
            let ws = self.workspace_of_tab(&tab);
            if ws.is_some_and(|w| self.profile_of(&w).is_some()) {
                // 이름 붙은 프로필의 작업공간: 그 프로필의 로그인으로 그린 페이지일 수 있다
                self.taint("an agent read a page in a workspace with a browser profile");
            } else if !self.settings().isolated() {
                // 작업공간이 사용자의 프로필을 같이 쓰면(기본) 에이전트 탭이 읽는 페이지도 로그인한 내용일 수 있다
                self.taint("an agent read a page in a workspace that shares the user's profile");
            }
        }
        r
    }

    async fn page_op_on(&self, tab: &str, method: &str, p: &Value, user_tab: bool) -> Res<Value> {
        let tab = tab.to_string();
        let _guard = self.lock_tab(&tab).await;
        // 호출이 진행되는 내내(오래 기다리는 중에도) 이 탭을 동결하지 않는다: 끝나면 갱신이 멈추고 쉬는 시간을 센다
        let beat = self.in_flight(&tab);
        self.note_used(&tab);
        // 다시 보기 전에 이동 알림을 받기 시작한다(다시 본 뒤 확정된 이동을 놓치지 않게, `until_settings`)
        let nav = self.ctl.cdp().subscribe();
        // 잠금을 기다리는 동안 사용자가 이 탭을 다른 곳(크롬 설정 화면, 민감 사이트 등)으로 옮겼을 수 있다: 지금 문서로 정책을 다시 본다
        if let Err(e) = self.recheck_target(&tab, user_tab).await {
            drop(beat);
            self.touch(&tab);
            return Err(e);
        }
        // 대화 상자가 떠 있으면 페이지가 멈춰 있어 무엇을 해도 끝나지 않는다: 이유를 알린다
        if let Some(d) = self.dialog_of(&tab) {
            return Err(d.blocked_error(&tab, None));
        }
        // 페이지에 입력이나 사용자 활성화를 남길 수 있는 동작이면(누르기·입력·키·고르기·스크롤·평가·올리기) 보내기 전에 에이전트가 이 탭에서 동작하는 중이라고
        // 컨트롤러에 적는다: 크롬 설정 화면의 탭리플 칸은 그동안과 그 뒤 잠시 사용자 활성화를 사용자의 것으로 치지 않는다(`chrome_settings`).
        // 읽기·기다리기와 다시 보기에서 거절된 동작은 적지 않는다(사용자가 그 탭에서 하는 진짜 누르기를 막지 않게). 다시 본 뒤 여기까지의 틈에 확정된 이동은
        // 아래 감시가 먼저 본다(미리 받기 시작한 알림을 먼저 살핀다)
        let _acting = makes_input(method).then(|| self.ctl.agent_acting(&tab));
        // 동작하는 동안(오래 기다리는 중에도) 이 탭이 설정 화면으로 옮겨 가면 곧바로 그만둔다: 설정 화면의 문서를 읽거나 거기에 입력을 보내지 않는다
        let r = tokio::select! {
            biased;
            e = self.until_settings(nav, &tab, user_tab) => Err(e),
            r = self.unless_blocked(&tab, method.trim_start_matches("page."), self.run_op(&tab, method, p, user_tab)) => r,
        };
        drop(beat);
        // 동작이 페이지를 정책 밖의 주소로 보냈으면(blob: 이동 등) 되돌린다. 감시 작업보다 먼저 응답이 나가는 틈이 없도록 여기서도 확인한다
        self.enforce_now(&tab).await;
        self.touch(&tab);
        r
    }

    /// 이 탭의 주 프레임이 설정 화면(탭리플, 크롬 `chrome://settings`)으로 옮겨 가면 그 오류로 끝난다(브라우저의 대상 정보 바뀜 알림, `Target.targetInfoChanged`).
    /// 알림을 놓쳤으면(`Lagged`) 브라우저에서 주소를 새로 읽는다. 사용자 탭이면 없는 탭과 같은 오류다.
    async fn until_settings(&self, mut nav: tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>, tab: &str, user_tab: bool) -> RpcError {
        use tokio::sync::broadcast::error::RecvError;
        let refused = || {
            tabripple_core::trace::log("agent: stopped an operation: the tab moved to a settings page");
            if user_tab {
                RpcError::not_found(format!("no tab with id {:?}; list them with tabs", &tab[..tab.len().min(8)]))
            } else {
                RpcError::denied("the TabRipple settings page is for the user only; no setting allows an agent to open it")
            }
        };
        loop {
            let url = match nav.recv().await {
                Ok(ev) if ev.session.is_none() && ev.method == "Target.targetInfoChanged" => {
                    let info = ev.params.get("targetInfo");
                    let id = info.and_then(|i| i.get("targetId")).and_then(Value::as_str).unwrap_or("");
                    if id != tab && self.ctl.current_id(tab) != id {
                        continue;
                    }
                    info.and_then(|i| i.get("url")).and_then(Value::as_str).map(String::from)
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => match self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": self.ctl.current_id(tab) })).await {
                    Ok(r) => r.pointer("/targetInfo/url").and_then(Value::as_str).map(String::from),
                    Err(_) => None,
                },
                Err(RecvError::Closed) => return std::future::pending().await,
            };
            if url.as_deref().is_some_and(crate::urlcheck::is_settings_url) {
                return refused();
            }
        }
    }

    /// 탭 잠금을 쥔 뒤, 동작을 보내기 직전에 이 탭의 지금 문서가 여전히 에이전트가 다뤄도 되는 곳인지 본다(`page_op`의 첫 검사는 잠금을 기다리기 전이다).
    /// 주소는 브라우저에서 새로 읽는다(탭 표의 값은 이동 직후에 늦을 수 있다. 브라우저의 값은 사용자가 주소창에서 시작한 이동이면 아직 끝나지 않았어도 그 주소다).
    /// - 설정 화면(탭리플, 크롬 `chrome://settings`)이면 어떤 탭이든 거절한다(`urlcheck::is_settings_url`).
    /// - 사용자 탭은 처음과 같은 검사(`check_visible`: 시크릿·숨길 사이트·문서 종류)를 다시 한다.
    /// - 에이전트 탭은 확정된 주소의 정책(`urlcheck::check_committed`)을 다시 본다(동결 화면은 뺀다).
    pub(crate) async fn recheck_target(&self, tab: &str, user_tab: bool) -> Res<()> {
        let fresh = match self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": tab })).await {
            Ok(r) => r.pointer("/targetInfo/url").and_then(Value::as_str).map(String::from),
            Err(_) => None,
        };
        let table = self.view(tab).map(|v| v.url);
        let hidden = || RpcError::not_found(format!("no tab with id {:?}; list them with tabs", &tab[..tab.len().min(8)]));
        if fresh.iter().chain(table.iter()).any(|u| crate::urlcheck::is_settings_url(u)) {
            tabripple_core::trace::log("agent: refused an operation: the tab moved to a settings page while the operation waited");
            return Err(if user_tab { hidden() } else { RpcError::denied("the TabRipple settings page is for the user only; no setting allows an agent to open it") });
        }
        if user_tab {
            return self.check_visible(tab).await;
        }
        if let Some(u) = fresh.as_deref().filter(|u| !self.ctl.is_frozen_url(u)) {
            crate::urlcheck::check_committed(u, &self.settings()).map_err(RpcError::denied)?;
        }
        Ok(())
    }

    /// 페이지 명령 하나. 명령이 만든 요소 핸들은 끝나면(성공·오류·취소) 모두 놓는다(`cdpx::with_objects`).
    /// 명령 future는 힙에 둔다: 묶음 한 겹이 더해져 디버그 빌드에서 프로필 작업공간 시험의 스택이 넘쳤다.
    async fn run_op(&self, tab: &str, method: &str, p: &Value, user_tab: bool) -> Res<Value> {
        crate::cdpx::with_objects(self.ctl.cdp(), Box::pin(self.run_op_scoped(tab, method, p, user_tab))).await
    }

    async fn run_op_scoped(&self, tab: &str, method: &str, p: &Value, user_tab: bool) -> Res<Value> {
        // 페이지를 읽는 일도 사용자에게 보이는 동작이다(동결 탭의 복사본 읽기는 페이지를 건드리지 않으므로 빼고)
        let reading = match method {
            "page.read" => !self.view(tab).is_some_and(|v| v.frozen),
            "page.snapshot" | "page.screenshot" => true,
            _ => false,
        };
        if reading {
            self.note_activity(tab, ActivityKind::Read, p, None);
        }
        if method == "page.read" {
            return self.op_read(tab, p, user_tab).await;
        }
        let asleep = self.view(tab).is_some_and(|v| v.frozen);
        let top = self.live_session(tab).await?;
        let r = match method {
            "page.snapshot" => self.op_snapshot(tab, &top, p, user_tab).await,
            "page.click" => self.op_click(tab, &top, p).await,
            "page.type" => self.op_type(tab, &top, p, user_tab).await,
            "page.press" => self.op_press(tab, &top, p).await,
            "page.select" => self.op_select(tab, &top, p).await,
            "page.scroll" => self.op_scroll(tab, &top, p).await,
            "page.wait" => self.op_wait(tab, &top, p).await,
            "page.goto" => self.op_goto(tab, &top, p).await,
            "page.back" => self.op_back(tab, &top).await,
            "page.screenshot" => self.op_screenshot(tab, &top, p).await,
            "page.eval" => self.op_eval(tab, &top, p).await,
            "page.upload" => self.op_upload(tab, &top, p).await,
            other => Err(RpcError::invalid(format!("unknown method {other:?}"))),
        };
        // 잠들어 있던 탭은 페이지를 다시 불러 깨웠다: 에이전트가 기억하는 페이지 상태(양식 결과, 펼친 화면, 스크롤)가 그대로라고 여기지 않게 이 명령의 응답에 알린다.
        // 다른 주소로 가는 명령은 어차피 새 페이지를 연다
        if asleep && method != "page.goto" { mark_woken(r) } else { r }
    }

    /// 조작할 수 있는 세션. 동결된 탭이면 되살린다(읽기만 하려면 `page.read`를 쓴다: 되살리지 않는다).
    pub(crate) async fn live_session(&self, id: &str) -> Res<String> {
        let v = self.view(id).ok_or_else(|| RpcError::not_found("the tab is gone"))?;
        let mut id = id.to_string();
        if v.frozen {
            self.ctl.revive(&id).await?;
            // 되살리는 동안 크로미움이 렌더러를 버려 탭의 대상 id가 바뀌었을 수 있다: 새 id로 이어 가고, 마지막 세션 조회도 새 id로 한다
            id = self.ctl.current_id(&id);
            let id = id.as_str();
            if !until(20_000, || self.view(id).is_some_and(|v| !v.frozen && v.attached)).await {
                return Err(RpcError::new(Kind::Timeout, "the frozen tab did not come back to life"));
            }
            if let Ok(session) = self.ctl.session_of(id) {
                self.wait_complete(id, &session, 15_000).await;
            }
        } else if !v.attached && !until(8_000, || self.view(&id).is_some_and(|v| v.attached)).await {
            return Err(RpcError::failed("this tab cannot be controlled (browser UI pages are not attached)"));
        }
        Ok(self.ctl.session_of(&id)?)
    }

    /// 지금 페이지의 주소와 제목. 탭 표의 값은 이동 직후에 늦을 수 있어 페이지에서 직접 읽고, 못 읽으면 탭 표 값을 쓴다.
    pub(crate) async fn state_json(&self, id: &str, top: &str) -> Value {
        if let Ok(v) = eval_main(self.ctl.cdp(), top, "({url:location.href,title:document.title})").await {
            if v.get("url").is_some() {
                return v;
            }
        }
        let v = self.view(id);
        json!({ "url": v.as_ref().map(|v| v.url.clone()), "title": v.map(|v| v.title) })
    }

    // ---- 이동·기다림 ----

    /// 로드가 끝날 때까지 기다린다(시간 안에 안 끝나면 false).
    pub(crate) async fn wait_complete(&self, id: &str, session: &str, timeout_ms: u64) -> bool {
        let end = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let loading = self.view(id).is_some_and(|v| v.loading);
            let ready = eval_main(self.ctl.cdp(), session, "document.readyState").await.ok();
            if !loading && ready.as_ref().and_then(Value::as_str) == Some("complete") {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// 새 문서의 DOMContentLoaded가 끝날 때까지(지연·모듈 스크립트가 돈 뒤) 기다리고, 그 뒤 `READY_GRACE_MS` 안에 로드가 끝나면(`complete`) 그것까지 기다린다.
    /// 느린 이미지·광고가 load 이벤트를 늦추는 페이지에서 그만큼 묶이지 않게 한다. 시간 안에 읽을 수 있게 되지 않으면 `Loading`.
    /// `readyState`의 `interactive`는 지연 스크립트가 돌기 전이라(그 스크립트가 폼을 그리는 페이지는 아직 비었다) 보지 않는다(`READY_PROBE`).
    /// 문서가 바뀌거나(로더가 바뀜: 스크립트·meta refresh로 넘기기) 주 프레임이 다른 문서로 가기 시작하면 처음부터 다시 잰다: 앞 문서의 상태를 알리지 않는다.
    /// 이동이 확정된(새 문서가 들어온) 뒤에만 부른다: 확정 전에는 앞 문서의 상태를 읽는다.
    /// `events`는 이동을 내기 전에 받기 시작한 알림이다: 새 문서가 들어온 직후 스크립트가 시작한 다음 이동(느린 넘기기)을 놓치지 않는다.
    /// `want`(이 이동의 로더)가 있으면 그 문서가 들어왔다는 알림(`Page.frameNavigated`) 앞의 알림은 이 이동 전의 것이라 보지 않는다.
    async fn wait_ready(&self, id: &str, session: &str, timeout_ms: u64, mut events: tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>, want: Option<&str>) -> Ready {
        use tokio::sync::broadcast::error::TryRecvError;
        let cdp = self.ctl.cdp();
        let end = Instant::now() + Duration::from_millis(timeout_ms);
        let current = self.ctl.current_id(id);
        let mut loader = root_loader(cdp, session).await;
        let mut readable_since: Option<Instant> = None;
        // 이 이동의 문서가 들어온 뒤의 알림인가(그 전의 다른 이동 시작은 이 이동이 밀어냈다)
        let mut armed = want.is_none();
        // 주 프레임이 다른 문서로 가기 시작했고 아직 들어오지도(로더가 바뀜) 멈추지도(`frameStoppedLoading`: 204, 내려받기) 않았다
        let mut pending = false;
        loop {
            loop {
                match events.try_recv() {
                    Ok(ev) if ev.session.as_deref() == Some(session) => {
                        if ev.method == "Page.frameNavigated" {
                            let frame = ev.params.get("frame");
                            let main = frame.and_then(|f| f.get("id")).and_then(Value::as_str).is_some_and(|f| f == id || f == current);
                            if main && want.is_some() && frame.and_then(|f| f.get("loaderId")).and_then(Value::as_str) == want {
                                armed = true;
                            }
                            continue;
                        }
                        if !ev.params.get("frameId").and_then(Value::as_str).is_some_and(|f| f == id || f == current) {
                            continue;
                        }
                        let ev_loader = ev.params.get("loaderId").and_then(Value::as_str);
                        if ev.method == "Page.frameStoppedLoading" {
                            pending = false;
                        } else if ev.method == "Page.frameStartedNavigating" && want.is_some() && ev_loader == want {
                            // 이 이동의 시작: 그 뒤에 시작한 다른 문서 이동은 이 이동을 넘기거나 밀어낸다
                            armed = true;
                        } else if armed && starts_new_document(&ev, loader.as_deref()) {
                            pending = true;
                            readable_since = None;
                        }
                    }
                    Ok(_) => continue,
                    // 알림을 놓쳤다: 이 이동의 문서가 들어왔다는 알림이었을 수 있으니 그 뒤로 본다
                    Err(TryRecvError::Lagged(_)) => armed = true,
                    Err(_) => break,
                }
            }
            let now_loader = root_loader(cdp, session).await;
            if now_loader != loader {
                loader = now_loader;
                readable_since = None;
                pending = false;
            }
            let loading = self.view(id).is_some_and(|v| v.loading);
            let ready = eval_main(cdp, session, READY_PROBE).await.ok();
            let state = ready.as_ref().and_then(Value::as_str);
            if !pending && !loading && state == Some("complete") {
                return Ready::Complete;
            }
            if !pending && matches!(state, Some("parsed" | "complete")) && readable_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(READY_GRACE_MS) {
                return Ready::Interactive;
            }
            if Instant::now() >= end {
                return if !pending && readable_since.is_some() { Ready::Interactive } else { Ready::Loading };
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// 사용자 창의 탭을 이동시키기 전에, 브라우저가 이 탭의 에이전트 표시(방문 기록 동기화가 켜져 있을 때만 있다)를 받을 때까지 기다린다.
    /// 표시를 기다리지 않고 보내면 탭을 처음 쓰는 이동이 표시보다 먼저 커밋되어 그 방문이 사용자의 방문으로 기록된다.
    /// 작업공간 창의 탭은 창 단위로 표시되므로 기다릴 것이 없다.
    pub(crate) async fn mark_before_navigation(&self, id: &str) {
        if !self.state.lock().unwrap().agent_tabs.get(id).is_some_and(Option::is_some) { self.ctl.mark_agent_tab_now(id).await; }
    }

    /// 주소로 이동하고 새 문서를 읽을 수 있게 될 때까지 기다린다(`wait_ready`). 시간 안에 어디까지 왔는지를 돌려준다.
    pub(crate) async fn navigate(&self, id: &str, url: &str, timeout_ms: u64) -> Res<Ready> {
        let workspace = self.workspace_of_tab(id);
        let top = self.live_session(id).await?;
        self.mark_before_navigation(id).await;
        let end = Instant::now() + Duration::from_millis(timeout_ms);
        // `Page.navigate`는 서버가 응답 머리를 보낼 때까지 돌아오지 않는다: 느린 서버에서는 그것만으로 시간을 넘기므로 같은 기한 안에서 기다린다.
        // 기한을 넘기면 이동은 브라우저에서 계속되고, 아직 끝나지 않았다(false)고 알린다(`wait load`로 이어 기다린다)
        // 이동을 내기 전에 알림을 받기 시작한다(`wait_ready`): 새 문서가 들어온 직후 시작한 다음 이동을 놓치면 그 사이 문서를 다 됐다고 알렸다
        let events = self.ctl.cdp().subscribe();
        // 이동 전의 문서(로더): 이 이동이 들어왔는지는 이것과 견준다(아래)
        let prior = root_loader(self.ctl.cdp(), &top).await;
        if workspace.is_some() && self.is_taken_tab(id) {
            return Err(RpcError::failed("the user moved the tab into their own window"));
        }
        let sent = {
            let _commit = crate::server::compact::commit()?;
            tokio::time::timeout_at(end.into(), call(self.ctl.cdp(), &top, "Page.navigate", json!({ "url": url }))).await
        };
        let r = match sent {
            Ok(r) => r?,
            Err(_) => return Ok(Ready::Loading),
        };
        if let Some(e) = r.get("errorText").and_then(Value::as_str) {
            // 외부 프로그램 주소(`zoommtg:`, `slack:` …)는 크로미움이 외부 프로토콜 처리로 넘기고 이동을 중단한다(OS 확인 창은 사용자가 답한다): 실패가 아니다
            if crate::urlcheck::is_external(url) && e.contains("ERR_ABORTED") {
                return Ok(Ready::Loading);
            }
            return Err(RpcError::failed(format!("navigation to {url} failed: {e}")));
        }
        // 새 문서가 들어올 때까지(로더가 이동 전의 것에서 바뀔 때까지). 같은 문서 안의 이동(`#조각`)은 로더가 없다.
        // 요청한 문서가 아니라 그 뒤의 문서여도 된다: 요청한 문서가 곧바로 넘기면(`location.replace`) 처음 볼 때 이미 다음 문서라,
        // 예전에는 요청한 로더만 기다리다 시간을 넘겼다. 이어진 넘기기는 `wait_ready`가 받아 둔 알림으로 끝까지 본다
        let want = r.get("loaderId").and_then(Value::as_str);
        if want.is_some() {
            loop {
                let now = root_loader(self.ctl.cdp(), &top).await;
                if now.is_some() && now != prior {
                    break;
                }
                if Instant::now() >= end {
                    return Ok(Ready::Loading);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let left = end.saturating_duration_since(Instant::now()).as_millis() as u64;
        Ok(self.wait_ready(id, &top, left.max(200), events, want).await)
    }

    /// 동작 전의 문서(로더)와 주소와 불러오는 중이었는가. 동작 뒤에 이동했는지 견주는 기준이다(`settle`, `wait navigation`).
    async fn before(&self, id: &str, top: &str) -> Before {
        let events = self.ctl.cdp().subscribe();
        let loading = self.view(id).is_some_and(|v| v.loading);
        Before { loader: root_loader(self.ctl.cdp(), top).await, url: self.location(top).await, loading, events }
    }

    /// 최상위 문서의 지금 주소(페이지에서 직접). 읽지 못하면 None. 새 문서로 넘어가는 중에는 평가가 새 문서를 기다리며 묶일 수 있어 잠깐만 묻는다
    /// (그동안은 로더·불러오는 중 표시가 이동을 알린다).
    async fn location(&self, top: &str) -> Option<String> {
        let ask = eval_main(self.ctl.cdp(), top, "location.href");
        tokio::time::timeout(Duration::from_millis(300), ask).await.ok()?.ok().and_then(|v| v.as_str().map(String::from))
    }

    /// 기준(`before`)에서 이동했는가: 새 문서가 들어왔거나(로더가 바뀜) 불러오기 시작했거나, 같은 문서 안에서 주소가 바뀌었다
    /// (`history.pushState`, `#조각`, 그런 기록으로 뒤로 가기: 로더가 그대로라 예전에는 이동하지 않았다고 알렸다).
    /// 동작 전에 이미 불러오는 중이었으면(`Before::loading`) 그 표시는 보지 않는다: 하위 자원이 아직 오는 페이지를 누르면 이동했다고 알렸다.
    async fn moved_from(&self, id: &str, top: &str, base: &Before) -> bool {
        if root_loader(self.ctl.cdp(), top).await != base.loader || (!base.loading && self.view(id).is_some_and(|v| v.loading)) {
            return true;
        }
        match (&base.url, self.location(top).await) {
            (Some(was), Some(now)) => *was != now,
            _ => false,
        }
    }

    /// 동작 뒤에 이동이 시작됐으면 끝나기를 기다린다. 이동이 시작됐는지(같은 문서 안의 주소 바뀜 포함)를 돌려준다.
    /// 예전에는 아무것도 이동하지 않아도 600ms 동안 50ms마다 두 번씩 물었다. 이제는 이 탭 문서의 이동 알림(`SETTLE_EVENTS`)이 올 때만 다시 보고,
    /// `SETTLE_GRACE_MS` 안에 아무 알림이 없으면 이동하지 않은 것이다. 주 프레임이 이동을 요청·시작했거나 새 창을 열었으면 예전처럼
    /// `SETTLE_REQUESTED_MS`까지 50ms마다 다시 본다: 불러오는 중 표시는 코어가 같은 알림을 받아 따로 세우므로 알림 직후에는 아직 없을 수 있고,
    /// 연 탭은 그동안 목록에 들어온다(`opened_by`).
    /// `watch`(링크·단추·폼 안의 요소를 눌렀거나 제출·Enter)면 알림이 없어도 `SETTLE_REQUESTED_MS`까지 주소를 지켜본다:
    /// 저장 요청을 기다렸다가(수백 ms) 경로를 바꾸는 앱은 그동안 아무 알림도 내지 않는다.
    /// 이동은 문서가 바뀌었거나(로더) 주소가 바뀌었을 때만 센다(`committed_from`). 주 프레임이 다른 문서로 가기 시작했으면(`starts_new_document`,
    /// 또는 동작 전에 멈춰 있던 탭이 불러오기 시작했으면) 그 이동이 들어오거나(이동함) 멈출 때까지(`frameStoppedLoading`: 204, 내려받기, 취소) 본다.
    /// 멈춘 뒤에는 평소처럼 `SETTLE_REQUESTED_MS`까지만 본다. 들어오지도 멈추지도 않으면 `SETTLE_PENDING_MAX_MS`에서 그만둔다(이동하지 않음).
    /// 예전에는 시작 알림만으로 이동했다고 알리고 로드를 15초까지 기다렸다.
    async fn settle(&self, id: &str, top: &str, mut baseline: Before, watch: bool) -> bool {
        use tokio::sync::broadcast::error::RecvError;
        const SETTLE_PENDING_MAX_MS: u64 = 15_000;
        let t0 = Instant::now();
        let current = self.ctl.current_id(id);
        let mut requested = watch;
        // 주 프레임이 다른 문서로 가기 시작했고 아직 들어오지도 멈추지도 않았다(알림으로 안 것)
        let mut pending = false;
        let started = loop {
            if self.committed_from(top, &baseline).await {
                break true;
            }
            // 동작 전에 멈춰 있던 탭이 불러오는 중이다: 아직 들어오지 않은 이동이 있다(알림을 놓쳐도 코어의 표시로 안다)
            let in_flight = pending || (!baseline.loading && self.view(id).is_some_and(|v| v.loading));
            if t0.elapsed() >= Duration::from_millis(SETTLE_PENDING_MAX_MS) {
                break false;
            }
            let window = Duration::from_millis(if requested { SETTLE_REQUESTED_MS } else { SETTLE_GRACE_MS });
            let left = window.saturating_sub(t0.elapsed());
            if left.is_zero() && !in_flight {
                break false;
            }
            // 이 탭 문서의 이동 알림이나 기한까지 기다렸다가 다시 본다(알림을 놓쳤으면 바로 다시 본다). 지켜보는 중이면 50ms마다 다시 본다
            let polling = requested || in_flight;
            let tick = Duration::from_millis(50);
            let wait = if !polling {
                left
            } else if left.is_zero() {
                tick
            } else {
                left.min(tick)
            };
            let base_loader = baseline.loader.clone();
            let _ = tokio::time::timeout(wait, async {
                loop {
                    match baseline.events.recv().await {
                        Ok(ev) if ev.session.as_deref() == Some(top) && SETTLE_EVENTS.contains(&ev.method.as_str()) => {
                            let frame = ev.params.get("frameId").and_then(Value::as_str);
                            let main = frame.is_some_and(|f| f == id || f == current);
                            if main && ev.method == "Page.frameStoppedLoading" {
                                pending = false;
                            } else if main && starts_new_document(&ev, base_loader.as_deref()) {
                                pending = true;
                            }
                            requested |= ev.method == "Page.windowOpen"
                                || (main && matches!(ev.method.as_str(), "Page.frameStartedLoading" | "Page.frameStartedNavigating"))
                                || (main && ev.method == "Page.frameRequestedNavigation" && ev.params.get("disposition").and_then(Value::as_str) != Some("download"));
                            if !polling {
                                return;
                            }
                        }
                        Ok(_) => continue,
                        Err(RecvError::Lagged(_)) => return,
                        Err(RecvError::Closed) => return std::future::pending().await,
                    }
                }
            })
            .await;
        };
        if started {
            self.wait_complete(id, top, 15_000).await;
        }
        started
    }

    /// 기준(`before`)에서 이동이 들어왔는가: 새 문서가 들어왔거나(로더가 바뀜) 같은 문서 안에서 주소가 바뀌었다. 불러오는 중 표시는 보지 않는다
    /// (들어오지 않고 끝나는 이동: 204, 내려받기, 취소).
    async fn committed_from(&self, top: &str, base: &Before) -> bool {
        if root_loader(self.ctl.cdp(), top).await != base.loader {
            return true;
        }
        match (&base.url, self.location(top).await) {
            (Some(was), Some(now)) => *was != now,
            _ => false,
        }
    }

    async fn op_goto(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let url = crate::urlcheck::check(s(p, "url").ok_or_else(|| RpcError::invalid("url is required"))?, &self.settings()).map_err(RpcError::denied)?;
        self.check_egress(crate::privacy::Act::Navigate, &url).await?;
        let ws = self.state.lock().unwrap().agent_tabs.get(tab).cloned().flatten();
        if let Some(ws) = ws {
            let note = self.sync_logins(&ws, Some(&url)).await;
            self.note_logins(tab, note);
        }
        self.note_activity(tab, ActivityKind::Navigate, p, None);
        let ready = self.navigate(tab, &url, n(p, "timeout_ms").unwrap_or(15_000)).await?;
        // 이동이 아직 끝나지 않았으면 페이지에 묻는 일(평가)이 새 문서가 올 때까지 묶일 수 있다: 잠깐만 묻고 아니면 탭 목록의 값으로 답한다
        let mut v = if ready != Ready::Loading {
            self.state_json(tab, top).await
        } else {
            match tokio::time::timeout(Duration::from_millis(300), self.state_json(tab, top)).await {
                Ok(v) => v,
                Err(_) => {
                    let view = self.view(tab);
                    json!({ "url": view.as_ref().map(|v| v.url.clone()), "title": view.map(|v| v.title) })
                }
            }
        };
        v["tab"] = json!(tab);
        v["loaded"] = json!(ready == Ready::Complete);
        v["ready_state"] = json!(ready.as_str());
        Ok(v)
    }

    async fn op_back(&self, tab: &str, top: &str) -> Res<Value> {
        let h = call(self.ctl.cdp(), top, "Page.getNavigationHistory", json!({})).await?;
        let idx = h.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
        let entries = h.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
        let prev = (idx > 0).then(|| entries.get(idx as usize - 1)).flatten();
        // 새 탭·작업공간의 첫 페이지 앞에는 탭을 만들 때의 빈 문서(`Target.createTarget`의 `about:blank`, 작업공간 표지 `about:blank#trnew-…`)만 있다:
        // 돌아갈 페이지가 아니다. 그 빈 문서는 기록의 맨 앞에만 있다. 중간의 빈 문서(A → 직접 연 about:blank → B)는 돌아갈 수 있는 페이지다
        let init_blank = |e: &Value| idx == 1 && e.get("url").and_then(Value::as_str).is_some_and(crate::agent::is_blank);
        if prev.is_none_or(init_blank) {
            return Err(RpcError::failed("there is no earlier page in this tab's history"));
        }
        let entry = prev.and_then(|e| e.get("id")).cloned().ok_or_else(|| RpcError::failed("history entry missing"))?;
        let baseline = self.before(tab, top).await;
        self.note_activity(tab, ActivityKind::Navigate, &Value::Null, None);
        self.mark_before_navigation(tab).await;
        {
            let _commit = crate::server::compact::commit()?;
            call(self.ctl.cdp(), top, "Page.navigateToHistoryEntry", json!({ "entryId": entry })).await?;
        }
        let mut navigated = self.settle(tab, top, baseline, true).await;
        if !navigated {
            // 주소가 같은 기록(같은 주소로 pushState)으로 돌아가도 기록의 자리는 옮겨 간다
            let now = call(self.ctl.cdp(), top, "Page.getNavigationHistory", json!({})).await.ok().and_then(|h| h.get("currentIndex").and_then(Value::as_i64));
            navigated = now == Some(idx - 1);
        }
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["navigated"] = json!(navigated);
        Ok(v)
    }

    async fn op_wait(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let what = s(p, "for").ok_or_else(|| RpcError::invalid("for is required: text | selector | url | load | navigation"))?;
        let value = s(p, "value");
        let need = |name: &str| value.ok_or_else(|| RpcError::invalid(format!("wait for {name} needs a value")));
        let timeout = n(p, "timeout_ms").unwrap_or(10_000).min(120_000);
        let visible = s(p, "state") != Some("attached");
        let baseline = self.before(tab, top).await;
        let probe: Option<String> = match what {
            "text" => Some(text_probe(need("text")?)),
            "selector" => Some(selector_probe(need("selector")?, visible)),
            "url" | "load" | "navigation" => {
                if what == "url" {
                    need("url")?;
                }
                None
            }
            other => return Err(RpcError::invalid(format!("cannot wait for {other:?}: use text, selector, url, load or navigation"))),
        };
        let t0 = Instant::now();
        let end = t0 + Duration::from_millis(timeout);
        loop {
            let ok = match (what, &probe) {
                ("text" | "selector", Some(expr)) => {
                    let mut sessions = vec![top.to_string()];
                    sessions.extend(self.ctl.child_frames(tab).into_iter().map(|(s, _)| s));
                    let mut hit = false;
                    for sess in &sessions {
                        match eval_main(self.ctl.cdp(), sess, expr).await {
                            Ok(Value::Bool(true)) => {
                                hit = true;
                                break;
                            }
                            Err(e) if e.kind == Kind::Failed && what == "selector" && sess == top => return Err(RpcError::invalid(format!("bad selector: {}", e.message)).with_log("bad selector")),
                            _ => {}
                        }
                    }
                    hit
                }
                ("url", _) => self.view(tab).is_some_and(|v| v.url.contains(value.unwrap_or(""))),
                ("load", _) => !self.view(tab).is_some_and(|v| v.loading) && eval_main(self.ctl.cdp(), top, "document.readyState").await.ok().as_ref().and_then(Value::as_str) == Some("complete"),
                _ => {
                    // 같은 문서 안의 이동(pushState, #조각, 그런 기록으로 뒤로 가기)도 이동이다: 로더만 보면 끝없이 기다렸다
                    self.moved_from(tab, top, &baseline).await
                        && !self.view(tab).is_some_and(|v| v.loading)
                        && eval_main(self.ctl.cdp(), top, "document.readyState").await.ok().as_ref().and_then(Value::as_str) == Some("complete")
                }
            };
            if ok {
                let mut v = self.state_json(tab, top).await;
                v["matched"] = json!(true);
                v["waited_ms"] = json!(t0.elapsed().as_millis() as u64);
                return Ok(v);
            }
            if Instant::now() >= end {
                let v = self.state_json(tab, top).await;
                // 호출한 쪽에는 기다린 값과 페이지 주소를 알려 주고, 기록에는 값도 주소도 남기지 않는다(비밀이 섞일 수 있다)
                let full = format!("timed out after {timeout} ms waiting for {what}{}; the page is at {} ", value.map(|v| format!(" {v:?}")).unwrap_or_default(), v["url"].as_str().unwrap_or("?"));
                return Err(RpcError::new(Kind::Timeout, full).with_log(format!("timed out after {timeout} ms waiting for {what}")));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    // ---- 스냅샷 ----

    /// 탭의 모든 프레임(같은 프로세스 프레임 + 다른 프로세스 iframe)의 접근성 트리를 모은다. 첫 항목이 최상위 문서다.
    /// 스냅샷에 담을 프레임들의 접근성 트리. 최상위 문서는 언제나 담고(기한 없이), iframe은 `read`와 같은 규칙으로 고른다(`frame_verdict`):
    /// 보이는 iframe만, 사이트 규칙이 허락한 것만. iframe의 트리는 호출 하나 `SNAPSHOT_FRAME_CALL_MS`, 모두 `SNAPSHOT_FRAME_BUDGET_MS`까지만 기다리고,
    /// 물어본 iframe은 `MAX_READ_FRAMES`개까지만 센다. 예전에는 모든 iframe을 규칙 없이 담았고, 답하지 않는 iframe 하나가 호출마다 30초씩 묶었다.
    /// 담는 프레임은 접근성 트리를 받은 뒤에도 승인할 때와 같은 문서인지 본다(`same_document`): 그 사이 다른 문서로 넘어갔으면 버린다(최상위 문서면 오류).
    /// `scope`(`root=<ref>`)가 있으면 그 요소가 든 프레임까지의 사슬과 그 요소 안의 프레임만 본다: 다른 iframe이 개수 한도를 먼저 쓰지 않게.
    async fn collect_dumps(&self, tab: &str, top: &str, user_tab: bool, scope: Option<&NodeKey>) -> Res<(Vec<FrameDump>, SnapFrames)> {
        let cdp = self.ctl.cdp();
        let deadline = Instant::now() + Duration::from_millis(SNAPSHOT_FRAME_BUDGET_MS);
        let mut map = self.frame_map(tab, top, deadline).await.ok_or_else(|| RpcError::failed("could not read the page's frame tree"))?;
        let mut rep = SnapFrames { unread: map.unread_sessions, deadline: Some(deadline), ..SnapFrames::default() };
        let root = map.nodes[0].clone();
        let ax = call(cdp, top, "Accessibility.getFullAXTree", json!({ "frameId": root.id })).await.map_err(|_| RpcError::failed("could not read the page's accessibility tree"))?;
        // 트리를 받는 사이 최상위 문서가 넘어갔으면 그 트리는 규칙을 지난 문서의 것이 아닐 수 있다
        if !self.same_document(top, &root).await || !self.top_url_allowed(user_tab, &root.url) {
            return Err(if self.top_url_allowed(user_tab, &root.url) {
                RpcError::failed("the page navigated while the snapshot was being taken; take it again")
            } else {
                self.moved_away(tab, user_tab)
            });
        }
        let mut dumps = vec![FrameDump { frame: root.id.clone(), session: top.to_string(), url: root.url.clone(), loader: root.loader.clone(), nodes: snapshot::parse_ax(&ax), owner: None }];
        let cands = match scope {
            None => map.cands.clone(),
            Some(k) => self.scoped_frames(&map, k, deadline).await,
        };
        // 프레임마다 따로 이어 간다: 그 프레임과 위 프레임들을 품은 iframe 요소가 보이는지 묻고(`owner_shown`, 부모마다 격리된 세계 하나), 모두 보이고
        // 사이트 규칙이 허락하면(`frame_policy`) 곧바로 그 프레임의 접근성 트리를 묻는다. 예전에는 모든 프레임의 물음이 끝나야 트리를 물어, 답하지 않는
        // 프레임 하나가 기한을 다 쓰면 답한 프레임도 모두 빠졌다. 같은 부모의 세계와 같은 iframe 요소는 프레임들 사이에 한 번만 묻는다. 담는 차례는 후보 차례다
        let ids: Vec<&String> = cands.iter().take(MAX_READ_FRAMES).collect();
        rep.unread += cands.len() - ids.len();
        let mut worlds: std::collections::HashMap<String, Memo<'_, i64>> = std::collections::HashMap::new();
        let mut probes: std::collections::HashMap<String, (String, Memo<'_, (i64, bool)>)> = std::collections::HashMap::new();
        for id in &ids {
            let Some(chain) = frame_chain(&map.nodes, id).filter(|c| !browser_ui_frame(c)) else { continue };
            for f in chain {
                let Some(parent) = f.parent.as_deref() else { break };
                let Some(sess) = map.home.get(parent).filter(|_| !probes.contains_key(&f.id)).cloned() else { continue };
                let world = worlds
                    .entry(parent.to_string())
                    .or_insert_with(|| {
                        let (s, p) = (sess.clone(), parent.to_string());
                        async move { create_world(cdp, &s, &p, deadline).await }.boxed().shared()
                    })
                    .clone();
                let (s, fid) = (sess.clone(), f.id.clone());
                probes.insert(f.id.clone(), (sess, async move { owner_shown(cdp, &s, &fid, world.await?, deadline).await }.boxed().shared()));
            }
        }
        let done = {
            let (map, probes) = (&map, &probes);
            futures_util::future::join_all(ids.iter().map(|id| async move {
                let Some(chain) = frame_chain(&map.nodes, id) else { return (FrameVerdict::Unread, None) };
                if browser_ui_frame(&chain) {
                    return (FrameVerdict::Skip, None);
                }
                // 위 프레임까지 모두 보여야 한다(`frame_shown`과 같다). 묻지 못했으면 어느 사이트의 문서인지 말할 수 없어 읽지 않는다
                let asks: Option<Vec<_>> = chain.iter().take_while(|f| f.parent.is_some()).map(|f| probes.get(&f.id).map(|(_, p)| p.clone())).collect();
                let Some(asks) = asks else { return (FrameVerdict::Unread, None) };
                let seen = futures_util::future::join_all(asks).await;
                if seen.iter().any(Option::is_none) {
                    return (FrameVerdict::Unread, None);
                }
                if seen.iter().any(|s| s.is_some_and(|(_, vis)| !vis)) {
                    return (FrameVerdict::Skip, None);
                }
                let verdict = self.frame_policy(&chain, user_tab);
                let ax = match (&verdict, map.home.get(*id)) {
                    (FrameVerdict::Take { .. }, Some(sess)) => within_for(deadline, SNAPSHOT_FRAME_CALL_MS, call(cdp, sess, "Accessibility.getFullAXTree", json!({ "frameId": id }))).await,
                    _ => None,
                };
                (verdict, ax)
            }))
            .await
        };
        // 물어 둔 것은 프레임 표에 남긴다(iframe 요소는 스냅샷이 프레임 내용을 그 밑에 붙이는 데 쓴다)
        for (fid, (sess, p)) in probes {
            if let Some(Some((owner, vis))) = p.peek() {
                map.owners.insert(fid.clone(), (sess, *owner));
                map.shown.insert(fid, *vis);
            }
        }
        for (parent, w) in worlds {
            if let Some(Some(ctx)) = w.peek() {
                map.worlds.insert(parent, *ctx);
            }
        }
        for (id, (verdict, ax)) in ids.into_iter().zip(done) {
            let login = match verdict {
                FrameVerdict::Take { login } => login,
                FrameVerdict::Skip => continue,
                FrameVerdict::Withheld => {
                    rep.withheld += 1;
                    continue;
                }
                FrameVerdict::Unread => {
                    rep.unread += 1;
                    continue;
                }
            };
            let (Some(ax), Some(sess), Some(f)) = (ax, map.home.get(id).cloned(), map.nodes.iter().find(|n| &n.id == id).cloned()) else {
                rep.unread += 1;
                continue;
            };
            // 승인한 문서의 트리인가는 비밀 칸까지 찾은 뒤 한꺼번에 본다(`op_snapshot`): 그 사이 넘어간 문서도 걸러야 한다
            rep.login_site |= login;
            let owner = map.owners.get(&f.id).cloned();
            dumps.push(FrameDump { frame: f.id.clone(), session: sess, url: f.url.clone(), loader: f.loader.clone(), nodes: snapshot::parse_ax(&ax), owner });
        }
        rep.map = map;
        Ok((dumps, rep))
    }

    /// 부분 스냅샷(`root=<ref>`)이 볼 프레임: 그 요소가 든 프레임까지의 조상(트리를 최상위부터 이어 붙여야 한다), 그다음 그 요소 안의 프레임
    /// (요소가 iframe이면 그 안의 문서와 그 아래, 아니면 그 요소가 든 프레임 아래의 프레임). 다른 프레임은 보지 않는다.
    async fn scoped_frames(&self, map: &FrameMap, k: &NodeKey, deadline: Instant) -> Vec<String> {
        let mut out: Vec<String> = frame_chain(&map.nodes, &k.frame).map(|c| c.iter().rev().filter(|n| n.parent.is_some()).map(|n| n.id.clone()).collect()).unwrap_or_default();
        // 요소가 iframe이면 그 안의 문서(`DOM.describeNode`의 frameId)
        let inner = match map.home.get(&k.frame) {
            Some(sess) => within(deadline, call(self.ctl.cdp(), sess, "DOM.describeNode", json!({ "backendNodeId": k.backend })))
                .await
                .and_then(|d| d.pointer("/node/frameId").and_then(Value::as_str).map(String::from)),
            None => None,
        };
        let under = inner.clone().unwrap_or_else(|| k.frame.clone());
        for id in &map.cands {
            let inside = frame_chain(&map.nodes, id).is_some_and(|c| c.iter().any(|n| n.id == under)) && (inner.is_some() || *id != k.frame);
            if inside && !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }

    /// 값을 늘 가릴 입력칸(비밀번호, 카드 번호, 일회용 코드)의 (세션, 백엔드 id). 각 프레임 세션의 문서와 같은 출처 iframe, 열린 shadow root 안까지 찾는다.
    /// 최상위 세션은 예전처럼 기한 없이 찾고, 다른 프로세스 iframe 세션은 iframe의 기한(`deadline`, 호출 하나 `SNAPSHOT_FRAME_CALL_MS`) 안에서만 찾는다.
    /// 그 안에 다 찾지 못한 세션은 두 번째 값으로 돌려준다: 비밀 칸을 가리지 못하므로 부른 쪽이 그 세션의 트리를 버린다.
    async fn secret_fields(&self, dumps: &[FrameDump], top: &str, deadline: Instant) -> (std::collections::HashSet<(String, i64)>, std::collections::HashSet<String>) {
        const FIND: &str = "(()=>{const sel='input[type=password],input[autocomplete~=current-password],input[autocomplete~=new-password],input[autocomplete~=one-time-code],input[autocomplete^=cc-]';\
const out=[];const roots=[document];for(let i=0;i<roots.length&&i<500;i++){const r=roots[i];for(const e of r.querySelectorAll(sel))out.push(e);\
for(const e of r.querySelectorAll('*')){if(e.shadowRoot)roots.push(e.shadowRoot);if(e.tagName==='IFRAME'||e.tagName==='FRAME'){try{if(e.contentDocument)roots.push(e.contentDocument)}catch(x){}}}}return out.slice(0,200)})()";
        let cdp = self.ctl.cdp();
        let mut out = std::collections::HashSet::new();
        let mut failed = std::collections::HashSet::new();
        let mut sessions: Vec<&str> = dumps.iter().map(|d| d.session.as_str()).collect();
        sessions.dedup();
        for sess in sessions {
            // 최상위 세션은 기한 없이(CDP 호출 한도까지), 다른 세션은 iframe의 기한 안에서
            let limit = (sess != top).then_some(deadline);
            let ask = |method: &'static str, params: Value| bounded(limit, SNAPSHOT_FRAME_CALL_MS, call(cdp, sess, method, params));
            // 최상위 세션은 예전처럼 못 찾아도 그대로 간다(그 트리는 스냅샷의 몸통이다)
            // 찾은 요소 배열과 그 요소들의 핸들(`getProperties`의 값은 배열과 같은 묶음에 든다)은 명령이 끝나면 함께 놓인다(`with_objects`)
            let Some(r) = ask("Runtime.evaluate", crate::cdpx::grouped(sess, json!({ "expression": FIND, "silent": true }))).await else {
                if limit.is_some() {
                    failed.insert(sess.to_string());
                }
                continue;
            };
            let Some(arr) = r.pointer("/result/objectId").and_then(Value::as_str) else { continue };
            let Some(props) = ask("Runtime.getProperties", json!({ "objectId": arr, "ownProperties": true })).await else {
                if limit.is_some() {
                    failed.insert(sess.to_string());
                }
                continue;
            };
            for p in props.get("result").and_then(Value::as_array).into_iter().flatten() {
                if !p.get("name").and_then(Value::as_str).is_some_and(|n| n.parse::<usize>().is_ok()) {
                    continue;
                }
                let Some(oid) = p.pointer("/value/objectId").and_then(Value::as_str) else { continue };
                match ask("DOM.describeNode", json!({ "objectId": oid })).await {
                    Some(d) => {
                        if let Some(bk) = d.pointer("/node/backendNodeId").and_then(Value::as_i64) {
                            out.insert((sess.to_string(), bk));
                        }
                    }
                    // 찾은 비밀 칸을 가리키지 못했다: 이 세션의 값은 가릴 수 없다
                    None if limit.is_some() => {
                        failed.insert(sess.to_string());
                        break;
                    }
                    None => {}
                }
            }
            let _ = ask("Runtime.releaseObject", json!({ "objectId": arr })).await;
        }
        (out, failed)
    }

    async fn op_snapshot(&self, tab: &str, top: &str, p: &Value, user_tab: bool) -> Res<Value> {
        let settings = self.settings();
        let root = match s(p, "root") {
            Some(r) => Some(self.ref_key(tab, r)?),
            None => None,
        };
        let (mut dumps, mut rep) = self.collect_dumps(tab, top, user_tab, root.as_ref()).await?;
        // 비밀 칸 찾기도 iframe의 기한을 쓴다(트리를 받느라 다 썼으면 호출 하나만큼 더). 다 찾지 못한 iframe 세션의 트리는 값을 가릴 수 없어 버린다
        let until = rep.deadline.unwrap_or_else(Instant::now).max(Instant::now() + Duration::from_millis(SNAPSHOT_FRAME_CALL_MS));
        let (secret, unscanned) = self.secret_fields(&dumps, top, until).await;
        if !unscanned.is_empty() {
            let before = dumps.len();
            dumps.retain(|d| d.session == top || !unscanned.contains(&d.session));
            rep.unread += before - dumps.len();
        }
        // 트리와 비밀 칸을 다 받은 뒤 각 프레임과 그 위 모든 프레임이 승인할 때의 문서(로더·주소) 그대로인가. 그 사이 넘어간 프레임은
        // 승인하지 않은 문서이거나 비밀 칸을 찾은 문서가 아니다: 버린다. 최상위 문서가 넘어갔으면 다시 찍게 한다
        // 담은 프레임들의 사슬이 사는 세션만 다시 묻는다(답하지 않아 담지 않은 iframe 세션을 다시 기다리지 않는다)
        let mut sessions: Vec<String> = Vec::new();
        for d in &dumps {
            for n in frame_chain(&rep.map.nodes, &d.frame).unwrap_or_default() {
                if let Some(s) = rep.map.home.get(&n.id).filter(|s| !sessions.contains(s)) {
                    sessions.push(s.clone());
                }
            }
        }
        let now = self.current_frames(&sessions).await;
        if !chain_unchanged(&rep.map, &dumps[0].frame, &now) {
            return Err(RpcError::failed("the page navigated while the snapshot was being taken; take it again"));
        }
        let before = dumps.len();
        dumps.retain(|d| d.frame == rep.map.nodes[0].id || chain_unchanged(&rep.map, &d.frame, &now));
        rep.unread += before - dumps.len();
        if rep.login_site {
            // 로그인 허용 사이트의 문서(사용자의 로그인으로 그렸을 수 있다)를 iframe에서 돌려준다: 그 사이트의 탭을 연 것과 같이 잠금을 건다
            self.taint("an agent took a snapshot of a login site's page inside a frame");
        }
        let url = dumps[0].url.clone();
        // 문서의 지금 제목(접근성 트리의 문서 노드 이름). 탭 목록의 제목은 크로미움이 늦게 알려, 이동 직후에는 파일 이름이나 주소일 수 있다
        let title = snapshot::doc_title(&dumps[0]).unwrap_or_else(|| self.view(tab).map(|v| v.title).unwrap_or_default());
        let opts = Options {
            interactive_only: b(p, "interactive"),
            max_chars: n(p, "max_chars").map(|v| v as usize).unwrap_or(settings.snapshot_max_chars),
            root,
            // `hide_user_tab_values`를 켜면 사용자 탭은 사용자가 쓰던 입력값을 보이지 않는다(비밀 칸은 `secret`이 늘 가린다)
            hide_values: user_tab && settings.hide_user_tab_values,
            secret,
        };
        let built = {
            let mut st = self.state.lock().unwrap();
            let reg = st.regs.entry(tab.to_string()).or_default();
            snapshot::build(&dumps, &title, &url, reg, &opts)
        };
        Ok(json!({
            "tab": tab, "url": url, "title": title, "text": built.text, "refs": built.refs, "truncated": built.truncated,
            "omitted_lines": built.omitted_lines, "tree_cut": built.tree_cut, "frames": dumps.len(),
            // `read`와 같다: 답하지 않았거나 한도에 걸린 iframe, 사이트 규칙이 뺀 iframe(둘 다 iframe 줄에는 내용이 없다고 나온다)
            "frames_unread": rep.unread, "frames_withheld": rep.withheld,
        }))
    }

    fn ref_error(e: RefError) -> RpcError {
        match e {
            RefError::Malformed(_) => RpcError::invalid(e.to_string()),
            _ => RpcError::stale(e.to_string()),
        }
    }

    fn ref_key(&self, tab: &str, r: &str) -> Res<NodeKey> {
        let st = self.state.lock().unwrap();
        let reg = st.regs.get(tab).ok_or_else(|| RpcError::stale("no snapshot has been taken for this tab yet"))?;
        reg.get(r).map(|(_, e)| e.key.clone()).map_err(Self::ref_error)
    }

    /// `ref`(스냅샷 번호) 또는 `selector`(CSS, 최상위 문서)로 요소를 가린다.
    pub(crate) async fn resolve(&self, tab: &str, top: &str, p: &Value) -> Res<Target> {
        if let Some(r) = s(p, "ref") {
            let e = {
                let st = self.state.lock().unwrap();
                let reg = st.regs.get(tab).ok_or_else(|| RpcError::stale("no snapshot has been taken for this tab yet; take one first"))?;
                reg.get(r).map_err(Self::ref_error)?.1.clone()
            };
            // 문서가 바뀌었는가(이동·새로고침): 그 프레임의 번호는 모두 낡았다
            let same_doc = frame_tree(self.ctl.cdp(), &e.session).await.ok().is_some_and(|t| t.iter().any(|f| f.id == e.key.frame && f.loader == e.loader));
            if !same_doc {
                self.state.lock().unwrap().regs.get_mut(tab).map(|r| r.deactivate_frame(&e.key.frame));
                return Err(RpcError::stale(format!("ref {r} belongs to a page that has since changed; take a new snapshot")));
            }
            return Ok(Target { session: e.session, backend: e.key.backend, frame: Some(e.key.frame.clone()), role: e.role, name: e.name });
        }
        if let Some(sel) = s(p, "selector") {
            let expr = format!("document.querySelector({})", Value::String(sel.into()));
            let r = call(self.ctl.cdp(), top, "Runtime.evaluate", crate::cdpx::grouped(top, json!({ "expression": expr, "silent": true }))).await?;
            if let Some(ex) = r.pointer("/exceptionDetails/exception/description").and_then(Value::as_str) {
                return Err(RpcError::invalid(format!("bad selector {sel:?}: {}", ex.lines().next().unwrap_or(ex))));
            }
            let oid = r.pointer("/result/objectId").and_then(Value::as_str).ok_or_else(|| RpcError::not_found(format!("no element matches selector {sel:?}")))?;
            let d = call(self.ctl.cdp(), top, "DOM.describeNode", json!({ "objectId": oid })).await?;
            let backend = d.pointer("/node/backendNodeId").and_then(Value::as_i64).ok_or_else(|| RpcError::failed("could not identify the element"))?;
            return Ok(Target { session: top.to_string(), backend, frame: None, role: String::new(), name: sel.to_string() });
        }
        Err(RpcError::invalid("give ref (from a snapshot) or selector"))
    }

    // ---- 좌표·입력 ----

    /// 그 세션 프로세스의 로컬 루트 뷰포트가 탭 뷰포트의 어디에 놓였는지(다른 프로세스 iframe이면 iframe 요소의 위치를 거슬러 더한다).
    async fn root_offset(&self, tab: &str, top: &str, session: &str) -> (f64, f64) {
        let cdp = self.ctl.cdp();
        let children = self.ctl.child_frames(tab);
        let mut all = vec![top.to_string()];
        all.extend(children.iter().map(|(s, _)| s.clone()));
        let (mut ox, mut oy) = (0.0, 0.0);
        let mut cur = session.to_string();
        for _ in 0..5 {
            if cur == top {
                break;
            }
            let Some((_, frame)) = children.iter().find(|(s, _)| *s == cur) else { break };
            let mut owner = None;
            for cand in all.iter().filter(|c| **c != cur) {
                if let Ok(r) = call(cdp, cand, "DOM.getFrameOwner", json!({ "frameId": frame })).await {
                    if let Some(bk) = r.get("backendNodeId").and_then(Value::as_i64) {
                        owner = Some((cand.clone(), bk));
                        break;
                    }
                }
            }
            let Some((osess, bk)) = owner else { break };
            let Ok(q) = call(cdp, &osess, "DOM.getContentQuads", json!({ "backendNodeId": bk })).await else { break };
            let Some(quad) = first_quad(&q) else { break };
            let (qx, qy) = cdpx::quad_origin(&quad);
            ox += qx;
            oy += qy;
            cur = osess;
        }
        (ox, oy)
    }

    /// 요소를 화면 안으로 스크롤하고 눌러 볼 한가운데 좌표(탭 뷰포트 기준)를 찾는다. 가려졌으면 오류(`force`면 건너뜀).
    /// 가려짐 검사는 화면 값을 잰 그 자리에서 맞는 노드(`node_at`)로 한다.
    async fn click_point(&self, tab: &str, top: &str, t: &Target, force: bool) -> Res<(f64, f64)> {
        let cdp = self.ctl.cdp();
        if let Err(e) = call(cdp, &t.session, "DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": t.backend })).await {
            if e.kind != Kind::Stale {
                return Err(RpcError::failed("the element is not rendered (hidden, zero-sized, or detached)"));
            }
            return Err(e);
        }
        let q = call(cdp, &t.session, "DOM.getContentQuads", json!({ "backendNodeId": t.backend })).await?;
        let quad = first_quad(&q).ok_or_else(|| RpcError::failed("the element has no visible area (hidden or zero-sized)"))?;
        let (cx, cy) = cdpx::quad_center(&quad);
        let (ox, oy) = self.root_offset(tab, top, &t.session).await;
        let (x, y) = (cx + ox, cy + oy);
        let lm = call(cdp, top, "Page.getLayoutMetrics", json!({})).await?;
        let (vw, vh) = (lm.pointer("/cssVisualViewport/clientWidth").and_then(Value::as_f64).unwrap_or(0.0), lm.pointer("/cssVisualViewport/clientHeight").and_then(Value::as_f64).unwrap_or(0.0));
        if x < 0.0 || y < 0.0 || (vw > 0.0 && x > vw) || (vh > 0.0 && y > vh) {
            return Err(RpcError::failed(format!("the element is outside the visible area ({x:.0},{y:.0} in a {vw:.0}x{vh:.0} view)")));
        }
        if !force && t.session == top {
            let hit = self.node_at(top, &lm, x, y).await;
            self.check_not_covered(top, t, x, y, hit).await?;
        }
        Ok((x, y))
    }

    /// 탭 뷰포트의 좌표(CSS px, 마우스 이벤트와 같은 단위)에서 실제로 맞는 노드의 백엔드 id. 맞는 노드가 없거나 물을 수 없으면 None.
    /// `lm`은 그 좌표를 잰 때의 `Page.getLayoutMetrics`다.
    /// `DOM.getNodeForLocation`은 뷰포트가 아니라 문서 좌표를 받는다(크로미움이 `DocumentToFrame`으로 바꾼다): 스크롤한 만큼 더해 넘긴다.
    /// 예전에는 뷰포트 좌표를 그대로 넘겨, 스크롤한 페이지에서 화면 위쪽의 다른 요소를 맞은 노드로 보고 덮이지 않은 링크를 "가려졌다"며 거절했다
    /// (Hacker News의 More 링크가 다른 줄의 td.title에 가렸다고 나왔다). 스크롤이 커서 그 문서 좌표가 화면 밖이면 노드가 없다고 나와 검사를 건너뛰었다.
    async fn node_at(&self, top: &str, lm: &Value, x: f64, y: f64) -> Option<i64> {
        let cdp = self.ctl.cdp();
        let page = |k: &str| lm.pointer(&format!("/cssVisualViewport/{k}")).and_then(Value::as_f64).unwrap_or(0.0);
        let (dx, dy) = (x + page("pageX"), y + page("pageY"));
        let hit = call(cdp, top, "DOM.getNodeForLocation", json!({ "x": dx.round() as i64, "y": dy.round() as i64, "includeUserAgentShadowDOM": false })).await.ok()?;
        hit.get("backendNodeId").and_then(Value::as_i64)
    }

    /// 그 좌표에서 실제로 맞는 노드가 이 요소(또는 그 안·밖의 짝)인가. 다른 프로세스 iframe 안의 요소는 확인하지 못해 통과시킨다.
    async fn check_not_covered(&self, top: &str, t: &Target, x: f64, y: f64, hit: Option<i64>) -> Res<()> {
        let cdp = self.ctl.cdp();
        let Some(hb) = hit else { return Ok(()) };
        if hb == t.backend {
            return Ok(());
        }
        let (Ok(target_obj), Ok(hit_obj)) = (object_of(cdp, top, t.backend).await, object_of(cdp, top, hb).await) else { return Ok(()) };
        if call_fn_with_object(cdp, top, &target_obj, RELATED, &hit_obj).await.ok().and_then(|v| v.as_bool()) == Some(true) {
            return Ok(());
        }
        // 눌린 자리가 다른 프로세스 iframe 요소면 안쪽을 확인할 수 없다
        let desc = call(cdp, top, "DOM.resolveNode", crate::cdpx::grouped(top, json!({ "backendNodeId": hb }))).await.ok().and_then(|r| r.pointer("/object/description").and_then(Value::as_str).map(String::from)).unwrap_or_else(|| "another element".into());
        if desc.starts_with("iframe") {
            return Ok(());
        }
        // 덮은 요소의 설명에는 페이지가 정한 클래스·id 이름이 든다: 호출한 쪽에만 보이고 기록에는 남기지 않는다
        Err(RpcError::failed(format!("the element is covered by {desc} at ({x:.0},{y:.0}); close the overlay or scroll, or pass force=true to click anyway")).with_log("the element is covered by another element"))
    }

    /// 그 좌표에서 실제로 맞는 노드(`DOM.getNodeForLocation`)의 링크·폼 주소를 검사한다. 대상 요소만 보면, 대상 안을 꽉 채운 링크
    /// (`div role=button` 안의 `javascript:` 링크 등)나 `force`로 누른 덮은 요소가 클릭을 받아 검사를 건너뛴다.
    /// 맞는 노드를 알 수 없으면(좌표에 노드가 없음, 다른 프로세스 iframe 안) 대상 요소의 검사만으로 둔다.
    async fn guard_hit(&self, top: &str, t: &Target, hit: Option<i64>) -> Res<()> {
        let cdp = self.ctl.cdp();
        let Some(hb) = hit else { return Ok(()) };
        if t.session == top && hb == t.backend {
            return Ok(());
        }
        let Ok(obj) = object_of(cdp, top, hb).await else { return Ok(()) };
        self.guard_element(top, &obj, false).await
    }

    /// 요소 한가운데의 탭 뷰포트 좌표(CSS px). 덮개 화면의 커서를 놓는 데만 쓴다(작업공간 탭이 아니거나 구할 수 없으면 None).
    async fn element_point(&self, tab: &str, top: &str, t: &Target) -> Option<(f64, f64)> {
        if !self.in_workspace(tab) {
            return None;
        }
        let q = call(self.ctl.cdp(), &t.session, "DOM.getContentQuads", json!({ "backendNodeId": t.backend })).await.ok()?;
        let (cx, cy) = cdpx::quad_center(&first_quad(&q)?);
        let (ox, oy) = self.root_offset(tab, top, &t.session).await;
        Some((cx + ox, cy + oy))
    }

    /// 레이아웃 뷰포트의 한가운데(CSS px).
    async fn viewport_center(&self, tab: &str, top: &str) -> Option<(f64, f64)> {
        if !self.in_workspace(tab) {
            return None;
        }
        let lm = call(self.ctl.cdp(), top, "Page.getLayoutMetrics", json!({})).await.ok()?;
        let g = |k: &str| lm.pointer(&format!("/cssLayoutViewport/{k}")).and_then(Value::as_f64);
        Some((g("clientWidth")? / 2.0, g("clientHeight")? / 2.0))
    }

    async fn mouse(&self, top: &str, x: f64, y: f64, clicks: u32) -> Res<()> {
        let _commit = crate::server::compact::commit()?;
        let cdp = self.ctl.cdp();
        call(cdp, top, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y })).await?;
        for c in 1..=clicks {
            call(cdp, top, "Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": c })).await?;
            call(cdp, top, "Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": c })).await?;
        }
        Ok(())
    }

    /// 클릭할 요소를 검사하고(링크·폼 주소 정책, 가려짐) 눌러 볼 좌표와 그 좌표에서 맞는 노드(최상위 세션의 백엔드 id, 모르면 None)를 돌려준다.
    /// 누르는 일은 부른 쪽이 한다.
    async fn aim(&self, tab: &str, top: &str, t: &Target, force: bool) -> Res<(f64, f64, Option<i64>)> {
        // 페이지가 준 링크·폼 주소도 열기·이동과 같은 정책을 받는다(`javascript:` 링크가 eval 설정을 건너뛰지 못하게)
        let obj = object_of(self.ctl.cdp(), &t.session, t.backend).await?;
        self.guard_element(&t.session, &obj, false).await?;
        let (x, y) = self.click_point(tab, top, t, force).await?;
        // 클릭은 그 좌표에서 실제로 맞는 노드가 받는다: 그 노드도 같은 검사를 받는다(`force`여도). 누르기 바로 전에 새로 묻는다:
        // 가려짐 검사 뒤에 뜬 덮개(또는 스크롤)가 클릭을 받으면 그 덮개의 링크·폼 주소가 검사를 건너뛴다
        let lm = call(self.ctl.cdp(), top, "Page.getLayoutMetrics", json!({})).await?;
        let hit = self.node_at(top, &lm, x, y).await;
        self.guard_hit(top, t, hit).await?;
        Ok((x, y, hit))
    }

    /// 세션 `sess`의 노드 `backend`가 누르면 이동하곤 하는 요소인가(`NAV_PRONE`). 물을 수 없으면 false.
    async fn nav_prone(&self, sess: &str, backend: i64) -> bool {
        let cdp = self.ctl.cdp();
        match object_of(cdp, sess, backend).await {
            Ok(o) => call_fn(cdp, sess, &o, NAV_PRONE, &[]).await.ok() == Some(json!(true)),
            Err(_) => false,
        }
    }

    async fn op_click(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let t = self.resolve(tab, top, p).await?;
        let baseline = self.before(tab, top).await;
        let known: std::collections::HashSet<String> = self.ctl.list_tabs().into_iter().map(|v| v.id).collect();
        let (x, y, hit) = self.aim(tab, top, &t, b(p, "force")).await?;
        // 링크·단추·폼 안의 요소는 누른 뒤 저장 요청 등을 기다렸다가 이동하곤 한다: 주소를 더 오래 지켜본다(`settle`의 `watch`).
        // 클릭은 그 좌표에서 맞는 노드가 받으므로 그 노드도 본다(한가운데에 안쪽 링크가 놓인 카드를 누르면 그 링크가 받는다)
        let watch = t.role == "link"
            || self.nav_prone(&t.session, t.backend).await
            || match hit {
                Some(hb) if !(t.session == top && hb == t.backend) => self.nav_prone(top, hb).await,
                _ => false,
            };
        self.note_activity(tab, ActivityKind::Press, p, Some((x, y)));
        self.mouse(top, x, y, if b(p, "double") { 2 } else { 1 }).await?;
        let navigated = self.settle(tab, top, baseline, watch).await;
        let opened = self.opened_by(tab, &known).await;
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["clicked"] = json!(format!("{} {:?}", t.role, t.name).trim().to_string());
        v["navigated"] = json!(navigated);
        // 누른 것이 새 탭을 열었으면(`target=_blank`, `window.open`) 그 탭으로 이어 가도록 알린다. 이 탭은 그대로다
        v["opened_tabs"] = json!(opened);
        Ok(v)
    }

    /// 동작 전에 없던 탭 중 이 탭이 연 것(크로미움의 `openerId`). 동작 뒤 `settle`이 이미 기다렸으므로 더 기다리지 않는다.
    /// 장부를 맞춰(`prune`이 연 탭을 같은 작업공간의 에이전트 탭으로 올린다) 돌려준 id로 바로 조작할 수 있게 한다.
    /// 탭 목록과 같은 규칙으로 보이지 않는 탭(사용자 탭이 숨기는 사이트에 연 탭 등)은 빼서, 목록이 감추는 id를 여기서 알리지 않는다.
    async fn opened_by(&self, tab: &str, known: &std::collections::HashSet<String>) -> Vec<String> {
        let ids: Vec<String> = self.ctl.list_tabs().into_iter().filter(|v| !known.contains(&v.id) && v.opener.as_deref() == Some(tab)).map(|v| v.id).collect();
        if ids.is_empty() {
            return ids;
        }
        self.prune();
        // 사용자 탭이 연 탭은 주소로 보일지가 정해진다: 막 만들어져 아직 빈 문서면 그 주소가 들어올 때까지 잠깐 기다린다
        // (빈 문서로 보고 알리면 곧 숨는 사이트로 갈 탭의 id가 새어 나간다). 에이전트 탭은 주소와 상관없이 보인다
        let unsettled = |id: &String| !self.state.lock().unwrap().agent_tabs.contains_key(id) && self.view(id).is_some_and(|v| v.url.is_empty() || crate::agent::is_blank(&v.url));
        until(2_000, || !ids.iter().any(unsettled)).await;
        let mut shown = Vec::new();
        for id in ids {
            if self.check_visible(&id).await.is_ok() {
                shown.push(id);
            }
        }
        shown
    }

    async fn press_key(&self, top: &str, key: &keys::Key) -> Res<()> {
        let _commit = crate::server::compact::commit()?;
        for ev in key.events() {
            call(self.ctl.cdp(), top, "Input.dispatchKeyEvent", ev).await?;
        }
        Ok(())
    }

    async fn op_type(&self, tab: &str, top: &str, p: &Value, user_tab: bool) -> Res<Value> {
        let text = p.get("text").and_then(Value::as_str).ok_or_else(|| RpcError::invalid("text is required (an empty string clears the field)"))?;
        let t = self.resolve(tab, top, p).await?;
        if !text.is_empty() {
            self.check_egress(crate::privacy::Act::Input, &self.page_url(tab, top).await).await?;
        }
        let cdp = self.ctl.cdp();
        let clear = p.get("append").and_then(Value::as_bool) != Some(true);
        let baseline = self.before(tab, top).await;
        let _ = call(cdp, &t.session, "DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": t.backend })).await;
        let point = self.element_point(tab, top, &t).await;
        self.note_activity(tab, ActivityKind::Type, p, point);
        let obj = object_of(cdp, &t.session, t.backend).await?;
        // 이어 쓰기면 칸이 글을 받지 않았는지 보려고 쓰기 전 값을 쥔다
        let prior = if clear { String::new() } else { call_fn(cdp, &t.session, &obj, READ_VALUE, &[]).await?.get("v").and_then(Value::as_str).unwrap_or("").to_string() };
        let focused = call_fn(cdp, &t.session, &obj, FOCUS, &[json!(clear)]).await?;
        if focused != json!(true) {
            return Err(RpcError::failed("could not focus the element; it is not a text field (use click for buttons and links)"));
        }
        // 칸이 글을 버렸는지, 페이지가 글을 받아 칸을 비웠는지(바코드 칸, 채팅 입력) 가르려고 넣는 동안의 이벤트를 지켜본다
        let key = format!("__tabrippleType{}", tabripple_core::util::now_ms());
        let probing = !text.is_empty() && call_fn(cdp, &t.session, &obj, PROBE_START, &[json!(text), json!(clear), json!(key)]).await.is_ok_and(|v| v == json!(true));
        // 아래의 어느 단계가 실패하거나 명령이 취소돼도 페이지에 듣개·관찰자를 남기지 않는다
        let mut probe_end = probing.then(|| ProbeEnd { cdp: cdp.clone(), session: t.session.clone(), backend: t.backend, key: key.clone(), armed: true });
        if text.is_empty() {
            if clear {
                // 선택된 내용을 지운다
                call_fn(cdp, &t.session, &obj, SET_VALUE, &[json!("")]).await?;
            }
        } else {
            call(cdp, &t.session, "Input.insertText", json!({ "text": text })).await?;
        }
        let mut via = "keyboard";
        let mut cur = call_fn(cdp, &t.session, &obj, READ_VALUE, &[]).await?;
        let got = cur.get("v").and_then(Value::as_str).unwrap_or("").to_string();
        let ok = if clear { got == text } else { got.contains(text) };
        // 키보드로 넣은 글을 칸이 받았는데 페이지가 input 이벤트에서 가져가 칸을 바꿨다: 이미 처리됐다.
        // 스크립트로 다시 넣으면 페이지가 같은 글을 두 번 받는다(바코드를 두 번 찍은 것처럼)
        // 키보드로 넣는 동안의 표시만 본다: 스크립트로 넣을 때의 input 이벤트는 우리가 보낸 것이고, 그때 생긴 화면 변화(오류 문구 등)는 받았다는 표시가 아니다
        let kb = if !ok && probing { call_fn(cdp, &t.session, &obj, PROBE_PEEK, &[json!(key)]).await.ok() } else { None };
        let kb_flag = |k: &str| kb.as_ref().and_then(|p| p.get(k)).and_then(Value::as_bool) == Some(true);
        let taken_by_keyboard = kb_flag("seen");
        if !ok && !text.is_empty() && !taken_by_keyboard {
            // 입력 이벤트가 먹지 않았다(특수한 입력칸): 값을 직접 넣고 input·change 이벤트를 보낸다
            let want = if clear { text.to_string() } else { format!("{got}{text}") };
            call_fn(cdp, &t.session, &obj, SET_VALUE, &[json!(want)]).await?;
            cur = call_fn(cdp, &t.session, &obj, READ_VALUE, &[]).await?;
            via = "script";
        }
        let got = cur.get("v").and_then(Value::as_str).unwrap_or("").to_string();
        let kind = cur.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        // 비밀번호 칸과 `hide_user_tab_values`인 사용자 탭의 칸은 값을 되돌려 보이지 않는다(이어 쓰기면 사용자가 쓰던 글이 든다): 길이만 알린다
        let secret = kind == "password" || (user_tab && self.settings().hide_user_tab_values);
        let matches = if clear { got == text } else { got.contains(text) };
        if let Some(g) = probe_end.as_mut() {
            let _ = call_fn(cdp, &t.session, &obj, PROBE_END, &[json!(key)]).await;
            g.armed = false;
        }
        // 칸이 지금 글을 담고 있지 않아도 페이지가 받았다는 표시가 있으면 실패로 알리지 않는다: 키보드로 넣을 때 칸이 글을 담았던 때가 있었거나
        // (input 이벤트 때), 페이지가 beforeinput 등을 막고 칸 밖의 화면을 바꿨거나(제 화면에 옮겼다), 그 사이 페이지가 이동했다(주소·문서가 바뀜).
        // 실패로 알리면 에이전트가 같은 글을 또 넣는다. 막기만 하고 아무것도 바뀌지 않았으면 칸이 글을 거절한 것이다(숫자만 받는 칸)
        let missing = !text.is_empty() && !matches;
        let moved = missing && !taken_by_keyboard && self.moved_from(tab, top, &baseline).await;
        let consumed = missing && (taken_by_keyboard || moved || (kb_flag("prevented") && kb_flag("dom")));
        // 칸이 글을 담은 적도 없고 페이지가 이동하지도 않았다: 막고 다른 곳을 바꾼 것만으로는 받았는지 확실하지 않다(오류 문구를 띄운 것일 수도 있다).
        // 실패로 알리지는 않되 Enter도 누르지 않는다
        let unsure = consumed && !taken_by_keyboard && !moved;
        // 칸이 글을 버렸다(키보드로도 스크립트로도, 페이지가 받았다는 표시도 없이): 숫자 칸에 글자를 넣으면 빈 값이 된다. 성공으로 알리거나 Enter로 빈 값을 보내지 않는다
        if !text.is_empty() && !matches && !consumed && got == prior {
            let what = if kind.is_empty() { "the field".to_string() } else { format!("the field (type={kind})") };
            let now = if secret { format!("[{} chars, hidden]", got.chars().count()) } else { format!("{:?}", truncate_chars(&got, 200).0) };
            return Err(RpcError::failed(format!(
                "{what} did not take the text: its value is still {now} after typing and after setting it by script (e.g. a number field drops non-numeric text). Nothing was submitted"
            ))
            .with_log("the field rejected the typed text"));
        }
        let shown = |v: &str| -> Value { if secret { json!(format!("[{} chars, hidden]", v.chars().count())) } else { json!(truncate_chars(v, VALUE_ECHO_CHARS).0) } };
        let submit_skipped = b(p, "submit") && unsure;
        let submit = b(p, "submit") && !unsure;
        if submit {
            // 값은 이미 들어갔다. 폼의 제출 주소가 정책 밖이면 Enter를 보내지 않는다
            self.guard_element(&t.session, &obj, true).await?;
            self.press_key(top, &keys::parse("Enter").map_err(RpcError::invalid)?).await?;
        }
        let navigated = if submit { self.settle(tab, top, baseline, true).await } else { false };
        // Enter 뒤의 값: 할 일 앱처럼 제출하면 칸을 비우는 페이지가 많다. 새 문서로 이동했으면 그 칸은 없어 읽지 못한다(Enter를 누를 때의 값으로 둔다)
        let after = if submit {
            call_fn(cdp, &t.session, &obj, READ_VALUE, &[]).await.ok().and_then(|c| c.get("v").and_then(Value::as_str).map(String::from))
        } else {
            None
        };
        let fin = after.unwrap_or_else(|| got.clone());
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["typed_chars"] = json!(text.chars().count());
        v["value"] = shown(&fin);
        v["value_chars"] = json!(fin.chars().count());
        v["value_truncated"] = json!(!secret && fin.chars().count() > VALUE_ECHO_CHARS);
        // 칸이 글을 바꿔 받았다(입력 마스크, 최대 길이, 대문자 바꾸기 등)
        v["value_matches"] = json!(matches);
        // 페이지가 넣는 글을 받아 가 칸이 지금 그 글을 담고 있지 않다(바코드 칸처럼 받자마자 비우는 칸)
        v["consumed_by_page"] = json!(consumed);
        if submit {
            // Enter를 누를 때의 값: 응답의 `value`와 따로 길이와 잘림을 단다(`value`는 Enter 뒤의 값을 설명한다)
            v["submitted_value"] = shown(&got);
            v["submitted_value_chars"] = json!(got.chars().count());
            v["submitted_value_truncated"] = json!(!secret && got.chars().count() > VALUE_ECHO_CHARS);
        }
        v["via"] = json!(via);
        v["submitted"] = json!(submit);
        // submit을 달라고 했지만 칸이 글을 받았는지 확실하지 않아 Enter를 누르지 않았다(`unsure`)
        v["submit_skipped"] = json!(submit_skipped);
        v["navigated"] = json!(navigated);
        Ok(v)
    }

    async fn op_press(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let key = keys::parse(s(p, "key").ok_or_else(|| RpcError::invalid("key is required, e.g. Enter, Tab, Escape, Control+a"))?).map_err(RpcError::invalid)?;
        let cdp = self.ctl.cdp();
        let mut point = None;
        if s(p, "ref").is_some() || s(p, "selector").is_some() {
            let t = self.resolve(tab, top, p).await?;
            let obj = object_of(cdp, &t.session, t.backend).await?;
            // `focus()`는 꺼진 칸이나 초점을 받지 않는 요소에서 아무 일도 하지 않는다: 그대로 누르면 키가 앞서 초점이 있던 다른 칸으로 간다
            if call_fn(cdp, &t.session, &obj, FOCUS_ONLY, &[]).await? != json!(true) {
                return Err(RpcError::failed("could not focus that element (it is disabled, hidden, or does not take focus), so the key was not pressed. Press without ref/selector to send it to whatever has focus now"));
            }
            point = self.element_point(tab, top, &t).await;
        }
        self.note_activity(tab, ActivityKind::Key, p, point);
        let baseline = self.before(tab, top).await;
        // 글자를 만드는 키(한 글자씩 누르기)는 입력과 같다: 잠금 중이면 입력처럼 묻는다
        if key.text.as_deref().is_some_and(|t| t != "\r") && key.modifiers & (keys::CTRL | keys::META) == 0 {
            self.check_egress(crate::privacy::Act::Input, &self.page_url(tab, top).await).await?;
        }
        // Enter·Space는 초점이 있는 링크·제출 단추를 활성화한다: 그 요소가 정책 밖으로 보내면 누르지 않는다
        if s(p, "key").is_some_and(|k| ["enter", "return", "space"].iter().any(|w| k.to_ascii_lowercase().contains(w)) || k.contains(' ')) {
            self.guard_focused(tab, top).await?;
        }
        self.press_key(top, &key).await?;
        let navigated = self.settle(tab, top, baseline, key.key == "Enter").await;
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["pressed"] = json!(s(p, "key"));
        v["navigated"] = json!(navigated);
        Ok(v)
    }

    async fn op_select(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let value = s(p, "value").ok_or_else(|| RpcError::invalid("value is required (option value, visible label, or index with by=index)"))?;
        let by = s(p, "by").unwrap_or("auto");
        if !matches!(by, "auto" | "value" | "label" | "index") {
            return Err(RpcError::invalid("by must be auto, value, label or index"));
        }
        let t = self.resolve(tab, top, p).await?;
        let cdp = self.ctl.cdp();
        let point = self.element_point(tab, top, &t).await;
        self.note_activity(tab, ActivityKind::Select, p, point);
        let obj = object_of(cdp, &t.session, t.backend).await?;
        // 고른 값과 선택지 글이 오류 글에 들어가므로 기록에는 남기지 않는다
        let r = call_fn(cdp, &t.session, &obj, SELECT_OPTION, &[json!(value), json!(by)]).await.map_err(|e| {
            let why = if e.message.starts_with("no option matching") { "no option matching the given value" } else { "select failed" };
            e.with_log(why)
        })?;
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["selected"] = r;
        Ok(v)
    }

    async fn op_scroll(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let cdp = self.ctl.cdp();
        let dir = s(p, "direction").unwrap_or("down");
        let center = self.viewport_center(tab, top).await;
        self.note_activity(tab, ActivityKind::Scroll, p, center);
        // 움직이고 자리를 알릴 대상은 한 번만 고른다(`SCROLLER`): 스크롤하면 화면 한가운데의 요소가 바뀌어, 고를 때마다 다른 영역을 굴리고 또 다른 영역의 자리를 알릴 수 있었다.
        // 안쪽 영역이면 그 요소를 쥐고(`pane`), 창이면 None
        let pane = call(cdp, top, "Runtime.evaluate", json!({ "expression": format!("(()=>{{{SCROLLER}return scroller()}})()"), "objectGroup": SCROLL_GROUP, "silent": true }))
            .await
            .ok()
            .and_then(|r| r.pointer("/result/objectId").and_then(Value::as_str).map(String::from));
        let r = self.scroll_pane(tab, top, p, dir, pane.as_deref()).await;
        if pane.is_some() {
            let _ = call(cdp, top, "Runtime.releaseObjectGroup", json!({ "objectGroup": SCROLL_GROUP })).await;
        }
        r
    }

    /// `op_scroll`의 몸통: `pane`(안쪽에서 스크롤하는 요소, None이면 창)을 움직이고 그 자리를 알린다.
    async fn scroll_pane(&self, tab: &str, top: &str, p: &Value, dir: &str, pane: Option<&str>) -> Res<Value> {
        let cdp = self.ctl.cdp();
        if s(p, "ref").is_some() || s(p, "selector").is_some() {
            let t = self.resolve(tab, top, p).await?;
            call(cdp, &t.session, "DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": t.backend })).await.map_err(|_| RpcError::failed("the element is not rendered, so it cannot be scrolled into view"))?;
        } else {
            match dir {
                // 페이지가 부드러운 스크롤(`scroll-behavior: smooth`)을 써도 바로 옮긴다: 애니메이션 중간 자리를 알리지 않게
                "top" | "bottom" => match pane {
                    Some(o) => {
                        call_fn(cdp, top, o, "function(b){this.scrollTo({left:this.scrollLeft,top:b?this.scrollHeight:0,behavior:'instant'})}", &[json!(dir == "bottom")]).await?;
                    }
                    None => {
                        let to = if dir == "top" { "0" } else { "document.documentElement.scrollHeight" };
                        eval_main(cdp, top, &format!("window.scrollTo({{left:scrollX,top:{to},behavior:'instant'}})")).await?;
                    }
                },
                "up" | "down" => {
                    let amount = n(p, "amount").map(|a| a as f64);
                    match pane {
                        // 안쪽 요소가 스크롤하는 페이지면 고른 그 요소를 직접 굴린다(기본은 보이는 높이의 80%): 휠은 포인터 밑의 가장 안쪽 스크롤 요소를
                        // 움직여, 그 자리에 든 다른 안쪽 영역을 굴리고 고른 요소의 자리는 그대로라고 알릴 수 있었다
                        Some(o) => {
                            call_fn(cdp, top, o, "function(a,down){const r=this.getBoundingClientRect();\
const h=Math.max(0,Math.min(r.bottom,innerHeight)-Math.max(r.top,0))||this.clientHeight;const d=a>0?a:Math.round(h*0.8);\
this.scrollBy({left:0,top:down?d:-d,behavior:'instant'})}", &[json!(amount.unwrap_or(0.0)), json!(dir == "down")])
                            .await?;
                        }
                        None => {
                            let lm = call(cdp, top, "Page.getLayoutMetrics", json!({})).await?;
                            let vw = lm.pointer("/cssVisualViewport/clientWidth").and_then(Value::as_f64).unwrap_or(800.0);
                            let vh = lm.pointer("/cssVisualViewport/clientHeight").and_then(Value::as_f64).unwrap_or(600.0);
                            let amount = amount.unwrap_or((vh * 0.8).round());
                            let delta = if dir == "down" { amount } else { -amount };
                            call(cdp, top, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": vw / 2.0, "y": vh / 2.0, "deltaX": 0, "deltaY": delta })).await?;
                        }
                    }
                }
                other => return Err(RpcError::invalid(format!("direction must be up, down, top or bottom, not {other:?}"))),
            }
        }
        // 휠과 요소로 스크롤은 페이지가 애니메이션으로 움직일 수 있다(부드러운 스크롤): 자리가 멈출 때까지(최대 3초) 보고 끝난 자리를 알린다
        let pos = || async move {
            match pane {
                Some(o) => call_fn(cdp, top, o, "function(){return {y:Math.round(this.scrollTop),max:Math.max(0,Math.round(this.scrollHeight-this.clientHeight))}}", &[]).await,
                None => eval_main(cdp, top, "({y:Math.round(scrollY),max:Math.max(0,Math.round(document.documentElement.scrollHeight-innerHeight))})").await,
            }
            .unwrap_or(Value::Null)
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        let settle_end = Instant::now() + Duration::from_secs(3);
        let mut pos_now = pos().await;
        while Instant::now() < settle_end {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let next = pos().await;
            let still = next == pos_now;
            pos_now = next;
            if still {
                break;
            }
        }
        let y = pos_now.get("y").and_then(Value::as_i64).unwrap_or(0);
        let max = pos_now.get("max").and_then(Value::as_i64).unwrap_or(0);
        Ok(json!({ "tab": tab, "scroll_y": y, "max_scroll_y": max, "at_top": y <= 0, "at_bottom": y >= max }))
    }

    // ---- 읽기·화면 ----

    /// 본문과 링크. 글자는 `offset`부터 `max_chars`개씩, 링크는 `link_offset`부터 `link_limit`개씩 돌려준다(걸러 보려면 `link_filter`).
    /// 잘린 쪽은 `truncated`와 `next_offset`(`next_link_offset`)으로 이어 읽는다. `total_chars`·`links_total`은 페이지 전체의 값이다
    /// (읽기 한도 때문에 페이지의 뒷부분을 담지 못했으면 `source_truncated`로 따로 알린다).
    async fn op_read(&self, tab: &str, p: &Value, user_tab: bool) -> Res<Value> {
        let max = n(p, "max_chars").map(|v| v as usize).unwrap_or(self.settings().snapshot_max_chars).clamp(1, 1_000_000);
        let offset = n(p, "offset").unwrap_or(0) as usize;
        let mut c = self.ctl.read(tab).await?;
        // 글을 읽은 문서의 주소가 규칙을 지나는가(읽기 전의 검사와 읽은 문서 사이에 페이지가 넘어갔을 수 있다)
        if !c.from_copy && !self.top_url_allowed(user_tab, &c.url) {
            return Err(self.moved_away(tab, user_tab));
        }
        // `hide_user_tab_values`면 사용자 탭의 본문은 입력칸 값과 편집 영역의 글(사용자가 쓰던 글)을 뺀 글로 바꾼다(`snapshot`과 같은 설정).
        // 화면 글자 상자로 모은 본문에는 그 글이 섞여 가려 낼 수 없다. 가린 글을 확인하지 못하면 아무것도 돌려주지 않는다
        let hide = user_tab && !c.from_copy && self.settings().hide_user_tab_values;
        if hide {
            let masked = self.text_without_user_values(tab, &c.url).await.ok_or_else(|| {
                RpcError::failed("could not read this tab with the user's typed values hidden (hide_user_tab_values is on); nothing was returned. Try again")
            })?;
            let cap = tabripple_core::layers::Limits::READ.text_bytes;
            let text = masked.text;
            c.total_chars = text.chars().count();
            c.text_capped = text.len() > cap;
            c.text = text[..text.floor_char_boundary(cap)].to_string();
            // 링크도 같은 걸음에서 편집 영역 밖의 것만 모은 목록으로 바꾼다(코어의 목록에는 초안 속 링크가 섞여 있다)
            c.links = masked.links.into_iter().map(|l| tabripple_core::store::AiLink { href: l.href, text: l.text.chars().take(160).collect() }).collect();
            c.links_total = masked.links_total.max(c.links.len());
        }
        let main_held = c.text.chars().count();
        // 살아 있는 탭이면 문서 종류와 iframe의 글도 본다(저장된 복사본에는 최상위 문서만 있다). 본문 읽기는 최상위 문서만 담는다:
        // 예전에는 iframe·frameset 페이지의 글이 소리 없이 빠졌다. 프레임은 이번에 돌려줄 글자 범위를 채우고 하나 더 넘길 만큼만 읽는다
        // (그래야 `truncated`가 맞다). 나머지는 다음 offset으로 읽을 때 읽는다
        let need = offset.saturating_add(max).saturating_add(1).saturating_sub(main_held);
        let extra = if c.from_copy { None } else { self.read_extras(tab, user_tab, hide, need, offset).await };
        if extra.as_ref().is_some_and(|x| x.login_site) {
            // 로그인 허용 사이트의 문서(사용자의 로그인으로 그렸을 수 있다)를 iframe에서 읽어 돌려준다: 그 사이트의 탭을 연 것과 같이 잠금을 건다
            self.taint("an agent read a login site's page inside a frame");
        }
        let pdf = extra.as_ref().is_some_and(|x| x.content_type.as_deref() == Some("application/pdf"));
        let mut full = c.text.clone();
        let mut frames = Vec::new();
        let mut frame_chars = 0usize;
        if let Some(x) = extra.as_ref().filter(|_| !pdf) {
            for (i, f) in x.frames.iter().enumerate() {
                let head = format!("\n\n[frame {}: {:?} {}]\n", i + 1, f.title, f.url);
                full.push_str(&head);
                full.push_str(&f.text);
                frame_chars += head.chars().count() + f.text.chars().count();
                frames.push(json!({ "frame": i + 1, "url": f.url, "title": f.title, "chars": f.text.chars().count() }));
            }
        }
        let held = main_held + frame_chars;
        let (text, end) = char_window(&full, offset, max);
        let more = end < held;
        let link_limit = n(p, "link_limit").map(|v| v as usize).unwrap_or(DEFAULT_LINKS).min(MAX_LINKS_PER_CALL);
        let link_offset = n(p, "link_offset").unwrap_or(0) as usize;
        let filter = s(p, "link_filter").map(str::trim).filter(|f| !f.is_empty()).map(str::to_lowercase);
        let matching: Vec<&tabripple_core::store::AiLink> = c.links.iter().filter(|l| filter.as_ref().is_none_or(|f| l.text.to_lowercase().contains(f) || l.href.to_lowercase().contains(f))).collect();
        let links: Vec<Value> = matching.iter().skip(link_offset).take(link_limit).map(|l| json!({ "text": l.text, "href": l.href })).collect();
        let link_end = link_offset + links.len();
        let frozen = self.view(tab).is_some_and(|v| v.frozen);
        let mut out = json!({
            "tab": tab, "url": c.url, "title": c.title, "text": text, "truncated": more, "offset": offset, "next_offset": more.then_some(end),
            // 프레임 글이 한도에 닿아 잘렸으면 그 뒤는 담지 못했다: 본문이 잘린 것과 같이 알린다
            "total_chars": c.total_chars.max(main_held) + frame_chars, "source_truncated": c.text_capped || extra.as_ref().is_some_and(|x| x.cut),
            "links": links, "links_total": if filter.is_some() { matching.len() } else { c.links_total.max(c.links.len()) }, "links_unfiltered_total": c.links_total.max(c.links.len()),
            // 링크를 하나도 달라고 하지 않았으면(link_limit=0) 이어 읽을 자리도 없다: 같은 자리를 되풀이해 가리키지 않는다
            "links_filtered": filter.is_some(), "link_offset": link_offset, "link_limit": link_limit, "next_link_offset": (link_limit > 0 && link_end < matching.len()).then_some(link_end),
            "links_source_truncated": c.links_total > c.links.len(),
            "from_copy": c.from_copy, "frozen": frozen,
            // iframe의 글은 본문 뒤에 `[frame N: "제목" 주소]` 머리를 달고 이어 붙였다(`total_chars`에 든다). 링크는 최상위 문서의 것만이다
            "frames": frames,
            // 읽지 못한 프레임(시간·개수 한도, 답하지 않음), 정책으로 뺀 프레임(갈 수 없는 주소, 숨기는 사이트), 아직 보지 않은 프레임(글자 범위가 이미 찼다)
            "frames_unread": extra.as_ref().map_or(0, |x| x.unread),
            "frames_withheld": extra.as_ref().map_or(0, |x| x.withheld),
            "frames_pending": extra.as_ref().is_some_and(|x| x.pending),
            // 이어 읽기인데 지난번에 담은 iframe을 이번에 담지 못했다(답하지 않음, 닫힘): offset 앞의 글이 달라져 이어지지 않을 수 있다
            "frames_shifted": extra.as_ref().is_some_and(|x| x.shifted),
            "content_type": extra.as_ref().and_then(|x| x.content_type.clone()),
        });
        if pdf {
            // 크로미움의 PDF 보기는 글을 페이지에 내놓지 않는다: 빈 글을 "글이 없는 페이지"로 오해하지 않게 알린다
            out["pdf"] = json!(true);
            out["note"] = json!(format!("this tab shows a PDF in the browser's PDF viewer; its text is not extracted. Look at it with screenshot (tab {tab}), or download it and read it with a PDF tool"));
        }
        Ok(out)
    }

    /// 최상위 문서의 글에서 사용자가 쓰던 값을 뺀 것과 편집 영역 밖의 링크들(`UNTYPED`, 한 번의 걸음). 격리된 세계에서 읽는다.
    /// 읽지 못했거나 읽은 문서가 `url`(본문을 읽고 규칙을 본 문서)이 아니면 None.
    async fn text_without_user_values(&self, tab: &str, url: &str) -> Option<Untyped> {
        let cdp = self.ctl.cdp();
        let top = self.ctl.session_of(tab).ok()?;
        let deadline = Instant::now() + Duration::from_millis(FRAME_READ_BUDGET_MS);
        let frame = within(deadline, frame_tree(cdp, &top)).await?.into_iter().next()?.id;
        let ctx = read_world(cdp, &top, &frame, &mut std::collections::HashMap::new(), deadline).await?;
        let cap = tabripple_core::layers::Limits::READ.links;
        let expr = format!("(()=>{{const LINK_CAP={cap};{UNTYPED}return {{...untyped(true),url:location.href}}}})()");
        let r = within(deadline, call(cdp, &top, "Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true, "silent": true }))).await?;
        let v = r.pointer("/result/value")?;
        if without_fragment(v.get("url")?.as_str()?) != without_fragment(url) {
            return None;
        }
        serde_json::from_value(v.clone()).ok()
    }

    /// 살아 있는 탭의 문서 종류(`document.contentType`)와 iframe들의 글. 탭을 되살리지 않는다(세션이 없으면 None).
    /// 프레임마다 따로 만든 격리된 세계에서 읽어 다른 출처 iframe(같은 프로세스든 다른 프로세스든)도 읽고, 페이지의 스크립트와 섞이지 않는다.
    /// - 보이는 것과 정책(`frame_verdict`): 사람이 볼 수 있는 iframe만 보고(숨김, 크기 0, 화면 밖, 투명한 iframe의 글은 프롬프트 주입이나 감춘 내용일 수 있다),
    ///   그 프레임과 위 프레임들의 주소·출처에 최상위 문서와 같은 규칙을 쓴다(뺀 프레임은 `withheld`). 로그인 허용 사이트의 프레임을 담으면
    ///   `login_site`로 알려 부른 쪽이 유출 잠금을 건다.
    /// - 시간: CDP 호출 하나는 `FRAME_CALL_MS`, 모두 합쳐 `FRAME_READ_BUDGET_MS`까지만 기다린다. 읽으려 한 프레임은 읽지 못했어도 `MAX_READ_FRAMES`에 센다.
    ///   프레임 글이 `need` 글자를 채우면 멈춘다(`pending`). 읽지 못한 프레임은 `unread`로 센다.
    /// 브라우저의 프레임(PDF 보기 같은 chrome-extension:)은 소리 없이 뺀다.
    /// - 이어 읽기: 같은 문서를 `offset`으로 이어 읽으면 지난번에 담은 프레임을 그 차례대로 먼저 담고, 그 밖의 프레임은 뒤에 붙인다(`ReadLayout`).
    ///   지난번에 시간이 모자라 못 읽은 프레임이 이번에 읽혀도 앞서 담은 프레임 사이에 끼어 offset을 밀지 않는다. 앞서 담은 프레임을 이번에 담지 못했으면 `shifted`.
    /// - 묶기: 프레임 글은 문서(로더·주소)를 승인한 뒤 읽고, 읽은 뒤에도 그 프레임과 위 모든 프레임이 같은 문서인지 본다(`same_chain`). 그 사이 넘어갔으면
    ///   (승인하지 않은 주소일 수 있다) 버리고 `unread`로 센다.
    /// - `hide`(`hide_user_tab_values`인 사용자 탭): 프레임의 글도 편집 영역의 글을 뺀 글(`UNTYPED`)이다.
    async fn read_extras(&self, tab: &str, user_tab: bool, hide: bool, need: usize, offset: usize) -> Option<ReadExtras> {
        const FRAME_TEXT: &str = "(()=>{const b=document.body;if(!b||innerWidth<2||innerHeight<2)return null;return {title:document.title,text:b.innerText,url:location.href}})()";
        let masked = format!("(()=>{{const LINK_CAP=0;{UNTYPED}const b=document.body;if(!b||innerWidth<2||innerHeight<2)return null;return {{title:document.title,text:untyped(false).text,url:location.href}}}})()");
        let frame_text = if hide { masked.as_str() } else { FRAME_TEXT };
        let cdp = self.ctl.cdp();
        let top = self.ctl.session_of(tab).ok()?;
        let deadline = Instant::now() + Duration::from_millis(FRAME_READ_BUDGET_MS);
        let content_type = within(deadline, eval_main(cdp, &top, "document.contentType")).await.and_then(|v| v.as_str().map(String::from));
        let mut out = ReadExtras { content_type, frames: Vec::new(), unread: 0, withheld: 0, pending: false, cut: false, login_site: false, shifted: false };
        if out.content_type.as_deref() == Some("application/pdf") {
            return Some(out);
        }
        if need == 0 {
            // 돌려줄 글자 범위를 본문이 이미 채웠다: 다른 프로세스 iframe까지 묻지 않는다(시간을 쓰지 않는다). 프레임이 있는지만 본다
            let local = within(deadline, frame_tree(cdp, &top)).await.map_or(0, |t| t.len().saturating_sub(1));
            out.pending = local > 0 || !self.ctl.child_frames(tab).is_empty();
            return Some(out);
        }
        let Some(mut map) = self.frame_map(tab, &top, deadline).await else {
            out.unread += 1;
            return Some(out);
        };
        out.unread += map.unread_sessions;
        // 같은 문서를 이어 읽으면 지난번에 담은 프레임을 그 차례대로 앞에 둔다
        let top_loader = map.nodes[0].loader.clone();
        let prev: Vec<String> = {
            let st = self.state.lock().unwrap();
            st.read_layouts.get(tab).filter(|l| offset > 0 && l.top_loader == top_loader).map(|l| l.emitted.clone()).unwrap_or_default()
        };
        let mut cands: Vec<String> = prev.iter().filter(|id| map.cands.contains(id)).cloned().collect();
        cands.extend(map.cands.iter().filter(|id| !prev.contains(id)).cloned());
        // 앞서 담았던 프레임이 이제 없다(닫혔다): 그 뒤의 offset이 어긋난다
        out.shifted = prev.iter().any(|id| !map.cands.contains(id));
        let mut emitted: Vec<String> = Vec::new();
        // 본 프레임은 `cands[..seen]`: 그 뒤는 글자 범위가 차서(`pending`) 보지 않았거나 한도에 걸렸다
        let mut seen = cands.len();
        let (mut attempts, mut got, mut budget) = (0usize, 0usize, MAX_FRAME_TEXT_CHARS);
        for (k, id) in cands.iter().enumerate() {
            if got >= need {
                out.pending = true;
                seen = k;
                break;
            }
            if attempts >= MAX_READ_FRAMES || budget == 0 || Instant::now() >= deadline {
                out.unread += cands.len() - k;
                break;
            }
            attempts += 1;
            let login = match self.frame_verdict(&mut map, id, user_tab, deadline).await {
                FrameVerdict::Take { login } => login,
                FrameVerdict::Skip => continue,
                FrameVerdict::Withheld => {
                    out.withheld += 1;
                    continue;
                }
                FrameVerdict::Unread => {
                    out.unread += 1;
                    continue;
                }
            };
            // 가리는 중이면 부모 문서의 편집 영역 안에 놓인 iframe(위 프레임 어느 하나라도)은 읽지 않는다: 부모의 글에서는 그 자리를 `[hidden]`으로 가렸다
            if hide {
                match self.owner_in_editable(&map, id, deadline).await {
                    Some(false) => {}
                    Some(true) => {
                        out.withheld += 1;
                        continue;
                    }
                    None => {
                        out.unread += 1;
                        continue;
                    }
                }
            }
            let (Some(sess), Some(f)) = (map.home.get(id).cloned(), map.nodes.iter().find(|n| &n.id == id).cloned()) else {
                out.unread += 1;
                continue;
            };
            let Some(ctx) = read_world(cdp, &sess, id, &mut map.worlds, deadline).await else {
                out.unread += 1;
                continue;
            };
            let r = within(deadline, call(cdp, &sess, "Runtime.evaluate", json!({ "expression": frame_text, "contextId": ctx, "returnByValue": true, "silent": true }))).await;
            let Some(v) = r.and_then(|r| r.pointer("/result/value").cloned()) else {
                out.unread += 1;
                continue;
            };
            // 읽은 글이 승인한 문서의 것인가: 글과 함께 읽은 주소, 그리고 읽은 뒤의 프레임 문서(로더·주소)가 승인할 때와 같아야 한다
            let read_url = v.get("url").and_then(Value::as_str).map(without_fragment);
            if read_url.is_some_and(|u| u != f.url) || !self.same_chain(&map, id).await {
                out.unread += 1;
                continue;
            }
            let text = v.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if text.is_empty() {
                continue;
            }
            let (text, cut) = truncate_chars(&text, budget);
            out.cut |= cut;
            let chars = text.chars().count();
            budget -= chars;
            got += chars;
            out.login_site |= login;
            emitted.push(id.clone());
            out.frames.push(FrameText { url: f.url.clone(), title: v.get("title").and_then(Value::as_str).unwrap_or("").to_string(), text });
        }
        // 앞서 담았던 프레임을 이번에 보고도 담지 못했다(답하지 않음, 숨음, 규칙, 빈 글) 또는 한도에 걸려 보지 못했다: 그 뒤의 offset이 어긋난다
        // (글자 범위가 차서 보지 않은 것은 이번 범위 뒤에 있어 상관없다)
        let unseen_by_limit = if out.pending { &[][..] } else { &cands[seen.min(cands.len())..] };
        out.shifted |= cands[..seen.min(cands.len())].iter().chain(unseen_by_limit).any(|id| prev.contains(id) && !emitted.contains(id));
        // 이번 차례를 남긴다: 처음부터 읽었으면 새로, 이어 읽었으면 앞서 담은 차례에 이어서(앞서 담은 것이 먼저 오므로 그대로 이번 차례다)
        self.state.lock().unwrap().read_layouts.insert(tab.to_string(), ReadLayout { top_loader, emitted });
        Some(out)
    }

    /// 최상위 문서 주소가 그 탭에 거는 규칙을 지나는가: 에이전트 탭은 갈 수 있는 주소(`check_committed`, 동결 화면 포함), 사용자 탭은 보여도 되는 주소
    /// (`check_visible`의 주소 검사와 같다). 읽기 전의 검사와 실제로 읽은 문서 사이에 페이지가 넘어갔을 때 그 문서의 내용을 돌려주지 않으려고 본다.
    fn top_url_allowed(&self, user_tab: bool, url: &str) -> bool {
        let s = self.settings();
        if user_tab {
            !crate::urlcheck::is_settings_url(url) && crate::privacy::user_tab_url_visible(url, &s.sensitive_sites, s.hide_sensitive_sites)
        } else {
            self.ctl.is_frozen_url(url) || crate::urlcheck::check_committed(url, &s).is_ok()
        }
    }

    /// 읽는 사이 페이지가 규칙 밖으로 넘어갔을 때의 오류. 사용자 탭은 보이지 않는 탭과 같은 오류다(`check_visible`).
    fn moved_away(&self, tab: &str, user_tab: bool) -> RpcError {
        if user_tab {
            RpcError::not_found(format!("no tab with id {:?}; list them with tabs", &tab[..tab.len().min(8)]))
        } else {
            RpcError::failed("the page moved to an address the policy refuses while it was being read; nothing from it was returned")
        }
    }

    /// 세션마다 지금의 프레임 트리(세션 하나에 `FRAME_CALL_MS`까지). 읽지 못한 세션은 빠진다(`chain_unchanged`가 바뀐 것으로 본다).
    async fn current_frames(&self, sessions: &[String]) -> std::collections::HashMap<String, Vec<cdpx::FrameNode>> {
        let mut out = std::collections::HashMap::new();
        let mut asked = std::collections::HashSet::new();
        for s in sessions {
            if !asked.insert(s) {
                continue;
            }
            let until = Instant::now() + Duration::from_millis(FRAME_CALL_MS);
            if let Some(list) = within(until, cdpx::frame_nodes(self.ctl.cdp(), s)).await {
                out.insert(s.clone(), list);
            }
        }
        out
    }

    /// 프레임 `id`와 그 위 모든 프레임(최상위 문서까지)이 지금도 승인할 때의 문서(같은 로더·같은 주소)인가. 조상 하나가 넘어가도
    /// 그 아래 문서는 승인하지 않은 문서에 들어 있을 수 있다. 물을 수 없었으면 아니라고 본다.
    async fn same_chain(&self, map: &FrameMap, id: &str) -> bool {
        let sessions: Vec<String> = frame_chain(&map.nodes, id).map(|c| c.iter().filter_map(|n| map.home.get(&n.id).cloned()).collect()).unwrap_or_default();
        let now = self.current_frames(&sessions).await;
        chain_unchanged(map, id, &now)
    }

    /// 프레임 `f`(세션 `sess`)에 지금도 승인한 문서(같은 로더·같은 주소)가 있는가. 물을 수 없었으면 아니라고 본다.
    async fn same_document(&self, sess: &str, f: &cdpx::FrameNode) -> bool {
        let until = Instant::now() + Duration::from_millis(FRAME_CALL_MS);
        within(until, cdpx::frame_nodes(self.ctl.cdp(), sess)).await.is_some_and(|list| list.iter().any(|n| n.id == f.id && n.loader == f.loader && n.url == f.url))
    }

    /// 탭의 모든 프레임(최상위 세션과 다른 프로세스 iframe 세션들)과 각 프레임이 사는 세션(`FrameMap`). `read`와 `snapshot`이 함께 쓴다.
    /// 최상위 세션의 트리는 기한 없이(CDP 호출 한도까지) 묻고, 읽지 못했으면 None. 다른 세션은 `deadline`까지만 묻고 못 읽으면 `unread_sessions`로 센다.
    async fn frame_map(&self, tab: &str, top: &str, deadline: Instant) -> Option<FrameMap> {
        let cdp = self.ctl.cdp();
        let mut map = FrameMap::default();
        let top_nodes = cdpx::frame_nodes(cdp, top).await.ok().filter(|n| !n.is_empty())?;
        let mut lists = vec![(top.to_string(), top_nodes)];
        for (sess, _) in self.ctl.child_frames(tab) {
            match within(deadline, cdpx::frame_nodes(cdp, &sess)).await {
                Some(list) => lists.push((sess, list)),
                None => map.unread_sessions += 1,
            }
        }
        for (i, (sess, list)) in lists.into_iter().enumerate() {
            for (j, f) in list.into_iter().enumerate() {
                if map.home.contains_key(&f.id) {
                    continue;
                }
                map.home.insert(f.id.clone(), sess.clone());
                // 최상위 세션의 첫 프레임은 최상위 문서다(부른 쪽이 따로 담는다)
                if i != 0 || j != 0 {
                    map.cands.push(f.id.clone());
                }
                map.nodes.push(f);
            }
        }
        Some(map)
    }

    /// 프레임 하나의 내용을 돌려줘도 되는가. 먼저 보이는지 보고(숨은 프레임은 정책으로 뺀 수에 넣지 않는다), 다음에 사이트 규칙을 본다:
    /// 그 프레임과 위 프레임들의 주소·출처(`frame_policy_urls`)가 모두 최상위 문서와 같은 규칙을 지나야 한다. 에이전트 탭은 갈 수 있는 주소
    /// (`check_committed`), 사용자 탭은 숨기지 않는 사이트(`sensitive_sites`, 설정 화면). `hide_sensitive_sites`면 사용자 탭의 프레임은 문서 종류(no-store)를
    /// 확인할 길이 없어 모두 뺀다. 프레임이나 그 조상 하나를 모르면 어느 사이트의 문서인지 말할 수 없어 읽지 않는다(`Unread`).
    async fn frame_verdict(&self, map: &mut FrameMap, id: &str, user_tab: bool, deadline: Instant) -> FrameVerdict {
        let Some(chain) = frame_chain(&map.nodes, id) else { return FrameVerdict::Unread };
        if browser_ui_frame(&chain) {
            return FrameVerdict::Skip;
        }
        match self.frame_shown(&chain, &map.home, &mut map.worlds, &mut map.shown, &mut map.owners, deadline).await {
            Some(true) => {}
            Some(false) => return FrameVerdict::Skip,
            None => return FrameVerdict::Unread,
        }
        self.frame_policy(&chain, user_tab)
    }

    /// `frame_verdict`의 사이트 규칙 판정(보이는지는 이미 본 프레임 사슬 `chain`): 뺄지(`Withheld`), 담을지(`Take`).
    fn frame_policy(&self, chain: &[&cdpx::FrameNode], user_tab: bool) -> FrameVerdict {
        let settings = self.settings();
        let urls = frame_policy_urls(chain);
        let allowed = |u: &str| {
            if user_tab {
                !crate::urlcheck::is_settings_url(u) && crate::privacy::user_tab_url_visible(u, &settings.sensitive_sites, false)
            } else {
                crate::urlcheck::check_committed(u, &settings).is_ok()
            }
        };
        if (user_tab && settings.hide_sensitive_sites) || !urls.iter().all(|u| allowed(u)) {
            return FrameVerdict::Withheld;
        }
        let grants = settings.grants();
        FrameVerdict::Take { login: urls.iter().any(|u| crate::logins::is_login_site(u, &grants)) }
    }

    /// 프레임(`chain[0]`)이 보이는가: 그 프레임부터 최상위 바로 아래까지 각 프레임을 품은 iframe 요소가 부모 문서에서 보이는가(`FRAME_OWNER_SHOWN`).
    /// 요소는 부모 프레임의 격리된 세계에서 본다(페이지가 `getComputedStyle` 등을 바꿔 속이지 못하게). 물을 수 없었으면 None.
    /// 찾은 iframe 요소는 `owners`에 (부모 세션, 백엔드 id)로 남긴다(스냅샷이 프레임 내용을 그 요소 밑에 붙인다).
    async fn frame_shown(
        &self,
        chain: &[&cdpx::FrameNode],
        home: &std::collections::HashMap<String, String>,
        worlds: &mut std::collections::HashMap<String, i64>,
        shown: &mut std::collections::HashMap<String, bool>,
        owners: &mut std::collections::HashMap<String, (String, i64)>,
        deadline: Instant,
    ) -> Option<bool> {
        let cdp = self.ctl.cdp();
        for f in chain {
            let Some(parent) = f.parent.as_deref() else { break };
            let vis = match shown.get(&f.id) {
                Some(v) => *v,
                None => {
                    let sess = home.get(parent)?.clone();
                    let ctx = read_world(cdp, &sess, parent, worlds, deadline).await?;
                    let (owner, vis) = owner_shown(cdp, &sess, &f.id, ctx, deadline).await?;
                    owners.insert(f.id.clone(), (sess, owner));
                    shown.insert(f.id.clone(), vis);
                    vis
                }
            };
            if !vis {
                return Some(false);
            }
        }
        Some(true)
    }

    /// 프레임 `id`나 그 위 프레임 하나라도 부모 문서의 편집 영역 안에 놓인 iframe에 들었는가(`IN_EDITABLE`). `frame_verdict`가 iframe 요소와
    /// 부모의 격리된 세계를 물어 둔 뒤에 부른다. 물을 수 없었으면 None.
    async fn owner_in_editable(&self, map: &FrameMap, id: &str, deadline: Instant) -> Option<bool> {
        let cdp = self.ctl.cdp();
        for f in frame_chain(&map.nodes, id)? {
            let Some(parent) = f.parent.as_deref() else { break };
            let (sess, owner) = map.owners.get(&f.id)?;
            let ctx = *map.worlds.get(parent)?;
            let obj = within(deadline, call(cdp, sess, "DOM.resolveNode", crate::cdpx::grouped(sess, json!({ "backendNodeId": owner, "executionContextId": ctx })))).await?;
            let obj = obj.pointer("/object/objectId").and_then(Value::as_str)?.to_string();
            if within(deadline, call_fn(cdp, sess, &obj, IN_EDITABLE, &[])).await? == json!(true) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// 화면 그림. 기본은 지금 보이는 화면, `full`은 페이지 전체(한 장의 높이 한도 `MAX_SHOT_CSS_H`), `y`·`height`는 페이지의 한 띠(CSS px)다.
    /// 잘렸으면(`cropped`) 어디까지 담았는지(`captured_css`)와 이어 찍을 자리(`next_y`)를 알린다: 긴 페이지는 띠를 이어 찍어 모두 본다.
    /// 그림이 너무 작게 줄었으면(`scale`) 그렇다고 알린다. 보내지 못할 만큼 크면 성공으로 돌려주지 않고 오류로 알린다.
    /// 다른 탭에 가려진 탭도 앞으로 가져오지 않고 찍어 본다. 찍지 못하면 `foreground`를 줘야만 앞으로 가져온다.
    /// 화면 크기·dpr과 clip에 곱한 확대 배율은 한 확대 상태에서 읽은 값이어야 한다(`shot_metrics`). 찍는 동안 확대가 바뀌었거나(찍은 뒤 다시 읽어 본다)
    /// 그림이 `max_px`를 넘었으면 처음부터 다시 찍는다: 섞인 값으로 찍은 그림은 `max_px`를 넘고 `captured_css`가 실제로 담긴 구간과 다르다.
    async fn op_screenshot(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let max_px = n(p, "max_px").unwrap_or(1568).clamp(200, 4000) as f64;
        let mut activated = false;
        // 반올림 등으로 그림이 max_px를 넘었을 때 다음 시도의 배율에 곱한다
        let mut fit = 1.0;
        for attempt in 1..=SHOT_ATTEMPTS {
            let (v, zoom, size) = self.shot_once(tab, top, p, max_px, fit, &mut activated).await?;
            // 표면이 아닌 뷰에서 찍은 그림은 clip을 따르지 않고 실제로 담긴 대로 알린다(`fallback_scale`)
            if v["fallback_view"] == true {
                return Ok(v);
            }
            let after = call(self.ctl.cdp(), top, "Page.getLayoutMetrics", json!({})).await.map(|lm| tabripple_core::freeze::page_zoom(&lm)).ok();
            let zoom_moved = after.is_some_and(|z| !same_zoom(z, zoom));
            let longest = size.map_or(0, |(w, h)| w.max(h)) as f64;
            if !zoom_moved && longest <= max_px {
                return Ok(v);
            }
            if longest > max_px {
                fit *= (max_px - 0.5) / longest;
            }
            tabripple_core::trace::log(format!("agent: screenshot {tab}: attempt {attempt} retried (zoom {zoom} -> {after:?}, image {size:?}, max_px {max_px})"));
        }
        Err(RpcError::failed("the tab's browser zoom kept changing while the screenshot was taken, so the image would not match the reported area. Take the screenshot again"))
    }

    /// 화면 값(보이는 화면의 CSS 크기·스크롤 자리·devicePixelRatio)과 확대 배율(`Page.getLayoutMetrics`)을 한 확대 상태에서 읽는다.
    /// 둘은 따로 읽을 수밖에 없어(dpr은 페이지에만 있다) 화면 값을 확대 배율 읽기 두 번 사이에 두고, 두 배율이 같을 때만 쓴다(다르면 다시 읽는다).
    async fn shot_metrics(&self, tab: &str, top: &str) -> Res<(tabripple_core::page::Metrics, Value, f64)> {
        let cdp = self.ctl.cdp();
        for _ in 0..SHOT_ATTEMPTS {
            let before = call(cdp, top, "Page.getLayoutMetrics", json!({})).await?;
            let m = tabripple_core::page::metrics(cdp, top, tab).await?;
            let lm = call(cdp, top, "Page.getLayoutMetrics", json!({})).await?;
            let zoom = tabripple_core::freeze::page_zoom(&lm);
            if same_zoom(tabripple_core::freeze::page_zoom(&before), zoom) {
                return Ok((m, lm, zoom));
            }
        }
        Err(RpcError::failed("the tab's browser zoom kept changing while the screenshot was being prepared. Take the screenshot again"))
    }

    /// 한 번 찍는다. 돌려주는 값: 응답, clip에 쓴 확대 배율, 그림의 픽셀 크기(읽을 수 있으면).
    async fn shot_once(&self, tab: &str, top: &str, p: &Value, max_px: f64, fit: f64, activated: &mut bool) -> Res<(Value, f64, Option<(u32, u32)>)> {
        let png = s(p, "format") == Some("png");
        let (m, lm, zoom) = self.shot_metrics(tab, top).await?;
        let cw = lm.pointer("/cssContentSize/width").and_then(Value::as_f64).unwrap_or(m.vw as f64);
        let ch = lm.pointer("/cssContentSize/height").and_then(Value::as_f64).unwrap_or(m.vh as f64);
        let (page_w, page_h) = (cw.max(m.vw as f64), ch.max(m.vh as f64));
        let ranged = p.get("y").is_some() || p.get("height").is_some();
        let paged = b(p, "full") || ranged;
        // 찍을 영역(CSS px)과 잘림
        let (w, h, x0, y0, next_y) = if paged {
            let start = n(p, "y").unwrap_or(0) as f64;
            if start >= page_h {
                return Err(RpcError::invalid(format!("y={start:.0} is below the end of the page, which is {page_h:.0} CSS px tall")));
            }
            let want = n(p, "height").map(|v| v as f64).unwrap_or(MAX_SHOT_CSS_H).clamp(1.0, MAX_SHOT_CSS_H);
            let h = want.min(page_h - start);
            let end = start + h;
            (page_w, h, 0.0, start, (end < page_h - 0.5).then(|| end.round() as u64))
        } else {
            (m.vw as f64, m.vh as f64, m.x as f64, m.y as f64, None)
        };
        let cropped = paged && (y0 > 0.5 || next_y.is_some());
        // 크로미움은 `clip`의 자리와 크기를 CSS px가 아니라 브라우저 확대(Cmd +/-, 기본 배율 110% 등)가 곱해진 단위로 읽는다.
        // 그대로 CSS px를 주면 확대한 탭에서 그림이 화면의 왼쪽 위 1/배율만 담고 오른쪽·아래가 잘린다(110%에서 1571 CSS px 중 1425 px).
        // 배율을 곱해 넘기면 그림은 `captured_css`의 구간을 그대로 담고, 크기는 CSS px × `scale` × `devicePixelRatio`가 된다.
        // (`zoom`은 화면 값과 같은 확대 상태에서 읽었다: `shot_metrics`)
        let mut scale = (max_px / (w.max(h) * m.dpr.max(1.0))).min(1.0) * fit;
        let mut quality = 80;
        let mut shot: Vec<u8> = Vec::new();
        // 표면 캡처가 시간 안에 오지 않아 표면이 아닌 뷰에서 찍었는가: 그 방식은 clip과 scale을 따르지 않고 보이는 화면을 그대로 준다
        let mut fallback = false;
        for _ in 0..3 {
            let mut params = json!({
                "format": if png { "png" } else { "jpeg" }, "captureBeyondViewport": paged, "fromSurface": true,
                "clip": shot_clip(zoom, x0, y0, w, h, scale),
            });
            if !png {
                params["quality"] = json!(quality);
            }
            // 띠나 전체 페이지는 clip을 따라야 의미가 있으므로 clip을 무시하는 방식으로 대신 찍지 않는다(찍지 못하면 오류)
            let (r, fb) = self.capture_once(tab, top, params, b(p, "foreground"), paged, activated).await?;
            fallback = fb;
            let data = r.get("data").and_then(Value::as_str).ok_or_else(|| RpcError::failed("no screenshot data"))?;
            shot = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| RpcError::failed(e.to_string()))?;
            // 배율을 따르지 않는 방식이라 줄여 다시 찍어도 같은 크기다
            if shot.len() <= SHOT_MAX_BYTES || fallback {
                break;
            }
            scale *= 0.7;
            quality = (quality - 20).max(30);
        }
        if fallback {
            // 그림에 실제로 담긴 배율을 알린다(요청한 배율이 아니다)
            scale = fallback_scale(&shot, w, m.dpr);
        }
        if shot.len() > SHOT_MAX_BYTES && fallback {
            return Err(RpcError::failed(format!(
                "the screenshot is {} bytes, too large to return. The tab's surface did not answer in time, so the fallback capture was used, and it cannot shrink the image. Use format=jpeg, or bring the tab to the front (foreground=true) and try again",
                shot.len()
            )));
        }
        if shot.len() > SHOT_MAX_BYTES {
            // 보낼 수 없는 그림을 성공으로 돌려주지 않는다(MCP는 큰 그림을 싣지 못해 조용히 빠뜨린다)
            return Err(RpcError::failed(format!(
                "the screenshot is still {} bytes after shrinking it to {:.0}%, too large to return. Use format=jpeg, a smaller max_px, or a thinner band (y and height)",
                shot.len(),
                scale * 100.0
            )));
        }
        // 그림은 디스크에 남기지 않고 응답에만 싣는다(MCP는 그림으로, CLI는 `--out`을 준 때만 파일로)
        let size = image_size(&shot);
        let v = json!({
            "tab": tab, "data": base64::engine::general_purpose::STANDARD.encode(&shot), "bytes": shot.len(), "format": if png { "png" } else { "jpeg" }, "full": paged,
            "page_css_size": [page_w.round() as u64, page_h.round() as u64],
            "captured_css": { "x": x0.round() as u64, "y": y0.round() as u64, "width": w.round() as u64, "height": h.round() as u64 },
            "cropped": cropped, "next_y": next_y, "scale": (scale * 1000.0).round() / 1000.0, "downscaled": scale < 0.999,
            // 그림 픽셀 / CSS px(= scale × devicePixelRatio): 글자를 읽을 수 있는지는 이것으로 본다(0.5 아래면 작은 글자가 뭉개진다)
            "px_per_css": (scale * if m.dpr > 0.0 { m.dpr } else { 1.0 } * 1000.0).round() / 1000.0,
            "tab_visible": m.visible, "brought_to_front": *activated, "fallback_view": fallback,
        });
        Ok((v, zoom, size))
    }

    /// 화면 그림 한 장을 받는다. 다른 탭에 가려진 탭은 화면을 그리지 않아 응답이 늦거나 없을 수 있다: 앞으로 가져오지 않고 다른 방식(표면이 아닌 뷰에서)으로 한 번 더 해 본다.
    /// 그 방식은 clip과 scale을 따르지 않고 보이는 화면을 그대로 주므로, 그림이 요청과 다를 수 있다. 돌려주는 두 번째 값이 true면 그 방식으로 찍은 것이다(부른 쪽이 실제로 담긴 대로 알린다).
    /// `exact`(띠·전체 페이지처럼 clip을 따라야 하는 요청)면 그 방식을 쓰지 않는다.
    /// 그래도 안 되면 `foreground`를 줬을 때만 탭을 앞으로 가져온다(창이 올라오고 앱이 활성화될 수 있다). 아니면 한계를 설명하는 오류로 돌려준다.
    async fn capture_once(&self, tab: &str, top: &str, params: Value, foreground: bool, exact: bool, activated: &mut bool) -> Res<(Value, bool)> {
        let cdp = self.ctl.cdp();
        let go = |p: Value, secs: u64| tokio::time::timeout(Duration::from_secs(secs), call(cdp, top, "Page.captureScreenshot", p));
        // 시험용: 표면 캡처가 시간 안에 오지 않는 탭을 흉내 낸다
        let surface = if forced_surface_timeout() { None } else { go(params.clone(), 10).await.ok() };
        if let Some(r) = surface {
            return Ok((r?, false));
        }
        if !exact {
            let mut alt = params.clone();
            alt["fromSurface"] = json!(false);
            if let Ok(Ok(r)) = go(alt, 6).await {
                return Ok((r, true));
            }
        }
        // 작업공간 탭은 어떤 경우에도 앞으로 가져오지 않는다: 창이 사용자 화면에 나타나서는 안 된다(foreground를 줘도 같다)
        let hidden_workspace = self.state.lock().unwrap().agent_tabs.get(tab).is_some_and(Option::is_some);
        if foreground && !hidden_workspace {
            let _ = self.ctl.activate(tab).await;
            *activated = true;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let r = go(params, 10).await.map_err(|_| RpcError::new(Kind::Timeout, "the screenshot did not come back even after bringing the tab to the front"))??;
            return Ok((r, false));
        }
        Err(RpcError::new(
            Kind::Timeout,
            "the screenshot did not come back. This tab is probably hidden behind another tab of its window, and Chromium draws no frames for a hidden tab. TabRipple does not bring tabs to the front by itself: pass foreground=true to allow that for this screenshot, or use snapshot/read, which work on hidden tabs",
        ))
    }

    // ---- 대화 상자 ----

    /// 자바스크립트 대화 상자(`alert`·`confirm`·`prompt`·`beforeunload`)를 보거나(`list`) 답한다(`accept`·`dismiss`, 글자는 `prompt`에만).
    /// 저절로 답하지 않는다: 에이전트가 이 도구로 답할 때만 답한다. 탭 잠금을 쥐지 않는다(막힌 호출이 잠금을 쥐고 있을 수 있다).
    async fn op_dialog(&self, tab: &str, p: &Value) -> Res<Value> {
        let action = s(p, "action").unwrap_or("list");
        if !matches!(action, "list" | "accept" | "dismiss") {
            return Err(RpcError::invalid("action must be list, accept or dismiss"));
        }
        let known = self.dialog_of(tab);
        if action == "list" {
            let dialogs: Vec<Value> = known.iter().map(|d| d.to_json()).collect();
            return Ok(json!({ "tab": tab, "pending": known.is_some(), "dialogs": dialogs }));
        }
        let accept = action == "accept";
        let text = p.get("text").and_then(Value::as_str);
        if text.is_some() && !accept {
            return Err(RpcError::invalid("text answers a prompt and goes with action=accept"));
        }
        if let (Some(_), Some(d)) = (text, &known) {
            if d.kind != "prompt" {
                return Err(RpcError::invalid(format!("text answers a prompt dialog; this one is a {} dialog", d.kind)));
            }
        }
        // 글자를 페이지에 넣는 일이라 입력과 같이 유출 잠금을 본다
        if text.is_some_and(|t| !t.is_empty()) {
            let url = known.as_ref().map(|d| d.url.clone()).filter(|u| !u.is_empty()).or_else(|| self.view(tab).map(|v| v.url)).unwrap_or_default();
            self.check_egress(crate::privacy::Act::Input, &url).await?;
        }
        // 장부에 없어도(앱이 이벤트를 놓쳤다) 최상위 문서에 시도해 본다: 없으면 크로미움이 없다고 답한다
        let session = match &known {
            Some(d) => d.session.clone(),
            None => self.ctl.session_of(tab)?,
        };
        let mut params = json!({ "accept": accept });
        if let Some(t) = text {
            params["promptText"] = json!(t);
        } else if let Some(d) = known.as_ref().filter(|d| accept && d.kind == "prompt") {
            // 글자 없이 받아들이면 사람이 확인을 누른 것처럼 칸에 들어 있던 기본 글자로 답한다(CDP는 글자를 안 주면 빈 글자로 답한다)
            params["promptText"] = json!(d.default_prompt);
        }
        let answer = params.get("promptText").and_then(Value::as_str).map(String::from);
        let done = tokio::time::timeout(Duration::from_secs(5), call(self.ctl.cdp(), &session, "Page.handleJavaScriptDialog", params)).await;
        match done {
            Ok(Ok(_)) => {}
            Ok(Err(e)) if known.is_none() => {
                return Err(RpcError::failed(format!("there is no JavaScript dialog open on this tab ({})", e.message)));
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(RpcError::new(Kind::Timeout, "the browser did not answer the dialog in time")),
        }
        // 답한 대화 상자만 지운다: 답하는 사이 같은 탭에 새 대화 상자가 떴으면 그것은 남겨 에이전트가 볼 수 있게 한다
        if let Some(d) = &known {
            test_pause_before_forgetting_a_dialog().await;
            self.state.lock().unwrap().forget_dialog(tab, d.seq);
        }
        let mut v = json!({ "tab": tab, "handled": action, "type": known.as_ref().map(|d| d.kind.clone()), "message": known.as_ref().map(|d| d.message.clone()) });
        // 페이지가 받은 답: 준 글자, 없으면 prompt의 기본 글자
        if let Some(a) = answer {
            v["answer"] = json!(a);
        }
        Ok(v)
    }

    // ---- 파일 올리기 ----

    /// 올릴 파일들을 확인한다: 절대 경로, 있는 일반 파일(폴더·특수 파일 아님), 탭리플 데이터 폴더 밖. 문제를 한꺼번에 알린다.
    fn pick_files(&self, p: &Value) -> Res<Vec<(String, String, u64)>> {
        let raw: Vec<String> = match p.get("paths") {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            Some(Value::String(one)) => vec![one.clone()],
            _ => Vec::new(),
        };
        if raw.is_empty() {
            return Err(RpcError::invalid("paths is required: one or more absolute paths of local files"));
        }
        if raw.len() > MAX_UPLOAD_FILES {
            return Err(RpcError::invalid(format!("at most {MAX_UPLOAD_FILES} files per upload, got {}", raw.len())));
        }
        // 브라우저 프로필(쿠키·로그인)과 에이전트 설정이 든 데이터 폴더는 올릴 수 없다
        let data_root = self.dir.parent().and_then(|d| d.canonicalize().ok());
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for path in &raw {
            if !path.starts_with('/') {
                problems.push(format!("{path:?} is not an absolute path"));
                continue;
            }
            let meta = match std::fs::metadata(path) {
                Ok(m) => m,
                Err(e) => {
                    problems.push(format!("{path:?} cannot be read ({})", e.kind().to_string().to_lowercase()));
                    continue;
                }
            };
            if meta.is_dir() {
                problems.push(format!("{path:?} is a folder; give the files themselves"));
                continue;
            }
            if !meta.is_file() {
                problems.push(format!("{path:?} is not a regular file"));
                continue;
            }
            let canon = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
            if data_root.as_ref().is_some_and(|root| canon.starts_with(root)) {
                problems.push(format!("{path:?} is inside TabRipple's data folder (browser profile and settings), which cannot be uploaded"));
                continue;
            }
            let name = canon.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            out.push((canon.to_string_lossy().to_string(), name, meta.len()));
        }
        if !problems.is_empty() {
            return Err(RpcError::invalid(format!("nothing was uploaded: {}", problems.join("; "))).with_log("upload paths were refused"));
        }
        Ok(out)
    }

    /// 파일 선택칸(`<input type=file>`)에 파일을 붙이거나, 누르면 파일 선택 창을 여는 요소(맞춤 올리기 단추, `<label>`)를 눌러 선택 창이 열릴 때 파일을 붙인다.
    /// 선택 창은 가로채서 화면에 뜨지 않는다. 페이지가 보는 파일 목록을 다시 읽어 실제로 붙었는지 확인해 알린다.
    async fn op_upload(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        let files = self.pick_files(p)?;
        let t = self.resolve(tab, top, p).await?;
        let cdp = self.ctl.cdp();
        let obj = object_of(cdp, &t.session, t.backend).await?;
        let probe = call_fn(cdp, &t.session, &obj, FILE_PROBE, &[]).await?;
        let is_input = probe.get("file").and_then(Value::as_bool) == Some(true);
        if is_input && probe.get("disabled").and_then(Value::as_bool) == Some(true) {
            return Err(RpcError::failed("this file input is disabled"));
        }
        if is_input && files.len() > 1 && probe.get("multiple").and_then(Value::as_bool) != Some(true) {
            return Err(RpcError::invalid(format!("this file input accepts one file, but {} were given", files.len())));
        }
        // 파일을 올리는 것은 데이터를 페이지로 보내는 일이다: 양식 전송과 같이 유출 잠금을 본다.
        // 파일을 받는 것은 최상위 문서가 아니라 그 선택칸이 든 프레임이므로, 그 프레임과 위의 모든 프레임을 본다
        self.check_upload_frames(tab, top, t.frame.as_deref()).await?;
        // 숨은 파일 선택칸은 넓이가 없어 자리가 없다(말풍선만 보인다)
        let point = self.element_point(tab, top, &t).await;
        self.note_activity(tab, ActivityKind::Upload, p, point);
        let paths: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
        let (via, session, backend) = if is_input {
            ("input", t.session.clone(), t.backend)
        } else {
            // 선택 창을 가로채고 요소를 눌러 선택 창이 열리기를 기다린다
            let (session, backend, multiple, frame) = self.open_file_chooser(tab, top, &t, p).await?;
            // 선택 창이 속한 프레임은 누른 요소의 프레임과 다를 수 있다(같은 출처 프레임의 선택칸을 스크립트가 여는 경우): 파일을 붙이기 전에 그 프레임을 본다
            self.check_upload_frames(tab, top, frame.as_deref()).await?;
            if !multiple && files.len() > 1 {
                return Err(RpcError::invalid(format!("the page's file chooser accepts one file, but {} were given", files.len())));
            }
            ("chooser", session, backend)
        };
        call(cdp, &session, "DOM.setFileInputFiles", json!({ "files": paths, "backendNodeId": backend })).await?;
        // 페이지가 실제로 받은 목록을 읽는다
        let seen = match object_of(cdp, &session, backend).await {
            Ok(o) => call_fn(cdp, &session, &o, FILE_READ, &[]).await.unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };
        let attached = seen.as_array().map(Vec::len);
        let accept = probe.get("accept").and_then(Value::as_str).unwrap_or("").to_string();
        let mut v = self.state_json(tab, top).await;
        v["tab"] = json!(tab);
        v["via"] = json!(via);
        v["uploaded"] = json!(files.iter().map(|f| json!({ "path": f.0, "name": f.1, "bytes": f.2 })).collect::<Vec<_>>());
        v["page_sees"] = seen;
        v["attached"] = json!(attached.is_some_and(|k| k == files.len()));
        if !accept.is_empty() {
            v["accept"] = json!(accept);
        }
        Ok(v)
    }

    /// 파일을 받는 프레임(`frame`, 없으면 최상위 문서)과 그 위의 모든 프레임이 유출 잠금과 확인을 통과해야 한다.
    /// 잠겨 있지 않으면 CDP를 부르지 않는다. 잠겨 있는데 프레임이나 조상을 알아내지 못하면 막는다(어느 사이트가 파일을 받는지 모른다).
    async fn check_upload_frames(&self, tab: &str, top: &str, frame: Option<&str>) -> Res<()> {
        use crate::privacy::Act;
        self.check_egress(Act::Form, &self.page_url(tab, top).await).await?;
        if !self.egress_locked() {
            return Ok(());
        }
        let cdp = self.ctl.cdp();
        let mut sessions = vec![top.to_string()];
        sessions.extend(self.ctl.child_frames(tab).into_iter().map(|(s, _)| s));
        let mut nodes = Vec::new();
        for s in &sessions {
            if let Ok(mut n) = cdpx::frame_nodes(cdp, s).await {
                // 품은 iframe의 sandbox 속성: 보안 출처에 더하는 두 번째 신호
                cdpx::mark_sandboxed(cdp, &sessions, s, &mut n).await;
                nodes.extend(n);
            }
        }
        // 프레임을 알리지 않았으면 최상위 문서가 받는다: 그 문서도 주소가 아니라 실제 출처로 본다(눌러서 연 blob: 문서 등)
        let frame = match frame {
            Some(f) => f.to_string(),
            None => match cdpx::frame_nodes(cdp, top).await.ok().and_then(|n| n.into_iter().next()) {
                Some(root) => root.id,
                None => return Err(Self::unresolved_upload_frame()),
            },
        };
        let Some(sites) = cdpx::chain_to_root(&nodes, &frame) else {
            return Err(Self::unresolved_upload_frame());
        };
        let mut seen = std::collections::HashSet::new();
        for site in sites {
            match site {
                // 같은 주소를 두 번 묻지 않는다
                cdpx::FrameSite::Web(urls) => {
                    for u in urls.into_iter().filter(|u| seen.insert(u.clone())) {
                        self.check_egress(Act::Form, &u).await?;
                    }
                }
                // 이어받는 빈 문서는 부모의 검사로 갈음한다(부모는 사슬에 든다)
                cdpx::FrameSite::Inherits => {}
                // 출처가 불투명하면 어느 사이트로 파일이 갈지 말할 수 없다: 허용 사이트의 페이지가 품은 것이라도 막는다
                cdpx::FrameSite::Opaque(why) => {
                    return Err(RpcError::denied(format!(
                        "egress lock: the frame that receives the file is {why}, so the site that would get the file cannot be told and nothing was uploaded. \
                         Do not try to work around this; tell the user what you wanted to do"
                    ))
                    .with_log("egress lock refused an upload to a frame of an opaque origin"));
                }
            }
        }
        Ok(())
    }

    fn unresolved_upload_frame() -> RpcError {
        RpcError::denied("egress lock: could not tell which page frame receives the file, so nothing was uploaded. Do not try to work around this; tell the user what you wanted to do")
            .with_log("egress lock refused an upload whose frame could not be resolved")
    }

    /// 요소를 눌러 파일 선택 창이 열리게 하고, 그 창의 파일 입력(세션, 백엔드 id, 여러 개 허용 여부, 그 입력이 든 프레임)을 돌려준다.
    /// 선택 창 가로채기(`Page.setInterceptFileChooserDialog`)는 이 호출 동안만 켠다: 정상이든 오류든, 대화 상자가 떠서 호출이 버려진 때든 반드시 끈다(`ChooserIntercept`).
    async fn open_file_chooser(&self, tab: &str, top: &str, t: &Target, p: &Value) -> Res<(String, i64, bool, Option<String>)> {
        let cdp = self.ctl.cdp();
        // 요소 세션(다른 프로세스 iframe일 수 있다)에서 가로챈다. 켜는 호출을 보내기 전에 표를 쥐어, 그 호출이 도중에 버려져도 끈다
        let intercept = ChooserIntercept { cdp: cdp.clone(), session: t.session.clone(), on: true };
        call(cdp, &t.session, "Page.setInterceptFileChooserDialog", json!({ "enabled": true })).await?;
        let mut rx = cdp.subscribe();
        let clicked = async {
            let (x, y, _) = self.aim(tab, top, t, b(p, "force")).await?;
            self.mouse(top, x, y, 1).await
        };
        let result = async {
            clicked.await?;
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let left = end.saturating_duration_since(Instant::now());
                match tokio::time::timeout(left, rx.recv()).await {
                    Ok(Ok(ev)) if ev.method == "Page.fileChooserOpened" && ev.session.as_deref() == Some(t.session.as_str()) => {
                        let backend = ev.params.get("backendNodeId").and_then(Value::as_i64);
                        let multiple = ev.params.get("mode").and_then(Value::as_str) == Some("selectMultiple");
                        let frame = ev.params.get("frameId").and_then(Value::as_str).map(String::from).or_else(|| t.frame.clone());
                        return match backend {
                            Some(b) => Ok((t.session.clone(), b, multiple, frame)),
                            None => Err(RpcError::failed("the browser did not say which file input the chooser belongs to")),
                        };
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                    _ => return Err(RpcError::failed("clicking that element did not open a file chooser. Use the ref of the <input type=file> itself, or of the button/label that opens the chooser")),
                }
            }
        }
        .await;
        intercept.end().await;
        result
    }

    /// 탭의 지금 최상위 문서 주소(페이지에서 직접, 못 읽으면 탭 표 값).
    async fn page_url(&self, tab: &str, top: &str) -> String {
        self.state_json(tab, top).await.get("url").and_then(Value::as_str).unwrap_or("").to_string()
    }

    async fn op_eval(&self, tab: &str, top: &str, p: &Value) -> Res<Value> {
        if !self.settings().allow_eval {
            return Err(RpcError::denied("eval is turned off. It runs arbitrary JavaScript in the page; the user turned off allow_eval in the TabRipple settings page, and only the user can turn it back on"));
        }
        let max = n(p, "max_chars").map(|v| v as usize).unwrap_or(EVAL_DEFAULT_CHARS).clamp(1, 1_000_000);
        let offset = n(p, "offset").unwrap_or(0) as usize;
        let (full, source_truncated, native) = match s(p, "expression") {
            Some(_) if offset > 0 => return Err(RpcError::invalid("offset continues the previous result of this tab; leave expression out when you pass offset (the expression is not run again)")),
            Some(expr) => {
                self.check_egress(crate::privacy::Act::Script, &self.page_url(tab, top).await).await?;
                // The app's compact deadline can drop this CDP wait. The expression may already
                // have run; waiting for an arbitrary page promise cannot make it reversible.
                let r = call(self.ctl.cdp(), top, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true, "userGesture": true })).await?;
                if let Some(ex) = r.get("exceptionDetails") {
                    let t = ex.pointer("/exception/description").or_else(|| ex.get("text")).and_then(Value::as_str).unwrap_or("script error");
                    // 페이지가 던진 오류 글에는 식에 든 값이 되비칠 수 있다: 기록에는 남기지 않는다
                    return Err(RpcError::failed(t.lines().next().unwrap_or(t).to_string()).with_log("the expression threw an error"));
                }
                let value = r.pointer("/result/value").cloned().unwrap_or(Value::Null);
                let text = value.to_string();
                // 결과 전체는 이어 읽을 것이 있을 때만 쥔다(아래). 너무 크면 앞부분만, 그렇다고 알린다
                let (kept, cut) = truncate_chars(&text, EVAL_KEEP_CHARS);
                (kept, cut, Some(value).filter(|_| !cut))
            }
            None => {
                let st = self.state.lock().unwrap();
                let c = st.eval_cache.get(tab).ok_or_else(|| RpcError::invalid("expression is required (there is no earlier eval result on this tab to continue)"))?;
                (c.text.clone(), c.source_truncated, None)
            }
        };
        let total = full.chars().count();
        let (window, end) = char_window(&full, offset, max);
        let cut = offset > 0 || end < total;
        let more = end < total;
        // 새로 돌린 식의 결과: 한 번에 다 담겼으면 이어 읽을 것이 없으니 쥐지 않는다(앞선 결과도 버린다). 탭마다 최대 8M 글자를 쥐므로
        // 끝내지 않는 에이전트가 탭마다 남기면 그만큼 쌓인다
        if s(p, "expression").is_some() {
            let mut st = self.state.lock().unwrap();
            if more {
                st.eval_cache.insert(tab.to_string(), EvalCache { text: full.clone(), source_truncated });
            } else {
                st.eval_cache.remove(tab);
            }
        }
        // 한 번에 다 담기면 값 그대로, 잘렸으면 JSON 글의 한 토막으로 돌려주고 이어 읽을 자리를 알린다
        let value = match native {
            Some(v) if !cut => v,
            _ => Value::String(window),
        };
        Ok(json!({
            "tab": tab, "value": value, "truncated": more, "partial": cut, "total_chars": total, "offset": offset, "next_offset": more.then_some(end), "source_truncated": source_truncated,
        }))
    }
}

/// 시험용 스위치: 켜면 표면 캡처가 시간 안에 오지 않은 것처럼 다룬다(숨은 탭에서 일어나는 일을 시간을 기다리지 않고 재현한다).
#[cfg(feature = "test-switches")]
static FORCE_SURFACE_TIMEOUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "test-switches")]
#[doc(hidden)]
pub fn test_force_surface_timeout(on: bool) {
    FORCE_SURFACE_TIMEOUT.store(on, std::sync::atomic::Ordering::SeqCst);
}

fn forced_surface_timeout() -> bool {
    #[cfg(feature = "test-switches")]
    return FORCE_SURFACE_TIMEOUT.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// PNG나 JPEG 그림의 픽셀 크기(가로, 세로). 머리를 읽을 수 없으면 None.
fn image_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() >= 24 && b.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some((u32::from_be_bytes(b[16..20].try_into().ok()?), u32::from_be_bytes(b[20..24].try_into().ok()?)));
    }
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    // JPEG: 표지를 따라가 SOF 표지(크기가 든 곳)를 찾는다
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = b[i + 1];
        if marker == 0xFF || marker == 0x00 || (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            i += if marker == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let s = b.get(i + 5..i + 9)?;
            return Some((u16::from_be_bytes([s[2], s[3]]) as u32, u16::from_be_bytes([s[0], s[1]]) as u32));
        }
        i += 2 + len;
    }
    None
}

/// `Page.captureScreenshot`의 `clip`: CSS px 구간(`x`·`y`·`w`·`h`)에 탭의 브라우저 확대 배율(`zoom`, `freeze::page_zoom`)을 곱한다.
/// 크로미움이 clip을 확대된 단위로 읽기 때문이다(`freeze::tile_params`와 같은 까닭). `scale`은 확대와 따로 곱해지므로 그대로 둔다.
fn shot_clip(zoom: f64, x: f64, y: f64, w: f64, h: f64, scale: f64) -> Value {
    json!({ "x": x * zoom, "y": y * zoom, "width": w * zoom, "height": h * zoom, "scale": scale })
}

/// 두 번 읽은 확대 배율이 같은가(부동소수 오차는 같은 것으로 본다).
fn same_zoom(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

/// 표면이 아닌 뷰에서 찍은 그림(가로 `css_w` CSS px의 영역)에 실제로 담긴 배율: 그림의 픽셀 너비를 영역 너비×화면 배율로 나눈다.
/// 요청한 배율을 따르지 않으므로 1을 넘을 수도 있다(그 뷰는 화면의 실제 해상도로 그린다: 시험에서 화면 배율 1인 탭의 그림이 2배 크기로 왔다).
/// 그림 크기를 읽을 수 없으면 1로 본다.
fn fallback_scale(shot: &[u8], css_w: f64, dpr: f64) -> f64 {
    match image_size(shot) {
        Some((px_w, _)) if css_w > 0.0 => px_w as f64 / (css_w * dpr.max(1.0)),
        _ => 1.0,
    }
}

/// 글자 단위로 `offset`부터 `max`개를 자른다. 두 번째 값은 끝 위치(다음 `offset`)다.
fn char_window(t: &str, offset: usize, max: usize) -> (String, usize) {
    let w: String = t.chars().skip(offset).take(max).collect();
    let end = offset + w.chars().count();
    (w, end)
}

/// 화면 그림 한 장의 높이 한도(CSS px).
const MAX_SHOT_CSS_H: f64 = 16_000.0;
/// 응답에 실을 수 있는 그림의 크기 한도(바이트). 이보다 크면 줄여 다시 찍는다.
const SHOT_MAX_BYTES: usize = 2_500_000;
/// 확대가 바뀌는 동안 화면 값을 다시 읽거나 다시 찍는 횟수 상한.
const SHOT_ATTEMPTS: u32 = 3;
/// `type`이 응답에 되돌려 주는 칸 값의 글자 수(더 길면 `value_truncated`와 `value_chars`로 알린다).
const VALUE_ECHO_CHARS: usize = 200;
/// `read`가 한 번에 돌려주는 링크 수의 기본값과 상한.
const DEFAULT_LINKS: usize = 150;
const MAX_LINKS_PER_CALL: usize = 2000;
/// `eval` 결과를 한 번에 돌려주는 글자 수의 기본값, 그리고 이어 읽으려고 쥐고 있는 글자 수의 상한.
const EVAL_DEFAULT_CHARS: usize = 20_000;
const EVAL_KEEP_CHARS: usize = 8_000_000;

/// 시험용 스위치: 대화 상자에 답한 뒤 장부에서 지우기까지 이만큼(ms) 기다린다(그 사이 페이지가 다음 대화 상자를 띄우는 틈을 넓혀 재현한다).
#[cfg(feature = "test-switches")]
static DIALOG_FORGET_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "test-switches")]
#[doc(hidden)]
pub fn test_delay_forgetting_dialogs(ms: u64) {
    DIALOG_FORGET_DELAY_MS.store(ms, std::sync::atomic::Ordering::SeqCst);
}

async fn test_pause_before_forgetting_a_dialog() {
    #[cfg(feature = "test-switches")]
    {
        let ms = DIALOG_FORGET_DELAY_MS.load(std::sync::atomic::Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}

/// `DOM.getContentQuads` 응답에서 넓이가 있는 첫 사각형.
fn first_quad(r: &Value) -> Option<Vec<f64>> {
    r.get("quads")?.as_array()?.iter().filter_map(|q| q.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<f64>>())).find(|q| cdpx::quad_area(q) >= 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 에이전트 동작 장부(`Controller::agent_acting`)에는 페이지에 입력·활성화·이벤트를 남기는 도구만 적는다. 읽기·기다리기·이동은 적지 않는다.
    #[test]
    fn only_input_making_tools_enter_the_agent_ledger() {
        for m in ["page.click", "page.type", "page.press", "page.select", "page.scroll", "page.eval", "page.upload"] {
            assert!(makes_input(m), "{m}");
        }
        for m in ["page.snapshot", "page.read", "page.screenshot", "page.wait", "page.goto", "page.back", "page.dialog"] {
            assert!(!makes_input(m), "{m}");
        }
    }

    /// iframe 글의 정책은 그 프레임과 위 프레임들의 주소·출처를 모두 본다: 빈 문서(srcdoc)는 만든 쪽의 주소로, 출처가 불투명한 프레임도 문서를 내준 주소로,
    /// blob:은 안쪽 출처로 걸린다. 조상을 모르는 프레임은 사슬이 없다.
    #[test]
    fn frame_policy_looks_at_every_frame_up_to_the_top() {
        let node = |id: &str, parent: Option<&str>, url: &str, origin: &str| cdpx::FrameNode { id: id.into(), parent: parent.map(String::from), url: url.into(), origin: origin.into(), sandbox: None, loader: String::new() };
        let nodes = vec![
            node("top", None, "https://news.example/", "https://news.example"),
            node("mail", Some("top"), "https://mail.example/inbox", "https://mail.example"),
            node("doc", Some("mail"), "about:srcdoc", "https://mail.example"),
            node("sand", Some("top"), "https://bank.example/statement", "null"),
            node("blob", Some("top"), "blob:https://cdn.example/1234", ""),
            node("orphan", Some("gone"), "https://x.example/", "https://x.example"),
        ];
        let urls = |id: &str| frame_policy_urls(&frame_chain(&nodes, id).unwrap());
        assert_eq!(urls("doc"), vec!["https://mail.example/", "https://mail.example/inbox", "https://news.example/"]);
        assert!(urls("sand").contains(&"https://bank.example/statement".to_string()), "{:?}", urls("sand"));
        assert!(urls("blob").contains(&"https://cdn.example/".to_string()), "{:?}", urls("blob"));
        assert!(frame_chain(&nodes, "orphan").is_none());
        assert!(urls("doc").iter().any(|u| crate::logins::is_login_site(u, &["mail.example".to_string()])));
    }

    /// 읽은 뒤의 확인은 프레임 하나가 아니라 최상위까지의 사슬 모두를 본다: 조상 하나의 로더나 주소가 바뀌었거나, 한 세션의 지금 트리를 모르면 버린다.
    #[test]
    fn the_post_read_check_covers_every_ancestor() {
        let node = |id: &str, parent: Option<&str>, url: &str, loader: &str| cdpx::FrameNode { id: id.into(), parent: parent.map(String::from), url: url.into(), origin: String::new(), sandbox: None, loader: loader.into() };
        let approved = vec![node("top", None, "https://a.example/", "L1"), node("mid", Some("top"), "https://b.example/x", "L2"), node("leaf", Some("mid"), "about:srcdoc", "L3")];
        let mut map = FrameMap { nodes: approved.clone(), ..FrameMap::default() };
        map.home.insert("top".into(), "S0".into());
        map.home.insert("mid".into(), "S1".into());
        map.home.insert("leaf".into(), "S1".into());
        let now = |mid_loader: &str, mid_url: &str| {
            let mut m = std::collections::HashMap::new();
            m.insert("S0".to_string(), vec![approved[0].clone()]);
            m.insert("S1".to_string(), vec![node("mid", Some("top"), mid_url, mid_loader), approved[2].clone()]);
            m
        };
        assert!(chain_unchanged(&map, "leaf", &now("L2", "https://b.example/x")));
        assert!(!chain_unchanged(&map, "leaf", &now("L9", "https://b.example/x")), "the parent got a new document");
        assert!(!chain_unchanged(&map, "leaf", &now("L2", "https://b.example/secret")), "the parent moved within its document");
        let mut gone = now("L2", "https://b.example/x");
        gone.remove("S0");
        assert!(!chain_unchanged(&map, "leaf", &gone), "the top session's tree is unknown");
    }

    #[test]
    fn quads_pick_the_first_one_with_area() {
        let r = json!({ "quads": [[0, 0, 0, 0, 0, 0, 0, 0], [1, 1, 11, 1, 11, 11, 1, 11]] });
        assert_eq!(first_quad(&r).unwrap()[2], 11.0);
        assert!(first_quad(&json!({ "quads": [] })).is_none());
    }

    #[test]
    fn probes_embed_their_argument_as_json() {
        let t = text_probe("a\"b'c");
        assert!(t.contains(r#""a\"b'c""#));
        assert!(selector_probe("#x", true).contains("getClientRects"));
    }

    /// 그림 머리에서 크기를 읽는다: PNG, JPEG(앞에 다른 표지가 있어도), 읽을 수 없는 것은 None. 배율은 영역 너비×화면 배율에 대한 픽셀 너비의 비다.
    #[test]
    fn image_sizes_are_read_from_the_headers_and_give_the_scale_actually_drawn() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&800u32.to_be_bytes());
        png.extend_from_slice(&600u32.to_be_bytes());
        assert_eq!(image_size(&png), Some((800, 600)));
        // JPEG: SOI, APP0(16바이트), SOF0(높이 600, 너비 800)
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
        jpg.extend_from_slice(&[0; 14]);
        jpg.extend_from_slice(&[0xFF, 0xC0, 0, 17, 8, 0x02, 0x58, 0x03, 0x20, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        assert_eq!(image_size(&jpg), Some((800, 600)));
        assert_eq!(image_size(b"not an image"), None);
        assert_eq!(image_size(&jpg[..10]), None);
        // 너비 800 픽셀 그림: 1000 CSS px 영역(화면 배율 1)이면 80%, 400 CSS px 영역을 화면 배율 2로 찍었으면 100%, 400 CSS px 영역을 배율 1로 찍었으면 2배다
        assert!((fallback_scale(&png, 1000.0, 1.0) - 0.8).abs() < 1e-9);
        assert_eq!(fallback_scale(&png, 400.0, 2.0), 1.0);
        assert_eq!(fallback_scale(&png, 400.0, 1.0), 2.0);
        assert_eq!(fallback_scale(b"x", 400.0, 2.0), 1.0, "an unreadable image is taken as not scaled");
    }

    #[test]
    fn truncation_is_by_characters() {
        assert_eq!(truncate_chars("가나다라", 2), ("가나".to_string(), true));
        assert_eq!(truncate_chars("ab", 5), ("ab".to_string(), false));
    }

    /// 화면 크기·devicePixelRatio를 읽은 뒤 clip에 쓸 확대 배율을 읽기 전에 사용자가 확대를 바꿨다(100% → 150%).
    /// 예전에는 옛 배율의 화면 크기·dpr과 새 배율을 섞어 그림이 max_px를 넘었고(1000 → 1500 px) `captured_css`가 실제로 담긴 구간과 달랐다.
    /// 가짜 브라우저는 clip을 크로미움처럼 읽는다: 그림 픽셀 = clip(확대된 단위) × scale × 기기 배율, 담기는 CSS 구간 = clip ÷ 지금 확대 배율.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_zoom_change_between_reads_does_not_mix_the_old_and_new_zoom() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use tabripple_core::fakebrowser::{FakeBrowser, Reply};
        use tabripple_core::page_server::{FETCH_BASE, FetchServer};
        use tabripple_core::settings::Settings;
        use tabripple_core::{Controller, util};
        const DSF: f64 = 2.0;
        const VW: f64 = 1000.0;
        const VH: f64 = 800.0;
        let (fb, link) = FakeBrowser::new();
        fb.add_page("T1", "https://site.test/a", "A");
        let data = std::env::temp_dir().join(format!("trag-zoomrace-{}-{}", std::process::id(), util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, grace_ms: 3_600_000, keep_next_copies: 0, prewarm_after_ms: 0, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let zoom = Arc::new(Mutex::new(1.0f64));
        let armed = Arc::new(AtomicBool::new(false));
        let (z, arm) = (zoom.clone(), armed.clone());
        fb.set_hook(move |r| {
            let now = *z.lock().unwrap();
            match r.method.as_str() {
                "Runtime.evaluate" if r.params["expression"] == tabripple_core::js::METRICS => {
                    let v = json!({ "href": "https://site.test/a", "x": 0, "y": 0, "vw": (VW / now).round() as i64, "vh": (VH / now).round() as i64, "dpr": DSF * now, "vis": "visible", "ready": "complete" });
                    // 화면 값을 읽은 바로 뒤에 확대가 바뀐다(한 번만)
                    if arm.swap(false, Ordering::SeqCst) {
                        *z.lock().unwrap() = 1.5;
                    }
                    Some(Reply::Ok(json!({ "result": { "type": "object", "value": v } })))
                }
                "Page.getLayoutMetrics" => {
                    let vp = json!({ "pageX": 0, "pageY": 0, "clientWidth": VW / now, "clientHeight": VH / now, "zoom": now, "scale": 1 });
                    Some(Reply::Ok(json!({ "cssContentSize": { "x": 0, "y": 0, "width": VW / now, "height": VH / now }, "cssVisualViewport": vp, "cssLayoutViewport": vp })))
                }
                "Page.captureScreenshot" => {
                    let c = &r.params["clip"];
                    let f = |k: &str| c[k].as_f64().unwrap_or(0.0);
                    let px = |v: f64| (v * f("scale") * DSF).round() as u32;
                    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
                    png.extend_from_slice(&px(f("width")).to_be_bytes());
                    png.extend_from_slice(&px(f("height")).to_be_bytes());
                    Some(Reply::Ok(json!({ "data": base64::engine::general_purpose::STANDARD.encode(&png) })))
                }
                _ => None,
            }
        });
        let attached = async {
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end && !ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        attached.await;
        let agent = crate::agent::Agent::new(ctl.clone(), &data);
        {
            let mut st = agent.state.lock().unwrap();
            agent.own(&mut st, "T1", Some("research".into()));
            st.workspaces.insert("research".into(), crate::agent::Workspace { window: 1, instance: "ws-zoom".into() });
        }
        armed.store(true, Ordering::SeqCst);
        let v = agent.call("page.screenshot", json!({ "tab": "T1", "format": "png", "max_px": 1000 })).await.unwrap_or_else(|e| panic!("{}", e.message));
        let shot = base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap()).unwrap();
        let (iw, ih) = image_size(&shot).unwrap();
        assert!(!armed.load(Ordering::SeqCst), "the zoom changed during the call");
        assert!(iw.max(ih) <= 1000, "the image is {iw}x{ih} px, over max_px 1000: {v}");
        // 응답이 말한 구간은 지금(150%) 화면의 CSS 크기이고, 그림 크기는 그 구간 × px_per_css다
        let (w, h) = (v["captured_css"]["width"].as_f64().unwrap(), v["captured_css"]["height"].as_f64().unwrap());
        assert!((w - VW / 1.5).abs() <= 1.0 && (h - VH / 1.5).abs() <= 1.0, "captured_css {w}x{h} is not the 150% viewport: {v}");
        let ppc = v["px_per_css"].as_f64().unwrap();
        assert!((iw as f64 - w * ppc).abs() <= 2.0 && (ih as f64 - h * ppc).abs() <= 2.0, "image {iw}x{ih} vs {w}x{h} CSS px at {ppc} px/CSS px: {v}");
        drop(fb);
    }
}
