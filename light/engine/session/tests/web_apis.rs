//! Web Storage·history·location·URL·인코딩·난수·console. 근거: WHATWG HTML 12.2·7.4·7.5, WHATWG URL, Encoding, Infra.
mod common;
use common::*;
use tabripple_read_session::{Limits, NavRequest, SessionConfig};

#[test]
fn storage_basics_order_conversion_and_isolation() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "localStorage.setItem('b', 2); localStorage.a = 'x'; localStorage['c d'] = null; [localStorage.length, localStorage.key(0), localStorage.key(1), localStorage.key(2), String(localStorage.key(3)), localStorage.getItem('b'), typeof localStorage.getItem('b'), localStorage.c_d, String(localStorage.getItem('zz'))].join()"), "3,b,a,c d,null,2,string,,null");
    assert_eq!(run(&mut s, "localStorage['c d'] + ',' + Object.keys(localStorage).join('|') + ',' + ('a' in localStorage) + ',' + ('zz' in localStorage)"), "null,b|a|c d,true,false");
    // 프로토타입 멤버가 이름 있는 속성보다 앞선다
    assert_eq!(run(&mut s, "localStorage.setItem('length', 'L'); [localStorage.length, localStorage.getItem('length')].join()"), "4,L");
    assert_eq!(run(&mut s, "delete localStorage.a; localStorage.removeItem('b'); sessionStorage.s = '1'; [localStorage.length, sessionStorage.length, String(localStorage.getItem('s')), Object.prototype.toString.call(localStorage), localStorage === localStorage, localStorage instanceof Storage].join()"), "2,1,null,[object Storage],true,true");
    assert_eq!(run(&mut s, "localStorage.clear(); sessionStorage.s = '2'; [localStorage.length, sessionStorage.s].join()"), "0,2");
    assert_eq!(run(&mut s, "try { localStorage.setItem('only-key'); 'no' } catch (e) { e.constructor.name }"), "TypeError");
}

#[test]
fn storage_quota_and_origin_isolation() {
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_storage_units: 1000, ..Default::default() }, ..Default::default() });
    assert_eq!(run(&mut s, "localStorage.setItem('k', 'x'.repeat(900)); localStorage.length"), "1");
    assert_eq!(run(&mut s, "try { localStorage.setItem('k2', 'y'.repeat(200)); 'no' } catch (e) { e.name + ':' + e.code }"), "QuotaExceededError:22");
    // 덮어써서 줄이면 다시 들어간다
    assert_eq!(run(&mut s, "localStorage.setItem('k', 'z'); localStorage.setItem('k2', 'y'.repeat(200)); localStorage.length"), "2");
    // 불투명 origin의 문서에서는 저장소를 쓸 수 없다
    let mut o = common::session_with("<!doctype html><p>x", SessionConfig { virtual_time: true, ..Default::default() });
    let _ = &mut o;
    let mut data = tabripple_read_session::Session::from_html("data:text/html,hi", "<p>x", SessionConfig { virtual_time: true, ..Default::default() }).unwrap();
    assert_eq!(run(&mut data, "try { localStorage; 'no' } catch (e) { e.name }"), "SecurityError");
}

#[test]
fn storage_survives_document_replacement_only_through_a_shared_store_per_origin() {
    use std::{cell::RefCell, rc::Rc};
    let store = Rc::new(RefCell::new(tabripple_read_session::StorageStore::default()));
    let cfg = || SessionConfig { virtual_time: true, ..Default::default() };
    let doc = || tabripple_read_model_doc();
    common::session("<p>"); // 런타임을 만든다
    let mut a = tabripple_read_session::Session::with_storage("https://a.test/", doc(), cfg(), store.clone()).unwrap();
    run(&mut a, "localStorage.k = 'v'; sessionStorage.s = 'w'");
    let mut b = tabripple_read_session::Session::with_storage("https://a.test/other", doc(), cfg(), store.clone()).unwrap();
    assert_eq!(run(&mut b, "localStorage.k + sessionStorage.s"), "vw");
    let mut c = tabripple_read_session::Session::with_storage("https://c.test/", doc(), cfg(), store.clone()).unwrap();
    assert_eq!(run(&mut c, "String(localStorage.k) + localStorage.length"), "undefined0");
    // 저장소를 넘기지 않은 세션은 서로 아무것도 공유하지 않는다
    let mut d = common::session("<p>");
    assert_eq!(run(&mut d, "String(localStorage.getItem('k'))"), "null");
}

