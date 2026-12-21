//! Batched per-frame Gaussian blur atlas for all eligible blurred layers (including `N = 1`,
//! explicit `El::blur`, `Transition::blur`, non-plain children, and nested blurred layers).
//!
//! Three blur tiers share one **immutable** sharp-capture atlas texture per nesting depth:
//! - **Small σ (`<= 1.33 px`):** 0 blur passes — captured crisp and blurred inline via the exact
//!   2D tensor product of paired linear taps (3×3 or 5×5) during compositing.
//! - **Direct (`1.33 < σ <= 3.0 px`):** 1 instanced Direct-H pass (`page.view -> scratch`) with
//!   1D vertical Gaussian evaluated inline in `blur_atlas_composite.wgsl`.
//! - **Reduced (`σ > 3.0 px`):** 3 reduced-resolution passes (`Prefilter -> H -> V` into scratch)
//!   with direct bilinear upscale in `blur_atlas_composite.wgsl` (zero Pass 4 reconstruction).
//!
//! `page.texture` / `page.view` is NEVER overwritten by blur passes in any configuration. Single-page
//! frames share `ScratchPool::primary` / `ScratchPool::work` with zero extra per-page allocations;
//! multi-page or mixed frames use dedicated per-page output scratch so pages never clobber each
//! other while keeping `page.texture` immutable and blur passes strictly 0 / 1 / 3.

mod capture;
pub mod encode;
pub mod gpu;
pub mod pack;
pub mod pipelines;
pub mod plan;
pub(crate) mod rebind;
pub mod wgsl;

use std::mem::{offset_of, size_of};
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
pub use pack::{
    BlurAtlasPlan, BlurCohortSlot, CohortSlotPlacement, PackInput, PackedPage, PackedTile,
    atlas_page_size, pack_depth_pages, pack_reduced_layout,
};
pub use pipelines::{
    BlurAtlasPipelines, blur_atlas_abi_hash, make_blur_quad, make_blur_quad_ex,
    make_reduced_quads, make_reduced_quads_ex, make_small_taps, write_direct_v_taps,
};

/// Maximum sigma in device pixels that composites inline via 2D tap product with 0 blur passes.
pub const SMALL_SIGMA_MAX: f32 = 1.33;

/// Maximum sigma in device pixels that runs 1-pass Direct separable Gaussian; wider sigmas run
/// 3-pass Reduced Gaussian matching `layer_blur::Mode::Reduced`.
pub const DIRECT_SIGMA_MAX: f32 = 3.0;

/// Maximum atlas page side in device pixels; entries exceeding the atlas side fall back to their
/// own `Disposition::Render` target and still blur.
pub const MAX_ATLAS_DIM: u32 = 8192;

/// Sentinel parent identity distinguishing `BlurAtlas` capture/composite bind groups from
/// `Target::identity` (which starts at 1).
pub const ATLAS_PARENT_ID: u64 = u64::MAX;

/// Composite shader mode values stored in `Instance::params[3]`.
pub const COMPOSITE_MODE_SMALL_2D: f32 = 1.0;
pub const COMPOSITE_MODE_DIRECT_V: f32 = 2.0;
pub const COMPOSITE_MODE_REDUCED: f32 = 3.0;
pub const COMPOSITE_MODE_DIRECT_V_LOOP: f32 = 4.0;

/// Which blur execution tier a tile's sigma selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlurTier {
    Small,
    Direct,
    Reduced,
}

/// Which texture a `BlurAtlas` tile's composite draw binds at `@group(0) @binding(2)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlurCompositeSource {
    /// Immutable sharp `AtlasPage::texture` (Small-σ 2D inline blur).
    AtlasPage,
    /// Direct-H output (`ScratchPool::primary` when exclusive, or `page.direct_scratch`).
    DirectOut,
    /// Finished Reduced output (`ScratchPool::work` when exclusive, or `page.reduced_scratch`).
    ReducedOut,
}

