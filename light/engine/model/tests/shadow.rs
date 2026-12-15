//! Shadow DOM 시험. 근거: WHATWG DOM 4.2.2(shadow tree·slot), 2.9 "dispatch"의 event path, WHATWG HTML 13.2.6.4.4(선언적 shadow root),
//! CSS Scoping 1(flat tree). 읽기 추출이 flat tree를 따르는지는 설계 문서 2.3.
mod common;
use common::*;
use html5ever::{ns, LocalName};
use tabripple_read_model::dom::{DomError, ShadowInfo, ShadowMode, SlotAssignment};
use tabripple_read_model::extract::*;
use tabripple_read_model::parse::{parse_fragment_into, ParseOptions};
use tabripple_read_model::select::{try_query_selector_all, try_query_selector_all_deep, Selector};
use tabripple_read_model::{parse_html, Document, NodeKey, NodeKind};
use url::Url;

const OPEN: ShadowInfo = ShadowInfo { mode: ShadowMode::Open, slot_assignment: SlotAssignment::Named, delegates_focus: false, clonable: false, serializable: false, declarative: false };

fn doc(html: &str) -> Document {
    parse_html(html).document
}

fn text(html: &str) -> String {
    extract_text(&doc(html), 1_000_000).text
}

fn snap(html: &str) -> String {
    extract_snapshot(&doc(html), &Url::parse("https://example.test/").unwrap(), &SnapshotOptions::default()).text
}

fn el(d: &mut Document, tag: &str) -> NodeKey {
    d.create_element(ns!(html), LocalName::from(tag), vec![])
}

/// shadow root 안(과 그 안의 중첩 포함)에서 `id`가 같은 요소.
fn inside(d: &Document, root: NodeKey, id: &str) -> NodeKey {
    d.descendants(root).find(|&k| d.attr(k, "id") == Some(id)).unwrap_or_else(|| panic!("no #{id} inside the tree"))
}

fn shadow_of(d: &Document, host_id: &str) -> NodeKey {
    d.shadow_root(by_id(d, host_id)).unwrap_or_else(|| panic!("#{host_id} has no shadow root"))
}

fn ids(d: &Document, keys: &[NodeKey]) -> Vec<String> {
    keys.iter().map(|&k| d.attr(k, "id").map(str::to_owned).or_else(|| d.text(k).map(|t| format!("text:{t}"))).unwrap_or_else(|| "?".into())).collect()
}

// ---------------------------------------------------------------- 만들기와 접근

#[test]
fn only_allowed_elements_host_a_shadow_root_and_only_once() {
    let mut d = doc("<body><div id=a></div><a id=b></a><x-foo id=c></x-foo><section id=s></section><input id=i><svg id=v></svg></body>");
    for (id, ok) in [("a", true), ("b", false), ("c", true), ("s", true), ("i", false), ("v", false)] {
        assert_eq!(d.can_host_shadow(by_id(&d, id)), ok, "#{id}");
    }
    let a = by_id(&d, "a");
    let sr = d.attach_shadow(a, OPEN).unwrap();
    assert_eq!(d.kind(sr), Some(NodeKind::Fragment));
    assert_eq!(d.shadow_root(a), Some(sr));
    assert_eq!(d.shadow_host(sr), Some(a));
    assert!(d.is_shadow_root(sr));
    assert_eq!(d.shadow_info(sr).map(|i| i.mode), Some(ShadowMode::Open));
    assert_eq!(d.attach_shadow(a, OPEN), Err(DomError::HasShadow));
    assert_eq!(d.attach_shadow(by_id(&d, "b"), OPEN), Err(DomError::InvalidHost));
    assert_eq!(d.attach_shadow(by_id(&d, "i"), OPEN), Err(DomError::InvalidHost));
    assert_eq!(d.shadow_root(by_id(&d, "b")), None);
}

#[test]
fn custom_element_names_follow_the_valid_name_rule() {
    let mut d = Document::new();
    let ok = ["my-el", "x-a", "a-b-c", "my-el2", "emoji-\u{1F600}"];
    let bad = ["myel", "My-El", "-a", "annotation-xml", "font-face", "a b-c", "a-b>"];
    for n in ok {
        let e = el(&mut d, n);
        assert!(d.can_host_shadow(e), "{n}");
    }
    for n in bad {
        let e = el(&mut d, n);
        assert!(!d.can_host_shadow(e), "{n}");
    }
}

