<p align="center">
  <img src="docs/assets/hero-ko.png" alt="TabRipple Desktop — 안 보는 탭은 얼려 두고, AI 에이전트는 뒤에서 일하는 브라우저" width="100%" />
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>한국어</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.1.0--alpha-FF541C" alt="version" />
  <img src="https://img.shields.io/badge/status-experimental-red" alt="status" />
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B%20%C2%B7%20Apple%20Silicon-lightgrey" alt="platform" />
  <img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="license" />
</p>

**TabRipple Desktop**은 Chromium(CEF 156) 위에 Rust 컨트롤러를 얹은 macOS(Apple Silicon)용 오픈소스 실험 브라우저입니다. 핵심은 두 가지입니다.

1. **유휴 탭 자동 동결** — 보지 않는 탭을 정적 사본(HTML·이미지)으로 바꿔 자바스크립트 실행을 멈추고 대기 메모리를 약 84% 줄입니다. 탭을 클릭하면 원래 페이지로 복원되며, 탭별·사이트별 동결 제외를 지정할 수 있습니다.
2. **숨김 AI 작업공간 (MCP + CLI)** — Claude Code, Codex, Cursor, Windsurf, Antigravity, Gemini CLI, OpenClaw, 쉘 스크립트 등 **MCP 또는 CLI를 쓰는 모든 AI 에이전트**가 내 로그인 세션을 공유하면서, 화면 팝업이나 포커스 탈취 없이 백그라운드에서 웹 작업을 수행합니다(로컬 Unix 소켓 `0600`, 외부 포트 없음).

