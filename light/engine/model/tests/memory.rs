//! 메모리 계측: 노드당 arena 크기와 가장 큰 fixture의 힙 최대치.
//! 전역 할당기를 세는 것으로 바꿔 파싱·추출 중의 실제 힙 사용량을 잰다. 이 파일은 시험 함수가 하나뿐이어야 한다
//! (다른 스레드의 할당이 섞이면 숫자가 흐려진다).
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tabripple_read_model::extract::*;
use tabripple_read_model::dom::SLOT_BYTES;
use tabripple_read_model::parse::{parse_html_owned, ParseOptions};
use tabripple_read_model::NodeKey;
use url::Url;

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            let now = CURRENT.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(now, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
        CURRENT.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = System.realloc(p, l, new);
        if !q.is_null() {
            if new >= l.size() {
                let now = CURRENT.fetch_add(new - l.size(), Relaxed) + new - l.size();
                PEAK.fetch_max(now, Relaxed);
            } else {
                CURRENT.fetch_sub(l.size() - new, Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

fn reset_peak() -> usize {
    let c = CURRENT.load(Relaxed);
    PEAK.store(c, Relaxed);
    c
}

/// 위키백과식의 큰 문서를 흉내 낸다: 문단·링크·표·목록·긴 글자.
fn big_page(rows: usize) -> String {
    let mut h = String::from("<!doctype html><html lang=ko><head><title>큰 문서</title></head><body><main>");
    for i in 0..rows {
        h.push_str(&format!(
            "<section class=s id=s{i}><h2>제목 {i}</h2><p>문단 {i}: <a href=\"/w/{i}\" class=l>링크 {i}</a>와 <b>굵은</b> 글자, <i>기울임</i>, 그리고 평범한 문장이 이어집니다. 가나다라마바사 아자차카타파하.</p>\
             <ul><li>하나 <a href=\"/x/{i}/1\">a</a></li><li>둘</li></ul><table><tr><td>{i}</td><td class=c>값</td></tr></table></section>\n"
        ));
    }
    h.push_str("</main></body></html>");
    h
}

#[test]
fn arena_cost_per_node_and_peak_heap_for_the_largest_fixture() {
    let base = reset_peak();
    let html = big_page(20_000);
    let html_bytes = html.len();

    // 디코딩 결과를 넘겨받아 복사 없이 파싱하는 읽기 경로
    let parsed = parse_html_owned(html, &ParseOptions::default());
    let after_parse_peak = PEAK.load(Relaxed) - base;
    let after_parse_live = CURRENT.load(Relaxed) - base;
    let d = &parsed.document;
    let mem = d.memory();
    let nodes = d.live_nodes();

    reset_peak();
    let live_before = CURRENT.load(Relaxed);
    let u = Url::parse("https://example.test/").unwrap();
    let t = extract_text(d, 400_000);
    let l = extract_links(d, &u, &LinkLimits::default());
    let s = extract_snapshot(d, &u, &SnapshotOptions::default());
    let extract_peak_extra = PEAK.load(Relaxed) - live_before;

    eprintln!("MEM html={} KiB nodes={nodes} slot={SLOT_BYTES} B/slot", html_bytes / 1024);
    eprintln!(
        "MEM arena: slots {} KiB + text {} KiB + attrs {} KiB = {} KiB => {:.1} B/node (slot struct alone {SLOT_BYTES} B)",
        mem.slot_bytes / 1024,
        mem.text_bytes / 1024,
        mem.attr_bytes / 1024,
        mem.total_bytes() / 1024,
        mem.total_bytes() as f64 / nodes as f64
    );
    eprintln!("MEM parse: live after = {} KiB ({:.1} B/node), peak during parse = {} KiB ({:.2}x html size)", after_parse_live / 1024, after_parse_live as f64 / nodes as f64, after_parse_peak / 1024, after_parse_peak as f64 / html_bytes as f64);
    eprintln!("MEM extract: extra peak over the live document = {} KiB (text {} chars, {} links, snapshot {} bytes)", extract_peak_extra / 1024, t.total_chars, l.total, s.text.len());

    assert!(SLOT_BYTES <= 64);
    // 노드당 arena(슬롯 + 글자 + 속성)가 한 자릿수 바이트 단위로 폭주하지 않는다: 안전 상한 128 B
    assert!((mem.total_bytes() as f64 / nodes as f64) < 128.0, "{} B/node", mem.total_bytes() as f64 / nodes as f64);
    // 파싱 중 최대치 = 입력 + 문서 + 파서 작업 공간. 최종 문서와 입력의 합의 1.5배를 넘지 않는다(Vec 배증 순간 최대치가 없다).
    let steady = after_parse_live + html_bytes;
    assert!(after_parse_peak < steady * 5 / 4, "peak {after_parse_peak} for live {after_parse_live} + html {html_bytes}");
    // 추출은 본문과 스냅샷 결과 외에 문서만큼의 복제를 만들지 않는다
    assert!(extract_peak_extra < html_bytes, "extract peak {extra} for html {html_bytes}", extra = extract_peak_extra);
    let _ = NodeKey::slot;
}
