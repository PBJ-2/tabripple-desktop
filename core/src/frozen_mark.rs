//! 옛 동결 탭 제목 표지(`⏸ `)를 벗기는 호환 도구. 동결 탭은 이제 제목에 표지를 붙이지 않는다: 흐리게 그린 사이트 아이콘과 점선 고리(`frozen_icon`)가 동결 탭을 알려 준다.
//!
//! 그러나 표지가 붙은 채로 저장된 복사본·세션·보관함·동기화 기록·북마크가 디스크에 남아 있을 수 있다. 그런 옛 제목은 읽을 때마다 여기서 벗긴다.
//! 컨트롤러가 대상 정보에서 제목을 받는 자리(`tab_title`)에서 한 번에 벗기고, 다른 곳에서 따로 벗기지 않는다. 새로 표지를 붙이는 곳은 없다.

/// 옛 동결 탭 제목 앞에 붙던 표지. 지금은 붙이지 않고 벗기는 데만 쓴다.
pub const MARK: &str = "⏸";

/// 옛 표지와 공백을 한 번 벗긴다. 표지가 없으면 그대로 돌려준다.
pub fn strip(title: &str) -> &str {
    title.strip_prefix(MARK).and_then(|t| t.strip_prefix(' ')).unwrap_or(title)
}

/// 대상 정보에서 받은 제목을 기록에 넣을 제목으로 바꾼다. 동결 화면(`url`이 동결 주소)일 때만 옛 표지를 벗긴다:
/// 보통 사이트의 제목이 우연히 표지로 시작해도 건드리지 않는다.
pub fn tab_title<'a>(base: &str, url: &str, title: &'a str) -> &'a str {
    if crate::frozen_url::is_frozen(base, url) { strip(title) } else { title }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "tabripple://frozen/";

    #[test]
    fn legacy_mark_is_stripped_once() {
        for t in ["네이버 메일", "", "a <b> & c", "⏸ 이미 표지로 시작하는 제목", "  앞 공백"] {
            assert_eq!(strip(&format!("{MARK} {t}")), t, "{t:?}");
        }
    }

    #[test]
    fn strip_leaves_unmarked_titles_alone() {
        assert_eq!(strip("그냥 제목"), "그냥 제목");
        assert_eq!(strip(MARK), MARK);
        assert_eq!(strip(&format!("{MARK}붙은 글자")), format!("{MARK}붙은 글자"));
    }

    #[test]
    fn only_frozen_urls_are_stripped() {
        let marked = format!("{MARK} 메일");
        assert_eq!(tab_title(B, "tabripple://frozen/abc?u=https%3A%2F%2Fa.com", &marked), "메일");
        // 보통 사이트의 제목이 표지로 시작하면 그 제목이 원래 제목이다
        assert_eq!(tab_title(B, "https://a.com/", &marked), marked);
    }
}