/// How an `AtlasPage` runs Pass 0 sharp capture on the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageCaptureMode {
    /// All tiles already have confirmed sharp captures in `page.texture`; skip Pass 0 completely.
    Skip,
    /// Clear the entire page (`LoadOp::Clear`) and capture all active tiles.
    Full,
    /// Preserve existing captured tiles (`LoadOp::Load`) and capture only newly woken virgin tiles.
    Incremental,
}

#[inline]
pub fn blur_tier(sigma: f32, size: [u32; 2]) -> BlurTier {
    let s = sigma.clamp(0.001, layer_blur::MAX_SIGMA);
    if s <= SMALL_SIGMA_MAX {
        BlurTier::Small
    } else if s <= DIRECT_SIGMA_MAX {
        BlurTier::Direct
    } else {
        let fsize = [size[0] as f32, size[1] as f32];
        let red = layer_blur::reduced_extent(fsize, s);
        if red != fsize { BlurTier::Reduced } else { BlurTier::Direct }
    }
}

/// Returns `[sx, sy, tx, ty]` if `turn` is an axis-aligned positive scale + translate that can
/// composite directly on `BlurAtlas` without falling back to an own-target `affine` pass.
#[inline]
pub fn axis_aligned_positive_scale(turn: Option<LayerTransform>) -> Option<[f32; 4]> {
    match turn {
        Some(LayerTransform::Affine([sx, b, c, sy, tx, ty]))
            if b == 0.0
                && c == 0.0
                && sx > 0.0
                && sy > 0.0
                && sx.is_finite()
                && sy.is_finite()
                && tx.is_finite()
                && ty.is_finite() =>
        {
            Some([sx, sy, tx, ty])
        }
        _ => None,
    }
}

/// Per-tile instanced vertex record for blur-atlas H/V and prefilter passes (80 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlurAtlasQuad {
    pub dst_rect: [f32; 4],
    pub src_rect: [f32; 4],
    pub taps0: [f32; 4],
    pub taps1: [f32; 4],
    pub taps2: [f32; 4],
}

/// Uniform buffer for one blur-atlas pass (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlurPassUniform {
    /// `[target_w, target_h, mode (0=H, 1=V, 2=Prefilter), 0.0]`.
    pub config: [f32; 4],
}

const _: () = {
    assert!(size_of::<BlurAtlasQuad>() == 80);
    assert!(offset_of!(BlurAtlasQuad, dst_rect) == 0);
    assert!(offset_of!(BlurAtlasQuad, src_rect) == 16);
    assert!(offset_of!(BlurAtlasQuad, taps0) == 32);
    assert!(offset_of!(BlurAtlasQuad, taps1) == 48);
    assert!(offset_of!(BlurAtlasQuad, taps2) == 64);
    assert!(size_of::<BlurPassUniform>() == 16);
};
crate::pod::impl_pod_zeroable!(BlurAtlasQuad {
    dst_rect: [f32; 4], src_rect: [f32; 4], taps0: [f32; 4], taps1: [f32; 4], taps2: [f32; 4],
});
crate::pod::impl_pod_zeroable!(BlurPassUniform { config: [f32; 4] });

/// Shared per-page projection slab lease (`[0, 0, page_w, page_h]`) and image/glyph page bind
/// groups for Pass 0 capture (O(pages) bind groups, never O(N)).
pub struct AtlasCaptureSlot {
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub binding: u64,
    pub base: rune_gpu::BindGroup,
    pub images: Vec<Option<rune_gpu::BindGroup>>,
    pub glyphs: Vec<Option<rune_gpu::BindGroup>>,
    pub bound_images: Vec<(usize, u64)>,
    pub bound_glyphs: Vec<(usize, u64)>,
    pub needed_images: Vec<usize>,
    pub needed_glyphs: Vec<usize>,
}

impl AtlasCaptureSlot {
    #[inline]
    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
    }

    #[inline]
    pub fn clear_bound_pages(&mut self) {
        self.images.clear();
        self.glyphs.clear();
        self.bound_images.clear();
        self.bound_glyphs.clear();
    }
}

