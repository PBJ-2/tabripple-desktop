//! 문서 로더 시험: 파서와 스크립트 실행의 순서. 근거: WHATWG HTML 4.12.1(스크립트 실행 방식), 13.2.6.4(파서가 스크립트에서 멈춤),
//! 7(문서 준비 상태, DOMContentLoaded·load), 4.12.1.? document.write의 삽입 지점.
mod common;
mod site;
use site::*;

const BASE: &str = "https://a.test";

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

/// 모든 스크립트가 `L.push(...)`로 순서를 남기는 페이지 머리.
const LOG: &str = "<script>var L=[];function mark(n){L.push(n+':'+document.readyState);}\
                   document.addEventListener('DOMContentLoaded',function(){mark('DCL');});\
                   window.addEventListener('load',function(){mark('load');});\
                   document.addEventListener('readystatechange',function(){L.push('rs:'+document.readyState);});</script>";

#[test]
fn a_simple_page_is_loaded_parsed_and_extracted() {
    let site = Site::routes(vec![("/", Box::new(|| page("<h1>Hello</h1><p id=o></p><script>document.getElementById('o').textContent='computed:'+(6*7);</script>")))]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(out.status, 200);
    assert_eq!(out.url.as_str(), "https://a.test/");
    assert!(out.completion.load_fired);
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 10_000, snapshot: false, snapshot_max_bytes: 1000 });
    assert_eq!(ex.title, "t");
    assert!(ex.text.text.contains("Hello") && ex.text.text.contains("computed:42"), "{}", ex.text.text);
    assert_eq!(eval(&mut out, "document.readyState"), "complete");
    // 서버가 본 요청: 이 엔진이 자기 이름으로 왔다
    let req = &site.requests()[0];
    assert!(req.header("user-agent").unwrap().contains("TabRippleLight") && !req.header("user-agent").unwrap().contains("Chrome"));
    assert!(req.credentials, "a document request may carry the user's cookies");
}

#[test]
fn parser_blocking_scripts_pause_the_parser_and_resume_after_running() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(&format!(
                    "{LOG}<p id=before></p><script>L.push('inline1');</script><script src=/slow.js></script><p id=after></p><script>L.push('inline2:'+(document.getElementById('after')!==null));</script>"
                ))
            }),
        ),
        ("/slow.js", Box::new(|| slow(js("L.push('slow:after-element='+(document.getElementById('after')!==null)+',before-element='+(document.getElementById('before')!==null));"), 60))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 파서 차단 스크립트가 도는 동안 뒤의 요소는 아직 파싱되지 않았다(문서 전체를 먼저 파싱하고 일괄 실행하지 않는다)
    assert_eq!(eval(&mut out, "L.filter(function(x){return !/^rs:|DCL|load/.test(x);}).join('|')"), "inline1|slow:after-element=false,before-element=true|inline2:true");
}

#[test]
fn async_defer_and_blocking_scripts_use_their_own_ready_queues() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(&format!(
                    "{LOG}<script async src=/async-slow.js></script><script defer src=/defer1-slow.js></script><script defer src=/defer2-fast.js></script>\
                     <script src=/block.js></script><script>mark('inline');</script>"
                ))
            }),
        ),
        ("/async-slow.js", Box::new(|| slow(js("mark('async');"), 120))),
        ("/defer1-slow.js", Box::new(|| slow(js("mark('defer1');"), 60))),
        ("/defer2-fast.js", Box::new(|| js("mark('defer2');"))),
        ("/block.js", Box::new(|| js("mark('block');"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 파서 차단·인라인은 읽는 중에, defer는 파싱이 끝난 뒤 문서 순서로(먼저 도착한 두 번째가 기다린다) DOMContentLoaded 전에,
    // async는 준비되는 대로(여기서는 가장 늦게 도착) DOMContentLoaded 뒤 load 전에 돈다
    let log = eval(&mut out, "L.join('|')");
    let want = "block:loading|inline:loading|rs:interactive|defer1:interactive|defer2:interactive|DCL:interactive|async:interactive|rs:complete|load:complete";
    assert_eq!(log, want, "{log}");
}

#[test]
fn an_async_script_runs_as_soon_as_it_is_ready_even_while_the_parser_waits_for_a_blocking_script() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page(&format!("{LOG}<script async src=/fast-async.js></script><script src=/slow-block.js></script><script>mark('inline');</script>")))),
        ("/fast-async.js", Box::new(|| js("mark('async');"))),
        ("/slow-block.js", Box::new(|| slow(js("mark('block');"), 100))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let log = eval(&mut out, "L.filter(function(x){return !/^rs:|^DCL:|^load:/.test(x);}).join('|')");
    assert_eq!(log, "async:loading|block:loading|inline:loading");
}

