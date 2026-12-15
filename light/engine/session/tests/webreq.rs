//! fetch·XHR 시험: CORS(preflight·credentials mode·응답 tainting·노출 헤더), 리다이렉트(상한 20·메서드 변경·민감 헤더 제거),
//! forbidden 헤더, 페이지 쿠키와 credentials, 취소, 대기열·바이트 상한. 근거: WHATWG Fetch 3.2.5(CORS check)·4.2~4.8·2.2, XHR 4.
mod common;
mod site;
use site::*;
use std::time::Duration;

const A: &str = "https://a.test";

fn page(script: &str) -> Reply {
    html(&format!("<!doctype html><title>t</title><body><script>window.R=[];function done(x){{R.push(String(x));}}{script}</script>"))
}

fn cors(origin: &str, extra: &[(&str, &str)], body: &str) -> Reply {
    let mut h = vec![("access-control-allow-origin", origin), ("content-type", "text/plain")];
    h.extend_from_slice(extra);
    resp(200, &h, body)
}

fn result(out: &mut tabripple_read_session::ReadOutput) -> String {
    eval(out, "R.join('|')")
}

#[test]
fn same_origin_fetch_returns_status_headers_body_and_reads_the_body_once() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "fetch('/api').then(function(r){ done(r.status+','+r.ok+','+r.statusText+','+r.type+','+r.url+','+r.redirected+','+r.headers.get('x-custom')+','+r.headers.get('Content-Type')); \
                       return r.json().then(function(j){ done('json:'+j.v); return r.text(); }); }).then(function(){ done('reread'); }, function(e){ done('reread-rejected:'+e.name); }) \
                     .then(function(){ return fetch('/missing'); }).then(function(r){ done('missing:'+r.status+r.ok); return r.text(); }).then(function(t){ done('body:'+t); }); \
                     fetch('/post', {method:'POST', body:'a=1'}).then(function(r){ return r.text(); }).then(function(t){ done('post:'+t); });",
                )
            }),
        ),
        ("/api", Box::new(|| resp(200, &[("content-type", "application/json"), ("x-custom", "yes")], "{\"v\":42}"))),
        ("/post", Box::new(|| text("posted"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert!(r.contains("200,true,OK,basic,https://a.test/api,false,yes,application/json"), "{r}");
    assert!(r.contains("json:42") && r.contains("reread-rejected:TypeError"), "{r}");
    assert!(r.contains("missing:404false") && r.contains("body:not found"), "a 404 resolves with ok=false: {r}");
    assert!(r.contains("post:posted"), "{r}");
    let post = &site.find("POST", "/post")[0];
    assert_eq!(post.body, b"a=1");
    assert_eq!(post.header("content-type"), Some("text/plain;charset=UTF-8"));
    assert_eq!(post.header("origin"), Some("https://a.test"), "a same-origin POST carries Origin");
    assert!(site.find("GET", "/api")[0].header("origin").is_none(), "a same-origin GET carries no Origin");
    assert_eq!(site.find("GET", "/api")[0].header("user-agent"), Some("TabRippleLight/1.0"));
}

/// Fetch: 본문이 null인 응답은 HEAD 응답과 null body status(204 등)뿐이다. 본문이 빈 200 응답도 본문(빈 스트림)이 있으므로 읽으면 `bodyUsed`가 켜지고
/// 두 번째 읽기는 TypeError로 거부된다. 본문이 없는 응답은 읽어도 used가 되지 않는다.
#[test]
fn an_empty_body_response_is_still_used_once_read_but_null_body_responses_are_not() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "fetch('/empty').then(function(r){ var before = r.bodyUsed; var hasBody = r.body !== null; return r.text().then(function(t){ done('empty:'+before+','+hasBody+',['+t+'],'+r.bodyUsed); return r.text(); }); }) \
                       .then(function(){ done('reread-ok'); }, function(e){ done('reread:'+e.name); }) \
                     .then(function(){ return fetch('/empty'); }).then(function(r){ return r.arrayBuffer().then(function(){ var c; try { r.clone(); c = 'cloned'; } catch (e) { c = e.name; } done('clone:'+c); }); }) \
                     .then(function(){ return fetch('/none'); }).then(function(r){ var s = r.status+','+(r.body === null); return r.text().then(function(){ done('204:'+s+','+r.bodyUsed); return r.text(); }); }) \
                     .then(function(){ done('204-reread-ok'); }, function(e){ done('204-reread:'+e.name); }) \
                     .then(function(){ return fetch('/empty', {method:'HEAD'}); }).then(function(r){ return r.text().then(function(){ done('head:'+(r.body === null)+','+r.bodyUsed); }); });",
                )
            }),
        ),
        ("/empty", Box::new(|| resp(200, &[("content-type", "text/plain")], ""))),
        ("/none", Box::new(|| resp(204, &[], ""))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert!(r.contains("empty:false,true,[],true"), "an empty 200 body is a body and the read uses it: {r}");
    assert!(r.contains("reread:TypeError"), "a second read of the empty body is refused: {r}");
    assert!(r.contains("clone:TypeError"), "a used empty body cannot be cloned: {r}");
    assert!(r.contains("204:204,true,false") && r.contains("204-reread-ok"), "a null body status has no body to use: {r}");
    assert!(r.contains("head:true,false"), "a HEAD response has a null body: {r}");
}

