//! Input must be the default-profile *session snapshot*, not capture_tabs (which
//! intentionally includes workspace tabs). Privacy filtering and frozen URL
//! resolution happen before SavedTab drops context/target identifiers.
use anyhow::{Result, ensure};
use serde::{Serialize, Deserialize};
use std::collections::BTreeMap;
use tabripple_core::{frozen_mark,session::SavedSession};
use url::Url;

const MAX_WINDOWS:usize=20;const MAX_TABS:usize=500;const MAX_GROUPS:usize=50;
#[derive(Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct Session { pub device:String,pub name:String,pub kind:String,pub platform:String,pub updated_at:i64,pub windows:Vec<Window>,pub t:String }
#[derive(Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct Window {pub focused_at:i64,pub active:usize,pub groups:Vec<Group>,pub tabs:Vec<Tab>}
#[derive(Clone,Serialize,Deserialize)]
pub struct Group {pub id:String,pub title:String,pub color:String,pub collapsed:bool}
#[derive(Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct Tab {pub url:String,pub title:String,pub last_active_at:i64,pub pinned:bool,#[serde(skip_serializing_if="Option::is_none")]pub group:Option<String>}

/// Unix times, keyed by position in the unfiltered snapshot. SavedTab itself
/// contains no activation time. Zero means unknown; never substitute sync time.
#[derive(Default)]
pub struct Activity {pub focused:BTreeMap<usize,i64>,pub last_active:BTreeMap<(usize,usize),i64>}
pub(crate) fn clean_text(input: &str, max: usize) -> String {
    let clean: String = input.chars()
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c }).collect();
    clean.trim().chars().take(max).collect()
}
fn text(s: &str) -> String { clean_text(s, 256) }
pub(crate) fn web(s:&str)->bool {s.len()<=4096 && s.trim()==s && !s.chars().any(char::is_control) && Url::parse(s).is_ok_and(|u| matches!(u.scheme(),"http"|"https") && u.has_host())}
pub(crate) fn clock(t:&str,device:&str,now:i64)->bool {
    let mut fields=t.splitn(3,'-');let (Some(ms),Some(n),Some(node))=(fields.next(),fields.next(),fields.next()) else{return false};
    ms.len()==15 && n.len()==5 && ms.bytes().chain(n.bytes()).all(|b|b.is_ascii_digit()) && node==device && !node.is_empty() && node.len()<=64 && ms.parse::<i64>().is_ok_and(|m|m<=now.saturating_add(86_400_000))
}
pub fn build(snapshot:&SavedSession,activity:&Activity,device:&str,name:&str,updated_at:i64,t:&str)->Result<Session>{
    ensure!(clock(t,device,updated_at),"invalid session clock");
    let mut out=Session{device:device.into(),name:clean_text(name,64),kind:"desktop".into(),platform:"macos".into(),updated_at,windows:vec![],t:t.into()};
    let (mut tabs_left,mut groups_left)=(MAX_TABS,MAX_GROUPS);
    for (wi,w) in snapshot.windows.iter().enumerate(){
        if out.windows.len()==MAX_WINDOWS || tabs_left==0{break}
        let mut win=Window{focused_at:activity.focused.get(&wi).copied().unwrap_or(0),active:0,groups:vec![],tabs:vec![]};
        for (ti,tab) in w.tabs.iter().enumerate().filter(|(_,t)|web(&t.url)).take(tabs_left){
            let group=tab.group.and_then(|i|{
                let g=w.groups.get(i)?;let id=format!("g{wi}-{i}");
                if !win.groups.iter().any(|g|g.id==id){if groups_left==0{return None} groups_left-=1;
                    win.groups.push(Group{id:id.clone(),title:text(&g.title),color:g.color.clone(),collapsed:g.collapsed});}
                Some(id)
            });
            if tab.active{win.active=win.tabs.len()}
            win.tabs.push(Tab{url:tab.url.clone(),title:text(frozen_mark::strip(&tab.title)),pinned:tab.pinned,group,last_active_at:activity.last_active.get(&(wi,ti)).copied().unwrap_or(0)});
        }
        tabs_left-=win.tabs.len();if !win.tabs.is_empty(){out.windows.push(win)}
    }
    fit_envelope(&mut out)?;
    Ok(out)
}

// Even 500 individually valid URLs can exceed a 256 KiB encrypted session.
// Account for JSON escaping and padding, and keep each surviving active index valid.
fn fit_envelope(session: &mut Session) -> Result<()> {
    use tabripple_sync_proto::{crypto, wire};
    let limit = (wire::max_envelope_bytes("session") - crypto::NONCE_LEN - crypto::TAG_LEN)
        / crypto::pad_block("session") * crypto::pad_block("session");
    let doc = serde_json::json!({"schema":2,"readMin":2,"writeMin":2,"rec":session});
    let mut excess = serde_json::to_vec(&doc)?.len().saturating_sub(limit);
    while excess > 0 {
        let Some(window) = session.windows.last_mut() else { anyhow::bail!("session metadata exceeds budget") };
        let tab = window.tabs.pop().expect("empty windows are excluded");
        excess = excess.saturating_sub(serde_json::to_vec(&tab)?.len());
        window.active = window.active.min(window.tabs.len().saturating_sub(1));
        if window.tabs.is_empty() { session.windows.pop(); }
        else if let Some(id) = tab.group && !window.tabs.iter().any(|t|t.group.as_ref()==Some(&id)) {
            window.groups.retain(|g|g.id!=id);
        }
    }
    Ok(())
}

#[cfg(test)] mod tests {
    use super::*;use tabripple_core::session::{SavedWindow,SavedTab,SavedGroup};
    #[test] fn snapshot_only_sends_web_fields(){
        let w=SavedWindow{tabs:vec![SavedTab{url:"tabripple://settings".into(),..Default::default()},SavedTab{url:"https://example.org/".into(),copy:Some("private-copy-id".into()),title:"⏸ Example".into(),active:true,group:Some(0),..Default::default()}],groups:vec![SavedGroup{title:"Group".into(),..Default::default()}],..Default::default()};
        let s=build(&SavedSession{windows:vec![w]},&Activity::default(),"d","Mac",100,"000000000000100-00000-d").unwrap();
        let w=&s.windows[0];assert_eq!(w.active,0);assert_eq!(w.tabs.len(),1);assert_eq!(w.tabs[0].title,"Example");assert_eq!(w.tabs[0].group.as_ref(),Some(&w.groups[0].id));assert_eq!(w.tabs[0].url,"https://example.org/");
    }
    #[test] fn caps_across_windows_and_omits_nonweb(){
        let tab=SavedTab{url:"https://example.org/".into(),title:"a".repeat(300),..Default::default()};
        let w=SavedWindow{tabs:vec![tab;31],..Default::default()};let s=build(&SavedSession{windows:vec![w;30]},&Activity::default(),"d","Mac",100,"000000000000100-00000-d").unwrap();
        assert_eq!(s.windows.iter().map(|w|w.tabs.len()).sum::<usize>(),500);assert_eq!(s.windows[0].tabs[0].title.chars().count(),256);
        assert!(!web("file:///tmp/a"));assert!(!web("javascript:alert(1)"));assert!(!web("https://"));
    }
}
