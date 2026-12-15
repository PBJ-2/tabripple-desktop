//! Encrypted archive and never-freeze records. The browser owns the local projection.
use super::*;

const NEVER_FREEZE: &str = "neverFreeze";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRecord {
    pub url: String,
    pub title: String,
    pub archived_at: u64,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_reason: Option<ArchiveDeletion>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArchiveDeletion { User, Retention }

#[derive(Serialize, Deserialize)]
struct SiteRecord { list: String, domain: String, on: SiteValue }
#[derive(Serialize, Deserialize)]
struct SiteValue { v: bool, t: String }

pub fn archive_id(id: &str) -> Option<String> {
    Some(format!("ar.{}", uuid::Uuid::parse_str(id).ok()?))
}

impl ArchiveRecord {
    pub fn from_entry(entry: &tabripple_core::archive::Entry, device: &str) -> Option<Self> {
        (!entry.post && session::web(&entry.url)).then(|| Self {
            url: entry.url.clone(), title: session::clean_text(&entry.title, 256),
            archived_at: entry.archived_at, device: device.into(), deleted: None, delete_reason: None,
        })
    }

    /// Only the owner may expire an entry; an explicit user action may delete any entry.
    pub fn local_deletion(&self, device: &str, user_deleted: bool) -> Option<ArchiveDeletion> {
        if user_deleted { Some(ArchiveDeletion::User) }
        else if self.device == device { Some(ArchiveDeletion::Retention) }
        else { None }
    }

    pub fn deleted_by_user(&self) -> bool {
        let Some(clock) = self.deleted.as_deref() else { return false };
        match self.delete_reason {
            Some(reason) => reason == ArchiveDeletion::User,
            // Older clients did not distinguish the owner's retention from deletion.
            None => clock.splitn(3, '-').nth(2).is_some_and(|writer| writer != self.device),
        }
    }
}

/// Which kinds of staged records `Client::flush_data` may upload. A type that is off keeps its staged records until it is turned on.
#[derive(Clone, Copy, Default)]
pub struct DataKinds {
    pub sites: bool,
    pub archive: bool,
    pub passwords: bool,
    /// `setting` records (the default search engine).
    pub search: bool,
    /// `address` records.
    pub addresses: bool,
    /// `bookmark` records.
    pub bookmarks: bool,
    /// `history` and `historyClear` records.
    pub history: bool,
}

fn domain_valid(s: &str) -> bool {
    s.len() <= 253 && s == tabripple_core::util::canon_host(s) && s.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-') &&
        label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

pub(super) fn valid_clock(t: &str) -> bool {
    t.splitn(3, '-').nth(2).is_some_and(|device| session::clock(t, device, now().unwrap_or(0)))
}

pub(super) fn supported(kind: &str) -> bool { matches!(kind, "siteList" | "archive" | "password" | "setting" | "address" | "bookmark" | "history" | "historyClear") }

pub(super) fn valid(ring: &ring::Ring, kind: &str, id: &str, doc: &Value, deleted: bool) -> Result<bool> {
    if !doc["readMin"].as_u64().is_some_and(|n| n <= 2) { return Ok(false) }
    let rec = &doc["rec"];
    Ok(match kind {
        "siteList" if !deleted => serde_json::from_value::<SiteRecord>(rec.clone()).is_ok_and(|s| {
            s.list == NEVER_FREEZE && domain_valid(&s.domain) && valid_clock(&s.on.t)
                && ring.id_key().is_ok_and(|key| c::site_list_record_id(&key, NEVER_FREEZE, &s.domain) == id)
        }),
        "password" => super::password::valid(id, doc),
        "setting" => super::setting::valid(id, doc),
        "address" => super::address::valid(id, doc),
        "bookmark" => super::bookmark::valid(id, doc),
        "history" => ring.id_key().is_ok_and(|key| super::history::valid(&key, id, doc)),
        "historyClear" => super::history::valid_clear(id, doc),
        "archive" => id.strip_prefix("ar.").is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()) &&
            serde_json::from_value::<ArchiveRecord>(rec.clone()).is_ok_and(|a| {
                session::web(&a.url) && a.title.chars().count() <= 256 && uuid::Uuid::parse_str(&a.device).is_ok()
                    && a.deleted.is_some() == deleted && a.deleted.as_deref().is_none_or(valid_clock)
            }),
        _ => false,
    })
}

pub(super) fn document(record: impl Serialize) -> Value { json!({"schema":2,"readMin":2,"writeMin":2,"rec":record}) }
fn archive_deleted(doc: &Value) -> bool { doc["rec"]["deleted"].is_string() }
fn kind_for(id: &str) -> &'static str {
    if id.starts_with("sl.") { "siteList" } else if id.starts_with(super::password::PREFIX) { super::password::KIND }
    else if id.starts_with(super::setting::PREFIX) { super::setting::KIND }
    else if id.starts_with(super::address::PREFIX) { super::address::KIND }
    else if id.starts_with(super::bookmark::PREFIX) { super::bookmark::KIND }
    else if id.starts_with(super::history::PREFIX) { super::history::KIND }
    else if id.starts_with(super::history::CLEAR_PREFIX) { super::history::CLEAR_KIND } else { "archive" }
}
/// The envelope's `deleted` flag: a tombstone nothing newer has revived.
fn doc_deleted(kind: &str, doc: &Value) -> bool {
    match kind {
        super::password::KIND => super::password::dead(doc),
        super::setting::KIND => false,
        super::address::KIND => super::address::dead(doc),
        super::bookmark::KIND => super::bookmark::dead(doc),
        super::history::KIND => super::history::dead(doc),
        super::history::CLEAR_KIND => super::history::dead_clear(doc),
        _ => archive_deleted(doc),
    }
}
fn can_write(doc: &Value) -> bool { doc["writeMin"].as_u64().is_some_and(|n| n <= 2) }