#[test]
fn forbidden_request_headers_cannot_be_set_from_scripts() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "var h = new Headers({'Cookie':'a=1','Host':'evil','Sec-Fetch-Mode':'x','Proxy-Authorization':'p','X-Ok':'1','Origin':'https://evil.test'}); \
                     var req = new Request('/x', {headers: h}); done(['cookie','host','sec-fetch-mode','proxy-authorization','origin','x-ok'].map(function(n){return req.headers.get(n);}).join(',')); \
                     fetch('/x', {headers:{'Cookie':'steal=1','Host':'evil','Origin':'https://evil.test','Referer':'x','X-Ok':'1','Accept-Encoding':'br','Content-Length':'5','Connection':'close'}}).then(function(){ done('fetched'); }); \
                     var x = new XMLHttpRequest(); x.open('GET','/y'); x.setRequestHeader('Cookie','steal=2'); x.setRequestHeader('Host','evil'); x.setRequestHeader('X-Ok','2'); x.setRequestHeader('X-HTTP-Method-Override','TRACE'); x.send(); \
                     var r = new Response('x'); done('immutable:'+(function(){ try { fetch('/x').then(function(rr){ try { rr.headers.set('a','b'); done('mutable'); } catch(e){ done('immutable-'+e.name); } }); return 'ok'; } catch(e){ return e.name; } })());",
                )
            }),
        ),
        ("/x", Box::new(|| text("x"))),
        ("/y", Box::new(|| text("y"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert!(r.starts_with(",,,,,1|"), "forbidden names are dropped from the header list at construction: {r}");
    assert!(r.contains("immutable-TypeError"), "{r}");
    for l in site.requests().iter().filter(|l| l.path() == "/x" || l.path() == "/y") {
        assert!(l.header("cookie").is_none(), "{l:?}");
        assert!(l.header("host").is_none() && l.header("referer").is_none() && l.header("accept-encoding").is_none() && l.header("content-length").is_none() && l.header("connection").is_none(), "{l:?}");
        assert_ne!(l.header("origin"), Some("https://evil.test"));
        assert!(l.header("x-http-method-override").is_none(), "{l:?}");
    }
    assert_eq!(site.find("GET", "/y")[0].header("x-ok"), Some("2"));
    assert!(site.requests().iter().filter(|l| l.path() == "/x").any(|l| l.header("x-ok") == Some("1")));
}

#[test]
fn cors_simple_requests_need_allow_origin_and_filter_the_exposed_headers() {
    // 경로 대신 전체 주소로 고르는 사이트: 주소의 호스트도 구분한다
    let site2 = Site::new(move |req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var go = function(n, url, init){ return fetch(url, init).then(function(r){ done(n+':'+r.type+','+r.status+','+['content-type','x-secret','x-exposed','cache-control'].map(function(h){return r.headers.get(h);}).join('/')); return r.text(); }, function(e){ done(n+':blocked:'+e.name); }); }; \
                 go('none', 'https://b.test/no-acao').then(function(){ return go('star', 'https://b.test/star'); }).then(function(){ return go('exact', 'https://b.test/exact'); }) \
                 .then(function(){ return go('wrong', 'https://b.test/wrong'); }).then(function(){ return go('nocors', 'https://b.test/no-acao', {mode:'no-cors'}); }) \
                 .then(function(){ return go('sameorigin', 'https://b.test/star', {mode:'same-origin'}); });",
            );
        }
        match u {
            "https://b.test/no-acao" => text("x"),
            "https://b.test/star" => cors("*", &[("x-secret", "s"), ("x-exposed", "e"), ("access-control-expose-headers", "X-Exposed"), ("cache-control", "no-store")], "body"),
            "https://b.test/exact" => cors("https://a.test", &[("x-secret", "s")], "body"),
            "https://b.test/wrong" => cors("https://other.test", &[], "body"),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site2, &format!("{A}/")));
    let r = result(&mut out);
    // ACAO가 없거나 다른 출처면 응답을 노출하지 않는다(요청은 나갔다), `*`·정확한 출처면 노출한다
    assert!(r.contains("none:blocked:TypeError") && r.contains("wrong:blocked:TypeError"), "{r}");
    // 노출되는 헤더는 safelisted 응답 헤더와 Access-Control-Expose-Headers에 적은 것뿐이다
    assert!(r.contains("star:cors,200,text/plain//e/no-store"), "{r}");
    assert!(r.contains("exact:cors,200,text/plain///"), "{r}");
    // no-cors는 불투명 응답, same-origin 모드는 다른 출처를 거절한다
    assert!(r.contains("nocors:opaque,0,///"), "{r}");
    assert!(r.contains("sameorigin:blocked:TypeError"), "{r}");
    assert_eq!(site2.find("GET", "/no-acao").len(), 2, "the blocked request still went out; only the response is hidden");
    let star = &site2.find("GET", "/star")[0];
    assert_eq!(star.header("origin"), Some("https://a.test"));
    assert!(!star.credentials, "cross-origin fetch with the default credentials mode carries no credentials");
    assert_eq!(site2.find("GET", "/star").len(), 1, "same-origin mode must not send the cross-origin request");
}

