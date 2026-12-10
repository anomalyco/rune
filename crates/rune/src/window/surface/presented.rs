#[cfg(test)]
use crate::compose::Compositor;
use crate::runtime::{Runtime, RuntimeCore};

/// Whether a compositor draws motion of its own (`Compositor::animating`): its window never
/// rests, and a due timer draws.
#[cfg(test)]
pub(in crate::window) fn composing<S: 'static>(comp: Option<&dyn Compositor<S>>) -> bool {
    comp.is_some_and(|c| c.animating())
}

/// Host surface presentation state beyond `wgpu::SurfaceConfiguration` that changes output pixels
/// or swap-chain identity even when `RuntimeCore::instances` are byte-identical.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PresentedSurface {
    /// `Win::swap_generation()` (`0` when the host has no GPU swap chain).
    pub(crate) swap: u64,
    /// Whether the window runs a straight-alpha conversion pass (`Win::alpha`).
    pub(crate) has_alpha: bool,
    /// Client-side bottom corner radius in device pixels (`Host::corner_radius`).
    pub(crate) corners: f32,
}

#[inline]
fn canon_f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

#[inline]
fn fade_stops_bits(stops: [f32; 2]) -> [u32; 2] {
    [canon_f32_bits(stops[0]), canon_f32_bits(stops[1])]
}

#[inline]
fn same_element_shader(
    a: &crate::render::ElementShaderDraw,
    b: &crate::render::ElementShaderDraw,
) -> bool {
    a.layer_instance == b.layer_instance
        && a.state_hash == b.state_hash
        && a.spec.content_hash() == b.spec.content_hash()
        && a.param_count == b.param_count
        && a.logical_size.map(canon_f32_bits) == b.logical_size.map(canon_f32_bits)
        && a.element_rect.map(canon_f32_bits) == b.element_rect.map(canon_f32_bits)
        && canon_f32_bits(a.scale) == canon_f32_bits(b.scale)
        && canon_f32_bits(a.time) == canon_f32_bits(b.time)
        && a.params.iter().zip(&b.params).all(|(x, y)| x.map(canon_f32_bits) == y.map(canon_f32_bits))
}

/// Conservative, fail-closed runtime guard for resting producer-only app invalidations
/// (`QuietOrigin::App`). Checked both before stepping (when selecting `Gate::QuietTimer`) and
/// after stepping (inside `WindowFrame::is_unchanged`). Any native surface/material/view/video,
/// shader/mask/motion-blur, retained output, pending input/live/callback/capture, or dirty
/// passive/active versioned shape immediately fails closed so the frame draws normally.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resting_app_runtime_eligible(rt: &RuntimeCore) -> bool {
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    if !rt.paint.windows_material_draws().is_empty() {
        return false;
    }
    rt.live_visible()
        && !rt.has_pending_input()
        && !rt.keys_queued()
        && !rt.drag_ends_pending()
        && !rt.has_active_pointer_interaction()
        && !rt.paint.has_compositor_markers()
        && !rt.live_pending()
        && !rt.text.async_fallbacks_ready()
        && rt.host.window_frame.is_none()
        && rt.host.window_opacity.is_none()
        && !rt.host.urgent_frame
        && !rt.has_pending_frame_captures()
        && !rt.has_pending_subtree_captures()
        && !rt.has_pending_after_presented()
        && !rt.has_dirty_versioned_shape()
        && !rt.has_active_retained_layers()
        && !rt.has_busy_retained_layers()
        && !rt.has_uncomposited_retained_frame()
        && !rt.paint.has_presenter()
        && rt.surfaces.is_empty()
        && rt.system_materials().is_empty()
        && rt.native_views().is_empty()
        && rt.paint.host_dot_cycles().is_empty()
        && rt.paint.wayland_material_blurs().is_empty()
        && !rt.paint.videos_active()
        && !rt.paint.animated_icons()
        && !rt.paint.shader_clocks_active()
        && rt.element_shaders().is_empty()
        && rt.layer_masks().is_empty()
        && rt.layer_motion_blurs().is_empty()
        && rt.backdrop_filters().is_empty()
        && rt.images.pages.iter().all(|p| p.dirty.is_none())
        && rt.images.all_shown_current()
}

