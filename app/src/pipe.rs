//! `--remote-debugging-pipe`용 파이프. 크로미움은 브라우저 프로세스의 fd 3에서 CDP 명령을 읽고 fd 4로 응답을 쓴다.
//! CEF를 초기화하기 전에 파이프 두 개를 만들어 크로미움 쪽 끝을 fd 3·4에 걸고, 우리 쪽 끝은 컨트롤러에 넘긴다.

use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::sync::atomic::AtomicBool;

/// 파이프를 fd 3·4에 걸었는가. 걸렸을 때만 `--remote-debugging-pipe`를 켠다(안 걸렸는데 켜면 크로미움이 곧 종료한다).
pub static INSTALLED: AtomicBool = AtomicBool::new(false);

const CHROMIUM_READ_FD: RawFd = 3;
const CHROMIUM_WRITE_FD: RawFd = 4;
/// 새 파이프를 이 번호 위로 옮겨 두고 작업한다. `pipe()`가 3·4를 돌려줘도 서로 덮어쓰지 않게 하려는 것이다.
const SCRATCH_FD_MIN: RawFd = 100;

/// 우리 쪽 끝. `reader`는 크로미움의 응답·이벤트, `writer`는 우리가 보내는 명령이다.
pub struct Ends {
    pub reader: File,
    pub writer: File,
}

fn os_err() -> io::Error {
    io::Error::last_os_error()
}

