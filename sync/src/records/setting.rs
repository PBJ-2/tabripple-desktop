//! `setting` records (design 5.6 and 5.7): `{"key": "search.engine", "value": {"v": "naver", "t": "<HLC>"}}`, id `st.<key>`, one value per
//! record, last writer wins. Wire-compatible with iOS (`SyncRecordDocument.Setting`) and Android (`BrowserRecordWire`).
//!
//! The Mac syncs `search.engine` only. A record with another key is dropped on receive (this client never writes one). Fields it does not
//! know inside a known record survive an edit (`extensions`).
use super::*;

pub(super) const KIND: &str = "setting";
pub(super) const PREFIX: &str = "st.";
/// The record key and id of the default search engine.
pub const SEARCH_ENGINE: &str = "search.engine";
pub const SEARCH_ENGINE_ID: &str = "st.search.engine";

/// The values of `search.engine` that phones know. Anything else a phone reads as `other` and ignores.
pub const SHARED_ENGINES: [&str; 6] = ["google", "naver", "daum", "bing", "duckduckgo", "ecosia"];

/// Chrome's prepopulate ids of the engines phones list: Google 1, Bing 3, Naver 67, Daum 68, DuckDuckGo 92, Ecosia 101. Brave (109) and every
/// other engine is `other` to a phone. (Chrome 156's Korean list holds Google, Naver, Daum, Brave and Bing; DuckDuckGo and Ecosia come from the
/// full list of known engines.)
pub fn engine_prepopulate_id(name: &str) -> Option<i32> {
    Some(match name { "google" => 1, "bing" => 3, "naver" => 67, "daum" => 68, "duckduckgo" => 92, "ecosia" => 101, _ => return None })
}

/// The record value for a Chrome engine, or `None` when it is not one phones list (it is `other`: this client never writes that).
pub fn engine_name(prepopulate_id: i32) -> Option<&'static str> {
    SHARED_ENGINES.into_iter().find(|name| engine_prepopulate_id(name) == Some(prepopulate_id))
}

#[derive(Serialize, Deserialize)]
struct SettingRecord { key: String, value: Value }

/// What this Mac last saw or projected of the default search engine, so a choice made in Chrome since then can be told from a record that
/// changed since then. Only a prepopulate id and a clock: no user data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchShadow {
    /// Chrome's default (prepopulate id) at the end of the last round.
    pub seen: i32,
    /// The clock of the record the last round accounted for (applied to Chrome, or deliberately kept apart from).
    pub applied_t: Option<String>,
}

/// What one round does about the default search engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPlan {
    /// A value to stage as the record.
    pub stage: Option<&'static str>,
    /// A Chrome prepopulate id to make the default (with the Chrome default read this round as the precondition).
    pub apply: Option<i32>,
    /// The shadow once the round's work is done. Saved after a stage; after an apply only once Chrome confirmed it.
    pub shadow: SearchShadow,
}

/// Decide a round from Chrome's default (`local`, a prepopulate id), the newest record and the shadow (`None` on the first round).
///  * The first round lets the account's value win (an existing record is applied; a missing one is made from Chrome's choice), like the phones.
///  * Afterwards a choice made in Chrome since the last round is written (clocked now, so it wins over a record changed in the same window),
///    otherwise a record that changed since the last round is applied. Nothing here ever deletes a record.
///  * An engine phones do not list (Brave, a custom one) is never written, so a phone's own default is never overwritten by `other`; it is
///    kept on this Mac and the record stays as it is. A record that says `other` (or a value this client does not know) is never applied.
pub fn plan_search(local: i32, record: Option<&SettingValue>, shadow: Option<&SearchShadow>) -> SearchPlan {
    let keep = |t: Option<&SettingValue>| SearchShadow { seen: local, applied_t: t.map(|r| r.t.clone()) };
    let apply_remote = |record: &SettingValue| engine_prepopulate_id(&record.value).filter(|id| *id != local).map(|id| SearchPlan {
        stage: None, apply: Some(id), shadow: SearchShadow { seen: id, applied_t: Some(record.t.clone()) },
    });
    match shadow {
        None => match record {
            None => SearchPlan { stage: engine_name(local), apply: None, shadow: keep(None) },
            Some(record) => apply_remote(record).unwrap_or(SearchPlan { stage: None, apply: None, shadow: keep(Some(record)) }),
        },
        Some(shadow) if shadow.seen != local => match (engine_name(local), record) {
            (Some(name), Some(record)) if record.value == name => SearchPlan { stage: None, apply: None, shadow: keep(Some(record)) },
            (Some(name), _) => SearchPlan { stage: Some(name), apply: None, shadow: SearchShadow { seen: local, applied_t: shadow.applied_t.clone() } },
            (None, record) => SearchPlan { stage: None, apply: None, shadow: keep(record) },
        },
        Some(shadow) => match record {
            Some(record) if shadow.applied_t.as_deref() != Some(record.t.as_str()) =>
                apply_remote(record).unwrap_or(SearchPlan { stage: None, apply: None, shadow: keep(Some(record)) }),
            _ => SearchPlan { stage: None, apply: None, shadow: shadow.clone() },
        },
    }
}

