//! 스크립트 앞서 가져오기: 파서가 `<script src>`에서 멈춰 응답을 기다리는 동안, 아직 읽지 않은 입력에 있는 고전 외부 스크립트를 미리 요청한다.
//!
//! 근거(확인일 2026-11-18): WHATWG HTML 4.12.1.2 "prepare the script element"는 가져오기 시작 시점을 파서가 그 요소에 이른 때로 정한다. 그러나 가져오기의
//! 결과는 실행 순서와 시점으로만 드러나므로, 이어지는 입력의 스크립트를 먼저 요청해 두었다가 파서가 그 요소에 이르렀을 때 그 결과를 쓰는 것은 관찰되는 동작을
//! 바꾸지 않는 최적화이다(표준이 정하는 동작이 아니라 구현의 자유이고, 브라우저가 쓰는 "preload scanner"가 같은 일을 한다).
//! 파서 차단 스크립트가 아홉 개 이어지는 문서는 왕복 아홉 번이 직렬로 쌓이는데, 이것으로 한 번의 왕복 묶음이 된다.
//!
//! 이 모듈은 가져올 목록만 만든다(요청과 결과 전달은 `load.rs`). 실제 파서가 나중에 정할 일(요소가 실제로 문서에 들어가는지, `document.write`가 바꾸는지)을
//! 미리 알 수 없으므로 목록은 보수적이다: 모듈·import map·`nomodule`·알 수 없는 `type`은 건너뛰고, 주석·`<style>`·`<template>`·`<noscript>` 같은
//! 글자 요소 안은 읽지 않는다. 틀려서 가져온 스크립트는 결과를 쓰지 않고 버린다(실행하지 않고 오류도 알리지 않는다).
use crate::script::{kind_of, Kind};
use url::Url;

/// 미리 가져올 스크립트: 주소와 `crossorigin` 속성의 뜻(없음, 익명, 자격 증명 포함). `register_job`의 `crossorigin`과 같은 값이어야 같은 요청이다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Preload {
    pub url: Url,
    pub crossorigin: Option<bool>,
}

/// 입력에서 미리 가져올 고전 외부 스크립트를 문서 순서대로 최대 `limit`개 고른다.
pub(crate) fn scan(html: &str, doc_url: &Url, limit: usize) -> Vec<Preload> {
    let b = html.as_bytes();
    let mut out: Vec<Preload> = Vec::new();
    let mut base: Option<Url> = None;
    let mut i = 0;
    while i < b.len() && out.len() < limit {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if b[i + 1..].starts_with(b"!--") {
            i = find(b, i + 4, b"-->").map_or(b.len(), |p| p + 3);
            continue;
        }
        if !b.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'-') {
            j += 1;
        }
        let name = html[name_start..j].to_ascii_lowercase();
        // 태그 하나가 속성 수나 바이트 한도를 넘으면 읽기를 멈춘다: 이런 입력은 토크나이저도 한도에 걸려 멈추고, 스캐너가 그보다 비싸지 않아야 한다
        let Some((attrs, end)) = attributes(html, j) else { break };
        i = end;
        match name.as_str() {
            "base" => {
                if base.is_none() {
                    if let Some(h) = attrs.href.as_deref() {
                        base = doc_url.join(h.trim()).ok();
                    }
                }
            }
            "script" => {
                if let Some(p) = candidate(&attrs, base.as_ref().unwrap_or(doc_url)) {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
                i = skip_raw(b, i, "script");
            }
            // 안쪽을 글자로 읽는(또는 비활성인) 요소: 닫는 태그까지 건너뛴다
            "style" | "textarea" | "title" | "noscript" | "template" | "iframe" | "xmp" | "noembed" | "noframes" => i = skip_raw(b, i, &name),
            // 이 뒤는 모두 글자이다
            "plaintext" => i = b.len(),
            _ => {}
        }
    }
    out
}

/// `<script>`의 속성이 외부 고전 스크립트를 뜻하면 가져올 목록의 항목을 만든다(`prepare_script`가 정하는 것과 같은 조건이다).
fn candidate(attrs: &Wanted, base: &Url) -> Option<Preload> {
    let src = attrs.src.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    if !matches!(kind_of(attrs.type_attr.as_deref(), attrs.language.as_deref()), Kind::Classic) || attrs.nomodule {
        return None;
    }
    let url = base.join(src).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    let crossorigin = attrs.crossorigin.as_deref().map(|v| v.trim().eq_ignore_ascii_case("use-credentials"));
    Some(Preload { url, crossorigin })
}

/// 태그 하나에서 읽는 속성 수의 한도(넘은 속성도 세므로 읽는 일은 이 수에 묶인다). 토크나이저 한도(`max_attributes_per_element`, 1,024)보다 작다.
const MAX_TAG_ATTRS: usize = 256;
/// 태그 하나(이름 뒤부터 닫는 `>`까지)에서 훑는 바이트의 한도. 정상적인 `<script>`·`<base>`는 이보다 훨씬 짧다.
const MAX_TAG_BYTES: usize = 64 * 1024;

