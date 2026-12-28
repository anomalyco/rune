//! Fail-closed cached retained-damage blit fast paths for stationary empty-damage and
//! `after_presented`-driven unchanged window frames (`EmptyDamageBlitGate` & `UnchangedPresentBlit`).

use super::is_compositor_active;
use crate::window::host::Win;

/// Whether the frame carries no element shaders, layer masks/blurs/shadows, or backdrop filters.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn has_no_effects(rt: &crate::runtime::RuntimeCore) -> bool {
    rt.element_shaders().is_empty()
        && rt.layer_masks().is_empty()
        && rt.layer_motion_blurs().is_empty()
        && rt.layer_scroll_fade_blurs().is_empty()
        && rt.layer_drop_shadows().is_empty()
        && rt.layer_render_effects().is_empty()
        && rt.backdrop_filters().is_empty()
        && rt.effect_backdrops().is_empty()
}

/// Clears synthetic partial-present state when `UnchangedPresentBlit` falls back to an unarmed
/// full-frame draw (`renderer.draw` / `draw_ui`) so `Present1` presents the whole frame even if a
/// prior frame left `damage_drawn() == Ok(KeptDraw::Partial)` or `preserve_present` armed.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn reset_unchanged_blit_fallback_present(
    part: &mut Option<crate::window::surface::damage::RectList<[i32; 4]>>,
    synthetic_present: &mut bool,
) {
    *part = None;
    *synthetic_present = false;
}

/// Fail-closed pre-lock soundness gate for the empty-damage unchanged-instances cached blit path.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct EmptyDamageBlitGate {
    #[doc(hidden)] pub pose_only: bool,
    #[doc(hidden)] pub ui_prepared: bool,
    #[doc(hidden)] pub has_alpha: bool,
    #[doc(hidden)] pub synthetic_present: bool,
    #[doc(hidden)] pub has_single_pixel_part: bool,
    #[doc(hidden)] pub loop_check_on: bool,
    #[doc(hidden)] pub dirty_images_none: bool,
    #[doc(hidden)] pub surfaces_empty: bool,
    #[doc(hidden)] pub effects_empty: bool,
    #[doc(hidden)] pub has_gpu_timer: bool,
    #[doc(hidden)] pub extra_layer_passes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl EmptyDamageBlitGate {
    #[inline]
    #[doc(hidden)] pub const fn eligible(self) -> bool {
        !self.pose_only
            && self.ui_prepared
            && !self.has_alpha
            && self.synthetic_present
            && self.has_single_pixel_part
            && !self.loop_check_on
            && self.dirty_images_none
            && self.surfaces_empty
            && self.effects_empty
            && !self.has_gpu_timer
            && self.extra_layer_passes == 0
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn unconfirmed_extra_layer_passes(renderer: &crate::render::Renderer) -> usize {
    #[cfg(any(feature = "layer-effects", feature = "test-hooks"))]
    {
        rune_render_fx::layers::rest::unconfirmed_extra_passes(&renderer.core)
    }
    #[cfg(not(any(feature = "layer-effects", feature = "test-hooks")))]
    {
        renderer.layer_stats().extra_passes
    }
}

/// Evaluates whether an `after_presented`-driven unchanged window frame can bypass resource upload,
/// instance damage diffing, and `prepare_ui` to issue a single cached retained-texture copy/blit.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn can_prepare_unchanged_present_blit(
    app: &dyn crate::window::host::WindowApp,
    has_in_flight_after_presented: bool,
    l: &Win,
    gpu: &crate::render::Gpu,
    renderer: &crate::render::Renderer,
    dst: &rune_gpu::Texture,
    corners: f32,
    has_alpha: bool,
    looped: Option<&Vec<u32>>,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
) -> bool {
    let rt = app.rt();
    let surface = crate::window::surface::PresentedSurface {
        swap: l.swap_generation(),
        has_alpha: l.has_offscreen_pass(),
        corners,
    };
    let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
    !has_alpha
        && corners == 0.0
        && looped.is_none()
        && !is_compositor_active(app)
        && !gpu.is_lost()
        && (rt.has_pending_after_presented() || has_in_flight_after_presented)
        && !rt.has_pending_input()
        && !rt.keys_queued()
        && !rt.drag_ends_pending()
        && !rt.live_pending()
        && !rt.text.async_fallbacks_ready()
        && !rt.has_pending_frame_captures()
        && !rt.has_pending_subtree_captures()
        && !rt.loop_check_on()
        && rt.images.dirty_images().is_none()
        && rt.surfaces.is_empty()
        && has_no_effects(rt)
        && !renderer.has_gpu_timer()
        && {
            let extra_passes = renderer.layer_stats().extra_passes;
            (extra_passes == 0 || unconfirmed_extra_layer_passes(renderer) == 0)
                && l.presented
                    .as_ref()
                    .is_some_and(|p| p.exact_shown_surface(rt, &l.config, surface))
                && (retained_ready_for_unchanged_blit(
                    renderer,
                    dst,
                    l.config.format,
                    target_format,
                    size,
                    clear,
                    crate::time::now(),
                ) || (extra_passes == 0
                    && ui_baseline_ready_for_unchanged_draw(rt, renderer, target_format)))
        }
}

