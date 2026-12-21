//! What part of a window, overlay or canvas a frame redraws and presents. The renderer redraws
//! only what changed into the frame it keeps (`render::damaged`) and copies or blits it into the
//! drawable; on Windows (`Present1`) and Wayland Vulkan (`VK_KHR_incremental_present`), the
//! swap chain also presents only those dirty rectangles, which is all the compositor takes again.
//!
//! What changed is the instances that differ from the last frame's. The lists' common start and
//! end are skipped; in what's left, an instance whose bytes are in both lists didn't change (its
//! place is in its bytes), so a typed glyph that pushes the rest of the list along changes only
//! itself and the caret. The bounds of the instances only one list has are the change, gathered
//! into at most `RECTS` rectangles. If shared instances were reordered or more than `MANY` were
//! added or removed, the differing middle slice is bounded as a single union rectangle when its layer stack
//! and instance kinds are safe to localize and that union covers at most `MOST` of the target;
//! otherwise everything changed.
//!
//! The whole window is drawn when anything else could have moved pixels (`Renderer::
//! redraws_in_place`), when the size or clear colour changed, after a new swap chain, and when
//! the change is most of the window anyway.

use crate::pixels::DirtyAtlasRect;
use crate::render::{Instance, Kind};
#[doc(hidden)] pub use rune_render_core::damaged::RectList;

#[doc(hidden)] pub mod diff;
#[doc(hidden)] pub mod images;
#[doc(hidden)] pub mod occlude;
#[doc(hidden)] pub mod plan;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub mod trim;

use diff::{
    Scratch, add, area_u64, bounds_from_quad, changed_with_edges_inline, checked_bounds,
    clip_bounds, cluster_many, intersect_rect, join,
};
#[cfg(any(test, feature = "test-hooks"))]
use diff::{bounds, changed, changed_general, changed_with_prefix, middle_union};

/// Above this integer percentage of the window, a frame draws all of it.
#[doc(hidden)] pub const MOST_PCT: u32 = 60;
/// Raised partial-damage integer percentage cap on
/// [`rune_render_core::damaged::RetainedDamagePolicy::LowFillRateUma`] adapters so ~80%–88% main-pane
/// animations stay scissored instead of redrawing unchanged sidebar/chrome pixels on fill-rate-limited
/// UMA memory.
#[doc(hidden)] pub const LOW_UMA_MOST_PCT: u32 = 88;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub const MOST: f32 = MOST_PCT as f32 / 100.0;

/// Exact integer-ratio check: true iff `area_px / (size.0 * size.1) > most_pct / 100`, avoiding
/// `f32` rounding error on large viewports (e.g. `17,600,001` px on `5000x4000` > `88%`).
#[inline]
#[doc(hidden)] pub fn exceeds_most_pct(area_px: u64, size: (u32, u32), most_pct: u32) -> bool {
    let total_px = u64::from(size.0) * u64::from(size.1);
    u128::from(area_px) * 100 > u128::from(total_px) * u128::from(most_pct)
}

/// Exact integer pixel ceiling matching [`exceeds_most_pct`] (`area_px > max_area_px(..)`).
#[inline]
#[doc(hidden)] pub fn max_area_px(size: (u32, u32), most_pct: u32) -> u64 {
    let total_px = u64::from(size.0) * u64::from(size.1);
    ((u128::from(total_px) * u128::from(most_pct)) / 100) as u64
}

/// Returns [`LOW_UMA_MOST_PCT`] on [`rune_render_core::damaged::RetainedDamagePolicy::LowFillRateUma`]
/// adapters and [`MOST_PCT`] on all other policies.
#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn most_pct_for_policy(
    policy: rune_render_core::damaged::RetainedDamagePolicy,
) -> u32 {
    match policy {
        rune_render_core::damaged::RetainedDamagePolicy::LowFillRateUma => LOW_UMA_MOST_PCT,
        _ => MOST_PCT,
    }
}
/// Past this many added or removed instances in the trimmed middle slice, `changed` skips
/// per-instance order checking and bounds the middle slice as one union rectangle (stopping early
/// and falling back to the whole frame as soon as the union exceeds `MOST` or hits an unsafe layer
/// or effect). A scrolled full window or session switch exits quickly; a text-heavy card growing
/// or closing inside a large transparent overlay stays bounded to the card.
#[doc(hidden)] pub const MANY: usize = 1024;
/// Minimum scratch capacity kept across frames without shrinking.
#[doc(hidden)] pub const SCRATCH_MIN_CAP: usize = 2048;
/// Consecutive frames below a quarter of peak scratch capacity before shrinking.
#[doc(hidden)] pub const SCRATCH_SHRINK_FRAMES: u8 = 64;
/// Rectangles a change is gathered into, at most.
#[doc(hidden)] pub const RECTS: usize = crate::render::MAX_RECTS;

