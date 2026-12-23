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
    let mix_chunk = |h0: &mut u64, h1: &mut u64, chunk: &[u8; 16]| {
        let a = u64::from_ne_bytes(chunk[..8].try_into().unwrap());
        let b = u64::from_ne_bytes(chunk[8..].try_into().unwrap());
        *h0 = (*h0 ^ a).rotate_left(27).wrapping_mul(K1).wrapping_add(b);
        *h1 = (*h1 ^ b)
            .rotate_left(31)
            .wrapping_mul(K2)
            .wrapping_add(a ^ K0);
    };
    let (chunks, rem) = bytes.as_chunks::<16>();
    for chunk in chunks {
        mix_chunk(&mut h0, &mut h1, chunk);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 16];
        tail[..rem.len()].copy_from_slice(rem);
        mix_chunk(&mut h0, &mut h1, &tail);
    }
    let mix = |mut x: u64| {
        x ^= x >> 30;
        x = x.wrapping_mul(K1);
        x ^= x >> 27;
        x = x.wrapping_mul(K2);
        x ^ (x >> 31)
    };
    [
        mix(h0 ^ h1.rotate_left(17)),
        mix(h1 ^ h0.rotate_left(43) ^ K0),
    ]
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
    if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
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
        && a.pending == b.pending
        && a.logical_size.map(canon_f32_bits) == b.logical_size.map(canon_f32_bits)
        && a.element_rect.map(canon_f32_bits) == b.element_rect.map(canon_f32_bits)
        && canon_f32_bits(a.scale) == canon_f32_bits(b.scale)
        && canon_f32_bits(a.time) == canon_f32_bits(b.time)
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(x, y)| x.map(canon_f32_bits) == y.map(canon_f32_bits))
        && a.textures.iter().zip(&b.textures).all(|(x, y)| {
            x.page == y.page
                && x.flags == y.flags
                && x.content_tag == y.content_tag
                && x.atlas_uv.map(canon_f32_bits) == y.atlas_uv.map(canon_f32_bits)
                && x.place_rect.map(canon_f32_bits) == y.place_rect.map(canon_f32_bits)
                && x.size.map(canon_f32_bits) == y.size.map(canon_f32_bits)
        })
}

/// Conservative, fail-closed runtime guard for resting producer-only app invalidations
/// (`QuietOrigin::App`). Checked both before stepping (when selecting `Gate::QuietTimer`) and
/// after stepping (inside `WindowFrame::is_unchanged`). Any pull-driven video surface, native
/// material/view, shader/mask/motion-blur, retained output, pending input/live/callback/capture,
/// or dirty passive/active versioned shape immediately fails closed so the frame draws normally.
/// Push-driven non-video `NativeSurface`s stay eligible because `Presented::same_shown_surface`
/// compares `SurfaceDraw::stamp()` (including live `SurfaceStamp::revision`), so a newly pushed
/// surface frame never falsely reports unchanged.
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
        && !rt.has_pull_video_surface()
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
        && rt.layer_drop_shadows().is_empty()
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
    /// Window settled idle & resting on this frame.
    valid: bool,
    /// Holds the digest and stamps of the most recently presented frame (even while moving on
    /// macOS, so an unchanged `DisplayTick` can skip acquiring and presenting a duplicate frame).
    shown: bool,
    instances_len: usize,
    instances_digest: [u64; 2],
    /// Single-entry per-frame digest cache keyed on `(build_gen, paint_count, loop_steps, len)` so
    /// `unchanged_tick_surface` and `settle_surface` hash each built frame's `rt.instances` at most once.
    digest_cache: std::cell::Cell<Option<(DigestKey, [u64; 2])>>,
    #[cfg(test)]
    digest_computations: std::cell::Cell<u64>,
    #[cfg(feature = "media")]
    surfaces: Vec<crate::native_surface::SurfaceStamp>,
    materials: Vec<crate::system_material::MaterialDraw>,
    native_views: Vec<crate::native_view::NativeViewStamp>,
    host_dot_cycles: Vec<crate::runtime::HostDotCycleDraw>,
    element_shaders: Vec<crate::render::ElementShaderDraw>,
    layer_masks: Vec<crate::render::LayerMaskDraw>,
    layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>,
    backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    meta: PresentedMeta,
}

