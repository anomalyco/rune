use super::*;
use rune_gpu::{CompositeAlphaMode, DeviceType, Dx12SwapchainKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DwmCall {
    Backdrop(isize, i32),
    DarkMode(isize, bool),
    NcRendering(isize, i32),
}

#[derive(Default)]
struct FakeSeam {
    backdrop_calls: Vec<(isize, i32)>,
    dark_mode_calls: Vec<(isize, bool)>,
    nc_rendering_calls: Vec<(isize, i32)>,
    events: Vec<DwmCall>,
    next_backdrop_hr: i32,
    next_nc_hr: i32,
}

impl FakeSeam {
    fn failing(hr: i32) -> Self {
        Self { next_backdrop_hr: hr, ..Default::default() }
    }
}

impl BackdropSeam for FakeSeam {
    fn set_system_backdrop(&mut self, hwnd: isize, value: i32) -> i32 {
        self.backdrop_calls.push((hwnd, value));
        self.events.push(DwmCall::Backdrop(hwnd, value));
        self.next_backdrop_hr
    }

    fn set_immersive_dark_mode(&mut self, hwnd: isize, dark: bool) -> i32 {
        self.dark_mode_calls.push((hwnd, dark));
        self.events.push(DwmCall::DarkMode(hwnd, dark));
        0
    }

    fn set_nc_rendering_policy(&mut self, hwnd: isize, policy: i32) -> i32 {
        self.nc_rendering_calls.push((hwnd, policy));
        self.events.push(DwmCall::NcRendering(hwnd, policy));
        self.next_nc_hr
    }
}

fn eligible_inputs(requested: WindowBackdrop) -> BackdropInputs {
    BackdropInputs {
        requested,
        build: Some(22621),
        transparent: true,
        swapchain: Dx12SwapchainKind::DxgiFromVisual,
        alpha_mode: Some(CompositeAlphaMode::PreMultiplied),
        cpu_painter: false,
        device_type: Some(DeviceType::DiscreteGpu),
    }
}

#[test]
fn eligible_backdrop_build_threshold() {
    for requested in [WindowBackdrop::Mica, WindowBackdrop::MicaAlt, WindowBackdrop::Acrylic] {
        for build in [None, Some(0), Some(19045), Some(22000), Some(22620)] {
            let inputs = BackdropInputs { build, ..eligible_inputs(requested) };
            assert_eq!(eligible_backdrop(inputs), None, "build {build:?} must not activate {requested:?}");
        }
        for build in [Some(22621), Some(22631), Some(26100), Some(26300)] {
            let inputs = BackdropInputs { build, ..eligible_inputs(requested) };
            assert_eq!(eligible_backdrop(inputs), Some(requested), "build {build:?} should activate {requested:?}");
        }
    }
}

#[test]
fn eligible_backdrop_full_condition_matrix() {
    assert_eq!(eligible_backdrop(eligible_inputs(WindowBackdrop::None)), None);

    // Opaque window: ineligible.
    assert_eq!(
        eligible_backdrop(BackdropInputs { transparent: false, ..eligible_inputs(WindowBackdrop::Mica) }),
        None,
    );

    // Plain HWND swap chain: ineligible.
    assert_eq!(
        eligible_backdrop(BackdropInputs { swapchain: Dx12SwapchainKind::DxgiFromHwnd, ..eligible_inputs(WindowBackdrop::Mica) }),
        None,
    );

    // Non-premultiplied or missing surface alpha: ineligible.
    for alpha_mode in [
        None,
        Some(CompositeAlphaMode::Opaque),
        Some(CompositeAlphaMode::PostMultiplied),
        Some(CompositeAlphaMode::Inherit),
    ] {
        assert_eq!(
            eligible_backdrop(BackdropInputs { alpha_mode, ..eligible_inputs(WindowBackdrop::Acrylic) }),
            None,
            "alpha mode {alpha_mode:?} must not activate",
        );
    }

    // CPU painter (SurfaceMode::Cpu / GpuJob::SoftwareDeferred / CpuFirst::Only / HandingOver): ineligible.
    assert_eq!(
        eligible_backdrop(BackdropInputs { cpu_painter: true, ..eligible_inputs(WindowBackdrop::MicaAlt) }),
        None,
    );

    // Software GPU (WARP) and missing GPU adapter: ineligible.
    for device_type in [None, Some(DeviceType::Cpu)] {
        assert_eq!(
            eligible_backdrop(BackdropInputs { device_type, ..eligible_inputs(WindowBackdrop::Mica) }),
            None,
            "device type {device_type:?} must not activate",
        );
    }

    // Hardware / non-CPU GPU adapters: eligible.
    for device_type in [DeviceType::IntegratedGpu, DeviceType::DiscreteGpu, DeviceType::VirtualGpu, DeviceType::Other] {
        assert_eq!(
            eligible_backdrop(BackdropInputs { device_type: Some(device_type), ..eligible_inputs(WindowBackdrop::Mica) }),
            Some(WindowBackdrop::Mica),
            "device type {device_type:?} should activate",
        );
    }
}

#[test]
fn dwm_backdrop_value_matches_microsoft_docs() {
    assert_eq!(dwm_backdrop_value(WindowBackdrop::None), 1);
    assert_eq!(dwm_backdrop_value(WindowBackdrop::Mica), 2);
    assert_eq!(dwm_backdrop_value(WindowBackdrop::Acrylic), 3);
    assert_eq!(dwm_backdrop_value(WindowBackdrop::MicaAlt), 4);
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
        };
        assert_eq!(dwm_backdrop_value(WindowBackdrop::None), DWMSBT_NONE);
        assert_eq!(dwm_backdrop_value(WindowBackdrop::Mica), DWMSBT_MAINWINDOW);
        assert_eq!(dwm_backdrop_value(WindowBackdrop::Acrylic), DWMSBT_TRANSIENTWINDOW);
        assert_eq!(dwm_backdrop_value(WindowBackdrop::MicaAlt), DWMSBT_TABBEDWINDOW);
    }
}