/// What an idle window's last frame drew. A timer or resting producer-only app invalidation that
/// wakes the window builds a frame before taking a drawable; when it would draw these same pixels
/// into the same swap chain with no pending host side effects, nothing is acquired or presented.
/// A compositor's frame lets the window rest but never counts as the same: it may draw
/// differently from the same instances.
pub(crate) struct Presented {
    valid: bool,
    instances: Vec<crate::render::Instance>,
    surfaces: Vec<crate::native_surface::SurfaceStamp>,
    materials: Vec<crate::system_material::MaterialDraw>,
    native_views: Vec<crate::native_view::NativeViewStamp>,
    host_dot_cycles: Vec<crate::runtime::HostDotCycleDraw>,
    element_shaders: Vec<crate::render::ElementShaderDraw>,
    layer_masks: Vec<crate::render::LayerMaskDraw>,
    layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    clear: [f32; 4],
    fade_stops: [u32; 2],
    size: (u32, u32),
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    swap: u64,
    has_alpha: bool,
    corners_bits: u32,
    srgb: bool,
    scale: f32,
    window_scale: f32,
    transparent: bool,
    composed: bool,
    has_compositor_markers: bool,
    atlas_rasterized: u64,
    atlas_resets: u64,
    outlines_gen: u64,
}