#[test]
fn template_contents_are_not_shadow_roots() {
    let d = doc("<body><template id=t><p>x</p></template></body>");
    let t = by_id(&d, "t");
    let c = d.template_contents(t).unwrap();
    assert!(!d.is_shadow_root(c));
    assert_eq!(d.shadow_host(c), None);
    assert_eq!(d.shadow_info(c), None);
    // 그래도 소유 관계(sweep·삽입 검사)는 template 요소로 이어진다
    assert_eq!(d.group_top(c), d.group_top(t));
}

#[test]
fn a_shadow_tree_is_connected_only_through_its_host() {
    let mut d = doc("<body><div id=h></div></body>");
    let h = by_id(&d, "h");
    let sr = d.attach_shadow(h, OPEN).unwrap();
    let c = el(&mut d, "p");
    d.append_child(sr, c).unwrap();
    assert!(d.is_connected(c));
    assert!(d.is_connected(sr));
    assert_eq!(d.top_of(c), Some(sr), "the plain root stops at the shadow root");
    assert_eq!(d.shadow_including_root(c), Some(d.root()));
    // 같은 트리 안의 조상 사슬은 shadow root에서 끝난다(host는 부모가 아니다)
    assert_eq!(d.parent(sr), None);
    d.remove(h).unwrap();
    assert!(!d.is_connected(c));
    assert_eq!(d.shadow_including_root(c), Some(h));
    // host를 자기 shadow tree 안에 넣을 수는 없다(host-including inclusive ancestor)
    assert_eq!(d.append_child(sr, h), Err(DomError::HierarchyRequest));
    assert_eq!(d.append_child(c, h), Err(DomError::HierarchyRequest));
}

#[test]
fn attach_shadow_reuses_a_declarative_root_of_the_same_mode_and_clears_it() {
    let mut d = doc("<body><div id=h><template shadowrootmode=open><p id=x>old</p></template></div></body>");
    let h = by_id(&d, "h");
    let sr = d.shadow_root(h).unwrap();
    assert!(d.shadow_info(sr).unwrap().declarative);
    assert_eq!(d.children(sr).count(), 1);
    // 모드가 다르면 거절한다
    let closed = ShadowInfo { mode: ShadowMode::Closed, ..OPEN };
    assert_eq!(d.attach_shadow(h, closed), Err(DomError::HasShadow));
    let again = d.attach_shadow(h, OPEN).unwrap();
    assert_eq!(again, sr, "the same shadow root object comes back");
    assert_eq!(d.children(sr).count(), 0);
    assert!(!d.shadow_info(sr).unwrap().declarative);
    // 이제는 선언적이 아니므로 한 번 더는 거절한다
    assert_eq!(d.attach_shadow(h, OPEN), Err(DomError::HasShadow));
}

// ---------------------------------------------------------------- 선언적 shadow root (파서)

#[test]
fn the_parser_turns_template_shadowrootmode_into_a_shadow_root() {
    let d = doc(
        "<body><div id=o><template shadowrootmode=open shadowrootdelegatesfocus shadowrootclonable><p id=po>open</p></template></div>\
         <div id=c><template shadowrootmode=closed shadowrootserializable><p id=pc>closed</p></template><b id=light>l</b></div></body>",
    );
    let (o, c) = (shadow_of(&d, "o"), shadow_of(&d, "c"));
    let (io, ic) = (d.shadow_info(o).unwrap(), d.shadow_info(c).unwrap());
    assert_eq!((io.mode, io.delegates_focus, io.clonable, io.serializable, io.declarative), (ShadowMode::Open, true, true, false, true));
    assert_eq!((ic.mode, ic.delegates_focus, ic.clonable, ic.serializable, ic.declarative), (ShadowMode::Closed, false, false, true, true));
    assert_eq!(ids(&d, &d.children(o).collect::<Vec<_>>()), ["po"]);
    assert_eq!(ids(&d, &d.children(c).collect::<Vec<_>>()), ["pc"]);
    // 빛 트리 자식은 template을 뺀 나머지 그대로다(template 요소는 트리에 남지 않는다)
    assert_eq!(ids(&d, &d.children(by_id(&d, "c")).collect::<Vec<_>>()), ["light"]);
    assert!(d.is_connected(inside(&d, o, "po")));
}