#[test]
fn module_scripts_are_deferred_and_run_in_document_order_with_defer_scripts() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(&format!(
                    "{LOG}<script type=module src=/m1.js></script><script defer src=/d1.js></script>\
                     <script type=module>import {{ v }} from './dep.js'; mark('inline-module:'+v+':'+(document.currentScript===null)+':'+import.meta.url);</script>\
                     <script>mark('classic');</script>"
                ))
            }),
        ),
        ("/m1.js", Box::new(|| slow(js("import './dep.js'; mark('m1:'+typeof import.meta.url);"), 50))),
        ("/d1.js", Box::new(|| js("mark('d1');"))),
        ("/dep.js", Box::new(|| js("export const v = 'dep'; mark('dep');"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let log = eval(&mut out, "L.join('|')");
    // 모듈은 defer처럼 파싱 뒤에, 문서 순서(m1, d1, 인라인 모듈)로, 의존 모듈이 먼저 평가된다. 모듈 맵은 같은 주소를 한 번만 평가한다.
    assert!(log.starts_with("classic:loading|rs:interactive|dep:interactive|m1:string:interactive|d1:interactive|inline-module:dep:true:https://a.test/:interactive"), "an inline module's import.meta.url is the document base URL: {log}");
    assert!(log.contains("|DCL:interactive|"), "{log}");
    assert_eq!(log.matches("dep:").count() - log.matches("inline-module:dep").count(), 1, "the shared dependency is evaluated once: {log}");
}

#[test]
fn module_features_dynamic_import_top_level_await_and_json_import() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<p id=o></p><script type=module>const a = await import('./lazy.js'); await new Promise(r => setTimeout(r, 5)); \
                     document.getElementById('o').textContent = a.name + ':' + (await import('./lazy.js')).name + ':' + typeof a.default;</script>",
                )
            }),
        ),
        ("/lazy.js", Box::new(|| js("export const name = 'lazy'; export default 1;"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "document.getElementById('o').textContent"), "lazy:lazy:number");
    // 같은 모듈을 두 번 import해도 한 번만 가져온다
    assert_eq!(site.find("GET", "/lazy.js").len(), 1);
}

#[test]
fn module_errors_are_reported_and_do_not_fail_the_read() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>window.E=[];document.addEventListener('error',function(e){E.push(e.target.getAttribute('src'));},true);</script><p id=o>ok</p><script type=module src=/bad.js></script><script type=module>import 'react';</script><script type=module src=/html.js></script><script type=module>throw new Error('boom');</script>"))),
        ("/bad.js", Box::new(|| resp(500, &[("content-type", "text/javascript")], "x"))),
        ("/html.js", Box::new(|| html("<p>not js</p>"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert!(out.completion.load_fired);
    // 가져오기에 실패한 외부 모듈과 JS가 아닌 MIME은 error 이벤트, 풀 수 없는 bare specifier와 던진 예외는 오류 보고
    // (인라인 모듈 `import 'react'`도 그래프를 만들지 못해 error 이벤트를 받는다: src가 없는 요소)
    assert_eq!(eval(&mut out, "E.filter(Boolean).sort().join() + ':' + E.length"), "/bad.js,/html.js:3");
    let errs: Vec<String> = out.script_errors().iter().map(|e| e.message.clone()).collect();
    assert!(errs.iter().any(|m| m.contains("boom")), "{errs:?}");
    assert!(errs.iter().any(|m| m.contains("react")), "{errs:?}");
    assert_eq!(eval(&mut out, "document.getElementById('o').textContent"), "ok");
}

// ---- document.write

#[test]
fn document_write_inserts_at_the_parser_position_and_written_scripts_run_in_place() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<p id=a>a</p><script>document.write('<p id=w1>w1</p>'); document.write('<script>window.W=(window.W||[]); W.push(\"inner:\"+(document.getElementById(\"w1\")!==null)+(document.getElementById(\"z\")!==null))<\\/script>'); \
                     document.write('<p id=w2>w2</p>');</script><p id=z>z</p><script src=/w.js></script><p id=end>end</p>",
                )
            }),
        ),
        ("/w.js", Box::new(|| js("document.writeln('<i id=fromext>x</i>');"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 쓴 요소는 스크립트 바로 뒤(원래 문서의 z 앞)에 있고, 쓴 스크립트는 그 자리에서 돈다(그때 z는 아직 파싱되지 않았다)
    assert_eq!(eval(&mut out, "Array.from(document.body.children).map(function(e){return e.id||e.tagName;}).join()"), "a,SCRIPT,w1,SCRIPT,w2,z,SCRIPT,fromext,end");
    assert_eq!(eval(&mut out, "W.join()"), "inner:truefalse");
}

#[test]
fn document_write_without_a_parser_insertion_point_fails_visibly() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script defer src=/d.js></script><script async src=/a.js></script><script>window.R=[];window.t=function(n){try{document.write('<b>x</b>');R.push(n+':written');}catch(e){R.push(n+':'+e.name);}};</script>\
                     <script type=module>t('module');</script>",
                )
            }),
        ),
        ("/d.js", Box::new(|| js("t('defer');"))),
        ("/a.js", Box::new(|| slow(js("t('async');"), 60))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    eval(&mut out, "t('after-load');");
    // 삽입 지점이 없으면 표준은 document.open()으로 문서를 비우고 다시 쓰지만, 이 엔진은 성공한 척 붙이지 않고 InvalidStateError로 알린다
    let r = eval(&mut out, "R.sort().join()");
    assert_eq!(r, "after-load:InvalidStateError,async:InvalidStateError,defer:InvalidStateError,module:InvalidStateError", "{r}");
    assert_eq!(eval(&mut out, "document.getElementsByTagName('b').length"), "0", "nothing may be appended to the finished document");
}

