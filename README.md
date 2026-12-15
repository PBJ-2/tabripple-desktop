<p align="center">
  <img src="docs/assets/hero-en.png" alt="TabRipple Desktop — Freezes idle tabs, runs AI agents out of sight" width="100%" />
</p>

<p align="center">
  <strong>English</strong> · <a href="README.ko.md">한국어</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.1.0--alpha-FF541C" alt="version" />
  <img src="https://img.shields.io/badge/status-experimental-red" alt="status" />
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B%20%C2%B7%20Apple%20Silicon-lightgrey" alt="platform" />
  <img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="license" />
</p>

**TabRipple Desktop** is an experimental macOS (Apple Silicon) browser built on Chromium (CEF 156) + Rust with two core ideas:

1. **Auto Tab Freezing** — idle tabs are replaced with saved copies (HTML/image) that run zero JavaScript and release ~84% of background RAM. Click a tab to wake it; pin tabs or sites awake anytime.
2. **Hidden AI Workspaces (MCP + CLI)** — **any MCP client or CLI agent** (Claude Code, Codex, Cursor, Windsurf, Antigravity, Gemini CLI, OpenClaw, or shell scripts) drives real Chromium windows using your logins — invisible on screen, never stealing focus, over a local Unix socket (`0600`, no network port).

