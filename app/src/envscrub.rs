//! 환경 변수 하나를 값까지 지운다. `unsetenv`만 하면 변수가 환경 목록에서 빠질 뿐 프로세스가 시작할 때의 문자열(`ps eww`가 읽는 스택의 환경 영역)은 그대로 남으므로,
//! 값이 든 메모리를 먼저 0으로 덮어쓴 뒤 지운다. 앱(`main.rs`)과 헬퍼(`bin/helper.rs`)가 함께 쓴다.

use std::ffi::{CStr, c_char, c_int};

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *mut c_char;
    fn unsetenv(name: *const c_char) -> c_int;
}

/// `name`의 값을 0으로 덮어쓰고 환경에서 뺀다. 없으면 아무것도 하지 않는다. 지웠으면 true.
///
/// # Safety
/// 다른 스레드가 환경을 읽거나 쓰는 중이면 안 된다: 헬퍼는 `main`의 맨 처음(스레드가 생기기 전)에, 앱은 환경을 읽는 스레드가 정해진 자리에서만 부른다.
pub unsafe fn scrub(name: &CStr) -> bool {
    // SAFETY: 호출하는 쪽이 환경에 동시에 접근하는 스레드가 없음을 보장한다. `getenv`가 준 포인터는 NUL로 끝나는 환경 문자열이다.
    unsafe {
        let value = getenv(name.as_ptr());
        if value.is_null() {
            return false;
        }
        let mut p = value;
        while *p != 0 {
            // 컴파일러가 덮어쓰기를 없애지 못하게 volatile로 쓴다
            std::ptr::write_volatile(p, 0);
            p = p.add(1);
        }
        unsetenv(name.as_ptr());
    }
    true
}
