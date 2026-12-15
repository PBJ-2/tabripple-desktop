//! 요소 참조(ref) 장부(순수). 스냅샷이 보여 준 `e12` 같은 번호를 실제 노드(프레임 + 백엔드 노드 id)에 묶는다.
//!
//! ego-browser의 설계를 따른다(MIT, THIRD_PARTY_NOTICES.md): 같은 노드는 스냅샷을 다시 찍어도 같은 번호를 받고,
//! 번호는 한 번 쓰면 다시 쓰지 않으며(탭마다 단조 증가), 전체 스냅샷이 아닌 번호는 비활성이 되어 "새 스냅샷을 찍으라"는 오류가 된다.
//! 문서가 바뀌었는지(`loader` 값 비교)로 이동한 뒤의 옛 번호도 가려낸다.
use std::collections::{HashMap, HashSet};

/// 탭마다 장부에 남기는 지금 문서의 비활성 번호 수의 상한(같은 문서에서 노드가 계속 바뀌는 페이지: 무한 스크롤 등).
const MAX_INACTIVE: usize = 4096;

/// 노드의 정체: 소유 프레임과 그 프로세스 안의 백엔드 노드 id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeKey {
    pub frame: String,
    pub backend: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RefEntry {
    pub key: NodeKey,
    /// 이 노드를 가진 CDP 세션(탭 세션 또는 다른 프로세스 iframe의 세션).
    pub session: String,
    pub role: String,
    pub name: String,
    /// 스냅샷 때 그 프레임 문서의 loaderId. 달라졌으면 문서가 바뀐 것이다.
    pub loader: String,
    /// 가장 최근 전체 스냅샷에 있었다.
    pub active: bool,
}

#[derive(Debug, PartialEq)]
pub enum RefError {
    /// 번호 모양이 아니다.
    Malformed(String),
    /// 이 탭에서 발급한 적 없는 번호.
    Unknown(String),
    /// 발급은 했으나 최근 스냅샷에서 빠졌다.
    Inactive(String),
}

impl std::fmt::Display for RefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefError::Malformed(s) => write!(f, "{s:?} is not an element ref (expected something like e12 from a snapshot)"),
            RefError::Unknown(s) => write!(f, "ref {s} was never issued for this tab; take a snapshot first"),
            RefError::Inactive(s) => write!(f, "ref {s} is stale: it was not in the latest snapshot (the page changed); take a new snapshot"),
        }
    }
}

#[derive(Default)]
pub struct Registry {
    next: u64,
    by_key: HashMap<NodeKey, u64>,
    entries: HashMap<u64, RefEntry>,
}

/// `e12`, `@e12`, `ref=e12`, `12` → 12.
pub fn parse_ref(text: &str) -> Result<u64, RefError> {
    let t = text.trim();
    let t = t.strip_prefix("ref=").unwrap_or(t);
    let t = t.strip_prefix('@').unwrap_or(t);
    let t = t.strip_prefix('e').unwrap_or(t);
    t.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| RefError::Malformed(text.to_string()))
}

pub fn format_ref(n: u64) -> String {
    format!("e{n}")
}

impl Registry {
    /// 전체 스냅샷을 시작한다: 지금까지의 번호를 모두 비활성으로 돌린다(이번 스냅샷에 다시 나온 것만 되살아난다).
    pub fn begin_full(&mut self) {
        for e in self.entries.values_mut() {
            e.active = false;
        }
    }

    /// 노드에 번호를 준다. 같은 문서의 같은 노드면 이전 번호를 그대로 쓴다(세션·역할·이름은 최신으로 갱신하고 활성으로 만든다).
    /// 백엔드 노드 id는 렌더러 프로세스마다 새로 세므로, 이동한 뒤의 새 문서(새 프로세스)가 옛 문서의 노드와 같은 (프레임, id)를 가질 수 있다:
    /// 문서(`loader`)가 다르면 다른 노드로 보고 새 번호를 준다. 그래야 옛 번호는 `stale`로 남고 새 문서의 다른 요소를 가리키지 않는다.
    pub fn assign(&mut self, key: NodeKey, session: &str, role: &str, name: &str, loader: &str) -> u64 {
        let same_doc = |n: &u64| self.entries.get(n).is_none_or(|e| e.loader == loader);
        let n = match self.by_key.get(&key).filter(|n| same_doc(n)) {
            Some(n) => *n,
            None => {
                self.next += 1;
                self.by_key.insert(key.clone(), self.next);
                self.next
            }
        };
        self.entries.insert(
            n,
            RefEntry { key, session: session.to_string(), role: role.to_string(), name: name.to_string(), loader: loader.to_string(), active: true },
        );
        n
    }

