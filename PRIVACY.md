# Privacy and Outbound Network Traffic

This document lists what TabRipple Desktop sends over the network, what it stores on your Mac, and what you can
delete. Every claim points at the source file that implements it. For vulnerability reporting and binary
verification, see [`SECURITY.md`](SECURITY.md).

[English](#privacy-and-outbound-network-traffic) · [한국어 요약](#프라이버시-요약)

## Zero author servers, zero telemetry

- **No developer backend.** TabRipple never contacts a server run by its author. There is no account, no analytics
  and no usage statistics (UMA).
- **No crash report uploads.** The app bundle ships no `crash_reporter.cfg`, so Chromium's crash uploader is not
  active, and `user_experience_metrics.reporting_enabled` is forced to `false`.
- **No device sync in the public alpha.** The `device-sync` feature is compiled out of public alpha builds
  (`--no-default-features`, see [`app/Cargo.toml`](app/Cargo.toml)). Sync entries that remain in a menu only open a
  settings page and make no network connection.

## Chromium telemetry and ad features that are turned off

Defined in [`app/src/privacy.rs`](app/src/privacy.rs). The profile preferences are re-applied each time a profile is
created.

| Feature | What it would do | How it is turned off |
|---|---|---|
| Hyperlink auditing | Notifies a third party when you click a link with `ping` | `--no-pings`, `enable_a_ping=false` |
| Domain Reliability | Uploads error reports for Google domains | `--disable-domain-reliability` |
| Chromium sync | Google account sync | `--disable-sync`, `signin.allowed=false` |
| Component updater pings | Reports install and update results | `--component-updater=disable-pings` (update checks themselves stay, see below) |
| "Make searches and browsing better" | Sends visited URLs to Google | `url_keyed_anonymized_data_collection.enabled=false` |
| Privacy Sandbox ad APIs | Topics, audiences, ad measurement | `privacy_sandbox.m1.*=false` |
| On-device model usage logs | Uploads model quality logs | `ModelQualityLogging` disabled |
| Cast / DIAL discovery | Scans the local network for devices | `MediaRouter` disabled, `media_router.enable_media_router=false` |
| New Tab Page promotions | Fetches a promo slot from google.com | `NtpMiddleSlotPromo` disabled |
| Address-bar AI mode | Asks Google for eligibility at startup | `AimEnabled` disabled |
| Enhanced spell check | Sends typed text to Google | `spellcheck.use_spelling_service=false` (initial value; you can change it) |
| Usage statistics and crash reports | Consent flag for UMA | `user_experience_metrics.reporting_enabled=false` |

## Remaining standard Chromium outbound traffic

This is traffic a normal Chromium browser also makes and that this app keeps on purpose. The audit behind this table
was derived from the **Chromium 156 / CEF 8078 source code**, not from a live packet capture. Treat it as a code
reading, not as a measured network trace. The full table, with reasons, is in
[`app/README.md`](app/README.md#밖으로-나가는-연결) (written in Korean).

| Destination | When and what |
|---|---|
| The websites you open | Pages and their sub-resources; certificate revocation checks (OCSP / AIA) |
| Chrome Web Store | Extension install and update checks (about every 5 hours; installed extension IDs and versions), downloads |
| `update.googleapis.com` | Component updates such as CRLSet (certificate revocation list) and PKI metadata; install-result pings are off |
| Default search engine (Google) | Only when you search from the address bar, including suggestions while you type (changeable in settings) |
| Google Translate endpoints | Only when you start a translation (page text is sent then); other pages are not sent |
| DNS-over-HTTPS provider | Automatic secure DNS, only when your system DNS resolver matches a known provider |
| Captive-portal check (`gstatic.com/generate_204`) | After a certificate or connection error; sends no user data |
| Original site of a frozen tab | The site icon, when a frozen tab is drawn |
| Pages requested by `web_read` | Only addresses that an approved AI agent asks the light reader to fetch |

Chromium conveniences that talk to Google by default (password-leak check, autofill server, network time, New Tab
Page elements, optimization hints) are left as Chromium ships them. Safe Browsing is off in the public alpha; see
[`SECURITY.md`](SECURITY.md#honest-alpha-limitations).

## Local data storage and one-click wipe

| Data | Where it lives | Protection |
|---|---|---|
| Frozen tab copies, saved sessions, archive records, live-app site list, `agent.log` | TabRipple data folder | Encrypted with XChaCha20-Poly1305; the random 256-bit key is in the macOS Keychain; files `0600`, folders `0700` ([`core/src/vault.rs`](core/src/vault.rs)) |
| Cookies, browsing history, saved logins, extensions, cache | Chromium profile folder | Managed by Chromium; **not** inside the vault |
| `prefs.json`, `agent.json` | TabRipple data folder | Your settings; `agent.json` is sealed so outside edits can only narrow permissions |

**TabRipple Settings, Data Wipe** removes everything TabRipple recorded: tab copies and their index, the archive
list, session files and the previous-session file, agent workspace files, the live-app site list, `agent.log`, and
leftover screenshots from older versions. It keeps your settings (`prefs.json`, `agent.json`). It does **not** clear
the Chromium profile (cookies, history, extensions); use Chromium's own "Clear browsing data" for those
([`core/src/wipe.rs`](core/src/wipe.rs)).

Data Wipe does not close your open tabs. The list of open tabs is saved into the session file again while tabs are
open, so the tabs that are open now will be written back to the session file on the next autosave or when you quit,
unless you close them first. If you do not want them recorded, close those tabs before you run Data Wipe.

## AI agent privacy

- **Local only.** Agents connect over a Unix socket (`0600`). There is no network port, and nothing is sent to an AI
  provider by TabRipple itself; what your own agent does with the data it reads is up to that agent.
- **Content-free log.** `agent.log` is encrypted and stores the site name (registrable domain) instead of the URL. It
  never stores typed text or evaluated expressions, only their length ([`agent/src/actionlog.rs`](agent/src/actionlog.rs)).
- **Screenshots stay in memory.** They are returned to the requesting agent and never written to disk.
- **Masked fields.** Password, card-number and one-time-code fields are always shown to agents as `value=[hidden]`.
  Incognito tabs are not visible to agents.
- **Optional narrowing.** Strict AI Security Mode and the individual options in `agent.json` can hide sensitive sites
  and your own tabs, isolate AI workspaces, and lock outbound data after a logged-in page is read.

---

## 프라이버시 요약

위 영문 내용의 요약입니다. 영문 본문이 기준입니다.

**제작자 서버와 텔레메트리가 없습니다.** 제작자가 운영하는 서버로 데이터를 보내지 않으며, 사용 통계와 비정상 종료 보고도
없습니다. 번들에 `crash_reporter.cfg`가 없고, 공개 알파에서는 `device-sync` 기능을 컴파일에서 제외했습니다.

**끈 Chromium 기능.** `app/src/privacy.rs`에서 링크 핑(`--no-pings`), Domain Reliability, 동기화와 로그인,
컴포넌트 업데이터 핑, "검색 및 탐색 개선" 데이터 전송, Privacy Sandbox 광고 API, 모델 품질 로그, 크롬캐스트 기기 검색,
새 탭 프로모션, 주소창 AI 모드, 구글 맞춤법 서비스를 꺼 두었습니다.

**남아 있는 일반 Chromium 통신.** 사용자가 여는 웹사이트, 크롬 웹 스토어 확장 프로그램 설치·업데이트, CRLSet 같은
보안 컴포넌트 업데이트, 사용자가 직접 쓸 때의 검색·번역, 시스템 DNS와 같은 제공자일 때의 보안 DNS, 오류 시 캡티브 포털
확인이 해당합니다. 이 목록은 실제 패킷을 캡처한 결과가 아니라 Chromium 156 / CEF 8078 소스 코드를 읽고 정리한
것입니다. 항목별 상세 표는 `app/README.md`에 있습니다.

**로컬 데이터.** 동결 탭 사본, 세션, 보관함, 라이브 앱 목록, `agent.log`는 키체인의 256비트 키와 XChaCha20-Poly1305로
암호화해 저장합니다. 쿠키·방문 기록·확장 프로그램 같은 Chromium 프로필 데이터는 Chromium이 관리하며 이 암호화에 포함되지
않습니다. TabRipple 설정의 데이터 삭제는 TabRipple이 남긴 기록을 모두 지우지만, 사용자 설정(`prefs.json`, `agent.json`)과
Chromium 프로필은 지우지 않습니다. 또한 데이터 삭제는 지금 열려 있는 탭을 닫지 않으므로, 먼저 닫지 않으면 다음 자동 저장이나
종료 때 열려 있는 탭이 세션 파일에 다시 저장됩니다.

**AI 에이전트.** 로컬 소켓으로만 연결하고, `agent.log`에는 전체 주소 대신 사이트 이름만 남기며 입력한 글자와 평가한 식은
기록하지 않습니다. 스크린샷은 메모리로만 전달하고 디스크에 저장하지 않습니다. 비밀번호·카드·인증번호 칸은 항상 가려집니다.
