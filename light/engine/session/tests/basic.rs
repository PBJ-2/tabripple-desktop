mod common;
use common::*;

#[test]
fn bootstrap_and_tree_reads() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "typeof Deno"), "undefined");
    assert_eq!(run(&mut s, "document.title"), "t");
    assert_eq!(run(&mut s, "document.getElementById('a').textContent"), "hello");
    assert_eq!(run(&mut s, "document.body.firstElementChild.id"), "root");
    assert_eq!(run(&mut s, "document.getElementById('a') === document.querySelector('#a')"), "true");
    assert_eq!(run(&mut s, "String(document.querySelectorAll('p').length)"), "2");
    assert_eq!(run(&mut s, "[...document.getElementById('a').classList].join()"), "x,y");
    assert_eq!(run(&mut s, "window === globalThis && window.window === window"), "true");
    assert_eq!(run(&mut s, "location.href"), "https://example.test/dir/page.html?q=1");
}
