//! Bounded painter scopes. The ordinary path retains its instance buffer, batches and pass;
//! only scopes requiring isolation acquire a target. Scope records are also compositor fences.
use super::*;
#[cfg(test)]
use bytemuck::Zeroable;

pub(crate) mod affine;
mod bindings;
mod encode;
pub(crate) mod mask;
pub(crate) mod motion_blur;
mod plan;
mod rest;
mod tiles;
use bindings::PageBindings;
pub(crate) use tiles::{can_tile_cache_bounds, tiled_cache_resident};
pub(super) use plan::is_scissor_clip;
#[cfg(any(target_os = "windows", test))]
pub(crate) use plan::isolated_surfaces;
use plan::{Describe, Disposition, Held, Kept, Layer, Move, Planned, Planner, Pools, hide_unclosed};

/// True for the 8-bit SDR render formats that use 4 B/px isolated layers; HDR, wide-color, and
/// 10-bit (`Rgb10a2Unorm`) formats stay on `Rgba16Float` (8 B/px).
#[inline]
pub(super) const fn is_sdr_8bit(f: wgpu::TextureFormat) -> bool {
    use wgpu::TextureFormat as F;
    matches!(f, F::Rgba8Unorm | F::Bgra8Unorm | F::Rgba8UnormSrgb | F::Bgra8UnormSrgb)
}
/// Aligned 8-bit SDR reuses `surface_format` (no extra uber PSO); mismatched SDR uses `Rgba8Unorm*`; HDR/10-bit uses `Rgba16Float`.
#[inline]
pub(super) const fn format_for(surface_format: wgpu::TextureFormat, srgb_blend: bool) -> wgpu::TextureFormat {
    use wgpu::TextureFormat as F;
    match (surface_format, srgb_blend) {
        (F::Bgra8Unorm | F::Rgba8Unorm, true) | (F::Bgra8UnormSrgb | F::Rgba8UnormSrgb, false) => surface_format,
        (F::Bgra8UnormSrgb | F::Rgba8UnormSrgb, true) => F::Rgba8Unorm,
        (F::Bgra8Unorm | F::Rgba8Unorm, false) => F::Rgba8UnormSrgb,
        _ => F::Rgba16Float,
    }
}
/// Reference pixel stride (`Rgba16Float`, 8 B/px) for [`DEFAULT_CACHE_BUDGET`] and [`SPARE_BYTES`].
const BUDGET_REF_BPP: u64 = 8;
/// Default offscreen texture budget for [`El::cache`](crate::El::cache) subtrees at 8 B/px (32 MiB);
/// SDR 4 B/px formats scale to 16 MiB via [`default_cache_budget_for_bpp`] for identical pixel capacity.
pub const DEFAULT_CACHE_BUDGET: u64 = 32 * 1024 * 1024;
/// Spare layer target pool ceiling at 8 B/px (`Layers::spare`, 16 MiB); SDR 4 B/px formats scale to
/// 8 MiB via [`spare_bytes_for_bpp`], alongside `MAX_SPARE_TARGETS`.
const SPARE_BYTES: u64 = 16 * 1024 * 1024;
/// Target count caps preserving pre-4B/px descriptor ceilings (D3D12 `MAX_VIEWS = 16,384`).
const MAX_RETAINED_TARGETS: usize = 1024;
const MAX_SPARE_TARGETS: usize = 512;
/// Maximum width or height of a cached subtree's offscreen texture in device pixels.
pub(crate) const MAX_CACHE_DIM: u32 = 4096;