#[test]
fn cors_preflight_is_sent_for_non_simple_requests_checked_and_cached() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var put = function(n, url, extra){ return fetch(url, {method:'PUT', headers:Object.assign({'X-Token':'t','Content-Type':'application/json'}, extra||{}), body:'{\"a\":1}'}).then(function(r){ done(n+':'+r.status); }, function(e){ done(n+':blocked'); }); }; \
                 document.cookie = 'sid=PAGE'; \
                 put('ok', 'https://b.test/ok').then(function(){ return put('again', 'https://b.test/ok'); }).then(function(){ return put('no-headers', 'https://b.test/no-headers'); }) \
                 .then(function(){ return put('no-method', 'https://b.test/no-method'); }).then(function(){ return put('status', 'https://b.test/bad-status'); }) \
                 .then(function(){ return put('auth-star', 'https://b.test/auth-star', {'Authorization':'x'}); });",
            );
        }
        let preflight = req.method == "OPTIONS";
        match (u, preflight) {
            ("https://b.test/ok", true) => resp(204, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-methods", "PUT, DELETE"), ("access-control-allow-headers", "x-token, Content-Type"), ("access-control-max-age", "600")], ""),
            ("https://b.test/ok", false) => cors("https://a.test", &[], "put-ok"),
            ("https://b.test/no-headers", true) => resp(204, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-methods", "PUT"), ("access-control-allow-headers", "x-token")], ""),
            ("https://b.test/no-method", true) => resp(204, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-methods", "DELETE"), ("access-control-allow-headers", "*")], ""),
            ("https://b.test/bad-status", true) => resp(403, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-methods", "PUT"), ("access-control-allow-headers", "*")], ""),
            // `*`는 Authorization을 덮지 못한다
            ("https://b.test/auth-star", true) => resp(204, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-methods", "PUT"), ("access-control-allow-headers", "*")], ""),
            _ => cors("https://a.test", &[], "should not be reached"),
        }
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert_eq!(r, "ok:200|again:200|no-headers:blocked|no-method:blocked|status:blocked|auth-star:blocked", "{r}");
    let ok_reqs: Vec<_> = site.requests().into_iter().filter(|l| l.path() == "/ok").collect();
    // preflight는 한 번(max-age 안의 두 번째 요청은 캐시), 그다음 본 요청 두 번
    assert_eq!(ok_reqs.iter().map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["OPTIONS", "PUT", "PUT"]);
    let pf = &ok_reqs[0];
    assert_eq!(pf.header("origin"), Some("https://a.test"));
    assert_eq!(pf.header("access-control-request-method"), Some("PUT"));
    assert_eq!(pf.header("access-control-request-headers"), Some("content-type,x-token"));
    assert!(pf.body.is_empty() && !pf.credentials && pf.header("cookie").is_none(), "a preflight carries no body and no credentials: {pf:?}");
    assert_eq!(ok_reqs[1].header("origin"), Some("https://a.test"));
    assert_eq!(ok_reqs[1].body, b"{\"a\":1}");
    // 거절된 preflight 뒤에는 본 요청을 보내지 않는다
    for p in ["/no-headers", "/no-method", "/bad-status", "/auth-star"] {
        assert!(site.requests().iter().filter(|l| l.path() == p).all(|l| l.method == "OPTIONS"), "{p}: the actual request must not be sent after a failed preflight");
    }
}

#[test]
fn credentials_modes_decide_cookies_and_the_credentials_flag_and_cors_checks_them() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        match u {
            "https://a.test/" => page(
                "document.cookie='sid=PAGE; path=/'; document.cookie='gone=1; path=/; max-age=0'; \
                 var f = function(n, url, init){ return fetch(url, init).then(function(r){ done(n+':'+r.status); }, function(e){ done(n+':blocked'); }); }; \
                 f('same-default', '/echo').then(function(){ return f('same-omit', '/echo', {credentials:'omit'}); }) \
                 .then(function(){ return f('cross-default', 'https://b.test/exact'); }) \
                 .then(function(){ return f('cross-include-star', 'https://b.test/star', {credentials:'include'}); }) \
                 .then(function(){ return f('cross-include-exact', 'https://b.test/exact-cred', {credentials:'include'}); }) \
                 .then(function(){ return f('cross-include-nocred', 'https://b.test/exact', {credentials:'include'}); }) \
                 .then(function(){ return f('same-site-include', 'https://api.a.test/echo', {credentials:'include'}); }) \
                 .then(function(){ return f('same-site-default', 'https://api.a.test/echo'); });",
            ),
            "https://b.test/star" => cors("*", &[], "x"),
            "https://b.test/exact" => cors("https://a.test", &[], "x"),
            "https://b.test/exact-cred" => cors("https://a.test", &[("access-control-allow-credentials", "true")], "x"),
            "https://api.a.test/echo" => cors("https://a.test", &[("access-control-allow-credentials", "true")], "x"),
            _ => text("x"),
        }
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert_eq!(
        r,
        "same-default:200|same-omit:200|cross-default:200|cross-include-star:blocked|cross-include-exact:200|cross-include-nocred:blocked|same-site-include:200|same-site-default:200",
        "{r}"
    );
    let get = |url: &str| site.requests().into_iter().find(|l| l.url == url).unwrap_or_else(|| panic!("no request to {url}"));
    // 같은 출처 기본 모드는 자격 증명이 있고 페이지 쿠키(document.cookie로 만든 것)가 간다, omit은 쿠키를 싣지 않는다
    let same = site.find("GET", "/echo");
    assert_eq!((same[0].credentials, same[0].header("cookie")), (true, Some("sid=PAGE")));
    assert_eq!((same[1].credentials, same[1].header("cookie")), (false, None), "credentials: 'omit' must not attach the page's cookies");
    // 다른 출처 기본 모드(same-origin 자격 증명)에는 자격 증명도 쿠키도 없고, include에는 둘 다 정해진 규칙대로다
    assert_eq!((get("https://b.test/exact").credentials, get("https://b.test/exact").header("cookie")), (false, None));
    let inc = get("https://b.test/exact-cred");
    assert!(inc.credentials);
    assert!(inc.header("cookie").is_none(), "the cookie jar holds a.test cookies only; none match b.test");
    // 같은 사이트의 다른 호스트(api.a.test)에는 호스트 전용 쿠키가 가지 않는다
    let api = site.find("GET", "/echo").into_iter().filter(|l| l.url.starts_with("https://api.a.test")).collect::<Vec<_>>();
    assert!(api.iter().all(|l| l.header("cookie").is_none()), "a host-only cookie must not go to a sibling host: {api:?}");
}

#[test]
fn page_cookies_follow_rfc6265_domain_path_secure_and_expiry_rules() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://www.a.test/" => page(
            "document.cookie='host=1; path=/'; document.cookie='dom=2; Domain=a.test; path=/'; document.cookie='suffix=3; Domain=test; path=/'; \
             document.cookie='other=4; Domain=b.test; path=/'; document.cookie='sec=5; Secure; path=/'; document.cookie='narrow=6; path=/private'; \
             document.cookie='old=7; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/'; \
             done('visible:'+document.cookie); \
             fetch('https://api.a.test/p', {credentials:'include'}).then(function(){ return fetch('/private/x'); }).then(function(){ return fetch('/other'); }).then(function(){ done('fetched'); });",
        ),
        _ => cors("https://www.a.test", &[("access-control-allow-credentials", "true")], "x"),
    });
    let mut out = ok(run_read(&site, "https://www.a.test/"));
    let r = result(&mut out);
    // 공개 접미사(test)·다른 도메인에는 설정할 수 없고, 만료된 쿠키는 만들어지지 않으며, 경로 범위 밖(/private)은 /에서 보이지 않는다
    assert!(r.starts_with("visible:host=1; dom=2; sec=5|"), "{r}");
    // `www`에서 Domain=a.test로 만든 쿠키는 api.a.test로 가고, 호스트 전용 쿠키(host·sec)는 가지 않는다
    assert_eq!(site.find("GET", "/p")[0].header("cookie"), Some("dom=2"));
    // 경로 일치: /private/x에는 narrow가 간다(경로가 긴 쿠키가 먼저)
    assert_eq!(site.find("GET", "/private/x")[0].header("cookie"), Some("narrow=6; host=1; dom=2; sec=5"));
}

