//! Typed calls and events of the browser's `TabRippleSync` CDP domain (Chromium patch 0004).
//!
//! The domain exists only on the app's own `--remote-debugging-pipe` browser connection and reads/writes the default
//! profile's profile password store. Values (usernames, passwords, notes) never go into `Debug` output or logs.
use crate::cdp::SyncCdp;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use tokio::sync::broadcast;

/// Chrome's unique login key. `url` is the form page URL as the store holds it (`GURL::spec`).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginKey {
    pub signon_realm: String,
    pub url: String,
    pub username_element: String,
    pub username_value: String,
    pub password_element: String,
}

impl fmt::Debug for LoginKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LoginKey({}, <redacted>)", self.signon_realm)
    }
}

/// One stored login. `scheme` is Chrome's `PasswordForm::Scheme` (0 html, 1 basic, 2 digest, 3 other, 4 username only).
/// Times are milliseconds since the Unix epoch (0 = unset).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    pub signon_realm: String,
    pub url: String,
    pub scheme: i32,
    pub username_element: String,
    pub username_value: String,
    pub password_element: String,
    pub password_value: String,
    pub date_created: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_last_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_password_modified: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by_user: Option<bool>,
}

impl Login {
    pub fn key(&self) -> LoginKey {
        LoginKey {
            signon_realm: self.signon_realm.clone(),
            url: self.url.clone(),
            username_element: self.username_element.clone(),
            username_value: self.username_value.clone(),
            password_element: self.password_element.clone(),
        }
    }

    pub fn blocked(&self) -> bool {
        self.blocked_by_user.unwrap_or(false)
    }
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Login({}, <redacted>)", self.signon_realm)
    }
}

/// The domain revision this client needs (`TabRippleSync.enable` reports it). Revision 2 added the row preconditions of `updateLogin` and
/// `removeLogin`; revision 3 makes `addLogin`, `updateLogin` and `removeLogin` answer success only after a read of the store shows the row
/// as written (a store that dropped the write is an error: "Write not applied", or "Login changed" when another writer got in). A bridge
/// without them (stock CEF has no domain at all; a dist built before the patch changed answers `{}` or an older revision) is not used.
pub const REVISION: u32 = 3;

/// The revision that has `getDefaultSearch`, `setDefaultSearch` and the `defaultSearchChanged` event (the search engine type needs it).
pub const REVISION_SEARCH: u32 = 4;

/// The revision that has `getAddresses`, `saveAddress`, `removeAddress` and the `addressesChanged` event (the address type needs it).
pub const REVISION_ADDRESS: u32 = 5;

/// The revision that has `getVisits`, a `deleteVisits` that removes exactly the visits it lists (no redirect chains) and counts them,
/// `addSyncedPages`, `markAgentTab`, the `at`, `echo`, `rangeless` and `requested` fields of `historyDeleted`, and an `addSyncedVisits` that skips a
/// visit the history already has (also under another fragment of the page). Revision 8: `getVisits` takes `everyVisit` (every stored visit of a web
/// page, redirect parents and hidden ones too: a bridge that ignored it would let a page clear be published while a visit of the page is left),
/// `deleteVisits` makes its deletion durable before it answers and never skips a visit that shares its time with the last one of a chunk. The history
/// type needs it: a bridge of revision 6 deleted more than a received clear named.
pub const REVISION_HISTORY: u32 = 8;

/// The address fields the bridge reads and writes (Chromium `FieldType` names), the country first: the address model of a profile depends on it.
pub const ADDRESS_FIELDS: [&str; 6] = ["ADDRESS_HOME_COUNTRY", "NAME_FULL", "ADDRESS_HOME_STREET_ADDRESS", "ADDRESS_HOME_ZIP", "PHONE_HOME_WHOLE_NUMBER", "EMAIL_ADDRESS"];

/// The longest text (UTF-8 bytes) the bridge takes for a username, password or note. The records of the other platforms hold at most 8,192
/// UTF-16 units of note, which can be three bytes each.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;

/// What the caller read of a login: lowercase hex SHA-256 of its password and note (UTF-8). The bridge refuses an update or removal when the
/// stored row no longer matches, so an edit planned from an old read cannot overwrite what the user changed in the meantime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RowDigest {
    pub password_sha256: String,
    pub note_sha256: String,
}

/// `add`, `update` or `remove`. Desktop's store reports removes in the change list (only Android's sends a retained list instead),
/// but a missed event is still possible: reconcile against `get_logins` and do not rely on events alone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginChange {
    #[serde(rename = "type")]
    pub kind: String,
    pub key: LoginKey,
    #[serde(default)]
    pub password_changed: bool,
}

