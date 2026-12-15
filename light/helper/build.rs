//! 빌드 스크립트: 읽기 엔진의 V8 시작 스냅샷을 만들어 `OUT_DIR`에 둔다(DESIGN-own-engine.md 3.5).
//! 고정 JS 환경(세션 크레이트의 확장 JS)을 한 번 평가해 V8 힙째 저장한 것이고, 헬퍼 실행 파일이 `include_bytes!`로 안에 담는다. 그래서 읽기마다
//! JS 소스를 파싱·평가하지 않고 이것을 되살려 시작하며, 샌드박스 안에서도 파일을 읽지 않는다.
//! 스냅샷에는 페이지의 데이터·쿠키·저장소가 없다(빈 문서와 `about:blank`로 만든다). 지문(V8 판·기계·JS 소스)도 함께 둬서, 실행할 때 맞지 않으면 쓰지 않는다.
//! 세션 크레이트가 바뀌면 이 스크립트의 빌드 의존이 바뀌어 스크립트가 다시 실행된다.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let data = tabripple_read_session::create_startup_snapshot().unwrap_or_else(|e| panic!("could not build the V8 startup snapshot: {e}"));
    std::fs::write(out.join("tl.snap"), &data).expect("write the startup snapshot");
    std::fs::write(out.join("tl.snap.fingerprint"), tabripple_read_session::startup_snapshot_fingerprint()).expect("write the snapshot fingerprint");
}