/// Per-tile projection slab lease (`[capture_rect.x - atlas_pos.x, capture_rect.y - atlas_pos.y,
/// page_w, page_h]`) allocated lazily ONLY for tiles hosting non-plain `ChildLayer` or
/// `InlineCutout` descendants.
pub struct TileCaptureSlot {
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub binding: u64,
    pub base: rune_gpu::BindGroup,
    pub images: Vec<Option<rune_gpu::BindGroup>>,
    pub bound_images: Vec<(usize, u64)>,
    pub needed_images: Vec<usize>,
}

impl TileCaptureSlot {
    #[inline]
    pub fn clear_bound_images(&mut self) {
        self.images.clear();
        self.bound_images.clear();
    }
}

/// One ordered draw command inside an atlas page's Pass 0 capture.
#[derive(Clone, Copy, Debug)]
pub enum CaptureCmd {
    /// Draws translated plain instances `range.0..range.1` from `page.capture_instances`.
    Plain {
        bind: BatchBind,
        scissor: [u32; 4],
        range: (u32, u32),
        additive: bool,
    },
    /// Composites an already-blurred inner-depth `BlurAtlas` child tile into this outer page.
    NestedChild {
        child_page: u16,
        nested_quad_idx: u32,
        source: BlurCompositeSource,
        scissor: [u32; 4],
    },
    /// Composites a non-atlas offscreen child `Target` using the hosting tile's `TileCaptureSlot`.
    ChildLayer {
        child_index: u32,
        tile_blend: Blend,
        scissor: [u32; 4],
    },
    /// Draws an `InlineCutout` leaf directly into the hosting tile using its `TileCaptureSlot`.
    InlineCutout {
        slot: u32,
        tile_slot: u32,
        scissor: [u32; 4],
    },
}

/// Sharp capture metadata retained per tile on an `AtlasPage` so subsequent frames with identical
/// static content (even while outer scale, opacity, or blur σ animate) skip Pass 0 completely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturedTileRecord {
    pub atlas_pos: [u32; 2],
    pub size: [u32; 2],
    pub captured_rect: [i32; 4],
    pub capture_sig: (u64, u64),
    pub image_mask: u64,
}

/// One active tile inside an [`AtlasPage`].
#[derive(Clone, Copy, Debug)]
pub struct ActiveAtlasTile {
    pub layer_index: usize,
    pub rect: [f32; 4],
    pub capture_rect: [i32; 4],
    pub atlas_pos: [u32; 2],
    pub size: [u32; 2],
    pub sub_offset: [u32; 2],
    pub sub_size: [u32; 2],
    pub tier: BlurTier,
    pub source: BlurCompositeSource,
    /// Pre-built composite quad (also read when compositing this tile into an outer blur atlas).
    pub composite_quad: Instance,
}

