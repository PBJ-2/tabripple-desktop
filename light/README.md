# TabRipple Light

탭을 열지 않고 페이지를 읽는 가벼운 엔진입니다. 에이전트의 `web_read` 도구(`../agent`)가 쓰고, 사용자의 브라우저 탭과는 상관없습니다.
읽기 엔진은 웹 표준을 근거로 직접 만든 TabRipple 자체 코드입니다.
License: Apache-2.0 (see `LICENSE-APACHE`). The design notes and phase records of the engine are not part of this repository.
쓰는 외부 라이브러리와 그 라이선스는 `../agent/THIRD_PARTY_NOTICES.md`의 "Light engine third-party components"에 있습니다.

```
light/
  engine/model      tabripple-read-model: 세대 키 arena DOM, html5ever 연결부, 선택자, 본문·링크·의미 구조 추출
  engine/session    tabripple-read-session: deno_core(V8) 위의 JS 환경, 작업 스케줄러, 문서·스크립트·fetch 로더, 시작 스냅샷
  engine/guard      tabripple-fetch-guard: 부모(중개자) 전용 주소 분류·검증한 주소로만 연결·프록시 경로·TLS·크기 제한
  engine/cookies    tabripple-cookie-state: 메모리 쿠키 항아리(RFC 6265 계열)와 사이트 판정
  helper/           tabripple-light: 표준 입출력 JSON-RPC 헬퍼(프로토콜, 샌드박스, 한도, 중개자 통로, 결과 포장)
  broker/           tabripple-light-broker: 부모 프로세스의 가져오기 중개자(요청 검사, 쿠키, 전송)
  vendor/html5ever  html5ever 0.39.0 복사본(MIT OR Apache-2.0, 라이선스 파일 그대로). 고친 곳은 vendor/html5ever/TABRIPPLE-PATCH.md
  vendor/deno_core  deno_core 0.412.0 복사본(MIT). 고친 곳은 vendor/deno_core/TABRIPPLE-PATCH.md
```

html5ever는 crates.io 판이 아니라 `vendor/html5ever`의 복사본을 씁니다(루트 `Cargo.toml`의 `[patch.crates-io]`, 워크스페이스 멤버가 아님).
`src/tokenizer/mod.rs` 한 파일만 고쳤습니다. 속성 중복 검사를 O(1) 집합 조회로 바꿨고(원래는 속성마다 앞선 속성을 모두 비교해 한 태그에 속성이 16만 개면 25초가 걸렸다),
태그당 속성 수·속성 바이트 한도를 토크나이저가 직접 지킵니다(기본값은 무제한이라 한도를 정하지 않으면 동작이 같습니다).
자체 엔진의 파서(`engine/model/src/parse.rs`)는 이 한도를 켜 두고, 한도를 넘으면 파싱을 멈춥니다. 입력을 미리 훑어 태그를 흉내 내는 방식은 쓰지 않습니다.
deno_core 복사본은 `import.meta.url`을 모듈 이름과 따로 정할 수 있게 로더 훅 하나를 더했습니다.

## 빌드

```sh
cd light
cargo build --release -p tabripple-light   # ../target/release/tabripple-light (약 68MB, desktop/target을 함께 쓴다)
cargo test --workspace                     # 629개(2026-11-20): 문서 모델·세션·보호막·쿠키·중개자·도구의 단위·통합 시험,
                                           # 헬퍼 단위 16, 헬퍼 통합 22(샌드박스·네트워크 없음·쿠키가 헬퍼에 없음·한도·정책·프록시·HTTPS 터널·적대적 메타데이터),
                                           # 실행 파일에 시작 스냅샷이 담겼는지 1
```