impl Presented {
    /// Whether `this` currently holds a valid resting frame snapshot. An invalidated `Some(_)`
    /// keeps its `instances`/`surfaces` heap capacity alive for the next idle settle.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn is_valid(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.valid)
    }

    /// Whether this snapshot is valid, uncomposed, and matches the live surface's swap-chain
    /// generation, alpha pass, and client-side corner radius.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn matches_surface(&self, surface: PresentedSurface) -> bool {
        self.valid
            && !self.composed
            && !self.has_compositor_markers
            && self.swap == surface.swap
            && self.has_alpha == surface.has_alpha
            && self.corners_bits == canon_f32_bits(surface.corners)
    }

    /// Marks any recorded snapshot invalid while retaining its `instances`/`surfaces` capacity.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn invalidate(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
            p.instances.clear();
            p.surfaces.clear();
            p.materials.clear();
            p.native_views.clear();
            p.host_dot_cycles.clear();
            p.element_shaders.clear();
            p.layer_masks.clear();
            p.layer_motion_blurs.clear();
            p.backdrop_filters.clear();
        }
    }

    /// After a frame: whether the window goes idle, and the frame it rests on until anything
    /// asks for another. `moving`: motion, a compositor or a window frame in flight; `next_tick`:
    /// the running display link's next tick; `rests`: the window may rest on this frame (shown,
    /// and no trace counting frames). A frame that left work for the next one doesn't settle:
    /// a compositor may update or invalidate the state while it draws.
    #[cfg(test)]
    #[inline(always)]
    pub(in crate::window) fn settle<S: 'static>(this: &mut Option<Self>, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration,
        moving: bool, next_tick: Option<crate::time::Instant>, rests: bool, composed: bool) -> bool {
        Self::settle_core(this, rt.core(), config, moving, next_tick, rests, composed)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn settle_core(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration,
        moving: bool, next_tick: Option<crate::time::Instant>, rests: bool, composed: bool) -> bool {
        Self::settle_surface(this, rt, config, PresentedSurface::default(), moving, next_tick, rests, composed)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_surface(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface, moving: bool, next_tick: Option<crate::time::Instant>, rests: bool, composed: bool) -> bool {
        let idle = !(moving || rt.stale() || rt.live_pending() || rt.text.async_fallbacks_ready() || rt.host.window_frame.is_some() || rt.host.window_opacity.is_some()
            || rt.has_pending_frame_captures()
            || rt.has_pending_subtree_captures()
            || rt.has_pending_after_presented()
            || rt.paint.shader_clocks_active()
            || rt.paint.videos_active()
            || rt.paint.animated_icons()
            || super::pacing::timer_wants_frame_core(rt, next_tick));
        if idle && rests { Self::record_surface(this, rt, config, surface, composed) } else { Self::invalidate(this) }
        idle
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn record<S: 'static>(this: &mut Option<Self>, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration, composed: bool) {
        Self::record_core(this, rt.core(), config, composed);
    }

    #[inline(always)]
    pub(crate) fn record_core(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, composed: bool) {
        Self::record_surface(this, rt, config, PresentedSurface::default(), composed);
    }

    pub(crate) fn record_surface(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, surface: PresentedSurface, composed: bool) {
        let (clear, fade_stops, size, srgb, scale, window_scale, transparent) = (
            rt.clear_color(),
            fade_stops_bits(rt.fade_stops()),
            (config.width, config.height),
            rt.srgb_blend(),
            rt.env.scale,
            rt.window_scale(),
            rt.transparent,
        );
        let corners_bits = canon_f32_bits(surface.corners);
        let has_compositor_markers = rt.paint.has_compositor_markers();
        let (atlas_rasterized, atlas_resets, outlines_gen) = (rt.text.atlas.rasterized(), rt.text.atlas.resets(), rt.text.atlas.outlines.generation());
        let p = this.get_or_insert_with(|| Self {
            valid: true,
            instances: Vec::new(),
            surfaces: Vec::new(),
            materials: Vec::new(),
            native_views: Vec::new(),
            host_dot_cycles: Vec::new(),
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            backdrop_filters: Vec::new(),
            clear,
            fade_stops,
            size,
            format: config.format,
            alpha_mode: config.alpha_mode,
            swap: surface.swap,
            has_alpha: surface.has_alpha,
            corners_bits,
            srgb,
            scale,
            window_scale,
            transparent,
            composed,
            has_compositor_markers,
            atlas_rasterized,
            atlas_resets,
            outlines_gen,
        });
        p.valid = true;
        p.surfaces.clear();
        p.materials.clear();
        p.native_views.clear();
        p.host_dot_cycles.clear();
        p.element_shaders.clear();
        p.layer_masks.clear();
        p.layer_motion_blurs.clear();
        p.backdrop_filters.clear();
        if composed {
            p.instances.clear();
        } else {
            p.instances.clone_from(&rt.instances);
            p.surfaces.extend(rt.surfaces.iter().map(crate::native_surface::SurfaceDraw::stamp));
            p.materials.extend_from_slice(rt.system_materials());
            p.native_views.extend(rt.native_views().iter().map(crate::native_view::NativeViewDraw::stamp));
            p.host_dot_cycles.extend_from_slice(rt.paint.host_dot_cycles());
            p.element_shaders.extend_from_slice(rt.element_shaders());
            p.layer_masks.extend_from_slice(rt.layer_masks());
            p.layer_motion_blurs.extend_from_slice(rt.layer_motion_blurs());
            p.backdrop_filters.extend_from_slice(rt.backdrop_filters());
        }
        p.clear = clear;
        p.fade_stops = fade_stops;
        p.size = size;
        p.format = config.format;
        p.alpha_mode = config.alpha_mode;
        p.swap = surface.swap;
        p.has_alpha = surface.has_alpha;
        p.corners_bits = corners_bits;
        p.srgb = srgb;
        p.scale = scale;
        p.window_scale = window_scale;
        p.transparent = transparent;
        p.composed = composed;
        p.has_compositor_markers = has_compositor_markers;
        p.atlas_rasterized = atlas_rasterized;
        p.atlas_resets = atlas_resets;
        p.outlines_gen = outlines_gen;
    }

    /// Whether a quiet frame `rt` built before taking a drawable can go without one: nothing
    /// moves or waits, no timer wants the display link's next tick (`next_tick`), and it draws
    /// what this frame did.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn unchanged<S: 'static>(&self, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration, animating: bool,
        next_tick: Option<crate::time::Instant>) -> bool {
        self.unchanged_core(rt.core(), config, animating, next_tick)
    }

    #[inline(always)]
    pub(crate) fn unchanged_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, animating: bool,
        next_tick: Option<crate::time::Instant>) -> bool {
        self.unchanged_surface(rt, config, PresentedSurface::default(), animating, next_tick)
    }

    pub(crate) fn unchanged_surface(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, surface: PresentedSurface,
        animating: bool, next_tick: Option<crate::time::Instant>) -> bool {
        self.valid && !animating && !rt.has_pending_input() && !rt.keys_queued() && !rt.drag_ends_pending()
            && !rt.live_pending() && !rt.text.async_fallbacks_ready()
            && rt.host.window_frame.is_none() && rt.host.window_opacity.is_none()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && !super::pacing::timer_wants_frame_core(rt, next_tick)
            && self.same_surface(rt, config, surface)
    }

    /// Whether `rt`'s built frame draws what this one did: the same instances, `SurfaceDraw`
    /// stamps, `MaterialDraw` entries (at the same `window_scale`), and independent paint state
    /// into the same swap-chain generation and surface configuration, with no glyph or image
    /// upload waiting, and no compositor drawing outside them.
    #[cfg(test)]
    #[inline(always)]
    pub(in crate::window) fn same<S: 'static>(&self, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration) -> bool {
        self.same_core(rt.core(), config)
    }

    #[cfg(test)]
    #[inline(always)]
    fn same_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration) -> bool {
        self.same_surface(rt, config, PresentedSurface::default())
    }

    pub(crate) fn same_surface(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, surface: PresentedSurface) -> bool {
        let atlas = &rt.text.atlas;
        self.valid && !self.composed
            && !self.has_compositor_markers
            && !rt.paint.has_compositor_markers()
            && self.size == (config.width, config.height)
            && self.format == config.format
            && self.alpha_mode == config.alpha_mode
            && self.swap == surface.swap
            && self.has_alpha == surface.has_alpha
            && self.corners_bits == canon_f32_bits(surface.corners)
            && self.srgb == rt.srgb_blend()
            && self.scale == rt.env.scale
            && self.window_scale == rt.window_scale()
            && self.clear == rt.clear_color()
            && self.fade_stops == fade_stops_bits(rt.fade_stops())
            && self.transparent == rt.transparent
            && !rt.paint.shader_clocks_active()
            && !rt.paint.videos_active()
            && !rt.paint.animated_icons()
            && self.materials.as_slice() == rt.system_materials()
            && self.host_dot_cycles.as_slice() == rt.paint.host_dot_cycles()
            && self.native_views.len() == rt.native_views().len()
            && self.native_views.iter().zip(rt.native_views()).all(|(shown, draw)| *shown == draw.stamp())
            && self.surfaces.len() == rt.surfaces.len()
            && self.surfaces.iter().zip(&rt.surfaces).all(|(shown, draw)| *shown == draw.stamp())
            && self.element_shaders.len() == rt.element_shaders().len()
            && self.element_shaders.iter().zip(rt.element_shaders()).all(|(shown, draw)| same_element_shader(shown, draw))
            && self.layer_masks.as_slice() == rt.layer_masks()
            && self.layer_motion_blurs.as_slice() == rt.layer_motion_blurs()
            && self.backdrop_filters.as_slice() == rt.backdrop_filters()
            && self.atlas_rasterized == atlas.rasterized()
            && self.atlas_resets == atlas.resets()
            && self.outlines_gen == atlas.outlines.generation()
            && atlas.dirty.is_none()
            && atlas.pages.iter().all(|p| p.dirty.is_none())
            && !atlas.has_pending_fills()
            && rt.images.pages.iter().all(|p| p.dirty.is_none())
            && rt.images.all_shown_current()
            && bytemuck::cast_slice::<_, u8>(&self.instances) == bytemuck::cast_slice::<_, u8>(&rt.instances)
    }
}

#[cfg(test)]
#[path = "presented_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "presented_surface_tests.rs"]
mod surface_tests;