/// One physical blur-atlas page texture (immutable sharp capture cache) plus its shared capture
/// slot, lazy per-tile child slots, Direct (1-pass) / Reduced (3-pass) blur passes, and composite
/// buffers/bind groups.
pub struct AtlasPage {
    pub depth: u16,
    pub format: rune_gpu::TextureFormat,
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    pub active_size: [u32; 2],
    pub pool_exclusive: bool,
    /// Dedicated Direct-H output texture allocated ONLY when `!pool_exclusive && direct_count > 0`
    /// so `page.texture` stays 100% immutable without multi-page `ScratchPool` clobbering.
    pub direct_scratch: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    pub direct_scratch_gen: u64,
    /// Dedicated Reduced output texture allocated ONLY when `!pool_exclusive && reduced_count > 0`
    /// so `page.texture` stays 100% immutable without multi-page `ScratchPool` clobbering.
    pub reduced_scratch: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    pub reduced_scratch_bind: Option<rune_gpu::BindGroup>,
    pub reduced_scratch_gen: u64,
    pub capture: AtlasCaptureSlot,
    pub tile_slots: Vec<Option<TileCaptureSlot>>,
    pub capture_instances: rune_staging::OwnedBuffer,
    pub capture_instances_cap: usize,
    pub nested_quads: Option<rune_staging::OwnedBuffer>,
    pub nested_quads_cap: usize,
    pub capture_cmds: Vec<CaptureCmd>,
    pub capture_mode: PageCaptureMode,
    pub skip_blur: bool,
    pub capture_valid: bool,
    pub occupied_tiles: Vec<CapturedTileRecord>,
    pub cohort_layout: Vec<CohortSlotPlacement>,
    pub direct_extent: [u32; 2],
    pub direct_count: u32,
    pub reduced_extent: [u32; 2],
    pub reduced_count: u32,
    /// Packed uniform buffer: `[0]` Direct H, `[1]` Reduced Pre, `[2]` Reduced H, `[3]` Reduced V.
    pub pass_uniforms: rune_staging::OwnedBuffer,
    pub(super) pass_uniform_stride: u64,
    /// [0] Direct H, [1] Reduced Pre (both reading immutable `self.view`).
    pub atlas_binds: [rune_gpu::BindGroup; 2],
    /// Reduced V reading `ScratchPool::primary` with `pass_uniforms` slot 3.
    pub primary_v_bind: Option<rune_gpu::BindGroup>,
    pub primary_gen: u64,
    /// Reduced H reading `ScratchPool::work` with `pass_uniforms` slot 2 (exclusive mode).
    pub work_h_bind: Option<rune_gpu::BindGroup>,
    pub work_gen: u64,
    pub direct_quads: rune_staging::OwnedBuffer,
    pub direct_quads_cap: usize,
    pub reduced_quads: Option<rune_staging::OwnedBuffer>,
    pub reduced_quads_cap: usize,
    pub composite_quads: rune_staging::OwnedBuffer,
    pub composite_quads_cap: usize,
    pub main_composite: rune_gpu::BindGroup,
    pub parent_composites: Vec<((u64, u32), rune_gpu::BindGroup)>,
    pub direct_main_composite: Option<rune_gpu::BindGroup>,
    pub direct_parent_composites: Vec<((u64, u32), rune_gpu::BindGroup)>,
    pub direct_comp_gen: u64,
    pub direct_comp_uses_pool: bool,
    pub reduced_main_composite: Option<rune_gpu::BindGroup>,
    pub reduced_parent_composites: Vec<((u64, u32), rune_gpu::BindGroup)>,
    pub reduced_comp_gen: u64,
    pub reduced_comp_uses_pool: bool,
    pub composite_binding: u64,
    pub composite_slab_gen: u64,
    pub tiles: Vec<ActiveAtlasTile>,
    pub last_direct_quads: Vec<BlurAtlasQuad>,
    pub last_direct_extent: [u32; 2],
    pub last_reduced_quads: Vec<BlurAtlasQuad>,
    pub last_reduced_extent: [u32; 2],
    pub last_composite_quads: Vec<Instance>,
    pub last_tier_mask: u8,
    pub rendered_fade_stops: [u32; 2],
    pub rendered_image_mask: u64,
    pub encoded_lost_gen: u64,
    pub encoded_error_gen: u64,
    pub encode_sync: Arc<super::encode::TargetEncodeSync>,
}

impl AtlasPage {
    #[inline]
    pub fn texture_bytes(&self) -> u64 {
        let mut b = super::super::residency::texture_logical_bytes(&self.texture);
        if let Some((t, _)) = &self.direct_scratch {
            b = b.saturating_add(super::super::residency::texture_logical_bytes(t));
        }
        if let Some((t, _)) = &self.reduced_scratch {
            b = b.saturating_add(super::super::residency::texture_logical_bytes(t));
        }
        b
    }

    #[inline]
    pub fn blur_passes(&self) -> usize {
        if self.skip_blur || self.tiles.is_empty() {
            return 0;
        }
        usize::from(self.direct_count > 0) + if self.reduced_count > 0 { 3 } else { 0 }
    }

