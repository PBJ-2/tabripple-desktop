//! 스타일시트 글을 다시 쓴다: 모든 `url()`·`image-set()` 주소를 복사본 안의 자원 id로 바꾸고, 풀리지 않는 주소는 `none`으로 떨어뜨린다.
//! `@import`는 그 자리에 풀어 넣고, `expression()`·`behavior`·`-moz-binding`은 선언째 버리며, 주석과 태그 시작으로 읽힐 수 있는 `<`(뒤에 글자·`/`·`!`·`?`)는 없앤다(`<style>` 안에서 태그로 읽히지 않게. 미디어 질의 범위 문법의 `<`는 둔다).
//!
//! 글자 단위가 아니라 **식별자 단위**로 읽는다: `\75rl(`처럼 이스케이프로 쓴 `url(`도 같은 함수로 알아본다.
use url::Url;

/// 주소를 복사본 안의 자원으로 바꾸는 쪽(정제기가 구현한다).
pub trait UrlMap {
    /// 그림·글꼴 주소 → 복사본 안의 상대 주소(자원 id). 캡처에 없거나 허용되지 않으면 None.
    fn media(&mut self, raw: &str, base: &Url) -> Option<String>;
    /// 불러 넣을 스타일시트의 글(캡처에 있을 때).
    fn stylesheet(&mut self, abs: &Url) -> Option<String>;
    /// 풀리지 않은 주소를 대신할 투명 1x1 그림의 상대 주소.
    fn blank(&mut self) -> String;
}

/// `@import`를 풀어 넣는 깊이 한도.
const MAX_IMPORT_DEPTH: u32 = 4;

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c == b'-' || c == b'\\' || c >= 0x80
}

fn is_ident_char(c: u8) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

fn is_hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

