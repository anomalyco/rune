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

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::pixels::DirtyAtlasRect;
use crate::render::{INSTANCE_WORDS, Instance, Kind};

mod images;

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
    scratch: Scratch,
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

/// What a frame draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Everything, and why.
    All(&'static str),
    /// Redraw `draw` (`[x, y, width, height]` each), present `present` (`[x0, y0, x1, y1]` each).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Part { draw: Vec<[u32; 4]>, present: Vec<[i32; 4]> },
}

/// Outcome of [`Damage::plan_with_images`]: the damage [`Plan`] plus the smallest `KIND_IMAGE`
/// instance index whose atlas texels updated in place, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImagePlan {
    pub(crate) plan: Plan,
    pub(crate) first_dirty_image: Option<usize>,
}

impl Damage {
    /// Whether a loop-only frame (`Renderer::arm_loop` / `Renderer::arm_cycle`) may patch only
    /// `patched` instead of going through `plan`: the swap chain, size and clear colour still
    /// match, the glyph atlas has had no eviction, new rasterization or pending GPU fill since
    /// the last frame, and if CPU glyph rows are dirty (an animated icon's in-place slot write),
    /// at least one patched instance's bytes differ from the last frame's.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn can_patch_loop(
        &self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        patched: &[u32],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
    ) -> Result<(), &'static str> {
        self.can_patch_loop_with(prev, instances, patched, size, clear, swap, atlas, whole_frames())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn can_patch_loop_with(
        &self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        patched: &[u32],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        whole_frames: bool,
    ) -> Result<(), &'static str> {
        if whole_frames {
            return Err("whole frames");
        }
        if !self.current(size, clear, swap) {
            return Err("a new swap chain");
        }
        let Some(last) = prev else { return Err("no previous frame"); };
        if !self.shape.is_some_and(|s| s.atlas_resets == atlas.resets)
            || self.atlas_rasterized != atlas.rasterized
            || atlas.pending_fills
        {
            return Err("glyph atlas");
        }
        if atlas.dirty_rows && !any_patched_differs(last, instances, patched) {
            return Err("glyph atlas");
        }
        Ok(())
    }

    /// The frame about to draw `instances` into a `size` target cleared to `clear`, on swap chain
    /// `swap`, with glyph atlas state `atlas`; `in_place` when nothing but its instances draws there.
    /// `prev` is the previously uploaded UI frame (`Renderer::last_instances`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        in_place: bool,
    ) -> Plan {
        self.plan_with(prev, instances, size, clear, swap, atlas, in_place, whole_frames())
    }

    /// Like [`Self::plan`], also incorporating in-place `DirtyAtlasRect` updates so same-slot
    /// `Pixels` updates damage only the affected `KIND_IMAGE` rects (or sub-rects) instead of
    /// redrawing the whole window.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn plan_with_images(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        in_place: bool,
        dirty_images: &[DirtyAtlasRect],
    ) -> ImagePlan {
        self.plan_with_images_and_whole(prev, instances, size, clear, swap, atlas, in_place, whole_frames(), dirty_images)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_with(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        in_place: bool,
        whole_frames: bool,
    ) -> Plan {
        self.plan_with_images_and_whole(prev, instances, size, clear, swap, atlas, in_place, whole_frames, &[]).plan
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_with_images_and_whole(
        &mut self,
        prev: Option<&[Instance]>,
        instances: &[Instance],
        size: (u32, u32),
        clear: [f32; 4],
        swap: u64,
        atlas: GlyphAtlas,
        in_place: bool,
        whole_frames: bool,
        dirty_images: &[DirtyAtlasRect],
    ) -> ImagePlan {
        if size.0 == 0 || size.1 == 0 {
            self.shape = None;
            return ImagePlan { plan: Plan::All("empty"), first_dirty_image: None };
        }
        let shape = Shape { size, clear, swap, atlas_resets: atlas.resets };
        let prev_shape = self.shape;
        let prev_rasterized = self.atlas_rasterized;
        // Pending GPU fills with no new rasterizations mean existing glyph slots were queued for
        // refill (e.g. `rows_uploaded` or `refill_gpu_masks`) while their instance bytes stay put.
        let glyph_refill = atlas.pending_fills && atlas.rasterized == prev_rasterized;
        let mut first_dirty_image = None;
        let (now, why) = match (
            in_place && !whole_frames,
            crate::render::supports_clear(clear),
            prev_shape.is_some_and(|s| s.size == size && s.clear == clear && s.swap == swap),
            prev_shape.is_some_and(|s| s.atlas_resets == atlas.resets),
            !glyph_refill,
            prev,
        ) {
            (false, _, _, _, _, _) => (Area::All, if whole_frames { "whole frames" } else { "not in place" }),
            (_, false, _, _, _, _) => (Area::All, "translucent clear"),
            (_, _, false, _, _, _) => (Area::All, "new size, colour or swap chain"),
            (_, _, _, false, _, _) => (Area::All, "glyph atlas reset"),
            (_, _, _, _, false, _) => (Area::All, "glyph atlas fill"),
            (_, _, _, _, _, None) => (Area::All, "no previous frame"),
            (_, _, _, _, _, Some(last)) => {
                let (now, why, mut seen) = classify_changed(last, instances, size, atlas, prev_rasterized, &mut self.scratch);
                let (now, why) = match now {
                    Area::Rects(existing) if !dirty_images.is_empty() => {
                        match images::collect_image_damage(instances, dirty_images, size, &mut self.scratch.clip_stack) {
                            images::ImageDamage::Whole => { seen = None; (Area::All, "image") }
                            images::ImageDamage::None => (Area::Rects(existing), why),
                            images::ImageDamage::Rects { rects, first_idx } => {
                                first_dirty_image = Some(first_idx);
                                images::merge_image_rects(existing, rects, size, &mut seen)
                            }
                        }
                    }
                    other => (other, why),
                };
                self.seen = seen;
                (now, why)
            }
        };
        self.shape = Some(shape);
        self.atlas_rasterized = atlas.rasterized;
        let plan = match now {
            Area::All | Area::Many => Plan::All(why),
            // Nothing changed: one pixel keeps the present, which DWM/Wayland composes again as is.
            Area::Rects(r) if r.is_empty() => Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] },
            Area::Rects(r) => Plan::Part {
                draw: r.iter().map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]]).collect(),
                present: r.iter().map(|r| r.map(|v| v as i32)).collect(),
            },
        };
        ImagePlan { plan, first_dirty_image }
    }

    /// A new swap chain: the next frame draws whole.
    pub(crate) fn reset(&mut self) { self.shape = None; }

    /// The last frame drew into swap chain `swap` at this size and clear colour: a frame may draw
    /// and present only part of it. False after `reset` or a configure (a new swap chain), so its
    /// first frame, loop-only or not, goes through `plan` and draws whole.
    pub(crate) fn current(&self, size: (u32, u32), clear: [f32; 4], swap: u64) -> bool {
        self.shape.is_some_and(|s| s.size == size && s.clear == clear && s.swap == swap)
    }
}
fn any_patched_differs(last: &[Instance], instances: &[Instance], patched: &[u32]) -> bool {
    last.len() == instances.len()
        && patched.iter().any(|&i| {
            let idx = i as usize;
            idx < instances.len() && bytemuck::bytes_of(&last[idx]) != bytemuck::bytes_of(&instances[idx])
        })
}

