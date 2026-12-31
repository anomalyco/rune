//! Slot-mask helpers and on-demand Vulkan pinned-pipeline tracking.
//!
//! On hardware Vulkan (Linux/Android), each pinned pipeline reserves a driver-side allocation for
//! the lifetime of the device/format entry. Instead of compiling all [`PINNED_SLOTS`] pipelines
//! eagerly after Frame 1, [`PinnedDemand`] records which slots a renderer has actually prepared
//! and compiles only missing demanded slots on the background `rune-pinned-pipelines` worker while
//! the general uber pipeline draws them in the meantime. Explicit warmup calls before any
//! `prepare()` (such as `warm_and_flush_pipelines`) and `RUNE_PINNED=all` still request
//! [`ALL_SLOTS_MASK`].

use super::PINNED_SLOTS;
#[cfg(any(target_os = "android", target_os = "linux", test))]
use super::{
    PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_GRADIENT, PINNED_SLOT_IMAGE,
    PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_LAYER, PINNED_SLOT_LAYER_OPAQUE, PINNED_SLOT_RECT,
    PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE,
};
#[cfg(any(target_os = "android", target_os = "linux", test))]
use crate::draw::RunKind;

const _: () = assert!(PINNED_SLOTS <= 16);

/// Bitmask covering every runtime pinned-pipeline slot (`0..PINNED_SLOTS`).
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        test
    )),
    allow(dead_code)
)]
pub(crate) const ALL_SLOTS_MASK: u16 = ((1u32 << PINNED_SLOTS) - 1) as u16;

/// Bitmask of slots currently populated (`Some`) in `slots`.
#[cfg(any(target_os = "android", target_os = "linux", test))]
#[inline]
pub(crate) fn present_mask<T>(slots: &[Option<T>]) -> u16 {
    let mut mask = 0u16;
    for (i, item) in slots.iter().enumerate().take(PINNED_SLOTS) {
        if item.is_some() {
            mask |= 1u16 << i;
        }
    }
    mask
}

/// Merges `Some` entries from `src` into empty (`None`) slots of `dst`, keeping existing entries in
/// `dst` and returning any duplicate `Some` items so callers holding a lock can drop GPU handles
/// outside the lock.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn merge_pinned_slots<T>(
    dst: &mut Vec<Option<T>>,
    src: Vec<Option<T>>,
) -> Vec<Option<T>> {
    if src.is_empty() {
        return Vec::new();
    }
    if dst.len() < src.len() {
        dst.resize_with(src.len(), || None);
    }
    let mut displaced = Vec::new();
    for (slot, item) in src.into_iter().enumerate() {
        if let Some(pipeline) = item {
            if dst[slot].is_none() {
                dst[slot] = Some(pipeline);
            } else {
                displaced.push(Some(pipeline));
            }
        }
    }
    displaced
}

/// Installs `src` into `dst`, merging into any already-present partial slot table.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn merge_into_option<T>(dst: &mut Option<Vec<Option<T>>>, src: Vec<Option<T>>) {
    match dst {
        Some(existing) => {
            let _ = merge_pinned_slots(existing, src);
        }
        None => *dst = Some(src),
    }
}

/// Primary pinned-pipeline slot bit preferred by `kind` (matching [`RunKind::pipeline`]).
#[cfg(any(target_os = "android", target_os = "linux", test))]
#[inline]
pub(crate) const fn slot_bit_for_run_kind(kind: RunKind) -> u16 {
    match kind {
        RunKind::Rect | RunKind::RectLarge => 1 << PINNED_SLOT_RECT,
        RunKind::RectFast | RunKind::RectFastLarge => 1 << PINNED_SLOT_RECT_FAST,
        RunKind::RectOpaqueFlat | RunKind::RectOpaqueFlatLarge => 1 << PINNED_SLOT_RECT_OPAQUE,
        RunKind::Shadow => 1 << PINNED_SLOT_SHADOW,
        RunKind::AtlasGlyph => 1 << PINNED_SLOT_GLYPH_ATLAS,
        RunKind::OutlineGlyph | RunKind::LcdGlyph | RunKind::LcdOutlineGlyph => {
            1 << PINNED_SLOT_GLYPH
        }
        RunKind::FastImage | RunKind::FastImageLarge => 1 << PINNED_SLOT_IMAGE_FAST,
        RunKind::Image | RunKind::ImageLarge => 1 << PINNED_SLOT_IMAGE,
        RunKind::Triangle => 1 << PINNED_SLOT_TRIANGLE,
        RunKind::Gradient | RunKind::GradientLarge => 1 << PINNED_SLOT_GRADIENT,
        RunKind::Other | RunKind::Unknown => 0,
    }
}