#[test]
fn document_write_runs_a_written_inline_script_before_write_returns_and_follows_the_nesting_rules() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script>window.W=[]; \
                     document.write('<script>W.push(\"A\")<\\/script>'); W.push('B'); \
                     document.write('<p id=p1></p><script>W.push(\"C:\"+(document.getElementById(\"p1\")!==null)+(document.getElementById(\"p2\")!==null))<\\/script><p id=p2></p>'); \
                     W.push('D:'+(document.getElementById('p2')!==null)); \
                     document.write('<script>W.push(\"N1\"); document.write(\"<script>W.push(\\\\\"N2\\\\\")<\\\\/script>\"); W.push(\"N3\")<\\/script>'); W.push('E'); \
                     document.write('<script src=/w.js><\\/script><p id=pw></p>'); W.push('after-external-write');</script><p id=z></p>",
                )
            }),
        ),
        ("/w.js", Box::new(|| js("W.push('w.js:'+(document.getElementById('pw')!==null)+(document.getElementById('z')!==null));"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 쓴 인라인 스크립트(중첩 포함)는 write()가 돌아오기 전에 돈다. 쓴 글자 안의 스크립트가 도는 동안 그 뒤의 쓴 글자는 아직 파싱되지 않았고(C),
    // write()가 돌아오면 쓴 글자는 모두 파싱돼 있다(D). 파서를 막는 외부 스크립트는 write()가 돌아온 뒤에 돌고, 그때 쓴 글자의 나머지와 원 문서의 나머지는 아직이다
    assert_eq!(eval(&mut out, "W.join('|')"), "A|B|C:truefalse|D:true|N1|N2|N3|E|after-external-write|w.js:falsefalse");
    assert_eq!(eval(&mut out, "document.getElementById('pw')!==null && document.getElementById('z')!==null"), "true", "the parser resumes after the external script");
}

/// HTML "document.write() steps": 파서를 막는 외부 스크립트(pending parsing-blocking script)가 있는 동안은 뒤이은 write가 입력에 쌓이기만 하고 파싱되지 않는다.
#[test]
fn a_later_document_write_waits_for_a_parser_blocking_external_script_from_an_earlier_write() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script>window.W=[]; \
                     document.write('<script src=/w.js><\\/script><p id=pw></p>'); \
                     document.write('<script>W.push(\"second:\"+(document.getElementById(\"pw\")!==null)+(document.getElementById(\"p3\")!==null))<\\/script><p id=p3></p>'); \
                     W.push('outer-end');</script><p id=z></p>",
                )
            }),
        ),
        ("/w.js", Box::new(|| js("W.push('w.js:'+(document.getElementById('pw')!==null)+(document.getElementById('p3')!==null)+(document.getElementById('z')!==null)+':'+document.getElementsByTagName('script').length);"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 바깥 스크립트가 끝나고, 외부 스크립트가 돌고(쓴 글자의 나머지·둘째 write의 DOM·원 문서의 나머지는 아직 없다), 그다음에야 둘째 write의 인라인 스크립트가 돈다
    assert_eq!(eval(&mut out, "W.join('|')"), "outer-end|w.js:falsefalsefalse:2|second:truefalse");
    assert_eq!(eval(&mut out, "Array.from(document.body.children).map(function(e){return e.id||e.tagName;}).join()"), "SCRIPT,SCRIPT,pw,SCRIPT,p3,z");
}

// ---- 동적 스크립트

#[test]
fn a_connected_script_that_has_not_started_is_prepared_when_src_or_children_arrive() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script>window.R=[]; \
                     var a=document.createElement('script'); document.body.appendChild(a); a.src='/late.js'; \
                     var b=document.createElement('script'); document.body.appendChild(b); b.text='R.push(\"text\")'; R.push('after-text'); \
                     var c=document.createElement('script'); document.body.appendChild(c); c.appendChild(document.createTextNode('R.push(\"child\")')); R.push('after-child'); \
                     var d=document.createElement('script'); d.text='R.push(\"detached\")'; \
                     var e=document.createElement('script'); e.src='/e.js'; document.body.appendChild(e); \
                     b.text='R.push(\"again\")'; a.setAttribute('src','/never.js');</script>",
                )
            }),
        ),
        ("/late.js", Box::new(|| js("R.push('late');"))),
        ("/e.js", Box::new(|| js("R.push('e');"))),
        ("/never.js", Box::new(|| js("R.push('never');"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 연결된 시작 전 script 요소는 src가 처음 생기거나 자식이 들어오면 준비된다(자식은 대입 안에서 곧바로 실행). 이미 시작한 것과 연결되지 않은 것은 돌지 않는다
    assert_eq!(eval(&mut out, "R.slice(0, 4).join()"), "text,after-text,child,after-child");
    assert_eq!(eval(&mut out, "R.slice(4).sort().join()"), "e,late");
    assert!(site.find("GET", "/never.js").is_empty());
}

/// HTML의 script attribute change steps: 연결된 요소의 `src`가 null이 아닌 값으로 정해지면 준비한다. 처음 생기는 경우만이 아니다.
#[test]
fn changing_an_existing_src_on_a_connected_unstarted_script_prepares_it() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script>window.R=[]; \
                     var s=document.createElement('script'); s.type='text/plain'; s.src='/first.js'; document.body.appendChild(s); \
                     s.type='text/javascript'; s.setAttribute('src','/second.js'); \
                     var t=document.createElement('script'); t.type='text/plain'; t.src='/t1.js'; document.body.appendChild(t); \
                     t.type='text/javascript'; t.removeAttribute('src'); R.push('removed-no-run');</script>",
                )
            }),
        ),
        ("/first.js", Box::new(|| js("R.push('first');"))),
        ("/second.js", Box::new(|| js("R.push('second');"))),
        ("/t1.js", Box::new(|| js("R.push('t1');"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "R.join()"), "removed-no-run,second");
    assert!(site.find("GET", "/first.js").is_empty() && site.find("GET", "/t1.js").is_empty());
}