/// 스캐너가 쓰는 속성만: 같은 이름이 거듭되면 첫 번째가 이긴다. 그 밖의 속성은 값을 만들거나 모으지 않는다(비교만 하고 지나간다).
#[derive(Default)]
struct Wanted {
    src: Option<String>,
    type_attr: Option<String>,
    language: Option<String>,
    crossorigin: Option<String>,
    href: Option<String>,
    nomodule: bool,
}

impl Wanted {
    /// 쓰는 속성의 값을 놓을 칸. 이미 있거나(첫 번째가 이긴다) 쓰지 않는 이름이면 None.
    fn slot(&mut self, name: &[u8]) -> Option<&mut Option<String>> {
        let is = |n: &str| name.eq_ignore_ascii_case(n.as_bytes());
        let slot = if is("src") {
            &mut self.src
        } else if is("type") {
            &mut self.type_attr
        } else if is("language") {
            &mut self.language
        } else if is("crossorigin") {
            &mut self.crossorigin
        } else if is("href") {
            &mut self.href
        } else {
            return None;
        };
        slot.is_none().then_some(slot)
    }
}

fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= b.len() {
        return None;
    }
    b[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// 닫는 태그(`</name`)의 시작 위치. 대소문자를 가리지 않는다. 없으면 입력 끝.
fn skip_raw(b: &[u8], from: usize, name: &str) -> usize {
    let n = name.as_bytes();
    let mut k = from;
    while k + 2 + n.len() <= b.len() {
        if b[k] == b'<' && b[k + 1] == b'/' && b[k + 2..k + 2 + n.len()].eq_ignore_ascii_case(n) {
            let after = b.get(k + 2 + n.len()).copied();
            if after.is_none_or(|c| c.is_ascii_whitespace() || c == b'/' || c == b'>') {
                return k;
            }
        }
        k += 1;
    }
    b.len()
}

/// 시작 태그의 속성을 읽는다. `from`은 태그 이름 바로 뒤. 스캐너가 쓰는 속성(`Wanted`)만 모으고 같은 이름은 첫 번째만 남긴다
/// (그 밖의 속성은 값을 만들지 않으므로 속성이 아무리 많아도 비용은 훑은 바이트에 비례한다). 닫는 `>` 바로 뒤 위치를 함께 돌려준다.
/// 속성 수가 `MAX_TAG_ATTRS`를 넘거나 태그가 `MAX_TAG_BYTES`보다 길면 None이다(호출한 쪽이 읽기를 멈춘다).
fn attributes(html: &str, from: usize) -> Option<(Wanted, usize)> {
    let b = html.as_bytes();
    let mut wanted = Wanted::default();
    let mut count = 0usize;
    let mut i = from;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return Some((wanted, b.len()));
        }
        if b[i] == b'>' {
            return Some((wanted, i + 1));
        }
        count += 1;
        if count > MAX_TAG_ATTRS {
            return None;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        // 이름이 `=`로 시작하는 경우처럼 읽은 글자가 없으면 한 글자 넘겨 무한 반복을 막는다
        let name: &[u8] = if i == start {
            i += 1;
            &[]
        } else {
            &b[start..i]
        };
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value: &str = "";
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                i = vs;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = &html[vs..i.min(b.len())];
                i = (i + 1).min(b.len());
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = &html[vs..i];
            }
        }
        if i - from > MAX_TAG_BYTES {
            return None;
        }
        if name.eq_ignore_ascii_case(b"nomodule") {
            wanted.nomodule = true;
        } else if let Some(slot) = wanted.slot(name) {
            *slot = Some(decode(value));
        }
    }
}