    #[inline]
    pub fn invalidate_render_reuse(&mut self) {
        self.capture_valid = false;
        self.capture_mode = PageCaptureMode::Full;
        self.skip_blur = false;
        self.occupied_tiles.clear();
        self.rendered_fade_stops = [0; 2];
        self.rendered_image_mask = 0;
        self.encode_sync.invalidate();
    }

    #[inline]
    pub fn clear_pool_bindings(&mut self) {
        self.primary_v_bind = None;
        self.primary_gen = 0;
        self.work_h_bind = None;
        self.work_gen = 0;
        if self.direct_comp_uses_pool {
            self.direct_main_composite = None;
            self.direct_parent_composites.clear();
            self.direct_comp_gen = 0;
            self.direct_comp_uses_pool = false;
        }
        if self.reduced_comp_uses_pool {
            self.reduced_main_composite = None;
            self.reduced_parent_composites.clear();
            self.reduced_comp_gen = 0;
            self.reduced_comp_uses_pool = false;
        }
    }

    #[inline]
    pub fn clear_stale_pool_bindings(&mut self, pool: &layer_blur::ScratchPool) {
        if pool.primary_view().is_none() || self.primary_gen != pool.primary_gen() {
            self.primary_v_bind = None;
            self.primary_gen = 0;
        }
        if self.direct_comp_uses_pool
            && (pool.primary_texture().is_none() || self.direct_comp_gen != pool.primary_gen())
        {
            self.direct_main_composite = None;
            self.direct_parent_composites.clear();
            self.direct_comp_gen = 0;
            self.direct_comp_uses_pool = false;
        }
        if pool.work_view().is_none() || self.work_gen != pool.work_gen() {
            self.work_h_bind = None;
            self.work_gen = 0;
        }
        if self.reduced_comp_uses_pool
            && (pool.work_texture().is_none() || self.reduced_comp_gen != pool.work_gen())
        {
            self.reduced_main_composite = None;
            self.reduced_parent_composites.clear();
            self.reduced_comp_gen = 0;
            self.reduced_comp_uses_pool = false;
        }
    }

    #[inline]
    pub fn composite_bind_for(
        &self,
        source: BlurCompositeSource,
        parent_key: Option<(u64, u32)>,
    ) -> Option<&rune_gpu::BindGroup> {
        match (source, parent_key) {
            (BlurCompositeSource::AtlasPage, None) => Some(&self.main_composite),
            (BlurCompositeSource::AtlasPage, Some(key)) => self
                .parent_composites
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, bg)| bg),
            (BlurCompositeSource::DirectOut, None) => self.direct_main_composite.as_ref(),
            (BlurCompositeSource::DirectOut, Some(key)) => self
                .direct_parent_composites
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, bg)| bg),
            (BlurCompositeSource::ReducedOut, None) => self.reduced_main_composite.as_ref(),
            (BlurCompositeSource::ReducedOut, Some(key)) => self
                .reduced_parent_composites
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, bg)| bg),
        }
    }
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

