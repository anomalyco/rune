# Research Notes Index

`research/` holds **point-in-time design notes, spikes, and benchmark snapshots** behind earlier Rune decisions. Files are kept at their original paths so links from [`PLAN.md`](../PLAN.md), the docs site, code comments, and issues stay valid, and historical measurements are preserved rather than rewritten.

**For how Rune works on current `dev`**, read [`ARCHITECTURE.md`](../ARCHITECTURE.md) and [`docs/memory.md`](../docs/memory.md) (and [`PLAN.md`](../PLAN.md) for remaining **Target** items).

## Status legend

- **Historical** — early pre-build survey or design research (2026-10).
- **Superseded** — the original dependency choice, architecture, or open-bottleneck list has been replaced on `dev`.
- **Shipped** — spike or plan landed on `dev`; kept for its decision record and baseline measurements.
- **Partially landed** — major items landed on `dev`, with specific follow-ups still open.
- **Reference** — verification methodology or oracle design still applicable alongside current `dev`.

## Notes

| Note | Status | Current `dev` state / pointers |
|---|---|---|
| [`01-gpui-zed-warp.md`](01-gpui-zed-warp.md) | Historical | Pre-build prior-art survey (2026-10). |
| [`02-rust-ui-ecosystem.md`](02-rust-ui-ecosystem.md) | Historical / Superseded | Pre-build survey; `wgpu`, Taffy, Parley, `winit`, and AccessKit were later replaced by first-party `rune-gpu`, `rune-layout`, `rune-text`, `rune-window`, and `rune-a11y`. |
| [`03-flutter-apple-rive-figma.md`](03-flutter-apple-rive-figma.md) | Historical | Pre-build motion/platform survey (2026-10). |
| [`04-language-gpu-renderer.md`](04-language-gpu-renderer.md) | Historical / Superseded | Uber-SDF + GPU outline text shipped; `wgpu` was retired (`#8098`) in favor of first-party direct Metal, DX12, Vulkan, WebGPU, and Noop backends in `crates/rune-gpu`. |
| [`05-text-ime-a11y-layout.md`](05-text-ime-a11y-layout.md) | Historical / Partially landed | Native IME, first-party `rune-text` (`#7854`), `rune-a11y` (`#7857`), and `rune-layout` (`#8272`) shipped; rope/`SumTree` backing for `TextEdit` (`crates/rune-edit/src/document.rs`) remains **Target** in `PLAN.md`. |
| [`06-reactivity-animation.md`](06-reactivity-animation.md) | Historical / Partially landed | Keyed retained `El` tree, `Live<T>`, and analytic springs shipped; general two-thread render thread remains **Target** (`ARCHITECTURE.md`, `crates/rune-present`). |
| [`07-hot-reload.md`](07-hot-reload.md) | Historical / Partially landed | Desktop Subsecond patching (`crates/rune-devtools/src/hot.rs`, `rune dev`) and `rune-psychoscript` shipped; iOS split-process reload remains **Target**. |
| [`08-spike-hot-patch.md`](08-spike-hot-patch.md) | Shipped | Production integration lives in `crates/rune-devtools/src/hot.rs` (re-exported via `crates/rune/src/hot.rs`), driven by `rune dev` (`crates/rune-cli`). |
| [`09-agent-native-and-perf-targets.md`](09-agent-native-and-perf-targets.md) | Historical / Partially landed | Headless `--snap`/`--tree`/`--script`/`--trace` tooling (`crates/rune-devtools`) and `procwatch` shipped; some agent-protocol items remain **Target** in `PLAN.md`. |
| [`11-platform-shells.md`](11-platform-shells.md) | Historical / Superseded | First-party cross-platform windowing now lives in `crates/rune-window` (replacing vendored `winit`), with native material bridges in `crates/rune-shell`. |
| [`12-research-rendering.md`](12-research-rendering.md) | Historical | Pre-build rendering research (2026-10); see `crates/rune-render-core`, `crates/rune-render-fx`, and `crates/rune-gpu` for current implementation. |
| [`13-research-latency-startup.md`](13-research-latency-startup.md) | Historical / Partially landed | `CpuFirst` startup (`crates/rune-cpu-boot`), precompiled shaders, and presentation pacing (`crates/rune-present`) shipped; build-time snapshots remain **Target**. |
| [`14-research-determinism-verification.md`](14-research-determinism-verification.md) | Historical / Partially landed | Deterministic headless testing and `crates/rune-ref` CPU reference differential tests shipped. |
| [`15-research-motion-perception.md`](15-research-motion-perception.md) | Historical / Partially landed | Analytic springs, layout-edge projection, pixel stability, and `motion_gate` shipped; general dedicated render thread remains **Target**. |
| [`16-research-agent-generative-ui.md`](16-research-agent-generative-ui.md) | Historical | Pre-build agent/generative-UI survey (2026-10). |
| [`17-research-perf-architecture.md`](17-research-perf-architecture.md) | Historical / Partially landed | Subtree/paint reuse (`PaintKeep`, `rune::memo`, `CommitKind::Relayout`), per-row deferred wrap-interval caching (`#8399`), direct unified-memory writes (`crates/rune-gpu/src/direct.rs`), and partial-damage tracking shipped; GPU springs were retired (`#4773`); general multi-line `[w_min, w_max]` wrap-interval caching (`#10231`), general render thread, and rope `TextEdit` remain open. |
| [`18-desktop-timeline-motion.md`](18-desktop-timeline-motion.md) | Reference / Shipped | Reference constants for `crates/rune-core/src/growth.rs` and `crates/rune-text/src/layout/line_metrics.rs`. |
| [`23-text-quality.md`](23-text-quality.md) | Shipped / Updated | CoreGraphics port (`crates/rune-text-raster/src/raster/coretext_match.rs`, `raster/macos/`) and GPU outline coverage (`crates/rune-text-raster/src/outline/`) replaced the initial swash prototype; Parley was later retired (`#7854`). |
| [`24-reference-renderer.md`](24-reference-renderer.md) | Reference / Shipped | Scalar CPU oracle lives in `crates/rune-ref`; GPU comparisons now run against Rune's direct backends in `crates/rune-gpu` (`#8098`). |
| [`25-code-highlighting.md`](25-code-highlighting.md) | Historical / Superseded | Hand-written scanners in the top half were replaced by `crates/rune-highlights` (80 translated lexers, documented in the `2026-11` section at the bottom; `#403`). |
| [`26-system-material-sync.md`](26-system-material-sync.md) | Reference / Shipped | macOS native material sync now lives in `crates/rune-shell/src/system_material/macos.rs`. |
| [`27-long-note-editing.md`](27-long-note-editing.md) | Partially landed | Per-paragraph incremental layout (`crates/rune-text/src/paragraphs/`) and deferred wrap-interval caching (`#8399`) landed, and Parley was retired (`#7854`); `TextEdit` (`crates/rune-edit/src/document.rs`) still uses a contiguous `String` (rope/`SumTree` remains **Target**). |
| [`28-resize-rewrap.md`](28-resize-rewrap.md) | Superseded / Mostly landed | Parley and Taffy were retired (`#7854`, `#8272`). In-place `BrokenParagraph` re-break sharing `Arc<ShapedParagraph>` (`crates/rune-text/src/layout/shape.rs`), single-pass shape hashing in flatten (`crates/rune-runtime/src/runtime/commit/flatten/text_prep.rs`), viewport-only `CommitKind::Relayout` (`crates/rune-runtime/src/runtime/commit/relayout.rs`), `Markdown::windowed(true)` (`crates/rune-kit-core/src/markdown/builder.rs`), and deferred wrap-interval caching (`#8399`) all landed. General multi-line `[w_min, w_max]` wrap-interval caching remains open (`#10231`). |
| [`29-scroll-frame-cpu.md`](29-scroll-frame-cpu.md) | Historical | Early scroll CPU snapshot; subsequent scroll/paint/interaction reuse (`PaintKeep`, `InteractionStamp`, `VirtualList` partial remount, `rune-layout` scroll culling) is documented in `ARCHITECTURE.md` and `docs/memory.md`. |
| [`30-overlay-gpu-cost.md`](30-overlay-gpu-cost.md) | Superseded | Measured `wgpu` 30.0.1 overhead; `wgpu` was retired (`#8098`) in favor of first-party direct backends in `crates/rune-gpu`. |
| [`31-layout-text-cost.md`](31-layout-text-cost.md) | Superseded | Historical Taffy/Parley attribution snapshot; both were later replaced by first-party `crates/rune-layout` (`#8272`) and `crates/rune-text` (`#7854`). |
| [`32-engine-plan.md`](32-engine-plan.md) | Superseded | Early "keep Taffy & Parley" verdict was later superseded by first-party `crates/rune-layout` (`#8272`, deleting `rune-taffy`) and `crates/rune-text` (`#7854`, retiring Parley/Fontique). Per-paragraph incremental layout (`crates/rune-text/src/paragraphs/`) landed. |
| [`33-real-bottlenecks.md`](33-real-bottlenecks.md) | Historical / Superseded | Early real-app bottleneck audit; superseded by [`37-what-to-own-next.md`](37-what-to-own-next.md), [`38-view-rerun-and-commit-cost.md`](38-view-rerun-and-commit-cost.md), and later first-party engine migrations. |
| [`34-own-gpu-plan.md`](34-own-gpu-plan.md) | Superseded / Shipped | Native Apple Metal shipped and `#8098` later retired `wgpu`/`wgpu-hal`/`naga` across all platforms; `crates/rune-gpu` now ships direct Metal, DX12, Vulkan, WebGPU, and Noop backends. |
| [`35-wgpu-vulkan-dx12-cost.md`](35-wgpu-vulkan-dx12-cost.md) | Superseded | Historical `wgpu` 30.0.1 vs raw Vulkan/DX12 comparison; Rune later retired `wgpu` (`#8098`) and owns direct DX12/Vulkan/WebGPU backends in `crates/rune-gpu`. |
| [`37-what-to-own-next.md`](37-what-to-own-next.md) | Historical / Superseded | Runtime wins (`Node` packing/moves, `TextQuads`, `PaintKeep`, `virtual_rows` partial remount) landed in [`38-view-rerun-and-commit-cost.md`](38-view-rerun-and-commit-cost.md) and later PRs; Taffy, Parley, `winit`, AccessKit, and `wgpu` were also later replaced by first-party crates. |
| [`38-view-rerun-and-commit-cost.md`](38-view-rerun-and-commit-cost.md) | Shipped / Historical | Described commit/view wins landed on `dev`; `rune-taffy` and Parley references predate `#8272` (`crates/rune-layout`) and `#7854` (`crates/rune-text`). |

## Supporting artifacts

- `engine-spike/` — throwaway spike code for [`32-engine-plan.md`](32-engine-plan.md) (historical).
- `gpu-floor/` — standalone Vulkan/DX12/`wgpu` probes behind [`35-wgpu-vulkan-dx12-cost.md`](35-wgpu-vulkan-dx12-cost.md) (historical).
- `overlay-cpu/` — standalone Metal HUD and `wgpu` 30.0.1 patches behind [`30-overlay-gpu-cost.md`](30-overlay-gpu-cost.md) (historical).
