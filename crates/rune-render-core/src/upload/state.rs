//! Retained GPU upload staging, shadow/hash baseline state, and maintenance helpers (`Uploads`).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize};

use rune_staging::Staging;

use super::*;

/// Wake phase for `Baseline::Hashes` on identical no-op UI redraws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HashesWake {
    /// Freshly demoted or updated: one identical no-op UI wake redraw stays in `Hashes` (`0 B` shadow).
    #[default]
    Fresh,
    /// One identical no-op UI redraw already passed: a second consecutive UI redraw restores
    /// `Baseline::Shadow` so continuous frames (animations, image-atlas updates) regain partial `Damage`.
    SeenNoop,
}

impl HashesWake {
    /// Steps wake state for a UI frame and returns `true` when `Baseline::Shadow` should be restored.
    #[inline]
    pub fn on_ui_frame(&mut self, changed: bool) -> bool {
        if changed {
            return true;
        }
        match *self {
            Self::Fresh => {
                *self = Self::SeenNoop;
                false
            }
            Self::SeenNoop => true,
        }
    }
}

/// Upload state: the staging, and what the instance and globals buffers hold.
pub struct Uploads {
    /// Made on the first upload, which brings the queue.
    pub staging: Option<Staging>,
    /// Device cached on first upload so standalone renderers without an attached host `GpuHandle`
    /// (and `wasm32` renderers where `wgpu::Device` is `!Send`) can still recreate an oversized
    /// instance buffer on `trim_unused` / `give_back`.
    pub device: Option<rune_gpu::Device>,
    /// A compositor's `Frame::write_buffer`s, recorded into the frame's encoder as they come and
    /// sealed when it's submitted. Apart from `staging`, whose `submit` would seal them early.
    pub frame_writes: Option<Staging>,
    /// CPU tracking state for what the GPU instance buffer currently holds.
    pub baseline: Baseline,
    /// Parallel per-[`block_hash::BLOCK`] `BLOCK_FLAG_*` bitmask for `Baseline::Hashes`
    /// (`1 B` / 64 instances, keeping `BlockDigest` tightly packed at `24 B`).
    pub(super) block_flags: Vec<u8>,
    /// Adaptive streak and 2-block liveness probe for bypassing per-block hashing during
    /// sustained `> 50%` dirty `Baseline::Hashes` frames.
    pub(super) bulk_dirty: block_hash::BulkDirtyState,
    /// Monotonic generation bumped whenever the GPU instance buffer or UI baseline is forgotten.
    pub buffer_gen: u64,
    #[doc(hidden)] pub unchanged_prefix: (u64, usize),
    /// Monotonic sequence bumped on every `prepare*`, `forget_instances`, and
    /// `invalidate_ui_baseline` call so pre-encode UI latches fail closed on any intervening upload.
    pub prepare_seq: u64,
    /// Set when `flush_uploads` records copies into an encoder; cleared when `submit_uploads` runs.
    pub unsubmitted_flush: AtomicBool,
    /// Live drawn encoders not yet submitted or dropped, used to rotate GPU instance/glyph buffers.
    pub outstanding_encoders: std::sync::Arc<AtomicUsize>,
    /// Whether `image_batches`, `effects` and `has_layers` were made from the current instances:
    /// false once the list's length or an instance's batch-relevant fields change.
    pub batched: bool,
    /// Whether the current instances hold a layer.
    pub has_layers: bool,
    /// Smallest index of a `Kind::Layer` instance in the batched list, for incremental `batch_from`.
    pub first_layer: Option<u32>,
    /// The viewport last written to globals (`width << 32 | height`, `u64::MAX` before any).
    pub viewport: AtomicU64,
    /// Gamma-space blend, byte-source, and packed scroll-fade stops last written to globals.
    pub srgb: Option<(bool, bool, [u32; 2])>,
    /// Whether element-local TPDF dithering is enabled on 8-bit render targets (on by default).
    pub dither: bool,
    /// Packed `Globals::pad.y` dither bitmask last written to globals.
    pub dither_mask: Option<u8>,
    /// Lifecycle state of the trailing `PROJ_BYTES` (16 B) fallback projection slot in
    /// `Renderer::globals` (see `upload/write/globals.rs`): uninitialized, pending in `Staging`, or
    /// confirmed submitted/written immediately.
    pub(crate) globals_fallback_state: AtomicU8,
    /// Submission sync paired with `Layers::encode_tracker` so a fallback-zero copy flushed into
    /// an unsubmitted `CommandEncoder` is not treated as confirmed until `Renderer::before_submit`.
    pub(crate) globals_fallback_sync: std::sync::Arc<crate::layers_core::encode_tracker::TargetEncodeSync>,
    /// `Staging::lost` as last seen by `prepare` and by `upload_images`.
    pub lost: (u64, u64),
    /// `Atlas::resets` as last seen by `prepare`, so page resets invalidate layer render reuse
    /// even when zero new glyphs upload on the same frame.
    pub atlas_resets: u64,
    /// `Atlas::global_clock` as last seen by `prepare`, so real atlas evictions/resets
    /// advance `atlas_structural_gen` while pure overflow-page appends stay non-evicting.
    pub atlas_clock: u64,
    /// `(paint, has_patched, (ptr, len))` of the next live UI frame (`Renderer::next_instances`).
    pub next: Option<(u64, bool, (usize, usize))>,
    /// Reusable slot-index buffer populated when `next`'s `has_patched` flag is `true`.
    pub next_patched: Vec<u32>,
    /// Certified unchanged same-offset prefix/span proof paired with `(ptr, len)` for the next UI frame.
    pub next_prefix: Option<(prefix::UploadPrefixProof, (usize, usize))>,
    /// Renderer-side epoch stamp recorded when the active UI `Baseline::Shadow` was installed.
    pub shadow_stamp: Option<prefix::ShadowPrefixStamp>,
    /// Consecutive active `Baseline::Shadow` frames with `len * 4 < capacity` (above
    /// `SHADOW_SHRINK_MIN_CAP`).
    pub(super) shadow_small_frames: u8,
    /// Peak live instance count seen across the current `shadow_small_frames` streak.
    pub(super) shadow_small_peak: usize,
    /// Cumulative prefix/span-skip, scanned-instance, comparison, upload-byte, and fallback telemetry.
    pub prefix_stats: prefix::UploadPrefixStats,
    /// Monotonic epoch identifying the active cumulative `prefix_stats` interval.
    pub stats_epoch: u64,
    /// Force bit-for-bit clean prefix/span/suffix shadow assertions even outside `debug_assertions`.
    pub strict_prefix_check: bool,
    /// The last `prepare` wrote only a loop-only frame's slots.
    pub patched: bool,
    /// Highest row uploaded via direct external `Atlas::dirty` writes past `shelf.used_rows()`
    /// per page, so subsequent unchanged `prepare` / `trim_unused` calls never wipe externally
    /// populated glyph pages; cleared when `Atlas::resets()` advances.
    pub atlas_external_rows: Vec<u32>,
    /// Last-seen live row counts (`atlas.page_rows(p)`) per glyph atlas page for rest/trim shrink.
    pub atlas_used_rows: Vec<u32>,
    /// Last-uploaded `(Atlas::page_epoch(p), Atlas::page_content_rev(p))` per glyph atlas page
    /// for this renderer so growing a GPU-backed page copies existing rows GPU-to-GPU via
    /// `COPY_SRC` only when this renderer actually received every previously drained revision.
    pub atlas_page_epochs: Vec<(u64, u64)>,
    /// Last-seen `OutlineStore::rows()` count for idle GPU outline texture shrink.
    pub outline_used_rows: u32,
    /// Rows of a narrow glyph atlas rectangle, gathered from the page's full-width CPU copy and
    /// reused across frames (bounded by [`RECT_GATHER_MAX`]).
    pub atlas_rect: Vec<u8>,
    /// Concatenated instance scratch for [`Renderer::prepare_lists`].
    pub lists: Vec<Instance>,
    /// Reused span scratch when promoting 1:1 `Kind::Image` instances on GPU upload.
    pub promoted: Vec<Instance>,
    /// Same-length flattened view, sorted `(begin, end)` scopes, and active flag for FX-free/FlatCore layers.
    pub(crate) flat_layers: Vec<Instance>,
    pub(crate) flat_layer_scopes: Vec<(u32, u32)>,
    pub(crate) flat_layers_active: bool,
    /// Reused dirty wide-span scratch collected before filtering out compact gray-glyph runs.
    pub dirty_spans: Vec<(std::ops::Range<usize>, image_fast::SpanImageScan)>,
    /// Sorted disjoint root instance ranges skipped from wide GPU uploads when `CompactGlyphGpu`
    /// was dropped without an intervening `prepare` (e.g. failed uber rebind or host loss).
    pub(crate) orphaned_wide_skipped: Vec<std::ops::Range<u32>>,
    /// Conservative front-to-back opaque-occluder map for skipping hidden draw subranges.
    pub occlusion: occlude::Occlusion,
    /// Precomputed per-run expanded bounds for disjoint `Rect`/`Glyph` hoisting when
    /// `baseline` is `Baseline::Hashes` (kept empty on `Baseline::Shadow`).
    pub run_bounds: Vec<draw::runs::RunBound>,
    pub run_bounds_len: usize,
    pub run_bounds_valid: bool,
    /// `true` when the last `sync_run_bounds` proved `kinds[..run_bounds_len]` has at most one
    /// hoistable run so `run_bounds` was intentionally left empty without scanning instances.
    pub(crate) run_bounds_trivial: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub hoist_disjoint_runs: bool,
    /// Opt-in emitted-draw and upload telemetry for the compact gray-glyph measurement gate.
    pub glyph_pack: draw::GlyphPackRecorder,
    pub gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-hooks"))]
    pub globals_writes: u64,
    #[cfg(test)]
    pub globals_fallback_writes: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub batch_runs: u64,
    #[cfg(all(feature = "media", any(test, feature = "test-hooks")))]
    pub surface_format_compiles: u64,
    /// Whether the active frame's native-surface draws record sampled `(surface_id, frame_id)`s.
    #[cfg(feature = "media")]
    pub(crate) collect_sampled_surfaces: bool,
    /// Active sanitized display EDR headroom multiplier (`>= 1.0`, default `1.0`) forwarded to
    /// the native-surface renderer.
    pub(crate) edr_headroom: f32,
    /// Per-page mip-level bindings and deduplicated multi-mip GPU textures for block-compressed images.
    #[doc(hidden)]
    pub block_images: compressed::BlockImageState,
    /// Budgeted image atlases whose drawn heads stay pinned until `Renderer::submit` completes.
    pub(crate) pinned_budget_atlases: head_control::PinnedBudgetAtlases,
    /// Keeps CPU glyph-page, outline-texel, and image-page shadows and holds `OutlineStore` on
    /// `Support::MasksOnly` across every `prepare*`, `upload_images`, and `attach_text` call
    /// while a CPU painter still shares the runtime's atlases during Windows CPU-to-GPU handover.
    pub retain_cpu_for_handover: bool,
    /// Lazily boxed CPU shadow and dirty-slot tracker for `Renderer::spatial_buf` (binding 7).
    pub(crate) spatial: Option<Box<SpatialUploadState>>,
    /// Lazily boxed persistent per-chunk GPU upload arena (`None` = 0 B heap/VRAM when unused).
    pub(crate) chunks: Option<Box<chunks::ChunkArena>>,
    /// Cumulative bytes staged into `Renderer::spatial_buf` across `set_spatial_nodes` calls.
    #[cfg(any(test, feature = "test-hooks"))]
    pub spatial_write_bytes: u64,
    /// Test-only override forcing `Globals.pad.x = 0.0` so shaders take the non-plain-view path.
    #[cfg(any(test, feature = "test-hooks"))]
    pub disable_plain_image_view: bool,
}

