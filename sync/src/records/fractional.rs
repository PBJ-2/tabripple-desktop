//! Fractional indexing for sibling order (`position.order` of a bookmark record). The same keys as iOS `FractionalIndex.swift` and Android
//! `FractionalIndex.kt`: the fractional part of a number in base 62 with digits `0-9A-Za-z` (ASCII order), never ending in `0`, compared as plain
//! byte strings. After David Greenspan, "Implementing Fractional Indexing", without the integer part.
use std::collections::{BTreeMap, BTreeSet};

pub const DIGITS: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE: i32 = 62;
/// The longest key this client makes (the longest it accepts is 512 bytes). A longer one means the neighbours are crowded: the siblings are keyed anew.
pub const GENERATED_KEY_LENGTH: usize = 64;
pub const MAX_KEY_LENGTH: usize = 512;

fn digit(c: u8) -> Option<i32> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as i32),
        b'A'..=b'Z' => Some((c - b'A') as i32 + 10),
        b'a'..=b'z' => Some((c - b'a') as i32 + 36),
        _ => None,
    }
}

/// A well-formed key: not empty, only digits, not ending in `0`, within the length the receiver accepts.
pub fn is_valid(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_LENGTH && !key.ends_with('0') && key.bytes().all(|c| digit(c).is_some())
}

fn values(key: &str) -> Vec<i32> { key.bytes().filter_map(digit).collect() }

/// A key strictly between `lower` and `upper` (`None` = the ends). `None` when `lower >= upper` or a bound is not a key.
pub fn key_between(lower: Option<&str>, upper: Option<&str>) -> Option<String> {
    if let (Some(l), Some(u)) = (lower, upper) && l >= u { return None }
    if lower.is_some_and(|k| !is_valid(k)) || upper.is_some_and(|k| !is_valid(k)) { return None }
    let a = lower.map(values).unwrap_or_default();
    let b = upper.map(values);
    Some(midpoint(&a, b.as_deref()).into_iter().map(|d| DIGITS.as_bytes()[d as usize] as char).collect())
}

/// `count` ascending keys between the bounds, halving from the middle so their length stays even and short.
pub fn keys_between(lower: Option<&str>, upper: Option<&str>, count: usize) -> Option<Vec<String>> {
    if count == 0 { return Some(Vec::new()) }
    let middle = key_between(lower, upper)?;
    let left_count = (count - 1) / 2;
    let mut keys = keys_between(lower, Some(&middle), left_count)?;
    keys.push(middle.clone());
    keys.extend(keys_between(Some(&middle), upper, count - 1 - left_count)?);
    Some(keys)
}

/// Which siblings need a new key to keep a new order. `order` is the new sibling order (ids), `existing` the keys they have. The longest
/// increasing run of the keys that are already right is kept; only the items between get keys between their neighbours (all of them, when two
/// neighbours leave no room or a key would grow past `GENERATED_KEY_LENGTH`). The result holds exactly the ids that get a key.
pub fn rekey(order: &[String], existing: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let keyed: Vec<(usize, &str, &str)> = order.iter().enumerate().filter_map(|(i, id)| existing.get(id).filter(|k| is_valid(k)).map(|k| (i, k.as_str(), id.as_str()))).collect();
    let anchors: BTreeSet<usize> = longest_increasing_run(&keyed.iter().map(|(_, k, id)| (*k, *id)).collect::<Vec<_>>()).into_iter().map(|i| keyed[i].0).collect();
    let fresh = || {
        let keys = keys_between(None, None, order.len()).unwrap_or_default();
        order.iter().cloned().zip(keys).collect::<BTreeMap<_, _>>()
    };
    let mut result = BTreeMap::new();
    let mut lower: Option<&str> = None;
    let mut run: Vec<&String> = Vec::new();
    let flush = |upper: Option<&str>, lower: Option<&str>, run: &mut Vec<&String>, result: &mut BTreeMap<String, String>| -> bool {
        if run.is_empty() { return true }
        let Some(keys) = keys_between(lower, upper, run.len()) else { return false };
        for (id, key) in run.drain(..).zip(keys) { result.insert(id.clone(), key); }
        true
    };
    for (index, id) in order.iter().enumerate() {
        match existing.get(id) {
            Some(key) if anchors.contains(&index) => {
                if !flush(Some(key), lower, &mut run, &mut result) { return fresh() }
                lower = Some(key);
            }
            _ => run.push(id),
        }
    }
    if !flush(None, lower, &mut run, &mut result) { return fresh() }
    if result.values().any(|k| k.len() > GENERATED_KEY_LENGTH) { return fresh() }
    result
}

