//! HTML 복사본의 포장: 정제한 문서 + 자원(id별 종류·길이·해시) + 목록(`Manifest`)을 복사본 폴더에 파일로 둔다. 파일은 모두 `Store`(금고)로 따로 암호화된다.
//!
//! 공개 순서: 문서와 자원을 모두 쓰고, 목록을 쓰고, **마지막에** 색인(`Meta::hybrid`)을 바꾼다(`Store::publish_extra`). 색인에 "통과"가 적히기 전에는 읽는 쪽이 HTML 판을 쓰지 않는다.
//! 읽을 때는 목록의 판·길이·해시를 다시 확인하고, 하나라도 어긋나거나 없거나 열리지 않으면 `None`이라 호출하는 쪽은 이미지 복사본으로 돌아간다(원래 주소로 가지 않는다).
use super::sanitize::Sanitized;
use super::{Counts, Env, FileRef, Manifest, Metrics, Timings, VERSION};
use crate::store::{FileRead, Store};

pub const MANIFEST_FILE: &str = "h_manifest";
pub const DOC_FILE: &str = "h_doc";

/// 저장소 파일 이름: 자원 id 앞에 `h_`를 붙인다(타일 `t0`·`ov` 같은 이미지 복사본의 파일과 겹치지 않는다).
pub fn file_name(id: &str) -> String {
    format!("h_{id}")
}

/// 자원 id의 모양(`r3`·`f1`·`c0`·`b0`): 주소에서 온 글을 파일 이름으로 쓰기 전에 거른다.
pub fn valid_resource_id(id: &str) -> bool {
    let b = id.as_bytes();
    (2..=6).contains(&b.len()) && matches!(b[0], b'r' | b'f' | b'c' | b'b') && b[1..].iter().all(u8::is_ascii_digit)
}

/// FNV-1a 64비트(16진). 무결성 확인용이지 보안용이 아니다(변조는 암호화의 인증 태그가 막는다).
pub fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// 저장할 묶음.
pub struct Built {
    pub manifest: Manifest,
    /// (저장소 파일 이름, 내용). 목록(`MANIFEST_FILE`)이 마지막이다.
    pub files: Vec<(String, Vec<u8>)>,
}

impl Built {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, b)| b.len() as u64).sum()
    }
}

/// 정제 통계의 개수만(주소·값은 목록에 남기지 않는다).
pub fn counts_of(s: &Sanitized) -> Counts {
    Counts {
        nodes: s.stats.nodes,
        dropped_elements: s.stats.dropped_elements.values().sum(),
        dropped_attrs: s.stats.dropped_attrs.values().sum(),
        missing_resources: s.stats.missing,
        canvases: s.stats.canvases,
        boxes: s.stats.boxes,
        shadow_roots: s.stats.shadow_roots,
        scrubbed_values: s.stats.scrubbed_values,
        patched: s.stats.patched,
    }
}

/// 통과한 정제본의 포장.
pub fn accepted(s: Sanitized, env: Env, metrics: Metrics, timings: Timings) -> Built {
    let counts = counts_of(&s);
    let (doc, files, scrolls) = s.into_parts();
    accepted_parts(doc, files, scrolls, counts, env, metrics, timings)
}

/// 통과한 정제본의 포장(문서와 자원을 이미 소유권째 꺼냈을 때: 검증 동안 메모리에서 내주던 것을 그대로 저장한다).
pub fn accepted_parts(doc: Vec<u8>, resources: Vec<(String, String, Vec<u8>)>, scrolls: Vec<(i64, i64)>, counts: Counts, env: Env, metrics: Metrics, timings: Timings) -> Built {
    let doc_ref = FileRef { id: "doc".into(), mime: "text/html".into(), len: doc.len() as u64, hash: hash(&doc) };
    let mut files = vec![(DOC_FILE.to_string(), doc)];
    let mut refs = Vec::new();
    for (id, mime, bytes) in resources {
        refs.push(FileRef { id: id.clone(), mime, len: bytes.len() as u64, hash: hash(&bytes) });
        files.push((file_name(&id), bytes));
    }
    let manifest = Manifest { version: VERSION, env, accepted: true, reason: None, metrics: Some(metrics), timings, doc: Some(doc_ref), resources: refs, scrolls, counts };
    files.push((MANIFEST_FILE.to_string(), serde_json::to_vec(&manifest).unwrap_or_default()));
    Built { manifest, files }
}

