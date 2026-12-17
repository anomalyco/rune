//! GPU resource upload, partial-damage planning (`FrameStage::Damage`), and default-UI upload
//! preparation (`prepare_ui`) for [`super::Host`].

use super::*;

/// Whether the attached compositor may paint custom passes or effect slots on this frame.
///
/// Mirrors `window::win32::resize_sync::frame::drag_target_exact`: when an attached compositor
/// reports `draws_own() == false` and the frame carries no `El::effect` slots or non-zero
/// `El::mark`s, it delegates straight to `Frame::draw_ui` and can share the preserving copy-ring,
/// GPU `ScrollBlit`, and pre-encode `prepare_ui` fast paths.
#[inline]
#[doc(hidden)] pub fn is_compositor_active(app: &dyn super::super::WindowApp) -> bool {
    app.has_compositor()
        && (app.compositor_draws_own() || app.rt().paint.has_compositor_markers())
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn prepare_window_render(
    host: &mut Host,
    drawable: rune_gpu::SurfaceTexture,
    corners: f32,
    looped: Option<&Vec<u32>>,
    pose_plan: Option<crate::present::PosePlan>,
    profile: &mut FrameProfile,
    info: &mut StepInfo,
) -> RenderPrep<PreparedWindowFrame> {
    let _upload = StageGuard::enter(FrameStage::Upload);
    host.app.rt_mut().frame.clear_default_ui_prepared();
    let (size, has_alpha) = match host.win.as_ref() {
        Some(l) => ((l.config.width, l.config.height), l.alpha.is_some()),
        None => unreachable!("window lives across frame"),
    };
    let mut pose_plan = pose_plan;
    host.flush_disjoint_images_for_pose(&mut pose_plan);
    let (encoded_present_frame_id, pose_only) =
        host.prepare_retained_pose_for_render(pose_plan, size, has_alpha);
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        unreachable!("window and gpu live across frame");
    };
    let target_format = crate::window::blend_target(l.config.format, host.app.rt().srgb_blend());
    let view = drawable.texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: (target_format != l.config.format).then_some(target_format),
        ..Default::default()
    });
    // A client-side frame's rounded bottom corners: the content outside them is cleared off
    // this drawable, right after everything else that draws there.
    if corners > 0. {
        crate::window::surface::corners::prepare(
            &mut l.corners,
            &gpu.device,
            &gpu.queue,
            size,
            target_format,
            corners,
        );
    }
    if pose_only {
        l.damage.reset();
        profile.mark_uploaded();
        let encoder = renderer.core.track_command_encoder(create_frame_encoder(gpu));
        profile.set_whole_why("retained pose");
        return RenderPrep::Ready(PreparedWindowFrame {
            frame: drawable,
            view,
            encoder,
            target_format,
            size,
            part: None,
            whole_why: Some("retained pose"),
            present_rect: None,
            capture: None,
            encoded_present_frame_id,
            pose_only: true,
            ui_prepared: false,
            unchanged_present_blit: false,
        });
    }
    #[cfg(not(target_arch = "wasm32"))]
    if super::can_prepare_unchanged_present_blit(
        host.app.as_ref(), !host.after_presented.is_empty(), l, gpu, renderer, &drawable.texture, corners, has_alpha, looped, target_format, size,
    ) {
        l.damage.synthetic_present = true;
        profile.mark_uploaded();
        let encoder = renderer.core.track_command_encoder(create_frame_encoder(gpu));
        return RenderPrep::Ready(PreparedWindowFrame {
            frame: drawable,
            view,
            encoder,
            target_format,
            size,
            part: Some(damage::RectList::single([0, 0, 1, 1])),
            whole_why: None,
            present_rect: None,
            capture: None,
            encoded_present_frame_id,
            pose_only: false,
            ui_prepared: false,
            unchanged_present_blit: true,
        });
    }
    // Pending image atlas writes: in-place slot updates route to partial damage; full-page uploads draw whole.
    let dirty_images = host.app.rt().images.dirty_images();
    let upload_paint = {
        let rt = host.app.rt_mut();
        #[cfg(all(target_os = "windows", feature = "media"))]
        let (fixed_alpha, mut layers_again) = (host.options.transparent, false);
        prepare_gpu_resources_with(renderer, gpu, rt, size, true, |renderer, rt| {
            // Playing clips on their own layer (`video_layer`): the surfaces this frame punches out.
            #[cfg(all(target_os = "windows", feature = "media"))]
            {
                let premultiplied = l.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied;
                let punch_ready = renderer.surface_punch_ready();
                let native = &mut l.native;
                let layers = native.video_layers.frame(
                    &rt.surfaces,
                    &rt.instances,
                    native.mode.handover(),
                    premultiplied,
                    punch_ready,
                    fixed_alpha,
                );
                renderer.set_punched_surfaces(layers.punched);
                layers_again = layers.again;
            }
            #[cfg(not(all(target_os = "windows", feature = "media")))]
            let _ = (renderer, rt);
        });
        #[cfg(all(target_os = "windows", feature = "media"))]
        {
            info.animating |= layers_again;
        }
        #[cfg(not(all(target_os = "windows", feature = "media")))]
        let _ = info;
        // The paint the instances come from, and on a loop-only frame the only ones it changed.
        let proof = rt.upload_prefix_proof(looped.is_some());
        let upload_paint = rt.upload_baseline_paint(looped.is_some());
        rt.note_upload_prefix_submitted(upload_paint, proof, rt.instances.len());
        renderer.next_instances_with_prefix(upload_paint, looped.cloned(), proof, &rt.instances);
        upload_paint
    };
    let encoder = renderer.core.track_command_encoder(create_frame_encoder(gpu));
    // Check retained pose arming BEFORE damage planning so an arming frame neither wastes
    // partial-damage work nor leaves stale armed damage rects behind on the renderer.
    // Re-check post-upload image state so freshly uploaded or disjoint offscreen shelf tiles do
    // not block arming while bound-page or visible-slot retries still fail closed.
    let blocking_dirty_images = !host.app.rt().dirty_images_safe_for_pose_only();
    let pose_arming = host.maybe_stage_arm_retained_pose(
        size,
        has_alpha,
        blocking_dirty_images,
        looped.is_some(),
    );
    let compositor_active = is_compositor_active(host.app.as_ref());
    let (part, whole_why) = {
        let _damage = StageGuard::enter(FrameStage::Damage);
        if pose_arming {
            if let Some(l) = host.win.as_mut() {
                let rt = host.app.rt();
                let (clear, atlas, swap) = (
                    rt.clear_color_for([size.0 as f32, size.1 as f32]),
                    damage::GlyphAtlas::of(&rt.text.atlas),
                    l.swap_generation(),
                );
                let _ = l
                    .damage
                    .plan(None, &rt.instances, size, clear, swap, atlas, rt.fade_stops(), false);
            }
            profile.set_whole_why("retained pose arm");
            (None, Some("retained pose arm"))
        } else {
            let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
                unreachable!("window and gpu live across frame");
            };
            let rt = host.app.rt();
            let surface_damage = renderer.core.plan_surface_damage(&rt.instances, size);
            let (surface_whole, surface_rects): (bool, &[[u32; 4]]) = match &surface_damage {
                rune_render_core::upload::surfaces::SurfaceDamagePlan::Unchanged => (false, &[]),
                rune_render_core::upload::surfaces::SurfaceDamagePlan::Rects(r) => (false, r.as_slice()),
                rune_render_core::upload::surfaces::SurfaceDamagePlan::Whole => (true, &[]),
            };
            let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
            let copy_dst = crate::render::damage_restore_via_copy(l.config.usage, gpu.backend());
            let whole = if l.alpha.is_some() {
                Some("alpha")
            } else if dirty_images.is_whole() {
                Some("image")
            } else if surface_whole {
                Some("surface")
            } else if compositor_active && !host.app.compositor_partial_frames() {
                Some("compositor")
            } else if let Some(why) = gpu.whole_frames_reason() {
                Some(why)
            } else if damage::whole_frames() {
                Some("whole frames")
            } else if !crate::render::supports_clear(clear) {
                Some("translucent clear")
            } else {
                renderer.core.damage_size_cap_reason(size, l.config.format)
            };
            let swap = l.swap_generation();
            let atlas = damage::GlyphAtlas::of(&rt.text.atlas);
            let fade_stops = rt.fade_stops();
            let allow_scroll = crate::render::damage_supports_scroll_blit(
                l.config.usage,
                gpu.backend(),
                renderer.supports_first_instance(),
                renderer.format(),
            ) && !compositor_active
                && crate::render::scroll_blit_fits(size, l.config.format);
            let scrolling = rt.scrolling();
            let suppressed_unfocused = renderer.core.is_damage_suppressed_unfocused();
            #[cfg(not(target_arch = "wasm32"))]
            let allow_unfocused_quiet_blit = UnfocusedQuietBlitProbe {
                whole_none: whole.is_none(),
                compositor_active,
                corners_zero: corners == 0.0,
                looped_none: looped.is_none(),
                dirty_images_none: dirty_images.is_none(),
                surfaces_empty: rt.surfaces.is_empty(),
                effects_empty: super::has_no_effects(rt),
                loop_check_on: rt.loop_check_on(),
                actively_paced: !host.idle
                    || l.paced()
                    || !host.after_presented.is_empty()
                    || rt.has_pending_after_presented(),
            }
            .eligible();
            #[cfg(target_arch = "wasm32")]
            let allow_unfocused_quiet_blit = false;
            let allow_unfocused_scroll =
                whole.is_none() && allow_scroll && looped.is_none() && scrolling;
            if suppressed_unfocused && !allow_unfocused_scroll && !allow_unfocused_quiet_blit {
                renderer.arm_for_compositor(false);
                renderer.set_damage_copy_target(damage::copy_ring_target(
                    l.surface.as_ref(),
                    swap,
                    l.config.present_mode,
                    false,
                ));
                l.damage.note_whole(size, clear, swap, atlas, fade_stops);
                let r = whole.unwrap_or("unfocused");
                profile.set_whole_why(r);
                (None, Some(r))
            } else {
                // Opted-in compositor partial frames; keep `Slots::Off` when quiet so `ScrollBlit` stays eligible.
                renderer.arm_for_compositor(
                    whole.is_none()
                        && compositor_active
                        && host.app.compositor_partial_frames(),
                );
                #[cfg(target_os = "windows")]
                let compositor_mailbox_preserving = l.compositor_paced_mailbox_preserving();
                #[cfg(not(target_os = "windows"))]
                let compositor_mailbox_preserving = false;
                renderer.set_damage_copy_target(damage::copy_ring_target_with_pacing(
                    l.surface.as_ref(),
                    swap,
                    l.config.present_mode,
                    whole.is_none() && corners == 0.0 && !compositor_active,
                    compositor_mailbox_preserving,
                ));
                let loop_ok = !suppressed_unfocused
                    && looped.is_none_or(|p| {
                        match l.damage.can_patch_loop(
                            renderer.last_instances(),
                            &rt.instances,
                            p,
                            size,
                            clear,
                            swap,
                            atlas,
                            fade_stops,
                        ) {
                            Ok(()) => true,
                            Err(why) => {
                                profile.set_loop_why(why);
                                false
                            }
                        }
                    });
                let armed = looped
                    .map(Vec::as_slice)
                    .filter(|_| {
                        whole.is_none()
                            && loop_ok
                            && dirty_images.is_none()
                            && surface_rects.is_empty()
                    })
                    .and_then(|p| {
                        match renderer.core.arm_loop_inline_damage(
                            &gpu.device,
                            &gpu.queue,
                            upload_paint,
                            &rt.instances,
                            p,
                            clear,
                            size,
                            l.config.format,
                            copy_dst,
                        ) {
                            Ok(rects) => Some(rects),
                            Err(why) => {
                                profile.set_loop_why(why);
                                None
                            }
                        }
                    });
                if let Some((present, synthetic_present)) = armed {
                    l.damage.synthetic_present = synthetic_present;
                    (Some(present), None)
                } else {
                    let skip_prefix = renderer.damage_skip_prefix(
                        rt.upload_prefix_proof(looped.is_some()),
                        &rt.instances,
                    );
                    let most_pct = l.damage.most_pct_for_gpu(gpu);
                    let planned = l.damage.plan_with_images_surfaces_scroll_hint_and_most_inline(
                        renderer.last_instances(),
                        &rt.instances,
                        size,
                        clear,
                        swap,
                        atlas,
                        fade_stops,
                        whole.is_none(),
                        dirty_images.as_rects(),
                        surface_rects,
                        skip_prefix,
                        allow_scroll,
                        scrolling,
                        most_pct,
                    );
                    match planned.plan {
                        damage::InlinePlan::All(why) => {
                            let r = whole.unwrap_or(why);
                            profile.set_whole_why(r);
                            (None, Some(r))
                        }
                        damage::InlinePlan::Part { .. }
                            if suppressed_unfocused
                                && !(allow_unfocused_quiet_blit && l.damage.synthetic_present) =>
                        {
                            profile.set_whole_why("unfocused");
                            (None, Some("unfocused"))
                        }
                        damage::InlinePlan::Part { draw, present } => {
                            #[cfg(not(target_arch = "wasm32"))]
                            let unfocused_arm =
                                if l.damage.synthetic_present && allow_unfocused_quiet_blit {
                                    prepare_unfocused_synthetic_quiet_blit(
                                        renderer,
                                        &gpu.device,
                                        &draw,
                                        clear,
                                        size,
                                        l.config.format,
                                        copy_dst,
                                        crate::time::now(),
                                    )
                                } else {
                                    UnfocusedQuietArm::NotApplicable
                                };
                            #[cfg(target_arch = "wasm32")]
                            let unfocused_arm = UnfocusedQuietArm::NotApplicable;
                            match unfocused_arm {
                                UnfocusedQuietArm::ArmedDirectly => (Some(present), None),
                                UnfocusedQuietArm::Rejected(why) => {
                                    profile.set_whole_why(why);
                                    (None, Some(why))
                                }
                                UnfocusedQuietArm::NotApplicable => {
                                    renderer.arm_damage_culled_with_synthetic(
                                        &gpu.device,
                                        &gpu.queue,
                                        &rt.instances,
                                        &draw,
                                        clear,
                                        size,
                                        l.config.format,
                                        copy_dst,
                                        l.damage.synthetic_present,
                                    );
                                    let first_dirty = match (
                                        planned.first_dirty_image,
                                        renderer.core.first_changed_surface_before(),
                                    ) {
                                        (Some(a), Some(b)) => Some(a.min(b)),
                                        (Some(a), None) | (None, Some(a)) => Some(a),
                                        (None, None) => None,
                                    };
                                    renderer.note_armed_dirty_image(&rt.instances, first_dirty);
                                    (Some(present), None)
                                }
                            }
                        }
                        damage::InlinePlan::ScrollBlit {
                            blit,
                            draw,
                            present,
                        } => {
                            if !compositor_active
                                && renderer.arm_damage_scroll_culled(
                                    &gpu.device,
                                    &gpu.queue,
                                    &rt.instances,
                                    blit,
                                    &draw,
                                    clear,
                                    size,
                                    l.config.format,
                                    copy_dst,
                                )
                            {
                                (Some(present), None)
                            } else {
                                let r = whole.unwrap_or("scroll");
                                profile.set_whole_why(r);
                                (None, Some(r))
                            }
                        }
                    }
                }
            }
        }
    };
    // Run default-UI `prepare_ui` inside `FrameStage::Upload` so shadow diffing, compact glyph
    // repacking, and staging writes are not misattributed to `FrameStage::Encode`.
    let (ui_prepared, need_recovery_redraw) = if !compositor_active
        && !pose_arming
        && !host.poll_gpu_loss()
        && let Some((gpu, renderer)) = host.gpu.as_mut()
    {
        let invalidated = prepare_default_ui_for_upload(
            gpu,
            renderer,
            host.app.rt_mut(),
            size,
            upload_paint,
        );
        (true, invalidated)
    } else {
        (false, false)
    };
    if need_recovery_redraw && let Some(l) = host.win.as_ref() {
        l.request_redraw();
    }
    profile.mark_uploaded();
    RenderPrep::Ready(PreparedWindowFrame {
        frame: drawable,
        view,
        encoder,
        target_format,
        size,
        part,
        whole_why,
        present_rect: None,
        capture: None,
        encoded_present_frame_id,
        pose_only: false,
        ui_prepared,
        unchanged_present_blit: false,
    })
}

