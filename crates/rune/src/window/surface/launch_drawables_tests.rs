use super::{DrawableCountEffect, DrawableCountEvent, DrawableCountPolicy};

fn step(
    policy: &mut DrawableCountPolicy,
    event: DrawableCountEvent,
) -> Vec<DrawableCountEffect> {
    policy.step(event).into_iter().collect()
}

fn sample_config(latency: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 1960,
        height: 1520,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: latency,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

#[test]
fn launch_stays_at_two_through_frame_one_and_isolated_wakes() {
    assert_eq!(std::mem::size_of::<DrawableCountPolicy>(), 1);

    let mut config = sample_config(2);
    let mut policy = DrawableCountPolicy::cap(&mut config);
    assert_eq!(policy, DrawableCountPolicy::Two);
    assert_eq!(policy.desired_latency(), 1);
    assert!(!policy.wants_idle_demote());
    assert_eq!(
        config.desired_maximum_frame_latency, 1,
        "new macOS window starts at 2 drawables (latency 1)",
    );

    // Frame 1 settling idle must NOT uncap to 3 drawables.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::Two);

    // Isolated 1-frame wakes (caret blink, single hover, single keystroke) stay at Two.
    for _ in 0..10 {
        assert!(
            step(
                &mut policy,
                DrawableCountEvent::FrameSettled {
                    active: false,
                    gesture_active: false,
                },
            )
            .is_empty()
        );
        assert_eq!(policy, DrawableCountPolicy::Two);
    }

    // A 1-active-frame burst that settles on the next frame warms then returns to Two without
    // allocating a 3rd drawable.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::TwoWarm);
    assert_eq!(policy.desired_latency(), 1);
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::Two);

    // An unchanged quiet frame settling to idle also cools TwoWarm back to Two.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::TwoWarm);
    assert!(step(&mut policy, DrawableCountEvent::SettledIdle).is_empty());
    assert_eq!(policy, DrawableCountPolicy::Two);
    assert!(step(&mut policy, DrawableCountEvent::SettledIdle).is_empty());
    assert_eq!(policy, DrawableCountPolicy::Two);
}

#[test]
fn consecutive_active_frames_and_gestures_promote_two_to_three() {
    let mut config = sample_config(2);
    let mut policy = DrawableCountPolicy::cap(&mut config);

    // Two consecutive active motion frames promote Two -> TwoWarm -> Three.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::TwoWarm);
    assert_eq!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: false,
            },
        ),
        vec![DrawableCountEffect::SetLatency(2)],
    );
    assert_eq!(policy, DrawableCountPolicy::Three);
    assert_eq!(policy.desired_latency(), 2);
    assert!(policy.wants_idle_demote());

    // Subsequent active or idle frames stay Three (idempotent) until IdleRest fires.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: true,
            },
        )
        .is_empty()
    );
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert!(step(&mut policy, DrawableCountEvent::SettledIdle).is_empty());
    assert_eq!(policy, DrawableCountPolicy::Three);

    // Active trackpad/wheel gesture promotes immediately from Two on the first gesture frame.
    let mut gesture_policy = DrawableCountPolicy::Two;
    assert_eq!(
        step(
            &mut gesture_policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: true,
            },
        ),
        vec![DrawableCountEffect::SetLatency(2)],
    );
    assert_eq!(gesture_policy, DrawableCountPolicy::Three);

    // Gesture arriving while TwoWarm also promotes immediately to Three.
    let mut warm_policy = DrawableCountPolicy::TwoWarm;
    assert_eq!(
        step(
            &mut warm_policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: true,
            },
        ),
        vec![DrawableCountEffect::SetLatency(2)],
    );
    assert_eq!(warm_policy, DrawableCountPolicy::Three);
}

