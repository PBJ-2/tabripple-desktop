# Third-party notices

TabRipple Desktop is licensed under the Apache License, Version 2.0 (`LICENSE`). It is built on, links or bundles the third-party components below, each used under its own license. Nothing here changes the license of those components.

## Chromium and the Chromium Embedded Framework (CEF)

The browser engine is Chromium, embedded through CEF 156 (Chromium 156). The app bundle contains the Chromium Embedded Framework. Both are BSD-3-Clause licensed. Chromium and CEF in turn contain many further third-party components; their notices are in `CREDITS.html` and `CEF-LICENSE.txt`, bundled in `TabRipple Desktop.app/Contents/Resources/` (and shipped with every CEF distribution). `scripts/build-cef.sh` rebuilds CEF from the upstream sources with the patches in `scripts/patches/chromium/` applied; the patches are Apache-2.0 like the rest of this repository.

### Chromium

```
Copyright 2015 The Chromium Authors

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google LLC nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### Chromium Embedded Framework

```
Copyright (c) 2008-2020 Marshall A. Greenblatt. Portions Copyright (c)
2006-2009 Google Inc. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the name Chromium Embedded
Framework nor the names of its contributors may be used to endorse
or promote products derived from this software without specific prior
written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## ego-lite (ego-browser agent layer)

The design of `tabripple-agent` follows the open agent layer of ego-lite (https://github.com/citrolabs/ego-lite, `package/ego-browser/`
and its `docs/native-snapshot-ref-requirement.md`). The code here is written from scratch in Rust; no ego-lite source file is included.
The ideas and a few rules were ported, and the wording of some documentation (the compaction rules in `agent/src/snapshot.rs`, the ref lifecycle
in `agent/src/refs.rs`, the agent guide in `agent/SKILL.md`) follows the original, so the license notice is kept:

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

## Light engine third-party components (`light`)

The `web_read` tool runs the helper `tabripple-light`. Its reading engine (`light/engine`), the helper and the fetch broker are TabRipple's own
code (Apache-2.0). They are built on these third-party components, pulled in through Cargo (see `light/Cargo.lock`) and used under
their own licenses:

- V8 (BSD-3-Clause), as the prebuilt static library downloaded by the `v8` crate (rusty_v8, MIT).
- deno_core 0.412.0 (MIT), vendored in `light/vendor/deno_core` with a small patch (`TABRIPPLE-PATCH.md`: one loader hook for `import.meta.url`).
- html5ever 0.39.0 (MIT OR Apache-2.0), vendored in `light/vendor/html5ever` with a small patch (`TABRIPPLE-PATCH.md`: tokenizer attribute
  duplicate check and per-tag limits), upstream `LICENSE-MIT` and `LICENSE-APACHE` kept; markup5ever (MIT OR Apache-2.0).
- selectors, cssparser, dtoa-short (Servo, MPL-2.0) and cooked-waker (MPL-2.0), used unmodified from crates.io; their source is available there.
- hyper, rustls, tokio-rustls, tokio, http and related crates (MIT OR Apache-2.0); ring (Apache-2.0 AND ISC); rustls-webpki and untrusted (ISC);
  webpki-roots (CDLA-Permissive-2.0); brotli and its allocator crates (BSD-3-Clause/MIT), subtle (BSD-3-Clause); encoding_rs (MIT OR Apache-2.0
  and BSD-3-Clause); sourcemap (BSD-3-Clause); debugid and calendrical_calculations (Apache-2.0); ICU4X crates and data (Unicode-3.0);
  psl (MIT OR Apache-2.0, data from the Public Suffix List, MPL-2.0).

The Apache License 2.0 text for the Apache-2.0 components above is in `light/LICENSE-APACHE`.

## psl (Public Suffix List)

`tabripple-agent` uses the `psl` crate (MIT OR Apache-2.0; its data is derived from the Public Suffix List, MPL-2.0, https://publicsuffix.org/)
to decide which site a partitioned cookie belongs to (`agent/src/light.rs`).

## deno_core

Vendored in `light/vendor/deno_core` with a small patch (`TABRIPPLE-PATCH.md`). Its license file is `light/vendor/deno_core/LICENSE`:

```
MIT License

Copyright 2018-2026 the Deno authors

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## MPL-2.0 crates

The following crates are licensed under the Mozilla Public License 2.0 (https://www.mozilla.org/MPL/2.0/). They are used unmodified, as published on crates.io, at the versions pinned in the `Cargo.lock` files of this repository. Their source code is available from crates.io:

- `cssparser` 0.34.0: https://crates.io/crates/cssparser
- `selectors` 0.26.0: https://crates.io/crates/selectors
- `cooked-waker` 5.0.0: https://crates.io/crates/cooked-waker
- `dtoa-short` 0.3.5: https://crates.io/crates/dtoa-short

## Familjen Grotesk (SIL Open Font License 1.1)

A Latin subset of the font is used only as a test fixture (`core/tests/fixtures/hybrid/Familjen-Latin.woff2`) and is not part of the app. License text, also in `core/tests/fixtures/hybrid/Familjen-OFL.txt`:

```
Copyright 2021 The Familjen Grotesk Project Authors (https://github.com/Familjen-Sthlm/Familjen-Grotesk)

This Font Software is licensed under the SIL Open Font License, Version 1.1.
This license is copied below, and is also available with a FAQ at:
http://scripts.sil.org/OFL


-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```

## Other Rust crates

All other dependencies are ordinary Cargo crates (mostly MIT, Apache-2.0 or MIT OR Apache-2.0, plus a few BSD, ISC, Unicode-3.0 and CDLA-Permissive-2.0 crates) pulled from crates.io and listed in the `Cargo.lock` files. Their license files travel with their sources in the Cargo registry.