fn classify_changed(
    last: &[Instance],
    instances: &[Instance],
    size: (u32, u32),
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    scratch: &mut Scratch,
) -> (Area, &'static str, Option<[u32; 4]>) {
    let now = changed(last, instances, size, scratch);
    let seen = match &now { Area::Rects(r) => r.iter().copied().reduce(join), Area::All | Area::Many => None };
    let (out, why) = match now {
        Area::Rects(r) if r.is_empty() && (atlas.dirty_rows || atlas.pending_fills || atlas.rasterized != prev_rasterized) => {
            (Area::All, "glyph atlas")
        }
        Area::Rects(r) if r.iter().map(|r| area_u64(*r)).sum::<u64>() as f32 > MOST * (u64::from(size.0) * u64::from(size.1)) as f32 => {
            (Area::All, "most of it changed")
        }
        Area::All => (Area::All, "reordered"),
        Area::Many => (Area::All, "many changed"),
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
#[cfg_attr(not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))), allow(dead_code))]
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
#[cfg_attr(not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))), allow(dead_code))]
pub(crate) struct PresentDamage {
    last: Vec<Instance>,
    shape: Option<PresentShape>,
    atlas_rasterized: u64,
    scratch: Scratch,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))), allow(dead_code))]
impl PresentDamage {
    /// Plans the dirty rectangles (`[left, top, right, bottom]` each) for the frame about to
    /// present and records it as the new presented baseline. Returns `None` for a whole present.
    #[cfg_attr(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))), allow(dead_code))]
    pub(crate) fn plan_and_commit(&mut self, instances: &[Instance], input: PresentInput) -> Option<Vec<[i32; 4]>> {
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
        let fade_bits = |v: f32| if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() };
        let shape = PresentShape {
            size: input.size,
            swap: input.swap,
            atlas_resets: input.atlas.resets,
            fade_stops: [fade_bits(input.fade_stops[0]), fade_bits(input.fade_stops[1])],
        };
        let prev_shape = self.shape;
        let prev_rasterized = self.atlas_rasterized;
        let glyph_refill = input.atlas.pending_fills && input.atlas.rasterized == prev_rasterized;
        let now = if prev_shape.is_some_and(|s| s == shape) && !glyph_refill {
            classify_changed(&self.last, instances, input.size, input.atlas, prev_rasterized, &mut self.scratch).0
        } else {
            Area::All
        };
        self.last.clear();
        self.last.extend_from_slice(instances);
        self.shape = Some(shape);
        self.atlas_rasterized = input.atlas.rasterized;
        match now {
            Area::All | Area::Many => None,
            // Nothing changed: one pixel keeps the present narrow instead of an empty whole-frame hint.
            Area::Rects(r) if r.is_empty() => Some(vec![[0, 0, 1, 1]]),
            Area::Rects(r) => Some(r.iter().map(|r| r.map(|v| v as i32)).collect()),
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
#[cfg_attr(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))), allow(dead_code))]
pub(crate) fn overlay_present_damage(is_layer: bool, surface_presents_rects: bool) -> Option<PresentDamage> {
    overlay_present_damage_with(is_layer, surface_presents_rects, whole_frames())
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))), allow(dead_code))]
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
            fn presents_rects(&self) -> bool { false }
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

