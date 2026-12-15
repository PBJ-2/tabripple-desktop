//! 헬퍼 실행 파일에 담긴 V8 시작 스냅샷(DESIGN 3.5): 빌드 스크립트가 만든 스냅샷이 실행 파일 안에 있고 이 기계에서 쓸 수 있다.
//! 읽기에서 실제로 쓰였는지는 세션 크레이트의 `tests/snapshot.rs`가 가린다. 여기서는 지문이 맞지 않아 조용히 평가로 돌아가는 일이 없는지만 본다.
use std::process::Command;

#[test]
fn the_executable_carries_a_startup_snapshot_it_can_use() {
    let out = Command::new(env!("CARGO_BIN_EXE_tabripple-light")).arg("--version").output().expect("run tabripple-light --version");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("tabripple-light ") && text.contains("startup snapshot") && text.contains(", usable)"), "{text}");
    // 스냅샷은 비어 있지 않다(빈 파일이 들어가면 지문만 맞고 쓸 수 없다)
    let bytes: u64 = text.split("startup snapshot ").nth(1).and_then(|s| s.split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(bytes > 100_000, "{text}");
}