#[test]
fn redirects_are_followed_up_to_twenty_hops_and_each_hop_goes_through_the_port() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var f = function(n, path, init){ return fetch(path, init).then(function(r){ done(n+':'+r.status+','+r.redirected+','+r.url.replace('https://a.test','')); }, function(e){ done(n+':fail'); }); }; \
                 f('hops20', '/hop?n=20').then(function(){ return f('hops21', '/hop?n=21'); });",
            );
        }
        let path = req.path();
        if let Some(n) = path.strip_prefix("/hop?n=") {
            let n: u32 = n.parse().unwrap();
            return if n == 0 { text("end") } else { redirect(302, &format!("/hop?n={}", n - 1)) };
        }
        text("x")
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    // n=20은 정확히 20번 리다이렉트해 끝에 닿고(상한 20은 허용), n=21은 21번째 리다이렉트 응답에서 거절된다(n=0은 요청하지 않는다)
    assert_eq!(r, "hops20:200,true,/hop?n=0|hops21:fail", "{r}");
    assert_eq!(site.find("GET", "/hop?n=0").len(), 1, "only the first chain reaches the end");
    assert_eq!(site.find("GET", "/hop?n=1").len(), 2, "the second chain stops at the 21st redirect response");
}

#[test]
fn redirect_hops_change_method_strip_sensitive_headers_and_recompute_credentials() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page(
            "var f = function(n, url, init){ return fetch(url, init).then(function(r){ done(n+':'+r.status+','+r.type); }, function(e){ done(n+':fail'); }); }; \
             var H = {'Authorization':'Bearer secret'}; \
             f('302post', '/r302', {method:'POST', body:'data', headers:{'Content-Type':'text/plain'}}) \
             .then(function(){ return f('307post', '/r307', {method:'POST', body:'data', headers:{'Content-Type':'text/plain'}}); }) \
             .then(function(){ return f('303put', '/r303', {method:'PUT', body:'data', headers:{'Content-Type':'text/plain'}}); }) \
             .then(function(){ return f('cross-auth', '/cross', {headers:H}); }) \
             .then(function(){ return f('chain-null-origin', '/chain', {}); }) \
             .then(function(){ return f('manual', '/r302', {redirect:'manual'}); }) \
             .then(function(){ return f('error', '/r302', {redirect:'error'}); });",
        ),
        "https://a.test/r302" => redirect(302, "/landed"),
        "https://a.test/r307" => redirect(307, "/landed"),
        "https://a.test/r303" => redirect(303, "/landed"),
        "https://a.test/cross" => redirect(302, "https://b.test/landed-b"),
        "https://a.test/chain" => redirect(302, "https://b.test/hop-b"),
        // cross-origin 리다이렉트 응답도 CORS 검사를 통과해야 한다
        "https://b.test/hop-b" => resp(302, &[("location", "https://c.test/final-c"), ("access-control-allow-origin", "*")], ""),
        "https://b.test/landed-b" => cors("*", &[], "x"),
        "https://c.test/final-c" => cors("*", &[], "x"),
        _ => text("landed"),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert_eq!(r, "302post:200,basic|307post:200,basic|303put:200,basic|cross-auth:200,cors|chain-null-origin:200,cors|manual:0,opaqueredirect|error:fail", "{r}");
    let landed: Vec<_> = site.find("GET", "/landed");
    assert!(landed.len() >= 2, "{:?}", site.paths());
    // 302·303은 GET으로 바뀌고 본문과 본문 헤더가 사라진다
    let first = &landed[0];
    assert!(first.body.is_empty() && first.header("content-type").is_none(), "{first:?}");
    // 307은 메서드와 본문을 지킨다
    let kept = site.find("POST", "/landed");
    assert_eq!(kept.len(), 1, "{:?}", site.paths());
    assert_eq!(kept[0].body, b"data");
    assert_eq!(site.find("GET", "/landed").len(), 2, "302 POST→GET and 303 PUT→GET");
    // 출처가 바뀌는 걸음에서는 Authorization이 사라진다
    let b = &site.find("GET", "/landed-b")[0];
    assert!(b.header("authorization").is_none(), "{b:?}");
    assert_eq!(b.header("origin"), Some("https://a.test"));
    // 두 번 건넌 뒤(요청 출처가 이미 다른 곳을 지났다)에는 Origin이 "null"이다
    assert_eq!(site.find("GET", "/final-c")[0].header("origin"), Some("null"));
    assert_eq!(site.find("GET", "/hop-b")[0].header("origin"), Some("https://a.test"));
}

