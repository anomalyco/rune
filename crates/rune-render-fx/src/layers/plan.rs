//! The layer plan: the record the planning walk leaves for each layer, and the one decision that
//! turns it into what the layer does this frame. Deciding on plain data means everything after it
//! only carries the plan out: no layer's verdict and no target's place in a pool changes under a
//! later pass, which is what a rewrite mid-prepare used to do.
mod decide;
mod view;
use view::ViewOrigin;
pub use view::{Describe, Pools, Source, View};

use super::*;

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "plan_isolated_tests.rs"]
mod plan_isolated_tests;

/// A layer's scope, as the planning walk recorded it.
#[derive(Clone, Copy, Debug)]
pub struct Layer {
    pub begin: u32,
    pub end: u32,
    pub parent: Option<usize>,
    /// The edges of what it draws, `[x0, y0, x1, y1]`, while planning.
    pub edges: [f32; 4],
    /// The part of `edges` that can show, which a cache that doesn't fit falls back to.
    pub vis: [f32; 4],
    pub clip: [f32; 4],
    pub limit: [f32; 4], // ancestor output needed by their filters; never a replacement rounded clip
    pub fade: [u32; 4],
    pub opacity: f32,
    pub blend: Blend,
    pub blend_mode: BlendMode,
    /// Explicit offscreen isolation (`Instance::isolated`, CSS `isolation: isolate`).
    pub isolated: bool,
    /// Composite sampling filter (`El::layer_filter`, default `LayerFilter::Linear`).
    pub filter: LayerFilter,
    /// Opt-in mip-chain generation (`El::layer_mips`, default `false`).
    pub mips: bool,
    pub blur: f32,
    /// True when `plan_blur_atlas` packed this layer into the frame's shared blur atlas.
    pub blur_atlas: bool,
    pub shader: Option<usize>,
    pub mask: Option<usize>,
    pub motion_blur: Option<usize>,
    pub motion_blur_reach: [f32; 2],
    pub scroll_fade_blur: Option<usize>,
    pub drop_shadow: Option<usize>,
    pub drop_shadow_reach: [f32; 4],
    /// Optional per-layer explicit `ScrollFade::stops` curve (`LAYER_FADE_STOPS_PARAM`).
    pub fade_stops: Option<[f32; 2]>,
    pub support: f32,
    /// The node and signature `El::cache` asked to keep it under.
    pub cache: Option<(u64, u64)>,
    /// Whether `cache` matched a retained texture at the start of `prepare_layers`.
    pub cached_hit: bool,
    pub planned: Planned,
    /// `Instance::turned` or `Instance::affine`: composite transform in device pixels.
    pub turn: Option<LayerTransform>,
    /// Turned, or inside a turned layer: the window, clips and filter limits above don't line
    /// up with this layer's pixels, so `frame` bounds it instead.
    pub free: bool,
    /// True only for hoisted presence-scale affine layers that opt into hardware bilinear sampling.
    pub hw_bilinear: bool,
    /// For a free layer, the edges of its contents that can reach the window.
    pub frame: [f32; 4],
    /// The round hole its composite cuts (`El::cutout_circle`): centre, then the radii it's clear
    /// within and whole from, in window device pixels; zeros for none.
    pub hole: [f32; 4],
    /// Inline leaf cutout role when this cutout scope (and up to 3 nested cutout children) wraps
    /// a single `Kind::Rect` or `Kind::Image` and renders without an offscreen layer pass.
    pub inline_cutout: super::cutout::InlineCutout,
}

impl Layer {
    /// True when this layer composites through `FilteredAffinePipelines` instead of the default
    /// uber or unfiltered affine pipeline.
    #[inline]
    pub fn uses_filtered_composite(&self) -> bool {
        self.drop_shadow.is_none()
            && self.motion_blur.is_none()
            && self.mask.is_none()
            && (!self.filter.is_linear() || self.mips)
    }
}

/// What the planning walk knew when it reached a layer, before the frame settles it into a
/// [`Disposition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planned {
    /// Nothing to draw: transparent, empty, or inside a transparent layer.
    Hidden,
    /// Inside a cache that composites from its texture, so not drawn on its own.
    Covered,
    /// Drawn straight into its parent's pass, unless a cache covers it.
    Inline,
}

