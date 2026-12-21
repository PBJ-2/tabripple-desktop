# Security Policy

TabRipple Desktop is an experimental alpha browser. This document says what the app does to protect you, what it
does not do yet, and how to check that a downloaded binary is the one we built. Every claim below points at the
source file that implements it, so you can verify it instead of trusting it.

[English](#security-policy) · [한국어 요약](#보안-정책-요약)

## Reporting a Vulnerability

Please report security problems **privately**:

1. Open this repository's **Security** tab.
2. Choose **Report a vulnerability** (GitHub Private Vulnerability Reporting).
3. Describe the affected version, the steps to reproduce, and the impact.

Do **not** open a public issue, discussion, or pull request for an unpatched security bug. Reports are handled on a
best-effort basis; there is no response-time guarantee for this alpha.

## Supported Versions

| Version | Status |
|---|---|
| `v0.1.x-alpha` | Best-effort experimental prototype. No SLA, no backports, no auto-updater. |

Only the latest `v0.1.x-alpha` release is considered. Older builds are not patched.

## Honest Alpha Limitations

Read these before you install. They are the known gaps, not fine print.

- **Safe Browsing is disabled in the public alpha.** Google's terms do not allow a Safe Browsing API key to be bundled
  into distributed open-source binaries, and commercial distribution would require a paid Web Risk proxy that this
  project does not run. In public alpha builds Safe Browsing is turned off at startup, and the Standard / Enhanced
  protection options on `chrome://settings/security` are disabled with an explicit notice in both the default
  (`settings-security-page`) and bundled (`settings-security-page-v2`) Chromium 156 layouts so that the page does not
  suggest protection that is not active (`app/src/apikey.rs`, `app/src/privacy.rs`, `agent/src/chrome_settings.rs`).
  In `v2`, the top-level security-bundle preset remains enabled for non-Safe-Browsing settings such as HTTPS-First;
  selecting or resetting that bundle can still make Chromium display Safe Browsing as enabled even though no API key
  is present and Safe Browsing does not run.
  **Do not use this alpha as your only browser for banking or other high-risk accounts.** DNS-level filtering
  (for example Quad9) is a reasonable extra layer.
- **Chromium security patches lag, and there is no auto-updater.** The app is pinned to Chromium 156 / CEF 156.
  A Chromium security fix reaches you only after a new release is built and you install it manually.
- **Chromium profile data is outside the vault.** Cookies, browsing history, saved logins and extensions are stored by
  Chromium itself in its normal profile format (see the vault scope below).
- **No third-party security audit.** The claims in this document come from the project's own code review and tests.

## Security Architecture

### Chromium 156 sandbox and site isolation

- The app uses the unmodified Chromium multi-process sandbox and site isolation. Release builds start CEF with
  `no_sandbox: 0`; the switch that disables the sandbox exists only in the test-only `test-switches` build, which
  prints a warning ([`app/src/main.rs`](app/src/main.rs), [`app/src/testenv.rs`](app/src/testenv.rs)).
- A strict switch allowlist applies to release builds: they ignore the command line they were started with, and the
  browser process removes dangerous switches even if CEF itself adds them: `--no-sandbox`, `--disable-web-security`,
  `--disable-site-isolation-trials`, `--ignore-certificate-errors`, `--remote-debugging-port`,
  `--load-extension`, `--proxy-server`, and others ([`app/src/privacy.rs`](app/src/privacy.rs), `DENIED_SWITCHES`).

### Encrypted local vault

Frozen tab copies, saved sessions, archive records, the live-app site list, and `agent.log` are encrypted on disk
with **XChaCha20-Poly1305**, using one random 256-bit key stored in the macOS Keychain. Files are created with mode
`0600` and folders with `0700` ([`core/src/vault.rs`](core/src/vault.rs)).

Scope: this covers TabRipple's own data only. Standard Chromium profile storage (cookies, browsing history,
extensions, cache) is managed by Chromium and is **not** inside the vault. The one-click data wipe in TabRipple
Settings removes TabRipple's own records and leaves the Chromium profile alone; use Chromium's own "Clear browsing
data" for that ([`core/src/wipe.rs`](core/src/wipe.rs)).

### Sensitive form and sign-in handling

- Frozen-copy capture never stores the value of `<input type="password">`, nor `hidden` or `file` inputs
  (`SECRET_INPUT` in [`core/src/js.rs`](core/src/js.rs)), and the form-edit tracker hashes `<input type="password">`
  values (`pwSig` in [`core/src/js.rs`](core/src/js.rs)) so plaintext passwords are not retained in tracker state.
- Same-origin write tracking (`fetch` / XHR POST, PUT, PATCH, DELETE), used only to decide whether a field's draft was
  saved, is kept **in memory only** (never on disk or in trace logs, capped at 64 KiB per body and 8 entries per tab,
  dropped on navigation) and **skips authentication/credential/payment endpoints, payloads containing sensitive
  credential or card keys, and `no-store` documents** ([`core/src/writes.rs`](core/src/writes.rs)).

