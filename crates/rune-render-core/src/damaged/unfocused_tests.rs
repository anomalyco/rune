//! Unit tests for unfocused `RetainedEvent::ArmScroll` priming, reuse, and 2 s idle reclamation.

#![forbid(unsafe_code)]

use super::*;

fn make_spec(size: (u32, u32)) -> RetainedSpec {
    RetainedSpec {
        size,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        view_format: rune_gpu::TextureFormat::Rgba8Unorm,
        needs_blit: false,
    }
}

#[test]
fn unfocused_arm_scroll_primes_allocates_and_expires_after_2s_idle() {
    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);
    let s = make_spec((1280, 720));

    let mut st = RetainedState::Cold;
    let (eff, ret) = st.step_with_clock(RetainedEvent::WindowFocus { focused: false }, policy, || at(0));
    assert_eq!(eff, RetainedEffect::None);
    assert!(ret.is_none());
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));

    // Non-scroll `Arm` stays suppressed while unfocused.
    assert_eq!(
        st.step_with_clock(RetainedEvent::Arm { spec: s, armed_pixels: 4096, synthetic_present: false }, policy, || at(3_000)).0,
        RetainedEffect::None
    );
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));

    // First unfocused `ArmScroll` primes directly even > 2 s after losing focus.
    assert_eq!(
        st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(3_000)).0,
        RetainedEffect::PrimeDirect
    );
    assert!(matches!(st, RetainedState::PrimingUnfocused { spec, .. } if spec == s));
    st.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(3_016));
    assert!(matches!(st, RetainedState::PrimedUnfocused { spec, .. } if spec == s));

    // Second unfocused `ArmScroll` requests allocation while preserving unfocused timestamp.
    assert_eq!(
        st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(3_032)).0,
        RetainedEffect::Allocate
    );
    assert!(st.unfocused_since().is_some());

    // Even without `ActiveTrim`, an `ArmScroll` arriving after >= 2 s idle must expire the stale
    // `PrimedUnfocused` state and re-prime (`PrimeDirect`), never immediately `Allocate`.
    let mut stale = RetainedState::Cold;
    stale.step_with_clock(RetainedEvent::WindowFocus { focused: false }, policy, || at(0));
    assert_eq!(
        stale.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(3_000)).0,
        RetainedEffect::PrimeDirect
    );
    stale.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(3_016));
    assert!(matches!(stale, RetainedState::PrimedUnfocused { .. }));
    assert_eq!(
        stale.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(63_000)).0,
        RetainedEffect::PrimeDirect
    );
    assert!(matches!(stale, RetainedState::PrimingUnfocused { .. }));

    // Idle for < 2 s keeps `PrimedUnfocused`; idle >= 2 s reclaims back to `ColdUnfocused`.
    st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(5_031));
    assert!(matches!(st, RetainedState::PrimedUnfocused { .. }));
    st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(5_032));
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));

    // Regaining focus during unfocused priming promotes directly to focused `Priming`.
    assert_eq!(
        st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(6_000)).0,
        RetainedEffect::PrimeDirect
    );
    st.step_with_clock(RetainedEvent::WindowFocus { focused: true }, policy, || at(6_016));
    assert!(matches!(st, RetainedState::Priming(sp) if sp == s));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unfocused_arm_scroll_reuses_allocated_retained_across_sustained_scroll_and_reclaims_idle() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some(device) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default()))
            .ok()
            .map(|(d, _)| d)
    }) else {
        return;
    };

    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);
    let s = make_spec((64, 64));

    let mut st = RetainedState::Cold;
    st.step_with_clock(RetainedEvent::WindowFocus { focused: false }, policy, || at(0));
    assert_eq!(
        st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(3_000)).0,
        RetainedEffect::PrimeDirect
    );
    st.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(3_016));
    assert_eq!(
        st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(3_032)).0,
        RetainedEffect::Allocate
    );

    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("unfocused scroll retained"),
        size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    st.install(Retained {
        texture: texture.into(),
        view,
        view_format: rune_gpu::TextureFormat::Rgba8Unorm,
        blit_bind: None,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    });
    assert!(st.unfocused_since().is_some(), "install must preserve unfocused state");
    st.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(3_032));

    // Continuous unfocused wheel scroll for > 3 s (180 frames) reuses `retained_damage` every frame.
    let mut now_ms = 3_048u64;
    for _ in 0..180 {
        let (eff, retired) = st.step_with_clock(RetainedEvent::ArmScroll { spec: s }, policy, || at(now_ms));
        assert_eq!(eff, RetainedEffect::Reuse);
        assert!(retired.is_none());
        st.step_with_clock(RetainedEvent::BeginDraw, policy, || at(now_ms));
        st.step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || at(now_ms));
        now_ms += 16;
    }
    let last_scroll_ms = now_ms - 16;

    // After scrolling stops, `ActiveTrim` retains for < 2 s and reclaims at >= 2 s of idle unfocus.
    assert!(st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(last_scroll_ms + 1_999)).1.is_none());
    assert!(st.is_allocated());
    assert!(st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(last_scroll_ms + 2_000)).1.is_some());
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));
}

