use rune_runtime::native_view::{
    NativeViewDraw, NativeViewId, NativeViewPlacement, NativeViewRoundedClip,
};

#[cfg(any(test, feature = "test-hooks"))]
use crate::compose::Compositor;
use crate::runtime::{Runtime, RuntimeCore};

/// Whether a compositor draws motion of its own (`Compositor::animating`): its window never
/// rests, and a due timer draws.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn composing<S: 'static>(comp: Option<&dyn Compositor<S>>) -> bool {
    comp.is_some_and(|c| c.animating())
}

#[doc(hidden)] pub type DigestKey = (u64, u64, u64, usize);

const DIGEST_K0: u64 = 0x9e37_79b9_7f4a_7c15;
const DIGEST_K1: u64 = 0xbf58_476d_1ce4_e5b9;
const DIGEST_K2: u64 = 0x94d0_49bb_1331_11eb;

#[inline]
fn mix_digest_chunk(h0: &mut u64, h1: &mut u64, chunk: &[u8; 16]) {
    let a = u64::from_ne_bytes(chunk[..8].try_into().unwrap());
    let b = u64::from_ne_bytes(chunk[8..].try_into().unwrap());
    *h0 = (*h0 ^ a).rotate_left(27).wrapping_mul(DIGEST_K1).wrapping_add(b);
    *h1 = (*h1 ^ b).rotate_left(31).wrapping_mul(DIGEST_K2).wrapping_add(a ^ DIGEST_K0);
}

#[inline]
fn finish_digest(h0: u64, h1: u64) -> [u64; 2] {
    let mix = |mut x: u64| {
        x ^= x >> 30;
        x = x.wrapping_mul(DIGEST_K1);
        x ^= x >> 27;
        x = x.wrapping_mul(DIGEST_K2);
        x ^ (x >> 31)
    };
    [mix(h0 ^ h1.rotate_left(17)), mix(h1 ^ h0.rotate_left(43) ^ DIGEST_K0)]
}

/// Fast 128-bit digest of packed `Instance` bytes, avoiding a full-frame `Vec<Instance>` clone
/// on every settled or presented frame while detecting any single-bit pixel/layout/colour change.
fn instances_digest(instances: &[crate::render::Instance]) -> [u64; 2] {
    let bytes = bytemuck::cast_slice::<_, u8>(instances);
    let mut h0 = (bytes.len() as u64).wrapping_mul(DIGEST_K0) ^ DIGEST_K1;
    let mut h1 = (bytes.len() as u64).wrapping_mul(DIGEST_K2) ^ DIGEST_K0;
    let (chunks, rem) = bytes.as_chunks::<16>();
    for chunk in chunks {
        mix_digest_chunk(&mut h0, &mut h1, chunk);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 16];
        tail[..rem.len()].copy_from_slice(rem);
        mix_digest_chunk(&mut h0, &mut h1, &tail);
    }
    finish_digest(h0, h1)
}

#[doc(hidden)] pub mod visible;
use visible::{no_visible_dirty_image, visible_instances_digest};

/// Host surface presentation state beyond `wgpu::SurfaceConfiguration` that changes output pixels
/// or swap-chain identity even when `RuntimeCore::instances` are byte-identical.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PresentedSurface {
    /// `Win::swap_generation()` (`0` when the host has no GPU swap chain).
    #[doc(hidden)] pub swap: u64,
    /// Whether the window runs a straight-alpha conversion pass (`Win::alpha`).
    #[doc(hidden)] pub has_alpha: bool,
    /// Client-side bottom corner radius in device pixels (`Host::corner_radius`).
    #[doc(hidden)] pub corners: f32,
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
#[doc(hidden)] pub fn resting_app_runtime_eligible(rt: &RuntimeCore) -> bool {
    #[cfg(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material")))]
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
        && !rt.has_pull_video_surface()
        && rt.system_materials().is_empty()
        && rt.native_views().is_empty()
        && rt.paint.host_dot_cycles().is_empty()
        && rt.paint.host_carets().is_empty()
        && rt.paint.wayland_material_blurs().is_empty()
        && !rt.paint.videos_active()
        && !rt.paint.animated_icons()
        && !rt.paint.shader_clocks_active()
        && rt.element_shaders().is_empty()
        && rt.layer_masks().is_empty()
        && rt.layer_motion_blurs().is_empty()
        && rt.layer_drop_shadows().is_empty()
        && rt.layer_render_effects().is_empty()
        && rt.backdrop_filters().is_empty()
        && rt.effect_backdrops().is_empty()
        && rt.images.pages.iter().all(|p| p.dirty.is_none())
        && rt.images.all_shown_current()
}

