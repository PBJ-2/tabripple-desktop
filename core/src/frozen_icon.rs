//! 동결 화면의 탭 아이콘. 크롬이 버려진 탭에 하는 것처럼, 원래 사이트 아이콘을 흐리게 그리고 점선 고리를 두른다.
//! 사이트 아이콘이 없거나 쓸 수 없으면 같은 모양의 지구본 그림을 쓴다.
//!
//! SVG는 바깥 그림을 불러올 수 없고 캔버스는 오염돼 읽을 수 없으니, 동결할 때 받아 둔 아이콘 바이트를 base64로 SVG 안에 넣어
//! `data:` 주소 하나로 만든다. 아이콘은 복사본과 함께 저장소에 암호화돼 남는다(`store`의 `icon` 파일).
//! 받은 바이트는 그림 종류와 구조를 확인하고 크기를 제한한다. 깨졌거나 너무 크면 버리고 지구본을 쓴다.
use base64::Engine;

/// 받아 두는 아이콘의 최대 바이트. 이보다 크면 쓰지 않는다.
pub const MAX_ICON_BYTES: usize = 64 * 1024;
/// 래스터 아이콘의 한 변 최대 픽셀.
const MAX_ICON_SIDE: u32 = 1024;
/// SVG 아이콘의 최대 바이트(글자라서 따로 더 작게 둔다).
const MAX_SVG_BYTES: usize = 32 * 1024;

/// 아이콘 바이트가 쓸 수 있는 그림이면 그 종류(MIME)를 돌려준다. 확인하는 것은 머리글과 구조까지이고 그림을 풀어 보지는 않는다.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.is_empty() || b.len() > MAX_ICON_BYTES {
        return None;
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png_ok(b).then_some("image/png");
    }
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let end = b.iter().rposition(|&c| c != 0)?;
        let ends = end >= 1 && b[end - 1] == 0xFF && b[end] == 0xD9;
        let side_ok = crate::freeze::jpeg_size(b).is_some_and(|(w, h)| (1..=MAX_ICON_SIDE).contains(&w) && (1..=MAX_ICON_SIDE).contains(&h));
        return (ends && side_ok).then_some("image/jpeg");
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let (w, h) = (u16::from_le_bytes([*b.get(6)?, *b.get(7)?]) as u32, u16::from_le_bytes([*b.get(8)?, *b.get(9)?]) as u32);
        let ok = (1..=MAX_ICON_SIDE).contains(&w) && (1..=MAX_ICON_SIDE).contains(&h) && b.last() == Some(&0x3B);
        return ok.then_some("image/gif");
    }
    if b.len() > 16 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let riff = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
        return (riff + 8 == b.len() || riff + 8 == b.len() - 1).then_some("image/webp");
    }
    if b.starts_with(&[0, 0, 1, 0]) {
        return ico_ok(b).then_some("image/x-icon");
    }
    svg_ok(b).then_some("image/svg+xml")
}

/// PNG: IHDR의 크기가 알맞고, 조각 길이가 파일 안에 맞게 이어져 IEND에서 끝난다.
fn png_ok(b: &[u8]) -> bool {
    let u32_at = |i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    if b.get(12..16) != Some(b"IHDR") || u32_at(8) != Some(13) {
        return false;
    }
    let (Some(w), Some(h)) = (u32_at(16), u32_at(20)) else { return false };
    if !(1..=MAX_ICON_SIDE).contains(&w) || !(1..=MAX_ICON_SIDE).contains(&h) {
        return false;
    }
    let mut i = 8;
    while i + 12 <= b.len() {
        let Some(len) = u32_at(i).map(|l| l as usize) else { return false };
        let kind = &b[i + 4..i + 8];
        let Some(next) = i.checked_add(12).and_then(|x| x.checked_add(len)) else { return false };
        if next > b.len() {
            return false;
        }
        if kind == b"IEND" {
            return true;
        }
        i = next;
    }
    false
}

/// ICO: 헤더의 항목 수가 알맞고 모든 항목의 데이터가 파일 안에 있다.
fn ico_ok(b: &[u8]) -> bool {
    let count = match b.get(4..6) {
        Some(c) => u16::from_le_bytes([c[0], c[1]]) as usize,
        None => return false,
    };
    if count == 0 || count > 64 || b.len() < 6 + count * 16 {
        return false;
    }
    (0..count).all(|n| {
        let e = &b[6 + n * 16..6 + n * 16 + 16];
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        size > 0 && off >= 6 + count * 16 && off.checked_add(size).is_some_and(|end| end <= b.len())
    })
}

/// SVG: 글자이고 `<svg`를 담고, 스크립트가 없다(그림으로만 쓰므로 스크립트는 돌지 않지만 받지 않는다).
fn svg_ok(b: &[u8]) -> bool {
    if b.len() > MAX_SVG_BYTES {
        return false;
    }
    let Ok(s) = std::str::from_utf8(b) else { return false };
    let l = s.to_ascii_lowercase();
    l.contains("<svg") && !l.contains("<script") && !l.contains("<foreignobject")
}