/// Runs default-UI `prepare_ui` inside `FrameStage::Upload`, invalidates retained text/paint
/// caches if an atlas eviction occurred mid-prepare, and latches `default_ui_prepared` whenever
/// the renderer holds a matching `Baseline::Shadow` or compact `Baseline::Hashes` baseline so
/// delegating compositors never run a redundant second `prepare_ui` on the same frame.
#[doc(hidden)] pub fn prepare_default_ui_for_upload(
    gpu: &crate::render::Gpu,
    renderer: &mut crate::render::Renderer,
    rt: &mut crate::runtime::RuntimeCore,
    size: (u32, u32),
    upload_paint: u64,
) -> bool {
    renderer.set_fade_stops(rt.fade_stops());
    crate::frame::host_step::sync_effect_slices(renderer, rt);
    let before = (
        rt.text.atlas.clock(),
        rt.text.atlas.outlines.generation(),
        rt.text.atlas.resets(),
        rt.text.atlas.resident_caches.len(),
    );
    let paint = rt.paint_buffers_mut();
    renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, size);
    let invalidated = rt.text.atlas.clock() != before.0
        || rt.text.atlas.outlines.generation() != before.1
        || rt.text.atlas.resets() != before.2
        || rt.text.atlas.resident_caches.len() < before.3;
    if invalidated {
        rt.invalidate_rendered_text();
    }
    if renderer
        .core
        .matches_prepared_ui_baseline(upload_paint, rt.instances.len())
    {
        let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
        let post_ui_paint = rt.upload_baseline_paint(true);
        rt.frame.latch_default_ui_prepared(
            renderer.core.prepare_seq(),
            size,
            clear,
            renderer.fade_stops(),
            renderer.srgb_blend(),
            post_ui_paint,
            upload_paint,
            rt.instances.len(),
        );
    } else {
        rt.frame.clear_default_ui_prepared();
    }
    invalidated
}