/// Rust-heap breakdown gauge tracking GPU upload baseline, staging scratch, and occlusion buffers.
pub(crate) static UPLOADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.uploads");

impl Default for Uploads {
    fn default() -> Uploads {
        Uploads {
            staging: None,
            device: None,
            frame_writes: None,
            baseline: Baseline::Empty,
            block_flags: Vec::new(),
            bulk_dirty: block_hash::BulkDirtyState::default(),
            buffer_gen: 1,
            unchanged_prefix: (0, 0),
            prepare_seq: 0,
            unsubmitted_flush: AtomicBool::new(false),
            outstanding_encoders: std::sync::Arc::new(AtomicUsize::new(0)),
            batched: false,
            has_layers: false,
            first_layer: None,
            viewport: AtomicU64::new(u64::MAX),
            srgb: None,
            dither: true,
            dither_mask: None,
            globals_fallback_state: AtomicU8::new(write::FALLBACK_UNINITIALIZED),
            globals_fallback_sync: std::sync::Arc::new(crate::layers_core::encode_tracker::TargetEncodeSync::default()),
            lost: (0, 0),
            atlas_resets: 0,
            atlas_clock: 0,
            next: None,
            next_patched: Vec::new(),
            next_prefix: None,
            shadow_stamp: None,
            shadow_small_frames: 0,
            shadow_small_peak: 0,
            prefix_stats: prefix::UploadPrefixStats::new(),
            stats_epoch: prefix::next_upload_stats_epoch(),
            strict_prefix_check: false,
            patched: false,
            atlas_external_rows: Vec::new(),
            atlas_used_rows: Vec::new(),
            atlas_page_epochs: Vec::new(),
            outline_used_rows: 0,
            atlas_rect: Vec::new(),
            lists: Vec::new(),
            promoted: Vec::new(),
            flat_layers: Vec::new(),
            flat_layer_scopes: Vec::new(),
            flat_layers_active: false,
            dirty_spans: Vec::new(),
            orphaned_wide_skipped: Vec::new(),
            occlusion: occlude::Occlusion::default(),
            run_bounds: Vec::new(),
            run_bounds_len: 0,
            run_bounds_valid: false,
            run_bounds_trivial: false,
            #[cfg(any(test, feature = "test-hooks"))]
            hoist_disjoint_runs: true,
            glyph_pack: draw::GlyphPackRecorder::default(),
            gauge: procwatch::Lease::empty(&UPLOADS_GAUGE),
            #[cfg(any(test, feature = "test-hooks"))]
            globals_writes: 0,
            #[cfg(test)]
            globals_fallback_writes: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            batch_runs: 0,
            #[cfg(all(feature = "media", any(test, feature = "test-hooks")))]
            surface_format_compiles: 0,
            #[cfg(feature = "media")]
            collect_sampled_surfaces: false,
            edr_headroom: 1.0,
            block_images: compressed::BlockImageState::default(),
            pinned_budget_atlases: head_control::PinnedBudgetAtlases::default(),
            retain_cpu_for_handover: false,
            spatial: None,
            chunks: None,
            #[cfg(any(test, feature = "test-hooks"))]
            spatial_write_bytes: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            disable_plain_image_view: false,
        }
    }
}

