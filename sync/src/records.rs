use super::*;
use anyhow::bail;
use serde_json::{Value,json};
use std::{collections::BTreeMap,path::Path};
use tabripple_core::vault::{Loaded,Vault};

pub mod address;
pub mod bookmark;
pub mod data;
pub mod fractional;
pub mod history;
pub mod password;
pub mod setting;

#[derive(Clone,Default,Serialize,Deserialize)]
pub struct Replica {
    cursor:i64,
    generation:Option<String>,
    rows:BTreeMap<String,Row>,
    pending:Option<Value>,
    // The saved tabs opt-out is the durable request. Only a confirmed tombstone
    // or confirmed absence for this device and generation discharges it.
    #[serde(default)]
    withdrawn:Option<(String,String)>,
    // Only metadata is retained; a full scan obtains the envelope from the server again.
    #[serde(default)]
    quarantined:BTreeMap<String,i64>,
    #[serde(default)]
    data_pending:BTreeMap<String,Value>,
    #[serde(default)]
    types:Option<String>,
    // A missing Chrome bridge is temporary, not a change of consent. Set by the app each round.
    #[serde(skip)]
    passwords_paused:bool,
    /// The digest of the sealed side file the `history` rows (and their staged edits) are kept in, apart from this one (`Client::checkpoint`): a
    /// large history is not written again with every small change of the rest. `None`: no side file (the rows, if any, are in this file).
    #[serde(default)]
    history_digest:Option<String>,
    /// The digest of the side file as last written or read, by file (not part of the checkpoint): an unchanged history is not written again.
    #[serde(skip)]
    history_saved:std::sync::Arc<std::sync::Mutex<BTreeMap<std::path::PathBuf,String>>>,
}
#[derive(Clone,Serialize,Deserialize)]
struct Row {seq:i64,doc:Value}