/// What a layer does this frame, and the one place it draws into: decided once, by
/// [`Planner::decide`], so nothing that follows can change its mind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Disposition {
    /// Nothing to draw: transparent, empty, or inside a cache that composites from its texture.
    Skip,
    /// Drawn straight into its parent's pass.
    Inline,
    /// Single-leaf circular cutout drawn inline via `Layers::inline_cutouts[slot]` with zero
    /// offscreen render pass or target allocation.
    InlineCutout(u32),
    /// Drawn into a target of its own, then composited. The target keeps `cache` for the next frame.
    Render {
        rect: [f32; 4],
        cache: Option<(u64, u64)>,
    },
    /// Composited from the texture its cache kept, without drawing into it. `cache` is `None` when
    /// the budget only let this frame borrow the texture.
    Cached {
        rect: [f32; 4],
        cache: Option<(u64, u64)>,
    },
    /// Oversized or over-budget `El::cache` backed by viewport-culled 512 px tiles in `Layers::tiled`.
    Tiled { rect: [f32; 4] },
    /// Progressive scroll-fade blur backed by strip-sized targets in `Layers::scroll_fade_blur`.
    ScrollFadeBlur { rect: [f32; 4] },
    /// Batched presence-transition Gaussian blur packed into `Layers::blur_atlas`.
    BlurAtlas { rect: [f32; 4] },
}

impl Disposition {
    /// The place of the layer's target in the window, for the variants that cover one.
    pub fn rect(self) -> [f32; 4] {
        match self {
            Self::Render { rect, .. }
            | Self::Cached { rect, .. }
            | Self::Tiled { rect }
            | Self::ScrollFadeBlur { rect }
            | Self::BlurAtlas { rect } => rect,
            Self::Skip | Self::Inline | Self::InlineCutout(_) => [0.0; 4],
        }
    }
}

/// A target as the plan sees it: its size, what it holds and what it costs, with no handle, so
/// [`Planner::decide`] needs no device and a walk can drive it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub size: [u32; 2],
    pub bytes: u64,
    pub cache: Option<(u64, u64)>,
    pub last_used: u64,
    pub content: [f32; 2],
    pub mipped: bool,
}

impl Held {
    /// What a target of `size` costs, and holds, before anything draws into it.
    fn new(size: [u32; 2], bpp: u64) -> Self {
        Self {
            size,
            bytes: u64::from(size[0]).saturating_mul(u64::from(size[1])).saturating_mul(bpp),
            cache: None,
            last_used: 0,
            content: [0.0; 2],
            mipped: false,
        }
    }

    /// What a mipped target of `size` costs, and holds, before anything draws into it.
    fn new_mipped(size: [u32; 2], bpp: u64) -> Self {
        let levels = crate::layer_mip_level_count(size[0], size[1]);
        Self {
            size,
            bytes: crate::mip_chain_bytes(size[0], size[1], levels, 1, bpp),
            cache: None,
            last_used: 0,
            content: [0.0; 2],
            mipped: levels > 1,
        }
    }
}

/// Which pool a kept target is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    Retained(usize),
    Spare(usize),
}

/// One change to the target pools, in the order the plan decided it. `Renderer::commit` is the
/// only place a target changes pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// Parks a slot's target for a later layer of its size.
    Park(usize),
    /// Drops a slot's target directly because it exceeds the format's spare cap and cannot be parked.
    DropSlot(usize),
    /// Swaps two slots' targets so a later layer in this frame takes one that no longer fits here.
    Swap(usize, usize),
    /// Puts a kept target in a slot, dropping whatever it held.
    Set { slot: usize, from: Kept },
    /// Makes a target of `size` for a slot.
    Create { slot: usize, size: [u32; 2] },
    /// Drops a slot target's blur scratch: the layer draws unblurred from now on, and the scratch
    /// must go before a later layer makes a texture of its own (dev dropped it in the same place).
    Unblur(usize),
    /// Drops a slot target's element-shader scratch when reused by an unshaded layer.
    Unshader(usize),
    /// Drops a kept target.
    Drop(Kept),
}

pub use rune_paint::is_scissor_clip;