/// `RUNE_WHOLE_FRAMES=1`: every frame draws and presents whole, to check partial frames against.
pub(crate) fn whole_frames() -> bool {
    static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WHOLE.get_or_init(|| parse_whole_frames(std::env::var_os("RUNE_WHOLE_FRAMES").as_deref()))
}

fn parse_whole_frames(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| v == "1")
}

type Counts = HashMap<u64, (i32, usize), BuildHasherDefault<Hashed>>;

/// The map's keys are hashes already, mixed once more: FNV's multiply carries only upward, so its
/// low bits, which pick the bucket, come from the words' low bits alone, and most instances share
/// those (whole-pixel rects and clips). Unmixed, a scrolled list's thousands of instances fell in
/// a few long probe chains.
#[derive(Default)]
struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, _: &[u8]) { unreachable!("keys are u64") }
    fn write_u64(&mut self, v: u64) {
        // MurmurHash3's 64-bit finaliser.
        let mut h = v ^ (v >> 33);
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        self.0 = h ^ (h >> 33);
    }
}

/// FNV-1a over an instance's 32 words: a few ns, against SipHash's ~100.
fn hash(i: &Instance) -> u64 {
    bytemuck::cast_ref::<Instance, [u32; INSTANCE_WORDS]>(i).iter().fold(0xcbf2_9ce4_8422_2325u64, |h, w| (h ^ u64::from(*w)).wrapping_mul(0x0100_0000_01b3))
}

/// What differs between `old` and `new`.
/// What `changed` keeps between frames so it allocates nothing.
#[derive(Default)]
pub(super) struct Scratch {
    old: Vec<u64>,
    new: Vec<u64>,
    counts: Counts,
    each: Vec<[u32; 4]>,
    old_layers: Vec<u64>,
    new_layers: Vec<u64>,
    clip_stack: Vec<[u32; 4]>,
    small_frames: u8,
    small_peak: usize,
}