### AI agent isolation and prompt-injection defenses

The agent interface is off unless you use it, and it is closed to every program until you approve that program.

- **Local socket only.** Agents connect over a Unix domain socket with mode `0600`. There is no TCP port.
- **Pairing.** The server checks the peer's UID and pairs each program by its code signature through an interactive
  approval dialog in the app. A program that took over the socket path receives nothing
  ([`agent/src/pairing.rs`](agent/src/pairing.rs), [`agent/src/server.rs`](agent/src/server.rs)).
- **Tamper-resistant settings.** `agent.json` is sealed by the app. If another process edits it, changes that widen
  access or reduce protection are discarded and only changes that narrow permissions are accepted
  ([`agent/src/settings.rs`](agent/src/settings.rs), `merge_untrusted`).
- **Masked secrets.** Password, card-number and one-time-code fields are always returned as `value=[hidden]`.
- **Incognito exclusion.** Incognito tabs are never visible to agents.
- **Settings pages are closed to agents.** `tabripple://settings` and `chrome://settings` (including wrapped forms such
  as `view-source:`) cannot be opened or read by an agent ([`agent/src/urlcheck.rs`](agent/src/urlcheck.rs)).
- **Audit log without content.** `agent.log` is encrypted, stores only the site name (registrable domain) and never the
  full URL, typed text or evaluated expressions. Screenshots are returned in memory and are never written to disk.
- **Strict AI Security Mode.** One click in TabRipple Settings applies the strictest preset:
  `isolate_workspaces`, `hide_sensitive_sites`, `hide_user_tab_values` on,
  `control_user_tabs = false`, and `egress_lock_minutes = 15` (after reading a logged-in page, cross-site form
  submits, typing, query navigations and `eval` require your confirmation for 15 minutes). The individual options are
  documented in [`agent/src/settings.rs`](agent/src/settings.rs).

An AI agent that you approve can still be misled by a malicious web page. These settings reduce what a misled agent
can reach; they do not make an approved agent harmless.

## How to Verify Downloaded Binaries (macOS `.dmg`)

The commands below use the alpha release file name. Replace it if your download is named differently. Run them in the
folder that contains the downloaded `.dmg` and `.sha256` files from [Releases](../../releases).

**1. SHA-256 checksum**

```sh
shasum -a 256 -c TabRipple-Desktop-0.1.4-alpha-arm64.dmg.sha256
```

Expected output: `TabRipple-Desktop-0.1.4-alpha-arm64.dmg: OK`.

A `.sha256` file only proves that the `.dmg` next to it was not corrupted. It proves nothing if both files came from a
mirror or an unofficial link, because whoever replaced the `.dmg` could replace the checksum too. Download both files
from this repository's official GitHub Release page, and compare the SHA-256 value printed there in the Release
notes with the one you computed.

**2. Publisher identity (Team ID), hardened runtime and signature integrity**

Drag the app to `/Applications`, then:

```sh
codesign -dv --verbose=4 "/Applications/TabRipple Desktop.app"
codesign --verify --deep --strict --verbose=2 "/Applications/TabRipple Desktop.app"
```

- `codesign -dv --verbose=4` only **prints** the signature details; it does not judge them. Look for
  `Authority=Developer ID Application: ...`, `TeamIdentifier=...` and `flags=0x10000(runtime)` (hardened runtime).
  **Compare `TeamIdentifier` with the Team ID published in this repository's official GitHub Release notes.** A
  different Team ID means a different publisher. Passing Gatekeeper and notarization in step 3 does not tell you who
  published the app, because any Apple Developer account can sign and notarize an app.
- `codesign --verify --deep --strict --verbose=2` **checks** that the signature of the whole bundle, including the
  nested frameworks and helper apps, is intact. It does not show the publisher and does not check hardened runtime.
  Expect `valid on disk` and `satisfies its Designated Requirement`.

**3. Apple notarization and Gatekeeper**

```sh
spctl -a -vv -t exec "/Applications/TabRipple Desktop.app"
xcrun stapler validate TabRipple-Desktop-0.1.4-alpha-arm64.dmg
```

Expected: `accepted` with `source=Notarized Developer ID`, and `The validate action worked!`.

**4. Build from source**

