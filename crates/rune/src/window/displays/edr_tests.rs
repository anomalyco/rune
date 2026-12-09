use super::{EdrNotice, EdrWatch};
use crate::EdrHeadroom;
#[cfg(not(target_arch = "wasm32"))]
use crate::{App, AppSpec, SharedWindowSpec, WindowSpec, el};

#[cfg(not(target_arch = "wasm32"))]
fn spec() -> AppSpec<EdrHeadroom> {
    AppSpec::new("HDR", (320.0, 200.0), || EdrHeadroom::SDR, |_, _| el())
}

#[test]
fn unchanged_notification_requests_zero_redraws_and_callbacks() {
    let mut watch = EdrWatch::default();
    assert!(!watch.seed(EdrHeadroom::SDR));

    let notice = watch.on_notification(true, || Some(EdrHeadroom::SDR));
    assert_eq!(notice, EdrNotice::Unchanged);

    let mut samples = 0;
    assert_eq!(watch.flush_for_frame(|| { samples += 1; Some(EdrHeadroom::SDR) }), None);
    assert_eq!(samples, 0, "clean frame must perform zero OS headroom queries");
}

#[test]
fn burst_of_237_ramp_notifications_coalesces_to_one_redraw_and_one_callback_with_latest_value() {
    let mut watch = EdrWatch::default();
    assert!(watch.seed(EdrHeadroom::new(1.0, 16.0, None)));

    let mut peeks = 0;
    let mut redraws = 0;
    for step in 1..=237 {
        let current = 1.0 + (step as f32 / 237.0) * 15.0;
        let notice = watch.on_notification(true, || {
            peeks += 1;
            Some(EdrHeadroom::new(current, 16.0, None))
        });
        match notice {
            EdrNotice::RequestRedraw => redraws += 1,
            EdrNotice::Coalesced => {}
            other => panic!("unexpected notice at step {step}: {other:?}"),
        }
    }
    assert_eq!(redraws, 1, "burst before frame must arm at most one redraw");
    assert_eq!(peeks, 1, "coalesced notifications must not re-query OS before frame");

    // Frame step reads the latest ramped headroom once.
    let delivered = watch.flush_for_frame(|| Some(EdrHeadroom::new(16.0, 16.0, None)));
    assert_eq!(delivered, Some(EdrHeadroom::new(16.0, 16.0, None)));
    assert_eq!(watch.last(), EdrHeadroom::new(16.0, 16.0, None));

    // Subsequent frame with no new notifications skips sampling.
    let mut extra_samples = 0;
    assert_eq!(watch.flush_for_frame(|| { extra_samples += 1; Some(EdrHeadroom::SDR) }), None);
    assert_eq!(extra_samples, 0);
}

#[test]
fn multi_frame_ramp_delivers_at_most_once_per_frame() {
    let mut watch = EdrWatch::default();
    watch.seed(EdrHeadroom::new(1.0, 16.0, None));

    let frame_peaks = [1.29, 2.8, 5.4, 10.2, 16.0];
    let mut callbacks = Vec::new();
    for &peak in &frame_peaks {
        // Simulate 4 notifications arriving between consecutive vsync frames.
        for sub in 1..=4 {
            let v = peak - (4 - sub) as f32 * 0.05;
            let _ = watch.on_notification(true, || Some(EdrHeadroom::new(v, 16.0, None)));
        }
        if let Some(next) = watch.flush_for_frame(|| Some(EdrHeadroom::new(peak, 16.0, None))) {
            callbacks.push(next.current);
        }
    }
    assert_eq!(callbacks, frame_peaks);
}

#[test]
fn silent_update_when_no_listener_wants_redraw() {
    let mut watch = EdrWatch::default();
    watch.seed(EdrHeadroom::SDR);

    let next = EdrHeadroom::new(4.0, 16.0, None);
    assert_eq!(
        watch.on_notification(false, || Some(next)),
        EdrNotice::SilentUpdate(next),
    );
    assert_eq!(watch.last(), next);
    assert_eq!(watch.flush_for_frame(|| Some(next)), None);
}

