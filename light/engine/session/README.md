# tabripple-read-session

TabRipple Light 자체 엔진 3·4단계: 문서 모델(`tabripple-read-model`)을 deno_core 위의 JS 객체로 보여 주는 세션, 작업 스케줄러, 그리고 문서·스크립트·fetch를 `FetchPort` 하나로 가져오는 읽기 흐름(`read`).
License: Apache-2.0 (see `../../LICENSE-APACHE`).
헬퍼 `tabripple-light`의 읽기 엔진이다(6단계, 2026-11-20 전환). 헬퍼의 `src/engine.rs`가 `read`를 부르고 가져오기 통로는 `src/port.rs`다.

## 구성

| 경로 | 내용 |
|---|---|
| `src/ops.rs` | JS에 여는 좁은 동기 op. 노드는 숫자 핸들(`NodeKey::pack`)이고 op가 매번 세대·종류를 검증한다. |
| `src/sched.rs` | task 큐와 타이머(최소 힙, 취소 id, 중첩 5 초과 시 4ms 하한, 가상 시계). |
| `src/session.rs` | `Session`: V8 realm, 감시 스레드, 한도, 이벤트 루프(`run_loop`), 안전 지점 회수(`collect`), 시험용 `eval`. |
| `src/html.rs` | innerHTML·outerHTML 직렬화(반복문), 이름 검사. |
| `js/00_idl.js` | WebIDL 변환, DOMException, 인터페이스 정의 도우미. |
| `js/01_events.js` | EventTarget(리스너는 대상 안의 저장소), Event 계열, AbortController. |
| `js/02_collections.js` | 라이브·정적 NodeList, HTMLCollection, NamedNodeMap, DOMTokenList(epoch로 무효화, 핸들만 쥐는 배열). |
| `js/03_registry.js` | wrapper 정체성·수명(그룹), 구조 변경 연산과 MutationObserver 기록. |
| `js/04_nodes.js`, `js/05_html.js` | Node 계층, HTML 요소 인터페이스와 속성 반영. |
| `js/06_observers.js` | MutationObserver. |
| `js/07_storage.js`, `js/08_navigation.js` | Web Storage, URL·URLSearchParams·Location·History. |
| `js/09_globals.js` | Window, 타이머·microtask, console, 인코딩, 난수, 전역 노출. 진입점. |
| `js/10_requests.js`, `js/11_xhr.js` | Headers·Request·Response(본문은 text·json·arrayBuffer·bytes), `fetch`, XMLHttpRequest(비동기만). |
| `js/12_scripts.js` | 스크립트 실행(`evalContext`), `currentScript`, load·error 이벤트, 동적 삽입 스크립트 준비. |
| `js/13_style.js`~`js/17_blob.js` | 인라인 스타일·뷰포트 모형, custom elements(Shadow DOM 없이), 폼 제어·제출, 기타 API, Blob·FormData. |
| `src/net.rs` | `FetchPort`와 그 위의 한도(동시 요청·대기열·요청 수·누적 바이트), 취소 표지. 소켓은 없다. |
| `src/fetchcore.rs` | fetch 알고리즘: 리다이렉트(20), CORS(preflight·credentials·tainting), 민감 헤더 제거, 쿠키 실을지 판단. |
| `src/script.rs`, `src/modules.rs` | 스크립트 준비(blocking·defer·async·in-order·module), 모듈 그래프 가져오기·로더. |
| `src/load.rs` | 파서에 통합된 구동 루프: 파서 정지·재개, 준비 큐, readyState·DOMContentLoaded·load, meta refresh, 가상 시계와 실제 I/O. |
| `src/read.rs` | `read`: 문서 요청 → 파싱·스크립트 → 이벤트 → 상한이 있는 settle → 추출. 이동은 새 문서·새 세션(저장소·쿠키 항아리만 이어짐), 최대 10번. |

JS는 ASCII 밖 글자(한국어 주석)를 `\uXXXX`로 바꿔 deno_core에 넘긴다(확장 코드는 7비트 ASCII여야 한다).

## 소유 관계(설계 3.2의 정정판, `js/03_registry.js` 머리말이 정본)

- arena는 JS 객체를 모르고 wrapper는 숫자 핸들만 쥔다.
- 문서 루트 집합 = 캐시의 강한 항목(연결된 트리의 wrapper 전부). JS는 expando 추가를 알아챌 수 없으므로 "상태가 있는 것만"이 아니라 연결된 wrapper를 모두 붙잡는다.
- 분리된 트리마다 그룹이 하나이고, 그 트리의 wrapper 중 하나라도 JS가 쥐면 같은 트리의 다른 wrapper(expando·리스너)도 산다. 아무도 쥐지 않으면 순환 전체를 V8이 회수한다.
- 변경 연산은 그룹을 보수적으로(겹쳐서) 합치고, `collect`의 `regroup`이 정확한 트리 단위로 다시 짠다.
- `collect` = `regroup` -> V8 GC -> 살아 있는 분리 wrapper를 루트로 `Document::sweep`. GC 콜백에서는 DOM을 건드리지 않는다.

## 시험

`cargo test -p tabripple-read-session`. 강제 GC 시험(`tests/gc.rs`)은 자기 자신을 dev-dependency로 다시 의존해 `force-gc` 기능을 켠다(제품 빌드에는 켜지 않는다).
`cargo run --release -p tabripple-read-session --example memprobe`로 isolate 기본 비용과 노드당 wrapper 비용을 잰다(`TL_V8_FLAGS`로 V8 플래그 실험).

## 지원하지 않는 것(성공 스텁을 만들지 않는다)

`document.open`(문서를 비우는 동작이라 `InvalidStateError`)과 삽입 지점 없는 `document.write`, 스크립트의 `src` 속성·자식 변경에 의한 뒤늦은 실행, 요소의 `onxxx="..."` 속성 핸들러, 스트림, 동기 XHR, UTF-8 아닌 fetch 본문 해석, `data:` fetch·모듈, SRI, Referer, iframe, IndexedDB, Worker, WebSocket, Shadow DOM, 레이아웃 좌표(0으로 고정). `getComputedStyle`·`matchMedia`·스크롤 호출은 1280x800 고정 뷰포트 모형으로만 답한다(`js/13_style.js` 머리말).