/// 탭 줄에 쓸 아이콘 SVG를 만든다. `icon`이 쓸 수 있는 그림이면 흐리게 그리고, 아니면 지구본을 그린다. 둘 다 점선 고리를 두른다.
pub fn compose_svg(icon: Option<&[u8]>) -> String {
    let mut s = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\" width=\"32\" height=\"32\">");
    match icon.and_then(|b| sniff(b).map(|m| (m, b))) {
        Some((mime, b)) => {
            let data = base64::engine::general_purpose::STANDARD.encode(b);
            s.push_str(&format!(
                "<image href=\"data:{mime};base64,{data}\" x=\"7\" y=\"7\" width=\"18\" height=\"18\" opacity=\"0.45\" preserveAspectRatio=\"xMidYMid meet\"/>"
            ));
        }
        None => s.push_str(
            "<g fill=\"none\" stroke=\"#5f6368\" stroke-width=\"1.5\" opacity=\"0.6\"><circle cx=\"16\" cy=\"16\" r=\"8\"/>\
<ellipse cx=\"16\" cy=\"16\" rx=\"3.6\" ry=\"8\"/><path d=\"M8 16h16\"/></g>",
        ),
    }
    s.push_str(
        "<circle cx=\"16\" cy=\"16\" r=\"14\" fill=\"none\" stroke=\"#80868b\" stroke-width=\"2.4\" stroke-linecap=\"round\" stroke-dasharray=\"0 4.4\"/></svg>",
    );
    s
}

/// `<link rel=icon href>`에 넣을 `data:` 주소.
pub fn data_url(icon: Option<&[u8]>) -> String {
    format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(compose_svg(icon)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(b"IEND");
        v.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        v
    }

    fn ico() -> Vec<u8> {
        let mut v = vec![0, 0, 1, 0, 1, 0];
        v.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
        v.extend_from_slice(&4u32.to_le_bytes());
        v.extend_from_slice(&22u32.to_le_bytes());
        v.extend_from_slice(&[1, 2, 3, 4]);
        v
    }

    fn decode(url: &str) -> String {
        let b = url.strip_prefix("data:image/svg+xml;base64,").unwrap();
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b).unwrap()).unwrap()
    }

    #[test]
    fn composes_faded_icon_with_a_dotted_ring() {
        let p = png(16, 16);
        let svg = compose_svg(Some(&p));
        assert!(svg.contains("data:image/png;base64,") && svg.contains("opacity=\"0.45\"") && svg.contains("stroke-dasharray"));
        assert!(!svg.contains("<ellipse"), "a usable icon replaces the globe");
        // 바깥에서 불러오는 것은 없다
        assert!(!svg.contains("href=\"http"), "nothing is loaded from outside");
        assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
        assert!(decode(&data_url(Some(&p))).contains("<image"));
        assert!(sniff(&ico()).is_some());
    }

    #[test]
    fn no_icon_draws_the_globe_in_the_same_treatment() {
        let svg = compose_svg(None);
        assert!(svg.contains("<ellipse") && !svg.contains("<image") && svg.contains("stroke-dasharray"));
        assert!(data_url(None).starts_with("data:image/svg+xml;base64,"));
    }

    #[test]
    fn corrupt_icons_fall_back_to_the_globe() {
        let mut truncated = png(16, 16);
        truncated.truncate(30);
        let mut bad_len = png(16, 16);
        bad_len[33..37].copy_from_slice(&u32::MAX.to_be_bytes());
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            b"not an image at all".to_vec(),
            b"\x89PNG\r\n\x1a\n".to_vec(),
            truncated,
            bad_len,
            vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3],
            b"GIF89a".to_vec(),
            vec![0, 0, 1, 0, 9, 0],
            b"RIFF\0\0\0\0WEBP".to_vec(),
            b"<svg><script>alert(1)</script></svg>".to_vec(),
            vec![0xFF; 40],
            png(0, 16),
        ];
        for c in &cases {
            assert!(sniff(c).is_none(), "{c:?}");
            assert_eq!(compose_svg(Some(c)), compose_svg(None));
        }
    }

    #[test]
    fn oversized_icons_are_dropped() {
        let mut big = png(16, 16);
        // IEND 앞에 큰 조각을 끼워 바이트 한도만 넘긴다
        let pad = vec![0u8; MAX_ICON_BYTES];
        let mut chunk = (pad.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(&pad);
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        let at = big.len() - 12;
        big.splice(at..at, chunk);
        assert!(big.len() > MAX_ICON_BYTES && sniff(&big).is_none());
        assert_eq!(compose_svg(Some(&big)), compose_svg(None));
        // 픽셀이 너무 큰 그림도 버린다
        assert!(sniff(&png(MAX_ICON_SIDE + 1, 16)).is_none());
        assert!(sniff(&png(MAX_ICON_SIDE, MAX_ICON_SIDE)).is_some());
        let svg = format!("<svg>{}</svg>", "a".repeat(MAX_SVG_BYTES));
        assert!(sniff(svg.as_bytes()).is_none());
        assert!(sniff(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").is_some());
    }
}