/// Computes the union of pinned-pipeline slot bits referenced by `kinds` and optional layers.
#[cfg(any(target_os = "android", target_os = "linux", test))]
pub(crate) fn slots_for_kinds(kinds: &[RunKind], has_layers: bool) -> u16 {
    let mut mask = if has_layers {
        (1u16 << PINNED_SLOT_LAYER) | (1u16 << PINNED_SLOT_LAYER_OPAQUE)
    } else {
        0
    };
    for &kind in kinds {
        mask |= slot_bit_for_run_kind(kind);
        if mask == ALL_SLOTS_MASK {
            break;
        }
    }
    mask
}

/// Per-renderer demand tracker for incremental Vulkan pinned-pipeline compilation.
#[cfg(any(target_os = "android", target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PinnedDemand {
    /// Slots observed in prepared frames across this renderer's lifetime.
    seen: u16,
    /// Slots already populated or attempted (including failed compiles) for the active format.
    attempted: u16,
    /// Slots currently requested by the active background job.
    in_flight: u16,
    /// Cached `builds_vulkan_pinned` eligibility for the active uber/device (`None` = unchecked).
    eligible: Option<bool>,
}

#[cfg(any(target_os = "android", target_os = "linux", test))]
impl PinnedDemand {
    /// Whether further `observe*` scans cannot unlock any new slot.
    #[inline]
    pub(crate) const fn is_saturated(&self) -> bool {
        matches!(self.eligible, Some(false)) || self.seen == ALL_SLOTS_MASK
    }

    /// Cached eligibility, if already probed.
    #[inline]
    pub(crate) const fn eligible(&self) -> Option<bool> {
        self.eligible
    }

    /// Records adapter/uber eligibility.
    #[inline]
    pub(crate) fn set_eligible(&mut self, eligible: bool) {
        self.eligible = Some(eligible);
        if !eligible {
            self.in_flight = 0;
        }
    }

    /// Adds `bits` to the observed set; returns `true` when any newly unattempted slot is pending.
    #[inline]
    pub(crate) fn observe(&mut self, bits: u16) -> bool {
        if matches!(self.eligible, Some(false)) {
            return false;
        }
        let bits = bits & ALL_SLOTS_MASK;
        let fresh = bits & !(self.seen | self.attempted | self.in_flight);
        self.seen |= bits;
        fresh != 0
    }

    /// Scans `kinds` (and `has_layers`) unless already saturated; returns `true` on new demand.
    #[inline]
    pub(crate) fn observe_kinds(&mut self, kinds: &[RunKind], has_layers: bool) -> bool {
        if self.is_saturated() {
            return false;
        }
        self.observe(slots_for_kinds(kinds, has_layers))
    }

    /// Slots currently wanted (`ALL_SLOTS_MASK` when `eager_all`, else observed `seen`).
    #[inline]
    pub(crate) const fn wanted(&self, eager_all: bool) -> u16 {
        if eager_all { ALL_SLOTS_MASK } else { self.seen }
    }

    /// Wanted slots not yet attempted or in flight for the active format.
    #[inline]
    pub(crate) const fn missing(&self, eager_all: bool) -> u16 {
        if matches!(self.eligible, Some(false)) {
            0
        } else {
            self.wanted(eager_all) & !(self.attempted | self.in_flight)
        }
    }