#[test]
fn reset_armed_on_cover_resamples_cleanly_on_uncover() {
    let mut watch = EdrWatch::default();
    watch.seed(EdrHeadroom::new(1.0, 16.0, None));

    assert_eq!(
        watch.on_notification(true, || Some(EdrHeadroom::new(2.0, 16.0, None))),
        EdrNotice::RequestRedraw,
    );
    // Window becomes covered before that frame drew.
    watch.reset_armed();
    // Uncovering with a new display value can arm cleanly again.
    assert_eq!(
        watch.on_notification(true, || Some(EdrHeadroom::new(6.0, 16.0, None))),
        EdrNotice::RequestRedraw,
    );
    assert_eq!(
        watch.flush_for_frame(|| Some(EdrHeadroom::new(6.0, 16.0, None))),
        Some(EdrHeadroom::new(6.0, 16.0, None)),
    );
}

#[test]
fn transient_bounce_back_to_last_suppresses_spurious_callback() {
    let mut watch = EdrWatch::default();
    watch.seed(EdrHeadroom::new(2.0, 16.0, None));

    assert_eq!(
        watch.on_notification(true, || Some(EdrHeadroom::new(3.0, 16.0, None))),
        EdrNotice::RequestRedraw,
    );
    // By the time the frame actually steps, headroom settled back to 2.0.
    assert_eq!(watch.flush_for_frame(|| Some(EdrHeadroom::new(2.0, 16.0, None))), None);
}

#[test]
fn unverified_backend_fallback_stays_at_sdr_with_zero_redraws() {
    let mut watch = EdrWatch::default();
    assert_eq!(watch.last(), EdrHeadroom::SDR);
    assert_eq!(watch.on_notification(true, || None), EdrNotice::Unchanged);
    assert_eq!(watch.last(), EdrHeadroom::SDR);
    let mut samples = 0;
    assert_eq!(watch.flush_for_frame(|| { samples += 1; None }), None);
    assert_eq!(samples, 0, "clean fallback after None must not query on frame");
}

#[test]
fn stale_phase_after_reset_armed_flushes_directly_and_handles_hdr_to_sdr_move() {
    let mut watch = EdrWatch::default();
    watch.seed(EdrHeadroom::new(8.0, 16.0, Some(10.0)));
    watch.reset_armed();
    // Window moved to an SDR display while occluded and immediately draws without a second notice.
    assert_eq!(watch.flush_for_frame(|| Some(EdrHeadroom::SDR)), Some(EdrHeadroom::SDR));
    assert_eq!(watch.last(), EdrHeadroom::SDR);
    // Subsequent frame is Clean and performs zero queries.
    let mut queries = 0;
    assert_eq!(watch.flush_for_frame(|| { queries += 1; Some(EdrHeadroom::SDR) }), None);
    assert_eq!(queries, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_and_window_specs_retain_on_edr_headroom_hook() {
    fn on_edr(s: &mut EdrHeadroom, next: EdrHeadroom, _: &mut crate::Tx) -> bool {
        *s = next;
        false
    }

    assert!(App::new(spec()).on_edr_headroom.is_none());
    let app = App::new(spec()).on_edr_headroom(on_edr);
    assert!(app.on_edr_headroom.is_some());

    let from_app = WindowSpec::from_app("hdr", app);
    assert!(from_app.app.on_edr_headroom.is_some());

    let via_spec = WindowSpec::new("hdr", spec()).on_edr_headroom(on_edr);
    assert!(via_spec.app.on_edr_headroom.is_some());

    let shared = SharedWindowSpec::new("hdr-2", "HDR 2", (320.0, 200.0), |_: &EdrHeadroom, _| el())
        .on_edr_headroom(on_edr);
    assert!(shared.on_edr_headroom.is_some());
}