V8은 직접 컴파일하지 않습니다. `v8` 크레이트(deno_core 0.412가 끌어옴)가 빌드 때 미리 컴파일된 정적 라이브러리(`librusty_v8`, 약 140MB)를 받아 링크합니다.
첫 빌드는 이 다운로드와 의존성 컴파일로 몇 분, 이후는 몇 초에서 수십 초입니다. 헬퍼의 빌드 스크립트(`helper/build.rs`)가 세션 크레이트로 V8 시작 스냅샷(약 1.8MB)을 만들어
실행 파일 안에 넣습니다. `tabripple-light --version`이 스냅샷 크기와 쓸 수 있는지를 알려 줍니다.
앱 번들은 `../app/build.sh`가 헬퍼를 함께 빌드해 `Contents/MacOS/tabripple-light`로 넣습니다.

## 프로토콜(표준 입출력, 한 줄에 JSON 하나)

```
{"id":1,"method":"read","params":{"url":"https://…","allow_private_network":false,"timeout_ms":20000,"max_chars":20000,"snapshot":true}}
{"id":1,"ok":true,"result":{"engine":"light","final_url":…,"status":200,"title":…,"text":…,"links":[…],"snapshot":…,"peak_footprint_mb":…}}
{"id":1,"ok":false,"error":{"kind":"timeout|memory|network|policy|invalid|internal","message":…}}
```

메서드: `ping`, `read`, `selfcheck`(샌드박스가 막아야 하는 일을 직접 시도해 결과를 돌려줌), `shutdown`. `tabripple-light --max-mb N`으로 메모리 상한을 고릅니다(기본 768MB).
`read`에는 쿠키 칸이 없습니다(모르는 칸이 오면 `invalid`). `--broker`로 띄우면 부모가 물려준 fd 3·4가 가져오기 중개자 통로입니다. 없으면 아무것도 가져오지 못합니다.
개발 진단 옵션 `--debug`(완료 사유·스크립트 오류·console을 `debug` 칸에 싣는다), `--eval JS`·`--eval2 JS`·`--wait-ms N`(읽은 문서에서 식을 계산한다),
`--no-snapshot`(시작 스냅샷 없이 시작한다)은 에이전트가 넘기지 않습니다.

### 가져오기 중개자 통로(fd 3·4, `broker/src/wire.rs`, 버전 1)

틀 하나는 `[머리 길이 u32 BE][본문 길이 u32 BE][머리 JSON][본문 바이트]`입니다. 헬퍼는 fd 4에 요청을 쓰고 fd 3에서 답을 읽습니다. 요청은 한 걸음씩입니다(리다이렉트는 따라가지 않고 돌려준다).

```
요청 {"v":1,"id":7,"method":"GET","url":"https://…","headers":[["accept","text/html"]],"credentials":true,"timeout_ms":30000} + 본문
답   {"v":1,"id":7,"status":200,"headers":[["content-type","text/html"]]} + 본문      실패면 {"v":1,"id":7,"status":0,"headers":[],"error":"…"}
```

상한: 요청 머리 64 KiB·본문 1 MiB, 주소 8 KiB, 헤더 64개(이름 128 B, 값 8 KiB), 답 머리 256 KiB·본문 32 MiB.
틀이 깨지면(길이 초과, JSON이 아님, 모르는 칸, 다른 버전, 진행 중인 번호를 다시 씀) 중개자는 통로를 닫습니다. 칸 하나가 틀린 요청(메서드, 주소, 헤더)은 그 요청만 거절합니다.
헬퍼 쪽 adapter(`helper/src/port.rs`)도 답의 버전·번호·중복을 검사하고, 처리 중인 요청 수와 받은 바이트에 한도를 둡니다.

## 안전

