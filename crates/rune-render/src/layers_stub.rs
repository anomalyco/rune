//! Minimal no-op offscreen-layer stubs compiled when `layer-effects` is disabled (outside tests).
//!
//! Keeps every public type, constant, and `Renderer` / `Layers` entry point compiling while
//! omitting shader-backed layer modules and `rune-gpu`'s `EFFECTS_ARCHIVE`. Shared non-layer
//! runtime semantics stay active (`policy`, `encode::{EncodeTracker, EncoderKey, TargetEncodeSync}`,
//! `descriptor::DescriptorCommit` renderer ID + outstanding-encoder tracking with fail-closed
//! `SlotMeta`, `slab::bind_group`, `PageBindings` / generation counters, non-layer `give_back` /
//! `trim_unused` / shader-module reclamation, `prepare_backdrops`, and retained-damage residency).

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;
use std::ops::Range;

use super::*;
use crate::pipelines::cache::ShaderEffect;
use crate::residency::{LayerSurfaceClass as C, LayerTally, OwnerResidency};

#[path = "layers/encode/tracker.rs"]
mod encode_tracker;
#[path = "layers/policy.rs"]
pub mod policy;
#[path = "layers/rest/purge.rs"]
mod purge;

pub use hooks::{register_layer_effects, register_layer_isolation, register_layer_shader_effects};
pub use policy::*;

pub type ResidentTileEntry = (u64, u32, [u32; 2], Vec<u64>);

#[inline]
pub(crate) fn clean_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

#[inline]
pub(crate) fn canon_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

pub mod rest {
    pub const SPARE_TRIM_GRACE_FRAMES: u64 = 120;
    pub static LAYERS_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.layers_cpu");
    pub static STAGING_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.staging_cpu");
}

pub mod encode {
    pub use super::encode_tracker::{EncodeTracker, EncoderKey, TargetEncodeSync};
}

pub mod hooks {
    use super::Layers;
    use crate::{Renderer, layer_blur};

    pub(crate) struct LayerEffectsHooks;
    pub(crate) struct LayerShaderEffectsHooks {
        pub(crate) clear_blur_atlas_all: fn(&mut Layers),
        pub(crate) build_blur_atlas_pipelines: fn(&mut Renderer, &rune_gpu::Device),
        pub(crate) new_layer_blur_uncached: fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> layer_blur::Pipeline,
    }

    #[inline] pub fn register_layer_isolation() {}
    #[inline] pub fn register_layer_shader_effects() {}
    #[inline] pub fn register_layer_effects() {}
    #[inline(always)] pub(crate) fn get() -> Option<&'static LayerEffectsHooks> { None }
    #[inline(always)] pub(crate) fn shader_effects() -> Option<&'static LayerShaderEffectsHooks> { None }
    #[inline] pub(crate) fn ensure_cutout_format(_: &mut Renderer, _: &rune_gpu::Device, _: rune_gpu::TextureFormat) {}
}

pub mod descriptor {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, Weak};

    use super::encode::EncoderKey;

    static NEXT_RENDERER_ID: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DescriptorCtx { pub lost_gen: u64, pub error_gen: u64, pub device_lost: bool }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct SlotMeta;
    impl SlotMeta {
        #[inline] pub const fn new() -> Self { Self }
        #[inline] pub fn invalidate(&mut self) {}
        #[inline] pub fn is_confirmed_for(&self, _: DescriptorCtx) -> bool { false }
        #[inline] pub fn stage_new_value(&mut self, _: DescriptorCtx) -> u32 { 0 }
        #[inline] pub fn record_flushed_write(&mut self, _: DescriptorCtx, _: &mut DescriptorCommit) {}
    }

    struct OutstandingGuard(Option<Arc<AtomicUsize>>);
    impl OutstandingGuard {
        fn acquire(counter: &Arc<AtomicUsize>) -> Self {
            counter.fetch_add(1, Ordering::AcqRel);
            Self(Some(Arc::clone(counter)))
        }
        fn release(&mut self) {
            if let Some(counter) = self.0.take() { counter.fetch_sub(1, Ordering::AcqRel); }
        }
    }
    impl Drop for OutstandingGuard { fn drop(&mut self) { self.release(); } }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EntryKind { Tracked, Raw }
    enum Parked { Owned(OutstandingGuard), Shared(Weak<Mutex<OutstandingGuard>>) }
    impl Parked {
        fn is_live(&self) -> bool {
            match self { Self::Owned(_) => true, Self::Shared(w) => w.strong_count() > 0 }
        }
        fn release(self) {
            match self {
                Self::Owned(mut g) => g.release(),
                Self::Shared(w) => if let Some(arc) = w.upgrade() { arc.lock().unwrap_or_else(|e| e.into_inner()).release(); },
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct TrackedDescriptorRegistry {
        entries: Vec<(EncoderKey, EntryKind, Option<Parked>)>,
    }
    impl TrackedDescriptorRegistry {
        fn prune_dead_raw(&mut self) {
            self.entries.retain(|(_, kind, g)| *kind != EntryKind::Raw || g.as_ref().is_some_and(Parked::is_live));
        }
        fn take(&mut self, key: &EncoderKey) -> Option<Parked> {
            self.prune_dead_raw();
            self.entries.iter().position(|(k, _, _)| k == key).and_then(|i| self.entries.swap_remove(i).2)
        }
    }

    pub(crate) type TrackedDescriptorTable = Arc<Mutex<TrackedDescriptorRegistry>>;
    pub struct DescriptorCommit { renderer_id: u64, tracked: OnceLock<TrackedDescriptorTable> }
    impl Default for DescriptorCommit {
        fn default() -> Self {
            Self { renderer_id: NEXT_RENDERER_ID.fetch_add(1, Ordering::Relaxed), tracked: OnceLock::new() }
        }
    }
    impl DescriptorCommit {
        #[inline] pub(crate) fn renderer_id(&self) -> u64 { self.renderer_id }
        #[inline] pub(crate) fn tracked_table(&self) -> TrackedDescriptorTable {
            Arc::clone(self.tracked.get_or_init(|| Arc::new(Mutex::new(TrackedDescriptorRegistry::default()))))
        }
        #[inline] pub fn attach_to_encoder(&self, _: &mut rune_gpu::CommandEncoder) {}
        #[inline]
        pub fn track_outstanding_encoder(&self, encoder: &mut rune_gpu::CommandEncoder, counter: &Arc<AtomicUsize>) {
            let key = EncoderKey::from_encoder(encoder);
            let table = self.tracked_table();
            let shared = {
                let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
                reg.prune_dead_raw();
                if let Some((_, kind, slot)) = reg.entries.iter_mut().find(|(k, _, _)| *k == key) {
                    if slot.as_ref().is_some_and(Parked::is_live) { None }
                    else if *kind == EntryKind::Tracked { *slot = Some(Parked::Owned(OutstandingGuard::acquire(counter))); None }
                    else { let arc = Arc::new(Mutex::new(OutstandingGuard::acquire(counter))); *slot = Some(Parked::Shared(Arc::downgrade(&arc))); Some(arc) }
                } else {
                    let arc = Arc::new(Mutex::new(OutstandingGuard::acquire(counter)));
                    reg.entries.push((key, EntryKind::Raw, Some(Parked::Shared(Arc::downgrade(&arc)))));
                    Some(arc)
                }
            };
            if let Some(arc) = shared {
                encoder.on_submitted_work_done(move || { arc.lock().unwrap_or_else(|e| e.into_inner()).release(); });
            }
        }
    }

    #[inline]
    pub(crate) fn register_tracked_encoder(table: &TrackedDescriptorTable, key: EncoderKey) {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.prune_dead_raw();
        if let Some((_, kind, _)) = reg.entries.iter_mut().find(|(k, _, _)| *k == key) { *kind = EntryKind::Tracked; }
        else { reg.entries.push((key, EntryKind::Tracked, None)); }
    }
    #[inline]
    pub(crate) fn confirm_tracked_encoder(table: &TrackedDescriptorTable, key: &EncoderKey) {
        let parked = table.lock().unwrap_or_else(|e| e.into_inner()).take(key);
        if let Some(p) = parked { p.release(); }
    }
    #[inline]
    pub(crate) fn drop_tracked_encoder(table: &TrackedDescriptorTable, key: &EncoderKey) {
        confirm_tracked_encoder(table, key);
    }
}

pub mod slab {
    use crate::Globals;
    pub const PROJ_BYTES: u64 = 16;

    #[inline]
    pub const fn align_projection_stride(min_uniform_align: u32) -> u64 {
        let raw = min_uniform_align as u64;
        let align = if raw < rune_gpu::COPY_BUFFER_ALIGNMENT { rune_gpu::COPY_BUFFER_ALIGNMENT } else { raw };
        let pow2 = if align.is_power_of_two() { align } else { align.next_power_of_two() };
        PROJ_BYTES.next_multiple_of(pow2)
    }

    pub fn bind_group(
        device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, globals: &rune_gpu::Buffer,
        outlines: Option<&rune_gpu::Texture>, atlas: &rune_gpu::Texture, images: &rune_gpu::Texture,
        image_sampler: &rune_gpu::Sampler, target: Option<(&rune_gpu::Buffer, u64)>,
    ) -> rune_gpu::BindGroup {
        let atlas_view = atlas.create_view(&Default::default());
        let image_view = crate::pipelines::descriptors::sampled_image_view_mip(images, 0);
        let image_plain = crate::pipelines::descriptors::plain_image_view_mip(device, images, false, 0);
        let outline_view = outlines.map(|t| t.create_view(&Default::default()));
        let (buffer, offset) = target.unwrap_or_else(|| {
            debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + PROJ_BYTES);
            (globals, globals.size() - PROJ_BYTES)
        });
        let entries = [
            rune_gpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(&atlas_view) },
            rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::TextureView(&image_view) },
            rune_gpu::BindGroupEntry {
                binding: 3,
                resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                    buffer, offset, size: std::num::NonZeroU64::new(PROJ_BYTES),
                }),
            },
            rune_gpu::BindGroupEntry { binding: 4, resource: rune_gpu::BindingResource::Sampler(image_sampler) },
            rune_gpu::BindGroupEntry { binding: 6, resource: rune_gpu::BindingResource::TextureView(&image_plain) },
            rune_gpu::BindGroupEntry { binding: 5, resource: rune_gpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)) },
        ];
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: None, layout, entries: &entries[..if outline_view.is_some() { 7 } else { 6 }],
        })
    }
}