#[test]
fn a_template_that_cannot_become_a_shadow_root_stays_a_template() {
    // 허용하지 않는 host(a), 알 수 없는 모드, 모드 없음
    let d = doc(
        "<body><a id=a href=/x><template shadowrootmode=open id=ta><i>x</i></template></a>\
         <div id=bad><template shadowrootmode=weird id=tb><i>y</i></template></div><div id=none><template id=tc>z</template></div></body>",
    );
    assert_eq!(d.shadow_root(by_id(&d, "a")), None);
    assert_eq!(d.shadow_root(by_id(&d, "bad")), None);
    for id in ["ta", "tb", "tc"] {
        assert!(d.template_contents(by_id(&d, id)).is_some_and(|c| d.children(c).count() > 0), "#{id} keeps its template contents");
    }
}

#[test]
fn a_second_declarative_template_on_the_same_host_stays_a_template() {
    let d = doc("<body><div id=h><template shadowrootmode=open><p id=first>1</p></template><template shadowrootmode=open id=second><p>2</p></template></div></body>");
    let h = by_id(&d, "h");
    assert_eq!(ids(&d, &d.children(d.shadow_root(h).unwrap()).collect::<Vec<_>>()), ["first"]);
    assert!(d.template_contents(by_id(&d, "second")).is_some(), "the second one is an ordinary template child of the host");
}

#[test]
fn fragment_parsing_does_not_create_declarative_roots_unless_asked() {
    let off = ParseOptions { declarative_shadow: false, ..ParseOptions::default() };
    let (d, root, _) = parse_fragment_into(Document::new(), "div", &off, "<div id=h><template shadowrootmode=open id=t><p>x</p></template></div>");
    let h = d.descendants(root).find(|&k| d.attr(k, "id") == Some("h")).unwrap();
    assert_eq!(d.shadow_root(h), None);
    assert!(d.template_contents(d.first_child(h).unwrap()).is_some());
    let on = ParseOptions { declarative_shadow: true, ..ParseOptions::default() };
    let (d, root, _) = parse_fragment_into(Document::new(), "div", &on, "<div id=h><template shadowrootmode=open id=t><p id=p>x</p></template></div>");
    let h = d.descendants(root).find(|&k| d.attr(k, "id") == Some("h")).unwrap();
    let sr = d.shadow_root(h).expect("declarative root in a fragment parse that allows it");
    assert_eq!(ids(&d, &d.children(sr).collect::<Vec<_>>()), ["p"]);
}

#[test]
fn nested_declarative_roots_and_the_depth_limit() {
    let d = doc("<body><x-a id=a><template shadowrootmode=open><x-b id=b><template shadowrootmode=closed><p id=deep>d</p></template></x-b></template></x-a></body>");
    let a = shadow_of(&d, "a");
    let b = d.shadow_root(inside(&d, a, "b")).unwrap();
    assert_eq!(d.shadow_info(b).unwrap().mode, ShadowMode::Closed);
    assert!(d.is_connected(inside(&d, b, "deep")));
    // 깊이 한도는 shadow tree 안의 중첩도 센다
    let mut s = String::from("<body>");
    for _ in 0..40 {
        s.push_str("<div><template shadowrootmode=open>");
    }
    s.push('x');
    for _ in 0..40 {
        s.push_str("</template></div>");
    }
    let parsed = tabripple_read_model::parse::parse_html_with(&s, &ParseOptions { max_depth: 30, ..ParseOptions::default() });
    assert!(parsed.stopped.is_some(), "40 nested shadow hosts exceed a depth limit of 30");
}

// ---------------------------------------------------------------- 슬롯 배정

const SLOTS: &str = "<body><div id=host><template shadowrootmode=open>\
    <slot name=a id=sa></slot><slot id=sd><i id=fb>fallback</i></slot><slot name=a id=sa2></slot></template>\
    <span slot=a id=n1>one</span>text<p id=n2>two</p><b slot=nope id=n3>x</b><!--c--></div></body>";