/// Fail-closed pre-plan probe deciding whether an actively paced unfocused window may evaluate
/// empty-damage (`synthetic_present`) quiet-blit priming instead of immediately reporting
/// `whole_why = "unfocused"`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct UnfocusedQuietBlitProbe {
    #[doc(hidden)] pub whole_none: bool,
    #[doc(hidden)] pub compositor_active: bool,
    #[doc(hidden)] pub corners_zero: bool,
    #[doc(hidden)] pub looped_none: bool,
    #[doc(hidden)] pub dirty_images_none: bool,
    #[doc(hidden)] pub surfaces_empty: bool,
    #[doc(hidden)] pub effects_empty: bool,
    #[doc(hidden)] pub loop_check_on: bool,
    #[doc(hidden)] pub actively_paced: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl UnfocusedQuietBlitProbe {
    #[inline]
    #[doc(hidden)] pub const fn eligible(self) -> bool {
        self.whole_none
            && !self.compositor_active
            && self.corners_zero
            && self.looped_none
            && self.dirty_images_none
            && self.surfaces_empty
            && self.effects_empty
            && !self.loop_check_on
            && self.actively_paced
    }
}

/// Outcome of preparing an actively paced unfocused `synthetic_present` quiet-blit frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UnfocusedQuietArm {
    /// Focused window, non-synthetic draw rect, or matching unexpired unfocused `Retained` whose
    /// `unfocused_since` timestamp was refreshed: continue into `arm_damage_culled_with_synthetic`.
    NotApplicable,
    /// Unfocused quiet-blit priming (`PrimingUnfocused`) or allocation (`Behind`) was armed on
    /// `DamageState`; skip `arm_damage_culled_with_synthetic`.
    #[cfg_attr(
        any(target_arch = "wasm32", not(any(feature = "partial-damage", test, feature = "test-hooks"))),
        allow(dead_code)
    )]
    ArmedDirectly,
    /// Rejected due to clear, size, or policy cap; caller records whole-frame reason.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Rejected(&'static str),
}