pub mod bindings {
    pub struct PageBindings {
        pub(super) image_versions: Vec<u64>,
        pub(super) image_content_versions: Vec<u64>,
        pub(super) uploaded_image_slots: Vec<Vec<(u64, u64)>>,
        pub(super) glyph_versions: Vec<u64>,
        next_version: u64,
        image_mutation_gen: u64,
    }
    impl Default for PageBindings {
        fn default() -> Self {
            Self {
                image_versions: Vec::new(), image_content_versions: Vec::new(),
                uploaded_image_slots: Vec::new(), glyph_versions: Vec::new(),
                next_version: 1, image_mutation_gen: 0,
            }
        }
    }
    impl PageBindings {
        #[inline] pub(super) fn alloc_version(&mut self) -> u64 {
            let v = self.next_version;
            self.next_version = self.next_version.checked_add(1).expect("page version overflow");
            v
        }
        #[inline] pub(super) fn bump_image_mutation(&mut self) { self.image_mutation_gen = self.image_mutation_gen.wrapping_add(1); }
        #[inline] pub fn image_versions(&self) -> &[u64] { &self.image_versions }
        #[inline] pub fn image_bind_version(&self, page: usize) -> u64 { self.image_versions.get(page).copied().unwrap_or(0) }
        #[inline] pub fn image_mutation_gen(&self) -> u64 { self.image_mutation_gen }
        #[inline] pub fn is_image_slot_uploaded(&self, page: usize, tag: (u64, u64)) -> bool {
            self.uploaded_image_slots.get(page).is_some_and(|slots| slots.binary_search(&tag).is_ok())
        }
        pub fn sync_uploaded_image_slots(&mut self, page: usize, images: &rune_image::pixels::ImageAtlas) {
            if self.uploaded_image_slots.len() <= page { self.uploaded_image_slots.resize_with(page + 1, Vec::new); }
            let slots = &mut self.uploaded_image_slots[page];
            images.collect_page_slot_tags(page, slots);
            slots.sort_unstable();
            slots.dedup();
        }
    }
}

pub mod affine {
    pub struct AffinePipelines;
    #[inline] pub fn source() -> String { String::new() }
}

pub mod blur_atlas {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BlurCohortSlot { pub node_id: u64, pub rect: [i32; 4], pub needs_direct_scratch: bool }

    #[derive(Clone, Debug, Default)]
    pub struct BlurAtlasPipelines;
    impl BlurAtlasPipelines {
        #[inline] pub fn new(_: &rune_gpu::Device, _: &rune_gpu::BindGroupLayout) -> Self { Self }
        #[inline] pub fn drop_shader_modules(&mut self) {}
        #[inline] pub fn ensure_blur(&mut self, _: &rune_gpu::Device, _: rune_gpu::TextureFormat) {}
        #[inline] pub fn ensure_for_format(&mut self, _: &rune_gpu::Device, _: rune_gpu::TextureFormat) {}
        #[inline] pub fn get_composite(&self, _: rune_gpu::TextureFormat) -> Option<&rune_gpu::RenderPipeline> { None }
        #[inline] pub fn pipeline_count(&self) -> usize { 0 }
    }

    #[derive(Default)]
    pub struct BlurAtlasState { pub pipelines: Option<BlurAtlasPipelines>, pub cohort: Vec<BlurCohortSlot> }
    impl BlurAtlasState {
        #[inline] pub fn clear_all(&mut self) { self.pipelines = None; }
        #[inline] pub fn invalidate_render_reuse(&mut self) {}
    }

    #[inline] pub const fn blur_atlas_abi_hash() -> u64 { 0x6ea9_5d6f_0a7b_39b1 }
}

pub mod cutout {
    #[inline] pub fn source() -> String { String::new() }
    #[inline] pub const fn cutout_abi_hash() -> u64 { 0x363c_c173_6613_0c63 }
}

pub mod mask {
    use std::hash::Hasher as _;
    use super::canon_bits;
    pub const LAYER_MASK_PARAM: f32 = 4.0;
    pub use rune_paint::MAX_MASK_STOPS;
    pub struct MaskPipelines;