/// A history deletion as the history service reports it. `begin` and `end` are Unix milliseconds (both 0 for all history; `end` can be
/// huge for "until now and later"). `restrict_urls` is set when only some URLs were affected (`restricted`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryDeletion {
    pub all_history: bool,
    pub expired: bool,
    pub begin: f64,
    pub end: f64,
    pub restricted: bool,
    pub restrict_urls: Vec<String>,
    /// URLs whose rows are gone entirely (at most 10,000), listed only for a deletion with no time range (`rangeless`: `deleteUrl`, "remove from
    /// history" on a page).
    pub urls: Vec<String>,
    /// When the browser saw the deletion (Unix milliseconds): a range that has no end, or ends later, reaches up to here.
    #[serde(default)]
    pub at: f64,
    /// A deletion this app asked for (`delete_visits`): not a user action, never uploaded.
    #[serde(default)]
    pub echo: bool,
    /// A deletion that names addresses and has no time range.
    #[serde(default)]
    pub rangeless: bool,
    /// The user's request to clear a time range (clear browsing data), reported when it was made: `all_history`, or `begin` and `end`, whether
    /// or not any visit was found in the range. The deletion that follows for the same range is not reported again.
    #[serde(default)]
    pub requested: bool,
}

/// One page of another device for `addSyncedPages`: the address, the title, the device (the visits' originator) and the times (Unix milliseconds).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedPage {
    pub url: String,
    pub title: String,
    pub originator: String,
    pub visit_times: Vec<f64>,
}

/// One page of `getVisits`: an address, its title, and the times (Unix milliseconds, with microsecond fractions) of its visits.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisitedPage {
    pub url: String,
    pub title: String,
    pub times: Vec<f64>,
}

/// An answer of `getVisits`: at most 5,000 stored visits were looked at; `next_us` (Unix microseconds) is where the next call starts.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Visits {
    pub pages: Vec<VisitedPage>,
    pub examined: usize,
    #[serde(default)]
    pub next_us: Option<f64>,
}

/// The default search engine as `getDefaultSearch` reports it. `prepopulate_id` is Chrome's id for a built-in engine (Google 1, Bing 3,
/// Naver 67, Daum 68, DuckDuckGo 92, Ecosia 101, Brave 109), 0 for an engine that is not one, `None` when there is no default.
/// `managed`: a policy or an extension decides the default, so the user's choice cannot be changed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultSearch {
    pub managed: bool,
    #[serde(default)]
    pub prepopulate_id: Option<i32>,
    #[serde(default)]
    pub keyword: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// One field of an address: a Chromium `FieldType` name and its raw value (empty when unset). Values never go into `Debug` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressField {
    pub name: String,
    pub value: String,
}

impl AddressField {
    pub fn new(name: &str, value: &str) -> Self { Self { name: name.into(), value: value.into() } }
}

impl fmt::Debug for AddressField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "AddressField({}, <redacted>)", self.name) }
}

/// A local address profile of the default profile. `guid` is Chrome's profile id (a UUID). Times are Unix milliseconds (0 = unset).
#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub guid: String,
    pub fields: Vec<AddressField>,
    #[serde(default)]
    pub date_modified: f64,
    #[serde(default)]
    pub date_last_used: f64,
}

impl Address {
    /// The value of a field ("" when unset or not listed).
    pub fn get(&self, name: &str) -> &str {
        self.fields.iter().find(|f| f.name == name).map_or("", |f| f.value.as_str())
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "Address({}, <redacted>)", self.guid) }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SyncEvent {
    AddressesChanged,
    LoginsChanged(Vec<LoginChange>),
    HistoryDeleted(HistoryDeletion),
    DefaultSearchChanged { managed: bool, prepopulate_id: Option<i32> },
}

pub struct SyncEvents(broadcast::Receiver<crate::cdp::Event>);

impl SyncEvents {
    /// The sync events already heard and not yet read, without waiting. The second value is `true` when events were lost (a lagged receiver) or the
    /// connection is gone: the caller must read everything again.
    pub fn drain(&mut self) -> (Vec<SyncEvent>, bool) {
        let mut out = Vec::new();
        loop {
            match self.0.try_recv() {
                Ok(event) => out.extend(parse_event(&event.method, event.params)),
                Err(broadcast::error::TryRecvError::Empty) => return (out, false),
                Err(broadcast::error::TryRecvError::Lagged(_)) => return (out, true),
                Err(broadcast::error::TryRecvError::Closed) => return (out, true),
            }
        }
    }

