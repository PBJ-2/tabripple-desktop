//! 에이전트 작업공간의 저장과 복원. 작업공간 탭은 사용자 세션 파일에 넣지 않는다(다음 실행에 주인 없는 사용자 창으로 되살아나면 안 된다).
//! 그래서 에이전트가 따로 `<데이터 폴더>/tabripple/workspaces.json`(금고로 암호화)에 작업공간 이름, 격리 여부, 탭들(주소·제목·뒤로/앞으로 가기 기록·복사본)을 1초마다 저장하고,
//! 앱이 켜질 때 같은 이름의 작업공간으로 되살린다: 에이전트가 주인인 탭이고, 평소 작업공간처럼 뒤에서 여는 새 창(`create_window_tab(이름, …)`)에 든다.
//! 탭은 복사본이나 자리표시 화면으로 열어 두고 에이전트가 쓸 때 진짜 페이지가 된다.
//! 격리된 작업공간의 쿠키는 CDP로 만든 문맥이 앱과 함께 사라지므로 이어지지 않는다(허용한 로그인 사이트는 문맥을 만들 때 다시 복사한다). 격리하지 않는 작업공간은 사용자 프로필을 쓰므로 로그인이 그대로다.
//! 종료 중(`Controller::is_shutting_down`)에는 주기 저장을 하지 않는다: 닫히는 에이전트 탭 때문에 작업공간이 비어 보여도 마지막 저장이 남는다.
//! 마지막 저장(`save_workspaces_now`)은 종료가 시작돼도 쓴다. 종료가 취소되면 주기 저장이 이어진다.
//!
//! 파일을 지키는 규칙 두 가지:
//! - **파일을 읽기 전에는 쓰지 않는다**(`Store::loaded`). 키체인 키를 못 받아 파일을 열지 못한 실행이 키를 늦게 받으면, 먼저 파일을 읽어 지금 열린 작업공간과 합친 뒤에야 저장한다(`workspaces_unlocked`).
//! - **되살리지 못한 것은 파일에서 지우지 않는다**(`Store::carried`). 열지 못한 탭(한도 밖, 열기 실패, 종료 중에 읽은 것)은 그대로 다음 저장에 실려 간다.
//!   한도(`MAX_WORKSPACES`·`MAX_TABS`)는 한 번에 여는 수를 막을 뿐 파일의 내용을 자르지 않는다.
use crate::agent::{Agent, validate_name};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tabripple_core::session::{SavedTab, restore_key};
use tabripple_core::vault::{Loaded, Vault};

pub const FILE: &str = tabripple_core::session::WORKSPACES_FILE;
/// 파일의 암호 이름(`vault`의 AAD).
const LABEL: &str = "workspaces";
/// 한 번에 열어 되살리는 작업공간·탭 수의 상한(깨진 파일이나 폭주를 막는다). 넘는 것은 열지 않고 파일에 그대로 남긴다.
const MAX_WORKSPACES: usize = 64;
const MAX_TABS: usize = 300;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub name: String,
    /// 격리된 브라우저 문맥을 쓰던 작업공간.
    #[serde(default)]
    pub isolated: bool,
    /// 사용자의 크롬 프로필(`profiles`)을 쓰던 작업공간이면 그 폴더 이름(`Profile 1`: 사용자가 프로필 이름을 바꿔도 이어진다):
    /// 되살릴 때 같은 프로필에 연다(로그인이 그대로 이어진다). 그 프로필이 없어졌으면 되살리지 않는다(만들지 않는다).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub tabs: Vec<SavedTab>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspaces {
    pub workspaces: Vec<SavedWorkspace>,
}

#[derive(Clone, Default)]
struct TrackedWorkspace {
    ws: SavedWorkspace,
    /// `ws.tabs[i]`가 열린 탭(또는 종료가 닫은 탭)에서 왔다면 그 탭 ID.
    ids: Vec<Option<String>>,
}

#[derive(Default)]
struct Writer {
    last: String,
    /// 전체 삭제 요청 뒤 첫 저장 전까지는 디스크에 남은 파일을 이전 작업의 원본으로 쓰지 않는다.
    discard_prior: bool,
    /// 파일을 읽은 뒤 복원 중인 작업공간과 아직 시작하지 않은 작업공간의 원본. 종료 저장만 이 목록을 이용한다.
    pending: Option<std::collections::VecDeque<SavedWorkspace>>,
    /// `write_snapshot`이 아직 복원 전인 `pending`과 이미 짝지은 열린 탭 ID와 그 원본 탭.
    /// 같은 열린 탭이 이어진 종료 저장에서 같은 주소의 다른 원본 탭까지 삼키지 않게 하고, `keep=true`도 마지막 저장과 복원 재개까지 유지한다.
    reconciled: std::collections::HashMap<String, SavedTab>,
    /// 키 대기나 쓰기 실패로 남은 종료 저장본. 탭을 닫은 뒤에도 같은 목록으로 재시도한다.
    deferred_final: Option<Vec<TrackedWorkspace>>,
    /// 저장본을 읽기 전에 끝낸 작업. 보지 못한 이전 탭은 지우지 않되 이번 실행에서 자동으로 열지 않는다.
    closed_before_read: std::collections::HashSet<(String, Option<String>)>,
    /// 읽기 전에 끝낸 작업과 동명인 이전 작업. 현재 작업의 미복원 탭이 아니며 이름은 디스크와 일치시킨다.
    unseen: Vec<SavedWorkspace>,
}

impl Writer {
    /// 이전 작업은 주소가 같아도 새 작업과 합치지 않는다. 이름이 겹칠 때만 복원 가능한 별도 이름을 쓴다.
    fn append_unseen(&self, snap: &mut SavedWorkspaces) {
        if self.unseen.is_empty() {
            return;
        }
        let mut used: std::collections::HashSet<_> = snap.workspaces.iter().map(|w| w.name.clone()).collect();
        for mut old in self.unseen.iter().cloned() {
            if !used.insert(old.name.clone()) {
                for n in 1usize.. {
                    let suffix = format!("-previous-{n}");
                    // validate_name으로 확인한 ASCII 이름이며 전체 길이는 40자 이하다.
                    let candidate = format!("{}{suffix}", &old.name[..old.name.len().min(40 - suffix.len())]);
                    if !self.unseen.iter().any(|w| w.name == candidate) && used.insert(candidate.clone()) {
                        old.name = candidate;
                        break;
                    }
                }
            }
            snap.workspaces.push(old);
        }
    }
}

/// 저장·복원 상태.
pub struct Store {
    /// 초기 복원이 끝나 주기 저장이 가능하다. 파일을 읽기 전에는 종료 저장도 허용하지 않는다.
    loaded: AtomicBool,
    /// 탭 수집부터 쓰기까지, 그리고 복원한 작업공간을 pending에서 carried로 넘길 때 잠근다.
    writer: Mutex<Writer>,
    /// 복원 도중에는 남은 탭이 없어도 처리한 작업공간을 기록한다. 복원이 끝나면 다음 저장에 남길 탭만 보관한다.
    carried: Mutex<Vec<SavedWorkspace>>,
    /// 복원은 한 번에 하나(시작할 때의 복원과 키를 늦게 받은 뒤의 복원이 겹치지 않는다).
    restoring: tokio::sync::Mutex<()>,
    /// 한 번에 여는 작업공간·탭 수의 상한(시험이 줄인다).
    max_workspaces: AtomicUsize,
    max_tabs: AtomicUsize,
    /// 이번 끝내기 시도의 마지막 저장이 적은 작업공간(탭 id와 항목, `save_workspaces_for_quit`). 끝내기는 작업공간을 두 번 저장한다: 시작할 때, 그리고
    /// 이탈 확인을 모두 받은 뒤 에이전트 탭을 닫기 직전. 그 사이에 끝내기가 닫은 탭(사용자가 조종권을 쥔 작업공간의 탭에서 "나가기")은 두 번째 저장에도 남긴다.
    /// 끝내기 시도마다 첫 저장이 새로 적는다(앞 시도가 취소됐으면 그동안 닫힌 탭은 사용자가 닫은 것이다).
    quit_base: Mutex<Option<Vec<QuitWorkspace>>>,
    /// 이번 끝내기 시도가 시작된 뒤 사용자나 에이전트가 일부러 끝낸 작업공간 이름(`workspace_close`). 끝내기의 마지막 저장은 이 작업공간에 탭을 되넣지 않는다:
    /// 끝내기가 그 작업공간의 탭 하나를 닫은 뒤 작업공간째 끝냈으면 첫 저장의 모습으로 되살아나면 안 된다. 끝내기 시도의 첫 저장이 비운다.
    closed_during_quit: Mutex<std::collections::HashSet<String>>,
}

