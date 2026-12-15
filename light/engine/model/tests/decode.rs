//! 문자 인코딩 선택 시험. 근거: WHATWG HTML 13.2.3.2, Encoding Standard의 label과 BOM 규칙.
use tabripple_read_model::decode::{charset_of_content_type, decode_html};

const HANGUL_EUC_KR: [u8; 4] = [0xC7, 0xD1, 0xB1, 0xDB]; // "한글"

fn page(head: &str, body: &[u8]) -> Vec<u8> {
    let mut v = head.as_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

#[test]
fn bom_beats_everything() {
    let mut b = vec![0xEF, 0xBB, 0xBF];
    b.extend_from_slice("한글".as_bytes());
    let d = decode_html(&b, Some("text/html; charset=euc-kr"));
    assert_eq!((d.text.as_str(), d.encoding, d.source), ("한글", "UTF-8", "bom"));
    let mut le = vec![0xFF, 0xFE];
    for u in "한a".encode_utf16() {
        le.extend_from_slice(&u.to_le_bytes());
    }
    let d = decode_html(&le, None);
    assert_eq!((d.text.as_str(), d.encoding, d.source), ("한a", "UTF-16LE", "bom"));
}

#[test]
fn the_http_charset_beats_meta() {
    let b = page("<meta charset=utf-8>", &HANGUL_EUC_KR);
    let d = decode_html(&b, Some("text/html; charset=\"EUC-KR\""));
    assert_eq!((d.text.ends_with("한글"), d.encoding, d.source), (true, "EUC-KR", "header"));
}

/// MIME Sniffing 4.4 "parse a MIME type": 따옴표 안의 `;`는 구분자가 아니고, 처음 나온 charset이 이긴다.
#[test]
fn charset_is_read_with_the_mime_type_parser() {
    let c = charset_of_content_type;
    assert_eq!(c("text/html; foo=\"a;charset=euc-kr\"; charset=utf-8").as_deref(), Some("utf-8"), "a quoted `;` does not start a parameter");
    assert_eq!(c("text/html; foo=\"a;b\"").as_deref(), None);
    assert_eq!(c("text/html;charset=euc-kr;charset=utf-8").as_deref(), Some("euc-kr"), "the first charset wins");
    assert_eq!(c("text/html; CHARSET=\"utf\\-8\"").as_deref(), Some("utf-8"), "names are case-insensitive and a backslash escapes");
    assert_eq!(c("text/html; charset=\"euc-kr\" junk; x=1").as_deref(), Some("euc-kr"), "text after the closing quote is dropped");
    assert_eq!(c("text/html; charset = utf-8").as_deref(), None, "a name with a trailing space is not a token");
    assert_eq!(c("  text/html;charset=utf-8  ").as_deref(), Some("utf-8"));
    assert_eq!(c("text/html;charset=utf-8 ;x=1").as_deref(), Some("utf-8"), "trailing whitespace of an unquoted value is stripped");
    assert_eq!(c("charset=utf-8"), None, "not a MIME type");
    assert_eq!(c("text/;charset=utf-8"), None);
    // 본문 해석에도 쓰인다: 따옴표 안의 가짜 charset에 속지 않는다
    let d = decode_html(&page("", &HANGUL_EUC_KR), Some("text/html; x=\"a;charset=utf-8\"; charset=euc-kr"));
    assert_eq!((d.text.as_str(), d.encoding, d.source), ("한글", "EUC-KR", "header"));
}

#[test]
fn meta_charset_in_both_spellings() {
    let a = decode_html(&page("<html><head><meta charset=euc-kr>", &HANGUL_EUC_KR), None);
    assert_eq!((a.text.ends_with("한글"), a.encoding, a.source), (true, "EUC-KR", "meta"));
    let b = decode_html(&page("<META HTTP-EQUIV='Content-Type' CONTENT='text/html; charset=windows-1252'>", &[0xE9]), None);
    assert_eq!((b.text.ends_with('é'), b.encoding, b.source), (true, "windows-1252", "meta"));
    let c = decode_html(&page("<meta http-equiv=\"content-type\" content=\"text/html;charset = Shift_JIS\">", &[0x82, 0xA0]), None);
    assert!(c.text.ends_with('あ'), "{:?}", c.text);
}

#[test]
fn a_meta_that_names_utf16_means_utf8() {
    let d = decode_html("<meta charset=utf-16>한글".as_bytes(), None);
    assert_eq!((d.text.ends_with("한글"), d.encoding), (true, "UTF-8"));
}

#[test]
fn undeclared_pages_are_utf8_when_they_validate_and_windows_1252_otherwise() {
    let d = decode_html("<p>한글 é".as_bytes(), None);
    assert_eq!((d.encoding, d.source, d.had_errors), ("UTF-8", "utf8", false));
    let d = decode_html(&page("<p>caf", &[0xE9, b'!']), None);
    assert_eq!((d.encoding, d.source), ("windows-1252", "fallback"));
    assert!(d.text.ends_with("café!"));
}

#[test]
fn only_the_first_kilobyte_is_scanned_for_meta() {
    let mut head = String::from("<!-- ");
    head.push_str(&"x".repeat(1_100));
    head.push_str(" --><meta charset=euc-kr>");
    let d = decode_html(&page(&head, &HANGUL_EUC_KR), None);
    assert_ne!(d.source, "meta");
}

#[test]
fn unknown_labels_are_ignored_and_bad_bytes_are_flagged() {
    let d = decode_html("<p>한글".as_bytes(), Some("text/html; charset=klingon"));
    assert_eq!((d.encoding, d.source), ("UTF-8", "utf8"));
    let d = decode_html(&[b'<', b'p', b'>', 0xFF, 0xFE, 0xFD, b'a'], Some("text/html; charset=utf-8"));
    assert!(d.had_errors);
    assert!(d.text.contains('\u{FFFD}'));
}

#[test]
fn content_type_charset_parsing() {
    assert_eq!(charset_of_content_type("text/html; charset=utf-8"), Some("utf-8".into()));
    assert_eq!(charset_of_content_type("text/html;Charset='EUC-KR' ; x=y"), Some("EUC-KR".into()));
    assert_eq!(charset_of_content_type("text/html"), None);
    assert_eq!(charset_of_content_type("text/html; charset="), None);
    assert_eq!(charset_of_content_type("text/html; boundary=charset=x"), None);
}