impl Uploads {
    /// Arms `(paint, patched, id)` for the next live UI `prepare`, reusing [`Self::next_patched`]
    /// backing capacity across `loop_only` frames.
    pub(crate) fn set_next(&mut self, paint: u64, patched: Option<&[u32]>, id: (usize, usize)) {
        let has_patched = if let Some(slots) = patched {
            let prev_cap = self.next_patched.capacity();
            self.next_patched.clear();
            self.next_patched.extend_from_slice(slots);
            if self.next_patched.capacity() != prev_cap {
                self.sync_gauge();
            }
            true
        } else {
            self.next_patched.clear();
            false
        };
        self.next = Some((paint, has_patched, id));
    }

    /// Advances the monotonic prepare sequence (wrapping past zero so armed latches stay non-zero).
    #[inline]
    pub fn bump_prepare_seq(&mut self) {
        self.prepare_seq = self.prepare_seq.wrapping_add(1).max(1);
    }

    /// Forgets what the instance buffer holds, so the next frame writes and batches it all.
    pub fn forget_instances(&mut self) {
        let had = self.baseline.heap_bytes() > 0 || self.flat_layers_heap_bytes() > 0;
        self.baseline = Baseline::Empty;
        self.clear_flat_layers();
        self.block_flags.clear();
        self.bulk_dirty.reset();
        self.buffer_gen = self.buffer_gen.wrapping_add(1).max(1);
        self.bump_prepare_seq();
        self.shadow_stamp = None;
        self.reset_shadow_hysteresis();
        self.batched = false;
        self.first_layer = None;
        self.occlusion.invalidate();
        self.invalidate_run_bounds();
        self.invalidate_chunk_arena();
        if had {
            self.sync_gauge();
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_chunk_mode_active(&self) -> bool {
        self.chunks.as_deref().is_some_and(chunks::ChunkArena::is_active)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)]
    pub fn has_chunk_arena(&self) -> bool {
        self.chunks.is_some()
    }

    #[inline]
    pub(crate) fn deactivate_chunks(&mut self) {
        if let Some(arena) = self.chunks.as_deref_mut() {
            arena.deactivate();
        }
    }

    #[inline]
    pub(crate) fn invalidate_chunk_arena(&mut self) {
        if let Some(arena) = self.chunks.as_deref_mut() {
            arena.invalidate();
        }
    }

    pub(crate) fn clear_flat_baseline_for_chunks(&mut self) {
        let had = self.baseline.heap_bytes() > 0 || self.flat_layers_heap_bytes() > 0;
        self.baseline = Baseline::Empty;
        self.clear_flat_layers();
        self.block_flags.clear();
        self.bulk_dirty.reset();
        self.buffer_gen = self.buffer_gen.wrapping_add(1).max(1);
        self.shadow_stamp = None;
        self.reset_shadow_hysteresis();
        self.occlusion.invalidate();
        self.invalidate_run_bounds();
        if had {
            self.sync_gauge();
        }
    }

    #[inline]
    pub(crate) fn record_spatial_bytes(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.spatial_write_bytes += bytes;
        }
        if let Some(sp) = self.spatial.as_deref_mut() {
            sp.bytes_uploaded = sp.bytes_uploaded.saturating_add(bytes);
        }
        if let Some(arena) = self.chunks.as_deref_mut() {
            arena.spatial_bytes_uploaded = arena.spatial_bytes_uploaded.saturating_add(bytes);
        }
    }

