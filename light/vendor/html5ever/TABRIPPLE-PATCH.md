# TabRipple patch to html5ever 0.39.0

Upstream: https://github.com/servo/html5ever (crates.io `html5ever` 0.39.0), MIT OR Apache-2.0.
`LICENSE-MIT` and `LICENSE-APACHE` are the upstream files, unchanged. Everything else is the
upstream 0.39.0 package except the changes below. Wired in through `[patch.crates-io]` in the
workspace `Cargo.toml`; the vendored crate is excluded from the workspace members.

Only `src/tokenizer/mod.rs` changed. Every change is marked `TabRipple patch`.

1. Duplicate attribute check: `finish_attribute` compared the new name with every earlier
   attribute of the tag (O(n) per attribute, O(n^2) per tag; 160,000 attributes took about 25 s).
   It now uses a per-tag `HashSet<LocalName>` cleared in `discard_tag`.
2. Per-tag limits: new `TokenizerOpts::max_attrs_per_tag` and `max_attr_bytes_per_tag`
   (default `usize::MAX`, so behaviour is unchanged unless set). Past a limit the attribute is
   dropped and `Tokenizer::attr_limit()` returns `Some(AttrLimit::Count | AttrLimit::Bytes)`
   from then on. The sink reads it after each `feed` and stops parsing.
   Bytes are charged as they are appended (`charge_attr_bytes`, used by the `push_name`,
   `push_value` and `append_value` shorthands and `create_attribute`), duplicates and unfinished
   attributes included; once over the cap the rest is dropped and `attr_limit()` is set at once.
   `Tokenizer::attr_bytes_held()` reports the unfinished attribute's size (for tests).
3. The two in-crate tests that build `TokenizerOpts` by hand got `..Default::default()`.

To update: re-vendor the new upstream version and re-apply the changes above.
