<p align="center">
  <img src="docs/assets/hero-en.png" alt="TabRipple Desktop — Read frozen tabs instantly. Run AI agents out of sight." width="100%" />
</p>

<p align="center">
  <strong>English</strong> · <a href="README.ko.md">한국어</a> · <a href="../../releases/tag/v0.1.5-alpha">Download macOS .dmg (Notarized)</a> · <a href="SECURITY.md">Security</a> · <a href="PRIVACY.md">Privacy</a> · <a href="../../actions/workflows/ci.yml">CI</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.1.5--alpha-FF541C" alt="version" />
  <img src="https://img.shields.io/badge/Rust-100%25%20above%20CEF-DEA584?logo=rust&logoColor=white" alt="100% Rust above CEF" />
  <img src="https://img.shields.io/badge/MCP%20%2B%20CLI-Any%20AI%20Agent-16A34A" alt="MCP and CLI" />
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B%20%C2%B7%20Apple%20Silicon-lightgrey" alt="platform" />
  <img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="license" />
</p>

**Chrome Memory Saver kills your sleeping tabs — clicking back means a white spinner and a forced reload.**
**TabRipple Desktop** is an open-source macOS Chromium browser written **100% in Rust outside the CEF 156 engine** *(~186K LOC Rust · no Electron · no Node.js)* built around three ideas:

1. **Instant-Read Frozen Tabs (HTML & Visual Copies — Not Blank Discard)** — Idle tabs are captured as **0-JS local HTML copies (SSIM-verified against the live page)** or **full-page tiled visual copies with selectable text and native hover cursors**, keeping the real URL in the address bar. Switch back anytime to **read, scroll, copy text, or Cmd+F with 0 ms reload** (~6.4× less background RAM). Live reload triggers **only when you click or type** — under a **seamless Revive Cover** that prevents white flashes/scroll jumps and **replays your click & keystrokes** onto the live page.
2. **Hidden AI Workspaces for Any MCP or CLI Agent** — Claude Code, Codex, Cursor, Windsurf, Antigravity, Gemini CLI, OpenClaw, or shell scripts drive real Chromium windows using your logins — **invisible on screen, click-through, zero focus stealing**, over a local Unix socket (`0600`, no network port) plus a **sandboxed V8 light reader (`web_read`)** that extracts pages without opening a tab.
3. **100% Rust Above Chromium** — Tab freezing, SSIM verification, Revive Cover, macOS AppKit/CoreAnimation UI, hidden windows, MCP/CLI QuickJS server, sandboxed V8 broker, and encrypted local archive are all native Rust.

