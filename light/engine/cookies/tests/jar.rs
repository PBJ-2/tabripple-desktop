//! 쿠키 항아리 시험. 근거: RFC 6265 5.3·5.4와 RFC 6265bis의 해당 절(확인일 2026-11-17). 시각은 `*_at`으로 고정한다.
use tabripple_cookie_state::{Jar, Outcome, SameSite, Seed, SiteContext};
use url::Url;

const NOW: i64 = 1_800_000_000;

fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn put(jar: &Jar, header: &str, url: &str) -> Outcome {
    jar.store_set_cookie_at(header, &u(url), NOW)
}

fn header(jar: &Jar, url: &str) -> Option<String> {
    jar.header_for_at(&u(url), SiteContext::SameSite, NOW)
}

#[test]
fn host_only_and_domain_cookies_follow_rfc6265_scoping() {
    let jar = Jar::new();
    assert_eq!(put(&jar, "h=1", "https://www.example.com/"), Outcome::Stored);
    assert_eq!(put(&jar, "d=2; Domain=example.com", "https://www.example.com/"), Outcome::Stored);
    assert_eq!(put(&jar, "dot=3; Domain=.example.com", "https://www.example.com/"), Outcome::Stored);
    // 호스트 전용은 그 호스트에만, 도메인 쿠키는 하위 도메인에도
    assert_eq!(header(&jar, "https://www.example.com/").unwrap(), "h=1; d=2; dot=3");
    assert_eq!(header(&jar, "https://a.www.example.com/").unwrap(), "d=2; dot=3");
    assert_eq!(header(&jar, "https://example.com/").unwrap(), "d=2; dot=3");
    assert_eq!(header(&jar, "https://badexample.com/"), None);
    assert_eq!(header(&jar, "https://example.org/"), None);
    // 다른 호스트·상위 도메인으로 도메인을 넓히는 것, 공개 접미사는 거절
    assert!(matches!(put(&jar, "x=1; Domain=other.com", "https://www.example.com/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "x=1; Domain=com", "https://www.example.com/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "x=1; Domain=co.uk", "https://a.example.co.uk/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "x=1; Domain=github.io", "https://user.github.io/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "x=1; Domain=sub.www.example.com", "https://www.example.com/"), Outcome::Rejected(_)), "a parent cannot name a child domain");
    // 공개 접미사 자체가 호스트이면 호스트 전용으로 받는다
    assert_eq!(put(&jar, "x=1; Domain=localhost", "http://localhost/"), Outcome::Stored);
    assert_eq!(header(&jar, "http://localhost/").unwrap(), "x=1");
    assert_eq!(header(&jar, "http://a.localhost/"), None);
    // IP 주소는 정확히 같을 때만
    assert_eq!(put(&jar, "ip=1", "http://127.0.0.1:8080/"), Outcome::Stored);
    assert_eq!(header(&jar, "http://127.0.0.1:9999/").unwrap(), "ip=1", "cookies ignore ports");
    assert_eq!(header(&jar, "http://localhost/").unwrap(), "x=1");
    assert!(matches!(put(&jar, "x=1; Domain=0.1", "http://127.0.0.1/"), Outcome::Rejected(_)));
}

#[test]
fn paths_default_and_sort_order() {
    let jar = Jar::new();
    put(&jar, "a=1", "https://e.test/dir/page");
    put(&jar, "b=2; Path=/", "https://e.test/dir/page");
    put(&jar, "c=3; Path=/dir/sub", "https://e.test/dir/page");
    put(&jar, "bad=4; Path=relative", "https://e.test/x/y");
    // a의 기본 경로는 /dir, c는 /dir/sub
    assert_eq!(header(&jar, "https://e.test/dir/sub/z").unwrap(), "c=3; a=1; b=2", "longer paths first");
    assert_eq!(header(&jar, "https://e.test/dir").unwrap(), "a=1; b=2");
    assert_eq!(header(&jar, "https://e.test/directory").unwrap(), "b=2", "/dir does not match /directory");
    assert_eq!(header(&jar, "https://e.test/x/y/z").unwrap(), "bad=4; b=2", "an invalid Path falls back to the default path /x");
    // 같은 길이의 경로는 먼저 만든 것이 앞
    let jar = Jar::new();
    put(&jar, "first=1; Path=/", "https://e.test/");
    put(&jar, "second=2; Path=/", "https://e.test/");
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "first=1; second=2");
    // 같은 이름·도메인·경로는 값을 바꾸고 순서는 처음 그대로
    put(&jar, "first=changed; Path=/", "https://e.test/");
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "first=changed; second=2");
}

#[test]
fn expiry_max_age_beats_expires_and_removal() {
    let jar = Jar::new();
    put(&jar, "s=session", "https://e.test/");
    put(&jar, "m=1; Max-Age=100", "https://e.test/");
    put(&jar, "e=1; Expires=Sat, 16 Jan 2027 08:00:00 GMT", "https://e.test/"); // NOW(1_800_000_000) = 2027-01-15T08:00:00Z, 하루 뒤
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "s=session; m=1; e=1");
    assert_eq!(jar.header_for_at(&u("https://e.test/"), SiteContext::SameSite, NOW + 101).unwrap(), "s=session; e=1", "Max-Age elapsed");
    assert_eq!(jar.header_for_at(&u("https://e.test/"), SiteContext::SameSite, NOW + 1).unwrap(), "s=session; e=1");
    // Max-Age가 이긴다: 먼 미래의 Expires가 있어도 Max-Age가 짧으면 짧은 쪽
    let jar = Jar::new();
    put(&jar, "k=1; Max-Age=10; Expires=Fri, 01 Jan 2100 00:00:00 GMT", "https://e.test/");
    assert!(jar.header_for_at(&u("https://e.test/"), SiteContext::SameSite, NOW + 11).is_none());
    // 이미 지난 Expires나 Max-Age<=0은 있던 쿠키를 지운다
    let jar = Jar::new();
    put(&jar, "gone=1", "https://e.test/");
    assert_eq!(put(&jar, "gone=; Max-Age=0", "https://e.test/"), Outcome::Removed);
    assert_eq!(header(&jar, "https://e.test/"), None);
    put(&jar, "gone2=1", "https://e.test/");
    assert_eq!(put(&jar, "gone2=; Expires=Thu, 01 Jan 1970 00:00:00 GMT", "https://e.test/"), Outcome::Removed);
    assert_eq!(header(&jar, "https://e.test/"), None);
    // 수명은 400일을 넘지 못한다
    let jar = Jar::new();
    put(&jar, "long=1; Max-Age=999999999", "https://e.test/");
    assert!(jar.header_for_at(&u("https://e.test/"), SiteContext::SameSite, NOW + 399 * 86_400).is_some());
    assert!(jar.header_for_at(&u("https://e.test/"), SiteContext::SameSite, NOW + 401 * 86_400).is_none());
}

