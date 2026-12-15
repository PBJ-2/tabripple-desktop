//! 프록시 경로: 어떤 요청을 어느 프록시로 보내는가. 지원하는 프록시는 평문 HTTP 프록시(`http://`)뿐이다.
//! 근거: RFC 9110 9.3.6(CONNECT)과 7.1(요청 대상), RFC 7617(Basic 인증), 환경 변수 관례(`HTTP_PROXY`·`HTTPS_PROXY`·`ALL_PROXY`·`NO_PROXY`).
//! 확인일 2026-11-17. SOCKS·HTTPS 프록시는 지원하지 않고 요청을 거부한다(직접 연결로 되돌아가지 않는다: fail-closed).
use ipnet::IpNet;
use std::net::IpAddr;
use url::Url;

/// 연결할 프록시 하나.
#[derive(Clone)]
pub struct ProxyEndpoint {
    /// 대괄호 없는 호스트(이름 또는 IP).
    pub host: String,
    pub port: u16,
    /// `Proxy-Authorization` 헤더 값(`Basic ...`). 주소의 사용자 정보에서 만든다.
    pub authorization: Option<String>,
}

impl std::fmt::Debug for ProxyEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyEndpoint").field("host", &self.host).field("port", &self.port).field("authorization", &self.authorization.as_ref().map(|_| "<hidden>")).finish()
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// RFC 4648 4절 base64(패딩 있음).
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && b.len() >= i + 3 {
            if let (Some(hi), Some(lo)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16)) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

impl ProxyEndpoint {
    /// `http://[사용자:비밀번호@]호스트[:포트]`. 스킴이 없으면 `http://`로 본다. 그 밖의 스킴(`https`, `socks5` 등)은 지원하지 않는다.
    pub fn parse(raw: &str) -> Result<ProxyEndpoint, String> {
        // 스킴을 먼저 가른다(RFC 3986 3.1). 없으면 평문 프록시로 본다. 그 밖의 스킴은 검증한 주소로 고정할 수 없으므로 거부한다.
        let (scheme, authority_and_rest) = match raw.trim().split_once("://") {
            Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
            None => ("http".to_string(), raw.trim()),
        };
        if scheme != "http" {
            return Err(format!("{scheme}:// proxies are not supported (only http:// proxies are)"));
        }
        let parsed = Url::parse(&format!("http://{authority_and_rest}")).map_err(|_| "the proxy address is not a valid URL".to_string())?;
        let host = match parsed.host() {
            Some(url::Host::Domain(d)) if !d.is_empty() => d.to_string(),
            Some(url::Host::Ipv4(ip)) => ip.to_string(),
            // 대괄호는 주소 표기일 뿐이다: 연결에는 IP 자체를 쓴다
            Some(url::Host::Ipv6(ip)) => ip.to_string(),
            _ => return Err("the proxy address has no host".to_string()),
        };
        let port = match parsed.port_or_known_default() {
            Some(p) if p != 0 => p,
            _ => return Err("the proxy address has no valid port".to_string()),
        };
        // RFC 7617: `user-pass`는 `사용자 ":" 비밀번호`이고 UTF-8 바이트를 base64로 보낸다. 주소에서는 퍼센트 인코딩되어 있다.
        let user = parsed.username();
        let pass = parsed.password();
        let authorization = if user.is_empty() && pass.is_none() {
            None
        } else {
            let mut user_pass = percent_decode(user);
            user_pass.push(b':');
            user_pass.extend(percent_decode(pass.unwrap_or_default()));
            Some(format!("Basic {}", base64(&user_pass)))
        };
        Ok(ProxyEndpoint { host, port, authorization })
    }
}

#[derive(Debug, Clone)]
enum NoProxyRule {
    Net(IpNet),
    Ip(IpAddr),
    /// 소문자, 앞의 점 없음. 정확히 같거나 하위 도메인이면 일치한다.
    Domain(String),
}

#[derive(Debug, Clone)]
struct NoProxyEntry {
    rule: NoProxyRule,
    port: Option<u16>,
}

