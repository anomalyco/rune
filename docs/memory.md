# Memory & Performance Invariants

Detailed per-subsystem invariants referenced from `AGENTS.md`. Verify the section for any subsystem you touch before merging.

## Struct Packing, Cold Boxing & Allocator Hygiene

- **64-bit `#[cfg(target_pointer_width = "64")] const _` size locks:**
  - `El == 160 B` (`crates/rune/src/el.rs`)
  - `Node == 144 B` (`crates/rune-runtime/src/runtime/types.rs`)
  - `Visual == 32 B` (`crates/rune/src/el.rs`)
  - `LayoutStyle` (`CompactStyle`) `== 48 B` (`crates/rune-layout/src/style/mod.rs`)
  - `CompactCache == 56 B` (`crates/rune-layout/src/cache/mod.rs`), `BoxLayout == 32 B` and `SlotMeta == 8 B` (`crates/rune-layout/src/store/slot.rs`)
  - `NodeCold <= 160 B` (`crates/rune-runtime/src/runtime/types/node_cold.rs`)
  - `TextSpec == 112 B` and `TextCold <= 96 B` (`crates/rune-el/src/el/text_spec.rs`)
  - `Entry<Rc<Layout<Ink>>> == 32 B` (`crates/rune-text/src/layout/cache.rs`)
  - `AtlasGlyph <= 16 B` (`crates/rune-text/src/atlas.rs`)
- **Unconditional `const _` size locks:**
  - `Instance == 128 B` (`crates/rune-paint/src/instance.rs`)
  - `Glyph == 16 B` (`crates/rune-text/src/engine/shaped.rs`)
  - `GlyphQuad == 56 B` (`crates/rune-runtime-paint/src/runtime/paint/quads.rs`)
- **Unit-test size locks:**
  - `Tx <= 400 B` (`crates/rune/src/el/handlers/*_tests.rs`)
  - `Inh <= 96 B` (`crates/rune/src/runtime/paint/{screen_scale,color_matrix}_tests.rs`)
- **Compact field encoding:**
  - Bit-pack hot flags into spare bits (`Entry::prepared` bits 30–31).
  - Use narrow integer fields where bit-packing is unnecessary (`AtlasGlyph` stays `<= 16 B` via `u16`/`i16`/`u8`/`bool`).
- **Two-tier `Cold<*Rare>` boxing:**
  - Move rare `Vec`s, strings and closures into `NodeCold` → `NodeRare` (`NodeCold` intentionally omits `DerefMut`) and `TextCold` → `TextRare`.
  - Always guard resets, redactions and `Drop` with `get_mut_if_some()` so clearing an absent rare block never allocates only to free it.
- **Paths & cursors:**
  - Share `NodePath(Option<Rc<str>>)` across `Node::path` and `TreeState::path_ids` (zero-alloc when empty; one shared allocation when non-empty).
  - Never allocate `Rc<Handlers>` solely for a cursor: synthesize selectable cursors from `TextFlags::SELECTABLE_CURSOR` and keep input-skip fast paths (`slide_fits`, `marquee_fits`) checking `!t.selectable`.
- **OS heap locks & native timers:**
  - Never allocate on the Rust heap while holding an OS heap lock (`HeapLock`/`HeapWalk`).
  - Route delayed native tasks through the shared lazy timer thread (`task::spawn_after`) instead of parking 8 MiB pool threads in `sleep`.

## Trim Cadence, Memo Retention & Staging

- **Three-tier trim cadence (`crates/rune-host/src/window/state/rest.rs`):**
  - `TrimUnused` (`SUSTAINED_TRIM_AFTER = 30 s` continuous active drawing, zero extra idle timers): runs soft trims (including 4x-hysteresis `ImageAtlas` shelf shrink, movable high-`y` slot compaction, `> 1.15x -> 1.0625x` active `Uploads` shadow shrink, unconditional `promoted` scratch release, and 4x-hysteresis `Renderer::instances` shrink), demotes quiet `>= 1 s` (`SHADOW_QUIET_AFTER`) `Uploads` `Shadow -> Hashes` and compact-glyph CPU shadows and clears `loop_units`, while preserving warm-switch caches, compiled render pipelines, and `VkPipelineCache`. The first trim after 60 s without compilation releases shader modules and DX12 shader blobs.
  - `GiveBackUnused` (`REST_AFTER = 10 s` idle / `PRESSED_AFTER = 1 s` low-mem): evicts cold caches, flushes and releases `wgpu::PipelineCache`, runs `App::on_rest`, and shrinks swap and scratch buffers.
  - `GiveBackAll` / `release_hidden`: drops GPU targets and CPU backing while preserving IDs, focus, scroll and timers.