#[derive(Clone, Copy, PartialEq)]
struct PresentedMeta {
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

impl PresentedMeta {
    #[inline]
    fn sample(
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        composed: bool,
    ) -> Self {
        Self {
            clear: rt.clear_color_for([config.width as f32, config.height as f32]),
            fade_stops: fade_stops_bits(rt.fade_stops()),
            size: (config.width, config.height),
            format: config.format,
            alpha_mode: config.alpha_mode,
            swap: surface.swap,
            has_alpha: surface.has_alpha,
            corners_bits: canon_f32_bits(surface.corners),
            srgb: rt.srgb_blend(),
            scale: rt.env.scale,
            window_scale: rt.window_scale(),
            transparent: rt.transparent,
            composed,
            has_compositor_markers: rt.paint.has_compositor_markers(),
            atlas_rasterized: rt.text.atlas.rasterized(),
            atlas_resets: rt.text.atlas.resets(),
            outlines_gen: rt.text.atlas.outlines.generation(),
        }
    }
}

impl Presented {
    /// Whether `this` currently holds a valid resting frame snapshot. An invalidated `Some(_)`
    /// keeps its stamp-vector heap capacity alive for the next idle settle.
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

    /// Clears `valid` while keeping any already-recorded `shown` digest alive when an unchanged
    /// frame stays active (e.g. active trackpad gesture, pending dirty/live work, or tracing).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn clear_valid(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
        }
    }

    /// Whether `rt` has no active motion, pending dirty/input/live/async-fallback/capture/host-frame
    /// work, active video/icon/shader clocks, or display-rate timer demanding another frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn runtime_idle(
        rt: &RuntimeCore,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
    ) -> bool {
        !(moving
            || rt.stale()
            || rt.has_pending_input()
            || rt.keys_queued()
            || rt.drag_ends_pending()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready()
            || rt.host.window_frame.is_some()
            || rt.host.window_opacity.is_some()
            || rt.has_pending_frame_captures()
            || rt.has_pending_subtree_captures()
            || rt.has_pending_after_presented()
            || rt.paint.shader_clocks_active()
            || rt.paint.videos_active()
            || rt.paint.animated_icons()
            || super::pacing::timer_wants_frame_core(rt, next_tick))
    }

    #[inline]
    fn clear_stamps(&mut self) {
        #[cfg(feature = "media")]
        self.surfaces.clear();
        self.materials.clear();
        self.native_views.clear();
        self.host_dot_cycles.clear();
        self.element_shaders.clear();
        self.layer_masks.clear();
        self.layer_motion_blurs.clear();
        self.layer_drop_shadows.clear();
        self.backdrop_filters.clear();
    }

    /// Whether this snapshot is valid, uncomposed, and matches the live surface's swap-chain
    /// generation, alpha pass, and client-side corner radius.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn matches_surface(&self, surface: PresentedSurface) -> bool {
        self.valid
            && !self.meta.composed
            && !self.meta.has_compositor_markers
            && self.meta.swap == surface.swap
            && self.meta.has_alpha == surface.has_alpha
            && self.meta.corners_bits == canon_f32_bits(surface.corners)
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
            p.clear_stamps();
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
        self.digest_computations
            .set(self.digest_computations.get() + 1);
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
    pub(in crate::window) fn settle<S: 'static>(
        this: &mut Option<Self>,
        rt: &Runtime<S>,
        config: &wgpu::SurfaceConfiguration,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
        rests: bool,
        composed: bool,
    ) -> bool {
        Self::settle_core(this, rt.core(), config, moving, next_tick, rests, composed)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[inline(always)]
    pub(crate) fn settle_core(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
        rests: bool,
        composed: bool,
    ) -> bool {
        Self::settle_surface(
            this,
            rt,
            config,
            PresentedSurface::default(),
            moving,
            next_tick,
            rests,
            composed,
        )
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_surface(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
        rests: bool,
        composed: bool,
    ) -> bool {
        Self::settle_with_policy(
            this,
            rt,
            config,
            surface,
            moving,
            next_tick,
            rests,
            composed,
            Self::records_active_ticks(false),
        )
    }

    /// Windows and Wayland step active redraws before acquire; macOS does so on its display link.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::window) const fn records_active_ticks(is_x11: bool) -> bool {
        !is_x11
            && cfg!(any(
                target_os = "macos",
                target_os = "windows",
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                )
            ))
    }

    /// Snapshots each mounted `SurfaceDraw`'s mailbox revision right before `prepare_surfaces`
    /// latches frames for GPU rendering (`Self::surface_revisions_advanced`).
    #[cfg(all(not(target_arch = "wasm32"), feature = "media"))]
    #[inline]
    pub(crate) fn capture_surface_revisions(rt: &RuntimeCore, out: &mut Vec<u64>) {
        out.clear();
        out.extend(rt.surfaces.iter().map(|d| d.surface.revision()));
    }

    /// Whether any mounted `SurfaceDraw`'s mailbox revision advanced past `pre_prepare_revs`
    /// (sampled right before `prepare_surfaces`), meaning a newer frame arrived while the rendered
    /// frame was in flight and settle must fail closed (`idle = false`, invalidate `Presented`).
    #[cfg(all(not(target_arch = "wasm32"), feature = "media"))]
    #[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
    #[inline]
    pub(crate) fn surface_revisions_advanced(rt: &RuntimeCore, pre_prepare_revs: &[u64]) -> bool {
        rt.surfaces.len() != pre_prepare_revs.len()
            || rt
                .surfaces
                .iter()
                .zip(pre_prepare_revs)
                .any(|(d, &rev)| d.surface.revision() != rev)
    }

    #[cfg(all(target_os = "macos", feature = "media"))]
    #[inline]
    pub(crate) fn surface_revisions_advanced_split(
        rt: &RuntimeCore,
        pre_prepare_revs: &[u64],
        is_layered: impl Fn(usize) -> bool,
    ) -> (bool, bool) {
        if rt.surfaces.len() != pre_prepare_revs.len() {
            return (true, false);
        }
        let mut non_layered = false;
        let mut layered = false;
        for (d, &rev) in rt.surfaces.iter().zip(pre_prepare_revs) {
            if d.surface.revision() != rev {
                if is_layered(d.surface.key()) {
                    layered = true;
                } else {
                    non_layered = true;
                }
            }
        }
        (non_layered, layered)
    }

    #[cfg(all(target_os = "macos", feature = "media"))]
    #[inline]
    pub(crate) fn sync_surface_revisions(&mut self, draws: &[crate::native_surface::SurfaceDraw]) {
        for (shown, draw) in self.surfaces.iter_mut().zip(draws) {
            *shown = shown.with_revision(draw.surface.revision());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_with_policy(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
        rests: bool,
        composed: bool,
        record_moving: bool,
    ) -> bool {
        let idle = Self::runtime_idle(rt, moving, next_tick);
        if Self::should_record_settle(rests, idle, record_moving) {
            Self::record_surface_inner(this, rt, config, surface, composed, idle);
        } else {
            Self::invalidate(this);
        }
        idle
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn record<S: 'static>(
        this: &mut Option<Self>,
        rt: &Runtime<S>,
        config: &wgpu::SurfaceConfiguration,
        composed: bool,
    ) {
        Self::record_core(this, rt.core(), config, composed);
    }

    #[inline(always)]
    pub(crate) fn record_core(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        composed: bool,
    ) {
        Self::record_surface(this, rt, config, PresentedSurface::default(), composed);
    }

    #[inline(always)]
    pub(crate) fn record_surface(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        composed: bool,
    ) {
        Self::record_surface_inner(this, rt, config, surface, composed, true);
    }

    fn record_surface_inner(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        composed: bool,
        resting: bool,
    ) {
        let meta = PresentedMeta::sample(rt, config, surface, composed);
        let p = this.get_or_insert_with(|| Self {
            valid: resting,
            shown: true,
            instances_len: 0,
            instances_digest: [0; 2],
            digest_cache: std::cell::Cell::new(None),
            #[cfg(test)]
            digest_computations: std::cell::Cell::new(0),
            #[cfg(feature = "media")]
            surfaces: Vec::new(),
            materials: Vec::new(),
            native_views: Vec::new(),
            host_dot_cycles: Vec::new(),
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_drop_shadows: Vec::new(),
            backdrop_filters: Vec::new(),
            meta,
        });
        p.valid = resting;
        p.shown = true;
        p.clear_stamps();
        if composed {
            p.instances_len = 0;
            p.instances_digest = [0; 2];
            p.digest_cache.set(None);
        } else {
            p.instances_len = rt.instances.len();
            p.instances_digest = p.digest_for(rt);
            #[cfg(feature = "media")]
            p.surfaces.extend(
                rt.surfaces
                    .iter()
                    .map(crate::native_surface::SurfaceDraw::stamp),
            );
            p.materials.extend_from_slice(rt.system_materials());
            p.native_views.extend(
                rt.native_views()
                    .iter()
                    .map(crate::native_view::NativeViewDraw::stamp),
            );
            p.host_dot_cycles
                .extend_from_slice(rt.paint.host_dot_cycles());
            p.element_shaders.extend_from_slice(rt.element_shaders());
            p.layer_masks.extend_from_slice(rt.layer_masks());
            p.layer_motion_blurs
                .extend_from_slice(rt.layer_motion_blurs());
            p.layer_drop_shadows
                .extend_from_slice(rt.layer_drop_shadows());
            p.backdrop_filters.extend_from_slice(rt.backdrop_filters());
        }
        p.meta = meta;
    }

    /// Whether a quiet frame `rt` built before taking a drawable can go without one: nothing
    /// moves or waits, no timer wants the display link's next tick (`next_tick`), and it draws
    /// what this frame did.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn unchanged<S: 'static>(
        &self,
        rt: &Runtime<S>,
        config: &wgpu::SurfaceConfiguration,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
    ) -> bool {
        self.unchanged_core(rt.core(), config, animating, next_tick)
    }

    #[inline(always)]
    pub(crate) fn unchanged_core(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
    ) -> bool {
        self.unchanged_surface(
            rt,
            config,
            PresentedSurface::default(),
            animating,
            next_tick,
        )
    }

    pub(crate) fn unchanged_surface(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
    ) -> bool {
        self.unchanged_surface_with_layered(rt, config, surface, animating, next_tick, |_| false)
    }

    pub(crate) fn unchanged_surface_with_layered(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
        is_layered: impl Fn(usize) -> bool,
    ) -> bool {
        self.valid
            && !animating
            && !rt.has_pending_input()
            && !rt.keys_queued()
            && !rt.drag_ends_pending()
            && !rt.live_pending()
            && !rt.text.async_fallbacks_ready()
            && rt.host.window_frame.is_none()
            && rt.host.window_opacity.is_none()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && !rt.wants_pending_pose_arm()
            && !super::pacing::timer_wants_frame_core(rt, next_tick)
            && self.same_shown_surface_with_layered(rt, config, surface, is_layered)
    }

    /// Whether an active `DisplayTick` frame stepped before acquiring a drawable produced the exact
    /// same pixels already on screen (0 px movement, no pending work) and can skip acquiring and
    /// presenting a duplicate frame.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn unchanged_tick_core(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
    ) -> bool {
        self.unchanged_tick_surface(rt, config, PresentedSurface::default())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn unchanged_tick_surface(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
    ) -> bool {
        self.unchanged_tick_surface_with_layered(rt, config, surface, |_| false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn unchanged_tick_surface_with_layered(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        is_layered: impl Fn(usize) -> bool,
    ) -> bool {
        self.shown
            && !rt.wants_pending_pose_arm()
            && !rt.has_pending_input()
            && !rt.keys_queued()
            && !rt.drag_ends_pending()
            && !rt.live_pending()
            && !rt.text.async_fallbacks_ready()
            && rt.host.window_frame.is_none()
            && rt.host.window_opacity.is_none()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && self.same_shown_surface_with_layered(rt, config, surface, is_layered)
    }

    /// Whether `rt`'s built frame draws what this one did: the same instances, `SurfaceDraw`
    /// stamps, `MaterialDraw` entries (at the same `window_scale`), and independent paint state
    /// into the same swap-chain generation and surface configuration, with no glyph or image
    /// upload waiting, and no compositor drawing outside them.
    #[cfg(test)]
    #[inline(always)]
    pub(in crate::window) fn same<S: 'static>(
        &self,
        rt: &Runtime<S>,
        config: &wgpu::SurfaceConfiguration,
    ) -> bool {
        self.same_core(rt.core(), config)
    }

    #[cfg(test)]
    #[inline(always)]
    fn same_core(&self, rt: &RuntimeCore, config: &wgpu::SurfaceConfiguration) -> bool {
        self.same_surface(rt, config, PresentedSurface::default())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn same_surface(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
    ) -> bool {
        self.valid && self.same_shown_surface(rt, config, surface)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn same_shown_surface(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
    ) -> bool {
        self.same_shown_surface_with_layered(rt, config, surface, |_| false)
    }

    fn same_shown_surface_with_layered(
        &self,
        rt: &RuntimeCore,
        config: &wgpu::SurfaceConfiguration,
        surface: PresentedSurface,
        is_layered: impl Fn(usize) -> bool,
    ) -> bool {
        let atlas = &rt.text.atlas;
        #[cfg(not(feature = "media"))]
        let _ = &is_layered;
        self.shown
            && !self.meta.composed
            && !self.meta.has_compositor_markers
            && !rt.paint.has_compositor_markers()
            && self.meta == PresentedMeta::sample(rt, config, surface, false)
            && !rt.paint.shader_clocks_active()
            && !rt.paint.videos_active()
            && !rt.paint.animated_icons()
            && self.materials.as_slice() == rt.system_materials()
            && self.host_dot_cycles.as_slice() == rt.paint.host_dot_cycles()
            && self.native_views.len() == rt.native_views().len()
            && self
                .native_views
                .iter()
                .zip(rt.native_views())
                .all(|(shown, draw)| *shown == draw.stamp())
            && {
                #[cfg(feature = "media")]
                {
                    self.surfaces.len() == rt.surfaces.len()
                        && self.surfaces.iter().zip(&rt.surfaces).all(|(shown, draw)| {
                            if is_layered(draw.surface.key()) {
                                shown.same_ignoring_revision(&draw.stamp())
                            } else {
                                *shown == draw.stamp()
                            }
                        })
                }
                #[cfg(not(feature = "media"))]
                {
                    true
                }
            }
            && self.element_shaders.len() == rt.element_shaders().len()
            && self
                .element_shaders
                .iter()
                .zip(rt.element_shaders())
                .all(|(shown, draw)| same_element_shader(shown, draw))
            && self.layer_masks.as_slice() == rt.layer_masks()
            && self.layer_motion_blurs.as_slice() == rt.layer_motion_blurs()
            && self.layer_drop_shadows.as_slice() == rt.layer_drop_shadows()
            && self.backdrop_filters.as_slice() == rt.backdrop_filters()
            && atlas.dirty.is_none()
            && atlas.pages.iter().all(|p| p.dirty.is_none())
            && !atlas.has_pending_fills()
            && rt.images.pages.iter().all(|p| p.dirty.is_none())
            && rt.images.all_shown_current()
            && self.instances_len == rt.instances.len()
            && self.instances_digest == self.digest_for(rt)
    }
}

#[cfg(test)]
#[path = "presented_surface_tests.rs"]
mod surface_tests;
#[cfg(all(test, feature = "media"))]
#[path = "presented_tests.rs"]
mod tests;
