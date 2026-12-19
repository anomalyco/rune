//! Unit tests for the retained `"last frame"` partial-damage state machine and TBDR gate
//! (`USE_TBDR_RETAINED_GATE`, `TbdrDamageGate`, and 30-frame `Behind` release on `> 8 MiB`
//! `3×` DPR mobile surfaces such as `1290×2796`).

#![forbid(unsafe_code)]

use super::*;

fn spec(size: (u32, u32), format: rune_gpu::TextureFormat, needs_blit: bool) -> RetainedSpec {
    RetainedSpec {
        size,
        format,
        view_format: format,
        needs_blit,
    }
}

fn arm_px(spec: RetainedSpec, armed_pixels: u64) -> RetainedEvent {
    RetainedEvent::Arm { spec, armed_pixels, synthetic_present: false }
}

fn arm_synthetic(spec: RetainedSpec) -> RetainedEvent {
    RetainedEvent::Arm { spec, armed_pixels: 1, synthetic_present: true }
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
    let iphone_bgra = spec((1290, 2796), rune_gpu::TextureFormat::Bgra8Unorm, true);
    let iphone_rgba = spec((1290, 2796), rune_gpu::TextureFormat::Rgba8Unorm, true);
    let iphone_hdr = spec((1290, 2796), rune_gpu::TextureFormat::Rgba16Float, true);
    let retina_5k_web = spec((5120, 2696), rune_gpu::TextureFormat::Rgba8Unorm, true);
    let small_canvas = spec((1280, 720), rune_gpu::TextureFormat::Rgba8Unorm, true);

    assert_eq!(iphone_bgra.logical_bytes(), 1290 * 2796 * 4);
    assert_eq!(iphone_rgba.logical_bytes(), 1290 * 2796 * 4);
    assert_eq!(iphone_hdr.logical_bytes(), 1290 * 2796 * 8);
    assert_eq!(APPLE_TBDR_RETAINED_MAX_BYTES, 8 << 20);
    assert!(iphone_bgra.exceeds_apple_tbdr_gate());
    assert!(iphone_bgra.exceeds_apple_tbdr_cap());
    assert!(iphone_rgba.exceeds_apple_tbdr_gate());
    assert!(iphone_rgba.exceeds_apple_tbdr_cap());
    assert!(iphone_hdr.exceeds_apple_tbdr_gate());
    assert!(iphone_hdr.exceeds_apple_tbdr_cap());
    assert!(retina_5k_web.exceeds_apple_tbdr_cap());
    assert!(!small_canvas.exceeds_apple_tbdr_gate());
    assert!(!small_canvas.exceeds_apple_tbdr_cap());

    // `RetainedState::step` uses `USE_TBDR_RETAINED_GATE`: bypasses > 8 MiB on Apple Silicon and
    // `wasm32`, while preserving standard 2-frame priming on non-TBDR desktop targets.
    let viewport_px = u64::from(iphone_rgba.size.0) * u64::from(iphone_rgba.size.1);
    let over_20_pct = viewport_px / 5 + 1;
    let mut st = RetainedState::Cold;
    let (effect, retired) = st.step(arm_px(iphone_rgba, over_20_pct));
    assert!(retired.is_none());
    if RetainedDamagePolicy::platform_default()
        .exceeds_cap_for(iphone_rgba.size, iphone_rgba.format)
        || RetainedDamagePolicy::platform_default()
            .gates_small_area_for(iphone_rgba.size, iphone_rgba.format)
    {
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
    let iphone = spec((1290, 2796), rune_gpu::TextureFormat::Rgba8Unorm, true);
    let iphone_landscape = spec((2796, 1290), rune_gpu::TextureFormat::Rgba8Unorm, true);
    let retina_air = spec((2940, 1847), rune_gpu::TextureFormat::Bgra8Unorm, true);
    let mobile = RetainedDamagePolicy::MobileTbdr;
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

    // Apple Silicon TBDR skips > 8 MiB viewports (Retina Air, 3x iPhone, 4K SDR, HDR) immediately.
    let uhd_4k_sdr = spec((3840, 2160), rune_gpu::TextureFormat::Bgra8Unorm, true);
    let iphone_hdr = spec((1290, 2796), rune_gpu::TextureFormat::Rgba16Float, true);
    let mut apple_st = RetainedState::Cold;
    for target in [iphone, retina_air, uhd_4k_sdr, iphone_hdr] {
        assert!(target.exceeds_apple_tbdr_cap());
        for _ in 0..=APPLE_TBDR_SMALL_AREA_FRAMES {
            assert_eq!(apple_st.step_with_apple_tbdr(arm_px(target, cursor_px), true).0, RetainedEffect::None);
            assert!(matches!(apple_st, RetainedState::Cold));
        }
    }

    // Mobile TBDR (> 8 MiB, <= 32 MiB): any > 20% or zero-area arm stays Cold.
    let mut st = RetainedState::Cold;
    for px in [over_20_pct, scroll_px, viewport_px, 0] {
        let (effect, retired) = st.step_with_policy(arm_px(iphone, px), mobile);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_none());
        assert!(matches!(st, RetainedState::Cold));
    }

    // Every `< 8`-frame small-area streak (`1..=7`) stays in `TbdrGate` without allocating and
    // resets to `Cold` when interrupted by a `> 20%` scroll/update arm.
    for streak_len in 1..APPLE_TBDR_SMALL_AREA_FRAMES {
        for step_idx in 1..=streak_len {
            let px = if step_idx % 2 == 0 { spinner_px } else { cursor_px };
            assert_eq!(st.step_with_policy(arm_px(iphone, px), mobile).0, RetainedEffect::PrimeDirect);
            assert_eq!(st.priming_spec(), Some(iphone));
            assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
            assert!(matches!(
                st,
                RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak })
                    if s == iphone && streak == step_idx
            ));
        }
        assert_eq!(st.step_with_policy(arm_px(iphone, scroll_px), mobile).0, RetainedEffect::None);
        assert!(matches!(st, RetainedState::Cold));
    }

    // Whole/unarmed draws, idle trim, and orientation resizes also break `< 8`-frame streaks.
    for interrupt in [RetainedEvent::DrawFailedOrUnarmed, RetainedEvent::IdleTrim] {
        assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
        assert_eq!(st.step_with_policy(interrupt, mobile).0, RetainedEffect::None);
        assert!(matches!(st, RetainedState::Cold));
    }

    assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::PrimeDirect);
    assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
    assert_eq!(st.step_with_policy(arm_px(iphone_landscape, spinner_px), mobile).0, RetainedEffect::PrimeDirect);
    assert!(matches!(
        st,
        RetainedState::TbdrGate(TbdrDamageGate::Armed { spec: s, streak: 0 })
            if s == iphone_landscape
    ));
    assert_eq!(st.step_with_policy(RetainedEvent::Release, mobile).0, RetainedEffect::None);

    // Sustained `<= 20%` cursor/spinner updates (`>= 8` completed frames) admit allocation on the
    // 9th matching small-area arm under MobileTbdr.
    for expected in 1..=APPLE_TBDR_SMALL_AREA_FRAMES {
        let px = if expected == APPLE_TBDR_SMALL_AREA_FRAMES {
            exact_20_pct
        } else if expected % 2 == 0 {
            spinner_px
        } else {
            cursor_px
        };
        assert_eq!(st.step_with_policy(arm_px(iphone, px), mobile).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
        assert!(matches!(
            st,
            RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak })
                if s == iphone && streak == expected
        ));
    }
    assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::Allocate);

    // Small `<= 8 MiB` web canvases keep fast 2-frame priming even under the TBDR gate.
    let small_canvas = spec((1280, 720), rune_gpu::TextureFormat::Rgba8Unorm, true);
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
    let retina_5k_web = spec((5120, 2696), rune_gpu::TextureFormat::Rgba8Unorm, true);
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
fn test_device() -> Option<rune_gpu::Device> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok((device, _queue)) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(device);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, _queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()?;
        Some(device)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tbdr_gate_releases_3x_iphone_retained_texture_after_16_behind_frames() {
    let Some(device) = test_device() else { return };
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    // Prefer exact `3×` iPhone (`1290×2796` = `13.76 MiB`); fall back to `2048×1025` (`8.01 MiB`)
    // only on downlevel adapters with a `2048` max 2D texture dimension.
    let size = if device.limits().max_texture_dimension_2d >= 2796 {
        (1290u32, 2796u32)
    } else {
        (2048u32, 1025u32)
    };
    let iphone = spec(size, format, false);
    let mobile = RetainedDamagePolicy::MobileTbdr;
    assert!(iphone.exceeds_apple_tbdr_gate());
    assert!(iphone.exceeds_apple_tbdr_cap());
    assert!(!mobile.exceeds_cap_for(iphone.size, iphone.format));

    let make_retained = || test_retained(&device, size, "tbdr-iphone-3x-retained-test");

    let viewport_px = u64::from(size.0) * u64::from(size.1);
    let cursor_px = armed_rect_pixels(&[[120, 420, 6, 60]], size);
    let scroll_px = viewport_px / 5 + 1;
    assert!(iphone.is_small_area(cursor_px));
    assert!(!iphone.is_small_area(scroll_px));

    // Admitted after 8 consecutive small-area frames under MobileTbdr -> install -> Current.
    let mut st = RetainedState::Cold;
    for _ in 0..APPLE_TBDR_SMALL_AREA_FRAMES {
        assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
    }
    assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::Allocate);
    st.install(make_retained());
    assert_eq!(st.step_with_policy(RetainedEvent::BeginDraw, mobile).0, RetainedEffect::None);
    assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
    assert!(st.is_current());

    // Subsequent small-area updates reuse the retained texture (`KeptDraw::Partial`).
    assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::Reuse);
    assert_eq!(st.step_with_policy(RetainedEvent::BeginDraw, mobile).0, RetainedEffect::None);
    assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: true }, mobile).0, RetainedEffect::None);
    assert!(st.is_current());
    assert_eq!(st.frames_since_partial(), Some(0));

    // 15 consecutive `> 20%` scroll/behind frames keep the texture allocated in `Behind`; the
    // 16th (`APPLE_TBDR_BEHIND_RELEASE_FRAMES`) retires it and returns to `Cold`.
    for expected in 1..APPLE_TBDR_BEHIND_RELEASE_FRAMES {
        let (arm_effect, arm_retired) = st.step_with_policy(arm_px(iphone, scroll_px), mobile);
        assert_eq!(arm_effect, RetainedEffect::None);
        assert!(arm_retired.is_none());
        let (done_effect, done_retired) = st.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, mobile);
        assert_eq!(done_effect, RetainedEffect::None);
        assert!(done_retired.is_none());
        assert!(st.is_allocated());
        assert_eq!(st.behind_frames(), Some(expected));
    }
    let (arm_effect, arm_retired) = st.step_with_policy(arm_px(iphone, scroll_px), mobile);
    assert_eq!(arm_effect, RetainedEffect::None);
    assert!(arm_retired.is_none());
    let (done_effect, done_retired) = st.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, mobile);
    assert_eq!(done_effect, RetainedEffect::None);
    assert!(done_retired.is_some(), "16th behind frame must retire > 8 MiB TBDR retained texture");
    assert!(matches!(st, RetainedState::Cold));
    assert!(!st.is_allocated());
    assert_eq!(st.behind_frames(), None);

    // Re-arming after release starts a fresh 8-frame gate streak rather than reallocating.
    assert_eq!(st.step_with_policy(arm_px(iphone, cursor_px), mobile).0, RetainedEffect::PrimeDirect);
    assert!(matches!(
        st,
        RetainedState::TbdrGate(TbdrDamageGate::Armed { spec: s, streak: 0 }) if s == iphone
    ));

    // `IdleTrim` and `Release` immediately drop an allocated `> 8 MiB` TBDR texture to `Cold`.
    for event in [RetainedEvent::IdleTrim, RetainedEvent::Release] {
        st.install(make_retained());
        st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile);
        assert!(st.is_current());
        let (effect, retired) = st.step_with_policy(event, mobile);
        assert_eq!(effect, RetainedEffect::None);
        assert!(retired.is_some());
        assert!(matches!(st, RetainedState::Cold));
    }
}