- **Launch prewarm (`crates/rune-host/src/window/event_loop.rs`, `crates/rune-host/src/app/run.rs`):**
  - `opens_at_launch()` skips `prewarm_gpu()` on windowless launches (`discard_prewarm()` handles headless runs).
  - `RunOptions { accessory: true }` suppresses macOS foreground warm-launch; a windowed accessory app still prewarms the GPU.
  - `run_windows_with_cpu_first` / `try_run_windows_with_cpu_first` thread a macOS `CpuFirst` prewarm hint through `prewarm::start_for` so `CpuFirst::Only` skips Metal `prewarm_gpu()` and `CpuFirst::Off` matches `RUNE_CPU_FIRST=off`.
- **`PaintKeep` buffers (`crates/rune-runtime-paint/src/runtime/paint/keep.rs`):**
  - Gate verification buffers behind `#[cfg(debug_assertions)]`.
  - Call `reserve(len)` (never `capacity()`) in `keep_swap`.
- **`MemoCache` (`crates/rune-el/src/memo.rs`, `memo/retention.rs`, `memo/built.rs`):**
  - Deduplicate shared `TextSpec`/`Cold<*>` boxes via `ptr_eq` on nested placeholders.
  - Count closure boxes (`CLOSURE_BOX_BYTES`), `Entry::reads`, and `TextRare` in byte accounting.
  - Keep `has_pixels` strictly separate from `has_surface`: both skip cold retention on unmount, and separating them ensures surface-only (`NativeSurface`) memos do not trigger `RuntimeCore::drop_images()` (`crates/rune-runtime/src/runtime/rest.rs`; when real image memos trigger `drop_images()`, it clears the entire memo cache).
- **Staging (`crates/rune-staging/src/lib.rs`, `oversized.rs`, `ring.rs`, `trim.rs`):**
  - Normal ring caps: `KEEP_CHUNKS = 8` / `KEEP_BYTES = 2 MiB` (expanding to `State::Heavy` at `HEAVY_KEEP_CHUNKS = 16` / `HEAVY_KEEP_BYTES = 16 MiB` when a `> 512 KiB` flush pushes active plus in-flight normal chunks past `KEEP_BYTES`, then trimming back to `KEEP_BYTES` after `HEAVY_IDLE_FLUSHES = 120` consecutive lighter flushes or immediately on soft/full trim) with smallest/oldest displacement on return so stale 128 KiB chunks never block 1–2 MiB reuse; after `ACTIVE_SMALL_FLUSHES = 12` consecutive small (`<= 128 KiB` staged) flushes (or on `Event::SoftTrim` / `Event::TrimAll` via `trim.rs`), `ring.rs` tightens retention to `ACTIVE_SMALL_KEEP_BYTES = 256 KiB` (`2 × 128 KiB` double-buffered chunks) with per-chunk cap `SMALL_ACTIVE_CHUNK_MAX = 128 KiB` (preferring smallest chunks and invalidating late `> 128 KiB` burst returns); idle `Staging::trim_oversized` retains at most `IDLE_KEEP_CHUNKS = 1` / `IDLE_KEEP_BYTES = 128 KiB`.
  - Oversized pool (`> 2 MiB`): state machine `Cold -> SeenOnce -> Pooled -> IdleCounting` with `OVERSIZED_KEEP_BYTES = 20 MiB` cap and `OVERSIZED_IDLE_FLUSHES = 12` TTL.
  - Texture upload alignment & safety: keep `TEX_OFFSET_ALIGN = 512` and guard copy-only flushes with `LostGuard`.

## Text, Fonts & Parley (`rune-text`)