    #[derive(Clone, Debug, PartialEq)]
    pub struct LayerMaskDraw {
        pub layer_instance: u32, pub box_rect: [f32; 4], pub angle: f32,
        pub stop_count: u8, pub stops: [[f32; 2]; MAX_MASK_STOPS], pub state_hash: u64,
    }
    fn hash_mask(box_rect: [f32; 4], angle: f32, stop_count: u8, stops: &[[f32; 2]; MAX_MASK_STOPS]) -> u64 {
        let mut h = rune_motion::Fx::default();
        for v in box_rect { h.write_u32(canon_bits(v)); }
        h.write_u32(canon_bits(angle));
        h.write_u8(stop_count);
        for &[t, a] in &stops[..usize::from(stop_count).min(MAX_MASK_STOPS)] {
            h.write_u32(canon_bits(t)); h.write_u32(canon_bits(a));
        }
        h.finish()
    }
    impl LayerMaskDraw {
        pub fn new(layer_instance: u32, box_rect: [f32; 4], angle: f32, raw_stops: &[(f32, f32)]) -> Self {
            let angle = if angle.is_finite() && angle != 0.0 { angle } else { 0.0 };
            let box_rect = box_rect.map(|v| if v.is_finite() { v } else { 0.0 });
            let count = raw_stops.len().min(MAX_MASK_STOPS);
            let mut stops = [[0.0f32; 2]; MAX_MASK_STOPS];
            for (dst, &(t, a)) in stops.iter_mut().zip(raw_stops.iter().take(count)) {
                let tc = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
                let ac = if a.is_nan() { 0.0 } else { a.clamp(0.0, 1.0) };
                *dst = [if tc == 0.0 { 0.0 } else { tc }, if ac == 0.0 { 0.0 } else { ac }];
            }
            let stop_count = count as u8;
            Self { layer_instance, box_rect, angle, stop_count, stops, state_hash: hash_mask(box_rect, angle, stop_count, &stops) }
        }
        pub fn translate(&mut self, dx: f32, dy: f32) {
            self.box_rect[0] += dx; self.box_rect[1] += dy;
            self.state_hash = hash_mask(self.box_rect, self.angle, self.stop_count, &self.stops);
        }
    }
    #[inline] pub fn source() -> String { String::new() }
    #[inline] pub const fn layer_mask_abi_hash() -> u64 { 0x8e17_1e95_6a57_61b3 }
}

pub mod motion_blur {
    use std::hash::Hasher as _;
    use super::{canon_bits, clean_f32};
    pub const LAYER_MOTION_BLUR_PARAM: f32 = 6.0;
    pub const MIN_MOTION_BLUR_PX: f32 = 0.25;
    pub use rune_paint::MAX_MOTION_BLUR_RADIUS;
    pub struct MotionBlurPipelines;

    #[derive(Clone, Debug, PartialEq)]
    pub struct LayerMotionBlurDraw {
        pub layer_instance: u32, pub box_rect: [f32; 4], pub pivot: [f32; 2], pub offset: [f32; 2],
        pub linear: [f32; 4], pub max_radius: f32, pub smooth_shutter: bool,
        pub reach_px: [f32; 2], pub state_hash: u64,
    }
    fn eval_vel(p: [f32; 2], pv: [f32; 2], off: [f32; 2], l: [f32; 4]) -> [f32; 2] {
        let (qx, qy) = (p[0] - pv[0], p[1] - pv[1]);
        [off[0] + l[0] * qx + l[1] * qy, off[1] + l[2] * qx + l[3] * qy]
    }
    fn hash_mb(b: [f32; 4], pv: [f32; 2], off: [f32; 2], l: [f32; 4], mr: f32, sm: bool, r: [f32; 2]) -> u64 {
        let mut h = rune_motion::Fx::default();
        for v in b { h.write_u32(canon_bits(v)); }
        for v in pv { h.write_u32(canon_bits(v)); }
        for v in off { h.write_u32(canon_bits(v)); }
        for v in l { h.write_u32(canon_bits(v)); }
        h.write_u32(canon_bits(mr)); h.write_u8(u8::from(sm));
        for v in r { h.write_u32(canon_bits(v)); }
        h.finish()
    }
    impl LayerMotionBlurDraw {
        pub fn new(layer_instance: u32, box_rect: [f32; 4], pivot: [f32; 2], offset: [f32; 2], linear: [f32; 4], max_radius: f32, smooth_shutter: bool) -> Option<Self> {
            let (box_rect, pivot, offset, linear) = (box_rect.map(clean_f32), pivot.map(clean_f32), offset.map(clean_f32), linear.map(clean_f32));
            let max_radius = if max_radius.is_finite() && max_radius > 0.0 { max_radius.min(MAX_MOTION_BLUR_RADIUS) } else { 0.0 };
            if max_radius < MIN_MOTION_BLUR_PX || box_rect[2] <= 0.0 || box_rect[3] <= 0.0 { return None; }
            let [x, y, w, h] = box_rect;
            let (mut max_len, mut max_vx, mut max_vy) = (0.0f32, 0.0f32, 0.0f32);
            for p in [[x, y], [x + w, y], [x, y + h], [x + w, y + h], pivot] {
                let raw = eval_vel(p, pivot, offset, linear);
                let rl = raw[0].hypot(raw[1]);
                let (v, len) = if !rl.is_finite() || rl <= 0.0 { ([0.0, 0.0], 0.0) }
                    else if rl > max_radius { let s = max_radius / rl; ([raw[0] * s, raw[1] * s], max_radius) }
                    else { (raw, rl) };
                max_len = max_len.max(len); max_vx = max_vx.max(v[0].abs()); max_vy = max_vy.max(v[1].abs());
            }
            if max_len < MIN_MOTION_BLUR_PX { return None; }
            let half = max_radius * 0.5;
            let reach_px = [(max_vx * 0.5).min(half), (max_vy * 0.5).min(half)];
            let state_hash = hash_mb(box_rect, pivot, offset, linear, max_radius, smooth_shutter, reach_px);
            Some(Self { layer_instance, box_rect, pivot, offset, linear, max_radius, smooth_shutter, reach_px, state_hash })
        }
        pub fn compose_fields(pp: [f32; 2], po: [f32; 2], pl: [f32; 4], cp: [f32; 2], co: [f32; 2], cl: [f32; 4]) -> ([f32; 2], [f32; 4]) {
            let pa = eval_vel(cp, pp, po, pl);
            ([clean_f32(co[0] + pa[0]), clean_f32(co[1] + pa[1])], [clean_f32(cl[0] + pl[0]), clean_f32(cl[1] + pl[1]), clean_f32(cl[2] + pl[2]), clean_f32(cl[3] + pl[3])])
        }
        pub fn translate(&mut self, dx: f32, dy: f32) {
            self.box_rect[0] += dx; self.box_rect[1] += dy; self.pivot[0] += dx; self.pivot[1] += dy;
            self.state_hash = hash_mb(self.box_rect, self.pivot, self.offset, self.linear, self.max_radius, self.smooth_shutter, self.reach_px);
        }
    }
    #[inline] pub fn source() -> String { String::new() }
    #[inline] pub const fn motion_blur_abi_hash() -> u64 { 0x74ca_6b5f_023f_bde2 }
}