pub(super) fn merge(id: &str, mut next: Value, old: &Value) -> Option<Value> {
    if !can_write(old) { return None }
    if id.starts_with(super::history::PREFIX) { return super::history::merge(&next, old) }
    if id.starts_with(super::history::CLEAR_PREFIX) { return super::history::merge_clear(&next, old) }
    if id.starts_with(super::password::PREFIX) { return super::password::merge(&next, old) }
    if id.starts_with(super::setting::PREFIX) { return super::setting::merge(next, old) }
    if id.starts_with(super::address::PREFIX) { return super::address::merge(&next, old) }
    if id.starts_with(super::bookmark::PREFIX) { return super::bookmark::merge(&next, old) }
    if kind_for(id) == "siteList" {
        if next["rec"]["on"]["t"].as_str() <= old["rec"]["on"]["t"].as_str() { return None }
    } else {
        let deleted = &next["rec"]["deleted"];
        if !deleted.is_string() { return None }
        let user = |doc: &Value| ArchiveRecord::deserialize(&doc["rec"]).is_ok_and(|a| a.deleted_by_user());
        let (old_user, next_user) = (user(old), user(&next));
        if old_user && !next_user || old_user == next_user && deleted.as_str() <= old["rec"]["deleted"].as_str() { return None }
        let deleted = deleted.clone();
        let reason = next["rec"].get("deleteReason").cloned();
        next = old.clone();
        next["rec"]["deleted"] = deleted;
        if let Some(reason) = reason { next["rec"]["deleteReason"] = reason; }
        else if let Some(rec) = next["rec"].as_object_mut() { rec.remove("deleteReason"); }
        return Some(next);
    }
    extensions(&mut next, old);
    Some(next)
}

