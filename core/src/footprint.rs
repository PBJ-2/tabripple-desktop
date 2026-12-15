//! 탭별 메모리. 컨트롤러는 엔진을 모르므로(CDP에는 탭 ↔ 프로세스 대응이 없다) 숫자는 제품 껍데기가 `FootprintSource`로 넣어 준다.
//! 값은 렌더러 프로세스의 `phys_footprint`(활동 상태 보기의 "메모리")이고, 여기서는 그것을 탭에 나눠 붙이기만 한다.
use std::collections::{HashMap, HashSet};

/// 한 번 잰 값.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProcSample {
    /// 탭(CDP 대상 id)마다 그 탭의 프레임이 사는 렌더러 프로세스들(주 프레임과 다른 프로세스의 iframe).
    pub tab_pids: HashMap<String, Vec<u32>>,
    /// 프로세스마다 `phys_footprint`(바이트). 이미 끝난 프로세스는 없다.
    pub pid_bytes: HashMap<u32, u64>,
}

/// 탭별 메모리를 재는 곳(제품 껍데기가 구현한다. 시험은 가짜를 쓴다). 컨트롤러의 주기 작업이 매번 부르므로 빨리 돌아와야 한다.
pub trait FootprintSource: Send + Sync {
    fn sample(&self) -> ProcSample;
}

/// 탭마다 바이트. 한 프로세스를 여러 탭이 나눠 쓰면(같은 사이트 탭, 렌더러 상한) 그 프로세스 값을 쓰는 탭 수로 똑같이 나눈다.
/// 프로세스 값을 하나도 모르는 탭은 결과에 없다(모르는 값을 지어내지 않는다).
pub fn attribute(s: &ProcSample) -> HashMap<String, u64> {
    let mut users: HashMap<u32, u64> = HashMap::new();
    for pids in s.tab_pids.values() {
        for p in pids.iter().collect::<HashSet<_>>() {
            *users.entry(*p).or_default() += 1;
        }
    }
    let mut out = HashMap::new();
    for (tab, pids) in &s.tab_pids {
        let mut known = false;
        let mut sum = 0u64;
        for p in pids.iter().collect::<HashSet<_>>() {
            if let (Some(bytes), Some(n)) = (s.pid_bytes.get(p), users.get(p)) {
                known = true;
                sum += bytes / n.max(&1);
            }
        }
        if known {
            out.insert(tab.clone(), sum);
        }
    }
    out
}

pub const MB: u64 = 1_048_576;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(tabs: &[(&str, &[u32])], pids: &[(u32, u64)]) -> ProcSample {
        ProcSample {
            tab_pids: tabs.iter().map(|(t, p)| (t.to_string(), p.to_vec())).collect(),
            pid_bytes: pids.iter().copied().collect(),
        }
    }

    #[test]
    fn a_tab_owns_its_renderer_and_its_iframe_processes() {
        let m = attribute(&sample(&[("a", &[1, 2])], &[(1, 100 * MB), (2, 30 * MB)]));
        assert_eq!(m["a"], 130 * MB);
    }

    #[test]
    fn shared_processes_are_split_evenly_between_their_tabs() {
        // a와 b가 렌더러 1을 나눠 쓰고, b는 iframe 프로세스 2도 쓴다
        let m = attribute(&sample(&[("a", &[1]), ("b", &[1, 2])], &[(1, 200 * MB), (2, 40 * MB)]));
        assert_eq!((m["a"], m["b"]), (100 * MB, 140 * MB));
        // 같은 프로세스를 두 번 적어도 한 번만 센다
        let m = attribute(&sample(&[("a", &[1, 1])], &[(1, 50 * MB)]));
        assert_eq!(m["a"], 50 * MB);
    }

    #[test]
    fn unknown_processes_are_not_guessed() {
        // 프로세스 3은 이미 끝났다: c는 값이 없고, d는 아는 쪽만 센다
        let m = attribute(&sample(&[("c", &[3]), ("d", &[3, 4])], &[(4, 10 * MB)]));
        assert!(!m.contains_key("c"));
        assert_eq!(m["d"], 10 * MB);
        assert!(attribute(&ProcSample::default()).is_empty());
    }
}
