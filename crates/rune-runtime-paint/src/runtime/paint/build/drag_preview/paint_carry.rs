//! The snapshot guard both nested paint passes share: it restores the live frame's emissive
//! outputs and per-node scratch when an isolated subtree capture or in-app drag preview ends.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::ops::{Deref, DerefMut, Range};

use crate::runtime::RuntimeCore;
use crate::runtime::paint::cache_layer::AnotherFrame;

struct SavedKeep {
    recording: bool,
    dot_cycles_len: usize,
    node_unquantized_tri: bool,
    cycles: crate::runtime::paint::keep::cycle::CyclePaint,
}

struct SavedFast {
    had_painted_loop: bool,
    node_unshiftable_shape: bool,
    node_clip_culled_shape: bool,
    retained_unquantized_tri: bool,
    retained_unshiftable_shape: bool,
    had_unkeepable_image: bool,
    pending_shape_slot: Option<crate::runtime::paint::content::shape_patch::PendingShapeSlot>,
}

/// Snapshot of everything a nested paint pass (`prepare_subtree_capture`, `paint_at_scale`, or an
/// in-app drag preview) can append to: the emissive outputs, their presence flags, the per-node
/// scratch vectors indexed by node, and live `PaintKeep` / `CyclePaint` tracking. Create one with
/// [`RuntimeCore::carry_paint`] before the nested walk; dropping it puts the live frame's paint
/// state back exactly, including on an early return. The guard borrows the core for the whole pass
/// and derefs to it, so every write the nested walk makes goes through the same `&mut RuntimeCore`;
/// it also turns the native-material modes and `PaintKeep::recording` off for the duration so an
/// isolated pass never asks the shell to show material views or records foreign instance indices.
#[doc(hidden)] pub struct PaintCarry<'a> {
    core: &'a mut RuntimeCore,
    saved_keep: Option<SavedKeep>,
    saved_fast: Option<SavedFast>,
    raw_loop_wake: Option<(f64, f64)>,
    native_materials: bool,
    native_dot_cycles: bool,
    native_carets: bool,
    wayland_blur_materials: bool,
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    windows_acrylic_materials: bool,
    suppress_under_punch: bool,
    materials_len: usize,
    material_fallbacks_len: usize,
    wayland_material_blurs_len: usize,
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    windows_material_draws_len: usize,
    web_images_len: usize,
    native_views_len: usize,
    ca_dot_candidates_len: usize,
    host_dot_cycles_len: usize,
    ca_caret_candidates_len: usize,
    host_carets_len: usize,
    gpu_caret_blink: bool,
    caret_blink_wake_due: Option<f64>,
    in_paint_build: bool,
    ca_seq: u32,
    dot_cycle_ambient: Option<f64>,
    element_shaders_len: usize,
    layer_masks_len: usize,
    layer_motion_blurs_len: usize,
    layer_scroll_fade_blurs_len: usize,
    layer_drop_shadows_len: usize,
    layer_render_effects_len: usize,
    backdrop_filters_len: usize,
    motion_quads_len: usize,
    saved_effect_backdrops: Option<Vec<crate::render::EffectBackdropDraw>>,
    open_sfb_exempt: Vec<(usize, usize, u32, u8)>,
    shader_clocks_active: bool,
    icon_aprons_len: usize,
    scale_frame: Option<AnotherFrame>,
    /// Whether the nested pass's instances stay in the live frame: `true` for an in-app drag
    /// preview, which appends its layers and primitives to `instances`, and `false` for an
    /// isolated subtree capture, which swaps them back out.
    keep_live_instances: bool,
    has_materials: bool,
    has_compositor_markers: bool,
    videos_active: bool,
    animated_icons: bool,
    animated_icons_shown: bool,
    node_animated_icon: bool,
    icon_anim_wake: Option<f64>,
    inh_clips_len: usize,
    inh_cold_len: usize,
    inh_mods_len: usize,
    inh_mods_anim_base: Option<usize>,
    turn_scratch_len: usize,
    offset_snap_now: Vec<Option<([f32; 2], [f32; 2])>>,
    unturned_drawn: Vec<([f32; 4], [f32; 4])>,
    self_origin_delta: Vec<([f32; 2], [f32; 2])>,
    spatial_active_stack: Vec<(usize, u16)>,
    spatial_pretagged: (u16, Range<usize>),
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    pixel_probes: Option<Box<dyn crate::runtime::paint::state::PaintEngineSlot>>,
}

