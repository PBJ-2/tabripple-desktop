// 스크립트 요소의 실행 연결: 동적으로 삽입된 스크립트의 준비, 고전 스크립트 실행(currentScript·load 이벤트), 오류 보고.
// 근거: WHATWG HTML 4.12.1.1~4.12.1.3(prepare the script element, execute the script element, 실행 뒤 load·error 이벤트),
// 8.1.5.? "report the exception". 어떤 스크립트를 언제 실행할지는 Rust 로더가 정하고, 이 파일은 JS 쪽 동작(전역 스크립트 실행·이벤트)만 한다.
import { op_tl_take_scripts, op_tl_script_prepare, op_tl_script_prepare_parsed, op_tl_doc_write_resume, op_tl_text_content, op_tl_doc_url } from "ext:core/ops";
import { core } from "ext:core/mod.js";
import { Event, fireTrusted, reportError } from "ext:tl/01_events.js";
import { ROOT, wrap, setScriptHook, setWriteHook } from "ext:tl/03_registry.js";
import { setCurrentScript } from "ext:tl/04_nodes.js";
import { scan } from "ext:tl/14_custom.js";
import { postTask } from "ext:tl/08_navigation.js";

let current = null;
function setCurrent(el) {
  current = el;
  setCurrentScript(el);
}

/**
 * 고전 스크립트를 전역 범위에서 실행한다(`let`·`const`·`class`가 이후 스크립트에 보이는 "script" 평가이므로 간접 eval이 아니라 evalContext를 쓴다).
 * 예외는 창의 error 이벤트로 보고하고 던지지 않는다. `h`가 요소 핸들이면 그 요소가 currentScript가 된다.
 * 외부 스크립트는 끝나면(예외가 났어도) 요소에 load 이벤트를 보낸다.
 */
function execScript(h, text, url, external) {
  // 파서가 지금까지 만든 custom element 후보를 먼저 upgrade한다(스크립트가 그것을 만지기 전에)
  scan(wrap(ROOT));
  const el = h >= 0 ? wrap(h) : null;
  const prev = current;
  setCurrent(el);
  try {
    const r = core.evalContext(text, url);
    if (r[1] !== null) reportError(r[1].thrown);
  } catch (e) {
    reportError(e);
  } finally {
    setCurrent(prev);
  }
  if (external !== 0 && el !== null) fireTrusted(el, new Event("load"));
}

/** 스크립트 요소에 load·error 이벤트를 보낸다(가져오기 결과). */
function scriptEvent(h, type) {
  const el = wrap(h);
  if (el !== null) fireTrusted(el, new Event(type));
}

/** Rust가 만든 오류(모듈 로딩 실패 등)를 창의 error 이벤트로 보고한다. */
function reportMessage(msg) {
  reportError(new Error(msg));
}

/** 동적 삽입으로 큐에 든 스크립트를 준비한다. 고전 인라인은 삽입 호출 안에서 곧바로 실행된다(HTML "execute the script element"). */
function prepareQueued() {
  for (const h of op_tl_take_scripts()) {
    const code = op_tl_script_prepare(h);
    if (code === 0 || code === 2) continue; // 2: 외부·모듈 스크립트는 Rust 로더가 이어받는다
    if (code === 1) {
      execScript(h, op_tl_text_content(h), op_tl_doc_url(), 0);
    } else if (code === 3) {
      // 빈 src·해석할 수 없는 주소: error 이벤트는 task로 보낸다
      postTask(() => scriptEvent(h, "error"));
    }
  }
}
setScriptHook(prepareQueued);

/**
 * `document.write`한 글자를 파서가 재진입해 처리하다 멈춘 스크립트를 차례로 준비·실행한다(HTML "script end tag" 처리: script nesting level이 1 이상).
 * 고전 인라인은 `write()`가 돌아오기 전에 여기서 실행한다. 파서를 막는 외부 스크립트는 중첩된 파서가 멈추고(pause flag) 쓴 글자의 나머지를 로더가
 * 그 스크립트가 끝난 뒤 이어서 파싱하므로 여기서는 더 읽지 않는다.
 */
function runWrittenScripts() {
  for (;;) {
    const h = op_tl_doc_write_resume();
    if (h < 0) return;
    const code = op_tl_script_prepare_parsed(h);
    if (code === 1) {
      execScript(h, op_tl_text_content(h), op_tl_doc_url(), 0);
    } else if (code === 3) {
      scriptEvent(h, "error");
    } else if (code === 4) {
      return;
    }
  }
}
setWriteHook(runWrittenScripts);

export { execScript, scriptEvent, reportMessage };