/// Pooled transient planning and GPU-preparation scratch buffers reused across blur-atlas frames
/// and shrunk back to `0 B` in [`BlurAtlasState::release_targets`].
#[derive(Default)]
pub(super) struct BlurAtlasScratch {
    pub(super) eligible: Vec<bool>,
    pub(super) rects: Vec<[i32; 4]>,
    pub(super) plan_flags: Vec<u8>,
    pub(super) depths: Vec<u32>,
    pub(super) depth_offsets: Vec<usize>,
    pub(super) depth_items: Vec<(usize, [i32; 4])>,
    #[cfg(feature = "media")]
    pub(super) media_before: Vec<u32>,
    pub(super) pack_inputs: Vec<PackInput>,
    pub(super) pack_sort: Vec<PackInput>,
    pub(super) pack_keep: Vec<PackInput>,
    pub(super) pack_tiles: Vec<PackedTile>,
    pub(super) depth0_page_indices: Vec<usize>,
    pub(super) flat_matched: Vec<bool>,
    pub(super) per_page_reserved: Vec<u64>,
    pub(super) per_page_live: Vec<usize>,
    pub(super) cohort_by_node: Vec<(u64, usize)>,
    pub(super) placed_by_node: Vec<(u64, u32, u32)>,
    pub(super) slot_max_end: Vec<i32>,
    pub(super) active_meta: Vec<(usize, [i32; 4], [i32; 4], Option<(u64, bool)>)>,
    pub(super) plan_pages_pool: Vec<PackedPage>,
    pub(super) recycled_plan_vec: Vec<PackedPage>,
    pub(super) split_reduced_out: Vec<PackedPage>,
    pub(super) red_inputs: Vec<PackInput>,
    pub(super) page_reused: Vec<bool>,
    pub(super) inner_sigs: Vec<Option<(u64, u64)>>,
    pub(super) tile_sigs: Vec<((u64, u64), u64, bool)>,
    pub(super) tile_dirty: Vec<bool>,
    pub(super) red_rect_by_slot: Vec<Option<[f32; 4]>>,
    pub(super) capture_inst_scratch: Vec<Instance>,
    pub(super) nested_quad_scratch: Vec<Instance>,
    pub(super) capture_cmd_scratch: Vec<CaptureCmd>,
    pub(super) direct_scratch: Vec<BlurAtlasQuad>,
    pub(super) red_pre: Vec<BlurAtlasQuad>,
    pub(super) red_h: Vec<BlurAtlasQuad>,
    pub(super) red_v: Vec<BlurAtlasQuad>,
    pub(super) comp_scratch: Vec<Instance>,
    pub(super) active_tiles: Vec<ActiveAtlasTile>,
}

impl BlurAtlasScratch {
    #[inline]
    pub(super) fn clear_and_shrink(&mut self) {
        *self = Self::default();
    }

    pub(super) fn heap_bytes(&self) -> usize {
        #[cfg(feature = "media")]
        let media_before = vec_cap_bytes(&self.media_before);
        #[cfg(not(feature = "media"))]
        let media_before = 0;
        let pages_inner: usize = self
            .plan_pages_pool
            .iter()
            .chain(&self.recycled_plan_vec)
            .chain(&self.split_reduced_out)
            .map(|p| {
                vec_cap_bytes(&p.tiles)
                    + vec_cap_bytes(&p.cohort_slots)
                    + vec_cap_bytes(&p.reduced_tiles)
            })
            .sum();
        [
            vec_cap_bytes(&self.eligible), vec_cap_bytes(&self.rects),
            vec_cap_bytes(&self.plan_flags), vec_cap_bytes(&self.depths),
            vec_cap_bytes(&self.depth_offsets), vec_cap_bytes(&self.depth_items),
            media_before,
            vec_cap_bytes(&self.pack_inputs), vec_cap_bytes(&self.pack_sort),
            vec_cap_bytes(&self.pack_keep), vec_cap_bytes(&self.pack_tiles),
            vec_cap_bytes(&self.depth0_page_indices), vec_cap_bytes(&self.flat_matched),
            vec_cap_bytes(&self.per_page_reserved), vec_cap_bytes(&self.per_page_live),
            vec_cap_bytes(&self.cohort_by_node), vec_cap_bytes(&self.placed_by_node),
            vec_cap_bytes(&self.slot_max_end),
            vec_cap_bytes(&self.active_meta), vec_cap_bytes(&self.plan_pages_pool),
            vec_cap_bytes(&self.recycled_plan_vec), vec_cap_bytes(&self.split_reduced_out),
            pages_inner,
            vec_cap_bytes(&self.red_inputs), vec_cap_bytes(&self.page_reused),
            vec_cap_bytes(&self.inner_sigs), vec_cap_bytes(&self.tile_sigs),
            vec_cap_bytes(&self.tile_dirty), vec_cap_bytes(&self.red_rect_by_slot),
            vec_cap_bytes(&self.capture_inst_scratch), vec_cap_bytes(&self.nested_quad_scratch),
            vec_cap_bytes(&self.capture_cmd_scratch), vec_cap_bytes(&self.direct_scratch),
            vec_cap_bytes(&self.red_pre), vec_cap_bytes(&self.red_h), vec_cap_bytes(&self.red_v),
            vec_cap_bytes(&self.comp_scratch), vec_cap_bytes(&self.active_tiles),
        ]
        .into_iter()
        .sum()
    }
}