#[test]
fn needs_opaque_fallback_matrix() {
    // Non-overlay transparent window that requested an active backdrop which failed to activate.
    assert!(needs_opaque_fallback(false, true, WindowBackdrop::Mica, WindowBackdrop::None));
    assert!(needs_opaque_fallback(false, true, WindowBackdrop::MicaAlt, WindowBackdrop::None));
    assert!(needs_opaque_fallback(false, true, WindowBackdrop::Acrylic, WindowBackdrop::None));

    // Active backdrop: no fallback needed.
    assert!(!needs_opaque_fallback(false, true, WindowBackdrop::Mica, WindowBackdrop::Mica));
    // Default None request: never forces opaque fallback.
    assert!(!needs_opaque_fallback(false, true, WindowBackdrop::None, WindowBackdrop::None));
    // Opaque window already clears opaque.
    assert!(!needs_opaque_fallback(false, false, WindowBackdrop::Mica, WindowBackdrop::None));
    // Overlays stay transparent so pills/HUDs keep their shape.
    assert!(!needs_opaque_fallback(true, true, WindowBackdrop::Acrylic, WindowBackdrop::None));
}

#[test]
fn fake_seam_default_none_makes_zero_dwm_calls() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    let inputs = eligible_inputs(WindowBackdrop::None);

    // Initial sync, steady-state sync, and forced re-apply (show / maximize / theme) all do 0 calls.
    for (force, dark) in [(false, Some(true)), (false, Some(false)), (true, Some(true)), (true, None)] {
        let out = tracker.sync(0x100, inputs, false, force, dark, &mut seam);
        assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    }
    assert!(seam.backdrop_calls.is_empty(), "default None must make zero DWM backdrop calls");
    assert!(seam.dark_mode_calls.is_empty(), "default None must make zero DWM dark-mode calls");
    assert!(seam.nc_rendering_calls.is_empty(), "decorated default None must make zero DWM NC rendering calls");
}

