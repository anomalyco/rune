//! Unit tests for the retained `"last frame"` partial-damage state machine and TBDR gate
//! (`USE_TBDR_RETAINED_GATE`, `TbdrDamageGate`, and 30-frame `Behind` release on `> 8 MiB`
//! `3×` DPR mobile surfaces such as `1290×2796`).

#![forbid(unsafe_code)]

use super::*;

fn spec(size: (u32, u32), format: wgpu::TextureFormat, needs_blit: bool) -> RetainedSpec {
    RetainedSpec {
        size,
        format,
        view_format: format,
        needs_blit,
    }
}

fn arm_px(spec: RetainedSpec, armed_pixels: u64) -> RetainedEvent {
    RetainedEvent::Arm { spec, armed_pixels }
}

#[test]
fn tbdr_retained_gate_flag_enables_apple_silicon_and_wasm32() {
    assert_eq!(
        IS_APPLE_SILICON_TBDR,
        cfg!(all(target_vendor = "apple", target_arch = "aarch64")),
    );
    assert_eq!(
        USE_TBDR_RETAINED_GATE,
        cfg!(any(
            all(target_vendor = "apple", target_arch = "aarch64"),
            target_arch = "wasm32",
        )),
    );

    // 3× DPR iPhone Pro Max canvas (`430×932` logical -> `1290×2796` physical = `13.76 MiB`).
    let iphone_bgra = spec((1290, 2796), wgpu::TextureFormat::Bgra8Unorm, true);
    let iphone_rgba = spec((1290, 2796), wgpu::TextureFormat::Rgba8Unorm, true);
    let iphone_hdr = spec((1290, 2796), wgpu::TextureFormat::Rgba16Float, true);
    let retina_5k_web = spec((5120, 2696), wgpu::TextureFormat::Rgba8Unorm, true);
    let small_canvas = spec((1280, 720), wgpu::TextureFormat::Rgba8Unorm, true);

    assert_eq!(iphone_bgra.logical_bytes(), 1290 * 2796 * 4);
    assert_eq!(iphone_rgba.logical_bytes(), 1290 * 2796 * 4);
    assert_eq!(iphone_hdr.logical_bytes(), 1290 * 2796 * 8);
    assert!(iphone_bgra.exceeds_apple_tbdr_gate());
    assert!(!iphone_bgra.exceeds_apple_tbdr_cap());
    assert!(iphone_rgba.exceeds_apple_tbdr_gate());
    assert!(!iphone_rgba.exceeds_apple_tbdr_cap());
    assert!(iphone_hdr.exceeds_apple_tbdr_gate());
    assert!(!iphone_hdr.exceeds_apple_tbdr_cap());
    assert!(retina_5k_web.exceeds_apple_tbdr_cap());
    assert!(!small_canvas.exceeds_apple_tbdr_gate());

    // `RetainedState::step` uses `USE_TBDR_RETAINED_GATE`: rejects > 20% arms on Apple Silicon and
    // `wasm32`, while preserving standard 2-frame priming on non-TBDR desktop targets.
    let viewport_px = u64::from(iphone_rgba.size.0) * u64::from(iphone_rgba.size.1);
    let over_20_pct = viewport_px / 5 + 1;
    let mut st = RetainedState::Cold;
    let (effect, retired) = st.step(arm_px(iphone_rgba, over_20_pct));
    assert!(retired.is_none());
    if USE_TBDR_RETAINED_GATE {
        assert_eq!(effect, RetainedEffect::None);
        assert!(matches!(st, RetainedState::Cold));
    } else {
        assert_eq!(effect, RetainedEffect::PrimeDirect);
        assert_eq!(st.priming_spec(), Some(iphone_rgba));
    }
}