impl Default for Store {
    fn default() -> Store {
        Store {
            loaded: AtomicBool::new(false),
            writer: Mutex::new(Writer::default()),
            carried: Mutex::new(Vec::new()),
            restoring: tokio::sync::Mutex::new(()),
            max_workspaces: AtomicUsize::new(MAX_WORKSPACES),
            max_tabs: AtomicUsize::new(MAX_TABS),
            quit_base: Mutex::new(None),
            closed_during_quit: Mutex::new(Default::default()),
        }
    }
}

/// 끝내기의 마지막 저장이 적는 작업공간 하나: 탭마다 대상 id를 함께 쥐어, 다음 저장 때 어느 탭이 닫혔는지 안다.
#[derive(Debug, Clone, PartialEq)]
struct QuitWorkspace {
    name: String,
    isolated: bool,
    profile: Option<String>,
    tabs: Vec<(String, SavedTab)>,
}

impl QuitWorkspace {
    fn tracked(self) -> TrackedWorkspace {
        let (raw_ids, tabs): (Vec<String>, Vec<SavedTab>) = self.tabs.into_iter().unzip();
        let ids = raw_ids.into_iter().map(Some).collect();
        TrackedWorkspace { ws: SavedWorkspace { name: self.name, isolated: self.isolated, profile: self.profile, tabs }, ids }
    }
}

/// 끝내기가 닫은 탭을 남긴다: `base`(이번 끝내기의 앞선 마지막 저장)에 있던 탭 가운데 끝내기가 닫은 탭(`quit_closed`가 참: 이탈 확인 창이 뜰 탭으로 닫아 본 탭이
/// 이제 어디에도 열려 있지 않다)을 그 작업공간의 제자리(앞에 있던 탭 바로 뒤)에 되넣는다. 그 탭이 작업공간의 마지막 탭이었으면 작업공간째 되넣는다.
/// 그 사이 사용자나 에이전트가 닫은 탭·작업공간은 되넣지 않는다(일부러 닫은 것이다): 일부러 끝낸 작업공간(`ended`가 참인 이름)에는 끝내기가 닫은 탭도 되넣지 않는다.
/// 아직 열려 있는 탭도 되넣지 않는다(다른 작업공간으로 옮겨 갔다).
fn keep_closed_on_quit(base: &[QuitWorkspace], mut now: Vec<QuitWorkspace>, quit_closed: impl Fn(&str) -> bool, ended: impl Fn(&str) -> bool) -> Vec<QuitWorkspace> {
    for b in base.iter().filter(|b| !ended(&b.name)) {
        let closed: Vec<usize> = (0..b.tabs.len()).filter(|i| quit_closed(&b.tabs[*i].0)).collect();
        if closed.is_empty() {
            continue;
        }
        let at = match now.iter().position(|w| w.name == b.name && w.profile == b.profile) {
            Some(at) => at,
            None => {
                now.push(QuitWorkspace { name: b.name.clone(), isolated: b.isolated, profile: b.profile.clone(), tabs: Vec::new() });
                now.len() - 1
            }
        };
        let w = &mut now[at];
        for i in closed {
            let (id, tab) = &b.tabs[i];
            if w.tabs.iter().any(|(x, _)| x == id) {
                continue;
            }
            // 앞에 있던 탭 가운데 지금도 이 작업공간에 있는 가장 가까운 탭 바로 뒤
            let pos = (0..i).rev().find_map(|j| w.tabs.iter().position(|(x, _)| *x == b.tabs[j].0)).map_or(0, |p| p + 1);
            w.tabs.insert(pos, (id.clone(), tab.clone()));
        }
    }
    now
}

/// 저장 파일을 열 수 없어(키가 아직 없다, 읽기 오류) 되살릴 작업공간이 무엇을 쓰는지 모른다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedUnreadable;

/// 파일을 읽은 결과.
#[derive(Debug, PartialEq)]
pub enum Read {
    /// 파일이 없다.
    Missing,
    Opened(SavedWorkspaces),
    /// 열지 못했다(키가 없다, 읽기 오류): 파일은 그대로 두고 아직 읽은 것으로 치지 않는다.
    Locked,
    /// 열렸지만 쓸 수 없는 내용이거나 이 키로 열리지 않는 파일. 원본을 별도로 보관하기 전에는 덮어쓰지 않는다.
    Broken,
}

fn decode(loaded: &Loaded) -> Read {
    match loaded {
        Loaded::Missing => Read::Missing,
        Loaded::Opened(b) => serde_json::from_slice(b).map(Read::Opened).unwrap_or(Read::Broken),
        Loaded::Locked => Read::Locked,
        Loaded::Corrupt | Loaded::Legacy(_) => Read::Broken,
    }
}

// 복원 전 프로필 조회와 실제 복원 모두 삭제 요청이 남은 원본을 제외한다.
fn read_snapshot(vault: &Vault, path: &Path) -> Loaded {
    if tabripple_core::wipe::was_wiped(path) {
        return Loaded::Missing;
    }
    vault.read(path, LABEL)
}

pub fn read(vault: &Vault, path: &Path) -> Read {
    decode(&read_snapshot(vault, path))
}

/// 프로필 조회나 개별 종료가 아니라 초기 복원에서만 원본을 옮긴다. 전체 삭제 시 함께 지워지는 폴더를 쓴다.
fn read_for_restore(vault: &Vault, path: &Path) -> Read {
    let loaded = read_snapshot(vault, path);
    let result = decode(&loaded);
    if result != Read::Broken {
        return result;
    }
    let replacement = if let Loaded::Legacy(bytes) = loaded {
        // 헤더가 없는 파일은 평문일 수 있으므로 그대로 보관하지 않는다.
        let Some(sealed) = vault.seal(LABEL, &bytes) else { return Read::Locked };
        Some(sealed)
    } else {
        None
    };
    if tabripple_core::archive::quarantine(path, LABEL, "unreadable workspace file", replacement.as_deref()).is_some() {
        Read::Missing
    } else {
        Read::Broken
    }
}

/// 파일을 읽는다. 없거나 열리지 않으면 None(열리지 않는 파일은 지우지 않는다).
pub fn load(vault: &Vault, path: &Path) -> Option<SavedWorkspaces> {
    match read(vault, path) {
        Read::Opened(s) => Some(s),
        _ => None,
    }
}

#[cfg(test)]
fn subtract_open(saved: &[SavedTab], open_keys: &[String]) -> Vec<SavedTab> {
    split_open(saved, open_keys).0
}

/// 일반 페이지는 주소로, 양식 제출 결과는 주소와 사본 ID로 구분한다. 같은 키는 앞에서부터 하나씩 연결해
/// 재우지 않기 표시를 해당 탭에만 이어 준다. 반환값은 (남은 탭, (열린 탭의 위치, 일치한 저장 탭))이다.
fn split_open(saved: &[SavedTab], open_keys: &[String]) -> (Vec<SavedTab>, Vec<(usize, SavedTab)>) {
    let mut positions = std::collections::HashMap::<&str, Vec<usize>>::new();
    for (i, key) in open_keys.iter().enumerate().rev() {
        positions.entry(key).or_default().push(i);
    }
    let (mut left, mut matched) = (Vec::new(), Vec::new());
    for t in saved {
        match positions.get_mut(restore_key(t).as_str()).and_then(Vec::pop) {
            Some(i) => matched.push((i, t.clone())),
            None => left.push(t.clone()),
        }
    }
    (left, matched)
}