/// A < b (b `None` = 1): the fractional number halfway, as a digit list. Unrolled from the recursive definition (a received key can be long).
fn midpoint(lower: &[i32], upper: Option<&[i32]>) -> Vec<i32> {
    let mut head: Vec<i32> = Vec::new();
    let mut a: Vec<i32> = lower.to_vec();
    let mut b: Option<Vec<i32>> = upper.map(<[i32]>::to_vec);
    loop {
        if let Some(current_b) = &b {
            let mut n = 0;
            while n < current_b.len() && a.get(n).copied().unwrap_or(0) == current_b[n] { n += 1; }
            if n > 0 {
                head.extend_from_slice(&current_b[..n]);
                a = if n < a.len() { a[n..].to_vec() } else { Vec::new() };
                b = Some(current_b[n..].to_vec());
                continue;
            }
        }
        let digit_a = a.first().copied().unwrap_or(0);
        let digit_b = b.as_ref().and_then(|b| b.first().copied()).unwrap_or(BASE);
        if digit_b - digit_a > 1 {
            head.push((digit_a + digit_b + 1) / 2);
            return head;
        }
        if let Some(upper_now) = &b && upper_now.len() > 1 {
            head.push(upper_now[0]);
            return head;
        }
        head.push(digit_a);
        a = if a.is_empty() { Vec::new() } else { a[1..].to_vec() };
        b = None;
    }
}

/// Positions of the longest strictly increasing run of `(key, tiebreak)` pairs (patience sorting, O(n log n)).
fn longest_increasing_run(values: &[(&str, &str)]) -> Vec<usize> {
    let less = |l: &(&str, &str), r: &(&str, &str)| if l.0 != r.0 { l.0 < r.0 } else { l.1 < r.1 };
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![usize::MAX; values.len()];
    for index in 0..values.len() {
        let (mut low, mut high) = (0, tails.len());
        while low < high {
            let mid = (low + high) / 2;
            if less(&values[tails[mid]], &values[index]) { low = mid + 1 } else { high = mid }
        }
        if low > 0 { previous[index] = tails[low - 1]; }
        if low == tails.len() { tails.push(index) } else { tails[low] = index }
    }
    let mut result = Vec::new();
    let mut cursor = tails.last().copied().unwrap_or(usize::MAX);
    while cursor != usize::MAX {
        result.push(cursor);
        cursor = previous[cursor];
    }
    result.reverse();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_key_is_v_and_keys_between_are_strictly_between() {
        assert_eq!(key_between(None, None).as_deref(), Some("V"));
        let (a, b) = ("V", "W");
        let mid = key_between(Some(a), Some(b)).unwrap();
        assert!(a < mid.as_str() && mid.as_str() < b && is_valid(&mid), "{mid}");
        assert_eq!(key_between(Some("5"), Some("5")), None, "no room means no key");
        assert_eq!(key_between(Some("V"), Some("0")), None);
        assert_eq!(key_between(Some("V0"), None), None, "a key ending in 0 is not a key");
        // Known values from the shared definition: after V comes the midpoint of V and 1.
        assert_eq!(key_between(Some("V"), None).as_deref(), Some("l"));
        assert_eq!(key_between(None, Some("V")).as_deref(), Some("G"));
    }

    #[test]
    fn many_keys_are_ascending_distinct_and_short() {
        let keys = keys_between(None, None, 100).unwrap();
        assert_eq!(keys.len(), 100);
        assert!(keys.windows(2).all(|w| w[0] < w[1]) && keys.iter().all(|k| is_valid(k) && k.len() <= 3), "{keys:?}");
        let between = keys_between(Some("V"), Some("VV"), 5).unwrap();
        assert!(between.iter().all(|k| k.as_str() > "V" && k.as_str() < "VV"));
        assert!(between.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn rekey_gives_a_key_only_to_the_items_that_moved() {
        let ids = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let existing: BTreeMap<String, String> = [("a", "F"), ("b", "V"), ("c", "l"), ("d", "w")].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        // Same order: nothing changes.
        assert!(rekey(&ids(&["a", "b", "c", "d"]), &existing).is_empty());
        // c moves to the front: only c gets a key, below a's.
        let moved = rekey(&ids(&["c", "a", "b", "d"]), &existing);
        assert_eq!(moved.keys().collect::<Vec<_>>(), ["c"]);
        assert!(moved["c"].as_str() < "F");
        // A new item (no key) in the middle: it gets a key between its neighbours.
        let added = rekey(&ids(&["a", "n", "b", "c", "d"]), &existing);
        assert_eq!(added.keys().collect::<Vec<_>>(), ["n"]);
        assert!("F" < added["n"].as_str() && added["n"].as_str() < "V");
        // Two neighbours with the same key leave no room between them: the whole list is keyed anew.
        let crowded: BTreeMap<String, String> = [("a", "5"), ("c", "5")].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        let fresh = rekey(&ids(&["a", "n", "c"]), &crowded);
        assert_eq!(fresh.len(), 3);
        assert!(fresh["a"] < fresh["n"] && fresh["n"] < fresh["c"]);
    }
}
