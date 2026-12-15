//! arena 문서 시험. 근거: WHATWG DOM 4.2(트리), 4.2.3 "pre-insert", 4.5 "clone a node", 설계 문서 3.2의 소유 관계.
//! 3단계(JS 바인딩)가 기대는 성질: 안정된 노드 정체성, 낡은 키 거부, 연결 여부, 분리 subtree 회수, 변경 세대.
mod common;
use common::*;
use html5ever::{local_name, ns, LocalName};
use tabripple_read_model::dom::{DomError, SLOT_BYTES};
use tabripple_read_model::{parse_html, Document, NodeKey, NodeKind};

fn el(d: &mut Document, tag: &str) -> NodeKey {
    d.create_element(ns!(html), LocalName::from(tag), vec![])
}

#[test]
fn a_slot_is_at_most_64_bytes_and_a_key_12() {
    assert!(SLOT_BYTES <= 64, "slot is {SLOT_BYTES} bytes");
    assert_eq!(std::mem::size_of::<NodeKey>(), 12);
}

#[test]
fn the_same_node_always_yields_an_equal_key() {
    let mut d = Document::new();
    let a = el(&mut d, "div");
    d.append_child(d.root(), a).unwrap();
    let again = d.first_child(d.root()).unwrap();
    assert_eq!(a, again);
    assert_eq!(d.parent(a), Some(d.root()));
    let b = el(&mut d, "div");
    assert_ne!(a, b, "two distinct nodes never share a key");
}

#[test]
fn keys_of_other_documents_are_rejected() {
    let mut d1 = Document::new();
    let mut d2 = Document::new();
    let a = el(&mut d1, "div");
    let b = el(&mut d2, "div");
    assert_ne!(d1.id(), d2.id());
    assert!(d1.contains(a) && !d1.contains(b));
    assert_eq!(d1.kind(b), None);
    assert_eq!(d1.append_child(d1.root(), b), Err(DomError::Stale));
    assert_eq!(d1.parent(b), None);
}

#[test]
fn tree_operations_keep_links_consistent() {
    let mut d = Document::new();
    let html = el(&mut d, "html");
    d.append_child(d.root(), html).unwrap();
    let (a, b, c) = (el(&mut d, "a"), el(&mut d, "b"), el(&mut d, "c"));
    d.append_child(html, a).unwrap();
    d.append_child(html, c).unwrap();
    d.insert_before(html, b, Some(c)).unwrap();
    assert_eq!(outline(&d, html), "html(a,b,c)");
    assert_eq!(d.prev_sibling(c), Some(b));
    assert_eq!(d.next_sibling(a), Some(b));
    assert_eq!(d.last_child(html), Some(c));
    // 같은 부모 안에서 옮기기
    d.append_child(html, a).unwrap();
    assert_eq!(outline(&d, html), "html(b,c,a)");
    d.insert_before(html, a, Some(b)).unwrap();
    assert_eq!(outline(&d, html), "html(a,b,c)");
    // 자기 자신 앞에 넣는 것은 제자리
    d.insert_before(html, b, Some(b)).unwrap();
    assert_eq!(outline(&d, html), "html(a,b,c)");
    d.remove(b).unwrap();
    assert_eq!(outline(&d, html), "html(a,c)");
    assert_eq!(d.parent(b), None);
    assert!(d.contains(b), "a removed node is detached, not freed");
    assert_eq!(d.prev_sibling(c), Some(a));
    d.remove_children(html).unwrap();
    assert_eq!(d.first_child(html), None);
    assert_eq!(d.last_child(html), None);
}

#[test]
fn hierarchy_rules_are_enforced() {
    let mut d = Document::new();
    let html = el(&mut d, "html");
    d.append_child(d.root(), html).unwrap();
    let (div, p) = (el(&mut d, "div"), el(&mut d, "p"));
    d.append_child(html, div).unwrap();
    d.append_child(div, p).unwrap();
    // 순환: 조상을 자손 아래에 넣을 수 없다
    assert_eq!(d.append_child(p, div), Err(DomError::HierarchyRequest));
    assert_eq!(d.append_child(div, div), Err(DomError::HierarchyRequest));
    // 글자 노드는 자식을 가질 수 없고, 문서 아래에 놓일 수도 없다
    let t = d.create_text("x");
    assert_eq!(d.append_child(t, p), Err(DomError::HierarchyRequest));
    assert_eq!(d.append_child(d.root(), t), Err(DomError::HierarchyRequest));
    // 문서는 요소 자식을 하나만 가진다
    let second = el(&mut d, "html");
    assert_eq!(d.append_child(d.root(), second), Err(DomError::HierarchyRequest));
    // 문서는 어디에도 들어가지 않고, doctype은 문서 아래에만 놓인다
    assert_eq!(d.append_child(div, d.root()), Err(DomError::HierarchyRequest));
    let dt = d.create_doctype("html");
    assert_eq!(d.append_child(div, dt), Err(DomError::HierarchyRequest));
    d.insert_before(d.root(), dt, Some(html)).unwrap();
    // 기준 노드가 자식이 아니면 NotFound
    assert_eq!(d.insert_before(html, p, Some(second)), Err(DomError::NotFound));
    // 거절된 연산은 트리를 바꾸지 않는다
    assert_eq!(outline(&d, d.root()), "<!doctype>,html(div(p))");
}