#[test]
fn dynamically_inserted_scripts_inline_run_synchronously_external_async_by_default_ordered_when_async_is_false() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(&format!(
                    "{LOG}<script>\
                     var s1=document.createElement('script'); s1.text='L.push(\"inline-dyn\")'; document.head.appendChild(s1); L.push('after-append');\
                     function ext(n){{var s=document.createElement('script'); s.src='/'+n+'.js'; return s;}}\
                     var a=ext('slowa'); document.head.appendChild(a);\
                     var o1=ext('slowo'); o1.async=false; var o2=ext('fasto'); o2.async=false; document.head.appendChild(o1); document.head.appendChild(o2);\
                     var f=ext('fastb'); f.onload=function(){{L.push('onload:fastb:'+(document.currentScript===null));}}; document.head.appendChild(f);\
                     var bad=ext('missing'); bad.onerror=function(){{L.push('onerror:missing');}}; document.head.appendChild(bad);\
                     </script>"
                ))
            }),
        ),
        ("/slowa.js", Box::new(|| slow(js("L.push('slowa');"), 90))),
        ("/slowo.js", Box::new(|| slow(js("L.push('slowo');"), 60))),
        ("/fasto.js", Box::new(|| js("L.push('fasto');"))),
        ("/fastb.js", Box::new(|| js("L.push('fastb:'+(document.currentScript&&document.currentScript.src.slice(-9)));"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let log = eval(&mut out, "L.filter(function(x){return !/^rs:|DCL|^load/.test(x);}).join('|')");
    // 인라인은 appendChild 안에서 곧바로, 외부는 준비되는 대로(async 기본), async=false인 둘은 만든 순서(느린 slowo가 먼저)로 돈다
    // load 이벤트는 불러오는 스크립트가 모두 끝난 뒤에 나간다
    assert!(log.starts_with("inline-dyn|after-append|"), "{log}");
    let pos = |k: &str| log.find(k).unwrap_or_else(|| panic!("{k} missing in {log}"));
    assert!(pos("slowo") < pos("fasto"), "{log}");
    assert!(pos("fastb:/fastb.js") < pos("slowo"), "{log}");
    assert!(pos("onload:fastb:true") > pos("fastb:/fastb.js"), "{log}");
    assert!(log.contains("onerror:missing"), "{log}");
    let full = eval(&mut out, "L.join('|')");
    assert!(full.rfind("load:complete").unwrap() > full.find("slowa").unwrap(), "load waits for the slowest dynamic script: {full}");
}

#[test]
fn script_elements_run_once_and_unknown_types_and_nomodule_are_skipped() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<script>window.N=0;</script><script type='text/plain'>N+=100</script><script type='application/json'>{}</script><script nomodule>N+=1000</script>\
                 <script type='text/javascript'>N++;</script><script type='module'>N+=10;</script><script>var s=document.querySelector('script'); var c=s.cloneNode(true); document.body.appendChild(c); document.body.appendChild(s);</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 알 수 없는 종류와 nomodule(모듈을 지원하므로)은 실행하지 않고, 이미 시작한 스크립트는 다시 이동·복제해도 다시 돌지 않는다
    assert_eq!(eval(&mut out, "String(N)"), "11");
}

#[test]
fn a_script_error_is_reported_and_later_scripts_still_run() {
    let site = Site::routes(vec![("/", Box::new(|| page("<script>window.E=[];window.addEventListener('error',function(e){E.push(e.message);});</script><script>throw new Error('first')</script><script>nonexistent_fn()</script><script>E.push('third ran');</script>")))]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let e = eval(&mut out, "E.join('|')");
    assert!(e.contains("first") && e.contains("nonexistent_fn") && e.ends_with("third ran"), "{e}");
    assert!(out.script_errors().len() >= 2);
}

// ---- 스크립트 MIME 차단(Fetch "blocked due to its MIME type"·nosniff)

#[test]
fn script_responses_with_blocked_mime_types_or_nosniff_are_not_executed() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        let with = |ct: &'static str, extra: &[(&str, &str)], body: &str| {
            let mut h = vec![("content-type", ct)];
            h.extend_from_slice(extra);
            resp(200, &h, body)
        };
        match u {
            "https://a.test/" => page(
                "<script>window.N=[];window.E=[];document.addEventListener('error',function(e){E.push(e.target.getAttribute('src'));},true);</script>\
                 <script src=/img.js></script><script src=/csv.js></script><script src=/audio.js></script><script src=/plain-ok.js></script>\
                 <script src=/nosniff-bad.js></script><script crossorigin src=https://b.test/nosniff-cors.js></script>\
                 <script src=https://b.test/nosniff-nocors.js></script><script src=https://b.test/nosniff-ok.js></script>\
                 <script src=https://b.test/image-nocors.js></script><script type=module src=/vid.js></script>",
            ),
            // image/*·audio/*·video/*·text/csv는 nosniff가 없어도 항상 막힌다(고전 스크립트도)
            "https://a.test/img.js" => with("image/png", &[], "N.push('img')"),
            "https://a.test/csv.js" => with("text/csv", &[], "N.push('csv')"),
            "https://a.test/audio.js" => with("audio/mpeg", &[], "N.push('audio')"),
            "https://a.test/vid.js" => with("video/mp4", &[], "N.push('vid')"),
            "https://b.test/image-nocors.js" => with("image/gif", &[], "N.push('image-nocors')"),
            // nosniff는 JavaScript MIME이 아니면 막는다. CORS 응답 필터가 헤더를 지우기 전의 내부 응답으로 판단한다
            "https://a.test/plain-ok.js" => with("text/plain", &[], "N.push('plain-ok')"),
            "https://a.test/nosniff-bad.js" => with("text/plain", &[("x-content-type-options", "nosniff")], "N.push('nosniff-bad')"),
            "https://b.test/nosniff-cors.js" => with("text/plain", &[("x-content-type-options", "nosniff"), ("access-control-allow-origin", "*")], "N.push('nosniff-cors')"),
            "https://b.test/nosniff-nocors.js" => with("text/plain", &[("x-content-type-options", "nosniff")], "N.push('nosniff-nocors')"),
            "https://b.test/nosniff-ok.js" => with("text/javascript", &[("x-content-type-options", "nosniff")], "N.push('nosniff-ok')"),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "N.join()"), "plain-ok,nosniff-ok");
    assert_eq!(eval(&mut out, "E.length"), "8", "each blocked script gets an error event");
}