    /// Marks already-present slots (for example from `DevicePipelineCache`) as attempted.
    #[inline]
    pub(crate) fn note_present(&mut self, mask: u16) {
        self.attempted |= mask & ALL_SLOTS_MASK;
    }

    /// Records the slot mask dispatched to the active background job.
    #[inline]
    pub(crate) fn begin(&mut self, mask: u16) {
        self.in_flight = mask & ALL_SLOTS_MASK;
    }

    /// Completes the active background job, marking its mask attempted when it matched the active
    /// format (so a failing slot is not retried on every subsequent frame).
    #[inline]
    pub(crate) fn finish(&mut self, same_format: bool) {
        if same_format {
            self.attempted |= self.in_flight;
        }
        self.in_flight = 0;
    }

    /// Clears `in_flight` when an active job is cancelled before completion.
    #[inline]
    pub(crate) fn cancel(&mut self) {
        self.in_flight = 0;
    }

    /// Resets per-format progress after switching surface formats, preserving `seen` and
    /// `eligible` and seeding `attempted` with any slots restored from `pinned_extra`.
    #[inline]
    pub(crate) fn reset_format(&mut self, present: u16) {
        self.attempted = present & ALL_SLOTS_MASK;
        self.in_flight = 0;
    }

    /// Resets per-format progress and cached eligibility after an uber shader change.
    #[inline]
    pub(crate) fn reset_uber(&mut self) {
        self.attempted = 0;
        self.in_flight = 0;
        self.eligible = None;
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
mod vulkan {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::super::coord::{PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};
    use super::super::pinned::compile_slots;
    use super::super::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_GRADIENT, PINNED_SLOT_IMAGE,
        PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_LAYER, PINNED_SLOT_LAYER_OPAQUE, PINNED_SLOT_RECT,
        PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE,
        PINNED_SLOTS, Uber, compile, compile_flat, image_fast_wgsl, pinned_classic_wgsl,
        pinned_wgsl, rect_fast_wgsl, rect_opaque_wgsl, should_build_vulkan_pinned,
    };
    use super::{merge_into_option, present_mask};
    use crate::{Blend, Kind, Renderer};

    /// Whether `device` gets Vulkan pinned pipelines. `adapter_info()` returns an owned
    /// `AdapterInfo` (several `String`s), so callers cache the result in [`super::PinnedDemand`].
    fn builds_vulkan_pinned(device: &rune_gpu::Device) -> bool {
        let info = device.adapter_info();
        should_build_vulkan_pinned(info.backend, info.device_type)
            && !crate::pipelines::vulkan_cache::is_slow_embedded_vulkan_adapter(
                info.backend,
                &info.name,
            )
    }

    #[inline]
    fn forced_all() -> bool {
        #[cfg(feature = "frame-profile")]
        {
            crate::pinned_forced() == Some(true)
        }
        #[cfg(not(feature = "frame-profile"))]
        {
            false
        }
    }

    /// Builds only the Vulkan pinned-pipeline slots selected by `mask` on a background thread,
    /// reusing any slot already present in `existing` and aborting between slots when `cancel` is
    /// set.
    fn make_pinned_vulkan_mask(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        format: rune_gpu::TextureFormat,
        mask: u16,
        existing: Option<&[Option<rune_gpu::RenderPipeline>]>,
        cancel: &AtomicBool,
    ) -> Option<Vec<Option<rune_gpu::RenderPipeline>>> {
        let slot_blend = |wgsl: &str, label: &str, blend: Option<rune_gpu::BlendState>| {
            compile(device, wgsl, |s| {
                Renderer::pipeline_with_aux_blend(device, layout, s, format, "vs", label, blend)
            })
            .ok()
            .map(|(_, p)| p)
        };
        let src_over = Some(crate::blend_state(Blend::SourceOver));
        let slot = |wgsl: &str, label: &str| slot_blend(wgsl, label, src_over);
        let pinned = compile_slots(PINNED_SLOTS, cancel, |index| {
            if (mask & (1u16 << index)) == 0 {
                return None;
            }
            if let Some(p) = existing.and_then(|e| e.get(index)).and_then(Option::as_ref) {
                return Some(p.clone());
            }
            match index {
                PINNED_SLOT_RECT => {
                    pinned_classic_wgsl(Kind::Rect.as_u32()).and_then(|w| slot(&w, "uber pinned rect"))
                }
                PINNED_SLOT_SHADOW => pinned_classic_wgsl(Kind::Shadow.as_u32())
                    .and_then(|w| slot(&w, "uber pinned shadow")),
                PINNED_SLOT_GLYPH => {
                    pinned_wgsl(Kind::Glyph.as_u32()).and_then(|w| slot(&w, "uber pinned glyph"))
                }
                PINNED_SLOT_IMAGE => pinned_classic_wgsl(Kind::Image.as_u32())
                    .and_then(|w| slot(&w, "uber pinned image")),
                PINNED_SLOT_IMAGE_FAST => slot(image_fast_wgsl(), "uber pinned image fast"),
                PINNED_SLOT_GLYPH_ATLAS => pinned_classic_wgsl(Kind::Glyph.as_u32())
                    .and_then(|w| slot(&w, "uber pinned glyph atlas")),
                PINNED_SLOT_LAYER => pinned_classic_wgsl(Kind::Layer.as_u32())
                    .and_then(|w| slot(&w, "uber pinned layer")),
                PINNED_SLOT_TRIANGLE => pinned_wgsl(Kind::Triangle.as_u32())
                    .and_then(|w| slot(&w, "uber pinned triangle")),
                PINNED_SLOT_RECT_OPAQUE => {
                    slot_blend(rect_opaque_wgsl(), "uber pinned rect opaque", None)
                }
                PINNED_SLOT_RECT_FAST => compile_flat(device, rect_fast_wgsl(), |s| {
                    Renderer::pipeline_with_aux_blend(
                        device,
                        layout,
                        s,
                        format,
                        "vs",
                        "uber pinned rect fast",
                        src_over,
                    )
                })
                .ok()
                .map(|(_, p)| p),
                PINNED_SLOT_LAYER_OPAQUE => pinned_classic_wgsl(Kind::Layer.as_u32())
                    .and_then(|w| slot_blend(&w, "uber pinned layer opaque", None)),
                PINNED_SLOT_GRADIENT => pinned_classic_wgsl(Kind::Gradient.as_u32())
                    .and_then(|w| slot(&w, "uber pinned gradient")),
                _ => None,
            }
        })?;
        Some(if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() })
    }