- **System font loading:**
  - Mmap disk system fonts outside locks via `blobs::load_blob` + `FontCollection::register_fonts` (avoids per-face `.ttc` mmaps, UI-thread lock I/O, and Windows `system_weight` re-open storms after rest).
  - Mmap outside locks via `blobs::load_blob`, register with `register_fonts(blob, None)`, and map localized names through `FamilyAliases`.
  - Share default and repeated `&'static [u8]` font sets using `static` (not `const`) so slice addresses stay stable.
- **Parley shaping & layout cache (`crates/rune-text/src/layout/cache.rs`):**
  - Reuse Stage-1 `Arc<ShapedParagraph>` and Stage-2 `BrokenParagraph::rebreak_into` buffers (`LayoutPool`).
  - Perform in-place `MaxContent -> Definite` re-break via `UNCONSTRAINED_BIT` (bit 31, cleared on single-line definite hit) and `REPEAT_PROBE_BIT` (bit 30, preventing `g -> g+1` re-measure ping-pong).
  - Reset oversized `TrackedEngineScratch` after 4 quiet commits following non-secret `> 16 KiB` (`OVERSIZED_SCRATCH_TEXT_BYTES`) shapes.
- **External font sync & kept-layout touching:**
  - Call `sync_external_fonts()` before layout snapshots `text_epoch`.
  - Call `touch_kept_layouts()` (covering `layouts`, `paragraphs`, `elisions`, `runs`) **during a commit when layout skipped kept text, BEFORE `end_commit()`** — never between `end_commit()` and `rest()` (`end_commit()` advances the generation and `rest()` retains entries stamped with the previous generation, so touching after `end_commit()` stamps the wrong generation and can evict the layouts it meant to preserve).
- **Glyph backing & `rest()` cleanup:**
  - Keep `AtlasBacking::Gpu` and non-Apple `OutlineBacking::Gpu`, preserving GPU backing across scale/zoom via `release_masks_keeping_backing`.
  - On `rest()`, prune unreferenced `BlobCache` and `Masks::fonts` blobs, Linux `fontconfig::SYSTEM` (deferred if prewarming), Windows `IDWriteInMemoryFontFileLoader`, colour faces, and off-screen `TextQuads`/`GlyphCache`.

## GPU Backends

### Common

- **Default suballocation range:** `GpuMemoryPolicy::MemoryUsage` encodes `MemoryHints::MemoryUsage` (while keeping the legacy `MEMORY_USAGE_BLOCK_SIZE` constant at `4..8 MiB` in `crates/rune-gpu/src/memory.rs`); `Performance` and `Manual` intentionally support other block sizes.
- **Deferred partial damage:** Defer allocating the full-window `"last frame"` damage texture until 2 consecutive matching partial frames (`crates/rune-render-core/src/damaged/retained.rs`).
- **Shader module teardown:** Drop `wgpu::ShaderModule`s on idle `give_back()`, `clear_for_park()`, and post-startup settle. During active `trim_unused()`, drop them once the device has gone 60 s without new shader or pipeline compilation. Cache hits do not reset this clock. Keep compiled pipelines and layouts ready for reuse. Never drop modules inside `take_pinned()`/`wait_pinned()`, which would force startup `effect_warm` to recompile the uber shader.
- **Locks, workers & occlusion skips:** Drop GPU/COM handles outside mutexes, join background compiler/cache workers on `Drop` ahead of `wgpu::Device`, and keep `changes_layer_structure` / `Occlusion::rebuild` skip paths intact.

### Metal (Apple Silicon)

- **Zero-blit steady frames:** Avoid opening `MTLBlitCommandEncoder` on steady frames — it reserves an unmapped ~42–135 MiB AGX blit pool in `phys_footprint`. Tag every blit call with `reason: &'static str` under `RUNE_GPU_LOG=1` and route texture restores/copies through `textureLoad` render passes.
- **Shared textures (`MTLStorageMode::Shared`):**
  - Use `MTLStorageMode::Shared` (`replaceRegion`) on physical Apple Silicon (excluding `Apple Paravirtual`) for sampled textures and `R8Unorm` Windfoil `COPY_DST | RENDER_ATTACHMENT` atlases.
  - Omit `COPY_SRC` on Windfoil atlases except tests/`RUNE_FILL_DRIFT`, attach `LazyInit::initialized` for `StoreOp::Discard`, keep colour render targets `Private`, and keep `Renderer::outline_texture` (`crates/rune-render-core/src/outlines.rs`) and `Renderer::image_texture` (`crates/rune-render-core/src/pipelines.rs`) off `COPY_SRC` (non-Apple targets add `COPY_SRC` for GPU-to-GPU row copy on growth).