    #[inline]
    pub(crate) fn chunk_buffer_residency(&self) -> Option<(u64, u64)> {
        self.chunks.as_deref().and_then(chunks::ChunkArena::buffer_residency)
    }

    #[inline]
    pub fn invalidate_run_bounds(&mut self) {
        self.run_bounds.clear();
        self.run_bounds_len = 0;
        self.run_bounds_valid = false;
        self.run_bounds_trivial = false;
    }

    #[inline]
    pub fn run_bounds_valid_for(&self, len: usize) -> bool {
        self.run_bounds_valid && self.run_bounds_len == len
    }

    pub fn invalidate_ui_baseline(&mut self) {
        self.next = None;
        self.next_patched.clear();
        self.next_prefix = None;
        if let Some(a) = self.chunks.as_deref_mut() {
            a.held_paint = None;
        }
        self.shadow_stamp = None;
        self.reset_shadow_hysteresis();
        self.buffer_gen = self.buffer_gen.wrapping_add(1).max(1);
        self.bump_prepare_seq();
        let prev = self.baseline.heap_bytes() + self.flat_layers_heap_bytes();
        self.baseline.demote_to_hashes();
        self.flat_layers = Vec::new();
        self.block_flags.clear();
        self.bulk_dirty.reset();
        self.invalidate_run_bounds();
        if self.baseline.heap_bytes() + self.flat_layers_heap_bytes() != prev {
            self.sync_gauge();
        }
    }

