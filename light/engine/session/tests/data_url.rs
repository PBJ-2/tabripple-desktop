//! data: 주소: 고전·모듈 스크립트, 모듈 import, fetch. 근거: WHATWG Fetch "data: URL processor"(scheme fetch는 네트워크를 쓰지 않는다),
//! HTML "resolve a module specifier"(data: 모듈 안의 상대 지정자는 기준 주소가 없어 실패한다).
mod common;
mod site;
use site::*;

const BASE: &str = "https://a.test";

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

#[test]
fn data_scripts_and_modules_run_without_touching_the_network() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<script>window.order = [];</script>\
                 <script src=\"data:text/javascript,order.push('classic')\"></script>\
                 <script type=module src=\"data:text/javascript;base64,d2luZG93Lm9yZGVyLnB1c2goJ21vZHVsZScp\"></script>\
                 <script type=module>import v from 'data:text/javascript,export default 41 + 1'; import { w } from 'data:application/javascript;charset=utf-8,export const w = \"w\"'; order.push('inline:' + v + w);</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "order.join()"), "classic,module,inline:42w");
    // 서버가 본 요청은 문서 하나뿐이다
    assert_eq!(site.paths(), vec!["GET /"]);
}

#[test]
fn a_relative_import_inside_a_data_module_is_rejected_without_any_request() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<script type=module>window.r = await import(\"data:text/javascript,import%20'./x.js'\").then(() => 'loaded', (e) => 'rejected:' + (e instanceof TypeError));\
                 window.ok = (await import(\"data:text/javascript,export default 'fine'\")).default;</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    // 상대 지정자는 기준 주소가 없어 풀리지 않고 요청도 나가지 않는다. 같은 문서의 다른 data: import는 영향을 받지 않는다
    assert_eq!(eval(&mut out, "r + '|' + ok"), "rejected:true|fine");
    assert_eq!(site.paths(), vec!["GET /"]);
}

#[test]
fn fetch_of_a_data_url_answers_locally_with_its_media_type_and_only_get() {
    let site = Site::routes(vec![("/", Box::new(|| page("<p>x</p>")))]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(
        eval(
            &mut out,
            "globalThis.res = [];
             fetch('data:text/plain;charset=utf-8,h%C3%A9llo').then((r) => { res.push(r.status, r.ok, r.headers.get('content-type')); return r.text(); }).then((t) => res.push(t));
             fetch('data:text/plain,x', { method: 'POST', body: 'b' }).then(() => res.push('posted'), (e) => res.push(e.name));
             0"
        ),
        "0"
    );
    common::settle(out.session_mut(), 100);
    // GET은 200과 형식, 본문은 UTF-8로 풀린다. POST는 TypeError
    assert_eq!(eval(&mut out, "res.join('|')"), "200|true|text/plain;charset=utf-8|TypeError|héllo");
    assert_eq!(site.paths(), vec!["GET /"]);
}

/// data: 요청도 읽기의 요청 수와 응답 바이트 한도에 센다. 네트워크를 쓰지 않는다는 이유로 한도 밖에서 끝없이 만들 수 있으면 안 된다.
#[test]
fn data_requests_count_against_the_request_and_byte_limits() {
    use tabripple_read_session::{NetLimits, ReadConfig};
    let run = |limits: NetLimits, script: &str| {
        let body = format!("<script>window.r = []; {script}</script>");
        let site = Site::routes(vec![("/", Box::new(move || page(&body)))]);
        let cfg = ReadConfig { net: limits, ..base_cfg() };
        let mut out = ok(run_read_with(&site, &format!("{BASE}/"), cfg));
        common::settle(out.session_mut(), 100);
        (eval(&mut out, "r.join()"), out.completion.requests, site.paths())
    };
    // 요청 수: 문서가 하나를 쓰고 data: 가져오기 셋만 통과한다
    let fetches = "for (let i = 0; i < 8; i++) fetch('data:text/plain,x' + i).then(() => r.push('ok'), () => r.push('err'));";
    let (res, requests, paths) = run(NetLimits { max_requests: 4, ..NetLimits::default() }, fetches);
    assert_eq!(res.matches("ok").count(), 3, "{res}");
    assert_eq!(res.matches("err").count(), 5, "{res}");
    assert_eq!(requests, 4);
    assert_eq!(paths, vec!["GET /"]);
    // 외부 data: 스크립트도 센다
    let scripts = "for (let i = 0; i < 6; i++) { const s = document.createElement('script'); s.src = 'data:text/javascript,r.push(' + i + ')'; document.head.append(s); }";
    let (res, requests, _) = run(NetLimits { max_requests: 4, ..NetLimits::default() }, scripts);
    assert_eq!(res, "0,1,2", "only three data: scripts fit under the request limit");
    assert_eq!(requests, 4);
    // 응답 바이트: 600바이트 본문 둘이 예산(문서 + 900)을 넘는다
    let big = "x".repeat(600);
    let bytes = format!("for (let i = 0; i < 3; i++) fetch('data:text/plain,{big}').then(() => r.push('ok'), () => r.push('err'));");
    let (res, _, _) = run(NetLimits { max_total_bytes: 900, ..NetLimits::default() }, &bytes);
    assert!(res.matches("ok").count() <= 1 && res.matches("err").count() >= 2, "{res}");
}