// ---- 모듈의 base URL·가져오기 옵션·JSON 종류

#[test]
fn a_redirected_module_uses_its_final_url_as_base_and_import_meta_url_but_the_map_keeps_the_request_url() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script type=module src=/m.js></script><script type=module src=/m.js></script>"))),
        ("/m.js", Box::new(|| redirect(302, "/sub/real.js"))),
        ("/sub/real.js", Box::new(|| js("import {v} from './dep.js'; (window.M ||= []).push(import.meta.url + '|' + v + '|' + import.meta.resolve('./z.js'));"))),
        ("/sub/dep.js", Box::new(|| js("export const v = 'sub';"))),
        ("/dep.js", Box::new(|| js("export const v = 'root';"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 상대 import는 최종 주소 /sub/ 기준이다. 같은 요청 주소의 두 번째 <script>는 같은 모듈이라 다시 평가되지 않는다
    assert_eq!(eval(&mut out, "M.join(';')"), "https://a.test/sub/real.js|sub|https://a.test/sub/z.js");
    assert_eq!(site.find("GET", "/sub/dep.js").len(), 1);
    assert!(site.find("GET", "/dep.js").is_empty(), "the dependency must not be resolved against the request URL");
}

/// HTML의 모듈 맵은 요청 주소가 키다: 서로 다른 두 요청 주소가 같은 주소로 리다이렉트돼도 모듈 레코드·이름 공간은 따로이고 코드는 두 번 돈다.
/// 그래도 base URL과 `import.meta.url`은 응답의 최종 주소다.
#[test]
fn two_request_urls_redirecting_to_the_same_module_stay_distinct_records() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<script type=module>const A = await import('/a.js'); const B = await import('/b.js'); const A2 = await import('/a.js'); const S = await import('/shared.js'); \
                     window.R = [A === B, A.o === B.o, A === A2, A === S, A.dep === B.dep, A.url, B.url, S.url, window.S.length].join('|');</script>",
                )
            }),
        ),
        ("/a.js", Box::new(|| redirect(302, "/shared.js"))),
        ("/b.js", Box::new(|| redirect(302, "/shared.js"))),
        ("/shared.js", Box::new(|| js("import {d} from './dep.js'; export const o = {}; export const dep = d; export const url = import.meta.url; (window.S ||= []).push(import.meta.url);"))),
        ("/dep.js", Box::new(|| js("export const d = {};"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // a·b·직접 요청한 shared는 레코드가 셋이고(이름 공간 모두 다름) 코드는 세 번 돈다. 같은 요청 주소(a 두 번)는 한 레코드다. 의존 모듈(dep)은 요청 주소가 같으니 하나다
    let u = "https://a.test/shared.js";
    assert_eq!(eval(&mut out, "R"), format!("false|false|true|false|true|{u}|{u}|{u}|3"));
}

/// 리다이렉트된 뿌리 모듈의 동적 `import()`도 뿌리의 credentials 옵션을 이어받는다(importer 조회가 요청 주소로 된다).
#[test]
fn a_dynamic_import_from_a_redirected_module_inherits_the_root_credentials() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        let cors = |body: &str| resp(200, &[("content-type", "text/javascript"), ("access-control-allow-origin", "https://a.test"), ("access-control-allow-credentials", "true")], body);
        match u {
            "https://a.test/" => page("<script type=module crossorigin=use-credentials src=/r.js></script>"),
            "https://a.test/r.js" => redirect(302, "/real/r.js"),
            "https://a.test/real/r.js" => js("window.D = []; await import('https://b.test/lazy.js'); const m = await import('./sibling.js'); D.push(m.v);"),
            "https://a.test/real/sibling.js" => js("export const v = 'sibling';"),
            "https://b.test/lazy.js" => cors("D.push('lazy');"),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "D.join()"), "lazy,sibling");
    assert!(site.find("GET", "/lazy.js")[0].credentials, "the lazily imported module takes the redirected root's credentials mode");
}