- **Events & idle buffer spares:** Never call `wait_texture_idle` on external `MTLEvent`s; trim idle buffer spares after `SPARE_IDLE_COOLDOWN` (2 s) / `PollType::Wait`.
- **Surfaces & HDR budgets:** Keep macOS main windows at 3 drawables (`desired_maximum_frame_latency = 2`, capped to 2 during launch via `LaunchDrawables` so Metal only allocates the third drawable lazily when active scrolling needs it) across all display refresh rates, including 60 Hz, with `CAMetalLayer.framebufferOnly = true` (AFBC lossless compression). Never default 60 Hz macOS main windows to 2 drawables (`desired_maximum_frame_latency = 1`): because WindowServer holds one drawable through VSync scanout and compositor handoff while the next is queued/rendering, capping a 60 Hz window to 2 drawables blocks `nextDrawable()` for 11–14 ms and drops continuous trackpad scrolling to 30 Hz (`33.3 ms`). Explicit `.frame_latency(1)` remains available for auxiliary windows. Scale SDR (4 B/px) vs HDR (8 B/px) layer cache and spare budgets by bytes-per-pixel.

### DX12 (Windows)

- **Host-visible buffers:** Keep `CpuToGpu`/`GpuToCpu` buffers committed via `CreateCommittedResource` (off `gpu-allocator` suballocator blocks to avoid reverse-scan pinning and excess WDDM shadow commit).
- **Heaps & shader cache:** Clamp the D3D12 sampler heap to 2,048 descriptors. Clear `dx12::Device::shader_cache` at idle rest, park, post-startup settle, or active trim after the same 60 s compilation cooldown. Active trim skips a device with a build in progress and excludes new pipeline builds until the HAL cache clear finishes. Existing pipeline state objects remain usable.
- **Command lists & allocators:**
  - Allocate `ID3D12GraphicsCommandList`s lazily (NVIDIA charges ~192 KiB per `Reset()` even on empty lists).
  - Clear `dx12::Queue::temp_lists` immediately after submit so cloned refs do not pin recreated allocators.
  - Keep `AllocatorTrimState` (`LIST_SPIKE_MIN = 12`, `COOLDOWN_RESETS = 16`) disabled on NVIDIA (`0x10DE`, where recreation raises peak commit).
- **Live Windows scans:** Never call `ReadProcessMemory` on untouched WDDM shadow spans (it faults demand-zero shadow pages into `Private WS`).

### Vulkan (Linux & Android)