/// Marks each surface draw in `draws` that sits inside a `Kind::Layer` scope in `instances`
/// requiring an isolated target (matching [`Planner::decide`]): rotation (`El::rotate` /
/// `El::live_rotation`), opacity != 1, additive blending, blur, cache, rounded clip, fade,
/// non-scissor clip, or a cutout hole.
///
/// Used on Windows DirectComposition (`video_layer`) so a playing clip entering a turned or
/// otherwise isolated layer leaves its upright hardware video layer on that very frame instead
/// of waiting one frame for `SurfaceRenderer::drew_isolated`.
#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn isolated_surfaces<S>(
    draws: &[rune_image::place::SurfaceDraw<S>],
    instances: &[Instance],
) -> Vec<bool> {
    let mut out = vec![false; draws.len()];
    if draws.is_empty() || instances.is_empty() {
        return out;
    }
    let mut order: rune_alloc::SmallVec<(u32, usize), 8> = draws
        .iter()
        .enumerate()
        .map(|(i, d)| (d.before_instance, i))
        .collect();
    rune_core::sort::small_sort_unstable_by(order.as_mut_slice(), |a, b| a.0 < b.0);

    // Pre-scan only when at least one `Kind::Layer` carries a non-normal `BlendMode`: mark each
    // direct parent `Kind::Layer` whose visible child has `!blend_mode.is_normal()` so it isolates
    // in lockstep with `Planner::decide_with_target_cap`.
    let scopes_blend: Option<Vec<bool>> = instances
        .iter()
        .any(|i| !i.layer_blend_mode().is_normal())
        .then(|| {
            let mut flags = vec![false; instances.len()];
            let mut open: rune_alloc::SmallVec<(usize, bool), 16> = rune_alloc::SmallVec::new();
            for (idx, inst) in instances.iter().enumerate() {
                match inst.kind() {
                    Some(Kind::Layer) => {
                        let parent_hidden = open.last().is_some_and(|&(_, h)| h);
                        let hidden = parent_hidden || super::policy::sanitize_layer_opacity(inst.fill[3]) == 0.0;
                        if !hidden
                            && !inst.layer_blend_mode().is_normal()
                            && let Some(&(parent_idx, _)) = open.last()
                        {
                            flags[parent_idx] = true;
                        }
                        open.push((idx, hidden));
                    }
                    Some(Kind::LayerEnd) => {
                        open.pop();
                    }
                    _ => {}
                }
            }
            flags
        });

    let mut stack: rune_alloc::SmallVec<(bool, bool), 16> = rune_alloc::SmallVec::new();
    let mut isolated_depth = 0usize;
    let mut cursor = 0usize;

    for (idx, inst) in instances.iter().enumerate() {
        let pos = idx as u32;
        while cursor < order.len() && order[cursor].0 <= pos {
            out[order[cursor].1] = isolated_depth > 0;
            cursor += 1;
        }
        if cursor >= order.len() {
            break;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent_additive = stack.last().is_some_and(|&(_, add)| add);
                let opacity = super::policy::sanitize_layer_opacity(inst.fill[3]);
                let additive = inst.layer_blend() == Blend::PlusLighter;
                let has_blend_mode = !inst.layer_blend_mode().is_normal();
                let explicit_isolated = inst.layer_isolated()
                    || scopes_blend.as_ref().is_some_and(|f| f[idx]);
                let blur = layer_blur::sigma(inst.params[2]);
                let cache = inst.params[3] == 1.0;
                let shader = inst.params[3] == LAYER_SHADER_PARAM;
                let mask = inst.params[3] == LAYER_MASK_PARAM;
                let motion_blur = inst.params[3] == LAYER_MOTION_BLUR_PARAM;
                let sfb = inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM;
                let drop_shadow = inst.params[3] == LAYER_DROP_SHADOW_PARAM;
                let fade_stops = inst.layer_fade_stops().is_some();
                let turn = inst.layer_transform().is_some();
                let hole = if cache { 0.0 } else { inst.radii[3] };
                let isolates = cache
                    || shader
                    || mask
                    || motion_blur
                    || sfb
                    || drop_shadow
                    || fade_stops
                    || opacity != 1.0
                    || additive
                    || has_blend_mode
                    || explicit_isolated
                    || parent_additive
                    || blur > 0.0
                    || inst.fade[3] != 0
                    || !is_scissor_clip(inst.clip, inst.fade)
                    || turn
                    || hole != 0.0;
                stack.push((isolates, additive));
                if isolates {
                    isolated_depth += 1;
                }
            }
            Some(Kind::LayerEnd) => {
                if let Some((isolates, _)) = stack.pop()
                    && isolates
                {
                    isolated_depth -= 1;
                }
            }
            _ => {}
        }
    }
    while cursor < order.len() {
        out[order[cursor].1] = isolated_depth > 0;
        cursor += 1;
    }
    out
}

/// A layer's bounds, from the edges of what it draws.
pub fn rect_of(edges: [f32; 4]) -> [f32; 4] {
    [
        edges[0],
        edges[1],
        (edges[2] - edges[0]).max(0.0),
        (edges[3] - edges[1]).max(0.0),
    ]
}

