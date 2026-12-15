//! 응답 바이트를 글자로 바꾸기: 문자 인코딩 선택.
//!
//! 근거: WHATWG HTML 13.2.3.2 "determining the character encoding"(BOM, 전송 계층 지정, meta 미리 읽기)와
//! Encoding Standard의 label 규칙(`encoding_rs::Encoding::for_label`).
//! 순서는 BOM > HTTP `Content-Type`의 charset > 앞 1024바이트의 `<meta>` > UTF-8로 읽히면 UTF-8 > windows-1252.
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252};

/// meta를 찾는 바이트 수(표준의 1024).
const PRESCAN_BYTES: usize = 1024;

/// 디코딩 결과와 고른 인코딩의 이름.
pub struct Decoded {
    pub text: String,
    pub encoding: &'static str,
    /// 인코딩을 고른 근거(`bom`·`header`·`meta`·`utf8`·`fallback`).
    pub source: &'static str,
    /// 변환 중 잘못된 바이트를 대체 문자로 바꾼 적이 있다.
    pub had_errors: bool,
}

/// `Content-Type` 값에서 charset 매개변수의 label. WHATWG MIME Sniffing 4.4 "parse a MIME type"으로 읽으므로 따옴표 안의 `;`는
/// 구분자가 아니고, 같은 이름이 여러 번 나오면 처음 것이 이긴다. MIME 형식이 아니면 None이다.
pub fn charset_of_content_type(value: &str) -> Option<String> {
    let v = parse_mime_parameters(value)?.into_iter().find(|(k, _)| k == "charset")?.1;
    // 표준에는 없지만 작은따옴표로 감싼 label(`charset='EUC-KR'`)도 받아 온 기존 동작을 유지한다
    let v = v.trim_matches('\'').trim();
    if v.is_empty() { None } else { Some(v.to_owned()) }
}

/// MIME Sniffing 2 "HTTP token code point" 과 "HTTP quoted-string token code point".
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}
fn is_quoted_char(c: char) -> bool {
    matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{FF}')
}

/// MIME Sniffing 4.4 "parse a MIME type"의 매개변수 목록(이름은 소문자, 처음 나온 이름만, 값은 따옴표를 벗긴 것). 형식이 틀리면 None.
fn parse_mime_parameters(input: &str) -> Option<Vec<(String, String)>> {
    let is_ws = |c: char| matches!(c, '\t' | '\n' | '\r' | ' ');
    let chars: Vec<char> = input.trim_matches(is_ws).chars().collect();
    let mut pos = 0;
    let collect_until = |pos: &mut usize, stop: &[char]| -> String {
        let start = *pos;
        while *pos < chars.len() && !stop.contains(&chars[*pos]) {
            *pos += 1;
        }
        chars[start..*pos].iter().collect()
    };
    // type·subtype: 비어 있거나 token이 아니면 실패
    let ty = collect_until(&mut pos, &['/']);
    if ty.is_empty() || !ty.chars().all(is_token_char) || pos >= chars.len() {
        return None;
    }
    pos += 1;
    let sub = collect_until(&mut pos, &[';']);
    let sub = sub.trim_end_matches(is_ws);
    if sub.is_empty() || !sub.chars().all(is_token_char) {
        return None;
    }
    let mut params: Vec<(String, String)> = Vec::new();
    while pos < chars.len() {
        pos += 1; // ';'
        while pos < chars.len() && is_ws(chars[pos]) {
            pos += 1;
        }
        let name = collect_until(&mut pos, &[';', '=']).to_ascii_lowercase();
        if pos < chars.len() {
            if chars[pos] == ';' {
                continue;
            }
            pos += 1; // '='
        }
        if pos >= chars.len() {
            break;
        }
        let value = if chars[pos] == '"' {
            // HTTP quoted-string 읽기(extract-value): `\`는 다음 글자를 그대로 넣는다
            pos += 1;
            let mut v = String::new();
            loop {
                v.push_str(&collect_until(&mut pos, &['"', '\\']));
                if pos >= chars.len() {
                    break;
                }
                let q = chars[pos];
                pos += 1;
                if q == '\\' {
                    match chars.get(pos) {
                        Some(&c) => {
                            v.push(c);
                            pos += 1;
                        }
                        None => {
                            v.push('\\');
                            break;
                        }
                    }
                } else {
                    break;
                }
            }
            collect_until(&mut pos, &[';']); // 닫는 따옴표 뒤의 나머지는 버린다
            v
        } else {
            let v = collect_until(&mut pos, &[';']);
            let v = v.trim_end_matches(is_ws);
            if v.is_empty() {
                continue;
            }
            v.to_owned()
        };
        if !name.is_empty() && name.chars().all(is_token_char) && value.chars().all(is_quoted_char) && !params.iter().any(|(k, _)| *k == name) {
            params.push((name, value));
        }
    }
    Some(params)
}