#[test]
fn fake_seam_applies_switches_deduplicates_and_clears() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();

    let r1 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::Mica), false, false, Some(true), &mut seam);
    assert_eq!(r1, BackdropSync { active: WindowBackdrop::Mica, opaque_fallback: false });
    // Steady-state repeat makes zero redundant DWM calls.
    let r2 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::Mica), false, false, Some(true), &mut seam);
    assert_eq!(r2, BackdropSync { active: WindowBackdrop::Mica, opaque_fallback: false });
    // Switch Mica -> MicaAlt -> Acrylic -> None -> None (deduped).
    let r3 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::MicaAlt), false, false, Some(true), &mut seam);
    assert_eq!(r3, BackdropSync { active: WindowBackdrop::MicaAlt, opaque_fallback: false });
    let r4 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::Acrylic), false, false, Some(true), &mut seam);
    assert_eq!(r4, BackdropSync { active: WindowBackdrop::Acrylic, opaque_fallback: false });
    let r5 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::None), false, false, Some(true), &mut seam);
    assert_eq!(r5, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    let r6 = tracker.sync(0x42, eligible_inputs(WindowBackdrop::None), false, true, Some(false), &mut seam);
    assert_eq!(r6, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });

    assert_eq!(
        seam.backdrop_calls,
        vec![
            (0x42, DWMSBT_MAINWINDOW),
            (0x42, DWMSBT_TABBEDWINDOW),
            (0x42, DWMSBT_TRANSIENTWINDOW),
            (0x42, DWMSBT_NONE),
        ],
    );
    assert_eq!(seam.dark_mode_calls, vec![(0x42, true)]);
}

#[test]
fn fake_seam_dwm_error_reports_none_and_enables_opaque_fallback() {
    // Failure on first attempt from Untouched: reports None, sets opaque_fallback for window,
    // does not issue a redundant DWMSBT_NONE call.
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::failing(-2147024809); // E_INVALIDARG
    let out = tracker.sync(0x77, eligible_inputs(WindowBackdrop::Mica), false, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: true });
    assert_eq!(seam.backdrop_calls, vec![(0x77, DWMSBT_MAINWINDOW)]);

    // Overlay keeps opaque_fallback == false on DWM failure.
    let mut overlay_tracker = BackdropTracker::default();
    let mut overlay_seam = FakeSeam::failing(-2147024809);
    let out = overlay_tracker.sync(0x78, eligible_inputs(WindowBackdrop::Acrylic), true, false, Some(true), &mut overlay_seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });

    // Switching from an already-active backdrop when DWM fails clears via DWMSBT_NONE.
    let mut active_tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    assert_eq!(
        active_tracker.sync(0x79, eligible_inputs(WindowBackdrop::Mica), false, false, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    seam.next_backdrop_hr = -2147024809;
    let out = active_tracker.sync(0x79, eligible_inputs(WindowBackdrop::Acrylic), false, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: true });
    assert_eq!(
        seam.backdrop_calls,
        vec![(0x79, DWMSBT_MAINWINDOW), (0x79, DWMSBT_TRANSIENTWINDOW), (0x79, DWMSBT_NONE)],
    );
}

#[test]
fn fake_seam_reapplies_on_show_maximize_theme_and_recreate() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    let inputs = eligible_inputs(WindowBackdrop::Mica);

    // Initial creation.
    assert_eq!(tracker.sync(0x10, inputs, false, false, Some(true), &mut seam).active, WindowBackdrop::Mica);
    // Show / maximize-restore / theme flip all pass force_reapply = true.
    assert_eq!(tracker.sync(0x10, inputs, false, true, Some(true), &mut seam).active, WindowBackdrop::Mica);
    assert_eq!(tracker.sync(0x10, inputs, false, true, Some(false), &mut seam).active, WindowBackdrop::Mica);
    assert_eq!(seam.backdrop_calls.len(), 3);
    assert_eq!(seam.dark_mode_calls, vec![(0x10, true), (0x10, true), (0x10, false)]);

    // Recreated HWND gets a fresh tracker and applies cleanly again.
    let mut recreated = BackdropTracker::default();
    assert_eq!(recreated.sync(0x20, inputs, false, false, Some(false), &mut seam).active, WindowBackdrop::Mica);
    assert_eq!(seam.backdrop_calls.last(), Some(&(0x20, DWMSBT_MAINWINDOW)));
}