/// 인라인 모듈은 소스를 고치지 않고 돈다: 해시뱅이 첫 줄에서 유효하고, 첫 줄의 열 번호가 소스 그대로다. `import.meta.url`은 문서 base URL이다.
#[test]
fn an_inline_module_runs_the_source_unchanged_so_a_hashbang_is_valid_and_columns_are_exact() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<script type=module>#!/usr/bin/env node\nwindow.H = import.meta.url;</script>\
                 <script type=module>window.C = (new Error('e')).stack.split('\\n')[1];</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "window.H"), "https://a.test/");
    let c = eval(&mut out, "window.C");
    assert!(c.trim_end_matches(')').ends_with(":1:13"), "`new` starts at column 13 of the first line: {c}");
}

#[test]
fn an_inline_module_uses_the_document_base_url() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                html(
                    "<!doctype html><html><head><base href=\"/base/\"></head><body>\
                     <script type=module>import {w} from './x.js'; window.I = import.meta.url + '|' + w;</script></body></html>",
                )
            }),
        ),
        ("/base/x.js", Box::new(|| js("export const w = 'base-x';"))),
        ("/x.js", Box::new(|| js("export const w = 'doc-x';"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "I"), "https://a.test/base/|base-x");
}

#[test]
fn module_descendants_inherit_the_root_credentials_mode_including_dynamic_imports() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        let cors = |body: &str| resp(200, &[("content-type", "text/javascript"), ("access-control-allow-origin", "https://a.test"), ("access-control-allow-credentials", "true")], body);
        match u {
            "https://a.test/" => page("<script type=module crossorigin=use-credentials src=/root-cred.js></script><script type=module src=/root-plain.js></script>"),
            "https://a.test/root-cred.js" => js("import 'https://b.test/dep-cred.js'; await import('https://b.test/lazy-cred.js');"),
            "https://a.test/root-plain.js" => js("import 'https://b.test/dep-plain.js';"),
            "https://b.test/dep-cred.js" => cors("window.D=(window.D||[]).concat('dep-cred');"),
            "https://b.test/lazy-cred.js" => cors("window.D=(window.D||[]).concat('lazy-cred');"),
            "https://b.test/dep-plain.js" => resp(200, &[("content-type", "text/javascript"), ("access-control-allow-origin", "https://a.test")], "window.D=(window.D||[]).concat('dep-plain');"),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "D.slice().sort().join()"), "dep-cred,dep-plain,lazy-cred");
    for (p, want) in [("/dep-cred.js", true), ("/lazy-cred.js", true), ("/dep-plain.js", false)] {
        let l = &site.find("GET", p)[0];
        assert_eq!(l.credentials, want, "{p}: descendants take the root's credentials mode");
    }
}

