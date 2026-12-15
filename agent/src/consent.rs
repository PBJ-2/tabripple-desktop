//! 사용자에게 묻는 일: 새 클라이언트의 연결(`pairing`)과, 로그인한 내용을 읽은 뒤 다른 사이트로 데이터를 실을 수 있는 동작(`egress`).
//!
//! - 묻는 창은 앱이 그린다(`Approver`, 맥에서는 NSAlert). 이 모듈은 무엇을 물을지(글)와 한 번에 하나씩, 정해진 시간 안에 묻는 일만 한다.
//! - 앱이 `Approver`를 등록하지 않았으면(헤드리스 시험, 다른 엔진) 묻지 못하므로 거부한다.
//! - 대답이 없으면(시간 초과) 그 요청은 거부하되 사용자가 거부한 것으로 기억하지는 않는다: 시간이 지난 확인 창은 거둬들이고(`Approver::dismiss`),
//!   같은 프로그램이 다시 연결하면 다시 묻는다(프로그램마다 1분에 한 번까지). 늦게 온 대답은 버린다. 사용자가 직접 고른 "거부"는 `Answer::No`로 구별한다.
use crate::agent::Agent;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_PROMPT: AtomicU64 = AtomicU64::new(1);

/// 확인 창 하나의 식별자. 앞선 창을 닫는 작업이 다른 창에 영향을 주지 않게 한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptId(u64);

/// 사용자의 대답을 기다리는 최대 시간.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(120);
/// 같은 프로그램에 확인 창을 다시 띄우기까지 최소 간격(확인 창이 쏟아지지 않게).
pub const PROMPT_MIN_GAP: Duration = Duration::from_secs(60);

/// 확인 창의 대기 시간과 재질문 간격. 시험이 짧게 바꾼다(`Agent::set_prompt_timing`).
#[derive(Debug, Clone, Copy)]
pub struct PromptTiming {
    pub timeout: Duration,
    pub min_gap: Duration,
}

impl Default for PromptTiming {
    fn default() -> Self {
        PromptTiming { timeout: ASK_TIMEOUT, min_gap: PROMPT_MIN_GAP }
    }
}

/// 사용자의 대답.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 허용을 골랐다.
    Yes,
    /// 사용자가 거부를 골랐다.
    No,
    /// 사용자가 대답하지 않았다. 거부로 기억하지 않는다.
    NoAnswer,
}

/// 사용자에게 보여 줄 확인 창의 글. `allow`가 허용 단추, `deny`가 거부 단추다.
#[derive(Debug, Clone, PartialEq)]
pub struct Dialog {
    pub title: String,
    pub body: String,
    pub allow: String,
    pub deny: String,
}

/// 앱이 맡는 확인 창.
pub trait Approver: Send + Sync + 'static {
    /// 창을 띄우고 결과를 `done`에 전달한다(어느 스레드에서든). 사용자 응답 없이 닫혔거나 띄우지 못했으면 `NoAnswer`다.
    fn ask(&self, id: PromptId, dialog: Dialog, done: Box<dyn FnOnce(Answer) + Send>);

    /// 더는 기다리지 않는 확인 창을 식별자로 찾아 거둬들인다(어느 스레드에서든). 그 창이 이미 닫혔으면 아무것도 하지 않는다.
    fn dismiss(&self, _id: PromptId) {}
}

/// 프로그램 하나를 사람에게 보여 줄 때의 정보(서명 정보는 `pairing`이 채운다).
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramLabel {
    /// 실행 파일 이름(`claude`, `codex`, `Terminal`).
    pub name: String,
    /// 서명 설명(사람이 읽는 글).
    pub signature: String,
    /// 실행 파일 경로.
    pub path: String,
}

/// 묻는 일의 종류.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// 처음 보는 클라이언트가 제어 소켓에 연결했다. `program`은 연결을 시작한 프로그램, `connector`는 소켓에 직접 붙은 실행 파일(`tabripple`).
    Client { program: ProgramLabel, connector: ProgramLabel },
    /// 잠금 중에 허용 사이트가 아닌 곳으로 데이터를 실을 수 있는 동작. `site`는 목적지의 사이트 이름, `action`은 `privacy::Act`.
    Egress { site: String, action: crate::privacy::Act, program: Option<String> },
}

fn action_ko(a: crate::privacy::Act) -> &'static str {
    use crate::privacy::Act;
    match a {
        Act::Navigate => "데이터가 포함된 주소로 이동",
        Act::Form => "양식 제출",
        Act::Input => "페이지에 텍스트 입력",
        Act::Script => "페이지에서 자바스크립트 실행",
        Act::LightRead => "데이터가 포함된 주소의 페이지 읽기",
    }
}