/// 주소에 흔한 문자 참조만 푼다(`&amp;` 등). 풀지 못한 참조는 그대로 둔다: 그 경우 실제 파서가 정하는 주소와 달라 이 항목은 쓰이지 않고 버려진다.
fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&amp;", "&").replace("&#38;", "&").replace("&#x26;", "&").replace("&quot;", "\"").replace("&#34;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Url {
        Url::parse("https://a.test/dir/page.html").unwrap()
    }

    fn urls(html: &str) -> Vec<String> {
        scan(html, &doc(), 16).into_iter().map(|p| p.url.to_string()).collect()
    }

    #[test]
    fn classic_external_scripts_are_listed_in_document_order_with_their_crossorigin_meaning() {
        let got = scan(r#"<script src=a.js></script><script src="/b.js" crossorigin></script><script src='//c.test/c.js' crossorigin=use-credentials></script>"#, &doc(), 16);
        assert_eq!(
            got,
            vec![
                Preload { url: Url::parse("https://a.test/dir/a.js").unwrap(), crossorigin: None },
                Preload { url: Url::parse("https://a.test/b.js").unwrap(), crossorigin: Some(false) },
                Preload { url: Url::parse("https://c.test/c.js").unwrap(), crossorigin: Some(true) },
            ]
        );
    }

    #[test]
    fn modules_import_maps_nomodule_inline_and_unknown_types_are_skipped() {
        let html = r#"<script type=module src=m.js></script><script type=importmap src=i.js></script><script nomodule src=n.js></script>
            <script>var s = 1;</script><script type="text/plain" src=p.js></script><script src="  "></script><script src=ok.js></script>"#;
        assert_eq!(urls(html), vec!["https://a.test/dir/ok.js"]);
    }

    #[test]
    fn markup_inside_comments_raw_text_and_templates_is_not_read() {
        let html = r#"<!-- <script src=c.js></script> --><style>/* <script src=s.js></script> */</style>
            <script>document.write('<script src=w.js><\/script>'); var t = "<script src=x.js>";</script>
            <template><script src=t.js></script></template><noscript><script src=n.js></script></noscript><textarea><script src=a.js></script></textarea>
            <script src=real.js></script>"#;
        assert_eq!(urls(html), vec!["https://a.test/dir/real.js"]);
    }

    #[test]
    fn the_first_base_href_before_a_script_changes_how_it_resolves_and_scripts_before_it_are_not_affected() {
        let html = r#"<script src=before.js></script><base href="https://cdn.test/x/"><script src=after.js></script><base href="https://other.test/"><script src=last.js></script>"#;
        assert_eq!(urls(html), vec!["https://a.test/dir/before.js", "https://cdn.test/x/after.js", "https://cdn.test/x/last.js"]);
    }

    #[test]
    fn character_references_in_the_address_are_decoded_and_the_first_duplicate_attribute_wins() {
        let html = r#"<script src="/s.js?a=1&amp;b=2" src="/other.js"></script>"#;
        assert_eq!(urls(html), vec!["https://a.test/s.js?a=1&b=2"]);
    }

    #[test]
    fn only_http_addresses_are_listed_duplicates_collapse_and_the_limit_holds() {
        let html = "<script src=data:text/javascript,1></script><script src=ftp://x.test/a.js></script><script src=a.js></script><script src=a.js></script><script src=b.js></script><script src=c.js></script>";
        assert_eq!(urls(html), vec!["https://a.test/dir/a.js", "https://a.test/dir/b.js", "https://a.test/dir/c.js"]);
        assert_eq!(scan(html, &doc(), 2).len(), 2);
    }

    /// 속성이 아주 많거나 한 태그가 아주 긴 입력에서 스캐너는 한도에서 읽기를 멈춘다(토크나이저가 한도에 걸려 문서를 멈추는 것과 같다).
    /// 예전에는 속성마다 앞선 속성을 모두 비교해 속성 수의 제곱만큼 걸렸고 바이트 한도도 없었다.
    #[test]
    fn a_tag_with_too_many_attributes_or_bytes_ends_the_scan_without_quadratic_work() {
        let many = (0..20_000).map(|i| format!("a{i}=1")).collect::<Vec<_>>().join(" ");
        let html = format!("<script src=a.js></script><div {many}></div><script src=late.js></script>");
        let started = std::time::Instant::now();
        assert_eq!(urls(&html), vec!["https://a.test/dir/a.js"], "the scan stops at the tag over the attribute cap");
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "{:?}", started.elapsed());
        // 값 하나가 바이트 한도를 넘는 태그도 같다
        let long = "x".repeat(MAX_TAG_BYTES + 10);
        assert_eq!(urls(&format!("<script src=a.js></script><div title={long}></div><script src=late.js></script>")), vec!["https://a.test/dir/a.js"]);
        assert_eq!(urls(&format!("<script src=a.js></script><div title=\"{long}\"></div><script src=late.js></script>")), vec!["https://a.test/dir/a.js"]);
        // 한도 안의 속성이 많은 태그는 그대로 읽는다: 쓰는 속성은 한도 안 어디에 있어도 찾는다
        let some = (0..200).map(|i| format!("data-x{i}=1")).collect::<Vec<_>>().join(" ");
        assert_eq!(urls(&format!("<script {some} src=ok.js></script><script src=next.js></script>")), vec!["https://a.test/dir/ok.js", "https://a.test/dir/next.js"]);
    }

    #[test]
    fn malformed_markup_ends_without_looping_or_panicking() {
        for html in ["<script src=", "<script src=\"a.js", "<", "<<<>>>", "<script =x src=a.js>", "<!--", "<script src=a.js", "<a/=//>", "<plaintext><script src=p.js>"] {
            let _ = scan(html, &doc(), 16);
        }
        assert_eq!(urls("<script =x src=a.js></script>"), vec!["https://a.test/dir/a.js"]);
        assert!(urls("<plaintext><script src=p.js></script>").is_empty());
    }
}