fn pipe() -> io::Result<(RawFd, RawFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds`는 정수 두 개짜리 버퍼다.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(os_err());
    }
    Ok((fds[0], fds[1]))
}

/// fd를 `SCRATCH_FD_MIN` 위로 복사하고(exec 때 닫힘) 원래 fd는 닫는다.
fn lift(fd: RawFd) -> io::Result<RawFd> {
    // SAFETY: 우리가 방금 만든 fd만 넘긴다.
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, SCRATCH_FD_MIN) };
    let err = os_err();
    unsafe { libc::close(fd) };
    if moved < 0 { Err(err) } else { Ok(moved) }
}

/// `from`을 `to`로 옮기고 exec 때 닫히게 한다(`dup2`는 새 fd의 FD_CLOEXEC를 지운다).
///
/// 크로미움은 `--remote-debugging-pipe`의 fd 3·4를 브라우저 프로세스 안에서만 읽고 쓴다
/// (`content/browser/devtools/devtools_agent_host_impl.cc`의 `StartRemoteDebuggingPipeHandler`가 `kReadFD`·`kWriteFD`를 그대로 연다).
/// 크로미움이 띄우는 헬퍼는 `POSIX_SPAWN_CLOEXEC_DEFAULT`로 명시한 fd만 받으므로(`base/process/launch_mac.cc`) 이 fd들이 넘어가지 않는다.
/// 반면 우리가 띄우는 자식(가벼운 읽기 엔진 `tabripple-light` 등, std·tokio `Command`)은 FD_CLOEXEC가 없는 fd를 모두 물려받아,
/// 자식이 fd 4에 가짜 CDP 이벤트를 쓰거나 fd 3으로 브라우저에 명령을 보낼 수 있었다. 그래서 exec 때 닫히게 둔다.
fn dup_onto(from: RawFd, to: RawFd) -> io::Result<()> {
    // SAFETY: `from`은 우리가 가진 fd다. `to`에 이미 열린 fd가 있으면 닫히고 대체된다.
    let ok = unsafe { libc::dup2(from, to) } >= 0;
    let err = os_err();
    unsafe { libc::close(from) };
    if !ok {
        return Err(err);
    }
    // SAFETY: 방금 dup2로 만든 fd다.
    if unsafe { libc::fcntl(to, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        let err = os_err();
        unsafe { libc::close(to) };
        return Err(err);
    }
    Ok(())
}

/// 크로미움 쪽 끝을 `read_target`(명령 읽기)·`write_target`(응답 쓰기)에 건다. 우리 쪽 끝과 크로미움 쪽 끝 모두 exec 때 닫힌다.
fn install_onto(read_target: RawFd, write_target: RawFd) -> io::Result<Ends> {
    let (cmd_r, cmd_w) = pipe()?;
    let (evt_r, evt_w) = pipe()?;
    let (cmd_r, cmd_w, evt_r, evt_w) = (lift(cmd_r)?, lift(cmd_w)?, lift(evt_r)?, lift(evt_w)?);
    dup_onto(cmd_r, read_target)?;
    dup_onto(evt_w, write_target)?;
    // SAFETY: 위에서 만든 우리 쪽 끝이고, 이 함수가 유일한 소유자다.
    Ok(Ends { reader: unsafe { File::from_raw_fd(evt_r) }, writer: unsafe { File::from_raw_fd(cmd_w) } })
}

/// fd 3·4에 건다. 브라우저 프로세스에서 CEF 초기화 전에 한 번만 부른다.
/// 헬퍼 프로세스는 번들 헬퍼 실행 파일이 따로 있어 이 코드를 지나지 않는다. fd 3·4는 FD_CLOEXEC라 어떤 자식에게도 넘어가지 않는다(`dup_onto`).
pub fn install() -> io::Result<Ends> {
    install_onto(CHROMIUM_READ_FD, CHROMIUM_WRITE_FD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn flags(fd: RawFd) -> i32 {
        // SAFETY: 테스트가 연 fd만 묻는다.
        unsafe { libc::fcntl(fd, libc::F_GETFD) }
    }

    #[test]
    fn bytes_flow_both_ways_through_the_chromium_side_fds() {
        let (r, w) = (200, 201);
        let mut ends = install_onto(r, w).unwrap();
        // 크로미움 쪽: r에서 읽고 w로 쓴다
        let mut chromium_in = unsafe { File::from_raw_fd(r) };
        let mut chromium_out = unsafe { File::from_raw_fd(w) };
        ends.writer.write_all(b"cmd\0").unwrap();
        let mut got = [0u8; 4];
        chromium_in.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"cmd\0");
        chromium_out.write_all(b"evt\0").unwrap();
        ends.reader.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"evt\0");
    }

    #[test]
    fn every_pipe_end_is_closed_on_exec() {
        use std::os::fd::AsRawFd;
        let (r, w) = (202, 203);
        let ends = install_onto(r, w).unwrap();
        assert_ne!(flags(r) & libc::FD_CLOEXEC, 0);
        assert_ne!(flags(w) & libc::FD_CLOEXEC, 0);
        assert_ne!(flags(ends.reader.as_raw_fd()) & libc::FD_CLOEXEC, 0);
        assert_ne!(flags(ends.writer.as_raw_fd()) & libc::FD_CLOEXEC, 0);
        unsafe {
            libc::close(r);
            libc::close(w);
        }
    }

    /// 실제 번호(fd 3·4)로: 이 시험 실행 파일을 새 프로세스로 다시 띄워 그 안에서 `install()`을 부르고 자식을 띄워 본다.
    #[test]
    fn real_fds_3_and_4_do_not_reach_spawned_children() {
        const ROLE: &str = "TABRIPPLE_PIPE_TEST_CHILD";
        if std::env::var_os(ROLE).is_some() {
            // 다시 띄운 쪽: fd 3·4에 걸고, 자식 셸이 둘 중 하나라도 보면 실패로 끝난다
            let _ends = install().unwrap();
            let seen = std::process::Command::new("/bin/sh").arg("-c").arg("exec 2>/dev/null; : >&3 || : >&4").status().unwrap().success();
            std::process::exit(if seen { 3 } else { 0 });
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "pipe::tests::real_fds_3_and_4_do_not_reach_spawned_children", "--nocapture", "--test-threads=1"])
            .env(ROLE, "1")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "child saw fd 3 or 4: {}", String::from_utf8_lossy(&out.stdout));
    }

    /// 앱이 띄우는 자식(가벼운 읽기 엔진처럼 `Command`로 띄우는 것)이 크로미움 쪽 끝을 물려받지 못한다.
    /// 실제 fd 3·4는 시험 실행기가 쓰고 있을 수 있어 같은 함수로 다른 번호에 걸어 본다. 대조로, 같은 자식이 일부러 남긴 fd는 본다.
    #[test]
    fn spawned_children_do_not_inherit_the_cdp_pipe() {
        let (r, w) = (204, 205);
        let _ends = install_onto(r, w).unwrap();
        let probe = |fd: RawFd| {
            // fd가 열려 있으면 `>&fd`가 성공한다
            std::process::Command::new("/bin/sh").arg("-c").arg(format!("exec 2>/dev/null; : >&{fd}")).status().unwrap().success()
        };
        assert!(!probe(r), "child inherited the command pipe");
        assert!(!probe(w), "child inherited the event pipe");
        // 대조: FD_CLOEXEC를 지운 fd는 자식에게 보인다(검사가 실제로 fd를 본다는 확인)
        let control = 206;
        unsafe {
            assert!(libc::dup2(w, control) >= 0);
            assert_eq!(libc::fcntl(control, libc::F_GETFD) & libc::FD_CLOEXEC, 0);
        }
        assert!(probe(control), "control fd should be visible to the child");
        unsafe {
            libc::close(control);
            libc::close(r);
            libc::close(w);
        }
    }
}
