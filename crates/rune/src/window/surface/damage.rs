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
pub(crate) use rune_render::damaged::RectList;

mod diff;
mod images;
mod occlude;
mod plan;
#[cfg(not(target_arch = "wasm32"))]
mod scroll;
mod trim;

use diff::{
    Scratch, add, area_u64, bounds_from_quad, changed_with_occlude_inline, checked_bounds,
    clip_bounds, cluster_many, intersect_rect, join,
};
#[cfg(test)]
use diff::{bounds, changed, changed_general, changed_with_prefix, middle_union};

/// Above this integer percentage of the window, a frame draws all of it.
pub(crate) const MOST_PCT: u32 = 60;
/// Raised partial-damage integer percentage cap on
/// [`rune_render::damaged::RetainedDamagePolicy::LowFillRateUma`] adapters so ~80%–88% main-pane
/// animations stay scissored instead of redrawing unchanged sidebar/chrome pixels on fill-rate-limited
/// UMA memory.
pub(crate) const LOW_UMA_MOST_PCT: u32 = 88;
#[cfg(all(test, not(target_arch = "wasm32")))]
const MOST: f32 = MOST_PCT as f32 / 100.0;

/// Exact integer-ratio check: true iff `area_px / (size.0 * size.1) > most_pct / 100`, avoiding
/// `f32` rounding error on large viewports (e.g. `17,600,001` px on `5000x4000` > `88%`).
#[inline]
pub(super) fn exceeds_most_pct(area_px: u64, size: (u32, u32), most_pct: u32) -> bool {
    let total_px = u64::from(size.0) * u64::from(size.1);
    u128::from(area_px) * 100 > u128::from(total_px) * u128::from(most_pct)
}

/// Exact integer pixel ceiling matching [`exceeds_most_pct`] (`area_px > max_area_px(..)`).
#[inline]
pub(super) fn max_area_px(size: (u32, u32), most_pct: u32) -> u64 {
    let total_px = u64::from(size.0) * u64::from(size.1);
    ((u128::from(total_px) * u128::from(most_pct)) / 100) as u64
}

/// Returns [`LOW_UMA_MOST_PCT`] on [`rune_render::damaged::RetainedDamagePolicy::LowFillRateUma`]
/// adapters and [`MOST_PCT`] on all other policies.
#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(dead_code)
)]
#[inline]
pub(crate) const fn most_pct_for_policy(
    policy: rune_render::damaged::RetainedDamagePolicy,
) -> u32 {
    match policy {
        rune_render::damaged::RetainedDamagePolicy::LowFillRateUma => LOW_UMA_MOST_PCT,
        _ => MOST_PCT,
    }
}
/// Past this many added or removed instances in the trimmed middle slice, `changed` skips
/// per-instance order checking and bounds the middle slice as one union rectangle (stopping early
/// and falling back to the whole frame as soon as the union exceeds `MOST` or hits an unsafe layer
/// or effect). A scrolled full window or session switch exits quickly; a text-heavy card growing
/// or closing inside a large transparent overlay stays bounded to the card.
const MANY: usize = 1024;
/// Minimum scratch capacity kept across frames without shrinking.
const SCRATCH_MIN_CAP: usize = 2048;
/// Consecutive frames below a quarter of peak scratch capacity before shrinking.
const SCRATCH_SHRINK_FRAMES: u8 = 64;
/// Rectangles a change is gathered into, at most.
pub(super) const RECTS: usize = crate::render::MAX_RECTS;

/// The glyph atlas state `Damage` needs to tell whether an unchanged instance may sample
/// different texels than in the last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GlyphAtlas {
    pub(crate) resets: u64,
    pub(crate) rasterized: u64,
    pub(crate) dirty_rows: bool,
    pub(crate) pending_fills: bool,
}