fn tabripple_read_model_doc() -> tabripple_read_model::dom::Document {
    tabripple_read_model::parse::parse_html("<p>x").document
}

#[test]
fn history_push_replace_traverse_and_popstate() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "[history.length, String(history.state), history.scrollRestoration].join()"), "1,null,auto");
    assert_eq!(run(&mut s, "history.pushState({n: 1}, '', '/a?x=1#frag'); history.pushState({n: 2}, '', 'b'); [history.length, history.state.n, location.href, location.pathname, location.search, location.hash].join()"), "3,2,https://example.test/b,/b,,");
    assert_eq!(run(&mut s, "history.replaceState({n: 3}, '', '/c'); [history.length, history.state.n, location.pathname].join()"), "3,3,/c");
    // 복제된 상태: 원본을 바꿔도 영향받지 않고 함수는 복제할 수 없다
    assert_eq!(run(&mut s, "var o = {a: [1]}; history.replaceState(o, ''); o.a.push(2); [history.state.a.length, history.state !== o].join()"), "1,true");
    assert_eq!(run(&mut s, "try { history.pushState({f: function(){}}, ''); 'no' } catch (e) { e.name + ':' + e.code }"), "DataCloneError:25");
    assert_eq!(run(&mut s, "try { history.pushState(null, '', 'https://other.test/x'); 'no' } catch (e) { e.name + ':' + e.code }"), "SecurityError:18");
    assert_eq!(run(&mut s, "try { history.pushState(null, '', 'http://example.test/x'); 'no' } catch (e) { e.name }"), "SecurityError");
    run(&mut s, "globalThis.log = []; addEventListener('popstate', function(e){ log.push('pop:' + JSON.stringify(e.state) + ':' + location.pathname + ':' + history.state?.n); }); addEventListener('hashchange', function(e){ log.push('hash:' + e.oldURL.split('/').pop() + '>' + e.newURL.split('/').pop()); }); history.back();");
    // 이동은 task로 일어난다: 스크립트 안에서는 아직 그대로
    assert_eq!(run(&mut s, "location.pathname"), "/c");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "log.join()"), "pop:{\"n\":1}:/a:1");
}

#[test]
fn history_go_zero_reloads_and_out_of_range_is_ignored() {
    let mut s = session(PAGE);
    run(&mut s, "history.go(5); history.go(-5); history.forward();");
    settle(&mut s, 10);
    assert_eq!(s.take_navigation(), None);
    run(&mut s, "history.go(0);");
    assert_eq!(s.take_navigation(), Some(NavRequest { url: "https://example.test/dir/page.html?q=1".into(), replace: true, reload: true, traverse: None, post: None }));
}

