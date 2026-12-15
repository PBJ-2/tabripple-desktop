//! 헬퍼를 띄울 때 fd 3·4: 부모의 fd 3·4에 무엇이 있든(데스크톱 앱에서는 CDP 파이프) 자식의 3·4는 중개자 통로다.
//! 앱은 CDP fd 3·4를 close-on-exec로 두지만(`app/src/pipe.rs`), 여기서는 그 표시가 없는 가장 나쁜 경우를 만들어
//! `HelperPipes::configure`의 `dup2`만으로 자식이 부모의 3·4를 볼 수 없음을 확인한다.
//! 이 파일은 시험 하나만 둔다(프로세스의 fd 3·4를 바꾸므로 다른 시험과 같은 프로세스에서 돌지 않게).
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use tabripple_light_broker::HelperPipes;
use tabripple_light_broker::wire::{HELPER_REPLY_FD, HELPER_REQUEST_FD};

#[test]
fn the_helper_gets_the_broker_pipes_on_fds_3_and_4_whatever_the_parent_holds_there() {
    assert_eq!((HELPER_REPLY_FD, HELPER_REQUEST_FD), (3, 4));
    // 비어 있으면 3·4번을 먼저 차지해 둔다: 아래 파이프들이 3·4번을 받아 미끼를 걸 때 서로 덮이지 않게(자리 차지 fd는 아래 dup2가 바꾼다)
    for _ in 0..2 {
        std::os::fd::IntoRawFd::into_raw_fd(std::fs::File::open("/dev/null").unwrap());
    }
    // 부모의 fd 3(읽기)·4(쓰기)에 미끼 파이프를 건다. dup2는 close-on-exec를 지우므로 그대로 두면 자식에게 넘어간다
    let (decoy_in_r, mut decoy_in_w) = std::io::pipe().unwrap();
    let (mut decoy_out_r, decoy_out_w) = std::io::pipe().unwrap();
    // 파이프가 이미 3·4번을 받았을 수 있다: 높은 번호로 옮겨 원본을 닫은 뒤 3·4에 건다
    // SAFETY: 이 시험 프로세스의 fd 3·4와 방금 만든 사본만 다룬다(이 파일에는 다른 시험이 없다)
    unsafe {
        let in_hi = libc::fcntl(decoy_in_r.as_raw_fd(), libc::F_DUPFD, 20);
        let out_hi = libc::fcntl(decoy_out_w.as_raw_fd(), libc::F_DUPFD, 20);
        assert!(in_hi >= 20 && out_hi >= 20);
        drop(decoy_in_r);
        drop(decoy_out_w);
        assert_eq!(libc::dup2(in_hi, 3), 3);
        assert_eq!(libc::dup2(out_hi, 4), 4);
        libc::close(in_hi);
        libc::close(out_hi);
        assert_eq!(libc::fcntl(3, libc::F_GETFD) & libc::FD_CLOEXEC, 0);
        assert_eq!(libc::fcntl(4, libc::F_GETFD) & libc::FD_CLOEXEC, 0);
    }
    decoy_in_w.write_all(b"DECOY\n").unwrap();

    let pipes = HelperPipes::new().unwrap();
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(["-c", "IFS= read -r line <&3; printf 'helper got %s\\n' \"$line\" >&4"]);
    pipes.configure(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let (request_read, reply_write) = pipes.into_parent();
    let mut reply = std::fs::File::from(reply_write);
    reply.write_all(b"BROKER\n").unwrap();
    drop(reply);
    assert!(child.wait().unwrap().success());

    let mut got = String::new();
    std::fs::File::from(request_read).read_to_string(&mut got).unwrap();
    assert_eq!(got, "helper got BROKER\n", "the helper's fds 3/4 were not the broker pipes");
    // 부모의 fd 4(미끼)에는 아무것도 오지 않았다
    // SAFETY: 위에서 건 미끼 fd를 닫는다
    unsafe {
        libc::close(3);
        libc::close(4);
    }
    let mut leaked = String::new();
    decoy_out_r.read_to_string(&mut leaked).unwrap();
    assert!(leaked.is_empty(), "the helper wrote to the parent's fd 4: {leaked:?}");
}