- **프로세스 분리**: 페이지의 스크립트는 이 헬퍼 안에서만 돕니다. 에이전트는 요청마다 헬퍼를 새로 띄우고 끝나면 끝냅니다(상태가 요청 사이에 남지 않습니다).
- **네트워크는 부모의 중개자만**: 헬퍼에는 네트워크가 전혀 없습니다(샌드박스가 IP·유닉스 소켓 연결, 이름 풀이, 네트워크를 대신해 줄 시스템 서비스를 모두 막습니다).
  세션의 모든 요청(문서, 리다이렉트 한 걸음마다, 하위 자원·모듈, 페이지의 fetch·XHR·CORS 사전 요청)은 `FetchPort` 하나를 거쳐 fd 4로 부모(에이전트)의
  가져오기 중개자(`broker/`)에게 갑니다. 중개자는 헬퍼를 적대적이라고 보고 검사합니다: http·https만, 사용자 정보가 든 주소 금지, 메서드 허용 목록(TRACE·CONNECT 없음),
  헤더 검사(연결·길이·호스트·프록시 헤더는 우리가 정한다), 사설망·루프백·링크 로컬·메타데이터 IP와 로컬 이름 차단, 이름을 풀어 나온 주소를 검사한 뒤 **바로 그 주소로** 연결(재바인딩 방지).
  리다이렉트는 따라가지 않고 돌려주므로 다음 걸음도 같은 검사를 다시 받습니다. CORS·origin·credentials 판단은 세션이 하고, 막는 책임은 중개자에 있습니다.
- **중개자 한도**(읽기 한 번): 요청 400개, 동시 8개(넘으면 다음 요청을 읽지 않고 기다린다), 요청 하나 30초, 응답 하나 32 MiB(풀어낸 뒤), 응답 합계 128 MiB,
  세션 시간(탐색 제한 + 가라앉기 + 정리 여유)이 지나면 새 요청을 거절합니다.
- **macOS 샌드박스**(`sandbox_init`, 시작할 때 한 번): 네트워크 전부, 파일 읽기·쓰기, 프로세스 실행·분기, 들어오는 연결, 유닉스 소켓 연결(에이전트 제어 소켓 `agent.sock`, 이름 풀이 데몬, Docker 등),
  다른 프로세스의 POSIX 공유 메모리를 모두 거부합니다. 이미 열린 표준 입출력과 중개자 파이프만 씁니다. V8 시작 스냅샷도 실행 파일 안의 바이트라 파일 권한이 늘지 않습니다.
  `selfcheck`와 통합 시험이 증거입니다(127.0.0.1·공개 IP TCP 연결, UDP DNS 질의, 이름 풀이, 이름 풀이 데몬 소켓, 유닉스 소켓이 "허용되지 않음"으로 막히는 것과, 샌드박스를 끈 대조군은 닿는 것을 함께 본다).
- **한도**: 요청마다 시간(탐색 제한 + 가라앉기 + 3초)과 메모리(phys_footprint) 감시 스레드가 있고, 넘으면 오류 한 줄을 쓰고 프로세스가 스스로 끝납니다(종료 코드 124/137). 부모(에이전트)도 시간과 메모리를 바깥에서 한 번 더 지킵니다.
- **쿠키**: 에이전트가 브라우저에서 이 주소에 보낼 쿠키만 골라 **중개자에게** 줍니다. 쿠키 값은 헬퍼에 건너가지 않습니다. 세션이 쿠키를 실을 요청이라고 알리면(`credentials`) 중개자가
  자기 항아리에서 골라 붙이고(도메인·경로·secure·SameSite), 응답의 Set-Cookie도 중개자 항아리에만 넣습니다(헬퍼에 넘기지 않는다). 항아리는 읽기 하나가 끝나면 버리고 사용자 프로필에 되돌려 쓰지 않습니다.
  그래서 페이지 스크립트의 `document.cookie`에는 사용자 쿠키와 서버가 심은 쿠키가 보이지 않고, 스크립트가 직접 만든 쿠키만 보입니다(이 쿠키는 요청에 같이 가지만 이름이 겹치면 사용자 쿠키가 이긴다).