/// The glyph atlas state `Damage` needs to tell whether an unchanged instance may sample
/// different texels than in the last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct GlyphAtlas {
    #[doc(hidden)] pub resets: u64,
    #[doc(hidden)] pub rasterized: u64,
    #[doc(hidden)] pub dirty_rows: bool,
    #[doc(hidden)] pub pending_fills: bool,
}

impl GlyphAtlas {
    #[doc(hidden)] pub fn of(atlas: &crate::text::Atlas) -> Self {
        Self {
            resets: atlas.resets(),
            rasterized: atlas.rasterized(),
            dirty_rows: atlas.dirty.is_some() || atlas.pages.iter().any(|p| p.dirty.is_some()),
            pending_fills: atlas.has_pending_fills(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct Shape {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub clear: [f32; 4],
    #[doc(hidden)] pub swap: u64,
    atlas_resets: u64,
    #[doc(hidden)] pub fade_stops: [u32; 2],
}

#[inline]
fn fade_stops_bits(stops: [f32; 2]) -> [u32; 2] {
    let bits = |v: f32| {
        if v == 0.0 {
            0.0f32.to_bits()
        } else {
            v.to_bits()
        }
    };
    [bits(stops[0]), bits(stops[1])]
}

/// The last frames' changes.
#[derive(Default)]
#[doc(hidden)] pub struct Damage {
    /// The last frame's size, clear colour, swap chain (the surface's configuration,
    /// `configure::generation`), and glyph atlas reset count; its instances live in
    /// `Renderer::last_instances`.
    #[doc(hidden)] pub shape: Option<Shape>,
    /// `Atlas::rasterized()` as of the last planned frame.
    #[doc(hidden)] pub atlas_rasterized: u64,
    /// The current window draw synthesized a one-pixel present for an empty diff.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub synthetic_present: bool,
    /// Cached adapter-aware partial-damage percentage cap keyed by GPU device identity.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub most_pct_cache: Option<(crate::compose::DeviceKey, u32)>,
    #[doc(hidden)] pub scratch: Scratch,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub scroll: scroll::ScrollScratch,
    /// Per-instance scroll-hint continuity preserved across coasting ticks.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub scroll_continuity: plan::ScrollContinuity,
    #[doc(hidden)] pub last_spatial_frame_id: Option<u64>,
    #[cfg_attr(not(feature = "frame-profile"), allow(dead_code))] #[doc(hidden)] pub seen: Option<[u32; 4]>,
}

/// Rectangles `[x0, y0, x1, y1]` in the window's pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Area {
    /// Everything (or not known).
    #[default]
    All,
    /// More than `MANY` instances.
    Many,
    Rects(Vec<[u32; 4]>),
}

/// Stack-backed equivalent of [`Area`] carrying up to `RECTS` rectangles inline (zero heap
/// allocations).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum InlineArea {
    #[default]
    All,
    Many,
    Rects(RectList<[u32; 4]>),
}