#[test]
fn fake_seam_device_loss_to_warp_clears_active_backdrop() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();

    assert_eq!(
        tracker.sync(0x55, eligible_inputs(WindowBackdrop::Mica), false, false, Some(true), &mut seam),
        BackdropSync { active: WindowBackdrop::Mica, opaque_fallback: false },
    );

    // Reattach fell back to software adapter (WARP).
    let warp_inputs = BackdropInputs {
        device_type: Some(DeviceType::Cpu),
        ..eligible_inputs(WindowBackdrop::Mica)
    };
    assert_eq!(
        tracker.sync(0x55, warp_inputs, false, true, Some(true), &mut seam),
        BackdropSync { active: WindowBackdrop::None, opaque_fallback: true },
    );
    assert_eq!(seam.backdrop_calls, vec![(0x55, DWMSBT_MAINWINDOW), (0x55, DWMSBT_NONE)]);
}

#[test]
fn wayland_blur_variant_is_ineligible_on_windows_and_supported_mask_excludes_blur() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    let blur_inputs = eligible_inputs(WindowBackdrop::Blur);
    assert_eq!(eligible_backdrop(blur_inputs), None);
    assert_eq!(dwm_backdrop_value(WindowBackdrop::Blur), DWMSBT_NONE);

    let out = tracker.sync(0x99, blur_inputs, false, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: true });
    assert!(seam.backdrop_calls.is_empty(), "WindowBackdrop::Blur must make zero DWM calls on Windows");
    assert!(seam.dark_mode_calls.is_empty());

    // Eligible Windows surface reports Mica/MicaAlt/Acrylic supported (even when None requested),
    // and never reports Blur supported.
    let mask = super::windows_supported_mask(eligible_inputs(WindowBackdrop::None));
    assert!(WindowBackdrop::None.is_supported_in(mask));
    assert!(WindowBackdrop::Mica.is_supported_in(mask));
    assert!(WindowBackdrop::MicaAlt.is_supported_in(mask));
    assert!(WindowBackdrop::Acrylic.is_supported_in(mask));
    assert!(!WindowBackdrop::Blur.is_supported_in(mask));

    // Opaque GPU window on Windows 11 DirectComposition reports OS capability so settings UIs can
    // offer backdrops before switching transparency, while activation remains gated on transparent.
    let opaque_gpu = BackdropInputs {
        transparent: false,
        alpha_mode: Some(rune_gpu::CompositeAlphaMode::Opaque),
        ..eligible_inputs(WindowBackdrop::Mica)
    };
    assert_eq!(super::windows_supported_mask(opaque_gpu), mask);
    assert!(!super::surface_supports_dwm(opaque_gpu));
    assert_eq!(eligible_backdrop(opaque_gpu), None);

    // Opaque CpuFirst window before GPU handover reports 0; transparent surface without
    // PreMultiplied alpha, WARP, DxgiFromHwnd, and older builds report 0.
    assert_eq!(super::windows_supported_mask(BackdropInputs { cpu_painter: true, ..opaque_gpu }), 0);
    assert_eq!(super::windows_supported_mask(BackdropInputs { alpha_mode: None, ..opaque_gpu }), 0);
    assert_eq!(
        super::windows_supported_mask(BackdropInputs {
            device_type: Some(rune_gpu::DeviceType::Cpu),
            ..opaque_gpu
        }),
        0,
    );
    assert_eq!(
        super::windows_supported_mask(BackdropInputs {
            swapchain: rune_gpu::Dx12SwapchainKind::DxgiFromHwnd,
            ..opaque_gpu
        }),
        0,
    );
    assert_eq!(
        super::windows_supported_mask(BackdropInputs {
            alpha_mode: Some(rune_gpu::CompositeAlphaMode::Opaque),
            ..blur_inputs
        }),
        0,
    );
    assert_eq!(super::windows_supported_mask(BackdropInputs { build: Some(22000), ..blur_inputs }), 0);
}