/// 지금 열린 작업공간(`out`)에 되살리지 못해 남겨 둔 탭(`carried`)을 같은 이름의 작업공간 끝에 덧붙인다(열린 작업공간이 없으면 그 작업공간째 싣는다).
#[cfg(test)]
fn merge_carried(out: &mut SavedWorkspaces, carried: &[SavedWorkspace]) {
    for c in carried.iter().filter(|c| !c.tabs.is_empty()) {
        // 같은 이름이어도 프로필이 다르면 섞지 않는다(다른 프로필의 탭이 그 프로필로 되살아나지 않게)
        match out.workspaces.iter_mut().find(|w| w.name == c.name && w.profile == c.profile) {
            Some(w) => w.tabs.extend(c.tabs.iter().cloned()),
            None => out.workspaces.push(c.clone()),
        }
    }
}

fn merge_carried_tracked(out: &mut Vec<TrackedWorkspace>, carried: &[SavedWorkspace]) {
    for c in carried.iter().filter(|c| !c.tabs.is_empty()) {
        match out.iter_mut().find(|w| w.ws.name == c.name && w.ws.profile == c.profile) {
            Some(w) => {
                w.ws.tabs.extend(c.tabs.iter().cloned());
                w.ids.extend(std::iter::repeat_n(None, c.tabs.len()));
            }
            None => out.push(TrackedWorkspace { ws: c.clone(), ids: vec![None; c.tabs.len()] }),
        }
    }
}

impl Agent {
    fn ws_path(&self) -> std::path::PathBuf {
        self.dir.join(FILE)
    }

    /// 열린 작업공간들의 (이름, 격리 여부, 프로필).
    fn workspace_names(&self) -> Vec<(String, bool, Option<String>)> {
        let st = self.state.lock().unwrap();
        st.workspaces.keys().filter(|n| !n.starts_with(crate::agent::SCRIPT_PREFIX))
            .map(|n| (n.clone(), st.contexts.contains_key(n) || st.bindings.contains_key(n), st.bindings.get(n).cloned())).collect()
    }

    /// 사용자나 에이전트가 작업공간을 일부러 끝냈다(`workspace_close`): 끝내기의 마지막 저장이 그 작업공간에 탭을 되넣지 않게 적는다.
    pub(crate) fn note_workspace_closed(&self, name: &str, profile: Option<&str>) -> std::io::Result<()> {
        if name.starts_with(crate::agent::SCRIPT_PREFIX) {
            return Ok(());
        }
        let mut writer = self.ws_store.writer.lock().unwrap();
        self.ws_store.closed_during_quit.lock().unwrap().insert(name.to_string());
        self.forget_carried_workspace(name, profile);
        if let Some(deferred) = &mut writer.deferred_final {
            deferred.retain(|w| w.ws.name != name || w.ws.profile.as_deref() != profile);
        }
        if writer.discard_prior {
            return Ok(());
        }
        if let Some(pending) = &mut writer.pending {
            pending.retain(|w| w.name != name || w.profile.as_deref() != profile);
        } else if !self.ws_store.loaded.load(Ordering::SeqCst) {
            writer.closed_before_read.insert((name.to_owned(), profile.map(str::to_owned)));
            return Ok(());
        }
        // 첫 저장 전이라면 파일의 동명 항목은 새 작업이 아니라 아직 열어 보지 못한 이전 작업이다.
        if writer.unseen.iter().any(|w| w.name == name && w.profile.as_deref() == profile) {
            return Ok(());
        }
        // 다음 주기 저장 전에 앱이 중단돼도 종료한 작업공간이 돌아오면 안 된다. 다른 작업공간은
        // 앱 종료 중에 이미 탭이 닫혔을 수 있으므로 현재 탭 목록이 아니라 마지막 저장본을 보존한다.
        let path = self.ws_path();
        let vault = self.ctl.vault();
        let mut saved = match read(&vault, &path) {
            Read::Missing => return Ok(()),
            Read::Opened(saved) => saved,
            Read::Locked | Read::Broken => return Err(std::io::Error::other("workspace snapshot unavailable")),
        };
        let count = saved.workspaces.len();
        saved.workspaces.retain(|w| w.name != name || w.profile.as_deref() != profile);
        if saved.workspaces.len() != count {
            let json = serde_json::to_string(&saved).map_err(std::io::Error::other)?;
            if !vault.write(&path, LABEL, json.as_bytes())? {
                return Err(std::io::Error::other("workspace writes suspended"));
            }
            writer.last = json;
        }
        Ok(())
    }

    /// 지금 열린 작업공간들을 저장 모양으로. 탭이 하나도 없는 작업공간은 뺀다. 되살리지 못한 탭은 같은 작업공간 끝에 실려 파일에서 지워지지 않는다.
    pub fn workspace_snapshot(&self) -> SavedWorkspaces {
        let writer = self.ws_store.writer.lock().unwrap();
        let mut snap = SavedWorkspaces { workspaces: self.open_and_carried_tracked().into_iter().map(|t| t.ws).collect() };
        writer.append_unseen(&mut snap);
        snap
    }

    fn open_and_carried_tracked(&self) -> Vec<TrackedWorkspace> {
        let names = self.workspace_names();
        let mut out = Vec::new();
        for (name, isolated, profile) in names {
            let mut tabs = Vec::new();
            let mut ids = Vec::new();
            for id in self.workspace_tabs(&name) {
                if let Some(tab) = self.ctl.capture_tabs(std::slice::from_ref(&id)).pop() {
                    tabs.push(tab);
                    ids.push(Some(id));
                }
            }
            if !tabs.is_empty() {
                out.push(TrackedWorkspace { ws: SavedWorkspace { name, isolated, profile, tabs }, ids });
            }
        }
        merge_carried_tracked(&mut out, &self.ws_store.carried.lock().unwrap());
        out
    }

    /// 바뀐 것이 있으면 저장한다. 파일을 읽기 전, 종료 중, 키가 없는 실행이면 건너뛴다. 쓴 파일이 있으면 true.
    pub fn save_workspaces(&self) -> bool {
        self.write_workspaces(false)
    }

    /// 종료 직전에 한 번 저장한다(종료가 시작된 뒤에도 쓴다. 에이전트 탭이 닫히기 전에 불러야 한다). 파일을 읽기 전이면 쓰지 않는다.
    pub fn save_workspaces_now(&self) -> bool {
        self.write_workspaces(true)
    }