#[test]
fn secure_cookies_prefixes_and_samesite_none() {
    let jar = Jar::new();
    assert!(matches!(put(&jar, "s=1; Secure", "http://e.test/"), Outcome::Rejected(_)), "Secure from an insecure origin");
    assert_eq!(put(&jar, "s=1; Secure", "https://e.test/"), Outcome::Stored);
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "s=1");
    assert_eq!(header(&jar, "http://e.test/"), None, "Secure cookies are not sent over http");
    // 루프백은 신뢰할 만한 출처라서 http여도 Secure 쿠키를 주고받는다(로컬 개발 서버)
    assert_eq!(put(&jar, "ls=1; Secure", "http://localhost:3000/"), Outcome::Stored);
    assert_eq!(header(&jar, "http://localhost:3000/").unwrap(), "ls=1");
    jar.seed_at(Seed { name: "lo".into(), value: "1".into(), domain: "127.0.0.1".into(), path: "/".into(), secure: true, http_only: false, same_site: SameSite::Unspecified, expires: None }, NOW);
    assert_eq!(header(&jar, "http://127.0.0.1:8080/").unwrap(), "lo=1");
    assert_eq!(header(&jar, "http://192.168.0.1/"), None);
    // 안전하지 않은 출처는 같은 이름의 Secure 쿠키를 덮어쓰지도 지우지도 못한다
    assert!(matches!(put(&jar, "s=evil", "http://e.test/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "s=; Max-Age=0", "http://e.test/"), Outcome::Rejected(_)));
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "s=1");
    // 접두사
    assert!(matches!(put(&jar, "__Secure-a=1", "https://e.test/"), Outcome::Rejected(_)));
    assert_eq!(put(&jar, "__Secure-a=1; Secure", "https://e.test/"), Outcome::Stored);
    assert!(matches!(put(&jar, "__Host-a=1; Secure; Domain=e.test", "https://e.test/"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "__Host-b=1; Secure; Path=/x", "https://e.test/"), Outcome::Rejected(_)));
    assert_eq!(put(&jar, "__Host-c=1; Secure; Path=/", "https://e.test/"), Outcome::Stored);
    assert!(matches!(put(&jar, "n=1; SameSite=None", "https://e.test/"), Outcome::Rejected(_)), "SameSite=None needs Secure");
}

#[test]
fn a_host_prefixed_cookie_needs_an_explicit_path_attribute() {
    let jar = Jar::new();
    // Path 속성이 없으면 기본 경로가 `/`여도 거절한다
    assert!(matches!(put(&jar, "__Host-a=1; Secure", "https://e.test/"), Outcome::Rejected(_)), "no Path attribute");
    assert!(matches!(put(&jar, "__Host-b=1; Secure", "https://e.test/page"), Outcome::Rejected(_)));
    assert!(matches!(put(&jar, "__Host-c=1; Secure; Path=relative", "https://e.test/"), Outcome::Rejected(_)), "an invalid Path is no Path");
    assert_eq!(header(&jar, "https://e.test/"), None);
    assert_eq!(put(&jar, "__Host-d=1; Secure; Path=/", "https://e.test/page"), Outcome::Stored);
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "__Host-d=1");
}

