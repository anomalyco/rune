#[cfg(test)]
use crate::compose::Compositor;
use crate::runtime::{Runtime, RuntimeCore};

/// Whether a compositor draws motion of its own (`Compositor::animating`): its window never
/// rests, and a due timer draws.
#[cfg(test)]
pub(in crate::window) fn composing<S: 'static>(comp: Option<&dyn Compositor<S>>) -> bool {
    comp.is_some_and(|c| c.animating())
}

type DigestKey = (u64, u64, u64, usize);

/// Fast 128-bit digest of packed `Instance` bytes, avoiding a full-frame `Vec<Instance>` clone
/// on every settled or presented frame while detecting any single-bit pixel/layout/colour change.
fn instances_digest(instances: &[crate::render::Instance]) -> [u64; 2] {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    let bytes = bytemuck::cast_slice::<_, u8>(instances);
    let mut h0 = (bytes.len() as u64).wrapping_mul(K0) ^ K1;
    let mut h1 = (bytes.len() as u64).wrapping_mul(K2) ^ K0;
    let (chunks, rem) = bytes.as_chunks::<16>();
    for chunk in chunks {
        let a = u64::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]]);
        let b = u64::from_ne_bytes([chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15]]);
        h0 = (h0 ^ a).rotate_left(27).wrapping_mul(K1).wrapping_add(b);
        h1 = (h1 ^ b).rotate_left(31).wrapping_mul(K2).wrapping_add(a ^ K0);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 16];
        tail[..rem.len()].copy_from_slice(rem);
        let a = u64::from_ne_bytes([tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7]]);
        let b = u64::from_ne_bytes([tail[8], tail[9], tail[10], tail[11], tail[12], tail[13], tail[14], tail[15]]);
        h0 = (h0 ^ a).rotate_left(27).wrapping_mul(K1).wrapping_add(b);
        h1 = (h1 ^ b).rotate_left(31).wrapping_mul(K2).wrapping_add(a ^ K0);
    }
    let mix = |mut x: u64| {
        x ^= x >> 30;
        x = x.wrapping_mul(K1);
        x ^= x >> 27;
        x = x.wrapping_mul(K2);
        x ^ (x >> 31)
    };
    [mix(h0 ^ h1.rotate_left(17)), mix(h1 ^ h0.rotate_left(43) ^ K0)]
}

/// What an idle window's last frame drew. A timer that wakes the window builds a frame before
/// taking a drawable; when it would draw these same pixels, nothing is acquired or presented.
/// A compositor's frame lets the window rest but never counts as the same: it may draw
/// differently from the same instances.
pub(crate) struct Presented {
    /// Window settled idle & resting on this frame.
    valid: bool,
    /// Holds the digest and stamps of the most recently presented frame (even while moving on
    /// macOS, so an unchanged `DisplayTick` can skip acquiring and presenting a duplicate frame).
    shown: bool,
    instances_len: usize,
    instances_digest: [u64; 2],
    /// Single-entry per-frame digest cache keyed on `(build_gen, paint_count, loop_steps, len)` so
    /// `unchanged_tick_core` and `settle_core` hash each built frame's `rt.instances` at most once.
    digest_cache: std::cell::Cell<Option<(DigestKey, [u64; 2])>>,
    #[cfg(test)]
    digest_computations: std::cell::Cell<u64>,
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
    /// Whether `this` currently holds a valid resting frame snapshot.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn is_valid(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.valid)
    }

    /// Whether `this` holds the digest of the most recently presented frame (resting or active).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn has_shown(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.shown)
    }

    /// Promotes an already-shown frame digest to resting (`valid = true`) after an unchanged quiet
    /// `DisplayTick` confirms all motion has settled.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn mark_valid(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut()
            && p.shown
        {
            p.valid = true;
        }
    }

    /// Marks any recorded snapshot invalid while retaining its stamp-vector capacity.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn invalidate(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
            p.shown = false;
            p.instances_len = 0;
            p.instances_digest = [0; 2];
            p.digest_cache.set(None);
            p.surfaces.clear();
            p.materials.clear();
            p.native_views.clear();
            p.host_dot_cycles.clear();
        }
    }

    #[inline]
    fn digest_for(&self, rt: &RuntimeCore) -> [u64; 2] {
        let key = rt.instances_digest_key();
        if key.0 != 0
            && let Some((cached_key, digest)) = self.digest_cache.get()
            && cached_key == key
        {
            return digest;
        }
        #[cfg(test)]
        self.digest_computations.set(self.digest_computations.get() + 1);
        let digest = instances_digest(&rt.instances);
        if key.0 != 0 {
            self.digest_cache.set(Some((key, digest)));
        }
        digest
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn should_record_settle(rests: bool, idle: bool, record_moving: bool) -> bool {
        rests && (idle || record_moving)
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
        if Self::should_record_settle(rests, idle, cfg!(any(test, target_os = "macos"))) {
            Self::record_core_inner(this, rt, config, composed, idle);
        } else {
            Self::invalidate(this);
        }
        idle
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn record<S: 'static>(this: &mut Option<Self>, rt: &Runtime<S>, config: &wgpu::SurfaceConfiguration, composed: bool) {
        Self::record_core(this, rt.core(), config, composed);
    }

    pub(crate) fn record_core(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, composed: bool) {
        Self::record_core_inner(this, rt, config, composed, true);
    }

    fn record_core_inner(this: &mut Option<Self>, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration, composed: bool, resting: bool) {
        let (clear, size, srgb, scale, window_scale, transparent) =
            (rt.clear_color(), (config.width, config.height), rt.srgb_blend(), rt.env.scale, rt.window_scale(), rt.transparent);
        let (atlas_rasterized, atlas_resets, outlines_gen) = (rt.text.atlas.rasterized(), rt.text.atlas.resets(), rt.text.atlas.outlines.generation());
        let p = this.get_or_insert_with(|| Self {
            valid: resting, shown: true, instances_len: 0, instances_digest: [0; 2],
            digest_cache: std::cell::Cell::new(None),
            #[cfg(test)]
            digest_computations: std::cell::Cell::new(0),
            surfaces: Vec::new(), materials: Vec::new(), native_views: Vec::new(), host_dot_cycles: Vec::new(),
            clear, size, format: config.format, srgb, scale, window_scale, transparent, composed,
            atlas_rasterized, atlas_resets, outlines_gen,
        });
        p.valid = resting;
        p.shown = true;
        p.surfaces.clear();
        p.materials.clear();
        p.native_views.clear();
        p.host_dot_cycles.clear();
        if composed {
            p.instances_len = 0;
            p.instances_digest = [0; 2];
            p.digest_cache.set(None);
        } else {
            p.instances_len = rt.instances.len();
            p.instances_digest = p.digest_for(rt);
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

    /// Whether an active `DisplayTick` frame stepped before acquiring a drawable produced the exact
    /// same pixels already on screen (0 px movement, no pending work) and can skip acquiring and
    /// presenting a duplicate frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn unchanged_tick_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration) -> bool {
        self.shown && !rt.has_pending_input() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && rt.host.window_frame.is_none() && rt.host.window_opacity.is_none()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && self.same_shown_core(rt, config)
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
        self.valid && self.same_shown_core(rt, config)
    }

    fn same_shown_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration) -> bool {
        let atlas = &rt.text.atlas;
        self.shown && !self.composed && self.size == (config.width, config.height) && self.format == config.format && self.srgb == rt.srgb_blend()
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
            && self.instances_len == rt.instances.len()
            && self.instances_digest == self.digest_for(rt)
    }
}

#[cfg(test)]
#[path = "presented_tests.rs"]
mod tests;