impl Scratch {
    /// Shrinks sparse scratch buffers after `SCRATCH_SHRINK_FRAMES` consecutive frames whose peak
    /// usage stays below a quarter of current capacity (above `SCRATCH_MIN_CAP`). Targeting
    /// `max(2 * peak, SCRATCH_MIN_CAP / 2)` keeps hashbrown's rounded bucket capacity at or below
    /// `max(4 * peak, SCRATCH_MIN_CAP)` so steady-state frames do not thrash `shrink_to`.
    fn record_usage(&mut self, used: usize) {
        let limit = used.saturating_mul(4).max(SCRATCH_MIN_CAP);
        let max_cap = self.counts.capacity()
            .max(self.old.capacity())
            .max(self.new.capacity())
            .max(self.each.capacity());
        if max_cap <= limit {
            self.small_frames = 0;
            self.small_peak = 0;
            return;
        }
        self.small_peak = self.small_peak.max(used);
        self.small_frames += 1;
        if self.small_frames >= SCRATCH_SHRINK_FRAMES {
            let target = self.small_peak.saturating_mul(2).max(SCRATCH_MIN_CAP / 2);
            self.counts.clear();
            self.counts.shrink_to(target);
            self.old.clear();
            self.old.shrink_to(target);
            self.new.clear();
            self.new.shrink_to(target);
            self.each.clear();
            self.each.shrink_to(target);
            self.small_frames = 0;
            self.small_peak = 0;
        }
    }
}

fn push_old(inst: &Instance, idx: usize, s: &mut Scratch, has_layer: &mut bool, matched: &mut usize, added: &mut usize) {
    if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) { *has_layer = true; }
    let h = hash(inst);
    s.old.push(h);
    let entry = s.counts.entry(h).or_insert((0, idx));
    if entry.0 < 0 {
        *added -= 1;
        *matched += 1;
    } else if entry.0 == 0 {
        entry.1 = idx;
    }
    entry.0 += 1;
}