- **Tier-1 TLSF slab sizing (`crates/rune-gpu/src/vulkan/allocator/sizing.rs`):** `VulkanAllocator::with_memory_hints` reads `DeviceDescriptor::memory_hints` while keeping linear buffers and `OPTIMAL` images in separate `VkDeviceMemory` pools (`bufferImageGranularity`). `MemoryUsage` starts each pool at `256 KiB` and doubles up to `4 MiB` based on the largest live slab in that pool (stepping up as needed for size/alignment, resetting to `256 KiB` once drained, and jumping straight to `max` once `live_vk_allocations >= maxMemoryAllocationCount / 2`). `Performance` keeps fixed `4 MiB` slabs. `Manual` clamps bounds to `64 KiB..=256 MiB`, aligns up to `4 KiB`, and caps persistently mapped host-visible Tier-1 slabs at `4 MiB`.
- **Dedicated host buffers:** Dedicate `>= 256 KiB` host-visible buffers (`DEDICATED_HOST_BUFFER_THRESHOLD`) **only when both instance and device support Vulkan 1.1+ or `VK_KHR_dedicated_allocation` is enabled** (otherwise stay suballocated), capped well below `maxMemoryAllocationCount` (`dedicated_host_buffer_cap`, preventing `gpu-allocator` reverse-scan slab pinning).
- **Dedicated device images:** Dedicate `>= 256 KiB` device-local textures (`DEDICATED_DEVICE_IMAGE_THRESHOLD`) via `AllocationScheme::DedicatedImage` **only when both instance and device support Vulkan 1.1+ or `VK_KHR_dedicated_allocation` is enabled** (otherwise stay suballocated), capped at `(maxMemoryAllocationCount / 4).min(1024)` (`dedicated_device_image_cap`, keeping combined dedicated host-buffer + device-image caps `512 + 1024 = 1536` well below `4096`) with `GpuAllocatorManaged` fallback and allocation + slot cleanup on `bind_image_memory` failure so closed windows release texture VRAM immediately instead of pinning transient suballocation blocks. On Android, `VK_IMAGE_TILING_OPTIMAL` sampled-only images (`TEXTURE_BINDING` with optional `COPY_DST`/`COPY_SRC`) in `256 KiB..=2 MiB` without a driver `VkMemoryDedicatedRequirements` preference/requirement instead share isolated `8 MiB` TLSF slabs (`SAMPLED_IMAGE_SLAB_SIZE`, separate from linear buffers and Tier-1 slabs), retaining at most `SAMPLED_IMAGE_SLABS_KEPT = 2` empty slabs globally across memory types while active (trimmed to `1` on soft trim and `0` on full rest or `OutOfMemory`).
- **Transient command pools:** Recreate bloated `TRANSIENT` command pools on shrink so drivers such as NVIDIA release peak host memory.
- **`VkPipelineCache` policy:**
  - Default-skip Linux proprietary NVIDIA (`0x10DE`, non-NVK/Mesa) `VkPipelineCache` (avoids a redundant ~12.4 MiB anonymous driver mapping) unless `__GL_SHADER_DISK_CACHE=0` or `RUNE_PIPELINE_CACHE=on`.
  - Release `wgpu::PipelineCache` only on `give_back()` / `clear_for_park()` (never `trim_unused()`), guarded by RAII `PipelineCacheGuard`, `pinned_external`, `reopen_gen`, and joining any prior save worker before `finish_spawn`.

## Runtime, `PaintKeep`, `VirtualList` & `RetainedRegion`

- **`apply()` & motion:**
  - Carry `TreeScanSummary` (flags, `InputIndices`, `NodeLists`) across `memo_reused` spans; scan tiny spans (`len <= 2`) linearly instead of binary-searching sparse vectors.
  - Guard `assume_old_present` with `Scene::mutation_gen()` + `nodes_gen`.
  - Prune `None`-phase IDs from `entering_ids` and exclude `.ride_trailing()` from `tx.commit.lands()` skips.
  - Keep `rune-layout`'s `LayoutStore::mounted_style` and runtime `FrameState::latch_live` strictly within `0..present_len` (no stale exiting `SlotId`s).
- **`PaintKeep` boundaries & links:**
  - Always call `keep_close(None)` before `close_layers(None)` at the normal pass → raised/lifted overlay pass boundary.
  - Exclude `lifted_excl` without disabling normal-pass siblings.
  - Dirty only active/previous link nodes (`mark_links_dirty`, never poison idle link-bearing text nodes).
- **Interaction & observers:**
  - Key `InteractionStamp` on `hit_geom_gen` + `nodes_gen` + `hover_paused` (never `build_gen`).
  - Track text-row changes via `text_rows_stamp` + `text_fill_gen` rather than treating non-empty `text_rows` as unconditionally volatile.
  - Skip `report_layout`, `report_drawn` and `report_visible` callbacks when their measured inputs are unchanged.