fn make_adapter_info(
    backend: rune_gpu::Backend,
    device_type: rune_gpu::DeviceType,
    vendor: u32,
    device: u32,
    name: &str,
) -> rune_gpu::AdapterInfo {
    rune_gpu::AdapterInfo {
        name: name.into(),
        vendor,
        device,
        ..rune_gpu::AdapterInfo::new(device_type, backend)
    }
}

#[test]
fn low_fill_rate_uma_policy_targets_pre_xe_intel_and_software_while_keeping_discrete_and_xe_standard()
 {
    use rune_gpu::{Backend, DeviceType};
    let intel = rune_gpu::present_policy::INTEL_VENDOR_ID;

    let low_fill_adapters = [
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x5912,
            "Intel(R) HD Graphics 630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x3E92,
            "Intel(R) UHD Graphics 630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x9BC5,
            "Intel(R) UHD Graphics 630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x1912,
            "Intel(R) HD Graphics 530",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0412,
            "Intel(R) HD Graphics 4600",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x8A52,
            "Intel(R) Iris(R) Plus Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) HD Graphics 630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics 600",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics 630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics P630",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::Cpu,
            0x1414,
            0x008C,
            "Microsoft Basic Render Driver",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::Other,
            0x1414,
            0x008C,
            "Microsoft Basic Render Driver",
        ),
        make_adapter_info(
            Backend::Vulkan,
            DeviceType::Cpu,
            0x10005,
            0x0000,
            "llvmpipe",
        ),
    ];
    for info in &low_fill_adapters {
        assert!(
            is_low_fill_rate_uma(info),
            "expected low-fill-rate UMA for {}",
            info.name
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_with(info, false),
            RetainedDamagePolicy::LowFillRateUma,
            "expected LowFillRateUma policy for {}",
            info.name,
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_with(info, true),
            RetainedDamagePolicy::AppleTbdr,
            "Apple TBDR / wasm32 targets must preserve AppleTbdr policy",
        );
    }

    let standard_adapters = [
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x9A49,
            "Intel(R) Iris(R) Xe Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x46A6,
            "Intel(R) Iris(R) Xe Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0xA7A0,
            "Intel(R) Iris(R) Xe Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x7D55,
            "Intel(R) Arc(TM) Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x64A0,
            "Intel(R) Arc(TM) 140V GPU",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) Iris(R) Xe Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics 770",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics 730",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics P750",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            intel,
            0x0000,
            "Intel(R) UHD Graphics 6000",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::IntegratedGpu,
            0x1002,
            0x13C0,
            "AMD Radeon(TM) Graphics",
        ),
        make_adapter_info(
            Backend::Metal,
            DeviceType::IntegratedGpu,
            0x106B,
            0x0000,
            "Apple M4",
        ),
    ];
    for info in &standard_adapters {
        assert!(
            !is_low_fill_rate_uma(info),
            "must not classify {} as low-fill-rate UMA",
            info.name
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_with(info, false),
            RetainedDamagePolicy::Standard,
            "expected Standard policy for {}",
            info.name,
        );
    }

    let discrete_adapters = [
        make_adapter_info(
            Backend::Dx12,
            DeviceType::DiscreteGpu,
            intel,
            0x56A0,
            "Intel(R) Arc(TM) A770 Graphics",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::DiscreteGpu,
            0x10DE,
            0x2684,
            "NVIDIA GeForce RTX 4090",
        ),
        make_adapter_info(
            Backend::Dx12,
            DeviceType::DiscreteGpu,
            0x1002,
            0x744C,
            "AMD Radeon RX 7900 XTX",
        ),
    ];
    for info in &discrete_adapters {
        assert!(
            !is_low_fill_rate_uma(info),
            "must not classify {} as low-fill-rate UMA",
            info.name
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_with(info, false),
            RetainedDamagePolicy::Disabled,
            "expected Disabled policy for {}",
            info.name,
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_with(info, true),
            RetainedDamagePolicy::AppleTbdr,
            "Apple TBDR / wasm32 targets must take precedence over discrete GPU for {}",
            info.name,
        );
        assert_eq!(
            RetainedDamagePolicy::for_adapter_info_for_target(info, false, true),
            RetainedDamagePolicy::MobileTbdr,
            "Android target must take precedence over discrete GPU for {}",
            info.name,
        );
    }
}