fn changed(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> Area {
    let (area, used) = changed_inner(old_full, new_full, size, s);
    s.record_usage(used);
    area
}

fn changed_inner(old_full: &[Instance], new_full: &[Instance], size: (u32, u32), s: &mut Scratch) -> (Area, usize) {
    fn bytes(i: &Instance) -> &[u8] { bytemuck::bytes_of(i) }
    let start = old_full.iter().zip(new_full).take_while(|(a, b)| bytes(a) == bytes(b)).count();
    let end = old_full[start..].iter().rev().zip(new_full[start..].iter().rev()).take_while(|(a, b)| bytes(a) == bytes(b)).count();
    let (old, new) = (&old_full[start..old_full.len() - end], &new_full[start..new_full.len() - end]);
    if old.is_empty() && new.is_empty() {
        return (Area::Rects(Vec::new()), 0);
    }
    // Pigeonhole fast bail: adding or removing > MANY instances skips all hashing and map clears.
    if old.len().abs_diff(new.len()) > MANY {
        return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::Many), 0);
    }
    // Conservation (`removed - added == old.len() - new.len()`): crossing `max_added` guarantees
    // either `added > MANY` or `removed > MANY`.
    let max_added = MANY - old.len().saturating_sub(new.len());
    // Per distinct instance: how many more the old list has than the new, and one index for it.
    // Stream `old` only up to `matched + MANY + 1` while lazily hashing `new`: any un-reordered
    // match with `removed <= MANY` sits within that prefix, so disjoint swaps or scrolls bail
    // after ~`MANY + 1` hashes per side instead of hashing both full slices.
    s.counts.clear();
    s.old.clear();
    s.new.clear();
    let (mut old_next, mut matched, mut added) = (0usize, 0usize, 0usize);
    let mut has_layer = false;
    for (i, inst) in new.iter().enumerate() {
        while old_next < matched.saturating_add(MANY + 1).min(old.len()) {
            push_old(&old[old_next], old_next, s, &mut has_layer, &mut matched, &mut added);
            old_next += 1;
        }
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) { has_layer = true; }
        let h = hash(inst);
        if let Some(entry) = s.counts.get_mut(&h) {
            if entry.0 > 0 {
                matched += 1;
                entry.0 -= 1;
            } else {
                added += 1;
                if added > max_added {
                    let used = s.counts.len().max(s.old.len()).max(s.new.len());
                    return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::Many), used);
                }
                if entry.0 == 0 { entry.1 = old.len() + i; }
                entry.0 -= 1;
            }
        } else {
            added += 1;
            if added > max_added {
                let used = s.counts.len().max(s.old.len()).max(s.new.len());
                return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::Many), used);
            }
            s.counts.insert(h, (-1, old.len() + i));
        }
        s.new.push(h);
    }
    while old_next < old.len() {
        push_old(&old[old_next], old_next, s, &mut has_layer, &mut matched, &mut added);
        old_next += 1;
    }
    let hash_used = s.counts.len().max(s.old.len()).max(s.new.len());
    // The instances both lists have, in order: if reordered, bound the differing middle slice as
    // a single union rectangle when safe and within `MOST`.
    let counts = &s.counts;
    s.each.clear();
    if !has_layer {
        let mut j = 0;
        for &h in &s.old {
            if counts[&h].0 != 0 { continue; }
            if j < s.new.len() && s.new[j] == h { j += 1; continue; }
            while j < s.new.len() && counts[&s.new[j]].0 != 0 { j += 1; }
            if j >= s.new.len() || s.new[j] != h {
                return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::All), hash_used);
            }
            j += 1;
        }
        if s.new[j..].iter().any(|h| counts[h].0 == 0) {
            return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::All), hash_used);
        }
    } else {
        s.old_layers.clear();
        s.new_layers.clear();
        let (mut old_base, mut new_base) = (0i32, 0i32);
        let mut j = 0;
        for (i, &h) in s.old.iter().enumerate() {
            if counts[&h].0 != 0 {
                step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
                continue;
            }
            while j < s.new.len() && counts[&s.new[j]].0 != 0 {
                step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
                j += 1;
            }
            if j >= s.new.len() || s.new[j] != h {
                return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::All), hash_used.max(s.each.len()));
            }
            if (old_base != new_base || s.old_layers != s.new_layers)
                && let Some(r) = bounds(&old[i], size)
            {
                s.each.push(r);
            }
            step_layer_stack(&old[i], h, &mut old_base, &mut s.old_layers);
            step_layer_stack(&new[j], s.new[j], &mut new_base, &mut s.new_layers);
            j += 1;
        }
        for (k, &h) in s.new[j..].iter().enumerate() {
            if counts[&h].0 == 0 {
                return (middle_union(old_full, new_full, start, end, size, &mut s.clip_stack, Area::All), hash_used.max(s.each.len()));
            }
            step_layer_stack(&new[j + k], h, &mut new_base, &mut s.new_layers);
        }
        if old_base != new_base
            || (s.old_layers != s.new_layers
                && s.old_layers.iter().all(|h| counts[h].0 == 0)
                && s.new_layers.iter().all(|h| counts[h].0 == 0))
        {
            return (Area::All, hash_used.max(s.each.len()));
        }
    }
    // In reading order, so neighbours gather before rectangles run out.
    s.each.extend(counts.values().filter(|(n, _)| *n != 0).filter_map(|(_, at)| {
        let inst = if *at < old.len() { &old[*at] } else { &new[*at - old.len()] };
        if inst.kind() == Some(Kind::Layer) { return None; }
        bounds(inst, size)
    }));
    // A changed group marker composites its entire scope (including shadows, overflowing children,
    // and nested groups), which may extend past the trimmed middle slice into the common suffix.
    if has_layer
        && (!expand_changed_layers(old_full, start, &s.old, counts, size, &mut s.clip_stack, &mut s.each)
            || !expand_changed_layers(new_full, start, &s.new, counts, size, &mut s.clip_stack, &mut s.each))
    {
        return (Area::All, hash_used.max(s.each.len()));
    }
    let used = hash_used.max(s.each.len());
    // Past 256 changed rects, bin linearly into a coarse spatial grid and merge nearest clusters
    // into at most `RECTS` rectangles instead of sorting every rect or folding distant panes into
    // one window-spanning box that falsely trips `MOST`.
    if s.each.len() > 256 {
        return (Area::Rects(cluster_many(&s.each, size)), used);
    }
    s.each.sort_unstable_by_key(|r| (r[1], r[0]));
    let mut rects = Vec::new();
    for r in s.each.iter().copied() { add(&mut rects, r); }
    (Area::Rects(rects), used)
}