#[test]
fn location_assignment_requests_navigation_and_fragment_changes_stay_in_document() {
    let mut s = session(PAGE);
    run(&mut s, "location.hash = 'sec'; globalThis.log = []; addEventListener('hashchange', function(e){ log.push(e.newURL.split('#')[1]); }); addEventListener('popstate', function(){ log.push('pop'); });");
    assert_eq!(run(&mut s, "[location.hash, location.href, history.length].join()"), "#sec,https://example.test/dir/page.html?q=1#sec,2");
    assert_eq!(s.take_navigation(), None);
    run(&mut s, "location.hash = '#two'; location.hash = '#two';");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "log.join()"), "pop,sec,pop,two");
    // 문서를 떠나는 이동은 요청으로만 남는다(실제 로딩은 4단계)
    run(&mut s, "location.href = '/next?a=1'");
    assert_eq!(s.take_navigation(), Some(NavRequest { url: "https://example.test/next?a=1".into(), replace: false, reload: false, traverse: None, post: None }));
    run(&mut s, "location.replace('other')");
    assert_eq!(s.take_navigation().map(|n| (n.url, n.replace)), Some(("https://example.test/dir/other".into(), true)));
    // 문서는 아직 그대로다
    assert_eq!(run(&mut s, "location.pathname"), "/dir/page.html");
    assert_eq!(run(&mut s, "try { location.href = 'http://[bad'; 'no' } catch (e) { e.name }"), "SyntaxError");
    run(&mut s, "location.reload()");
    assert!(s.take_navigation().is_some_and(|n| n.reload));
}