/// WHATWG HTML 13.2.3.2 "prescan a byte stream to determine its encoding"의 "get an attribute".
/// `pos`에서 속성 하나를 읽어 (소문자 이름, 소문자 값)과 다음 위치를 돌려준다. 더 읽을 속성이 없으면(`>`나 끝) None과 그 위치.
fn get_attribute(b: &[u8], mut pos: usize) -> (Option<(Vec<u8>, Vec<u8>)>, usize) {
    let is_space = |c: u8| matches!(c, 0x09 | 0x0A | 0x0C | 0x0D | 0x20);
    // 1. 공백과 `/`는 건너뛴다
    while pos < b.len() && (is_space(b[pos]) || b[pos] == b'/') {
        pos += 1;
    }
    // 2. `>`에서는 속성이 없다
    if pos >= b.len() || b[pos] == b'>' {
        return (None, pos);
    }
    let mut name: Vec<u8> = Vec::new();
    let mut value: Vec<u8> = Vec::new();
    // 4~5. 이름
    loop {
        let Some(&c) = b.get(pos) else { return (Some((name, value)), pos) };
        match c {
            b'=' if !name.is_empty() => {
                pos += 1;
                break;
            }
            c if is_space(c) => {
                // 6. 공백 뒤에 `=`가 오지 않으면 값 없는 속성이다
                while pos < b.len() && is_space(b[pos]) {
                    pos += 1;
                }
                if b.get(pos) != Some(&b'=') {
                    return (Some((name, value)), pos);
                }
                pos += 1;
                break;
            }
            b'/' | b'>' => return (Some((name, value)), pos),
            c => name.push(c.to_ascii_lowercase()),
        }
        pos += 1;
    }
    // 9. 값 앞의 공백
    while pos < b.len() && is_space(b[pos]) {
        pos += 1;
    }
    let Some(&first) = b.get(pos) else { return (Some((name, value)), pos) };
    match first {
        q @ (b'"' | b'\'') => {
            pos += 1;
            while let Some(&c) = b.get(pos) {
                pos += 1;
                if c == q {
                    return (Some((name, value)), pos);
                }
                value.push(c.to_ascii_lowercase());
            }
            (Some((name, value)), pos)
        }
        b'>' => (Some((name, value)), pos),
        _ => {
            while let Some(&c) = b.get(pos) {
                if is_space(c) || c == b'>' {
                    break;
                }
                value.push(c.to_ascii_lowercase());
                pos += 1;
            }
            (Some((name, value)), pos)
        }
    }
}

/// 라벨 하나를 인코딩으로("get an encoding"). 모르는 라벨이면 None.
fn encoding_of_label(label: &[u8]) -> Option<&'static Encoding> {
    Encoding::for_label(label)
}

/// "algorithm for extracting a character encoding from a meta element": `content` 값 안의 `charset=` 뒤 라벨.
fn encoding_from_content(content: &[u8]) -> Option<&'static Encoding> {
    let is_space = |c: u8| matches!(c, 0x09 | 0x0A | 0x0C | 0x0D | 0x20);
    let mut pos = 0;
    loop {
        // 2. "charset"을 대소문자 무시로 찾는다
        let at = content[pos..].windows(7).position(|w| w.eq_ignore_ascii_case(b"charset"))?;
        pos += at + 7;
        // 3. 뒤따르는 공백
        while pos < content.len() && is_space(content[pos]) {
            pos += 1;
        }
        // 4. `=`가 아니면 그 글자 바로 앞에서 다시 찾는다
        if content.get(pos) != Some(&b'=') {
            continue;
        }
        pos += 1;
        // 5. `=` 뒤의 공백
        while pos < content.len() && is_space(content[pos]) {
            pos += 1;
        }
        let rest = &content[pos..];
        // 6. 따옴표로 감쌌으면 짝이 맞는 따옴표까지, 아니면 공백이나 `;` 앞까지
        return match rest.first() {
            Some(&q @ (b'"' | b'\'')) => {
                let end = rest[1..].iter().position(|&c| c == q)?;
                encoding_of_label(&rest[1..1 + end])
            }
            Some(_) => {
                let end = rest.iter().position(|&c| is_space(c) || c == b';').unwrap_or(rest.len());
                encoding_of_label(&rest[..end])
            }
            None => None,
        };
    }
}