    /// 전체 스냅샷을 마쳤다: 되살아날 수 없는 번호를 장부에서 지운다. 페이지에 더는 없는 문서(이동해 떠난 문서)의 번호는
    /// 같은 노드가 와도 새 번호를 받으므로(`assign`) 다시 쓰이지 않는다. 지금 문서의 비활성 번호는 노드가 돌아오면 되살아나므로 남기되,
    /// `MAX_INACTIVE`개를 넘으면 오래된 번호부터 지운다. 지운 번호도 발급한 적이 있으므로 `get`은 `stale`로 답한다.
    /// `present`: 이번 스냅샷이 읽은 프레임 문서(loader). 글자 수 한도로 그 프레임이 한 줄도 나오지 않았어도 아직 있는 문서다.
    pub fn end_full<'a>(&mut self, present: impl IntoIterator<Item = &'a str>) {
        let mut current: HashSet<String> = self.entries.values().filter(|e| e.active).map(|e| e.loader.clone()).collect();
        current.extend(present.into_iter().map(str::to_string));
        self.entries.retain(|_, e| e.active || current.contains(&e.loader));
        let mut inactive: Vec<u64> = self.entries.iter().filter(|(_, e)| !e.active).map(|(n, _)| *n).collect();
        if inactive.len() > MAX_INACTIVE {
            inactive.sort_unstable();
            for n in &inactive[..inactive.len() - MAX_INACTIVE] {
                self.entries.remove(n);
            }
        }
        let entries = &self.entries;
        self.by_key.retain(|_, n| entries.contains_key(n));
    }

    /// 모든 번호를 잊는다(탭이 잠들었다: 되살아난 페이지는 새 문서라 옛 번호는 어차피 `stale`이다). 발급한 번호는 계속 `stale`로 답하고 다시 쓰지 않는다.
    pub fn forget_all(&mut self) {
        self.entries.clear();
        self.by_key.clear();
    }

    pub fn get(&self, text: &str) -> Result<(u64, &RefEntry), RefError> {
        let n = parse_ref(text)?;
        // 장부에서 지운 번호(`end_full`)도 발급한 적이 있으면 `stale`이다
        let missing = || if n <= self.next { RefError::Inactive(format_ref(n)) } else { RefError::Unknown(format_ref(n)) };
        let e = self.entries.get(&n).ok_or_else(missing)?;
        if !e.active {
            return Err(RefError::Inactive(format_ref(n)));
        }
        Ok((n, e))
    }

    /// 이 번호는 더는 못 쓴다(노드가 사라졌거나 문서가 바뀌었다).
    pub fn deactivate(&mut self, n: u64) {
        if let Some(e) = self.entries.get_mut(&n) {
            e.active = false;
        }
    }

    /// 이 프레임의 번호를 모두 비활성으로: 문서가 바뀌었다.
    pub fn deactivate_frame(&mut self, frame: &str) {
        for e in self.entries.values_mut().filter(|e| e.key.frame == frame) {
            e.active = false;
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.values().filter(|e| e.active).count()
    }

    /// 장부에 든 번호 수(활성·비활성 모두).
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(f: &str, b: i64) -> NodeKey {
        NodeKey { frame: f.into(), backend: b }
    }

    #[test]
    fn the_same_node_keeps_its_ref_across_snapshots() {
        let mut r = Registry::default();
        r.begin_full();
        let a = r.assign(key("F", 10), "s", "button", "Go", "L1");
        let b = r.assign(key("F", 11), "s", "link", "Home", "L1");
        assert_eq!((a, b), (1, 2));
        r.begin_full();
        // 순서가 바뀌고 새 노드가 끼어도 옛 노드의 번호는 그대로, 새 노드는 새 번호
        let new = r.assign(key("F", 99), "s", "button", "New", "L1");
        let b2 = r.assign(key("F", 11), "s", "link", "Home", "L1");
        let a2 = r.assign(key("F", 10), "s", "button", "Go", "L1");
        assert_eq!((a2, b2, new), (1, 2, 3));
        // 다른 프레임의 같은 백엔드 id는 다른 노드다
        assert_eq!(r.assign(key("G", 10), "s2", "button", "Go", "L9"), 4);
    }

    #[test]
    fn refs_missing_from_the_latest_full_snapshot_go_stale_and_are_never_reused() {
        let mut r = Registry::default();
        r.begin_full();
        let a = r.assign(key("F", 1), "s", "button", "A", "L");
        r.assign(key("F", 2), "s", "button", "B", "L");
        r.begin_full();
        r.assign(key("F", 2), "s", "button", "B", "L");
        assert_eq!(r.get("e1").unwrap_err(), RefError::Inactive("e1".into()));
        assert!(r.get("e2").is_ok());
        assert_eq!(r.get("e77").unwrap_err(), RefError::Unknown("e77".into()));
        // 사라졌던 노드가 돌아오면 같은 번호가 되살아난다. 새 노드는 쓴 적 없는 번호를 받는다
        r.begin_full();
        assert_eq!(r.assign(key("F", 1), "s", "button", "A", "L"), a);
        assert_eq!(r.assign(key("F", 3), "s", "button", "C", "L"), 3);
        assert!(r.get("e1").is_ok());
    }

    /// 이동한 뒤의 새 문서가 옛 문서와 같은 (프레임, 백엔드 id)를 가져도(새 렌더러 프로세스는 id를 처음부터 센다) 옛 번호를 물려받지 않는다.
    #[test]
    fn a_new_document_never_inherits_refs_of_the_old_one() {
        let mut r = Registry::default();
        r.begin_full();
        let submit = r.assign(key("F", 3), "s", "button", "Submit", "L1");
        r.begin_full();
        let other = r.assign(key("F", 3), "s", "combobox", "Fruit", "L2");
        assert_ne!(submit, other, "a node of the new document got the old document's ref");
        assert_eq!(r.get(&format_ref(submit)).unwrap_err(), RefError::Inactive(format_ref(submit)));
        assert_eq!(r.get(&format_ref(other)).unwrap().1.name, "Fruit");
        // 같은 문서의 다음 스냅샷에서는 그 번호를 그대로 쓴다
        r.begin_full();
        assert_eq!(r.assign(key("F", 3), "s", "combobox", "Fruit", "L2"), other);
    }

    /// 끝내지 않고 여러 문서를 오가도 장부는 지금 문서만큼만 남는다. 지운 옛 번호는 여전히 `stale`이고, 발급한 적 없는 번호만 `never issued`다.
    #[test]
    fn refs_of_left_documents_are_forgotten_but_still_answer_stale() {
        let mut r = Registry::default();
        for doc in 0..50 {
            r.begin_full();
            for b in 0..100 {
                r.assign(key("F", b), "s", "link", "L", &format!("D{doc}"));
            }
            r.end_full([format!("D{doc}").as_str()]);
        }
        assert_eq!(r.len(), 100, "only the current document's refs are kept");
        assert_eq!(r.get("e1").unwrap_err(), RefError::Inactive("e1".into()));
        assert!(r.get("e5000").is_ok());
        assert_eq!(r.get("e5001").unwrap_err(), RefError::Unknown("e5001".into()));
    }

    #[test]
    fn navigation_invalidates_a_whole_frame() {
        let mut r = Registry::default();
        r.begin_full();
        r.assign(key("F", 1), "s", "button", "A", "L");
        r.assign(key("G", 1), "t", "button", "B", "L");
        r.deactivate_frame("F");
        assert!(r.get("e1").is_err());
        assert!(r.get("e2").is_ok());
        assert_eq!(r.active_count(), 1);
    }

    #[test]
    fn ref_syntax_variants() {
        for s in ["e12", "@e12", "ref=e12", "12", " e12 "] {
            assert_eq!(parse_ref(s), Ok(12), "{s}");
        }
        for s in ["", "e", "e0", "x5", "e-1", "12a"] {
            assert!(parse_ref(s).is_err(), "{s}");
        }
    }
}