#[test]
fn named_slots_take_matching_children_and_the_first_slot_of_a_name_wins() {
    let d = doc(SLOTS);
    let sr = shadow_of(&d, "host");
    let (sa, sd, sa2) = (inside(&d, sr, "sa"), inside(&d, sr, "sd"), inside(&d, sr, "sa2"));
    assert_eq!(ids(&d, &d.assigned_nodes(sa)), ["n1"]);
    assert_eq!(ids(&d, &d.assigned_nodes(sd)), ["text:text", "n2"], "text nodes are slottables; comments are not");
    assert!(d.assigned_nodes(sa2).is_empty(), "a later slot with the same name gets nothing");
    let (n1, n2, n3) = (by_id(&d, "n1"), by_id(&d, "n2"), by_id(&d, "n3"));
    assert_eq!(d.assigned_slot(n1), Some(sa));
    assert_eq!(d.assigned_slot(n2), Some(sd));
    assert_eq!(d.assigned_slot(n3), None, "no slot has that name");
    let all = d.slot_assignments(sr);
    assert_eq!(all.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [sa, sd, sa2], "slots come in tree order, empty ones included");
    // 슬롯이 아닌 것에 물으면 빈 답이다
    assert!(d.assigned_nodes(n1).is_empty());
    assert_eq!(d.assigned_slot(d.root()), None);
}

#[test]
fn assignments_follow_attribute_and_tree_changes() {
    let mut d = doc(SLOTS);
    let sr = shadow_of(&d, "host");
    let (sa, sd) = (inside(&d, sr, "sa"), inside(&d, sr, "sd"));
    let (n1, n3) = (by_id(&d, "n1"), by_id(&d, "n3"));
    assert_eq!(ids(&d, &d.assigned_nodes(sd)), ["text:text", "n2"]);
    d.set_attribute(n1, "slot", "").unwrap();
    assert_eq!(ids(&d, &d.assigned_nodes(sd)), ["n1", "text:text", "n2"], "children keep host order");
    assert!(d.assigned_nodes(sa).is_empty());
    d.set_attribute(n3, "slot", "a").unwrap();
    assert_eq!(ids(&d, &d.assigned_nodes(sa)), ["n3"]);
    // 슬롯 이름을 바꾸면 배정이 따라 바뀐다
    d.set_attribute(sa, "name", "nope").unwrap();
    assert!(d.assigned_nodes(sa).is_empty());
    d.remove(n3).unwrap();
    assert_eq!(d.assigned_slot(n3), None);
    // 새 슬롯이 shadow tree에 들어오면 그 이름의 자식을 받는다
    let extra = el(&mut d, "slot");
    d.set_attribute(extra, "name", "late").unwrap();
    let late = el(&mut d, "u");
    d.set_attribute(late, "slot", "late").unwrap();
    d.append_child(by_id(&d, "host"), late).unwrap();
    assert!(d.assigned_nodes(extra).is_empty(), "a detached slot is not in a shadow tree");
    d.append_child(sr, extra).unwrap();
    assert_eq!(d.assigned_nodes(extra), [late]);
}

#[test]
fn flattening_follows_slots_through_nested_shadow_trees() {
    let d = doc(
        "<body><div id=outer><template shadowrootmode=open>\
           <x-inner id=inner><template shadowrootmode=open><slot id=is><u id=ifb>inner fallback</u></slot></template><slot id=os name=x><em id=ofb>outer fallback</em></slot></x-inner>\
         </template><b slot=x id=lb>B</b></div></body>",
    );
    let outer = shadow_of(&d, "outer");
    let inner_host = inside(&d, outer, "inner");
    let inner = d.shadow_root(inner_host).unwrap();
    let (os, is) = (inside(&d, outer, "os"), inside(&d, inner, "is"));
    assert_eq!(ids(&d, &d.assigned_nodes(os)), ["lb"]);
    assert_eq!(ids(&d, &d.assigned_nodes(is)), ["os"], "the outer slot is the light child of the inner host");
    assert_eq!(ids(&d, &d.flattened_assigned_nodes(is)), ["lb"], "flattening goes through the slot to what it renders");
    // 배정이 없으면 fallback 자식이 나온다
    let d2 = doc("<body><div id=h><template shadowrootmode=open><slot id=s><i id=fb>f</i><!--c--></slot></template></div></body>");
    let s = inside(&d2, shadow_of(&d2, "h"), "s");
    assert!(d2.assigned_nodes(s).is_empty());
    assert_eq!(ids(&d2, &d2.flattened_assigned_nodes(s)), ["fb"]);
    // 슬롯이 shadow tree 밖이면 빈 목록이다
    let d3 = doc("<body><slot id=s>x</slot></body>");
    assert!(d3.flattened_assigned_nodes(by_id(&d3, "s")).is_empty());
}