impl Client {
    pub fn sites(&self) -> impl Iterator<Item = (String, bool)> + '_ {
        self.clocked_sites().map(|(domain, on, _)| (domain, on))
    }

    pub fn clocked_sites(&self) -> impl Iterator<Item = (String, bool, u64)> + '_ {
        self.replica.rows.iter().filter(|(id, _)| id.starts_with("sl.")).filter_map(|(_, row)| {
            let s = serde_json::from_value::<SiteRecord>(row.doc["rec"].clone()).ok()?;
            let ms = s.on.t.split_once('-')?.0.parse().ok()?;
            Some((s.domain, s.on.v, ms))
        })
    }

    pub fn archives(&self) -> impl Iterator<Item = (&str, ArchiveRecord)> + '_ {
        self.replica.rows.keys().chain(self.replica.data_pending.keys().filter(|id| !self.replica.rows.contains_key(*id)))
            .filter(|id| id.starts_with("ar.")).filter_map(|id| {
                let pending = self.replica.data_pending.get(id);
                let doc = pending.filter(|doc| archive_deleted(doc)).or_else(|| self.replica.rows.get(id).map(|row| &row.doc)).or(pending)?;
                Some((id.as_str(), ArchiveRecord::deserialize(&doc["rec"]).ok()?))
            })
    }

    pub fn published_archive(&self, id: &str) -> bool { self.replica.rows.contains_key(id) || self.replica.data_pending.contains_key(id) }

    pub fn stage_site(&mut self, domain: &str, on: bool) -> Result<()> {
        if !domain_valid(domain) { return Ok(()) }
        let id = c::site_list_record_id(&self.ring()?.id_key()?, NEVER_FREEZE, domain);
        let previous = self.replica.data_pending.get(&id).or_else(|| self.replica.rows.get(&id).map(|row| &row.doc));
        let t = self.data_clock(previous.and_then(|p| p["rec"]["on"]["t"].as_str()))?;
        self.stage_site_at(domain, on, t.split_once('-').unwrap().0.parse()?)
    }

    pub fn stage_site_at(&mut self, domain: &str, on: bool, at: u64) -> Result<()> {
        if !domain_valid(domain) { return Ok(()) }
        let id = c::site_list_record_id(&self.ring()?.id_key()?, NEVER_FREEZE, domain);
        let t = format!("{at:015}-00000-{}", self.device_id());
        if self.replica.data_pending.get(&id).and_then(|p| p["rec"]["on"]["t"].as_str()) >= Some(t.as_str()) { return Ok(()) }
        self.replica.data_pending.insert(id, document(SiteRecord { list: NEVER_FREEZE.into(), domain: domain.into(), on: SiteValue { v: on, t } }));
        Ok(())
    }

    pub fn stage_archive(&mut self, id: String, record: ArchiveRecord) {
        if !self.published_archive(&id) { self.replica.data_pending.insert(id, document(record)); }
    }

    pub fn delete_archive(&mut self, id: &str, reason: ArchiveDeletion) -> Result<()> {
        let previous = self.replica.data_pending.get(id).or_else(|| self.replica.rows.get(id).map(|row| &row.doc));
        if let Some(old) = previous.filter(|doc| !archive_deleted(doc) || reason == ArchiveDeletion::User &&
            ArchiveRecord::deserialize(&doc["rec"]).is_ok_and(|a| !a.deleted_by_user())) {
            let mut next = old.clone();
            next["rec"]["deleted"] = json!(self.data_clock(None)?);
            next["rec"]["deleteReason"] = json!(reason);
            self.replica.data_pending.insert(id.into(), next);
        }
        Ok(())
    }

    pub(super) fn data_clock(&self, previous: Option<&str>) -> Result<String> {
        let at = now()?;
        let recorded = previous.and_then(|t| t.split_once('-')).and_then(|(ms, _)| ms.parse::<i64>().ok());
        let at = recorded.map_or(at, |ms| at.max(ms.saturating_add(1)));
        Ok(format!("{at:015}-00000-{}", self.device_id()))
    }

    pub async fn flush_data(&mut self, kinds: DataKinds) -> Result<()> {
        let allowed = |id: &str| match kind_for(id) {
            "siteList" => kinds.sites, super::password::KIND => kinds.passwords, super::setting::KIND => kinds.search,
            super::address::KIND => kinds.addresses, super::bookmark::KIND => kinds.bookmarks,
            super::history::KIND | super::history::CLEAR_KIND => kinds.history, _ => kinds.archive,
        };
        let pending = |client: &Self| client.replica.data_pending.keys().filter(|id| allowed(id)).cloned().collect::<Vec<_>>();
        let mut remaining = pending(self);
        for _ in 0..3 {
            let mut conflicts = Vec::new();
            for ids in remaining.chunks(100) {
                self.flush_data_batch(ids, &mut conflicts).await?;
            }
            if conflicts.is_empty() { return Ok(()) }
            self.fetch_current().await?;
            // A restore can settle the original conflicts and stage other acknowledged passwords.
            remaining = pending(self);
            if remaining.is_empty() { return Ok(()) }
        }
        bail!("sync data changed repeatedly")
    }

    /// Seals the listed records and sends them in as many requests as their size needs: one request body may not pass the server's 4 MiB
    /// (`BATCH_BYTES` keeps well under it), and a request the server still refuses as too large is split in two and tried again, so the same
    /// batch can never fail forever.
    async fn flush_data_batch(&mut self, ids: &[String], retry: &mut Vec<String>) -> Result<()> {
        let ring = self.ring()?;
        let mut prepared: Vec<(Value, w::Write)> = Vec::new();
        for id in ids {
            let next = &self.replica.data_pending[id];
            let (base, doc) = if let Some(old) = self.replica.rows.get(id) {
                let Some(doc) = merge(id, next.clone(), &old.doc) else { self.replica.data_pending.remove(id); continue };
                (old.seq, doc)
            } else { (0, next.clone()) };
            let kind = kind_for(id);
            let deleted = doc_deleted(kind, &doc);
            let ct = c::seal_record(&ring.key(ring.current)?, self.account_id(), kind, id, ring.current, &serde_json::to_vec(&doc)?)?;
            ensure!(ct.len() <= w::max_envelope_bytes(kind), "record exceeded envelope size");
            prepared.push((doc, w::Write { id: id.clone(), record_type: kind.into(), base, deleted, epoch: ring.current, ct: b64(ct) }));
        }
        let mut work: Vec<Vec<(Value, w::Write)>> = size_groups(prepared).into_iter().rev().collect();
        while let Some(group) = work.pop() {
            if group.is_empty() { continue }
            let mut docs = BTreeMap::new();
            let mut writes = Vec::new();
            for (doc, write) in group.iter().cloned() { docs.insert(write.id.clone(), doc); writes.push(write); }
            let batch = w::WriteRequest { writes, storage_gen: self.replica.generation.clone() };
            let req = self.endpoint.req(Method::POST, "changes").json(&batch);
            let response = match self.retry_read(req).await {
                Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a| a.status == StatusCode::GONE || a.code == w::error_code::STALE_EPOCH) => {
                    retry.extend(docs.into_keys());
                    continue;
                }
                Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a| a.status == StatusCode::PAYLOAD_TOO_LARGE) => {
                    ensure!(group.len() > 1, "a record is too large for the server");
                    let mut first = group;
                    let second = first.split_off(first.len() / 2);
                    work.push(second);
                    work.push(first);
                    continue;
                }
                other => other?,
            };
            let out: w::WriteResponse = response.limited_json().await?;
            ensure!(out.results.len() == docs.len(), "missing data write results");
            self.pending_reset = out.pending_reset;
            for result in out.results {
                let doc = docs.remove(&result.id).context("unexpected data write result")?;
                if result.ok {
                    self.replica.rows.insert(result.id.clone(), Row { seq: result.seq.context("missing sequence")?, doc });
                    self.replica.data_pending.remove(&result.id);
                } else { retry.push(result.id); }
            }
        }
        Ok(())
    }
}