/// Snapshot of a [`crate::NativeViewDraw`] stored by [`Presented`] so resting frames never retain
/// a `NativeView` slot allocation while still detecting every geometry, occlusion, or state change.
///
/// Mirrors the `PartialEq` fields of [`crate::NativeViewDraw`] (excluding `weak` and `punch_at`)
/// locally so `window::surface` stays decoupled from `crate::native_view` across all targets,
/// including `wasm32`, `ios`, and `android` where `window::shell_hooks` is not compiled.
#[doc(hidden)] pub struct NativeViewStamp {
    #[doc(hidden)] pub id: rune_motion::NodeId,
    view_id: NativeViewId,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub clip: Option<[f32; 4]>,
    #[doc(hidden)] pub rounded_clip: Option<NativeViewRoundedClip>,
    #[doc(hidden)] pub radius: f32,
    #[doc(hidden)] pub continuous: bool,
    #[doc(hidden)] pub opacity: f32,
    placement: NativeViewPlacement,
    inert: bool,
    ignores_invert_colors: bool,
    occluders: Vec<crate::Occluder>,
}

impl NativeViewStamp {
    #[inline]
    fn from_draw(draw: &NativeViewDraw) -> Self {
        Self {
            id: draw.id,
            view_id: draw.view_id,
            rect: draw.rect,
            clip: draw.clip,
            rounded_clip: draw.rounded_clip,
            radius: draw.radius,
            continuous: draw.continuous,
            opacity: draw.opacity,
            placement: draw.placement,
            inert: draw.inert,
            ignores_invert_colors: draw.ignores_invert_colors,
            occluders: draw.occluders.clone(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches(&self, draw: &NativeViewDraw) -> bool {
        self.id == draw.id
            && self.view_id == draw.view_id
            && self.rect == draw.rect
            && self.clip == draw.clip
            && self.rounded_clip == draw.rounded_clip
            && self.radius == draw.radius
            && self.continuous == draw.continuous
            && self.opacity == draw.opacity
            && self.placement == draw.placement
            && self.inert == draw.inert
            && self.ignores_invert_colors == draw.ignores_invert_colors
            && self.occluders == draw.occluders
    }
}

/// What an idle window's last frame drew. A timer or resting producer-only app invalidation that
/// wakes the window builds a frame before taking a drawable; when it would draw these same pixels
/// into the same swap chain with no pending host side effects, nothing is acquired or presented.
/// A compositor's frame lets the window rest but never counts as the same: it may draw
/// differently from the same instances.
#[doc(hidden)] pub struct Presented {
    /// Window settled idle & resting on this frame.
    #[doc(hidden)] pub valid: bool,
    /// Holds the digest and stamps of the most recently presented frame (even while moving on
    /// macOS, so an unchanged `DisplayTick` can skip acquiring and presenting a duplicate frame).
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub instances_len: usize,
    #[doc(hidden)] pub instances_digest: [u64; 2],
    #[doc(hidden)] pub visible_snapshot: Option<(usize, [u64; 2])>,
    /// Single-entry per-frame digest cache keyed on `(build_gen, paint_count, loop_steps, len)` so
    /// `unchanged_tick_surface` and `settle_surface` hash each built frame's `rt.instances` at most once.
    #[doc(hidden)] pub digest_cache: std::cell::Cell<Option<(DigestKey, [u64; 2])>>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub digest_computations: std::cell::Cell<u64>,
    #[cfg(feature = "native-surface")]
    #[doc(hidden)] pub surfaces: Vec<crate::native_surface::SurfaceStamp>,
    #[doc(hidden)] pub materials: Vec<rune_el::runtime_pods::system_material::MaterialDraw>,
    #[doc(hidden)] pub native_views: Vec<NativeViewStamp>,
    #[doc(hidden)] pub host_dot_cycles: Vec<crate::runtime::HostDotCycleDraw>,
    #[doc(hidden)] pub host_carets: Vec<crate::runtime::HostCaretDraw>,
    #[doc(hidden)] pub element_shaders: Vec<crate::render::ElementShaderDraw>,
    #[doc(hidden)] pub layer_masks: Vec<crate::render::LayerMaskDraw>,
    #[doc(hidden)] pub layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    #[doc(hidden)] pub layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>,
    #[doc(hidden)] pub layer_render_effects: Vec<crate::render::LayerRenderEffectDraw>,
    #[doc(hidden)] pub backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    #[doc(hidden)] pub effect_backdrops: Vec<crate::render::EffectBackdropDraw>,
    #[doc(hidden)] pub meta: PresentedMeta,
}

#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct PresentedMeta {
    #[doc(hidden)] pub clear: [f32; 4],
    #[doc(hidden)] pub fade_stops: [u32; 2],
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub alpha_mode: rune_gpu::CompositeAlphaMode,
    #[doc(hidden)] pub swap: u64,
    #[doc(hidden)] pub has_alpha: bool,
    corners_bits: u32,
    srgb: bool,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub window_scale: f32,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub composed: bool,
    #[doc(hidden)] pub has_compositor_markers: bool,
    atlas_rasterized: u64,
    atlas_resets: u64,
    outlines_gen: u64, spatial_hash: u64,
}

impl PresentedMeta {
    #[inline]
    fn sample(
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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
            outlines_gen: rt.text.atlas.outlines.generation(), spatial_hash: rt.paint.spatial.content_hash(),
        }
    }
}