#[test]
fn unfocused_suppression_reports_unfocused_reason_and_skips_surface_forces_whole() {
    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let s = make_spec((1280, 720));

    let mut st = RetainedState::Cold;
    assert!(!st.is_suppressed_unfocused());
    st.step_with_clock(RetainedEvent::WindowFocus { focused: false }, policy, || start);
    assert!(st.is_suppressed_unfocused());
    assert_eq!(policy.reject_reason_for(false, st.is_suppressed_unfocused()), "unfocused");
    assert_eq!(
        RetainedDamagePolicy::AppleTbdr.reject_reason_for(true, true),
        "apple tbdr size",
    );
    assert_eq!(
        st.step_with_clock(RetainedEvent::Arm { spec: s, armed_pixels: 4096, synthetic_present: false }, policy, || start + Duration::from_secs(3)).0,
        RetainedEffect::None,
    );

    // Telemetry classification: "unfocused" increments unfocused_gate, NOT surface_forces_whole or kept_behind_or_init.
    let mut reasons = rune_present::DamageWholeReasons::default();
    reasons.record_reason("unfocused");
    assert_eq!(reasons.unfocused_gate, 1);
    assert_eq!(reasons.kept_behind_or_init, 0);
    assert_eq!(reasons.surface_forces_whole, 0);

    // Regaining focus clears suppression immediately.
    st.step_with_clock(RetainedEvent::WindowFocus { focused: true }, policy, || start + Duration::from_secs(4));
    assert!(!st.is_suppressed_unfocused());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unfocused_renderer_short_circuits_arm_damage_culled_and_arm_loop_with_unfocused_reason() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let size = (128u32, 128u32);
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let clear = [0.1, 0.1, 0.12, 1.0];
    let insts = vec![crate::Instance {
        rect: [0.0, 0.0, 128.0, 128.0],
        fill: clear,
        params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }];
    let mut renderer = crate::Renderer::new(&device, format);
    assert!(!renderer.is_damage_suppressed_unfocused());

    let t0 = rune_core::time::now();
    renderer.set_window_focused_at(false, t0);
    assert!(renderer.is_damage_suppressed_unfocused());

    // Non-scroll `arm_damage_culled` rejects immediately with "unfocused" without building units.
    renderer.arm_damage_culled(&device, &queue, &insts, &[[0, 0, 32, 32]], clear, size, format, true);
    assert_eq!(renderer.damage_drawn(), Err("unfocused"));

    // Loop arming rejects immediately with Err("unfocused").
    let loop_res = renderer.arm_loop_inline_damage(
        &device, &queue, 1, &insts, &[0], clear, size, format, true,
    );
    assert_eq!(loop_res, Err("unfocused"));
    assert_eq!(renderer.damage_drawn(), Err("unfocused"));

    // Size-cap policy rejection takes precedence over unfocused suppression.
    renderer.set_retained_damage_policy(RetainedDamagePolicy::Standard);
    assert_eq!(renderer.damage_size_cap_reason((5120, 2696), format), None);
    super::super::lock(&renderer.damage).policy = RetainedDamagePolicy::AppleTbdr;
    assert_eq!(renderer.damage_size_cap_reason((5120, 2696), format), Some("apple tbdr size"));
    assert_eq!(renderer.damage_size_cap_reason(size, format), None);

    // Regaining focus clears the suppression predicate.
    renderer.set_window_focused_at(true, t0 + Duration::from_secs(3));
    assert!(!renderer.is_damage_suppressed_unfocused());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn finish_draw_on_current_updates_partial_frame_counter_and_timestamp() {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some(device) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default()))
            .ok()
            .map(|(d, _)| d)
    }) else {
        return;
    };

    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("current finish_draw retained"),
        size: rune_gpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);

    let mut st = RetainedState::Current {
        last_partial_at: at(100),
        unfocused_since: None,
        cadence_keep_until: None,
        retained: Retained {
            texture: texture.into(),
            view,
            view_format: rune_gpu::TextureFormat::Rgba8Unorm,
            blit_bind: None,
            hazards: RetainedHazards::default(),
            scroll_back: None,
        },
        frames_since_partial: 3,
    };

    st.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(250));
    assert!(matches!(
        st,
        RetainedState::Current { frames_since_partial: 4, last_partial_at, .. } if last_partial_at == at(100)
    ));

    st.step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || at(400));
    assert!(matches!(
        st,
        RetainedState::Current { frames_since_partial: 0, last_partial_at, .. } if last_partial_at == at(400)
    ));

    st.step_with_clock(RetainedEvent::FinishDraw { partial: false }, policy, || at(550));
    assert!(matches!(
        st,
        RetainedState::Current { frames_since_partial: 1, last_partial_at, .. } if last_partial_at == at(400)
    ));
}