#[derive(Clone, Copy)]
struct UnionCtx { size: (u32, u32), prefix_clip: Option<[u32; 4]>, max_area: f32 }

enum MiddleStep { Done(usize), Most, Unsafe }

/// Pointwise `Kind::Layer` check (no blur, rotation, or custom element shader; `params[3]` is
/// `0.0` plain or `1.0` `El::cache`).
fn layer_is_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite() && inst.params[2] <= 0.0 && inst.border[1] == 0.0 && (inst.params[3] == 0.0 || inst.params[3] == 1.0)
}

/// Validates open `Kind::Layer` scopes in `prefix` and returns their intersected clip, or `None`
/// if an unclosed prefix layer is non-pointwise, has a `NaN` clip, or pops past depth zero.
fn prefix_layer_clip(prefix: &[Instance], size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>) -> Option<Option<[u32; 4]>> {
    clip_stack.clear();
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && (!layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan())) {
                    unsafe_depth = Some(clip_stack.len());
                }
                let clip = clip_bounds(inst.clip, size);
                clip_stack.push(clip_stack.last().map_or(clip, |&p| intersect_rect(p, clip).unwrap_or([0; 4])));
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop()?;
                if unsafe_depth == Some(clip_stack.len()) { unsafe_depth = None; }
            }
            _ => {}
        }
    }
    unsafe_depth.is_none().then(|| clip_stack.last().copied())
}