/// 통과하지 못한 판정만 남기는 포장(목록 하나. 문서와 자원은 두지 않는다).
pub fn rejected(env: Env, reason: &super::Fallback, metrics: Option<Metrics>, timings: Timings, counts: Counts) -> Built {
    let manifest = Manifest {
        version: VERSION,
        env,
        accepted: false,
        reason: Some(match &reason.detail {
            Some(d) => format!("{}: {d}", reason.reason),
            None => reason.reason.to_string(),
        }),
        metrics,
        timings,
        doc: None,
        resources: Vec::new(),
        scrolls: Vec::new(),
        counts,
    };
    let files = vec![(MANIFEST_FILE.to_string(), serde_json::to_vec(&manifest).unwrap_or_default())];
    Built { manifest, files }
}

/// 복사본의 목록. 없거나 열리지 않거나 모르는 판이면 None.
pub fn manifest(store: &Store, copy: &str) -> Option<Manifest> {
    let m: Manifest = serde_json::from_slice(&store.file(copy, MANIFEST_FILE)?).ok()?;
    (m.version == VERSION).then_some(m)
}

/// 복사본의 HTML 판을 쓸 수 있는지 살핀 결과.
pub enum Check {
    /// 색인이 통과로 적지 않았다(HTML 판이 없거나 아직 공개 전이거나 통과하지 못했다). 나중에 공개될 수 있다.
    NotPublished,
    /// 통과로 적혀 있지만 목록·문서·자원 중 하나라도 없거나 열리지 않거나 길이·해시가 어긋난다. 이 복사본의 HTML 판은 쓰지 않는다.
    Broken,
    /// 지금 읽지 못한 파일이 있다(파일 시스템 읽기 오류, 키가 아직 없다). 깨졌다고 확정할 수 없으므로 이번에는 이미지 복사본을 쓰되 깨진 것으로 적지 않고, 판정도 굳히지 않는다.
    Unreadable,
    /// 쓸 수 있다(목록).
    Usable(Manifest),
}

/// 파일 하나를 목록의 길이·해시와 견준 결과.
enum Sound {
    Yes,
    /// 없거나 열리지 않거나 길이·해시가 어긋난다.
    No,
    /// 지금은 읽지 못했다.
    Unknown,
}

/// 이 복사본의 HTML 판을 살핀다: 색인이 통과로 적고, 목록이 통과이고, **목록에 적힌 문서와 모든 자원이** 열리며 길이·해시가 맞아야 쓸 수 있다.
/// 자원 하나라도 틀리면 `Broken`이라 그 복사본은 (그림 한두 장이 빠진 채가 아니라) 통째로 이미지 복사본으로 간다.
pub fn check(store: &Store, copy: &str) -> Check {
    if !store.meta(copy).and_then(|m| m.hybrid).is_some_and(|h| h.accepted) {
        return Check::NotPublished;
    }
    let m: Manifest = match store.read_file(copy, MANIFEST_FILE) {
        FileRead::Found(b) => match serde_json::from_slice::<Manifest>(&b) {
            Ok(m) if m.version == VERSION => m,
            _ => return Check::Broken,
        },
        FileRead::Unreadable => return Check::Unreadable,
        FileRead::Missing | FileRead::Corrupt => return Check::Broken,
    };
    let Some(d) = m.doc.as_ref().filter(|_| m.accepted) else { return Check::Broken };
    let sound = |name: String, len: u64, want: &str| match store.read_file(copy, &name) {
        FileRead::Found(b) if b.len() as u64 == len && hash(&b) == want => Sound::Yes,
        FileRead::Unreadable => Sound::Unknown,
        _ => Sound::No,
    };
    // 처음 없거나 깨지거나 읽지 못한 파일에서 멈춘다. 못 읽은 파일은 읽을 때마다 다시 시도하느라 (금고의 재시도 40+80ms) 파일 수만큼 지연이 쌓이므로,
    // 못 읽은 것이 나오면 나머지를 보지 않고 이번에는 이미지 복사본으로 간다(깨졌다고 확정하지 않고, 다음 요청이 다시 본다).
    let checks = std::iter::once((DOC_FILE.to_string(), d.len, d.hash.clone(), true)).chain(m.resources.iter().map(|r| (file_name(&r.id), r.len, r.hash.clone(), valid_resource_id(&r.id))));
    for (name, len, want, valid) in checks {
        if !valid {
            return Check::Broken;
        }
        match sound(name, len, &want) {
            Sound::Yes => {}
            Sound::No => return Check::Broken,
            Sound::Unknown => return Check::Unreadable,
        }
    }
    Check::Usable(m)
}