#[test]
fn xhr_runs_asynchronously_with_the_standard_state_and_event_order() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "var x = new XMLHttpRequest(); var ev = []; \
                     ['readystatechange','loadstart','progress','load','error','abort','timeout','loadend'].forEach(function(t){ x.addEventListener(t, function(e){ ev.push(t+(t==='readystatechange'?x.readyState:'')); }); }); \
                     x.open('GET', '/data'); ev.push('opened'); x.setRequestHeader('X-Req','1'); x.responseType=''; x.send(); ev.push('sent'); \
                     x.onloadend = function(){ done(ev.join(',')); done(x.status+','+x.statusText+','+x.responseText+','+x.getResponseHeader('X-Resp')+','+x.getResponseHeader('x-missing')+','+x.responseURL+','+x.getAllResponseHeaders().replace(/\\r\\n/g,';')); \
                       var j = new XMLHttpRequest(); j.open('POST','/json'); j.responseType='json'; j.onload=function(){ done('json:'+j.response.n+','+j.responseType); }; j.send('{\"q\":1}'); \
                       var s = (function(){ try { var q = new XMLHttpRequest(); q.open('GET','/data', false); return 'sync-ok'; } catch(e){ return e.name; } })(); done('sync:'+s); \
                       var ab = new XMLHttpRequest(); ab.open('GET','/slow'); var abe=[]; ab.onabort=function(){abe.push('abort');}; ab.onloadend=function(){abe.push('loadend');}; ab.onload=function(){abe.push('load');}; ab.send(); setTimeout(function(){ ab.abort(); done('aborted:'+abe.join()+','+ab.readyState+','+ab.status); }, 10); \
                       var to = new XMLHttpRequest(); to.open('GET','/slow'); to.timeout=20; to.ontimeout=function(){ done('timeout:'+to.readyState+','+to.status); }; to.send(); };",
                )
            }),
        ),
        ("/data", Box::new(|| resp(200, &[("content-type", "text/plain"), ("x-resp", "yes")], "hello"))),
        ("/json", Box::new(|| resp(200, &[("content-type", "application/json")], "{\"n\":7}"))),
        ("/slow", Box::new(|| slow(text("late"), 300))),
    ]);
    // abort·timeout은 실제 시간에서 응답 지연과 경쟁한다
    let mut out = ok(run_read_with(&site, &format!("{A}/"), real_cfg()));
    let r = result(&mut out);
    // open()의 readystatechange(1)는 open() 안에서, loadstart는 send() 안에서 동기로 나간다
    assert!(r.starts_with("readystatechange1,opened,loadstart,sent,readystatechange2,readystatechange3,progress,readystatechange4,load,loadend|"), "{r}");
    assert!(r.contains("200,OK,hello,yes,null,https://a.test/data,content-type: text/plain;x-resp: yes;"), "{r}");
    assert!(r.contains("json:7,json"), "{r}");
    assert!(r.contains("sync:NotSupportedError"), "{r}");
    assert!(r.contains("aborted:abort,loadend,0,0"), "abort() fires abort then loadend and returns the object to UNSENT: {r}");
    assert!(r.contains("timeout:4,0"), "{r}");
    assert_eq!(site.find("GET", "/data")[0].header("x-req"), Some("1"));
    assert_eq!(site.find("POST", "/json")[0].body, b"{\"q\":1}");
}

#[test]
fn xhr_cors_and_blocked_requests_report_status_zero_error_and_loadend_without_load() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page(
            "var go = function(n, url){ var x = new XMLHttpRequest(); var e = []; x.onload=function(){e.push('load');}; x.onerror=function(){e.push('error');}; x.onloadend=function(){ done(n+':'+e.join()+','+x.status+','+x.readyState); }; x.open('GET', url); x.send(); }; \
             go('blocked', 'https://blocked.test/x'); go('nocors', 'https://b.test/no-acao'); go('cors', 'https://b.test/ok');",
        ),
        "https://blocked.test/x" => blocked("host is not allowed"),
        "https://b.test/ok" => cors("https://a.test", &[], "x"),
        _ => text("x"),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert!(out.completion.load_fired);
    let mut parts: Vec<String> = result(&mut out).split('|').map(str::to_owned).collect();
    parts.sort();
    assert_eq!(parts, vec!["blocked:error,0,4", "cors:load,200,4", "nocors:error,0,4"]);
}

#[test]
fn a_blocked_subresource_and_rejected_page_requests_do_not_fail_the_read() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => html(
            "<!doctype html><title>blocked</title><p id=o>start</p><script src=\"https://blocked.test/sub.js\"></script><script src=\"https://a.test/missing.js\"></script>\
             <script>var o=document.getElementById('o'); function note(s){o.textContent+=' '+s;} window.R=[]; \
             fetch('https://blocked.test/api').then(function(){note('blocked-ok');}).catch(function(){note('fetch-blocked');}); \
             var x=new XMLHttpRequest(); x.open('GET','https://blocked.test/xhr'); x.onloadend=function(){note(x.status===0?'xhr-blocked':'xhr-ended');}; x.send(); \
             fetch('/fine').then(function(r){return r.text();}).then(function(t){note('fine-'+t);});</script>",
        ),
        u if u.starts_with("https://blocked.test/") => blocked("not allowed"),
        "https://a.test/fine" => text("ok"),
        _ => resp(404, &[("content-type", "text/plain")], "no"),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert!(out.completion.load_fired, "failed scripts do not stop the load event");
    let t = eval(&mut out, "document.getElementById('o').textContent");
    for want in ["fetch-blocked", "xhr-blocked", "fine-ok"] {
        assert!(t.contains(want), "{want} missing: {t}");
    }
    assert!(!t.contains("blocked-ok"));
}

#[test]
fn a_broken_broker_channel_fails_the_read_but_a_refused_request_does_not() {
    use tabripple_read_session::PortError;
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page("fetch('/boom').then(function(){done('ok');}, function(){done('rejected');});"),
        "https://a.test/boom" => Reply::Fail(PortError::Channel("the fetch broker channel is closed".into()), Duration::ZERO),
        _ => text("x"),
    });
    let r = run_read(&site, &format!("{A}/"));
    assert!(matches!(r, Err(tabripple_read_session::ReadError::Channel(ref m)) if m.contains("closed")), "{:?}", r.map(|_| ()));
    // 주 문서를 가져오지 못하면 읽기가 실패한다(통로 위반이 아니라 요청 실패여도)
    let site = Site::new(|_| blocked("not allowed"));
    let r = run_read(&site, &format!("{A}/"));
    assert!(matches!(r, Err(tabripple_read_session::ReadError::Navigation(_))), "{:?}", r.map(|_| ()));
}