> **Experimental alpha (`v0.1.0-alpha`).** Please read [Known limitations](#known-limitations) first. There is no auto-updater and no promise of ongoing maintenance.

---

## How it works

<p align="center">
  <img src="docs/assets/how-it-works-en.png" alt="How TabRipple Desktop works" width="100%" />
</p>

---

## Quick start

### 1. Install the app
Download the Developer ID signed & Apple notarized `.dmg` from [Releases](../../releases), drag **TabRipple Desktop** to `/Applications`, and launch it. *(The app must be running for agents to connect.)*

### 2. Connect any AI agent

**Any MCP client (Cursor, Windsurf, Antigravity, Claude Desktop, etc.)** — add to your MCP config:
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

On first connection, TabRipple shows a one-time approval prompt per client program (`tabripple clients` to list/revoke). Full agent guide: [`agent/SKILL.md`](agent/SKILL.md) (also bundled at `TabRipple Desktop.app/Contents/Resources/SKILL.md`).

---

## Benchmarks

<p align="center">
  <img src="docs/assets/benchmark-en.png" alt="Memory and Idle CPU benchmark" width="100%" />
</p>

Measured `2026-12-02` on Apple M5 Pro (macOS 27.0.1, Chrome 158, earlier `--test-switches` build `a27eb5a`). 20 real websites opened in a fresh profile, left idle for 20 min with the screen **locked** (background state only, median of 3 rounds):

| Metric (screen locked, 20 real sites) | TabRipple Desktop | Google Chrome | Chrome + Memory Saver |
|---|---:|---:|---:|
| Memory at 0 min (all 20 live) | 3,986 MB | 4,874 MB | 4,911 MB |
| Memory at 5 min | 1,430 MB | 4,976 MB | 4,898 MB |
| **Memory at 20 min** | **831 MB** | **5,353 MB** | **5,157 MB** |
| **Idle CPU, min 10–20 (% of 1 core)** | **2.2%** | **75.5%** | **68.0%** |
| Processes at 20 min (renderers) | 12 (6) | 59 (53) | 60 (54) |
| Launch to first load / median page load | 826 ms / 1,295 ms | 737 ms / 1,049 ms | 751 ms / 1,080 ms |

- **Honest caveats:** Page load speed is slower than Chrome. Active/visible-screen RAM, Speedometer, and FCP/LCP were **not measured**. Chrome Memory Saver discarded 0 tabs in this automated locked-screen setup (including an extra 60m round), which may be specific to DevTools-driven tabs.

### AI agent benchmark: TabRipple vs ego lite vs Chrome

<p align="center">
  <img src="docs/assets/agent-compare-en.png" alt="AI Agent Comparison: TabRipple vs ego lite vs Chrome" width="100%" />
</p>

7 small public-page tasks × 3 rounds (21 runs per browser), `claude-sonnet-5-5`, median per run:

| Browser (interface) | Passed | Median prompt tokens | Cost / run | Wall time | Tool calls |
|---|---:|---:|---:|---:|---:|
| **TabRipple Desktop (single `run`, current)** | **21/21** | **4,311** *(neutral: 4,269)* | **$0.0080** *(0.0070)* | 8.5 s | 1 |
| **ego lite** (`ego-browser nodejs`) | 15/21* | 5,991 | $0.0099 | **5.3 s** | 1 |
| **Google Chrome** (Playwright MCP, headless) | 21/21 | 11,894 | $0.0078 | 6.3 s | 2 |
| TabRipple Desktop (legacy 28-tool MCP) | 21/21 | 50,489 | $0.0320 | 9.5 s | 3 |

- **Fair caveats:** Wall time is faster on ego lite (`5.3 s`) and Chrome (`6.3 s`) than TabRipple (`8.5 s`). `*`ego lite's 6 misses were 3 harness Bash-permission denials (`table`) and 3 runs where page evidence did not reach the model (`docs`/`chunks`); on the 15 runs where all three succeeded, ego lite used `6,220` tokens (`$0.011`, `6 s`). TabRipple's single `run` runs were executed later the same day (across 3 runs: `3,950–5,872` tokens, `20–21/21`). TabRipple's workspace architecture is inspired by ego-lite (MIT) and rewritten in Rust.

---

## Known limitations

- **macOS 13+ Apple Silicon (`arm64`) only** — no Windows, Linux, or Intel Mac builds.
- **Safe Browsing is disabled** — no commercial Web Risk proxy is configured; do not rely on this alpha as your primary anti-phishing browser.
- **No Widevine DRM** — Netflix, Disney+, etc. will not play.
- **No Touch ID / iCloud Keychain passkeys.**
- **Unbranded Chromium `Sec-CH-UA`** — strict portals (e.g., Apple ID / App Store Connect) may reject sign-in.
- **Korean-primary custom UI** — TabRipple Settings, AI overlay, and archive pages are currently in Korean (Chromium UI/menus follow your macOS language).
- **No auto-updater & device sync disabled** — the `device-sync` feature is off in public alpha builds (a residual "Device sync" item in the profile menu from patch `0003` simply opens Settings and makes zero network requests).

---

## Architecture & building from source

```text
core/        Rust controller (tab freezing, saved copies, archive, session restore)
app/         macOS CEF 156 host, native UI/menus, AI indicator, build/install scripts
agent/       `tabripple` CLI + MCP server (`run` on QuickJS), workspaces, SKILL.md
light/       `tabripple-light` sandboxed V8/html5ever reader (`web_read`)
sync/        Device-sync client & wire crypto (`sync-proto`) — disabled in alpha
scripts/     `build-cef.sh` (codecs CEF), 5 Chromium patches (`patches/chromium/`), release tools
```

<details>
<summary><strong>Build instructions (macOS 13+ Apple Silicon · Xcode · CMake · Rust · Python 3)</strong></summary>

```sh
cd app
TABRIPPLE_SIGN_IDENTITY=- ./build.sh      # ad-hoc signed bundle: app/bundle/TabRipple Desktop.app
./install.sh --allow-no-codecs            # installs to /Applications
```

- **Stock CEF (default):** `build.sh` downloads prebuilt CEF 156 without proprietary codecs (H.264/AAC) and without `scripts/patches/chromium/` — notably patch `0002` (keeping named-profile hidden agent workspaces out of Chromium session restore).
- **Codecs + patched CEF (used for the released `.dmg`):** run `scripts/build-cef.sh` (takes several hours, 150 GB+ disk); `build.sh` auto-detects the build.
- **Run `app/build.sh` once** before invoking `cargo` directly in `app/` (it prepares `app/vendor/cef-dll-sys`).
- **Tests:** `cargo test --manifest-path core/Cargo.toml` · `agent/Cargo.toml` · `sync-proto/Cargo.toml` · `light/Cargo.toml --workspace`.

</details>

---

## License

Apache License 2.0 ([`LICENSE`](LICENSE)). Third-party notices (Chromium & CEF BSD-3-Clause, ego-lite MIT, deno_core & rquickjs MIT, unmodified MPL-2.0 crates) are in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and [`NOTICE`](NOTICE).