If you prefer not to trust any prebuilt binary, build it yourself by following the build instructions in the
[README](README.md#pure-rust-architecture--building-from-source).

---

## 보안 정책 요약

위 영문 내용의 요약입니다. 영문 본문이 기준입니다.

**취약점 제보.** 이 저장소의 Security 탭에서 Report a vulnerability(비공개 취약점 신고)를 이용해 주세요. 아직 수정되지
않은 보안 문제는 공개 이슈로 올리지 말아 주세요. 지원 대상은 `v0.1.x-alpha`이며, 실험용 시제품이라 응답 시간을 보장하지
않고 자동 업데이트도 없습니다.

**알려진 한계.**
- 공개 알파에서는 Safe Browsing이 꺼져 있습니다. Google 약관상 오픈소스 배포 바이너리에 API 키를 넣을 수 없고, 상용 배포에는
  유료 Web Risk 프록시가 필요하기 때문입니다. `chrome://settings/security`의 표준·향상된 보호 선택지는 실제로 동작하지
  않으므로 기본 보안 화면(`settings-security-page`)과 묶음 보안 화면(`settings-security-page-v2`) 모두에서 비활성화하고
  안내 문구를 표시합니다(`v2`의 상위 보안 묶음 선택지는 HTTPS 우선 등 다른 설정을 위해 유지되며, 해당 묶음을
  고르거나 초기화하면 크롬 화면상 보호가 켜진 것처럼 보일 수 있으나 API 키가 없어 Safe Browsing 자체는 동작하지
  않습니다). 금융 등 고위험 계정에는 이 알파만 단독으로 사용하지 마시고, Quad9 같은
  DNS 단계 필터링을 함께 쓰시기를 권합니다.
- Chromium 156(CEF 156)에 고정되어 있고 자동 업데이트가 없습니다. 보안 패치는 새 버전을 빌드해 직접 설치해야 반영됩니다.
- 쿠키·방문 기록·확장 프로그램 등 Chromium 프로필 데이터는 Chromium이 직접 관리하며 금고 암호화 대상이 아닙니다.

**보안 구조.**
- Chromium 멀티 프로세스 샌드박스와 사이트 격리를 수정 없이 사용합니다. 릴리스 빌드는 `no_sandbox: 0`이며,
  `--no-sandbox`, `--disable-web-security`, `--ignore-certificate-errors`, `--remote-debugging-port` 등 위험한 스위치를
  허용하지 않습니다.
- 동결 탭 사본, 세션, 보관함, 라이브 앱 목록, `agent.log`는 macOS 키체인의 256비트 무작위 키와 XChaCha20-Poly1305로
  암호화해 저장합니다(파일 `0600`, 폴더 `0700`).
- 비밀번호 입력칸의 평문은 동결 사본과 입력 추적기에 저장하지 않으며, 같은 출처 쓰기 요청 기록은 메모리에만 두고 로그인·인증·결제 요청, 민감 키 포함 본문, `no-store` 문서는 아예 보관하지 않습니다.
- AI 에이전트는 포트가 없는 로컬 Unix 소켓(`0600`)으로만 연결합니다. 사용자 ID를 확인하고 프로그램별 코드 서명을 앱
  승인 창에서 직접 승인한 경우에만 연결할 수 있습니다. 외부에서 `agent.json`을 고쳐도 권한을 넓히는 변경은 무시되고 좁히는
  변경만 반영됩니다. 비밀번호·카드·인증번호 칸은 항상 `value=[hidden]`으로 가려지고, 시크릿 창과 설정 화면은 에이전트에
  노출되지 않습니다. `agent.log`에는 사이트 이름만 남기며, 스크린샷은 디스크에 저장하지 않습니다.
- 한 번의 클릭으로 켜는 엄격 AI 보안 모드는 작업공간 격리, 민감 사이트 숨김, 내 탭 입력값 숨김을 켜고 내 탭 조작을 끄며,
  15분 동안 데이터 반출 잠금을 적용합니다.

**내려받은 파일 검증.** 영문 본문의 명령(`shasum -a 256 -c`, `codesign -dv --verbose=4`,
`codesign --verify --deep --strict`, `spctl -a -vv`, `xcrun stapler validate`)으로 체크섬, 게시자 서명, Apple 공증을
확인할 수 있습니다.
- 체크섬 파일은 `.dmg`가 손상되지 않았다는 것만 보여 줍니다. 비공식 링크나 미러에서 두 파일을 함께 받았다면 둘 다 바꿔치기된
  것일 수 있으므로, 이 저장소의 공식 GitHub Release 페이지에서 받고 Release 노트에 적힌 SHA-256 값과 직접 비교해 주세요.
- `codesign -dv --verbose=4`는 서명 정보를 출력만 합니다. `Authority=Developer ID Application: ...`, `TeamIdentifier=...`,
  `flags=0x10000(runtime)`(hardened runtime)을 확인하고, **`TeamIdentifier`를 공식 Release 노트에 게시된 Team ID와
  비교해 주세요.** Gatekeeper와 공증은 아무 Apple 개발자 계정이나 통과할 수 있어 게시자가 누구인지는 알려 주지 않습니다.
- `codesign --verify --deep --strict --verbose=2`는 내부 프레임워크와 헬퍼를 포함한 번들 전체의 서명이 손상되지 않았는지만
  검사합니다(`valid on disk`, `satisfies its Designated Requirement`). 게시자와 hardened runtime 여부는 알려 주지 않습니다.

미리 빌드된 파일을 신뢰하지 않으려면 소스에서 직접 빌드해 사용하실 수 있습니다.