/// Per-renderer batched blur-atlas state owned by `Layers`.
#[derive(Default)]
pub struct BlurAtlasState {
    pub pipelines: Option<BlurAtlasPipelines>,
    pub pages: Vec<AtlasPage>,
    pub active_pages: usize,
    pub layer_map: Vec<Option<(u16, u32)>>,
    /// Viewport-visible entering/exiting presence-blur cohort reservations for Frame-1 pre-sizing.
    pub cohort: Vec<BlurCohortSlot>,
    /// True when the previous frame had a non-atlas `ScratchPool` writer or >1 scratch page.
    pub prev_pool_clobbered: bool,
    pub next_scratch_gen: u64,
    pub(super) scratch: BlurAtlasScratch,
    #[cfg(any(test, feature = "test-hooks"))]
    pub max_atlas_dim_override: Option<u32>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub uniform_writes: usize,
    #[cfg(any(test, feature = "test-hooks"))]
    pub capture_passes_encoded: AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_bind_switches: AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_pipeline_switches: AtomicU64,
}

impl BlurAtlasState {
    /// Whether validated `BlurAtlasPipelines` exist for `layer_fmt`, `main_fmt`, and every extra format.
    #[inline]
    pub fn has_pipelines_for(
        &self,
        layer_fmt: rune_gpu::TextureFormat,
        main_fmt: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
    ) -> bool {
        self.pipelines.as_ref().is_some_and(|p| {
            p.get_blur(layer_fmt).is_some()
                && p.get_composite(main_fmt).is_some()
                && p.get_composite(layer_fmt).is_some()
                && extra.iter().all(|&(fmt, _)| p.get_composite(fmt).is_some())
        })
    }

