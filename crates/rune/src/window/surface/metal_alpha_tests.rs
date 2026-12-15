use super::*;
use crate::{NativeView, NativeViewDraw, NativeViewPlacement};

fn test_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 800,
        height: 600,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: rune_gpu::SurfaceColorSpace::Auto,
    }
}

fn draw_with(placement: NativeViewPlacement) -> NativeViewDraw {
    let nv = NativeView::new();
    NativeViewDraw {
        id: rune_motion::NodeId(1),
        view_id: nv.id(),
        rect: [0.0, 0.0, 100.0, 80.0],
        clip: None,
        radius: 0.0,
        continuous: false,
        opacity: 1.0,
        placement,
        inert: false,
        ignores_invert_colors: true,
        occluders: Vec::new(),
        weak: nv.downgrade(),
        punch_at: None,
    }
}

#[test]
fn frame_needs_under_alpha_respects_window_transparency_and_placement() {
    let above = [draw_with(NativeViewPlacement::Above)];
    let under = [draw_with(NativeViewPlacement::Under)];
    assert!(!frame_needs_under_alpha(false, &[]));
    assert!(!frame_needs_under_alpha(false, &above));
    assert!(frame_needs_under_alpha(false, &under));
    assert!(!frame_needs_under_alpha(true, &under));
}

#[test]
fn upgrades_on_post_step_and_restores_opaque_after_cooldown() {
    let mut state = MetalAlpha::default();
    assert_eq!(state, MetalAlpha::Opaque);
    assert!(state.needs_post_step_check());

    assert_eq!(
        state.step(MetalAlphaEvent::PostStep { needed: true }),
        Effects::one(MetalAlphaEffect::EnablePostMultiplied)
    );
    assert_eq!(state, MetalAlpha::Active);
    assert!(!state.needs_post_step_check());
    assert!(state.tracks_presented());

    state.note_presented(true);
    assert_eq!(state, MetalAlpha::Active);

    for frame in 1..ALPHA_IDLE_FRAMES {
        state.note_presented(false);
        assert_eq!(state, MetalAlpha::Cooldown { idle_frames: frame });
        assert!(!state.needs_pre_acquire_check());
    }
    state.note_presented(false);
    assert_eq!(state, MetalAlpha::PendingOpaque);
    assert!(state.needs_pre_acquire_check());

    assert_eq!(
        state.step(MetalAlphaEvent::PreAcquire { needed: false }),
        Effects::one(MetalAlphaEffect::RestoreOpaque)
    );
    assert_eq!(state, MetalAlpha::Opaque);
}

#[test]
fn re_demand_during_cooldown_or_pending_cancels_restore() {
    let mut state = MetalAlpha::Active;
    for _ in 1..ALPHA_IDLE_FRAMES {
        state.note_presented(false);
    }
    assert_eq!(state, MetalAlpha::Cooldown { idle_frames: ALPHA_IDLE_FRAMES - 1 });
    state.note_presented(true);
    assert_eq!(state, MetalAlpha::Active);

    for _ in 0..ALPHA_IDLE_FRAMES {
        state.note_presented(false);
    }
    assert_eq!(state, MetalAlpha::PendingOpaque);
    assert_eq!(state.step(MetalAlphaEvent::PreAcquire { needed: true }), Effects::none());
    assert_eq!(state, MetalAlpha::Active);
}

#[test]
fn apply_handles_unsupported_and_configure_rollback() {
    let mut cfg = test_config();
    let mut state = MetalAlpha::Opaque;
    let Effects::One(up) = state.step(MetalAlphaEvent::PostStep { needed: true }) else {
        panic!("expected EnablePostMultiplied");
    };
    let res = apply_metal_alpha_with(
        &mut cfg,
        &mut state,
        up,
        || vec![rune_gpu::CompositeAlphaMode::Opaque],
        |_| Ok(()),
    );
    assert_eq!(res, Ok(false));
    assert_eq!(state, MetalAlpha::Unsupported);
    assert_eq!(cfg.alpha_mode, rune_gpu::CompositeAlphaMode::Opaque);

    state.reset();
    assert_eq!(state, MetalAlpha::Opaque);
    let Effects::One(up) = state.step(MetalAlphaEvent::PreAcquire { needed: true }) else {
        panic!("expected EnablePostMultiplied");
    };
    let err = apply_metal_alpha_with(
        &mut cfg,
        &mut state,
        up,
        || {
            vec![
                rune_gpu::CompositeAlphaMode::Opaque,
                rune_gpu::CompositeAlphaMode::PostMultiplied,
            ]
        },
        |next| {
            assert_eq!(next.alpha_mode, rune_gpu::CompositeAlphaMode::PostMultiplied);
            Err("refused".to_owned())
        },
    );
    assert_eq!(err, Err("refused".to_owned()));
    assert_eq!(cfg.alpha_mode, rune_gpu::CompositeAlphaMode::Opaque);
    assert_eq!(state, MetalAlpha::Opaque);

    let Effects::One(up) = state.step(MetalAlphaEvent::PreAcquire { needed: true }) else {
        panic!("expected EnablePostMultiplied");
    };
    assert_eq!(
        apply_metal_alpha_with(
            &mut cfg,
            &mut state,
            up,
            || {
                vec![
                    rune_gpu::CompositeAlphaMode::Opaque,
                    rune_gpu::CompositeAlphaMode::PostMultiplied,
                ]
            },
            |_| Ok(()),
        ),
        Ok(true)
    );
    assert_eq!(cfg.alpha_mode, rune_gpu::CompositeAlphaMode::PostMultiplied);
    assert_eq!(state, MetalAlpha::Active);
}