    #[inline]
    pub fn shadow_instances(&self) -> Option<&[Instance]> {
        self.baseline.shadow_instances()
    }

    #[inline]
    pub(crate) fn effective_shadow_instances(&self) -> Option<&[Instance]> {
        if !self.flat_layers_active { return self.shadow_instances(); }
        (self.flat_layers.len() == self.baseline.shadow_instances()?.len()).then_some(self.flat_layers.as_slice())
    }

    #[inline]
    fn flat_layers_heap_bytes(&self) -> usize {
        self.flat_layers.capacity() * std::mem::size_of::<Instance>()
            + self.flat_layer_scopes.capacity() * std::mem::size_of::<(u32, u32)>()
    }

    #[inline]
    fn clear_flat_layers(&mut self) {
        self.flat_layers = Vec::new(); self.flat_layer_scopes = Vec::new(); self.flat_layers_active = false;
    }

    #[inline]
    pub(crate) fn note_external_atlas_rows(&mut self, page: usize, rows: u32) {
        if self.atlas_external_rows.len() <= page {
            self.atlas_external_rows.resize(page + 1, 0);
        }
        self.atlas_external_rows[page] = self.atlas_external_rows[page].max(rows);
    }

    #[inline]
    pub(crate) fn external_atlas_rows(&self, page: usize) -> u32 {
        self.atlas_external_rows.get(page).copied().unwrap_or(0)
    }

