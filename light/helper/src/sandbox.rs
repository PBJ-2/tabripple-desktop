//! macOS 샌드박스: 시작할 때 한 번 걸고, 한 번 걸면 풀 수 없다(`sandbox_init`, 시트벨트).
//!
//! 허용하는 것: 난수·`/dev/null`, 이 프로세스 자신의 정보, 이미 열려 있는 표준 입출력과 가져오기 중개자 통로(fd 3·4).
//! 막는 것: 네트워크 전부(나가는 IP 연결, 이름 풀이와 그 데몬 소켓, 유닉스 소켓 연결: 에이전트 제어 소켓 `agent.sock`, Docker 등),
//! 네트워크를 대신 해 줄 수 있는 시스템 서비스(networkd, nsurlsessiond, 이름 풀이·인증서 데몬), 모든 파일 읽기·쓰기
//! (홈 폴더, 키체인, 브라우저 프로필 포함), 프로세스 실행·분기, 들어오는 연결, 다른 프로세스의 POSIX 공유 메모리.
//! 페이지의 자바스크립트가 이 프로세스 안에서 무슨 짓을 하든(V8 취약점으로 코드를 실행해도) 파일·로컬 소켓·네트워크에 직접 닿지 못하고,
//! 바깥과 말하는 길은 부모의 중개자뿐이다(중개자가 사설망·메타데이터 주소를 막고 쿠키를 쥔다).
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
    fn tzset();
}

/// 샌드박스 규칙(SBPL). 기본은 모두 거부하고 필요한 것만 연다.
pub const PROFILE: &str = r#"
(version 1)
(deny default)
; 헬퍼가 막힌 일을 시도해도 시스템 로그에 소음을 남기지 않는다
(deny file-read* file-write* process-exec* process-fork network* system-socket (with no-log))

; 네트워크는 하나도 열지 않는다(network-outbound·network-bind·network-inbound 모두 기본 거부).
; 페이지·하위 자원·fetch는 모두 fd 3·4의 파이프로 부모의 가져오기 중개자에게 간다. 이름 풀이도 중개자가 한다.
; 이름 풀이·네트워크 설정·URL 세션·인증서 데몬(dnssd, configd, networkd, nsurlsessiond, trustd)의 mach 서비스도 열지 않는다:
; 그 데몬들이 이 프로세스 대신 네트워크에 나갈 수 있기 때문이다.
(allow mach-lookup
  (global-name "com.apple.logd")
  (global-name "com.apple.system.logger")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.system.opendirectoryd.libinfo"))
(allow sysctl-read)
(allow process-info-pidinfo process-info-rusage (target self))
(allow signal (target self))
; POSIX 공유 메모리는 알림 센터(libnotify)의 것을 읽기만 한다.
; 이름을 가리지 않으면 같은 사용자의 다른 프로세스가 만든 공유 메모리를 읽고 쓸 수 있다.
(allow ipc-posix-shm-read-data ipc-posix-shm-read-metadata (ipc-posix-name "apple.shm.notification_center"))

; 읽기가 꼭 필요한 파일: 난수
(allow file-read*
  (literal "/dev/urandom")
  (literal "/dev/random")
  (literal "/dev/null"))
(allow file-write-data (literal "/dev/null"))
; 이미 열려 있는 표준 입출력과 중개자 통로(파이프)는 그대로 쓴다(새로 여는 것이 아니다)
"#;

/// 샌드박스를 건다. 실패하면 오류 글을 돌려준다(이때 헬퍼는 요청을 받지 않고 끝나야 한다).
pub fn apply() -> Result<(), String> {
    // 시간대 파일은 샌드박스 안에서 못 읽으므로 미리 읽어 둔다(Date가 지역 시간대를 쓰게)
    unsafe { tzset() };
    let profile = CString::new(PROFILE).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { sandbox_init(profile.as_ptr(), 0, &mut err) };
    if rc == 0 {
        return Ok(());
    }
    let msg = if err.is_null() {
        "sandbox_init failed".to_string()
    } else {
        let s = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
        unsafe { sandbox_free_error(err) };
        s
    };
    Err(msg)
}