impl GlyphAtlas {
    pub(crate) fn of(atlas: &crate::text::Atlas) -> Self {
        Self {
            resets: atlas.resets(),
            rasterized: atlas.rasterized(),
            dirty_rows: atlas.dirty.is_some() || atlas.pages.iter().any(|p| p.dirty.is_some()),
            pending_fills: atlas.has_pending_fills(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Shape {
    size: (u32, u32),
    clear: [f32; 4],
    swap: u64,
    atlas_resets: u64,
    fade_stops: [u32; 2],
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
pub(crate) struct Damage {
    /// The last frame's size, clear colour, swap chain (the surface's configuration,
    /// `configure::generation`), and glyph atlas reset count; its instances live in
    /// `Renderer::last_instances`.
    shape: Option<Shape>,
    /// `Atlas::rasterized()` as of the last planned frame.
    atlas_rasterized: u64,
    /// The current window draw synthesized a one-pixel present for an empty diff.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::window) synthetic_present: bool,
    /// Cached adapter-aware partial-damage percentage cap keyed by GPU device identity.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    most_pct_cache: Option<(crate::compose::DeviceKey, u32)>,
    scratch: Scratch,
    #[cfg(not(target_arch = "wasm32"))]
    scroll: scroll::ScrollScratch,
    /// Per-instance scroll-hint continuity preserved across coasting ticks.
    #[cfg(not(target_arch = "wasm32"))]
    scroll_continuity: plan::ScrollContinuity,
    /// The last change seen, however much was drawn (frame-profile).
    #[cfg_attr(not(feature = "frame-profile"), allow(dead_code))]
    pub(crate) seen: Option<[u32; 4]>,
}

/// Rectangles `[x0, y0, x1, y1]` in the window's pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Area {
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
pub(super) enum InlineArea {
    #[default]
    All,
    Many,
    Rects(RectList<[u32; 4]>),
}

impl InlineArea {
    #[inline]
    pub(super) fn from_area(area: Area) -> Self {
        match area {
            Area::All => Self::All,
            Area::Many => Self::Many,
            Area::Rects(r) => RectList::try_from_slice(&r).map_or(Self::All, Self::Rects),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn into_area(self) -> Area {
        match self {
            Self::All => Area::All,
            Self::Many => Area::Many,
            Self::Rects(r) => Area::Rects(r.to_vec()),
        }
    }
}

/// What a frame draws.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Plan {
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
pub(crate) enum InlinePlan {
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
    pub(crate) fn into_plan(self) -> Plan {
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct ImagePlan {
    pub(crate) plan: Plan,
    pub(crate) first_dirty_image: Option<usize>,
}

/// Stack-backed equivalent of [`ImagePlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct InlineImagePlan {
    pub(crate) plan: InlinePlan,
    pub(crate) first_dirty_image: Option<usize>,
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

#[cfg(test)]
fn classify_changed(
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
fn classify_changed_from_inline(
    last: &[Instance],
    instances: &[Instance],
    size: (u32, u32),
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    scratch: &mut Scratch,
    skip_prefix: usize,
    most_pct: u32,
) -> (InlineArea, &'static str, Option<[u32; 4]>) {
    let inplace_atlas_overwrite = atlas.dirty_rows && atlas.rasterized == prev_rasterized;
    let (now, raw_unchanged) = changed_with_occlude_inline(
        last,
        instances,
        size,
        scratch,
        !inplace_atlas_overwrite,
        skip_prefix,
        most_pct,
    );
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
struct PresentShape {
    size: (u32, u32),
    swap: u64,
    atlas_resets: u64,
    fade_stops: [u32; 2],
}

/// Per-frame state needed by [`PresentDamage`] to decide whether a whole-drawn surface (such as a
/// transparent Wayland layer-shell overlay) can present only changed rectangles.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) struct PresentInput {
    pub(crate) size: (u32, u32),
    pub(crate) swap: u64,
    pub(crate) fade_stops: [f32; 2],
    pub(crate) atlas: GlyphAtlas,
    /// True only when this frame's pixels are described by its instances alone (not prewarm,
    /// no alpha pass, no dirty image pages, no compositor, and `Renderer::redraws_in_place(false)`).
    pub(crate) instances_only: bool,
}

/// Present-only damage planner for Wayland layer-shell overlays whose swap chain advertises
/// `VK_KHR_incremental_present`. Frames are still drawn whole; this compares each presented frame
/// against the last presented frame whose pixels were described purely by its instances.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) struct PresentDamage {
    last: Vec<Instance>,
    shape: Option<PresentShape>,
    atlas_rasterized: u64,
    scratch: Scratch,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        test,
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
    pub(crate) fn plan_and_commit(
        &mut self,
        instances: &[Instance],
        input: PresentInput,
    ) -> Option<Vec<[i32; 4]>> {
        self.plan_and_commit_with(instances, input, whole_frames())
    }

    pub(crate) fn plan_and_commit_with(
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
    pub(crate) fn reset(&mut self) {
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
pub(crate) fn overlay_present_damage(
    is_layer: bool,
    surface_presents_rects: bool,
) -> Option<PresentDamage> {
    overlay_present_damage_with(is_layer, surface_presents_rects, whole_frames())
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        test,
        all(unix, not(target_vendor = "apple"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) fn overlay_present_damage_with(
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
#[allow(unsafe_code)]
pub(crate) mod vulkan_present {
    // Unused when the vendored wgpu-hal's inherent methods take the call.
    #[allow(unused_imports)]
    use without_patch::PresentRects as _;

    mod without_patch {
        #[allow(dead_code)]
        pub(super) trait PresentRects {
            fn presents_rects(&self) -> bool {
                false
            }
            fn set_present_rects(&self, _rects: &[[i32; 4]]) {}
        }

        impl PresentRects for rune_gpu::hal::vulkan::Surface {}
    }

    pub(crate) fn presents_rects(surface: &rune_gpu::Surface<'_>) -> bool {
        // SAFETY: borrows the Vulkan HAL surface handle only to query swapchain support.
        unsafe { surface.as_hal::<rune_gpu::hal::api::Vulkan>() }.is_some_and(|hal| {
            let hal: &rune_gpu::hal::vulkan::Surface = &hal;
            hal.presents_rects()
        })
    }

    pub(crate) fn set_present_rects(surface: &rune_gpu::Surface<'_>, rects: &[[i32; 4]]) {
        // SAFETY: borrows the Vulkan HAL surface handle only to stage dirty rects for the next present.
        if let Some(hal) = unsafe { surface.as_hal::<rune_gpu::hal::api::Vulkan>() } {
            let hal: &rune_gpu::hal::vulkan::Surface = &hal;
            hal.set_present_rects(rects);
        }
    }
}

/// Bridge into the vendored `wgpu-hal` DX12 swap-chain back-buffer count hook
/// (`wgpu_hal::dx12::Surface::buffer_count`), using the `without_patch` trait fallback so
/// downstream workspaces without `[patch.crates-io]` still compile and fail closed to `Whole`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod dx12_copy_ring {
    // Unused when the vendored wgpu-hal's inherent `buffer_count` takes the call.
    #[allow(unused_imports)]
    use without_patch::BufferCount as _;

    mod without_patch {
        #[allow(dead_code)]
        pub(super) trait BufferCount {
            fn buffer_count(&self) -> Option<u32> {
                None
            }
        }

        impl BufferCount for rune_gpu::hal::dx12::Surface {}
    }

    pub(super) fn buffer_count(surface: &rune_gpu::Surface<'_>) -> Option<u8> {
        // SAFETY: borrows the DX12 HAL surface handle only to read the swap-chain buffer count.
        let count = unsafe { surface.as_hal::<rune_gpu::hal::api::Dx12>() }.and_then(|hal| {
            let hal: &rune_gpu::hal::dx12::Surface = &hal;
            hal.buffer_count()
        })?;
        u8::try_from(count).ok().filter(|&n| n >= 2)
    }
}

/// Whether `present_mode` preserves DX12 `FLIP_SEQUENTIAL` back-buffer ring history across flips.
///
/// Opt-in `Mailbox`, `Immediate`, `AutoNoVsync`, and `FifoRelaxed` can drop, replace, or tear-flip
/// queued back buffers out of ring order, so partial-damage copy-ring restores must fail closed to
/// [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
#[inline]
pub(crate) const fn copy_ring_present_mode_eligible(present_mode: rune_gpu::PresentMode) -> bool {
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
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
#[inline]
pub(crate) const fn copy_ring_target_with_count_and_pacing(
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

/// Pure core of [`copy_ring_target`] given an already-queried swap-chain `buffer_count`.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline]
pub(crate) const fn copy_ring_target_with_count(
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
pub(crate) fn copy_ring_target_with_pacing(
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
pub(crate) fn copy_ring_target_with_pacing(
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
pub(crate) fn copy_ring_target(
    surface: Option<&rune_gpu::Surface<'_>>,
    swap_generation: u64,
    present_mode: rune_gpu::PresentMode,
    eligible: bool,
) -> crate::render::CopyRingTarget {
    copy_ring_target_with_pacing(surface, swap_generation, present_mode, eligible, false)
}

/// `RUNE_WHOLE_FRAMES=1`: every frame draws and presents whole, to check partial frames against.
pub(crate) fn whole_frames() -> bool {
    static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WHOLE.get_or_init(|| parse_whole_frames(std::env::var_os("RUNE_WHOLE_FRAMES").as_deref()))
}

fn parse_whole_frames(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| v == "1")
}

#[cfg(test)]
#[path = "damage_fast_bail_tests.rs"]
mod fast_bail_tests;
#[cfg(test)]
#[path = "damage_fast_diff_tests.rs"]
mod fast_diff_tests;
#[cfg(test)]
#[path = "damage/flat_rect_tests.rs"]
mod flat_rect_tests;
#[cfg(test)]
#[path = "damage_occlude_tests.rs"]
mod occlude_tests;
#[cfg(test)]
mod primitive_clusters_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "damage/scroll_tests.rs"]
mod scroll_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "damage/scroll_horizontal_tests.rs"]
mod scroll_horizontal_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "damage/scroll_nested_tests.rs"]
mod scroll_nested_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "damage/bimodal_slide_tests.rs"]
mod bimodal_slide_tests;
#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