#[test]
fn low_fill_rate_uma_primes_in_two_frames_and_splits_behind_release_from_tbdr_area_gate() {
    let fhd = spec((1920, 1080), rune_gpu::TextureFormat::Bgra8Unorm, false);
    let hd = spec((1280, 720), rune_gpu::TextureFormat::Bgra8Unorm, false);
    let exact_4_mib = spec((1024, 1024), rune_gpu::TextureFormat::Bgra8Unorm, false);
    let over_8_mib = spec((2048, 1025), rune_gpu::TextureFormat::Bgra8Unorm, false);
    let uma = RetainedDamagePolicy::LowFillRateUma;
    let tbdr = RetainedDamagePolicy::AppleTbdr;
    let standard = RetainedDamagePolicy::Standard;

    // 1920×1080×4 = 7.91 MiB: LowFillRateUma shortens Behind release (>= 4 MiB) without enabling
    // the TBDR <= 20% small-area gate; only AppleTbdr > 8 MiB gates small-area admission.
    assert_eq!(fhd.logical_bytes(), 1920 * 1080 * 4);
    assert!(fhd.logical_bytes() >= LOW_FILL_RATE_UMA_GATE_MIN_BYTES);
    assert!(fhd.logical_bytes() < APPLE_TBDR_GATE_MIN_BYTES);
    assert!(over_8_mib.logical_bytes() > APPLE_TBDR_GATE_MIN_BYTES);

    for s in [hd, exact_4_mib, fhd, over_8_mib] {
        assert!(!uma.gates_small_area_for(s.size, s.format));
        assert!(!standard.gates_small_area_for(s.size, s.format));
        assert!(!standard.shortens_behind_release_for(s.size, s.format));
    }
    assert!(uma.shortens_behind_release_for(fhd.size, fhd.format));
    assert!(uma.shortens_behind_release_for(exact_4_mib.size, exact_4_mib.format));
    assert!(uma.shortens_behind_release_for(over_8_mib.size, over_8_mib.format));
    assert!(!uma.shortens_behind_release_for(hd.size, hd.format));

    assert!(!tbdr.gates_small_area_for(fhd.size, fhd.format));
    assert!(!tbdr.shortens_behind_release_for(fhd.size, fhd.format));
    assert!(tbdr.gates_small_area_for(over_8_mib.size, over_8_mib.format));
    assert!(tbdr.shortens_behind_release_for(over_8_mib.size, over_8_mib.format));

    // LowFillRateUma at 1920×1080 primes in 2 frames even on 25% (> 20%) partial frames.
    let quarter_px = armed_rect_pixels(&[[0, 0, 480, 1080]], fhd.size); // 25%
    assert!(!fhd.is_small_area(quarter_px));
    let mut st = RetainedState::Cold;
    assert_eq!(
        st.step_with_policy(arm_px(fhd, quarter_px), uma).0,
        RetainedEffect::PrimeDirect
    );
    assert!(matches!(st, RetainedState::Priming(s) if s == fhd));
    assert_eq!(
        st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, uma)
            .0,
        RetainedEffect::None
    );
    assert!(matches!(st, RetainedState::Primed(s) if s == fhd));
    assert_eq!(
        st.step_with_policy(arm_px(fhd, quarter_px), uma).0,
        RetainedEffect::Allocate
    );

    // AppleTbdr > 8 MiB bypasses retained allocation immediately; MobileTbdr > 8 MiB retains its 8-frame gate.
    let retina_16_mib = spec((2560, 1640), rune_gpu::TextureFormat::Bgra8Unorm, false); // 16.02 MiB
    let big_viewport = u64::from(over_8_mib.size.0) * u64::from(over_8_mib.size.1);
    let big_over_20 = big_viewport / 5 + 1;
    let big_small = armed_rect_pixels(&[[16, 16, 40, 20]], over_8_mib.size);
    let mut apple_st = RetainedState::Cold;
    for target in [over_8_mib, retina_16_mib] {
        assert_eq!(apple_st.step_with_policy(arm_px(target, big_small), tbdr).0, RetainedEffect::None);
        assert!(matches!(apple_st, RetainedState::Cold));
    }

    let mobile = RetainedDamagePolicy::MobileTbdr;
    let mut tbdr_st = RetainedState::Cold;
    assert_eq!(tbdr_st.step_with_policy(arm_px(over_8_mib, big_over_20), mobile).0, RetainedEffect::None);
    assert!(matches!(tbdr_st, RetainedState::Cold));
    for expected in 1..=APPLE_TBDR_SMALL_AREA_FRAMES {
        assert_eq!(tbdr_st.step_with_policy(arm_px(over_8_mib, big_small), mobile).0, RetainedEffect::PrimeDirect);
        assert_eq!(tbdr_st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
        assert!(matches!(
            tbdr_st,
            RetainedState::TbdrGate(TbdrDamageGate::Settled { spec: s, streak })
                if s == over_8_mib && streak == expected
        ));
    }
    assert_eq!(tbdr_st.step_with_policy(arm_px(over_8_mib, big_small), mobile).0, RetainedEffect::Allocate);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn low_fill_rate_uma_reuses_current_across_alternating_small_and_medium_partial_frames() {
    let Some(device) = test_device() else { return };
    let uma = RetainedDamagePolicy::LowFillRateUma;
    let fhd = spec((1920, 1080), rune_gpu::TextureFormat::Rgba8Unorm, false);
    let mut st = RetainedState::Cold;
    st.install(test_retained(&device, fhd.size, "uma-1080p-partial-reuse"));
    st.step_with_policy(RetainedEvent::BeginDraw, uma);
    st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, uma);
    assert!(st.is_current());

    let areas_px = [
        armed_rect_pixels(&[[100, 100, 144, 144]], fhd.size),  // ~1%
        armed_rect_pixels(&[[0, 0, 480, 1080]], fhd.size),     // 25%
        armed_rect_pixels(&[[120, 200, 144, 144]], fhd.size),  // ~1%
        armed_rect_pixels(&[[0, 0, 768, 1080]], fhd.size),     // 40%
        armed_rect_pixels(&[[0, 0, 1056, 1080]], fhd.size),    // 55%
    ];
    for px in areas_px {
        let (effect, retired) = st.step_with_policy(arm_px(fhd, px), uma);
        assert_eq!(effect, RetainedEffect::Reuse);
        assert!(retired.is_none());
        assert!(st.is_current());
        assert_eq!(st.behind_frames(), None);
        st.step_with_policy(RetainedEvent::BeginDraw, uma);
        st.step_with_policy(RetainedEvent::FinishDraw { partial: true }, uma);
        assert!(st.is_current());
        assert_eq!(st.behind_frames(), None);
        assert_eq!(st.frames_since_partial(), Some(0));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn low_fill_rate_uma_and_standard_release_behind_after_16_frames_across_target_sizes() {
    let Some(device) = test_device() else { return };
    assert_eq!(BEHIND_RELEASE_FRAMES, 16);
    assert_eq!(APPLE_TBDR_BEHIND_RELEASE_FRAMES, 16);
    let fmt = rune_gpu::TextureFormat::Rgba8Unorm;
    for (policy, size, shortens, label) in [
        (RetainedDamagePolicy::LowFillRateUma, (1920, 1080), true, "uma-1080p-behind-16"),
        (RetainedDamagePolicy::LowFillRateUma, (1280, 720), false, "uma-720p-behind-16"),
        (RetainedDamagePolicy::Standard, (1920, 1080), false, "std-1080p-behind-16"),
        (RetainedDamagePolicy::AppleTbdr, (1920, 1080), false, "tbdr-1080p-behind-16"),
        (RetainedDamagePolicy::MobileTbdr, (1220, 2712), true, "mobile-tbdr-behind-16"),
    ] {
        assert_eq!(policy.shortens_behind_release_for(size, fmt), shortens, "{label}");
        let mut st = RetainedState::Cold;
        st.install(test_retained(&device, (64, 64), label));
        st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, policy);
        for expected in 1..BEHIND_RELEASE_FRAMES {
            let (_, retired) = st.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, policy);
            assert!(retired.is_none(), "{label} must stay warm at frame {expected}");
            assert_eq!(st.behind_frames(), Some(expected));
        }
        let (_, retired) = st.step_with_policy(RetainedEvent::DrawFailedOrUnarmed, policy);
        assert!(retired.is_some() && matches!(st, RetainedState::Cold), "{label} must release at 16");
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_retained(device: &rune_gpu::Device, size: (u32, u32), label: &'static str) -> Retained {
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some(label),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    Retained {
        texture: texture.into(),
        view,
        view_format: format,
        blit_bind: None,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn active_trim_expires_sparse_damage_at_4s_and_unfocus_at_2s() {
    let Some(device) = test_device() else { return };
    let mut st = RetainedState::Cold;
    let policy = RetainedDamagePolicy::Standard;
    let start = rune_core::time::now();
    let at = |ms| start + Duration::from_millis(ms);
    let step = |st: &mut RetainedState, event, ms| st.step_with_clock(event, policy, || at(ms)).1;
    let partial = RetainedEvent::FinishDraw { partial: true };
    let whole = RetainedEvent::FinishDraw { partial: false };
    let trim = RetainedEvent::ActiveTrim;
    let s64 = spec((64, 64), rune_gpu::TextureFormat::Rgba8Unorm, false);

    // Behind expires at 2 s (ACTIVE_TRIM_BEHIND_MAX_AGE / ACTIVE_TRIM_CURRENT_MAX_AGE).
    st.install(test_retained(&device, (64, 64), "sparse behind"));
    step(&mut st, partial, 0);
    step(&mut st, RetainedEvent::DrawFailedOrUnarmed, 500);
    step(&mut st, RetainedEvent::DrawFailedOrUnarmed, 1_500);
    assert!(step(&mut st, trim, 1_999).is_none());
    assert!(step(&mut st, trim, 2_000).is_some());
    assert!(matches!(st, RetainedState::Cold));

    // Current expires at 2 s without a partial draw (whole catch-up does not refresh last_partial_at).
    st.install(test_retained(&device, (64, 64), "sparse current"));
    step(&mut st, partial, 10_000);
    step(&mut st, RetainedEvent::DrawFailedOrUnarmed, 10_500);
    step(&mut st, whole, 11_000);
    assert!(step(&mut st, trim, 11_999).is_none());
    assert!(step(&mut st, trim, 12_000).is_some());
    assert!(matches!(st, RetainedState::Cold));

    // Sustained window unfocus (> 2 s) releases Current, suppresses reallocation, and resumes on focus.
    st.install(test_retained(&device, (64, 64), "unfocus current"));
    step(&mut st, partial, 20_000);
    assert!(step(&mut st, RetainedEvent::WindowFocus { focused: false }, 20_100).is_none());
    step(&mut st, partial, 20_500);
    assert!(step(&mut st, trim, 22_099).is_none(), "< 2 s unfocus keeps retained texture");
    assert!(step(&mut st, trim, 22_100).is_some(), ">= 2 s unfocus releases retained texture");
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));
    assert_eq!(st.step_with_clock(arm_px(s64, 128), policy, || at(25_000)).0, RetainedEffect::None);
    // Explicit Release (e.g. format change / hidden rest) preserves ColdUnfocused until focus returns.
    assert!(step(&mut st, RetainedEvent::Release, 25_500).is_none());
    assert!(matches!(st, RetainedState::ColdUnfocused { .. }));
    assert_eq!(st.step_with_clock(arm_px(s64, 128), policy, || at(25_600)).0, RetainedEffect::None);
    assert!(step(&mut st, RetainedEvent::WindowFocus { focused: true }, 26_000).is_none());
    assert!(matches!(st, RetainedState::Cold));
    assert_eq!(st.step_with_clock(arm_px(s64, 128), policy, || at(26_016)).0, RetainedEffect::PrimeDirect);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn standard_behind_cap_releases_all_target_sizes_at_16_frames() {
    let Some(device) = test_device() else { return };
    for height in [1024u32, 1025u32] {
        let mut st = RetainedState::Cold;
        st.install(test_retained(
            &device,
            (2048, height),
            "standard frame limit",
        ));
        for frame in 1..=BEHIND_RELEASE_FRAMES {
            let (_, retired) = st.step_with_policy(
                RetainedEvent::DrawFailedOrUnarmed,
                RetainedDamagePolicy::Standard,
            );
            assert_eq!(retired.is_some(), frame == BEHIND_RELEASE_FRAMES);
        }
        assert!(matches!(st, RetainedState::Cold));
    }
}

#[test]
fn mobile_tbdr_policy_selects_mobile_gpus_and_preserves_apple_and_desktop() {
    use rune_gpu::present_policy::{ARM_VENDOR_ID, IMAGINATION_VENDOR_ID, QUALCOMM_VENDOR_ID};
    use rune_gpu::{Backend, DeviceType};

    let mobile = [
        make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0, "Adreno (TM) 750"),
        make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, ARM_VENDOR_ID, 0, "Mali-G715"),
        make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, 0, 0, "Immortalis-G720"),
        make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, IMAGINATION_VENDOR_ID, 0, "PowerVR Rogue GE8320"),
        make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, 0x144D, 0, "Samsung Xclipse 940"),
    ];
    for info in &mobile {
        assert_eq!(RetainedDamagePolicy::for_adapter_info_with(info, false), RetainedDamagePolicy::MobileTbdr, "{}", info.name);
        assert_eq!(RetainedDamagePolicy::for_adapter_info_with(info, true), RetainedDamagePolicy::AppleTbdr, "{}", info.name);
    }
    let gles_mali = make_adapter_info(Backend::Gl, DeviceType::IntegratedGpu, ARM_VENDOR_ID, 0, "Mali-G78");
    let dx12_adreno = make_adapter_info(Backend::Dx12, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0, "Qualcomm(R) Adreno(TM) X1-85 GPU");
    let unknown_android = make_adapter_info(Backend::Vulkan, DeviceType::IntegratedGpu, 0, 0, "Unknown Mobile GPU");
    let apple = make_adapter_info(Backend::Metal, DeviceType::IntegratedGpu, 0x106B, 0, "Apple M4");
    let desktop = make_adapter_info(Backend::Vulkan, DeviceType::DiscreteGpu, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090");
    assert_eq!(RetainedDamagePolicy::for_adapter_info_with(&gles_mali, false), RetainedDamagePolicy::MobileTbdr);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_with(&dx12_adreno, false), RetainedDamagePolicy::Standard);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_for_target(&unknown_android, false, true), RetainedDamagePolicy::MobileTbdr);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_for_target(&unknown_android, true, true), RetainedDamagePolicy::AppleTbdr);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_for_target(&unknown_android, false, false), RetainedDamagePolicy::Standard);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_with(&apple, true), RetainedDamagePolicy::AppleTbdr);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_with(&apple, false), RetainedDamagePolicy::Standard);
    assert_eq!(RetainedDamagePolicy::for_adapter_info_with(&desktop, false), RetainedDamagePolicy::Disabled);
    let expected_default = if USE_TBDR_RETAINED_GATE {
        RetainedDamagePolicy::AppleTbdr
    } else if cfg!(target_os = "android") {
        RetainedDamagePolicy::MobileTbdr
    } else {
        RetainedDamagePolicy::Standard
    };
    assert_eq!(RetainedDamagePolicy::platform_default(), expected_default);
}