/// 환경 변수에서 읽은 프록시 설정. 읽은 시점의 값을 고정해 둔다.
#[derive(Debug, Clone, Default)]
pub struct ProxyEnv {
    http: Option<String>,
    https: Option<String>,
    all: Option<String>,
    no_proxy_all: bool,
    no_proxy: Vec<NoProxyEntry>,
}

fn first_env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
}

fn parse_no_proxy_entry(raw: &str) -> Option<NoProxyEntry> {
    let raw = raw.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    // `[v6]:포트`, `v6`, `v4:포트`, `이름:포트`
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let (h, tail) = rest.split_once(']')?;
        (h.to_string(), tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()))
    } else if raw.matches(':').count() == 1 {
        let (h, p) = raw.split_once(':')?;
        (h.to_string(), p.parse::<u16>().ok())
    } else {
        (raw, None)
    };
    let rule = if let Ok(net) = host.parse::<IpNet>() {
        NoProxyRule::Net(net)
    } else if let Ok(ip) = host.parse::<IpAddr>() {
        NoProxyRule::Ip(ip)
    } else {
        let d = host.trim_start_matches('*').trim_start_matches('.').trim_end_matches('.').to_string();
        if d.is_empty() {
            return None;
        }
        NoProxyRule::Domain(d)
    };
    Some(NoProxyEntry { rule, port })
}

impl ProxyEnv {
    /// 이 프로세스의 환경에서 읽는다. 소문자 이름을 먼저 본다(`HTTP_PROXY`는 CGI 환경에서 요청 헤더로 오염될 수 있는 관례 때문).
    pub fn from_env() -> ProxyEnv {
        ProxyEnv::from_values(
            first_env(&["http_proxy", "HTTP_PROXY"]),
            first_env(&["https_proxy", "HTTPS_PROXY"]),
            first_env(&["all_proxy", "ALL_PROXY"]),
            &first_env(&["no_proxy", "NO_PROXY"]).unwrap_or_default(),
        )
    }

    pub fn from_values(http: Option<String>, https: Option<String>, all: Option<String>, no_proxy: &str) -> ProxyEnv {
        let mut env = ProxyEnv { http, https, all, ..ProxyEnv::default() };
        for item in no_proxy.split([',', ' ', '\t']) {
            if item.trim() == "*" {
                env.no_proxy_all = true;
            } else if let Some(e) = parse_no_proxy_entry(item) {
                env.no_proxy.push(e);
            }
        }
        env
    }

    /// 이 주소가 `NO_PROXY`에 걸리는가.
    pub fn bypasses(&self, url: &Url) -> bool {
        if self.no_proxy_all {
            return true;
        }
        let Some(host) = url.host_str() else { return false };
        let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
        let ip = host.parse::<IpAddr>().ok();
        let port = url.port_or_known_default();
        self.no_proxy.iter().any(|e| {
            if e.port.is_some() && e.port != port {
                return false;
            }
            match &e.rule {
                NoProxyRule::Net(n) => ip.is_some_and(|ip| n.contains(&ip)),
                NoProxyRule::Ip(a) => ip == Some(*a),
                NoProxyRule::Domain(d) => ip.is_none() && (host == *d || host.strip_suffix(d.as_str()).is_some_and(|r| r.ends_with('.'))),
            }
        })
    }

    /// 이 주소로 가는 요청의 프록시. `Ok(None)`은 직접 연결. 설정이 있는데 지원하지 않는 형식이면 `Err`(직접 연결로 되돌아가지 않는다).
    pub fn proxy_for(&self, url: &Url) -> Result<Option<ProxyEndpoint>, String> {
        let configured = if url.scheme() == "https" { self.https.as_ref() } else { self.http.as_ref() }.or(self.all.as_ref());
        let Some(raw) = configured else { return Ok(None) };
        if self.bypasses(url) {
            return Ok(None);
        }
        ProxyEndpoint::parse(raw).map(Some)
    }
}

/// 프록시 사용 방식.
#[derive(Debug, Clone)]
pub enum ProxyMode {
    /// 프록시 없이 직접.
    Direct,
    /// 환경 변수의 프록시(`NO_PROXY` 적용).
    Env(ProxyEnv),
    /// 이 프록시 하나(`NO_PROXY` 없음).
    Explicit(ProxyEndpoint),
}

