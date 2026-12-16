
use std::collections::VecDeque;
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use super::{Redraw, RedrawEffect, RedrawEvent};
use super::{
    ALLOW_NO_VSYNC, WideColorBlend, effective_frame_latency, pacing_for_present_mode, present_mode,
    present_mode_tracks_fifo_drain, present_mode_with, present_mode_with_latency,
    surface_config_from_caps,
};

#[test]
fn desktop_platforms_allow_no_vsync_opt_out() {
    let expected_desktop = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android")),
    ));
    assert_eq!(
        ALLOW_NO_VSYNC, expected_desktop,
        "ALLOW_NO_VSYNC must be true on macOS, Windows, and desktop Unix/Linux and false on mobile",
    );
    // On desktop hosts (macOS, Windows, Linux), surface configuration passes `ALLOW_NO_VSYNC`
    // so `vsync = false` selects `AutoNoVsync` regardless of surface capabilities or Wayland
    // frame-callback pacing (`wgpu` resolves `AutoNoVsync` via Immediate -> Mailbox -> Fifo).
    if expected_desktop {
        use rune_gpu::PresentMode::{AutoNoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};
        for modes in [
            &[Fifo, Immediate][..],
            &[Mailbox, Fifo][..],
            &[Immediate, Mailbox, Fifo, FifoRelaxed][..],
            &[Fifo][..],
            &[][..],
        ] {
            assert_eq!(
                present_mode_with(modes, false, false, ALLOW_NO_VSYNC),
                AutoNoVsync,
                "desktop unpaced surface (Windows/X11/macOS) with vsync=false must choose AutoNoVsync (modes={modes:?})",
            );
            assert_eq!(
                present_mode_with(modes, true, false, ALLOW_NO_VSYNC),
                AutoNoVsync,
                "desktop frame-callback-paced surface (Wayland) with vsync=false must choose AutoNoVsync (modes={modes:?})",
            );
        }
    }
}

#[test]
fn vsync_opt_out_selects_auto_no_vsync_only_when_allowed() {
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let mode_sets: &[&[rune_gpu::PresentMode]] = &[
        &[Fifo, Immediate],
        &[Mailbox, Fifo],
        &[Immediate, Mailbox, Fifo, FifoRelaxed],
        &[Fifo],
        &[],
    ];

    for &modes in mode_sets {
        // Default (`vsync = true`) stays 100% unchanged on every platform.
        for allow_no_vsync in [true, false] {
            for frame_callback_paced in [false, true] {
                assert_eq!(
                    present_mode_with(modes, frame_callback_paced, true, allow_no_vsync),
                    present_mode(modes, frame_callback_paced),
                    "default vsync=true must preserve existing policy (modes={modes:?}, paced={frame_callback_paced}, allow={allow_no_vsync})",
                );
            }
        }

        // Desktop platforms (`allow_no_vsync = true`: macOS, Windows, Linux/BSD):
        // `vsync = false` selects `AutoNoVsync` (resolving Immediate -> Mailbox -> Fifo).
        assert_eq!(present_mode_with(modes, false, false, true), AutoNoVsync, "modes={modes:?}");
        assert_eq!(present_mode_with(modes, true, false, true), AutoNoVsync, "modes={modes:?}");

        // Mobile platforms (`allow_no_vsync = false`: iOS, Android):
        // `vsync = false` is ignored and keeps the default policy.
        assert_eq!(
            present_mode_with(modes, false, false, false),
            AutoVsync,
            "iOS/Android ignore vsync(false) (modes={modes:?})",
        );
        let paced_expected = if modes.contains(&Mailbox) { Mailbox } else { AutoVsync };
        assert_eq!(
            present_mode_with(modes, true, false, false),
            paced_expected,
            "paced mobile surface keeps Mailbox/AutoVsync when vsync(false) is ignored (modes={modes:?})",
        );
    }
}

#[test]
fn pacing_for_present_mode_reports_idle_when_still_and_unpaced_for_no_vsync() {
    use crate::Pacing;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    for mode in [AutoNoVsync, Immediate, AutoVsync, Mailbox, Fifo, FifoRelaxed] {
        assert_eq!(
            pacing_for_present_mode(false, mode),
            Pacing::Idle,
            "idle surface must always report Pacing::Idle even for {mode:?}",
        );
    }

    assert_eq!(pacing_for_present_mode(true, AutoNoVsync), Pacing::Unpaced);
    assert_eq!(pacing_for_present_mode(true, Immediate), Pacing::Unpaced);
    assert_eq!(pacing_for_present_mode(true, AutoVsync), Pacing::Vsync);
    assert_eq!(pacing_for_present_mode(true, Mailbox), Pacing::Vsync);
    assert_eq!(pacing_for_present_mode(true, Fifo), Pacing::Vsync);
    assert_eq!(pacing_for_present_mode(true, FifoRelaxed), Pacing::Vsync);
}

