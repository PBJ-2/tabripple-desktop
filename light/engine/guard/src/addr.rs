//! 주소 분류: 바깥(공개 인터넷)으로 보내도 되는 목적지인가.
//! 근거: IANA IPv4 Special-Purpose Address Registry, IANA IPv6 Special-Purpose Address Registry (RFC 6890, RFC 8190 및 후속 갱신),
//! RFC 6052(NAT64), RFC 3056(6to4), RFC 4380(Teredo), RFC 5214(ISATAP), RFC 6761·6762·8375(특수 이름). 확인일 2026-11-17.
//! 보수적으로 판정한다: 레지스트리에서 "전역 도달 가능"이 아니거나 용도가 불분명한 구간은 모두 막는다.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// IPv4가 금지 구간이면 그 이유.
pub fn forbidden_v4(a: Ipv4Addr) -> Option<&'static str> {
    let o = a.octets();
    Some(match o {
        [0, ..] => "this-network (0.0.0.0/8)",
        [10, ..] => "private use (10.0.0.0/8)",
        [100, b, ..] if b & 0xC0 == 64 => "shared address space (100.64.0.0/10)",
        [127, ..] => "loopback (127.0.0.0/8)",
        [169, 254, ..] => "link-local (169.254.0.0/16)",
        [172, b, ..] if b & 0xF0 == 16 => "private use (172.16.0.0/12)",
        [192, 0, 0, _] => "IETF protocol assignments (192.0.0.0/24)",
        [192, 0, 2, _] => "documentation (192.0.2.0/24)",
        [192, 88, 99, _] => "deprecated 6to4 relay anycast (192.88.99.0/24)",
        [192, 168, ..] => "private use (192.168.0.0/16)",
        [198, b, ..] if b & 0xFE == 18 => "benchmarking (198.18.0.0/15)",
        [198, 51, 100, _] => "documentation (198.51.100.0/24)",
        [203, 0, 113, _] => "documentation (203.0.113.0/24)",
        [224..=239, ..] => "multicast (224.0.0.0/4)",
        [240..=255, ..] => "reserved (240.0.0.0/4, includes broadcast)",
        _ => return None,
    })
}

/// IPv6가 금지 구간이면 그 이유. IPv4를 품은 주소(매핑·NAT64·6to4·ISATAP)는 품은 IPv4를 같은 규칙으로 본다.
pub fn forbidden_v6(a: Ipv6Addr) -> Option<&'static str> {
    let s = a.segments();
    if a.is_unspecified() {
        return Some("unspecified (::/128)");
    }
    if a.is_loopback() {
        return Some("loopback (::1/128)");
    }
    let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // ::ffff:0:0/96 IPv4 매핑 주소
    if s[..5] == [0; 5] && s[5] == 0xffff {
        return forbidden_v4(embedded(s[6], s[7])).map(|_| "IPv4-mapped address of a non-public IPv4");
    }
    // ::/96 IPv4 호환(폐기됨)
    if s[..6] == [0; 6] {
        return Some("IPv4-compatible address (::/96, deprecated)");
    }
    // 64:ff9b::/96 NAT64, 64:ff9b:1::/48 지역 사용
    if s[0] == 0x64 && s[1] == 0xff9b {
        if s[2] == 1 {
            return Some("local-use NAT64 (64:ff9b:1::/48)");
        }
        if s[2..6] == [0; 4] {
            return forbidden_v4(embedded(s[6], s[7])).map(|_| "NAT64 address of a non-public IPv4");
        }
    }
    // 100::/64 폐기 전용
    if s[0] == 0x100 && s[1..4] == [0; 3] {
        return Some("discard-only (100::/64)");
    }
    // 2001::/23 IETF 프로토콜 할당(Teredo 2001::/32, 벤치마킹 2001:2::/48, ORCHID 포함)
    if s[0] == 0x2001 && s[1] < 0x0200 {
        return Some("IETF protocol assignments (2001::/23)");
    }
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return Some("documentation (2001:db8::/32)");
    }
    if s[0] == 0x3fff && s[1] < 0x1000 {
        return Some("documentation (3fff::/20)");
    }
    // 2002::/16 6to4: 품은 IPv4가 막힌 구간이면 막는다
    if s[0] == 0x2002 {
        return forbidden_v4(embedded(s[1], s[2])).map(|_| "6to4 address of a non-public IPv4");
    }
    if s[0] == 0x5f00 {
        return Some("segment routing SIDs (5f00::/16)");
    }
    if s[0] & 0xfe00 == 0xfc00 {
        return Some("unique local (fc00::/7)");
    }
    if s[0] & 0xffc0 == 0xfe80 {
        return Some("link-local (fe80::/10)");
    }
    if s[0] & 0xffc0 == 0xfec0 {
        return Some("deprecated site-local (fec0::/10)");
    }
    if s[0] & 0xff00 == 0xff00 {
        return Some("multicast (ff00::/8)");
    }
    // ISATAP: 인터페이스 ID가 [0200]:5efe:IPv4
    if (s[4] == 0 || s[4] == 0x0200) && s[5] == 0x5efe {
        return forbidden_v4(embedded(s[6], s[7])).map(|_| "ISATAP address of a non-public IPv4");
    }
    None
}

