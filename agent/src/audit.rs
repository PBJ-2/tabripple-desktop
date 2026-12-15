//! `tabripple activity`: 사용자가 읽는 에이전트 활동 요약. `agent.log`(와 `agent.log.1`)를 작업공간별로 묶어
//! 호출 수, 동작 종류, 결과(성공·거부·실패), 찾아간 사이트, 요청한 클라이언트, 시간 범위를 보여 준다. 기록에는 값과 주소가 없으므로 요약에도 없다.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct WsSummary {
    pub calls: u64,
    pub methods: BTreeMap<String, u64>,
    /// 결과 종류(`ok`, `denied`, `failed`, …) → 수.
    pub outcomes: BTreeMap<String, u64>,
    pub sites: BTreeSet<String>,
    pub clients: BTreeSet<String>,
    pub first: u64,
    pub last: u64,
}

/// 기록 글(줄마다 JSON)을 작업공간별로 요약한다. 읽을 수 없는 줄은 건너뛴다. `only`가 있으면 그 작업공간만.
pub fn summarize(log: &str, only: Option<&str>) -> BTreeMap<String, WsSummary> {
    let mut out: BTreeMap<String, WsSummary> = BTreeMap::new();
    for line in log.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let ws = v.get("ws").and_then(Value::as_str).unwrap_or("(none)").to_string();
        if only.is_some_and(|o| o != ws) {
            continue;
        }
        let s = out.entry(ws).or_default();
        let ts = v.get("ts").and_then(Value::as_u64).unwrap_or(0);
        s.calls += 1;
        s.first = if s.first == 0 { ts } else { s.first.min(ts) };
        s.last = s.last.max(ts);
        *s.methods.entry(v.get("method").and_then(Value::as_str).unwrap_or("?").to_string()).or_default() += 1;
        let outcome = v.get("outcome").and_then(Value::as_str).unwrap_or("?").split(':').next().unwrap_or("?").trim().to_string();
        *s.outcomes.entry(outcome).or_default() += 1;
        if let Some(site) = v.pointer("/params/site").and_then(Value::as_str).filter(|x| !x.is_empty()) {
            s.sites.insert(site.to_string());
        }
        if let Some(c) = v.get("client").and_then(Value::as_str) {
            s.clients.insert(c.to_string());
        }
    }
    out
}

fn when(ms: u64) -> String {
    // 사람이 읽는 UTC 시각(의존성 없이): YYYY-MM-DD HH:MM
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// 요약을 글로.
pub fn render(sum: &BTreeMap<String, WsSummary>) -> String {
    if sum.is_empty() {
        return "no agent activity recorded".into();
    }
    let mut out = String::new();
    for (ws, s) in sum {
        let join = |m: &BTreeMap<String, u64>| m.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ");
        out.push_str(&format!("{ws}: {} calls, {} .. {}\n", s.calls, when(s.first), when(s.last)));
        out.push_str(&format!("  actions: {}\n  results: {}\n", join(&s.methods), join(&s.outcomes)));
        if !s.sites.is_empty() {
            out.push_str(&format!("  sites: {}\n", s.sites.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
        if !s.clients.is_empty() {
            out.push_str(&format!("  clients: {}\n", s.clients.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
    }
    out
}

pub fn to_json(sum: &BTreeMap<String, WsSummary>) -> Value {
    Value::Object(
        sum.iter()
            .map(|(ws, s)| {
                (ws.clone(), json!({ "calls": s.calls, "methods": s.methods, "outcomes": s.outcomes, "sites": s.sites, "clients": s.clients, "first_ms": s.first, "last_ms": s.last }))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_is_grouped_by_workspace_without_values() {
        let log = [
            r#"{"ts":1700000000000,"method":"tabs.open","params":{"site":"example.com","workspace":"w1"},"outcome":"ok","ms":3,"client":"aa11bb22","ws":"w1"}"#,
            r#"{"ts":1700000060000,"method":"page.type","params":{"ref":"e2","text_chars":7},"outcome":"denied: egress lock refused input","ms":1,"client":"aa11bb22","ws":"w1"}"#,
            r#"{"ts":1700000100000,"method":"web.read","params":{"site":"docs.rs"},"outcome":"ok","ms":5,"ws":"(web_read)"}"#,
            "not json",
        ]
        .join("\n");
        let s = summarize(&log, None);
        assert_eq!(s.len(), 2);
        let w1 = &s["w1"];
        assert_eq!((w1.calls, w1.outcomes["ok"], w1.outcomes["denied"]), (2, 1, 1));
        assert!(w1.sites.contains("example.com") && w1.clients.contains("aa11bb22"));
        let text = render(&s);
        assert!(text.contains("w1: 2 calls, 2023-11-14 22:13 UTC") && text.contains("sites: docs.rs"), "{text}");
        assert_eq!(summarize(&log, Some("w1")).len(), 1);
        assert_eq!(render(&BTreeMap::new()), "no agent activity recorded");
        assert_eq!(to_json(&s)["w1"]["calls"], 2);
    }
}