impl InlineArea {
    #[inline]
    #[doc(hidden)] pub fn from_area(area: Area) -> Self {
        match area {
            Area::All => Self::All,
            Area::Many => Self::Many,
            Area::Rects(r) => RectList::try_from_slice(&r).map_or(Self::All, Self::Rects),
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn into_area(self) -> Area {
        match self {
            Self::All => Area::All,
            Self::Many => Area::Many,
            Self::Rects(r) => Area::Rects(r.to_vec()),
        }
    }
}

/// What a frame draws.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum Plan {
    /// Everything, and why.
    All(&'static str),
    /// Redraw `draw` (`[x, y, width, height]` each), present `present` (`[x0, y0, x1, y1]` each).
    Part {
        draw: Vec<[u32; 4]>,
        present: Vec<[i32; 4]>,
    },
    /// Shift retained pixels by `blit`, redraw narrow `draw` strips, and present `present`.
    #[cfg(not(target_arch = "wasm32"))]
    ScrollBlit {
        blit: crate::render::ScrollBlit,
        draw: Vec<[u32; 4]>,
        present: Vec<[i32; 4]>,
    },
}

/// Stack-backed equivalent of [`Plan`] (zero heap allocations on partial frames).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum InlinePlan {
    /// Everything, and why.
    All(&'static str),
    /// Redraw `draw` (`[x, y, width, height]` each), present `present` (`[x0, y0, x1, y1]` each).
    Part {
        draw: RectList<[u32; 4]>,
        present: RectList<[i32; 4]>,
    },
    /// Shift retained pixels by `blit`, redraw narrow `draw` strips, and present `present`.
    #[cfg(not(target_arch = "wasm32"))]
    ScrollBlit {
        blit: crate::render::ScrollBlit,
        draw: RectList<[u32; 4]>,
        present: RectList<[i32; 4]>,
    },
}

impl InlinePlan {
    #[inline]
    #[doc(hidden)] pub fn into_plan(self) -> Plan {
        match self {
            Self::All(why) => Plan::All(why),
            Self::Part { draw, present } => Plan::Part {
                draw: draw.to_vec(),
                present: present.to_vec(),
            },
            #[cfg(not(target_arch = "wasm32"))]
            Self::ScrollBlit {
                blit,
                draw,
                present,
            } => Plan::ScrollBlit {
                blit,
                draw: draw.to_vec(),
                present: present.to_vec(),
            },
        }
    }
}

/// Outcome of [`Damage::plan_with_images`]: the damage [`Plan`] plus the smallest `KIND_IMAGE`
/// instance index whose atlas texels updated in place, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct ImagePlan {
    #[doc(hidden)] pub plan: Plan,
    #[doc(hidden)] pub first_dirty_image: Option<usize>,
}

/// Stack-backed equivalent of [`ImagePlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct InlineImagePlan {
    #[doc(hidden)] pub plan: InlinePlan,
    #[doc(hidden)] pub first_dirty_image: Option<usize>,
}