    /// Next sync event; `None` when the connection is gone. A lagged receiver reports `Err(())` once: the caller must re-read everything.
    pub async fn next(&mut self) -> Option<std::result::Result<SyncEvent, ()>> {
        loop {
            match self.0.recv().await {
                Ok(event) => {
                    if let Some(parsed) = parse_event(&event.method, event.params) {
                        return Some(Ok(parsed));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => return Some(Err(())),
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

fn parse_event(method: &str, params: Value) -> Option<SyncEvent> {
    match method {
        "TabRippleSync.loginsChanged" => Some(SyncEvent::LoginsChanged(serde_json::from_value(params.get("changes")?.clone()).ok()?)),
        "TabRippleSync.historyDeleted" => Some(SyncEvent::HistoryDeleted(serde_json::from_value(params).ok()?)),
        "TabRippleSync.addressesChanged" => Some(SyncEvent::AddressesChanged),
        "TabRippleSync.defaultSearchChanged" => Some(SyncEvent::DefaultSearchChanged {
            managed: params.get("managed").and_then(Value::as_bool).unwrap_or(false),
            prepopulate_id: params.get("prepopulateId").and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok()),
        }),
        _ => None,
    }
}

impl SyncCdp {
    /// Start `loginsChanged` and `historyDeleted` events (keys and ranges only). Returns the bridge's revision (1 when it reports none).
    /// A browser without the domain answers with a protocol error (`method not found`).
    pub async fn enable(&self) -> Result<u32> {
        let result = self.call("TabRippleSync.enable", json!({})).await?;
        Ok(result.get("revision").and_then(Value::as_u64).map_or(1, |n| n.min(u32::MAX as u64) as u32))
    }

    /// Which revision of the bridge the browser has, without leaving events on. `Ok(None)`: the browser has no domain at all (stock CEF).
    /// `Err`: the question could not be asked (connection problem), so the answer is not known.
    pub async fn revision(&self) -> Result<Option<u32>> {
        match self.enable().await {
            Ok(revision) => {
                let _ = self.disable().await;
                Ok(Some(revision))
            }
            Err(Error::Protocol { code: -32601, .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether the browser has the revision the password type needs (`REVISION`). Same answers as `revision`, folded to a yes or no.
    pub async fn available(&self) -> Result<bool> {
        Ok(self.revision().await?.is_some_and(|revision| revision >= REVISION))
    }

    pub async fn disable(&self) -> Result<()> {
        self.call("TabRippleSync.disable", json!({})).await.map(drop)
    }

    pub fn events(&self) -> SyncEvents {
        SyncEvents(self.subscribe())
    }

    /// Every login of the default profile's profile store, blocked sites included.
    pub async fn get_logins(&self) -> Result<Vec<Login>> {
        let result = self.call("TabRippleSync.getLogins", json!({})).await?;
        // The decode error is replaced: serde's messages quote the offending value, which could be a secret.
        let logins: Vec<Login> = serde_json::from_value(result.get("logins").cloned().unwrap_or(Value::Null))
            .map_err(|_| Error::Other("getLogins: unexpected reply shape".into()))?;
        match result.get("count").and_then(Value::as_u64) {
            Some(count) if count as usize == logins.len() => Ok(logins),
            _ => Err(Error::Other("getLogins: count does not match the list".into())),
        }
    }

    /// Number of stored logins only (the values are dropped as soon as they arrive).
    pub async fn login_count(&self) -> Result<usize> {
        let result = self.call("TabRippleSync.getLogins", json!({})).await?;
        result.get("count").and_then(Value::as_u64).map(|n| n as usize).ok_or_else(|| Error::Other("getLogins: no count".into()))
    }

    /// Fails with a protocol error if a login with the same key exists, or if a read after the write does not show the login as given.
    pub async fn add_login(&self, login: &Login) -> Result<()> {
        self.call("TabRippleSync.addLogin", json!({ "login": login })).await.map(drop)
    }

    /// Replaces the login named by `old` (the key may change). Fails if it is missing, the new key belongs to another login, or the stored row
    /// no longer has the password and note in `expected` (the user changed it after it was read; nothing is changed), or if a read after the
    /// write does not show the row as written. The edit is never written twice: another writer's value stays and reads as a local edit next round.
    pub async fn update_login(&self, login: &Login, old: &LoginKey, expected: &RowDigest) -> Result<()> {
        let params = json!({ "login": login, "oldKey": old, "expectedPasswordSha256": expected.password_sha256, "expectedNoteSha256": expected.note_sha256 });
        self.call("TabRippleSync.updateLogin", params).await.map(drop)
    }

    /// The default search engine of the default profile. Waits for the browser's keywords to load.
    pub async fn get_default_search(&self) -> Result<DefaultSearch> {
        let result = self.call("TabRippleSync.getDefaultSearch", json!({})).await?;
        serde_json::from_value(result).map_err(|_| Error::Other("getDefaultSearch: unexpected reply shape".into()))
    }

    /// Make the built-in engine with this prepopulate id the user's default. With `expected`, the browser changes nothing and fails ("Search changed")
    /// when the current default has another id (the user changed it after the caller read it). Succeeds only when a read after the write shows the
    /// engine as the default.
    pub async fn set_default_search(&self, prepopulate_id: i32, expected: Option<i32>) -> Result<()> {
        let mut params = json!({ "prepopulateId": prepopulate_id });
        if let Some(expected) = expected { params["expectedPrepopulateId"] = json!(expected); }
        self.call("TabRippleSync.setDefaultSearch", params).await.map(drop)
    }

    /// Every local address profile of the default profile (never an account profile). Waits for autofill's data to load.
    pub async fn get_addresses(&self) -> Result<Vec<Address>> {
        let result = self.call("TabRippleSync.getAddresses", json!({})).await?;
        // The decode error is replaced: serde's messages quote the offending value.
        let addresses: Vec<Address> = serde_json::from_value(result.get("addresses").cloned().unwrap_or(Value::Null))
            .map_err(|_| Error::Other("getAddresses: unexpected reply shape".into()))?;
        match result.get("count").and_then(Value::as_u64) {
            Some(count) if count as usize == addresses.len() => Ok(addresses),
            _ => Err(Error::Other("getAddresses: count does not match the list".into())),
        }
    }

    /// Creates the profile `guid` when none exists, otherwise changes only the listed fields (an empty value clears one). With `expected`, the
    /// profile must have exactly those values for those fields now, else the bridge fails ("Address changed") and changes nothing. Returns the
    /// profile as read back after autofill finished the write; fails ("Write not applied") when the profile is missing or no changed field changed.
    pub async fn save_address(&self, guid: &str, fields: &[AddressField], expected: Option<&[AddressField]>) -> Result<Address> {
        let mut params = json!({ "guid": guid, "values": fields });
        if let Some(expected) = expected { params["expectedFields"] = json!(expected); }
        let result = self.call("TabRippleSync.saveAddress", params).await?;
        serde_json::from_value(result.get("address").cloned().unwrap_or(Value::Null)).map_err(|_| Error::Other("saveAddress: unexpected reply shape".into()))
    }

    /// `false` when there was no such profile. Fails, removing nothing, when the profile differs from `expected` for those fields, or when a read
    /// after the removal still shows it.
    pub async fn remove_address(&self, guid: &str, expected: Option<&[AddressField]>) -> Result<bool> {
        let mut params = json!({ "guid": guid });
        if let Some(expected) = expected { params["expectedFields"] = json!(expected); }
        let result = self.call("TabRippleSync.removeAddress", params).await?;
        result.get("removed").and_then(Value::as_bool).ok_or_else(|| Error::Other("removeAddress: no result".into()))
    }

    /// Add visits another device made to the default profile's history (`originator` is that device's id). They are not local visits
    /// (`chrome.history` reports `isLocal` false), so they are never uploaded again. Times are Unix milliseconds. A visit the history already has
    /// (same device, same time, same page) is skipped, so a repeated call adds nothing. Returns how many were added.
    pub async fn add_synced_visits(&self, url: &str, title: &str, originator: &str, visit_times: &[f64]) -> Result<usize> {
        let result = self.call("TabRippleSync.addSyncedVisits", json!({ "url": url, "title": title, "originator": originator, "visitTimes": visit_times })).await?;
        result.get("added").and_then(Value::as_u64).map(|n| n as usize).ok_or_else(|| Error::Other("addSyncedVisits: no result".into()))
    }

    /// Adds the visits other devices made to the default profile's history, for several pages in one call (up to 200 pages and 2,000 times). The answer
    /// has one number per page, in order: how many visits were new, or -1 for a page the browser refused (not a web address, no device, no times). Like
    /// `add_synced_visits`, a visit the history already has (also under another fragment of the page) is skipped.
    pub async fn add_synced_pages(&self, pages: &[SyncedPage]) -> Result<Vec<i64>> {
        let result = self.call("TabRippleSync.addSyncedPages", json!({ "pages": pages })).await?;
        let added: Vec<i64> = result.get("added").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).ok_or_else(|| Error::Other("addSyncedPages: no result".into()))?;
        if added.len() != pages.len() { return Err(Error::Other("addSyncedPages: the answer does not match the pages".into())) }
        Ok(added)
    }

    /// The app's agent drives this tab (a target id) for `ttl_ms` from now: the visits the tab makes in that time are recorded as the agent's, which
    /// keeps them out of the history this app uploads, in any window. Calling again renews it; a `ttl_ms` of 0 ends it. Fails for an unknown tab.
    pub async fn mark_agent_tab(&self, target_id: &str, ttl_ms: u32) -> Result<()> {
        self.call("TabRippleSync.markAgentTab", json!({ "targetId": target_id, "ttlMs": ttl_ms })).await.map(drop)
    }

    /// One batch of the default profile's visits, oldest first, from `begin_ms` (inclusive) to `end_ms` (exclusive); an absent bound is open. A visit
    /// counts when a person would see it in the history page. With `local_only` the visits other devices made (added by `add_synced_visits`) and the
    /// ones made in the app's agent windows are left out: those are the visits this Mac uploads. `after_us` continues a batch (the previous `next_us`).
    /// With `every_visit` every stored visit of a web page counts, not only the ones a history page shows (redirect parents, hidden rows, other devices'
    /// and agent windows' visits too): the way to ask whether any visit of a page is left.
    pub async fn get_visits(&self, begin_ms: Option<f64>, end_ms: Option<f64>, local_only: bool, after_us: Option<f64>, every_visit: bool) -> Result<Visits> {
        let mut params = json!({ "localOnly": local_only });
        if every_visit { params["everyVisit"] = json!(true); }
        if let Some(v) = begin_ms { params["beginMs"] = json!(v); }
        if let Some(v) = end_ms { params["endMs"] = json!(v); }
        if let Some(v) = after_us { params["afterUs"] = json!(v); }
        let result = self.call("TabRippleSync.getVisits", params).await?;
        serde_json::from_value(result).map_err(|_| Error::Other("getVisits: unexpected reply shape".into()))
    }

    /// Deletes the visits in `[begin_ms, end_ms)` (an absent bound is open), exactly those: the browser lists the visits that match and removes them by
    /// id, so no visit outside the range or of another page goes, and the redirect chain of a visit is not followed. The deletion event that follows has
    /// `echo` set. With `page_keys` only the visits to those pages go (an address without its fragment; the same address with any fragment counts).
    /// An empty list is refused, and a list that matches no stored address deletes nothing. With `synced_only` only the visits other devices made
    /// (`add_synced_visits`) go. Returns how many visits were deleted.
    pub async fn delete_visits(&self, begin_ms: Option<f64>, end_ms: Option<f64>, page_keys: Option<&[String]>, synced_only: bool) -> Result<usize> {
        let mut params = json!({});
        if let Some(v) = begin_ms { params["beginMs"] = json!(v); }
        if let Some(v) = end_ms { params["endMs"] = json!(v); }
        if let Some(keys) = page_keys { params["pageKeys"] = json!(keys); }
        if synced_only { params["syncedOnly"] = json!(true); }
        let result = self.call("TabRippleSync.deleteVisits", params).await?;
        Ok(result.get("deleted").and_then(Value::as_u64).unwrap_or(0) as usize)
    }

    /// `false` when there was nothing to remove. Fails, removing nothing, when the stored row no longer has the password and note in `expected`;
    /// fails when a read after the removal still shows the login.
    pub async fn remove_login(&self, key: &LoginKey, expected: &RowDigest) -> Result<bool> {
        let params = json!({ "key": key, "expectedPasswordSha256": expected.password_sha256, "expectedNoteSha256": expected.note_sha256 });
        let result = self.call("TabRippleSync.removeLogin", params).await?;
        result.get("removed").and_then(Value::as_bool).ok_or_else(|| Error::Other("removeLogin: no result".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::Cdp;
    use crate::fakebrowser::{FakeBrowser, Reply};

    fn login(user: &str) -> Login {
        Login {
            signon_realm: "https://example.com/".into(),
            url: "https://example.com/login".into(),
            scheme: 0,
            username_element: "email".into(),
            username_value: user.into(),
            password_element: "pw".into(),
            password_value: "fake-secret-1".into(),
            date_created: 1_800_000_000_000.0,
            date_last_used: None,
            date_password_modified: None,
            action: None,
            note: Some("memo".into()),
            blocked_by_user: None,
        }
    }

    #[tokio::test]
    async fn the_sync_handle_reaches_the_domain_and_the_general_client_does_not() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| (r.method == "TabRippleSync.getLogins").then(|| Reply::Ok(json!({"count": 1, "logins": [login("a@example.com")]}))));
        let cdp = Cdp::start(link);
        assert!(matches!(cdp.browser("TabRippleSync.getLogins", json!({})).await, Err(Error::Protocol { code: -32601, .. })));
        assert!(browser.calls("TabRippleSync.getLogins").is_empty());
        let sync = cdp.sync_channel();
        assert_eq!(sync.login_count().await.unwrap(), 1);
        assert_eq!(sync.get_logins().await.unwrap()[0].username_value, "a@example.com");
        // The sync handle cannot drive tabs.
        assert!(matches!(sync.call("Target.getTargets", json!({})).await, Err(Error::Protocol { code: -32601, .. })));
    }

    #[tokio::test]
    async fn sync_events_reach_only_the_sync_subscriber() {
        let (_browser, link) = FakeBrowser::new();
        let cdp = Cdp::start(link);
        let sync = cdp.sync_channel();
        let mut general = cdp.subscribe();
        let mut events = sync.events();
        let key = login("a@example.com").key();
        cdp.dispatch_for_tests(&json!({"method": "TabRippleSync.loginsChanged", "params": {"changes": [{"type": "update", "key": key, "passwordChanged": true}]}}).to_string());
        cdp.dispatch_for_tests(r#"{"method":"Target.targetCreated","params":{}}"#);
        assert_eq!(general.try_recv().unwrap().method, "Target.targetCreated");
        assert!(general.try_recv().is_err());
        assert_eq!(events.next().await, Some(Ok(SyncEvent::LoginsChanged(vec![LoginChange { kind: "update".into(), key: key.clone(), password_changed: true }]))));
    }

    #[tokio::test]
    async fn only_a_bridge_with_row_preconditions_counts_as_available() {
        // (what `enable` answers, what `available` says, how many `disable` calls follow)
        for (reply, expected, disables) in [
            (Reply::Ok(json!({ "revision": REVISION })), Some(true), 1),
            (Reply::Ok(json!({ "revision": REVISION + 1 })), Some(true), 1),
            // A dist built before the preconditions existed answers with nothing.
            (Reply::Ok(json!({})), Some(false), 1),
            (Reply::Ok(json!({ "revision": 1 })), Some(false), 1),
            // Revision 2 answered success for a write the store may have dropped.
            (Reply::Ok(json!({ "revision": REVISION - 1 })), Some(false), 1),
            // Stock CEF has no such domain.
            (Reply::MethodNotFound, Some(false), 0),
            // Any other failure only means the answer is not known yet.
            (Reply::Err("busy".into()), None, 0),
        ] {
            let (browser, link) = FakeBrowser::new();
            let reply = std::sync::Mutex::new(Some(reply));
            browser.set_hook(move |r| (r.method == "TabRippleSync.enable").then(|| reply.lock().unwrap().take().unwrap_or(Reply::Ok(json!({})))));
            let sync = Cdp::start(link).sync_channel();
            assert_eq!(sync.available().await.ok(), expected);
            // The question does not leave the events on.
            assert_eq!(browser.calls("TabRippleSync.disable").len(), disables);
        }
    }

    #[tokio::test]
    async fn update_and_remove_carry_the_row_the_caller_read() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| match r.method.as_str() {
            "TabRippleSync.removeLogin" => Some(Reply::Ok(json!({ "removed": true }))),
            _ => None,
        });
        let sync = Cdp::start(link).sync_channel();
        let l = login("a@example.com");
        let expected = RowDigest { password_sha256: "aa".into(), note_sha256: "bb".into() };
        sync.update_login(&l, &l.key(), &expected).await.unwrap();
        assert!(sync.remove_login(&l.key(), &expected).await.unwrap());
        for method in ["TabRippleSync.updateLogin", "TabRippleSync.removeLogin"] {
            let sent = &browser.calls(method)[0].params;
            assert_eq!((sent["expectedPasswordSha256"].as_str(), sent["expectedNoteSha256"].as_str()), (Some("aa"), Some("bb")), "{method}");
        }
    }

    #[tokio::test]
    async fn a_write_the_bridge_could_not_confirm_is_an_error_for_every_kind_of_write() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| match r.method.as_str() {
            "TabRippleSync.addLogin" | "TabRippleSync.updateLogin" | "TabRippleSync.removeLogin" => Some(Reply::Err("Write not applied".into())),
            _ => None,
        });
        let sync = Cdp::start(link).sync_channel();
        let l = login("a@example.com");
        let expected = RowDigest { password_sha256: "aa".into(), note_sha256: "bb".into() };
        assert!(matches!(sync.add_login(&l).await, Err(Error::Protocol { .. })));
        assert!(matches!(sync.update_login(&l, &l.key(), &expected).await, Err(Error::Protocol { .. })));
        assert!(matches!(sync.remove_login(&l.key(), &expected).await, Err(Error::Protocol { .. })));
    }

    #[tokio::test]
    async fn the_revision_tells_a_missing_domain_from_an_old_one() {
        for (reply, expected) in [
            (Reply::Ok(json!({ "revision": 4 })), Some(Some(4))),
            (Reply::Ok(json!({})), Some(Some(1))),
            (Reply::MethodNotFound, Some(None)),
            (Reply::Err("busy".into()), None),
        ] {
            let (browser, link) = FakeBrowser::new();
            let reply = std::sync::Mutex::new(Some(reply));
            browser.set_hook(move |r| (r.method == "TabRippleSync.enable").then(|| reply.lock().unwrap().take().unwrap_or(Reply::Ok(json!({})))));
            assert_eq!(Cdp::start(link).sync_channel().revision().await.ok(), expected);
        }
    }

    #[tokio::test]
    async fn default_search_calls_and_event_have_the_shape_the_patch_uses() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| match r.method.as_str() {
            "TabRippleSync.getDefaultSearch" => Some(Reply::Ok(json!({ "managed": false, "prepopulateId": 67, "keyword": "naver.com", "name": "Naver" }))),
            _ => None,
        });
        let cdp = Cdp::start(link);
        let sync = cdp.sync_channel();
        let engine = sync.get_default_search().await.unwrap();
        assert_eq!((engine.managed, engine.prepopulate_id), (false, Some(67)));
        sync.set_default_search(68, Some(67)).await.unwrap();
        sync.set_default_search(1, None).await.unwrap();
        let calls = browser.calls("TabRippleSync.setDefaultSearch");
        assert_eq!((calls[0].params["prepopulateId"].as_i64(), calls[0].params["expectedPrepopulateId"].as_i64()), (Some(68), Some(67)));
        assert!(calls[1].params.get("expectedPrepopulateId").is_none(), "no precondition when none is given");
        let mut events = sync.events();
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.defaultSearchChanged","params":{"managed":false,"prepopulateId":109}}"#);
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.defaultSearchChanged","params":{"managed":true}}"#);
        assert_eq!(events.next().await, Some(Ok(SyncEvent::DefaultSearchChanged { managed: false, prepopulate_id: Some(109) })));
        assert_eq!(events.next().await, Some(Ok(SyncEvent::DefaultSearchChanged { managed: true, prepopulate_id: None })));
    }

    #[tokio::test]
    async fn address_calls_carry_the_guid_fields_and_precondition_and_hide_values() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| match r.method.as_str() {
            "TabRippleSync.getAddresses" => Some(Reply::Ok(json!({ "count": 1, "addresses": [{ "guid": "g", "fields": [{ "name": "NAME_FULL", "value": "Fake Name" }], "dateModified": 5.0, "dateLastUsed": 6.0 }] }))),
            "TabRippleSync.saveAddress" => Some(Reply::Ok(json!({ "address": { "guid": "g", "fields": [{ "name": "ADDRESS_HOME_ZIP", "value": "12345" }], "dateModified": 5.0, "dateLastUsed": 0.0 } }))),
            "TabRippleSync.removeAddress" => Some(Reply::Ok(json!({ "removed": true }))),
            _ => None,
        });
        let cdp = Cdp::start(link);
        let sync = cdp.sync_channel();
        let all = sync.get_addresses().await.unwrap();
        assert_eq!((all.len(), all[0].get("NAME_FULL"), all[0].get("EMAIL_ADDRESS")), (1, "Fake Name", ""));
        let zip = [AddressField::new("ADDRESS_HOME_ZIP", "12345")];
        let old = [AddressField::new("ADDRESS_HOME_ZIP", "")];
        assert_eq!(sync.save_address("g", &zip, Some(&old)).await.unwrap().get("ADDRESS_HOME_ZIP"), "12345");
        sync.save_address("g", &zip, None).await.unwrap();
        assert!(sync.remove_address("g", Some(&zip)).await.unwrap());
        let calls = browser.calls("TabRippleSync.saveAddress");
        assert_eq!(calls[0].params["expectedFields"][0]["name"], "ADDRESS_HOME_ZIP");
        assert!(calls[1].params.get("expectedFields").is_none(), "no precondition when none is given");
        assert_eq!(browser.calls("TabRippleSync.removeAddress")[0].params["expectedFields"][0]["value"], "12345");
        let shown = format!("{all:?} {:?}", zip[0]);
        assert!(!shown.contains("Fake Name") && !shown.contains("12345"), "values stay out of Debug output");
        let mut events = sync.events();
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.addressesChanged","params":{}}"#);
        assert_eq!(events.next().await, Some(Ok(SyncEvent::AddressesChanged)));
    }

    #[tokio::test]
    async fn visit_calls_carry_their_bounds_and_the_deletion_event_has_the_fields_the_patch_sends() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| match r.method.as_str() {
            "TabRippleSync.getVisits" => Some(Reply::Ok(json!({ "pages": [{ "url": "https://a.example/", "title": "A", "times": [1000.5, 2000.0] }], "examined": 2, "nextUs": 2_000_001.0 }))),
            "TabRippleSync.deleteVisits" => Some(Reply::Ok(json!({ "deleted": 3 }))),
            "TabRippleSync.addSyncedPages" => Some(Reply::Ok(json!({ "added": [2, -1] }))),
            "TabRippleSync.markAgentTab" => Some(Reply::Ok(json!({}))),
            _ => None,
        });
        let cdp = Cdp::start(link);
        let sync = cdp.sync_channel();
        let visits = sync.get_visits(Some(500.0), None, true, Some(9.0), false).await.unwrap();
        assert_eq!((visits.pages.len(), visits.pages[0].times.clone(), visits.examined, visits.next_us), (1, vec![1000.5, 2000.0], 2, Some(2_000_001.0)));
        let sent = &browser.calls("TabRippleSync.getVisits")[0].params;
        assert_eq!((sent["beginMs"].as_f64(), sent.get("endMs"), sent["localOnly"].as_bool(), sent["afterUs"].as_f64()), (Some(500.0), None, Some(true), Some(9.0)));
        assert!(sent.get("everyVisit").is_none(), "only a request for every visit says so");
        sync.get_visits(None, None, false, None, true).await.unwrap();
        assert_eq!(browser.calls("TabRippleSync.getVisits")[1].params["everyVisit"], true);
        assert_eq!(sync.delete_visits(None, Some(2000.0), Some(&["https://a.example/".to_owned()]), false).await.unwrap(), 3);
        sync.delete_visits(Some(1.0), None, None, true).await.unwrap();
        let calls = browser.calls("TabRippleSync.deleteVisits");
        assert!(calls[0].params.get("syncedOnly").is_none() && calls[1].params["syncedOnly"] == true, "only a request for synced visits says so");
        let page = |url: &str| SyncedPage { url: url.into(), title: "t".into(), originator: "phone".into(), visit_times: vec![1.0, 2.0] };
        assert_eq!(sync.add_synced_pages(&[page("https://a.example/"), page("file:///x")]).await.unwrap(), vec![2, -1]);
        let sent = &browser.calls("TabRippleSync.addSyncedPages")[0].params;
        assert_eq!((sent["pages"][0]["url"].as_str(), sent["pages"][0]["originator"].as_str(), sent["pages"][1]["visitTimes"][1].as_f64()), (Some("https://a.example/"), Some("phone"), Some(2.0)));
        sync.mark_agent_tab("TAB1", 60_000).await.unwrap();
        assert_eq!((browser.calls("TabRippleSync.markAgentTab")[0].params["targetId"].as_str(), browser.calls("TabRippleSync.markAgentTab")[0].params["ttlMs"].as_u64()), (Some("TAB1"), Some(60_000)));
        assert_eq!((calls[0].params.get("beginMs"), calls[0].params["endMs"].as_f64(), calls[0].params["pageKeys"][0].as_str()), (None, Some(2000.0), Some("https://a.example/")));
        assert!(calls[1].params.get("pageKeys").is_none() && calls[1].params.get("endMs").is_none(), "an absent list is not an empty one");
        let mut events = sync.events();
        // A bridge of the older revision sends none of the new fields: they read as not the app's own, not rangeless, no time.
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.historyDeleted","params":{"allHistory":false,"expired":false,"begin":1.0,"end":2.0,"restricted":false,"restrictUrls":[],"urls":[]}}"#);
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.historyDeleted","params":{"allHistory":false,"expired":false,"begin":0.0,"end":0.0,"restricted":false,"restrictUrls":[],"urls":["https://a.example/"],"at":5000.0,"echo":true,"rangeless":true}}"#);
        let Some(Ok(SyncEvent::HistoryDeleted(old))) = events.next().await else { panic!("no event") };
        assert_eq!((old.at, old.echo, old.rangeless), (0.0, false, false));
        let Some(Ok(SyncEvent::HistoryDeleted(new))) = events.next().await else { panic!("no event") };
        assert_eq!((new.at, new.echo, new.rangeless, new.requested, new.urls), (5000.0, true, true, false, vec!["https://a.example/".to_owned()]));
        // `drain` takes what was heard without waiting.
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.historyDeleted","params":{"allHistory":true,"expired":false,"begin":0.0,"end":0.0,"restricted":false,"restrictUrls":[],"urls":[],"at":6000.0,"requested":true}}"#);
        cdp.dispatch_for_tests(r#"{"method":"TabRippleSync.addressesChanged","params":{}}"#);
        let (heard, lost) = events.drain();
        assert!(!lost && heard.len() == 2 && matches!(&heard[0], SyncEvent::HistoryDeleted(d) if d.requested && d.all_history), "{heard:?}");
        assert_eq!(events.drain(), (vec![], false));
    }

    #[test]
    fn debug_output_hides_values() {
        let l = login("someone@example.com");
        let shown = format!("{l:?} {:?}", l.key());
        assert!(!shown.contains("someone") && !shown.contains("fake-secret") && !shown.contains("memo"));
    }
}