    #[inline]
    #[doc(hidden)]
    pub fn atlas_page_state(&self, page: usize) -> (u64, u64) {
        self.atlas_page_epochs.get(page).copied().unwrap_or((0, 0))
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_atlas_page_state(&mut self, page: usize, state: (u64, u64)) {
        if self.atlas_page_epochs.len() <= page {
            self.atlas_page_epochs.resize(page + 1, (0, 0));
        }
        self.atlas_page_epochs[page] = state;
    }

    pub fn staging(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Staging {
        if self.device.is_none() {
            self.device = Some(device.clone());
        }
        self.staging
            .get_or_insert_with(|| Staging::new(device, queue))
            .clone()
    }

    /// Syncs `rune.render.uploads` for `baseline`, `lists`, `promoted`, and `occlusion`
    /// retained capacities.
    #[inline]
    pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let scratch = (self.lists.capacity() + self.promoted.capacity())
                * std::mem::size_of::<Instance>()
                + self.dirty_spans.capacity()
                    * std::mem::size_of::<(std::ops::Range<usize>, image_fast::SpanImageScan)>()
                + self.orphaned_wide_skipped.capacity()
                    * std::mem::size_of::<std::ops::Range<u32>>()
                + self.run_bounds.capacity() * std::mem::size_of::<draw::runs::RunBound>()
                + self.block_flags.capacity()
                + self.next_patched.capacity() * std::mem::size_of::<u32>()
                + usize::from(self.spatial.is_some()) * std::mem::size_of::<SpatialUploadState>()
                + self.flat_layers_heap_bytes()
                + self.chunks.as_deref().map_or(0, |c| std::mem::size_of::<chunks::ChunkArena>() + c.heap_bytes());
            self.gauge.set(self.baseline.heap_bytes() + scratch + self.occlusion.heap_bytes());
        }
    }

    /// Frees the gathered glyph atlas rectangle and `prepare_lists` scratch (`Renderer::give_back(true)`).
    pub fn give_back_rect(&mut self) {
        self.atlas_rect = Vec::new();
        self.lists = Vec::new();
        self.promoted = Vec::new();
        self.clear_flat_layers();
        self.dirty_spans = Vec::new();
        self.orphaned_wide_skipped = Vec::new();
        self.occlusion.give_back();
        self.block_flags = Vec::new();
        self.bulk_dirty.reset();
        self.run_bounds = Vec::new();
        self.run_bounds_len = 0;
        self.run_bounds_valid = false;
        self.run_bounds_trivial = false;
        if self.next.is_none() {
            self.next_patched = Vec::new();
        }
        self.sync_gauge();
    }

    fn clear_transient_scratch(&mut self) {
        self.atlas_rect = Vec::new();
        if self.lists.is_empty() {
            self.lists = Vec::new();
        } else {
            let target = self.lists.len();
            if self.lists.capacity() > target.saturating_add(target >> 1) {
                self.lists.shrink_to(target.saturating_add(target >> 2));
            }
        }
        self.promoted = Vec::new();
        if !self.flat_layers_active {
            self.clear_flat_layers();
        } else if !matches!(self.baseline, Baseline::Shadow { .. }) {
            self.flat_layers = Vec::new();
        }
        self.dirty_spans = Vec::new();
        if self.orphaned_wide_skipped.is_empty() {
            self.orphaned_wide_skipped = Vec::new();
        }
        self.occlusion.trim_unused();
        if !self.run_bounds_valid || self.run_bounds.is_empty() {
            self.run_bounds = Vec::new();
        } else {
            let target = self.run_bounds.len().max(16);
            if self.run_bounds.capacity() > target.saturating_add(target >> 1) {
                self.run_bounds.shrink_to(target);
            }
        }
        if self.block_flags.is_empty() || !matches!(self.baseline, Baseline::Hashes { .. }) {
            self.block_flags = Vec::new();
        } else {
            let target = self.block_flags.len().max(16);
            if self.block_flags.capacity() > target.saturating_add(target >> 1) {
                self.block_flags.shrink_to(target);
            }
        }
        if self.next.is_none() {
            self.next_patched = Vec::new();
        }
        if self.chunks.as_deref().is_some_and(|c| !c.is_active()) {
            self.chunks = None;
        }
        self.sync_gauge();
    }
    /// Resets the active `Baseline::Shadow` shrink-hysteresis streak.
    #[inline]
    pub(super) fn reset_shadow_hysteresis(&mut self) {
        self.shadow_small_frames = 0;
        self.shadow_small_peak = 0;
    }