/// Returns `true` when the GPU already holds the exact prepared UI instance baseline for `rt`
/// with matching target format and fade stops, proving `renderer.draw` can encode directly
/// without running `prepare_gpu_resources_with` or `prepare_ui`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn ui_baseline_ready_for_unchanged_draw(
    rt: &crate::runtime::RuntimeCore,
    renderer: &crate::render::Renderer,
    target_format: rune_gpu::TextureFormat,
) -> bool {
    target_format == renderer.format()
        && renderer.fade_stops() == rt.fade_stops()
        && renderer
            .core
            .matches_prepared_ui_baseline(rt.upload_baseline_paint(false), rt.instances.len())
}

/// Returns `false` when `partial-damage` is disabled so callers fall back to whole-frame drawing.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "partial-damage", test, feature = "test-hooks"))
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn retained_ready_for_unchanged_blit(
    _renderer: &crate::render::Renderer,
    _dst: &rune_gpu::Texture,
    _surface_format: rune_gpu::TextureFormat,
    _target_format: rune_gpu::TextureFormat,
    _size: (u32, u32),
    _clear: [f32; 4],
    _now: crate::time::Instant,
) -> bool {
    false
}

/// Checks whether `renderer` already holds a current retained-damage texture matching `target`
/// for an `UnchangedPresentBlit` frame (refreshing an active unfocused window's TTL so stationary
/// `after_presented` bursts stay on the zero-alloc cached blit path without rebuilding or
/// diffing instances).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "partial-damage", test, feature = "test-hooks")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn retained_ready_for_unchanged_blit(
    renderer: &crate::render::Renderer,
    dst: &rune_gpu::Texture,
    surface_format: rune_gpu::TextureFormat,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
    clear: [f32; 4],
    now: crate::time::Instant,
) -> bool {
    if target_format != renderer.format()
        || !rune_render_core::damaged::supports_clear(clear)
        || renderer.core.redraws_in_place(false).is_err()
        || (dst.width(), dst.height()) != size
    {
        return false;
    }
    let mut guard = renderer.core.lock_damage();
    let d = &mut *guard;
    if d.loop_armed
        || d.looped
        || d.scroll_blit.is_some()
        || d.pixel.is_some()
        || d.slots != rune_render_core::damaged::Slots::Off
        || d.clear != clear
        || !d.armed.is_empty()
    {
        return false;
    }
    if let rune_render_core::damaged::RetainedState::Current {
        unfocused_since: Some(since),
        ..
    } = &mut d.retained
    {
        if now.saturating_duration_since(*since)
            >= rune_render_core::damaged::retained::UNFOCUSED_RETAINED_RELEASE_AFTER
        {
            return false;
        }
        *since = now;
    }
    if !d.retained.is_current() {
        return false;
    }
    let can_copy = d.use_copy
        && d.copy_ring_target == rune_render_core::damaged::CopyRingTarget::NonPreserving
        && dst.usage().contains(rune_gpu::TextureUsages::COPY_DST)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC));
    let can_blit = !d.use_copy
        && d.blit.as_ref().is_some_and(|b| b.format == target_format)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.blit_bind.is_some());
    (can_copy || can_blit)
        && d.retained.as_allocated().is_some_and(|k| {
            (k.texture.width(), k.texture.height()) == size
                && k.texture.format() == surface_format
                && k.view_format == target_format
        })
        && renderer.core.check_armed_in_place(d, false, dst).is_ok()
}

/// Satisfies an `UnchangedPresentBlit` frame directly from `Renderer`'s current retained-damage
/// texture with zero instance diffing or `prepare_ui`.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_draw_unchanged_present_blit_core(
    renderer: &crate::render::Renderer,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    surface_format: rune_gpu::TextureFormat,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
    clear: [f32; 4],
) -> bool {
    try_draw_cached_retained_blit_core(
        renderer,
        encoder,
        target,
        surface_format,
        target_format,
        size,
        clear,
        false,
    )
}

/// Satisfies an unchanged empty-damage `Gate::Draw` frame directly from `Renderer`'s current
/// retained-damage texture via one fullscreen exact-texel `Blit` render pass (or a single
/// whole-texture copy on non-preserving `COPY_DST` targets), skipping the redundant
/// `"frame (damage)"` render pass on `kept_view` and all instance/clear-quad encoding.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_draw_empty_damage_blit_core(
    renderer: &crate::render::Renderer,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    surface_format: rune_gpu::TextureFormat,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
    clear: [f32; 4],
) -> bool {
    try_draw_cached_retained_blit_core(
        renderer,
        encoder,
        target,
        surface_format,
        target_format,
        size,
        clear,
        true,
    )
}