/// Hides the layers `open` still holds when a frame's instances end, and every layer opened after
/// the first of them (all inside it): a layer never closed draws nothing, its scope running to the
/// frame's last instance.
pub fn hide_unclosed(plan: &mut [Layer], open: &mut Vec<usize>, instances: usize) {
    let Some(&first) = open.first() else { return };
    let last = instances.saturating_sub(1) as u32;
    for &at in open.iter() {
        plan[at].end = last;
    }
    for l in &mut plan[first..] {
        l.planned = Planned::Hidden;
    }
    open.clear();
}

/// Layer target dimensions are rounded up to whole 64-pixel buckets.
pub(super) const BUCKET: u32 = 64;

/// A target's texture size for `bounds`: whole 64-pixel buckets, beside the size it was asked for.
pub fn bucket_of(bounds: [f32; 4]) -> ([u32; 2], u32, u32) {
    let dim = |v: f32| {
        if v.is_nan() || v <= 0.0 {
            0
        } else if v >= u32::MAX as f32 {
            u32::MAX
        } else {
            v as u32
        }
    };
    let (width, height) = (dim(bounds[2]), dim(bounds[3]));
    (
        [
            width.div_ceil(BUCKET).saturating_mul(BUCKET),
            height.div_ceil(BUCKET).saturating_mul(BUCKET),
        ],
        width,
        height,
    )
}

/// What the plan's scratch keeps between frames, in entries: an ordinary frame's layers, so a menu
/// that opens and closes allocates nothing.
const WARM: usize = 64;

/// Gives back what a burst grew `scratch` to, beyond twice what `keep` entries need.
fn shrink<T>(scratch: &mut Vec<T>, keep: usize) {
    if scratch.capacity() > 2 * keep {
        scratch.shrink_to(keep);
    }
}

/// The plan of a frame's layers, and the scratch it is decided in, kept warm between frames.
#[derive(Clone)]
pub struct Planner {
    /// What each layer does this frame, one per layer: `decide` fills it, and only its two
    /// targetted variants carry the place their target draws.
    pub dispositions: Vec<Disposition>,
    /// The changes to the target pools, in the order `Renderer::commit` carries them out.
    pub moves: Vec<Move>,
    /// Where the target in each layer's slot is before the moves.
    slots: Vec<Option<Source>>,
    pub kept: View,
    pub parked: View,
    /// Test-only: how many frames have given scratch back.
    #[cfg(any(test, feature = "test-hooks"))]
    pub settles: u64,
}

#[cfg(all(target_pointer_width = "64", not(any(test, feature = "test-hooks"))))]
const _: () = {
    assert!(std::mem::size_of::<Planner>() <= 136);
};

#[cfg(all(target_pointer_width = "64", any(test, feature = "test-hooks")))]
const _: () = {
    assert!(std::mem::size_of::<Planner>() <= 160);
};

impl Default for Planner {
    fn default() -> Self {
        Self {
            dispositions: Vec::new(),
            moves: Vec::new(),
            slots: Vec::new(),
            kept: View::new(ViewOrigin::Retained),
            parked: View::new(ViewOrigin::Spare),
            #[cfg(any(test, feature = "test-hooks"))]
            settles: 0,
        }
    }
}

impl Planner {
    /// After a frame whose layers fell to `len`: forgets the plan when no layer is left, and gives
    /// back what a burst grew the scratch to. The per-layer buffers keep what `len` layers need; a
    /// pool's order keeps what the `retained` or `spare` targets left in that pool need, since the
    /// next frame to move one copies the whole pool's order. A frame that keeps its layers, or
    /// stays empty, never comes here, so it touches nothing.
    pub fn settle(&mut self, len: usize, retained: usize, spare: usize) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.settles += 1;
        }
        // The moves are carried out and the views read; only the dispositions outlive the frame.
        self.moves.clear();
        self.slots.clear();
        self.kept.reset(0);
        self.parked.reset(0);
        if len == 0 {
            self.dispositions.clear();
        }
        let keep = len.max(WARM);
        shrink(&mut self.dispositions, keep);
        shrink(&mut self.moves, keep);
        shrink(&mut self.slots, keep);
        shrink(&mut self.kept.order, retained.max(WARM));
        shrink(&mut self.parked.order, spare.max(WARM));
    }

    /// Test-only: the scratch's capacities, which a warm frame never changes.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn capacities(&self) -> [usize; 5] {
        [
            self.dispositions.capacity(),
            self.moves.capacity(),
            self.slots.capacity(),
            self.kept.order.capacity(),
            self.parked.order.capacity(),
        ]
    }
}
