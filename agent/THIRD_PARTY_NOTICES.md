# Third-party notices

## ego-lite (ego-browser agent layer)

The design of `tabripple-agent` follows the open agent layer of ego-lite (https://github.com/citrolabs/ego-lite, `package/ego-browser/`
and its `docs/native-snapshot-ref-requirement.md`). The code here is written from scratch in Rust; no ego-lite source file is included.
The ideas and a few rules were ported, and the wording of some documentation (the compaction rules in `src/snapshot.rs`, the ref lifecycle
in `src/refs.rs`, the agent guide in `SKILL.md`) follows the original, so the license notice is kept:

Ported from ego-lite:

- Task spaces: one isolated agent window per goal that shares the user's profile (here: workspaces).
- Snapshot format: indented accessibility tree lines with `[ref=N]` for actionable nodes, iframe content included.
- Snapshot compaction: omit blank text, omit empty unnamed containers, replace an unnamed container with its only child,
  keep named or semantic nodes and iframes, preserve order and refs.
- Ref semantics: a ref is bound to a frame and a backend node; the same node keeps its ref across snapshots; refs are never reused;
  a full snapshot replaces the active set while a subtree snapshot keeps the others; a changed document makes refs stale and the caller
  must take a new snapshot (no role/name fallback).
- Action contract: clicks need an enabled element and a real hit target; actions report the resulting page state; waiting on conditions
  instead of fixed delays; scrolling into view before acting.
- Agent guide structure (workflow of observe, act, verify).

MIT License

Copyright (c) 2026 CitroLabs

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Compact script runtime

The `tabripple` CLI embeds `rquickjs` and its QuickJS engine, pulled in through Cargo and used under the MIT license reproduced above. The desktop app does not link this optional runtime.

- rquickjs: Copyright (c) 2020 Mees Delzenne.
- QuickJS: Copyright (c) 2017–2024 Fabrice Bellard; Copyright (c) 2017–2024 Charlie Gordon;
  Copyright (c) 2023–2025 Ben Noordhuis; Copyright (c) 2023–2025 Saúl Ibarra Corretgé.

## Light engine third-party components (`../light`)

The `web_read` tool runs the helper `tabripple-light`. Its reading engine (`../light/engine`), the helper and the fetch broker are TabRipple's own
code (Apache-2.0). They are built on these third-party components, pulled in through Cargo (see `../light/Cargo.lock`) and used under
their own licenses:

- V8 (BSD-3-Clause), as the prebuilt static library downloaded by the `v8` crate (rusty_v8, MIT).
- deno_core 0.412.0 (MIT), vendored in `../light/vendor/deno_core` with a small patch (`TABRIPPLE-PATCH.md`: one loader hook for `import.meta.url`).
- html5ever 0.39.0 (MIT OR Apache-2.0), vendored in `../light/vendor/html5ever` with a small patch (`TABRIPPLE-PATCH.md`: tokenizer attribute
  duplicate check and per-tag limits), upstream `LICENSE-MIT` and `LICENSE-APACHE` kept; markup5ever (MIT OR Apache-2.0).
- selectors, cssparser, dtoa-short (Servo, MPL-2.0) and cooked-waker (MPL-2.0), used unmodified from crates.io; their source is available there.
- hyper, rustls, tokio-rustls, tokio, http and related crates (MIT OR Apache-2.0); ring (Apache-2.0 AND ISC); rustls-webpki and untrusted (ISC);
  webpki-roots (CDLA-Permissive-2.0); brotli and its allocator crates (BSD-3-Clause/MIT), subtle (BSD-3-Clause); encoding_rs (MIT OR Apache-2.0
  and BSD-3-Clause); sourcemap (BSD-3-Clause); debugid and calendrical_calculations (Apache-2.0); ICU4X crates and data (Unicode-3.0);
  psl (MIT OR Apache-2.0, data from the Public Suffix List, MPL-2.0).

The Apache License 2.0 text for the Apache-2.0 components above is in `../light/LICENSE-APACHE`.

## psl (Public Suffix List)

`tabripple-agent` uses the `psl` crate (MIT OR Apache-2.0; its data is derived from the Public Suffix List, MPL-2.0, https://publicsuffix.org/)
to decide which site a partitioned cookie belongs to (`src/light.rs`).