    /// 앱 끝내기의 마지막 저장(`save_workspaces_now`와 같다). 쓰다가 실패했으면 Err: 끝내기가 실행 표지를 남겨 다음 실행이 비정상 종료로 안다.
    /// 쓸 것이 없거나(바뀐 것 없음, 파일을 읽기 전) 키가 없는 실행이라 쓰지 않은 것은 실패가 아니다(Ok).
    /// `first`는 이번 끝내기 시도의 첫 저장이다. 뒤의 저장은 앞선 저장 뒤에 끝내기가 닫은 탭(`quit_closed`: 이탈 확인 창이 뜰 탭으로 닫아 본 탭의 대상 id)을
    /// 남긴다(`keep_closed_on_quit`): 끝내기는 이탈 확인 창에서 "나가기"를 누른 탭을 닫는데, 그 탭이 사용자가 조종권을 쥔 작업공간의 탭이면 예전에는 뒤의 저장이
    /// 그 탭을(마지막 탭이었으면 작업공간째) 다음 실행에서 지웠다. 그 사이 사용자나 에이전트가 닫은 탭·작업공간은 되넣지 않는다.
    pub fn save_workspaces_for_quit(&self, first: bool, quit_closed: &[String]) -> std::io::Result<bool> {
        let mut writer = self.ws_store.writer.lock().unwrap();
        // 키가 없어도 첫 저장 때의 탭 ID가 있어야 종료 절차에서 닫힌 탭을 마지막 저장에 남길 수 있다.
        let now: Vec<QuitWorkspace> = self
            .workspace_names()
            .into_iter()
            .map(|(name, isolated, profile)| {
                let tabs = self.workspace_tabs(&name).into_iter().filter_map(|id| self.ctl.capture_tabs(std::slice::from_ref(&id)).pop().map(|t| (id, t))).collect();
                QuitWorkspace { name, isolated, profile, tabs }
            })
            .collect();
        let alive: std::collections::HashSet<String> = self.ctl.list_tabs().into_iter().map(|t| t.id).collect();
        let ended = {
            let mut e = self.ws_store.closed_during_quit.lock().unwrap();
            // 새 끝내기 시도의 첫 저장: 그 전에 끝낸 작업공간은 이번 시도와 상관없다
            if first {
                e.clear();
            }
            e.clone()
        };
        let merged = {
            let mut base = self.ws_store.quit_base.lock().unwrap();
            let merged = match base.as_ref().filter(|_| !first) {
                // 끝내기가 닫아 본 탭이고 이제 열려 있지 않다(대상 id만 바뀐 탭은 바뀐 id로 따라가 본다)
                Some(b) => keep_closed_on_quit(b, now, |id| {
                    let cur = self.ctl.current_id(id);
                    let tried = quit_closed.iter().any(|c| *c == id || *c == cur);
                    tried && !alive.contains(id) && !alive.contains(&cur)
                }, |name| ended.contains(name)),
                None => now,
            };
            *base = Some(merged.clone());
            merged
        };
        let mut tracked: Vec<TrackedWorkspace> = merged.into_iter().filter(|w| !w.tabs.is_empty()).map(QuitWorkspace::tracked).collect();
        writer.deferred_final = None;
        if !self.ws_store.loaded.load(Ordering::SeqCst) && writer.pending.is_none() {
            if !first {
                writer.deferred_final = Some(tracked);
            }
            return Ok(false);
        }
        merge_carried_tracked(&mut tracked, &self.ws_store.carried.lock().unwrap());
        if !first && writer.pending.is_some() {
            writer.deferred_final = Some(tracked);
            return self.flush_quit_save(&mut writer);
        }
        self.write_snapshot(tracked, &mut writer)
    }

    /// 종료 중 키가 도착하면 복원 재시도가 저장도 맡는다. 병합 전 목록을 남겨야 다시 써도 탭이 중복되지 않는다.
    fn flush_quit_save(&self, writer: &mut Writer) -> std::io::Result<bool> {
        let Some(tracked) = writer.deferred_final.clone() else { return Ok(false) };
        let wrote = self.write_snapshot(tracked, writer)?;
        // 내용이 같아 쓰지 않은 경우도 저장이 끝난 것이다. 금고가 쓰기를 보류했다면 다음에 재시도한다.
        let vault = self.ctl.vault();
        if wrote || (vault.persistent() && !vault.writes_held()) {
            writer.deferred_final = None;
        }
        Ok(wrote)
    }