impl ProxyMode {
    pub fn proxy_for(&self, url: &Url) -> Result<Option<ProxyEndpoint>, String> {
        match self {
            ProxyMode::Direct => Ok(None),
            ProxyMode::Env(e) => e.proxy_for(url),
            ProxyMode::Explicit(p) => Ok(Some(p.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn proxy_addresses_parse_and_unsupported_schemes_are_errors() {
        let p = ProxyEndpoint::parse("http://user%40x:p%3Aw@127.0.0.1:3128").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("127.0.0.1", 3128));
        assert_eq!(p.authorization.as_deref(), Some(format!("Basic {}", base64(b"user@x:p:w")).as_str()));
        let p = ProxyEndpoint::parse("proxy.corp:8080").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.authorization.is_none()), ("proxy.corp", 8080, true));
        assert_eq!(ProxyEndpoint::parse("http://[::1]:3128").unwrap().host, "::1");
        assert_eq!(ProxyEndpoint::parse("http://proxy").unwrap().port, 80);
        for bad in ["socks5://127.0.0.1:1080", "socks5h://h:1", "https://proxy:443", "ftp://h", "http://", "http://h:0"] {
            assert!(ProxyEndpoint::parse(bad).is_err(), "{bad}");
        }
        assert!(!format!("{:?}", ProxyEndpoint::parse("http://u:SECRET@h:1").unwrap()).contains("SECRET"));
    }

    #[test]
    fn no_proxy_follows_the_usual_conventions() {
        let env = ProxyEnv::from_values(Some("http://p:1".into()), Some("http://p:1".into()), None, "localhost, .corp.example,*.lan,10.0.0.0/8,192.168.1.5,[::1],api.example.com:8443");
        for hit in ["http://localhost/", "http://a.corp.example/x", "http://corp.example/", "https://x.lan/", "http://10.1.2.3/", "http://192.168.1.5/", "http://[::1]:80/", "https://api.example.com:8443/"] {
            assert!(env.bypasses(&u(hit)), "{hit} must bypass");
        }
        for miss in ["http://example.com/", "http://notcorp.example/", "http://11.0.0.1/", "http://192.168.1.6/", "https://api.example.com/", "http://evillocalhost/", "http://x.corp.example.com/"] {
            assert!(!env.bypasses(&u(miss)), "{miss} must use the proxy");
        }
        assert!(ProxyEnv::from_values(None, None, Some("http://p:1".into()), "*").bypasses(&u("https://anything.test/")));
        // 도메인 규칙은 IP 주소와 겹치지 않는다
        assert!(!ProxyEnv::from_values(None, None, None, "0.1").bypasses(&u("http://127.0.0.1/")));
    }

    #[test]
    fn scheme_picks_the_variable_and_all_proxy_is_the_fallback() {
        let env = ProxyEnv::from_values(Some("http://a:1".into()), Some("http://b:2".into()), Some("http://c:3".into()), "");
        assert_eq!(env.proxy_for(&u("http://x.test/")).unwrap().unwrap().host, "a");
        assert_eq!(env.proxy_for(&u("https://x.test/")).unwrap().unwrap().host, "b");
        let env = ProxyEnv::from_values(None, None, Some("http://c:3".into()), "");
        assert_eq!(env.proxy_for(&u("https://x.test/")).unwrap().unwrap().host, "c");
        assert!(ProxyEnv::default().proxy_for(&u("https://x.test/")).unwrap().is_none());
        // 설정이 있지만 지원하지 않는 형식이면 직접 연결로 되돌아가지 않는다
        let env = ProxyEnv::from_values(None, None, Some("socks5://h:1080".into()), "");
        assert!(env.proxy_for(&u("https://x.test/")).is_err());
        // 그래도 NO_PROXY에 걸린 주소는 프록시가 필요 없다
        let env = ProxyEnv::from_values(None, None, Some("socks5://h:1080".into()), "x.test");
        assert!(env.proxy_for(&u("https://x.test/")).unwrap().is_none());
    }
}