#[test]
fn aborting_a_fetch_cancels_the_request_and_a_late_response_is_dropped() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "var ac = new AbortController(); \
                     fetch('/slow', {signal: ac.signal}).then(function(){ done('resolved'); }, function(e){ done('rejected:'+e.name); }); \
                     fetch('/slow2').then(function(r){ return r.text(); }).then(function(t){ done('other:'+t); }); \
                     setTimeout(function(){ ac.abort(); }, 20); \
                     var pre = new AbortController(); pre.abort(); fetch('/never', {signal: pre.signal}).catch(function(e){ done('pre:'+e.name); });",
                )
            }),
        ),
        ("/slow", Box::new(|| slow(text("late"), 400))),
        ("/slow2", Box::new(|| slow(text("two"), 60))),
        ("/never", Box::new(|| text("x"))),
    ]);
    let mut out = ok(run_read_with(&site, &format!("{A}/"), real_cfg()));
    let r = result(&mut out);
    assert!(r.contains("rejected:AbortError") && r.contains("other:two") && r.contains("pre:AbortError") && !r.contains("resolved"), "{r}");
    assert!(site.dropped.borrow().contains(&"/slow".to_string()), "the cancelled request was dropped before its response: {:?}", site.dropped.borrow());
    assert!(site.find("GET", "/never").is_empty(), "an already-aborted signal must not send anything");
    assert_eq!(site.in_flight.get(), 0, "no request is left pending");
}

#[test]
fn concurrency_is_bounded_with_a_queue_and_the_queue_the_request_count_and_the_bytes_are_capped() {
    let many = "var f = function(n){ return fetch('/s?'+n).then(function(r){ return r.text(); }).then(function(t){ done('ok'); }, function(e){ done('rej'); }); }; for (var i = 0; i < 12; i++) f(i);";
    let mk = move || {
        Site::new(move |req| match req.path().as_str() {
            "/" => page(many),
            _ => slow(text("0123456789"), 30),
        })
    };
    // 동시에 통로에 나가는 요청은 max_pending(2)개이고 나머지는 차례를 기다리지만 모두 끝난다
    let site = mk();
    let mut cfg = base_cfg();
    cfg.net.max_pending = 2;
    let mut out = ok(run_read_with(&site, &format!("{A}/"), cfg));
    assert_eq!(eval(&mut out, "R.filter(function(x){return x==='ok';}).length"), "12");
    assert!(site.max_in_flight.get() <= 2, "max in flight {}", site.max_in_flight.get());
    assert!(site.max_in_flight.get() >= 2, "the page's requests must actually overlap");
    // 대기열이 가득 차면(자리 1, 대기 3) 넘치는 요청은 그 요청만 실패한다
    let site = mk();
    let mut cfg = cfg_with_queue(1, 3);
    cfg.net.max_requests = 400;
    let mut out = ok(run_read_with(&site, &format!("{A}/"), cfg));
    let (okc, rej): (usize, usize) = (eval(&mut out, "R.filter(function(x){return x==='ok';}).length").parse().unwrap(), eval(&mut out, "R.filter(function(x){return x==='rej';}).length").parse().unwrap());
    assert_eq!(okc + rej, 12);
    assert_eq!(okc, 4, "one in flight plus three queued; the rest are refused: ok={okc} rej={rej}");
    // 읽기 하나의 요청 수 상한(문서 요청 포함)
    let site = mk();
    let mut cfg = base_cfg();
    cfg.net.max_requests = 5;
    let mut out = ok(run_read_with(&site, &format!("{A}/"), cfg));
    assert_eq!(eval(&mut out, "R.filter(function(x){return x==='ok';}).length"), "4", "document + 4 fetches = 5 requests");
    assert_eq!(site.requests().len(), 5);
    // 받은 본문 바이트의 누적 상한: 상한을 넘기는 응답부터는 실패한다
    let big = Site::new(|req| match req.path().as_str() {
        "/" => page("var f = function(n){ return fetch('/b?'+n).then(function(r){ return r.text(); }).then(function(t){ done('ok'); }, function(e){ done('rej'); }); }; for (var i = 0; i < 6; i++) f(i);"),
        _ => resp(200, &[("content-type", "text/plain")], &"x".repeat(300)),
    });
    let mut cfg = cfg_bytes(1_000);
    cfg.net.max_pending = 1;
    let mut out = ok(run_read_with(&big, &format!("{A}/"), cfg));
    let okc: usize = eval(&mut out, "R.filter(function(x){return x==='ok';}).length").parse().unwrap();
    // 문서(약 280바이트) + 300바이트씩: 상한 1000바이트 안에 문서와 두 응답이 들어가고 그 뒤는 거절된다
    assert!((2..=3).contains(&okc), "ok={okc} bytes={}", out.completion.response_bytes);
    assert!(out.completion.response_bytes <= 1_000, "{}", out.completion.response_bytes);
}

// ---- CORS 세부: 리다이렉트로 문서 출처에 되돌아옴, 불투명 응답, upload 리스너, safelist 크기·결합값, no-cors의 Origin

#[test]
fn a_cors_redirect_back_to_the_document_origin_stays_cors_without_credentials_and_is_checked() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "document.cookie='sid=PAGE'; var go=function(n,url){ return fetch(url).then(function(r){ return r.text().then(function(t){ done(n+':'+r.type+':'+t); }); }, function(){ done(n+':blocked'); }); }; \
                 go('open','https://b.test/back-open').then(function(){ return go('closed','https://b.test/back-closed'); });",
            );
        }
        match u {
            "https://b.test/back-open" => resp(302, &[("location", "https://a.test/target-open"), ("access-control-allow-origin", "*")], ""),
            "https://b.test/back-closed" => resp(302, &[("location", "https://a.test/target-closed"), ("access-control-allow-origin", "*")], ""),
            "https://a.test/target-open" => cors("*", &[], "open-body"),
            "https://a.test/target-closed" => text("closed-body"),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    // 문서 출처로 되돌아와도 response tainting은 cors이므로 CORS check가 돈다(ACAO가 없는 쪽은 막힌다)
    assert_eq!(r, "open:cors:open-body|closed:blocked", "{r}");
    for p in ["/target-open", "/target-closed"] {
        let t = &site.find("GET", p)[0];
        // credentials mode가 same-origin이어도 tainting이 basic이 아니므로 쿠키를 싣지 않고, 출처를 거쳐 온 요청의 Origin은 null이다
        assert!(!t.credentials && t.header("cookie").is_none(), "{p}: {t:?}");
        assert_eq!(t.header("origin"), Some("null"), "{p}");
    }
}