#[test]
fn a_static_import_with_type_json_is_fetched_and_evaluated_as_a_json_module() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script type=module>import d from './d.json' with { type: 'json' }; import {k} from './k.js'; window.J = d.v + ':' + k;</script>"))),
        ("/d.json", Box::new(|| resp(200, &[("content-type", "application/json")], "{\"v\":7}"))),
        ("/k.js", Box::new(|| js("import e from './e.json' with { type: 'json' }; export const k = e.name;"))),
        ("/e.json", Box::new(|| resp(200, &[("content-type", "application/json")], "{\"name\":\"nested\"}"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "J"), "7:nested");
    assert_eq!(site.find("GET", "/d.json").len(), 1);
}

#[test]
fn top_level_lexical_declarations_are_shared_between_classic_scripts() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>let counter = 1; const K = 'k'; class C { static v() { return 7; } }</script><script src=/two.js></script><script>window.R = counter + K + C.v() + typeof lib;</script>"))),
        ("/two.js", Box::new(|| js("counter++; var lib = 1;"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "R"), "2k7number");
}

/// 스냅샷은 스크립트가 IDL 속성으로 정한 폼 상태(입력 값, checkedness, selectedness)를 따른다. 근거: HTML 4.10(`value`·`checked`·`selected` 속성은
/// 기본값이고 페이지가 바꾼 지금 상태는 속성에 남지 않는다). 비밀번호 값은 어디에도 나오지 않는다.
#[test]
fn the_snapshot_shows_the_form_state_scripts_set_not_the_default_attributes() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<form><label>Email <input id=e value=default@a.test></label>\
                 <label><input type=checkbox id=c> Agree</label><label><input type=checkbox id=c2 checked> News</label>\
                 <label>Note <textarea id=t>orig note</textarea></label>\
                 <label>Size <select id=s><option>S</option><option selected>M</option><option>L</option></select></label>\
                 <label>Kind <select id=s2><option>A</option><option>B</option></select></label>\
                 <label>Tags <select id=m multiple><option selected>x</option><option>y</option></select></label>\
                 <label>Pwd <input type=password id=p value=pw-default></label>\
                 <button>Send <input id=inner value=inner-default></button></form>\
                 <p>untouched <input id=u value=kept></p>\
                 <script>const $ = (id) => document.getElementById(id);\
                 $('e').value='typed@a.test'; $('c').checked=true; $('c2').checked=false; $('t').value='new note'; $('s').value='L'; $('s2').selectedIndex=-1;\
                 $('m').options[0].selected=false; $('m').options[1].selected=true; $('p').value='pw-typed'; $('inner').value='inner-typed';</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 10_000, snapshot: true, snapshot_max_bytes: 20_000 });
    let snap = ex.snapshot.expect("a snapshot was asked for").text;
    let line = |needle: &str| snap.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no line with {needle:?} in\n{snap}")).trim().to_owned();
    assert!(line("textbox \"Email\"").ends_with(": \"typed@a.test\""), "{snap}");
    assert!(line("checkbox \"Agree\"").contains("[checked]"), "{snap}");
    assert!(!line("checkbox \"News\"").contains("[checked]"), "{snap}");
    assert!(line("textbox \"Note\"").ends_with(": \"new note\""), "{snap}");
    assert!(line("combobox \"Size\"").ends_with(": \"L\""), "{snap}");
    // selectedIndex = -1로 일부러 비운 select는 값이 없다(첫 option으로 되돌아가지 않는다)
    assert!(!line("combobox \"Kind\"").contains(':'), "{snap}");
    // 여러 선택 목록은 스크립트가 고른 option들을 값으로 낸다
    assert!(line("listbox \"Tags\"").ends_with(": \"y\""), "{snap}");
    // 이름 안에 들어간 입력 칸(Accessible Name 2E)도 지금 값을 쓴다
    assert!(line("button \"Send").contains("inner-typed"), "{snap}");
    // 스크립트가 건드리지 않은 칸은 속성(기본값)을 따른다
    assert!(snap.contains("\"kept\""), "{snap}");
    for gone in ["default@a.test", "orig note", "pw-default", "pw-typed", "inner-default"] {
        assert!(!snap.contains(gone), "{gone} must not be in\n{snap}");
    }
}