/// Returns `false` when `partial-damage` is disabled so callers fall back to whole-frame drawing.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "partial-damage", test, feature = "test-hooks"))
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn try_draw_cached_retained_blit_core(
    _renderer: &crate::render::Renderer,
    _encoder: &mut rune_gpu::CommandEncoder,
    _target: &rune_gpu::TextureView,
    _surface_format: rune_gpu::TextureFormat,
    _target_format: rune_gpu::TextureFormat,
    _size: (u32, u32),
    _clear: [f32; 4],
    _require_synthetic_arm: bool,
) -> bool {
    false
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "partial-damage", test, feature = "test-hooks")))]
#[allow(clippy::too_many_arguments)]
fn try_draw_cached_retained_blit_core(
    renderer: &crate::render::Renderer,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    surface_format: rune_gpu::TextureFormat,
    target_format: rune_gpu::TextureFormat,
    size: (u32, u32),
    clear: [f32; 4],
    require_synthetic_arm: bool,
) -> bool {
    if target_format != renderer.format()
        || !rune_render_core::damaged::supports_clear(clear)
        || renderer.core.redraws_in_place(false).is_err()
    {
        return false;
    }
    let dst = target.texture();
    if (dst.width(), dst.height()) != size {
        return false;
    }
    let mut guard = renderer.core.lock_damage();
    let d = &mut *guard;
    let armed_ok = if require_synthetic_arm {
        d.armed.as_slice() == [[0u32, 0, 1, 1]].as_slice()
    } else {
        d.armed.is_empty()
    };
    if d.loop_armed
        || d.looped
        || d.scroll_blit.is_some()
        || d.pixel.is_some()
        || d.slots != rune_render_core::damaged::Slots::Off
        || d.clear != clear
        || !armed_ok
        || !d.retained.is_current()
    {
        return false;
    }
    let can_copy = d.use_copy
        && d.copy_ring_target == rune_render_core::damaged::CopyRingTarget::NonPreserving
        && dst.usage().contains(rune_gpu::TextureUsages::COPY_DST)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC));
    let can_blit = !d.use_copy
        && d.blit.as_ref().is_some_and(|b| b.format == target_format)
        && d.retained
            .as_allocated()
            .is_some_and(|k| k.blit_bind.is_some());
    if !can_copy && !can_blit {
        return false;
    }
    let format_ok = d.retained.as_allocated().is_some_and(|k| {
        (k.texture.width(), k.texture.height()) == size
            && k.texture.format() == surface_format
            && k.view_format == target_format
    });
    if !format_ok {
        return false;
    }
    if renderer.core.check_armed_in_place(d, false, dst).is_err() {
        return false;
    }
    let runs = d.runs.take();
    if let Some(retired) = d.retained.promote_non_volatile_or_invalidate() {
        d.armed.clear();
        d.loop_armed = false;
        d.copy_ring.reset();
        d.scratch.stash_runs(runs);
        d.drawn = Some(Err("purged"));
        d.sync_gauge();
        drop(guard);
        drop(retired);
        return false;
    }
    let Some(kept) = d.retained.as_allocated() else {
        d.scratch.stash_runs(runs);
        return false;
    };
    let kept_texture = kept.texture.clone_handle();
    let blit_bind = can_blit.then(|| kept.blit_bind.as_ref().expect("checked").clone());
    let blit_pipeline = can_blit.then(|| d.blit.as_ref().expect("checked").pipeline.clone());
    d.copy_ring.reset();
    d.armed.clear();
    d.loop_armed = false;
    let policy = d.policy;
    d.retained
        .step_with_policy(rune_render_core::damaged::RetainedEvent::BeginDraw, policy);
    drop(guard);

    renderer.core.flush_uploads(encoder);
    if can_copy {
        encoder.copy_texture_to_texture(
            kept_texture.as_image_copy(),
            dst.as_image_copy(),
            rune_gpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
    } else {
        let pipeline = blit_pipeline.as_ref().expect("checked");
        let bind = blit_bind.as_ref().expect("checked");
        renderer.core.note_extra_draw_pass(1, 1);
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("damage blit"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    }

    let mut d = renderer.core.lock_damage();
    let retired_scroll = d.retained.tick_scroll_back_idle();
    let policy = d.policy;
    d.retained.step_with_policy(
        rune_render_core::damaged::RetainedEvent::FinishDraw { partial: true },
        policy,
    );
    d.scratch.stash_runs(runs);
    d.sync_gauge();
    d.last_restore.record(can_copy);
    if can_copy {
        d.last_copy_plan.record(rune_render_core::damaged::CopyPlan::Whole);
    }
    d.drawn = Some(Ok(crate::render::KeptDraw::Partial));
    drop(d);
    drop(retired_scroll);
    true
}