/// True only when `instances` is plain-root (no layers, effects, blurs, or unknown kinds) and
/// contains at least one visible `Kind::Glyph`, every visible `Kind::Glyph` having finite bounds
/// completely covered by some dirty rectangle in `rects`. Keeps lone double-buffered animated
/// icon UV flips partial while forcing whole damage whenever an in-place atlas row overwrite
/// (`dirty_rows && rasterized == prev_rasterized`) could affect an unchanged glyph outside `rects`.
fn all_glyphs_covered(instances: &[Instance], rects: &[[u32; 4]], size: (u32, u32)) -> bool {
    if rects.is_empty() {
        return false;
    }
    let mut has_visible_glyph = false;
    for inst in instances {
        match inst.kind() {
            Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) | None => {
                return false;
            }
            Some(Kind::Glyph) => {
                if !inst.rect.iter().all(|v| v.is_finite())
                    || !inst.clip.iter().all(|v| v.is_finite())
                {
                    return false;
                }
                let Some(maybe_r) = checked_bounds(inst, size) else {
                    return false;
                };
                if let Some(gb) = maybe_r {
                    has_visible_glyph = true;
                    if !rects.iter().any(|&dr| {
                        dr[0] <= gb[0] && dr[1] <= gb[1] && dr[2] >= gb[2] && dr[3] >= gb[3]
                    }) {
                        return false;
                    }
                }
            }
            Some(_) => {}
        }
    }
    has_visible_glyph
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn classify_changed(
    last: &[Instance],
    instances: &[Instance],
    size: (u32, u32),
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    scratch: &mut Scratch,
) -> (Area, &'static str, Option<[u32; 4]>) {
    let (area, why, seen) = classify_changed_from_inline(
        last,
        instances,
        size,
        atlas,
        prev_rasterized,
        scratch,
        0,
        MOST_PCT,
    );
    (area.into_area(), why, seen)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn classify_changed_from_inline(
    last: &[Instance], instances: &[Instance], size: (u32, u32), atlas: GlyphAtlas,
    prev_rasterized: u64, scratch: &mut Scratch, skip_prefix: usize, most_pct: u32,
) -> (InlineArea, &'static str, Option<[u32; 4]>) {
    let edges = trim::trim_common_edges(last, instances, skip_prefix);
    classify_changed_with_edges_inline(last, instances, size, atlas, prev_rasterized, scratch, edges, most_pct)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn classify_changed_with_edges_inline(
    last: &[Instance], instances: &[Instance], size: (u32, u32), atlas: GlyphAtlas,
    prev_rasterized: u64, scratch: &mut Scratch, edges: (usize, usize), most_pct: u32,
) -> (InlineArea, &'static str, Option<[u32; 4]>) {
    let inplace_atlas_overwrite = atlas.dirty_rows && atlas.rasterized == prev_rasterized;
    let (now, raw_unchanged) =
        changed_with_edges_inline(last, instances, size, scratch, !inplace_atlas_overwrite, edges, most_pct);
    let seen = match now {
        InlineArea::Rects(r) => r.iter().copied().reduce(join),
        InlineArea::All | InlineArea::Many => None,
    };
    let (out, why) = match now {
        InlineArea::Rects(r)
            if r.is_empty()
                && raw_unchanged
                && (atlas.dirty_rows
                    || atlas.pending_fills
                    || atlas.rasterized != prev_rasterized) =>
        {
            (InlineArea::All, "glyph atlas")
        }
        InlineArea::Rects(r)
            if inplace_atlas_overwrite && !all_glyphs_covered(instances, &r, size) =>
        {
            (InlineArea::All, "glyph atlas")
        }
        InlineArea::Rects(r)
            if exceeds_most_pct(r.iter().map(|r| area_u64(*r)).sum::<u64>(), size, most_pct) =>
        {
            (InlineArea::All, "most of it changed")
        }
        InlineArea::All => (InlineArea::All, "reordered"),
        InlineArea::Many => (InlineArea::All, "many changed"),
        other => (other, ""),
    };
    (out, why, seen)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct PresentShape {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub swap: u64,
    atlas_resets: u64,
    #[doc(hidden)] pub fade_stops: [u32; 2],
}

/// Per-frame state needed by [`PresentDamage`] to decide whether a whole-drawn surface (such as a
/// transparent Wayland layer-shell overlay) can present only changed rectangles.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub struct PresentInput {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub swap: u64,
    #[doc(hidden)] pub fade_stops: [f32; 2],
    #[doc(hidden)] pub atlas: GlyphAtlas,
    /// True only when this frame's pixels are described by its instances alone (not prewarm,
    /// no alpha pass, no dirty image pages, no compositor, and `Renderer::redraws_in_place(false)`).
    #[doc(hidden)] pub instances_only: bool,
}

/// Present-only damage planner for Wayland layer-shell overlays whose swap chain advertises
/// `VK_KHR_incremental_present`. Frames are still drawn whole; this compares each presented frame
/// against the last presented frame whose pixels were described purely by its instances.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub struct PresentDamage {
    #[doc(hidden)] pub last: Vec<Instance>,
    #[doc(hidden)] pub shape: Option<PresentShape>,
    #[doc(hidden)] pub atlas_rasterized: u64,
    #[doc(hidden)] pub scratch: Scratch,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
impl PresentDamage {
    /// Plans the dirty rectangles (`[left, top, right, bottom]` each) for the frame about to
    /// present and records it as the new presented baseline. Returns `None` for a whole present.
    #[cfg_attr(
        not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn plan_and_commit(
        &mut self,
        instances: &[Instance],
        input: PresentInput,
    ) -> Option<Vec<[i32; 4]>> {
        self.plan_and_commit_with(instances, input, whole_frames())
    }

    #[doc(hidden)] pub fn plan_and_commit_with(
        &mut self,
        instances: &[Instance],
        input: PresentInput,
        whole_frames: bool,
    ) -> Option<Vec<[i32; 4]>> {
        if input.size.0 == 0 || input.size.1 == 0 || whole_frames || !input.instances_only {
            self.reset();
            return None;
        }
        let shape = PresentShape {
            size: input.size,
            swap: input.swap,
            atlas_resets: input.atlas.resets,
            fade_stops: fade_stops_bits(input.fade_stops),
        };
        let prev_shape = self.shape;
        let prev_rasterized = self.atlas_rasterized;
        let glyph_refill = input.atlas.pending_fills && input.atlas.rasterized == prev_rasterized;
        let now = if prev_shape.is_some_and(|s| s == shape) && !glyph_refill {
            classify_changed_from_inline(
                &self.last,
                instances,
                input.size,
                input.atlas,
                prev_rasterized,
                &mut self.scratch,
                0,
                MOST_PCT,
            )
            .0
        } else {
            InlineArea::All
        };
        self.last.clear();
        self.last.extend_from_slice(instances);
        self.shape = Some(shape);
        self.atlas_rasterized = input.atlas.rasterized;
        match now {
            InlineArea::All | InlineArea::Many => None,
            // Nothing changed: one pixel keeps the present narrow instead of an empty whole-frame hint.
            InlineArea::Rects(r) if r.is_empty() => Some(vec![[0, 0, 1, 1]]),
            InlineArea::Rects(r) => Some(r.iter().map(|r| r.map(|v| v as i32)).collect()),
        }
    }

    /// Drops the recorded presented baseline so the next frame presents whole.
    #[doc(hidden)] pub fn reset(&mut self) {
        self.shape = None;
        self.last.clear();
    }
}