/// Walks `full[start..slice_end]` and any suffix tail needed to close layers opened in that slice.
fn accumulate_slice_union(
    full: &[Instance], start: usize, slice_end: usize, ctx: UnionCtx,
    clip_stack: &mut Vec<[u32; 4]>, acc: &mut Option<[u32; 4]>,
) -> MiddleStep {
    clip_stack.clear();
    let mut k = start;
    while k < slice_end || !clip_stack.is_empty() {
        let Some(inst) = full.get(k) else { return MiddleStep::Unsafe; };
        let active_clip = clip_stack.last().copied().or(ctx.prefix_clip);
        let clip_for_inst = match inst.kind() {
            Some(Kind::Layer) => {
                if !layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan()) { return MiddleStep::Unsafe; }
                let layer_clip = clip_bounds(inst.clip, ctx.size);
                let next = active_clip.map_or(layer_clip, |p| intersect_rect(p, layer_clip).unwrap_or([0; 4]));
                clip_stack.push(next);
                Some(next)
            }
            Some(Kind::LayerEnd) => {
                if clip_stack.pop().is_none() { return MiddleStep::Unsafe; }
                k += 1;
                continue;
            }
            Some(Kind::Effect | Kind::BackdropBlur) | None => return MiddleStep::Unsafe,
            Some(_) => active_clip,
        };
        let Some(maybe_r) = checked_bounds(inst, ctx.size) else { return MiddleStep::Unsafe; };
        if let Some(r) = maybe_r.and_then(|r| clip_for_inst.map_or(Some(r), |c| intersect_rect(r, c))) {
            let u = acc.map_or(r, |a| join(a, r));
            if area_u64(u) as f32 > ctx.max_area { return MiddleStep::Most; }
            *acc = Some(u);
        }
        k += 1;
    }
    MiddleStep::Done(k - slice_end)
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, returning `Area::All` if unsafe or `fallback` if the union exceeds `MOST` of `size`.
fn middle_union(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>, fallback: Area,
) -> Area {
    let Some(prefix_clip) = prefix_layer_clip(&old_full[..start], size, clip_stack) else { return Area::All; };
    let ctx = UnionCtx { size, prefix_clip, max_area: MOST * (u64::from(size.0) * u64::from(size.1)) as f32 };
    let mut acc = None;
    let old_tail = match accumulate_slice_union(old_full, start, old_full.len() - end, ctx, clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    let new_tail = match accumulate_slice_union(new_full, start, new_full.len() - end, ctx, clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    if old_tail != new_tail { return Area::All; }
    Area::Rects(acc.into_iter().collect())
}

fn step_layer_stack(inst: &Instance, h: u64, base_depth: &mut i32, stack: &mut Vec<u64>) {
    match inst.kind() {
        Some(Kind::Layer) => stack.push(h),
        Some(Kind::LayerEnd) => *base_depth -= i32::from(stack.pop().is_none()),
        _ => {}
    }
}

/// Adds the clipped bounds of every instance inside each changed `Kind::Layer` scope in
/// `full[start..start + hashes.len()]`. Returns `false` if a changed layer is unclosed.
fn expand_changed_layers(
    full: &[Instance],
    start: usize,
    hashes: &[u64],
    counts: &Counts,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> bool {
    let mut i = 0;
    while i < hashes.len() {
        let idx = start + i;
        if full[idx].kind() == Some(Kind::Layer) && counts[&hashes[i]].0 != 0 {
            let Some(end_idx) = push_layer_scope_bounds(full, idx, size, clip_stack, each) else {
                return false;
            };
            // Everything inside `idx..=end_idx` (including any nested changed layers) is
            // already covered; jump past it so each instance is scanned at most once.
            i = (end_idx + 1).saturating_sub(start);
        } else {
            i += 1;
        }
    }
    true
}

/// Walks from `Kind::Layer` at `full[begin]` to its matching `Kind::LayerEnd`, pushing the
/// bounds of every instance in the scope intersected with the active layer clip stack.
/// Returns the index of the matching `Kind::LayerEnd`, or `None` if unclosed.
fn push_layer_scope_bounds(
    full: &[Instance],
    begin: usize,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> Option<usize> {
    clip_stack.clear();
    let outer_clip = clip_bounds(full[begin].clip, size);
    clip_stack.push(outer_clip);
    if let Some(r) = bounds(&full[begin], size).and_then(|r| intersect_rect(r, outer_clip)) {
        each.push(r);
    }
    for (k, inst) in full.iter().enumerate().skip(begin + 1) {
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent_clip = *clip_stack.last().unwrap();
                let next_clip = intersect_rect(parent_clip, clip_bounds(inst.clip, size)).unwrap_or([0; 4]);
                clip_stack.push(next_clip);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, next_clip)) {
                    each.push(r);
                }
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop();
                if clip_stack.is_empty() {
                    return Some(k);
                }
            }
            _ => {
                let active_clip = *clip_stack.last().unwrap();
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, active_clip)) {
                    each.push(r);
                }
            }
        }
    }
    None
}

/// Pixel bounds of a layer marker's clip rect (with the same 1 px margin as `bounds`),
/// or `[0; 4]` when empty.
fn clip_bounds(c: [f32; 4], size: (u32, u32)) -> [u32; 4] {
    let x0 = (c[0] - 1.0).floor().max(0.0).min(size.0 as f32);
    let y0 = (c[1] - 1.0).floor().max(0.0).min(size.1 as f32);
    let x1 = (c[2] + 1.0).ceil().max(0.0).min(size.0 as f32);
    let y1 = (c[3] + 1.0).ceil().max(0.0).min(size.1 as f32);
    if x1 > x0 && y1 > y0 { [x0 as u32, y0 as u32, x1 as u32, y1 as u32] } else { [0; 4] }
}

fn intersect_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}
fn push_near(rects: &mut Vec<[u32; 4]>, mut r: [u32; 4]) {
    while let Some(i) = rects.iter().position(|q| near(*q, r)) {
        r = join(rects.swap_remove(i), r);
    }
    rects.push(r);
}