/// 앞 1024바이트를 표준의 미리 읽기 알고리즘으로 훑어 `<meta>`가 정한 인코딩을 찾는다.
/// 주석 안과 `<meta>`가 아닌 태그의 속성은 보지 않고, 모르는 라벨이나 `http-equiv`가 맞지 않는 `content`는 건너뛰고 다음 `<meta>`를 본다.
fn prescan(b: &[u8]) -> Option<&'static Encoding> {
    let is_space = |c: u8| matches!(c, 0x09 | 0x0A | 0x0C | 0x0D | 0x20);
    let mut pos = 0;
    while pos < b.len() {
        if b[pos] != b'<' {
            pos += 1;
            continue;
        }
        let rest = &b[pos..];
        if rest.starts_with(b"<!--") {
            // `<!-->`처럼 여는 대시를 닫는 데 다시 쓸 수 있다: 두 번째 대시 뒤에서부터 `-->`를 찾는다
            match b[pos + 2..].windows(3).position(|w| w == b"-->") {
                Some(p) => pos = pos + 2 + p + 3,
                None => return None,
            }
        } else if rest.len() >= 6 && rest[1..5].eq_ignore_ascii_case(b"meta") && (is_space(rest[5]) || rest[5] == b'/') {
            pos += 5;
            let mut seen: Vec<Vec<u8>> = Vec::new();
            let (mut got_pragma, mut need_pragma, mut charset): (bool, Option<bool>, Option<&'static Encoding>) = (false, None, None);
            loop {
                let (attr, next) = get_attribute(b, pos);
                pos = next;
                let Some((name, value)) = attr else { break };
                if seen.contains(&name) {
                    continue;
                }
                match name.as_slice() {
                    b"http-equiv" if value == b"content-type" => got_pragma = true,
                    b"content" => {
                        if charset.is_none() {
                            if let Some(e) = encoding_from_content(&value) {
                                charset = Some(e);
                                need_pragma = Some(true);
                            }
                        }
                    }
                    b"charset" => {
                        charset = encoding_of_label(&value);
                        need_pragma = Some(false);
                    }
                    _ => {}
                }
                seen.push(name);
            }
            // 처리: 근거 없이 지정한 charset은 건너뛰고, 해석에 실패한 라벨도 건너뛴다
            let usable = match need_pragma {
                None => false,
                Some(true) => got_pragma,
                Some(false) => true,
            };
            if usable {
                if let Some(e) = charset {
                    // 바이트가 ASCII 호환으로 읽혔으므로 UTF-16은 UTF-8로, x-user-defined는 windows-1252로 본다
                    return Some(if e == UTF_16LE || e == UTF_16BE {
                        UTF_8
                    } else if e == encoding_rs::X_USER_DEFINED {
                        WINDOWS_1252
                    } else {
                        e
                    });
                }
            }
        } else if rest.len() >= 3 && (rest[1].is_ascii_alphabetic() || (rest[1] == b'/' && rest[2].is_ascii_alphabetic())) {
            // 다른 태그: 이름 끝까지 가서 속성을 모두 읽어 넘긴다(속성 값 안의 `>`나 `charset`을 태그 밖으로 오해하지 않는다)
            pos += 1;
            while pos < b.len() && !(is_space(b[pos]) || b[pos] == b'>') {
                pos += 1;
            }
            loop {
                let (attr, next) = get_attribute(b, pos);
                pos = next;
                if attr.is_none() {
                    break;
                }
            }
        } else if rest.len() >= 2 && matches!(rest[1], b'!' | b'/' | b'?') {
            // `<!`, `</`, `<?` 다음 글자가 문자가 아니면 `>`까지 건너뛴다
            match b[pos..].iter().position(|&c| c == b'>') {
                Some(p) => pos += p,
                None => return None,
            }
        } else {
            pos += 1;
        }
    }
    None
}

/// Encoding Standard "decode": BOM이 있으면 BOM이 인코딩을 정하고, 없으면 `label`이 가리키는 인코딩으로, label이 없거나 모르는 이름이면 UTF-8로 읽는다.
/// XHR의 텍스트 응답처럼 문서가 아닌 본문에 쓴다(meta 미리 읽기와 UTF-8 판별은 하지 않는다).
pub fn decode_with_label(bytes: &[u8], label: Option<&str>) -> String {
    let enc = label.and_then(|l| Encoding::for_label(l.trim().as_bytes())).unwrap_or(UTF_8);
    enc.decode(bytes).0.into_owned()
}

/// 바이트를 글자로 읽는다. `content_type`은 응답 헤더 값(없으면 None).
pub fn decode_html(bytes: &[u8], content_type: Option<&str>) -> Decoded {
    let (enc, source): (&'static Encoding, &'static str) = if let Some((e, _)) = Encoding::for_bom(bytes) {
        (e, "bom")
    } else if let Some(e) = content_type.and_then(charset_of_content_type).and_then(|l| Encoding::for_label(l.as_bytes())) {
        (e, "header")
    } else if let Some(e) = prescan(&bytes[..bytes.len().min(PRESCAN_BYTES)]) {
        // UTF-16·x-user-defined 치환은 prescan이 이미 했다(표준 규칙)
        (e, "meta")
    } else if std::str::from_utf8(bytes).is_ok() {
        (UTF_8, "utf8")
    } else {
        (WINDOWS_1252, "fallback")
    };
    let (text, _, had_errors) = enc.decode(bytes);
    Decoded { text: text.into_owned(), encoding: enc.name(), source, had_errors }
}