#[test]
fn manual_slot_assignment_uses_assign_and_moves_nodes_between_slots() {
    let mut d = doc("<body><div id=h><i id=a></i><b id=b></b><u id=c></u></div></body>");
    let h = by_id(&d, "h");
    let manual = ShadowInfo { slot_assignment: SlotAssignment::Manual, ..OPEN };
    let sr = d.attach_shadow(h, manual).unwrap();
    let (s1, s2) = (el(&mut d, "slot"), el(&mut d, "slot"));
    d.set_attribute(s1, "id", "s1").unwrap();
    d.set_attribute(s2, "id", "s2").unwrap();
    d.append_child(sr, s1).unwrap();
    d.append_child(sr, s2).unwrap();
    let (a, b, c) = (by_id(&d, "a"), by_id(&d, "b"), by_id(&d, "c"));
    assert!(d.assigned_nodes(s1).is_empty(), "nothing is assigned until assign() is called");
    d.assign_manually(s1, &[b, a]).unwrap();
    assert_eq!(d.assigned_nodes(s1), [b, a], "the order of assign() is kept");
    assert_eq!(d.assigned_slot(a), Some(s1));
    d.assign_manually(s2, &[a, c]).unwrap();
    assert_eq!(d.assigned_nodes(s1), [b], "a node can have only one slot: the later assign() takes it");
    assert_eq!(d.assigned_nodes(s2), [a, c]);
    // host의 자식이 아니게 된 노드는 배정에서 빠진다
    d.remove(c).unwrap();
    assert_eq!(d.assigned_nodes(s2), [a]);
    assert_eq!(d.assign_manually(by_id(&d, "a"), &[b]), Err(DomError::HierarchyRequest), "assign() is a slot method");
}

// ---------------------------------------------------------------- flat tree 추출

#[test]
fn text_follows_the_flat_tree_slotted_content_in_place() {
    let t = text("<body><div id=h><template shadowrootmode=open><p>Shadow <slot></slot> end</p><slot name=n>fb</slot></template><span>light</span><i slot=n>named</i></div></body>");
    assert_eq!(t, "Shadow light end\n\nnamed");
}

#[test]
fn light_children_without_a_slot_are_not_rendered_and_closed_roots_are() {
    assert_eq!(text("<body><div><template shadowrootmode=open><p>only</p></template><span>hidden light</span></div></body>"), "only");
    assert_eq!(text("<body><div><template shadowrootmode=closed><p>closed is still read</p></template></div></body>"), "closed is still read");
    // shadow root가 없으면 빛 트리 자식이 그대로 읽힌다
    assert_eq!(text("<body><div><span>plain</span></div></body>"), "plain");
}

#[test]
fn slot_fallback_shows_only_when_nothing_is_assigned() {
    let t = text("<body><x-a><template shadowrootmode=open><slot>fallback</slot>|<slot name=b>fb-b</slot></template><span slot=b>given</span></x-a></body>");
    assert_eq!(t, "fallback|given");
}

#[test]
fn nested_hosts_render_through_their_own_shadow_trees() {
    let t = text(
        "<body><x-outer><template shadowrootmode=open><h1>Outer title</h1>\
           <x-inner><template shadowrootmode=open><p>[<slot></slot>]</p></template><slot name=x></slot></x-inner>\
         </template><b slot=x>from page</b><i>never shown</i></x-outer></body>",
    );
    assert_eq!(t, "Outer title\n\n[from page]");
}

