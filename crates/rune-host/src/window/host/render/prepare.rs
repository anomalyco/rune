//! GPU resource upload, partial-damage planning (`FrameStage::Damage`), and default-UI upload
//! preparation (`prepare_ui`) for [`super::Host`].

use super::*;

mod unfocused;
#[doc(hidden)]
pub use self::unfocused::UnfocusedQuietArm;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use self::unfocused::{
    UnfocusedPartialCadenceProbe, UnfocusedQuietBlitProbe, prepare_unfocused_partial_cadence,
    prepare_unfocused_synthetic_quiet_blit,
};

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

/// Whether active or just-retired non-identity spatial nodes require a whole-frame redraw.
#[inline]
#[doc(hidden)] pub fn spatial_forces_whole_frame(
    had_non_identity: bool,
    cur_non_identity: bool,
    renderer_non_identity: bool,
    spatial_hints_usable: bool,
) -> bool {
    (had_non_identity || cur_non_identity || renderer_non_identity) && !spatial_hints_usable
}

/// Returns the spatial table to install on the flat `prepare_ui` fallback (`&[]` when all
/// active spatial nodes are `IDENTITY`, clearing any prior non-identity slots).
#[inline]
#[doc(hidden)] pub fn flat_fallback_spatial_nodes(
    rt: &crate::runtime::RuntimeCore,
) -> &[crate::render::SpatialNode] {
    if rt.has_non_identity_spatial_nodes() { rt.spatial_nodes() } else { &[] }
}

#[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
struct PendingSpatialArm {
    plan: damage::InlinePlan,
    copy_target: crate::render::CopyRingTarget,
    clear: [f32; 4],
    copy_dst: bool,
    suppressed_unfocused: bool,
    allow_unfocused_quiet_blit: bool,
    allow_unfocused_partial: bool,
}