/// Automatically builds a [`PresentDamage`] planner for a Wayland layer-shell overlay when its
/// swap chain advertises `VK_KHR_incremental_present` and `RUNE_WHOLE_FRAMES=1` is not set.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn overlay_present_damage(
    is_layer: bool,
    surface_presents_rects: bool,
) -> Option<PresentDamage> {
    overlay_present_damage_with(is_layer, surface_presents_rects, whole_frames())
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn overlay_present_damage_with(
    is_layer: bool,
    surface_presents_rects: bool,
    whole_frames: bool,
) -> Option<PresentDamage> {
    (is_layer && surface_presents_rects && !whole_frames).then(PresentDamage::default)
}

/// Bridge into the vendored `wgpu-hal` Vulkan incremental-present hooks
/// (`wgpu_hal::vulkan::Surface::{presents_rects, set_present_rects}`), using the `without_patch`
/// trait fallback so downstream workspaces without `[patch.crates-io]` still compile and stay whole.
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[doc(hidden)] pub mod vulkan_present {
    #[doc(hidden)] pub fn presents_rects(surface: &rune_gpu::Surface<'_>) -> bool {
        surface.presents_rects()
    }

    #[doc(hidden)] pub fn set_present_rects(surface: &rune_gpu::Surface<'_>, rects: &[[i32; 4]]) {
        surface.set_present_rects(rects);
    }
}

/// Queries the DX12 swap-chain back-buffer count directly from Rune's DX12 surface.
#[cfg(target_os = "windows")]
mod dx12_copy_ring {
    #[doc(hidden)] pub fn buffer_count(surface: &rune_gpu::Surface<'_>) -> Option<u8> {
        let count = surface.buffer_count()?;
        u8::try_from(count).ok().filter(|&n| n >= 2)
    }
}

/// Whether `present_mode` preserves DX12 `FLIP_SEQUENTIAL` back-buffer ring history across flips.
///
/// Opt-in `Mailbox`, `Immediate`, `AutoNoVsync`, and `FifoRelaxed` can drop, replace, or tear-flip
/// queued back buffers out of ring order, so partial-damage copy-ring restores must fail closed to
/// [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn copy_ring_present_mode_eligible(present_mode: rune_gpu::PresentMode) -> bool {
    matches!(
        present_mode,
        rune_gpu::PresentMode::AutoVsync | rune_gpu::PresentMode::Fifo
    )
}