#[test]
fn frame_callback_paced_wayland_prefers_mailbox_when_offered() {
    use rune_gpu::PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    assert_eq!(present_mode(&[Mailbox, Fifo], true), Mailbox);
    assert_eq!(present_mode(&[Fifo, Mailbox], true), Mailbox);
    assert_eq!(present_mode(&[Immediate, Mailbox, Fifo, FifoRelaxed], true), Mailbox);

    // Without Mailbox, never pick Immediate (tearing) or FifoRelaxed; keep AutoVsync.
    assert_eq!(present_mode(&[Fifo], true), AutoVsync);
    assert_eq!(present_mode(&[Fifo, Immediate], true), AutoVsync);
    assert_eq!(present_mode(&[FifoRelaxed, Fifo], true), AutoVsync);
    assert_eq!(present_mode(&[], true), AutoVsync);
}

#[test]
fn unpaced_surfaces_keep_auto_vsync_even_when_mailbox_is_offered() {
    use rune_gpu::PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    // X11, Windows, macOS, window/XWayland overlays, and embedded views rely on AutoVsync.
    assert_eq!(present_mode(&[Mailbox, Fifo], false), AutoVsync);
    assert_eq!(present_mode(&[Immediate, Mailbox, Fifo, FifoRelaxed], false), AutoVsync);
    assert_eq!(present_mode(&[Fifo], false), AutoVsync);
    assert_eq!(present_mode(&[], false), AutoVsync);
}

#[test]
fn frame_callback_paced_wayland_frame_latency_one_prefers_fifo_over_mailbox() {
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    // Default unset latency (2) keeps Mailbox on Wayland frame-callback-paced surfaces.
    for modes in [
        &[Mailbox, Fifo][..],
        &[Fifo, Mailbox][..],
        &[Immediate, Mailbox, Fifo, FifoRelaxed][..],
    ] {
        assert_eq!(present_mode_with_latency(modes, true, true, true, 2), Mailbox);
        // Explicit `.frame_latency(1)` pairs with Fifo so Vulkan drivers do not allocate 3+
        // swapchain images under Mailbox.
        assert_eq!(present_mode_with_latency(modes, true, true, true, 1), Fifo);
        assert_eq!(present_mode_with_latency(modes, true, true, true, 0), Fifo);
        // Explicit `vsync(false)` on desktop still picks AutoNoVsync even with frame_latency(1).
        assert_eq!(present_mode_with_latency(modes, true, false, true, 1), AutoNoVsync);
        // Unpaced surfaces (X11, Windows, macOS, window/XWayland overlays) keep AutoVsync.
        assert_eq!(present_mode_with_latency(modes, false, true, true, 1), AutoVsync);
        assert_eq!(present_mode_with_latency(modes, false, true, true, 2), AutoVsync);
    }

    // Fifo-only surface picks Fifo for frame_latency(1), and missing Fifo falls back to AutoVsync
    // without ever selecting Mailbox.
    assert_eq!(present_mode_with_latency(&[Fifo], true, true, true, 1), Fifo);
    assert_eq!(present_mode_with_latency(&[Mailbox], true, true, true, 1), AutoVsync);
    assert_eq!(present_mode_with_latency(&[], true, true, true, 1), AutoVsync);
}

#[test]
fn wayland_vulkan_surface_config_honours_explicit_frame_latency_one_and_preserves_default() {
    use rune_gpu::PresentMode::{AutoVsync, Fifo, Mailbox};
    use rune_gpu::TextureFormat as F;

    let caps = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8UnormSrgb,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8Unorm,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
        ],
        present_modes: vec![Mailbox, Fifo],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
    };

    // Unset (default) on Linux/Wayland Vulkan: keeps desired_maximum_frame_latency = 2 and Mailbox.
    let default_latency = effective_frame_latency(None, true, 2, None);
    assert_eq!(default_latency, 2);
    let default_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Vulkan,
        (1920, 1080),
        true,
        true,
        false,
        WideColorBlend::Linear,
        true,
        default_latency,
    )
    .expect("default Wayland Vulkan config");
    assert_eq!(default_cfg.desired_maximum_frame_latency, 2);
    assert_eq!(default_cfg.present_mode, Mailbox);

    // Explicit `.frame_latency(1)` on Wayland Vulkan: configures latency 1 and Fifo.
    let low_latency = effective_frame_latency(Some(1), true, 2, None);
    assert_eq!(low_latency, 1);
    let low_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Vulkan,
        (1920, 1080),
        true,
        true,
        false,
        WideColorBlend::Linear,
        true,
        low_latency,
    )
    .expect("frame_latency(1) Wayland Vulkan config");
    assert_eq!(low_cfg.desired_maximum_frame_latency, 1);
    assert_eq!(low_cfg.present_mode, Fifo);

    // Explicit `.frame_latency(2)` on Wayland Vulkan keeps latency 2 and Mailbox.
    let explicit_two = effective_frame_latency(Some(2), true, 2, None);
    let two_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Vulkan,
        (1920, 1080),
        true,
        true,
        false,
        WideColorBlend::Linear,
        true,
        explicit_two,
    )
    .expect("frame_latency(2) Wayland Vulkan config");
    assert_eq!(two_cfg.desired_maximum_frame_latency, 2);
    assert_eq!(two_cfg.present_mode, Mailbox);

    // Non-frame-callback-paced Linux surface (X11/XWayland) with `.frame_latency(1)` keeps
    // AutoVsync with desired_maximum_frame_latency = 1.
    let x11_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Vulkan,
        (1920, 1080),
        true,
        false,
        false,
        WideColorBlend::Linear,
        true,
        low_latency,
    )
    .expect("frame_latency(1) X11 Vulkan config");
    assert_eq!(x11_cfg.desired_maximum_frame_latency, 1);
    assert_eq!(x11_cfg.present_mode, AutoVsync);
}