/// The body of a write request stays under this many bytes of sealed text (the server's limit is 4 MiB, `MAX_REQUEST_BYTES`; the rest is margin
/// for the envelope fields and JSON).
const BATCH_BYTES: usize = 3 * 1024 * 1024;
/// A request carries at most this many records.
const BATCH_RECORDS: usize = 100;

/// Cuts a list of sealed writes into requests by their encoded size and count, in order. A single record never gets a request of its own
/// unless it alone fills one.
fn size_groups(items: Vec<(Value, w::Write)>) -> Vec<Vec<(Value, w::Write)>> {
    let mut groups: Vec<Vec<(Value, w::Write)>> = Vec::new();
    let mut bytes = 0usize;
    for item in items {
        let size = item.1.ct.len() + item.1.id.len() + 256;
        match groups.last_mut() {
            Some(last) if last.len() < BATCH_RECORDS && bytes + size <= BATCH_BYTES => { last.push(item); bytes += size; }
            _ => { groups.push(vec![item]); bytes = size; }
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn an_offline_site_edit_keeps_its_clock_after_a_newer_remote_delete() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = crate::http_test::client(&listener)?;
        let ring = crate::http_test::ring(&mut client)?;
        let domain = "mail.example.org";
        let id = c::site_list_record_id(&ring.id_key()?, NEVER_FREEZE, domain);
        let deleted = document(SiteRecord { list: NEVER_FREEZE.into(), domain: domain.into(),
            on: SiteValue { v: false, t: format!("000000000000020-00000-{}", client.device_id()) } });
        client.replica.rows.insert(id.clone(), Row { seq: 1, doc: deleted.clone() });
        client.stage_site_at(domain, true, 10)?;
        assert!(merge(&id, client.replica.data_pending[&id].clone(), &deleted).is_none());
        assert_eq!(client.sites().next(), Some((domain.into(), false)));
        Ok(())
    }

    #[tokio::test]
    async fn conflict_retry_skips_a_password_settled_by_a_full_scan() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut mac = client(&listener)?;
        let ring = ring(&mut mac)?;
        mac.replica.generation = Some("old".into());
        mac.replica.types = Some("password".into());
        let id = format!("pw.{}", uuid::Uuid::new_v4());
        let t = password::hlc(1, mac.device_id());
        let mut doc = document(json!({"origin":"https://example.org", "realm":"https://example.org/", "scheme":"form",
            "formUrl":"", "usernameField":"", "passwordField":"", "createdAt":1, "lastUsedAt":1,
            "username":{"v":"test","t":t}, "password":{"v":"test","t":t}, "note":{"v":"","t":t}}));
        mac.replica.data_pending.insert(id.clone(), doc.clone());
        // A restore settles the conflict but stages another previously acknowledged login.
        let other = format!("pw.{}", uuid::Uuid::new_v4());
        let mut prior = doc.clone();
        prior["rec"]["username"]["v"] = json!("other");
        mac.replica.rows.insert(other.clone(), Row { seq: 1, doc: prior });
        doc["rec"]["deleted"] = json!(password::hlc(2, mac.device_id()));
        let ct = c::seal_record(&ring.key(1)?, &ring.account, "password", &id, 1, &serde_json::to_vec(&doc)?)?;
        let tombstone = w::Envelope { id: id.clone(), record_type: "password".into(), seq: 1, deleted: true, epoch: 1, ct: b64(ct) };
        let server = async {
            let changed = json!({"error":"storageGen","genReason":"restore","storageGen":"new"});
            reply(&listener, "POST /v2/changes", 410, changed.clone()).await?;
            reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "new")?).await?;
            reply(&listener, "GET /v2/changes?after=0&types=password&limit=500&gen=old", 410, changed).await?;
            reply(&listener, "GET /v2/changes?after=0&types=password&limit=500&full=1&gen=new", 200,
                json!({"changes":[tombstone],"next":1,"more":false,"floor":0,"storageGen":"new"})).await?;
            reply(&listener, "POST /v2/changes", 200, json!({"results":[{"id":other,"ok":true,"seq":2}],"head":2})).await?;
            Ok::<_, anyhow::Error>(())
        };
        let kinds = DataKinds { passwords: true, ..Default::default() };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, mac.flush_data(kinds)) }).await??;
        assert!(mac.replica.data_pending.is_empty() && mac.replica.rows[&id].doc == doc);
        Ok(())
    }

    /// Long bookmark records (a 16 KiB title and a 32 KiB address each) as they wait for upload.
    fn long_bookmarks(client: &mut Client, first: usize, count: usize, title: usize) -> Vec<String> {
        let at = now().unwrap() - 60_000;
        let t = format!("{at:015}-00000-20000000-0000-4000-8000-000000000002");
        (first..first + count).map(|n| {
            let id = format!("bm.30000000-0000-4000-8000-{n:012}");
            let url = format!("https://a.example/{}", "u".repeat(32 * 1024 - 40));
            client.replica.data_pending.insert(id.clone(), document(json!({"kind": "bookmark", "createdAt": 1, "title": {"v": "t".repeat(title), "t": t}, "url": {"v": url, "t": t},
                "position": {"v": {"parent": "toolbar", "order": "V"}, "t": t}})));
            id
        }).collect()
    }

    #[tokio::test]
    async fn a_hundred_long_bookmarks_go_out_in_requests_under_the_servers_body_limit() -> Result<()> {
        use crate::http_test::{client as test_client, reply_with, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = test_client(&listener)?;
        ring(&mut client)?;
        client.replica.generation = Some("gen".into());
        let ids = long_bookmarks(&mut client, 0, 100, 16 * 1024);
        let total = ids.len();
        let server = async {
            let (mut written, mut requests) = (0usize, Vec::new());
            while written < total {
                reply_with(&listener, "POST /v2/changes", |body| {
                    assert!(body.len() < w::limits::MAX_REQUEST_BYTES, "a request of {} bytes is over the server's limit", body.len());
                    let request: w::WriteRequest = serde_json::from_slice(body).unwrap();
                    requests.push((request.writes.len(), body.len()));
                    written += request.writes.len();
                    (200, json!({"results": request.writes.iter().map(|w| json!({"id": w.id, "ok": true, "seq": 1})).collect::<Vec<_>>(), "head": 1}))
                }).await?;
            }
            Ok::<_, anyhow::Error>(requests)
        };
        let (requests, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async { tokio::try_join!(server, client.flush_data(DataKinds { bookmarks: true, ..Default::default() })) }).await??;
        assert!(requests.len() >= 3, "100 records of ~64 KiB cannot fit in two requests: {requests:?}");
        assert_eq!(requests.iter().map(|(n, _)| n).sum::<usize>(), total);
        assert!(client.replica.data_pending.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_request_the_server_refuses_as_too_large_is_split_and_the_halves_go_through() -> Result<()> {
        use crate::http_test::{client as test_client, reply_with, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = test_client(&listener)?;
        ring(&mut client)?;
        client.replica.generation = Some("gen".into());
        let ids = long_bookmarks(&mut client, 0, 8, 100);
        let total = ids.len();
        let server = async {
            let (mut written, mut sizes) = (0usize, Vec::new());
            while written < total {
                reply_with(&listener, "POST /v2/changes", |body| {
                    let request: w::WriteRequest = serde_json::from_slice(body).unwrap();
                    sizes.push(request.writes.len());
                    // A server (or a proxy) with a lower limit than the client expected: more than two records is too much.
                    if request.writes.len() > 2 { return (413, json!({})) }
                    written += request.writes.len();
                    (200, json!({"results": request.writes.iter().map(|w| json!({"id": w.id, "ok": true, "seq": 1})).collect::<Vec<_>>(), "head": 1}))
                }).await?;
            }
            Ok::<_, anyhow::Error>(sizes)
        };
        let (sizes, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async { tokio::try_join!(server, client.flush_data(DataKinds { bookmarks: true, ..Default::default() })) }).await??;
        assert_eq!(sizes[0], 8, "the first try carries everything");
        assert!(sizes.iter().skip(1).all(|n| *n <= 4), "then halves: {sizes:?}");
        assert!(client.replica.data_pending.is_empty() && client.replica.rows.len() == total);
        // One record the server still refuses is an error, not an endless retry.
        let id = long_bookmarks(&mut client, 50, 1, 100).remove(0);
        let server = reply_with(&listener, "POST /v2/changes", |_| (413, json!({})));
        let (_, result) = tokio::join!(server, client.flush_data(DataKinds { bookmarks: true, ..Default::default() }));
        assert!(result.is_err(), "a single record the server refuses fails the flush");
        assert!(client.replica.data_pending.contains_key(&id), "and stays staged");
        Ok(())
    }

    #[tokio::test]
    async fn archive_capacity_eviction_is_retention_but_user_removal_survives_restart() -> Result<()> {
        use tabripple_core::{archive::{Archive, Entry, MAX_ENTRIES}, vault::Vault};
        let path = std::env::temp_dir().join(format!("archive-reason-{}.json", uuid::Uuid::new_v4()));
        let vault = Vault::with_key(&[7; 32]);
        let entry = |id: &str| Entry { id: id.into(), url: "https://example.org/".into(), title: String::new(),
            favicon: String::new(), archived_at: 1, post: false, copy: None, history: Vec::new(), index: 0 };
        let evicted = uuid::Uuid::new_v4().to_string();
        let deleted = uuid::Uuid::new_v4().to_string();
        let restored = uuid::Uuid::new_v4().to_string();
        let mut entries = vec![entry(&deleted)];
        entries.extend((0..MAX_ENTRIES - 3).map(|i| entry(&format!("00000000-0000-4000-8000-{i:012}"))));
        entries.extend([entry(&restored), entry(&evicted)]);
        vault.write(&path, "archive", &serde_json::to_vec(&entries)?)?;
        let mut archive = Archive::open(path.clone(), vault.clone());
        archive.set_sync_enabled(true);
        assert!(archive.begin_reopen(&restored).is_some());
        archive.add(entry("new"))?;
        archive.add(entry("newer"))?;
        archive.take_by_user(&deleted)?;
        // Capacity can remove an entry while its restored tab is still opening.
        archive.end_reopen(&restored, true)?;
        let mut archive = Archive::open(path.clone(), vault);
        assert!(!archive.all().iter().any(|e| [&evicted, &deleted, &restored].contains(&&e.id)));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = crate::http_test::client(&listener)?;
        for (id, reason) in [(&evicted, ArchiveDeletion::Retention), (&deleted, ArchiveDeletion::User), (&restored, ArchiveDeletion::User)] {
            let id = archive_id(id).unwrap();
            let record = ArchiveRecord::from_entry(&entry(id.strip_prefix("ar.").unwrap()), client.device_id()).unwrap();
            let explicit = archive.user_deleted().contains(id.strip_prefix("ar.").unwrap());
            assert!(record.local_deletion(client.device_id(), explicit) == Some(reason));
            assert!(record.local_deletion("other-device", explicit) == if explicit { Some(ArchiveDeletion::User) } else { None });
            client.stage_archive(id.clone(), record);
            let pending = client.archives().find(|(key, _)| *key == id).unwrap().1;
            client.delete_archive(&id, pending.local_deletion(client.device_id(), explicit).unwrap())?;
            assert!(client.archives().find(|(key, _)| *key == id).unwrap().1.delete_reason == Some(reason));
        }
        let id = archive_id(&evicted).unwrap();
        client.delete_archive(&id, ArchiveDeletion::User)?;
        assert!(client.archives().find(|(key, _)| *key == id).unwrap().1.deleted_by_user(), "a later user action overrides retention");
        archive.acknowledge_user_deletions(&[deleted, restored].into_iter().collect())?;
        assert!(Archive::open(path.clone(), Vault::with_key(&[7; 32])).user_deleted().is_empty());
        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn archive_retention_is_not_a_user_deletion() {
        let device = uuid::Uuid::new_v4().to_string();
        let mut archive = ArchiveRecord {url:"https://example.org/".into(), title:String::new(), archived_at:1,
            deleted:Some(format!("000000000000002-00000-{device}")), delete_reason:None, device};
        assert!(!archive.deleted_by_user()); // Legacy owner tombstones are ambiguous.
        archive.delete_reason = Some(ArchiveDeletion::Retention);
        let aged_out = document(&archive);
        assert!(!archive.deleted_by_user());
        archive.delete_reason = Some(ArchiveDeletion::User);
        let user_delete = document(&archive);
        assert!(archive.deleted_by_user());
        assert!(merge("ar.a", aged_out.clone(), &user_delete).is_none());
        assert_eq!(merge("ar.a", user_delete.clone(), &aged_out), Some(user_delete));
    }

    #[test]
    fn site_lww_and_archive_tombstone_prevent_resurrection() {
        let site = |on, t| document(json!({"on":{"v":on,"t":t}}));
        let local = site(true, "0002");
        assert_eq!(merge("sl.a", local.clone(), &site(false, "0001")), Some(local.clone()));
        assert!(merge("sl.a", local, &site(false, "0003")).is_none());
        let entry = document(json!({"url":"https://example.org/"}));
        let mut deleted = entry.clone();
        deleted["rec"]["deleted"] = json!("0005");
        assert_eq!(merge("ar.a", deleted.clone(), &entry), Some(deleted.clone()));
        assert!(merge("ar.a", entry, &deleted).is_none());
    }
}