/// Clusters more than 256 dirty rectangles into at most `RECTS` non-overlapping, non-`near` bounds
/// using an 8x8 spatial grid and minimum-waste greedy merging, returning a single union early when
/// the disjoint cluster area already exceeds `MOST` of `size`.
fn cluster_many(each: &[[u32; 4]], size: (u32, u32)) -> Vec<[u32; 4]> {
    const GRID: usize = 8;
    if size.0 == 0 || size.1 == 0 {
        return Vec::new();
    }
    let mut buckets: [Option<[u32; 4]>; GRID * GRID] = [None; GRID * GRID];
    let (w2, h2) = (u64::from(size.0) * 2, u64::from(size.1) * 2);
    for &r in each {
        let bx = (((u64::from(r[0]) + u64::from(r[2])) * GRID as u64) / w2).min((GRID - 1) as u64) as usize;
        let by = (((u64::from(r[1]) + u64::from(r[3])) * GRID as u64) / h2).min((GRID - 1) as u64) as usize;
        let slot = &mut buckets[by * GRID + bx];
        *slot = Some(slot.map_or(r, |b| join(b, r)));
    }
    let mut rects = Vec::with_capacity(RECTS.max(8));
    for b in buckets.into_iter().flatten() {
        push_near(&mut rects, b);
    }
    let max_area = MOST * (u64::from(size.0) * u64::from(size.1)) as f32;
    while rects.len() > RECTS {
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total as f32 > max_area {
            return rects.into_iter().reduce(join).into_iter().collect();
        }
        let mut best = (u64::MAX, 0usize, 1usize);
        for a in 0..rects.len() {
            let area_a = area_u64(rects[a]);
            for b in a + 1..rects.len() {
                let waste = area_u64(join(rects[a], rects[b]))
                    .saturating_sub(area_a)
                    .saturating_sub(area_u64(rects[b]));
                if waste < best.0 {
                    best = (waste, a, b);
                    if waste == 0 {
                        break;
                    }
                }
            }
        }
        let rb = rects.swap_remove(best.2);
        let ra = rects.swap_remove(best.1);
        push_near(&mut rects, join(ra, rb));
    }
    rects
}

/// Adds `r` to `rects`: into one it touches, or as its own until there are `RECTS`, then into
/// the one it grows least.
fn add(rects: &mut Vec<[u32; 4]>, r: [u32; 4]) {
    if let Some(i) = rects.iter().position(|q| near(*q, r)) {
        let merged = join(rects.swap_remove(i), r);
        return add(rects, merged);
    }
    if rects.len() < RECTS { rects.push(r); return; }
    let grow = |q: [u32; 4]| area_u64(join(q, r)) - area_u64(q);
    let i = (0..rects.len()).min_by_key(|&i| grow(rects[i])).unwrap_or(0);
    let merged = join(rects.swap_remove(i), r);
    add(rects, merged);
}

/// Whether two rectangles overlap or lie within 16 pixels of each other.
fn near(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] <= b[2] + 16 && b[0] <= a[2] + 16 && a[1] <= b[3] + 16 && b[1] <= a[3] + 16
}

fn join(a: [u32; 4], b: [u32; 4]) -> [u32; 4] { [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])] }

fn bounds_from_quad(x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4], size: (u32, u32)) -> Option<[u32; 4]> {
    if x1 <= x0 || y1 <= y0 { return None; }
    let (x0, y0) = ((x0.max(c[0]) - 1.0).floor().max(0.0), (y0.max(c[1]) - 1.0).floor().max(0.0));
    let (x1, y1) = ((x1.min(c[2]) + 1.0).ceil().min(size.0 as f32), (y1.min(c[3]) + 1.0).ceil().min(size.1 as f32));
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// The pixels an instance can touch: its quad as the shader grows it, inside its clip.
fn bounds(i: &Instance, size: (u32, u32)) -> Option<[u32; 4]> {
    let (x0, y0, x1, y1) = i.damage_quad_bounds()?;
    bounds_from_quad(x0, y0, x1, y1, i.clip, size)
}

/// Like [`bounds`], returning `None` when the clip or quad contains `NaN`.
fn checked_bounds(i: &Instance, size: (u32, u32)) -> Option<Option<[u32; 4]>> {
    if i.clip.iter().any(|v| v.is_nan()) { return None; }
    let Some((x0, y0, x1, y1)) = i.damage_quad_bounds() else { return Some(None); };
    if [x0, y0, x1, y1].iter().any(|v| v.is_nan()) { return None; }
    Some(bounds_from_quad(x0, y0, x1, y1, i.clip, size))
}

fn area_u64(r: [u32; 4]) -> u64 { u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]) }

#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "damage_fast_bail_tests.rs"]
mod fast_bail_tests;