/// The newest known value of a setting and the clock it was written with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingValue {
    pub value: String,
    pub t: String,
}

fn parts(doc: &Value) -> Option<(String, &Value, String)> {
    let rec = SettingRecord::deserialize(&doc["rec"]).ok()?;
    let t = doc["rec"]["value"]["t"].as_str()?.to_owned();
    Some((rec.key, &doc["rec"]["value"]["v"], t))
}

/// Accepts the `setting` envelopes this client understands: the id names the key, the value has the key's type, the clock is plausible.
pub(super) fn valid(id: &str, doc: &Value) -> bool {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return false }
    let Some((key, v, t)) = parts(doc) else { return false };
    id == format!("{PREFIX}{key}") && super::data::valid_clock(&t) && match key.as_str() {
        SEARCH_ENGINE => v.as_str().is_some_and(|s| !s.is_empty() && s.chars().count() <= 64),
        "search.suggest" => v.is_boolean(),
        _ => false,
    }
}

/// Merge a pending local value with the server's current row: the later clock wins. `None`: the server row already wins (or is not ours to write).
pub(super) fn merge(mut next: Value, old: &Value) -> Option<Value> {
    if old["writeMin"].as_u64().is_none_or(|n| n > 2) { return None }
    let (_, _, mine) = parts(&next)?;
    let (_, _, theirs) = parts(old)?;
    if mine <= theirs { return None }
    extensions(&mut next, old);
    Some(next)
}

impl Client {
    /// The newest value of the default search engine setting: a staged one, else the server's row. `None` when there is none or it is not readable.
    pub fn search_engine(&self) -> Option<SettingValue> {
        let doc = self.replica.data_pending.get(SEARCH_ENGINE_ID).or_else(|| self.replica.rows.get(SEARCH_ENGINE_ID).map(|row| &row.doc))?;
        let (_, v, t) = parts(doc)?;
        Some(SettingValue { value: v.as_str()?.to_owned(), t })
    }

