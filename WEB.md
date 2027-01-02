# Run a Rune app in the browser

Rune's experimental web target renders the app through WebGPU on one canvas,
marked `data-rune-canvas`, and falls back to the CPU renderer (`CpuPainter`) when WebGPU is
unavailable; a full-window page shows a CPU canvas first (see
[Two canvases while starting](#two-canvases-while-starting)). The WebGL2 GPU renderer was retired
(`#7654`, `#7994`); the optional JS-only WebGL2 `texSubImage2D` path in `cpu_canvas_gl.js` is only
a dirty-rect uploader for CPU-rendered frames, not a GPU renderer. It uses the same Rust
views, layout, glyph atlas and shaders as native. GPU initialization is asynchronous; the
runtime stays on the browser's main thread and requests frames only while work is pending.

## Build the example

Install the wasm target, Python 3.11 or newer, and the wasm-bindgen CLI version in Cargo.lock:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.129 --locked
scripts/web-build.sh web-hello --out target/web
```

Serve the entire output folder over HTTPS, including `snippets/`. A local HTTP server on
`localhost` also works for development. The host must serve `.wasm` as `application/wasm`.
No application server, SharedArrayBuffer, COOP or COEP headers are required.
Release builds content-address each `snippets/<crate>-<sha256>/` folder by the SHA-256 of its
files and stamp 16-hex `?v=<sha256>` query strings into the generated `index.html` (and
`loader.js` under the deprecated `--dual-gpu` flag), so CDNs and browser caches pick up updated JS, Wasm, and
`wasm-bindgen` snippets as soon as `index.html` refreshes.
`--opt` additionally runs an installed `wasm-opt -Oz` (1x pass) and compares it against the
unoptimized module by Brotli-11 size (falling back to gzip-9 when Brotli is unavailable; ties
break by raw size), keeping whichever transfers fewer bytes. Because `-Oz` can shrink raw bytes
while growing the compressed payload, `web-build.sh` keeps the unoptimized module and prints a note
to `stderr` when `-Oz` makes transfer size worse; the default build does not need `wasm-opt`.
`--size` selects the slower, smaller release preset (`CARGO_PROFILE_RELEASE_OPT_LEVEL=z`,
`CARGO_PROFILE_RELEASE_LTO=fat`, `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`,
`CARGO_PROFILE_RELEASE_PANIC=abort`) and runs that same transfer-size-guarded `wasm-opt -Oz`
whenever `wasm-opt` is on `PATH` (default builds remain unchanged and each
`CARGO_PROFILE_RELEASE_*` variable can still be overridden in the environment).
Pass `--opt-by brotli` to trial `-Oz`, `-Os`, `-O3`, and the unoptimized module (~3x `wasm-opt`
passes) for the smallest Brotli output, `--opt-by raw` to run 1x `-Oz` and keep the smaller raw
byte count, or `--opt-level z|s|3|none` to force a level or skip `wasm-opt`.
A release build drops the wasm's function-name section, so a panic's stack shows offsets
instead of Rust names; `--names` keeps it for profiling, and `--dev` builds always keep it.
`--size-report` (or `--report`, and `--report-json` for machine-readable output) keeps the
function-name section on a temporary copy while still stripping the shipped `app_bg.wasm`, then
prints raw, gzip, and Brotli sizes, shallow panic/formatting code bytes (`panic_fmt`), embedded
`.rs` source-path strings in the `data` section (`source_paths`), a per-section breakdown,
per-crate code bytes (`crates` capped to the top 20, plus uncapped `all_crates` in JSON, and a
rolled-up `text-full` subtotal across `rune_font`, `rune_justify`, `rune_text`, `rune_text_fonts`,
`rune_text_raster`, `rune_text_types`, and `rune_unicode`, exposed as `text_full` in JSON), and top
functions (plus `twiggy top`/`dominators` when `twiggy` is installed). Without `--size-report`,
the script prints raw and gzip wasm sizes. Configure gzip or Brotli on the static host to get
the corresponding transfer size.

```text
usage: web-build.sh PACKAGE [--example NAME] [--features LIST] [--no-default-features] [--out DIR] [--opt] [--opt-level z|s|3|none] [--opt-by brotli|raw] [--size] [--strip-panics] [--strip-debug-fmt] [--size-report|--report] [--report-json] [--dev] [--watch] [--no-html] [--names] [--dual-gpu] [--webgl-feature FEATURE]
```

`--dual-gpu` (`--split-webgl`), `--webgl-feature`, and `--webgl-lto` are deprecated; see
[Dual-variant compatibility builds](#dual-variant-compatibility-builds---dual-gpu-deprecated).

The script builds with the toolchain's own cargo (`rustup which cargo`), not a `cargo` wrapper
on `PATH` that might build on another machine, and stops with a message if the wasm isn't in
the local target folder afterwards. Set `CARGO` to pick the cargo binary.

The example is a scrollable message list with a composer, Send and Copy last. Its title
opens an external link. Refreshing resets the in-memory messages.

### Per-crate size ratchet

`scripts/check-wasm-size-ratchet.mjs` compares a `--report-json` report (single-module or
`--split` with `main`, `shared`, and lazy chunks) against a checked-in baseline JSON
(`perf/wasm-size-baseline.json` by default). It reads the uncapped `all_crates` list and fails when
any module (`raw` or `brotli`) or crate (`code` bytes) grows by more than `max(2%, 16 KiB)`, naming
each entry and its delta. Reports without a wasm name section fail closed when the baseline tracks
crates, and shrinks past the threshold are reported (pass `--require-tighten` to require lowering
the baseline in the same change).

```sh
scripts/web-build.sh kit-gallery --size --no-html --report-json --out target/kit-gallery-web > target/kit-gallery-report.json
node scripts/check-wasm-size-ratchet.mjs --report target/kit-gallery-report.json --baseline perf/wasm-size-baseline.json
# Seed or intentionally update the baseline:
node scripts/check-wasm-size-ratchet.mjs --report target/kit-gallery-report.json --baseline perf/wasm-size-baseline.json --package kit-gallery --update
```

In CI, `.github/workflows/wasm-size.yml` enforces `perf/wasm-size-baseline.json` on
`examples/kit-gallery` on a SHA-gated 6-hourly schedule on `dev`, on manual `workflow_dispatch`,
and on pull requests labeled `wasm-size` (keeping the ~9-minute fat-LTO build off ordinary PR
checks). The check fails closed if the baseline is missing or any module or crate exceeds the
threshold, and reports shrinks past threshold without blocking. Each run uploads the JSON report
and `wasm-size-baseline.candidate.json` as the `wasm-size-kit-gallery` artifact so you can copy
the candidate into `perf/wasm-size-baseline.json` when intentionally growing or tightening it.

### Panic strings and formatting code (stable vs nightly)

Use `--size-report` / `--report-json` to measure what panic, formatting, and source-location data
cost in your build before changing toolchains:

- **`Panic/fmt` (`panic_fmt`)** sums shallow code bytes of named functions in panic/abort/unwind
  machinery (`panic`) and `core::fmt`/`alloc::fmt`/`std::fmt` machinery (`fmt`, with `debug_fmt`
  broken out for `Debug` impls and `core::fmt::builders::Debug*`). Because this is shallow
  symbol attribution, inlined formatting stays in its caller and transitive-only callees are not
  included; install `twiggy` to inspect retained dominators.
- **`Paths` (`source_paths`)** scans the shipped `data` section for embedded `.rs` path strings
  (including packed, non-NUL-terminated Rust `&'static str` literals) and reports total and
  Rune-attributed counts and bytes.

On **stable Rust** (this repo pins `1.99.1`), `-C panic=immediate-abort`
([`rust-lang/rust#147286`](https://github.com/rust-lang/rust/issues/147286), which also requires
`-Z build-std`), `-Z location-detail=none`
([`rust-lang/cargo#14511`](https://github.com/rust-lang/cargo/issues/14511)), and
`-Z fmt-debug=none|shallow` ([`rust-lang/rust#129709`](https://github.com/rust-lang/rust/issues/129709))
remain nightly-only, so `rustc` still emits `core::panic::Location` (file, line, column) at every
`#[track_caller]` call into `core`/`std` (slice/`Vec` indexing, `RefCell::borrow`, division,
`Option::unwrap`).

To strip panic-formatting code and embedded `.rs` source paths on **stable Rust** without nightly or
`rust-src`, pass the opt-in `--strip-panics` flag to `scripts/web-build.sh` (release-only,
`panic = "abort"`, composable with `--size` and `--split`):

```sh
scripts/web-build.sh my-app --size --strip-panics --size-report --out target/web
# Optional: also stub <T as core::fmt::Debug>::fmt to return Ok(()) (empty, like -Z fmt-debug=none):
scripts/web-build.sh my-app --size --strip-panics --strip-debug-fmt --out target/web
# Or run the rewriter directly on a named .wasm before stripping its name section:
rune strip-panics app.wasm -o app.stripped.wasm
```

What `--strip-panics` does:

- **Preserves `runepanic` and teardown:** Compiles the `wasm32` target with
  `--cfg rune_strip_panics` (and `--remap-path-prefix` for the workspace root alongside `$HOME` and
  `$CARGO_HOME`), skipping `std::panic::set_hook` and `PanicHookInfo` formatting while exporting a
  tiny `__rune_panic_notify` entry point. `rune strip-panics` rewrites guaranteed-diverging
  (`-> !`) `core`/`alloc`/`std` panic-entry functions to call `__rune_panic_notify` and then
  execute `unreachable` (OOM, `nounwind`, and cleanup-panic entry points trap directly without
  calling the hook; non-diverging helpers such as `set_hook`, `take_hook`, `catch_unwind`, and
  `panic_count` are untouched). On a panic, Rune still disconnects observers/listeners/GPU
  surfaces, marks `data-rune-panicked="true"`, dispatches `runepanic` with
  `detail: { message: "panic (details stripped)", location: null, phase, island }`, and runs
  `App::on_panic` (previously chained `std::panic::set_hook` handlers and `panic = "unwind"`
  `App::recover_panics` do not run). Pass `--no-hook` to `rune strip-panics` to emit bare
  `unreachable` instead.
- **Drops dead panic/formatting code:** Runs a conservative pure-Rust reachability pass that
  collapses newly unreachable defined function bodies to `unreachable` without remapping function
  indices, then lets `wasm-bindgen` and (when `wasm-opt` is on `PATH`)
  `wasm-opt --dce --vacuum --remove-unused-module-elements --remove-unused-names` drop the dead
  stubs and unused module elements before the normal `-Oz` pass.
- **Scrubs embedded `.rs` source paths:** Zeroes `core::panic::Location` file-path bytes (plus
  `len`, `line`, and `col`, leaving a non-null pointer so `Location::file()` reads as `""`) and
  remaining root-anchored `.rs` path strings in the `data` section without shifting linear-memory
  offsets or touching adjacent packed literals or `scheme://` URLs. When active `i32.const` segments
  are disjoint on a defined 32-bit memory with no `memory.init`/`data.drop`, leading/trailing and
  `>= 16`-byte interior zero runs are trimmed/split (updating `DataCount` when present) so raw
  bytes shrink as well as gzip/Brotli.
- **Optional `--strip-debug-fmt`:** Replaces `<T as core::fmt::Debug>::fmt` bodies matching
  `(i32, i32) -> i32` with `Ok(())` (`i32.const 0`), matching `-Z fmt-debug=none`. Keep this off if
  your app renders `{:?}` output on non-panic paths.

To minimize `core::fmt` and diagnostic strings on **stable**:

- **Drop unused default features** with `default-features = false` on `rune`, especially
  `devtools`, `tooling`, `hot` (motion gate, playground, and rewind in `crates/rune-devtools`),
  `memory-inspect`, and `json` when unused. Omit `a11y-tree`/`accessibility` only if the app does
  not need accessibility.
- **Strip release logs at compile time** by enabling `rune-log/release_max_level_off` (or
  `release_max_level_error` / `release_max_level_warn`) so disabled log levels and their format
  strings compile away when `debug_assertions` is off.
- **Main remaining `core::fmt` call sites** in web builds are `crates/rune/src/platform/web/`
  (GPU, handover, health, recovery, and `cpu_canvas` diagnostics plus `panic_hook`),
  `crates/rune-runtime-a11y` (audit, actions, and web mirror), `crates/rune-runtime` (commit and
  layout diagnostics), and `Debug`/`Display` impls reachable from error and panic paths.

Apps that can ship from a **nightly** toolchain with `rust-src` can pass
`scripts/web-build.sh <pkg> --size --build-std`, which enables `-Z build-std=std,panic_abort`,
`-Z build-std-features=optimize_for_size`, `-C panic=immediate-abort`, and
`-Z location-detail=none` (note that `panic=immediate-abort` skips the panic hook and therefore
does not dispatch `runepanic`).

## Edit and reload

`--dev` builds fast instead of small: the debug profile without debug info, with dependencies
(Rune included) at opt-level 1 and your package unoptimized, in its own `web-dev` target folder
so it never rebuilds the release cache. It skips `--opt`. The wasm is about twice the release
size; don't ship it. On `web-hello`, a one-line change rebuilds in about 2 s, against 12 s for
a release build.

`--watch` rebuilds whenever a file in a workspace member changes (polling, no extra tools), and
the page reloads itself after each successful build. Serve the folder from a second terminal:

```sh
scripts/web-build.sh web-hello --dev --watch
python3 -m http.server 8000 -d target/web   # then open http://localhost:8000
```

WebGPU works over plain HTTP on `localhost`; from another machine the page needs HTTPS. In
watch mode the script writes `reload.js`, which polls `.stamp` in the same folder and reloads
when a build changes it, and the generated page dynamically cache-busts `app.js` and
`app_bg.wasm` on each reload (non-watch builds stamp deterministic 16-hex SHA-256 `?v=` hashes
instead). A failed build leaves the page as it was. Each build stages its files in `.next`,
renames them into place, and prunes stale build-managed artifacts while preserving custom files
(such as an unmarked `index.html`, `favicon.ico`, or `_headers`), so a page loading mid-build
gets one build's `app.js` and `app_bg.wasm`.

Under `--dev --watch`, the generated page updates without calling `location.reload()`:

- **In-page module swap with live WebGPU reuse (single-module and `--split` fallback):** The page
  pre-fetches `app.js` and streams/compiles `app_bg.wasm` while the current frame stays visible,
  saves `App::dev_state`, and exits the running instance through `window.__runeDevTeardown`. In
  debug builds, teardown parks the live WebGPU `GPUAdapter`, `GPUDevice` (after releasing the old
  module's scratch pools and mipmap cache, and keeping its negotiated canvas profile), and
  Rune-owned `<canvas>` on `globalThis.__runeDevGpu` for one-shot adoption by the next module. The
  new module adopts them synchronously via the same path as `App::with_gpu`, skipping
  `requestAdapter`, `requestDevice`, swapchain probing, and `CpuCanvas` boot while keeping the
  document and loaded `document.fonts` intact. If the parked device was lost, lacks a newly
  required feature, or the app switches to `CpuFirst::Only` / supplies its own `App::with_gpu`,
  Rune destroys the parked handle and initializes cleanly. Full-module swaps still re-run
  `App::init` and reset in-memory state unless the app opts in with `App::dev_state(save, restore)`,
  which carries opaque bytes across swaps and reloads via `sessionStorage` (no-op in release
  builds; see `examples/web-hello`). If teardown or startup fails, `reload.js` falls back to
  `location.reload()`.
- **Cold split-chunk hot-swap (`--split --dev --watch`):** Before tearing down `main`, the page
  calls `splitLoader.hotSwap(manifestUrl, { cacheBust })`. When `main.hash` (canonical `main`
  bytes excluding `rune_build_id`), `shared.hash`, `chunk_tag`, chunk order, and every chunk's
  declared `imports` and `split_points` are unchanged, only changed cold chunks are updated:
  already-loaded changed chunks are fetched, verified, checked for compatible Wasm imports,
  in-bounds `Table(0)` active element ranges, and active data-segment ranges contained within the
  previously loaded chunk's ranges, then re-instantiated directly into the live `Table(0)`. The
  page then calls `window.__runeDevRebuild(buildId)` to advance the Rust split loader's pinned
  `build_id`, clear cached memos, invalidate layout and the view tree (and notify `rune::hot`'s
  hub when the `hot` feature is enabled), and request an urgent redraw — keeping `main`, the GPU
  device, and all in-memory app state alive without re-running `App::init`. Unloaded changed
  chunks simply have their manifest entry refreshed for their next lazy load. Whenever `main`,
  `shared`, imports, `Table(0)` bounds, or active data-segment layout change, it falls back
  automatically to the in-page module swap above with `App::dev_state` and the adopted WebGPU
  device/canvas.
- **Relationship to `rune dev` and `rune/hot`:** `rune dev` (with `dx`/`subsecond` function-body
  patching and native `cdylib` reload) remains the desktop dev loop; web builds use
  `scripts/web-build.sh --dev --watch` (or `--split --dev --watch`). The `rune/hot` Cargo feature
  compiles cleanly on `wasm32-unknown-unknown` so shared desktop+web crates do not have to strip
  it, with `subsecond` jump-table patching and the TCP devserver listener disabled on `wasm32`.

## Dual-variant compatibility builds (`--dual-gpu`, deprecated)

> **Deprecated:** The WebGL2 GPU renderer was retired (`#7654`, `#7994`), and `rune/webgl` is now a
> deprecated no-op feature alias. Browser GPU rendering requires WebGPU; browsers without WebGPU
> automatically use the CPU renderer (`CpuPainter`) in a single build. Existing `--dual-gpu` (or
> `--split-webgl`) users should **drop `--dual-gpu`** (along with `--webgl-feature` and
> `--webgl-lto`) and publish a single build (`scripts/web-build.sh <pkg> --out target/web`, or
> `--split` alone for code splitting) instead of compiling and serving duplicate `app-webgl.*`
> artifacts.
>
> Note that `cpu_canvas_gl.js` (`crates/rune/src/platform/web/cpu_canvas/gl.rs`) still uses WebGL2
> purely as a JS-only `texSubImage2D` dirty-rect uploader to blit `CpuPainter` frames onto the
> sibling `data-rune-cpu` underlay canvas. It requires neither `rune/webgl` nor `--dual-gpu`.

`--dual-gpu` (alias `--split-webgl`) remains supported as a deprecated compatibility shim and emits
a deprecation note to `stderr`:

```sh
scripts/web-build.sh web-hello --dual-gpu --out target/web
```

When enabled, it still emits `app.js` + `app_bg.wasm`, `app-webgl.js` + `app-webgl_bg.wasm`
(compiled with the crate's `webgl` feature if declared, otherwise `rune/webgl`, overridable via
`--webgl-feature`), and `loader.js` with stamped 16-hex SHA-256 `?v=` hashes for both variants
(composable with `--split`). On non-watch builds, the generated `index.html` emits static
`<link rel="modulepreload">` tags for `loader.js` (and `chunk-loader.js` under `--split`) plus a
compact synchronous inline script guarded by the same WebAssembly API, minimal-module compile, and required feature-probe checks that preloads the predicted
variant's JS, Wasm, and (under `--split`) manifest. `bootRune()` runs `checkWasmSupport()` first,
then starts the predicted variant's fetch (and `chunk-loader.js` import under `--split`) in parallel
with `navigator.gpu.requestAdapter()`, aborting and discarding speculative fetches on misprediction.
It persists the resolved variant in `localStorage` under `rune:last-gpu-variant` (skipping
`?renderer=webgpu` / `?renderer=webgl` query overrides) so browsers that expose `navigator.gpu`
without a usable adapter do not re-download both binaries on repeat visits.

Custom `--no-html` pages can reuse the generated loader directly (pass `{ cacheBust }` to
override the stamped hashes, or `{ versions: null }` to disable query strings):

```js
import { bootRune } from './loader.js';
await bootRune();
```

### Browser baseline and unsupported browsers

Before probing `navigator.gpu` or fetching any JS/Wasm bundle, `bootRune()` calls
`checkWasmSupport()` to verify `WebAssembly` availability, confirm that an 8-byte minimal module
validates and instantiates, and validate minimal probes for each required WebAssembly feature.

- **Default feature baseline:** `mutable-globals`, `sign-ext`, `nontrapping-float-to-int`,
  `multivalue`, `bulk-memory`, and `reference-types` (matching Chrome/Edge 96+, Firefox 79+, and
  Safari/iOS Safari 15.0+). `scripts/web-build.sh` also scans each pre-`wasm-bindgen` `.wasm`
  `target_features` custom section for extra opt-in features (`extended-const`, `simd128`,
  `relaxed-simd`, `tail-call`, `exception-handling`, `atomics` → `threads`, and
  `wide-arithmetic`), recording the merged list in `assets.json` (`wasm_features`) and stamping
  it into `loader.js`. However, on ordinary (non-`atomics`) wasm builds `rune`'s default `jspi` feature links a
  `#[wasm_bindgen(catch, suspending)]` import (via `js_sys::futures::jspi_block_on_promise`),
  causing `wasm-bindgen` to emit `new WebAssembly.Suspending(...)` in the generated JS glue and
  post-link `exnref` (`try_table`) instructions in the `.wasm` module (which are absent from the
  pre-`wasm-bindgen` `target_features` custom section). Both JSPI and `exnref` ship in Chrome/Edge
  137+, Firefox 153+ (`exnref` since 131), and Safari/iOS Safari 27+ (`exnref` since 18.4); apps
  targeting older browsers (Chrome/Edge < 137, Firefox < 153, or Safari/iOS Safari < 27) must
  disable `jspi` with `default-features = false` (see
  [All browsers: `spawn_local` and `AppHandle::update`](#all-browsers-spawn_local-and-apphandleupdate)).
- **Content Security Policy:** Sites serving a CSP header must include `script-src
  'wasm-unsafe-eval'`. If the browser blocks compiling the 8-byte probe, the check reports
  `reason: 'csp-blocked'` with `unsupported: ['wasm-unsafe-eval']` without downloading the app.
- **Handling unsupported browsers:** Pass `onUnsupported(unsupported, result)` to render fallback
  UI instead of throwing (add `throwOnUnsupported: true` to still reject with `WasmUnsupportedError`),
  or call `checkWasmSupport()` directly:

```js
import { bootRune, checkWasmSupport } from './loader.js';

const support = await checkWasmSupport();
if (!support.supported) {
    console.warn(support.reason, support.unsupported);
}

await bootRune({
    onUnsupported(missing, result) {
        document.querySelector('#status').textContent = result.error.message;
    },
});
```

## Code splitting and lazy loading (`--split`)

Large features that are not needed on the first frame (inspectors, settings dialogs, charting or
markdown editors) can live behind `#[rune::split]` boundaries so the browser downloads only the
initial `app_bg.wasm` at startup and fetches feature chunks on demand:

```sh
scripts/web-build.sh web-split --split --out target/web-split
# Verify determinism, stripped ceilings, symbol ownership, and planted-leak rejection:
node scripts/check-web-split.mjs
```

`--split` implies `--size` in release builds (combine with `--fast` for quick release-profile
chunk checks, or `--dev` / `--dev --watch` for `web-dev` builds with cold-chunk hot-swapping),
runs `rune split`, optimizes `app_bg.wasm`
and each chunk independently (comparing 1x `wasm-opt -Oz` against the unoptimized module by
Brotli-11 size, or gzip-9 fallback, unless `--opt-by` or `--opt-level` overrides it; on split
builds, `app_bg.wasm` is compared before `--finalize-manifest` hashes `main` and stamps the
`rune_build_id` custom section, matching `--opt-by brotli`), stamps `split-manifest.json` into
`chunk-loader.js`, and exposes `window.__runeSplitLoad`, `window.__runeSplitPrefetch`,
`window.__runeSplitChunks`, and `window.__runeSplitSyncLoads` so chunks share `main`'s linear memory, indirect function table, and
stack pointer without duplicating `wasm-bindgen` glue. `chunk-loader.js` fetches, verifies, and compiles a requested chunk and its declared `shared` dependency in parallel as soon as the manifest resolves (before `bindMain`), awaiting `main` readiness only right before instantiation; pass `prefetchChunks` to `createSplitLoader(options)` to warm initial chunks automatically.

To also move the `[data-rune-a11y]` DOM mirror's tree builder, diffing, and patch JSON
serialization out of `main` in an app-mode `--split` build, enable the opt-in `web-a11y-split`
feature on `rune`. Rune emits a `rune-a11y-mirror` chunk, loads it after the first `runepresent`
(or sooner on assistive-tech demand such as mirror `focusin`, Find, or print), and keeps
`[data-rune-static]` in place until the mirror's first flush while leaving `WebImeTarget`, hidden
text proxies, and focus in `main`. Leave `web-a11y-split` off for `App::web_document()` apps that
need synchronous first-frame mirroring (if enabled anyway, document mode starts loading the chunk
on mount and holds `[data-rune-static]` until the first flush).

### Wiring a split entrypoint with `rune::split::slot`

Pair `#[rune::split("inspector")]` with `rune::split::slot` so deadlines, bounded retries,
placeholder rendering, and fail-fast stale-build handling stay wired into `LazyView`:

```rust,ignore
use rune::lazy::LazyView;
use rune::split::{SplitError, SplitSlot, prefetch_idle, slot};

#[rune::split("inspector")]
async fn load_inspector() -> InspectorRegistry {
    InspectorRegistry::new()
}

struct AppState {
    inspector: SplitSlot<InspectorRegistry>,
}

fn setup(s: &mut AppState, waker: rune::Waker) {
    s.inspector.set_waker(waker);
    prefetch_idle(); // warm manifest chunks during browser idle slices
}

fn poll(s: &mut AppState, _now: f64, tx: &mut rune::Tx) -> bool {
    s.inspector.poll(tx)
}
```

- `SplitSlot<T>` defaults to a 15-second per-attempt deadline and 2 automatic exponential-backoff
  retries for transient errors (`SplitError::Fetch`, `SplitError::Compile`, `SplitError::Timeout`).
  `SplitError::Stale` (mismatched deployment `build_id`) skips retries immediately so the UI can
  prompt the user to reload the page.
- `SplitSlot<T>` dereferences to `LazySlot<T, SplitError>`, so `LazyView::new(&s.inspector)` and
  `lazy_el(&s.inspector, ...)` accept `&s.inspector` directly without wrapper glue.
- Call `s.inspector.load(tx)` on first open, `s.inspector.retry(tx)` from the error card, and
  `s.inspector.reset(tx)` to drop any in-flight future and cancel its timer.

### Manifest-backed prefetch (`prefetch` and `prefetch_idle`)

- `rune::split::prefetch("inspector")` starts fetching and compiling a single logical chunk early
  (for example on hover or route preparation) without running any `#[rune::split]` function body.
  If the user opens the feature while prefetch is in flight, the foreground call coalesces onto the
  same fetch; once loaded, first open serves from cache.
- `rune::split::prefetch_idle()` reads `window.__runeSplitChunks()` and drains manifest chunks one
  per browser idle slice (`requestIdleCallback`, falling back to `setTimeout(..., 50)`), skipping
  any chunk already loading or loaded.
- `rune::split::manifest_chunks()`, `rune::split::chunk_state(name)`, and
  `rune::split::is_chunk_loaded(name)` expose current chunk readiness; on native targets, prefetch
  calls are safe no-ops and non-empty chunks report loaded immediately.

### Registry patterns for split features

Two patterns keep `main` decoupled from heavy feature code:

- **App-owned registry (preferred):** The `#[rune::split]` entrypoint constructs and returns a
  feature struct (such as `InspectorRegistry`, see `crates/rune/examples/split_lazy.rs`) stored
  directly inside `SplitSlot<InspectorRegistry>` on your app state. Each window or headless
  `Runtime` test stays completely isolated with zero shared globals.
- **Process-wide registry:** When a split chunk registers shared codecs, syntax grammars, or
  format handlers once per page, call a `#[rune::split]` initializer that populates an app-defined
  `OnceLock` / `RefCell` registry and resolves `SplitSlot<()>` to `LazyState::Ready(())`.

### Fast chunk checks (`--split --fast`)

While iterating on `#[rune::split]` boundaries and chunk loading, pass `--fast` to skip fat LTO,
single-CGU codegen, `wasm-opt`, `esbuild`, and manifest Brotli-11 measurement:

```sh
scripts/web-build.sh web-split --split --fast --out target/web-split-fast
```

`--split --fast` builds in its own `web-split-fast` Cargo profile (`inherits = "release"`,
`opt-level = 1`, `lto = "thin"`, `codegen-units = 16`, `panic = "abort"`, `debug = 0`,
`strip = "debuginfo"`) so it never invalidates your `release` cache and works in any workspace
without editing `Cargo.toml`. It still runs `rune split` and `--finalize-manifest`, so emitted
chunks load and pass the `rune_build_id` check. Pass `--opt`, `--opt-level`, or `--opt-by` to
opt back into `wasm-opt`.

### Cutting by a recorded start (`--instrument` and `--profile`)

When most of an app is statically reachable from the first screen (for example through vtables)
even though startup executes only a fraction of it, `web-build.sh --split` can partition directly
from one or more recorded startup runs without Binaryen:

```sh
# 1. Build a servable instrumented bundle (same relocs Cargo build as step 3):
scripts/web-build.sh my-app --split --instrument --out target/web-inst

# 2. Record one or more cold starts in headless Chromium (requires Playwright):
node scripts/record-split-profile.mjs target/web-inst --out start.prof --url / --url /?route=docs

# 3. Split the matching uninstrumented module using the recorded profile:
scripts/web-build.sh my-app --split --profile start.prof --out target/web
```

- **Instrument (`--split --instrument`):** Runs `rune split --instrument` on the
  pre-`wasm-bindgen` `--emit-relocs --no-merge-data-segments` module, then runs `wasm-bindgen`
  with `--keep-lld-exports` so `__rune_profile_len`, `__rune_profile_word`,
  `__rune_profile_hash_lo`, and `__rune_profile_hash_hi` stay exported (no new imports and no
  linear-memory changes; compile-time `wasm-bindgen` descriptors are skipped, and every function
  is keyed by its exact pre-`wasm-bindgen` defined-function index). The generated `index.html`
  exposes `window.__runeSplitProfile()`, returning `captureSplitProfile(mainExports)` (`RPROF` v1
  bytes) from `chunk-loader.js`. Default `wasm-opt` and `esbuild` passes are skipped; pass
  `--fast` to both step 1 and step 3 if you want a quick test run with matching module hashes.
- **Record (`scripts/record-split-profile.mjs`):** Serves `<dir>` on `127.0.0.1`, launches headless
  Chromium using the same `chromiumArgs()` / `PLAYWRIGHT_MODULE` / `CHROMIUM_PATH` setup as
  `scripts/web-smoke.mjs`, waits for the first frame (or `--wait <selector>` / `--wait <ms>`), and
  writes the `RPROF` v1 profile to `--out`. Repeat `--url <path>` to record several starts in fresh
  browser contexts and bitwise-OR them into one union (failing if any module hash differs).
  Text profiles are also accepted by `--profile` (one `idx:<n>`, `def:<n>`, or `sym:<name>` per
  line, plus optional `hash=<16hex>`; `sym:` keeps every defined function sharing that name).
- **Split (`--split --profile <file>`):** Repeatable; unions multiple recordings and forwards
  `--keep <glob>` (repeatable), `--no-default-keep`, and `--max-chunk-bytes <n>` directly to
  `rune split`. Stale binary profiles whose 64-bit module hash or function count does not match
  the uninstrumented module are rejected. (You can also call `rune split --instrument app.wasm -o
  app.inst.wasm` and `rune split app.wasm --out-dir out --profile start.prof --pre-opt` directly.)

- **Keep rules:** By default `--profile` also keeps idle/between-frame cleanup functions
  (`shrink_*`, `compact_*`, `rest`, `on_rest`, `trim_unused`, `give_back`) that a single
  recording can miss. Add extra glob patterns with repeatable `--keep <glob>`, or pass
  `--no-default-keep` to opt out of the built-in rules. Neither `--keep` nor the built-in keep
  rules pull functions reachable only behind explicit `#[rune::split]` chunks into `main`.
- **Chunk sizing and early calls:** Cold functions and their owned constants are packed into
  `cold-0`, `cold-1`, … up to `--max-chunk-bytes` (default `6291456`, 6 MiB, leaving headroom
  below Chromium's 8 MB main-thread synchronous `new WebAssembly.Module` limit); constants shared
  by two or more chunks move to `shared`. `main` keeps vtables and fills each cold `Table(0)` slot
  with a placeholder stub that calls `Table(0)[__rune_split_loader_slot()]` (wired automatically by
  `bindMain()` in `chunk-loader.js` to synchronous `loadSync`, using synchronous XHR +
  `new WebAssembly.Module` so early calls also work inside non-JSPI frame and event callbacks) and
  then re-dispatches to the real function once the chunk overwrites its slot. Warm `cold-*` chunks
  asynchronously after the first frame with `rune::split::prefetch_idle()`.
- **Reporting and gating synchronous early calls:** Each placeholder stub passes
  `(chunk_idx, table_slot)` to `loadSync`, which records `{ chunk, bytes, fetchMs, compileMs, slot, function }`
  (resolving `function` from the chunk's `name` section when present, or from an optional
  `slotMap` / `slotMapUrl` passed to `createSplitLoader`, else `null` on stripped builds)
  and emits a `performance.measure` entry named `rune:split:sync-load:<chunk>[:<function>]`. Read the
  list from `window.__runeSplitSyncLoads()` or `rune::split::sync_loads()`; `chunk_state` and
  `is_chunk_loaded` automatically reconcile sync-loaded chunks as `ChunkState::Loaded`, and
  `rune::split::is_chunk_loaded_sync(name)` reports whether a chunk took the synchronous fallback.
  Pass `--slots-out <path>` to `rune split --profile` (or `scripts/web-build.sh --split --profile`;
  under `--dual-gpu`, the WebGL build writes `<name>-webgl.<ext>` or `<path>-webgl`)
  to write a build-only `<slot>\t<chunk>\t<symbol>` sidecar (`# rune-split-slots-v1`) for every
  placeholder stub without shipping symbols in deployed builds unless an app passes `slotMap` or
  `slotMapUrl` to `createSplitLoader` (relative URLs resolve against `baseUrl` or `import.meta.url`
  like chunk assets; `slotMapUrl` is prefetched asynchronously alongside `getManifest()`, and if a
  stripped sync load fires before that prefetch lands, `loadSync` fetches the map synchronously
  once after `loadEnd` so reported chunk timings stay unaffected). In dual-GPU builds using
  `bootRune` (`scripts/web-loader.mjs`), pass per-variant `{ webgpu, webgl }` maps/URLs or a single
  `slotMapUrl` (which derives `<name>-webgl.<ext>` / `<path>-webgl` for the WebGL variant; an
  untagged inline `slotMap` object applies only to the WebGPU variant). In CI, pass `--no-sync-loads`
  (or `WEB_NO_SYNC_LOADS=1`) to `scripts/web-smoke.mjs`, pass `{ slotMap }` to
  `formatSyncLoadReport` / `assertNoSyncLoads`, or run
  `node scripts/check-web-split.mjs --check-sync-loads sync-loads.json [--slots slots.tsv] [--names-dir named-out]`
  to fail on unexpected synchronous loads and resolve stripped `slot` entries with no unstripped copy.
- **Keeping unchanged chunks stable across redeploys:** Pass `--stable-names` to `rune split` (or
  `scripts/web-build.sh --split --stable-names`) to name cross-module bridge exports from a short
  BLAKE3 base-62 hash of each symbol (lengthened on collision; unnamed defined functions hash their
  signature and body) instead of global importer-frequency rank, and to clamp each chunk's imported
  table minimum to the slots it uses (with no maximum). Profile-guided `cold-N` packing groups cold
  functions by crate prefix (demangled, legacy `_ZN`, or Rust v0 `_R`) and starts a new chunk at
  group boundaries that would exceed `--max-chunk-bytes`, and assigns new dispatch slots in
  canonical symbol order. Pass `--layout-out <path>` and `--previous-layout <path>` (a build-only
  sidecar, keeping `split-manifest.json` small) to pin each cold function to its previous `cold-N`
  chunk while it still fits, and compare two builds with
  `node scripts/check-web-split.mjs --check-stability <dirA> <dirB> [--changed <chunk>...]`.
  Note that edits shifting `wasm-ld`'s global `.rodata` offsets or `Table(0)` slots (such as new
  string literals, panic locations, or vtables) still change relocated constants in chunks that
  reference those shifted addresses.
- **Composition:** When `.rune_split_points` is also present, explicit `#[rune::split]` chunks
  keep their own names, async-only boundaries, and exclusive code/data even when a recording
  exercises them, while the remaining cold code goes into `cold-*`.

## Pre-compression and offline caching (`--precompress` and `--sw`)

For static-folder deploys, combine `--immutable`, `--precompress`, and `--sw`:

```sh
scripts/web-build.sh my-app --split --immutable --precompress --sw --out target/web
```

### Pre-compressed siblings (`--precompress[=br,gz]`)

`--precompress` (default `br,gz`; or `--precompress=br` / `--precompress=gz`) writes deterministic
`<file>.br` (Brotli quality 11, using the same encoder order as `--size-report` so `.wasm.br`
matches the reported Brotli size) and `<file>.gz` (gzip level 9, `mtime=0`) beside every non-empty
`.wasm` and every `.js` or `.json` asset of at least 1024 bytes (excluding `assets.json`, `sw.js`,
and `reload.js`).

- **`assets.json`:** Each compressed file's entry gains an `encodings` map (`br` and/or `gz`, each
  with `path`, `bytes`, and `sha256`) instead of adding duplicate top-level `files` entries.
- **`--immutable` and `--keep-releases`:** Hashed entry copies reuse the already-compressed
  `.br`/`.gz` bytes without re-running Brotli-11, and siblings are retained and pruned together
  with the release (or `--keep-chunks` generation) they belong to.
- **Static host headers:** Serve the sibling only when the client's `Accept-Encoding` includes it,
  keeping the original asset's `Content-Type` and adding `Vary: Accept-Encoding`:

| File pattern | `Content-Type` | `Content-Encoding` | `Cache-Control` (with `--immutable`) |
| --- | --- | --- | --- |
| `*.wasm.br` / `*.wasm.gz` | `application/wasm` | `br` / `gzip` | `public, max-age=31536000, immutable` (hashed files) |
| `*.js.br` / `*.js.gz` | `text/javascript; charset=utf-8` | `br` / `gzip` | `public, max-age=31536000, immutable` (hashed files) |
| `*.json.br` / `*.json.gz` | `application/json; charset=utf-8` | `br` / `gzip` | `no-cache` (manifests) |
| `index.html`, `sw.js`, `assets.json`, `split-manifest*.json` | (matching type) | (optional) | `no-cache` |

(For `.gz` siblings, always send `Content-Encoding: gzip`, never `gz`.)

### Generated service worker (`--sw`)

`--sw` generates `sw.js` from `assets.json` and any `split-manifest*.json` (refusing to overwrite
an untracked custom `sw.js`) and registers it from the generated `index.html` with
`{ updateViaCache: 'none' }`. It cannot be combined with `--watch` or `--instrument`.

- **Precache on install:** `main` (`app.js`, `app_bg.wasm`), loaders (`chunk-loader.js`,
  `loader.js`), `snippets/`, and the versioned/hashed split manifest (plus `index.html` and
  `assets.json` when present), matching the exact URLs `index.html` requests under both default
  (`?v=<hash16>`) and `--immutable` (`<stem>.<hash16>.<ext>`) builds.
- **Cache-first on fetch:** Precached entries/loaders/snippets and content-hashed split chunks,
  side modules, `math/`, `i18n/`, and fonts are served from cache and cached when first fetched.
- **Always revalidate:** Navigations, `index.html`, `assets.json`, and `split-manifest*.json` use
  network-first with `cache: 'no-cache'`, falling back to the cached copy when offline.
- **Updates:** Each build gets a content-derived `rune-web-<hash16>` cache name. A new worker stays
  in `waiting` until it receives `{ type: 'SKIP_WAITING' }` (or `'SKIP_WAITING'`), so
  `watchServiceWorkerUpdate` and `applyServiceWorkerUpdate` work unchanged; on `activate`, older
  `rune-web-*` caches are deleted and `clients.claim()` runs.

## Your own page

The script writes `index.html` only if there is none, or if the existing one still has the
`generated by rune web-build.sh` comment, so a page of your own (with `App::canvas_id` and
`fit_content_height`, say) is kept. Delete that comment line to keep edits to the generated
page. `--no-html` never writes `index.html`. To reload your own page in watch mode, add
`<script src="reload.js"></script>` while developing.

## Give your app a wasm entrypoint

Add a `cdylib` target and a wasm-only wasm-bindgen dependency:

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[target.'cfg(target_arch = "wasm32")'.dependencies]
wasm-bindgen = "0.2"
```

Export a start function that calls the usual Rune entrypoint:

```rust,ignore
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(start))]
pub fn start() {
    rune::run(AppSpec::new("My app", (390.0, 760.0), State::default, view));
}
```

From your app's workspace, run `path/to/rune/scripts/web-build.sh your-package`. The script
selects one cdylib, or one binary if there is no cdylib. `--example NAME` selects a Cargo
example. `--features LIST` and `--no-default-features` go to the app's build as cargo takes
them, so an app can turn off for the web what a browser can't do. Disable Rune's
`native-file-dialog` feature on wasm (`hot` compiles cleanly on `wasm32` without `subsecond`
patching; use `scripts/web-build.sh --dev --watch` for web live reload); apps targeting browsers without WebAssembly JSPI and
`exnref` must also disable Rune's default `jspi` feature (`default-features = false` on `rune`,
re-enabling the browser features they need as shown in
[All browsers: `spawn_local` and `AppHandle::update`](#all-browsers-spawn_local-and-apphandleupdate)).
Move native filesystem, process and thread dependencies behind target conditions in your app too.
Use `rune::time::Instant` for deadlines passed to Rune; it is `std::time::Instant` on native.

## PsychoScript scripts

An app that hosts JavaScript with `rune-psychoscript` builds for `wasm32-unknown-unknown`
directly with no C/C++ toolchain or WASI SDK: `psychoscript` is pure Rust, so the page loads
like any other Rune web app.

```sh
scripts/web-build.sh psychoscript-panel --out target/web-psychoscript
node examples/psychoscript-panel/web-proof.mjs target/web-psychoscript target/web-psychoscript-proof
```

## Mount in a page

By default Rune appends its own canvas, covers the viewport and stops the body scrolling.
`App::canvas_id("id")` mounts onto a `<canvas id="id">` the page already has instead:

```rust,ignore
// Inline in an article, as tall as its content; the page keeps scrolling.
App::new(spec).canvas_id("chart").fit_content_height().try_run()?;
// Full screen inside a single-page app's route, which owns the canvas.
App::new(spec).canvas_id("route-canvas").full_viewport().try_run()?;
```

Inline, the canvas is as wide as its parent and as tall as `AppSpec.size` unless CSS sets its
height (or as tall as its content with `fit_content_height`, when vertical wheel and touch pans
scroll the page); safe-area insets are zero and the title doesn't touch `document.title`. With
`full_viewport` the canvas is fixed to the visual viewport like Rune's own, so an ancestor with a
`transform` or `filter` would become its containing block; mount it outside one.

`AppHandle::quit` unmounts the app when its route goes away: the loop stops, the GPU device is
destroyed, Rune's listeners come off the page, and the body style and title it changed go back.
Rune removes a canvas it made; a passed-in canvas stays, with its own style and attributes
back, for the page to remove. One app runs per page at a time. An app started while another is
quitting mounts once that one has gone, so a route can swap apps in the same tick:

```rust,ignore
let handle = app.handle();           // keep it with the route
App::new(spec).canvas_id("route-canvas").full_viewport().try_run()?; // after handle.quit()
```

### Page lifecycle and unsaved edits

- **Synchronous flush on `pagehide` (`App::on_quit`):** Register `App::on_quit(|state, tx| ...)` to persist drafts synchronously (for example `localStorage` or `navigator.sendBeacon`) when the browser fires `pagehide` (tab close, reload, navigation away, or entering the back/forward cache) or when the app quits programmatically (`Tx::quit` / `AppHandle::quit`). Rune guards against double-firing across a single hide or quit cycle (including `pagehide` + legacy `unload` fallback) and automatically re-arms the hook if the page returns from bfcache (`pageshow` with `persisted === true`). Unlike `App::on_visibility(false)` (which deduplicates when the tab was already backgrounded), `App::on_quit` still runs when a hidden tab is closed.
- **Opt-in leave-site confirmation (`Tx::set_confirm_leave` / `App::confirm_leave`):** Call `tx.set_confirm_leave(true)` (or seed with `App::confirm_leave(true)`) only while the app holds unsaved edits, and clear it with `tx.set_confirm_leave(false)` once saved. Rune attaches the browser's `beforeunload` listener (`event.preventDefault(); event.returnValue = ""`) strictly while at least one live app or island has `confirm_leave == true`, and detaches it immediately when clean or unmounted so clean tabs preserve full browser bfcache eligibility.

### Multiple islands on one page

A single Rune app can also draw into several `<canvas>` elements on the same DOM page, sharing
one winit event loop and (on WebGPU) one GPU device, while keeping per-canvas listeners,
`ResizeObserver`, focus/IME proxies, and `[data-rune-a11y]` mirrors isolated:

- **Shared state (`S`):** call `app.web_island("board", board_view)` (or `app.web_island_with(WebIsland::new(...))`, or dynamically `handle.mount_web_island(...)`). Mutating `S` in any island—or via `AppHandle::update`—automatically invalidates and schedules redraws on sibling islands sharing `S`.
- **Independent state:** pass `WindowSpec::new("board", board_spec).canvas_id("board")` to `app.window(...)`, call `rune::web::mount_island("board", App::new(board_spec))`, or start another inline `App::new(board_spec).canvas_id("board").try_run()?`.
- **Clean unmount:** call `IslandHandle::unmount()` to release that island's DOM listeners, `ResizeObserver`, canvas surface, borrowed canvas attributes, and `[data-rune-a11y]` mirror without disturbing sibling islands.
- **Same-origin child documents and pop-out windows:** `Tx::open_shared_window`, `AppHandle::open_shared_window`, and `App::shared_window` open a real same-origin browser popup window via `window.open` (passing `popup=yes`, size, position/centering, and `resizable` as window features) sharing `S` with the opener. Rune attaches the popup's canvas, input/focus/clipboard/IME listeners, styles, `[data-rune-a11y]` mirror, observers, visibility tracking, and `requestAnimationFrame` to that canvas's `ownerDocument` and `defaultView`, so the popup keeps drawing while the opener tab is hidden. `Tx::focus_window`, `Tx::close_window`, `WindowHandle` close/focus/move/resize/placement, `Cx::window_key`, `on_close` (on `pagehide`/`unload` or programmatic close), and `on_open_failed` (when the browser blocks the popup or initialization fails) all apply. Call `Tx::open_shared_window` from a user-gesture handler to satisfy browser popup blockers. Direct canvases mounted via `WebIsland::from_canvas` / `rune::web::mount_canvas` in another same-origin document also inherit `ownerDocument` / `defaultView` scoping.

### Hosting islands from JavaScript and React

When migrating an existing React or web page incrementally onto Rune, register named Rust islands on startup and drive them directly from JavaScript without app-specific `wasm_bindgen` wrappers or a `serde` dependency in `rune`:

- **Register in Rust:** call `rune::web::register_json_island` (with any `fn(&str) -> Result<P, String>` parser such as `rune_json` or your app's own `serde_json`), `rune::web::register_value_island` (decoding directly to `rune_json::Value`), or `rune::web::register_island` for custom `JsMountedIsland` lifecycles.
- **Mount from JS:** `mount_rune_island(element, name, propsJson)` accepts either a container `HTMLElement` (Rune creates a `100% × 100%` child `<canvas>` and removes it on unmount, recommended for React `<StrictMode>`) or an existing `<canvas>` (kept on unmount). Mounted islands default to `preserve_host_focus(true)` so they do not steal focus from the host page; omitted or blank `propsJson` defaults to `"{}"`.
- **Update and unmount:** call `handle.update(propsJson)` to push new props (queued via `AppHandle::update_island`; invalid JSON rejects synchronously) and `handle.unmount()` to tear down the island, its listeners, `ResizeObserver`, and any Rune-owned `<canvas>`. `unmount()` is idempotent, and dropping the handle also unmounts it.
- **Events out:** clone `IslandHost` into state and call `host.emit(eventType, detailJson)` or `host.emit_value(eventType, &value)` to dispatch a bubbling, composed, cancelable `CustomEvent` on `element`.

See [`examples/web-react-island`](examples/web-react-island) for a complete Rust + React wrapper (`RuneIsland.tsx`, `useRuneSlot.tsx`, and `App.tsx`).

### Hosting DOM and React inside Rune (`El::native_view`)

The reverse direction—where Rune owns layout and JavaScript fills a box—uses `NativeView` and `El::native_view`:

- **Named slots:** create a slot with `NativeView::named("details-pane")`. On web, Rune writes `data-rune-slot="details-pane"` onto the slot's inner container `<div>` (an empty name stays unnamed).
- **Discovery and lifecycle from JS:** while a Rune canvas or island is mounted, `globalThis.rune.slot(name)` returns the currently mounted container `<div>` or `null`. Whenever a named slot mounts or unmounts (including when the `El` is hidden behind `El::modal`, when the last `NativeView` clone is dropped and pruned, or when an island unmounts), Rune dispatches bubbling, composed `runeslotmount` and `runeslotunmount` `CustomEvent`s with `detail: { name }` on the app's `<canvas>` (so they bubble to the island's host element and `document`). `JsIslandHandle::unmount()` dispatches `runeslotunmount` synchronously before removing any Rune-owned `<canvas>`. In React, `useRuneSlot(name)` and `<RuneSlot name="...">` in [`examples/web-react-island/useRuneSlot.tsx`](examples/web-react-island/useRuneSlot.tsx) wrap this with `createPortal`.
- **Focus and shortcut forwarding (`NativeView::set_forwards_keys`):** `Tab` and `Shift+Tab` cross the slot boundary through sentinels, `contenteditable` counts as a focus stop, and Rune keeps its hidden text proxy inactive while a hosted view owns the keyboard so the browser's IME runs in the hosted editor untouched. By default, other `keydown` events inside a slot stay in the hosted DOM. Call `slot.set_forwards_keys(true)` to opt a slot into forwarding unhandled `keydown` events from the bubble phase to Rune:
  - Events where the hosted content already called `event.preventDefault()`, and IME composition events (`event.isComposing` or `event.keyCode === 229`), are never forwarded.
  - Forwarded events run strictly through the app's `Keymap` (and, for unmodified `Escape`, open `El::on_escape` surfaces, active `El::key_layer`s, and `El::modal` dismissal)—not Rune's built-in page scrolling, default-button, or selection/paste fallbacks.
  - Bare character-typing keys from editable targets (`input`, `textarea`, `select`, or `contenteditable`) are suppressed for `ActionScope::WindowFallback` bindings while no multi-stroke chord is pending, matching a focused Rune text input.
  - Rune calls `event.preventDefault()` only when a binding or open surface consumes the key. Cross-origin `<iframe>` events cannot be observed.

## Two canvases while starting

While a full-window page is on the CPU renderer it holds two `<canvas>` elements: the app's,
marked `data-rune-canvas`, which takes input and stays see-through until the GPU draws, and a 2D
canvas inserted just before it, marked `data-rune-cpu` and `aria-hidden="true"`, which shows
the CPU frames and takes no input (starting on `"2d"` and optionally promoting to the JS-only
WebGL2 `texSubImage2D` dirty-rect uploader in `cpu_canvas_gl.js`—strictly for blitting CPU frames,
distinct from the retired WebGL2 GPU renderer). The CPU canvas is removed once the GPU's frames are on
screen. It stays for the life of the page with `CpuFirst::Only`, or when WebGPU
is unavailable or fails to start. Under `CpuFirst::Auto`, software/fallback WebGPU adapters (such as SwiftShader or
`llvmpipe`) are rejected so the page stays on the faster CPU canvas. Under `GpuLossPolicy::Recover`,
`CpuFirst` pages draw on the CPU canvas while recovering and hand back over when restored, while
`CpuFirst::Off`, `App::web_document`, and inline `App::canvas_id` pages pause in place until
restored or exhausted. When a page permanently falls back off the GPU or exhausts recovery (initial
async failure, shader rejection, hand-over timeout, or exhausted device-loss recovery), Rune calls
`App::on_gpu_fallback` and dispatches a bubbling, cancelable `runegpufallback` `CustomEvent`
(`detail: { stage, reason }`) on `canvas[data-rune-canvas]`. On fatal GPU failures Rune also logs
to `console.error` and mounts a `<pre data-rune-error>` overlay unless the host handled the
fallback (`event.preventDefault()`, removing or hiding a previously visible canvas or its
container during `runegpufallback` / `on_gpu_fallback`, calling `AppHandle::quit()` /
`IslandHandle::unmount()`, or shipping `--html` `[data-rune-static]` on a `web_document`).
`CpuFirst::Off`, `GpuLossPolicy::Terminal` (which never falls back to the CPU),
`App::web_document` and inline `App::canvas_id` pages start without one.
Both attributes are a stable hook: select the app's canvas with `canvas[data-rune-canvas]`
(or `canvas:not([data-rune-cpu])`), which matches exactly one element at every stage of start-up.
A canvas passed in with `App::canvas_id` gets `data-rune-canvas` while the app runs and loses it
after `AppHandle::quit`.

```js
const canvas = page.locator('canvas[data-rune-canvas]'); // not `canvas`: strict mode sees two
await canvas.click();
```

## Panics on `wasm32` (`runepanic`)

During startup (`App::run`, `App::try_run`, and `rune::web::mount_island`), Rune installs a
re-entrancy-guarded panic hook that chains any previously installed `std::panic::set_hook`
handler and logs the panic and stack trace to `console.error`.

### Island attribution and teardown (`panic = "abort"`)

On default `wasm32-unknown-unknown` (`panic = "abort"`), a panic traps the WebAssembly instance
and stops every island sharing that module. Before the trap lands, Rune's panic hook:

1. **Disconnects all observers and listeners first.** Before dispatching `runepanic`, Rune runs
   the same idempotent teardown exposed as `rune::web::shutdown()`: detaching JS input bridges,
   viewport and font watchers, deferred clipboard image timers, page lifecycle/location/network/dev-state
   listeners, WebGPU/WebGL watches, active `WasmWorker`s, pending timers/rAF callbacks, and all
   `winit` per-canvas `ResizeObserver`, `IntersectionObserver`, `MediaQueryList`, and DOM event
   listeners, then unconfiguring WebGPU canvases and destroying owned/shared GPU devices. Running
   cleanup before `runepanic` guarantees no dead callbacks remain even if a host listener calls
   `releaseInstance()` synchronously.
2. **Attributes the island and dispatches `runepanic`.** Active-island RAII guards track which
   canvas's view, input handler, timer/rest hook, or frame is running. `runepanic` is dispatched
   as a bubbling, cancelable DOM `CustomEvent` with `detail: { message, location, phase, island }`
   directly on the panicking island's `<canvas>` (which also gets `data-rune-panic-source="true"`).
   For panics belonging to no island—such as an `AppHandle::update` closure—`detail.island` is
   `null` and `runepanic` dispatches on `window` instead of naming the primary canvas. All
   stopped canvases receive `data-rune-panicked="true"` (or `document.documentElement` if no
   canvas is mounted yet), and any reachable `App::on_panic` callback runs afterward.

```js
window.addEventListener('runepanic', (event) => {
  const { message, location, phase, island } = event.detail;
  console.error(
    `Rune panicked in ${phase}${island ? ` (island #${island})` : ''}${location ? ` at ${location}` : ''}: ${message}`,
  );
  document.getElementById('reload-banner').hidden = false;
});
```

### Per-island containment (`panic = "unwind"`)

When built with nightly `wasm32` unwinding (`-Cpanic=unwind -Ctarget-feature=+exception-handling`
with `-Zbuild-std=std,panic_unwind`), `App::recover_panics(true)` (and `App::recover_panics_with`
/ `App::on_panic`) propagates to shared-state sibling `WebIsland`s and catches panics per island
across view, commit, layout, paint, and input dispatch. While a recovery scope is active on the
call stack, Rune's web panic hook logs the stack trace and forwards to chained hooks without
latching the module dead or tearing down sibling islands.

### Restarting a panicked instance in place

To recover cleanly from an abort-mode panic without reloading the whole page:

1. **Compile once asynchronously.** Use `WebAssembly.compileStreaming(fetch('./app_bg.wasm'))` at
   page load and reuse the compiled `WebAssembly.Module` across restarts (synchronous
   `new WebAssembly.Module(bytes)` fails on Chromium's main thread for binaries over 8 MB).
2. **Release the dead glue module.** `scripts/web-build.sh` appends `export function releaseInstance()`
   to the generated `app.js` (and `app-webgl.js`), clearing module-scope `wasm` / `wasmInstance`
   / `wasmModule` / cached memory views and turning `FinalizationRegistry` callbacks into no-ops
   so the dead instance and its linear memory can be garbage collected.
3. **Mount fresh canvases and a fresh glue copy.** Replace the panicked `<canvas>` elements with
   fresh `<canvas>` nodes (HTML permanently locks a canvas to its first rendering context) and
   dynamically `import()` a fresh cache-busted glue copy (`./app.js?restart=${Date.now()}`).
4. **Avoid top-level `await` holding the old exports.** Boot from an `async function` rather than
   top-level `await` in a `<script type="module">`: V8 retains a finished top-level-await
   module's generator, whose registers can keep the previous `init()` result and its
   `WebAssembly.Memory` alive.

```js
const compiledModule = await WebAssembly.compileStreaming(fetch('./app_bg.wasm'));
let glue = null;

async function boot(ids) {
  const next = await import(`./app.js?boot=${Date.now()}`);
  await next.default({ module_or_path: compiledModule });
  glue = next;
}

window.addEventListener('runepanic', () => {
  // Defer releaseInstance() onto a microtask so the Rust panic hook finishes chained hooks and
  // any reachable App::on_panic callback before the dead glue's module references are cleared.
  queueMicrotask(async () => {
    const dead = glue;
    glue = null;
    dead?.releaseInstance();
    for (const id of ['island', 'second']) {
      const fresh = document.createElement('canvas');
      fresh.id = id;
      document.getElementById(id)?.replaceWith(fresh);
    }
    await boot(['island', 'second']);
  });
});
```

## A whole web page

`App::web_document()` makes the app the page itself, for a marketing site, docs or an article.
The root lays out at its natural height and the browser scrolls the document, so trackpad
momentum, the scroll bar, Page Down, Space, find-in-page, anchors and back/forward are the
browser's own. The canvas stays fixed to the viewport and draws the band the page is scrolled to;
a scroll moves only that band and rebuilds nothing. For a full-page app shell with its own scroll
viewports instead of document scrolling, `App::web_trackpad_bounce(true)` opts into inferred
trackpad gesture phases on macOS browsers (with the stiffer `WebTrackpadScrollPhysics` preset) so
vertical pulls past a viewport's end stretch and spring back without double-coasting, while
sideways edge swipes stay with the browser for back and forward.

Above the canvas Rune keeps a DOM mirror of the scene: landmarks and semantic containers
(`main`, `region`, `navigation`, `banner`, `contentinfo`, `complementary`, `article`,
`figure`, `list`, `listitem`, `description-list`, `term`, `definition`, `listbox`, `dialog`, `alertdialog`, `tablist`, `tabpanel`,
`radiogroup`, `menu`, `menubar`, `tree`, `treegrid`, `toolbar`, `table`, `grid`,
`rowgroup`, `row`, `cell`, `gridcell`, `columnheader`, `rowheader`, `form`, `search`,
`status`, `alert`, `log`), headings with their level, paragraphs, links, images, and controls
(buttons, `checkbox`, `switch`, `radio`, `tab`, `option`, `menuitem`, `menuitemcheckbox`,
`menuitemradio`, `treeitem`, `combobox`, `progressbar`, `slider`, `spinbutton`, `scrollbar`), each at
its element's place. States and values project to WAI-ARIA attributes (`aria-disabled` without
HTML `disabled` so disabled controls stay discoverable, `aria-busy`, `aria-expanded`,
`aria-selected`, `aria-checked`, `aria-pressed`, `aria-level`, `aria-posinset`/`aria-setsize`,
`aria-live`, `aria-description`, and `aria-valuemin`/`aria-valuemax`/`aria-valuenow`/`aria-valuetext`),
The `[data-rune-a11y]` mirror root carries `dir="rtl"` or `dir="ltr"` from the scene root's
resolved direction (with `dir` on mirrored descendants only where their resolved direction
flips from their mirror parent), carries `lang` from the active `rune::text::set_language`
tag when set, and projects text alignment as logical CSS `text-align: start`/`end`.
In app mode keyboard focus mirrors onto the canvas's `aria-activedescendant` focus proxy
with the same role, name, range, and states. Keys become element ids, so
`#views` scrolls to the element keyed `views`. Its text is transparent but real, so the browser
selects and copies it, and screen readers, crawlers and link previews read it. An element with
`El::href(url)` is an `<a href>`: middle-click, Cmd-click and Copy Link work, and a plain click
opens it in the same tab. Tab moves through the mirror's links and buttons; a press on an enabled
one runs the element's handler. The page tints selections and focus rings with `--rune-selection` and
`--rune-focus`, and sets the mirror's fonts with `--rune-sans` and `--rune-mono`, so match them
to the fonts the app draws with.

### Browser page translation

The `[data-rune-a11y]` mirror root is created with `translate="no"` and `class="notranslate"` in
full-window, embedded-island, and document modes. Host elements (`<html>` and `<canvas>`) are left
untouched so surrounding content outside an embedded island remains translatable, and subsequent
mirror patches do not overwrite `translate`. Browser page translators rewrite DOM text nodes (often
wrapping them in `<font>` elements), which would change only the transparent mirror while the
canvas keeps drawing the original strings—diverging screen-reader output from visible pixels and
desynchronizing DOM selection and copy offsets until the next commit updates the node. Feeding
mutated mirror text back into Rune's layout tree is unsupported because inline wrapper injection
and word reordering break byte-ranged styling, inline link ranges, `El::uncopied`, and virtualized
rows. Localize app UI with `rune-i18n` and `Cx::system_languages()` (which tracks
`navigator.languages` and `languagechange`), and use an explicit app-level translation action for
user-authored content so layout and canvas rendering stay deterministic.

### A static first frame

`--html out.html` lays the app out without a GPU, lets entrance motion land, and writes the
scene as HTML and CSS: each element's layout style, paint and text, with the same tags the
mirror uses. The browser draws that page before the wasm arrives, and a reader without WebGPU
(or with scripts off) keeps a readable page:

```sh
cargo run -p site -- --html dist/index.html --html-widths 360,640,1000 --html-template index.html
```

Each width in `--html-widths` lays the page out again; the narrowest is the base and each wider
one adds a `@media (min-width)` block where it differs, so the layout holds between the widths
taken. `--html-template` fills `<!-- rune:css -->` and `<!-- rune:body -->` in a page that
carries your meta tags. When Rune's first frame is on screen it removes the exported elements
(`[data-rune-static]`) in both `web_document` and full-window modes, keeping the section at
the top of the window where it was, moving focus from a focused static element with a matching
`id` to the live accessibility mirror (or canvas), and dispatching a bubbling `runepresent`
event. Under `web-a11y-split` with `--split`, `[data-rune-static]` stays in place after
`runepresent` until the `rune-a11y-mirror` chunk completes its first flush so assistive tech never
sees a gap between the static export and the live mirror.

For user-specific repeat-visit first frames (a signed-in dashboard or the last open document),
capture the current laid-out frame at run time without perturbing layout, scroll, or animations
using `Runtime::snapshot_static_html`, `Tx::snapshot_static_html` (including synchronously
inside `App::on_quit` on web `pagehide`), or `AppHandle::snapshot_static_html`. Under
`default-features = false`, enable the `static-html-snapshot` feature on `rune` to compile only
the static HTML/CSS exporter (without the headless stepper, frame-snapshot recorder, or
`uber-shaders`); it works with or without `a11y-tree`, and is already implied by `headless`,
`default`, `devtools`, and `tooling`. When none of those features are enabled, snapshot calls
still compile and return `Err(StaticHtmlError::FeatureDisabled)`. Each snapshot
enforces HTML/CSS escaping, a byte cap (`StaticHtmlOptions::max_bytes`, default 512 KiB), and
unconditional redaction of `El::secure` content (never writing passwords or masks into cached
HTML), and records positive document scroll offsets as `data-rune-scroll-y`. On `wasm32`,
`rune::web::store_static_html`, `load_static_html`, and `clear_static_html` persist the
self-contained `StaticHtmlSnapshot::to_fragment` string in `localStorage`. An image is exported as `<img>` when its
pixels came from `ImageCache::url` or `ImageCache::file`; shapes become inline SVG.

For grid layout, the exporter emits `display: grid`, `grid-template-columns` (single tracks and
`repeat()` with a fixed count, `auto-fill`, or `auto-fit`, using `px`, `%`, `fr`, `auto`,
`min-content`, `max-content`, `fit-content`, or `minmax()`), child `grid-column` and `grid-row`
placements in numeric `line`, `line / line`, `line / span`, or `span` form (covering
`El::equal_columns`, `El::auto_fit_columns`, `El::auto_fill_columns`, `El::grid_columns`,
`El::grid_place`, and `El::grid_cell`), plus `row-gap`, `column-gap`, `align-items`,
`align-self`, `align-content`, and `justify-content`. Other grid properties aren't exported:
`grid-template-rows`, `grid-template-areas`, `grid-auto-rows`, `grid-auto-columns`,
`grid-auto-flow`, `justify-items`, `justify-self`, named grid lines, other placement forms
(such as end-anchored `auto / line`, `auto / span`, or `span / line`), and column track lists
containing an unsupported sizing function (such as `calc`) or an empty `repeat()` (which omits
`grid-template-columns`). Effects drawn by shaders (`rune-fx`, materials) aren't exported; give
such an element a fill to stand in for it.

## Images

`ImageCache::url` fetches an image and lets the browser decode it with its own codecs
(off the main thread, using WebCodecs `ImageDecoder` for animated GIF, WebP and APNG where
available and `createImageBitmap` otherwise), so WebP, AVIF and anything else Chrome reads
work, turned upright by EXIF orientation. The pixels land through the same mip path as
`ImageCache::rgba` and the cache's waker draws the frame. `ImageCache::file` does the same on
web with its path as a URL relative to the page, so one call loads a bundled asset in both
builds:

```rust,ignore
let logo = cache.file("assets/logo.webp", 48.0, env.scale); // disk on native, fetched on web
let avatar = cache.url(&user.avatar_url, 32.0, env.scale);  // size and scale matter for SVG only
```

Animated GIF, animated WebP and browser-decoded APNG (`ImageCache::load`, `load_with_limits`,
`load_mime`, `url` and `file`) decode every frame via WebCodecs `ImageDecoder` in browsers that
implement it (Chrome, Edge and Firefox), sharing the native animation player's timing, loop
counts and 256 MiB / `ImageLimits` eager frame budget; animations over that budget fall back to
their first frame still. Where `ImageDecoder` is unavailable (such as Safari), GIF, animated
WebP and `url`/`file` APNG fall back to their first frame via `createImageBitmap` (with the
default `png` feature enabled, `ImageCache::load` still decodes APNG in Rust everywhere).
Animated AVIF (`avis`) and animated JPEG XL show their first frame on the web.

SVG (by `Content-Type` or a `.svg`/`.svgz` path) rasterizes with Rune's renderer at the size
asked for while preserving the document's CSS-pixel dimensions on `Image::intrinsic_size`.
PNG, APNG, and PNG-backed ICNS bytes decoded in Rust convert embedded RGB ICC profiles to sRGB
before downsampling and mip generation, matching the browser's colour management for formats
decoded via `ImageDecoder` and `createImageBitmap`.
`ImageCache::load_scaled(bytes, size_pt, scale)` downsamples decoded rasters to fit `size_pt × scale`
pixels (without upscaling, first frame only unless `ImageLimits::with_stream_animations_over` is
set) before building mips in main-thread slices, and rasterizes SVGs directly at that size.
Images over 8192 pixels a side are refused before their pixels are read, and a failed request or
a cross-origin image without CORS headers resolves to `Image::error`.

For cross-origin raster URLs served without `Access-Control-Allow-Origin`, use opt-in
`El::web_image(url)` or `El::web_image_fit(url, fit)`. On web, Rune synchronizes visible
`web_image` elements per frame to a display-only `<img>` layer (`[data-rune-web-images]`,
`pointer-events: none`, no `crossOrigin` attribute) clipped to enclosing scroll viewports and
rounded clips without reading pixels or bypassing browser CORS rules. The element's own `fill`
and `border` remain on the canvas behind and around it; because the DOM layer sits above the
canvas, canvas-drawn overlays, popovers and shaders cannot composite over it (keep
`ImageCache::url` + `El::pixels` for same-origin or CORS-enabled images that need full GPU
layering).

System `Cursor` variants map to their CSS `cursor` keywords (including `ew-resize`,
`ns-resize`, `nwse-resize`, `nesw-resize`, `n-resize`, `e-resize`, `s-resize`,
`w-resize`, `alias`, `copy`, `wait`, and `all-scroll`). `Cursor::Image` sets the canvas's CSS
`cursor` to the PNG at 2x (`image-set(url(blob:…) 2x)`), so the browser decodes it and draws
it at its size in points on any display.

## Fonts and browser input

Web includes subsetted Inter Regular, Medium and SemiBold plus IBM Plex Mono Regular (the `embedded-fonts` feature, which enables `embedded-sans` and `embedded-mono`). Build with `default-features = false` and `features = ["embedded-sans", "web-browser"]` (or its `embedded-inter` alias; keep `web-browser` enabled so browser `ui-monospace` resolves through the browser's platform face instead of falling back to proportional Inter) to keep bundled Inter while omitting `IBMPlexMono-Regular.ttf` (~152 KiB) when you supply your own monospace font or rely on the browser's `ui-monospace`, or enable `features = ["embedded-mono", "web-browser"]` to bundle IBM Plex Mono without Inter. There is
no system-font discovery. `App::font_url("fonts/brand.ttf")` fetches a TrueType, OpenType, or
WOFF2 font alongside GPU setup, before the first frame, and adds it to `AppSpec.fonts` (WOFF2 is
decoded on web with bounded size limits);
on native it reads the same path from disk. Point the page's `@font-face` at the same file so the
browser downloads it once, and build with `default-features = false` to drop the embedded fonts.
Set `AppSpec.fonts` to static font bytes and `AppSpec.families` to your sans/mono family
names for branding, additional weights, emoji and scripts outside the default fonts.
For example, extend a static slice of `rune_theme_opencode::FONTS` with
`include_bytes!("assets/NotoColorEmoji.ttf")` and the CJK fonts your app needs, then assign
the combined slice to `spec.fonts`. Keep the theme's sans/mono family names in `spec.families`.
Glyphs uncovered by bundled or fetched fonts (such as emoji, CJK, and other scripts) fall through
to the browser-drawn platform face (`"Rune Platform"`) on an offscreen 2D canvas using the resolved
CSS family stack rather than triggering font downloads.

### Browser-only text mode (`web-platform-text`)

Apps that want the smallest possible WebAssembly bundle and do not need pixel-identical text
against native or headless builds can opt into `rune`'s `web-platform-text` feature (no effect on
native or WASI targets):

- **What it does:** On `wasm32-unknown-unknown`, every family resolves to the browser-drawn
  `"Rune Platform"` face (Canvas 2D `measureText` and `fillText` into Rune's glyph atlas using the
  run's resolved CSS family stack). The full layout stack stays active — rich spans, bidi, joining
  scripts such as Arabic, CJK, colour emoji, icons, and `rune-kit` continue to work — while
  `rune-font`, OpenType shaping, hinting, Windfoil outline extraction, and bundled web font bytes
  (cut Inter and IBM Plex Mono) are kept out of the linked `.wasm`.
- **Loading app fonts:** Supply fonts via host-page `@font-face` rules or
  `App::css_font_url("Brand", "fonts/brand.woff2")` (and `App::css_font_url_with(family, url,
  weight, style)`), which registers `new FontFace(family, "url(...)")` directly in `document.fonts`
  without fetching or decoding bytes in Wasm (so WOFF2 works without enabling `woff2`). Under
  `web-platform-text`, `App::font_url_on_demand` with a family name also registers a CSS
  `FontFace` directly, and `App::font_url` / `App::font_url_later` register a CSS `FontFace` from
  extracted SFNT face-0 metadata instead of loading bytes into `rune-text` (WOFF2 passed to
  `App::font_url` without the `woff2` feature warns and points to `App::css_font_url`).
- **Trade-off:** Shaping, hinting, subpixel/grayscale rasterization, and fallback fonts follow the
  user's browser and OS, so rendered text and line breaks will not match native or headless output
  identically.

The embedded Inter is cut to Latin, Greek and Cyrillic text (Latin-1, Latin Extended-A, modern
Greek, Cyrillic, punctuation, arrows and the Mac's key symbols), under half its size. Once the
first frame is up the app fetches the full faces, `Inter-Regular.ttf`, `Inter-Medium.ttf` and
`Inter-SemiBold.ttf`, from beside `app.js`; `scripts/web-build.sh` copies them there. Text the
cut covers draws the same before and after; other text (Vietnamese, polytonic Greek, Cyrillic
beyond Russian, Ukrainian, Belarusian, Serbian, Macedonian and Bulgarian) draws in fallback
fonts or boxes until they arrive, and stays that way, with a console warning, on a host that
doesn't serve them.

### First-frame subsetting for an app's own fonts

Apps that ship their own brand or UI fonts can use the same cut-then-full pattern instead of
embedding full font files with `include_bytes!`:

1. Disable Rune's bundled fonts in `Cargo.toml` (`default-features = false`, or omit
   `embedded-fonts` / `embedded-sans` (`embedded-inter`) / `embedded-mono`) so Inter and IBM Plex Mono are not packed into the wasm.
2. Subset each first-frame face to the scripts needed on launch (for example with HarfBuzz's
   `hb-subset`, keeping `--layout-features='*' --layout-scripts='*' --name-IDs='*' --name-languages='*' --no-hinting`,
   and compress to WOFF2) so covered glyphs keep the exact family name, metrics, and kerning.
3. Preload the first-frame subset in `index.html` so the browser fetches it in parallel with
   `app_bg.wasm`:

   ```html
   <link rel="preload" as="font" type="font/woff2" href="fonts/brand-first.woff2" crossorigin>
   ```

4. Register the small subset with `App::font_url` (waits alongside GPU setup before frame 1)
   and the full face of the same family with `App::font_url_later` (fetches after frame 1 and
   replaces the earlier face with the same family, width, style, and weight in place):

   ```rust
   App::new(spec)
       .font_url("fonts/brand-first.woff2")
       .font_url_later("fonts/brand-full.woff2")
   ```

### On-demand font fetching

For secondary families, heavy display weights, or script fallbacks (such as CJK or emoji) that
most sessions never render, register fonts on demand instead of fetching them at startup or
after frame 1:

- `App::font_url_on_demand("Brand Display", "fonts/display.woff2")` (or dynamically via
  `rune::web::register_lazy_font`) stays idle until a shaped run references `"Brand Display"`.
- `App::font_url_for("fonts/noto-cjk.woff2", &[0x4E00..=0x9FFF])` (or
  `rune::web::register_lazy_font_for`) stays idle until a shaped run contains a code point in
  those ranges that no loaded SFNT face covers, as CSS `unicode-range` does.
- `App::font_url_on_demand_with(LazyFont::for_family(...).with_weight_range(600.0..=900.0).with_italic(false).with_unicode_ranges(...))`
  (or `rune::web::register_lazy_font_with`) adds optional weight, italic, and Unicode-range
  predicates. Entries with `unicode_ranges` register additively so sliced subsets of one family
  coexist without replacing earlier slices.
- `rune::web::font_url_now("fonts/terminal.woff2")` starts an immediate one-shot fetch when the
  app already knows a face is about to draw.

Each URL fetches at most once: concurrent or repeated shaping runs while a fetch is in flight
are deduplicated, successful loads decode TTF/OTF/WOFF2, register via `add_font`, advance
`rune::text::font_epoch()`, and wake active windows so text upgrades seamlessly, and failed or
corrupt downloads log once and latch without retry-looping.

### ICU and Unicode data in the wasm build

Rune's `wasm32` text pipeline links the following compiled Unicode data crates unconditionally
(via first-party `rune-text`; they cannot be feature-gated off because layout, bidi,
script fallback, emoji routing, and line breaking depend on them):

- **`icu_properties` (`compiled_data` / `icu_properties_data`)**: `BidiClass`
  (`Direction::Auto`), `Script` and `ScriptWithExtensions` (script fallback routing and
  dictionary-script detection), `GeneralCategory` and `EastAsianWidth` (whitespace and
  monospace cell width), `LineBreak`, `WordBreak`, and `ExtendedPictographic` /
  `EmojiPresentation` (emoji routing).
- **`icu_segmenter` (`compiled_data` / `icu_segmenter_data`, rule tables only)**: UAX #14
  line-break and UAX #29 non-complex-script word-break rule tables. The ~3.8 MB of ICU4X
  complex-script dictionaries (Chinese, Japanese, Thai, Lao, Khmer, and Burmese word and line
  dictionaries enabled by `rune-text/segmenter-dictionaries`) are **not** linked on `wasm32`;
  Rune delegates those scripts to the browser's `Intl.Segmenter` instead.
- **`icu_normalizer` (`compiled_data` / `icu_normalizer_data`)**:
  Unicode normalization tables used by `rune-text`'s first-party shaper and bidi analyzer.

Together these non-dictionary tables account for a small fraction of the wasm (roughly 100–250 KB
raw depending on LTO/DCE, far less compressed), whereas embedded fonts (`embedded-fonts`, or individually `embedded-sans` / `embedded-inter` and `embedded-mono`) and
optional codecs (`png`, `svg`, `web-video`) dominate transfer size and can be dropped with
`default-features = false`. Apps that opt into the separate `rune-i18n` crate additionally pull
in `icu_decimal`, `icu_list`, `icu_locale`, and `icu_plurals` data for locale formatting.

In a Mac's browser text draws with macOS font smoothing (`FontSmoothing::On`), as Safari,
Chrome and Firefox draw the page's own text there, and without it elsewhere, iPhone and iPad
included. `App::font_smoothing` sets it either way.

Rust supplies the hidden textarea with up to 512 UTF-16 units on each side of the selection,
expanding for the selected range, and skips unchanged mirrors. Browser input events supply replacements; Rune validates the mirrored
context and converts window-relative UTF-16 positions to UTF-8 boundaries before editing.
Composition holds the mirror stable until commit and replaces the composing word's range.
Mobile `beforeinput` line breaks use Rune's Enter rules: submit, or Shift/Alt+Enter newline
in a multiline field. A completed touch tap focuses the editor synchronously;
a pan scrolls instead, with momentum and a damped edge return. On iOS Safari the hidden input
stays transparent (`opacity: 0`) so WebKit suppresses its native selection handles, callout bar
and zoom-to-focus (WebKit r238146); by design, long-pressing a field shows Rune's own
Cut/Copy/Paste/Select All menu rather than the native iOS callout bar. If iOS hides the
software keyboard while leaving the hidden input as `document.activeElement` (for example with a
hardware keyboard or iPad's keyboard-hide key), the field remains focused and keeps drawing its
caret like a native iOS text field, and tapping it again re-presents the keyboard.

**Caret blink rate:** browsers expose no API to read the OS cursor blink rate (such as Windows'
`GetCaretBlinkTime` / `CursorBlinkRate`, macOS's `NSTextInsertionPointBlinkPeriodOn`/`Off`, or
Linux's `cursor-blink` / `cursor-blink-time`), so Rune Web — and any other target outside native
Windows, macOS, and Linux — defaults to a fixed 500 ms on / 500 ms off cycle. Enabling
`prefers-reduced-motion: reduce` keeps carets steady, and individual fields can opt out with
`El::caret_blink(false)` (or process-wide via `rune::set_caret_blink_timeout(Duration::ZERO)`). To
honor a user-chosen blink rate, call `rune::set_caret_blink_rate` from Rust (`CaretBlinkRate::System`,
`CaretBlinkRate::Off`, `CaretBlinkRate::symmetric(phase)`, or `CaretBlinkRate::Period { on, off }`),
or supply it from the host page in JavaScript — before mount with `globalThis.RUNE_CARET_BLINK`, or
live while any canvas or island is mounted with `globalThis.rune.setCaretBlink(value)`. Accepted JS
values are `false` / `'off'` / `0` (steady caret), a positive number in milliseconds (symmetric
on/off), `{ on, off }` in milliseconds (asymmetric; non-positive or non-finite disables blinking),
or `null` / `undefined` / `'system'` (restore the 500 ms default). Positive phases clamp to
`50 ms..=60 s`, Rust's `set_caret_blink_rate` takes precedence over the host-page value, and
persistence (such as `localStorage`) stays in the host app.

Secure fields use an `<input type="password">` with `autocomplete="current-password"` and
autocorrect, autocapitalize and spellcheck disabled. It is emptied after every input; the
model's secret is never mirrored into the DOM. Single-grapheme `insertText` events append at
the caret, while events with no `inputType`, `insertReplacementText`, multi-grapheme
`insertText`, or any input while the element matches `:autofill`/`:-webkit-autofill`
replace the field's whole value (including clearing it when empty). Leaving a field returns
focus to the canvas so
shortcuts and Tab keep working. Continuous pointer movement, pointer-lock motion (`El::pointer_lock`) and wheel events wait for rAF.

`El::pointer_lock` uses the W3C Pointer Lock API: a primary press on the element requests
plain `canvas.requestPointerLock()` synchronously inside the `pointerdown` user gesture so the
first click never depends on an asynchronous retry; once `pointerlockchange` confirms the lock,
it upgrades in place to `{ unadjustedMovement: true }` where supported (caching
`NotSupportedError` so the plain lock stays intact and later locks skip the upgrade). `Cx::pointer_locked()` stays `false` until
`pointerlockchange` confirms `document.pointerLockElement === canvas`. While locked, relative
deltas arrive from `PointerEvent.movementX`/`movementY` in CSS pixels (logical points, independent
of `Cx::zoom`) and coalesce into one handler call per animation frame. Browser-driven exits
(Escape, tab switch, or `document.exitPointerLock()`) and refusals (missing gesture, Chrome's
post-Escape cooldown, unfocused document, or `pointerlockerror`) return cleanly to unlocked state
(`Cx::pointer_locked() == false`) so a subsequent click can capture again. Open
`web-hello?pointer-lock-proof` to try it in a browser.

`Tx::copy` and `Tx::request_paste` use the browser clipboard. Call them from a user input
handler: permission and transient-activation rules still apply. Native Paste events work
without an asynchronous clipboard read. Secret-copy requests report failure because the
browser cannot promise native clipboard-history exclusion or conditional timed clearing.
`rune::clipboard::revision()` returns `None` on the web because browsers expose no clipboard
change counter.

For cross-target drop zones on both desktop and web, attach `El::on_drop_file_handles` (with
`El::accepts_extensions`, `El::on_drop_hover`, `El::on_drop_move`, `El::on_drop_rejected_file_handles`,
`El::drop_feedback`, and `Tx::drop_point`). On the web, canvas `dragenter`/`dragover`/`dragleave`/`drop`
events hit-test `on_drop_file_handles` targets whether or not a text field is focused, delivering
`FileHandle` values with `name()`, `extension()`, `mime()`, `size()`, async `read()`, and `js_file()`.
Because browsers hide dropped file names until `drop`, targets with `accepts_extensions`
optimistically accept during `dragover` and filter by file name when the drop lands; hit-tested
drop targets take precedence over focused text-field file paste, falling back to paste only when
no drop target claims the drop. (`El::on_drop_files` stays desktop-only because browsers expose no
filesystem paths.)

Files pasted into a focused Rune text field — or dropped on the canvas while a Rune text field has
the keyboard and no `on_drop_file_handles` target claims the drop — reach that
field's `on_input_paste` (or a root `on_paste_content`) as `ClipboardContent::web_files`: up to
`rune::clipboard::MAX_WEB_FILES` browser `File` handles with a name, type and size, no path,
and no bytes read. `WebFile::read(max)` reads the ones the app takes, and `WebFile::js_file`
hands the `File` itself to page JavaScript (an upload, say). The page keeps a handle while any
clone of its `WebFile` lives and lets go of it when the last one drops; handles Rust doesn't
take from an event are let go of when it returns. Some files come twice: a pasted or dropped
PNG is also `content.image()`, and the first dropped file's contents are also `content.text()`
when it is a text (or untyped) file of at most 1 MiB; a bigger one arrives as a handle alone.
Password fields take no files, and fields without a hook keep taking only text, so a paste or
drop that carried only files or an image changes nothing there.

`rune::web::open_url` accepts HTTP(S) and mail links and opens a tab with `noopener,noreferrer`. (`Tx::open_path` and `Tx::reveal_path` are desktop-only and return `OpenPathError::Unsupported` on web.)
Call it from a user input handler: it returns an error when no click or key press is active,
as browsers block the tab then. A tab blocked otherwise (a site's pop-up setting) can't be
seen, since the browser hands back no window for a `noopener` tab, so `Tx::open_url_then`
reports `Ok(())` for it; show the link to copy beside the button when that matters.
`Tx::open_url_same_tab` (or `rune::web::open_url_same_tab`)
replaces the page instead, and takes links relative to the page (`/notes/42`). A single-page
app routes those itself with `App::same_tab_router`: it gets the absolute URL of each link on
the page's origin and returns true when it handled it; otherwise, and for other origins, the
browser loads the link with `location.assign`.

For full browser history routing without app-side JavaScript:
- **`Cx::current_url()`** (and **`rune::web::current_url()`** outside a view, such as inside `App::init`) reads `window.location.href` at startup for deep links and stays synchronized across `popstate`, `hashchange`, `Tx::push_url`, and `Tx::replace_url`. Views and memos that read it rebuild automatically when it changes.
- **`App::on_url_change`** runs when the user navigates with Back or Forward (`popstate`) or changes the URL fragment (`hashchange`), deduplicating `popstate` + `hashchange` double-fires for the same URL and removing both listeners on teardown.
- **`Tx::push_url`** and **`Tx::replace_url`** (or `rune::web::push_url` / `rune::web::replace_url`) call `history.pushState` / `history.replaceState` safely (rejecting non-HTTP schemes and catching cross-origin `SecurityError` cleanly) and update `Cx::current_url()` without re-firing `App::on_url_change`. On live native windows they are safe no-ops; headless `Runtime` tests can inspect them with `Runtime::current_url`, `Runtime::set_current_url`, `Runtime::notify_url_change`, and `Runtime::take_history_requests`.

```rust,ignore
App::new(spec)
    .on_url_change(|s, url, tx| {
        s.route = Route::parse(url);
        tx.instant();
    })
    .same_tab_router(|href| router.push(href)); // optional: intercept Tx::open_url_same_tab

// In a view (reads startup deep link on frame 1 and stays in sync on Back/Forward):
let route = cx.current_url().map(Route::parse).unwrap_or_default();

// In a handler (updates address bar and Cx::current_url() without reloading):
tx.push_url("/notes/42")?;
tx.replace_url("/notes/42?tab=edit")?;
```
 `Cx::safe_area()` returns top/right/bottom/left insets in
points (zero on desktop; iOS and Android report real insets). Apply them inside a full-canvas background. Full-window canvases keep their layout-viewport size when `visualViewport` shrinks for an
on-screen keyboard; Rune scrolls enclosing vertical scroll viewports (`follow_caret`) and shifts
still-covered focused fields into the visible band with `translate3d`. Keep the generated
page's `viewport-fit=cover` meta tag and the textarea's 16 px font size.

## HTTP requests (fetch)

Rune ships no HTTP client of its own. On the web an app calls the browser's `fetch` API (through
`web_sys` or a wasm HTTP crate) and delivers parsed results back onto the UI thread. Two patterns
work today:

### All browsers: `spawn_local` and `AppHandle::update`

Works in every browser that runs WebGPU (no JSPI required), provided the wasm build disables Rune's
default `jspi` feature (`default-features = false` on `rune`). With `jspi` enabled (the default) on ordinary (non-`atomics`) wasm builds (`target_feature = "atomics"` compiles JSPI out even when `jspi` is enabled),
`rune-core` links `js_sys::futures::jspi_block_on_promise` even when `start_runners()` is never
called, so `wasm-bindgen` emits `new WebAssembly.Suspending(...)` during `init()`
(`TypeError: WebAssembly.Suspending is not a constructor`) and `exnref` (`try_table`) instructions
(`CompileError: ... 'exn'`) before app code runs.

Take `App::handle()` before calling `app.run()`, pass clones into `App::init` (for user-triggered
requests) and `App::on_ready` (to start an initial fetch after the first frame presents), run
`fetch` in `js_sys::futures::spawn_local` (adding `js-sys = "0.3"` directly under your `wasm32` dependencies as in `examples/fetch/Cargo.toml`, since `rune` does not re-export it), and write the parsed answer on the UI thread with
`AppHandle::update` or `AppHandle::update_if`:

```rust,ignore
let app = App::new(spec);
let handle = app.handle();
let init_handle = handle.clone();
let ready_handle = handle.clone();
app.init(move || State::new(init_handle))
    .on_ready(move |_| {
        ready_handle.update(|s, tx| {
            tx.instant();
            start_fetch(s, true);
        });
    })
    .run();
```

Disable default features on `rune` for `wasm32` and keep them on non-wasm targets:

```toml
[dependencies]
rune = { git = "https://github.com/anomalyco/rune", rev = "<dev rev>", default-features = false, features = [
    "a11y-tree",
    "cpu-boot",
    "embedded-fonts",
    "partial-damage",
    "retained-paint",
    "text-edit",
    "web-browser",
] }

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
rune = { git = "https://github.com/anomalyco/rune", rev = "<dev rev>", default-features = true }
```

Workspaces need `resolver = "2"` or `"3"` in `[workspace]` so target-inactive features do not unify
into `wasm32` (standalone packages on Rust 2021 or 2024 enable resolver `2` or `3` by default). In
the list above, `web-browser` already implies `text-full`, `icons`, `uber-shaders`,
`rune-image/web-browser`, and `rune-text/web-browser`, while `text-edit` implies `full-runtime` and
`text-selection`. Add optional features such as `css-grid`, `virtual-list`, `layer-effects`, `json`,
`svg`, `png`, `animated`, or `web-video` as needed.

Because Cargo features are additive, any workspace crate or third-party dependency that enables
default features on `rune` or `rune-core` (or enables `jspi` directly) turns `rune-core/jspi` back
on for the entire `wasm32` build. First-party companion crates (`rune-kit`, `rune-mermaid`,
`rune-i18n`, `rune-psychoscript`, and `rune-theme-opencode`) already leave
`default-features = false` on `rune`/`rune-core`. Confirm `jspi` does not appear in your resolved wasm
feature graph (use `-e features,no-dev` if your crate's `[dev-dependencies]` enable `rune`'s
default features):

```sh
cargo tree -e features -i rune-core --target wasm32-unknown-unknown
```

Track a request sequence number in state and return `false` from `AppHandle::update_if` when an
older response finishes after a newer request, so stale answers are dropped without redrawing.
Call `tx.instant()` when landing an answer that arrives right after launch so the first second
stays still. On native, pair the same state and view with `rune::task::spawn` + `AppHandle::update`
or with `rune::Latest` calling any blocking Rust HTTP crate. See `examples/fetch` for a complete
cross-target example (`scripts/web-build.sh fetch --out target/web-fetch`); it sets
`default-features = true` for desktop tooling, so copy its `spawn_local` pattern with
`default-features = false` when targeting browsers without JSPI or `exnref`.

### JSPI fibers: `rune::task` and `Latest`

To share synchronous `Latest` or `rune::task::spawn` request code between native and browsers with
WebAssembly JS Promise Integration (Chrome/Edge 137+, Firefox 153+, Safari/iOS Safari 27+;
`wasm-bindgen` 0.2.129), export a `#[wasm_bindgen(jspi)]` entry point and call
`rune::task::start_runners()` before
`app.run()`:

```rust,ignore
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(jspi)]
pub fn start() {
    rune::task::start_runners();
    run_app();
}
```

`start_runners()` spawns 16 JSPI fibers (12 shared and 4 foreground-reserve) that run queued
`rune::task::spawn` and `Latest` work in 8 ms slices. Inside task work, check
`rune::task::can_wait()` before starting a request and suspend the current fiber on a
`js_sys::Promise` with `rune::task::wait(&promise)`; frames, input and the other fibers continue
while that fiber waits. Without calling `start_runners()` (when task work runs on main-thread 8 ms
timer slices instead of fibers) or outside task work (such as in `view`, handlers or `poll`),
`can_wait()` returns `false` and `wait` returns `None`. Because `#[wasm_bindgen(jspi)]`, `wait`,
and Rune's default `jspi` feature (on ordinary non-`atomics` wasm builds) require WebAssembly JSPI and `exnref` support in the browser,
apps targeting older browsers (Chrome/Edge < 137, Firefox < 153, or Safari/iOS Safari < 27) must disable Rune's default `jspi` feature (`default-features = false`)
in addition to skipping `#[wasm_bindgen(jspi)]` and `start_runners()`, and use the
[`spawn_local` + `AppHandle::update`](#all-browsers-spawn_local-and-apphandleupdate) pattern above
instead.

## Media playback

The default `web-video` feature enables `Player::url`, `Player::request`, and `Player::audio`.
`El::video` draws decoded video on WebGPU. Audio playback does not need a view or
a GPU. Browsers can require a click or key press to start audible playback.

Use a same-origin URL or a host that allows anonymous CORS. HTML media elements cannot send
custom HTTP headers. If you use `MediaRequest::header`, the player reports `PlayerState::Failed`.

To omit the browser media backend and the video shader, set `default-features = false` without
adding `web-video`.

## Scope and verification

GPU rendering on this target requires WebGPU (the WebGL2 GPU renderer was retired in `#7654` /
`#7994`; `rune/webgl` is a deprecated no-op alias). When WebGPU is unavailable, full-window pages
fall back to `CpuPainter` (a page made with `--html` stays readable without either). `open_window`,
`App::window` (without `canvas_id`), and `App::overlay` / `AppHandle::overlay` composite as
in-canvas windows and overlays over the main canvas (on both CPU 2D and WebGPU) with z-order,
click-to-focus, draggable title bars, edge resize handles, close buttons, and `WindowHandle`
placement/close support. It has no native menus, drag-out, low-level `AudioOutput`, `Recorder`, `Thumbnails`,
built-in HTTP client (see [HTTP requests (fetch)](#http-requests-fetch)), or desktop `subsecond`
function-body patching (instead, `scripts/web-build.sh --dev --watch` performs in-page Wasm module
swaps reusing the live WebGPU device/adapter/canvas, and `--split --dev --watch` hot-swaps changed
cold chunks into the live `Table(0)` when `main`, `shared`, imports, and data layout are unchanged).
Browser notifications (`rune-notify`) use the `Notification` API in secure `Window` contexts
(`permission`, `request_permission`, `post`, `remove`, and `on_click` focusing the window), and
`rune::taskbar::set_app_badge` calls `navigator.setAppBadge` / `clearAppBadge` where supported
(returning `AppBadgeError::Unsupported` otherwise).
Native configuration types remain source-compatible, but their desktop host paths are not
used on wasm. Unsupported window requests warn in the console; Show/Open are ignored.
Full-window apps start on the CPU 2D canvas and hand over to WebGPU by default (`CpuFirst::Auto`); `App::cpu_first(CpuFirst::Only)` keeps a full-window page on the CPU canvas without requesting WebGPU, `App::cpu_first(CpuFirst::Off)` starts directly on the GPU, and `globalThis.RUNE_CPU_FIRST` (`"0"`/`"off"`, `"only"`, `"auto"`) overrides `App::cpu_first` without a rebuild (`App::web_document` and inline `App::canvas_id` pages always start on the GPU; see [Two canvases while starting](#two-canvases-while-starting) for the page's DOM meanwhile).
The document title follows `AppSpec.title`, hidden tabs report `is_visible() == false`,
and `App::on_frame_drawn` runs on the browser's main thread after each drawn CPU or GPU frame
(never on unchanged or skipped frames), matching desktop windows; `App::on_frame_encoded` reports
each of those frames as `Drawn`.

The functional proof uses headless Chromium and Playwright:

```sh
node scripts/web-smoke.mjs target/web target/web-proof
```

Tests of your own should locate the app with `canvas[data-rune-canvas]` (see
[Two canvases while starting](#two-canvases-while-starting)).
Install Playwright with its Chromium browser first. `PLAYWRIGHT_MODULE` and `CHROMIUM_PATH`
can select an existing installation. `WEB_ENGINE=webkit` tries an installed Playwright WebKit
and reports whether it has a WebGPU adapter. The proof checks GPU errors, idle rAF requests
and submissions, touch
focus and momentum, Unicode edits, a long sliding context, predictive replacement,
composition, selection, paste, copied model text, link isolation, theme and viewport resize.
In Chromium it also installs Playwright's fake clock after the app has started and checks that
a touch fling waits for `clock.runFor` instead of finishing in real time: Rune reads the page's
current `performance.now()` on every frame, so a capture can step it frame by frame.
The `?input-proof` fixture adds password input, Tab/Escape focus, mobile Enter, recomposition,
same-field focus stability, continuous-input coalescing and visibility regression checks.
Its mobile DPR check exercises the Safari-style CSS-size fallback because Chromium device
emulation does not scale `devicePixelContentBoxSize`. This is not a real iPhone keyboard,
dictation, autocorrect or Safari WebGPU test; those still need device verification.

### Driving the mirror from Playwright

In app mode the `[data-rune-a11y]` mirror is click-through (`pointer-events: none`) by default so
`canvas[data-rune-canvas]` stays the single owner of pointer input, cursors, drags, selection and
context menus. To run an existing Playwright suite with standard `click()`, `dblclick()`,
`click({ button: 'right' })`, `hover()`, `check()`, `fill()`, `inputValue()` and `toHaveValue()`
actionability checks unchanged, opt in before the wasm loads (without rebuilding the app) or via
`App::web_automation(true)`:

```js
await page.addInitScript(() => {
  globalThis.RUNE_AUTOMATION = true;
});
```

When `RUNE_AUTOMATION` is enabled (any truthy value other than `"0"`, `"false"` or `"off"`),
mirrored controls expose `pointer-events: auto` over their layout rectangles, forward pointer and
secondary-button events to `canvas[data-rune-canvas]` without double-firing `a11y_press`, and
render mirrored text fields as `<input>` / `<textarea>` elements with synced values (secure
password fields keep their DOM value empty) and a direct value-replacement path so `fill()`,
`inputValue()` and `toHaveValue()` work even on unfocused fields.

When running without `RUNE_AUTOMATION`, read assertions against the mirror (`toBeVisible()`,
`toHaveText()`, `getByRole()`, accessible names, `aria-*` states and `getByTestId()`) work
directly, while interactions bypass the canvas hit-test with `click({ force: true })` or
`dispatchEvent('click')` and enter text by focusing the control first and typing with
`page.keyboard.type(...)`.

The shell follows PLAN's winit-first approach, retaining winit 0.30's rAF and ResizeObserver
implementation. Unlike research/11's proposed custom shell, it adds a document-aware
textarea beside winit rather than replacing winit. This also defers PLAN's proposed switch
to an owned shell when text input lands. EditContext from that research remains later work.