/// `check`가 쓸 수 있다고 하면 목록, 아니면 None.
pub fn eligible(store: &Store, copy: &str) -> Option<Manifest> {
    match check(store, copy) {
        Check::Usable(m) => Some(m),
        _ => None,
    }
}

/// 깨진 것으로 드러난 복사본의 HTML 판을 색인에서도 통과가 아니게 바꾼다(재시작 뒤에도 이미지 복사본만 쓰고, 설정 화면의 판정도 사실과 맞는다).
pub fn mark_broken(store: &Store, copy: &str) {
    let _ = store.publish_extra(copy, Vec::new(), |meta| {
        if let Some(h) = meta.hybrid.as_mut() {
            h.accepted = false;
            h.reason = Some("package_corrupt".to_string());
        }
    });
}

/// 문서 바이트(`eligible`을 통과한 복사본의 것).
pub fn document(store: &Store, copy: &str, m: &Manifest) -> Option<Vec<u8>> {
    let d = m.doc.as_ref()?;
    let b = store.file(copy, DOC_FILE)?;
    (b.len() as u64 == d.len && hash(&b) == d.hash).then_some(b)
}

/// 이 복사본이 가진 자원 하나(종류와 바이트). 목록에 없거나 파일이 없거나 길이·해시가 틀리면 None: 복사본은 자기 자원만 읽는다.
pub fn resource(store: &Store, copy: &str, m: &Manifest, id: &str) -> Option<(String, Vec<u8>)> {
    if !valid_resource_id(id) {
        return None;
    }
    let r = m.resources.iter().find(|r| r.id == id)?;
    let b = store.file(copy, &file_name(id))?;
    (b.len() as u64 == r.len && hash(&b) == r.hash).then(|| (r.mime.clone(), b))
}