#[test]
fn unfocused_partial_refresh_helper_enforces_cadence_streak_and_ttl() {
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);
    let ttl = UNFOCUSED_RETAINED_RELEASE_AFTER;

    // Focused state stays `None`.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(None, None, 0, at(0), at(16), ttl),
        None
    );
    // Consecutive partial draws at 60 Hz and exact 250 ms boundary extend `cadence_keep_until`.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 0, at(100), at(116), ttl),
        Some(at(2_116))
    );
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 0, at(100), at(350), ttl),
        Some(at(2_350))
    );
    // Past 2 s since `unfocused_since`, an active `cadence_keep_until` still extends cleanly.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(
            Some(at(0)),
            Some(at(3_000)),
            0,
            at(2_500),
            at(2_516),
            ttl,
        ),
        Some(at(4_516))
    );
    // Slow draws (> 250 ms, e.g. 251 ms / 500 ms carets) do not extend.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 0, at(100), at(351), ttl),
        None
    );
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 0, at(100), at(600), ttl),
        None
    );
    // First partial draw after a whole frame (`frames_since_partial > 0`) does not extend.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 1, at(100), at(116), ttl),
        None
    );
    // Already expired (`>= 2 s` since `unfocused_since` and past `cadence_keep_until`) never revives.
    assert_eq!(
        policy::refresh_unfocused_cadence_until(Some(at(0)), None, 0, at(1_990), at(2_000), ttl),
        None
    );
    assert!(!policy::is_unfocused_retained_expired(
        Some(at(0)),
        Some(at(3_000)),
        at(2_999),
        ttl,
    ));
    assert!(policy::is_unfocused_retained_expired(
        Some(at(0)),
        Some(at(3_000)),
        at(3_000),
        ttl,
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unfocused_high_cadence_partial_stays_warm_and_reclaims_after_idle_or_slow_cadence() {
    let instance =
        rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    )
    .ok();
    let Some(device) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default()))
            .ok()
            .map(|(d, _)| d)
    }) else {
        return;
    };

    let make_retained = |label| {
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some(label),
            size: rune_gpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8Unorm,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Retained {
            texture: texture.into(),
            view,
            view_format: rune_gpu::TextureFormat::Rgba8Unorm,
            blit_bind: None,
            hazards: RetainedHazards::default(),
            scroll_back: None,
        }
    };

    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);
    let s = make_spec((64, 64));

    // 60 Hz partial animation stays allocated across > 3 s unfocused, then reclaims after 2 s idle.
    let mut st = RetainedState::Current {
        last_partial_at: at(0),
        unfocused_since: None,
        cadence_keep_until: None,
        retained: make_retained("unfocused-60hz"),
        frames_since_partial: 0,
    };
    st.step_with_clock(
        RetainedEvent::WindowFocus { focused: false },
        policy,
        || at(0),
    );
    let mut now_ms = 16u64;
    for _ in 0..200 {
        let (eff, retired) = st.step_with_clock(
            RetainedEvent::Arm {
                spec: s,
                armed_pixels: 4096,
                synthetic_present: false,
            },
            policy,
            || at(now_ms),
        );
        assert_eq!(eff, RetainedEffect::Reuse);
        assert!(retired.is_none());
        st.step_with_clock(RetainedEvent::BeginDraw, policy, || at(now_ms));
        st.step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || {
            at(now_ms)
        });
        assert!(
            st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(now_ms))
                .1
                .is_none()
        );
        // `unfocused_since` preserves the true unfocus timestamp and is never overwritten.
        assert_eq!(st.unfocused_since(), Some(at(0)));
        assert_eq!(st.is_sustained_unfocused(at(now_ms)), now_ms >= 2_000);
        now_ms += 16;
    }
    let last_ms = now_ms - 16;
    assert!(
        st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(last_ms + 1_999))
            .1
            .is_none()
    );
    assert!(
        st.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(last_ms + 2_000))
            .1
            .is_some()
    );
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));

    // Slow 1 Hz caret blink does not refresh the timer and still reclaims at 2 s.
    let mut slow = RetainedState::Current {
        last_partial_at: at(0),
        unfocused_since: None,
        cadence_keep_until: None,
        retained: make_retained("unfocused-1hz"),
        frames_since_partial: 0,
    };
    slow.step_with_clock(
        RetainedEvent::WindowFocus { focused: false },
        policy,
        || at(0),
    );
    slow.step_with_clock(RetainedEvent::FinishDraw { partial: true }, policy, || {
        at(1_000)
    });
    assert!(
        slow.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(1_999))
            .1
            .is_none()
    );
    assert!(
        slow.step_with_clock(RetainedEvent::ActiveTrim, policy, || at(2_000))
            .1
            .is_some()
    );
    assert!(matches!(slow, RetainedState::ColdUnfocused { .. }));
}