- **사설망**: 사용자가 로컬 주소를 직접 열라고 한 경우에만 엽니다(중개자 설정이 정하고, 헬퍼가 허용한다고 해도 따르지 않는다). 공개 페이지의 스크립트는 사설망 주소로 나갈 수 없습니다(리다이렉트 포함).
- **프록시**: 프록시 설정은 에이전트 프로세스의 환경을 중개자가 씁니다(헬퍼에는 프록시 주소·인증도 넘기지 않는다). 지원하는 프록시는 평문 HTTP 프록시(`HTTP_PROXY`·`HTTPS_PROXY`·`ALL_PROXY`, `NO_PROXY`)뿐입니다.
  프록시에 이름을 넘기면 프록시가 이름을 다시 풀어 우리가 확인한 주소와 다른 곳(분리 DNS·재바인딩: 메타데이터 IP, LAN)에 닿을 수 있으므로, 보호막(`engine/guard`)은 호스트를 로컬에서 풀어
  한 주소라도 공개 주소가 아니면 막고(`addr.rs`의 분류: IANA 특수 목적 주소, `localhost.`·`*.localhost`·`*.local`·`*.internal`·점 없는 이름, 풀리지 않는 이름), 통과한 주소로만 보냅니다.
  HTTPS는 프록시에 `CONNECT <확인한 IP>:<포트>`로 터널을 열고 그 위에서 원래 호스트 이름으로 SNI·인증서 검증을 합니다. HTTP는 `GET http://<확인한 IP>:<포트>/경로`에 `Host: <원래 이름>`을 싣습니다.
  프록시 인증은 프록시 주소의 `user:pass`(Basic)를 쓰고 로그에 남기지 않습니다. 못 박을 수 없는 요청은 이름을 프록시에 넘기는 쪽으로 물러서지 않고 거부합니다: SOCKS·`https://` 프록시, 해석할 수 없는 프록시 주소.
  사용자가 사설망을 직접 열라고 한 경우는 확인할 대상이 없어 이름을 그대로 프록시에 넘깁니다. 한계: 프록시 자체와 그 너머의 네트워크는 믿는 대상입니다(프록시가 IP 목적지를 내부 주소로 다시 돌리는 것은 막지 못한다).
  연결 재사용은 같은 스킴·원래 이름·포트·프록시 신원·고정 IP일 때만 하고, 요청마다 이름을 새로 풀어 검사한 답에 그 IP가 있을 때만 꺼내 씁니다(`pool.rs`).
- **응답 크기**: 제목 300자, 링크 글 200자, 링크 주소 2,000자(넘으면 그 링크를 뺀다), 오류 메시지 2,000자, 응답 한 줄 3 MiB(넘으면 링크·스냅샷·본문 순으로 줄인다).
  에이전트는 헬퍼의 한 줄을 4 MiB까지만 읽고 넘으면 헬퍼를 죽입니다.
- **정직한 신원**: 사용자 에이전트는 `TabRippleLight`, `navigator.webdriver`는 true입니다. 봇 탐지 회피 기능은 없습니다.
- **헬퍼가 뚫렸을 때 남는 것**: 페이지 스크립트가 할 수 있는 것과 같습니다. 중개자를 통해 공개 주소에 요청을 보낼 수 있고(위 한도 안), 그래서 이 읽기에서 사용자 쿠키로 열린
  같은 사이트의 응답 내용(쿠키 값이 아니라 페이지 내용)을 읽어 공개 주소로 보낼 수 있습니다. 서버가 요청 헤더를 본문에 되돌려 주면 그 쿠키 값도 그렇습니다. 쿠키 값 자체, 사설망·localhost,
  파일, 에이전트 제어 소켓, 다른 읽기의 상태에는 닿지 못합니다.

## 한계

레이아웃·그리기가 없어 숨긴 글(CSS로 가린 것)을 완전히 가려내지 못하고 스크린샷도 찍지 못합니다. iframe 안의 문서와 IndexedDB는 지원하지 않습니다(DESIGN 2.2).
캔버스·WebGL·무거운 싱글 페이지 앱, 봇 방어가 있는 사이트는 탭(`open`)이 필요합니다.
settle(load 뒤 가라앉기)을 일찍 끝내는 규칙 때문에 놓칠 수 있는 경우는 DESIGN 3.3에 있습니다.
