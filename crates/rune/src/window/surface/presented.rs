#[cfg(test)]
use crate::compose::Compositor;
use crate::runtime::{Runtime, RuntimeCore};

/// Whether a compositor draws motion of its own (`Compositor::animating`): its window never
/// rests, and a due timer draws.
#[cfg(test)]
pub(in crate::window) fn composing<S: 'static>(comp: Option<&dyn Compositor<S>>) -> bool {
    comp.is_some_and(|c| c.animating())
}

/// What an idle window's last frame drew. A timer that wakes the window builds a frame before
/// taking a drawable; when it would draw these same pixels, nothing is acquired or presented.
/// A compositor's frame lets the window rest but never counts as the same: it may draw
/// differently from the same instances.
pub(crate) struct Presented {
    valid: bool,
    instances: Vec<crate::render::Instance>,
    surfaces: Vec<crate::native_surface::SurfaceStamp>,
    materials: Vec<crate::system_material::MaterialDraw>,
    native_views: Vec<crate::native_view::NativeViewStamp>,
    host_dot_cycles: Vec<crate::runtime::HostDotCycleDraw>,
    clear: [f32; 4],
    size: (u32, u32),
    format: wgpu::TextureFormat,
    srgb: bool,
    scale: f32,
    window_scale: f32,
    transparent: bool,
    composed: bool,
    atlas_rasterized: u64,
    atlas_resets: u64,
    outlines_gen: u64,
}

impl Presented {
    /// Whether `this` currently holds a valid resting frame snapshot. An invalidated `Some(_)`
    /// keeps its `instances`/`surfaces` heap capacity alive for the next idle settle.
    #[inline(always)]
    pub(crate) fn is_valid(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.valid)
    }

    /// Marks any recorded snapshot invalid while retaining its `instances`/`surfaces` capacity.
    #[inline(always)]
    pub(crate) fn invalidate(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
            p.instances.clear();
            p.surfaces.clear();
            p.materials.clear();
            p.native_views.clear();
            p.host_dot_cycles.clear();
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
    pub(crate) fn settle_core(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration,
        moving: bool, next_tick: Option<crate::time::Instant>, rests: bool, composed: bool) -> bool {
        let idle = !(moving || rt.stale() || rt.live_pending() || rt.text.async_fallbacks_ready() || rt.host.window_frame.is_some() || rt.host.window_opacity.is_some()
            || rt.has_pending_frame_captures()
            || rt.has_pending_subtree_captures()
            || rt.has_pending_after_presented()
            || super::pacing::timer_wants_frame_core(rt, next_tick));
        if idle && rests { Self::record_core(this, rt, config, composed) } else { Self::invalidate(this) }
        idle
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn record<S: 'static>(this: &mut Option<Self>, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration, composed: bool) {
        Self::record_core(this, rt.core(), config, composed);
    }

    pub(crate) fn record_core(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, composed: bool) {
        let (clear, size, srgb, scale, window_scale, transparent) =
            (rt.clear_color(), (config.width, config.height), rt.srgb_blend(), rt.env.scale, rt.window_scale(), rt.transparent);
        let (atlas_rasterized, atlas_resets, outlines_gen) = (rt.text.atlas.rasterized(), rt.text.atlas.resets(), rt.text.atlas.outlines.generation());
        let p = this.get_or_insert_with(|| Self {
            valid: true, instances: Vec::new(), surfaces: Vec::new(), materials: Vec::new(), native_views: Vec::new(), host_dot_cycles: Vec::new(),
            clear, size, format: config.format, srgb, scale, window_scale, transparent, composed,
            atlas_rasterized, atlas_resets, outlines_gen,
        });
        p.valid = true;
        p.surfaces.clear();
        p.materials.clear();
        p.native_views.clear();
        p.host_dot_cycles.clear();
        if composed {
            p.instances.clear();
        } else {
            p.instances.clone_from(&rt.instances);
            p.surfaces.extend(rt.surfaces.iter().map(crate::native_surface::SurfaceDraw::stamp));
            p.materials.extend_from_slice(rt.system_materials());
            p.native_views.extend(rt.native_views().iter().map(crate::native_view::NativeViewDraw::stamp));
            p.host_dot_cycles.extend_from_slice(rt.paint.host_dot_cycles());
        }
        (p.clear, p.size, p.format, p.srgb, p.scale, p.window_scale, p.transparent, p.composed, p.atlas_rasterized, p.atlas_resets, p.outlines_gen) =
            (clear, size, config.format, srgb, scale, window_scale, transparent, composed, atlas_rasterized, atlas_resets, outlines_gen);
    }

    /// Whether a timer frame `rt` built before taking a drawable can go without one: nothing
    /// moves or waits, no timer wants the display link's next tick (`next_tick`), and it draws
    /// what this frame did.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn unchanged<S: 'static>(&self, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration, animating: bool,
        next_tick: Option<crate::time::Instant>) -> bool {
        self.unchanged_core(rt.core(), config, animating, next_tick)
    }

    pub(crate) fn unchanged_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, animating: bool,
        next_tick: Option<crate::time::Instant>) -> bool {
        self.valid && !animating && !rt.has_pending_input() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && rt.host.window_frame.is_none() && rt.host.window_opacity.is_none()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && !super::pacing::timer_wants_frame_core(rt, next_tick) && self.same_core(rt, config)
    }

    /// Whether `rt`'s built frame draws what this one did: the same instances, `SurfaceDraw`
    /// stamps, and `MaterialDraw` entries (at the same `window_scale`) into the same surface,
    /// with no glyph or image upload waiting, and no compositor drawing outside them.
    #[cfg(test)]
    #[inline(always)]
    pub(in crate::window) fn same<S: 'static>(&self, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration) -> bool {
        self.same_core(rt.core(), config)
    }

    fn same_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration) -> bool {
        let atlas = &rt.text.atlas;
        self.valid && !self.composed && self.size == (config.width, config.height) && self.format == config.format && self.srgb == rt.srgb_blend()
            && self.scale == rt.env.scale && self.window_scale == rt.window_scale() && self.clear == rt.clear_color() && self.transparent == rt.transparent
            && self.materials.as_slice() == rt.system_materials()
            && self.host_dot_cycles.as_slice() == rt.paint.host_dot_cycles()
            && self.native_views.len() == rt.native_views().len()
            && self.native_views.iter().zip(rt.native_views()).all(|(shown, draw)| *shown == draw.stamp())
            && self.surfaces.len() == rt.surfaces.len()
            && self.surfaces.iter().zip(&rt.surfaces).all(|(shown, draw)| *shown == draw.stamp())
            && self.atlas_rasterized == atlas.rasterized() && self.atlas_resets == atlas.resets() && self.outlines_gen == atlas.outlines.generation()
            && atlas.dirty.is_none() && atlas.pages.iter().all(|p| p.dirty.is_none()) && !atlas.has_pending_fills()
            && rt.images.pages.iter().all(|p| p.dirty.is_none())
            && bytemuck::cast_slice::<_, u8>(&self.instances) == bytemuck::cast_slice::<_, u8>(&rt.instances)
    }
}

#[cfg(test)]
#[path = "presented_tests.rs"]
mod tests;