    /// Tracks active `Baseline::Shadow` occupancy after a UI upload and shrinks oversized
    /// capacity in place once `len * 4 < capacity` (above `SHADOW_SHRINK_MIN_CAP`) holds for
    /// `SHADOW_SHRINK_FRAMES` consecutive frames, mirroring `Damage::Scratch::record_usage`.
    ///
    /// Targeting `(peak * 2).max(SHADOW_SHRINK_MIN_CAP / 2)` preserves a 2× hysteresis band below
    /// the `len * 4 < capacity` trigger (even under power-of-two allocator rounding), keeps live
    /// instances, `held_paint`, and `shadow_stamp` intact (no baseline invalidation), and syncs
    /// `rune.render.uploads` when capacity strictly decreases.
    #[inline]
    pub(super) fn record_shadow_usage(&mut self, len: usize) -> bool {
        let cap = match &self.baseline {
            Baseline::Shadow { instances, .. } => instances.capacity(),
            Baseline::Empty | Baseline::Hashes { .. } => {
                self.reset_shadow_hysteresis();
                return false;
            }
        };
        let limit = len
            .saturating_mul(4)
            .max(block_hash::SHADOW_SHRINK_MIN_CAP);
        if cap <= limit {
            self.reset_shadow_hysteresis();
            return false;
        }
        self.shadow_small_peak = self.shadow_small_peak.max(len);
        self.shadow_small_frames = self.shadow_small_frames.saturating_add(1);
        if self.shadow_small_frames < block_hash::SHADOW_SHRINK_FRAMES {
            return false;
        }
        let target = self
            .shadow_small_peak
            .saturating_mul(2)
            .max(block_hash::SHADOW_SHRINK_MIN_CAP / 2);
        self.reset_shadow_hysteresis();
        let shrunk = self.baseline.shrink_shadow_to(target);
        if shrunk {
            self.sync_gauge();
        }
        shrunk
    }