#[test]
fn mobile_tbdr_rejects_large_sheet_damage_and_primes_scroll_blit_in_two_frames() {
    let phone = spec((1220, 2712), rune_gpu::TextureFormat::Rgba8Unorm, false);
    let small = spec((1280, 720), rune_gpu::TextureFormat::Rgba8Unorm, false);
    let huge = spec((5120, 2696), rune_gpu::TextureFormat::Rgba8Unorm, false);
    let mobile = RetainedDamagePolicy::MobileTbdr;

    assert_eq!(phone.logical_bytes(), 1220 * 2712 * 4);
    assert!(!mobile.exceeds_cap_for(phone.size, phone.format));
    assert!(mobile.exceeds_cap_for(huge.size, huge.format));
    assert!(mobile.gates_small_area_for(phone.size, phone.format));
    assert!(!mobile.gates_small_area_for(small.size, small.format));
    assert!(mobile.shortens_behind_release_for(phone.size, phone.format));
    assert!(!mobile.shortens_behind_release_for(small.size, small.format));
    assert_eq!(mobile.reject_reason(true), "mobile tbdr size");
    assert_eq!(mobile.reject_reason(false), "mobile tbdr area");

    // 35% bottom-sheet Plan::Part damage on 1220×2712 (12.62 MiB) is rejected immediately.
    let sheet_px = armed_rect_pixels(&[[0, 1762, 1220, 950]], phone.size);
    assert!(!phone.is_small_area(sheet_px));
    let mut st = RetainedState::Cold;
    assert_eq!(st.step_with_policy(arm_px(phone, sheet_px), mobile).0, RetainedEffect::None);
    assert!(matches!(st, RetainedState::Cold));

    // Validated ScrollBlit flings prime in 2 frames on MobileTbdr (<= 32 MiB) and on AppleTbdr <= 8 MiB,
    // while AppleTbdr skips > 8 MiB viewports (including 12.62 MiB phone and 20.70 MiB Retina Air).
    let mut s = RetainedState::Cold;
    assert_eq!(s.step_with_policy(RetainedEvent::ArmScroll { spec: huge }, mobile).0, RetainedEffect::None);
    assert_eq!(s.step_with_policy(RetainedEvent::ArmScroll { spec: phone }, mobile).0, RetainedEffect::PrimeDirect);
    assert!(matches!(s, RetainedState::Priming(sp) if sp == phone));
    assert_eq!(s.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile).0, RetainedEffect::None);
    assert!(matches!(s, RetainedState::Primed(sp) if sp == phone));
    assert_eq!(s.step_with_policy(RetainedEvent::ArmScroll { spec: phone }, mobile).0, RetainedEffect::Allocate);

    let mut mixed = RetainedState::Cold;
    assert_eq!(mixed.step_with_policy(RetainedEvent::ArmScroll { spec: phone }, mobile).0, RetainedEffect::PrimeDirect);
    mixed.step_with_policy(RetainedEvent::FinishDraw { partial: false }, mobile);
    assert_eq!(mixed.step_with_policy(arm_px(phone, sheet_px), mobile).0, RetainedEffect::None);
    assert!(matches!(mixed, RetainedState::Cold));

    let apple = RetainedDamagePolicy::AppleTbdr;
    let mut apple_scroll = RetainedState::Cold;
    assert_eq!(apple_scroll.step_with_policy(RetainedEvent::ArmScroll { spec: huge }, apple).0, RetainedEffect::None);
    assert_eq!(apple_scroll.step_with_policy(RetainedEvent::ArmScroll { spec: phone }, apple).0, RetainedEffect::None);
    assert_eq!(apple_scroll.step_with_policy(RetainedEvent::ArmScroll { spec: small }, apple).0, RetainedEffect::PrimeDirect);
    apple_scroll.step_with_policy(RetainedEvent::FinishDraw { partial: false }, apple);
    assert_eq!(apple_scroll.step_with_policy(RetainedEvent::ArmScroll { spec: small }, apple).0, RetainedEffect::Allocate);
}