#[test]
fn cookie_identity_is_name_domain_and_path_not_the_host_only_flag() {
    // RFC 6265 5.3 11단계: 호스트 전용으로 심은 쿠키를 같은 호스트의 Domain 속성으로 다시 설정하면 한 개만 남는다(값은 새것)
    let jar = Jar::new();
    assert_eq!(put(&jar, "sid=old", "https://www.example.com/"), Outcome::Stored);
    assert_eq!(put(&jar, "sid=new; Domain=www.example.com", "https://www.example.com/"), Outcome::Stored);
    assert_eq!(jar.len(), 1);
    assert_eq!(header(&jar, "https://www.example.com/").unwrap(), "sid=new");
    // 새 쿠키가 host_only를 이어받는다: 이제 도메인 쿠키라서 하위 도메인에도 간다
    assert_eq!(header(&jar, "https://a.www.example.com/").unwrap(), "sid=new");
    // 반대 방향: 도메인 쿠키를 호스트 전용으로 바꾸면 하위 도메인에는 가지 않는다
    assert_eq!(put(&jar, "sid=third", "https://www.example.com/"), Outcome::Stored);
    assert_eq!(jar.len(), 1);
    assert_eq!(header(&jar, "https://www.example.com/").unwrap(), "sid=third");
    assert_eq!(header(&jar, "https://a.www.example.com/"), None);

    // Max-Age=0과 Domain 속성으로 호스트 전용 쿠키를 지운다
    let jar = Jar::new();
    put(&jar, "sid=1", "https://www.example.com/");
    put(&jar, "other=1", "https://www.example.com/");
    assert_eq!(put(&jar, "sid=; Max-Age=0; Domain=www.example.com", "https://www.example.com/"), Outcome::Removed);
    assert_eq!(header(&jar, "https://www.example.com/").unwrap(), "other=1");
    assert_eq!(jar.len(), 1);
    // 반대로 도메인 쿠키를 Domain 없는 Max-Age=0으로 지워도 사라진다
    put(&jar, "dom=1; Domain=www.example.com", "https://www.example.com/");
    assert_eq!(put(&jar, "dom=; Max-Age=0", "https://www.example.com/"), Outcome::Removed);
    assert_eq!(header(&jar, "https://www.example.com/").unwrap(), "other=1");
    // 다른 경로의 같은 이름은 다른 쿠키다
    put(&jar, "p=1; Path=/a", "https://www.example.com/a");
    put(&jar, "p=2; Path=/b", "https://www.example.com/b");
    assert_eq!(jar.len(), 3);
}

#[test]
fn a_seeded_host_only_and_domain_pair_both_survive_like_in_the_browser() {
    let jar = Jar::new();
    let seed = |domain: &str, value: &str| Seed { name: "s".into(), value: value.into(), domain: domain.into(), path: "/".into(), secure: false, http_only: false, same_site: SameSite::Unspecified, expires: None };
    assert!(jar.seed_at(seed("example.com", "host"), NOW) && jar.seed_at(seed(".example.com", "dom"), NOW));
    assert_eq!(jar.len(), 2);
    // 서버가 같은 이름을 새로 보내면 하나로 합쳐진다(RFC 정체)
    put(&jar, "s=fresh", "https://example.com/");
    assert_eq!(jar.len(), 1);
    assert_eq!(header(&jar, "https://example.com/").unwrap(), "s=fresh");
}