#[test]
fn dwm_nc_rendering_policy_values_match_microsoft_docs() {
    assert_eq!(DWMNCRP_USEWINDOWSTYLE, 0);
    assert_eq!(DWMNCRP_DISABLED, 1);
    assert_eq!(NcRenderingPolicy::UseWindowStyle.dwm_value(), 0);
    assert_eq!(NcRenderingPolicy::Disabled.dwm_value(), 1);
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Graphics::Dwm::{
            DWMNCRP_DISABLED as SYS_DISABLED,
            DWMNCRP_USEWINDOWSTYLE as SYS_USEWINDOWSTYLE,
            DWMWA_NCRENDERING_POLICY,
        };
        assert_eq!(DWMWA_NCRENDERING_POLICY, 2);
        assert_eq!(NcRenderingPolicy::UseWindowStyle.dwm_value(), SYS_USEWINDOWSTYLE);
        assert_eq!(NcRenderingPolicy::Disabled.dwm_value(), SYS_DISABLED);
    }
}

#[test]
fn nc_rendering_policy_selects_disabled_only_for_plain_transparent_borderless_windows() {
    let transparent_borderless = NcRenderingInputs {
        transparent: true,
        borderless: true,
        own_frame: false,
        undecorated_shadow: false,
        requested_backdrop: WindowBackdrop::None,
        active_backdrop: WindowBackdrop::None,
        cpu_painter: false,
    };
    assert_eq!(nc_rendering_policy(transparent_borderless), NcRenderingPolicy::Disabled);

    // Opaque borderless keeps native style behavior.
    assert_eq!(
        nc_rendering_policy(NcRenderingInputs { transparent: false, ..transparent_borderless }),
        NcRenderingPolicy::UseWindowStyle,
    );

    // Decorated windows (opaque and transparent) never lose native titlebar/shadow/corners.
    assert_eq!(
        nc_rendering_policy(NcRenderingInputs { borderless: false, transparent: false, ..transparent_borderless }),
        NcRenderingPolicy::UseWindowStyle,
    );
    assert_eq!(
        nc_rendering_policy(NcRenderingInputs { borderless: false, ..transparent_borderless }),
        NcRenderingPolicy::UseWindowStyle,
    );

    // Own-frame (App::titlebar / CustomFrame) windows preserve native shadow and corners,
    // whether opaque or transparent and with or without undecorated_shadow.
    for (transparent, borderless, undecorated_shadow) in [
        (false, false, false),
        (false, false, true),
        (true, false, true),
        (true, true, true),
        (true, true, false),
    ] {
        assert_eq!(
            nc_rendering_policy(NcRenderingInputs {
                transparent,
                borderless,
                own_frame: true,
                undecorated_shadow,
                ..transparent_borderless
            }),
            NcRenderingPolicy::UseWindowStyle,
            "own_frame must keep UseWindowStyle (transparent={transparent}, borderless={borderless}, shadow={undecorated_shadow})",
        );
    }

    // Opt-in undecorated drop shadow requires DWM non-client rendering.
    assert_eq!(
        nc_rendering_policy(NcRenderingInputs { undecorated_shadow: true, ..transparent_borderless }),
        NcRenderingPolicy::UseWindowStyle,
    );

    // Whole-window backdrops (Acrylic, Mica, MicaAlt, and Wayland Blur fallback) keep DWM NC policy.
    let all_backdrops = [
        WindowBackdrop::None,
        WindowBackdrop::Mica,
        WindowBackdrop::MicaAlt,
        WindowBackdrop::Acrylic,
        WindowBackdrop::Blur,
    ];
    for backdrop in [
        WindowBackdrop::Mica,
        WindowBackdrop::MicaAlt,
        WindowBackdrop::Acrylic,
        WindowBackdrop::Blur,
    ] {
        assert_eq!(
            nc_rendering_policy(NcRenderingInputs { requested_backdrop: backdrop, ..transparent_borderless }),
            NcRenderingPolicy::UseWindowStyle,
            "requested {backdrop:?} must keep UseWindowStyle",
        );
        assert_eq!(
            nc_rendering_policy(NcRenderingInputs {
                requested_backdrop: backdrop,
                active_backdrop: backdrop,
                ..transparent_borderless
            }),
            NcRenderingPolicy::UseWindowStyle,
            "active {backdrop:?} must keep UseWindowStyle",
        );
        assert_eq!(
            nc_rendering_policy(NcRenderingInputs { active_backdrop: backdrop, ..transparent_borderless }),
            NcRenderingPolicy::UseWindowStyle,
            "clearing {backdrop:?} must keep UseWindowStyle until backdrop is cleared",
        );
    }

    // CPU-painted windows / layered CPU overlays never disable DWM NC rendering.
    assert_eq!(
        nc_rendering_policy(NcRenderingInputs { cpu_painter: true, ..transparent_borderless }),
        NcRenderingPolicy::UseWindowStyle,
    );

    // Exhaustive cross-product: exactly one combination returns Disabled.
    let mut disabled_count = 0usize;
    for transparent in [false, true] {
        for borderless in [false, true] {
            for own_frame in [false, true] {
                for undecorated_shadow in [false, true] {
                    for requested_backdrop in all_backdrops {
                        for active_backdrop in all_backdrops {
                            for cpu_painter in [false, true] {
                                let inputs = NcRenderingInputs {
                                    transparent,
                                    borderless,
                                    own_frame,
                                    undecorated_shadow,
                                    requested_backdrop,
                                    active_backdrop,
                                    cpu_painter,
                                };
                                let got = nc_rendering_policy(inputs);
                                let want = if inputs == transparent_borderless {
                                    disabled_count += 1;
                                    NcRenderingPolicy::Disabled
                                } else {
                                    NcRenderingPolicy::UseWindowStyle
                                };
                                assert_eq!(got, want, "mismatch for {inputs:?}");
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(disabled_count, 1);
}

#[test]
fn fake_seam_transparent_borderless_disables_dedupes_reapplies_and_restores_in_order() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    let borderless = WindowFrameFlags {
        borderless: true,
        own_frame: false,
        undecorated_shadow: false,
        is_overlay: false,
    };

    // Initial sync disables NC rendering once without touching backdrop or dark mode.
    let out = tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), borderless, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    // Steady-state repeat is deduplicated (zero DWM calls).
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), borderless, false, Some(true), &mut seam),
        BackdropSync { active: WindowBackdrop::None, opaque_fallback: false },
    );
    // Forced reapply (show / maximize / theme) re-emits DWMNCRP_DISABLED.
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), borderless, true, Some(false), &mut seam),
        BackdropSync { active: WindowBackdrop::None, opaque_fallback: false },
    );

    assert_eq!(
        seam.events,
        vec![
            DwmCall::NcRendering(0x101, DWMNCRP_DISABLED),
            DwmCall::NcRendering(0x101, DWMNCRP_DISABLED),
        ],
    );
    seam.events.clear();

    // Enabling Acrylic restores DWMNCRP_USEWINDOWSTYLE *before* dark mode and system backdrop.
    let out = tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::Acrylic), borderless, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::Acrylic, opaque_fallback: false });
    assert_eq!(
        seam.events,
        vec![
            DwmCall::NcRendering(0x101, DWMNCRP_USEWINDOWSTYLE),
            DwmCall::DarkMode(0x101, true),
            DwmCall::Backdrop(0x101, DWMSBT_TRANSIENTWINDOW),
        ],
    );
    seam.events.clear();

    // Switching Acrylic -> Mica -> MicaAlt emits no extra NC policy calls.
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::Mica), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::MicaAlt), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::MicaAlt,
    );
    assert_eq!(
        seam.events,
        vec![
            DwmCall::Backdrop(0x101, DWMSBT_MAINWINDOW),
            DwmCall::Backdrop(0x101, DWMSBT_TABBEDWINDOW),
        ],
    );
    seam.events.clear();

    // Clearing backdrop back to None writes DWMSBT_NONE *before* DWMNCRP_DISABLED.
    let out = tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), borderless, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    assert_eq!(
        seam.events,
        vec![
            DwmCall::Backdrop(0x101, DWMSBT_NONE),
            DwmCall::NcRendering(0x101, DWMNCRP_DISABLED),
        ],
    );
    seam.events.clear();

    // Enabling undecorated_shadow restores DWMNCRP_USEWINDOWSTYLE once (steady-state and force are no-ops).
    let shadowed = WindowFrameFlags { undecorated_shadow: true, ..borderless };
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), shadowed, false, Some(true), &mut seam),
        BackdropSync { active: WindowBackdrop::None, opaque_fallback: false },
    );
    assert_eq!(
        tracker.sync_with_frame(0x101, eligible_inputs(WindowBackdrop::None), shadowed, true, Some(true), &mut seam),
        BackdropSync { active: WindowBackdrop::None, opaque_fallback: false },
    );
    assert_eq!(seam.events, vec![DwmCall::NcRendering(0x101, DWMNCRP_USEWINDOWSTYLE)]);
}