#[test]
fn windows_dx12_surface_config_defaults_to_latency_two_and_honours_opt_in_one() {
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, Immediate};
    use rune_gpu::TextureFormat as F;

    let caps = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8UnormSrgb,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8Unorm,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
        ],
        present_modes: vec![Fifo, Immediate],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
    };

    // Unset (default) on Windows DX12: latency 2 (BufferCount = 3 in wgpu-hal) and AutoVsync.
    let default_latency = effective_frame_latency(None, true, super::FRAME_LATENCY, None);
    assert_eq!(default_latency, 2);
    let default_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Dx12,
        (1920, 1080),
        true,
        false,
        false,
        WideColorBlend::Linear,
        true,
        default_latency,
    )
    .expect("default Windows DX12 config");
    assert_eq!(default_cfg.desired_maximum_frame_latency, 2);
    assert_eq!(default_cfg.present_mode, AutoVsync);

    // Explicit `.frame_latency(1)` on Windows DX12: latency 1 (BufferCount = 2) and AutoVsync.
    let opt_in_one = effective_frame_latency(Some(1), true, super::FRAME_LATENCY, None);
    assert_eq!(opt_in_one, 1);
    let one_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Dx12,
        (1920, 1080),
        true,
        false,
        false,
        WideColorBlend::Linear,
        true,
        opt_in_one,
    )
    .expect("frame_latency(1) Windows DX12 config");
    assert_eq!(one_cfg.desired_maximum_frame_latency, 1);
    assert_eq!(one_cfg.present_mode, AutoVsync);

    // Explicit `vsync(false)` keeps AutoNoVsync alongside the requested latency on desktop hosts.
    let no_vsync_cfg = surface_config_from_caps(
        &caps,
        rune_gpu::Backend::Dx12,
        (1920, 1080),
        true,
        false,
        false,
        WideColorBlend::Linear,
        false,
        default_latency,
    )
    .expect("vsync(false) Windows DX12 config");
    assert_eq!(no_vsync_cfg.desired_maximum_frame_latency, 2);
    if ALLOW_NO_VSYNC {
        assert_eq!(no_vsync_cfg.present_mode, AutoNoVsync);
    }

    #[cfg(target_os = "windows")]
    {
        assert_eq!(super::FRAME_LATENCY, 2);
        assert!(super::ALLOW_FRAME_LATENCY);
        assert_eq!(super::frame_latency(None), 2);
        assert_eq!(super::frame_latency(Some(1)), 1);
        assert_eq!(super::frame_latency(Some(2)), 2);
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn wayland_animation_redraw_loop_rearms_each_frame_without_dropping() {
    let t0 = crate::time::now();
    let mut redraw = Redraw::Idle;

    // Opening/closing fade starts: first redraw requested.
    let (next, effect) = redraw.step(RedrawEvent::Ask(t0));
    assert_eq!(effect, RedrawEffect::Request);
    redraw = next;

    // Across multiple animated frames, asking for the next frame while painting defers
    // `Window::request_redraw()` to `TurnEnds` so every commit arms the next Wayland frame.
    for frame in 0..5u64 {
        let now = t0 + Duration::from_millis(frame * 16);
        let (next, effect) = redraw.step(RedrawEvent::Paint);
        assert_eq!(effect, RedrawEffect::None);
        let (next, effect) = next.step(RedrawEvent::Ask(now));
        assert_eq!(effect, RedrawEffect::None);
        let (next, effect) = next.step(RedrawEvent::Painted);
        assert_eq!(effect, RedrawEffect::None);
        let (next, effect) = next.step(RedrawEvent::TurnEnds { now, paints: false });
        assert_eq!(effect, RedrawEffect::Request, "frame {frame} must re-arm redraw at turn end");
        redraw = next;
    }

    // Final settling frame does not ask again: returns to Idle.
    let (next, effect) = redraw.step(RedrawEvent::Paint);
    assert_eq!(effect, RedrawEffect::None);
    let (next, effect) = next.step(RedrawEvent::Painted);
    assert_eq!(effect, RedrawEffect::None);
    let (next, effect) = next.step(RedrawEvent::TurnEnds {
        now: t0 + Duration::from_millis(96),
        paints: false,
    });
    assert_eq!(effect, RedrawEffect::None);
    assert_eq!(next, Redraw::Idle);
}

#[test]
fn present_mode_tracks_fifo_drain_accepts_fifo_and_auto_vsync_only() {
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let all_modes = [Fifo, AutoVsync, Immediate, Mailbox, AutoNoVsync, FifoRelaxed];
    for mode in all_modes {
        let expected = match mode {
            Fifo | AutoVsync => true,
            Immediate | Mailbox | AutoNoVsync | FifoRelaxed => false,
        };
        assert_eq!(
            present_mode_tracks_fifo_drain(mode),
            expected,
            "unexpected PresentDrain eligibility for {mode:?}",
        );
    }

    // Default macOS Metal config (`&[Fifo, Immediate]`, `vsync = true`) keeps `AutoVsync` on
    // `SurfaceConfiguration` after `wgpu` resolves it to `Fifo` inside `configure`.
    let macos_default = present_mode_with(&[Fifo, Immediate], false, true, true);
    assert_eq!(macos_default, AutoVsync);
    assert!(present_mode_tracks_fifo_drain(macos_default));

    // `App::vsync(false)` on desktop selects `AutoNoVsync`, which disables display sync.
    let macos_no_vsync = present_mode_with(&[Fifo, Immediate], false, false, true);
    assert_eq!(macos_no_vsync, AutoNoVsync);
    assert!(!present_mode_tracks_fifo_drain(macos_no_vsync));

    // Frame-callback-paced Wayland `Mailbox` replaces queued frames rather than queueing FIFO.
    let wayland_mailbox = present_mode_with(&[Mailbox, Fifo], true, true, true);
    assert_eq!(wayland_mailbox, Mailbox);
    assert!(!present_mode_tracks_fifo_drain(wayland_mailbox));
}

#[test]
fn present_drain_arms_and_drains_for_auto_vsync_and_fifo_only() {
    use crate::platform::display_link_machine::{DisplayLinkCore, Opportunity};
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    const PERIOD_60: Duration = Duration::from_nanos(1_000_000_000 / 60);
    const JITTER: Duration = Duration::from_micros(100);
    const LEAD: u64 = 2;
    const FRAME_LATENCY: u64 = 2;

    let run = |mode: rune_gpu::PresentMode| -> (u64, Duration) {
        let t0 = crate::time::now();
        let vsync_at = |idx: u64| t0 + Duration::from_nanos(PERIOD_60.as_nanos() as u64 * idx);
        let mut core = DisplayLinkCore::new(PERIOD_60);
        assert!(!core.start().is_empty(), "DisplayLinkCore must emit start effect");

        let mut next_seq = 1u64;
        let mut last_claimed_vsync = 0u64;
        let mut queue: VecDeque<(u64, crate::time::Instant, u64)> = VecDeque::new();
        let mut skips = 0u64;
        let mut last_lag = Duration::ZERO;

        for k in 1..=60u64 {
            while let Some(&(seq, target, show_vsync)) = queue.front() {
                if show_vsync > k {
                    break;
                }
                assert!(queue.pop_front().is_some());
                let shown = vsync_at(show_vsync) + JITTER;
                last_lag = shown.saturating_duration_since(target);
                core.note_presented(seq, Some(shown));
            }
            let now = vsync_at(k);
            let target_vsync = k + LEAD;
            let target = vsync_at(target_vsync);
            match core.claim(Some(target), now) {
                Opportunity::Tick(claimed) => {
                    assert_eq!(claimed, target);
                    let extra_depth = if k == 10 { FRAME_LATENCY } else { 0 };
                    let cpu_work = Duration::from_millis(1);
                    let seq = next_seq;
                    next_seq += 1;
                    let earliest = target_vsync + extra_depth;
                    let show_vsync = earliest
                        .max(last_claimed_vsync + 1)
                        .min(target_vsync + FRAME_LATENCY + extra_depth);
                    last_claimed_vsync = show_vsync;
                    queue.push_back((seq, target, show_vsync));
                    core.presented(now + cpu_work);
                    if present_mode_tracks_fifo_drain(mode) {
                        core.note_submitted(seq, target, cpu_work);
                    }
                }
                Opportunity::Wait => skips += 1,
                other => panic!("unexpected opportunity at tick {k} for {mode:?}: {other:?}"),
            }
        }
        (skips, last_lag)
    };

    for mode in [AutoVsync, Fifo] {
        let (skips, final_lag) = run(mode);
        assert_eq!(
            skips, FRAME_LATENCY,
            "{mode:?} must arm PresentDrain and drain frame_latency({FRAME_LATENCY}) backlog",
        );
        assert!(
            final_lag < Duration::from_millis(1),
            "{mode:?} must return to steady ~0 ms lag after draining (got {final_lag:?})",
        );
    }

    for mode in [Immediate, Mailbox, AutoNoVsync, FifoRelaxed] {
        let (skips, _) = run(mode);
        assert_eq!(
            skips, 0,
            "{mode:?} must stay excluded from PresentDrain and never skip ticks",
        );
    }
}

#[test]
fn env_present_mode_parser_recognizes_spellings_and_warns_on_invalid() {
    use super::policy::{parse_present_mode_env, parse_present_mode_env_with_warn, parse_vsync_env};
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let cases = [
        ("auto_vsync", AutoVsync),
        ("autovsync", AutoVsync),
        ("auto-vsync", AutoVsync),
        ("  AUTO_VSYNC ", AutoVsync),
        ("AutoVsync", AutoVsync),
        ("auto_no_vsync", AutoNoVsync),
        ("autonovsync", AutoNoVsync),
        ("auto-no-vsync", AutoNoVsync),
        ("AUTO-NO-VSYNC", AutoNoVsync),
        ("fifo", Fifo),
        ("FIFO", Fifo),
        ("fifo_relaxed", FifoRelaxed),
        ("fiforelaxed", FifoRelaxed),
        ("fifo-relaxed", FifoRelaxed),
        ("adaptive", FifoRelaxed),
        ("  ADAPTIVE\t", FifoRelaxed),
        ("mailbox", Mailbox),
        ("Mailbox", Mailbox),
        ("immediate", Immediate),
        ("IMMEDIATE", Immediate),
    ];
    for (raw, expected) in cases {
        assert_eq!(parse_present_mode_env(raw), Ok(Some(expected)), "raw={raw:?}");
        let mut warned = false;
        assert_eq!(
            parse_present_mode_env_with_warn(raw, |_| warned = true),
            Some(expected),
            "valid spelling {raw:?} must not warn"
        );
        assert!(!warned, "valid spelling {raw:?} must not trigger warning");
    }

    // Empty / whitespace-only values are silently ignored without warning.
    for empty in ["", "   ", "\t\n"] {
        assert_eq!(parse_present_mode_env(empty), Ok(None), "empty={empty:?}");
        let mut warned = false;
        assert_eq!(parse_present_mode_env_with_warn(empty, |_| warned = true), None);
        assert!(!warned, "empty value {empty:?} must not warn");
    }

    // Unrecognized non-empty values return Err / None and invoke the warning hook with trimmed text.
    for bad in ["bogus", "  vsync  ", "---", "_fifo_", "triple_buffer"] {
        assert_eq!(parse_present_mode_env(bad), Err(()), "bad={bad:?}");
        let mut seen = None;
        let parsed = parse_present_mode_env_with_warn(bad, |raw| seen = Some(raw.to_owned()));
        assert_eq!(parsed, None, "unrecognized value {bad:?} must return None");
        assert_eq!(seen.as_deref(), Some(bad.trim()), "warning must report trimmed invalid value");
    }

    // RUNE_VSYNC spellings.
    for off in ["0", "false", "FALSE", "off", "Off", "no", "  NO "] {
        assert_eq!(parse_vsync_env(off), Some(false), "off={off:?}");
    }
    for on in ["1", "true", "TRUE", "on", "On", "yes", "  YeS "] {
        assert_eq!(parse_vsync_env(on), Some(true), "on={on:?}");
    }
    for ignored in ["", "   ", "2", "maybe", "auto", "mailbox"] {
        assert_eq!(parse_vsync_env(ignored), None, "ignored={ignored:?}");
    }
}

#[test]
fn resolve_present_mode_enforces_precedence_and_mobile_suppression() {
    use super::policy::resolve_present_mode;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let vulkan_all = &[Fifo, Mailbox, FifoRelaxed, Immediate][..];

    // 1. Default (no env, no builder present_mode, vsync=true) stays 100% unchanged.
    assert_eq!(resolve_present_mode(vulkan_all, false, true, None, None, None, true, 2), AutoVsync);
    assert_eq!(resolve_present_mode(vulkan_all, true, true, None, None, None, true, 2), Mailbox);
    assert_eq!(resolve_present_mode(vulkan_all, true, true, None, None, None, true, 1), Fifo);

    // 2. Full desktop precedence: RUNE_PRESENT_MODE > RUNE_VSYNC > builder present_mode > builder vsync.
    assert_eq!(
        resolve_present_mode(vulkan_all, false, false, Some(Immediate), Some(Mailbox), Some(false), true, 2),
        Mailbox,
        "RUNE_PRESENT_MODE must beat RUNE_VSYNC, builder present_mode, and builder vsync"
    );
    assert_eq!(
        resolve_present_mode(vulkan_all, false, true, Some(Fifo), None, Some(false), true, 2),
        AutoNoVsync,
        "RUNE_VSYNC=0 must beat builder present_mode(Fifo) and builder vsync(true)"
    );
    assert_eq!(
        resolve_present_mode(vulkan_all, false, false, Some(Immediate), None, Some(true), true, 2),
        AutoVsync,
        "RUNE_VSYNC=1 must beat builder present_mode(Immediate) and builder vsync(false)"
    );
    assert_eq!(
        resolve_present_mode(vulkan_all, true, false, Some(Immediate), None, Some(true), true, 2),
        Mailbox,
        "RUNE_VSYNC=1 on Wayland paced surface restores default tear-free Mailbox policy"
    );
    assert_eq!(
        resolve_present_mode(vulkan_all, false, false, Some(FifoRelaxed), None, None, true, 2),
        FifoRelaxed,
        "explicit builder present_mode beats builder vsync"
    );
    assert_eq!(
        resolve_present_mode(vulkan_all, false, false, None, None, None, true, 2),
        AutoNoVsync,
        "builder vsync(false) selects AutoNoVsync on desktop when no higher override is set"
    );

    // 3. Mobile suppression (`allow_no_vsync = false`): env overrides and non-vsync requests ignored.
    for env_mode in [Some(Immediate), Some(AutoNoVsync), Some(Mailbox), Some(FifoRelaxed)] {
        assert_eq!(
            resolve_present_mode(vulkan_all, false, true, None, env_mode, Some(false), false, 2),
            AutoVsync,
            "mobile unpaced surface must ignore desktop env overrides ({env_mode:?})"
        );
        assert_eq!(
            resolve_present_mode(vulkan_all, true, true, None, env_mode, Some(false), false, 2),
            Mailbox,
            "mobile paced surface must ignore desktop env overrides ({env_mode:?})"
        );
    }
    for non_vsync in [Immediate, AutoNoVsync] {
        assert_eq!(
            resolve_present_mode(vulkan_all, false, false, Some(non_vsync), None, None, false, 2),
            AutoVsync,
            "mobile unpaced surface must ignore non-vsync builder request {non_vsync:?}"
        );
        assert_eq!(
            resolve_present_mode(vulkan_all, true, false, Some(non_vsync), None, None, false, 2),
            Mailbox,
            "mobile paced surface must ignore non-vsync builder request {non_vsync:?}"
        );
    }
}

#[test]
fn capability_fallback_matrix_never_selects_unsupported_mode_across_backends() {
    use super::policy::resolve_explicit_present_mode;
    use super::surface_config_from_caps_with_policy;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};
    use rune_gpu::TextureFormat as F;

    let backends: &[(&str, rune_gpu::Backend, &[rune_gpu::PresentMode])] = &[
        ("DX12", rune_gpu::Backend::Dx12, &[Mailbox, Fifo, Immediate]),
        ("DX12-no-mailbox", rune_gpu::Backend::Dx12, &[Fifo, Immediate]),
        ("Metal-desktop", rune_gpu::Backend::Metal, &[Fifo, Immediate]),
        ("Metal-iOS", rune_gpu::Backend::Metal, &[Fifo]),
        ("Vulkan-full", rune_gpu::Backend::Vulkan, &[Fifo, Mailbox, FifoRelaxed, Immediate]),
        ("Vulkan-mailbox", rune_gpu::Backend::Vulkan, &[Fifo, Mailbox]),
        ("Vulkan-relaxed", rune_gpu::Backend::Vulkan, &[Fifo, FifoRelaxed]),
        ("Empty", rune_gpu::Backend::Vulkan, &[]),
    ];

    for &(label, backend, modes) in backends {
        assert_eq!(resolve_explicit_present_mode(modes, AutoVsync), AutoVsync, "{label}");
        assert_eq!(resolve_explicit_present_mode(modes, AutoNoVsync), AutoNoVsync, "{label}");
        assert_eq!(
            resolve_explicit_present_mode(modes, Immediate),
            if modes.contains(&Immediate) { Immediate } else { AutoNoVsync },
            "{label}: Immediate fallback"
        );
        assert_eq!(
            resolve_explicit_present_mode(modes, Mailbox),
            if modes.contains(&Mailbox) { Mailbox } else { AutoVsync },
            "{label}: Mailbox fallback"
        );
        assert_eq!(
            resolve_explicit_present_mode(modes, FifoRelaxed),
            if modes.contains(&FifoRelaxed) { FifoRelaxed } else { AutoVsync },
            "{label}: FifoRelaxed fallback"
        );
        assert_eq!(
            resolve_explicit_present_mode(modes, Fifo),
            if modes.contains(&Fifo) { Fifo } else { AutoVsync },
            "{label}: Fifo fallback"
        );

        let caps = rune_gpu::SurfaceCapabilities {
            formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
            format_capabilities: vec![
                rune_gpu::SurfaceFormatCapabilities {
                    format: F::Bgra8UnormSrgb,
                    color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
                },
                rune_gpu::SurfaceFormatCapabilities {
                    format: F::Bgra8Unorm,
                    color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
                },
            ],
            present_modes: modes.to_vec(),
            alpha_modes: vec![rune_gpu::CompositeAlphaMode::Opaque],
            usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
        };
        // Default (unset) unpaced DX12/Metal/Vulkan keeps AutoVsync even when Mailbox is offered.
        let default_cfg = surface_config_from_caps_with_policy(
            &caps, backend, (800, 600), true, false, false, WideColorBlend::Linear,
            true, None, None, None, true, 2,
        )
        .expect("default surface config");
        assert_eq!(default_cfg.present_mode, AutoVsync, "{label}: default unpaced keeps AutoVsync");
        for requested in [AutoVsync, AutoNoVsync, Immediate, Mailbox, FifoRelaxed, Fifo] {
            let cfg = surface_config_from_caps_with_policy(
                &caps, backend, (800, 600), true, false, false, WideColorBlend::Linear,
                true, Some(requested), None, None, true, 2,
            )
            .expect("surface config");
            assert_eq!(
                cfg.present_mode,
                resolve_explicit_present_mode(modes, requested),
                "{label}: surface_config_from_caps_with_policy for {requested:?}"
            );
            assert!(
                matches!(cfg.present_mode, AutoVsync | AutoNoVsync)
                    || modes.contains(&cfg.present_mode),
                "{label}: resolved mode {:?} must be auto or advertised in {modes:?}",
                cfg.present_mode
            );
        }
    }
}