    /// 복원 응답이 마지막 저장보다 늦을 수 있다. 아직 처리 중인 원본은 열린 탭과 한 번씩만 짝짓는다.
    fn write_snapshot(&self, mut tracked: Vec<TrackedWorkspace>, writer: &mut Writer) -> std::io::Result<bool> {
        // 앞선 종료 저장에서 이미 원본과 짝지은 열린 탭은 재우지 않기를 유지하고, 같은 주소의 다른 원본 탭과 다시 짝짓지 않는다.
        let mut matched_live: Vec<Vec<bool>> = tracked
            .iter_mut()
            .map(|tw| {
                tw.ids
                    .iter()
                    .enumerate()
                    .map(|(i, id_opt)| {
                        let Some(id) = id_opt.as_deref() else { return false };
                        let cur = self.ctl.current_id(id);
                        if let Some(prev) = writer.reconciled.get(id).or_else(|| writer.reconciled.get(&cur)) {
                            tw.ws.tabs[i].keep |= prev.keep;
                            true
                        } else {
                            false
                        }
                    })
                    .collect()
            })
            .collect();
        if let Some(pending) = writer.pending.as_mut() {
            for w in pending.iter_mut() {
                if let Some(pos) = tracked.iter().position(|x| x.ws.name == w.name && x.ws.profile == w.profile) {
                    let tw = &mut tracked[pos];
                    let flags = &mut matched_live[pos];
                    let (unmatched_idx, unmatched_keys): (Vec<usize>, Vec<String>) = tw
                        .ws
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !flags[*i])
                        .map(|(i, t)| (i, restore_key(t)))
                        .unzip();
                    let (left, matched) = split_open(&w.tabs, &unmatched_keys);
                    for (m_pos, saved) in matched {
                        let i = unmatched_idx[m_pos];
                        tw.ws.tabs[i].keep |= saved.keep;
                        flags[i] = true;
                        if let Some(id) = tw.ids.get(i).and_then(|x| x.as_ref()) {
                            writer.reconciled.insert(id.clone(), saved);
                        }
                    }
                    tw.ws.tabs.extend(left.iter().cloned());
                    tw.ids.extend(std::iter::repeat_n(None, left.len()));
                    flags.extend(std::iter::repeat_n(false, left.len()));
                    // 열린 탭과 짝지은 원본은 더 복원하지 않는다: 종료를 취소한 뒤 사용자가 그 탭을 닫아도 다시 열지 않는다.
                    w.tabs = left;
                } else if !w.tabs.is_empty() {
                    let len = w.tabs.len();
                    tracked.push(TrackedWorkspace { ws: w.clone(), ids: vec![None; len] });
                    matched_live.push(vec![false; len]);
                }
            }
        }
        let mut snap = SavedWorkspaces { workspaces: tracked.into_iter().map(|t| t.ws).collect() };
        let start = snap.workspaces.len();
        writer.append_unseen(&mut snap);
        let wrote = self.write_if_changed(&snap, &mut writer.last)?;
        if wrote {
            writer.discard_prior = false;
            if !writer.unseen.is_empty() {
                writer.unseen = snap.workspaces.split_off(start);
            }
        }
        Ok(wrote)
    }

    fn write_workspaces(&self, during_quit: bool) -> bool {
        let mut writer = self.ws_store.writer.lock().unwrap();
        if !self.ws_store.loaded.load(Ordering::SeqCst) && !(during_quit && writer.pending.is_some()) {
            return false;
        }
        if !during_quit && self.ctl.is_shutting_down() {
            return false;
        }
        match self.write_snapshot(self.open_and_carried_tracked(), &mut writer) {
            Ok(wrote) => wrote,
            Err(e) => {
                tabripple_core::trace::log(format!("agent: workspaces not saved: {e}"));
                false
            }
        }
    }

    /// `snap`을 쓴다(바뀐 것이 있을 때만). 쓴 파일이 있으면 Ok(true), 쓰다가 실패했으면 Err.
    fn write_if_changed(&self, snap: &SavedWorkspaces, last: &mut String) -> std::io::Result<bool> {
        let json = serde_json::to_string(snap).map_err(std::io::Error::other)?;
        // 같은 내용이어도 파일이 없어졌으면(데이터 지우기) 다시 쓴다: 열려 있는 작업공간은 지운 뒤에도 다음 실행에 돌아와야 한다
        if *last == json && self.ws_path().try_exists()? {
            return Ok(false);
        }
        // 한 번도 쓴 적 없고 열린 작업공간도 없으면 파일을 만들지 않는다. 조회 오류는 파일이 없는 것이 아니다.
        if last.is_empty() && snap.workspaces.is_empty() && !self.ws_path().try_exists()? {
            *last = json;
            return Ok(false);
        }
        let wrote = self.ctl.vault().write(&self.ws_path(), LABEL, json.as_bytes())?;
        if wrote {
            *last = json;
        }
        Ok(wrote)
    }

    /// 저장된 작업공간을 되살린 뒤 1초마다 저장을 이어 간다(앱이 에이전트를 시작할 때 한 번 부른다).
    pub fn start_workspace_persistence(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            me.restore_workspaces().await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                // 파일을 못 읽은 채라면(키를 아직 못 받았다, 읽기 오류) 읽을 수 있게 되는 대로 다시 읽는다
                if !me.ws_store.loaded.load(Ordering::SeqCst) && me.ctl.vault().persistent() && !me.ctl.vault().writes_held() {
                    me.restore_workspaces().await;
                }
                me.save_workspaces();
            }
        });
    }

    /// 저장된 작업공간을 같은 이름으로 되살린다. 파일을 읽었으면 저장을 시작해도 된다(키가 없어 못 읽었으면 읽을 때까지 저장하지 않는다). 연 탭 수를 돌려준다.
    pub async fn restore_workspaces(self: &Arc<Self>) -> usize {
        let _one = self.ws_store.restoring.lock().await;
        if self.ws_store.loaded.load(Ordering::SeqCst) || self.ctl.vault().writes_held() {
            return 0;
        }
        // 키 수신 알림보다 주기적인 재시도가 먼저 파일을 읽어도 종료 중에는 창을 열지 않고 합쳐 저장한다.
        self.restore_from_disk().await
    }

    /// 키체인 키를 늦게 받았다(`Controller::vault_unlocked` 다음에 부른다): 처음에 열지 못한 옛 작업공간 파일을 읽어, 키 없이 만든 작업공간과 합쳐 되살리고 저장을 이어 간다.
    pub async fn workspaces_unlocked(self: &Arc<Self>) {
        self.restore_workspaces().await;
    }

    /// 진행 중인 복원과 저장이 끝난 뒤부터 파일과 메모리를 모두 지울 때까지 새 복원과 저장을 막는다.
    pub(crate) async fn wipe_all(&self) -> tabripple_core::wipe::WipeReport {
        let _one = self.ws_store.restoring.lock().await;
        let loaded = {
            let mut writer = self.ws_store.writer.lock().unwrap();
            writer.pending = None;
            // 삭제 중에는 개별 종료도 파일을 쓰지 않도록 복원 진행 기록을 함께 비운다.
            self.ws_store.carried.lock().unwrap().clear();
            self.ws_store.loaded.swap(false, Ordering::SeqCst)
        };
        let report = self.ctl.wipe_all().await;
        self.forget_saved_workspaces();
        self.ws_store.loaded.store(loaded, Ordering::SeqCst);
        report
    }

    /// 종료 직전의 저장본도 비운다. 이미 닫힌 탭을 마지막 저장에서 되살리면 안 된다.
    pub fn forget_saved_workspaces(&self) {
        let mut writer = self.ws_store.writer.lock().unwrap();
        self.ws_store.carried.lock().unwrap().clear();
        self.ws_store.quit_base.lock().unwrap().take();
        *writer = Writer { discard_prior: true, ..Writer::default() };
    }

    /// 작업공간 `name`(프로필 `profile`)을 닫았다: 되살리지 못해 남겨 둔 그 작업공간의 탭도 버린다(닫은 작업공간이 다음 실행에 돌아오지 않게).
    /// 같은 이름이어도 다른 프로필로 저장된 작업공간은 닫은 작업공간이 아니므로 남긴다(`merge_carried`도 이름과 프로필로 가른다).
    pub(crate) fn forget_carried_workspace(&self, name: &str, profile: Option<&str>) -> bool {
        let mut carried = self.ws_store.carried.lock().unwrap();
        let count = carried.len();
        carried.retain(|w| w.name != name || w.profile.as_deref() != profile);
        carried.len() != count
    }

    /// 되살릴(아직 열지 않은) 작업공간이 쓰는 이름 붙은 프로필: (작업공간 이름, 프로필). 복원이 어디까지 왔든 빠짐없이 본다:
    /// 파일을 아직 다 읽지 않았으면(복원 전, 복원 중) 파일에서, 다 읽었으면(`loaded`, 남겨 둔 탭이 정해진 뒤) 남겨 둔 탭에서 읽는다.
    /// 파일을 열 수 없으면(키가 아직 없다, 읽기 오류) Err: 거기에 어떤 프로필이 있는지 모른다.
    /// 복원이 탭을 연 작업공간은 그때 묶임(`State::bindings`)이 되므로 부른 쪽이 묶임도 함께 본다.
    pub(crate) fn saved_profile_refs(&self) -> Result<Vec<(String, String)>, SavedUnreadable> {
        let from = |ws: Vec<SavedWorkspace>| ws.into_iter().filter_map(|w| w.profile.filter(|p| crate::profiles::valid_dir_name(p)).map(|p| (w.name, p))).collect();
        if self.ws_store.loaded.load(Ordering::SeqCst) {
            return Ok(from(self.carried_workspaces()));
        }
        match read(&self.ctl.vault(), &self.ws_path()) {
            Read::Locked | Read::Broken => Err(SavedUnreadable),
            Read::Missing => Ok(Vec::new()),
            Read::Opened(s) => Ok(from(s.workspaces)),
        }
    }

    /// 열려 있지 않은 작업공간 `name`이 되살릴 작업공간으로 쓰는 프로필(`saved_profile_refs`와 같은 출처). 프로필 없이 저장됐거나 없으면 None.
    pub(crate) fn saved_profile_of(&self, name: &str) -> Result<Option<String>, SavedUnreadable> {
        Ok(self.saved_profile_refs()?.into_iter().find(|(w, _)| w == name).map(|(_, p)| p))
    }

    /// 한 번에 여는 작업공간·탭 수의 상한을 바꾼다(시험이 한도 밖의 탭이 파일에 남는지 볼 때 쓴다).
    #[doc(hidden)]
    pub fn set_restore_limits(&self, workspaces: usize, tabs: usize) {
        self.ws_store.max_workspaces.store(workspaces, Ordering::SeqCst);
        self.ws_store.max_tabs.store(tabs, Ordering::SeqCst);
    }

    /// 되살리지 못해 남겨 둔 탭이 든 작업공간(시험용).
    #[doc(hidden)]
    pub fn carried_workspaces(&self) -> Vec<SavedWorkspace> {
        let writer = self.ws_store.writer.lock().unwrap();
        let mut remaining = self.ws_store.carried.lock().unwrap().clone();
        remaining.extend(writer.unseen.iter().cloned());
        remaining
    }

    /// 파일을 읽어 되살린다. 못 읽으면(키가 없다) 아무것도 하지 않고 아직 읽은 것으로 치지 않는다. 호출하는 쪽이 `restoring` 잠금을 쥐고 있어야 한다.
    async fn restore_from_disk(self: &Arc<Self>) -> usize {
        let (resuming, discard_prior) = {
            let writer = self.ws_store.writer.lock().unwrap();
            (writer.pending.is_some(), writer.discard_prior)
        };
        let saved = if resuming {
            None
        } else if discard_prior {
            // 지우지 못한 파일도 다시 열지 않는다. 종료 중이면 삭제 뒤의 최종 저장본만 쓴다.
            Some(SavedWorkspaces::default())
        } else {
            match read_for_restore(&self.ctl.vault(), &self.ws_path()) {
                Read::Locked => {
                    tabripple_core::trace::log("agent: saved workspaces unavailable; waiting to read them before saving");
                    return 0;
                }
                Read::Broken => return 0, // 원본을 옮기지 못했다. 다음 주기에 다시 시도한다.
                Read::Missing => Some(SavedWorkspaces::default()),
                Read::Opened(s) => Some(s),
            }
        };
        {
            let mut writer = self.ws_store.writer.lock().unwrap();
            let first_read = saved.is_some();
            if let Some(saved) = saved {
                self.ws_store.carried.lock().unwrap().clear();
                let closed = std::mem::take(&mut writer.closed_before_read);
                let mut pending = std::collections::VecDeque::new();
                for w in saved.workspaces.into_iter().filter(|w| validate_name(&w.name).is_ok() && !w.tabs.is_empty()) {
                    if closed.contains(&(w.name.clone(), w.profile.clone())) {
                        writer.unseen.push(w);
                    } else {
                        pending.push_back(w);
                    }
                }
                writer.pending = Some(pending);
            }
            // 종료 중에는 원본을 그대로 두고, 종료가 취소된 경우에만 복원한다.
            // 재시도 때 이미 닫힌 탭을 다시 수집하면 성공한 마지막 저장을 빈 목록으로 덮어쓴다.
            if self.ctl.is_shutting_down() {
                if first_read {
                    writer.deferred_final.get_or_insert_with(|| self.open_and_carried_tracked());
                }
                if let Err(e) = self.flush_quit_save(&mut writer) {
                    tabripple_core::trace::log(format!("agent: workspaces not saved: {e}"));
                }
                return 0;
            }
            // 종료를 취소했다. 다음 종료 시도에 이전 탭 목록을 쓰지 않는다.
            writer.deferred_final = None;
        }
        let (max_ws, max_tabs) = (self.ws_store.max_workspaces.load(Ordering::SeqCst), self.ws_store.max_tabs.load(Ordering::SeqCst));
        let mut opened = 0;
        // 생성 잠금을 기다리는 사이 끝난 작업공간처럼 건너뛴 항목은 한도에 세지 않는다.
        let mut processed = 0usize;
        loop {
            let name = {
                let mut writer = self.ws_store.writer.lock().unwrap();
                let Some(w) = writer.pending.as_ref().and_then(|p| p.front()) else {
                    writer.pending = None;
                    writer.reconciled.clear();
                    self.ws_store.carried.lock().unwrap().retain(|w| !w.tabs.is_empty());
                    self.ws_store.loaded.store(true, Ordering::SeqCst);
                    break;
                };
                w.name.clone()
            };
            // 생성 잠금을 기다리는 사이에 사용자가 끝낸 작업공간은 복원하지 않는다.
            let _creating = self.lock_creation(&name).await;
            let mut w = {
                let writer = self.ws_store.writer.lock().unwrap();
                let Some(w) = writer.pending.as_ref().and_then(|p| p.front()).filter(|w| w.name == name).cloned() else { continue };
                w
            };
            // 앞선 종료 저장에서 이미 짝지은 열린 탭의 "재우지 않기"를 이어 준다.
            self.carry_reconciled_keeps(&w.name, w.profile.as_deref()).await;
            if w.tabs.is_empty() {
                // 모든 탭이 이미 열린 탭과 짝지어져 더 복원할 것이 없다
                let mut writer = self.ws_store.writer.lock().unwrap();
                if let Some(pending) = writer.pending.as_mut().filter(|p| p.front().is_some_and(|f| f.name == name)) {
                    pending.pop_front();
                }
                continue;
            }
            if processed >= max_ws || self.ctl.is_shutting_down() {
                // 같은 이름으로 열린 작업공간이 같은 프로필(또는 둘 다 프로필 없음)일 때만 그 탭을 이미 열린 것으로 친다. 다른 프로필의 작업공간이면 그 탭은 이 저장된 작업공간의 것이 아니다
                let same = self.live_profile_matches(&w.name, w.profile.as_deref());
                let live = if same { self.workspace_tabs(&w.name) } else { Vec::new() };
                let (ids, keys) = self.open_unreconciled_keys(&live);
                let (left, matched) = split_open(&w.tabs, &keys);
                self.carry_keeps(&ids, &matched).await;
                w.tabs = left;
            } else {
                match self.restore_workspace(&w, max_tabs).await {
                    Ok((n, left)) => {
                        opened += n;
                        tabripple_core::trace::log(format!("agent: workspace restored with {n} tabs ({} kept in the file)", left.len()));
                        w.tabs = left;
                    }
                    Err(e) => {
                        tabripple_core::trace::log(format!("agent: a workspace could not be restored ({}); it stays in the file", e.kind.as_str()));
                    }
                }
            }
            let mut writer = self.ws_store.writer.lock().unwrap();
            if let Some(pending) = &mut writer.pending {
                pending.pop_front();
                self.ws_store.carried.lock().unwrap().push(w);
            }
            processed += 1;
        }
        opened
    }

    /// 지금 열린 작업공간 `name`의 묶인 프로필이 `profile`과 같은가(둘 다 없음도 같다). 열린 작업공간이 없으면 견줄 탭도 없으므로 상관없다.
    fn live_profile_matches(&self, name: &str, profile: Option<&str>) -> bool {
        self.state.lock().unwrap().bindings.get(name).map(String::as_str) == profile
    }

    /// `capture_tabs`가 건너뛴 탭과 앞선 종료 저장에서 이미 원본과 짝지은 탭은 제외하고 (ID, 복원 키)를 모은다.
    fn open_unreconciled_keys(&self, ids: &[String]) -> (Vec<String>, Vec<String>) {
        let writer = self.ws_store.writer.lock().unwrap();
        ids.iter()
            .filter(|id| !writer.reconciled.contains_key(id.as_str()) && !writer.reconciled.contains_key(&self.ctl.current_id(id)))
            .filter_map(|id| {
                let tab = self.ctl.capture_tabs(std::slice::from_ref(id)).pop()?;
                Some((id.clone(), restore_key(&tab)))
            })
            .unzip()
    }

    /// 앞선 종료 저장에서 이미 짝지은 열린 탭 중 `keep=true`였던 탭에 "재우지 않기"를 이어 준다.
    async fn carry_reconciled_keeps(&self, name: &str, profile: Option<&str>) {
        if !self.live_profile_matches(name, profile) {
            return;
        }
        let pairs: Vec<(String, SavedTab)> = {
            let writer = self.ws_store.writer.lock().unwrap();
            if writer.reconciled.is_empty() {
                return;
            }
            self.workspace_tabs(name)
                .into_iter()
                .filter_map(|id| {
                    let cur = self.ctl.current_id(&id);
                    let saved = writer.reconciled.get(&id).or_else(|| writer.reconciled.get(&cur))?;
                    saved.keep.then(|| (id, saved.clone()))
                })
                .collect()
        };
        for (id, saved) in pairs {
            self.ctl.carry_saved_keep(&id, &saved).await;
        }
    }

    /// 이미 열려 있어 새로 열지 않은 저장된 탭(`matched`: (`ids`의 자리, 저장된 탭))의 재우지 않기 표시를 짝이 된 열린 탭에 이어 준다.
    async fn carry_keeps(&self, ids: &[String], matched: &[(usize, SavedTab)]) {
        for (at, saved) in matched {
            if let Some(id) = ids.get(*at) {
                self.ctl.carry_saved_keep(id, saved).await;
            }
        }
    }

    /// 작업공간 하나를 연다. 같은 이름의 작업공간이 이미 열려 있으면(키 없이 만든 것) 거기에 없는 탭만 더한다.
    /// 연 탭 수와, 열지 못한 저장된 탭(한도 밖, 새 탭을 만들지 못했다, 이동이 막혔다)을 돌려준다.
    async fn restore_workspace(&self, w: &SavedWorkspace, max_tabs: usize) -> crate::error::Res<(usize, Vec<SavedTab>)> {
        // 사용자의 크롬 프로필을 쓰던 작업공간: 그 프로필이 지금도 있어야 연다. 사용자가 지웠으면 만들지 않고 이 작업공간을 되살리지 않는다(파일에는 남는다).
        // 목록을 읽지 못하면(unavailable) 다른 실패처럼 파일에 남겨 둔다
        if let Some(dir) = w.profile.as_deref() {
            if !self.profile_exists(dir).await? {
                tabripple_core::trace::log("agent: a saved workspace's browser profile no longer exists; the workspace is not restored and the profile is not recreated");
                return Err(crate::error::RpcError::not_found(format!("the browser profile {dir:?} this workspace used no longer exists")));
            }
        }
        // 프로필 조회를 기다리는 사이 종료 저장이 `pending`에서 이미 짝지은 탭을 뺐을 수 있으므로 최신 목록을 다시 읽는다.
        let tabs = {
            let writer = self.ws_store.writer.lock().unwrap();
            match writer.pending.as_ref().and_then(|p| p.front()).filter(|f| f.name == w.name && f.profile == w.profile) {
                Some(cur) => cur.tabs.clone(),
                None => return Ok((0, Vec::new())),
            }
        };
        // 사용자의 프로필을 쓰던 작업공간은 같은 프로필에 연다. 같은 이름의 작업공간이 다른 프로필(또는 프로필 없이)로 이미 열려 있으면 섞지 않고 파일에 남긴다.
        // 열린 탭과 견주기 전에 본다: 다른 프로필의 작업공간에 같은 주소가 열려 있다고 이 작업공간의 탭을 열린 것으로 치면 그 탭이 파일에서 사라진다
        if self.bind_profile(&w.name, w.profile.as_deref())? != w.profile {
            return Err(crate::error::RpcError::invalid("a workspace with this name is already open with another profile"));
        }
        self.carry_reconciled_keeps(&w.name, w.profile.as_deref()).await;
        let live = self.workspace_tabs(&w.name);
        let (open_ids, open_keys) = self.open_unreconciled_keys(&live);
        let (want, matched) = split_open(&tabs, &open_keys);
        // 이미 열려 있어 새로 열지 않는 탭도 저장된 "재우지 않기"를 이어 받는다
        self.carry_keeps(&open_ids, &matched).await;
        if want.is_empty() || max_tabs == 0 || self.ctl.is_shutting_down() {
            return Ok((0, want));
        }
        // 그 밖의 격리 여부는 지금 설정이 정한다(사용자가 격리를 켰으면 새 격리 문맥, 껐으면 사용자 프로필)
        let ctx = self.workspace_context(&w.name).await?;
        if self.ctl.is_shutting_down() {
            return Ok((0, want));
        }
        // 먼저 열지 못한 탭보다 한도 밖의 탭이 앞에 저장되지 않도록 생성할 개수만 제한한다.
        let limit = want.len().min(max_tabs);
        let mut left = Vec::new();
        // 열려 있는 작업공간이 있으면 그 탭 옆에, 없으면 평소 작업공간처럼 뒤에서 여는 새 창에: 사용자의 화면·포커스를 건드리지 않는다
        let (first, mut ids) = match live.first() {
            Some(open) => (open.clone(), Vec::new()),
            None => {
                let (first, ws) = self.create_window_tab(&w.name, ctx.as_deref()).await?;
                {
                    let mut st = self.state.lock().unwrap();
                    st.workspaces.insert(w.name.clone(), ws);
                    self.own(&mut st, &first, Some(w.name.clone()));
                }
                (first.clone(), vec![first])
            }
        };
        // 프로필 작업공간의 문맥은 첫 창을 만들 때 알게 된다: 나머지 탭도 그 문맥에 열렸는지 확인한다
        let ctx = ctx.or_else(|| self.state.lock().unwrap().contexts.get(&w.name).map(|c| c.id.clone()));
        // 나머지 탭도 모두 빈 채로 먼저 만든다(첫 탭이 자리표시 화면이 되면 같은 창에 탭을 열 얼지 않은 탭이 없어 새 창이 열린다)
        while ids.len() < limit && !self.ctl.is_shutting_down() {
            match self.open_sibling(&first).await {
                Ok(Some(id)) => {
                    if self.claim_workspace_sibling(&id, &first, &w.name, ctx.as_deref()).await.is_err() {
                        break;
                    }
                    ids.push(id);
                }
                _ => break,
            }
        }
        let mut built = 0;
        let mut pending = want.into_iter();
        for id in &ids {
            if self.ctl.is_shutting_down() {
                break;
            }
            let Some(tab) = pending.next() else { break };
            // 먼저 만든 빈 탭을 사용자가 이미 가져갔다면 그 탭을 다른 페이지로 보내지 않는다.
            if self.is_taken_tab(id) {
                left.push(tab);
                continue;
            }
            let n = self.ctl.restore_tab(id, &tab).await;
            let reached_current = n > tab.restore_index().unwrap_or(0);
            if self.is_taken_tab(id) {
                // 응답이 실패해도 이동은 끝났을 수 있다. 빈 탭이나 다른 제출 결과는 원본을 대신할 수 없다.
                if !reached_current && !self.ctl.capture_tabs(std::slice::from_ref(id)).iter().any(|t| restore_key(t) == restore_key(&tab)) {
                    left.push(tab);
                }
                continue;
            }
            self.touch(id);
            if n == 0 {
                // 이동이 막혔다: 저장된 탭은 파일에 남긴다.
                left.push(tab);
            } else if reached_current {
                // n은 기록 항목 수다. 현재 페이지에 도달한 탭만 하나씩 센다.
                built += 1;
            }
        }
        // 새 탭을 만들지 못해 짝이 없던 탭들
        left.extend(pending);
        Ok((built, left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabripple_core::session::SavedNav;

    fn tab(url: &str) -> SavedTab {
        SavedTab { url: url.into(), title: url.into(), ..Default::default() }
    }

    #[test]
    fn saved_workspaces_round_trip_encrypted() {
        let tab = SavedTab {
            url: "https://a.example/".into(),
            title: "A".into(),
            history: vec![SavedNav { url: "https://z.example/".into(), title: "Z".into(), post: false }, SavedNav { url: "https://a.example/".into(), title: "A".into(), post: false }],
            index: 1,
            ..Default::default()
        };
        let saved = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "research".into(), isolated: true, profile: None, tabs: vec![tab] }] };
        let path = std::env::temp_dir().join(format!("tragent-ws-{}.json", tabripple_core::util::new_id()));
        let vault = Vault::default();
        assert!(vault.write(&path, LABEL, serde_json::to_string(&saved).unwrap().as_bytes()).unwrap());
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(9).any(|w| w == b"a.example") && !raw.windows(8).any(|w| w == b"research"), "the file is encrypted");
        assert_eq!(load(&vault, &path), Some(saved));
        // 키가 없는 실행은 열지 못하고 파일을 건드리지 않는다
        assert_eq!(load(&Vault::memory_only(), &path), None);
        assert!(path.exists());
        let _ = std::fs::remove_file(path);
    }

    /// 키가 없어 열지 못한 파일(`Locked`)과 다른 키로 쓴 파일(`Broken`)을 구분한다. 단순 조회로는 원본을 옮기지 않는다.
    #[test]
    fn a_file_that_could_not_be_opened_is_not_counted_as_read() {
        let path = std::env::temp_dir().join(format!("tragent-ws-read-{}.json", tabripple_core::util::new_id()));
        assert_eq!(read(&Vault::default(), &path), Read::Missing);
        let saved = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "w".into(), isolated: false, profile: None, tabs: vec![tab("https://a.example/")] }] };
        assert!(Vault::default().write(&path, LABEL, serde_json::to_string(&saved).unwrap().as_bytes()).unwrap());
        assert_eq!(read(&Vault::memory_only(), &path), Read::Locked, "a keyless run cannot read it, and must not overwrite it");
        assert_eq!(read(&Vault::default(), &path), Read::Opened(saved));
        assert_eq!(read(&Vault::with_key(&[9; tabripple_core::vault::KEY_LEN]), &path), Read::Broken, "a file from another key is read as unusable");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn workspace_plaintext_is_only_quarantined_encrypted() {
        let dir = std::env::temp_dir().join(format!("tragent-unsealed-{}", tabripple_core::util::new_id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(FILE);
        let plain = b"https://previous.test/private";
        std::fs::write(&path, plain).unwrap();
        assert_eq!(read_for_restore(&Vault::memory_only(), &path), Read::Locked);
        assert_eq!(std::fs::read(&path).unwrap(), plain);
        let vault = Vault::default();
        assert_eq!(read_for_restore(&vault, &path), Read::Missing);
        assert!(!path.exists());
        let stored = std::fs::read_dir(dir.join(tabripple_core::archive::QUARANTINE_DIR)).unwrap().next().unwrap().unwrap().path();
        let raw = std::fs::read(stored).unwrap();
        assert!(!raw.windows(plain.len()).any(|w| w == plain));
        assert!(matches!(vault.unseal(LABEL, &raw), Loaded::Opened(bytes) if bytes == plain));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_live_page_does_not_replace_a_same_url_receipt() {
        let url = "https://site.test/result";
        let receipt = |id: &str| SavedTab { post: true, copy: Some(id.into()), ..tab(url) };
        let saved = [receipt("first"), receipt("second"), tab(url)];
        let left = subtract_open(&saved, &[url.into()]);
        assert_eq!(left.iter().map(|t| t.copy.as_deref()).collect::<Vec<_>>(), [Some("first"), Some("second")]);
        let (left, matched) = split_open(&saved, &[url.into(), restore_key(&receipt("second"))]);
        assert_eq!(left, [receipt("first")]);
        assert_eq!(matched, [(1, receipt("second")), (0, tab(url))]);
    }

    #[test]
    fn open_tabs_are_not_opened_twice_and_the_rest_is_kept() {
        let saved = [tab("https://a/"), tab("https://b/"), tab("https://a/"), tab("https://c/")];
        let left: Vec<String> = subtract_open(&saved, &["https://a/".to_string(), "https://c/".to_string()]).into_iter().map(|t| t.url).collect();
        assert_eq!(left, ["https://b/", "https://a/"], "one open tab covers one saved tab");
        assert_eq!(subtract_open(&saved, &[]).len(), 4);
    }

    /// 열려 있어 빠진 저장된 탭은 짝이 된 열린 주소의 자리와 함께 돌아온다(표시를 그 열린 탭에 이어 주려는 것): 같은 주소는 앞에서부터 하나씩.
    #[test]
    fn a_saved_tab_dropped_for_an_open_one_is_paired_with_its_position() {
        let mut kept = tab("https://a/");
        kept.keep = true;
        let saved = [tab("https://a/"), kept.clone(), tab("https://b/")];
        let (left, matched) = split_open(&saved, &["https://x/".to_string(), "https://a/".to_string(), "https://a/".to_string()]);
        assert_eq!(left.iter().map(|t| t.url.as_str()).collect::<Vec<_>>(), ["https://b/"]);
        assert_eq!(matched.iter().map(|(i, t)| (*i, t.keep)).collect::<Vec<_>>(), [(1, false), (2, true)]);
    }

    fn qws(name: &str, tabs: &[(&str, &str)]) -> QuitWorkspace {
        QuitWorkspace { name: name.into(), isolated: false, profile: None, tabs: tabs.iter().map(|(id, u)| (id.to_string(), tab(u))).collect() }
    }

    /// 끝내기의 첫 저장 뒤에 끝내기가 닫은 탭(이탈 확인 창에서 "나가기")은 뒤의 저장에도 제자리에 남고, 작업공간의 마지막 탭이었으면 작업공간째 남는다.
    /// 예전에는 뒤의 저장이 그 탭을(마지막 탭이었으면 작업공간째) 다음 실행에서 지웠다. 그 사이 사용자나 에이전트가 닫은 탭·작업공간은 되넣지 않고
    /// (끝내기가 닫은 탭만 되넣는다), 새로 연 탭은 그대로 적힌다.
    #[test]
    fn tabs_the_quit_closed_keep_their_saved_entry() {
        let base = vec![
            qws("held", &[("A", "https://a/"), ("B", "https://b/"), ("C", "https://c/"), ("E", "https://e/")]),
            qws("solo", &[("S", "https://s/")]),
            qws("ended", &[("X", "https://x/")]),
        ];
        // B와 solo의 마지막 탭 S는 "나가기"로 끝내기가 닫았다. E는 사용자가, ended 작업공간(X)은 에이전트가 그 사이 닫았다. held에 D가 새로 열렸다
        let now = vec![qws("held", &[("A", "https://a/"), ("C", "https://c/"), ("D", "https://d/")])];
        let by_quit = ["B", "S"];
        let out = keep_closed_on_quit(&base, now, |id| by_quit.contains(&id), |_| false);
        let urls = |w: &QuitWorkspace| w.tabs.iter().map(|(_, t)| t.url.clone()).collect::<Vec<_>>();
        assert_eq!(out.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["held", "solo"], "a workspace the agent closed is not brought back");
        assert_eq!(urls(&out[0]), ["https://a/", "https://b/", "https://c/", "https://d/"], "the quit-closed tab is back in its place, the user-closed one is not");
        assert_eq!(urls(&out[1]), ["https://s/"], "a workspace whose last tab the quit closed is kept");
        // 다음 저장(같은 끝내기 시도)도 계속 남긴다
        let again = keep_closed_on_quit(&out, vec![qws("held", &[("A", "https://a/"), ("C", "https://c/"), ("D", "https://d/")])], |id| by_quit.contains(&id), |_| false);
        assert_eq!(urls(&again[0]), ["https://a/", "https://b/", "https://c/", "https://d/"]);
        // 닫힌 첫 탭은 맨 앞으로
        let first = keep_closed_on_quit(&[qws("w", &[("X", "https://x/"), ("Y", "https://y/")])], vec![qws("w", &[("Y", "https://y/")])], |id| id == "X", |_| false);
        assert_eq!(urls(&first[0]), ["https://x/", "https://y/"]);
        // 끝내기가 W의 탭 하나를 닫은 뒤 W를 일부러 끝냈다: 첫 저장의 모습으로 W를 되살리지 않는다
        let w = vec![qws("W", &[("P", "https://p/"), ("Q", "https://q/")])];
        let gone = keep_closed_on_quit(&w, Vec::new(), |id| id == "P", |name| name == "W");
        assert!(gone.is_empty(), "an ended workspace came back: {gone:?}");
        let kept = keep_closed_on_quit(&w, Vec::new(), |id| id == "P", |_| false);
        assert_eq!(kept.iter().map(|w| urls(w)).collect::<Vec<_>>(), [["https://p/"]], "without the explicit end the quit-closed tab is kept");
    }

    /// 되살리지 못한 탭은 같은 이름의 작업공간 끝에 실려 파일에서 지워지지 않고, 열린 작업공간이 없으면 작업공간째 실린다.
    #[test]
    fn tabs_that_were_not_restored_ride_along_into_the_next_save() {
        let mut out = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "live".into(), isolated: false, profile: None, tabs: vec![tab("https://open/")] }] };
        let carried = vec![
            SavedWorkspace { name: "live".into(), isolated: false, profile: None, tabs: vec![tab("https://overflow/")] },
            SavedWorkspace { name: "never-opened".into(), isolated: true, profile: None, tabs: vec![tab("https://x/"), tab("https://y/")] },
            SavedWorkspace { name: "empty".into(), isolated: false, profile: None, tabs: vec![] },
        ];
        merge_carried(&mut out, &carried);
        let names: Vec<&str> = out.workspaces.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["live", "never-opened"]);
        assert_eq!(out.workspaces[0].tabs.iter().map(|t| t.url.as_str()).collect::<Vec<_>>(), ["https://open/", "https://overflow/"]);
        assert!(out.workspaces[1].isolated && out.workspaces[1].tabs.len() == 2);
    }
}