#[test]
fn tbdr_gate_rejects_short_streaks_and_large_areas_on_3x_iphone_and_admits_sustained_small_updates()
{
    let iphone = spec((1290, 2796), wgpu::TextureFormat::Rgba8Unorm, true);
    let iphone_landscape = spec((2796, 1290), wgpu::TextureFormat::Rgba8Unorm, true);
    let viewport_px = u64::from(iphone.size.0) * u64::from(iphone.size.1);
    let exact_20_pct = viewport_px / 5;
    let over_20_pct = exact_20_pct + 1;

    // 3× DPR caret (`2×20` logical -> `6×60`), spinner (`24×24` -> `72×72`), and scroll band.
    let cursor_px = armed_rect_pixels(&[[120, 420, 6, 60]], iphone.size);
    let spinner_px = armed_rect_pixels(&[[600, 1300, 72, 72]], iphone.size);
    let scroll_px = armed_rect_pixels(&[[0, 300, 1290, 600]], iphone.size);
    assert_eq!(cursor_px, 360);
    assert_eq!(spinner_px, 5_184);
    assert_eq!(scroll_px, 774_000);
    assert!(iphone.is_small_area(cursor_px));
    assert!(iphone.is_small_area(spinner_px));
    assert!(iphone.is_small_area(exact_20_pct));
    assert!(!iphone.is_small_area(over_20_pct));
    assert!(!iphone.is_small_area(scroll_px));
    assert!(!iphone.is_small_area(0));

    // Any > 20% or zero-area arm stays Cold with zero allocation.
    let mut st = RetainedState::Cold;
    for px in [over_20_pct, scroll_px, viewport_px, 0] {
        let (effect, retired) = st.step_with_apple_tbdr(arm_px(iphone, px), true);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_none());
        assert!(matches!(st, RetainedState::Cold));
    }

    // Every `< 8`-frame small-area streak (`1..=7`) stays in `TbdrGate` without allocating and
    // resets to `Cold` when interrupted by a `> 20%` scroll/update arm.
    for streak_len in 1..APPLE_TBDR_SMALL_AREA_FRAMES {
        for step_idx in 1..=streak_len {
            let px = if step_idx % 2 == 0 {
                spinner_px
            } else {
                cursor_px
            };
            assert_eq!(
                st.step_with_apple_tbdr(arm_px(iphone, px), true).0,
                RetainedEffect::PrimeDirect,
            );
            assert_eq!(st.priming_spec(), Some(iphone));
            assert_eq!(
                st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
                    .0,
                RetainedEffect::None,
            );
            assert!(matches!(
                st,
                RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak })
                    if s == iphone && streak == step_idx
            ));
        }
        assert_eq!(
            st.step_with_apple_tbdr(arm_px(iphone, scroll_px), true).0,
            RetainedEffect::None,
        );
        assert!(matches!(st, RetainedState::Cold));
    }

    // Whole/unarmed draws, idle trim, and orientation resizes also break `< 8`-frame streaks.
    for interrupt in [RetainedEvent::DrawFailedOrUnarmed, RetainedEvent::IdleTrim] {
        assert_eq!(
            st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
            RetainedEffect::PrimeDirect,
        );
        assert_eq!(
            st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
                .0,
            RetainedEffect::None,
        );
        assert_eq!(
            st.step_with_apple_tbdr(interrupt, true).0,
            RetainedEffect::None
        );
        assert!(matches!(st, RetainedState::Cold));
    }

    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
        RetainedEffect::PrimeDirect,
    );
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
            .0,
        RetainedEffect::None,
    );
    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone_landscape, spinner_px), true)
            .0,
        RetainedEffect::PrimeDirect,
    );
    assert!(matches!(
        st,
        RetainedState::TbdrGate(TbdrDamageGate::Armed { spec: s, streak: 0 })
            if s == iphone_landscape
    ));
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::Release, true).0,
        RetainedEffect::None,
    );

    // Sustained `<= 20%` cursor/spinner updates (`>= 8` completed frames) admit allocation on the
    // 9th matching small-area arm.
    for expected in 1..=APPLE_TBDR_SMALL_AREA_FRAMES {
        let px = if expected == APPLE_TBDR_SMALL_AREA_FRAMES {
            exact_20_pct
        } else if expected % 2 == 0 {
            spinner_px
        } else {
            cursor_px
        };
        assert_eq!(
            st.step_with_apple_tbdr(arm_px(iphone, px), true).0,
            RetainedEffect::PrimeDirect,
        );
        assert_eq!(
            st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
                .0,
            RetainedEffect::None,
        );
        assert!(matches!(
            st,
            RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak })
                if s == iphone && streak == expected
        ));
    }
    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
        RetainedEffect::Allocate,
    );

    // Small `<= 8 MiB` web canvases keep fast 2-frame priming even under the TBDR gate.
    let small_canvas = spec((1280, 720), wgpu::TextureFormat::Rgba8Unorm, true);
    let full_small = u64::from(small_canvas.size.0) * u64::from(small_canvas.size.1);
    let mut small_st = RetainedState::Cold;
    assert_eq!(
        small_st
            .step_with_apple_tbdr(arm_px(small_canvas, full_small), true)
            .0,
        RetainedEffect::PrimeDirect,
    );
    assert_eq!(
        small_st
            .step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
            .0,
        RetainedEffect::None,
    );
    assert_eq!(
        small_st
            .step_with_apple_tbdr(arm_px(small_canvas, full_small), true)
            .0,
        RetainedEffect::Allocate,
    );

    // `> 32 MiB` canvases never allocate even after `>= 8` small-area arms.
    let retina_5k_web = spec((5120, 2696), wgpu::TextureFormat::Rgba8Unorm, true);
    let mut cap_st = RetainedState::Cold;
    for _ in 0..=APPLE_TBDR_SMALL_AREA_FRAMES + 2 {
        assert_eq!(
            cap_st
                .step_with_apple_tbdr(arm_px(retina_5k_web, cursor_px), true)
                .0,
            RetainedEffect::None,
        );
        assert!(matches!(cap_st, RetainedState::Cold));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device() -> Option<wgpu::Device> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        && let Ok((device, _queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
    {
        return Some(device);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = wgpu::Instance::new(descriptor);
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        Some(device)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tbdr_gate_releases_3x_iphone_retained_texture_after_30_behind_frames() {
    let Some(device) = test_device() else { return };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    // Prefer exact `3×` iPhone (`1290×2796` = `13.76 MiB`); fall back to `2048×1025` (`8.01 MiB`)
    // only on downlevel adapters with a `2048` max 2D texture dimension.
    let size = if device.limits().max_texture_dimension_2d >= 2796 {
        (1290u32, 2796u32)
    } else {
        (2048u32, 1025u32)
    };
    let iphone = spec(size, format, false);
    assert!(iphone.exceeds_apple_tbdr_gate());
    assert!(!iphone.exceeds_apple_tbdr_cap());

    let make_retained = || {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tbdr-iphone-3x-retained-test"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Retained {
            texture,
            view,
            view_format: format,
            blit_bind: None,
            hazards: RetainedHazards::default(),
            scroll_back: None,
        }
    };

    let viewport_px = u64::from(size.0) * u64::from(size.1);
    let cursor_px = armed_rect_pixels(&[[120, 420, 6, 60]], size);
    let scroll_px = viewport_px / 5 + 1;
    assert!(iphone.is_small_area(cursor_px));
    assert!(!iphone.is_small_area(scroll_px));

    // Admitted after 8 consecutive small-area frames -> install -> promote to Current.
    let mut st = RetainedState::Cold;
    for _ in 0..APPLE_TBDR_SMALL_AREA_FRAMES {
        assert_eq!(
            st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
            RetainedEffect::PrimeDirect,
        );
        assert_eq!(
            st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
                .0,
            RetainedEffect::None,
        );
    }
    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
        RetainedEffect::Allocate,
    );
    st.install(make_retained());
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::BeginDraw, true).0,
        RetainedEffect::None,
    );
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true)
            .0,
        RetainedEffect::None,
    );
    assert!(st.is_current());

    // Subsequent small-area updates reuse the retained texture (`KeptDraw::Partial`).
    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
        RetainedEffect::Reuse,
    );
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::BeginDraw, true).0,
        RetainedEffect::None,
    );
    assert_eq!(
        st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: true }, true)
            .0,
        RetainedEffect::None,
    );
    assert!(st.is_current());
    assert_eq!(st.frames_since_partial(), Some(0));

    // 29 consecutive `> 20%` scroll/behind frames keep the texture allocated in `Behind`; the
    // 30th (`APPLE_TBDR_BEHIND_RELEASE_FRAMES`) retires it and returns to `Cold`.
    for expected in 1..APPLE_TBDR_BEHIND_RELEASE_FRAMES {
        let (arm_effect, arm_retired) = st.step_with_apple_tbdr(arm_px(iphone, scroll_px), true);
        assert_eq!(arm_effect, RetainedEffect::None);
        assert!(arm_retired.is_none());
        let (done_effect, done_retired) =
            st.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
        assert_eq!(done_effect, RetainedEffect::None);
        assert!(done_retired.is_none());
        assert!(st.is_allocated());
        assert_eq!(st.behind_frames(), Some(expected));
    }
    let (arm_effect, arm_retired) = st.step_with_apple_tbdr(arm_px(iphone, scroll_px), true);
    assert_eq!(arm_effect, RetainedEffect::None);
    assert!(arm_retired.is_none());
    let (done_effect, done_retired) =
        st.step_with_apple_tbdr(RetainedEvent::DrawFailedOrUnarmed, true);
    assert_eq!(done_effect, RetainedEffect::None);
    assert!(
        done_retired.is_some(),
        "30th behind frame must retire > 8 MiB TBDR retained texture",
    );
    assert!(matches!(st, RetainedState::Cold));
    assert!(!st.is_allocated());
    assert_eq!(st.behind_frames(), None);

    // Re-arming after release starts a fresh 8-frame gate streak rather than reallocating.
    assert_eq!(
        st.step_with_apple_tbdr(arm_px(iphone, cursor_px), true).0,
        RetainedEffect::PrimeDirect,
    );
    assert!(matches!(
        st,
        RetainedState::TbdrGate(TbdrDamageGate::Armed { spec: s, streak: 0 }) if s == iphone
    ));

    // `IdleTrim` and `Release` immediately drop an allocated `> 8 MiB` TBDR texture to `Cold`.
    for event in [RetainedEvent::IdleTrim, RetainedEvent::Release] {
        st.install(make_retained());
        st.step_with_apple_tbdr(RetainedEvent::FinishDraw { partial: false }, true);
        assert!(st.is_current());
        let (effect, retired) = st.step_with_apple_tbdr(event, true);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_some());
        assert!(matches!(st, RetainedState::Cold));
    }
}