#[allow(clippy::too_many_arguments)]
fn arm_window_part_damage(
    l: &crate::window::surface::Win, gpu: &crate::render::Gpu, renderer: &mut crate::render::Renderer,
    instances: &[crate::render::Instance], draw: &[[u32; 4]], present: damage::RectList<[i32; 4]>,
    first_dirty_image: Option<usize>, clear: [f32; 4], size: (u32, u32), copy_dst: bool,
    suppressed_unfocused: bool, allow_unfocused_quiet_blit: bool, allow_unfocused_partial: bool,
) -> (Option<damage::RectList<[i32; 4]>>, Option<&'static str>) {
    #[cfg(not(target_arch = "wasm32"))]
    let unfocused_arm = if l.damage.synthetic_present && allow_unfocused_quiet_blit {
        prepare_unfocused_synthetic_quiet_blit(renderer, &gpu.device, draw, clear, size, l.config.format, copy_dst, crate::time::now())
    } else if suppressed_unfocused && allow_unfocused_partial && !l.damage.synthetic_present {
        prepare_unfocused_partial_cadence(renderer, &gpu.device, draw, clear, size, l.config.format, copy_dst, crate::time::now())
    } else {
        UnfocusedQuietArm::NotApplicable
    };
    #[cfg(target_arch = "wasm32")]
    let unfocused_arm = {
        let _ = (suppressed_unfocused, allow_unfocused_quiet_blit, allow_unfocused_partial);
        UnfocusedQuietArm::NotApplicable
    };
    match unfocused_arm {
        UnfocusedQuietArm::ArmedDirectly => (Some(present), None),
        UnfocusedQuietArm::Rejected(why) => (None, Some(why)),
        UnfocusedQuietArm::NotApplicable => {
            renderer.arm_damage_culled_with_synthetic(
                &gpu.device, &gpu.queue, instances, draw, clear, size, l.config.format, copy_dst, l.damage.synthetic_present,
            );
            let first_dirty = match (first_dirty_image, renderer.core.first_changed_surface_before()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };
            renderer.note_armed_dirty_image(instances, first_dirty);
            (Some(present), None)
        }
    }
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
        Some(l) => ((l.config.width, l.config.height), l.has_offscreen_pass()),
        None => unreachable!("window lives across frame"),
    };
    let mut pose_plan = pose_plan;
    host.flush_disjoint_images_for_pose(&mut pose_plan);
    let (encoded_present_frame_id, pose_only) =
        host.prepare_retained_pose_for_render(pose_plan, size, has_alpha);
    let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
        unreachable!("window and gpu live across frame");
    };
    crate::frame::encoded::begin_sampled_surfaces(&host.frame_reports, renderer);
    let srgb_blend = host.app.rt().srgb_blend();
    let swap_format = crate::window::blend_target(l.config.format, srgb_blend);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
    l.native.wayland_hdr10.resize(&gpu.device, size);
    let target_format = l.composition_target_format(srgb_blend);
    let view_format = (swap_format != l.config.format).then_some(swap_format);
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
    let view = drawable.cached_view(view_format);
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))))]
    let view = drawable.texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: view_format,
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
    #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
    let had_spatial_nodes = renderer.has_active_spatial_nodes();
    let had_non_identity_spatial = renderer.has_non_identity_spatial_nodes();
    let upload_paint = {
        let rt = host.app.rt_mut();
        #[cfg(all(target_os = "windows", feature = "media"))]
        let (fixed_alpha, mut layers_again) = (host.options.transparent, false);
        renderer.set_edr_headroom(l.effective_edr_headroom(rt.edr_headroom().current));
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
        renderer.next_instances_with_prefix(upload_paint, looped.map(Vec::as_slice), proof, &rt.instances);
        upload_paint
    };
    let encoder = renderer.core.track_command_encoder(create_frame_encoder(gpu));
    // Check retained pose arming BEFORE damage planning so an arming frame neither wastes
    // partial-damage work nor leaves stale armed damage rects behind on the renderer.
    // Re-check post-upload image state so freshly uploaded or disjoint offscreen shelf tiles do
    // not block arming while bound-page or visible-slot retries still fail closed.
    let blocking_dirty_images = !host.app.rt().dirty_images_safe_for_pose_only();
    let pose_arming = host.app.rt().spatial_nodes().is_empty()
        && host.maybe_stage_arm_retained_pose(
        size,
        has_alpha,
        blocking_dirty_images,
        looped.is_some(),
    );
    let compositor_active = is_compositor_active(host.app.as_ref());
    #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
    let mut pending_spatial_arm: Option<PendingSpatialArm> = None;
    #[cfg_attr(not(any(feature = "partial-damage", test, feature = "test-hooks")), allow(unused_mut))]
    let (mut part, mut whole_why) = {
        let _damage = StageGuard::enter(FrameStage::Damage);
        let damage_disabled = host
            .gpu
            .as_ref()
            .is_some_and(|(_, r)| r.core.retained_damage_policy().is_disabled());
        if pose_arming {
            if let Some(l) = host.win.as_mut() {
                if damage_disabled {
                    l.damage.reset();
                    l.damage.seen = None;
                } else {
                    let rt = host.app.rt();
                    let (clear, atlas, swap) = (
                        rt.clear_color_for([size.0 as f32, size.1 as f32]),
                        damage::GlyphAtlas::of(&rt.text.atlas),
                        l.swap_generation(),
                    );
                    let _ = l.damage.plan(
                        None,
                        &rt.instances,
                        size,
                        clear,
                        swap,
                        atlas,
                        rt.fade_stops(),
                        false,
                    );
                }
            }
            profile.set_whole_why("retained pose arm");
            (None, Some("retained pose arm"))
        } else if damage_disabled {
            let (Some(l), Some((_, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
                unreachable!("window and gpu live across frame");
            };
            // Keep native-surface enclosing-scope tracking and layer invalidation up to date when
            // surfaces exist; returns immediately when no native surfaces are active.
            let _ = renderer
                .core
                .plan_surface_damage(&host.app.rt().instances, size);
            renderer.arm_for_compositor(false);
            renderer.set_damage_copy_target(crate::render::CopyRingTarget::NonPreserving);
            l.damage.reset();
            l.damage.seen = None;
            let why = rune_render_core::damaged::RetainedDamagePolicy::Disabled.reject_reason(true);
            profile.set_whole_why(why);
            (None, Some(why))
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
            let spatial_active = !rt.spatial_nodes().is_empty();
            let cur_non_identity_spatial = rt.has_non_identity_spatial_nodes();
            let spatial_hints = rt.damage_hints();
            #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
            let spatial_loop_ok = looped
                .is_none_or(|_| rt.paint.spatial.is_chunks_valid_for(rt.instances_digest_key()));
            #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
            let spatial_hints_usable = had_spatial_nodes
                && spatial_active
                && renderer.has_active_spatial_nodes()
                && spatial_loop_ok
                && !compositor_active
                && rt.surfaces.is_empty()
                && dirty_images.is_none()
                && surface_rects.is_empty()
                && spatial_hints.is_some_and(|h| h.size == size && h.full_reason.is_none());
            #[cfg(not(any(feature = "partial-damage", test, feature = "test-hooks")))]
            let spatial_hints_usable = false;
            let whole = if l.alpha.is_some() {
                Some("alpha")
            } else if l.has_offscreen_pass() {
                Some("hdr10")
            } else if spatial_forces_whole_frame(
                had_non_identity_spatial,
                cur_non_identity_spatial,
                renderer.has_non_identity_spatial_nodes(),
                spatial_hints_usable,
            ) {
                Some("spatial")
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
            #[cfg(not(target_arch = "wasm32"))]
            let allow_unfocused_partial = {
                #[cfg(target_os = "macos")]
                let natively_occluded = l.natively_occluded();
                #[cfg(not(target_os = "macos"))]
                let natively_occluded = false;
                UnfocusedPartialCadenceProbe {
                    whole_none: whole.is_none(),
                    compositor_active,
                    visible: host.life.shown()
                        && host.life.uncovered()
                        && !l.minimized()
                        && !natively_occluded,
                    not_rested: host.rest != crate::window::Rest::Rested,
                }
                .eligible()
            };
            #[cfg(target_arch = "wasm32")]
            let allow_unfocused_partial = false;
            let allow_unfocused_scroll =
                whole.is_none() && allow_scroll && looped.is_none() && scrolling;
            if suppressed_unfocused
                && !allow_unfocused_scroll
                && !allow_unfocused_quiet_blit
                && !allow_unfocused_partial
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
                let copy_eligible = whole.is_none() && corners == 0.0 && !compositor_active;
                #[cfg(target_os = "windows")]
                let copy_target = damage::copy_ring_target_with_pacing(
                    l.surface.as_ref(),
                    swap,
                    l.config.present_mode,
                    copy_eligible,
                    l.compositor_paced_mailbox_preserving(),
                );
                #[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
                let copy_target = damage::copy_ring_target_with_image(
                    drawable.swapchain_image_info(),
                    swap,
                    l.config.present_mode,
                    copy_eligible,
                    host.wayland,
                    host.wayland
                        && copy_eligible
                        && l.surface.as_ref().is_some_and(damage::vulkan_present::presents_rects),
                );
                #[cfg(not(any(
                    target_os = "windows",
                    all(target_os = "linux", not(feature = "test-gpu-noop")),
                )))]
                let copy_target = damage::copy_ring_target_with_pacing(
                    l.surface.as_ref(),
                    swap,
                    l.config.present_mode,
                    copy_eligible,
                    false,
                );
                renderer.set_damage_copy_target(copy_target);
                let loop_ok = !suppressed_unfocused
                    && !spatial_hints_usable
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
                    let most_pct = l.damage.most_pct_for_gpu(gpu);
                    #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
                    let planned = {
                        let clean_spans = if spatial_hints_usable {
                            crate::render::upload::prefix::UploadCleanSpans::EMPTY
                        } else {
                            renderer.damage_skip_ranges(
                                rt.upload_prefix_proof(looped.is_some()),
                                &rt.instances,
                            )
                        };
                        l.damage.plan_with_images_surfaces_scroll_hint_most_spans_and_hints_inline(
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
                            clean_spans,
                            allow_scroll,
                            scrolling,
                            most_pct,
                            spatial_hints.filter(|_| spatial_active && spatial_loop_ok && !compositor_active),
                        )
                    };
                    #[cfg(not(any(feature = "partial-damage", test, feature = "test-hooks")))]
                    let planned = {
                        let _ = (spatial_active, spatial_hints);
                        l.damage.plan_with_images_surfaces_scroll_hint_and_most_inline(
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
                        0,
                        allow_scroll,
                        scrolling,
                        most_pct,
                    )
                    };
                    match planned.plan {
                        damage::InlinePlan::All(why) => {
                            let r = whole.unwrap_or(why);
                            profile.set_whole_why(r);
                            (None, Some(r))
                        }
                        damage::InlinePlan::Part { .. }
                            if suppressed_unfocused
                                && !(allow_unfocused_quiet_blit && l.damage.synthetic_present)
                                && !(allow_unfocused_partial && !l.damage.synthetic_present) =>
                        {
                            profile.set_whole_why("unfocused");
                            (None, Some("unfocused"))
                        }
                        #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
                        plan @ (damage::InlinePlan::Part { .. } | damage::InlinePlan::ScrollBlit { .. })
                            if spatial_hints_usable =>
                        {
                            // Defer arming until after `prepare_chunks` / `set_spatial_nodes` finish.
                            pending_spatial_arm = Some(PendingSpatialArm {
                                plan, copy_target, clear, copy_dst, suppressed_unfocused,
                                allow_unfocused_quiet_blit, allow_unfocused_partial,
                            });
                            (None, None)
                        }
                        damage::InlinePlan::Part { draw, present } => {
                            let (p, w) = arm_window_part_damage(
                                l, gpu, renderer, &rt.instances, &draw, present,
                                planned.first_dirty_image, clear, size, copy_dst,
                                suppressed_unfocused, allow_unfocused_quiet_blit, allow_unfocused_partial,
                            );
                            if let Some(why) = w { profile.set_whole_why(why); }
                            (p, w)
                        }
                        damage::InlinePlan::ScrollBlit { blit, draw, present } => {
                            if !compositor_active && renderer.arm_damage_scroll_culled(
                                &gpu.device, &gpu.queue, &rt.instances, blit, &draw,
                                clear, size, l.config.format, copy_dst,
                            ) {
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
        // `prepare_gpu_resources_with` already ran `sync_effect_slices` on this frame.
        let invalidated = prepare_default_ui_for_upload_inner(
            gpu,
            renderer,
            host.app.rt_mut(),
            size,
            upload_paint,
            false,
        );
        (true, invalidated)
    } else {
        (false, false)
    };
    #[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
    if let Some(arm) = pending_spatial_arm {
        let (Some(l), Some((gpu, renderer))) = (host.win.as_mut(), host.gpu.as_mut()) else {
            unreachable!("window and gpu live across frame");
        };
        let rt = host.app.rt();
        if !ui_prepared || need_recovery_redraw || !renderer.has_active_spatial_nodes() {
            if need_recovery_redraw { l.damage.reset(); }
            let r = if need_recovery_redraw { "glyph atlas" } else { "spatial" };
            profile.set_whole_why(r);
            (part, whole_why) = (None, Some(r));
        } else {
            renderer.set_damage_copy_target(arm.copy_target);
            let (p, w) = match arm.plan {
                damage::InlinePlan::Part { draw, present } => arm_window_part_damage(
                    l, gpu, renderer, &rt.instances, &draw, present, None, arm.clear, size,
                    arm.copy_dst, arm.suppressed_unfocused, arm.allow_unfocused_quiet_blit,
                    arm.allow_unfocused_partial,
                ),
                damage::InlinePlan::ScrollBlit { blit, draw, present } => {
                    if renderer.arm_damage_scroll_culled(
                        &gpu.device, &gpu.queue, &rt.instances, blit, &draw,
                        arm.clear, size, l.config.format, arm.copy_dst,
                    ) {
                        (Some(present), None)
                    } else {
                        (None, Some("scroll"))
                    }
                }
                damage::InlinePlan::All(why) => (None, Some(why)),
            };
            if let Some(why) = w { profile.set_whole_why(why); }
            (part, whole_why) = (p, w);
        }
    }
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
    prepare_default_ui_for_upload_inner(gpu, renderer, rt, size, upload_paint, true)
}

/// Prepares default UI uploads through persistent GPU chunk slices when `rt` produced an eligible
/// spatial chunk stream (no layers, effects, backdrop blurs, native surfaces, or unstamped
/// post-build in-place patches), falling back to flat `prepare_ui` otherwise.
#[inline]
fn prepare_ui_or_chunks(
    renderer: &mut crate::render::Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    rt: &mut crate::runtime::RuntimeCore,
    size: (u32, u32),
) {
    let stamp = rt.instances_digest_key();
    let use_chunks = rt.surfaces.is_empty()
        && !rt.has_layer_effects_in_chunks()
        && rt.paint.spatial.is_chunks_valid_for(stamp)
        && !rt.paint.spatial.nodes().is_empty();
    if use_chunks {
        let instances = &rt.instances;
        let spatial_nodes = rt.paint.spatial.nodes();
        let chunks = rt.paint.spatial.draw_chunks();
        let refs: rune_core::SmallVec<crate::render::DrawChunkRef<'_>, 16> = chunks
            .iter()
            .map(|c| crate::render::DrawChunkRef {
                chunk_id: c.chunk_id,
                revision: c.revision,
                spatial_id: c.spatial_id,
                instances: &instances[c.range.clone()],
            })
            .collect();
        renderer.prepare_chunks(device, queue, &mut rt.text.atlas, spatial_nodes, &refs, size);
    } else {
        renderer.set_spatial_nodes(flat_fallback_spatial_nodes(rt));
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(device, queue, paint.atlas, paint.instances, size);
    }
}
fn prepare_default_ui_for_upload_inner(
    gpu: &crate::render::Gpu,
    renderer: &mut crate::render::Renderer,
    rt: &mut crate::runtime::RuntimeCore,
    size: (u32, u32),
    upload_paint: u64,
    sync_effects: bool,
) -> bool {
    renderer.set_fade_stops(rt.fade_stops());
    if sync_effects {
        crate::frame::host_step::sync_effect_slices(renderer, rt);
    }
    let before = (
        rt.text.atlas.clock(),
        rt.text.atlas.outlines.generation(),
        rt.text.atlas.resets(),
        rt.text.atlas.resident_caches.len(),
    );
    prepare_ui_or_chunks(renderer, &gpu.device, &gpu.queue, rt, size);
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
