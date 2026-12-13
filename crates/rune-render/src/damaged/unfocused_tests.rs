//! Unit tests for unfocused `RetainedEvent::ArmScroll` priming, reuse, and 2 s idle reclamation.

#![forbid(unsafe_code)]

use super::*;

fn make_spec(size: (u32, u32)) -> RetainedSpec {
    RetainedSpec {
        size,
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_format: wgpu::TextureFormat::Rgba8Unorm,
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
        st.step_with_clock(RetainedEvent::Arm { spec: s, armed_pixels: 4096 }, policy, || at(3_000)).0,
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
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok();
    let Some(device) = adapter.and_then(|a| {
        pollster::block_on(a.request_device(&wgpu::DeviceDescriptor::default()))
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

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("unfocused scroll retained"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    st.install(Retained {
        texture: texture.into(),
        view,
        view_format: wgpu::TextureFormat::Rgba8Unorm,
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