#[test]
fn hidden_attributes_and_inline_styles_apply_in_the_flat_tree() {
    // 숨긴 빛 트리 자식은 슬롯에 들어가도 숨겨진 채다
    assert_eq!(text("<body><x-a><template shadowrootmode=open><p>a<slot></slot>b</p></template><span hidden>X</span><span>Y</span></x-a></body>"), "aYb");
    // 숨긴 슬롯 부모는 배정된 내용까지 숨긴다
    assert_eq!(text("<body><x-a><template shadowrootmode=open><div hidden><slot></slot></div><p>shown</p></template>gone</x-a></body>"), "shown");
    // visibility: hidden은 host에서 shadow tree와 슬롯 안으로 상속된다
    assert_eq!(text("<body><x-a style='visibility:hidden'><template shadowrootmode=open><p>h<slot></slot></p></template>s</x-a><p>after</p></body>"), "after");
    // 공백을 보존하는 host의 설정도 이어진다
    assert_eq!(text("<body><x-a style='white-space:pre'><template shadowrootmode=open><slot></slot></template>a  b</x-a></body>"), "a  b");
}

#[test]
fn snapshot_and_links_include_shadow_content_with_names_resolved_inside_the_tree() {
    let html = "<body><span id=lbl>Light label</span><x-card><template shadowrootmode=open>\
        <span id=lbl>Shadow label</span><button aria-labelledby=lbl></button>\
        <h2>Card title</h2><a href='/in-shadow'>inside</a><slot></slot></template>\
        <a href='https://other.test/slotted'>slotted link</a></x-card></body>";
    let s = snap(html);
    assert!(s.contains("- button \"Shadow label\""), "{s}");
    assert!(s.contains("- heading \"Card title\" [level=2]"), "{s}");
    assert!(s.contains("- link \"inside\" -> https://example.test/in-shadow"), "{s}");
    assert!(s.contains("- link \"slotted link\" -> https://other.test/slotted"), "{s}");
    let d = doc(html);
    let links = extract_links(&d, &Url::parse("https://example.test/").unwrap(), &LinkLimits::default()).links;
    assert_eq!(links.iter().map(|l| (l.text.as_str(), l.href.as_str())).collect::<Vec<_>>(), [("inside", "https://example.test/in-shadow"), ("slotted link", "https://other.test/slotted")]);
}

#[test]
fn total_chars_counts_what_is_rendered_not_the_light_children() {
    let d = doc("<body><div><template shadowrootmode=open><p>abc</p></template><span>0123456789</span></div></body>");
    let t = extract_text(&d, 1_000_000);
    assert_eq!((t.text.as_str(), t.total_chars), ("abc", 3));
}

#[test]
fn details_cannot_host_a_shadow_root_so_its_summary_rule_is_unchanged() {
    assert_eq!(text("<body><details><summary>S</summary>hidden body</details></body>"), "S");
    // details는 허용 목록에 없다: 선언적 template은 일반 template으로 남고 읽히지 않는다
    assert_eq!(text("<body><details><template shadowrootmode=open><p>shadow body</p></template><summary>S</summary>x</details></body>"), "S");
}

// ---------------------------------------------------------------- 선택자

#[test]
fn queries_do_not_cross_shadow_boundaries_unless_asked_deeply() {
    let d = doc("<body><p id=l1></p><x-a id=a><template shadowrootmode=open><p id=s1></p><x-b id=b><template shadowrootmode=open><p id=s2></p></template><p id=l2></p></x-b></template><p id=l3></p></x-a></body>");
    let p = Selector::parse("p").unwrap();
    assert_eq!(ids(&d, &try_query_selector_all(&d, d.root(), &p).unwrap()), ["l1", "l3"]);
    assert_eq!(ids(&d, &try_query_selector_all_deep(&d, d.root(), &p).unwrap()), ["l1", "s1", "s2", "l2", "l3"], "shadow tree first, then light children, in tree order");
    let sr = shadow_of(&d, "a");
    assert_eq!(ids(&d, &try_query_selector_all(&d, sr, &p).unwrap()), ["s1", "l2"]);
    // :host는 문법상 올바르고(SyntaxError가 아니다) 질의에서는 아무것도 고르지 않는다
    for sel in [":host", ":host(.x)", ":host > p"] {
        let s = Selector::parse(sel).unwrap_or_else(|e| panic!("{sel}: {e}"));
        assert!(try_query_selector_all(&d, sr, &s).unwrap().is_empty(), "{sel}");
    }
}