#[test]
fn apple_tbdr_8_mib_cap_skips_retina_and_cold_synthetic_present_never_allocates() {
    assert_eq!(APPLE_TBDR_RETAINED_MAX_BYTES, 8 << 20);
    let popover = spec((800, 600), rune_gpu::TextureFormat::Bgra8Unorm, true); // 1.83 MiB
    let retina_1280 = spec((2560, 1640), rune_gpu::TextureFormat::Bgra8Unorm, true); // 16.02 MiB
    let uhd_4k = spec((3840, 2160), rune_gpu::TextureFormat::Bgra8Unorm, true); // 31.64 MiB
    let policy = RetainedDamagePolicy::AppleTbdr;

    assert!(!policy.exceeds_cap_for(popover.size, popover.format)
        && policy.exceeds_cap_for(retina_1280.size, retina_1280.format)
        && policy.exceeds_cap_for(uhd_4k.size, uhd_4k.format));
    for big_target in [retina_1280, uhd_4k] {
        let mut big = RetainedState::Cold;
        for _ in 0..3 {
            assert_eq!(big.step_with_policy(arm_synthetic(big_target), policy).0, RetainedEffect::None);
            assert_eq!(big.step_with_policy(RetainedEvent::ArmScroll { spec: big_target }, policy).0, RetainedEffect::None);
        }
        assert!(matches!(big, RetainedState::Cold));
    }
    for (p, target) in [
        (policy, popover), (RetainedDamagePolicy::Standard, retina_1280),
        (RetainedDamagePolicy::LowFillRateUma, retina_1280), (RetainedDamagePolicy::MobileTbdr, retina_1280),
    ] {
        let mut st = RetainedState::Cold;
        for _ in 0..=APPLE_TBDR_SMALL_AREA_FRAMES + 2 {
            assert_eq!(st.step_with_policy(arm_synthetic(target), p).0, RetainedEffect::PrimeDirect);
            st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, p);
            assert!(matches!(st, RetainedState::Cold));
        }
    }
    let mut pop = RetainedState::Cold;
    assert_eq!(pop.step_with_policy(arm_px(popover, 64), policy).0, RetainedEffect::PrimeDirect);
    pop.step_with_policy(RetainedEvent::FinishDraw { partial: false }, policy);
    assert_eq!(pop.step_with_policy(arm_px(popover, 64), policy).0, RetainedEffect::Allocate);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(device) = test_device() {
        let s64 = spec((64, 64), rune_gpu::TextureFormat::Rgba8Unorm, false);
        let mut alloc = RetainedState::Cold; alloc.install(test_retained(&device, s64.size, "synthetic-reuse"));
        assert_eq!(alloc.step_with_policy(arm_synthetic(s64), policy).0, RetainedEffect::Reuse);
    }
}