/// Pure core of [`copy_ring_target_with_pacing`] given an already-queried swap-chain
/// `buffer_count` and whether a Win11 compositor-clock pacer verified 1-per-tick `Mailbox`
/// presentation (`compositor_paced_mailbox_preserving == true`).
///
/// - `AutoVsync` / `Fifo`: preserving when `eligible && swap_generation != 0 && buffer_count >= 2`.
/// - `Mailbox`: preserving ONLY when `compositor_paced_mailbox_preserving == true` (1-per-tick
///   compositor-clock paced with `FlipSequentialGuard::force_whole_present_and_reseed == false`);
///   mid-vblank urgent presents and unpaced `Mailbox` fail closed to `NonPreserving`.
/// - `Immediate` / `AutoNoVsync` / `FifoRelaxed`: always `NonPreserving`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn copy_ring_target_with_count_and_pacing(
    buffer_count: Option<u8>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
    compositor_paced_mailbox_preserving: bool,
) -> crate::render::CopyRingTarget {
    let mode_ok = copy_ring_present_mode_eligible(present_mode)
        || (matches!(present_mode, rune_gpu::PresentMode::Mailbox)
            && compositor_paced_mailbox_preserving);
    if !eligible || !mode_ok || swap_generation == 0 {
        return crate::render::CopyRingTarget::NonPreserving;
    }
    match buffer_count {
        Some(buffer_count) if buffer_count >= 2 => crate::render::CopyRingTarget::Preserving {
            generation: swap_generation,
            buffer_count,
        },
        _ => crate::render::CopyRingTarget::NonPreserving,
    }
}

/// Pure core of Linux Wayland Vulkan per-image preserving copy-ring targeting. Admits `Mailbox`
/// alongside `AutoVsync`/`Fifo` via per-image history replay; DX12 stays on
/// `copy_ring_present_mode_eligible`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        test,
        feature = "test-hooks",
        all(target_os = "linux", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn copy_ring_target_with_image(
    image_info: Option<(u8, bool)>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
    wayland: bool,
    surface_presents_rects: bool,
) -> crate::render::CopyRingTarget {
    if !eligible
        || !wayland
        || !surface_presents_rects
        || !(copy_ring_present_mode_eligible(present_mode)
            || matches!(present_mode, rune_gpu::PresentMode::Mailbox))
        || swap_generation == 0
    {
        return crate::render::CopyRingTarget::NonPreserving;
    }
    match image_info {
        Some((image_index, image_preserved)) => crate::render::CopyRingTarget::PreservingIndexed {
            generation: swap_generation,
            image_index,
            image_preserved,
        },
        None => crate::render::CopyRingTarget::NonPreserving,
    }
}

/// Pure core of [`copy_ring_target`] given an already-queried swap-chain `buffer_count`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[inline]
#[doc(hidden)] pub const fn copy_ring_target_with_count(
    buffer_count: Option<u8>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
) -> crate::render::CopyRingTarget {
    copy_ring_target_with_count_and_pacing(
        buffer_count,
        swap_generation,
        present_mode,
        eligible,
        false,
    )
}

/// Resolves the fail-closed [`crate::render::CopyRingTarget`] for one window frame, allowing
/// 1-per-tick Win11 compositor-clock-paced `Mailbox` frames when `compositor_paced_mailbox_preserving`
/// is `true`.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn copy_ring_target_with_pacing(
    surface: Option<&rune_gpu::Surface<'_>>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
    compositor_paced_mailbox_preserving: bool,
) -> crate::render::CopyRingTarget {
    let mode_ok = copy_ring_present_mode_eligible(present_mode)
        || (matches!(present_mode, rune_gpu::PresentMode::Mailbox)
            && compositor_paced_mailbox_preserving);
    if !eligible || !mode_ok || swap_generation == 0 {
        return crate::render::CopyRingTarget::NonPreserving;
    }
    copy_ring_target_with_count_and_pacing(
        surface.and_then(dx12_copy_ring::buffer_count),
        swap_generation,
        present_mode,
        eligible,
        compositor_paced_mailbox_preserving,
    )
}

/// Resolves the fail-closed [`crate::render::CopyRingTarget`] for one window frame.
#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
#[inline]
#[doc(hidden)] pub fn copy_ring_target_with_pacing(
    _surface: Option<&rune_gpu::Surface<'_>>,
    _swap_generation: u64,
    _present_mode: rune_gpu::PresentMode,
    _eligible: bool,
    _compositor_paced_mailbox_preserving: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Resolves the fail-closed [`crate::render::CopyRingTarget`] for one window frame without