/// The side file of the `history` rows: where the checkpoint of this device keeps them (`Client::checkpoint`).
pub fn history_path(path:&Path)->std::path::PathBuf{let mut name=path.as_os_str().to_owned();name.push("-history");name.into()}
fn side_digest(bytes:&[u8])->String{use sha2::{Digest,Sha256};Sha256::digest(bytes).iter().take(16).map(|b|format!("{b:02x}")).collect()}
fn is_history_id(id:&str)->bool{id.starts_with(history::PREFIX)}
/// The entries of a map that are `history` rows (`only`), or all the others, written as a map without copying them.
struct Subset<'a,T>(&'a BTreeMap<String,T>,bool);
impl<T:Serialize> Serialize for Subset<'_,T> {
    fn serialize<S:serde::Serializer>(&self,s:S)->std::result::Result<S::Ok,S::Error> {
        use serde::ser::SerializeMap;
        let mut map=s.serialize_map(None)?;
        for (id,v) in self.0.iter().filter(|(id,_)|is_history_id(id)==self.1) {map.serialize_entry(id,v)?;}
        map.end()
    }
}
#[derive(Serialize)]
struct HistorySide<'a>{rows:Subset<'a,Row>,data_pending:Subset<'a,Value>}
#[derive(Deserialize)]
struct HistorySideOwned{#[serde(default)] rows:BTreeMap<String,Row>,#[serde(default)] data_pending:BTreeMap<String,Value>}
/// The checkpoint as written: the replica without its `history` rows, in the same shape (`Replica`'s fields).
#[derive(Serialize)]
struct MainView<'a>{
    cursor:i64,generation:&'a Option<String>,rows:Subset<'a,Row>,pending:&'a Option<Value>,quarantined:&'a BTreeMap<String,i64>,
    withdrawn:&'a Option<(String,String)>,
    data_pending:Subset<'a,Value>,types:&'a Option<String>,history_digest:Option<&'a str>,
}
impl Replica {
    pub fn cursor(&self)->i64{self.cursor}
    pub(crate) fn generation(&self)->Option<&str>{self.generation.as_deref()}
    pub fn sessions(&self)->impl Iterator<Item=(&str,&Value)>{self.rows.iter().filter(|(id,r)|readable(&r.doc,id)).map(|(id,r)|(id.as_str(),&r.doc["rec"]))}
}
fn readable(doc:&Value,id:&str)->bool {
    let rec=&doc["rec"];
    if doc["readMin"].as_u64().is_none_or(|v|v>2) || !matches!(rec["kind"].as_str(),Some("desktop"|"phone"|"tablet"|"mobile")) {return false}
    let Ok(s)=serde_json::from_value::<session::Session>(rec.clone()) else{return false};
    w::session_record_id(&s.device)==id && session::clock(&s.t,&s.device,now().unwrap_or(0)) && s.windows.len()<=20 && s.windows.iter().map(|w|w.tabs.len()).sum::<usize>()<=500 && s.windows.iter().map(|w|w.groups.len()).sum::<usize>()<=50 && s.windows.iter().all(|w| (w.tabs.is_empty() || w.active<w.tabs.len()) && w.tabs.iter().all(|t|session::web(&t.url) && t.title.chars().count()<=256) && w.groups.iter().all(|g|matches!(g.color.as_str(),"grey"|"gray"|"blue"|"red"|"yellow"|"green"|"pink"|"purple"|"cyan"|"orange")))
}
fn writable(doc:&Value,id:&str)->bool {readable(doc,id) && doc["writeMin"].as_u64().is_some_and(|v|v<=2)}
// Preserve extension fields on matched structural objects. Do not copy a removed
// tab's fields onto the tab which shifted into its former position.
fn extensions(new:&mut Value,old:&Value){
    if let (Some(n),Some(o))=(new.as_object_mut(),old.as_object()) {for (k,v) in o {
        if let Some(dst)=n.get_mut(k){extensions(dst,v)} else if k!="group" {n.insert(k.clone(),v.clone());}
    }} else if let (Some(n),Some(o))=(new.as_array_mut(),old.as_array()) {let mut used=vec![false;o.len()];for (i,v) in n.iter_mut().enumerate(){
        let key=["url","id"].into_iter().find(|k|v.get(k).is_some());
        let j=match key{Some(k)=>o.iter().enumerate().position(|(j,e)|!used[j] && e[k]==v[k]),None=>(i<o.len()).then_some(i)};
        if let Some(j)=j {used[j]=true;extensions(v,&o[j]);}
    }}
}
/// Puts the fields a client does not know back into a merged `rec` (known fields only, from `serde`), from the server's copy and the pending one:
/// inside the nested objects too, where the cell that won replaced the other whole. `keep_deleted` is whether the merge has a tombstone: a missing
/// one means it was revived, and the old copy's flag must not come back.
fn keep_unknown(merged:&mut Value,old:&Value,mine:&Value,keep_deleted:bool){
    extensions(merged,old);extensions(merged,mine);
    if !keep_deleted {if let Some(o)=merged.as_object_mut(){o.remove("deleted");}}
}
fn unpack(r:&ring::Ring,e:&w::Envelope)->Result<Value>{
    let ct=bytes(&e.ct)?;ensure!(ct.len()<=w::max_envelope_bytes(&e.record_type),"oversized record");
    let plain=c::open_record(&r.key(e.epoch)?,&r.account,&e.record_type,&e.id,e.epoch,&ct)?;
    Ok(serde_json::from_slice(&plain)?)
}
impl Client {
    fn label(&self)->String{format!("sync/v2/{}/profile/{}",self.id.account,self.id.checkpoint.local_id)}
    /// Persist cursor and its corresponding rows together, never in plaintext.
    /// The `history` rows have a sealed file of their own next to the checkpoint (`history_path`): a history of tens of thousands of pages is written
    /// only when it changed, and the rest of the replica (a few small records) stays cheap to write after every step. The side file is written first,
    /// the checkpoint second, with the side file's digest in it; a crash between the two leaves a side file that is newer than the checkpoint, which
    /// is harmless (rows only move forward, and the cursor makes the next fetch bring them again).
    pub fn checkpoint(&self,vault:&Vault,path:&Path)->Result<()> {
        let side=serde_json::to_vec(&HistorySide{rows:Subset(&self.replica.rows,true),data_pending:Subset(&self.replica.data_pending,true)})?;
        let digest=side_digest(&side);
        let side_path=history_path(path);
        let known=self.replica.history_saved.lock().unwrap().get(&side_path).cloned();
        if known.as_deref()!=Some(digest.as_str()) {
            ensure!(vault.write(&side_path,&self.history_label(),&side)?,"vault locked");
            self.replica.history_saved.lock().unwrap().insert(side_path,digest.clone());
        }
        let main=MainView{
            cursor:self.replica.cursor,generation:&self.replica.generation,rows:Subset(&self.replica.rows,false),pending:&self.replica.pending,
            withdrawn:&self.replica.withdrawn,
            quarantined:&self.replica.quarantined,data_pending:Subset(&self.replica.data_pending,false),types:&self.replica.types,history_digest:Some(&digest),
        };
        ensure!(vault.write(path,&self.label(),&serde_json::to_vec(&main)?)?,"vault locked");
        Ok(())
    }
    fn history_label(&self)->String{format!("{}/history",self.label())}
    pub fn load_checkpoint(&mut self,vault:&Vault,path:&Path)->Result<()> {
        let mut loaded=vault.read(path,&self.label());
        if loaded==Loaded::Corrupt && let Some(device)=&self.id.checkpoint.legacy_device {
            loaded=vault.read(path,&format!("sync/v2/{}/{device}",self.id.account));
        }
        self.replica=match loaded {
            Loaded::Missing=>Replica::default(),Loaded::Opened(v)=>serde_json::from_slice(&v)?,
            _=>bail!("unreadable encrypted replica"),
        };
        if self.replica.history_digest.is_some() {
            let side_path=history_path(path);
            match vault.read(&side_path,&self.history_label()) {
                Loaded::Opened(bytes)=>{
                    // What the side file holds is kept either way (its staged edits are the user's own data). When it is not the file the checkpoint
                    // was written with (a crash between the two writes, or a restore that brought back one of the files older than the other),
                    // the cursor cannot be trusted for the rows: it may be past rows this file lacks. The next fetch then reads everything again.
                    let side:HistorySideOwned=serde_json::from_slice(&bytes)?;
                    let digest=side_digest(&bytes);
                    if self.replica.history_digest.as_deref()!=Some(digest.as_str()) {self.replica.generation=None;}
                    self.replica.rows.extend(side.rows);
                    self.replica.data_pending.extend(side.data_pending);
                    self.replica.history_saved.lock().unwrap().insert(side_path,digest);
                }
                // Without its rows the cursor would skip them for good: the next fetch reads everything again. What was staged for upload is
                // rebuilt from the browser's own history and the clears already sent.
                _=>{self.replica.generation=None;self.replica.history_digest=None;}
            }
        }
        self.rebind_checkpoint();
        Ok(())
    }
    pub(crate) fn rebind_checkpoint(&mut self) {
        let Some(binding)=self.id.restore.as_ref().filter(|b|b.completed) else{return};
        let old_id=w::session_record_id(&binding.previous_device);
        let row=self.replica.rows.remove(&old_id);
        let mut pending=self.replica.pending.take().or_else(||row.filter(|r|writable(&r.doc,&old_id)).map(|r|r.doc));
        if let Some(doc)=pending.as_mut().filter(|doc|writable(doc,&old_id))
            && let Some((ms,count))=doc["rec"]["t"].as_str().and_then(|t| {
                let mut fields=t.splitn(3,'-');Some((fields.next()?,fields.next()?))
            }) {
            doc["rec"]["t"]=json!(format!("{ms}-{count}-{}",self.id.device));
            doc["rec"]["device"]=json!(self.id.device);
        }
        self.replica.pending=pending;
    }
    pub async fn fetch(&mut self)->Result<()> {self.fetch_pages(w::limits::MAX_FETCH_LIMIT).await}
    pub async fn fetch_pages(&mut self,limit:u32)->Result<()> {
        self.fetch_pages_with_notices(limit, &mut |_| {}).await
    }