    /// Lazily hashes and drops the `Vec<Instance>` UI shadow at visible idle rest (`give_back(false)`).
    pub fn shrink_idle(&mut self) {
        self.shadow_stamp = None;
        self.reset_shadow_hysteresis();
        self.bulk_dirty.reset();
        if self.baseline.demote_to_hashes() {
            self.block_flags.clear();
            self.invalidate_run_bounds();
        } else {
            self.baseline.shrink_digests();
        }
        if let Some(arena) = self.chunks.as_deref_mut() {
            if arena.is_active() {
                arena.evict_unused_for_idle();
            } else {
                self.chunks = None;
            }
        }
        self.clear_transient_scratch();
    }
    /// Active soft-trim shadow maintenance (`Renderer::trim_unused`): demotes `Shadow` -> `Hashes`
    /// after `SHADOW_QUIET_AFTER` without a UI upload, trims active shadow/digest slack down to
    /// warm headroom (or frees empty capacity), releases transient promotion/rect scratch
    /// unconditionally, and syncs `rune.render.uploads`. Returns `true` when demoted.
    pub fn trim_unused_shadow(&mut self, now: rune_core::time::Instant) -> bool {
        let demoted = self.baseline.demote_if_quiet(now);
        if demoted {
            self.shadow_stamp = None;
            self.reset_shadow_hysteresis();
            self.block_flags.clear();
            self.bulk_dirty.reset();
            self.invalidate_run_bounds();
        } else if self.baseline.shrink_if_oversized() {
            self.reset_shadow_hysteresis();
        }
        self.clear_transient_scratch();
        demoted
    }
    pub fn give_back_instances(&mut self) {
        self.chunks = None;
        self.forget_instances();
        self.sync_gauge();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn shadow_capacity(&self) -> usize {
        match &self.baseline {
            Baseline::Shadow { instances, .. } => instances.capacity(),
            _ => 0,
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn shadow_len(&self) -> usize {
        match &self.baseline {
            Baseline::Shadow { instances, .. } => instances.len(),
            _ => 0,
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hash_block_count(&self) -> usize {
        match &self.baseline {
            Baseline::Hashes { digests, .. } => digests.len(),
            _ => 0,
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hash_block_capacity(&self) -> usize {
        match &self.baseline {
            Baseline::Hashes { digests, .. } => digests.capacity(),
            _ => 0,
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn promoted_capacity(&self) -> usize {
        self.promoted.capacity()
    }

    /// Frees the staging chunks kept for reuse (`Renderer::give_back`).
    pub fn trim(&self) {
        if let Some(staging) = &self.staging {
            staging.trim();
        }
        if let Some(frame_writes) = &self.frame_writes {
            frame_writes.trim();
        }
    }

    /// Frees retained oversized staging chunks and trims idle normal chunks (dropping the final
    /// `128 KiB` idle chunk on devices with `uses_shared_textures`).
    pub fn trim_oversized(&self) {
        let shared = self.device.as_ref().is_some_and(rune_gpu::uses_shared_textures);
        if let Some(staging) = &self.staging {
            staging.trim_oversized_for(shared);
        }
        if let Some(frame_writes) = &self.frame_writes {
            frame_writes.trim_oversized_for(shared);
        }
    }

    /// Whether any recyclable oversized staging chunks are in flight on the GPU.
    pub fn has_oversized_in_flight(&self) -> bool {
        self.staging
            .as_ref()
            .is_some_and(Staging::has_oversized_in_flight)
            || self
                .frame_writes
                .as_ref()
                .is_some_and(Staging::has_oversized_in_flight)
    }

    /// Combined logical residency across both staging rings (`staging` + `frame_writes`).
    pub fn staging_residency(&self) -> rune_staging::StagingResidency {
        let mut out = self
            .staging
            .as_ref()
            .map(Staging::residency)
            .unwrap_or_default();
        if let Some(fw) = &self.frame_writes {
            let b = fw.residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(b.allocated_bytes);
            out.used_bytes = out.used_bytes.saturating_add(b.used_bytes);
            out.pinned_bytes = out.pinned_bytes.saturating_add(b.pinned_bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(b.evictable_bytes);
            out.in_flight_bytes = out.in_flight_bytes.saturating_add(b.in_flight_bytes);
            out.allocations = out.allocations.saturating_add(b.allocations);
        }
        out
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn stats(&self) -> rune_staging::Stats {
        self.staging
            .as_ref()
            .map(Staging::stats)
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn frame_writes_stats_any(&self) -> rune_staging::Stats {
        self.frame_writes
            .as_ref()
            .map(Staging::stats)
            .unwrap_or_default()
    }

    #[cfg(all(any(test, feature = "test-hooks"), feature = "test-gpu-counters"))]
    pub fn frame_write_stats(&self) -> rune_staging::Stats {
        self.frame_writes
            .as_ref()
            .map(Staging::stats)
            .unwrap_or_default()
    }
}

impl Renderer {
    /// Forces every `prepare*`, `upload_images`, and `attach_text` call on this renderer (including
    /// custom compositor callbacks) to retain CPU atlas pages, image pages, and outline texels and
    /// keep `OutlineStore` on `Support::MasksOnly` until handover commits.
    #[doc(hidden)]
    #[inline]
    pub fn set_retain_cpu_for_handover(&mut self, retain: bool) {
        self.uploads.retain_cpu_for_handover = retain;
    }

    /// Whether this renderer currently forces CPU atlas/outline retention for handover.
    #[doc(hidden)]
    #[inline]
    pub fn retain_cpu_for_handover(&self) -> bool {
        self.uploads.retain_cpu_for_handover
    }

    /// Outline support reported to `Atlas`: while retaining CPU shadows for handover, keeps
    /// Windfoil/untried renderers on `Support::MasksOnly` so CPU frames never emit direct outline
    /// quads or bypass `fill_masks` until handover commits.
    #[inline]
    pub(crate) fn effective_outline_support(&self, retain_cpu: bool) -> rune_paint::atlas::OutlineSupport {
        variant::windfoil_warm::effective_outline_support_for(
            self.uber.support(),
            cfg!(target_os = "android") && matches!(self.uber, variant::Uber::Classic),
            retain_cpu,
        )
    }
}

#[cfg(test)]
#[path = "shadow_trim_tests.rs"]
mod shadow_trim_tests;