impl Deref for PaintCarry<'_> {
    type Target = RuntimeCore;

    #[inline]
    fn deref(&self) -> &RuntimeCore {
        self.core
    }
}

impl DerefMut for PaintCarry<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut RuntimeCore {
        self.core
    }
}

impl Drop for PaintCarry<'_> {
    fn drop(&mut self) {
        let paint = &mut self.core.paint;
        paint.native_materials = self.native_materials;
        paint.native_dot_cycles = self.native_dot_cycles;
        paint.native_carets = self.native_carets;
        paint.wayland_blur_materials = self.wayland_blur_materials;
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        {
            paint.windows_acrylic_materials = self.windows_acrylic_materials;
            paint.windows_material_draws.truncate(self.windows_material_draws_len);
        }
        paint.suppress_under_punch = self.suppress_under_punch;
        paint.materials.truncate(self.materials_len);
        paint.material_fallbacks.truncate(self.material_fallbacks_len);
        paint.wayland_material_blurs.truncate(self.wayland_material_blurs_len);
        paint.web_images.truncate(self.web_images_len);
        paint.native_views.truncate(self.native_views_len);
        paint.ca_dot_candidates.truncate(self.ca_dot_candidates_len);
        paint.host_dot_cycles.truncate(self.host_dot_cycles_len);
        paint.ca_caret_candidates.truncate(self.ca_caret_candidates_len);
        paint.host_carets.truncate(self.host_carets_len);
        paint.gpu_caret_blink = self.gpu_caret_blink;
        paint.caret_blink_wake_due = self.caret_blink_wake_due;
        paint.in_paint_build.set(self.in_paint_build);
        paint.ca_seq = self.ca_seq;
        paint.dot_cycle_ambient = self.dot_cycle_ambient;
        // A drag preview's layers stay in `instances`, so its element shaders, shader-clock wake,
        // icon aprons and compositor markers stay paired with them, and a preview still settling a
        // scale keeps the frame it asked for. An isolated capture's instances are gone, so the
        // draws, markers and wakes only they justify go with them: no `El::shader` layer marker
        // outlives its `ElementShaderDraw`, no `El::effect` slot is claimed without its instance,
        // and no offscreen icon or scale settle keeps a wake or an apron.
        if !self.keep_live_instances {
            paint.element_shaders.truncate(self.element_shaders_len);
            paint.layer_masks.truncate(self.layer_masks_len);
            paint.layer_motion_blurs.truncate(self.layer_motion_blurs_len);
            paint.layer_scroll_fade_blurs.truncate(self.layer_scroll_fade_blurs_len);
            paint.layer_drop_shadows.truncate(self.layer_drop_shadows_len);
            paint.layer_render_effects.truncate(self.layer_render_effects_len);
            paint.backdrop_filters.truncate(self.backdrop_filters_len);
            paint.spatial.rigid.motion_quads.truncate(self.motion_quads_len);
            if let Some(saved) = self.saved_effect_backdrops.take() {
                paint.effect_backdrops = saved;
            }
            paint.shader_clocks_active = self.shader_clocks_active;
            paint.icon_aprons.truncate(self.icon_aprons_len);
            paint.scale_frame = self.scale_frame;
            paint.has_compositor_markers = self.has_compositor_markers;
        }
        paint.has_materials = self.has_materials;
        paint.videos_active = self.videos_active;
        paint.animated_icons = self.animated_icons;
        paint.animated_icons_shown = self.animated_icons_shown;
        paint.node_animated_icon = self.node_animated_icon;
        paint.icon_anim_wake = self.icon_anim_wake;
        paint.inh_clips.truncate(self.inh_clips_len);
        paint.inh_cold.truncate(self.inh_cold_len);
        paint.inh_mods.truncate(self.inh_mods_len);
        paint.inh_mods_anim_base = self.inh_mods_anim_base;
        paint.turn_scratch.truncate(self.turn_scratch_len);
        paint.offset_snap_now = std::mem::take(&mut self.offset_snap_now);
        paint.unturned_drawn = std::mem::take(&mut self.unturned_drawn);
        paint.self_origin_delta = std::mem::take(&mut self.self_origin_delta);
        paint.spatial.active_stack = std::mem::take(&mut self.spatial_active_stack);
        paint.spatial.pretagged = std::mem::take(&mut self.spatial_pretagged);
        if let Some(saved) = self.saved_keep.take() {
            let k = paint.keep.or_insert();
            k.recording = saved.recording;
            k.dot_cycles.truncate(saved.dot_cycles_len);
            k.node_unquantized_tri = saved.node_unquantized_tri;
            k.cycles = saved.cycles;
        } else if let Some(k) = paint.keep.get_mut() {
            k.recording = false;
            k.dot_cycles.clear();
            k.node_unquantized_tri = false;
            k.cycles = Default::default();
        }
        if !self.keep_live_instances {
            if let Some(saved) = self.saved_fast.take() {
                let f = paint.fast.or_insert();
                f.had_painted_loop = saved.had_painted_loop;
                f.node_unshiftable_shape = saved.node_unshiftable_shape;
                f.node_clip_culled_shape = saved.node_clip_culled_shape;
                f.retained_unquantized_tri = saved.retained_unquantized_tri;
                f.retained_unshiftable_shape = saved.retained_unshiftable_shape;
                f.had_unkeepable_image = saved.had_unkeepable_image;
                f.pending_shape_slot = saved.pending_shape_slot;
            } else if let Some(f) = paint.fast.get_mut() {
                f.had_painted_loop = false;
                f.node_unshiftable_shape = false;
                f.node_clip_culled_shape = false;
                f.retained_unquantized_tri = false;
                f.retained_unshiftable_shape = false;
                f.had_unkeepable_image = false;
                f.pending_shape_slot = None;
            }
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        { paint.pixel_probes = std::mem::take(&mut self.pixel_probes); }
        paint.open_sfb_exempt = std::mem::take(&mut self.open_sfb_exempt);
        if !self.keep_live_instances {
            self.core.motion.set_raw_loop_wake(self.raw_loop_wake);
        }
    }
}