#[test]
fn fake_seam_non_qualifying_windows_make_zero_nc_rendering_calls() {
    let cases = [
        ("decorated opaque", BackdropInputs { transparent: false, ..eligible_inputs(WindowBackdrop::None) }, WindowFrameFlags::default(), WindowBackdrop::None),
        ("decorated transparent", eligible_inputs(WindowBackdrop::None), WindowFrameFlags::default(), WindowBackdrop::None),
        ("opaque borderless", BackdropInputs { transparent: false, ..eligible_inputs(WindowBackdrop::None) }, WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::None),
        ("own-frame opaque", BackdropInputs { transparent: false, ..eligible_inputs(WindowBackdrop::None) }, WindowFrameFlags { own_frame: true, ..Default::default() }, WindowBackdrop::None),
        ("own-frame shadowed", eligible_inputs(WindowBackdrop::None), WindowFrameFlags { borderless: true, own_frame: true, undecorated_shadow: true, is_overlay: false }, WindowBackdrop::None),
        ("borderless shadowed", eligible_inputs(WindowBackdrop::None), WindowFrameFlags { borderless: true, undecorated_shadow: true, ..Default::default() }, WindowBackdrop::None),
        ("borderless Mica", eligible_inputs(WindowBackdrop::Mica), WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::Mica),
        ("borderless MicaAlt", eligible_inputs(WindowBackdrop::MicaAlt), WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::MicaAlt),
        ("borderless Acrylic", eligible_inputs(WindowBackdrop::Acrylic), WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::Acrylic),
        ("borderless Blur fallback", eligible_inputs(WindowBackdrop::Blur), WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::None),
        ("borderless CPU painter", BackdropInputs { cpu_painter: true, ..eligible_inputs(WindowBackdrop::None) }, WindowFrameFlags { borderless: true, ..Default::default() }, WindowBackdrop::None),
    ];

    for (label, inputs, frame, want_active) in cases {
        let mut tracker = BackdropTracker::default();
        let mut seam = FakeSeam::default();
        for force in [false, true] {
            let out = tracker.sync_with_frame(0x202, inputs, frame, force, Some(true), &mut seam);
            assert_eq!(out.active, want_active, "{label} active backdrop mismatch");
        }
        assert!(
            seam.nc_rendering_calls.is_empty(),
            "{label} must make zero DWMWA_NCRENDERING_POLICY calls, got {:?}",
            seam.nc_rendering_calls,
        );
    }
}