#[test]
fn reblend_format_update_preserves_present_mode_and_frame_latency() {
    use super::apply_sdr_reblend_format;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};
    use rune_gpu::TextureFormat as F;

    let caps = rune_gpu::SurfaceCapabilities {
        formats: vec![F::Bgra8UnormSrgb, F::Bgra8Unorm],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8UnormSrgb,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
            rune_gpu::SurfaceFormatCapabilities {
                format: F::Bgra8Unorm,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
        ],
        present_modes: vec![Fifo, Mailbox, FifoRelaxed, Immediate],
        alpha_modes: vec![rune_gpu::CompositeAlphaMode::PreMultiplied],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
    };

    for mode in [AutoVsync, AutoNoVsync, Fifo, FifoRelaxed, Mailbox, Immediate] {
        for latency in [1u32, 2] {
            let mut config = rune_gpu::SurfaceConfiguration {
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
                format: F::Bgra8UnormSrgb,
                width: 640,
                height: 480,
                present_mode: mode,
                desired_maximum_frame_latency: latency,
                alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
                view_formats: Vec::new(),
                color_space: rune_gpu::SurfaceColorSpace::Auto,
            };
            assert_eq!(apply_sdr_reblend_format(&mut config, &caps, true), Some(true));
            assert_eq!(config.format, F::Bgra8Unorm);
            assert_eq!(config.present_mode, mode, "sRGB reblend must never clobber present_mode");
            assert_eq!(config.desired_maximum_frame_latency, latency, "sRGB reblend must preserve frame latency");
            assert_eq!(config.alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied);

            assert_eq!(apply_sdr_reblend_format(&mut config, &caps, false), Some(true));
            assert_eq!(config.format, F::Bgra8UnormSrgb);
            assert_eq!(config.present_mode, mode, "linear reblend must never clobber present_mode");
            assert_eq!(config.desired_maximum_frame_latency, latency, "linear reblend must preserve frame latency");
        }
    }
}