#[test]
fn inserting_a_fragment_moves_its_children() {
    let mut d = Document::new();
    let html = el(&mut d, "html");
    d.append_child(d.root(), html).unwrap();
    let f = d.create_fragment();
    for tag in ["a", "b", "c"] {
        let n = el(&mut d, tag);
        d.append_child(f, n).unwrap();
    }
    let b_ref = el(&mut d, "x");
    d.append_child(html, b_ref).unwrap();
    d.insert_before(html, f, Some(b_ref)).unwrap();
    assert_eq!(outline(&d, html), "html(a,b,c,x)");
    assert_eq!(d.first_child(f), None, "the fragment is emptied");
    assert!(d.contains(f));
}

#[test]
fn attributes_text_and_the_mutation_epoch() {
    let mut d = Document::new();
    let div = el(&mut d, "DIV");
    let e0 = d.epoch();
    d.set_attribute(div, "ID", "x").unwrap();
    d.set_attribute(div, "class", "a b").unwrap();
    d.set_attribute(div, "class", "c").unwrap();
    assert_eq!(d.attr(div, "id"), Some("x"), "html attribute names are lower-cased");
    assert_eq!(d.attr(div, "class"), Some("c"));
    assert_eq!(d.element(div).unwrap().attrs.len(), 2);
    assert!(d.epoch() > e0);
    assert_eq!(d.remove_attribute(div, "class"), Ok(true));
    assert_eq!(d.remove_attribute(div, "class"), Ok(false));
    let t = d.create_text("hello");
    d.set_character_data(t, "bye").unwrap();
    assert_eq!(d.text(t), Some("bye"));
    assert_eq!(d.set_character_data(div, "x"), Err(DomError::HierarchyRequest));
    // 읽기는 세대를 올리지 않는다
    let e1 = d.epoch();
    let _ = d.attr(div, "id");
    let _ = d.text_content(div);
    assert_eq!(d.epoch(), e1);
}

#[test]
fn clone_node_is_independent_and_deep_clones_templates() {
    let p = parse_html("<!doctype html><body><div id=a class=k><p>one</p><template><b>t</b></template></div>");
    let mut d = p.document;
    let a = by_id(&d, "a");
    let shallow = d.clone_node(a, false).unwrap();
    assert_eq!(outline(&d, shallow), "div");
    assert_eq!(d.attr(shallow, "class"), Some("k"));
    assert_eq!(d.parent(shallow), None);
    let deep = d.clone_node(a, true).unwrap();
    assert_eq!(outline(&d, deep), "div(p(\"one\"),template(template{b(\"t\")}))");
    assert_ne!(deep, a);
    // 복제본을 바꿔도 원본은 그대로
    let first = d.first_child(deep).unwrap();
    d.remove(first).unwrap();
    assert_eq!(outline(&d, a), "div(p(\"one\"),template(template{b(\"t\")}))");
    assert!(d.clone_node(d.root(), true).is_err());
}

#[test]
fn connected_state_follows_the_tree() {
    let p = parse_html("<!doctype html><body><div id=a><p id=b>x</p></div>");
    let mut d = p.document;
    let (a, b) = (by_id(&d, "a"), by_id(&d, "b"));
    assert!(d.is_connected(a) && d.is_connected(b));
    d.remove(a).unwrap();
    assert!(!d.is_connected(a) && !d.is_connected(b), "the whole detached subtree is disconnected");
    assert_eq!(d.top_of(b), Some(a));
    let body = d.body().unwrap();
    d.append_child(body, a).unwrap();
    assert!(d.is_connected(b));
}