#[test]
fn samesite_decides_what_cross_site_requests_carry() {
    let jar = Jar::new();
    for h in ["strict=1; SameSite=Strict", "lax=1; SameSite=Lax", "none=1; SameSite=None; Secure", "plain=1"] {
        put(&jar, h, "https://e.test/");
    }
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "strict=1; lax=1; none=1; plain=1");
    assert_eq!(jar.header_for_at(&u("https://e.test/"), SiteContext::CrossSite, NOW).unwrap(), "none=1", "only SameSite=None crosses sites");
}

#[test]
fn script_cookies_cannot_be_http_only_and_cannot_touch_http_only_ones() {
    let doc = u("https://e.test/app");
    let jar = Jar::new();
    assert!(matches!(jar.script_set_at(&doc, "h=1; HttpOnly", NOW), Outcome::Rejected(_)));
    assert_eq!(jar.script_set_at(&doc, "page=hello; path=/", NOW), Outcome::Stored);
    assert_eq!(jar.script_visible_at(&doc, NOW), "page=hello");
    // 서버가 심은 HttpOnly 쿠키는 스크립트에 보이지 않고 덮어쓸 수도 없다
    let server = Jar::new();
    server.store_set_cookie_at("sid=SECRET; HttpOnly; Path=/", &doc, NOW);
    assert_eq!(server.script_visible_at(&doc, NOW), "", "HttpOnly is invisible to script");
    assert!(matches!(server.script_set_at(&doc, "sid=forged; Path=/", NOW), Outcome::Rejected(_)));
    assert_eq!(server.header_for_at(&doc, SiteContext::SameSite, NOW).unwrap(), "sid=SECRET");
    // 쿠키는 origin이 아니라 호스트·도메인·경로로 고른다: 다른 사이트에는 보이지 않는다
    assert_eq!(jar.script_visible_at(&u("https://other.test/"), NOW), "");
    // 스크립트가 지운다
    assert_eq!(jar.script_set_at(&doc, "page=; path=/; Max-Age=0", NOW), Outcome::Removed);
    assert_eq!(jar.script_visible_at(&doc, NOW), "");
    // http(s)가 아닌 문서에서는 만들지 않는다
    assert!(matches!(jar.script_set_at(&u("data:text/html,x"), "a=1", NOW), Outcome::Rejected(_)));
    assert!(matches!(jar.script_set_at(&u("file:///x"), "a=1", NOW), Outcome::Rejected(_)));
}

/// 쿠키는 origin으로 나누지 않는다(RFC 6265): 설정 때 Domain 속성을 검증하고, 요청마다 호스트 전용/도메인 일치·경로·Secure·만료로 고른다.
#[test]
fn page_cookies_are_selected_by_domain_not_partitioned_by_origin() {
    let jar = Jar::new();
    // (a) www에서 Domain=example.test로 만든 쿠키는 api 하위 도메인으로도 간다
    assert_eq!(jar.script_set_at(&u("https://www.example.test/"), "shared=1; Domain=example.test; Path=/", NOW), Outcome::Stored);
    assert_eq!(jar.header_for_at(&u("https://api.example.test/v1"), SiteContext::SameSite, NOW).unwrap(), "shared=1");
    assert_eq!(jar.script_visible_at(&u("https://api.example.test/v1"), NOW), "shared=1");
    assert_eq!(jar.script_visible_at(&u("https://example.test/"), NOW), "shared=1");
    // Domain 없는 쿠키는 만든 호스트에만
    jar.script_set_at(&u("https://www.example.test/"), "mine=1; Path=/", NOW);
    assert_eq!(jar.script_visible_at(&u("https://api.example.test/"), NOW), "shared=1");
    assert_eq!(jar.script_visible_at(&u("https://www.example.test/"), NOW), "shared=1; mine=1");
    // (b) 같은 호스트의 다른 포트와 다른 스킴(http/https)도 쿠키를 나눠 쓴다(Secure가 아니면)
    let jar2 = Jar::new();
    assert_eq!(jar2.script_set_at(&u("http://host.test:3000/"), "p=1; Path=/", NOW), Outcome::Stored);
    assert_eq!(jar2.script_visible_at(&u("http://host.test:4000/"), NOW), "p=1");
    assert_eq!(jar2.script_visible_at(&u("https://host.test/"), NOW), "p=1");
    // (c) 관련 없는 도메인으로의 지정은 거절되고 아무것도 저장되지 않는다
    let before = jar.len();
    assert!(matches!(jar.script_set_at(&u("https://www.example.test/"), "evil=1; Domain=other.test", NOW), Outcome::Rejected(_)));
    assert!(matches!(jar.script_set_at(&u("https://www.example.test/"), "evil=1; Domain=notexample.test", NOW), Outcome::Rejected(_)));
    assert!(matches!(jar.script_set_at(&u("https://www.example.test/"), "evil=1; Domain=test", NOW), Outcome::Rejected(_)));
    assert_eq!(jar.len(), before);
    assert_eq!(jar.script_visible_at(&u("https://other.test/"), NOW), "");
}