#[test]
fn purgeable_empty_classification_and_cold_invalidation() {
    use rune_gpu::PurgeableState;
    assert_eq!(classify_promotion(Some(PurgeableState::Empty)), PromoteResult::Purged);
    assert_eq!(classify_promotion(Some(PurgeableState::Volatile)), PromoteResult::Resident);
    assert_eq!(classify_promotion(Some(PurgeableState::NonVolatile)), PromoteResult::Resident);
    assert_eq!(classify_promotion(Some(PurgeableState::KeepCurrent)), PromoteResult::Resident);
    assert_eq!(classify_promotion(None), PromoteResult::Resident);

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(device) = test_device() {
        let mut st = RetainedState::Cold;
        st.install(test_retained(&device, (64, 64), "purge-resident"));
        st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, RetainedDamagePolicy::Standard);
        assert!(st.is_current());
        // Resident promotion keeps Current intact.
        assert!(st.promote_or_invalidate_with(|_| Some(PurgeableState::Volatile)).is_none());
        assert!(st.is_current());
        // Purged (Empty) promotion drops the texture and resets to Cold so purged pages are never drawn.
        let retired = st.promote_or_invalidate_with(|_| Some(PurgeableState::Empty));
        assert!(retired.is_some());
        assert!(matches!(st, RetainedState::Cold));
        assert!(!st.is_allocated());

        // While unfocused, Empty invalidation preserves ColdUnfocused.
        let t0 = rune_core::time::now();
        st.install(test_retained(&device, (64, 64), "purge-unfocused"));
        st.step_with_clock(RetainedEvent::WindowFocus { focused: false }, RetainedDamagePolicy::Standard, || t0);
        assert!(st.promote_or_invalidate_with(|_| Some(PurgeableState::Empty)).is_some());
        assert!(matches!(st, RetainedState::ColdUnfocused { .. }));
    }
}