impl PaintBuildDragPreviewPaintCarryCoreExt for RuntimeCore {
    /// Snapshots every emissive output and per-node scratch vector a nested paint pass can append
    /// to, and disables the native-material modes, returning a guard that restores all of it when
    /// dropped. Both the isolated subtree capture and the in-app drag preview paint through this.
    /// `keep_live_instances` says whether the nested pass's instances stay in the live frame: a
    /// drag preview's do (`true`), so the element shaders, shader-clock wake, icon aprons and
    /// compositor markers they justify stay too; an isolated subtree capture's are swapped out
    /// (`false`), so all of that comes back with the live frame's own.
    #[inline]
    fn carry_paint(&mut self, keep_live_instances: bool) -> PaintCarry<'_> {
        // Isolate `PaintKeep` and `CyclePaint` unconditionally so scaled/subtree walks and
        // post-`keep_end` drag previews never append foreign instance indices into
        // `keep.dot_cycles`, mutate `keep.recs`, or clobber `keep.cycles` (leaving `keep.recs`
        // intact for `subtree_end_fast` reads).
        let saved_keep = self.paint.keep.get_mut().map(|k| SavedKeep {
            recording: std::mem::replace(&mut k.recording, false),
            dot_cycles_len: k.dot_cycles.len(),
            node_unquantized_tri: std::mem::replace(&mut k.node_unquantized_tri, false),
            cycles: std::mem::take(&mut k.cycles),
        });
        let saved_fast = if keep_live_instances {
            None
        } else {
            self.paint.fast.get_mut().map(|f| SavedFast {
                had_painted_loop: f.had_painted_loop,
                node_unshiftable_shape: f.node_unshiftable_shape,
                node_clip_culled_shape: f.node_clip_culled_shape,
                retained_unquantized_tri: f.retained_unquantized_tri,
                retained_unshiftable_shape: f.retained_unshiftable_shape,
                had_unkeepable_image: f.had_unkeepable_image,
                pending_shape_slot: f.pending_shape_slot.take(),
            })
        };
        let raw_loop_wake = if keep_live_instances {
            None
        } else {
            self.motion.raw_loop_wake()
        };
        PaintCarry {
            saved_keep,
            saved_fast,
            raw_loop_wake,
            native_materials: std::mem::replace(&mut self.paint.native_materials, false),
            native_dot_cycles: std::mem::replace(&mut self.paint.native_dot_cycles, false),
            native_carets: std::mem::replace(&mut self.paint.native_carets, false),
            wayland_blur_materials: std::mem::replace(&mut self.paint.wayland_blur_materials, false),
            #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
            windows_acrylic_materials: std::mem::replace(&mut self.paint.windows_acrylic_materials, false),
            suppress_under_punch: std::mem::replace(&mut self.paint.suppress_under_punch, true),
            materials_len: self.paint.materials.len(),
            material_fallbacks_len: self.paint.material_fallbacks.len(),
            wayland_material_blurs_len: self.paint.wayland_material_blurs.len(),
            #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
            windows_material_draws_len: self.paint.windows_material_draws.len(),
            web_images_len: self.paint.web_images.len(),
            native_views_len: self.paint.native_views.len(),
            ca_dot_candidates_len: self.paint.ca_dot_candidates.len(),
            host_dot_cycles_len: self.paint.host_dot_cycles.len(),
            ca_caret_candidates_len: self.paint.ca_caret_candidates.len(),
            host_carets_len: self.paint.host_carets.len(),
            gpu_caret_blink: self.paint.gpu_caret_blink,
            caret_blink_wake_due: self.paint.caret_blink_wake_due,
            in_paint_build: self.paint.in_paint_build.get(),
            ca_seq: self.paint.ca_seq,
            dot_cycle_ambient: self.paint.dot_cycle_ambient,
            element_shaders_len: self.paint.element_shaders.len(),
            layer_masks_len: self.paint.layer_masks.len(),
            layer_motion_blurs_len: self.paint.layer_motion_blurs.len(),
            layer_scroll_fade_blurs_len: self.paint.layer_scroll_fade_blurs.len(),
            layer_drop_shadows_len: self.paint.layer_drop_shadows.len(),
            layer_render_effects_len: self.paint.layer_render_effects.len(),
            backdrop_filters_len: self.paint.backdrop_filters.len(),
            motion_quads_len: self.paint.spatial.rigid.motion_quads.len(),
            saved_effect_backdrops: (!keep_live_instances).then(|| std::mem::take(&mut self.paint.effect_backdrops)),
            open_sfb_exempt: std::mem::take(&mut self.paint.open_sfb_exempt),
            shader_clocks_active: self.paint.shader_clocks_active,
            icon_aprons_len: self.paint.icon_aprons.len(),
            scale_frame: self.paint.scale_frame,
            keep_live_instances,
            has_materials: self.paint.has_materials,
            has_compositor_markers: self.paint.has_compositor_markers,
            videos_active: self.paint.videos_active,
            animated_icons: self.paint.animated_icons,
            animated_icons_shown: self.paint.animated_icons_shown,
            node_animated_icon: self.paint.node_animated_icon,
            icon_anim_wake: self.paint.icon_anim_wake,
            inh_clips_len: self.paint.inh_clips.len(),
            inh_cold_len: self.paint.inh_cold.len(),
            inh_mods_len: self.paint.inh_mods.len(),
            inh_mods_anim_base: self.paint.inh_mods_anim_base,
            turn_scratch_len: self.paint.turn_scratch.len(),
            offset_snap_now: std::mem::take(&mut self.paint.offset_snap_now),
            unturned_drawn: std::mem::take(&mut self.paint.unturned_drawn),
            self_origin_delta: std::mem::take(&mut self.paint.self_origin_delta),
            spatial_active_stack: std::mem::take(&mut self.paint.spatial.active_stack),
            spatial_pretagged: std::mem::take(&mut self.paint.spatial.pretagged),
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            pixel_probes: std::mem::take(&mut self.paint.pixel_probes),
            core: self,
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildDragPreviewPaintCarryCoreExt {
    fn carry_paint(&mut self, keep_live_instances: bool) -> PaintCarry<'_>;
}
