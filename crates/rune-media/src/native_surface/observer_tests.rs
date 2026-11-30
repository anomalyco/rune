use super::*;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn panicking_frame_observer_does_not_unwind_out_of_report_and_preserves_counts() {
    let surface = NativeSurface::new();
    let now = rune_core::time::now();

    // Neighbouring case: normal observer hears submit and completion timings.
    let heard = Arc::new(Mutex::new(Vec::new()));
    let heard_ref = heard.clone();
    surface.set_observer(Arc::new(move |t| heard_ref.lock().unwrap().push(t.frame_id)));
    surface.report(FrameTiming {
        frame_id: 7,
        submitted_at: now,
        completed_at: None,
        gpu_start_seconds: None,
        gpu_end_seconds: None,
    });
    assert_eq!(surface.counts(), (1, 0));
    assert_eq!(*heard.lock().unwrap(), vec![7]);

    // Panicking observer must not unwind across report() (wgpu callback boundary).
    surface.set_observer(Arc::new(|_| panic!("observer boom")));
    surface.report(FrameTiming {
        frame_id: 7,
        submitted_at: now,
        completed_at: Some(now + Duration::from_millis(4)),
        gpu_start_seconds: Some(0.1),
        gpu_end_seconds: Some(0.104),
    });
    assert_eq!(surface.counts(), (1, 1));
    assert_eq!(surface.timing().unwrap().frame_id, 7);
    let _ = surface.revision();
}

#[test]
fn synthetic_clamps_zero_odd_and_oversized_dimensions_without_panicking_or_overflowing() {
    // Neighbouring valid dimensions stay untouched.
    let normal = synthetic(16, 12, 3);
    assert_eq!((normal.width, normal.height), (16, 12));
    assert_eq!(normal.planes[0].len(), 16 * 12);
    assert_eq!(normal.planes[1].len(), 16 * 12 / 2);

    let surface = NativeSurface::new();
    let zero = synthetic(0, 0, 0);
    assert_eq!((zero.width, zero.height), (2, 2));
    assert_eq!(zero.planes[0].len(), 4);
    assert_eq!(zero.planes[1].len(), 2);
    surface.push_bytes(zero, 1).unwrap();

    let odd = synthetic(15, 13, 0);
    assert_eq!((odd.width, odd.height), (14, 12));
    assert_eq!(odd.planes[0].len(), 14 * 12);
    assert_eq!(odd.planes[1].len(), 14 * 12 / 2);
    surface.push_bytes(odd, 2).unwrap();

    let wide = synthetic(70_000, 2, u64::MAX);
    assert_eq!((wide.width, wide.height), (16_384, 2));
    assert_eq!(wide.planes[0].len(), 16_384 * 2);
    assert_eq!(wide.planes[1].len(), 16_384);
    surface.push_bytes(wide, 3).unwrap();
}
