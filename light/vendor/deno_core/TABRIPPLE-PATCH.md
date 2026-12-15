# TabRipple patch to deno_core 0.412.0

Upstream: https://github.com/denoland/deno_core (crates.io `deno_core` 0.412.0), MIT.
This is the upstream 0.412.0 package except the changes below. Wired in through `[patch.crates-io]`
in the workspace `Cargo.toml`; the vendored crate is excluded from the workspace members.
Every change is marked `TabRipple patch`.

Why: the HTML module map is keyed by request URL, but `import.meta.url` is the response's final
URL (or the document base URL for an inline module). Upstream names a module by its found URL
(redirects are aliased, so two request URLs that redirect to the same URL become one module) and
sets `import.meta.url` to that name. The two cannot be separated through the public API.

1. `ModuleLoader::import_meta_url(&self, module_name) -> Option<String>` (`modules/loaders.rs`),
   default `None` (unchanged behaviour).
2. `host_initialize_import_meta_object_callback` (`runtime/bindings.rs`) sets `import.meta.url` to
   that value when it is `Some`. `import.meta.resolve` still resolves against the module name.