/// 긴 문자열 하나를 수천 칸의 값으로 넣은 페이지(JS에서는 한 문자열을 같이 쓴다)에서도 스냅샷이 모으는 폼 상태는 값 하나 16384자, 합계 2^20자 안이다:
/// Rust 쪽은 값마다 문자열을 따로 만들므로 자르지 않으면 칸 수만큼 메모리가 커진다. 스냅샷에 보이는 값은 그대로다.
#[test]
fn collected_form_values_are_bounded_per_value_and_in_total() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<label>First <input id=first></label><div id=many></div>\
                 <script>const big = 'v'.repeat(200000); document.getElementById('first').value = 'short';\
                 const box = document.getElementById('many');\
                 for (let i = 0; i < 3000; i++) { const el = document.createElement('input'); box.appendChild(el); el.value = big; }</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let live = out.session_mut().live_forms();
    let total: usize = live.values.values().map(|v| v.len()).sum();
    assert!(total <= 1 << 20, "{total} characters crossed the bridge");
    assert!(live.values.values().all(|v| v.len() <= 16_384));
    assert!(live.values.values().any(|v| v == "short"));
    assert_eq!(live.values.values().filter(|v| v.len() == 16_384).count(), 63, "the first values fill the budget, the rest fall back to attributes");
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 1_000, snapshot: true, snapshot_max_bytes: 20_000 });
    let snap = ex.snapshot.expect("a snapshot was asked for").text;
    assert!(snap.lines().any(|l| l.contains("textbox \"First\"") && l.trim().ends_with(": \"short\"")), "{snap}");
    assert!(snap.contains(&format!("\"{}…\"", "v".repeat(199))), "a long value still shows its first 200 characters");
}