    /// Stage a new value for the default search engine, clocked after the one it replaces.
    pub fn stage_search_engine(&mut self, value: &str) -> Result<()> {
        ensure!(SHARED_ENGINES.contains(&value), "not an engine phones know");
        let previous = self.search_engine();
        if previous.as_ref().is_some_and(|p| p.value == value) { return Ok(()) }
        let t = self.data_clock(previous.as_ref().map(|p| p.t.as_str()))?;
        // The row it will be merged into may carry fields this client does not know: `flush_data` keeps them.
        self.replica.data_pending.insert(SEARCH_ENGINE_ID.into(), super::data::document(json!({"key": SEARCH_ENGINE, "value": {"v": value, "t": t}})));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(key: &str, v: Value, t: &str) -> Value {
        json!({"schema": 2, "readMin": 2, "writeMin": 2, "rec": {"key": key, "value": {"v": v, "t": t}}})
    }
    const DEVICE: &str = "10000000-0000-4000-8000-000000000001";
    fn clock(ms: u64) -> String { format!("{ms:015}-00000-{DEVICE}") }

    #[test]
    fn the_shared_fixture_record_is_valid_and_wrong_shapes_are_not() {
        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/browser-records.json")).unwrap();
        let record = fixture["records"].as_array().unwrap().iter().find(|r| r["type"] == "setting").unwrap();
        let id = record["id"].as_str().unwrap();
        assert_eq!(id, SEARCH_ENGINE_ID);
        assert_eq!(record["doc"]["rec"]["value"]["v"], "duckduckgo");
        // The sample's clock is a fixed 2027 date, which the clock check rejects as the future: it is judged with a current one.
        let mut sample = record["doc"].clone();
        assert!(!valid(id, &sample));
        sample["rec"]["value"]["t"] = json!(clock(now().unwrap() as u64));
        assert!(valid(id, &sample), "the phones' sample record must be readable");
        let t = clock(now().unwrap() as u64);
        assert!(valid("st.search.engine", &doc("search.engine", json!("other"), &t)));
        assert!(valid("st.search.suggest", &doc("search.suggest", json!(false), &t)));
        assert!(!valid("st.search.engine", &doc("search.engine", json!(3), &t)), "the engine is text");
        assert!(!valid("st.search.suggest", &doc("search.suggest", json!("yes"), &t)), "the suggestion switch is a boolean");
        assert!(!valid("st.search.engine", &doc("other.key", json!("x"), &t)), "the id must name the key");
        assert!(!valid("st.other.key", &doc("other.key", json!("x"), &t)), "unknown keys are not understood");
        assert!(!valid("st.search.engine", &doc("search.engine", json!("naver"), "garbage")));
        let mut future = doc("search.engine", json!("naver"), &t);
        future["readMin"] = json!(3);
        assert!(!valid("st.search.engine", &future), "a newer format is kept out of the replica");
    }

    #[test]
    fn the_later_clock_wins_and_unknown_fields_survive() {
        let old = {
            let mut d = doc("search.engine", json!("naver"), &clock(2000));
            d["rec"]["futureField"] = json!({"keep": true});
            d
        };
        let newer = doc("search.engine", json!("daum"), &clock(3000));
        let merged = merge(newer.clone(), &old).unwrap();
        assert_eq!(merged["rec"]["value"]["v"], "daum");
        assert_eq!(merged["rec"]["futureField"], json!({"keep": true}));
        assert!(merge(doc("search.engine", json!("daum"), &clock(1000)), &old).is_none(), "an older local value never replaces the server's");
        assert!(merge(doc("search.engine", json!("daum"), &clock(2000)), &old).is_none(), "the same clock is the same write");
        let mut locked = old.clone();
        locked["writeMin"] = json!(3);
        assert!(merge(newer, &locked).is_none(), "a record a newer client wrote is read, not rewritten");
    }

    fn rec(value: &str, ms: u64) -> SettingValue { SettingValue { value: value.into(), t: clock(ms) } }
    fn seen(id: i32, applied: Option<&SettingValue>) -> SearchShadow { SearchShadow { seen: id, applied_t: applied.map(|r| r.t.clone()) } }

    #[test]
    fn engine_names_and_chrome_ids_map_both_ways_and_brave_is_not_shared() {
        for (name, id) in [("google", 1), ("bing", 3), ("naver", 67), ("daum", 68), ("duckduckgo", 92), ("ecosia", 101)] {
            assert_eq!((engine_prepopulate_id(name), engine_name(id)), (Some(id), Some(name)));
        }
        assert_eq!(engine_name(109), None, "Brave is `other` to a phone");
        assert_eq!((engine_prepopulate_id("other"), engine_prepopulate_id("brave"), engine_name(0)), (None, None, None));
    }

    #[test]
    fn the_first_round_lets_the_account_win_and_seeds_a_missing_record() {
        // No record: a shared engine becomes the record; Brave does not (a phone that signs in later still seeds its own).
        assert_eq!(plan_search(67, None, None), SearchPlan { stage: Some("naver"), apply: None, shadow: seen(67, None) });
        assert_eq!(plan_search(109, None, None), SearchPlan { stage: None, apply: None, shadow: seen(109, None) });
        // A record that differs from Chrome is applied; one that agrees (or says `other`) changes nothing in Chrome.
        let daum = rec("daum", 5);
        assert_eq!(plan_search(1, Some(&daum), None), SearchPlan { stage: None, apply: Some(68), shadow: seen(68, Some(&daum)) });
        assert_eq!(plan_search(68, Some(&daum), None), SearchPlan { stage: None, apply: None, shadow: seen(68, Some(&daum)) });
        let other = rec("other", 5);
        assert_eq!(plan_search(109, Some(&other), None), SearchPlan { stage: None, apply: None, shadow: seen(109, Some(&other)) });
        let unknown = rec("some-future-engine", 5);
        assert_eq!(plan_search(1, Some(&unknown), None).apply, None, "a value this client does not know is never applied");
    }

    #[test]
    fn a_choice_made_in_chrome_is_written_and_a_remote_change_is_applied_otherwise() {
        let naver = rec("naver", 5);
        // Chrome moved from Naver to Daum since the last round: the record follows.
        let plan = plan_search(68, Some(&naver), Some(&seen(67, Some(&naver))));
        assert_eq!((plan.stage, plan.apply), (Some("daum"), None));
        assert_eq!(plan.shadow, seen(68, Some(&naver)), "the record's clock is still the old one until the new value is uploaded");
        // Chrome unchanged, record changed by a phone: Chrome follows the phone.
        let google = rec("google", 9);
        let plan = plan_search(67, Some(&google), Some(&seen(67, Some(&naver))));
        assert_eq!((plan.stage, plan.apply, plan.shadow), (None, Some(1), seen(1, Some(&google))));
        // Both changed in the same window: the Chrome choice is staged (it is clocked now, after the phone's write).
        let plan = plan_search(68, Some(&google), Some(&seen(67, Some(&naver))));
        assert_eq!((plan.stage, plan.apply), (Some("daum"), None));
        // Nothing changed: nothing happens.
        let steady = seen(67, Some(&naver));
        assert_eq!(plan_search(67, Some(&naver), Some(&steady)), SearchPlan { stage: None, apply: None, shadow: steady.clone() });
        // The round after an upload: the record carries our own new clock and the value Chrome already has: only the shadow moves on.
        let mine = rec("daum", 8);
        let plan = plan_search(68, Some(&mine), Some(&seen(68, Some(&naver))));
        assert_eq!((plan.stage, plan.apply, plan.shadow), (None, None, seen(68, Some(&mine))));
    }

    #[test]
    fn brave_never_overwrites_a_phones_default_and_a_phone_never_overwrites_brave() {
        let naver = rec("naver", 5);
        // The user picks Brave on the Mac: nothing is staged, the phone's Naver stays in the record, and Brave stays in Chrome.
        let plan = plan_search(109, Some(&naver), Some(&seen(67, Some(&naver))));
        assert_eq!((plan.stage, plan.apply, plan.shadow.clone()), (None, None, seen(109, Some(&naver))));
        // Later rounds with the same record: Brave stays.
        assert_eq!(plan_search(109, Some(&naver), Some(&plan.shadow)).apply, None);
        // The phone then picks Daum: the record is newer than what the Mac accounted for, so the Mac follows it.
        let daum = rec("daum", 9);
        assert_eq!(plan_search(109, Some(&daum), Some(&plan.shadow)).apply, Some(68));
        // Brave chosen while the record still says Naver, a round that never saw the record move: still no write.
        assert_eq!(plan_search(109, None, Some(&seen(1, None))).stage, None);
    }

    #[tokio::test]
    async fn a_staged_engine_is_clocked_after_the_one_it_replaces_and_only_shared_values_are_staged() -> Result<()> {
        let mut client = Client::detached()?;
        assert!(client.search_engine().is_none());
        assert!(client.stage_search_engine("other").is_err(), "an engine phones cannot show is never written");
        assert!(client.stage_search_engine("brave").is_err());
        client.stage_search_engine("naver")?;
        let first = client.search_engine().unwrap();
        assert_eq!(first.value, "naver");
        // Same value: nothing new. A new value: a later clock even within the same millisecond.
        client.stage_search_engine("naver")?;
        assert_eq!(client.search_engine().unwrap(), first);
        client.stage_search_engine("daum")?;
        let second = client.search_engine().unwrap();
        assert_eq!(second.value, "daum");
        assert!(second.t > first.t);
        let doc = &client.pending_docs()[SEARCH_ENGINE_ID];
        assert_eq!((doc["schema"].as_u64(), doc["readMin"].as_u64(), doc["writeMin"].as_u64(), doc["rec"]["key"].as_str()), (Some(2), Some(2), Some(2), Some("search.engine")));
        Ok(())
    }
}