    impl Renderer {
        /// Records `self.kinds` and `self.uploads.has_layers` after a rebatch and schedules any
        /// newly demanded Vulkan pinned-pipeline slots once Frame 1 has submitted.
        pub(crate) fn note_vulkan_pinned_kinds(&mut self, device: &rune_gpu::Device) {
            if self
                .pinned_building
                .demand
                .observe_kinds(&self.kinds, self.uploads.has_layers)
                && self.first_frame_submitted()
            {
                self.sync_vulkan_pinned_demand(device);
            }
        }

        /// Starts or extends background compilation for any demanded Vulkan pinned-pipeline slots
        /// not yet present or in flight.
        pub(crate) fn sync_vulkan_pinned_demand(&mut self, device: &rune_gpu::Device) {
            if self.pinned_building.is_building() {
                return;
            }
            let eager_all = forced_all();
            if self.pinned.is_some() && self.pinned_building.demand.missing(eager_all) == 0 {
                return;
            }
            let defer_bg = !self.first_frame_submitted() && self.uploads.prepare_seq > 0;
            if !self.start_pinned_vulkan(device, defer_bg, eager_all) {
                self.pinned.get_or_insert_with(Vec::new);
            }
        }

        /// Attaches cached Vulkan pinned slots and schedules background compilation for any
        /// remaining demanded slots (or all slots when `eager_all` is true).
        pub(crate) fn start_pinned_vulkan(
            &mut self,
            device: &rune_gpu::Device,
            defer_bg: bool,
            eager_all: bool,
        ) -> bool {
            let eligible = match self.pinned_building.demand.eligible() {
                Some(v) => v,
                None => {
                    let v = matches!(self.uber, Uber::Windfoil { .. })
                        && self.vertex_entry == "vs"
                        && builds_vulkan_pinned(device);
                    self.pinned_building.demand.set_eligible(v);
                    v
                }
            };
            if !eligible {
                self.pinned.get_or_insert_with(Vec::new);
                return true;
            }

            let format = self.format;
            let eager_all = eager_all || forced_all();
            let cache = crate::pipelines::cache::for_device(device);
            if let Some(cached) = cache.as_ref().and_then(|c| c.get_pinned(format, false, true)) {
                self.pinned_building.demand.note_present(present_mask(&cached));
                merge_into_option(&mut self.pinned, cached);
            }

            let missing = self.pinned_building.demand.missing(eager_all);
            if missing == 0 {
                if !defer_bg {
                    // Mark settled on empty frames so startup shader modules can drop.
                    self.pinned.get_or_insert_with(Vec::new);
                }
                return true;
            }
            if defer_bg {
                return true;
            }

            let key = PinnedKey { format, precompiled: false, windfoil: true, mask: missing };
            if let Some(cache) = cache {
                let coord = cache.pinned_coordinator();
                let cache_check = Arc::clone(&cache);
                let weak_build = Arc::downgrade(&cache);
                let weak_publish = Arc::downgrade(&cache);
                let layout = &self.layout;
                match coord.submit(
                    key,
                    || {
                        cache_check
                            .get_pinned(format, false, true)
                            .filter(|c| (present_mask(c) & missing) == missing)
                    },
                    || {
                        let (device_w, device_flush, layout_w) =
                            (device.clone(), device.clone(), layout.clone());
                        PinnedWork {
                            build: Box::new(move |cancel| {
                                let existing = weak_build
                                    .upgrade()
                                    .and_then(|c| c.get_pinned(format, false, true));
                                make_pinned_vulkan_mask(
                                    &device_w,
                                    &layout_w,
                                    format,
                                    missing,
                                    existing.as_deref(),
                                    cancel,
                                )
                            }),
                            publish: Box::new(move |pinned| match weak_publish.upgrade() {
                                Some(c) if pinned.is_empty() => {
                                    if c.is_evicted() {
                                        PublishOutcome::Rejected(pinned)
                                    } else {
                                        PublishOutcome::Published(None)
                                    }
                                }
                                Some(c) => {
                                    c.put_pinned_returning_displaced(format, false, true, pinned)
                                }
                                None => PublishOutcome::Rejected(pinned),
                            }),
                            post_publish: Box::new(move || {
                                crate::pipelines::cache::flush_pipeline_cache_async(&device_flush);
                            }),
                        }
                    },
                ) {
                    SubmitOutcome::Hit(cached) => {
                        self.pinned_building.demand.note_present(present_mask(&cached));
                        merge_into_option(&mut self.pinned, cached);
                        true
                    }
                    SubmitOutcome::InFlight(job) => {
                        self.pinned_building.attach_shared(format, coord, job);
                        self.pinned_building.demand.begin(missing);
                        true
                    }
                    SubmitOutcome::Unavailable => {
                        self.pinned_building.demand.note_present(missing);
                        false
                    }
                }
            } else {
                let (device, layout) = (device.clone(), self.layout.clone());
                let spawned = self.pinned_building.spawn(format, move |cancel, sent| {
                    let Some(pinned) =
                        make_pinned_vulkan_mask(&device, &layout, format, missing, None, &cancel)
                    else {
                        return;
                    };
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    crate::pipelines::cache::flush_pipeline_cache_async(&device);
                    sent.send(pinned).ok();
                });
                if spawned {
                    self.pinned_building.demand.begin(missing);
                } else {
                    self.pinned_building.demand.note_present(missing);
                }
                spawned
            }
        }
    }
}