#[test]
fn dx12_copy_ring_target_fails_closed_for_non_fifo_present_modes() {
    use super::damage::{copy_ring_present_mode_eligible, copy_ring_target_with_count};
    use crate::render::CopyRingTarget;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    for mode in [AutoVsync, Fifo] {
        assert!(copy_ring_present_mode_eligible(mode), "{mode:?} preserves FIFO flip ring");
        assert_eq!(
            copy_ring_target_with_count(Some(3), 7, mode, true),
            CopyRingTarget::Preserving { generation: 7, buffer_count: 3 },
            "{mode:?} with eligible=true and valid buffer_count must enable Preserving copy ring"
        );
        assert_eq!(
            copy_ring_target_with_count(Some(3), 7, mode, false),
            CopyRingTarget::NonPreserving,
            "ineligible frame must still fail closed"
        );
        assert_eq!(
            copy_ring_target_with_count(Some(3), 0, mode, true),
            CopyRingTarget::NonPreserving,
            "zero swap generation must fail closed"
        );
        assert_eq!(
            copy_ring_target_with_count(Some(1), 7, mode, true),
            CopyRingTarget::NonPreserving,
            "buffer_count < 2 must fail closed"
        );
    }

    for mode in [Mailbox, Immediate, AutoNoVsync, FifoRelaxed] {
        assert!(!copy_ring_present_mode_eligible(mode), "{mode:?} must fail closed for DX12 copy ring");
        assert_eq!(
            copy_ring_target_with_count(Some(3), 7, mode, true),
            CopyRingTarget::NonPreserving,
            "{mode:?} must always fail closed to NonPreserving even when eligible=true"
        );
    }
}