pub mod scroll_fade_blur {
    use std::hash::Hasher as _;
    use super::{canon_bits, clean_f32};
    pub const LAYER_SCROLL_FADE_BLUR_PARAM: f32 = 7.0;
    pub const MIN_SCROLL_FADE_BLUR_PX: f32 = 1e-3;
    pub struct ScrollFadeBlurPipelines;
    #[derive(Default)] pub struct ScrollFadeBlurState;
    impl ScrollFadeBlurState { #[inline] pub fn invalidate_render_reuse(&mut self) {} }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct ScrollFadeBlurEdge { pub strip_width_px: f32, pub sigma_edge_px: f32 }
    impl ScrollFadeBlurEdge {
        #[inline] pub fn is_active(self) -> bool {
            self.strip_width_px.is_finite() && self.sigma_edge_px.is_finite()
                && self.strip_width_px > 0.0 && self.sigma_edge_px > MIN_SCROLL_FADE_BLUR_PX
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ScrollFadeExemptRange { pub start: u32, pub end: u32, pub edge_mask: u8 }

    #[derive(Clone, Debug, PartialEq)]
    pub struct LayerScrollFadeBlurDraw {
        pub layer_instance: u32, pub clip_rect: [f32; 4], pub edges: [ScrollFadeBlurEdge; 4],
        pub exempt_ranges: Vec<ScrollFadeExemptRange>, pub state_hash: u64,
    }
    fn hash_state(clip_rect: [f32; 4], edges: [ScrollFadeBlurEdge; 4], exempt: &[ScrollFadeExemptRange]) -> u64 {
        let mut h = rune_motion::Fx::default();
        for v in clip_rect { h.write_u32(canon_bits(v)); }
        for e in edges { h.write_u32(canon_bits(e.strip_width_px)); h.write_u32(canon_bits(e.sigma_edge_px)); }
        h.write_usize(exempt.len());
        for r in exempt { h.write_u32(r.start); h.write_u32(r.end); h.write_u8(r.edge_mask); }
        h.finish()
    }
    impl LayerScrollFadeBlurDraw {
        pub fn new(layer_instance: u32, clip_rect: [f32; 4], raw_edges: [ScrollFadeBlurEdge; 4]) -> Option<Self> {
            let clip_rect = clip_rect.map(clean_f32);
            if !(clip_rect[2] > clip_rect[0] && clip_rect[3] > clip_rect[1]) { return None; }
            let mut edges = [ScrollFadeBlurEdge::default(); 4];
            let mut any = false;
            for (dst, src) in edges.iter_mut().zip(raw_edges) {
                let (w, s) = (clean_f32(src.strip_width_px).max(0.0), clean_f32(src.sigma_edge_px).clamp(0.0, crate::layer_blur::MAX_SIGMA));
                if w > 0.0 && s > MIN_SCROLL_FADE_BLUR_PX { *dst = ScrollFadeBlurEdge { strip_width_px: w, sigma_edge_px: s }; any = true; }
            }
            any.then(|| Self { layer_instance, clip_rect, edges, exempt_ranges: Vec::new(), state_hash: hash_state(clip_rect, edges, &[]) })
        }
        pub fn refresh_hash(&mut self) { self.state_hash = hash_state(self.clip_rect, self.edges, &self.exempt_ranges); }
        pub fn translate(&mut self, dx: f32, dy: f32) {
            let (dx, dy) = (clean_f32(dx), clean_f32(dy));
            self.clip_rect[0] += dx; self.clip_rect[1] += dy; self.clip_rect[2] += dx; self.clip_rect[3] += dy;
            self.refresh_hash();
        }
        pub fn shift_instances_from(&mut self, at: u32, delta: u32) {
            if self.layer_instance >= at { self.layer_instance = self.layer_instance.saturating_add(delta); }
            for r in &mut self.exempt_ranges {
                if r.start < r.end {
                    if r.start >= at { r.start = r.start.saturating_add(delta); }
                    if r.end > at { r.end = r.end.saturating_add(delta); }
                } else if r.start >= at {
                    r.start = r.start.saturating_add(delta); r.end = r.start;
                }
            }
            self.refresh_hash();
        }
    }
    #[inline] pub fn pass1_source() -> String { String::new() }
    #[inline] pub fn composite_source() -> String { String::new() }
    #[inline] pub const fn scroll_fade_blur_pass1_abi_hash() -> u64 { 0x88ba_30ce_e974_5d44 }
    #[inline] pub const fn scroll_fade_blur_composite_abi_hash() -> u64 { 0xc083_7f96_aacd_6992 }
}

pub mod drop_shadow {
    use std::hash::Hasher as _;
    use super::{canon_bits, clean_f32};
    pub const LAYER_DROP_SHADOW_PARAM: f32 = 8.0;
    pub const MAX_DROP_SHADOWS: usize = 16;
    pub const MAX_DROP_SHADOW_SIGMA: f32 = crate::layer_blur::MAX_SIGMA;
    pub const ALPHA_BLUR_WGSL: &str = "";
    #[derive(Default)] pub struct DropShadowState;
    impl DropShadowState { #[inline] pub fn invalidate_render_reuse(&mut self) {} }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct DropShadowEntry { pub offset_px: [f32; 2], pub sigma_px: f32, pub color: [f32; 4] }
    impl DropShadowEntry {
        #[inline] pub fn sanitized(self) -> Option<Self> {
            let color = self.color.map(clean_f32);
            if color[3] <= 0.0 { return None; }
            let sigma_px = if self.sigma_px.is_finite() && self.sigma_px > 0.0 { self.sigma_px.min(MAX_DROP_SHADOW_SIGMA) } else { 0.0 };
            Some(Self { offset_px: self.offset_px.map(clean_f32), sigma_px, color })
        }
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct LayerDropShadowDraw {
        pub layer_instance: u32, pub box_rect: [f32; 4], pub count: u8,
        pub shadows: [DropShadowEntry; MAX_DROP_SHADOWS], pub reach_px: [f32; 4], pub state_hash: u64,
    }
    impl LayerDropShadowDraw {
        pub fn new(layer_instance: u32, box_rect: [f32; 4], raw: &[DropShadowEntry]) -> Option<Self> {
            let box_rect = box_rect.map(clean_f32);
            let mut shadows = [DropShadowEntry::default(); MAX_DROP_SHADOWS];
            let (mut count, mut reach_px) = (0usize, [0.0f32; 4]);
            for entry in raw.iter().copied() {
                if count >= MAX_DROP_SHADOWS { break; }
                let Some(clean) = entry.sanitized() else { continue };
                let pad = (3.0 * clean.sigma_px).ceil();
                reach_px[0] = reach_px[0].max((-clean.offset_px[0]).max(0.0) + pad);
                reach_px[1] = reach_px[1].max((-clean.offset_px[1]).max(0.0) + pad);
                reach_px[2] = reach_px[2].max(clean.offset_px[0].max(0.0) + pad);
                reach_px[3] = reach_px[3].max(clean.offset_px[1].max(0.0) + pad);
                shadows[count] = clean; count += 1;
            }
            if count == 0 { return None; }
            let mut h = rune_motion::Fx::default();
            for v in [box_rect[2], box_rect[3]] { h.write_u32(canon_bits(v)); }
            h.write_u8(count as u8);
            for sh in &shadows[..count] {
                for v in sh.offset_px { h.write_u32(canon_bits(v)); }
                h.write_u32(canon_bits(sh.sigma_px));
                for v in sh.color { h.write_u32(canon_bits(v)); }
            }
            for v in reach_px { h.write_u32(canon_bits(v)); }
            Some(Self { layer_instance, box_rect, count: count as u8, shadows, reach_px, state_hash: h.finish() })
        }
        #[inline] pub fn entries(&self) -> &[DropShadowEntry] { &self.shadows[..usize::from(self.count).min(MAX_DROP_SHADOWS)] }
        #[inline] pub fn translate(&mut self, dx: f32, dy: f32) { self.box_rect[0] = clean_f32(self.box_rect[0] + dx); self.box_rect[1] = clean_f32(self.box_rect[1] + dy); }
        #[inline] pub fn shift_instances_from(&mut self, at: u32, delta: u32) { if self.layer_instance >= at { self.layer_instance = self.layer_instance.saturating_add(delta); } }
    }
    #[inline] pub fn composite_source() -> String { String::new() }
    #[inline] pub const fn drop_shadow_alpha_blur_abi_hash() -> u64 { 0x64eb_7598_a154_520d }
    #[inline] pub const fn drop_shadow_composite_abi_hash() -> u64 { 0x21dd_da2b_6bae_fe43 }
}

pub mod tiles { pub use super::{ResidentTileEntry, can_tile_cache_bounds, tiled_cache_resident}; }

#[inline]
pub fn is_scissor_clip(clip: [f32; 4], fade: [u32; 4]) -> bool {
    clip == NO_CLIP || (fade == [0; 4] && clip.iter().all(|v| (v - v.round()).abs() < 1e-3))
}
#[inline] pub fn can_tile_cache_bounds(_: [f32; 4]) -> bool { false }
#[inline] pub fn tiled_cache_resident(_: &HashMap<u64, ResidentTileEntry>, _: u64, _: u64, _: [f32; 4], _: [f32; 4]) -> bool { false }

#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
#[inline]
pub fn isolated_surfaces(draws: &[rune_media::native_surface::SurfaceDraw], _: &[Instance]) -> Vec<bool> {
    vec![false; draws.len()]
}

#[derive(Clone, Copy)]
pub struct Layer {
    pub begin: u32, pub end: u32, pub cache: Option<(u64, u64)>, pub blur: f32, pub blur_atlas: bool,
    pub turn: Option<LayerTransform>, pub shader: Option<usize>, pub mask: Option<usize>,
    pub motion_blur: Option<usize>, pub scroll_fade_blur: Option<usize>, pub drop_shadow: Option<usize>,
}

pub struct Target { pub base: rune_gpu::BindGroup, pub images: Vec<Option<rune_gpu::BindGroup>>, pub glyphs: Vec<Option<rune_gpu::BindGroup>> }
impl Target { #[inline] pub fn invalidate_render_reuse(&mut self) {} }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStats { pub targets: usize, pub bytes: u64, pub extra_passes: usize, pub allocations: u64 }

pub struct Layers {
    pub plan: Vec<Layer>,
    pub targets: Vec<Option<Target>>,
    pub spare: Vec<Target>,
    pub blend_pipelines: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    pub affine: Option<affine::AffinePipelines>,
    pub additive: Option<(rune_gpu::RenderPipeline, rune_gpu::RenderPipeline)>,
    pub blur: Option<layer_blur::Pipeline>,
    pub blur_atlas: blur_atlas::BlurAtlasState,
    pub scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState,
    pub drop_shadow: drop_shadow::DropShadowState,
    pub element_shaders: Option<element_shader::Cache>,
    pub sync_element_shaders: bool,
    pub pending_shaders: Vec<element_shader::ElementShaderDraw>,
    pub pending_masks: Vec<mask::LayerMaskDraw>,
    pub pending_motion_blurs: Vec<motion_blur::LayerMotionBlurDraw>,
    pub pending_scroll_fade_blurs: Vec<scroll_fade_blur::LayerScrollFadeBlurDraw>,
    pub pending_drop_shadows: Vec<drop_shadow::LayerDropShadowDraw>,
    pub pending_backdrop_filters: Vec<backdrop_blur::BackdropFilterDraw>,
    pub effect_backdrops: effect_backdrop::EffectBackdropState,
    pub viewport: (u32, u32),
    pub page_bindings: bindings::PageBindings,
    pub bindings: u64,
    pub atlas_content_gen: u64,
    pub atlas_structural_gen: u64,
    pub image_content_gen: u64,
    pub image_structural_gen: u64,
    pub encode_tracker: encode::EncodeTracker,
    pub cache_budget: u64,
    pub budget_sync: BudgetSync,
    pub spare_policy: SparePolicy,
    pub explicit_formats: Vec<rune_gpu::TextureFormat>,
    pub secondary_hdr: bool,
    pub hazards: super::damaged::LayerHazards,
    pub descriptor_commit: descriptor::DescriptorCommit,
    pub(crate) staging_cpu_gauge: std::sync::Mutex<procwatch::Lease>,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            plan: Vec::new(), targets: Vec::new(), spare: Vec::new(), blend_pipelines: Vec::new(),
            affine: None, additive: None, blur: None, blur_atlas: Default::default(),
            scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState, drop_shadow: drop_shadow::DropShadowState,
            element_shaders: None, sync_element_shaders: false, pending_shaders: Vec::new(),
            pending_masks: Vec::new(), pending_motion_blurs: Vec::new(), pending_scroll_fade_blurs: Vec::new(),
            pending_drop_shadows: Vec::new(), pending_backdrop_filters: Vec::new(),
            effect_backdrops: Default::default(), viewport: (0, 0), page_bindings: Default::default(),
            bindings: 0, atlas_content_gen: 1, atlas_structural_gen: 1, image_content_gen: 1,
            image_structural_gen: 1, encode_tracker: Default::default(), cache_budget: DEFAULT_CACHE_BUDGET,
            budget_sync: BudgetSync::Default(DEFAULT_CACHE_BUDGET), spare_policy: SparePolicy::STANDARD,
            explicit_formats: Vec::new(), secondary_hdr: false, hazards: Default::default(),
            descriptor_commit: Default::default(),
            staging_cpu_gauge: std::sync::Mutex::new(procwatch::Lease::empty(&rest::STAGING_CPU_GAUGE)),
        }
    }
}

impl Layers {
    pub fn with_spare_policy(spare_policy: SparePolicy) -> Self { Self { spare_policy, ..Self::default() } }
    #[inline] pub fn has_targets(&self) -> bool { false }
    #[inline] pub fn has_any_targets(&self) -> bool { false }
    #[inline] pub fn drop_effect_shader_modules(&mut self) {}
    #[inline] pub fn plan_is_empty(&self) -> bool { true }
    #[inline] pub fn in_place(&self) -> bool { true }
    #[inline] pub fn has_pending_cache_renders(&self) -> bool { false }
    #[inline] pub fn top_scopes_for(&self, _: usize) -> Option<&[(u32, u32)]> { None }
    #[inline] pub fn binding_generation(&self) -> u64 { self.bindings }
    #[inline] pub fn tick_retained_age(&mut self) {}
    #[inline] pub fn trim_spare(&mut self, _: u64) {}
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))] #[inline] pub fn clear_all(&mut self) {}
    #[inline] pub fn invalidate_caches_for_image_page(&mut self, _: usize) {}
    #[inline] pub fn prune_stale_image_bindings(&mut self) {}
    #[inline] pub fn prune_stale_glyph_bindings(&mut self) {}
    #[inline] pub(crate) fn has_ready_pose_targets(&self, _: rune_gpu::TextureFormat, _: u32, _: bool) -> bool { true }
    #[inline] pub(crate) fn chrome_quads_outside_isolated_layers(&self, _: &rune_present::PosePlan) -> bool { true }
    #[inline] pub fn is_explicit_format(&self, f: rune_gpu::TextureFormat) -> bool { self.explicit_formats.contains(&f) }
    pub fn note_explicit_format(&mut self, f: rune_gpu::TextureFormat) { if !self.explicit_formats.contains(&f) { self.explicit_formats.push(f); } }
    pub fn plan_disjoint_from_pose_range(&self, start: usize, end: usize) -> bool {
        start <= end && self.pending_backdrop_filters.is_empty() && self.effect_backdrops.pending.is_empty()
            && self.pending_scroll_fade_blurs.is_empty() && self.pending_shaders.is_empty()
    }
    #[inline] pub fn bump_atlas_content_gen(&mut self) { self.atlas_content_gen = self.atlas_content_gen.wrapping_add(1).max(1); }
    #[inline] pub fn bump_atlas_structural_gen(&mut self) { self.atlas_structural_gen = self.atlas_structural_gen.wrapping_add(1).max(1); self.bump_atlas_content_gen(); }
    pub fn bump_all_image_content_versions(&mut self) {
        self.page_bindings.bump_image_mutation();
        for index in 0..self.page_bindings.image_content_versions.len() {
            let v = self.page_bindings.alloc_version();
            self.page_bindings.image_content_versions[index] = v;
        }
    }
    #[inline] pub fn bump_image_content_gen(&mut self) {
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
        self.bump_all_image_content_versions();
    }
    #[inline] pub fn bump_image_structural_gen_only(&mut self) { self.image_structural_gen = self.image_structural_gen.wrapping_add(1).max(1); }
    #[inline] pub fn bump_image_structural_gen(&mut self) { self.bump_image_structural_gen_only(); self.bump_image_content_gen(); }
    pub fn resize_image_versions(&mut self, len: usize) {
        self.page_bindings.image_versions.resize(len, 0);
        self.page_bindings.image_content_versions.resize(len, 0);
        self.page_bindings.uploaded_image_slots.resize_with(len, Vec::new);
    }
    pub fn clear_image_version(&mut self, index: usize) {
        self.page_bindings.image_versions[index] = 0;
        self.page_bindings.bump_image_mutation();
        if let Some(slots) = self.page_bindings.uploaded_image_slots.get_mut(index) { slots.clear(); }
        self.bump_image_structural_gen_only();
    }
    pub fn sync_uploaded_image_slots(&mut self, page: usize, images: &rune_image::pixels::ImageAtlas) {
        self.page_bindings.sync_uploaded_image_slots(page, images);
    }
    pub fn bump_image_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
        self.bump_image_structural_gen_only();
    }
    pub fn bump_image_version_preserving_uvs(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
    }
    pub fn bump_image_page_content(&mut self, page: usize) {
        let v = self.page_bindings.alloc_version();
        if let Some(slot) = self.page_bindings.image_content_versions.get_mut(page) { *slot = v; }
        self.page_bindings.bump_image_mutation();
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
    }
    pub fn truncate_glyph_versions(&mut self, len: usize) { self.page_bindings.glyph_versions.truncate(len); }
    pub fn push_glyph_version(&mut self) { let v = self.page_bindings.alloc_version(); self.page_bindings.glyph_versions.push(v); }
    pub fn bump_glyph_version(&mut self, index: usize) { let v = self.page_bindings.alloc_version(); self.page_bindings.glyph_versions[index] = v; }
    pub fn bump_all_glyph_versions(&mut self, len: usize) {
        self.page_bindings.glyph_versions.resize(len, 0);
        for index in 0..len { let v = self.page_bindings.alloc_version(); self.page_bindings.glyph_versions[index] = v; }
    }
    pub fn clear_images(&mut self) {
        self.page_bindings.image_versions.clear();
        self.page_bindings.image_content_versions.clear();
        self.page_bindings.uploaded_image_slots.clear();
        self.page_bindings.bump_image_mutation();
    }
    pub fn on_upload_loss(&mut self) { self.bump_atlas_structural_gen(); self.bump_image_structural_gen(); }
    #[inline] pub fn transform_edges_to_screen(&self, _: usize, edges: [f32; 4], _: bool) -> Option<[f32; 4]> {
        edges.iter().all(|v| v.is_finite()).then_some(edges)
    }
    #[inline] pub fn enclosing_layer_sig_for_instance(&self, _: u32) -> Option<Option<crate::damaged::EnclosingLayerSig>> { Some(None) }
}