#[test]
fn an_opaque_response_has_no_url_and_was_never_redirected() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page("fetch('https://b.test/redir', {mode:'no-cors'}).then(function(r){ done(r.type+','+r.url+','+r.redirected+','+r.status); }); fetch('/same-redir').then(function(r){ done('basic,'+r.url+','+r.redirected); });"),
        "https://b.test/redir" => redirect(302, "https://b.test/final"),
        "https://b.test/final" => text("x"),
        "https://a.test/same-redir" => redirect(302, "/same-final"),
        "https://a.test/same-final" => text("y"),
        _ => resp(404, &[], ""),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    assert!(r.contains("opaque,,false,0"), "an opaque response has an empty URL list: {r}");
    assert!(r.contains("basic,https://a.test/same-final,true"), "a basic response keeps its redirect history: {r}");
}

#[test]
fn an_upload_listener_on_an_xhr_forces_a_cors_preflight() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var run=function(n, listen){ return new Promise(function(res){ var x=new XMLHttpRequest(); x.open('GET','https://b.test/'+n); \
                 if (listen) x.upload.onprogress=function(){}; x.onloadend=function(){ done(n+':'+x.status); res(); }; x.send(); }); }; \
                 run('plain', false).then(function(){ return run('upl', true); }).then(function(){ return run('upl-denied', true); });",
            );
        }
        let pre = req.method == "OPTIONS";
        match (u, pre) {
            ("https://b.test/upl", true) => resp(204, &[("access-control-allow-origin", "https://a.test")], ""),
            ("https://b.test/upl-denied", true) => resp(403, &[("access-control-allow-origin", "https://a.test")], ""),
            (_, true) => resp(204, &[], ""),
            _ => cors("https://a.test", &[], "ok"),
        }
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(result(&mut out), "plain:200|upl:200|upl-denied:0");
    assert_eq!(site.requests().iter().filter(|l| l.path() == "/plain").map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["GET"], "no listener, no preflight");
    assert_eq!(site.requests().iter().filter(|l| l.path() == "/upl").map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["OPTIONS", "GET"]);
    assert_eq!(site.requests().iter().filter(|l| l.path() == "/upl-denied").map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["OPTIONS"], "a failed preflight stops the request");
}

/// XHR send()는 upload listener flag를 loadstart를 보내기 전에 정하고(4.5.6), 값이 null이 된 이벤트 핸들러 속성은
/// 리스너가 아니다(HTML 8.1.8.1: 핸들러 값이 null이면 deactivate).
#[test]
fn the_xhr_upload_listener_flag_is_set_before_loadstart_and_ignores_cleared_handlers() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var run=function(n, setup){ return new Promise(function(res){ var x=new XMLHttpRequest(); x.open('GET','https://b.test/'+n); \
                 setup(x); x.onloadend=function(){ done(n+':'+x.status); res(); }; x.send(); }); }; \
                 run('late', function(x){ x.onloadstart=function(){ x.upload.addEventListener('progress', function(){}); }; }) \
                 .then(function(){ return run('cleared', function(x){ x.upload.onprogress=function(){}; x.upload.onprogress=null; }); }) \
                 .then(function(){ return run('removed', function(x){ var f=function(){}; x.upload.addEventListener('load', f); x.upload.removeEventListener('load', f); }); }) \
                 .then(function(){ return run('active', function(x){ x.upload.onprogress=function(){}; }); });",
            );
        }
        if req.method == "OPTIONS" {
            return resp(204, &[("access-control-allow-origin", "https://a.test")], "");
        }
        cors("https://a.test", &[], "ok")
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(result(&mut out), "late:200|cleared:200|removed:200|active:200");
    let methods = |p: &str| site.requests().iter().filter(|l| l.path() == p).map(|l| l.method.clone()).collect::<Vec<_>>();
    assert_eq!(methods("/late"), vec!["GET"], "a listener added from loadstart is too late for this request");
    assert_eq!(methods("/cleared"), vec!["GET"], "a handler property set back to null is not a listener");
    assert_eq!(methods("/removed"), vec!["GET"]);
    assert_eq!(methods("/active"), vec!["OPTIONS", "GET"]);
}

#[test]
fn safelisted_header_values_over_1024_bytes_in_total_make_all_of_them_unsafe() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        if u == "https://a.test/" {
            return page(
                "var mk=function(n){ var h=new Headers(); for (var i=0;i<n;i++) h.append('accept','x'.repeat(120)); return h; }; \
                 fetch('https://b.test/small', {headers: mk(8)}).then(function(r){ done('small:'+r.status); }).then(function(){ return fetch('https://b.test/big', {headers: mk(9)}); }).then(function(r){ done('big:'+r.status); });",
            );
        }
        if req.method == "OPTIONS" {
            return resp(204, &[("access-control-allow-origin", "https://a.test"), ("access-control-allow-headers", "accept")], "");
        }
        cors("https://a.test", &[], "ok")
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(result(&mut out), "small:200|big:200");
    // 8 x 120 = 960 바이트는 safelist 안, 9 x 120 = 1080 바이트는 1024를 넘어 accept가 CORS-unsafe가 되고 preflight가 나간다
    assert_eq!(site.requests().iter().filter(|l| l.path() == "/small").map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["GET"]);
    let big: Vec<_> = site.requests().into_iter().filter(|l| l.path() == "/big").collect();
    assert_eq!(big.iter().map(|l| l.method.as_str()).collect::<Vec<_>>(), vec!["OPTIONS", "GET"]);
    assert_eq!(big[0].header("access-control-request-headers"), Some("accept"));
}