- **`VirtualList` & `RetainedRegion`:**
  - Preserve the `RowExtentIndex` `LeafGens` bijection (`extents.has_stale() == heights_cache.is_pending()`).
  - The default `PINNED_ROWS` (32) floor on bottom-pinned lists is capped by `(viewport * (1.0 + overscan_vp())).max(PINNED_FLOOR_MIN_PX)` (`1200.0` pt) via `pinned_window_start`, keeping the 32-row floor for compact rows (up to 37.5 pt stride) while preventing tall rows from forcing 32 off-screen rows mounted.
  - On a freshly mounted, restored or replaced bottom-pinned list under `tx.commit.lands()`, when no visible row is mounted yet, `SelectBudget::PinnedFirst` mounts visible rows plus `PINNED_FIRST_GUARD` (`0.05` viewport) above on Frame 1 and schedules incremental `SelectBudget::PinnedFill` (`(0.5 * viewport).max(PINNED_FILL_MIN_BUDGET_PX)`, prospective budget check with >= 1 row/frame forward progress) remounts (`PinnedFill::Deferred`) across subsequent frames; when the final fill batch reaches pre-layout `full_start`, `PinnedFill::Verifying` re-arms `Deferred` in `commit_mounted()` if any measured row shrank so another row now fits. Keep `PinnedFill` updated only when `committing`, gate `remount_virtuals` and nested `keeps.rs` prechecks on `has_deferred_pinned_fill()`, and keep speculative `verify_nested_lists` probes non-committing.
  - Keep `RetainedRegion` isolated subtree layout calling `touch_kept_layouts()` before `end_commit()`.

## `rune-kit` & `rune-psychoscript`

- **Markdown link memo keys (`rune-kit`):** Pass explicit `*_key` memo keys (`on_link_key`, `on_link_secondary_key`, `on_link_hover_key`, `link_help_key`, `link_favicon_key`) whenever attaching capturing Markdown link callbacks.
- **Syntax & budget caches (`rune-kit`):** Route open streaming code fences through `Highlighter::highlight_streaming` so live prefixes never evict settled `syntax::CACHE`, and preserve `Budget::evict`'s `evict_exhausted_commit` same-commit overflow guard.
- **Math worker idle hibernation (`rune-kit`):** The native `rune-math` `wasmi` worker drops guest linear memory (`sandbox.slot`, up to 8 MiB) after `2 s` quiet while keeping `Engine`/`Module` warm, then drops `Sandbox`, clears the inflated KaTeX `FontStore` (`pack.shrink_to_fit()`), and exits the worker thread after `30 s` quiet (or immediately on `Client::rest()` once all clients rest), while keeping `MathCache` bitmaps warm across idle timeouts and reporting live `Sandbox` + `FontStore` + bitmap bytes in `procwatch::Gauge::heap("rune.kit.math")`.
- **`rune-psychoscript`:**
  - Boot `prelude.js` via the shared `BootImage` and drop `.psbc` `CompiledModule`s immediately after `eval_compiled`.
  - Bound worker binary completions with `AtomicBudget` + `ChargeGuard` (releasing before `.then`), and close queues in `Drop for Script`.

## Telemetry & Residency Ledger

- **Process memory pairing (`rune-perf-monitor` UI):** Keep `PrimaryMemoryKind::Rss` as the non-Apple, non-Windows primary and derive Linux `Shared` only from a valid sample (`RSS − RssAnon`, omitted when `RssAnon > RSS`), surfacing it as an approximate row, tooltip segment and text-summary field at tier >= 4 (full panel height), matching Windows `Shared WS`, while macOS `Footprint` and Windows `Private WS` output stay unchanged.
- **`procwatch::Gauge::heap` vs `Gauge::new`:** Report every Rust-heap engine cache with `procwatch::Gauge::heap` + `Lease` — never `Gauge::new` for Rust-heap bytes (`Gauge::new` is for external/off-heap allocations and is subtracted by `Snapshot::unaccounted()`).
- **Heap accounting discipline:**
  - Count Rust heap only (never OS mmaps or GPU VRAM) and deduplicate shared `Arc`/`Rc` allocations once.
  - Keep scroll-only and focus-only paths `O(1)` (`Places` cached `keys_bytes`) and update gauges on mutation.
  - Gate traversals and global assertions on `procwatch::gauges_enabled()`, and assert per-runtime leases in unit tests.
- **Residency ledger (`MemoryDomain`):** Keep `MemoryDomain::GpuLogical` and `MemoryDomain::CpuHeap` strictly separated with `residency_tracking_enabled` off by default so logical GPU bytes never mix into Rust heap totals.
