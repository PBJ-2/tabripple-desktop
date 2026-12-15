//! 쿠키 날짜 해석: RFC 6265 5.1.1(관대한 날짜 구문 분석 알고리즘). 확인일 2026-11-17.
//! 결과는 유닉스 초(UTC)이다.

/// 구분자: 0x09, 0x20-0x2F, 0x3B-0x40, 0x5B-0x60, 0x7B-0x7E (RFC 6265 5.1.1의 `delimiter`)
fn is_delimiter(c: char) -> bool {
    matches!(c as u32, 0x09 | 0x20..=0x2F | 0x3B..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E)
}

/// 토큰 앞쪽의 숫자 `min..=max`개를 읽는다. 그 뒤에 숫자가 이어지면(= 더 길면) 실패한다. 남는 꼬리는 문법상 아무 문자열이다.
fn leading_digits(s: &str, min: usize, max: usize) -> Option<(u32, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n < min || n > max {
        return None;
    }
    Some((s[..n].parse().ok()?, &s[n..]))
}

fn parse_time(token: &str) -> Option<(u32, u32, u32)> {
    let (h, rest) = leading_digits(token, 1, 2)?;
    let rest = rest.strip_prefix(':')?;
    let (m, rest) = leading_digits(rest, 1, 2)?;
    let rest = rest.strip_prefix(':')?;
    let (s, _) = leading_digits(rest, 1, 2)?;
    Some((h, m, s))
}

fn month_of(token: &str) -> Option<u32> {
    const NAMES: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let head = token.get(..3)?.to_ascii_lowercase();
    NAMES.iter().position(|n| *n == head).map(|i| i as u32 + 1)
}

/// 1970-01-01부터의 일 수(그레고리력, 프롤렙틱).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// `Expires` 값을 유닉스 초로. 알고리즘이 실패를 정한 경우(필드 누락, 범위 밖) `None`이다.
pub fn parse_cookie_date(value: &str) -> Option<i64> {
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    for token in value.split(is_delimiter).filter(|t| !t.is_empty()) {
        if time.is_none() {
            if let Some(t) = parse_time(token) {
                time = Some(t);
                continue;
            }
        }
        if day.is_none() {
            if let Some((d, _)) = leading_digits(token, 1, 2) {
                day = Some(d);
                continue;
            }
        }
        if month.is_none() {
            if let Some(m) = month_of(token) {
                month = Some(m);
                continue;
            }
        }
        if year.is_none() {
            if let Some((y, _)) = leading_digits(token, 2, 4) {
                year = Some(y);
            }
        }
    }
    let ((h, mi, s), d, m, mut y) = (time?, day?, month?, year? as i64);
    if (70..=99).contains(&y) {
        y += 1900;
    } else if (0..=69).contains(&y) {
        y += 2000;
    }
    if !(1..=31).contains(&d) || y < 1601 || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    // 알고리즘은 달력에 없는 날(2월 30일 등)을 거부하라고 하지 않지만, 지어낸 시각을 만들지 않으려 거절한다
    if d > days_in_month(y, m) {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400 + (h * 3600 + mi * 60 + s) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_http_date_shapes_and_the_lenient_forms_parse() {
        // 2015-10-21 07:28:00 UTC = 1445412480
        for s in ["Wed, 21 Oct 2015 07:28:00 GMT", "Wednesday, 21-Oct-15 07:28:00 GMT", "Wed Oct 21 07:28:00 2015", "21 oct 2015 7:28:0", "Wed, 21-Oct-2015 07:28:00 UTC"] {
            assert_eq!(parse_cookie_date(s), Some(1_445_412_480), "{s}");
        }
        assert_eq!(parse_cookie_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        // 두 자리 해: 70-99는 19xx, 0-69는 20xx
        assert_eq!(parse_cookie_date("1 Jan 70 00:00:00"), Some(0));
        assert_eq!(parse_cookie_date("1 Jan 00 00:00:00"), Some(946_684_800));
    }

    #[test]
    fn broken_dates_are_ignored() {
        for s in ["", "garbage", "21 Oct 2015", "32 Oct 2015 07:28:00", "21 Oct 1600 07:28:00", "21 Oct 2015 24:00:00", "21 Oct 2015 07:60:00", "30 Feb 2015 07:28:00", "21 Foo 2015 07:28:00"] {
            assert_eq!(parse_cookie_date(s), None, "{s:?}");
        }
    }

    #[test]
    fn leap_days_count() {
        assert_eq!(parse_cookie_date("29 Feb 2024 00:00:00"), Some(1_709_164_800));
        assert_eq!(parse_cookie_date("29 Feb 2023 00:00:00"), None);
    }
}