pub fn forbidden_reason(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(a) => forbidden_v4(a),
        IpAddr::V6(a) => forbidden_v6(a),
    }
}

/// 공개 인터넷으로 보내면 안 되는 주소인가.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    forbidden_reason(ip).is_some()
}

/// 이름 풀이 결과 검사: 비었거나 하나라도 금지 주소이면 전체를 거부한다(섞인 답으로 우회하지 못하게).
pub fn check_resolved(host: &str, ips: &[IpAddr]) -> Result<(), String> {
    if ips.is_empty() {
        return Err(format!("could not resolve '{host}': no addresses"));
    }
    for ip in ips {
        if let Some(why) = forbidden_reason(*ip) {
            return Err(format!("SSRF blocked: '{host}' resolves to {ip}, which is not a public address ({why})"));
        }
    }
    Ok(())
}

/// 이름만으로 사설·로컬을 가리키는 호스트인가(IP 문자열이 아닌 이름). 막을 이유가 있으면 그 이유.
/// 끝의 점은 무시한다(`localhost.`). 점 없는 한 단어 이름도 막는다(사내 이름을 풀이 없이 거르기 위해).
pub fn special_name_reason(host: &str) -> Option<String> {
    let lowered = host.to_ascii_lowercase();
    let name = lowered.trim_end_matches('.');
    if name.is_empty() {
        return Some("host name is empty".into());
    }
    // 이름을 오른쪽(최상위) 라벨부터 본다. 아래 이름들은 어떤 DNS 답과도 상관없이 이 기계나 이 망 안을 뜻한다.
    let labels: Vec<&str> = name.rsplit('.').collect();
    if labels.len() == 1 {
        // 라벨이 하나인 이름은 프록시나 검색 도메인이 사내 이름으로 풀 수 있다
        return Some(format!("'{name}' has a single label"));
    }
    let top = labels[0];
    if top == "localhost" {
        // RFC 6761 6.3: localhost와 그 하위 이름은 루프백이다
        return Some(format!("'{name}' is a loopback name (RFC 6761)"));
    }
    // 망 안에서만 풀리는 최상위 이름: RFC 6762 .local, RFC 6761 .localdomain 관행, 흔한 사설 최상위 이름
    const PRIVATE_TOP: [&str; 8] = ["local", "localdomain", "internal", "intranet", "lan", "home", "corp", "private"];
    if PRIVATE_TOP.contains(&top) {
        return Some(format!("'{name}' ends in the private top-level name .{top}"));
    }
    // RFC 8375 home.arpa, 역방향 조회 영역(주소를 이름 모양으로 쓴 것)
    let rooted_at = |zone: &[&str]| labels.len() >= zone.len() && labels.iter().zip(zone).all(|(have, want)| have == want);
    if rooted_at(&["arpa", "home"]) || rooted_at(&["arpa", "in-addr"]) || rooted_at(&["arpa", "ip6"]) {
        return Some(format!("'{name}' is inside a private or reverse-lookup zone under .arpa"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn ipv4_special_purpose_ranges_are_blocked_at_their_edges() {
        for bad in [
            "0.0.0.0", "0.255.255.255", "10.0.0.0", "10.255.255.255", "100.64.0.0", "100.127.255.255", "100.100.100.200", "127.0.0.1", "127.255.255.254",
            "169.254.0.0", "169.254.169.254", "172.16.0.0", "172.31.255.255", "192.0.0.1", "192.0.2.9", "192.88.99.1", "192.168.0.0", "192.168.255.255",
            "198.18.0.0", "198.19.255.255", "198.51.100.7", "203.0.113.200", "224.0.0.1", "239.255.255.255", "240.0.0.1", "255.255.255.255",
        ] {
            assert!(is_forbidden_ip(ip(bad)), "{bad} must be blocked");
        }
        for good in [
            "1.1.1.1", "8.8.8.8", "93.184.216.34", "9.255.255.255", "11.0.0.0", "100.63.255.255", "100.128.0.0", "126.255.255.255", "128.0.0.1", "169.253.255.255",
            "169.255.0.0", "172.15.255.255", "172.32.0.0", "192.0.1.1", "192.0.3.1", "192.167.255.255", "192.169.0.0", "198.17.255.255", "198.20.0.0", "223.255.255.255",
        ] {
            assert!(!is_forbidden_ip(ip(good)), "{good} must be allowed");
        }
    }

    #[test]
    fn ipv6_special_purpose_ranges_and_embedded_ipv4() {
        for bad in [
            "::", "::1", "::2", "::ffff:127.0.0.1", "::ffff:10.1.2.3", "::ffff:169.254.169.254", "64:ff9b::7f00:1", "64:ff9b::a00:1", "64:ff9b:1::1", "100::1",
            "2001::1", "2001:0:4136:e378:8000:63bf:3fff:fdd2", "2001:2::1", "2001:db8::1", "3fff::1", "2002:7f00:1::1", "2002:a00:1::", "5f00::1", "fc00::1",
            "fd00::1", "fdff:ffff::1", "fe80::1", "febf::1", "fec0::1", "ff02::1", "::0.0.0.1", "fe80::5efe:10.0.0.1", "fe80::200:5efe:127.0.0.1",
        ] {
            assert!(is_forbidden_ip(ip(bad)), "{bad} must be blocked");
        }
        for good in ["2606:4700:4700::1111", "2001:4860:4860::8888", "2a00:1450:4001::200e", "2001:200::1", "64:ff9b::808:808", "::ffff:8.8.8.8", "2002:808:808::1", "2620:4f:8000::1"] {
            assert!(!is_forbidden_ip(ip(good)), "{good} must be allowed");
        }
    }

    #[test]
    fn one_bad_answer_rejects_the_whole_set() {
        assert!(check_resolved("a.test", &[ip("93.184.216.34"), ip("2606:4700::1")]).is_ok());
        let e = check_resolved("a.test", &[ip("93.184.216.34"), ip("127.0.0.1")]).unwrap_err();
        assert!(e.contains("SSRF") && e.contains("127.0.0.1"), "{e}");
        assert!(check_resolved("a.test", &[ip("::1"), ip("93.184.216.34")]).is_err());
        assert!(check_resolved("a.test", &[]).unwrap_err().contains("no addresses"));
    }

    #[test]
    fn special_names_are_blocked_but_ordinary_names_are_not() {
        for bad in ["localhost", "LOCALHOST.", "a.localhost", "localhost.localdomain", "printer.local", "x.y.local.", "metadata.google.internal", "intranet", "router.lan", "nas.home.arpa", "10.in-addr.arpa", "db.corp", ""] {
            assert!(special_name_reason(bad).is_some(), "{bad:?} must be blocked");
        }
        for good in ["example.com", "www.naver.com", "localhost.example.com", "notlocal.com", "mylocal.com", "internal.example.org", "lan.example.net", "a.test"] {
            assert!(special_name_reason(good).is_none(), "{good:?} must be allowed");
        }
    }
}
