# 34. Native Apple Metal backend (`crates/rune-gpu/src/metal/`)

> **Status: Shipped / superseded on `dev`.** The native Apple Metal backend shipped in
> [`crates/rune-gpu/src/metal/`](../crates/rune-gpu/src/metal/mod.rs), and `#8098` later retired
> `wgpu`, `wgpu-hal`, and `naga` across all platforms. `crates/rune-gpu` now ships first-party
> direct Metal, DX12, Vulkan, WebGPU, and Noop backends (with `GpuBackend::Wgpu` kept only as a
> legacy compatibility variant). See [`research/README.md`](README.md) and
> [`ARCHITECTURE.md`](../ARCHITECTURE.md).

Follows [`30-overlay-gpu-cost.md`](30-overlay-gpu-cost.md) and
[`35-wgpu-vulkan-dx12-cost.md`](35-wgpu-vulkan-dx12-cost.md). Shipped in
[`crates/rune-gpu/src/metal/`](../crates/rune-gpu/src/metal/mod.rs) behind the default
`metal-backend` Cargo feature (macOS default; opt out via `App::gpu_backend(GpuBackend::Wgpu)` or
`RUNE_GPU_BACKEND=wgpu`).

## Decision

**Own a thin native Metal backend on Apple (`macOS` and `iOS`) via `wgpu::custom`; keep `wgpu` on
Windows, Linux, Android, and Web.**

- Plugging `objc2-metal` into `wgpu::custom` preserves `wgpu::Device`, `Queue`, `CommandEncoder`,
  and `TextureView` across `Renderer`, `Compositor`, `rune-fx`, and `rune-light` (~3.3–3.8
  kinstr/frame dispatch cost measured in `crates/rune/examples/metal_dispatch.rs`).
- One `MTLCommandBuffer` encodes all blit, compute, and render passes per frame, presents the
  `CAMetalDrawable` directly (or syncs `presentsWithTransaction` for `NSGlassEffectView`), retires
  shared upload rings via `MTLSharedEvent` with zero `RcBlock` completion handlers, and imports
  `CVPixelBuffer` video zero-copy.

## Overlay HUD CPU & allocations (120 Hz M2 Max display, `--profile perf`)

| Backend | Kinstr (`WRITES=0` / `1`) | Process CPU (`0` / `1`) | Allocs/frame | Command buffers | Completion handlers |
|---|---:|---:|---:|---:|---:|
| Stock `wgpu` 30.0.1 | 1,395 / 1,668 | 9.4% / 10.9% | 65.1 / 73.1 | 6 / 7 | 2 / 2 |
| Patched `wgpu` (`research/overlay-cpu/`) | 1,037 / 1,384 | 7.5% / 10.1% | 55.1 / 64.1 | 2 / 3 | 1 / 1 |
| **Rune native Metal** | **894 / 897** | **6.7% / 6.6%** | **7.1 / 7.1** | **1 / 1** | **0 / 0** |
| Raw `metal_hud.swift` baseline | 808 / – | 6.3% / – | – | 1 | 0 |

Writing per-frame uniforms into `MTLStorageModeShared` memory adds +3 kinstr on native Metal vs
+347 kinstr for `wgpu`'s staging blit + extra command buffer.

## Precompiled `.metallib` bundle & lazy `rune-fx` pipelines

`scripts/precompile-metal-shaders.sh` precompiles all built-in pipelines into
`builtin_native*.metallib` (macOS, iOS, iOS simulator) keyed by WGSL + layout + overrides in
`crates/rune-gpu/src/metal/builtin.rs`, and `rune-fx` compiles effect families lazily in parallel on
first draw (`crates/rune-fx/examples/first_glow.rs`):

| Workload | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Layer blur (macOS) | 727 ms | 45 ms | 1.6 ms | 0.2 ms |
| Backdrop blur + composite (macOS) | 394 ms | 29 ms | 2.2 ms | 0.7 ms |
| `FxRenderer::new` → first glow pixels (M4 Pro) | 1,799 ms | 70.9 ms | 7.9 ms | 6.2 ms |
| Every built-in pipeline, iOS simulator | 6,631 ms | 440 ms | 102 ms | 18 ms |

*Considered and declined:* shipping or writing `MTLBinaryArchive`s at runtime saved ~75 ms only when
macOS's own shader cache was cold while regressing warm launch (+5.2 ms load) and producing
non-deterministic multi-pipeline offline archives.

## Memory parity: native Metal vs `wgpu`

Paired alternating `--profile perf` runs show matching memory in display-paced windows (33 MB vs
34 MB idle footprint; 74 MB vs 68 MB scrolling). Large gaps in unpaced headless benchmarks (325 MB
Metal vs 1,956 MB `wgpu` at ~1,650 submissions/s) come solely from `wgpu` allowing 2,048 queued
command buffers in flight vs Metal's 64-command-buffer cap.
