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
pub(in crate::window::host) fn is_compositor_active(app: &dyn super::super::WindowApp) -> bool {
    app.has_compositor()
        && (app.compositor_draws_own() || app.rt().paint.has_compositor_markers())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::window::host) fn prepare_window_render(
    host: &mut Host,
    drawable: wgpu::SurfaceTexture,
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
    let view = drawable.texture.create_view(&wgpu::TextureViewDescriptor {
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
                let premultiplied = l.config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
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
                rune_render::upload::surfaces::SurfaceDamagePlan::Unchanged => (false, &[]),
                rune_render::upload::surfaces::SurfaceDamagePlan::Rects(r) => (false, r.as_slice()),
                rune_render::upload::surfaces::SurfaceDamagePlan::Whole => (true, &[]),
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
            if suppressed_unfocused
                && (whole.is_some() || !allow_scroll || looped.is_some() || !scrolling)
            {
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
                        damage::InlinePlan::Part { .. } if suppressed_unfocused => {
                            profile.set_whole_why("unfocused");
                            (None, Some("unfocused"))
                        }
                        damage::InlinePlan::Part { draw, present } => {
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
    let ui_prepared = if !compositor_active
        && !pose_arming
        && !host.poll_gpu_loss()
        && let Some((gpu, renderer)) = host.gpu.as_mut()
    {
        let rt = host.app.rt_mut();
        renderer.set_fade_stops(rt.fade_stops());
        crate::frame::host_step::sync_effect_slices(renderer, rt);
        let before = (
            rt.text.atlas.clock(),
            rt.text.atlas.outlines.generation(),
            rt.text.atlas.resident_caches.len(),
        );
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, size);
        let invalidated = rt.text.atlas.clock() != before.0
            || rt.text.atlas.outlines.generation() != before.1
            || rt.text.atlas.resident_caches.len() < before.2;
        if invalidated {
            rt.invalidate();
        }
        let has_shadow = !invalidated
            && renderer
                .core
                .held_instances(upload_paint, rt.instances.len())
                .is_some();
        if has_shadow {
            let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
            rt.frame.latch_default_ui_prepared(
                renderer.core.prepare_seq(),
                size,
                clear,
                renderer.fade_stops(),
                renderer.srgb_blend(),
                upload_paint,
                rt.instances.len(),
            );
        } else {
            rt.frame.clear_default_ui_prepared();
        }
        !invalidated
    } else {
        false
    };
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
    })
}
