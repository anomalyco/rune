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
    Scratch, add, area_u64, bounds, bounds_from_quad, changed_with_occlude_inline, checked_bounds,
    clip_bounds, cluster_many, intersect_rect, join,
};
#[cfg(test)]
use diff::{changed, changed_general, changed_with_prefix, middle_union};

/// Above this share of the window, a frame draws all of it.
const MOST: f32 = 0.6;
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
    scratch: Scratch,
    #[cfg(not(target_arch = "wasm32"))]
    scroll: scroll::ScrollScratch,
    /// Per-surface policy forcing whole-frame redraws (`App::whole_frames`, `WindowSpec::whole_frames`,
    /// `SharedWindowSpec::whole_frames`, `WebIsland::whole_frames`), overridden at runtime by
    /// `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES`.
    force_whole: bool,
    /// The last change seen, however much was drawn (frame-profile).
    #[cfg_attr(not(feature = "frame-profile"), allow(dead_code))]
    pub(crate) seen: Option<[u32; 4]>,
}

impl Damage {
    /// Creates a damage planner configured to always draw whole frames when `force_whole` is
    /// `true` (overridden at runtime by `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES`).
    pub(crate) fn with_whole_frames(force_whole: bool) -> Self {
        Self { force_whole, ..Self::default() }
    }

    /// Updates whether this surface forces whole-frame draws (overridden at runtime by
    /// `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn set_whole_frames(&mut self, force_whole: bool) {
        self.force_whole = force_whole;
    }

    /// Whether this surface currently forces whole-frame draws after applying any
    /// `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES` runtime override.
    #[inline]
    pub(crate) fn effective_whole_frames(&self) -> bool {
        self.effective_whole_frames_with_override(resolve_whole_frames_override())
    }

    #[inline]
    pub(crate) fn effective_whole_frames_with_override(&self, runtime_override: Option<bool>) -> bool {
        runtime_override.unwrap_or(self.force_whole)
    }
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
    let (area, why, seen) =
        classify_changed_from_inline(last, instances, size, atlas, prev_rasterized, scratch, 0);
    (area.into_area(), why, seen)
}

fn classify_changed_from_inline(
    last: &[Instance],
    instances: &[Instance],
    size: (u32, u32),
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    scratch: &mut Scratch,
    skip_prefix: usize,
) -> (InlineArea, &'static str, Option<[u32; 4]>) {
    let inplace_atlas_overwrite = atlas.dirty_rows && atlas.rasterized == prev_rasterized;
    let (now, raw_unchanged) = changed_with_occlude_inline(
        last,
        instances,
        size,
        scratch,
        !inplace_atlas_overwrite,
        skip_prefix,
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
            if r.iter().map(|r| area_u64(*r)).sum::<u64>() as f32
                > MOST * (u64::from(size.0) * u64::from(size.1)) as f32 =>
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

        impl PresentRects for wgpu::hal::vulkan::Surface {}
    }

    pub(crate) fn presents_rects(surface: &wgpu::Surface<'_>) -> bool {
        // SAFETY: borrows the Vulkan HAL surface handle only to query swapchain support.
        unsafe { surface.as_hal::<wgpu::hal::api::Vulkan>() }.is_some_and(|hal| {
            let hal: &wgpu::hal::vulkan::Surface = &hal;
            hal.presents_rects()
        })
    }

    pub(crate) fn set_present_rects(surface: &wgpu::Surface<'_>, rects: &[[i32; 4]]) {
        // SAFETY: borrows the Vulkan HAL surface handle only to stage dirty rects for the next present.
        if let Some(hal) = unsafe { surface.as_hal::<wgpu::hal::api::Vulkan>() } {
            let hal: &wgpu::hal::vulkan::Surface = &hal;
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

        impl BufferCount for wgpu::hal::dx12::Surface {}
    }

    pub(super) fn buffer_count(surface: &wgpu::Surface<'_>) -> Option<u8> {
        // SAFETY: borrows the DX12 HAL surface handle only to read the swap-chain buffer count.
        let count = unsafe { surface.as_hal::<wgpu::hal::api::Dx12>() }.and_then(|hal| {
            let hal: &wgpu::hal::dx12::Surface = &hal;
            hal.buffer_count()
        })?;
        u8::try_from(count).ok().filter(|&n| n >= 2)
    }
}

/// Resolves the fail-closed [`crate::render::CopyRingTarget`] for one window frame.
///
/// Only Windows DX12 `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` swap chains (with a patched `wgpu-hal`
/// reporting `buffer_count >= 2`) guarantee back-buffer content preservation across flips; all
/// other backends, unpatched builds, and ineligible frames return `NonPreserving`.
#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn copy_ring_target(
    surface: Option<&wgpu::Surface<'_>>,
    swap_generation: u64,
    eligible: bool,
) -> crate::render::CopyRingTarget {
    if eligible
        && swap_generation != 0
        && let Some(surface) = surface
        && let Some(buffer_count) = dx12_copy_ring::buffer_count(surface)
    {
        return crate::render::CopyRingTarget::Preserving {
            generation: swap_generation,
            buffer_count,
        };
    }
    crate::render::CopyRingTarget::NonPreserving
}