/// 저장한다: 문서·자원·목록을 쓰고 마지막에 색인에 판정을 적는다. 복사본이 그 사이 없어졌으면 false(쓴 파일은 치운다).
pub fn publish(store: &Store, copy: &str, built: Built) -> crate::error::Result<bool> {
    let state = super::state_of(&built.manifest);
    let added = built.bytes();
    store.publish_extra(copy, built.files, |meta| {
        meta.hybrid = Some(state);
        meta.bytes += added;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hybrid::sanitize::{Resource, Stats};
    use crate::store::{Layers, Meta, PageText, Tile};
    use crate::vault::Vault;

    fn env() -> Env {
        Env { vw: 1280, vh: 800, dpr: 2.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 120 }
    }

    fn metrics() -> Metrics {
        Metrics { ssim_view: 0.998, mae_view: 0.4, worst_patch_view: 0.97, bad_patches_view: 0.0, full: None, excluded_view: 0.0 }
    }

    fn meta(id: &str) -> Meta {
        Meta {
            id: id.into(), target_id: "T".into(), url: "https://a.com/".into(), title: "t".into(), favicon: String::new(), ts: 1, scroll_x: 0, scroll_y: 120, vw: 1280, vh: 800, dpr: 2.0,
            page_w: 1280, page_h: 3000, full_h: 3000, tiles: vec![Tile { y: 0, h: 3000, ok: true }], overlay: None, bytes: 10, fid: Default::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
        }
    }

    fn sanitized() -> Sanitized {
        Sanitized {
            document: "<!doctype html><html><body><img src=\"r0\"></body></html>".into(),
            resources: vec![Resource { id: "r0".into(), mime: "image/png", bytes: b"\x89PNG\r\n\x1a\n0123".to_vec() }, Resource { id: "c0".into(), mime: "text/css", bytes: b"p{color:red}".to_vec() }],
            stats: Stats::default(),
            scrolls: vec![(0, 140)],
        }
    }

    fn store() -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("trcore-hybrid-{}", crate::util::new_id()));
        (Store::open(&dir, Vault::with_key(&[7; crate::vault::KEY_LEN])).unwrap(), dir)
    }

    fn save(s: &Store, id: &str) {
        s.save(meta(id), &Layers::default(), &PageText::default(), &[("t0".into(), vec![1, 2, 3])]).unwrap();
    }

    #[test]
    fn a_published_package_round_trips_and_is_encrypted() {
        let (s, dir) = store();
        save(&s, "c1");
        assert!(eligible(&s, "c1").is_none(), "nothing is published yet");
        let built = accepted(sanitized(), env(), metrics(), Timings { capture_ms: 30, sanitize_ms: 40, verify_ms: 2100 });
        let bytes = built.bytes();
        assert!(publish(&s, "c1", built).unwrap());
        let m = eligible(&s, "c1").expect("eligible after publish");
        assert!(m.accepted && m.reason.is_none() && m.env == env() && m.scrolls == vec![(0, 140)] && m.timings.verify_ms == 2100);
        assert_eq!(String::from_utf8(document(&s, "c1", &m).unwrap()).unwrap(), "<!doctype html><html><body><img src=\"r0\"></body></html>");
        let (mime, body) = resource(&s, "c1", &m, "r0").unwrap();
        assert_eq!((mime.as_str(), body.len()), ("image/png", 12));
        assert_eq!(resource(&s, "c1", &m, "c0").unwrap().0, "text/css");
        assert_eq!(s.meta("c1").unwrap().bytes, 10 + bytes, "the copy size includes the html package");
        assert!(s.meta("c1").unwrap().hybrid.as_ref().is_some_and(|h| h.accepted));
        // 디스크의 어느 파일에도 평문이 없다
        let mut hit = 0;
        for e in std::fs::read_dir(dir.join("c1")).unwrap().flatten() {
            if std::fs::read(e.path()).unwrap().windows(7).any(|w| w == b"<html><" || w == b"p{color") {
                hit += 1;
            }
        }
        assert_eq!(hit, 0, "html package files must be encrypted at rest");
        // 다시 열어도 그대로
        drop(s);
        let s = Store::open(&dir, Vault::with_key(&[7; crate::vault::KEY_LEN])).unwrap();
        assert!(eligible(&s, "c1").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn eligibility_is_published_last_so_a_half_written_package_is_never_used() {
        let (s, dir) = store();
        save(&s, "c1");
        let built = accepted(sanitized(), env(), metrics(), Timings::default());
        // 파일은 있지만 색인에 판정이 없다(쓰다 끊긴 경우를 흉내): 쓰지 않는다
        for (n, b) in &built.files {
            s.add_file_for_test("c1", n, b.clone());
        }
        assert!(manifest(&s, "c1").is_some(), "the files are there");
        assert!(eligible(&s, "c1").is_none(), "but the index never said accepted");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_or_missing_html_files_mean_the_image_copy() {
        let (s, dir) = store();
        save(&s, "c1");
        publish(&s, "c1", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap();
        let m = eligible(&s, "c1").unwrap();
        // 자원 하나가 바뀌었다(열리지 않는다): 그 자원만 없는 것
        let p = dir.join("c1").join("h_r0");
        let mut b = std::fs::read(&p).unwrap();
        let last = b.len() - 1;
        b[last] ^= 1;
        std::fs::write(&p, b).unwrap();
        assert!(resource(&s, "c1", &m, "r0").is_none() && resource(&s, "c1", &m, "c0").is_some());
        // 문서 파일이 사라졌다: 더는 쓸 수 없다
        std::fs::remove_file(dir.join("c1").join(DOC_FILE)).unwrap();
        assert!(eligible(&s, "c1").is_none() && document(&s, "c1", &m).is_none());
        // 목록이 사라졌다
        std::fs::remove_file(dir.join("c1").join(MANIFEST_FILE)).unwrap();
        assert!(manifest(&s, "c1").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_corrupt_or_missing_resource_makes_the_whole_html_copy_ineligible() {
        for damage in ["corrupt", "missing", "wrong_len"] {
            let (s, dir) = store();
            save(&s, "c1");
            let mut built = accepted(sanitized(), env(), metrics(), Timings::default());
            if damage == "wrong_len" {
                built.manifest.resources[1].len += 1;
                let last = built.files.len() - 1;
                built.files[last].1 = serde_json::to_vec(&built.manifest).unwrap();
            }
            publish(&s, "c1", built).unwrap();
            if damage != "wrong_len" {
                assert!(matches!(check(&s, "c1"), Check::Usable(_)), "{damage}: intact before the damage");
            }
            let p = dir.join("c1").join("h_c0");
            match damage {
                "corrupt" => {
                    let mut b = std::fs::read(&p).unwrap();
                    let last = b.len() - 1;
                    b[last] ^= 1;
                    std::fs::write(&p, b).unwrap();
                }
                "missing" => std::fs::remove_file(&p).unwrap(),
                _ => {}
            }
            assert!(matches!(check(&s, "c1"), Check::Broken), "{damage}");
            assert!(eligible(&s, "c1").is_none(), "{damage}");
            mark_broken(&s, "c1");
            let h = s.meta("c1").unwrap().hybrid.unwrap();
            assert!(!h.accepted && h.reason.as_deref() == Some("package_corrupt"), "{damage}: {h:?}");
            assert!(matches!(check(&s, "c1"), Check::NotPublished), "{damage}: the index no longer says accepted");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// 파일 시스템 읽기 오류(권한·일시적 입출력 오류)는 깨진 것이 아니다: 이번에는 쓰지 않지만 `Broken`이 아니라서 색인에 `package_corrupt`로 적히지 않고, 읽히게 되면 다시 쓸 수 있다.
    #[test]
    fn a_transient_read_error_is_unreadable_not_broken() {
        use std::os::unix::fs::PermissionsExt;
        let (s, dir) = store();
        save(&s, "c1");
        publish(&s, "c1", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap();
        let p = dir.join("c1").join("h_r0");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(matches!(check(&s, "c1"), Check::Unreadable));
        assert!(eligible(&s, "c1").is_none());
        let h = s.meta("c1").unwrap().hybrid.unwrap();
        assert!(h.accepted && h.reason.is_none(), "an unreadable file must not mark the package corrupt: {h:?}");
        // 읽을 수 있게 되면 다시 쓸 수 있다
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(check(&s, "c1"), Check::Usable(_)));
        // 목록 순서로 처음 만난 문제에서 멈춘다: 읽지 못한 것이 먼저면 뒤의 없는 파일까지 보지 않고 `Unreadable`이다
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::remove_file(dir.join("c1").join("h_c0")).unwrap();
        assert!(matches!(check(&s, "c1"), Check::Unreadable));
        // 없는 것이 먼저면 `Broken`이다
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(check(&s, "c1"), Check::Broken));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 읽지 못한 파일이 백 개여도 첫 파일에서 멈춘다: 파일마다 금고의 재시도(40+80ms)를 겪으면 12초를 넘게 걸려 이미지 복사본으로의 전환이 늦어진다.
    #[test]
    fn many_unreadable_files_cost_one_retry_not_one_per_file() {
        use std::os::unix::fs::PermissionsExt;
        let (s, dir) = store();
        save(&s, "c1");
        let mut sz = sanitized();
        sz.resources = (0..100).map(|i| Resource { id: format!("r{i}"), mime: "image/png", bytes: format!("\u{89}PNG-{i}").into_bytes() }).collect();
        publish(&s, "c1", accepted(sz, env(), metrics(), Timings::default())).unwrap();
        assert!(matches!(check(&s, "c1"), Check::Usable(_)));
        for i in 0..100 {
            std::fs::set_permissions(dir.join("c1").join(format!("h_r{i}")), std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let t = std::time::Instant::now();
        assert!(matches!(check(&s, "c1"), Check::Unreadable));
        assert!(t.elapsed() < std::time::Duration::from_millis(1500), "took {:?}", t.elapsed());
        for i in 0..100 {
            std::fs::set_permissions(dir.join("c1").join(format!("h_r{i}")), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_length_or_hash_mismatch_against_the_manifest_is_rejected_even_if_the_file_opens() {
        let (s, dir) = store();
        save(&s, "c1");
        let mut built = accepted(sanitized(), env(), metrics(), Timings::default());
        // 목록의 해시를 틀리게 적는다(파일 자체는 멀쩡히 열린다)
        built.manifest.doc.as_mut().unwrap().hash = "0000000000000000".into();
        let manifest_bytes = serde_json::to_vec(&built.manifest).unwrap();
        let last = built.files.len() - 1;
        built.files[last].1 = manifest_bytes;
        publish(&s, "c1", built).unwrap();
        assert!(eligible(&s, "c1").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rejected_verdict_is_recorded_without_any_document_and_is_not_eligible() {
        let (s, dir) = store();
        save(&s, "c1");
        let b = rejected(env(), &super::super::Fallback::with("ssim", "view 0.89"), Some(metrics()), Timings::default(), Counts::default());
        assert_eq!(b.files.len(), 1);
        publish(&s, "c1", b).unwrap();
        let m = manifest(&s, "c1").unwrap();
        assert!(!m.accepted && m.doc.is_none() && m.resources.is_empty() && m.reason.as_deref() == Some("ssim: view 0.89"));
        assert!(eligible(&s, "c1").is_none());
        let meta = s.meta("c1").unwrap();
        assert_eq!(meta.hybrid.as_ref().and_then(|h| h.reason.as_deref()), Some("ssim: view 0.89"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn publishing_for_a_copy_that_no_longer_exists_writes_nothing() {
        let (s, dir) = store();
        save(&s, "c1");
        s.delete("c1");
        assert!(!publish(&s, "c1", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap());
        assert!(!dir.join("c1").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resource_ids_and_names_are_validated_before_they_touch_the_disk() {
        for ok in ["r0", "f12", "c3", "b0"] {
            assert!(valid_resource_id(ok), "{ok}");
        }
        for bad in ["", "r", "x1", "r-1", "r1.png", "../r1", "r1/", "R1", "r1234567", "doc", "manifest"] {
            assert!(!valid_resource_id(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_wipe_hides_html_and_tiles_even_after_unlock_and_index_rebuild() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let key = crate::vault::tests::FixedKey([7; crate::vault::KEY_LEN]);
        for (locked, restart) in [(true, false), (false, false), (true, true), (false, true)] {
            if restart && !cfg!(target_os = "macos") { continue; }
            let (original, dir) = store();
            save(&original, "old");
            assert!(publish(&original, "old", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap());
            let prior = eligible(&original, "old").unwrap();
            drop(original);
            let vault = if locked { Vault::memory_only() } else { Vault::open(&key) };
            let s = Store::open(&dir, vault.clone()).unwrap();
            let old = dir.join("old");
            for path in [&dir, &old] { fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap(); }
            let (_, cleared) = s.wipe_checked();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(!cleared && old.join(DOC_FILE).is_file() && old.join("t0").is_file());
            let s = if restart {
                drop(s);
                Store::open(&dir, vault.clone()).unwrap()
            } else { s };
            save(&s, "new");
            assert!(publish(&s, "new", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap());
            if locked {
                assert!(vault.retry(&key));
                assert_eq!(s.unlock().unwrap(), 1);
            }
            fs::set_permissions(&old, fs::Permissions::from_mode(0o700)).unwrap();
            let visible = (s.meta("old").is_some(), document(&s, "old", &prior).is_some(), resource(&s, "old", &prior, "r0").is_some(), s.file("old", "t0").is_some());
            let new = eligible(&s, "new").expect("new HTML package after wipe");
            assert!(document(&s, "new", &new).is_some() && resource(&s, "new", &new, "r0").is_some());
            assert_eq!(s.file("new", "t0"), Some(vec![1, 2, 3]));
            let retried = s.wipe_checked();
            let removed = !old.exists();
            let _ = fs::remove_dir_all(&dir);
            assert_eq!(visible, (false, false, false, false), "locked={locked}, restart={restart}: index, document, resource, tile");
            assert_eq!(retried, (1, true));
            assert!(removed);
        }
    }

    #[test]
    fn deleting_the_copy_deletes_its_html_package() {
        let (s, dir) = store();
        save(&s, "c1");
        publish(&s, "c1", accepted(sanitized(), env(), metrics(), Timings::default())).unwrap();
        assert!(dir.join("c1").join(DOC_FILE).exists());
        s.delete("c1");
        assert!(!dir.join("c1").exists() && manifest(&s, "c1").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