    #[inline]
    pub fn alloc_scratch_gen(&mut self) -> u64 {
        self.next_scratch_gen = self.next_scratch_gen.wrapping_add(1).max(1);
        self.next_scratch_gen
    }

    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.pages.is_empty()
    }

    #[inline]
    pub fn has_active(&self) -> bool {
        self.active_pages > 0
    }

    #[inline]
    pub fn has_active_scratch_blur(&self) -> bool {
        self.pages[..self.active_pages]
            .iter()
            .any(|p| p.direct_count > 0 || p.reduced_count > 0)
    }

    #[inline]
    pub fn active_pages(&self) -> &[AtlasPage] {
        &self.pages[..self.active_pages]
    }

    #[inline]
    pub fn active_pages_mut(&mut self) -> &mut [AtlasPage] {
        &mut self.pages[..self.active_pages]
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn reset_encode_counters(&self) {
        self.encoded_bind_switches.store(0, Ordering::Relaxed);
        self.encoded_pipeline_switches.store(0, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn encode_switch_counts(&self) -> (u64, u64) {
        (
            self.encoded_pipeline_switches.load(Ordering::Relaxed),
            self.encoded_bind_switches.load(Ordering::Relaxed),
        )
    }

    #[inline]
    pub fn blur_passes(&self) -> usize {
        self.pages[..self.active_pages]
            .iter()
            .map(AtlasPage::blur_passes)
            .sum()
    }

    #[inline]
    pub fn lookup(&self, layer_index: usize) -> Option<(usize, usize)> {
        self.layer_map
            .get(layer_index)
            .copied()
            .flatten()
            .map(|(p, s)| (usize::from(p), s as usize))
    }

    #[inline]
    pub fn tile_slab_slot_for(&self, layer_index: usize) -> Option<u32> {
        let (page_idx, slot_idx) = self.lookup(layer_index)?;
        self.pages
            .get(page_idx)?
            .tile_slots
            .get(slot_idx)?
            .as_ref()
            .map(|ts| ts.slab_slot.index())
    }

    pub fn bytes(&self) -> u64 {
        self.pages
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.texture_bytes()))
    }

    pub fn invalidate_render_reuse(&mut self) {
        for p in &mut self.pages {
            p.invalidate_render_reuse();
        }
    }

    pub fn invalidate_image_page(&mut self, page: usize) {
        let bit = 1u64 << page.min(63);
        for p in &mut self.pages {
            if (p.rendered_image_mask & bit) != 0 {
                p.invalidate_render_reuse();
            }
        }
    }

    pub fn clear_pool_bindings(&mut self) {
        for p in &mut self.pages {
            p.clear_pool_bindings();
        }
    }

    pub fn clear_stale_pool_bindings(&mut self, pool: &layer_blur::ScratchPool) {
        for p in &mut self.pages {
            p.clear_stale_pool_bindings(pool);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_pool_bindings(&self) -> bool {
        self.pages.iter().any(|p| {
            p.primary_v_bind.is_some()
                || p.work_h_bind.is_some()
                || p.direct_comp_uses_pool
                || p.reduced_comp_uses_pool
        })
    }

    pub fn release_targets(&mut self) {
        self.pages.clear();
        self.active_pages = 0;
        self.layer_map.clear();
        self.prev_pool_clobbered = false;
        self.scratch.clear_and_shrink();
    }

    pub fn clear_all(&mut self) {
        self.release_targets();
        self.pipelines = None;
    }

    pub fn add_layer_stats(&self, stats: &mut LayerStats) {
        for p in &self.pages[..self.active_pages] {
            stats.targets += 1;
            stats.bytes += p.texture_bytes();
            if !p.tiles.is_empty() || !p.cohort_layout.is_empty() {
                let cap = usize::from(p.capture_mode != PageCaptureMode::Skip);
                stats.extra_passes += cap + p.blur_passes();
            }
        }
    }

    pub fn collect_residency(&self, tally: &mut crate::residency::LayerTally<'_>) -> u64 {
        use crate::residency::LayerSurfaceClass as C;
        let mut active = 0u64;
        for (i, p) in self.pages.iter().enumerate() {
            let b = p.texture_bytes();
            if i < self.active_pages {
                tally.add_pinned(C::ActiveMonolithic, b, b, 1);
                active += 1;
            } else {
                tally.add_evictable(C::Spare, b, 0, 1);
            }
        }
        active
    }

    pub fn collect_gpu_resources(&self, out: &mut crate::residency::GpuResourceUsage) {
        use crate::residency::GpuResourceKind as K;
        for (i, p) in self.pages.iter().enumerate() {
            let kind = if i < self.active_pages {
                K::LayerTargetsLive
            } else {
                K::LayerTargetsSpare
            };
            let tex_count = 1u32
                + u32::from(p.direct_scratch.is_some())
                + u32::from(p.reduced_scratch.is_some());
            out.kind_mut(kind).add(p.texture_bytes(), tex_count);
            out.kind_mut(K::UniformBuffers).add(p.pass_uniforms.size(), 1);
            let v_bytes = p.capture_instances.size()
                .saturating_add(p.nested_quads.as_ref().map_or(0, |b| b.size()))
                .saturating_add(p.direct_quads.size())
                .saturating_add(p.reduced_quads.as_ref().map_or(0, |b| b.size()))
                .saturating_add(p.composite_quads.size());
            let v_count = 3 + u32::from(p.nested_quads.is_some()) + u32::from(p.reduced_quads.is_some());
            out.kind_mut(K::InstanceBuffers).add(v_bytes, v_count);
        }
    }
}

#[cfg(test)]
#[path = "blur_atlas_tests.rs"]
mod tests;