> **실험판(`v0.1.0-alpha`) 안내:** 설치 전 아래 [알려진 한계](#알려진-한계)를 먼저 확인해 주세요. 자동 업데이트와 지속적인 유지보수는 보장하지 않습니다.

---

## 핵심 동작 방식

<p align="center">
  <img src="docs/assets/how-it-works-ko.png" alt="TabRipple Desktop 핵심 동작 방식" width="100%" />
</p>

---

## 빠른 시작

### 1. 앱 설치
[Releases](../../releases)에서 Developer ID 서명·Apple 공증된 `.dmg`를 내려받아 **TabRipple Desktop**을 `/Applications`로 옮긴 뒤 실행해 주세요. *(에이전트가 붙으려면 앱이 실행 중이어야 합니다.)*

### 2. 원하는 AI 에이전트 연결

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

**직접 CLI 실행 (MCP 없이 어떤 에이전트·스크립트에서도 사용 가능):**
```sh
mkdir -p ~/.local/bin
ln -s "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" ~/.local/bin/tabripple

tabripple run -e 'const p = open("https://example.com"); print(p.read().text.slice(0, 200)); print(finish());'
```

처음 연결하는 프로그램은 앱에서 1회 승인을 요청합니다(`tabripple clients`로 조회·해제). 전체 에이전트 가이드는 [`agent/SKILL.md`](agent/SKILL.md) 및 앱 번들 내 `TabRipple Desktop.app/Contents/Resources/SKILL.md`에 들어 있습니다.

---

## 벤치마크

<p align="center">
  <img src="docs/assets/benchmark-ko.png" alt="메모리 및 유휴 CPU 실측 벤치마크" width="100%" />
</p>

`2026-12-02` Apple M5 Pro (macOS 27.0.1, Chrome 158, 이전 `--test-switches` 빌드 `a27eb5a`) 측정. 새 프로필에 실제 사이트 20개를 연 뒤 **화면 잠금(백그라운드)** 상태로 20분 방치(3회 중앙값):

| 항목 (화면 잠금 · 실제 사이트 20개) | TabRipple Desktop | Google Chrome | Chrome + 메모리 절약 |
|---|---:|---:|---:|
| 0분 메모리 (20개 모두 활성) | 3,986 MB | 4,874 MB | 4,911 MB |
| 5분 메모리 | 1,430 MB | 4,976 MB | 4,898 MB |
| **20분 메모리** | **831 MB** | **5,353 MB** | **5,157 MB** |
| **10~20분 유휴 CPU (1코어 기준)** | **2.2%** | **75.5%** | **68.0%** |
| 20분 시점 프로세스 (렌더러) | 12 (6) | 59 (53) | 60 (54) |
| 첫 로드 / 페이지 로딩 중앙값 | 826 ms / 1,295 ms | 737 ms / 1,049 ms | 751 ms / 1,080 ms |

- **솔직한 참고:** 페이지 로딩 속도는 Chrome보다 느립니다. 화면을 켜 두고 활발히 사용하는 상태의 메모리·Speedometer·FCP/LCP는 **측정하지 않았습니다**. Chrome 메모리 절약 모드는 본 자동화 환경(60분 추가 측정 포함)에서 탭을 1개도 폐기하지 않아 일반 사용 환경과 다를 수 있습니다.

### AI 에이전트 비교: TabRipple vs ego lite vs Chrome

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

## 알려진 한계

- **macOS 13+ Apple Silicon(`arm64`) 전용** — Windows, Linux, Intel Mac은 지원하지 않습니다.
- **세이프 브라우징 비활성화** — 상업용 Web Risk 프록시가 없어 피싱·악성 사이트 차단이 꺼져 있습니다. 메인 브라우저보다 서브·AI 작업용으로 권장합니다.
- **Widevine DRM 미지원** — 넷플릭스, 디즈니+ 등 DRM 영상은 재생되지 않습니다.
- **Touch ID · iCloud 키체인 패스키 미지원**
- **무브랜드 Chromium `Sec-CH-UA`** — Apple ID, App Store Connect 등 일부 엄격한 포털에서 로그인이 거부될 수 있습니다.
- **자체 UI 한국어 중심** — TabRipple 설정·AI 오버레이·보관함은 현재 한국어 중심입니다(크롬 본체 UI·메뉴는 macOS 언어를 따릅니다).
- **자동 업데이트 없음 · 기기 간 동기화 비활성화** — 공개 알파에서는 `device-sync` 피처가 꺼져 있습니다(프로필 메뉴에 남은 동기화 항목은 설정 화면만 열며 외부 통신을 하지 않습니다).

---

## 저장소 구조 및 소스 빌드

```text
core/        Rust 컨트롤러 (탭 동결, 사본 저장, 보관함, 세션 복원)
app/         macOS CEF 156 호스트, 네이티브 UI·메뉴, AI 표시기, 빌드·설치 스크립트
agent/       `tabripple` CLI + MCP 서버 (QuickJS 기반 `run`), 작업공간, SKILL.md
light/       `tabripple-light` 샌드박스 V8/html5ever 읽기 엔진 (`web_read`)
sync/        기기 동기화 클라이언트 및 암호 규격 (`sync-proto`) — 공개 알파 비활성화
scripts/     `build-cef.sh` (코덱 포함 CEF), Chromium 패치 5종 (`patches/chromium/`), 배포 스크립트
```

<details>
<summary><strong>직접 빌드하기 (macOS 13+ Apple Silicon · Xcode · CMake · Rust · Python 3)</strong></summary>

```sh
cd app
TABRIPPLE_SIGN_IDENTITY=- ./build.sh      # ad-hoc 서명 번들: app/bundle/TabRipple Desktop.app
./install.sh --allow-no-codecs            # /Applications에 설치
```

- **기본 CEF(스톡):** `build.sh`가 내려받는 기본 CEF 156에는 상용 코덱(H.264/AAC)과 `scripts/patches/chromium/` 패치 5종(특히 이름 있는 프로필 숨김 작업공간을 세션 복원에서 제외하는 `0002`)이 빠져 있습니다.
- **코덱 + 패치 포함 CEF(배포 `.dmg` 기준):** `scripts/build-cef.sh`로 직접 빌드합니다(수 시간 소요, 디스크 150 GB 이상 필요). 빌드 후 `build.sh`가 자동 인식합니다.
- `app/`에서 `cargo`를 직접 실행하기 전에 `app/build.sh`를 한 번 실행해 `app/vendor/cef-dll-sys`를 준비해 주세요.
- **단위 시험:** `cargo test --manifest-path core/Cargo.toml` · `agent/Cargo.toml` · `sync-proto/Cargo.toml` · `light/Cargo.toml --workspace`.

</details>

---

## 라이선스

Apache License 2.0 ([`LICENSE`](LICENSE)). 제3자 오픈소스 고지(Chromium·CEF BSD-3-Clause, ego-lite MIT, deno_core·rquickjs MIT, 무수정 MPL-2.0 크레이트 등)는 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 및 [`NOTICE`](NOTICE)를 참고해 주세요.