/// Scales [`DEFAULT_CACHE_BUDGET`] proportionally to `bpp` (16 MiB at 4 B/px SDR, 32 MiB at 8 B/px HDR).
#[inline]
pub(super) const fn default_cache_budget_for_bpp(bpp: u64) -> u64 {
    (DEFAULT_CACHE_BUDGET / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Scales [`SPARE_BYTES`] proportionally to `bpp` (8 MiB at 4 B/px SDR, 16 MiB at 8 B/px HDR).
#[inline]
pub(super) const fn spare_bytes_for_bpp(bpp: u64) -> u64 {
    (SPARE_BYTES / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Whether `Layers::cache_budget` tracks the format-scaled default or a caller override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BudgetSync {
    /// Tracks `default_cache_budget_for_bpp(bpp)`; stores the last default written to `cache_budget`.
    Default(u64),
    /// Caller set an explicit byte budget; preserve it across SDR <-> HDR format switches.
    Explicit,
}

/// Pure transition syncing `cache_budget` with the active layer format's `bpp`.
pub(super) fn step_budget_sync(state: &mut BudgetSync, observed_budget: u64, bpp: u64) -> Option<u64> {
    match *state {
        BudgetSync::Default(applied) if observed_budget != applied => {
            *state = BudgetSync::Explicit;
            None
        }
        BudgetSync::Default(_) => {
            let next = default_cache_budget_for_bpp(bpp);
            *state = BudgetSync::Default(next);
            Some(next)
        }
        BudgetSync::Explicit => None,
    }
}

#[cfg(test)]
#[path = "layers/plan_frame_tests.rs"]
mod plan_frame_tests;
#[cfg(test)]
#[path = "layers/mask_tests.rs"]
mod mask_tests;
#[cfg(test)]
#[path = "layers/motion_blur_tests.rs"]
mod motion_blur_tests;
#[cfg(test)]
#[path = "../runtime/layer_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../runtime/layer_cache_tests.rs"]
mod cache_tests;
#[cfg(test)]
#[path = "layer_filter_tests.rs"]
mod filter_tests;
#[cfg(test)]
#[path = "../runtime/rounded_clip_tests.rs"]
mod rounded_clip_tests;
#[cfg(test)]
#[path = "continuous_corner_tests.rs"]
mod continuous_corner_tests;
#[cfg(test)]
#[path = "layer_show_tests.rs"]
mod show_tests;
#[cfg(test)]
#[path = "layer_rebind_tests.rs"]
mod rebind_tests;

pub(super) struct Layers {
    plan: Vec<Layer>,
    /// What each layer does this frame, and the moves the target pools take to get there.
    planner: Planner,
    pub targets: Vec<Option<Target>>,
    retained: Vec<Target>,
    pub(super) tiled: tiles::TiledLayers,
    /// Targets no layer drew into this frame (a menu closed, a layer's place in the plan moved),
    /// kept for the next layer of their size: opening a menu or a popover again makes no texture.
    spare: Vec<Target>,
    stack: Vec<usize>,
    pub(super) pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>, pub(super) blend_pipelines: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
    pub(in crate::render) affine: Option<affine::AffinePipelines>, pub(in crate::render) mask: Option<mask::MaskPipelines>,
    pub(in crate::render) motion_blur: Option<motion_blur::MotionBlurPipelines>,
    pub additive: Option<(wgpu::RenderPipeline, wgpu::RenderPipeline)>,
    pub blur: Option<layer_blur::Pipeline>,
    pub(super) element_shaders: Option<element_shader::Cache>,
    pub(super) pending_shaders: Vec<element_shader::ElementShaderDraw>, pub(super) pending_masks: Vec<mask::LayerMaskDraw>,
    pub(super) pending_motion_blurs: Vec<motion_blur::LayerMotionBlurDraw>,
    pub(super) viewport: (u32, u32),
    page_bindings: PageBindings,
    allocations: u64,
    /// The atlas and outline texture generation: every target's base bind group names the
    /// generation it was made against, and a parked target is bound again only when a layer takes
    /// it in a later one.
    bindings: u64,
    cache_budget: u64,
    budget_sync: BudgetSync,
    frame_stamp: u64,
    /// Set by `prepare_layers` when any isolated layer has `Disposition::Render { cache: Some(_), .. }`
    /// and cleared once `encode_layers_timed` populates it.
    cache_render_pending: std::sync::atomic::AtomicBool,
    /// Formats explicitly registered via `add_format` / `set_format` (separate from internal layers).
    pub(super) explicit_formats: Vec<wgpu::TextureFormat>,
    /// True once a non-8-bit (HDR / 10-bit) secondary format was registered via `add_format`.
    pub(super) secondary_hdr: bool,
    /// Prepared non-in-place layer hazards for spatial GPU partial-damage checks.
    pub(super) hazards: super::damaged::LayerHazards,
    /// Sorted, disjoint inclusive `(begin, end)` ranges of top-level (`parent.is_none()`) layer
    /// scopes from the last well-formed `prepare_layers` scan.
    top_scopes: Vec<(u32, u32)>,
    /// Snapshot of renderer/stream inputs `plan` was built against (`None` if empty or unclosed).
    plan_guard: Option<PlanGuard>,
    /// Test-only: the most bytes of live targets and their blur scratches a frame has held at once.
    #[cfg(test)]
    peak: u64,
    /// Test-only: how many times a target's base bind group has been made again.
    #[cfg(test)]
    pub(super) binds: u64,
    /// Test-only: how many per-target image or secondary glyph page bind groups were created.
    #[cfg(test)]
    pub(super) page_binds: u64,
    /// Test-only: how many times `prepare_layers` ran.
    #[cfg(test)]
    pub(super) prepares: u64,
    /// Test-only: how many times `prepare_layers` scanned only cached top-level layer scopes.
    #[cfg(test)]
    pub(super) scoped_scans: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PlanGuard {
    instance_len: usize, viewport: (u32, u32), format: wgpu::TextureFormat, layer_format: wgpu::TextureFormat,
    srgb_blend: bool, cache_budget: u64, extra_len: usize, uber_key: super::pipelines::cache::UberKey, breaker_mask: u8,
}

impl Layers {
    #[inline]
    pub(super) fn has_targets(&self) -> bool {
        !self.retained.is_empty() || self.targets.iter().any(Option::is_some) || self.tiled.has_targets()
    }

    #[inline]
    pub(super) fn binding_generation(&self) -> u64 {
        self.bindings
    }

    pub(super) fn note_explicit_format(&mut self, f: wgpu::TextureFormat) { if !self.explicit_formats.contains(&f) { self.explicit_formats.push(f); } }
    #[inline]
    pub(super) fn is_explicit_format(&self, f: wgpu::TextureFormat) -> bool { self.explicit_formats.contains(&f) }

    /// Advances `frame_stamp` on loop-only frames that skip `prepare_layers`, so unshown
    /// `El::cache` targets in `retained` still age out during sustained animation while live
    /// targets keep a fresh stamp and receive their full grace if hidden later.
    #[inline]
    pub(super) fn tick_retained_age(&mut self) {
        if !self.retained.is_empty() || !self.tiled.retained.is_empty() {
            self.frame_stamp += 1;
            for t in self.targets.iter_mut().flatten().chain(self.tiled.active_targets_mut()) {
                t.last_used = self.frame_stamp;
            }
        }
    }

    /// Whether every group of the frame lands where its instances say: drawn straight into its
    /// parent's pass, or into a target composited back at its own place, neither turned, blurred,
    /// nor shaded by a custom element shader, so a changed instance changes only the pixels its
    /// bounds cover (`Renderer::redraws_in_place`).
    pub(super) fn in_place(&self) -> bool {
        self.plan.iter().enumerate().all(|(i, l)| match self.planner.dispositions.get(i) {
            Some(Disposition::Inline | Disposition::Skip | Disposition::Tiled { .. }) | None => true,
            Some(Disposition::Render { .. } | Disposition::Cached { .. }) => {
                l.turn.is_none() && !l.free && l.blur == 0.0 && l.shader.is_none() && l.mask.is_none() && l.motion_blur.is_none()
            }
        })
    }

    /// Whether a newly allocated `El::cache` target (`Disposition::Render { cache: Some(_), .. }`)
    /// is still awaiting its initial `encode_layers_timed` pass this frame.
    pub(super) fn has_pending_cache_renders(&self) -> bool {
        self.cache_render_pending.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Cached top-level `(begin, end)` layer scopes when `plan` matches `instance_len` and is live.
    #[inline]
    pub(super) fn top_scopes_for(&self, instance_len: usize) -> Option<&[(u32, u32)]> {
        (!self.plan.is_empty() && self.plan_guard.is_some_and(|g| g.instance_len == instance_len))
            .then_some(self.top_scopes.as_slice())
    }

    /// Test-only: notes the peak of the bytes this frame holds live, targets and blur scratches
    /// alike, so a test can pin it against the peak dev held.
    #[cfg(test)]
    fn watch_peak(&mut self) {
        let bytes: u64 = self.targets.iter().flatten().chain(&self.retained).chain(&self.spare).chain(self.tiled.all_targets())
            .map(Renderer::target_bytes).sum();
        self.peak = self.peak.max(bytes);
    }

    /// Test-only: the most live target bytes the last frame held at once.
    #[cfg(test)]
    pub(super) fn peak_bytes(&self) -> u64 { self.peak }

    /// Test-only: the planned edges `[x0, y0, x1, y1]` of layer `index`.
    #[cfg(test)]
    pub(super) fn plan_edges(&self, index: usize) -> [f32; 4] { self.plan[index].edges }

}

impl Default for Layers {
    fn default() -> Self {
        Self {
            plan: Vec::new(), planner: Planner::default(), targets: Vec::new(), retained: Vec::new(),
            tiled: tiles::TiledLayers::default(), spare: Vec::new(), stack: Vec::new(),
            pipelines: Vec::new(), blend_pipelines: Vec::new(), affine: None, mask: None, motion_blur: None,
            additive: None, blur: None, element_shaders: None,
            pending_shaders: Vec::new(), pending_masks: Vec::new(), pending_motion_blurs: Vec::new(),
            viewport: (0, 0), page_bindings: PageBindings::default(), allocations: 0, bindings: 0,
            cache_budget: DEFAULT_CACHE_BUDGET, budget_sync: BudgetSync::Default(DEFAULT_CACHE_BUDGET),
            frame_stamp: 0, cache_render_pending: std::sync::atomic::AtomicBool::new(false),
            explicit_formats: Vec::new(), secondary_hdr: false, hazards: super::damaged::LayerHazards::default(),
            top_scopes: Vec::new(), plan_guard: None,
            #[cfg(test)]
            peak: 0,
            #[cfg(test)]
            binds: 0,
            #[cfg(test)]
            page_binds: 0,
            #[cfg(test)]
            prepares: 0,
            #[cfg(test)]
            scoped_scans: 0,
        }
    }
}

pub(super) struct Target {
    identity: u64,
    composite_parent: Option<u64>,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    projection: wgpu::Buffer,
    quad: wgpu::Buffer,
    composite: wgpu::BindGroup,
    pub base: wgpu::BindGroup,
    /// On-demand bind groups for the image pages this target's own instances draw, indexed by page;
    /// pages not drawn by this target stay `None`.
    pub images: Vec<Option<wgpu::BindGroup>>,
    /// On-demand bind groups for secondary glyph atlas pages (`page - 1`) this target's own
    /// instances draw, indexed by secondary page; unused pages stay `None`.
    pub glyphs: Vec<Option<wgpu::BindGroup>>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `images`.
    bound_images: Vec<(usize, u64)>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `glyphs`.
    bound_glyphs: Vec<(usize, u64)>,
    /// Deduplicated image page indices drawn directly into this target in the current frame.
    needed_images: Vec<usize>,
    /// Deduplicated secondary glyph page indices drawn directly into this target in the current frame.
    needed_glyphs: Vec<usize>,
    /// Deduplicated image page indices baked into this target's cached raster (`cache.is_some()`).
    cached_images: Vec<usize>,
    blur: Option<layer_blur::Scratch>,
    shader: Option<element_shader::Scratch>,
    /// The node and signature of the cached content, if this target is kept.
    cache: Option<(u64, u64)>,
    last_used: u64,
    content_size: [f32; 2],
    /// The `Layers::bindings` generation the base bind group was made against.
    binding: u64,
    /// Test-only: the outline texture's height the base bind group was made against.
    #[cfg(test)]
    outline_rows: u32,
}

impl Describe for Target {
    /// What the plan reads about it: its size, what it keeps and what it costs, with no handle.
    fn held(&self) -> Held {
        Held {
            size: [self.texture.width(), self.texture.height()],
            bytes: Renderer::target_bytes(self),
            cache: self.cache,
            last_used: self.last_used,
            content: self.content_size,
        }
    }
}

/// Resource/pass counters for diagnostics. The ordinary path creates no layer resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStats {
    pub targets: usize,
    pub bytes: u64,
    pub extra_passes: usize,
    pub allocations: u64,
}

fn union(a: &mut [f32; 4], b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] { return; }
    a[0] = a[0].min(b[0]); a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]); a[3] = a[3].max(b[3]);
}

impl Renderer {
    fn target_bytes(t: &Target) -> u64 {
        let mut bytes = u64::from(t.texture.width()) * u64::from(t.texture.height())
            * u64::from(t.texture.format().block_copy_size(None).unwrap());
        if let Some(blur) = &t.blur {
            bytes += blur.bytes();
        }
        if let Some(shader) = &t.shader {
            bytes += shader.bytes();
        }
        bytes
    }

    fn layer_plan_guard(&self, instance_len: usize, viewport: (u32, u32)) -> PlanGuard {
        let bits = |f| match self.breakers.health(f) {
            breaker::Health::Untried => 0u8, breaker::Health::Checking { .. } => 1,
            breaker::Health::Working => 2, breaker::Health::Broken => 3,
        };
        let breaker_mask = bits(breaker::Feature::Isolation)
            | (bits(breaker::Feature::PlusLighter) << 2) | (bits(breaker::Feature::LayerBlur) << 4);
        PlanGuard {
            instance_len, viewport, format: self.format, layer_format: self.layer_format(),
            srgb_blend: self.srgb_blend, cache_budget: self.layers.cache_budget,
            extra_len: self.extra.len(), uber_key: self.uber_key, breaker_mask,
        }
    }

    /// Whether the cached layer plan, targets, and pipelines remain valid when no layer scope changed.
    pub(super) fn can_keep_unchanged_layers(&self, instance_len: usize, viewport: (u32, u32)) -> bool {
        let layers = &self.layers;
        if layers.plan.is_empty() || layers.targets.len() != layers.plan.len()
            || layers.planner.dispositions.len() != layers.plan.len() || !layers.tiled.active.is_empty()
            || !layers.pending_shaders.is_empty() || !layers.pending_masks.is_empty()
            || !layers.pending_motion_blurs.is_empty() || self.breakers.checking()
            || layers.element_shaders.as_ref().is_some_and(element_shader::Cache::checking)
            || layers.has_pending_cache_renders()
            || layers.plan_guard != Some(self.layer_plan_guard(instance_len, viewport))
        { return false; }
        let mut any_target = false;
        for (i, l) in layers.plan.iter().enumerate() {
            if l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() { return false; }
            let disp = layers.planner.dispositions[i];
            match disp {
                Disposition::Skip | Disposition::Inline => continue,
                Disposition::Render { cache: Some(_), .. } | Disposition::Cached { cache: None, .. } | Disposition::Tiled { .. } => return false,
                Disposition::Cached { cache: Some(key), .. } => {
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| t.cache == Some(key)) { return false; }
                }
                Disposition::Render { cache: None, .. } => {
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| t.cache.is_none() && (l.blur == 0.0 || t.blur.is_some()) && t.shader.is_none()) { return false; }
                }
            }
            if (l.blend == Blend::PlusLighter && layers.additive.is_none())
                || (l.blur > 0.0 && layers.blur.is_none())
                || (matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) && layers.affine.is_none())
                || (!l.blend_mode.is_normal() && layers.blend_pipelines.is_empty())
            { return false; }
        }
        let has_fmt = |f| layers.pipelines.iter().any(|(pf, _)| *pf == f);
        !any_target || (has_fmt(self.layer_format()) && has_fmt(self.format) && self.extra.iter().all(|(f, _)| has_fmt(*f)))
    }

    fn scan_layer_instance(&mut self, index: usize, i: &Instance, viewport: (u32, u32), record_top_scopes: bool) {
        if i.kind() == Some(Kind::Layer) {
            let parent = self.layers.stack.last().copied();
            let parent_cached_hit = parent.is_some_and(|p| self.layers.plan[p].cached_hit);
            let opacity = i.fill[3].clamp(0.0, 1.0);
            let planned = match parent.map(|p| self.layers.plan[p].planned) {
                _ if opacity == 0.0 => Planned::Hidden,
                Some(Planned::Hidden) => Planned::Hidden,
                Some(Planned::Covered) => Planned::Covered,
                _ if parent_cached_hit => Planned::Covered,
                _ => Planned::Inline,
            };
            // Bound storage by the ancestor's required input, including filter support.
            // Keep the actual clip separate so rounded corners never move.
            let limit = parent.map_or(NO_CLIP, |p| {
                let p = &self.layers.plan[p];
                let grow = (3.0 * p.blur).ceil() + p.motion_blur_reach[0].max(p.motion_blur_reach[1]).ceil();
                [p.clip[0].max(p.limit[0]) - grow, p.clip[1].max(p.limit[1]) - grow,
                    p.clip[2].min(p.limit[2]) + grow, p.clip[3].min(p.limit[3]) + grow]
            });
            let blur = layer_blur::sigma(i.params[2]);
            let cache = (i.params[3] == 1.0).then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
            let cached_hit = cache.is_some_and(|key| self.layers.retained.iter().any(|t| t.cache == Some(key)));
            let shader = (i.params[3] == LAYER_SHADER_PARAM).then(|| self.layers.pending_shaders.binary_search_by_key(&(index as u32), |s| s.layer_instance).ok()).flatten();
            let mask = (i.params[3] == LAYER_MASK_PARAM).then(|| self.layers.pending_masks.binary_search_by_key(&(index as u32), |m| m.layer_instance).ok()).flatten();
            let motion_blur = (i.params[3] == LAYER_MOTION_BLUR_PARAM).then(|| self.layers.pending_motion_blurs.binary_search_by_key(&(index as u32), |m| m.layer_instance).ok()).flatten();
            let motion_blur_reach = motion_blur.and_then(|idx| self.layers.pending_motion_blurs.get(idx)).map_or([0.0; 2], |d| d.reach_px);
            let turn = i.layer_transform();
            let planned = if turn.is_some_and(LayerTransform::is_singular) { Planned::Hidden } else { planned };
            let parent_free = parent.is_some_and(|p| self.layers.plan[p].free);
            let free = turn.is_some() || parent_free;
            let frame = if free {
                let outer = match parent {
                    Some(p) if parent_free => self.layers.plan[p].frame,
                    _ => {
                        let support = parent.map_or(0.0, |p| self.layers.plan[p].support);
                        [-support, -support, viewport.0 as f32 + support, viewport.1 as f32 + support]
                    }
                };
                let shown = [outer[0].max(i.clip[0]), outer[1].max(i.clip[1]), outer[2].min(i.clip[2]), outer[3].min(i.clip[3])];
                match turn {
                    Some(lt) if shown[2] > shown[0] && shown[3] > shown[1] => lt.inverse_bounds(shown).unwrap_or([0.0; 4]),
                    _ => shown,
                }
            } else { [0.0; 4] };
            let limit = if parent_free { NO_CLIP } else { limit };
            self.layers.stack.push(self.layers.plan.len());
            self.layers.plan.push(Layer {
                begin: index as u32, end: 0, parent,
                edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]],
                vis: [0.0; 4],
                clip: i.clip,
                limit,
                fade: i.fade,
                opacity,
                blend: i.layer_blend(), blend_mode: i.layer_blend_mode(),
                blur, shader, mask, motion_blur, motion_blur_reach,
                support: parent.map_or(0.0, |p| self.layers.plan[p].support) + (3.0 * blur).ceil() + motion_blur_reach[0].max(motion_blur_reach[1]).ceil(),
                cache,
                cached_hit,
                planned,
                turn,
                free,
                frame,
                // A cached scope's `radii` name its node instead.
                hole: if cache.is_some() { [0.0; 4] } else { i.radii },
            });
        } else if i.kind() == Some(Kind::LayerEnd) {
            let Some(at) = self.layers.stack.pop() else { return }; // A stray end closes nothing.
            let l = &mut self.layers.plan[at];
            l.end = index as u32;
            if record_top_scopes && l.parent.is_none() {
                self.layers.top_scopes.push((l.begin, l.end));
            }
            let grow = (3.0 * l.blur).ceil();
            let rx = l.motion_blur_reach[0].ceil();
            let ry = l.motion_blur_reach[1].ceil();
            // Retain off-viewport sources that can contribute through this or an ancestor's
            // filter. Clipping to the destination viewport before filtering loses those taps.
            let e = l.edges;
            let vis = if l.free {
                [(e[0] - grow).max(l.frame[0] - grow - rx).floor(), (e[1] - grow).max(l.frame[1] - grow - ry).floor(),
                    (e[2] + grow).min(l.frame[2] + grow + rx).ceil(), (e[3] + grow).min(l.frame[3] + grow + ry).ceil()]
            } else {
                [(e[0] - grow).max(l.clip[0].max(l.limit[0]) - grow - rx).max(-l.support).floor(),
                    (e[1] - grow).max(l.clip[1].max(l.limit[1]) - grow - ry).max(-l.support).floor(),
                    (e[2] + grow).min(l.clip[2].min(l.limit[2]) + grow + rx).min(viewport.0 as f32 + l.support).ceil(),
                    (e[3] + grow).min(l.clip[3].min(l.limit[3]) + grow + ry).min(viewport.1 as f32 + l.support).ceil()]
            };
            l.vis = vis;
            if l.cache.is_some() {
                if vis[2] <= vis[0] || vis[3] <= vis[1] {
                    l.planned = Planned::Hidden;
                }
                l.edges = [e[0].floor(), e[1].floor(), e[2].ceil(), e[3].ceil()];
            } else {
                l.edges = vis;
            }
            let mut edges = match l.turn {
                Some(lt) if l.edges[2] > l.edges[0] && l.edges[3] > l.edges[1] => lt.forward_bounds(l.edges),
                _ => l.edges,
            };
            if edges[2] > edges[0] && edges[3] > edges[1] && (rx > 0.0 || ry > 0.0) {
                edges = [edges[0] - rx, edges[1] - ry, edges[2] + rx, edges[3] + ry];
            }
            if let Some(parent) = l.parent.filter(|&p| self.layers.plan[p].cache.is_none()) {
                union(&mut self.layers.plan[parent].edges, edges);
            }
        } else if let Some(&at) = self.layers.stack.last() {
            if self.layers.plan[at].cache.is_some() { return; }
            let (x0, y0, x1, y1) = i.layer_bounds_non_scope();
            union(&mut self.layers.plan[at].edges, [x0, y0, x1, y1]);
        }
    }

    #[cfg(test)]
    pub(super) fn prepare_layers(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, instances: &[Instance], viewport: (u32, u32)) {
        self.prepare_layers_inner(device, queue, instances, viewport, false);
    }

    pub(super) fn prepare_layers_inner(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, instances: &[Instance], viewport: (u32, u32), scoped_scan: bool) {
        let staging = self.uploads.staging(device, queue);
        self.layers.viewport = viewport;
        #[cfg(test)]
        {
            self.layers.peak = 0;
            self.layers.prepares += 1;
        }
        let use_scoped = scoped_scan && self.layers.top_scopes_for(instances.len()).is_some();
        let before = self.layers.plan.len();
        for slot in &mut self.layers.targets {
            if slot.as_ref().is_some_and(|t| t.cache.is_some()) {
                self.layers.retained.push(slot.take().unwrap());
            }
        }
        self.layers.tiled.park_active_to_retained();
        self.layers.plan.clear();
        self.layers.stack.clear();
        if !self.layers.pending_shaders.is_sorted_by_key(|s| s.layer_instance) { self.layers.pending_shaders.sort_by_key(|s| s.layer_instance); }
        if !self.layers.pending_masks.is_sorted_by_key(|m| m.layer_instance) { self.layers.pending_masks.sort_by_key(|m| m.layer_instance); }
        if !self.layers.pending_motion_blurs.is_sorted_by_key(|m| m.layer_instance) { self.layers.pending_motion_blurs.sort_by_key(|m| m.layer_instance); }
        if use_scoped {
            #[cfg(test)]
            { self.layers.scoped_scans += 1; }
            for s in 0..self.layers.top_scopes.len() {
                let (begin, end) = self.layers.top_scopes[s];
                for index in begin as usize..=(end as usize).min(instances.len().saturating_sub(1)) {
                    self.scan_layer_instance(index, &instances[index], viewport, false);
                }
            }
        } else {
            self.layers.top_scopes.clear();
            for (index, i) in instances.iter().enumerate() { self.scan_layer_instance(index, i, viewport, true); }
        }
        let had_unclosed = !self.layers.stack.is_empty();
        debug_assert!(!use_scoped || !had_unclosed, "scoped layer scan encountered unclosed layer");
        hide_unclosed(&mut self.layers.plan, &mut self.layers.stack, instances.len());
        let isolate = self.check_layer_features(device);
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        if let Some(next) = step_budget_sync(&mut self.layers.budget_sync, self.layers.cache_budget, bpp) {
            self.layers.cache_budget = next;
        }
        let spare_cap = spare_bytes_for_bpp(bpp);
        while self.layers.targets.len() > self.layers.plan.len() {
            if let Some(t) = self.layers.targets.pop().flatten() {
                self.layers.park(t, spare_cap);
            }
        }
        self.layers.targets.resize_with(self.layers.plan.len(), || None);
        if !self.layers.plan.is_empty() || !self.layers.retained.is_empty() || !self.layers.tiled.retained.is_empty() {
            self.layers.frame_stamp += 1;
        }
        let max_dim = self.max_texture_dim.min(MAX_CACHE_DIM);
        if self.layers.plan.is_empty() {
            // No layers to plan: what closed at the last frame's end is all this frame keeps or
            // drops, exactly as dev trimmed the pool. Nothing here reads a target's size.
            self.layers.trim_retained(0);
        } else {
            let tiled_plan = self.plan_tiled_layers(isolate, max_dim, bpp);
            let mono_budget = self.layers.cache_budget.saturating_sub(tiled_plan.reserved_bytes);
            for cand in &tiled_plan.accepted {
                self.layers.plan[cand.layer_index].planned = Planned::Hidden;
            }
            // One disposition per layer, and every change to the target pools it needs, decided on
            // the pools as they are: `commit` then carries the moves out and `paint_layers` draws them.
            let layers = &mut self.layers;
            let pools = Pools { slots: &layers.targets, retained: &layers.retained, spare: &layers.spare, bpp };
            layers.planner.decide(&layers.plan, &pools, mono_budget, isolate, max_dim, self.max_texture_dim);
            self.commit(device);
            self.paint_layers(device, &staging);
            self.upload_layer_masks(device, &staging);
            self.upload_layer_motion_blurs(device, &staging);
            self.commit_tiled_layers(device, &staging, tiled_plan, spare_cap);
            self.layers.drop_tiled_for_monolithic(spare_cap);
            self.layers.trim_combined_retained();
        }
        for t in &mut self.layers.retained {
            t.clear_page_bindings();
        }
        for rt in &mut self.layers.tiled.retained {
            rt.target.clear_page_bindings();
        }
        // A frame whose layers fell gives back what a burst grew the plan's scratch to; a frame
        // that keeps its layers, or stays empty, leaves it alone.
        if self.layers.plan.len() < before {
            let layers = &mut self.layers;
            layers.planner.settle(layers.plan.len(), layers.retained.len(), layers.spare.len());
            layers.page_bindings.settle(layers.plan.len());
            layers.tiled.shrink_scratch(layers.plan.len());
            let keep = layers.top_scopes.len().max(32);
            if layers.top_scopes.capacity() > keep * 4 { layers.top_scopes.shrink_to(keep); }
        }
        // Rebind child composites to their nearest materialized parent (opaque scopes flatten).
        for index in 0..self.layers.plan.len() {
            if self.layers.targets[index].is_none() { continue; }
            let parent = self.layer_target(self.layers.plan[index].parent);
            let t = self.layers.targets[index].as_ref().unwrap();
            let parent_identity = parent.map(|p| self.layers.targets[p].as_ref().unwrap().identity);
            if t.composite_parent == parent_identity { continue; }
            let composite = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &t.texture, &self.image_sampler,
                parent.map(|p| &self.layers.targets[p].as_ref().unwrap().projection));
            let t = self.layers.targets[index].as_mut().unwrap();
            t.composite = composite;
            t.composite_parent = parent_identity;
        }
        if !self.layers.tiled.active.is_empty() {
            self.rebind_tiled_composites(device);
        }
        let layer_fmt = self.layer_format();
        if self.layers.targets.iter().any(Option::is_some) || !self.layers.tiled.active.is_empty() {
            self.add_layer_target_format(device, layer_fmt);
            self.add_layer_format(device, self.format);
            for index in 0..self.extra.len() { self.add_layer_format(device, self.extra[index].0); }
        }
        if self.layers.plan.iter().any(|l| l.blend == Blend::PlusLighter) && let Some(s) = &mut self.surfaces {
            s.add_plus_lighter(device, layer_fmt);
        }
        debug_assert!(self.layers.planner.dispositions.iter().zip(&self.layers.targets)
            .all(|(d, t)| t.is_some() == matches!(d, Disposition::Render { .. } | Disposition::Cached { .. })),
            "only Render and Cached layers hold a target");
        let pending_cache = self.layers.tiled.has_pending_renders() || self.layers.plan.iter().enumerate().any(|(i, _)| {
            matches!(self.layers.planner.dispositions.get(i), Some(Disposition::Render { cache: Some(_), .. }))
                && self.layers.targets.get(i).is_some_and(Option::is_some)
        });
        self.layers.cache_render_pending.store(pending_cache, std::sync::atomic::Ordering::Relaxed);
        self.layers.record_pages(instances);
        self.layers.record_hazards(instances);
        self.refresh_layer_bindings(device);
        if before > 0 || !self.layers.plan.is_empty() { self.position_layer_surfaces(queue); }
        self.layers.plan_guard = if had_unclosed || self.layers.plan.is_empty() {
            None
        } else {
            Some(self.layer_plan_guard(instances.len(), viewport))
        };
    }

    /// Carries out the moves the plan decided, in its order: the one place a target changes pool.
    fn commit(&mut self, device: &wgpu::Device) {
        for i in 0..self.layers.planner.moves.len() {
            match self.layers.planner.moves[i] {
                Move::Park(slot) => {
                    // The plan's `Drop`s trim the spares; nothing trims here.
                    if let Some(mut t) = self.layers.targets[slot].take() {
                        t.cache = None;
                        t.clear_page_bindings();
                        self.layers.spare.push(t);
                    }
                }
                Move::DropSlot(slot) => { self.layers.targets[slot] = None; }
                Move::Swap(a, b) => self.layers.targets.swap(a, b),
                Move::Set { slot, from } => {
                    let mut t = match from {
                        Kept::Retained(at) => self.layers.retained.swap_remove(at),
                        Kept::Spare(at) => self.layers.spare.swap_remove(at),
                    };
                    // A target parked before the atlas or outline texture changed binds it now,
                    // once; a spare no layer takes again never makes a bind group at all.
                    self.rebind_if_stale(device, &mut t);
                    self.layers.targets[slot] = Some(t);
                }
                Move::Create { slot, size } => self.layers.targets[slot] = Some(self.make_target(device, size)),
                Move::Unblur(slot) => {
                    if let Some(t) = self.layers.targets[slot].as_mut() { t.blur = None; }
                }
                Move::Unshader(slot) => {
                    if let Some(t) = self.layers.targets[slot].as_mut() { t.shader = None; }
                }
                Move::Drop(Kept::Retained(at)) => { self.layers.retained.swap_remove(at); }
                Move::Drop(Kept::Spare(at)) => { self.layers.spare.swap_remove(at); }
            }
            #[cfg(test)]
            self.layers.watch_peak();
        }
    }

    /// A target of `size`, with the buffers and bind groups a layer draws into it through.
    fn make_target(&mut self, device: &wgpu::Device, size: [u32; 2]) -> Target {
        let (width, height) = (size[0], size[1]);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("isolated group"), size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: self.layer_format(), usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let projection = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer projection"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let base = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.atlas, &self.image_sampler, Some(&projection));
        let composite = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, None);
        self.layers.allocations += 1;
        Target { texture, view, projection,
            identity: self.layers.allocations, composite_parent: None,
            quad: Self::instance_buffer(device, 1), base, composite, images: Vec::new(), glyphs: Vec::new(),
            bound_images: Vec::new(), bound_glyphs: Vec::new(), needed_images: Vec::new(), needed_glyphs: Vec::new(), cached_images: Vec::new(),
            blur: None, shader: None,
            cache: None, last_used: 0, content_size: [0.0; 2], binding: self.layers.bindings,
            #[cfg(test)]
            outline_rows: self.uber.outlines().map_or(0, wgpu::Texture::height) }
    }

    /// Draws what each layer's disposition says: its target's descriptor, its blur, and the quad
    /// that composites it.
    fn paint_layers(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging) {
        let stamp = self.layers.frame_stamp;
        for index in 0..self.layers.plan.len() {
            let l = self.layers.plan[index];
            match self.layers.planner.dispositions[index] {
                Disposition::Skip | Disposition::Inline | Disposition::Tiled { .. } => {}
                Disposition::Cached { rect, cache } => {
                    let t = self.layers.targets[index].as_mut().expect("a claimed cache has its target");
                    t.cache = cache;
                    if cache.is_some() { t.last_used = stamp; }
                    let mut quad = Instance::begin_layer(rect, l.clip, LayerSpec {
                        opacity: l.opacity, blend: l.blend, ..Default::default() });
                    quad.fade = l.fade;
                    if (t.content_size[0] - rect[2]).abs() > 0.5 || (t.content_size[1] - rect[3]).abs() > 0.5 {
                        quad.uv = [0.0, 0.0, t.content_size[0], t.content_size[1]];
                    }
                    if let Some(lt) = l.turn { quad = quad.with_layer_transform(lt); }
                    staging.write_buffer(&t.quad, 0, bytemuck::bytes_of(&quad));
                }
                Disposition::Render { rect, cache } => {
                    let t = self.layers.targets[index].as_mut().expect("a rendering layer has its target");
                    t.cache = cache;
                    t.last_used = stamp;
                    t.content_size = [rect[2], rect[3]];
                    // A scratch the layer no longer wants was dropped by `Move::Unshader` /
                    // `Move::Unblur`, before any later layer's texture existed.
                    if let Some(shader_idx) = l.shader {
                        let cache = self.layers.element_shaders.as_ref().expect("prepared element shader cache");
                        if t.shader.is_none() {
                            t.shader = Some(cache.scratch(device, t.texture.size()));
                            self.layers.allocations += 1;
                        }
                        let draw = &self.layers.pending_shaders[shader_idx];
                        t.shader.as_mut().unwrap().prepare(staging, draw, draw.spec.content_hash(), rect, self.srgb_blend);
                    }
                    if l.blur > 0.0 {
                        let pipeline = self.layers.blur.as_ref().expect("prepared layer blur");
                        if t.blur.is_none() {
                            t.blur = Some(pipeline.scratch(device, &t.texture, [rect[2], rect[3]], l.blur));
                            self.layers.allocations += 1;
                        }
                        self.layers.allocations += u64::from(t.blur.as_mut().unwrap().prepare(
                            device, pipeline, staging, [rect[2], rect[3]], l.blur, l.blend == Blend::PlusLighter,
                        ));
                    }
                    staging.write_buffer(&t.projection, 0, bytemuck::cast_slice(&rect));
                    let mut quad = Instance::begin_layer(rect, l.clip, LayerSpec {
                        opacity: l.opacity, blend: l.blend, ..Default::default() });
                    if let Some(lt) = l.turn { quad = quad.with_layer_transform(lt); }
                    quad.fade = l.fade;
                    quad.radii = l.hole;
                    staging.write_buffer(&t.quad, 0, bytemuck::bytes_of(&quad));
                }
            }
            #[cfg(test)]
            self.layers.watch_peak();
        }
    }

    /// Pre-checks the lazy layer pipelines (`Isolation`, `PlusLighter`, `LayerBlur`) that
    /// `instances` require without acquiring a canvas texture or encoding a GPU frame.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn precheck_layer_features(&mut self, device: &wgpu::Device, instances: &[Instance]) {
        let (isolation, plus_lighter, blur) = needed_layer_features(instances);
        if !isolation && !plus_lighter && !blur && !self.breakers.checking() { return; }
        self.check_features(device, |feature| match feature {
            breaker::Feature::Isolation => isolation,
            breaker::Feature::PlusLighter => plus_lighter,
            breaker::Feature::LayerBlur => blur,
        });
    }

    /// Builds and checks the pipelines this frame's layers need (`breaker`), and plans the frame
    /// without the ones the device refused or hasn't taken yet: a dissolve as source-over, a blur
    /// unblurred. Whether layers can isolate; when they can't, each group draws in its parent.
    fn check_layer_features(&mut self, device: &wgpu::Device) -> bool {
        // Validate/compile any custom element shaders first; invalid or pending shaders clear
        // `l.shader` so the layer falls back to drawing unshaded cleanly.
        let has_shaders = self.layers.plan.iter().any(|l| l.planned != Planned::Hidden && l.shader.is_some());
        if has_shaders {
            #[cfg(target_arch = "wasm32")]
            let wake = self.uber_check_wake.clone();
            let layer_fmt = self.layer_format();
            let cache = self.layers.element_shaders.get_or_insert_with(|| element_shader::Cache::new(device, layer_fmt));
            for l in &mut self.layers.plan {
                if l.planned == Planned::Hidden { continue; }
                let Some(idx) = l.shader else { continue };
                let spec = &self.layers.pending_shaders[idx].spec;
                if cache.prepare_pipeline(device, spec, #[cfg(target_arch = "wasm32")] &wake).is_none() {
                    l.shader = None;
                }
            }
        } else if let Some(cache) = &mut self.layers.element_shaders {
            cache.poll_checks();
        }
        // A layer a cache covers counts: the cache can still miss and draw it this frame.
        let shown = || self.layers.plan.iter().enumerate().filter(|(_, l)| l.planned != Planned::Hidden);
        let isolation = shown().any(|(index, _)| self.isolates(index));
        let plus_lighter = shown().any(|(_, l)| l.blend == Blend::PlusLighter);
        let blur = shown().any(|(_, l)| l.blur > 0.0);
        if !isolation && !plus_lighter && !blur && !self.breakers.checking() { return false; }
        self.check_features(device, |feature| match feature {
            breaker::Feature::Isolation => isolation,
            breaker::Feature::PlusLighter => plus_lighter,
            breaker::Feature::LayerBlur => blur,
        });
        let working = |feature| self.breakers.health(feature).working();
        let (isolate, add, blur) = (working(breaker::Feature::Isolation), working(breaker::Feature::PlusLighter), working(breaker::Feature::LayerBlur));
        for l in &mut self.layers.plan {
            if !add { l.blend = Blend::SourceOver; }
            if !blur { l.blur = 0.0; }
            if !isolate { l.shader = None; l.mask = None; l.motion_blur = None; l.motion_blur_reach = [0.0; 2]; l.blend_mode = BlendMode::Normal; }
        }
        if isolate { self.ensure_blend_mode_pipelines(device); self.ensure_affine_layer_pipelines(device, add && plus_lighter); self.ensure_mask_layer_pipelines(device, add && plus_lighter); self.ensure_motion_blur_layer_pipelines(device, add && plus_lighter); }
        isolate
    }

    /// Whether layer `index` needs a target of its own to draw as asked, while planning.
    fn isolates(&self, index: usize) -> bool {
        let l = &self.layers.plan[index];
        let additive_parent = l.parent.is_some_and(|p| self.layers.plan[p].blend == Blend::PlusLighter);
        !l.blend_mode.is_normal() || spec_isolates(l.cache.is_some(), l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some(), l.opacity, l.blend, additive_parent, l.blur, l.fade, l.clip, l.turn.is_some(), l.hole)
    }

    pub(super) fn add_layer_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.layers.pipelines.iter().any(|(f, _)| *f == format) { return; }
        // With the standard `"vs"` vertex entry, the layer composite pipeline for `format` is
        // identical to the renderer's own main or `extra` uber pipeline; clone instead of
        // compiling a duplicate.
        let pipeline = if self.vertex_entry == "vs" {
            if format == self.format {
                Some(self.pipeline.clone())
            } else {
                self.extra.iter().find(|(f, _)| *f == format).map(|(_, p)| p.clone())
            }
        } else {
            None
        };
        let pipeline = pipeline.unwrap_or_else(|| {
            self.cached_uber_pipeline(device, format, "vs", Blend::SourceOver)
        });
        self.layers.pipelines.push((format, pipeline));
        if let Some(a) = &mut self.layers.affine { a.ensure_for_format(device, format); }
        if let Some(m) = &mut self.layers.mask { m.ensure_for_format(device, format); }
        if let Some(mb) = &mut self.layers.motion_blur { mb.ensure_for_format(device, format); }
        self.ensure_blend_modes_for_format(device, format);
    }

    fn layer_target(&self, mut layer: Option<usize>) -> Option<usize> {
        while let Some(index) = layer {
            if self.layers.targets[index].is_some() { return Some(index); }
            layer = self.layers.plan[index].parent;
        }
        None
    }

    pub(super) fn layer_blend(&self, target: Option<usize>) -> Blend {
        target.map_or(Blend::SourceOver, |p| self.layers.plan[p].blend)
    }

    pub(super) fn position_layer_surfaces(&self, queue: &wgpu::Queue) {
        let Some(s) = &self.surfaces else { return };
        for index in 0..s.len() {
            let before = s.before_instance(index);
            let layer = self.layers.plan.iter().rposition(|l| before > l.begin && before <= l.end);
            let bounds = self.layer_target(layer).map_or(
                [0.0, 0.0, self.layers.viewport.0 as f32, self.layers.viewport.1 as f32],
                |p| self.layers.planner.dispositions.get(p).map_or([0.0; 4], |d| d.rect()));
            // prepare_surfaces may precede prepare on the first frame.
            if bounds[2] > 0.0 && bounds[3] > 0.0 { s.target(queue, index, bounds); }
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn spec_isolates(
    has_cache: bool,
    has_shader: bool,
    opacity: f32,
    blend: Blend,
    additive_parent: bool,
    blur: f32,
    fade: [u32; 4],
    clip: [f32; 4],
    has_turn: bool,
    hole: [f32; 4],
) -> bool {
    has_cache
        || has_shader
        || opacity != 1.0
        || blend != Blend::SourceOver
        || additive_parent
        || blur != 0.0
        || fade[3] != 0
        || clip != NO_CLIP
        || has_turn
        || hole[3] != 0.0
}

/// Scans `instances` for visible layer scopes that require `Feature::Isolation`,
/// `Feature::PlusLighter`, or `Feature::LayerBlur`, matching `prepare_layers` / `isolates`.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn needed_layer_features(instances: &[Instance]) -> (bool, bool, bool) {
    let (mut isolation, mut plus_lighter, mut blur) = (false, false, false);
    let mut stack: Vec<(bool, bool)> = Vec::new();
    for i in instances {
        match i.kind() {
            Some(Kind::Layer) => {
                let (parent_hidden, parent_additive) = stack.last().copied().unwrap_or((false, false));
                let opacity = i.fill[3].clamp(0.0, 1.0);
                let hidden = parent_hidden || opacity == 0.0;
                let blend = i.layer_blend();
                let blend_mode = i.layer_blend_mode();
                let additive = blend == Blend::PlusLighter;
                stack.push((hidden, additive));
                if !hidden {
                    let sigma = layer_blur::sigma(i.params[2]);
                    let cache = i.params[3] == 1.0;
                    let shader = i.params[3] == LAYER_SHADER_PARAM || i.params[3] == LAYER_MASK_PARAM || i.params[3] == LAYER_MOTION_BLUR_PARAM;
                    let turn = i.layer_transform().is_some();
                    let hole = if cache { [0.0; 4] } else { i.radii };
                    plus_lighter |= additive;
                    blur |= sigma > 0.0;
                    isolation |= !blend_mode.is_normal() || spec_isolates(
                        cache,
                        shader,
                        opacity,
                        blend,
                        parent_additive,
                        sigma,
                        i.fade,
                        i.clip,
                        turn,
                        hole,
                    );
                }
            }
            Some(Kind::LayerEnd) => { stack.pop(); }
            _ => {}
        }
    }
    (isolation, plus_lighter, blur)
}