#[test]
fn sweep_frees_detached_subtrees_and_keeps_rooted_ones() {
    let p = parse_html("<!doctype html><body><div id=keep><p>k</p></div><div id=gone><p id=inner>g</p><p>g2</p></div>");
    let mut d = p.document;
    let before = d.live_nodes();
    let (gone, inner) = (by_id(&d, "gone"), by_id(&d, "inner"));
    d.remove(gone).unwrap();
    // 분리된 subtree 안의 노드 하나를 루트로 쥐면 그 subtree 전체가 산다(자식이 부모를 붙잡는다)
    let s = d.sweep(&[inner]);
    assert_eq!(s.freed, 0);
    assert!(d.contains(gone) && d.contains(inner));
    // 루트를 놓으면 회수된다
    let s = d.sweep(&[]);
    assert_eq!(s.freed, 5, "div + two p + two text nodes: {s:?} (document had {before} nodes)");
    assert!(!d.contains(gone) && !d.contains(inner), "stale keys are rejected");
    assert_eq!(d.kind(inner), None);
    assert!(d.element_by_id("keep").is_some());
    assert_eq!(s.live, d.live_nodes());
    // 회수된 슬롯은 세대가 올라 다시 쓰이고, 낡은 키는 새 노드로 둔갑하지 않는다
    let fresh = el(&mut d, "section");
    assert!(d.contains(fresh));
    assert!(!d.contains(gone) && !d.contains(inner));
    assert_ne!(fresh, gone);
    assert_ne!(fresh, inner);
}

#[test]
fn sweep_keeps_template_contents_reachable_from_their_template() {
    let p = parse_html("<!doctype html><body><template id=t><p id=in>x</p></template>");
    let mut d = p.document;
    let t = by_id(&d, "t");
    let contents = d.template_contents(t).unwrap();
    let inn = d.first_child(contents).unwrap();
    let s = d.sweep(&[]);
    assert_eq!(s.freed, 0);
    assert!(d.contains(inn) && d.contains(t));
    // 템플릿 요소를 떼면 내용도 함께 회수된다
    d.remove(t).unwrap();
    let s = d.sweep(&[]);
    assert!(s.freed >= 3, "template + fragment + p + text: {s:?}");
    assert!(!d.contains(inn));
}

#[test]
fn repeated_attach_detach_sweep_does_not_grow_the_arena() {
    let p = parse_html("<!doctype html><body><div id=host></div>");
    let mut d = p.document;
    let host = by_id(&d, "host");
    let baseline = d.live_nodes();
    let mut capacity_after_first = 0;
    for round in 0..20 {
        // 큰 subtree(수백 노드)를 만들어 붙이고 떼는 일을 되풀이한다
        let root = el(&mut d, "section");
        for i in 0..100 {
            let c = el(&mut d, "p");
            let t = d.create_text(&format!("row {i}"));
            d.append_child(c, t).unwrap();
            d.append_child(root, c).unwrap();
        }
        d.append_child(host, root).unwrap();
        assert!(d.is_connected(root));
        d.remove(root).unwrap();
        let s = d.sweep(&[]);
        assert_eq!(s.freed, 201, "round {round}");
        assert_eq!(d.live_nodes(), baseline, "round {round}");
        if round == 0 {
            capacity_after_first = d.slot_capacity();
        }
    }
    assert_eq!(d.slot_capacity(), capacity_after_first, "freed slots are reused instead of growing the arena");
}

#[test]
fn a_very_deep_tree_built_through_the_api_is_walked_and_dropped_without_recursion() {
    // 파서 한도와 무관하게 API로 만든 수십만 겹 트리도 순회·복제·회수·Drop이 스택을 쓰지 않는다
    let mut d = Document::new();
    let html = el(&mut d, "html");
    d.append_child(d.root(), html).unwrap();
    let mut cur = html;
    let depth = 300_000;
    for _ in 0..depth {
        let n = el(&mut d, "div");
        d.append_child(cur, n).unwrap();
        cur = n;
    }
    let leaf = d.create_text("leaf");
    d.append_child(cur, leaf).unwrap();
    assert!(d.is_connected(leaf));
    assert_eq!(d.descendants(d.root()).count(), depth + 2);
    assert_eq!(d.text_content(html), "leaf");
    let copy = d.clone_node(html, true).unwrap();
    assert_eq!(d.descendants(copy).count(), depth + 1);
    d.remove(html).unwrap();
    let s = d.sweep(&[]);
    // 떼어 낸 원본과 분리 상태의 복제본이 모두 회수된다(각각 html + div들 + 글자 노드)
    assert_eq!(s.freed, (depth + 2) * 2, "{s:?}");
    assert!(!d.contains(copy));
    drop(d);
}

#[test]
fn kinds_and_accessors() {
    let p = parse_html("<!doctype html><!--c--><html><head><title>t</title></head><body>b</body></html>");
    let d = p.document;
    assert_eq!(d.kind(d.root()), Some(NodeKind::Document));
    assert!(d.document_element().is_some());
    assert!(d.head().is_some());
    assert_eq!(d.element(d.body().unwrap()).unwrap().local, local_name!("body"));
    assert_eq!(d.text_content(d.head().unwrap()), "t");
}