/// Resolves the fail-closed [`crate::render::CopyRingTarget`] for one window frame.
#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn copy_ring_target(
    _surface: Option<&wgpu::Surface<'_>>,
    _swap_generation: u64,
    _eligible: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Parses a string value for `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES`.
///
/// `"1"` / `"true"` / `"on"` / `"yes"` -> `Some(true)`; `"0"` / `"false"` / `"off"` / `"no"` ->
/// `Some(false)`; empty or unrecognized values return `None` so the surface policy stands.
pub(crate) fn parse_whole_frames_str(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed == "1"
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

#[cfg(any(not(target_arch = "wasm32"), test))]
fn parse_whole_frames_os(val: Option<&std::ffi::OsStr>) -> Option<bool> {
    val.and_then(|v| v.to_str()).and_then(parse_whole_frames_str)
}

/// Resolves the runtime `RUNE_WHOLE_FRAMES` (native) or `globalThis.RUNE_WHOLE_FRAMES` (web)
/// override, returning `None` when unset so per-surface [`crate::App::whole_frames`] / [`crate::WebIsland::whole_frames`]
/// policy applies.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_whole_frames_override() -> Option<bool> {
    static WHOLE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *WHOLE.get_or_init(|| parse_whole_frames_os(std::env::var_os("RUNE_WHOLE_FRAMES").as_deref()))
}

/// Resolves the runtime `globalThis.RUNE_WHOLE_FRAMES` override on web (`true` / `"1"` ->
/// `Some(true)`, `false` / `"0"` / `"false"` / `"off"` -> `Some(false)`, undefined / null -> `None`).
#[cfg(target_arch = "wasm32")]
pub(crate) fn resolve_whole_frames_override() -> Option<bool> {
    let val = js_sys::Reflect::get(&js_sys::global(), &"RUNE_WHOLE_FRAMES".into()).ok()?;
    if val.is_undefined() || val.is_null() {
        return None;
    }
    if let Some(b) = val.as_bool() {
        return Some(b);
    }
    if let Some(n) = val.as_f64() {
        return Some(n != 0.0 && !n.is_nan());
    }
    if let Some(s) = val.as_string() {
        return parse_whole_frames_str(&s);
    }
    Some(val.is_truthy())
}

/// `RUNE_WHOLE_FRAMES=1`: every frame draws and presents whole, to check partial frames against.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn whole_frames() -> bool {
    resolve_whole_frames_override().unwrap_or(false)
}

#[cfg(test)]
fn parse_whole_frames(val: Option<&std::ffi::OsStr>) -> bool {
    parse_whole_frames_os(val).unwrap_or(false)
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
#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "damage/whole_frames_tests.rs"]
mod whole_frames_tests;