/// `b[i]`부터 식별자(이스케이프 포함)를 읽어 (끝 위치, 이스케이프를 푼 소문자 이름)을 돌려준다.
fn read_ident(b: &[u8], mut i: usize) -> (usize, String) {
    let mut name: Vec<u8> = Vec::new();
    while i < b.len() && is_ident_char(b[i]) {
        if b[i] == b'\\' {
            // `\` 뒤의 16진 1~6자리(끝의 공백 하나는 구분자), 아니면 바로 다음 글자 하나
            let mut j = i + 1;
            let start = j;
            while j < b.len() && j - start < 6 && is_hex(b[j]) {
                j += 1;
            }
            if j > start {
                let cp = u32::from_str_radix(std::str::from_utf8(&b[start..j]).unwrap_or("0"), 16).unwrap_or(0);
                if let Some(ch) = char::from_u32(cp) {
                    let mut buf = [0u8; 4];
                    name.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                if j < b.len() && matches!(b[j], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                    j += 1;
                }
                i = j;
            } else if j < b.len() {
                name.push(b[j]);
                i = j + 1;
            } else {
                i = j;
            }
        } else {
            name.push(b[i]);
            i += 1;
        }
    }
    (i, String::from_utf8_lossy(&name).to_ascii_lowercase())
}

/// 문자열(따옴표 포함)을 읽는다. 끝 위치와 안쪽 글(이스케이프를 풀지 않은 그대로)을 돌려준다.
fn read_string(b: &[u8], start: usize) -> (usize, &[u8]) {
    let q = b[start];
    let mut i = start + 1;
    while i < b.len() && b[i] != q {
        if b[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    let inner_end = i.min(b.len());
    (i.saturating_add(1).min(b.len()), &b[start + 1..inner_end.max(start + 1)])
}

/// 문자열 안쪽을 CSS 이스케이프 해석(단순 `\X`·16진)으로 푼다: 주소로 쓸 때만.
fn unescape(s: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' && i + 1 < s.len() {
            let start = i + 1;
            let mut j = start;
            while j < s.len() && j - start < 6 && is_hex(s[j]) {
                j += 1;
            }
            if j > start {
                let cp = u32::from_str_radix(std::str::from_utf8(&s[start..j]).unwrap_or("0"), 16).unwrap_or(0);
                if let Some(ch) = char::from_u32(cp) {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                if j < s.len() && s[j] == b' ' {
                    j += 1;
                }
                i = j;
            } else {
                out.push(s[i + 1]);
                i += 2;
            }
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 문자열 안쪽을 그대로 내보내되 `<`만 CSS 이스케이프로 바꾼다(`\3c `는 공백 하나로 끝나는 16진 이스케이프라 뜻이 같다).
fn push_string(out: &mut Vec<u8>, q: u8, inner: &[u8]) {
    out.push(q);
    for &c in inner {
        if c == b'<' {
            out.extend_from_slice(b"\\3c ");
        } else {
            out.push(c);
        }
    }
    out.push(q);
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// 선언 하나의 끝(`;` 또는 `}` 앞)까지의 위치. 따옴표와 괄호 안은 건너뛴다.
fn declaration_end(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0i32;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = read_string(b, i).0;
                continue;
            }
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b';' | b'}' if depth <= 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

/// `<` 바로 뒤의 글자가 HTML 구문 분석기에게 태그나 주석의 시작이 될 수 있는 것인가(글자·`/`·`!`·`?`). 글 끝이면 아니다.
fn lt_starts_markup(next: Option<u8>) -> bool {
    next.is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, b'/' | b'!' | b'?'))
}

/// 글 안에서 태그 시작으로 읽힐 수 있는 `<`만 공백으로 바꾼다(범위 문법의 `<`·`<=`는 둔다).
fn neutralize_lt(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.char_indices() {
        if ch == '<' && lt_starts_markup(b.get(i + 1).copied()) {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 스타일시트 글 `text`(상대 주소의 기준은 `base`)를 다시 쓴다.
pub fn rewrite(text: &str, base: &Url, depth: u32, map: &mut dyn UrlMap) -> String {
    let b = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut paren = 0i32;
    // 주소를 문자열로 받는 함수(`image-set` …) 안: 들어간 괄호 깊이
    let mut urlish: Option<i32> = None;
    // 그 안의 주소가 아닌 함수(`type("image/png")`의 MIME 이름, `linear-gradient(…)` 등) 안: 들어간 괄호 깊이. 그 안의 글은 주소 후보가 아니라 그대로 둔다
    let mut plain: Option<i32> = None;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = text[i + 2..].find("*/").map(|p| i + 2 + p + 2).unwrap_or(b.len());
            out.push(b' ');
            continue;
        }
        if c == b'"' || c == b'\'' {
            let (end, inner) = read_string(b, i);
            if urlish.is_some() && plain.is_none() {
                let raw = unescape(inner);
                let rep = map.media(&raw, base).unwrap_or_else(|| map.blank());
                out.extend_from_slice(format!("\"{rep}\"").as_bytes());
            } else {
                push_string(&mut out, c, inner);
            }
            i = end;
            continue;
        }
        if c == b'@' && i + 1 < b.len() && is_ident_start(b[i + 1]) {
            let (end, name) = read_ident(b, i + 1);
            match name.as_str() {
                "import" => {
                    i = import_rule(b, end, base, depth, map, &mut out);
                    continue;
                }
                "charset" | "namespace" => {
                    i = declaration_end(b, end);
                    if i < b.len() && b[i] == b';' {
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
            out.extend_from_slice(&b[i..end]);
            i = end;
            continue;
        }
        if is_ident_start(c) {
            let (end, name) = read_ident(b, i);
            if b.get(end) == Some(&b'(') {
                match name.as_str() {
                    "url" => {
                        i = url_function(b, end + 1, base, map, &mut out);
                        continue;
                    }
                    "expression" => {
                        i = skip_call(b, end);
                        continue;
                    }
                    "image-set" | "-webkit-image-set" | "src" | "image" | "cross-fade" | "-webkit-cross-fade" => {
                        // 바깥 함수의 깊이를 지킨다(안쪽 `image()`가 닫힐 때 바깥 `image-set` 안의 나머지 글이 주소 후보에서 빠지지 않게).
                        // 주소가 아닌 함수 안에 다시 주소 함수가 오면 그 글은 주소 후보로 본다(안전한 쪽)
                        urlish.get_or_insert(paren);
                        plain = None;
                    }
                    _ => {
                        if urlish.is_some() && plain.is_none() {
                            plain = Some(paren);
                        }
                    }
                }
            } else if matches!(name.as_str(), "behavior" | "-ms-behavior" | "-moz-binding") && b.get(skip_ws(b, end)) == Some(&b':') {
                i = declaration_end(b, end);
                continue;
            }
            out.extend_from_slice(&b[i..end]);
            i = end;
            continue;
        }
        if c == b'<' && lt_starts_markup(b.get(i + 1).copied()) {
            // HTML이 태그·주석의 시작으로 읽을 수 있는 `<`(뒤에 글자·`/`·`!`·`?`가 온다)는 공백으로 바꾼다. CSS 쪽 뜻은 `<!--`(무시되는 표지)뿐이다.
            // 미디어 질의의 범위 문법(`width <= 1441px`, `400px < width < 700px`)은 `<` 뒤에 `=`·공백·숫자가 오므로 그대로 둔다: 지우면 `(width  = 1441px)`가 되어 질의가 맞지 않는다
            out.push(b' ');
            i += 1;
            continue;
        }
        match c {
            b'(' => paren += 1,
            b')' => {
                paren -= 1;
                if plain.is_some_and(|d| paren <= d) {
                    plain = None;
                }
                if urlish.is_some_and(|d| paren <= d) {
                    urlish = None;
                }
            }
            _ => {}
        }
        out.push(c);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `name(`의 `(` 위치 `open`에서 짝이 맞는 `)` 다음까지.
fn skip_call(b: &[u8], open: usize) -> usize {
    let mut depth = 0i32;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = read_string(b, i).0;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// `url(` 바로 뒤 `i`에서 시작해 `)` 다음까지 읽고, 복사본 안의 주소(`url("r3")`) 또는 `none`을 내보낸다. 끝 위치를 돌려준다.
fn url_function(b: &[u8], i: usize, base: &Url, map: &mut dyn UrlMap, out: &mut Vec<u8>) -> usize {
    let j = skip_ws(b, i);
    let (raw, mut end) = if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
        let (e, inner) = read_string(b, j);
        (unescape(inner), e)
    } else {
        let mut k = j;
        while k < b.len() && b[k] != b')' {
            if b[k] == b'\\' {
                k += 1;
            }
            k += 1;
        }
        let k = k.min(b.len());
        (unescape(&b[j..k]).trim().to_string(), k)
    };
    // 닫는 괄호까지(문자열 뒤에 다른 글이 있어도 버린다)
    while end < b.len() && b[end] != b')' {
        end += 1;
    }
    let end = (end + 1).min(b.len());
    // 문서 안 조각 참조(`url(#필터)`)는 자원이 아니라 그대로 둔다
    if raw.starts_with('#') && raw.len() > 1 && raw[1..].bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        out.extend_from_slice(format!("url(\"{raw}\")").as_bytes());
        return end;
    }
    match map.media(&raw, base) {
        Some(r) => out.extend_from_slice(format!("url(\"{r}\")").as_bytes()),
        None => out.extend_from_slice(b"none"),
    }
    end
}

/// `@import` 규칙(`end`는 `@import` 다음 위치): 가져올 시트를 그 자리에 풀어 넣는다. 규칙 다음 위치를 돌려준다.
fn import_rule(b: &[u8], end: usize, base: &Url, depth: u32, map: &mut dyn UrlMap, out: &mut Vec<u8>) -> usize {
    let stop = declaration_end(b, end);
    let spec = &b[skip_ws(b, end)..stop];
    let after = if stop < b.len() && b[stop] == b';' { stop + 1 } else { stop };
    // 주소: `url(...)` 또는 문자열
    let (target, rest): (String, &[u8]) = if spec.len() >= 4 && spec[..4].eq_ignore_ascii_case(b"url(") {
        let j = skip_ws(spec, 4);
        if j < spec.len() && (spec[j] == b'"' || spec[j] == b'\'') {
            let (e, inner) = read_string(spec, j);
            let close = spec[e..].iter().position(|c| *c == b')').map(|p| e + p + 1).unwrap_or(spec.len());
            (unescape(inner), &spec[close.min(spec.len())..])
        } else {
            let close = spec.iter().position(|c| *c == b')').unwrap_or(spec.len());
            (unescape(&spec[j.min(close)..close]).trim().to_string(), &spec[(close + 1).min(spec.len())..])
        }
    } else if !spec.is_empty() && (spec[0] == b'"' || spec[0] == b'\'') {
        let (e, inner) = read_string(spec, 0);
        (unescape(inner), &spec[e.min(spec.len())..])
    } else {
        return after;
    };
    if depth >= MAX_IMPORT_DEPTH {
        return after;
    }
    let Ok(abs) = base.join(&target) else { return after };
    let Some(text) = map.stylesheet(&abs) else { return after };
    let inner = rewrite(&text, &abs, depth + 1, map);
    // 이어진 조건: `layer(이름)`(또는 `layer`)과 미디어 질의. `supports(...)`는 따르지 않고 그대로 풀어 넣는다.
    let rest = String::from_utf8_lossy(rest).trim().to_string();
    let mut media = rest.clone();
    let mut layer: Option<String> = None;
    let low = rest.to_ascii_lowercase();
    if let Some(p) = low.find("layer") {
        let tail = &rest[p + 5..];
        if let Some(inner_name) = tail.strip_prefix('(').and_then(|t| t.split(')').next()) {
            layer = Some(inner_name.trim().to_string());
            let close = p + 5 + 1 + inner_name.len() + 1;
            media = format!("{}{}", &rest[..p], rest.get(close..).unwrap_or(""));
        } else if p == 0 || rest[..p].trim().is_empty() {
            layer = Some(String::new());
            media = rest[p + 5..].to_string();
        }
    }
    // `supports(…)`는 떼어 낸다
    if let Some(p) = media.to_ascii_lowercase().find("supports(") {
        let mut depth_p = 0;
        let mut cut = media.len();
        for (k, ch) in media[p..].char_indices() {
            match ch {
                '(' => depth_p += 1,
                ')' => {
                    depth_p -= 1;
                    if depth_p == 0 {
                        cut = p + k + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        media = format!("{}{}", &media[..p], &media[cut..]);
    }
    let media = media.trim();
    let mut body = inner;
    if !media.is_empty() {
        body = format!("@media {}{{{body}}}", neutralize_lt(media));
    }
    if let Some(l) = layer {
        body = if l.is_empty() { format!("@layer{{{body}}}") } else { format!("@layer {l}{{{body}}}") };
    }
    out.extend_from_slice(body.as_bytes());
    out.push(b'\n');
    after
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Map {
        media: HashMap<String, String>,
        sheets: HashMap<String, String>,
        asked: Vec<String>,
    }

    impl Map {
        fn new(media: &[(&str, &str)], sheets: &[(&str, &str)]) -> Map {
            Map { media: media.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), sheets: sheets.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), asked: Vec::new() }
        }
    }

    impl UrlMap for Map {
        fn media(&mut self, raw: &str, base: &Url) -> Option<String> {
            let abs = base.join(raw).ok()?.to_string();
            self.asked.push(abs.clone());
            self.media.get(&abs).cloned()
        }
        fn stylesheet(&mut self, abs: &Url) -> Option<String> {
            self.sheets.get(abs.as_str()).cloned()
        }
        fn blank(&mut self) -> String {
            "r-blank".into()
        }
    }

    fn run(css: &str, map: &mut Map) -> String {
        rewrite(css, &Url::parse("http://s.test/dir/page.html").unwrap(), 0, map)
    }

    #[test]
    fn urls_become_ids_and_unresolved_ones_become_none() {
        let mut m = Map::new(&[("http://s.test/a.png", "r0"), ("http://s.test/dir/f.woff2", "f1")], &[]);
        let out = run("a{background:url(../a.png)}@font-face{src:url('f.woff2') format(\"woff2\")}b{background:URL( \"gone.png\" ) , url(http://evil.test/x)}", &mut m);
        assert!(out.contains("url(\"r0\")") && out.contains("url(\"f1\") format"), "{out}");
        assert!(out.contains("background:none , none"), "{out}");
        assert!(!out.contains("evil") && !out.contains("gone.png"), "{out}");
    }

    #[test]
    fn escaped_function_names_are_still_url_functions() {
        let mut m = Map::new(&[], &[]);
        let out = run("a{background:\\75 rl(http://evil.test/x)}b{background:u\\72l(http://evil.test/y)}c{background:\\55RL(http://evil.test/z)}", &mut m);
        assert!(!out.contains("evil"), "{out}");
        assert_eq!(out.matches("none").count(), 3, "{out}");
    }

    #[test]
    fn image_set_strings_are_localised_and_unknown_ones_get_the_blank() {
        let mut m = Map::new(&[("http://s.test/dir/a.png", "r0")], &[]);
        let out = run("a{background:image-set(\"a.png\" 1x, \"gone.png\" 2x)}b{background:-webkit-image-set(url(a.png) 1x)}", &mut m);
        assert!(out.contains("image-set(\"r0\" 1x, \"r-blank\" 2x)"), "{out}");
        assert!(out.contains("-webkit-image-set(url(\"r0\") 1x)"), "{out}");
    }

    /// `image-set()`의 `type("image/png")`은 MIME 이름이지 주소가 아니다: 그대로 둔다. 그 뒤의 주소 글은 여전히 바뀌고,
    /// 안쪽 `image()`가 닫힌 뒤에도 바깥 `image-set` 안의 주소 글은 주소로 다룬다(바깥 주소가 빠져나가지 않는다).
    #[test]
    fn image_set_type_hints_are_not_urls() {
        let mut m = Map::new(&[("http://s.test/dir/a.png", "r0"), ("http://s.test/dir/a.avif", "r1")], &[]);
        let out = run("a{background:image-set(\"a.avif\" type(\"image/avif\") 1x, url(a.png) type( 'image/png' ) 2x, \"gone.png\" 3x)}", &mut m);
        assert!(out.contains("image-set(\"r1\" type(\"image/avif\") 1x, url(\"r0\") type( 'image/png' ) 2x, \"r-blank\" 3x)"), "{out}");
        let out = run("a{background:image-set(image(\"a.png\") 1x, \"http://evil.test/x.png\" 2x)}b{c:image-set(linear-gradient(red, blue) 1x, \"http://evil.test/y.png\" 2x)}", &mut m);
        assert!(!out.contains("evil"), "{out}");
        assert!(out.contains("image(\"r0\") 1x") && out.contains("linear-gradient(red, blue) 1x"), "{out}");
    }

    #[test]
    fn imports_are_inlined_with_media_and_layers_and_depth_is_bounded() {
        let mut m = Map::new(&[("http://s.test/img/i.png", "r5")], &[
            ("http://s.test/dir/a.css", "p{background:url(../img/i.png)}@import \"b.css\";"),
            ("http://s.test/dir/b.css", "q{color:red}@import \"b.css\";"),
        ]);
        let out = run("@import url(a.css) screen and (min-width:600px);@import \"missing.css\";x{y:z}", &mut m);
        assert!(out.contains("@media screen and (min-width:600px){p{background:url(\"r5\")}"), "{out}");
        assert!(out.contains("q{color:red}") && out.contains("x{y:z}"), "{out}");
        assert!(!out.contains("@import"), "{out}");
        let layered = run("@import url(a.css) layer(base);", &mut m);
        assert!(layered.contains("@layer base{p{background"), "{layered}");
    }

    #[test]
    fn active_content_is_dropped_and_angle_brackets_never_survive() {
        let mut m = Map::new(&[], &[]);
        let out = run("a{width:expression(alert(1));behavior:url(x.htc);-moz-binding:url(x);color:red}b::after{content:\"</style><script>alert(1)</script>\"}/* </style><script> */c{d:e}<!-- f{g:h} -->", &mut m);
        assert!(!out.contains("expression") && !out.contains("behavior") && !out.contains("-moz-binding"), "{out}");
        assert!(out.contains("color:red") && out.contains("c{d:e}"), "{out}");
        assert!(!out.contains('<'), "{out}");
        // 태그 시작이 될 수 있는 `<`(글자·`/`·`!`·`?` 앞)는 어느 자리에 있든 남지 않는다
        let odd = run("a{b:c<d}e<!--f{g:h}i</j{k:l}m<?n{o:p}@media (width<x) and (a <script){q{r:s}}", &mut m);
        assert!(!odd.contains("<d") && !odd.contains("<!") && !odd.contains("</") && !odd.contains("<?") && !odd.contains("<x") && !odd.contains("<s"), "{odd}");
    }

    #[test]
    fn media_range_syntax_keeps_its_less_than_signs() {
        // `(width <= 1441px)`를 `(width  = 1441px)`로 만들면 질의가 맞지 않아 그 아래 규칙이 통째로 적용되지 않는다(MDN 바닥 광고 배치)
        let mut m = Map::new(&[], &[]);
        let out = run("@media (width <= 1441px){a{b:c}}@media (400px < width < 700px){d{e:f}}@media (width<600px){g{h:i}}@media (width >= 10px) and (height <= 20px){j{k:l}}", &mut m);
        for want in ["(width <= 1441px)", "(400px < width < 700px)", "(width<600px)", "(height <= 20px)"] {
            assert!(out.contains(want), "{want} in {out}");
        }
        // `@import ... (width <= 1px)` 조건도 같다
        let mut m = Map::new(&[], &[("http://s.test/dir/a.css", "p{q:r}")]);
        let imported = run("@import url(a.css) (width <= 1441px);", &mut m);
        assert!(imported.contains("@media (width <= 1441px){p{q:r}}"), "{imported}");
    }

    #[test]
    fn charset_and_namespace_rules_are_dropped_and_other_at_rules_pass() {
        let mut m = Map::new(&[], &[]);
        let out = run("@charset \"utf-8\";@namespace svg url(http://www.w3.org/2000/svg);@media (min-width:1px){a{b:c}}@keyframes k{to{x:y}}", &mut m);
        assert!(!out.contains("charset") && !out.contains("w3.org") && out.contains("@media (min-width:1px){a{b:c}}") && out.contains("@keyframes k{to{x:y}}"), "{out}");
    }
}
