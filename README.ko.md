<p align="center">
  <img src="docs/assets/hero-ko.png" alt="TabRipple Desktop — 얼린 탭도 재로딩 없이 바로 읽고, AI 에이전트는 뒤에서 일하는 브라우저" width="100%" />
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>한국어</strong> · <a href="../../releases/tag/v0.1.5-alpha">macOS 공증 .dmg 다운로드</a> · <a href="SECURITY.md">보안</a> · <a href="PRIVACY.md">프라이버시</a> · <a href="../../actions/workflows/ci.yml">CI</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.1.5--alpha-FF541C" alt="version" />
  <img src="https://img.shields.io/badge/Rust-엔진%20제외%20100%25%20Rust-DEA584?logo=rust&logoColor=white" alt="엔진 제외 100% Rust" />
  <img src="https://img.shields.io/badge/MCP%20%2B%20CLI-모든%20AI%20에이전트-16A34A" alt="MCP 및 CLI" />
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B%20%C2%B7%20Apple%20Silicon-lightgrey" alt="platform" />
  <img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="license" />
</p>

**크롬 메모리 절약 모드는 탭을 죽여 버립니다. 다시 누르면 흰 화면과 재로딩을 기다려야 합니다.**
**TabRipple Desktop**은 Chromium(CEF 156) 렌더링 엔진을 제외한 **모든 코드를 100% Rust로 작성한**(약 18.6만 줄 · Electron·Node.js 없음) macOS 오픈소스 실험 브라우저입니다.

1. **사본 기반 탭 동결 (빈 화면 폐기가 아님)** — 안 보는 탭을 **실행 스크립트 0인 로컬 HTML 사본(원본과 SSIM 화질 자동 검증)** 또는 **글자 선택·커서가 살아 있는 전체 페이지 이미지 사본**으로 저장합니다(주소창 원래 URL 유지). 탭으로 돌아와도 **재로딩·네트워크 없이 실제 웹처럼 바로 읽고, 스크롤하고, 텍스트 복사·Cmd+F**까지 할 수 있습니다(대기 메모리 약 6.4배 절감). **링크 클릭·입력 등 조작이 필요할 때만** '되살림 덮개(Revive Cover)' 아래에서 원본을 불러와 **흰 화면·스크롤 튐 없이 클릭과 타이핑까지 그대로 재생**합니다.
2. **모든 AI 에이전트용 숨김 작업공간 (MCP + CLI)** — Claude Code, Codex, Cursor, Windsurf, Antigravity, Gemini CLI, OpenClaw, 쉘 스크립트 등 **MCP 또는 CLI를 지원하는 모든 에이전트**가 내 로그인 세션을 공유하면서 **화면에 창을 띄우거나 포커스를 빼앗지 않고** 백그라운드에서 작업합니다(로컬 Unix 소켓 `0600`, 포트 없음). 단순 웹 읽기는 탭을 열지 않고 **샌드박스 V8 경량 엔진(`web_read`)**으로 처리합니다.
3. **CEF 엔진 제외 100% Rust 네이티브** — 탭 동결·SSIM 검증·되살림 덮개·macOS AppKit/CoreAnimation 호스트·숨김 창·MCP/CLI QuickJS 서버·경량 V8 브로커·암호화 보관함까지 전부 순수 Rust로 구현했습니다.

