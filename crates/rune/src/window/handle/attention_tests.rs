//! Tests for [`WindowHandle::request_attention`], [`WindowHandle::flash`], [`Attention`],
//! platform attention mapping, and non-focus-stealing lifecycle invariants.

use super::*;

#[test]
fn handle_queues_attention_and_flash_requests_and_web_is_noop() {
    let handle = WindowHandle::new("alert");
    handle.flash(true);
    handle.request_attention(Some(Attention::Informational));
    handle.request_attention(Some(Attention::Critical));
    handle.request_attention(None);
    handle.flash(false);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let taken = handle.take_headless();
        assert!(matches!(
            taken[..],
            [
                WakeEvent::Flash(0, Some(Attention::Informational)),
                WakeEvent::Flash(0, Some(Attention::Informational)),
                WakeEvent::Flash(0, Some(Attention::Critical)),
                WakeEvent::Flash(0, None),
                WakeEvent::Flash(0, None),
            ]
        ));
        assert!(!handle.headless_pending());
    }
    #[cfg(target_arch = "wasm32")]
    {
        assert!(!handle.headless_pending());
        assert!(handle.take_headless().is_empty());
    }
}

#[test]
fn closed_handle_drops_attention_requests() {
    let handle = WindowHandle::new("closed-alert");
    handle.mark_closed(None);
    handle.request_attention(Some(Attention::Critical));
    handle.request_attention(Some(Attention::Informational));
    handle.request_attention(None);
    handle.flash(true);
    handle.flash(false);
    assert!(!handle.headless_pending());
    assert!(handle.take_headless().is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn attention_routes_across_threads_through_bound_sink_and_latched_gpu_loss() {
    let handle = WindowHandle::new("alert");
    // Pre-bind calls queue in FIFO order until bound.
    handle.request_attention(Some(Attention::Critical));
    handle.flash(true);

    let seen = Arc::new(Mutex::new(Vec::<(usize, Option<Attention>)>::new()));
    let sink = Arc::clone(&seen);
    handle.bind_sink(
        BoundSink::Test(Arc::new(move |ev| match ev {
            WakeEvent::Flash(slot, attention) => sink.lock().unwrap().push((slot, attention)),
            _ => panic!("unexpected wake event"),
        })),
        5,
        false,
    );

    let bg = handle.clone();
    std::thread::spawn(move || {
        bg.flash(false);
        bg.request_attention(Some(Attention::Critical));
        bg.request_attention(None);
    })
    .join()
    .expect("background attention thread must not panic");

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (5, Some(Attention::Critical)),
            (5, Some(Attention::Informational)),
            (5, None),
            (5, Some(Attention::Critical)),
            (5, None),
        ]
    );
    assert!(!handle.headless_pending());

    for attention in [Some(Attention::Informational), Some(Attention::Critical), None] {
        assert_eq!(
            crate::window::host::gpu_loss::classify_latched_wake_event(&WakeEvent::Flash(
                0, attention
            )),
            crate::window::host::gpu_loss::LatchedWakeAction::NonGpuShell,
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn attention_wake_preserves_timer_quiet_and_loop_frame_untouched() {
    use crate::window::host::events::note_wake_pacing;
    use crate::window::surface::{LoopFrame, TimerFrame};

    let now = crate::time::now();

    // Pending quiet timer + untouched loop frame stay intact across Informational, Critical, and None.
    let mut timer = TimerFrame::default();
    let mut loops = LoopFrame::default();
    timer.asked_quiet(now);
    note_wake_pacing(
        &WakeEvent::Flash(0, Some(Attention::Informational)),
        &mut timer,
        &mut loops,
    );
    note_wake_pacing(
        &WakeEvent::Flash(0, Some(Attention::Critical)),
        &mut timer,
        &mut loops,
    );
    note_wake_pacing(&WakeEvent::Flash(0, None), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "WakeEvent::Flash must preserve QuietPending timer status");
    assert!(loops.only_loops(), "WakeEvent::Flash must leave LoopFrame untouched");

    // Latched quiet timer after a draw also stays intact across Critical and Informational attention.
    timer.asked_quiet(now);
    timer.drawn();
    note_wake_pacing(
        &WakeEvent::Flash(0, Some(Attention::Critical)),
        &mut timer,
        &mut loops,
    );
    note_wake_pacing(
        &WakeEvent::Flash(0, Some(Attention::Informational)),
        &mut timer,
        &mut loops,
    );
    assert!(timer.take_quiet(), "WakeEvent::Flash must preserve QuietLatched timer status");
    assert!(loops.only_loops(), "WakeEvent::Flash must leave LoopFrame untouched after drawn()");

    // Contrast: DisplayTick preserves both; FrameSlot defers quiet clearing until Slot::came_back
    // resolves the wait outcome (never promoting Owed/Idle); Focus and Live clear both.
    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::DisplayTick(0), &mut timer, &mut loops);
    assert!(timer.take_quiet());
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "FrameSlot defers quiet clearing to Slot::came_back");
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    timer.drawn();
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(timer.take_quiet(), "FrameSlot preserves QuietLatched until outcome resolves");
    assert!(loops.only_loops());

    timer.asked_quiet(now);
    timer.no_longer_quiet();
    note_wake_pacing(&WakeEvent::FrameSlot(0, 0), &mut timer, &mut loops);
    assert!(!timer.take_quiet(), "FrameSlot must never promote Owed to quiet");
    assert!(loops.only_loops());

    #[cfg(target_os = "windows")]
    {
        use crate::window::slot::CameBack;

        for outcome in [CameBack::Ready, CameBack::Stale] {
            timer.asked_quiet(now);
            outcome.apply_quiet_timer(&mut timer);
            assert!(timer.take_quiet(), "{outcome:?} must preserve QuietPending");
            timer.asked_quiet(now);
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(timer.take_quiet(), "{outcome:?} must preserve QuietLatched");
            timer.asked_quiet(now);
            timer.no_longer_quiet();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must never promote Owed");
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must never promote Idle");
        }
        for outcome in [CameBack::TimedOut, CameBack::Probe, CameBack::Failed] {
            timer.asked_quiet(now);
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must clear QuietPending");
            timer.asked_quiet(now);
            timer.drawn();
            outcome.apply_quiet_timer(&mut timer);
            assert!(!timer.take_quiet(), "{outcome:?} must clear QuietLatched");
        }
    }

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Focus(0), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert!(!loops.only_loops());

    timer.asked_quiet(now);
    note_wake_pacing(&WakeEvent::Live(0), &mut timer, &mut loops);
    assert!(!timer.take_quiet());
    assert!(!loops.only_loops());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn attention_policy_maps_winit_and_life_states() {
    use crate::window::host::lifecycle::flash_applies_in_life;
    use crate::window::state::{Cover, Life};
    use crate::window::surface::win::user_attention_for_flash;

    assert_eq!(Attention::default(), Attention::Informational);
    assert_eq!(
        user_attention_for_flash(Some(Attention::Informational)),
        Some(winit::window::UserAttentionType::Informational),
    );
    assert_eq!(
        user_attention_for_flash(Some(Attention::Critical)),
        Some(winit::window::UserAttentionType::Critical),
    );
    assert_eq!(user_attention_for_flash(None), None);

    let mut life = Life::default();
    assert!(!flash_applies_in_life(life, Some(Attention::Informational)));
    assert!(!flash_applies_in_life(life, Some(Attention::Critical)));
    assert!(!flash_applies_in_life(life, None));

    assert!(life.show());
    assert!(flash_applies_in_life(life, Some(Attention::Informational)));
    assert!(flash_applies_in_life(life, Some(Attention::Critical)));
    assert!(flash_applies_in_life(life, None));

    // Minimized / occluded windows remain `Life::Shown { sight: Sight::Covered(_) }`.
    assert!(!life.cover(Cover::System, true));
    assert!(flash_applies_in_life(life, Some(Attention::Informational)));
    assert!(flash_applies_in_life(life, Some(Attention::Critical)));
    assert!(flash_applies_in_life(life, None));

    // Hidden windows do not start attention, but still allow clearing stale OS urgency hints.
    life.hide(|| 1);
    assert!(!flash_applies_in_life(life, Some(Attention::Informational)));
    assert!(!flash_applies_in_life(life, Some(Attention::Critical)));
    assert!(flash_applies_in_life(life, None));

    // Finished / closed windows ignore all attention transitions.
    life.finish();
    assert!(!flash_applies_in_life(life, Some(Attention::Informational)));
    assert!(!flash_applies_in_life(life, Some(Attention::Critical)));
    assert!(!flash_applies_in_life(life, None));
}

#[cfg(target_os = "windows")]
#[test]
fn win32_flash_params_map_informational_critical_and_stop() {
    use crate::platform::win32::taskbar::flash_params;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY,
    };

    assert_eq!(flash_params(Some(Attention::Informational)), (FLASHW_TRAY, 2));
    assert_eq!(
        flash_params(Some(Attention::Critical)),
        (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
    );
    assert_eq!(flash_params(None), (FLASHW_STOP, 0));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn attention_does_not_steal_focus_unminimize_or_request_redraw() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window");
    let show_src = std::fs::read_to_string(root.join("host/lifecycle/show.rs")).expect("read show.rs");
    let flash_fn = show_src
        .split("pub(in crate::window) fn flash(&mut self, attention: Option<crate::window::Attention>)")
        .nth(1)
        .and_then(|s| s.split("/// Wayland: activates this window").next())
        .expect("locate Host::flash");
    assert!(
        flash_fn.contains("w.flash(attention)"),
        "Host::flash must delegate to Win::flash: {flash_fn}",
    );
    for forbidden in ["unminimize_window", "wayland_activate", ".focus(", "request_redraw", "reset_frame_hold"] {
        assert!(!flash_fn.contains(forbidden), "Host::flash must not call {forbidden}: {flash_fn}");
    }

    let handler_src = std::fs::read_to_string(root.join("handler.rs")).expect("read handler.rs");
    let promote_line = handler_src
        .lines()
        .find(|l| l.contains("focus_order.promote"))
        .expect("locate focus_order.promote");
    let promote_ctx = handler_src
        .split(promote_line)
        .next()
        .and_then(|s| s.lines().last())
        .expect("locate focus_order guard");
    assert!(!promote_ctx.contains("Flash"), "WakeEvent::Flash must not promote focus_order: {promote_ctx}");

    let win_src = std::fs::read_to_string(root.join("surface/win.rs")).expect("read win.rs");
    let win_flash = win_src
        .split("pub(in crate::window) fn flash(&self, attention: Option<crate::window::Attention>)")
        .nth(1)
        .and_then(|s| s.split("pub(in crate::window) fn is_panel").next())
        .expect("locate Win::flash");
    assert!(win_flash.contains("crate::platform::win32::is_live_window"));
    assert!(win_flash.contains("crate::platform::win32::taskbar::flash"));
    assert!(win_flash.contains("self.native.attention.apply(attention)"));
    assert!(win_flash.contains("request_user_attention(user_attention_for_flash(attention))"));

    let mac_drop = win_src
        .split("#[cfg(target_os = \"macos\")]")
        .nth(1)
        .and_then(|s| s.split("#[cfg(target_os = \"windows\")]").next())
        .expect("locate macOS Drop for Win");
    assert!(
        mac_drop.contains("self.native.attention.cancel()"),
        "macOS Drop for Win must cancel any active user-attention request: {mac_drop}",
    );

    let pres_src = std::fs::read_to_string(root.join("surface/win/presentation.rs"))
        .expect("read presentation.rs");
    let win_hide = pres_src
        .split("pub(in crate::window) fn hide(&self)")
        .nth(1)
        .and_then(|s| s.split("pub(in crate::window) fn rests(&self)").next())
        .expect("locate Win::hide");
    let cancel_pos = win_hide
        .find("self.native.attention.cancel()")
        .expect("Win::hide must cancel macOS user attention");
    let panel_pos = win_hide
        .find("panel.hide(")
        .expect("locate panel.hide early return in Win::hide");
    assert!(
        cancel_pos < panel_pos,
        "Win::hide must cancel macOS user attention before the adopted panel early return",
    );
}