/// 묻는 글(한국어).
pub fn dialog(req: &Request) -> Dialog {
    match req {
        Request::Client { program, connector } => Dialog {
            title: "새로운 프로그램이 탭리플 제어를 요청합니다".into(),
            body: format!(
                "요청한 프로그램: {} ({})\n연결 도구: {} ({})\n경로: {}\n\n허용하면 이 프로그램이 AI 작업 창에서 웹 페이지를 열고 조작할 수 있습니다. \
                 이 프로그램은 사용자의 탭과 로그인 정보를 탭리플 설정에서 허용한 범위에서만 사용할 수 있습니다.\n\n\
                 직접 실행하지 않은 프로그램이라면 거부해 주세요. 허용은 탭리플 설정 화면이나 터미널의 `tabripple clients revoke` 명령으로 취소할 수 있습니다.",
                program.name, program.signature, connector.name, connector.signature, program.path
            ),
            allow: "허용".into(),
            deny: "거부".into(),
        },
        Request::Egress { site, action, program } => Dialog {
            title: "다른 사이트로 데이터가 전달될 수 있습니다".into(),
            body: format!(
                "AI가 로그인한 사이트의 내용을 읽은 뒤, '내 로그인 상태를 사용할 수 있는 사이트'에 포함되지 않은 {site}에서 다음 동작을 하려고 합니다.\n\n\
                 동작: {}\n{}\n\
                 읽은 내용이 이 사이트로 전달될 수 있습니다. 직접 요청하지 않은 작업이라면 거부해 주세요. \
                 허용하면 데이터 전송 확인 시간이 끝날 때까지 이 사이트에 대해서는 다시 묻지 않습니다.",
                action_ko(*action),
                program.as_ref().map(|p| format!("요청한 프로그램: {p}\n")).unwrap_or_default()
            ),
            allow: "허용".into(),
            deny: "거부".into(),
        },
    }
}

// Hold the dialog slot until dismissal has been requested, including when the caller drops the future.
struct DismissPending<'a>(Option<(&'a dyn Approver, PromptId)>);

impl Drop for DismissPending<'_> {
    fn drop(&mut self) {
        if let Some((approver, id)) = self.0 {
            approver.dismiss(id);
        }
    }
}

impl Agent {
    /// 앱의 확인 창을 등록한다. 등록하지 않으면 새 클라이언트와 잠금 중의 데이터 전달은 모두 거부된다.
    pub fn set_approver(&self, approver: Arc<dyn Approver>) {
        *self.approver.lock().unwrap() = Some(approver);
    }

    pub(crate) fn has_approver(&self) -> bool {
        self.approver.lock().unwrap().is_some()
    }

    /// 확인 창의 대기 시간과 재질문 간격을 바꾼다(시험 전용: 몇 분씩 기다리지 않고 시간 초과를 확인한다).
    pub fn set_prompt_timing(&self, timing: PromptTiming) {
        *self.prompt_timing.lock().unwrap() = timing;
    }

    pub(crate) fn prompt_timing(&self) -> PromptTiming {
        *self.prompt_timing.lock().unwrap()
    }

    /// 사용자에게 묻고 대답을 기다린다. 확인 창은 한 번에 하나만 띄운다(앞의 것이 끝날 때까지 기다린다).
    /// 시간 안에 대답이 없으면 이 창을 거두고 `NoAnswer`를 돌려준다. 사용자가 거부를 골랐을 때만 `No`다.
    pub(crate) async fn ask_answer(&self, req: &Request) -> Answer {
        let Some(approver) = self.approver.lock().unwrap().clone() else { return Answer::NoAnswer };
        let _pause = crate::server::compact::pause_for_approval();
        let _one = self.ask_lock.lock().await;
        let id = PromptId(NEXT_PROMPT.fetch_add(1, Ordering::Relaxed));
        let mut pending = DismissPending(Some((&*approver, id)));
        let (tx, rx) = tokio::sync::oneshot::channel();
        approver.ask(
            id,
            dialog(req),
            Box::new(move |answer| {
                let _ = tx.send(answer);
            }),
        );
        match tokio::time::timeout(self.prompt_timing().timeout, rx).await {
            Ok(Ok(answer)) => {
                pending.0 = None;
                answer
            }
            Ok(Err(_)) | Err(_) => Answer::NoAnswer,
        }
    }

    /// `ask_answer`를 허용(true)과 그 밖(false)으로 줄인 것. 데이터 유출 잠금의 확인처럼 거부와 무응답을 가르지 않는 곳이 쓴다.
    pub(crate) async fn ask(&self, req: &Request) -> bool {
        self.ask_answer(req).await == Answer::Yes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::privacy::Act;

    fn label(name: &str) -> ProgramLabel {
        ProgramLabel { name: name.into(), signature: "서명 없음".into(), path: format!("/usr/local/bin/{name}") }
    }

    #[test]
    fn dialogs_name_the_program_and_label_both_buttons() {
        let d = dialog(&Request::Client { program: label("claude"), connector: label("tabripple") });
        assert!(d.body.contains("claude") && d.body.contains("tabripple") && d.body.contains("/usr/local/bin/claude"));
        assert!(d.body.contains("tabripple clients revoke"));
        assert_eq!((d.allow.as_str(), d.deny.as_str()), ("허용", "거부"));
        let e = dialog(&Request::Egress { site: "evil.test".into(), action: Act::Form, program: Some("claude".into()) });
        assert!(e.body.contains("evil.test") && e.body.contains("양식 제출") && e.body.contains("claude"));
        let e = dialog(&Request::Egress { site: "evil.test".into(), action: Act::Input, program: None });
        assert!(!e.body.contains("요청한 프로그램"));
    }
}