#[test]
fn fake_seam_gpu_overlay_disables_and_restores_nc_rendering() {
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();

    // GPU overlay with WindowBackdrop::None disables DWM non-client rendering.
    let out = tracker.sync(0x303, eligible_inputs(WindowBackdrop::None), true, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    assert_eq!(seam.events, vec![DwmCall::NcRendering(0x303, DWMNCRP_DISABLED)]);
    seam.events.clear();

    // Enabling Mica restores UseWindowStyle before setting backdrop; clearing reverses the order.
    let out = tracker.sync(0x303, eligible_inputs(WindowBackdrop::Mica), true, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::Mica, opaque_fallback: false });
    assert_eq!(
        seam.events,
        vec![
            DwmCall::NcRendering(0x303, DWMNCRP_USEWINDOWSTYLE),
            DwmCall::DarkMode(0x303, true),
            DwmCall::Backdrop(0x303, DWMSBT_MAINWINDOW),
        ],
    );
    seam.events.clear();

    let out = tracker.sync(0x303, eligible_inputs(WindowBackdrop::None), true, false, Some(true), &mut seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    assert_eq!(
        seam.events,
        vec![
            DwmCall::Backdrop(0x303, DWMSBT_NONE),
            DwmCall::NcRendering(0x303, DWMNCRP_DISABLED),
        ],
    );

    // Works on Windows 10 and WARP DirectComposition too (DWMWA_NCRENDERING_POLICY is Vista+).
    let mut win10_tracker = BackdropTracker::default();
    let mut win10_seam = FakeSeam::default();
    let win10_warp = BackdropInputs {
        build: Some(19045),
        device_type: Some(DeviceType::Cpu),
        ..eligible_inputs(WindowBackdrop::None)
    };
    let out = win10_tracker.sync(0x304, win10_warp, true, false, Some(true), &mut win10_seam);
    assert_eq!(out, BackdropSync { active: WindowBackdrop::None, opaque_fallback: false });
    assert_eq!(win10_seam.nc_rendering_calls, vec![(0x304, DWMNCRP_DISABLED)]);
}

#[test]
fn fake_seam_nc_rendering_failure_does_not_latch_or_double_call() {
    let borderless = WindowFrameFlags { borderless: true, ..Default::default() };

    // Failing initial disable leaves state Untouched so later Mica emits no spurious restore.
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam { next_nc_hr: -2147467259, ..Default::default() }; // E_FAIL
    assert_eq!(
        tracker.sync_with_frame(0x404, eligible_inputs(WindowBackdrop::None), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::None,
    );
    assert_eq!(seam.nc_rendering_calls, vec![(0x404, DWMNCRP_DISABLED)]);
    assert_eq!(
        tracker.sync_with_frame(0x404, eligible_inputs(WindowBackdrop::Mica), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    assert_eq!(seam.nc_rendering_calls, vec![(0x404, DWMNCRP_DISABLED)]);

    // Succeeding initial disable, then failing restore on None -> Mica calls restore once (not twice)
    // and retries cleanly on the following sync once DWM returns S_OK.
    let mut tracker = BackdropTracker::default();
    let mut seam = FakeSeam::default();
    assert_eq!(
        tracker.sync_with_frame(0x405, eligible_inputs(WindowBackdrop::None), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::None,
    );
    seam.nc_rendering_calls.clear();
    seam.next_nc_hr = -2147467259; // E_FAIL
    assert_eq!(
        tracker.sync_with_frame(0x405, eligible_inputs(WindowBackdrop::Mica), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    assert_eq!(seam.nc_rendering_calls, vec![(0x405, DWMNCRP_USEWINDOWSTYLE)]);
    seam.next_nc_hr = 0;
    assert_eq!(
        tracker.sync_with_frame(0x405, eligible_inputs(WindowBackdrop::Mica), borderless, false, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    assert_eq!(
        seam.nc_rendering_calls,
        vec![(0x405, DWMNCRP_USEWINDOWSTYLE), (0x405, DWMNCRP_USEWINDOWSTYLE)],
    );
    // Once restored, further syncs emit no more NC calls.
    assert_eq!(
        tracker.sync_with_frame(0x405, eligible_inputs(WindowBackdrop::Mica), borderless, true, Some(true), &mut seam).active,
        WindowBackdrop::Mica,
    );
    assert_eq!(seam.nc_rendering_calls.len(), 2);
}
