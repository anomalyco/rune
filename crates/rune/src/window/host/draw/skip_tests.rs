//! Per-attempt `FrameSkip` classification across `apply_missed_core`, `apply_lost_present_core`,
//! and `wgpu::CurrentSurfaceTexture` misses.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::{MissState, apply_missed_core};
use crate::app::Shared;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{ObservationRegistration, ObservationSlot};
use crate::runtime::{Env, Runtime};
use crate::window::host::app::TypedWindowApp;
use crate::window::surface::{Backoff, Missed};
use crate::{FrameGate, FrameObservation, FrameOutcome, FrameSkip, el};

fn minimal_app(now: crate::time::Instant) -> TypedWindowApp<()> {
    let mut rt = Runtime::new((), |_, _| el().size(20.0, 20.0), (20.0, 20.0), Env::default());
    rt.wall_start = Some(now);
    rt.frame(0.0);
    TypedWindowApp {
        rt: rt.into(),
        shared: Arc::new(Shared::default()),
        shared_waker: Arc::new(|| {}),
        shared_defaults: None,
        comp: None,
        on_frame_drawn: None,
        on_close_request: None,
        on_quit_request: None,
        on_open_failed: None,
        on_close: None,
        on_rest: None,
        on_active_trim: None,
        on_quit: None,
        on_quit_cleanup: None,
        keep_visible_during_quit_cleanup: false,
        on_reopen: None,
        on_power: None,
        on_clipboard_change: None,
        on_open_args: None,
        on_spotlight_open: None, on_services: Default::default(),
        on_window_event: None,
        on_geometry: None,
        on_placement: None,
        on_edr: None,
        turn_scope: None,
        turn_scope_key: None,
        keep_layout: None,
        kept_layout: None,
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
    }
}

#[test]
fn apply_missed_core_reports_frame_skip_for_every_missed_variant() {
    let now = crate::time::now();
    let mut app = minimal_app(now);
    let clipboard = crate::clipboard::Client::default();
    let legacy = Rc::new(RefCell::new(Vec::<(FrameOutcome, Option<FrameSkip>)>::new()));
    let l_sink = legacy.clone();
    let obs = Rc::new(RefCell::new(Vec::<(FrameOutcome, Option<FrameSkip>)>::new()));
    let o_sink = obs.clone();
    let gate = FrameGate::new(true);
    let slot = ObservationSlot::new(ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |ev| {
            if let FrameObservation::Encoded(f) = ev {
                o_sink.borrow_mut().push((f.outcome(), f.skipped()));
            }
        }),
    });
    let mut reports = FrameReports::with_observability(
        Some(Box::new(move |f| l_sink.borrow_mut().push((f.outcome(), f.skipped())))),
        false,
        Some(slot),
        Some("main"),
    );
    let mut presented = None;
    let mut backoff = Backoff::default();
    let mut surface_ok = true;

    for missed in [Missed::Timeout, Missed::Occluded, Missed::Outdated, Missed::Unconfigured] {
        let saved = reports.begin_attempt(Some(gate.state()));
        let effects = apply_missed_core(
            MissState {
                app: &mut app,
                clipboard: &clipboard,
                reports: &mut reports,
                presented: &mut presented,
                backoff: &mut backoff,
                surface_ok: &mut surface_ok,
            },
            missed,
            true,
            true,
            now,
        );
        reports.end_attempt(saved);
        assert_eq!(effects.is_empty(), missed == Missed::Timeout, "{missed:?}");
    }
    assert!(!surface_ok, "Missed::Unconfigured clears surface_ok");

    let expected = vec![
        (FrameOutcome::Skipped, Some(FrameSkip::Timeout)),
        (FrameOutcome::Skipped, Some(FrameSkip::Covered)),
        (FrameOutcome::Skipped, Some(FrameSkip::Surface)),
        (FrameOutcome::Skipped, Some(FrameSkip::Surface)),
    ];
    assert_eq!(*legacy.borrow(), expected);
    assert_eq!(*obs.borrow(), expected);
}

#[test]
fn wgpu_current_surface_texture_misses_map_to_expected_frame_skip() {
    use wgpu::CurrentSurfaceTexture as S;
    let cases = [
        (S::Timeout, FrameSkip::Timeout),
        (S::Validation, FrameSkip::Timeout),
        (S::Occluded, FrameSkip::Covered),
        (S::Outdated, FrameSkip::Surface),
        (S::Lost, FrameSkip::Surface),
    ];
    for (status, expected) in cases {
        let missed = Missed::of(status).expect_err("expected miss");
        assert_eq!(crate::frame::encoded::skip_from_missed(missed), expected);
    }
}