//! `Page.captureSnapshot({format:"mhtml"})`가 돌려주는 MHTML(multipart/related)을 부분(`Part`)으로 쪼갠다.
//! 복사본의 HTML 판에서 MHTML은 문서가 아니라 **하위 자원(스타일시트·그림·글꼴)의 출처**로만 쓴다(문서는 살아 있는 DOM에서 온다).
use base64::Engine;

#[derive(Debug, Clone)]
pub struct Part {
    pub location: String,
    pub ctype: String,
    pub body: Vec<u8>,
}

/// 부분 수의 한도(넘으면 읽지 않는다: 자원이 지나치게 많은 페이지).
pub const MAX_PARTS: usize = 3000;

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() || hay.len() - from < needle.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// 머리글 묶음 하나의 크기 한도. 빈 줄을 이 안에서 못 찾으면 모양이 틀린 것이다.
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// `start`부터 머리글이 끝나는 빈 줄을 **한 번의 훑기로** 찾는다(`\n\n`과 `\r\n\r\n` 중 먼저 나오는 것). 훑는 범위는 `MAX_HEADER_BYTES`까지라
/// 부분이 많아도(그 뒤에 큰 부분이 있어도) 부분마다 나머지 전체를 다시 훑지 않는다. (머리글 글의 끝, 본문이 시작하는 위치)를 돌려준다.
fn blank_line(data: &[u8], start: usize) -> Option<(usize, usize)> {
    let stop = data.len().min(start.saturating_add(MAX_HEADER_BYTES));
    // 머리글이 비어 있다(바로 빈 줄)
    match data.get(start..) {
        Some([b'\n', ..]) => return Some((start, start + 1)),
        Some([b'\r', b'\n', ..]) => return Some((start, start + 2)),
        _ => {}
    }
    let mut i = start;
    while i < stop {
        if data[i] == b'\n' {
            // 이 줄바꿈 앞의 `\r`까지가 줄 끝이다
            let line_end = if i > start && data[i - 1] == b'\r' { i - 1 } else { i };
            match (data.get(i + 1), data.get(i + 2)) {
                (Some(b'\n'), _) => return Some((line_end, i + 2)),
                (Some(b'\r'), Some(b'\n')) => return Some((line_end, i + 3)),
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// `start`에서 시작하는 머리글 묶음을 읽는다(빈 줄까지). 머리글 이름은 소문자로, 이어진 줄은 한 줄로 합친다. 본문이 시작하는 위치도 돌려준다.
/// 빈 줄이 한도 안에 없으면 None.
fn header_block(data: &[u8], start: usize) -> Option<(Vec<(String, String)>, usize)> {
    let (end, body) = blank_line(data, start)?;
    let text = String::from_utf8_lossy(&data[start..end]).replace("\r\n", "\n");
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Some((out, body.min(data.len())))
}

fn get<'a>(h: &'a [(String, String)], k: &str) -> Option<&'a str> {
    h.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn qp_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    while i < input.len() {
        let b = input[i];
        if b == b'=' {
            if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if input.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if let (Some(h), Some(l)) = (input.get(i + 1).and_then(|b| hex(*b)), input.get(i + 2).and_then(|b| hex(*b))) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    out
}

fn boundary_of(ct: &str) -> Option<String> {
    let i = ct.to_ascii_lowercase().find("boundary=")?;
    let v = ct[i + 9..].trim();
    let v = v.strip_prefix('"').map(|r| r.split('"').next().unwrap_or("")).unwrap_or_else(|| v.split(';').next().unwrap_or("").trim());
    (!v.is_empty()).then(|| v.to_string())
}

/// MHTML 전체를 부분으로 쪼갠다. 모양이 틀리면(경계 없음·끊김) 오류.
pub fn parse(data: &[u8]) -> Result<Vec<Part>, String> {
    let (top, body_start) = header_block(data, 0).ok_or("bad top header")?;
    let boundary = get(&top, "content-type").and_then(boundary_of).ok_or("no multipart boundary")?;
    let delim = format!("--{boundary}");
    let mut parts = Vec::new();
    let mut pos = find(data, delim.as_bytes(), body_start).ok_or("no first boundary")?;
    loop {
        let line_end = find(data, b"\n", pos).ok_or("truncated")? + 1;
        if data[pos + delim.len()..].starts_with(b"--") {
            break;
        }
        if parts.len() >= MAX_PARTS {
            return Err("too many parts".into());
        }
        let (h, bstart) = header_block(data, line_end).ok_or("bad part header")?;
        let next = find(data, delim.as_bytes(), bstart).ok_or("no closing boundary")?;
        // 본문은 다음 경계 앞의 줄바꿈을 포함하지 않는다
        let mut bend = next;
        if bend > bstart && data[bend - 1] == b'\n' {
            bend -= 1;
        }
        if bend > bstart && data[bend - 1] == b'\r' {
            bend -= 1;
        }
        let raw = &data[bstart..bend.max(bstart)];
        let body = match get(&h, "content-transfer-encoding").map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("base64") => base64::engine::general_purpose::STANDARD.decode(raw.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<u8>>()).unwrap_or_default(),
            Some("quoted-printable") => qp_decode(raw),
            _ => raw.to_vec(),
        };
        parts.push(Part { location: get(&h, "content-location").unwrap_or("").to_string(), ctype: get(&h, "content-type").unwrap_or("").to_string(), body });
        pos = next;
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_parts_and_decodes_encodings() {
        let m = "MIME-Version: 1.0\r\nContent-Type: multipart/related; type=\"text/html\"; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/html\r\nContent-Location: http://a.test/\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n<p>caf=C3=A9 =\r\nx</p>\r\n--B\r\nContent-Type: image/png\r\nContent-Location: http://a.test/i.png\r\nContent-Transfer-Encoding: base64\r\n\r\nAQID\r\n--B--\r\n";
        let p = parse(m.as_bytes()).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].location.as_str(), p[0].ctype.as_str()), ("http://a.test/", "text/html"));
        assert_eq!(String::from_utf8(p[0].body.clone()).unwrap(), "<p>café x</p>");
        assert_eq!(p[1].body, vec![1, 2, 3]);
    }

    /// 부분이 수천 개 있고 그 뒤에 큰 부분이 있어도 선형 시간이다(예전에는 부분마다 나머지 전체에서 `\n\n`을 찾아 부분 수 x 전체 크기만큼 훑었다).
    #[test]
    fn many_parts_before_a_large_one_parse_in_linear_time() {
        let mut m = String::from("MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=\"B\"\r\n\r\n");
        for i in 0..2500 {
            m.push_str(&format!("--B\r\nContent-Type: text/css\r\nContent-Location: http://a.test/{i}.css\r\n\r\np{{}}\r\n"));
        }
        // 마지막 부분은 8MiB: 빈 줄 `\n\n`이 한 번도 없고 줄바꿈은 모두 `\r\n`이다
        let big = "x".repeat(8 * 1024 * 1024);
        m.push_str(&format!("--B\r\nContent-Type: image/png\r\nContent-Location: http://a.test/big.png\r\n\r\n{big}\r\n--B--\r\n"));
        let t = std::time::Instant::now();
        let p = parse(m.as_bytes()).unwrap();
        let took = t.elapsed();
        assert_eq!(p.len(), 2501);
        assert_eq!(p[2500].body.len(), 8 * 1024 * 1024);
        assert!(took < std::time::Duration::from_secs(3), "parsing took {took:?}");
    }

    #[test]
    fn a_header_block_without_a_blank_line_within_the_limit_is_rejected_and_lf_only_input_still_parses() {
        let long = format!("Content-Type: multipart/related; boundary=B\r\nX: {}\r\n", "a".repeat(MAX_HEADER_BYTES + 10));
        assert!(parse(long.as_bytes()).is_err());
        let lf = "Content-Type: multipart/related; boundary=B\n\n--B\nContent-Location: http://a.test/\n\nhi\n--B--\n";
        let p = parse(lf.as_bytes()).unwrap();
        assert_eq!((p.len(), p[0].location.as_str(), String::from_utf8_lossy(&p[0].body).as_ref()), (1, "http://a.test/", "hi"));
    }

    #[test]
    fn rejects_input_without_a_boundary_or_with_a_cut_part() {
        assert!(parse(b"Content-Type: text/plain\r\n\r\nhello").is_err());
        assert!(parse(b"Content-Type: multipart/related; boundary=B\r\n\r\n--B\r\nContent-Type: text/html\r\n\r\nno end").is_err());
    }
}