#[test]
fn idle_rest_demotes_three_to_two_only_after_gpu_drain_and_when_fast_path_supported() {
    // Immediate demotion when GPU is drained and native Metal fast path is available.
    let mut policy = DrawableCountPolicy::Three;
    assert_eq!(
        step(
            &mut policy,
            DrawableCountEvent::IdleRest {
                gpu_drained: true,
                can_demote: true,
            },
        ),
        vec![DrawableCountEffect::SetLatency(1)],
    );
    assert_eq!(policy, DrawableCountPolicy::Two);

    // Repeated IdleRest and GpuDrained at Two are idempotent no-ops.
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::IdleRest {
                gpu_drained: true,
                can_demote: true,
            },
        )
        .is_empty()
    );
    assert!(
        step(
            &mut policy,
            DrawableCountEvent::GpuDrained { can_demote: true },
        )
        .is_empty()
    );
    assert_eq!(policy, DrawableCountPolicy::Two);

    // Deferred demotion when GPU work is still in flight at IdleRest.
    let mut busy = DrawableCountPolicy::Three;
    assert!(
        step(
            &mut busy,
            DrawableCountEvent::IdleRest {
                gpu_drained: false,
                can_demote: true,
            },
        )
        .is_empty()
    );
    assert_eq!(busy, DrawableCountPolicy::Demoting);
    assert_eq!(busy.desired_latency(), 2);
    assert!(busy.wants_idle_demote());

    // Once GPU drains, Demoting transitions to Two and emits SetLatency(1).
    assert_eq!(
        step(&mut busy, DrawableCountEvent::GpuDrained { can_demote: true }),
        vec![DrawableCountEffect::SetLatency(1)],
    );
    assert_eq!(busy, DrawableCountPolicy::Two);
    assert!(
        step(&mut busy, DrawableCountEvent::GpuDrained { can_demote: true }).is_empty(),
        "repeated GpuDrained is idempotent",
    );

    // If fast-path demote was refused because a surface frame was still in flight, DemoteDeferred
    // moves Two -> Demoting so the subsequent GpuDrained retries cleanly.
    assert!(step(&mut busy, DrawableCountEvent::DemoteDeferred).is_empty());
    assert_eq!(busy, DrawableCountPolicy::Demoting);
    assert_eq!(
        step(&mut busy, DrawableCountEvent::GpuDrained { can_demote: true }),
        vec![DrawableCountEffect::SetLatency(1)],
    );
    assert_eq!(busy, DrawableCountPolicy::Two);

    // If a new frame draws while Demoting, cancel the pending demotion back to Three.
    let mut resumed = DrawableCountPolicy::Demoting;
    assert!(
        step(
            &mut resumed,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: false,
            },
        )
        .is_empty()
    );
    assert_eq!(resumed, DrawableCountPolicy::Three);

    // Non-native Metal (wgpu, can_demote == false) stays at Three across IdleRest / GpuDrained.
    let mut wgpu_policy = DrawableCountPolicy::Three;
    assert!(
        step(
            &mut wgpu_policy,
            DrawableCountEvent::IdleRest {
                gpu_drained: true,
                can_demote: false,
            },
        )
        .is_empty()
    );
    assert_eq!(wgpu_policy, DrawableCountPolicy::Three);
    let mut wgpu_demoting = DrawableCountPolicy::Demoting;
    assert!(
        step(
            &mut wgpu_demoting,
            DrawableCountEvent::GpuDrained { can_demote: false },
        )
        .is_empty()
    );
    assert_eq!(wgpu_demoting, DrawableCountPolicy::Three);

    // IdleRest from TwoWarm cools cleanly to Two with no effect.
    let mut warm = DrawableCountPolicy::TwoWarm;
    assert!(
        step(
            &mut warm,
            DrawableCountEvent::IdleRest {
                gpu_drained: true,
                can_demote: true,
            },
        )
        .is_empty()
    );
    assert_eq!(warm, DrawableCountPolicy::Two);
}