#[test]
fn win32_compositor_clock_precedence_latency_and_copy_ring_matrix() {
    use super::damage::copy_ring_target_with_count_and_pacing;
    use super::policy::{
        Win32ClockKind::{self, DcompCompositorClock, DxgiVblankFallback},
        parse_compositor_clock_env, resolve_present_mode_with_compositor_clock,
        resolve_win32_pacer_clock, select_win32_clock_kind, should_use_win32_compositor_pacer,
        win32_compositor_clock_default_mailbox,
    };
    use crate::render::CopyRingTarget;
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    for truthy in ["1", "true", "TRUE", "on", "yes"] {
        assert_eq!(parse_compositor_clock_env(truthy), Some(true));
    }
    for falsy in ["0", "false", "FALSE", "off", "no"] {
        assert_eq!(parse_compositor_clock_env(falsy), Some(false));
    }
    assert_eq!(parse_compositor_clock_env(""), None);
    assert_eq!(parse_compositor_clock_env("maybe"), None);

    // Backend selection: Win11 DComp > Win10 DXGI WaitForVBlank fallback > None.
    assert_eq!(select_win32_clock_kind(true, true), DcompCompositorClock);
    assert_eq!(select_win32_clock_kind(true, false), DcompCompositorClock);
    assert_eq!(select_win32_clock_kind(false, true), DxgiVblankFallback);
    assert_eq!(select_win32_clock_kind(false, false), Win32ClockKind::None);

    // Default (None) keeps AutoVsync on both Win10 and Win11; =1 promotes DX12 on Win10 & Win11.
    for kind in [DcompCompositorClock, DxgiVblankFallback] {
        assert!(!win32_compositor_clock_default_mailbox(None, kind, rune_gpu::Backend::Dx12));
        assert!(!win32_compositor_clock_default_mailbox(Some(false), kind, rune_gpu::Backend::Dx12));
        assert!(!win32_compositor_clock_default_mailbox(Some(true), kind, rune_gpu::Backend::Vulkan));
        assert!(win32_compositor_clock_default_mailbox(Some(true), kind, rune_gpu::Backend::Dx12));
    }
    assert!(!win32_compositor_clock_default_mailbox(Some(true), Win32ClockKind::None, rune_gpu::Backend::Dx12));

    let dx12 = &[Mailbox, Fifo, Immediate][..];
    let dx12_no_mailbox = &[Fifo, Immediate][..];

    // Precedence: RUNE_PRESENT_MODE > RUNE_VSYNC > builder present_mode > RUNE_WIN32_COMPOSITOR_CLOCK=1 > AutoVsync.
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, None, None, true, 2, false), AutoVsync);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, None, None, true, 2, true), Mailbox);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, None, None, true, 1, true), AutoVsync);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12_no_mailbox, false, true, None, None, None, true, 2, true), AutoVsync);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, Some(Fifo), None, None, true, 2, true), Fifo);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, None, Some(false), true, 2, true), AutoNoVsync);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, None, Some(true), true, 2, true), AutoVsync);
    assert_eq!(resolve_present_mode_with_compositor_clock(dx12, false, true, None, Some(Fifo), Some(false), true, 2, true), Fifo);

    // Pacer backend resolution: Win11 DComp & Win10 DXGI vblank engage on DX12 Mailbox unless =0.
    assert_eq!(resolve_win32_pacer_clock(Mailbox, rune_gpu::Backend::Dx12, DcompCompositorClock, None), DcompCompositorClock);
    assert_eq!(resolve_win32_pacer_clock(Mailbox, rune_gpu::Backend::Dx12, DxgiVblankFallback, None), DxgiVblankFallback);
    assert_eq!(resolve_win32_pacer_clock(Mailbox, rune_gpu::Backend::Dx12, DxgiVblankFallback, Some(true)), DxgiVblankFallback);
    assert_eq!(resolve_win32_pacer_clock(Mailbox, rune_gpu::Backend::Dx12, DxgiVblankFallback, Some(false)), Win32ClockKind::None);
    assert!(!should_use_win32_compositor_pacer(Mailbox, rune_gpu::Backend::Dx12, DcompCompositorClock, Some(false)));
    assert!(!should_use_win32_compositor_pacer(Mailbox, rune_gpu::Backend::Dx12, Win32ClockKind::None, Some(true)));
    assert!(!should_use_win32_compositor_pacer(AutoVsync, rune_gpu::Backend::Dx12, DxgiVblankFallback, None));
    assert!(!should_use_win32_compositor_pacer(Fifo, rune_gpu::Backend::Dx12, DcompCompositorClock, Some(true)));

    // CopyRingTarget: Win11 DComp allows Preserving; Win10 scanout WaitForVBlank forces NonPreserving.
    assert_eq!(
        copy_ring_target_with_count_and_pacing(Some(3), 9, Mailbox, true, DcompCompositorClock.allows_preserving_copy_ring()),
        CopyRingTarget::Preserving { generation: 9, buffer_count: 3 }
    );
    assert_eq!(
        copy_ring_target_with_count_and_pacing(Some(3), 9, Mailbox, true, DxgiVblankFallback.allows_preserving_copy_ring()),
        CopyRingTarget::NonPreserving
    );
    for mode in [Immediate, AutoNoVsync, FifoRelaxed] {
        assert_eq!(
            copy_ring_target_with_count_and_pacing(Some(3), 9, mode, true, true),
            CopyRingTarget::NonPreserving,
            "{mode:?} must stay NonPreserving even when flag is true"
        );
    }
}