#[test]
fn url_and_search_params() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var u = new URL('../x/y?a=1&b=2#h', 'https://user:pw@ex.test:8080/p/q/r'); [u.href, u.origin, u.protocol, u.username, u.host, u.hostname, u.port, u.pathname, u.search, u.hash].join(' ')"), "https://user:pw@ex.test:8080/p/x/y?a=1&b=2#h https://ex.test:8080 https: user ex.test:8080 ex.test 8080 /p/x/y ?a=1&b=2 #h");
    assert_eq!(run(&mut s, "u.searchParams.append('c', 'd e&f'); u.searchParams.set('a', '9'); u.searchParams.delete('b'); u.hash = ''; u.pathname = '/z'; u.port = ''; u.href"), "https://user:pw@ex.test/z?a=9&c=d+e%26f");
    assert_eq!(run(&mut s, "u.search = '?q=1'; [u.searchParams.get('q'), String(u.searchParams.get('a')), u.searchParams.toString()].join()"), "1,null,q=1");
    assert_eq!(run(&mut s, "[URL.canParse('nope'), URL.canParse('/x', 'http://a.test'), String(URL.parse('::')), new URL('HTTP://EX.TEST/%7Efoo/../bar').href].join()"), "false,true,null,http://ex.test/bar");
    assert_eq!(run(&mut s, "try { new URL('/rel'); 'no' } catch (e) { e.constructor.name + ':' + e.message }"), "TypeError:Failed to construct 'URL': Invalid URL");
    assert_eq!(run(&mut s, "var p = new URLSearchParams('a=1&b=%E2%9C%93&a=2&c'); [p.getAll('a').join('+'), p.get('b'), p.get('c') === '', p.has('a'), p.has('a', '3'), p.size, p.toString()].join()"), "1+2,\u{2713},true,true,false,4,a=1&b=%E2%9C%93&a=2&c=");
    assert_eq!(run(&mut s, "p.sort(); [...p.keys()].join() + '|' + [...p].map(e => e.join('=')).join('&')"), "a,a,b,c|a=1&a=2&b=\u{2713}&c=");
    assert_eq!(run(&mut s, "new URLSearchParams({x: '1', y: '2'}).toString() + new URLSearchParams([['k', 'v']]).toString() + new URLSearchParams('?z=1').get('z')"), "x=1&y=2k=v1");
    assert_eq!(run(&mut s, "try { new URLSearchParams([['only']]); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "String(document.createElement('a') instanceof HTMLAnchorElement) + String(String(new URL('https://a.test/')) === 'https://a.test/')"), "truetrue");
}

#[test]
fn encoding_base64_random_clone_and_console() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var enc = new TextEncoder().encode('h\u{ac00}\u{1f600}'); [enc.length, new TextDecoder().decode(enc), new TextDecoder('utf8').encoding].join()"), "8,h\u{ac00}\u{1f600},utf-8");
    assert_eq!(run(&mut s, "var dst = new Uint8Array(4); var r = new TextEncoder().encodeInto('a\u{ac00}\u{ac00}', dst); [r.read, r.written].join()"), "2,4");
    assert_eq!(run(&mut s, "try { new TextDecoder('euc-kr'); 'no' } catch (e) { e.constructor.name }"), "RangeError");
    assert_eq!(run(&mut s, "try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xff, 0xfe])); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "[btoa('hello'), atob('aGVsbG8='), atob(' aGVs bG8 '), btoa(''), btoa('\\xff\\xfe')].join()"), "aGVsbG8=,hello,hello,,//4=");
    assert_eq!(run(&mut s, "try { btoa('\u{ac00}'); 'no' } catch (e) { e.name }"), "InvalidCharacterError");
    assert_eq!(run(&mut s, "try { atob('a'); 'no' } catch (e) { e.name }"), "InvalidCharacterError");
    assert_eq!(run(&mut s, "var a = crypto.getRandomValues(new Uint32Array(8)); var b = crypto.getRandomValues(new Uint32Array(8)); String(a.some(function(x, i){ return x !== b[i]; })) + /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID())"), "truetrue");
    assert_eq!(run(&mut s, "try { crypto.getRandomValues(new Float32Array(1)); 'no' } catch (e) { e.name }"), "TypeMismatchError");
    assert_eq!(run(&mut s, "var c = structuredClone({d: new Date(0), m: new Map([[1, 2]]), a: [1, {b: 2}]}); [c.d.getTime(), c.m.get(1), c.a[1].b].join()"), "0,2,2");
    assert_eq!(run(&mut s, "try { structuredClone(function(){}); 'no' } catch (e) { e.name }"), "DataCloneError");
    run(&mut s, "console.log('a', 1, {x: 1}); console.error(new Error('e1').message); console.warn('w'); console.assert(false, 'nope');");
    let c = s.console();
    assert_eq!(c.iter().map(|e| format!("{}:{}", e.level, e.text)).collect::<Vec<_>>(), vec!["log:a 1 {\"x\":1}", "error:e1", "warn:w", "error:Assertion failed: nope"]);
}

#[test]
fn globals_and_navigator() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "[navigator.userAgent, navigator.webdriver, typeof performance.now(), performance.timeOrigin > 0, window.name === '', innerWidth, typeof Deno, typeof IndexedDB, typeof indexedDB, typeof Worker, typeof WebSocket, typeof document.cookie].join()"), "TabRippleLight/1.0,true,number,true,true,1280,undefined,undefined,undefined,undefined,undefined,string");
    assert_eq!(run(&mut s, "[Object.getPrototypeOf(window) === Window.prototype, window instanceof EventTarget, Object.prototype.toString.call(window), self === window, top === window].join()"), "true,true,[object Window],true,true");
    // 전역 인터페이스 객체는 쓰기·설정 가능하고 열거되지 않는다
    assert_eq!(run(&mut s, "var d = Object.getOwnPropertyDescriptor(globalThis, 'Node'); [d.writable, d.configurable, d.enumerable].join()"), "true,true,false");
    // 인터페이스 멤버는 열거 가능, 상수는 읽기 전용
    assert_eq!(run(&mut s, "var m = Object.getOwnPropertyDescriptor(Node.prototype, 'appendChild'); var k = Object.getOwnPropertyDescriptor(Node, 'ELEMENT_NODE'); [m.enumerable, m.writable, k.writable, k.enumerable, Node.ELEMENT_NODE, Node.prototype.DOCUMENT_NODE].join()"), "true,true,false,true,1,9");
    // 페이지가 내장을 바꿔도 환경은 영향받지 않는다
    assert_eq!(run(&mut s, "Array.prototype.map = function(){ throw new Error('tampered'); }; Object.defineProperty = function(){ throw new Error('tampered'); }; document.body.innerHTML = '<p>ok</p>'; [document.querySelectorAll('p').length, document.body.children.length].join()"), "1,1");
}