// ---------------------------------------------------------------- 메모리 회수와 복제

#[test]
fn sweep_keeps_shadow_trees_of_live_hosts_and_frees_detached_ones() {
    let mut d = doc("<body><div id=h><template shadowrootmode=open><p id=p><b>x</b></p></template></div></body>");
    let h = by_id(&d, "h");
    let sr = d.shadow_root(h).unwrap();
    let p = inside(&d, sr, "p");
    // 파서가 남긴 껍데기(트리에 들어가지 않은 template 요소와 빈 내용 조각)는 처음 sweep에서 치워진다
    d.sweep(&[]);
    let before = d.live_nodes();
    d.sweep(&[]);
    assert_eq!(d.live_nodes(), before, "nothing is lost while the host is connected");
    assert!(d.contains(p));
    d.remove(h).unwrap();
    // 분리된 host는 그 안의 노드 하나를 JS가 쥐고 있는 한 shadow tree 전체와 함께 산다
    d.sweep(&[p]);
    assert!(d.contains(h) && d.contains(sr) && d.contains(p));
    assert_eq!(d.shadow_host(sr), Some(h));
    // 아무도 쥐지 않으면 host와 shadow tree가 함께 사라진다
    let stats = d.sweep(&[]);
    assert!(stats.freed >= 4);
    assert!(!d.contains(h) && !d.contains(sr) && !d.contains(p));
}

#[test]
fn only_clonable_shadow_roots_are_copied_by_clone_node() {
    let mut d = doc("<body><div id=c><template shadowrootmode=open shadowrootclonable><p id=cp>kept</p></template><i>light</i></div><div id=n><template shadowrootmode=open><p>lost</p></template></div></body>");
    let (c, n) = (by_id(&d, "c"), by_id(&d, "n"));
    for deep in [false, true] {
        let (nodes, _) = d.clone_cost(c, deep);
        let before = d.live_nodes();
        let copy = d.clone_node(c, deep).unwrap();
        assert_eq!(d.live_nodes() - before, nodes, "clone_cost counts exactly the nodes created (deep={deep})");
        let sr = d.shadow_root(copy).expect("a clonable shadow root is cloned even by a shallow clone");
        assert_ne!(Some(sr), d.shadow_root(c));
        assert_eq!(d.shadow_info(sr).map(|i| i.clonable), Some(true));
        assert_eq!(d.children(sr).count(), 1);
        assert_eq!(d.children(copy).count(), usize::from(deep), "light children follow only a deep clone");
        assert!(!d.is_connected(copy));
    }
    let copy = d.clone_node(n, true).unwrap();
    assert_eq!(d.shadow_root(copy), None, "a non-clonable shadow root is not copied");
}

// ---------------------------------------------------------------- 이벤트 경로

fn path_of(d: &Document, target: NodeKey, composed: bool) -> Vec<(String, Option<String>, bool, bool)> {
    let name = |k: NodeKey| match d.kind(k) {
        Some(NodeKind::Element) => d.attr(k, "id").map(str::to_owned).unwrap_or_else(|| d.element(k).unwrap().local.to_string()),
        Some(NodeKind::Document) => "#document".into(),
        Some(NodeKind::Fragment) => "#fragment".into(),
        _ => "?".into(),
    };
    d.event_path(target, composed).into_iter().map(|e| (name(e.node), e.adjusted.map(name), e.root_of_closed_tree, e.slot_in_closed_tree)).collect()
}

fn names(p: &[(String, Option<String>, bool, bool)]) -> Vec<&str> {
    p.iter().map(|e| e.0.as_str()).collect()
}

#[test]
fn the_event_path_without_shadow_trees_is_the_ancestor_chain() {
    let d = doc("<body><div id=a><p id=b></p></div></body>");
    let p = path_of(&d, by_id(&d, "b"), false);
    assert_eq!(names(&p), ["b", "a", "body", "html", "#document"]);
    assert_eq!(p[0].1.as_deref(), Some("b"));
    assert!(p[1..].iter().all(|e| e.1.is_none()), "no retargeting inside one tree");
}