/// Whole-frame fallback when `partial-damage` is disabled.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "partial-damage", test, feature = "test-hooks"))
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn prepare_unfocused_synthetic_quiet_blit(
    _renderer: &crate::render::Renderer,
    _device: &rune_gpu::Device,
    _draw: &[[u32; 4]],
    _clear: [f32; 4],
    _size: (u32, u32),
    _format: rune_gpu::TextureFormat,
    _copy_dst: bool,
    _now: crate::time::Instant,
) -> UnfocusedQuietArm {
    UnfocusedQuietArm::Rejected("whole frames")
}

/// Advances unfocused `RetainedState` for an actively paced empty-damage (`synthetic_present`)
/// frame so stationary unfocused windows can prime and execute `EmptyDamageBlitGate` while still
/// expiring cleanly after `UNFOCUSED_RETAINED_RELEASE_AFTER` (`2 s`) of unfocused idle.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "partial-damage", test, feature = "test-hooks")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn prepare_unfocused_synthetic_quiet_blit(
    renderer: &crate::render::Renderer,
    device: &rune_gpu::Device,
    draw: &[[u32; 4]],
    clear: [f32; 4],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    copy_dst: bool,
    now: crate::time::Instant,
) -> UnfocusedQuietArm {
    use rune_render_core::damaged::retained::UNFOCUSED_RETAINED_RELEASE_AFTER;
    use rune_render_core::damaged::{
        Blit, Clear, Retained, RetainedDamagePolicy, RetainedHazards, RetainedSpec, RetainedState,
    };

    if draw != [[0u32, 0, 1, 1]].as_slice() {
        return UnfocusedQuietArm::NotApplicable;
    }

    enum Step {
        NotApplicable,
        PrimeDirect,
        Allocate,
        Reject(&'static str),
    }

    let view_format = renderer.format();
    let needs_blit = !copy_dst;
    let spec = RetainedSpec { size, format, view_format, needs_blit };

    let mut retired: Option<Retained> = None;
    let outcome = {
        let mut guard = renderer.core.lock_damage();
        let d = &mut *guard;
        let unfocused = matches!(
            d.retained,
            RetainedState::ColdUnfocused { .. }
                | RetainedState::PrimingUnfocused { .. }
                | RetainedState::PrimedUnfocused { .. }
                | RetainedState::Behind { unfocused_since: Some(_), .. }
                | RetainedState::Current { unfocused_since: Some(_), .. }
        );
        if !unfocused {
            return UnfocusedQuietArm::NotApplicable;
        }
        let mobile_tbdr_gated = d.policy == RetainedDamagePolicy::MobileTbdr
            && d.policy.gates_small_area_for(size, format);
        let step = if !rune_render_core::damaged::supports_clear(clear) {
            Step::Reject("clear")
        } else if size.0 == 0 || size.1 == 0 {
            Step::Reject("size")
        } else if d.policy.exceeds_cap_for(size, format) {
            Step::Reject(d.policy.reject_reason(true))
        } else {
            match &mut d.retained {
                RetainedState::Behind { retained, unfocused_since: Some(since), .. }
                | RetainedState::Current { retained, unfocused_since: Some(since), .. } => {
                    if now.saturating_duration_since(*since) < UNFOCUSED_RETAINED_RELEASE_AFTER
                        && retained.matches(spec)
                    {
                        *since = now;
                        Step::NotApplicable
                    } else if mobile_tbdr_gated {
                        Step::Reject(d.policy.reject_reason_for(false, true))
                    } else {
                        Step::PrimeDirect
                    }
                }
                _ if mobile_tbdr_gated => Step::Reject(d.policy.reject_reason_for(false, true)),
                RetainedState::PrimedUnfocused { spec: old, since }
                    if *old == spec
                        && now.saturating_duration_since(*since)
                            < UNFOCUSED_RETAINED_RELEASE_AFTER =>
                {
                    Step::Allocate
                }
                RetainedState::ColdUnfocused { .. }
                | RetainedState::PrimingUnfocused { .. }
                | RetainedState::PrimedUnfocused { .. } => Step::PrimeDirect,
                _ => Step::NotApplicable,
            }
        };
        match step {
            Step::NotApplicable => UnfocusedQuietArm::NotApplicable,
            Step::Reject(why) => {
                if d.policy.exceeds_cap_for(size, format) || mobile_tbdr_gated {
                    let prev = std::mem::replace(
                        &mut d.retained,
                        RetainedState::ColdUnfocused { since: now },
                    );
                    retired = match prev {
                        RetainedState::Behind { retained, .. }
                        | RetainedState::Current { retained, .. } => Some(retained),
                        _ => None,
                    };
                }
                d.armed.clear();
                d.loop_armed = false;
                d.hazard_scratch.reset_armed();
                let old_runs = d.runs.take();
                d.scratch.stash_runs(old_runs);
                (d.layers_reached, d.use_copy, d.drawn) = (false, false, Some(Err(why)));
                d.present_baseline.begin_frame();
                d.sync_gauge();
                UnfocusedQuietArm::Rejected(why)
            }
            Step::PrimeDirect | Step::Allocate => {
                if matches!(step, Step::PrimeDirect) {
                    let prev = std::mem::replace(
                        &mut d.retained,
                        RetainedState::PrimingUnfocused { spec, since: now },
                    );
                    retired = match prev {
                        RetainedState::Behind { retained, .. }
                        | RetainedState::Current { retained, .. } => Some(retained),
                        _ => None,
                    };
                } else {
                    if clear == [0.0; 4]
                        && d.clear_transparent
                            .as_ref()
                            .is_none_or(|c| c.format != view_format)
                    {
                        d.clear_transparent = Some(Clear::new(device, view_format));
                    }
                    if needs_blit && d.blit.as_ref().is_none_or(|b| b.format != view_format) {
                        d.blit = Some(Blit::new(device, view_format));
                    }
                    let view_formats = if view_format != format {
                        &[view_format][..]
                    } else {
                        &[]
                    };
                    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
                        | rune_gpu::TextureUsages::COPY_SRC
                        | if needs_blit {
                            rune_gpu::TextureUsages::TEXTURE_BINDING
                        } else {
                            rune_gpu::TextureUsages::COPY_DST
                        };
                    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
                        label: Some("last frame"),
                        size: rune_gpu::Extent3d {
                            width: size.0,
                            height: size.1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: rune_gpu::TextureDimension::D2,
                        format,
                        usage,
                        view_formats,
                    });
                    let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
                        format: (view_format != format).then_some(view_format),
                        ..Default::default()
                    });
                    let blit_bind = needs_blit
                        .then(|| d.blit.as_ref().expect("blit prepared").bind(device, &view));
                    d.retained = RetainedState::PrimedUnfocused { spec, since: now };
                    d.retained.install(Retained {
                        texture: texture.into(),
                        view,
                        view_format,
                        blit_bind,
                        hazards: RetainedHazards::default(),
                        scroll_back: None,
                    });
                }
                d.armed.clear();
                d.hazard_scratch.reset_armed();
                d.armed.push([0, 0, 1, 1]);
                let old_runs = d.runs.take();
                d.scratch.stash_runs(old_runs);
                (
                    d.layers_reached,
                    d.loop_armed,
                    d.use_copy,
                    d.clear,
                    d.last_restore,
                    d.last_copy_plan,
                ) = (
                    false,
                    false,
                    copy_dst,
                    clear,
                    Default::default(),
                    Default::default(),
                );
                d.scroll_blit = None;
                d.last_scroll_blit = Default::default();
                d.drawn = Some(Err("drawn by the compositor"));
                d.present_baseline.begin_frame();
                d.sync_gauge();
                UnfocusedQuietArm::ArmedDirectly
            }
        }
    };
    drop(retired);
    outcome
}