#[test]
fn large_damage_opt_in_lifts_only_apple_tbdr_cap_and_preserves_defaults() {
    for policy in [
        RetainedDamagePolicy::Standard,
        RetainedDamagePolicy::Disabled,
        RetainedDamagePolicy::AppleTbdr,
        RetainedDamagePolicy::MobileTbdr,
        RetainedDamagePolicy::LowFillRateUma,
    ] {
        assert_eq!(policy.with_large_damage_opt_in(false), policy);
        let expected = if policy == RetainedDamagePolicy::AppleTbdr {
            RetainedDamagePolicy::Standard
        } else {
            policy
        };
        assert_eq!(policy.with_large_damage_opt_in(true), expected);
    }

    let air_2x = spec((2880, 1800), rune_gpu::TextureFormat::Bgra8Unorm, true); // ~19.8 MiB
    let studio_5k = spec((5120, 2880), rune_gpu::TextureFormat::Bgra8Unorm, true); // ~56.3 MiB
    let opted_in = RetainedDamagePolicy::AppleTbdr.with_large_damage_opt_in(true);
    for target in [air_2x, studio_5k] {
        assert!(RetainedDamagePolicy::AppleTbdr.exceeds_cap_for(target.size, target.format));
        assert!(!opted_in.exceeds_cap_for(target.size, target.format));
        let mut st = RetainedState::Cold;
        assert_eq!(st.step_with_policy(arm_px(target, 64), opted_in).0, RetainedEffect::PrimeDirect);
        assert_eq!(st.step_with_policy(RetainedEvent::FinishDraw { partial: false }, opted_in).0, RetainedEffect::None);
        assert_eq!(st.step_with_policy(arm_px(target, 64), opted_in).0, RetainedEffect::Allocate);
    }
}