#[test]
fn a_composed_event_leaves_the_shadow_tree_retargeted_to_the_host() {
    let d = doc("<body><div id=host><template shadowrootmode=open><p id=inner><span id=t></span></p></template></div></body>");
    let t = inside(&d, shadow_of(&d, "host"), "t");
    let p = path_of(&d, t, true);
    assert_eq!(names(&p), ["t", "inner", "#fragment", "host", "body", "html", "#document"]);
    let adjusted: Vec<Option<&str>> = p.iter().map(|e| e.1.as_deref()).collect();
    assert_eq!(adjusted, [Some("t"), None, None, Some("host"), None, None, None], "outside the shadow tree the target is the host");
    // composed가 아니면 shadow root에서 끝난다
    let p = path_of(&d, t, false);
    assert_eq!(names(&p), ["t", "inner", "#fragment"]);
}

#[test]
fn closed_roots_and_slotted_content_are_marked_in_the_path() {
    let d = doc("<body><div id=host><template shadowrootmode=closed><section id=sec><slot id=sl></slot></section></template><b id=lb>x</b></div></body>");
    let sr = shadow_of(&d, "host");
    let p = path_of(&d, by_id(&d, "lb"), false);
    // 슬롯에 배정된 노드의 경로는 슬롯과 shadow tree를 지나 host로 간다(composed가 아니어도: 처음 대상의 루트가 아니기 때문이다)
    assert_eq!(names(&p), ["lb", "sl", "sec", "#fragment", "host", "body", "html", "#document"]);
    assert!(p.iter().skip(1).all(|e| e.1.is_none()), "the target stays the light node everywhere");
    assert!(p[1].3, "the slot sits in a closed tree");
    assert!(p[3].2, "the closed shadow root is marked");
    let _ = sr;
    // 열린 root는 표시가 없다
    let d = doc("<body><div id=host><template shadowrootmode=open><i id=i></i></template></div></body>");
    let p = path_of(&d, inside(&d, shadow_of(&d, "host"), "i"), true);
    assert!(p.iter().all(|e| !e.2 && !e.3));
}

#[test]
fn nested_trees_retarget_one_level_at_a_time() {
    let d = doc("<body><x-a id=a><template shadowrootmode=open><x-b id=b><template shadowrootmode=open><i id=t></i></template></x-b></template></x-a></body>");
    let a = shadow_of(&d, "a");
    let b = d.shadow_root(inside(&d, a, "b")).unwrap();
    let t = inside(&d, b, "t");
    let p = path_of(&d, t, true);
    assert_eq!(names(&p), ["t", "#fragment", "b", "#fragment", "a", "body", "html", "#document"]);
    let adjusted: Vec<Option<&str>> = p.iter().map(|e| e.1.as_deref()).collect();
    assert_eq!(adjusted, [Some("t"), None, Some("b"), None, Some("a"), None, None, None]);
}

#[test]
fn a_detached_tree_has_a_path_that_ends_at_its_root() {
    let mut d = doc("<body></body>");
    let host = el(&mut d, "div");
    let sr = d.attach_shadow(host, OPEN).unwrap();
    let c = el(&mut d, "span");
    d.append_child(sr, c).unwrap();
    assert_eq!(d.event_path(c, true).len(), 3, "span, shadow root, detached host");
    assert_eq!(d.event_path(c, false).len(), 2);
}

#[test]
fn shadow_including_traversal_visits_the_shadow_tree_before_light_children() {
    let d = doc("<body><x-a id=a><template shadowrootmode=open><i id=s></i></template><b id=l></b></x-a><u id=after></u></body>");
    let a = by_id(&d, "a");
    let seen = ids(&d, &d.shadow_including_descendants(a).collect::<Vec<_>>());
    assert_eq!(seen, ["s", "l"]);
    let seen = ids(&d, &d.shadow_including_descendants(d.body().unwrap()).collect::<Vec<_>>());
    assert_eq!(seen, ["a", "s", "l", "after"]);
}
