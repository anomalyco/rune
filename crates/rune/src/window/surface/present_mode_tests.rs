
#[cfg(not(target_os = "macos"))]
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use super::{Redraw, RedrawEffect, RedrawEvent};
use super::{
    ALLOW_NO_VSYNC, pacing_for_present_mode, present_mode,
    present_mode_with,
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
        use wgpu::PresentMode::{AutoNoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};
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
    use wgpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let mode_sets: &[&[wgpu::PresentMode]] = &[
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
    use wgpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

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
    use wgpu::PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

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
    use wgpu::PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    // X11, Windows, macOS, window/XWayland overlays, and embedded views rely on AutoVsync.
    assert_eq!(present_mode(&[Mailbox, Fifo], false), AutoVsync);
    assert_eq!(present_mode(&[Immediate, Mailbox, Fifo, FifoRelaxed], false), AutoVsync);
    assert_eq!(present_mode(&[Fifo], false), AutoVsync);
    assert_eq!(present_mode(&[], false), AutoVsync);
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