#[test]
fn discrete_gpu_disabled_policy_rejects_and_never_allocates() {
    let disabled = RetainedDamagePolicy::Disabled;
    assert!(disabled.is_disabled());
    for active in [
        RetainedDamagePolicy::Standard,
        RetainedDamagePolicy::AppleTbdr,
        RetainedDamagePolicy::MobileTbdr,
        RetainedDamagePolicy::LowFillRateUma,
    ] {
        assert!(!active.is_disabled());
    }
    let tiny = spec((1, 1), rune_gpu::TextureFormat::Bgra8Unorm, false);
    let huge = spec((5120, 2880), rune_gpu::TextureFormat::Bgra8Unorm, true);
    for target in [tiny, huge] {
        assert!(disabled.exceeds_cap_for(target.size, target.format));
        assert!(!disabled.gates_small_area_for(target.size, target.format));
        assert!(!disabled.shortens_behind_release_for(target.size, target.format));
    }
    assert_eq!(disabled.reject_reason(true), "discrete gpu");
    assert_eq!(disabled.reject_reason(false), "discrete gpu");
    assert_eq!(disabled.reject_reason_for(true, true), "discrete gpu");

    let mut cold = RetainedState::Cold;
    assert_eq!(cold.step_with_policy(arm_px(tiny, 1), disabled).0, RetainedEffect::None);
    assert_eq!(cold.step_with_policy(RetainedEvent::ArmScroll { spec: tiny }, disabled).0, RetainedEffect::None);
    assert!(matches!(cold, RetainedState::Cold));

    let t0 = rune_core::time::now();
    let mut unfocused = RetainedState::ColdUnfocused { since: t0 };
    assert_eq!(
        unfocused.step_with_clock(RetainedEvent::ArmPartial { spec: tiny, armed_pixels: 1 }, disabled, || t0).0,
        RetainedEffect::None,
    );
    assert_eq!(
        unfocused.step_with_clock(RetainedEvent::ArmScroll { spec: tiny }, disabled, || t0).0,
        RetainedEffect::None,
    );
    assert!(matches!(unfocused, RetainedState::ColdUnfocused { .. }));
}