fn element_shader_eq(a: &element_shader::ElementShaderDraw, b: &element_shader::ElementShaderDraw) -> bool {
    a.layer_instance == b.layer_instance && a.state_hash == b.state_hash && a.param_count == b.param_count
        && a.pending == b.pending && a.scale.to_bits() == b.scale.to_bits() && a.time.to_bits() == b.time.to_bits()
        && a.logical_size.map(f32::to_bits) == b.logical_size.map(f32::to_bits)
        && a.element_rect.map(f32::to_bits) == b.element_rect.map(f32::to_bits)
        && a.spec.content_hash() == b.spec.content_hash()
        && (std::ptr::eq(a.spec.entry_point(), b.spec.entry_point()) || a.spec.entry_point() == b.spec.entry_point())
        && (std::ptr::eq(a.spec.source(), b.spec.source()) || a.spec.source() == b.spec.source())
        && a.params.iter().zip(&b.params).all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

impl Renderer {
    #[inline] pub fn target_bytes(_: &Target) -> u64 { 0 }
    #[inline] pub fn isolates(&self, _: usize) -> bool { false }
    #[inline] pub fn add_layer_format(&mut self, _: &rune_gpu::Device, _: rune_gpu::TextureFormat) {}
    #[inline] pub fn blur_passes(&self) -> usize { 0 }
    #[inline] pub(crate) fn layer_parent_key(&self, _: Option<usize>) -> Option<(u64, u32)> { None }
    #[inline] pub fn layer_blend(&self, _: Option<usize>) -> Blend { Blend::SourceOver }
    #[cfg(feature = "media")] #[inline] pub fn position_layer_surfaces(&self, _: &rune_gpu::Queue) {}
    #[inline] pub fn drop_layer_pipelines(&mut self, _: bool) {}
    #[inline] pub fn drop_layer_blur(&mut self) {}
    #[inline] pub fn rebind_layers(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn rebind_active_composites(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn rebind_spare_targets_for_shrink(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn trim_layer_slabs(&mut self) {}
    #[inline] pub fn refresh_layer_bindings(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn maybe_expire_aged_spares(&mut self, _: &rune_gpu::Device) -> bool { false }
    #[inline] pub(crate) fn tick_retained_age_and_expire_spares(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub fn trim_spare_to_warm(&mut self) {}
    #[inline] pub(crate) fn record_tiled_layer_reads(&self, _: &mut rune_gpu::CommandEncoder) {}
    #[inline] pub fn has_pending_tile_renders(&self) -> bool { false }
    #[inline] pub fn sync_resident_cache_tiles(&mut self, out: &mut HashMap<u64, ResidentTileEntry>) { if !out.is_empty() { out.clear(); } }
    #[inline] pub fn sync_resident_caches(&self, out: &mut HashMap<u64, u64>) { if !out.is_empty() { out.clear(); } }
    #[inline] pub fn encode_layers(&self, encoder: &mut rune_gpu::CommandEncoder) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_with(&self, encoder: &mut rune_gpu::CommandEncoder, _: &mut EffectHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_with_backdrop(&self, encoder: &mut rune_gpu::CommandEncoder, _: &mut EffectBackdropHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_timed(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub(crate) fn encode_layers_timed_inner(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>) -> bool { self.flush_uploads(encoder); false }
    #[inline] pub(crate) fn encode_layers_timed_for_rects(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>, _: Option<&[[u32; 4]]>) -> bool { self.flush_uploads(encoder); false }
    #[inline] pub fn effect_target(&self, _: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> { Some((None, None)) }
    #[inline] pub fn layer_has_shader(&self, _: Option<usize>) -> bool { false }
    #[inline] pub fn target_frame(&self, _: Option<usize>) -> ([f32; 2], [u32; 2]) { ([0.0, 0.0], [self.layers.viewport.0, self.layers.viewport.1]) }
    #[inline] pub fn layer_stats(&self) -> LayerStats { LayerStats::default() }
    #[inline] pub fn collect_layer_and_blur_residency(&self, _: &mut OwnerResidency, _: &mut OwnerResidency) {}
    #[inline] pub fn collect_layer_gpu_resources(&self, _: &mut crate::residency::GpuResourceUsage) {}
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))] #[inline] pub fn clear_layer_cache_tags(&mut self) {}
    #[cfg(target_os = "windows")] pub fn clear_dx12_shader_cache(_: &rune_gpu::Device) -> usize { 0 }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))] #[inline] pub fn precheck_layer_features(&mut self, _: &rune_gpu::Device, _: &[Instance]) {}

    pub fn layer_composite_pipeline(&self, format: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline {
        if format == self.format && let Some(p) = self.pinned.as_deref().and_then(|p| p.get(variant::PINNED_SLOT_LAYER)).and_then(Option::as_ref) {
            return p;
        }
        self.extra.iter().find(|(f, _)| *f == format).map_or(&self.pipeline, |(_, p)| p)
    }

    #[inline]
    pub fn draw_layer_range(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        let include_end = range.end == self.count;
        self.draw_plain(pass, format, range, target, include_end, hook);
    }

    pub fn validate_layer_range(&self, range: &Range<u32>) {
        assert!(range.start <= self.count && range.end <= self.count, "draw_range {range:?} exceeds instance count {}", self.count);
    }

    #[inline]
    pub(crate) fn draw_culled_layer_runs(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, runs: &[Range<u32>], hook: &mut EffectBackdropHook<'_>, _: &mut Vec<usize>) {
        for run in runs { self.draw_plain(pass, format, run.clone(), None, run.end == self.count, hook); }
    }

    #[inline]
    pub(crate) fn prepare_frame_layers(&mut self, _: &rune_gpu::Device, _: &rune_gpu::Queue, _: &[Instance], viewport: (u32, u32), _: &rune_staging::Staging, _: &mut dyn GlyphAtlas, _: bool, _: bool, _: Option<usize>, _: bool, _: u64) {
        self.layers.viewport = viewport;
    }

    #[inline] pub(crate) fn prepare_layer_shader_impl(&mut self, _: &rune_gpu::Device, _: &rune_staging::Staging, _: usize, _: usize, _: [f32; 4]) {}
    #[inline] pub(crate) fn check_layer_shaders_impl(&mut self, _: &rune_gpu::Device) {}

    #[inline]
    pub fn prepare_layers_inner(&mut self, _: &rune_gpu::Device, _: &rune_gpu::Queue, _: &[Instance], viewport: (u32, u32), _: bool) {
        self.layers.viewport = viewport;
    }

    pub fn sync_effect_slices(
        &mut self, shaders: &[element_shader::ElementShaderDraw], masks: &[mask::LayerMaskDraw],
        motion_blurs: &[motion_blur::LayerMotionBlurDraw], scroll_fade_blurs: &[scroll_fade_blur::LayerScrollFadeBlurDraw],
        drop_shadows: &[drop_shadow::LayerDropShadowDraw], backdrop_filters: &[backdrop_blur::BackdropFilterDraw],
    ) {
        if self.layers.pending_shaders.len() != shaders.len() || !self.layers.pending_shaders.iter().zip(shaders).all(|(a, b)| element_shader_eq(a, b)) {
            self.set_element_shaders(shaders);
        }
        if self.layers.pending_masks.as_slice() != masks { self.set_layer_masks(masks); }
        if self.layers.pending_motion_blurs.as_slice() != motion_blurs { self.set_layer_motion_blurs(motion_blurs); }
        if self.layers.pending_scroll_fade_blurs.as_slice() != scroll_fade_blurs { self.set_layer_scroll_fade_blurs(scroll_fade_blurs); }
        if self.layers.pending_drop_shadows.as_slice() != drop_shadows { self.set_layer_drop_shadows(drop_shadows); }
        if self.layers.pending_backdrop_filters.as_slice() != backdrop_filters { self.set_backdrop_filters(backdrop_filters); }
    }

    pub fn set_cache_budget(&mut self, bytes: u64) { self.layers.budget_sync = BudgetSync::Explicit; self.layers.cache_budget = bytes; }
    pub fn cache_budget(&self) -> u64 {
        match self.layers.budget_sync {
            BudgetSync::Default(applied) if self.layers.cache_budget == applied => {
                default_cache_budget_for_bpp(self.layer_format().block_copy_size(None).map_or(BUDGET_REF_BPP, u64::from))
            }
            _ => self.layers.cache_budget,
        }
    }

    pub fn invalidate_layer_format(&mut self, old_layer_fmt: rune_gpu::TextureFormat) {
        self.disarm_pose();
        self.layers.element_shaders = None;
        self.element_shader_worker.cancel_pending();
        if !self.layers.is_explicit_format(old_layer_fmt) {
            self.extra.retain(|(f, _)| *f != old_layer_fmt);
            if old_layer_fmt != self.format { self.backdrops.retain(|bd| bd.format != old_layer_fmt); }
        }
        self.invalidate_damage();
        self.backdrop_blur = None;
        self.effect_warm.shader_changed();
        self.breakers.reset_all();
        self.sync_layers_and_staging_gauges();
    }

    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub fn report_pools(&self) {
        static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        static ONCE: std::sync::Once = std::sync::Once::new();
        let tb = super::residency::texture_logical_bytes;
        let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
            let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
            format!("{name} {n} {bytes}\n")
        };
        let (mut img_n, mut img_b) = (0usize, 0u64);
        self.for_each_unique_image_texture(|_, t| { img_n += 1; img_b += tb(t); });
        *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = [
            "layer-live 0 0\nlayer-cache-live 0 0\nlayer-retained 0 0\nlayer-spare 0 0\n".into(),
            pool("backdrops", &mut self.backdrops.iter().map(|b| tb(&b.texture))),
            pool("glyph-atlas", &mut std::iter::once(self.atlas.as_ref()).chain(self.atlas_pages.iter().map(|p| p.0.as_ref())).map(tb)),
            format!("image-pages {img_n} {img_b}\n"),
            self.format_residency_pools(),
        ].concat();
        ONCE.call_once(|| procwatch::alloc::sites::contribute("rune-gpu", || POOLS.lock().unwrap_or_else(|e| e.into_inner()).clone()));
    }

    pub fn backdrop_frame(&self, (vw, vh): (u32, u32), _: bool) -> ([u32; 2], [u32; 2]) {
        if self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0) {
            return ([0, 0], [vw.max(1), vh.max(1)]);
        }
        ([0, 0], [pass::BACKDROP_STEP, pass::BACKDROP_STEP])
    }

    pub fn prepare_backdrops(&mut self, device: &rune_gpu::Device, viewport: (u32, u32), cull_root_blurs: bool) {
        if self.effects.is_empty() && self.backdrops.is_empty() { self.backdrop_used = false; return; }
        let main_used = self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0);
        self.backdrop_used = main_used;
        let (main_format, layer_fmt) = (self.format, self.layer_format());
        let explicit_layer_target = self.layers.is_explicit_format(layer_fmt);
        if main_used {
            let (origin, size) = self.backdrop_frame(viewport, cull_root_blurs);
            self.ensure_backdrop(device, main_format, origin, size);
            for index in 0..self.extra.len() {
                let fmt = self.extra[index].0;
                if fmt != layer_fmt || explicit_layer_target { self.ensure_backdrop(device, fmt, origin, size); }
            }
        }
        let extra = &self.extra;
        self.backdrops.retain_mut(|bd| {
            let is_main_extra = (bd.format != layer_fmt || explicit_layer_target) && extra.iter().any(|(f, _)| *f == bd.format);
            (main_used && (bd.format == main_format || is_main_extra))
                || bd.retention.step(pass::BackdropRetentionEvent::Unused) == pass::BackdropRetentionEffect::Keep
        });
    }

    pub fn drop_shader_modules(&mut self) {
        if let Some(cache) = self.shader_cache_for_trim() { cache.drop_shader_modules(); }
        self.apply_shader_purge(ShaderEffect::Purge);
    }

    fn shader_cache_for_trim(&self) -> Option<crate::pipelines::cache::CacheHandle> {
        #[cfg(not(target_arch = "wasm32"))] { self.pipeline_cache.as_ref()?.upgrade() }
        #[cfg(target_arch = "wasm32")] { crate::pipelines::cache::for_device(&self.live_device_for_trim()?) }
    }

    fn apply_shader_purge(&mut self, effect: ShaderEffect) { if effect != ShaderEffect::Keep { self.shader = None; } }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn release_pipeline_cache(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
        if let Some(cache) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) { cache.release_disk_cache(); }
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() { rune_gpu::metal::drop_builtin_shader_library(&device); }
        self.trim_metal_spares_at_rest();
    }

    pub fn give_back(&mut self, all: bool, _: &mut HashMap<u64, u64>, images: &ImageAtlas) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let released_damage = if all { self.release_damage_retained() } else { self.trim_damage_idle() };
        #[cfg(target_arch = "wasm32")]
        let released_damage = if all { let had = self.retained_damage_residency().is_some(); self.release_damage_copy(); had } else { false };
        self.release_gpu_timer();
        if all {
            if images.is_gpu_budget_active() {
                let _ = self.reset_drawn_frame_buffers_for_give_back();
                self.prune_images(images);
            } else {
                self.clear_images();
                #[cfg(not(target_arch = "wasm32"))]
                let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &std::collections::HashSet::new(), rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
            }
            #[cfg(not(target_arch = "wasm32"))] self.cancel_lcd_build();
            self.uploads.give_back_rect();
            self.uploads.give_back_instances();
        } else {
            self.prune_images(images);
            #[cfg(not(target_arch = "wasm32"))]
            if !images.is_gpu_budget_active() {
                let keep = images.active_gpu_slot_ptrs();
                let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &keep, rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
            }
            self.uploads.shrink_idle();
            #[cfg(not(target_arch = "wasm32"))] self.clear_damage_loop_units();
        }
        self.backdrops.clear();
        self.backdrop_blur = None;
        crate::upload::drain_pending_head_drops();
        self.shrink_idle_text_textures();
        if !all { self.uploads.trim_oversized(); }
        self.disarm_pose();
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))] { self.reap_lcd_workers(); self.reap_compact_glyph_workers(); }
        self.drop_shader_modules();
        #[cfg(not(target_arch = "wasm32"))] self.release_pipeline_cache();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))] self.report_pools();
        released_damage
    }

    pub fn trim_unused(&mut self, _: &mut HashMap<u64, u64>, images: &ImageAtlas) {
        let now = rune_core::time::now();
        self.trim_damage_active_at(now);
        let _ = self.trim_unfocused_resources(now);
        self.prune_images(images);
        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_gpu_budget_active() && !self.uploads.block_images.standalone_textures.is_empty() {
            crate::upload::worker::touch_active_for_device(self.device_key.as_u64(), &images.active_gpu_slot_ptrs(), now);
        }
        if !self.backdrop_used { self.backdrops.clear(); }
        else { self.backdrops.retain(|bd| bd.retention == pass::BackdropRetention::Active); }
        self.backdrop_blur = None;
        self.shrink_idle_text_textures();
        self.disarm_pose();
        self.uploads.trim_oversized();
        #[cfg(not(target_arch = "wasm32"))] let startup_settled = self.pinned.is_some() && !self.pinned_building.is_building();
        #[cfg(target_arch = "wasm32")] let startup_settled = true;
        if startup_settled && let Some(cache) = self.shader_cache_for_trim() {
            cache.trim_shader_modules(now, |effect| self.apply_shader_purge(effect));
        }
        let demoted = self.uploads.trim_unused_shadow(now);
        #[cfg(not(target_arch = "wasm32"))] if demoted { self.clear_damage_loop_units(); }
        #[cfg(target_arch = "wasm32")] let _ = demoted;
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))] { self.reap_lcd_workers(); self.reap_compact_glyph_workers(); }
        self.trim_unused_volatile_at_rest();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))] self.report_pools();
    }

    pub fn trim_uploads(&self) { self.uploads.trim(); self.sync_staging_cpu_gauge(); }
    pub fn has_oversized_uploads_in_flight(&self) -> bool { self.uploads.has_oversized_in_flight() }

    #[inline]
    pub fn sync_staging_cpu_gauge(&self) {
        if !procwatch::gauges_enabled() { return; }
        let staging_cpu = self.uploads.staging.as_ref().map_or(0, rune_staging::Staging::cpu_heap_bytes)
            .saturating_add(self.uploads.frame_writes.as_ref().map_or(0, rune_staging::Staging::cpu_heap_bytes));
        self.layers.staging_cpu_gauge.lock().unwrap_or_else(|e| e.into_inner()).set(staging_cpu);
    }
    #[inline] pub fn sync_layers_and_staging_gauges(&mut self) { self.sync_staging_cpu_gauge(); }

    pub fn collect_layer_surface_residency(&self, tally: &mut LayerTally<'_>, _: &mut OwnerResidency) {
        if let Some((dmg_bytes, dmg_count, current)) = self.retained_damage_residency_with_count() {
            let used = if current { dmg_bytes } else { 0 };
            if current && cfg!(target_arch = "wasm32") { tally.add_pinned(C::RetainedDamage, dmg_bytes, used, dmg_count); }
            else { tally.add_evictable(C::RetainedDamage, dmg_bytes, used, dmg_count); }
        }
    }
}