#[test]
fn explicit_frame_latency_one_and_display_targets_behave_consistently() {
    // Explicit `.frame_latency(1)` starts in FixedTwo and never promotes.
    let mut config = sample_config(1);
    let mut fixed = DrawableCountPolicy::cap(&mut config);
    assert_eq!(fixed, DrawableCountPolicy::FixedTwo);
    assert_eq!(fixed.desired_latency(), 1);
    assert!(!fixed.wants_idle_demote());
    assert_eq!(config.desired_maximum_frame_latency, 1);
    assert!(
        step(
            &mut fixed,
            DrawableCountEvent::FrameSettled {
                active: true,
                gesture_active: true,
            },
        )
        .is_empty()
    );
    assert!(
        step(
            &mut fixed,
            DrawableCountEvent::IdleRest {
                gpu_drained: true,
                can_demote: true,
            },
        )
        .is_empty()
    );
    assert_eq!(fixed, DrawableCountPolicy::FixedTwo);

    // Display target 2 while at Two must NOT eagerly bump an idle window to 3 drawables.
    let mut policy = DrawableCountPolicy::Two;
    assert_eq!(policy.sync_target(2, 1), None);
    assert_eq!(policy, DrawableCountPolicy::Two);

    // Lowering display target to 1 clamps to FixedTwo, emitting SetLatency(1) only if current != 1.
    assert_eq!(policy.sync_target(1, 1), None);
    assert_eq!(policy, DrawableCountPolicy::FixedTwo);

    // Raising display target back to 2 unlocks dynamic promotion without an immediate bump.
    assert_eq!(policy.sync_target(2, 1), None);
    assert_eq!(policy, DrawableCountPolicy::Two);
    assert_eq!(
        step(
            &mut policy,
            DrawableCountEvent::FrameSettled {
                active: false,
                gesture_active: true,
            },
        ),
        vec![DrawableCountEffect::SetLatency(2)],
    );
    assert_eq!(policy, DrawableCountPolicy::Three);

    // Lowering display target to 1 while at Three demotes immediately to FixedTwo.
    assert_eq!(policy.sync_target(1, 2), Some(1));
    assert_eq!(policy, DrawableCountPolicy::FixedTwo);

    // Clamping: 0 clamps to 1, 9 clamps to 2.
    let mut steady = DrawableCountPolicy::Steady;
    assert_eq!(steady, DrawableCountPolicy::Three);
    assert_eq!(steady.sync_target(0, 2), Some(1));
    assert_eq!(steady, DrawableCountPolicy::FixedTwo);
    assert_eq!(steady.sync_target(9, 1), None);
    assert_eq!(steady, DrawableCountPolicy::Two);
}

#[test]
fn demote_expose_consumes_once_within_window_expires_and_clears_on_events() {
    use std::time::Duration;
    use super::{DEMOTE_EXPOSE_WINDOW, DemoteExpose};

    let t0 = crate::time::now();
    let mut state = DemoteExpose::default();
    assert!(!state.consume_if_within(t0));

    // Armed at t0: consumes once within DEMOTE_EXPOSE_WINDOW, then returns false on repeat.
    state.arm(t0);
    assert!(state.consume_if_within(t0 + Duration::from_millis(16)));
    assert_eq!(state, DemoteExpose::Idle);
    assert!(!state.consume_if_within(t0 + Duration::from_millis(20)));

    // Expired after DEMOTE_EXPOSE_WINDOW: genuine later OS expose is preserved.
    state.arm(t0);
    assert!(!state.consume_if_within(t0 + DEMOTE_EXPOSE_WINDOW + Duration::from_millis(1)));
    assert_eq!(state, DemoteExpose::Idle);

    // Cleared on any window/input event so subsequent OS exposes are never swallowed.
    state.arm(t0);
    state.clear();
    assert!(!state.consume_if_within(t0 + Duration::from_millis(5)));
}

#[test]
fn metal_visible_latency_demotion_never_cycles_drawable_size_or_acquires() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let surface_src = std::fs::read_to_string(manifest.join("../rune-gpu/src/metal/surface.rs"))
        .expect("read metal/surface.rs");
    let start = surface_src
        .find("pub(super) fn set_frame_latency(")
        .expect("MetalSurface::set_frame_latency must exist");
    let rest = &surface_src[start..];
    let end = rest[1..]
        .find("\n    pub(super) fn ")
        .map(|i| i + 1)
        .expect("end of MetalSurface::set_frame_latency");
    let body = &rest[..end];
    assert!(
        body.contains("set_maximum_drawable_count("),
        "set_frame_latency must still update CAMetalLayer.maximumDrawableCount",
    );
    assert!(
        !body.contains("set_drawable_size(")
            && !body.contains("next_drawable(")
            && !body.contains("demote_layer_drawables("),
        "visible set_frame_latency demotion must not cycle drawableSize or acquire/drop a drawable",
    );

    let hosting_src =
        std::fs::read_to_string(manifest.join("../rune-gpu/src/metal/surface/hosting.rs"))
            .expect("read metal/surface/hosting.rs");
    assert!(
        !hosting_src.contains("demote_layer_drawables")
            && !hosting_src.contains("set_drawable_size(")
            && !hosting_src.contains("next_drawable("),
        "metal/surface/hosting.rs must not cycle drawableSize or acquire/drop drawables on demotion",
    );
}