#[test]
fn seeds_keep_cdp_semantics_and_values_stay_out_of_debug() {
    let seed = |name: &str, domain: &str, path: &str| Seed {
        name: name.into(),
        value: "SEED-VALUE-1f2e".into(),
        domain: domain.into(),
        path: path.into(),
        secure: false,
        http_only: true,
        same_site: SameSite::Unspecified,
        expires: None,
    };
    let jar = Jar::new();
    assert!(jar.seed_at(seed("hostonly", "www.example.com", "/"), NOW));
    assert!(jar.seed_at(seed("wide", ".example.com", "/"), NOW));
    assert!(jar.seed_at(seed("deep", "www.example.com", "/admin"), NOW));
    assert!(!jar.seed_at(seed("", "www.example.com", "/"), NOW), "an empty name is dropped");
    assert!(!jar.seed_at(Seed { expires: Some(NOW - 1), ..seed("old", "www.example.com", "/") }, NOW), "an expired seed is dropped");
    assert_eq!(jar.len(), 3);
    assert_eq!(header(&jar, "https://www.example.com/x").unwrap(), "hostonly=SEED-VALUE-1f2e; wide=SEED-VALUE-1f2e");
    assert_eq!(header(&jar, "https://sub.example.com/x").unwrap(), "wide=SEED-VALUE-1f2e");
    assert!(header(&jar, "https://www.example.com/admin/z").unwrap().starts_with("deep="));
    for dbg in [format!("{jar:?}"), format!("{:?}", seed("a", "b", "/"))] {
        assert!(!dbg.contains("SEED-VALUE"), "{dbg}");
    }
}

#[test]
fn malformed_and_oversized_cookies_are_dropped_without_harming_the_jar() {
    let jar = Jar::new();
    put(&jar, "keep=1", "https://e.test/");
    for bad in ["", "noequals", "=v", "a=b\r\nSet-Cookie: x=1", &format!("big={}", "v".repeat(5000))] {
        assert!(matches!(put(&jar, bad, "https://e.test/"), Outcome::Rejected(_)), "{bad:.20}");
    }
    assert!(matches!(put(&jar, "a=1", "ftp://e.test/"), Outcome::Rejected(_)));
    assert_eq!(header(&jar, "https://e.test/").unwrap(), "keep=1");
}

#[test]
fn per_domain_and_total_caps_drop_the_oldest() {
    let jar = Jar::new();
    for i in 0..(tabripple_cookie_state::MAX_PER_DOMAIN + 20) {
        put(&jar, &format!("c{i}=1"), "https://e.test/");
    }
    assert_eq!(jar.len(), tabripple_cookie_state::MAX_PER_DOMAIN);
    let h = header(&jar, "https://e.test/").unwrap();
    assert!(!h.contains("c0=") && h.contains(&format!("c{}=", tabripple_cookie_state::MAX_PER_DOMAIN + 19)), "{}", &h[..40]);
    let jar = Jar::new();
    for i in 0..(tabripple_cookie_state::MAX_TOTAL / 100 + 5) {
        for j in 0..100 {
            put(&jar, &format!("c{j}=1"), &format!("https://h{i}.test/"));
        }
    }
    assert!(jar.len() <= tabripple_cookie_state::MAX_TOTAL);
}