impl Presented {
    /// Whether `this` currently holds a valid resting frame snapshot. An invalidated `Some(_)`
    /// keeps its stamp-vector heap capacity alive for the next idle settle.
    #[inline(always)]
    #[doc(hidden)] pub fn is_valid(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.valid)
    }

    /// Whether `this` holds the digest of the most recently presented frame (resting or active).
    #[inline(always)]
    #[doc(hidden)] pub fn has_shown(this: &Option<Self>) -> bool {
        this.as_ref().is_some_and(|p| p.shown)
    }

    /// Promotes an already-shown frame digest to resting (`valid = true`) after an unchanged quiet
    /// `DisplayTick` confirms all motion has settled.
    #[inline(always)]
    #[doc(hidden)] pub fn mark_valid(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut()
            && p.shown
        {
            p.valid = true;
        }
    }

    /// Clears `valid` while keeping any already-recorded `shown` digest alive when an unchanged
    /// frame stays active (e.g. active trackpad gesture, pending dirty/live work, or tracing).
    #[inline(always)]
    #[doc(hidden)] pub fn clear_valid(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
        }
    }

    /// Whether `rt` has no active motion, pending dirty/input/live/async-fallback/capture/host-frame
    /// work, active video/icon/shader clocks, or display-rate timer demanding another frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] #[doc(hidden)] pub fn runtime_idle(rt: &RuntimeCore, moving: bool, next_tick: Option<crate::time::Instant>) -> bool {
        Self::runtime_idle_with_opacity(rt, moving, next_tick, true)
    }
    /// Like [`Self::runtime_idle`], optionally ignoring `rt.host.window_opacity`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] #[doc(hidden)] pub fn runtime_idle_with_opacity(rt: &RuntimeCore, moving: bool, next_tick: Option<crate::time::Instant>, include_opacity: bool) -> bool {
        !(moving || rt.stale() || rt.has_pending_input() || rt.keys_queued() || rt.drag_ends_pending()
            || rt.live_pending() || rt.text.async_fallbacks_ready() || rt.host.window_frame.is_some()
            || (include_opacity && rt.host.window_opacity.is_some()) || rt.has_pending_frame_captures()
            || rt.has_pending_subtree_captures() || rt.has_pending_after_presented()
            || rt.paint.shader_clocks_active() || rt.paint.videos_active() || rt.paint.animated_icons()
            || rt.tooltip_fading() || super::pacing::timer_wants_frame_core(rt, next_tick))
    }

    #[inline]
    fn clear_stamps(&mut self) {
        #[cfg(feature = "native-surface")]
        self.surfaces.clear();
        self.materials.clear();
        self.native_views.clear();
        self.host_dot_cycles.clear();
        self.host_carets.clear();
        self.element_shaders.clear();
        self.layer_masks.clear();
        self.layer_motion_blurs.clear();
        self.layer_drop_shadows.clear();
        self.layer_render_effects.clear();
        self.backdrop_filters.clear();
        self.effect_backdrops.clear();
    }

    /// Whether this snapshot is valid, uncomposed, and matches the live surface's swap-chain
    /// generation, alpha pass, and client-side corner radius.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn matches_surface(&self, surface: PresentedSurface) -> bool {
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
    #[doc(hidden)] pub fn invalidate(this: &mut Option<Self>) {
        if let Some(p) = this.as_mut() {
            p.valid = false;
            p.shown = false;
            (p.instances_len, p.instances_digest, p.visible_snapshot) = (0, [0; 2], None);
            p.digest_cache.set(None);
            p.clear_stamps();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn digest_for(&self, rt: &RuntimeCore) -> [u64; 2] {
        let key = rt.instances_digest_key();
        if key.0 != 0
            && let Some((cached_key, digest)) = self.digest_cache.get()
            && cached_key == key
        {
            return digest;
        }
        #[cfg(any(test, feature = "test-hooks"))]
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
    #[doc(hidden)] pub fn should_record_settle(rests: bool, idle: bool, record_moving: bool) -> bool {
        rests && (idle || record_moving)
    }

    /// After a frame: whether the window goes idle, and the frame it rests on until anything
    /// asks for another. `moving`: motion, a compositor or a window frame in flight; `next_tick`:
    /// the running display link's next tick; `rests`: the window may rest on this frame (shown,
    /// and no trace counting frames). A frame that left work for the next one doesn't settle:
    /// a compositor may update or invalidate the state while it draws.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn settle<S: 'static>(
        this: &mut Option<Self>,
        rt: &Runtime<S>,
        config: &rune_gpu::SurfaceConfiguration,
        moving: bool,
        next_tick: Option<crate::time::Instant>,
        rests: bool,
        composed: bool,
    ) -> bool {
        Self::settle_core(this, rt.core(), config, moving, next_tick, rests, composed)
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline(always)]
    #[doc(hidden)] pub fn settle_core(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn settle_surface(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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
    #[doc(hidden)] pub const fn records_active_ticks(is_x11: bool) -> bool {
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
    #[cfg(all(not(target_arch = "wasm32"), feature = "native-surface"))]
    #[inline]
    #[doc(hidden)] pub fn capture_surface_revisions(rt: &RuntimeCore, out: &mut Vec<u64>) {
        out.clear();
        out.extend(rt.surfaces.iter().map(|d| d.surface.revision()));
    }

    /// Whether any mounted `SurfaceDraw`'s mailbox revision advanced past `pre_prepare_revs`
    /// (sampled right before `prepare_surfaces`), meaning a newer frame arrived while the rendered
    /// frame was in flight and settle must fail closed (`idle = false`, invalidate `Presented`).
    #[cfg(all(not(target_arch = "wasm32"), feature = "native-surface"))]
    #[inline]
    #[doc(hidden)] pub fn surface_revisions_advanced(rt: &RuntimeCore, pre_prepare_revs: &[u64]) -> bool {
        rt.surfaces.len() != pre_prepare_revs.len()
            || rt
                .surfaces
                .iter()
                .zip(pre_prepare_revs)
                .any(|(d, &rev)| d.surface.revision() != rev)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn settle_with_policy(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn record<S: 'static>(
        this: &mut Option<Self>,
        rt: &Runtime<S>,
        config: &rune_gpu::SurfaceConfiguration,
        composed: bool,
    ) {
        Self::record_core(this, rt.core(), config, composed);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn record_core(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        composed: bool,
    ) {
        Self::record_surface(this, rt, config, PresentedSurface::default(), composed);
    }

    /// Records the shown frame digest (`shown = true, valid = false`) so an active tick whose
    /// visible pixels are identical can still skip acquiring and presenting a duplicate surface.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_arch = "wasm32")), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn record_shown_core(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        composed: bool,
    ) {
        Self::record_surface_inner(this, rt, config, PresentedSurface::default(), composed, false);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn record_surface(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
        composed: bool,
    ) {
        Self::record_surface_inner(this, rt, config, surface, composed, true);
    }

    fn record_surface_inner(
        this: &mut Option<Self>,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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
            visible_snapshot: None,
            digest_cache: std::cell::Cell::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            digest_computations: std::cell::Cell::new(0),
            #[cfg(feature = "native-surface")]
            surfaces: Vec::new(),
            materials: Vec::new(),
            native_views: Vec::new(),
            host_dot_cycles: Vec::new(),
            host_carets: Vec::new(),
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_drop_shadows: Vec::new(),
            layer_render_effects: Vec::new(),
            backdrop_filters: Vec::new(),
            effect_backdrops: Vec::new(),
            meta,
        });
        p.valid = resting;
        p.shown = true;
        p.clear_stamps();
        if composed {
            (p.instances_len, p.instances_digest, p.visible_snapshot) = (0, [0; 2], None);
            p.digest_cache.set(None);
        } else {
            p.instances_len = rt.instances.len();
            p.instances_digest = p.digest_for(rt);
            p.visible_snapshot = visible_instances_digest(&rt.instances, config.width, config.height);
            #[cfg(feature = "native-surface")]
            p.surfaces.extend(
                rt.surfaces
                    .iter()
                    .map(crate::native_surface::SurfaceDraw::stamp),
            );
            p.materials.extend_from_slice(rt.system_materials());
            p.native_views
                .extend(rt.native_views().iter().map(NativeViewStamp::from_draw));
            p.host_dot_cycles
                .extend_from_slice(rt.paint.host_dot_cycles());
            p.host_carets
                .extend_from_slice(rt.paint.host_carets());
            p.element_shaders.extend_from_slice(rt.element_shaders());
            p.layer_masks.extend_from_slice(rt.layer_masks());
            p.layer_motion_blurs
                .extend_from_slice(rt.layer_motion_blurs());
            p.layer_drop_shadows
                .extend_from_slice(rt.layer_drop_shadows());
            p.layer_render_effects
                .extend_from_slice(rt.layer_render_effects());
            p.backdrop_filters.extend_from_slice(rt.backdrop_filters());
            p.effect_backdrops.extend_from_slice(rt.effect_backdrops());
        }
        p.meta = meta;
    }

    /// Whether a quiet frame `rt` built before taking a drawable can go without one: nothing
    /// moves or waits, no timer wants the display link's next tick (`next_tick`), and it draws
    /// what this frame did.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn unchanged<S: 'static>(
        &self,
        rt: &Runtime<S>,
        config: &rune_gpu::SurfaceConfiguration,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
    ) -> bool {
        self.unchanged_core(rt.core(), config, animating, next_tick)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn unchanged_core(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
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

    #[doc(hidden)] pub fn unchanged_surface(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
        animating: bool,
        next_tick: Option<crate::time::Instant>,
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
            && !super::pacing::timer_wants_frame_core(rt, next_tick)
            && self.same_surface(rt, config, surface)
    }

    /// Whether an active `DisplayTick` frame stepped before acquiring a drawable produced the exact
    /// same pixels already on screen (0 px movement, no pending work) and can skip acquiring and
    /// presenting a duplicate frame.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_arch = "wasm32")), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn unchanged_tick_core(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
    ) -> bool {
        self.unchanged_tick_surface(rt, config, PresentedSurface::default())
    }

    /// Whether `rt.instances` matches the full recorded instance length and 128-bit digest.
    #[inline]
    #[doc(hidden)] pub fn exact_instances_match(&self, rt: &RuntimeCore) -> bool {
        self.shown && self.instances_len == rt.instances.len() && self.instances_digest == self.digest_for(rt)
    }

    #[doc(hidden)] pub fn unchanged_tick_surface(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
    ) -> bool {
        self.unchanged_tick_surface_with(rt, config, surface, false)
    }

    /// Like [`Self::unchanged_tick_surface`]; when `allow_sole_virtual_fill` is `true`, permits
    /// viewport-visible-only equality for purely clipped off-screen `virtual_fill` batches with
    /// clean glyph uploads and zero `Kind::Layer` markers.
    #[doc(hidden)] pub fn unchanged_tick_surface_with(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
        allow_sole_virtual_fill: bool,
    ) -> bool {
        self.shown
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
            && self.same_shown_surface(rt, config, surface, allow_sole_virtual_fill)
    }

    /// Whether `rt`'s built frame draws what this one did: the same instances, `SurfaceDraw`
    /// stamps, `MaterialDraw` entries (at the same `window_scale`), and independent paint state
    /// into the same swap-chain generation and surface configuration, with no glyph or image
    /// upload waiting, and no compositor drawing outside them.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn same<S: 'static>(
        &self,
        rt: &Runtime<S>,
        config: &rune_gpu::SurfaceConfiguration,
    ) -> bool {
        self.same_core(rt.core(), config)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    fn same_core(&self, rt: &RuntimeCore, config: &rune_gpu::SurfaceConfiguration) -> bool {
        self.same_surface(rt, config, PresentedSurface::default())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn same_surface(&self, rt: &RuntimeCore, config: &rune_gpu::SurfaceConfiguration, surface: PresentedSurface) -> bool {
        self.valid && self.same_shown_surface(rt, config, surface, false)
    }

    /// Exact shown-surface match independent of `valid` (for active `after_presented` blits).
    #[inline(always)]
    #[doc(hidden)] pub fn exact_shown_surface(&self, rt: &RuntimeCore, config: &rune_gpu::SurfaceConfiguration, surface: PresentedSurface) -> bool {
        self.same_shown_surface(rt, config, surface, false)
    }

    fn same_shown_surface(
        &self,
        rt: &RuntimeCore,
        config: &rune_gpu::SurfaceConfiguration,
        surface: PresentedSurface,
        allow_sole_virtual_fill: bool,
    ) -> bool {
        let atlas = &rt.text.atlas;
        let glyph_uploads_clean = atlas.dirty.is_none()
            && atlas.pages.iter().all(|p| p.dirty.is_none())
            && !atlas.has_pending_fills();
        let stamps_ok = self.shown
            && !self.meta.composed && !self.meta.has_compositor_markers && !rt.paint.has_compositor_markers()
            && self.meta == PresentedMeta::sample(rt, config, surface, false)
            && !rt.paint.shader_clocks_active() && !rt.paint.videos_active() && !rt.paint.animated_icons()
            && self.materials.as_slice() == rt.system_materials()
            && self.host_dot_cycles.as_slice() == rt.paint.host_dot_cycles()
            && self.host_carets.as_slice() == rt.paint.host_carets()
            && self.native_views.len() == rt.native_views().len()
            && self.native_views.iter().zip(rt.native_views()).all(|(shown, draw)| shown.matches(draw))
            && {
                #[cfg(feature = "native-surface")]
                { self.surfaces.len() == rt.surfaces.len() && self.surfaces.iter().zip(&rt.surfaces).all(|(s, d)| *s == d.stamp()) }
                #[cfg(not(feature = "native-surface"))]
                { true }
            }
            && self.element_shaders.len() == rt.element_shaders().len()
            && self.element_shaders.iter().zip(rt.element_shaders()).all(|(s, d)| same_element_shader(s, d))
            && self.layer_masks.as_slice() == rt.layer_masks()
            && self.layer_motion_blurs.as_slice() == rt.layer_motion_blurs()
            && self.layer_drop_shadows.as_slice() == rt.layer_drop_shadows()
            && self.layer_render_effects.as_slice() == rt.layer_render_effects()
            && self.backdrop_filters.as_slice() == rt.backdrop_filters()
            && self.effect_backdrops.as_slice() == rt.effect_backdrops()
            && glyph_uploads_clean
            && rt.images.all_shown_current();
        if !stamps_ok { return false; }
        let exact = rt.images.pages.iter().all(|p| p.dirty.is_none())
            && self.instances_len == rt.instances.len()
            && self.instances_digest == self.digest_for(rt);
        if exact { return true; }
        // Scoped strictly to sole `virtual_fill` batches with clean glyph uploads and zero layers.
        allow_sole_virtual_fill
            && !rt.has_active_scroll_coast()
            && !rt.wheel_gesture_active()
            && self.visible_snapshot.is_some()
            && visible_instances_digest(&rt.instances, config.width, config.height) == self.visible_snapshot
            && no_visible_dirty_image(rt, config.width, config.height)
    }
}