#[test]
fn the_no_cors_header_guard_checks_the_combined_value_and_leaves_range_out() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "var h=new Headers(); h.append('accept','a'.repeat(100)); h.append('accept','b'.repeat(100)); \
                 var r=new Request('https://b.test/x', {mode:'no-cors', headers:h}); done(r.headers.get('accept').length); \
                 var r2=new Request('https://b.test/x', {mode:'no-cors', headers:{'range':'bytes=0-1','accept':'x','x-custom':'1'}}); \
                 done([r2.headers.has('range'), r2.headers.has('accept'), r2.headers.has('x-custom')].join()); \
                 var r3=new Request('https://b.test/x', {headers:{'range':'bytes=0-1'}}); done(r3.headers.has('range'));",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    // 두 번째 accept는 앞선 값과 이은 길이(202)가 128을 넘어 버려지고, no-cors에서는 range가 빠지며, cors 요청에는 range가 남는다
    assert_eq!(result(&mut out), "100|false,true,false|true");
}

#[test]
fn a_no_cors_post_carries_origin_and_the_default_referrer_policy_nulls_it_on_a_downgrade() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page(
            "fetch('https://b.test/p', {method:'POST', mode:'no-cors', body:'x'}); fetch('http://c.test/p2', {method:'POST', mode:'no-cors', body:'x'}); \
             fetch('https://b.test/g', {mode:'no-cors'}); fetch('https://b.test/c', {method:'POST', body:'x'}).catch(function(){});",
        ),
        _ => resp(200, &[("content-type", "text/plain"), ("access-control-allow-origin", "https://a.test")], ""),
    });
    let _out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(site.find("POST", "/p")[0].header("origin"), Some("https://a.test"), "a no-cors POST carries Origin");
    assert_eq!(site.find("POST", "/p2")[0].header("origin"), Some("null"), "https -> http is a downgrade: the default policy serializes the origin as null");
    assert!(site.find("GET", "/g")[0].header("origin").is_none(), "a no-cors GET carries no Origin");
    assert_eq!(site.find("POST", "/c").iter().find(|l| l.header("origin").is_some()).and_then(|l| l.header("origin")), Some("https://a.test"));
}

fn bytes_reply(ct: &str, body: &[u8]) -> Reply {
    Reply::Ok(tabripple_read_session::PortResponse { status: 200, headers: vec![("content-type".into(), ct.into())], body: body.to_vec() }, Duration::ZERO)
}

#[test]
fn xhr_text_follows_the_response_charset_and_override_mime_type_and_a_bom_wins() {
    let site = Site::new(|req| {
        let u = req.url.as_str();
        match u {
            "https://a.test/" => page(
                "var get=function(n, path, mime){ return new Promise(function(res){ var x=new XMLHttpRequest(); x.open('GET', path); if (mime) x.overrideMimeType(mime); \
                 x.onload=function(){ done(n+':'+Array.from(x.responseText).map(function(c){return c.charCodeAt(0).toString(16);}).join('.')); res(); }; x.send(); }); }; \
                 get('latin1','/latin1').then(function(){ return get('override','/plain-e9','text/plain; charset=iso-8859-1'); }) \
                 .then(function(){ return get('override-wins','/utf8-header','text/plain; charset=iso-8859-1'); }).then(function(){ return get('default','/no-charset'); }) \
                 .then(function(){ return get('bom','/bom-latin1'); }).then(function(){ return get('unknown','/unknown-label'); });",
            ),
            "https://a.test/latin1" => bytes_reply("text/plain; charset=iso-8859-1", &[0x63, 0xe9]),
            "https://a.test/plain-e9" => bytes_reply("text/plain", &[0xe9]),
            "https://a.test/utf8-header" => bytes_reply("text/plain; charset=utf-8", &[0xc3, 0xa9]),
            "https://a.test/no-charset" => bytes_reply("text/plain", &[0xc3, 0xa9]),
            "https://a.test/bom-latin1" => bytes_reply("text/plain; charset=iso-8859-1", &[0xef, 0xbb, 0xbf, 0xc3, 0xa9]),
            "https://a.test/unknown-label" => bytes_reply("text/plain; charset=no-such-charset", &[0xc3, 0xa9]),
            _ => resp(404, &[], ""),
        }
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    let r = result(&mut out);
    // 응답의 charset(latin1: 63 e9), override(e9), override가 응답 charset을 이김(c3 a9를 latin1로: c3 a9), 선언 없음은 UTF-8(e9), BOM이 선언을 이김(e9), 모르는 이름은 UTF-8(e9)
    assert_eq!(r, "latin1:63.e9|override:e9|override-wins:c3.a9|default:e9|bom:e9|unknown:e9", "{r}");
}

#[test]
fn xhr_json_and_arraybuffer_responses_are_the_same_object_on_every_access() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page(
            "var get=function(type, path){ return new Promise(function(res){ var x=new XMLHttpRequest(); x.open('GET', path); x.responseType=type; x.onload=function(){ res(x); }; x.send(); }); }; \
             get('json','/j').then(function(x){ done('json-same:'+(x.response===x.response)+':'+x.response.v); return get('arraybuffer','/j'); }) \
             .then(function(x){ done('buf-same:'+(x.response===x.response)+':'+x.response.byteLength); return get('json','/bad-json'); }) \
             .then(function(x){ done('bad-json:'+x.response); });",
        ),
        "https://a.test/j" => resp(200, &[("content-type", "application/json")], "{\"v\":5}"),
        "https://a.test/bad-json" => resp(200, &[("content-type", "application/json")], "{nope"),
        _ => resp(404, &[], ""),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(result(&mut out), "json-same:true:5|buf-same:true:7|bad-json:null");
}

fn cfg_with_queue(pending: usize, queued: usize) -> tabripple_read_session::ReadConfig {
    let mut c = base_cfg();
    c.net.max_pending = pending;
    c.net.max_queued = queued;
    c
}

fn cfg_bytes(max: u64) -> tabripple_read_session::ReadConfig {
    let mut c = base_cfg();
    c.net.max_total_bytes = max;
    c
}