    pub(crate) async fn fetch_pages_with_notices(&mut self,limit:u32,on_notice:&mut impl FnMut(w::DeviceReplacement))->Result<()> {
        self.fetch_selected(limit, None, on_notice).await.map(drop)
    }

    pub async fn fetch_types(&mut self, types: &[&str])->Result<()> {
        self.fetch_browser_types(types, false).await.map(drop)
    }

    /// Keep the last acknowledged passwords during bridge startup, never on an explicit opt-out.
    /// Return the server generation even for an empty filter, without advancing the data cursor.
    pub async fn fetch_browser_types(&mut self, types: &[&str], passwords_paused: bool)->Result<String> {
        self.replica.passwords_paused = passwords_paused && !types.contains(&password::KIND);
        self.fetch_selected(w::limits::MAX_FETCH_LIMIT, Some(types.join(",")), &mut |_| {}).await
    }

    pub(super) async fn fetch_current(&mut self)->Result<()> {
        self.fetch_selected(w::limits::MAX_FETCH_LIMIT, self.replica.types.clone(), &mut |_| {}).await.map(drop)
    }

    async fn fetch_selected(&mut self, limit:u32, types:Option<String>, on_notice:&mut impl FnMut(w::DeviceReplacement))->Result<String> {
        ensure!(limit>0,"zero page limit"); self.sync_keys_with_notices(on_notice).await?;
        if types.as_deref()==Some("") {
            let status = self.reset_status().await?;
            let paused = self.replica.passwords_paused;
            self.replica.rows.retain(|id, _| paused && id.starts_with(password::PREFIX));
            self.replica.quarantined.clear();self.replica.cursor=0;
            self.replica.types=types;
            return Ok(status.storage_gen)
        }
        let mut full=self.replica.generation.is_none() || self.replica.types!=types;
        let mut generation=self.replica.generation.clone();let mut restarts=0;
        let mut recovering = false;
        'restart: loop {
            let mut rows=if full{BTreeMap::new()}else{self.replica.rows.clone()};let mut cursor=if full{0}else{self.replica.cursor};
            let mut quarantined=if full{BTreeMap::new()}else{self.replica.quarantined.clone()};
            loop {
                let q=w::ChangesQuery{after:cursor,types:types.clone(),limit:Some(limit),full:full.then_some(1),storage_gen:generation.clone()};
                let req=self.endpoint.req(Method::GET,"changes").query(&q);
                let page:w::ChangesResponse=match self.retry_read(req).await {Ok(r)=>r.limited_json().await?,Err(err)=>{
                    let Some(e)=err.downcast_ref::<ApiError>() else{return Err(err)};
                    if e.status!=StatusCode::GONE || restarts>=5{return Err(err)}
                    match (e.code.as_str(),e.reason.as_deref()) {
                        (w::error_code::RESYNC,_)=>{},(w::error_code::STORAGE_GEN,Some("lost"|"restore"))=>{
                            recovering = true;
                            if self.replica.pending.is_none() && types.as_deref().is_none_or(|list| list.split(',').any(|k| k == "session")) {
                                let id = w::session_record_id(self.device_id());
                                self.replica.pending = self.replica.rows.get(&id).filter(|r| writable(&r.doc, &id)).map(|r| r.doc.clone());
                            }
                        },_=>return Err(err), // reset must be surfaced, never republished
                    }
                    full=true;generation=e.generation.clone();restarts+=1;continue 'restart;
                }};
                ensure!(generation.as_ref().is_none_or(|g|g==&page.storage_gen) && page.next>=cursor && (!page.more || page.next>cursor),"invalid changes continuation");
                if generation.is_none() && matches!(page.gen_reason.as_deref(), Some("restore" | "lost")) {
                    recovering = true;
                }
                generation=Some(page.storage_gen);self.pending_reset=page.pending_reset;
                for notice in page.device_replacements {on_notice(notice);}
                if !page.rejoin_requests.is_empty() {self.sync_keys_with_notices(on_notice).await?;}
                let mut ring=self.ring()?;
                let mut refreshed=false;
                for e in page.changes {ensure!(e.seq>cursor && e.seq<=page.next,"invalid envelope sequence");cursor=e.seq;
                    if e.record_type!="session" && !data::supported(&e.record_type) {continue}
                    if rows.get(&e.id).is_some_and(|row| row.seq >= e.seq) { continue }
                    if !refreshed && ring.key(e.epoch).is_err(){self.sync_keys_with_notices(on_notice).await?;ring=self.ring()?;refreshed=true;}
                    let opened = unpack(&ring,&e);
                    if e.record_type != "session" {
                        if let Ok(doc) = opened {
                            if data::valid(&ring, &e.record_type, &e.id, &doc, e.deleted)? {
                                rows.insert(e.id, Row { seq: e.seq, doc });
                            } else { rows.remove(&e.id); }
                        } else {
                            quarantined.insert(e.id, e.seq);
                        }
                        continue;
                    }
                    match opened {
                        Ok(doc) if !e.deleted => {quarantined.remove(&e.id);rows.insert(e.id,Row{seq:e.seq,doc});}
                        Ok(doc) if doc["rec"]["deleted"].is_string() => {quarantined.remove(&e.id);rows.remove(&e.id);}
                        _ => {
                            eprintln!("sync quarantined envelope id={:?} seq={}", e.id, e.seq);
                            quarantined.insert(e.id,e.seq);
                        }
                    }
                }
                cursor=page.next;if !page.more{break}
            }
            let ring=self.ring()?;rows.retain(|id,_| !id.starts_with(w::SESSION_RECORD_PREFIX) || ring.devices.iter().any(|d|w::session_record_id(&d.id)==*id));
            let passwords = types.as_deref().is_none_or(|list| list.split(',').any(|k| k == password::KIND));
            if recovering && (passwords || self.replica.passwords_paused) {
                self.recover_passwords();
            }
            if full && passwords {
                self.reconcile_pending_passwords(&rows);
            } else if full && self.replica.passwords_paused && !recovering {
                // An unrelated filtered scan may run before the server is restored.
                rows.extend(self.replica.rows.iter().filter(|(id, _)| id.starts_with(password::PREFIX))
                    .map(|(id, row)| (id.clone(), row.clone())));
            }
            let generation = generation.context("missing storage generation")?;
            self.replica.rows=rows;self.replica.cursor=cursor;self.replica.generation=Some(generation.clone());self.replica.quarantined=quarantined;
            self.replica.types=types;return Ok(generation)
        }
    }
    async fn retry_read(&mut self,req:reqwest::RequestBuilder)->Result<reqwest::Response>{
        for attempt in 0..=5{match self.send(req.try_clone().context("unrepeatable request")?).await {Err(e) if attempt<5 && transient(&e)=>pause(&e,attempt).await,other=>return other}}
        unreachable!()
    }
    /// Refresh unchanged sessions daily so they remain visible to other devices.
    pub fn stage_if_changed(&mut self, session: session::Session) -> Result<()> {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        let id = w::session_record_id(self.device_id());
        let old = self.replica.pending.as_ref().or_else(|| self.replica.rows.get(&id).map(|r| &r.doc));
        if old.is_some_and(|doc| doc["rec"]["windows"] == json!(session.windows)
            && doc["rec"]["updatedAt"].as_i64().is_some_and(|at| session.updated_at.saturating_sub(at) < DAY_MS)) { return Ok(()) }
        self.stage(session)
    }

    /// Keep unsent state through conflicts/temporary failures. Checkpoint after staging
    /// if the caller needs an offline edit to survive process death.
    pub fn stage(&mut self,s:session::Session)->Result<()> {
        let id=w::session_record_id(self.device_id());let mut doc=json!({"schema":2,"readMin":2,"writeMin":2,"rec":s});
        ensure!(writable(&doc,&id),"invalid outbound session");
        if let Some(old)=self.replica.pending.as_ref().or_else(||self.replica.rows.get(&id).map(|r|&r.doc)) {
            ensure!(writable(old,&id),"session requires newer client");if old["rec"]["t"].as_str()>=doc["rec"]["t"].as_str(){return Ok(())} extensions(&mut doc,old);
        }
        self.replica.withdrawn = None;
        self.replica.pending=Some(doc);Ok(())
    }

    /// Drop the old outbox before any network I/O, including on restart with tabs off.
    /// Keep only the sequence as a hint: a filtered fetch drops session rows, and a
    /// lost checkpoint or a server restore can leave no local evidence of a live row.
    pub fn disable_sessions(&mut self, vault: &Vault, path: &Path) -> Result<i64> {
        let base = self.replica.rows.get(&w::session_record_id(self.device_id())).map_or(0, |row| row.seq);
        let had_pending = self.replica.pending.take().is_some();
        let before = self.replica.rows.len();
        self.replica.rows.retain(|id, _| !id.starts_with(w::SESSION_RECORD_PREFIX));
        if before != self.replica.rows.len() || had_pending {
            // Re-enabling before a successful filtered fetch must still do a full scan.
            self.replica.types = Some(String::new());
            self.checkpoint(vault, path)?;
        }
        Ok(base)
    }

    /// The tabs-off preference retries this until the acknowledgement is checkpointed.
    /// Do not merge, compare clocks with, or re-publish a live session on conflict.
    pub async fn withdraw_session(&mut self, generation: String, mut base: i64) -> Result<()> {
        let id = w::session_record_id(self.device_id());
        let ack = (id.clone(), generation);
        if self.replica.withdrawn.as_ref() == Some(&ack) { return Ok(()) }
        let stamp = format!("{:015}-00000-{}", now()?, self.device_id());
        let doc = json!({"schema":2,"readMin":2,"writeMin":2,"rec":{"deleted":stamp}});
        // The preceding filtered fetch refreshed the keyring. A stale epoch or a
        // generation change is retried by the next round with fresh keys and filter.
        for _ in 0..6 {
            let result = match self.write_session(&id, &doc, base, true, Some(ack.1.clone())).await {
                // The server checks CAS before account quota. For this single base-zero
                // write an existing row would have returned a conflict, not a quota error.
                Err(error) if base == 0 && error.downcast_ref::<ApiError>().is_some_and(|e|
                    e.status == StatusCode::INSUFFICIENT_STORAGE && e.code == w::error_code::QUOTA && e.reason.is_none()) => {
                    self.replica.withdrawn = Some(ack);
                    return Ok(())
                }
                other => other?,
            };
            if result.ok {
                self.replica.withdrawn = Some(ack);
                return Ok(())
            }
            base = match result.current {
                None => 0,
                Some(e) => {
                    ensure!(e.id == id && e.record_type == "session" && e.seq > 0, "mismatched conflict");
                    if e.deleted && unpack(&self.ring()?, &e).is_ok_and(|d| d["rec"]["deleted"].is_string()) {
                        self.replica.withdrawn = Some(ack);
                        return Ok(())
                    }
                    e.seq
                }
            };
        }
        bail!("session withdrawal conflict retry limit")
    }

    async fn write_session(&mut self, id: &str, doc: &Value, base: i64, deleted: bool, storage_gen: Option<String>) -> Result<w::WriteResult> {
        let ring = self.ring()?;
        let ct = c::seal_record(&ring.key(ring.current)?, self.account_id(), "session", id, ring.current, &serde_json::to_vec(doc)?)?;
        ensure!(ct.len() <= w::max_envelope_bytes("session"), "session exceeds encrypted envelope limit");
        let write = w::Write { id: id.into(), record_type: "session".into(), base, deleted, epoch: ring.current, ct: b64(ct) };
        let batch = w::WriteRequest { writes: vec![write], storage_gen };
        let req = self.endpoint.req(Method::POST, "changes").json(&batch);
        // Repeat identical ciphertext if the server committed but the response was lost.
        let mut out: w::WriteResponse = self.retry_read(req).await?.limited_json().await?;
        self.pending_reset = out.pending_reset;
        ensure!(out.results.len() == 1, "missing write result");
        let result = out.results.remove(0);
        ensure!(result.id == id, "mismatched write result");
        if result.ok { ensure!(result.seq.is_some_and(|seq| seq > 0), "missing sequence"); }
        Ok(result)
    }

    pub async fn flush(&mut self)->Result<()> {
        if self.replica.pending.is_none(){return Ok(())}
        let mut deleted_base = 0;
        for _ in 0..6 {
            // Re-read keys before each new ciphertext, including after a stale-epoch rejection.
            if self.replica.generation.is_none(){self.fetch_current().await?}else{self.sync_keys().await?;}
            let id=w::session_record_id(self.device_id());
            let mut doc=self.replica.pending.clone().context("no pending session")?;let mut base=deleted_base;
            if let Some(r)=self.replica.rows.get(&id){ensure!(writable(&r.doc,&id),"session requires newer client");base=r.seq;
                if r.doc["rec"]["t"].as_str()>=doc["rec"]["t"].as_str(){self.replica.pending=None;return Ok(())}extensions(&mut doc,&r.doc);
            }
            let res=match self.write_session(&id, &doc, base, false, self.replica.generation.clone()).await {
                Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a|a.status==StatusCode::GONE) => {self.fetch_current().await?;continue},
                Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a|a.status==StatusCode::CONFLICT && a.code==w::error_code::STALE_EPOCH) => continue,
                other => other?,
            };
            if res.ok {let seq=res.seq.context("missing sequence")?;self.replica.rows.insert(id,Row{seq,doc});self.replica.pending=None;return Ok(())}
            self.replica.rows.remove(&id);
            deleted_base = 0;
            if let Some(e) = &res.current {
                ensure!(e.id == id && e.record_type == "session" && e.seq > 0, "mismatched conflict");
                self.sync_keys().await?;
                let doc = unpack(&self.ring()?, e)?;
                if e.deleted {
                    // Re-enabled: use the tombstone's sequence, never its fields.
                    ensure!(doc["rec"]["deleted"].is_string(), "invalid session tombstone");
                    deleted_base = e.seq;
                } else {
                    self.replica.rows.insert(id, Row { seq: e.seq, doc });
                }
            }
        }bail!("session write conflict retry limit")
    }
}
fn transient(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ApiError>().is_some_and(|e| e.status == StatusCode::TOO_MANY_REQUESTS
        || e.status.is_server_error() && e.status != StatusCode::INSUFFICIENT_STORAGE)
        || error.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_timeout() || e.is_connect() || e.is_request())
}
async fn pause(error: &anyhow::Error, attempt: u32) {
    tokio::time::sleep(crate::retry_delay(attempt, error)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_record_types_still_reports_and_clears_a_pending_reset() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let ring = ring(&mut client)?;
        let server = async {
            for execute_at in [Some(123_456), None] {
                reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
                reply(&listener, "GET /v2/reset", 200,
                    w::ResetStatus { execute_at, storage_gen: "gen".into(), gen_reason: None }).await?;
            }
            Ok::<(), anyhow::Error>(())
        };
        let fetch = async {
            client.fetch_types(&[]).await?;
            assert_eq!(client.pending_reset(), Some(w::PendingReset { execute_at: 123_456 }));
            client.fetch_types(&[]).await?;
            assert_eq!(client.pending_reset(), None);
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, fetch) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn enabling_another_type_restarts_the_filtered_scan() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let ring = ring(&mut client)?;
        let server = async {
            for (query, head) in [("after=0&types=session&limit=500&full=1", 12),
                ("after=12&types=session&limit=500&gen=gen", 20),
                ("after=0&types=session%2Carchive&limit=500&full=1&gen=gen", 20)] {
                reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
                reply(&listener, &format!("GET /v2/changes?{query}"), 200,
                    json!({"changes":[],"next":head,"more":false,"floor":0,"storageGen":"gen"})).await?;
            }
            Ok::<(), anyhow::Error>(())
        };
        let fetch = async {
            client.fetch_types(&["session"]).await?;
            client.fetch_types(&["session"]).await?;
            client.fetch_types(&["session", "archive"]).await
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, fetch) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn session_withdrawal_retries_after_restart_and_reenable_replaces_the_tombstone() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut mac = client(&listener)?;
        let ring = ring(&mut mac)?;
        mac.save()?;
        let device = mac.device_id().to_owned();
        let id = w::session_record_id(&device);
        let vault = Vault::ephemeral();
        let dir = std::env::temp_dir().join(format!("sync-withdraw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("replica");
        let snapshot = |at| session::build(&Default::default(), &Default::default(), &device,
            "test", at, &format!("{at:015}-00000-{device}"));
        mac.stage(snapshot(100)?)?;
        let live = mac.replica.pending.clone().unwrap();
        mac.replica.rows.insert(id.clone(), Row { seq: 3, doc: live.clone() });
        mac.checkpoint(&vault, &path)?;
        let server = async {
            let mut tombstone = None;
            for (base, status, response) in [
                (3, 409, json!({"error":w::error_code::STALE_EPOCH})),
                (0, 200, json!({"results":[{"id":id,"ok":false,"current":w::Envelope {
                    id:id.clone(), record_type:"session".into(), deleted:false, epoch:1, seq:4,
                    ct:b64(c::seal_record(&ring.key(1)?, &ring.account, "session", &id, 1, &serde_json::to_vec(&live)?)?)
                }}],"head":4})),
                (4, 200, json!({"results":[{"id":id,"ok":true,"seq":5}],"head":5})),
            ] {
                if base != 4 {
                    reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
                    reply(&listener, "GET /v2/reset", 200, json!({"storageGen":"gen"})).await?;
                }
                let body = reply(&listener, "POST /v2/changes", status, response).await?;
                let batch: w::WriteRequest = serde_json::from_slice(&body)?;
                assert_eq!(batch.storage_gen.as_deref(), Some("gen"));
                let [write] = batch.writes.try_into().unwrap();
                assert!(write.deleted && write.id == id && write.base == base);
                let e = w::Envelope { ct: write.ct, id: write.id, record_type: write.record_type, deleted: true, epoch: write.epoch, seq: 5 };
                let doc = unpack(&ring, &e)?;
                assert!(doc["rec"]["deleted"].is_string() && doc["rec"].as_object().unwrap().len() == 1);
                tombstone = Some(e);
            }
            // A restored generation needs its own confirmation. A tombstone in the
            // conflict response (as after a lost reply) is already that confirmation.
            let body = reply(&listener, "POST /v2/changes", 200,
                json!({"results":[{"id":id,"ok":false,"current":tombstone}],"head":5})).await?;
            let batch: w::WriteRequest = serde_json::from_slice(&body)?;
            assert!(batch.writes[0].deleted && batch.storage_gen.as_deref() == Some("restored"));
            for base in [0, 5] {
                reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "restored")?).await?;
                let result = if base == 0 { json!({"id":id,"ok":false,"current":tombstone}) }
                    else { json!({"id":id,"ok":true,"seq":6}) };
                let body = reply(&listener, "POST /v2/changes", 200, json!({"results":[result],"head":6})).await?;
                let [write] = serde_json::from_slice::<w::WriteRequest>(&body)?.writes.try_into().unwrap();
                assert!(!write.deleted && write.base == base);
                if base == 0 { reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "restored")?).await?; }
            }
            Ok::<_, anyhow::Error>(())
        };
        let run = async {
            for first in [true, false] {
                mac = Client::resume(mac.endpoint.clone(), mac.store.clone())?;
                mac.load_checkpoint(&vault, &path)?;
                if !first { assert!(mac.replica.pending.is_none() && mac.replica.sessions().next().is_none()); }
                let base = mac.disable_sessions(&vault, &path)?;
                let generation = mac.fetch_browser_types(&[], false).await?;
                let result = mac.withdraw_session(generation, base).await;
                if first { assert!(result.is_err()); } else { result?; }
            }
            mac.checkpoint(&vault, &path)?;
            mac = Client::resume(mac.endpoint.clone(), mac.store.clone())?;
            mac.load_checkpoint(&vault, &path)?;
            mac.withdraw_session("gen".into(), 0).await?; // already acknowledged: no POST
            mac.withdraw_session("restored".into(), 0).await?;
            mac.withdraw_session("restored".into(), 0).await?; // confirmed by conflict: no POST
            mac.replica.generation = Some("restored".into());
            mac.stage_if_changed(snapshot(1)?)?;
            assert!(mac.replica.withdrawn.is_none());
            mac.flush().await?;
            assert_eq!(mac.replica.rows[&id].doc["rec"]["updatedAt"], 1);
            assert!(mac.replica.rows[&id].doc["rec"].get("deleted").is_none());
            Ok(())
        };
        let result = tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, run) }).await;
        std::fs::remove_dir_all(dir)?;
        result??;
        Ok(())
    }

    #[tokio::test]
    async fn only_base_zero_account_quota_confirms_an_absent_session() -> Result<()> {
        use crate::http_test::{client, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut mac = client(&listener)?;
        ring(&mut mac)?;
        let server = async {
            for (base, error) in [(4, json!({"error":"quota"})), (0, json!({"error":"quota","reason":"storagePressure"})), (0, json!({"error":"quota"}))] {
                let body = reply(&listener, "POST /v2/changes", 507, error).await?;
                let [write] = serde_json::from_slice::<w::WriteRequest>(&body)?.writes.try_into().unwrap();
                assert!(write.deleted && write.base == base && write.record_type == "session");
            }
            Ok::<_, anyhow::Error>(())
        };
        let run = async {
            for base in [4, 0] {
                assert!(mac.withdraw_session("gen".into(), base).await.is_err());
                assert!(mac.replica.withdrawn.is_none());
            }
            mac.withdraw_session("gen".into(), 0).await?;
            mac.withdraw_session("gen".into(), 0).await // confirmed absence needs no more writes
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, run) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn stale_epoch_retries_with_new_ciphertext() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let first = ring(&mut client)?;
        let mut next = first.clone();
        next.version += 1;
        next.rotate()?;
        client.replica.generation = Some("gen".into());
        let device = client.device_id().to_owned();
        let id = w::session_record_id(&device);
        let session = session::build(&Default::default(), &Default::default(), &device, "test", 1,
            &format!("000000000000001-00000-{device}"))?;
        client.stage(session)?;
        let server = async {
            let mut previous = None;
            for (r, old) in [(&first, None), (&next, Some(&first))] {
                reply(&listener, "GET /v2/keys", 200, keys(r, old, "gen")?).await?;
                let (status, response) = if old.is_none() {
                    (409, json!({"error": w::error_code::STALE_EPOCH}))
                } else {
                    (200, json!({"results":[{"id":id,"ok":true,"seq":1}],"head":1}))
                };
                let body = reply(&listener, "POST /v2/changes", status, response).await?;
                let [write] = serde_json::from_slice::<w::WriteRequest>(&body)?.writes.try_into().unwrap();
                assert_eq!((write.id.as_str(), write.epoch), (id.as_str(), r.current));
                let doc: Value = serde_json::from_slice(&c::open_record(&r.key(r.current)?, &r.account,
                    "session", &id, r.current, &bytes(&write.ct)?)?)?;
                assert_eq!(doc["rec"]["device"], device);
                assert_ne!(previous.replace(write.ct.clone()), Some(write.ct));
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, client.flush()) }).await??;
        assert!(client.replica.pending.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn bad_envelope_advances_cursor_and_full_scan_retries() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let mut ring = ring(&mut client)?;
        let peer = uuid::Uuid::new_v4().to_string();
        ring.devices.push(crate::ring::Device::new(&peer, "peer", &[3;32])?);
        client.id.ring = Some(ring.sign(None)?);
        let envelope = |device: &str, seq| -> Result<w::Envelope> {
            let id = w::session_record_id(device);
            let session = session::build(&Default::default(), &Default::default(), device, "test", 1,
                &format!("000000000000001-00000-{device}"))?;
            let plain = serde_json::to_vec(&json!({"schema":2,"readMin":2,"writeMin":2,"rec":session}))?;
            let ct = b64(c::seal_record(&ring.key(1)?, &ring.account, "session", &id, 1, &plain)?);
            Ok(w::Envelope { ct, id, record_type: "session".into(), epoch: 1, seq, deleted: false })
        };
        let repaired = envelope(client.device_id(), 2)?;
        let id = repaired.id.clone();
        let broken = w::Envelope { ct: "broken".into(), ..repaired.clone() };
        let valid = envelope(&peer, 3)?;
        let page = |changes: Vec<w::Envelope>| w::ChangesResponse {
            changes, next: 3, more: false, floor: 0, storage_gen: "gen".into(), gen_reason: None, pending_reset: None, rejoin_requests: vec![], device_replacements: vec![],
        };
        let server = async {
            reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
            reply(&listener, "GET /v2/changes?after=0&limit=500&full=1", 200, page(vec![broken, valid.clone()])).await?;
            reply(&listener, "GET /v2/keys", 200, keys(&ring, None, "gen")?).await?;
            reply(&listener, "GET /v2/changes?after=3&limit=500&gen=gen", 410,
                json!({"error":"resync","storageGen":"gen"})).await?;
            reply(&listener, "GET /v2/changes?after=0&limit=500&full=1&gen=gen", 200, page(vec![repaired, valid])).await?;
            Ok::<(), anyhow::Error>(())
        };
        let fetch = async {
            client.fetch().await?;
            assert_eq!(client.replica.cursor(), 3);
            assert_eq!(client.replica.sessions().count(), 1);
            assert_eq!(client.replica.quarantined.get(&id), Some(&2));
            client.fetch().await?;
            assert!(client.replica.quarantined.is_empty());
            assert_eq!(client.replica.rows[&id].seq, 2);
            assert_eq!(client.replica.sessions().count(), 2);
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::try_join!(server, fetch) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn checkpoint_survives_device_id_change_and_reseal() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = crate::http_test::client(&listener)?;
        let mut legacy = serde_json::to_value(&client.id)?;
        legacy.as_object_mut().unwrap().remove("checkpoint");
        client.store.replace(&serde_json::to_vec(&legacy)?)?;
        let mut resumed = Client::resume(client.endpoint.clone(), client.store.clone())?;
        let vault = Vault::ephemeral();
        let path = std::env::temp_dir().join(format!("sync-checkpoint-{}", uuid::Uuid::new_v4()));
        let result = (|| {
            let legacy_label = format!("sync/v2/{}/{}", client.account_id(), client.device_id());
            let replica = Replica {cursor:42,..Default::default()};
            assert!(vault.write(&path, &legacy_label, &serde_json::to_vec(&replica)?)?);
            resumed.id.device = uuid::Uuid::new_v4().to_string();
            resumed.load_checkpoint(&vault, &path)?;
            assert_eq!(resumed.replica.cursor(), 42);
            resumed.checkpoint(&vault, &path)?;
            assert_eq!(vault.read(&path, &legacy_label), Loaded::Corrupt);
            resumed.save()?;
            let mut reopened = Client::resume(client.endpoint.clone(), client.store.clone())?;
            reopened.load_checkpoint(&vault, &path)?;
            assert_eq!(reopened.replica.cursor(), 42);
            Ok(())
        })();
        if path.exists() { std::fs::remove_file(path)?; }
        result
    }

    #[test]
    fn history_rows_have_a_sealed_file_of_their_own_that_is_written_only_when_they_change() -> Result<()> {
        let mut client = Client::detached()?;
        let vault = Vault::ephemeral();
        let dir = std::env::temp_dir().join(format!("sync-sidecar-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let (path, side) = (dir.join("replica"), history_path(&dir.join("replica")));
        let doc = |n: i64| json!({"schema":2,"readMin":2,"writeMin":2,"rec":{"n":n}});
        client.inject_row("hi.aaa", doc(1));
        client.inject_row("hc.bbb", doc(2));
        client.replica.data_pending.insert("hi.ccc".into(), doc(3));
        client.replica.data_pending.insert("hc.ddd".into(), doc(4));
        client.replica.generation = Some("gen".into());
        client.replica.cursor = 7;
        client.checkpoint(&vault, &path)?;
        assert!(side.exists() && path.exists());
        // Both come back, and the checkpoint's own bytes have no history row: a reader of the two files tells them apart.
        let mut loaded = Client::detached()?;
        loaded.id = client.id.clone();
        loaded.load_checkpoint(&vault, &path)?;
        let ids = |c: &Client| (c.replica.rows.keys().cloned().collect::<Vec<_>>(), c.replica.data_pending.keys().cloned().collect::<Vec<_>>());
        assert_eq!(ids(&loaded), (vec!["hc.bbb".into(), "hi.aaa".into()], vec!["hc.ddd".into(), "hi.ccc".into()]));
        assert_eq!((loaded.replica.cursor, loaded.replica.generation.as_deref()), (7, Some("gen")));
        // Unchanged history is not written again (the file is gone and stays gone); a changed one is.
        std::fs::remove_file(&side)?;
        client.checkpoint(&vault, &path)?;
        assert!(!side.exists(), "an unchanged history is not written with every checkpoint");
        client.replica.rows.get_mut("hi.aaa").unwrap().doc = doc(9);
        client.checkpoint(&vault, &path)?;
        assert!(side.exists());
        // A change of the rest does not rewrite the history rows either.
        std::fs::remove_file(&side)?;
        client.replica.cursor = 8;
        client.checkpoint(&vault, &path)?;
        assert!(!side.exists());
        // A checkpoint whose history file is gone cannot be trusted for the cursor: it reads everything again.
        let mut lost = Client::detached()?;
        lost.id = client.id.clone();
        lost.load_checkpoint(&vault, &path)?;
        assert!(lost.replica.generation.is_none() && !lost.replica.rows.contains_key("hi.aaa") && lost.replica.rows.contains_key("hc.bbb"));
        // A history file that is not the one the checkpoint was written with (a restore brought back an older one) has rows the cursor may be past:
        // the next fetch reads everything again, and nothing the file holds is thrown away.
        client.replica.generation = Some("gen".into());
        client.checkpoint(&vault, &path)?;
        let mut older = client.replica.clone();
        older.rows.remove("hi.aaa");
        let stale = serde_json::to_vec(&HistorySide { rows: Subset(&older.rows, true), data_pending: Subset(&older.data_pending, true) })?;
        assert!(vault.write(&side, &client.history_label(), &stale)?);
        let mut restored = Client::detached()?;
        restored.id = client.id.clone();
        restored.load_checkpoint(&vault, &path)?;
        assert!(restored.replica.generation.is_none(), "the cursor is not trusted for a history file that does not match");
        assert!(restored.replica.rows.contains_key("hc.bbb") && restored.replica.data_pending.contains_key("hi.ccc"), "and what the file has is kept");
        // A history file that matches keeps the cursor.
        client.replica.rows.get_mut("hi.aaa").unwrap().doc = doc(10);
        client.checkpoint(&vault, &path)?;
        let mut intact = Client::detached()?;
        intact.id = client.id.clone();
        intact.load_checkpoint(&vault, &path)?;
        assert_eq!(intact.replica.generation.as_deref(), Some("gen"));
        // A checkpoint of an older client (the history rows inside) still loads, and the first checkpoint after it moves them out.
        let mut old = Replica { cursor: 3, ..Default::default() };
        old.rows.insert("hi.old".into(), Row { seq: 1, doc: doc(5) });
        let legacy = dir.join("legacy");
        assert!(vault.write(&legacy, &client.label(), &serde_json::to_vec(&old)?)?);
        let mut moved = Client::detached()?;
        moved.id = client.id.clone();
        moved.load_checkpoint(&vault, &legacy)?;
        assert!(moved.replica.rows.contains_key("hi.old") && moved.replica.cursor == 3);
        moved.checkpoint(&vault, &legacy)?;
        assert!(history_path(&legacy).exists());
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn missing_wrap_after_restore_keeps_verified_keys_and_cursor() -> Result<()> {
        use crate::http_test::{client, keys, reply, ring};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = client(&listener)?;
        let ring = ring(&mut client)?;
        client.replica.cursor = 42;
        client.replica.generation = Some("old".into());
        let state = w::KeysResponse { wrap: None, gen_reason: Some("restore".into()), ..keys(&ring, None, "new")? };
        let (sent, failed) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(reply(&listener, "GET /v2/keys", 200, state), client.fetch())
        }).await?;
        sent?;
        assert_eq!(failed.unwrap_err().downcast_ref::<RejoinRequired>(), Some(&RejoinRequired::RestoredStorage));
        assert_eq!(client.ring()?.key(1)?, ring.key(1)?);
        assert_eq!(client.replica.cursor(), 42);
        assert_eq!(client.replica.generation.as_deref(), Some("old"));
        Ok(())
    }

    #[tokio::test]
    async fn unchanged_session_refreshes_after_one_day() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut client = crate::http_test::client(&listener)?;
        let device = client.device_id().to_owned();
        let snapshot = |at| session::build(&Default::default(), &Default::default(), &device,
            "test", at, &format!("{at:015}-00000-{device}"));
        let day = 86_400_000;
        client.stage_if_changed(snapshot(1)?)?;
        client.stage_if_changed(snapshot(day)?)?;
        assert_eq!(client.replica.pending.as_ref().unwrap()["rec"]["updatedAt"], 1);
        client.stage_if_changed(snapshot(day + 1)?)?;
        assert_eq!(client.replica.pending.as_ref().unwrap()["rec"]["updatedAt"], day + 1);
        Ok(())
    }

    #[test]
    fn ciphertext_cannot_move_to_another_session_or_account() -> Result<()> {
        let device = ring::Device::new(&uuid::Uuid::new_v4().to_string(), "test", &[1;32])?;
        let mut ring = ring::Ring::first("first", &[2;16], device)?;
        let ct = c::seal_record(&ring.key(1)?, "first", "session", "se.a", 1, b"{}")?;
        let mut envelope = w::Envelope { ct: b64(ct), id: "se.a".into(), record_type: "session".into(), epoch: 1, seq: 1, deleted: false };
        assert_eq!(unpack(&ring, &envelope)?, json!({}));
        envelope.id = "se.b".into();
        assert!(unpack(&ring, &envelope).is_err());
        envelope.id = "se.a".into();
        ring.account = "second".into();
        assert!(unpack(&ring, &envelope).is_err());
        Ok(())
    }
}
