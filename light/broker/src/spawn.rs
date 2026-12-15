//! 헬퍼를 띄울 때 가져오기 통로(파이프 두 개)를 물려준다. 헬퍼 쪽 끝은 fd 3(답 읽기)과 fd 4(요청 쓰기)가 된다.
//!
//! 부모 쪽에 남는 헬퍼 쪽 끝은 모두 close-on-exec이다. 동시에 띄우는 다른 프로세스에 새지 않고(새면 헬퍼가 끝나도 통로가 닫히지 않는다),
//! 헬퍼에는 `pre_exec`의 `dup2`로만 건너간다.
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;

use crate::wire::{HELPER_REPLY_FD, HELPER_REQUEST_FD};

pub struct HelperPipes {
    /// 헬퍼가 읽을 답 통로(헬퍼 쪽 끝).
    child_reply_read: OwnedFd,
    /// 헬퍼가 쓸 요청 통로(헬퍼 쪽 끝).
    child_request_write: OwnedFd,
    /// 부모가 읽는 요청 통로.
    parent_request_read: OwnedFd,
    /// 부모가 쓰는 답 통로.
    parent_reply_write: OwnedFd,
}

/// fd를 `min` 이상의 번호로 옮긴다(close-on-exec). 자식에서 3·4로 `dup2`할 때 원본과 겹치지 않게 한다.
fn move_above(fd: OwnedFd, min: RawFd) -> io::Result<OwnedFd> {
    let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

impl HelperPipes {
    pub fn new() -> io::Result<HelperPipes> {
        let (reply_r, reply_w) = io::pipe()?;
        let (req_r, req_w) = io::pipe()?;
        Ok(HelperPipes {
            child_reply_read: move_above(OwnedFd::from(reply_r), 10)?,
            child_request_write: move_above(OwnedFd::from(req_w), 10)?,
            parent_request_read: OwnedFd::from(req_r),
            parent_reply_write: OwnedFd::from(reply_w),
        })
    }

    /// 띄우기 전에 부른다: 자식 안에서 헬퍼 쪽 끝을 fd 3·4로 놓는다(`dup2`는 close-on-exec를 지운다).
    pub fn configure(&self, cmd: &mut std::process::Command) {
        let (reply, request) = (self.child_reply_read.as_raw_fd(), self.child_request_write.as_raw_fd());
        // SAFETY: fork 뒤 exec 전에는 비동기 시그널 안전 함수(dup2)만 부른다
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(reply, HELPER_REPLY_FD) < 0 || libc::dup2(request, HELPER_REQUEST_FD) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// 띄운 뒤에 부른다: 부모에 남은 헬퍼 쪽 끝을 닫고 부모 쪽 끝(요청 읽기, 답 쓰기)을 돌려준다.
    pub fn into_parent(self) -> (OwnedFd, OwnedFd) {
        drop(self.child_reply_read);
        drop(self.child_request_write);
        (self.parent_request_read, self.parent_reply_write)
    }

    /// `into_parent`의 tokio판(런타임 안에서 부른다).
    pub fn into_parent_async(self) -> io::Result<(tokio::net::unix::pipe::Receiver, tokio::net::unix::pipe::Sender)> {
        let (r, w) = self.into_parent();
        Ok((tokio::net::unix::pipe::Receiver::from_owned_fd(r)?, tokio::net::unix::pipe::Sender::from_owned_fd(w)?))
    }
}
