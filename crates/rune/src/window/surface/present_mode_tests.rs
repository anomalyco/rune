
use std::collections::VecDeque;
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use super::{Redraw, RedrawEffect, RedrawEvent};
use super::{
    ALLOW_NO_VSYNC, pacing_for_present_mode, present_mode, present_mode_tracks_fifo_drain,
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

#[test]
fn present_mode_tracks_fifo_drain_accepts_fifo_and_auto_vsync_only() {
    use wgpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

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
    use wgpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    const PERIOD_60: Duration = Duration::from_nanos(1_000_000_000 / 60);
    const JITTER: Duration = Duration::from_micros(100);
    const LEAD: u64 = 2;
    const FRAME_LATENCY: u64 = 2;

    let run = |mode: wgpu::PresentMode| -> (u64, Duration) {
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
