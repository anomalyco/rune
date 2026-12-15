use super::{
    COPY_SRC_IDLE_FRAMES, MetalCopySrc, MetalCopySrcEffect, MetalCopySrcEvent,
    apply_metal_copy_src_with, frame_needs_drawable_copy_src, initial_surface_usage,
    instances_need_backdrop_copy,
};
use crate::machine::Effects;
use crate::render::{Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, NO_CLIP};

fn rect_instance() -> Instance {
    Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0; 4],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn backdrop_blur_instance(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..rect_instance()
    }
}

fn effect_instance(reads_backdrop: bool) -> Instance {
    Instance {
        rect: [10.0, 10.0, 80.0, 40.0],
        params: [if reads_backdrop { 1.0 } else { 0.0 }, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..rect_instance()
    }
}

fn metal_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: 128,
        height: 64,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: rune_gpu::SurfaceColorSpace::Auto,
    }
}

#[test]
fn metal_initial_usage_omits_copy_dst_and_copy_src() {
    let all = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::TEXTURE_BINDING;
    let usage = initial_surface_usage(all, rune_gpu::Backend::Metal);
    assert_eq!(usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    assert!(!usage.contains(rune_gpu::TextureUsages::COPY_DST));
    assert!(!usage.contains(rune_gpu::TextureUsages::COPY_SRC));

    assert_eq!(
        initial_surface_usage(rune_gpu::TextureUsages::RENDER_ATTACHMENT, rune_gpu::Backend::Metal),
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
}

#[test]
fn non_metal_initial_usage_preserves_advertised_copy_bits() {
    let all = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::TEXTURE_BINDING;
    for backend in [
        rune_gpu::Backend::Dx12,
        rune_gpu::Backend::Vulkan,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::BrowserWebGpu,
        rune_gpu::Backend::Noop,
    ] {
        assert_eq!(
            initial_surface_usage(all, backend),
            rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            "{backend:?} retains advertised COPY_SRC | COPY_DST",
        );
        assert_eq!(
            initial_surface_usage(rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC, backend),
            rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            "{backend:?} does not synthesize unadvertised COPY_DST",
        );
        assert_eq!(
            initial_surface_usage(rune_gpu::TextureUsages::RENDER_ATTACHMENT, backend),
            rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            "{backend:?} stays RENDER_ATTACHMENT when caps advertise neither copy bit",
        );
    }
}

#[test]
fn backdrop_copy_detection_distinguishes_visible_blurs_and_compositor_effects() {
    let vp = (200, 120);
    assert!(!instances_need_backdrop_copy(&[], vp, false));
    assert!(!instances_need_backdrop_copy(&[rect_instance()], vp, true));

    // Visible backdrop blur always needs COPY_SRC (even without a custom compositor).
    let visible_blur = backdrop_blur_instance([20.0, 20.0, 60.0, 40.0], 8.0);
    assert!(instances_need_backdrop_copy(&[rect_instance(), visible_blur], vp, false));

    // Off-viewport backdrop blur (far beyond blur reach) and zero viewports do not copy.
    let offscreen_blur = backdrop_blur_instance([500.0, 500.0, 60.0, 40.0], 4.0);
    assert!(!instances_need_backdrop_copy(&[offscreen_blur], vp, true));
    assert!(!instances_need_backdrop_copy(&[visible_blur], (0, 0), true));

    // Effect slot without `effect_backdrop(true)` never needs COPY_SRC.
    assert!(!instances_need_backdrop_copy(&[effect_instance(false)], vp, true));
    // Effect slot with `effect_backdrop(true)` only opens a splittable pass with a compositor.
    assert!(!instances_need_backdrop_copy(&[effect_instance(true)], vp, false));
    assert!(instances_need_backdrop_copy(&[effect_instance(true)], vp, true));
}

#[test]
fn frame_needs_copy_src_handles_captures_and_alpha_pass() {
    let vp = (200, 120);
    let blur = backdrop_blur_instance([10.0, 10.0, 40.0, 40.0], 6.0);
    assert!(!frame_needs_drawable_copy_src(&[rect_instance()], vp, false, false, false));
    assert!(frame_needs_drawable_copy_src(&[rect_instance()], vp, false, true, false));
    assert!(frame_needs_drawable_copy_src(&[blur], vp, false, false, false));
    // Active AlphaSurface renders and captures from its own offscreen COPY_SRC texture.
    assert!(!frame_needs_drawable_copy_src(&[blur], vp, true, true, true));
}

#[test]
fn steady_state_remains_framebuffer_only_with_zero_reconfigures() {
    let mut state = MetalCopySrc::default();
    assert_eq!(state, MetalCopySrc::FramebufferOnly);
    assert_eq!(state.usage(), rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    assert!(!state.has_copy_src());
    assert!(!state.tracks_presented());
    assert!(state.needs_pre_acquire_check());
    assert!(state.needs_post_step_check());

    for _ in 0..120 {
        assert_eq!(state.step(MetalCopySrcEvent::PreAcquire { needed: false }), Effects::none());
        assert_eq!(state.step(MetalCopySrcEvent::PostStep { needed: false }), Effects::none());
        state.note_presented(false);
        assert_eq!(state, MetalCopySrc::FramebufferOnly);
    }
}

#[test]
fn pre_acquire_capture_upgrades_and_reverts_after_cooldown() {
    let mut state = MetalCopySrc::default();

    // Queued frame capture (e.g. inspector snap or quiet timer) upgrades before acquire.
    assert_eq!(
        state.step(MetalCopySrcEvent::PreAcquire { needed: true }),
        Effects::one(MetalCopySrcEffect::EnableCopySrc),
    );
    assert_eq!(state, MetalCopySrc::Active);
    assert!(state.has_copy_src());
    assert_eq!(
        state.usage(),
        rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
    );
    assert!(!state.usage().contains(rune_gpu::TextureUsages::COPY_DST));
    assert!(!state.needs_pre_acquire_check());
    assert!(!state.needs_post_step_check());
    assert!(state.tracks_presented());

    // Capture frame presents as used -> stays Active.
    state.note_presented(true);
    assert_eq!(state, MetalCopySrc::Active);

    // Unused frames count down through cooldown without mid-frame or premature downgrade.
    for frame in 1..COPY_SRC_IDLE_FRAMES {
        assert_eq!(state.step(MetalCopySrcEvent::PreAcquire { needed: false }), Effects::none());
        assert_eq!(state.step(MetalCopySrcEvent::PostStep { needed: false }), Effects::none());
        state.note_presented(false);
        assert_eq!(state, MetalCopySrc::Cooldown { idle_frames: frame });
        assert!(state.has_copy_src());
    }

    // Final cooldown frame arms PendingDowngrade (still no mid-frame reconfigure).
    state.note_presented(false);
    assert_eq!(state, MetalCopySrc::PendingDowngrade);
    assert!(state.has_copy_src());
    assert!(state.needs_pre_acquire_check());

    // Next pre-acquire without demand downgrades cleanly back to FramebufferOnly.
    assert_eq!(
        state.step(MetalCopySrcEvent::PreAcquire { needed: false }),
        Effects::one(MetalCopySrcEffect::DisableCopySrc),
    );
    assert_eq!(state, MetalCopySrc::FramebufferOnly);
    assert_eq!(state.usage(), rune_gpu::TextureUsages::RENDER_ATTACHMENT);

    // Later capture/blur upgrades again cleanly.
    assert_eq!(
        state.step(MetalCopySrcEvent::PostStep { needed: true }),
        Effects::one(MetalCopySrcEffect::EnableCopySrc),
    );
    assert_eq!(state, MetalCopySrc::Active);
}

#[test]
fn cooldown_reset_and_pending_downgrade_cancel_avoid_thrashing() {
    let mut state = MetalCopySrc::default();
    assert_eq!(
        state.step(MetalCopySrcEvent::PostStep { needed: true }),
        Effects::one(MetalCopySrcEffect::EnableCopySrc),
    );
    state.note_presented(true);

    // Advance to the last frame before PendingDowngrade, then receive a capture.
    for _ in 1..COPY_SRC_IDLE_FRAMES {
        state.note_presented(false);
    }
    assert_eq!(state, MetalCopySrc::Cooldown { idle_frames: COPY_SRC_IDLE_FRAMES - 1 });
    state.note_presented(true);
    assert_eq!(state, MetalCopySrc::Active);

    // Exhaust full cooldown into PendingDowngrade, then cancel before acquire with zero effects.
    for _ in 0..COPY_SRC_IDLE_FRAMES {
        state.note_presented(false);
    }
    assert_eq!(state, MetalCopySrc::PendingDowngrade);
    assert_eq!(state.step(MetalCopySrcEvent::PreAcquire { needed: true }), Effects::none());
    assert_eq!(state, MetalCopySrc::Active);
}

#[test]
fn apply_rolls_back_on_configure_failure_and_stops_when_unsupported() {
    let copy_src_caps = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    let mut cfg = metal_config();
    let mut state = MetalCopySrc::default();

    // Capability without COPY_SRC transitions to Unsupported and skips configure.
    let eff = state.step(MetalCopySrcEvent::PostStep { needed: true });
    let Effects::One(effect) = eff else { panic!("expected EnableCopySrc") };
    let mut calls = 0usize;
    let res = apply_metal_copy_src_with(
        &mut cfg,
        &mut state,
        effect,
        || rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        |_| {
            calls += 1;
            Ok(())
        },
    );
    assert_eq!(res, Ok(false));
    assert_eq!(calls, 0);
    assert_eq!(state, MetalCopySrc::Unsupported);
    assert_eq!(cfg.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    // Subsequent demand does not loop or emit effects.
    assert_eq!(state.step(MetalCopySrcEvent::PreAcquire { needed: true }), Effects::none());
    assert_eq!(state.step(MetalCopySrcEvent::PostStep { needed: true }), Effects::none());

    // Surface replacement resets Unsupported back to FramebufferOnly.
    state.reset();
    assert_eq!(state, MetalCopySrc::FramebufferOnly);

    // Failed upgrade rolls back both config.usage and state to FramebufferOnly.
    let Effects::One(effect) = state.step(MetalCopySrcEvent::PreAcquire { needed: true }) else {
        panic!("expected EnableCopySrc");
    };
    let err = apply_metal_copy_src_with(&mut cfg, &mut state, effect, || copy_src_caps, |next| {
        assert_eq!(next.usage, copy_src_caps);
        Err("refused".into())
    });
    assert!(err.is_err());
    assert_eq!(cfg.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    assert_eq!(state, MetalCopySrc::FramebufferOnly);

    // Successful upgrade followed by failed downgrade keeps COPY_SRC consistent.
    let Effects::One(effect) = state.step(MetalCopySrcEvent::PreAcquire { needed: true }) else {
        panic!("expected EnableCopySrc");
    };
    assert_eq!(
        apply_metal_copy_src_with(&mut cfg, &mut state, effect, || copy_src_caps, |_| Ok(())),
        Ok(true),
    );
    assert_eq!(cfg.usage, copy_src_caps);
    for _ in 0..COPY_SRC_IDLE_FRAMES {
        state.note_presented(false);
    }
    let Effects::One(down) = state.step(MetalCopySrcEvent::PreAcquire { needed: false }) else {
        panic!("expected DisableCopySrc");
    };
    let err = apply_metal_copy_src_with(&mut cfg, &mut state, down, || copy_src_caps, |next| {
        assert_eq!(next.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
        Err("lost".into())
    });
    assert!(err.is_err());
    assert_eq!(cfg.usage, copy_src_caps);
    assert_eq!(state, MetalCopySrc::Active);
}

#[test]
fn apply_includes_texture_binding_only_when_advertised_and_clears_on_disable() {
    let native_metal_caps = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::TEXTURE_BINDING;
    let upgraded_with_binding = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::TEXTURE_BINDING;
    let wgpu_hal_caps = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | rune_gpu::TextureUsages::COPY_DST;
    let upgraded_copy_only = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;

    let mut cfg = metal_config();
    let mut state = MetalCopySrc::default();

    // Native Metal advertises TEXTURE_BINDING: upgrade includes it alongside COPY_SRC (never COPY_DST).
    let Effects::One(up) = state.step(MetalCopySrcEvent::PreAcquire { needed: true }) else {
        panic!("expected EnableCopySrc");
    };
    assert_eq!(
        apply_metal_copy_src_with(&mut cfg, &mut state, up, || native_metal_caps, |_| Ok(())),
        Ok(true),
    );
    assert_eq!(cfg.usage, upgraded_with_binding);
    assert!(!cfg.usage.contains(rune_gpu::TextureUsages::COPY_DST));

    // Failed downgrade preserves both COPY_SRC and TEXTURE_BINDING and keeps state Active.
    for _ in 0..COPY_SRC_IDLE_FRAMES {
        state.note_presented(false);
    }
    let Effects::One(down) = state.step(MetalCopySrcEvent::PreAcquire { needed: false }) else {
        panic!("expected DisableCopySrc");
    };
    let err = apply_metal_copy_src_with(
        &mut cfg,
        &mut state,
        down,
        || panic!("DisableCopySrc must not query capabilities"),
        |next| {
            assert_eq!(next.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
            Err("lost".into())
        },
    );
    assert!(err.is_err());
    assert_eq!(cfg.usage, upgraded_with_binding);
    assert_eq!(state, MetalCopySrc::Active);

    // Successful downgrade clears both COPY_SRC and TEXTURE_BINDING to restore framebufferOnly.
    for _ in 0..COPY_SRC_IDLE_FRAMES {
        state.note_presented(false);
    }
    let Effects::One(down) = state.step(MetalCopySrcEvent::PreAcquire { needed: false }) else {
        panic!("expected DisableCopySrc");
    };
    assert_eq!(
        apply_metal_copy_src_with(
            &mut cfg,
            &mut state,
            down,
            || panic!("DisableCopySrc must not query capabilities"),
            |_| Ok(()),
        ),
        Ok(true),
    );
    assert_eq!(cfg.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    assert_eq!(state, MetalCopySrc::FramebufferOnly);

    // Backends without TEXTURE_BINDING (such as wgpu-hal Metal) keep COPY_SRC only.
    let Effects::One(up) = state.step(MetalCopySrcEvent::PostStep { needed: true }) else {
        panic!("expected EnableCopySrc");
    };
    assert_eq!(
        apply_metal_copy_src_with(&mut cfg, &mut state, up, || wgpu_hal_caps, |_| Ok(())),
        Ok(true),
    );
    assert_eq!(cfg.usage, upgraded_copy_only);

    // TEXTURE_BINDING without COPY_SRC is still treated as unsupported.
    cfg.usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    state.reset();
    let Effects::One(up) = state.step(MetalCopySrcEvent::PreAcquire { needed: true }) else {
        panic!("expected EnableCopySrc");
    };
    let mut called = false;
    assert_eq!(
        apply_metal_copy_src_with(
            &mut cfg,
            &mut state,
            up,
            || rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            |_| {
                called = true;
                Ok(())
            },
        ),
        Ok(false),
    );
    assert!(!called);
    assert_eq!(cfg.usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
    assert_eq!(state, MetalCopySrc::Unsupported);
}