> **실험판(`v0.1.5-alpha`) 안내:** 설치 전 아래 [알려진 한계](#알려진-한계)를 먼저 확인해 주세요. 자동 업데이트와 지속적인 유지보수는 보장하지 않습니다.

---

## 한눈에 비교

| 항목 | TabRipple Desktop | Chrome + 메모리 절약 | Playwright MCP | ego lite |
|---|---|---|---|---|
| **얼린 탭 재로딩 없이 바로 읽기·스크롤** | **✅ HTML·이미지 사본 (0 ms)** | ❌ 흰 화면 재로딩 대기 | ❌ | ❌ |
| **조작 시 무끊김 복원 + 클릭·입력 재생** | **✅ 되살림 덮개(Cover)** | ❌ 맨 위로 튐·입력 유실 | — | — |
| **20개 사이트 20분 대기 메모리** | **831 MB (6.4배 절감)** | 5,157~5,353 MB | — | — |
| **숨김 AI 작업공간 (화면·포커스 방해 0)** | **✅ 투명·숨김 실제 창** | ❌ | 헤드리스 전용 | 태스크 스페이스 |
| **내 브라우저 로그인 세션 공유** | **✅ 프로필별 / 쿠키 격리** | — | ❌ 새 프로필 | ✅ |
| **MCP · CLI 모든 에이전트 연결** | **✅ MCP stdio + `tabripple run`** | ❌ | MCP | CLI / Node |
| **AI 에이전트 토큰 (7과제×3회 중앙값)** | **4,311 토큰 (21/21)** | — | 11,894 (21/21) | 5,991 (15/21*) |
| **탭 없는 샌드박스 V8 경량 읽기** | **✅ `tabripple-light`** | ❌ | ❌ | ❌ |
| **기술 스택 · 라이선스** | **엔진 제외 100% Rust · Apache-2.0** | 독점 | Apache-2.0 | 독점 |

---

## 핵심 동작 방식

<p align="center">
  <img src="docs/assets/how-it-works-ko.png" alt="TabRipple Desktop 핵심 동작 방식 — 사본 기반 탭 동결 및 숨김 AI 작업공간" width="100%" />
</p>

- **실시간 웹 앱 자동 보호:** 메일·메신저·알림 허용 사이트처럼 백그라운드에서 계속 바뀌는 탭은 자동으로 감지해 동결에서 제외하며, 탭별·사이트별 수동 고정도 가능합니다.
- **앱 수준 보안 규칙:** 클라이언트 프로그램별 최초 1회 승인, 비밀번호·카드·인증번호 필드 항상 `value=[hidden]` 자동 마스킹, 로그인·캡차·2FA는 `handoff`로 사용자에게 제어권 인계, `agent.json`으로 쿠키 격리·민감 사이트 숨김·읽기 전용 제어.

---

## 빠른 시작

### 1. 설치 (Developer ID 서명 · Apple 공증 완료)
[Releases](../../releases)에서 `TabRipple-Desktop-0.1.5-alpha-arm64.dmg`를 내려받아 **TabRipple Desktop**을 `/Applications`로 옮긴 뒤 실행해 주세요. *(에이전트 연결을 위해 앱이 실행 중이어야 합니다.)*

### 2. 원하는 AI 에이전트 연결 (MCP · CLI)

**MCP 지원 클라이언트 공통 (Cursor, Windsurf, Antigravity, Claude Desktop 등):**
```json
{
  "mcpServers": {
    "tabripple": {
      "command": "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple",
      "args": ["mcp"]
    }
  }
}
```

**CLI 한 줄 등록:**
```sh
# Claude Code
claude mcp add tabripple -- "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" mcp

# Codex
codex mcp add tabripple -- "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" mcp
```

**직접 CLI 실행 (MCP 없이 어떤 에이전트·쉘 스크립트에서도 사용 가능):**
```sh
mkdir -p ~/.local/bin
ln -s "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" ~/.local/bin/tabripple

tabripple run -e 'const p = open("https://example.com"); print(p.read().text.slice(0, 200)); print(finish());'
```

처음 연결하는 프로그램은 앱에서 1회 승인을 요청합니다(`tabripple clients`로 조회·해제). 전체 에이전트 가이드는 [`agent/SKILL.md`](agent/SKILL.md) 및 앱 번들 내부에 포함되어 있습니다.

---

## 벤치마크

### 백그라운드 메모리 · 유휴 CPU (실제 사이트 20개, 화면 잠금)

<p align="center">
  <img src="docs/assets/benchmark-ko.png" alt="실제 사이트 20개 방치 시 메모리 및 유휴 CPU 실측 벤치마크" width="100%" />
</p>

`2026-12-02` Apple M5 Pro (macOS 27.0.1, Chrome 158, 이전 `--test-switches` 빌드 `a27eb5a`), 새 프로필에 실제 사이트 20개 로드 후 화면 잠금 상태로 20분 방치(3회 중앙값):

| 항목 (화면 잠금 · 실제 사이트 20개) | TabRipple Desktop | Google Chrome | Chrome + 메모리 절약 |
|---|---:|---:|---:|
| 0분 / 5분 메모리 | 3,986 MB / 1,430 MB | 4,874 MB / 4,976 MB | 4,911 MB / 4,898 MB |
| **20분 메모리** | **831 MB** | **5,353 MB** | **5,157 MB** |
| **10~20분 유휴 CPU (1코어 기준)** | **2.2%** | **75.5%** | **68.0%** |
| 20분 시점 프로세스 (렌더러) | 12 (6) | 59 (53) | 60 (54) |
| 첫 로드 / 페이지 로딩 중앙값 | 826 ms / 1,295 ms | 737 ms / 1,049 ms | 751 ms / 1,080 ms |

- **솔직한 참고:** 페이지 로딩 속도는 Chrome보다 느립니다. 화면을 켜 두고 활발히 사용하는 상태의 메모리·Speedometer·FCP/LCP는 **측정하지 않았습니다**. Chrome 메모리 절약 모드는 본 자동화 환경(60분 추가 측정 포함)에서 탭을 1개도 폐기하지 않아 일반 사용 환경과 다를 수 있습니다.

### AI 에이전트 비교: TabRipple vs ego lite vs Chrome (Playwright MCP)

<p align="center">
  <img src="docs/assets/agent-compare-ko.png" alt="AI 에이전트 비교: TabRipple vs ego lite vs Chrome" width="100%" />
</p>

공개 웹 페이지 7개 과제 × 3회 (브라우저당 21회), `claude-sonnet-5-5`, 실행당 중앙값:

| 브라우저 (인터페이스) | 통과 | 중앙값 입력 토큰 | 건당 비용 | 소요 시간 | 도구 호출 |
|---|---:|---:|---:|---:|---:|
| **TabRipple Desktop (단일 `run`, 현재)** | **21/21** | **4,311** *(중립: 4,269)* | **$0.0080** *(0.0070)* | 8.5초 | 1회 |
| **ego lite** (`ego-browser nodejs`) | 15/21* | 5,991 | $0.0099 | **5.3초** | 1회 |
| **Google Chrome** (Playwright MCP, headless) | 21/21 | 11,894 | $0.0078 | 6.3초 | 2회 |
| TabRipple Desktop (구 28도구 MCP) | 21/21 | 50,489 | $0.0320 | 9.5초 | 3회 |

- **공정한 참고:** 실행 시간(wall time)은 ego lite(`5.3초`)와 Chrome(`6.3초`)이 TabRipple(`8.5초`)보다 빠릅니다. `*`ego lite의 6건 실패는 테스트 하네스 Bash 권한 거절 3건(`table`)과 페이지 근거 미전달 3건(`docs`/`chunks`)이며, 3종 모두 통과한 동일 15건 기준 ego lite는 `6,220` 토큰(`$0.011`, `6초`)입니다. TabRipple 단일 `run` 측정은 같은 날 후속 단독 실행(3회 `3,950~5,872` 토큰, `20~21/21`)이며, TabRipple 작업공간 설계는 ego-lite(MIT)에서 영감을 받아 Rust로 새로 구현했습니다.

---

## 프라이버시 · 보안 · 외부 통신

자세한 내용: [`SECURITY.md`](SECURITY.md)(취약점 제보, 샌드박스, 금고, 에이전트 격리, 설치 파일 검증)와 [`PRIVACY.md`](PRIVACY.md)(외부 통신 전체 목록, 로컬 저장 데이터). 두 문서는 영문이 기준이며 하단에 한국어 요약이 있습니다.

- **개발자 서버 전송 · 텔레메트리 없음:** 제작자 서버로 나가는 데이터, 사용 통계(UMA), 비정상 종료 보고는 전혀 없습니다. 공개 알파는 `device-sync` 피처를 아예 컴파일에서 제외했고, [`app/src/privacy.rs`](app/src/privacy.rs)에서 크로미움의 핑·광고·동기화·사용 기록 전송을 모두 차단했습니다(`--no-pings`, `--disable-domain-reliability`, `--disable-sync`, `signin.allowed=false`, `url_keyed_anonymized_data_collection.enabled=false`, `privacy_sandbox.m1.*=false`, `ModelQualityLogging` 끔). 외부로 나가는 통신은 사용자가 여는 웹사이트와 크로미움 기본 인프라(크롬 웹 스토어 확장프로그램 설치·업데이트, CRLSet 보안 컴포넌트, 사용자가 쓸 때의 검색·번역)뿐이며, 항목별 상세 표를 [`app/README.md`](app/README.md#밖으로-나가는-연결)에 공개해 두었습니다.
- **로컬 저장 데이터 암호화:** 디스크에 저장되는 동결 탭 사본, 세션, 보관함, 라이브 앱 목록, `agent.log`는 모두 macOS 키체인의 256비트 무작위 키와 **XChaCha20-Poly1305**로 암호화해 보관합니다(파일 권한 `0600`, 폴더 `0700`, [`core/src/vault.rs`](core/src/vault.rs)).
- **승인제 AI 제어 및 프롬프트 인젝션 방어:** AI 제어는 네트워크 포트가 없는 로컬 Unix 소켓(`0600`)만 사용하며, 사용자가 앱 팝업에서 직접 승인한 프로그램만 연결할 수 있습니다(일반 브라우저로만 쓰면 동작하지 않습니다). 비밀번호·카드·인증번호 입력칸은 항상 `value=[hidden]`으로 가려지고 시크릿 창은 AI에 노출되지 않습니다. `TabRipple 설정` 또는 `agent.json`에서 **AI 작업공간 프로필 격리**(`isolate_workspaces`), 별도 브라우저 프로필 분리(`profile`), **민감 사이트 숨김**(`hide_sensitive_sites` — 금융·결제·비밀번호 관리자·`no-store` 페이지), 내 탭 숨김·읽기 전용(`read_user_tabs`, `control_user_tabs`), 그리고 로그인 페이지를 읽은 뒤 다른 사이트로 폼 제출·입력·쿼리 이동·`eval`을 시도하면 사용자 확인을 요구하는 **데이터 반출 잠금**(`egress_lock_minutes`)을 켤 수 있습니다.
- **앱 안에서 보호 상태 확인:** 앱의 **보안·프라이버시 상태** 카드(`chrome://settings/?tabripple=security`)에서 지금 켜진 보호 기능을 확인할 수 있습니다. 공개 알파에서는 Safe Browsing이 꺼져 있으므로 `chrome://settings/security`의 표준·향상된 보호 선택지를 실제로 동작하는 것처럼 보이지 않도록 비활성화하고 안내 문구를 표시합니다. **엄격 AI 보안 모드** 프리셋을 한 번 누르면 AI 작업공간 격리, 민감 사이트 숨김, 내 탭 입력값 숨김이 켜지고 내 탭 조작은 꺼지며, 15분 데이터 반출 잠금이 적용됩니다.
- **소스 검증 가능:** Apache-2.0 오픈소스로 전체 코드를 공개했습니다. 미리 빌드된 `.dmg`가 염려되면 소스를 확인한 뒤 아래 절차대로 직접 빌드해 사용하실 수 있습니다.

<details>
<summary>내려받은 .dmg 검증하기 (체크섬 · 서명 · 공증)</summary>

```sh
# 1. SHA-256 체크섬 (공식 GitHub Release 페이지에서 받은 두 파일을 같은 폴더에 두고 실행,
#    Release 노트에 적힌 해시 값과도 비교)
shasum -a 256 -c TabRipple-Desktop-0.1.5-alpha-arm64.dmg.sha256

# 2a. 게시자와 hardened runtime (앱을 /Applications에 복사한 뒤): 정보를 출력만 합니다.
#     "Authority=Developer ID Application"을 확인하고, "TeamIdentifier"를 Release 노트의 Team ID와 비교하고,
#     "flags=0x10000(runtime)"이 있는지 봅니다.
codesign -dv --verbose=4 "/Applications/TabRipple Desktop.app"

# 2b. 내부 프레임워크와 헬퍼를 포함한 번들 전체의 서명 무결성
codesign --verify --deep --strict --verbose=2 "/Applications/TabRipple Desktop.app"

# 3. Gatekeeper · 공증 확인 (공증된 Apple 개발자 앱이면 누구나 통과하므로 게시자 확인은 2a에서 합니다)
spctl -a -vv -t exec "/Applications/TabRipple Desktop.app"
```

`xcrun stapler validate`를 포함한 자세한 절차는 [`SECURITY.md`](SECURITY.md#how-to-verify-downloaded-binaries-macos-dmg)에 있습니다.

</details>

---

## 알려진 한계

- **macOS 13+ Apple Silicon(`arm64`) 전용** — Windows, Linux, Intel Mac은 지원하지 않습니다.
- **세이프 브라우징 비활성화** — 상업용 Web Risk 프록시가 없어 피싱·악성 사이트 차단이 꺼져 있습니다. 메인 브라우저보다 서브·AI 작업용으로 권장합니다.
- **Widevine DRM 미지원** — 넷플릭스, 디즈니+ 등 DRM 영상은 재생되지 않습니다.
- **Touch ID · iCloud 키체인 패스키 미지원**
- **무브랜드 Chromium `Sec-CH-UA`** — Apple ID, App Store Connect 등 일부 엄격한 포털에서 로그인이 거부될 수 있습니다.
- **자체 UI 한국어 중심** — TabRipple 설정·AI 오버레이·보관함은 현재 한국어 중심입니다(크롬 본체 UI·메뉴는 macOS 언어를 따릅니다).
- **자동 업데이트 없음 · 기기 간 동기화 비활성화** — 공개 알파에서는 `device-sync` 피처가 꺼져 있습니다(프로필 메뉴에 남은 동기화 항목은 설정 화면만 열며 외부 통신을 하지 않습니다).
- **기본 프로필이 아닌 창은 복원되지 않습니다** — 앱을 종료했다가 다시 열면 기본 프로필의 창만 복원됩니다.

---

## 순수 Rust 아키텍처 및 소스 빌드

```text
core/        순수 Rust 컨트롤러: SSIM 검증 HTML·이미지 동결, 되살림 덮개(Cover), 보관함, 세션 복원
app/         순수 Rust macOS CEF 156 호스트: AppKit/CoreAnimation UI, 숨김 창, 메뉴, 빌드 스크립트
agent/       순수 Rust `tabripple` CLI + MCP 서버 (QuickJS `run` 런타임), 작업공간, SKILL.md
light/       순수 Rust `tabripple-light` 샌드박스 V8 + html5ever 읽기 엔진 및 페치 브로커 (`web_read`)
sync/        순수 Rust 기기 동기화 클라이언트 및 HPKE/ChaCha20 암호 (`sync-proto`) — 공개 알파 비활성화
scripts/     `build-cef.sh` (코덱 포함 CEF), Chromium 패치 6종 (`patches/chromium/`), 배포 스크립트
```

<details>
<summary><strong>직접 빌드하기 (macOS 13+ Apple Silicon · Xcode · CMake · Rust · Python 3)</strong></summary>

```sh
cd app
TABRIPPLE_SIGN_IDENTITY=- ./build.sh      # ad-hoc 서명 번들: app/bundle/TabRipple Desktop.app
./install.sh --allow-no-codecs            # /Applications에 설치
```

- **기본 CEF(스톡):** `build.sh`가 내려받는 기본 CEF 156에는 상용 코덱(H.264/AAC)과 `scripts/patches/chromium/` 패치 6종(특히 이름 있는 프로필 숨김 작업공간을 세션 복원에서 제외하는 `0002`)이 빠져 있습니다.
- **코덱 + 패치 포함 CEF(배포 `.dmg` 기준):** `scripts/build-cef.sh`로 직접 빌드합니다(수 시간 소요, 디스크 150 GB 이상 필요). 빌드 후 `build.sh`가 자동 인식합니다.
- `app/`에서 `cargo`를 직접 실행하기 전에 `app/build.sh`를 한 번 실행해 `app/vendor/cef-dll-sys`를 준비해 주세요.
- **단위 시험:** `cargo test --manifest-path core/Cargo.toml` · `agent/Cargo.toml` · `sync-proto/Cargo.toml` · `light/Cargo.toml --workspace`.

</details>

---

## 라이선스

Apache License 2.0 ([`LICENSE`](LICENSE)). 제3자 오픈소스 고지(Chromium·CEF BSD-3-Clause, ego-lite MIT, deno_core·rquickjs MIT, 무수정 MPL-2.0 크레이트 등)는 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 및 [`NOTICE`](NOTICE)를 참고해 주세요.