/// compositor-clock `Mailbox` pacing.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn copy_ring_target(
    surface: Option<&rune_gpu::Surface<'_>>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
) -> crate::render::CopyRingTarget {
    copy_ring_target_with_pacing(surface, swap_generation, present_mode, eligible, false)
}

/// `RUNE_WHOLE_FRAMES=1` (or `globalThis.RUNE_WHOLE_FRAMES` on web): every frame draws and
/// presents whole, to check partial frames against or opt out of the retained-damage texture.
#[doc(hidden)] pub fn whole_frames() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_whole_frames_override().unwrap_or(false)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *WHOLE.get_or_init(|| parse_whole_frames(std::env::var_os("RUNE_WHOLE_FRAMES").as_deref()))
    }
}

#[doc(hidden)] pub fn parse_whole_frames(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| v == "1")
}

/// Parses a `globalThis.RUNE_WHOLE_FRAMES` string override (`"1"`/`"true"`/`"on"`/`"yes"` ->
/// `Some(true)`; `"0"`/`"false"`/`"off"`/`"no"` -> `Some(false)`; empty or unknown -> `None`).
#[doc(hidden)] pub fn parse_web_whole_frames_str(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Resolves the effective web `whole_frames` flag, preferring a runtime `globalThis.RUNE_WHOLE_FRAMES`
/// override over the per-app or per-island `configured` default.
#[inline]
#[doc(hidden)] pub const fn resolve_whole_frames(js_override: Option<bool>, configured: bool) -> bool {
    match js_override {
        Some(value) => value,
        None => configured,
    }
}

/// Reads `globalThis.RUNE_WHOLE_FRAMES` at call time (supporting booleans, `0`/`1`, and strings).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn web_whole_frames_override() -> Option<bool> {
    let val = js_sys::Reflect::get(&js_sys::global(), &"RUNE_WHOLE_FRAMES".into()).ok()?;
    if val.is_undefined() || val.is_null() {
        return None;
    }
    if let Some(b) = val.as_bool() {
        return Some(b);
    }
    if let Some(n) = val.as_f64() {
        return if n == 1.0 { Some(true) } else if n == 0.0 { Some(false) } else { None };
    }
    val.as_string().as_deref().and_then(parse_web_whole_frames_str)
}

#[cfg(test)]
mod copy_ring_wayland_tests {
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn wayland_copy_ring_target_gates_fail_closed() {
        use super::copy_ring_target_with_image;
        use crate::render::CopyRingTarget;
        use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

        for mode in [AutoVsync, Fifo, Mailbox] {
            assert_eq!(
                copy_ring_target_with_image(Some((2, true)), 7, mode, true, true, true),
                CopyRingTarget::PreservingIndexed {
                    generation: 7,
                    image_index: 2,
                    image_preserved: true,
                },
            );
            assert_eq!(
                copy_ring_target_with_image(Some((0, false)), 7, mode, true, true, true),
                CopyRingTarget::PreservingIndexed {
                    generation: 7,
                    image_index: 0,
                    image_preserved: false,
                },
            );
        }
        for mode in [Fifo, Mailbox] {
            assert_eq!(
                copy_ring_target_with_image(Some((0, true)), 7, mode, true, false, true),
                CopyRingTarget::NonPreserving,
            );
            assert_eq!(
                copy_ring_target_with_image(Some((0, true)), 7, mode, true, true, false),
                CopyRingTarget::NonPreserving,
            );
            assert_eq!(
                copy_ring_target_with_image(Some((0, true)), 7, mode, false, true, true),
                CopyRingTarget::NonPreserving,
            );
            assert_eq!(
                copy_ring_target_with_image(Some((0, true)), 0, mode, true, true, true),
                CopyRingTarget::NonPreserving,
            );
            assert_eq!(
                copy_ring_target_with_image(None, 7, mode, true, true, true),
                CopyRingTarget::NonPreserving,
            );
        }
        for mode in [Immediate, AutoNoVsync, FifoRelaxed] {
            assert_eq!(
                copy_ring_target_with_image(Some((0, true)), 7, mode, true, true, true),
                CopyRingTarget::NonPreserving,
            );
        }
    }
}