> **Experimental alpha (`v0.1.5-alpha`).** Please check [Known limitations](#known-limitations) before installing. No auto-updater and no promise of ongoing maintenance.

---

## Why TabRipple? (At a Glance)

| Feature | TabRipple Desktop | Chrome + Memory Saver | Playwright MCP | ego lite |
|---|---|---|---|---|
| **Read & scroll frozen tabs without reload** | **✅ Instant HTML/image copy (0 ms)** | ❌ Blank reload & wait | ❌ | ❌ |
| **Seamless wake + click/typing replay** | **✅ Revive Cover** | ❌ Jumps to top, drops click | — | — |
| **20-tab background RAM (20 min)** | **831 MB (6.4× less)** | 5,157–5,353 MB | — | — |
| **Hidden AI workspaces (zero focus steal)** | **✅ Invisible real windows** | ❌ | Headless only | Task spaces |
| **Shares your existing browser logins** | **✅ Per-profile / isolated** | — | ❌ Fresh profile | ✅ |
| **Works with any MCP client or CLI** | **✅ MCP stdio + `tabripple run`** | ❌ | MCP | CLI / Node |
| **Agent prompt tokens (7 tasks × 3 median)** | **4,311 tokens (21/21)** | — | 11,894 (21/21) | 5,991 (15/21*) |
| **Tabless sandboxed V8 reader (`web_read`)** | **✅ `tabripple-light`** | ❌ | ❌ | ❌ |
| **App stack & license** | **100% Rust above CEF · Apache-2.0** | Proprietary | Apache-2.0 | Proprietary |

---

## How it works

<p align="center">
  <img src="docs/assets/how-it-works-en.png" alt="How TabRipple Desktop works — live-look tab freezing and hidden AI workspaces" width="100%" />
</p>

- **Smart live-app protection:** Automatically detects tabs that update live (mail, chat, notifications) so they stay awake, plus manual pin-awake per tab or domain.
- **Safety enforced by the app:** One-time per-program approval, password/card/OTP fields always masked as `value=[hidden]`, `handoff` pauses for logins/CAPTCHAs/2FA, and fine-grained cookie/site isolation in `agent.json`.

---

## Quick start

### 1. Install (Developer ID signed & Apple notarized)
Download `TabRipple-Desktop-0.1.5-alpha-arm64.dmg` from [Releases](../../releases), drag **TabRipple Desktop** to `/Applications`, and launch it. *(The app must be running for agents to connect.)*

### 2. Connect any AI agent (MCP or CLI)

**Any MCP client (Cursor, Windsurf, Antigravity, Claude Desktop, etc.):**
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

**CLI one-liners:**
```sh
# Claude Code
claude mcp add tabripple -- "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" mcp

# Codex
codex mcp add tabripple -- "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" mcp
```

**Direct CLI (no MCP required — works from any agent or shell script):**
```sh
mkdir -p ~/.local/bin
ln -s "/Applications/TabRipple Desktop.app/Contents/MacOS/tabripple" ~/.local/bin/tabripple

tabripple run -e 'const p = open("https://example.com"); print(p.read().text.slice(0, 200)); print(finish());'
```

First connection prompts once per client program (`tabripple clients` to list/revoke). Full agent guide: [`agent/SKILL.md`](agent/SKILL.md) (also bundled inside the `.app`).

---

## Benchmarks

### Background RAM & Idle CPU (20 real websites, screen locked)

<p align="center">
  <img src="docs/assets/benchmark-en.png" alt="20 real sites locked-screen RAM and Idle CPU benchmark" width="100%" />
</p>

Measured `2026-12-02` on Apple M5 Pro (macOS 27.0.1, Chrome 158, earlier `--test-switches` build `a27eb5a`), 20 real sites, fresh profile, screen locked, median of 3 rounds:

| Metric (screen locked · 20 real sites) | TabRipple Desktop | Google Chrome | Chrome + Memory Saver |
|---|---:|---:|---:|
| Memory at 0 min / 5 min | 3,986 MB / 1,430 MB | 4,874 MB / 4,976 MB | 4,911 MB / 4,898 MB |
| **Memory at 20 min** | **831 MB** | **5,353 MB** | **5,157 MB** |
| **Idle CPU, min 10–20 (% of 1 core)** | **2.2%** | **75.5%** | **68.0%** |
| Processes at 20 min (renderers) | 12 (6) | 59 (53) | 60 (54) |
| Startup / median page load | 826 ms / 1,295 ms | 737 ms / 1,049 ms | 751 ms / 1,080 ms |

- **Honest caveats:** Page load speed is slower than Chrome. Active/visible-screen RAM, Speedometer, and FCP/LCP were **not measured**. Chrome Memory Saver discarded 0 tabs in this automated locked-screen setup (including an extra 60m round), which may be specific to DevTools-driven tabs.

### AI Agent Comparison: TabRipple vs ego lite vs Chrome (Playwright MCP)

<p align="center">
  <img src="docs/assets/agent-compare-en.png" alt="AI Agent Comparison: TabRipple vs ego lite vs Chrome" width="100%" />
</p>

7 public-page tasks × 3 rounds (21 runs per browser), `claude-sonnet-5-5`, median per run:

| Browser (interface) | Passed | Median prompt tokens | Cost / run | Wall time | Tool calls |
|---|---:|---:|---:|---:|---:|
| **TabRipple Desktop (single `run`, current)** | **21/21** | **4,311** *(neutral: 4,269)* | **$0.0080** *(0.0070)* | 8.5 s | 1 |
| **ego lite** (`ego-browser nodejs`) | 15/21* | 5,991 | $0.0099 | **5.3 s** | 1 |
| **Google Chrome** (Playwright MCP, headless) | 21/21 | 11,894 | $0.0078 | 6.3 s | 2 |
| TabRipple Desktop (legacy 28-tool MCP) | 21/21 | 50,489 | $0.0320 | 9.5 s | 3 |

- **Fair caveats:** Wall time is faster on ego lite (`5.3 s`) and Chrome (`6.3 s`) than TabRipple (`8.5 s`). `*`ego lite's 6 misses were 3 harness Bash-permission denials (`table`) and 3 runs where page evidence did not reach the model (`docs`/`chunks`); on the 15 runs where all three passed, ego lite used `6,220` tokens (`$0.011`, `6 s`). TabRipple's single `run` runs were executed later the same day (`3,950–5,872` tokens across 3 runs). Workspace design is inspired by ego-lite (MIT) and rewritten from scratch in Rust.

---

## Privacy, Security & Outbound Connections

Full details: [`SECURITY.md`](SECURITY.md) (vulnerability reporting, sandbox, vault, agent isolation, binary verification) and [`PRIVACY.md`](PRIVACY.md) (every outbound connection and what is stored locally).

- **Zero developer servers or telemetry:** TabRipple sends nothing to any author-run server. The `device-sync` feature is compiled out of public alpha builds, crash/usage reporting is off (no `crash_reporter.cfg`), and Chromium telemetry/ad switches are disabled in [`app/src/privacy.rs`](app/src/privacy.rs) (`--no-pings`, `--disable-domain-reliability`, `--disable-sync`, `signin.allowed=false`, `url_keyed_anonymized_data_collection.enabled=false`, `privacy_sandbox.m1.*=false`, `ModelQualityLogging` off). The only outbound traffic is the websites you open plus standard Chromium infrastructure (Chrome Web Store extension installs/updates, CRLSet security components, and default search/translate when used) — documented table-by-table in [`app/README.md`](app/README.md#밖으로-나가는-연결).
- **Encrypted local vault:** Frozen tab copies, saved sessions, archive records, live-app lists, and `agent.log` are encrypted on disk with **XChaCha20-Poly1305** using a random 256-bit key in macOS Keychain (`0600` files, `0700` folders; [`core/src/vault.rs`](core/src/vault.rs)).
- **Opt-in AI control & prompt-injection guards:** Agent access runs strictly over a local Unix socket (`0600`, no network port) and blocks every program until you explicitly approve it in an app dialog (completely inactive if unused). Password, card, and OTP inputs are always masked (`value=[hidden]`), Incognito tabs are never exposed, and `TabRipple Settings` / `agent.json` let you enable **isolated AI workspaces** (`isolate_workspaces`), separate browser profiles (`profile`), **sensitive-site hiding** (`hide_sensitive_sites` for banking/payment/password managers/`no-store` pages), read-only or hidden user tabs (`read_user_tabs`, `control_user_tabs`), and **egress lock** (`egress_lock_minutes`, prompting for confirmation before cross-site form submits, typing, query navigations, or `eval` after reading a logged-in page).
- **See your protection status in the app:** The in-app **Security & Privacy Status** card (`chrome://settings/?tabripple=security`) shows which protections are active. Because Safe Browsing is off in the public alpha, its Standard / Enhanced radio toggles on `chrome://settings/security` are disabled with a notice instead of suggesting protection that is not running. One click on the **Strict AI Security Mode** preset turns on isolated AI workspaces, sensitive-site hiding and hidden user-tab values, turns off AI control of your own tabs, and sets a 15-minute egress lock.
- **Verifiable open source:** Everything above is Apache-2.0 open source — if you prefer not to trust a prebuilt binary, audit the code and build from source below.

<details>
<summary>Verify the downloaded .dmg (checksum, signature, notarization)</summary>

```sh
# 1. SHA-256 checksum (both files from the official GitHub Release page, same folder;
#    also compare the hash with the one in the Release notes)
shasum -a 256 -c TabRipple-Desktop-0.1.5-alpha-arm64.dmg.sha256

# 2a. Publisher and hardened runtime (after copying the app to /Applications): this only prints.
#     Check for "Authority=Developer ID Application", compare "TeamIdentifier" with the Team ID in the
#     Release notes, and look for "flags=0x10000(runtime)".
codesign -dv --verbose=4 "/Applications/TabRipple Desktop.app"

# 2b. Signature integrity of the whole bundle, including nested frameworks and helpers
codesign --verify --deep --strict --verbose=2 "/Applications/TabRipple Desktop.app"

# 3. Gatekeeper / notarization assessment (any notarized Apple developer passes, so step 2a is what identifies the publisher)
spctl -a -vv -t exec "/Applications/TabRipple Desktop.app"
```

More detail, including `xcrun stapler validate`, is in [`SECURITY.md`](SECURITY.md#how-to-verify-downloaded-binaries-macos-dmg).

</details>

---

## Known limitations

- **macOS 13+ Apple Silicon (`arm64`) only** — no Windows, Linux, or Intel Mac builds.
- **Safe Browsing is disabled** — no commercial Web Risk proxy is configured; do not rely on this alpha as your sole anti-phishing browser.
- **No Widevine DRM** — Netflix, Disney+, etc. will not play.
- **No Touch ID / iCloud Keychain passkeys.**
- **Unbranded Chromium `Sec-CH-UA`** — strict portals (e.g. Apple ID / App Store Connect) may reject sign-in.
- **Korean-primary custom UI** — TabRipple Settings, AI overlay, and archive pages are currently Korean-primary (Chromium UI/menus follow your macOS language).
- **No auto-updater & device sync disabled** — `device-sync` is off in public alpha builds (a residual "Device sync" item from patch `0003` only opens Settings and sends zero network requests).
- **Windows of non-default profiles are not restored** — after you quit and relaunch, only Default-profile windows come back.

---

## Pure-Rust Architecture & Building from Source

```text
core/        Pure Rust controller: SSIM-verified HTML & visual freezing, Revive Cover, archive, session restore
app/         Pure Rust macOS CEF 156 host: AppKit/CoreAnimation UI, hidden workspaces, menus, build scripts
agent/       Pure Rust `tabripple` CLI + MCP server (QuickJS `run` runtime), workspaces, SKILL.md
light/       Pure Rust `tabripple-light` sandboxed V8 + html5ever reader & fetch broker (`web_read`)
sync/        Pure Rust device-sync client & HPKE/ChaCha20 wire crypto (`sync-proto`) — disabled in alpha
scripts/     `build-cef.sh` (codecs CEF), 6 Chromium patches (`patches/chromium/`), release tooling
```

<details>
<summary><strong>Build from source (macOS 13+ Apple Silicon · Xcode · CMake · Rust · Python 3)</strong></summary>

```sh
cd app
TABRIPPLE_SIGN_IDENTITY=- ./build.sh      # ad-hoc signed bundle: app/bundle/TabRipple Desktop.app
./install.sh --allow-no-codecs            # installs to /Applications
```

- **Stock CEF (default):** `build.sh` downloads prebuilt CEF 156 without proprietary codecs (H.264/AAC) and without `scripts/patches/chromium/` — notably patch `0002` (keeping named-profile hidden agent workspaces out of Chromium session restore).
- **Codecs + patched CEF (used for the released `.dmg`):** run `scripts/build-cef.sh` (takes several hours, 150 GB+ disk); `build.sh` auto-detects it.
- **Run `app/build.sh` once** before running `cargo` directly in `app/` (prepares `app/vendor/cef-dll-sys`).
- **Tests:** `cargo test --manifest-path core/Cargo.toml` · `agent/Cargo.toml` · `sync-proto/Cargo.toml` · `light/Cargo.toml --workspace`.

</details>

---

## License

Apache License 2.0 ([`LICENSE`](LICENSE)). Third-party notices (Chromium & CEF BSD-3-Clause, ego-lite MIT, deno_core & rquickjs MIT, unmodified MPL-2.0 crates) are in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and [`NOTICE`](NOTICE).
