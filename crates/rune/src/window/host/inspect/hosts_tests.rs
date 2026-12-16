//! Regression tests for scripted `Kind::Resize` gestures over the live-window `--inspect-socket`
//! adapter (`apply_live_inspect_resize` + `HostInspectState::resize_from`).

use super::apply_live_inspect_resize;
use crate::runtime::{Runtime, RuntimeCore};
use crate::tooling::inspect_socket::HostInspectState;
use crate::tooling::inspect_socket::protocol::{Method, ParseOutcome, parse_line};
use crate::tooling::inspect_socket::query::MAX_RESIZE_DIMENSION;
use crate::tooling::{
    Ev, InspectWindowSet, Kind, Pos, SyntheticDragOut, dispatch_inspect_one_event,
    dispatch_inspect_window_batch, step_resize,
};
use crate::{Cx, El, Env};

fn blank_view(_: &(), _: &mut Cx<()>) -> El {
    crate::el().key("root").w_full().h_full()
}

fn new_runtime(size: (f32, f32), scale: f32) -> Runtime<()> {
    Runtime::new((), blank_view, size, Env { scale, system_dark: false })
}

fn parse_input_events(raw: &str) -> Vec<Ev> {
    let ParseOutcome::Request(req) = parse_line(raw) else {
        panic!("expected valid JSON-RPC input request: {raw}");
    };
    let Method::Input(m) = req.method else {
        panic!("expected Method::Input: {raw}");
    };
    m.events
}

struct LiveResizeAdapter<'a> {
    rt: &'a mut Runtime<()>,
    inspect: &'a mut HostInspectState,
    requested: Vec<(f32, f32)>,
}

impl<'a> LiveResizeAdapter<'a> {
    fn new(rt: &'a mut Runtime<()>, inspect: &'a mut HostInspectState) -> Self {
        Self { rt, inspect, requested: Vec::new() }
    }
}

impl InspectWindowSet for LiveResizeAdapter<'_> {
    fn find_window(&self, key: &str) -> Option<usize> {
        (key == "main").then_some(0)
    }

    fn window_key(&self, _: usize) -> &str {
        "main"
    }

    fn available_keys(&self) -> Vec<String> {
        vec!["main".to_owned()]
    }

    fn with_window_rt<R>(&mut self, _: usize, f: impl FnOnce(&mut RuntimeCore) -> R) -> R {
        f(self.rt.core_mut())
    }

    fn dispatch_one(
        &mut self,
        _: usize,
        event_idx: usize,
        ev: &Ev,
        active_drag_out: &mut Option<SyntheticDragOut>,
    ) -> Result<(), String> {
        if let Kind::Resize(dw, dh) = ev.kind {
            let requested = &mut self.requested;
            apply_live_inspect_resize(
                self.rt.core_mut(),
                &mut self.inspect.resize_from,
                (dw, dh),
                |target| requested.push(target),
            );
            return Ok(());
        }
        let (core, mut driver) = self.rt.split_mut();
        dispatch_inspect_one_event(
            core,
            &mut driver,
            event_idx,
            ev,
            "main",
            &mut self.inspect.last_down,
            &mut self.inspect.drag_target,
            active_drag_out,
            |_| Err(crate::MenuError::NotRunning),
            |_| {},
        )
    }
}

#[test]
fn live_inspect_resize_positive_and_negative_multi_step_land_at_exact_target() {
    // Positive multi-step resize: 1280x820 + (100, 100) over 0.2s must land at 1380x920
    // (never compounding intermediate offsets to ~2530x2070).
    let pos_events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"resize","dw":100,"dh":100,"dur":0.2}}"#,
    );
    assert!(pos_events.len() > 10, "expected multi-step eased resize, got {}", pos_events.len());
    let mut rt = new_runtime((1280.0, 820.0), 2.0);
    let mut inspect = HostInspectState::default();
    let requested = {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        let outcome = dispatch_inspect_window_batch(&mut adapter, 0, &pos_events)
            .expect("positive resize batch succeeds");
        assert_eq!(outcome.dispatched, pos_events.len());
        adapter.requested
    };
    assert_eq!(requested.first().copied(), Some((1280.0, 820.0)));
    assert_eq!(requested.last().copied(), Some((1380.0, 920.0)));
    for pair in requested.windows(2) {
        assert!(pair[1].0 >= pair[0].0 && pair[1].1 >= pair[0].1, "positive steps must be monotonic: {pair:?}");
    }
    assert_eq!(rt.core().window_viewport(), (1380.0, 920.0));
    assert_eq!(rt.core().window_scale(), 2.0);

    // Negative multi-step resize: 1280x820 + (-100, -100) over 0.2s must land at 1180x720
    // (never collapsing to ~31x1).
    let neg_events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"resize","dw":-100,"dh":-100,"dur":0.2}}"#,
    );
    let mut rt_neg = new_runtime((1280.0, 820.0), 2.0);
    let mut inspect_neg = HostInspectState::default();
    let requested_neg = {
        let mut adapter = LiveResizeAdapter::new(&mut rt_neg, &mut inspect_neg);
        dispatch_inspect_window_batch(&mut adapter, 0, &neg_events)
            .expect("negative resize batch succeeds");
        adapter.requested
    };
    assert_eq!(requested_neg.first().copied(), Some((1280.0, 820.0)));
    assert_eq!(requested_neg.last().copied(), Some((1180.0, 720.0)));
    for pair in requested_neg.windows(2) {
        assert!(pair[1].0 <= pair[0].0 && pair[1].1 <= pair[0].1, "negative steps must be monotonic: {pair:?}");
    }
    assert_eq!(rt_neg.core().window_viewport(), (1180.0, 720.0));

    // Larger negative resize over 0.6s: 1280x820 + (-380, -200) must land at 900x620 (never 1x1).
    let big_neg_events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"resize","dw":-380,"dh":-200,"dur":0.6}}"#,
    );
    let mut rt_big_neg = new_runtime((1280.0, 820.0), 1.0);
    let mut inspect_big_neg = HostInspectState::default();
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt_big_neg, &mut inspect_big_neg);
        dispatch_inspect_window_batch(&mut adapter, 0, &big_neg_events)
            .expect("large negative resize batch succeeds");
    }
    assert_eq!(rt_big_neg.core().window_viewport(), (900.0, 620.0));
}

#[test]
fn live_inspect_resize_matches_headless_step_resize_every_step() {
    let events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"events":[
            {"t":0.0,"type":"resize","dw":150,"dh":-80,"dur":0.2},
            {"t":0.5,"type":"resize","dw":-90,"dh":140,"dur":0.15}
        ]}}"#,
    );
    let mut live_rt = new_runtime((1000.0, 700.0), 1.5);
    let mut headless_rt = new_runtime((1000.0, 700.0), 1.5);
    let mut live_inspect = HostInspectState::default();
    let mut headless_from = headless_rt.core().window_viewport();

    for ev in &events {
        let Kind::Resize(dw, dh) = ev.kind else {
            panic!("expected only Resize events, got {:?}", ev.kind);
        };
        let mut requested = None;
        apply_live_inspect_resize(
            live_rt.core_mut(),
            &mut live_inspect.resize_from,
            (dw, dh),
            |target| requested = Some(target),
        );
        step_resize(headless_rt.core_mut(), &mut headless_from, (dw, dh), 1.5);
        assert_eq!(requested, Some(headless_rt.core().window_viewport()));
        assert_eq!(live_rt.core().window_viewport(), headless_rt.core().window_viewport());
    }
    assert_eq!(live_rt.core().window_viewport(), (1060.0, 760.0));
}

#[test]
fn live_inspect_resize_chained_batches_reanchor_each_gesture() {
    let mut rt = new_runtime((1280.0, 820.0), 1.0);
    let mut inspect = HostInspectState::default();

    // Chained resize gestures inside a single batch.
    let batch1 = parse_input_events(
        r#"{"jsonrpc":"2.0","id":5,"method":"input","params":{"events":[
            {"t":0.0,"type":"resize","dw":100,"dh":50,"dur":0.2},
            {"t":0.5,"type":"resize","dw":-40,"dh":70,"dur":0.2},
            {"t":1.0,"type":"resize","dw":0,"dh":-120,"dur":0.1}
        ]}}"#,
    );
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &batch1)
            .expect("chained resize batch succeeds");
    }
    assert_eq!(rt.core().window_viewport(), (1340.0, 820.0));

    // A subsequent separate input request re-anchors from the updated viewport.
    let batch2 = parse_input_events(
        r#"{"jsonrpc":"2.0","id":6,"method":"input","params":{"type":"resize","dw":-140,"dh":80,"dur":0.2}}"#,
    );
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &batch2)
            .expect("follow-up resize batch succeeds");
    }
    assert_eq!(rt.core().window_viewport(), (1200.0, 900.0));
}

#[test]
fn live_inspect_resize_clamps_bounds_handles_lazy_anchor_and_os_rounding() {
    // 1. Floor clamp at 1x1 when negative delta exceeds viewport.
    let shrink_past_zero = parse_input_events(
        r#"{"jsonrpc":"2.0","id":7,"method":"input","params":{"type":"resize","dw":-600,"dh":-500,"dur":0.1}}"#,
    );
    let mut rt = new_runtime((400.0, 300.0), 1.0);
    let mut inspect = HostInspectState::default();
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &shrink_past_zero)
            .expect("floor-clamped resize succeeds");
    }
    assert_eq!(rt.core().window_viewport(), (1.0, 1.0));

    // 2. Ceiling clamp at MAX_RESIZE_DIMENSION when positive delta overflows.
    let grow_past_max = parse_input_events(
        r#"{"jsonrpc":"2.0","id":8,"method":"input","params":{"type":"resize","dw":20000,"dh":20000,"dur":0.1}}"#,
    );
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &grow_past_max)
            .expect("ceiling-clamped resize succeeds");
    }
    assert_eq!(rt.core().window_viewport(), (MAX_RESIZE_DIMENSION, MAX_RESIZE_DIMENSION));

    // 3. Lazy anchor after an explicit window.resize clears `resize_from`.
    rt.core_mut().set_viewport((800.0, 600.0), 1.0);
    inspect.resize_from = None;
    let raw_non_zero = [Ev { t: 0.0, kind: Kind::Resize(50.0, -25.0), pos: Pos::Rel(0.0, 0.0) }];
    {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &raw_non_zero)
            .expect("lazy-anchored resize succeeds");
    }
    assert_eq!(rt.core().window_viewport(), (850.0, 575.0));

    // 4. Interleaved OS WindowEvent::Resized rounding between paced steps does not drift.
    let paced_events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":9,"method":"input","params":{"type":"resize","dw":100,"dh":60,"dur":0.2}}"#,
    );
    let mut rt_paced = new_runtime((1280.0, 820.0), 1.0);
    let mut inspect_paced = HostInspectState::default();
    for ev in &paced_events {
        let Kind::Resize(dw, dh) = ev.kind else {
            panic!("expected Resize event");
        };
        apply_live_inspect_resize(
            rt_paced.core_mut(),
            &mut inspect_paced.resize_from,
            (dw, dh),
            |_| {},
        );
        // Simulate OS rounding the intermediate viewport to integer points.
        let (w, h) = rt_paced.core().window_viewport();
        rt_paced.core_mut().set_viewport((w.round(), h.round()), 1.0);
    }
    assert_eq!(rt_paced.core().window_viewport(), (1380.0, 880.0));

    // 5. Overflowing f64->f32 infinity deltas still emit (0, 0) on step 0 to reset the anchor.
    let overflow_events = parse_input_events(
        r#"{"jsonrpc":"2.0","id":10,"method":"input","params":{"type":"resize","dw":1e300,"dh":-1e300,"dur":0.1}}"#,
    );
    assert!(matches!(overflow_events.first().map(|e| &e.kind), Some(Kind::Resize(dw, dh)) if (*dw, *dh) == (0.0, 0.0)));
    rt.core_mut().set_viewport((500.0, 400.0), 1.0);
    inspect.resize_from = Some((123.0, 456.0));
    let first_requested = {
        let mut adapter = LiveResizeAdapter::new(&mut rt, &mut inspect);
        dispatch_inspect_window_batch(&mut adapter, 0, &overflow_events)
            .expect("overflowing resize batch succeeds");
        adapter.requested.first().copied()
    };
    assert_eq!(first_requested, Some((500.0, 400.0)));
    assert_eq!(inspect.resize_from, Some((500.0, 400.0)));
    assert_eq!(rt.core().window_viewport(), (MAX_RESIZE_DIMENSION, 1.0));
}

#[test]
fn live_inspect_async_clipboard_settlement_redraw_touch_and_offscreen_wait() {
    use super::super::PendingKind;
    use super::super::offscreen::OFFSCREEN_FALLBACK_DELAY;
    use super::{fallback_instant_for_state, mark_inspect_surface_dirty};
    use crate::tooling::inspect_socket::protocol::WaitCondition;
    use crate::window::surface::{LoopFrame, TimerFrame, TouchKind};

    let mut rt = Runtime::new(
        Option::<Vec<u8>>::None,
        |_: &Option<Vec<u8>>, _: &mut Cx<Option<Vec<u8>>>| crate::el().key("root").w_full().h_full(),
        (320.0, 200.0),
        Env { scale: 1.0, system_dark: false },
    );
    rt.frame(0.0);

    // Live desktop windows start with no memory clipboard so OS clipboard reads stay intact.
    assert!(!rt.core().has_memory_clipboard());
    assert!(!rt.core().has_pending_clipboard());
    assert!(PendingKind::InputAck { dispatched: 1, touched_keys: Vec::new() }.is_settled(rt.core()));
    assert!(PendingKind::ActionAck { action: "click", revision: 1 }.is_settled(rt.core()));

    // Queue an async clipboard format read without a memory clipboard (simulating OS worker I/O).
    rt.update(|_, tx| {
        tx.read_clipboard_format("application/x-live", |s: &mut Option<Vec<u8>>, data, _| {
            *s = data;
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().has_pending_clipboard());
    assert!(!PendingKind::InputAck { dispatched: 1, touched_keys: Vec::new() }.is_settled(rt.core()));
    assert!(!PendingKind::ActionAck { action: "click", revision: 1 }.is_settled(rt.core()));
    assert!(PendingKind::Wait.is_settled(rt.core()));

    // Mirror Host::is_inspect_idle(): idle wait must not match while clipboard work is pending.
    let idle_cond = WaitCondition { idle: true, ..Default::default() };
    let simulated_host_idle = !rt.core().has_pending_clipboard()
        && !rt.core().has_pending_input()
        && !rt.core().stale();
    assert!(!simulated_host_idle);
    assert!(!idle_cond.matches(rt.core(), 1, simulated_host_idle));

    // Draining outbound requests to the OS worker keeps the pending callback active until settled.
    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 1);
    assert!(rt.core().has_pending_clipboard());
    assert!(!PendingKind::InputAck { dispatched: 1, touched_keys: Vec::new() }.is_settled(rt.core()));

    // Delivering the reply queues the callback for the next frame; InputAck stays parked until drawn.
    assert!(rt.complete_clipboard_format_read(reqs[0].id, Some(b"live-bytes".to_vec())));
    assert!(rt.core().has_pending_clipboard());
    assert!(rt.core().has_pending_input());
    assert!(!PendingKind::InputAck { dispatched: 1, touched_keys: Vec::new() }.is_settled(rt.core()));

    // Next frame executes the callback and clears pending clipboard/input/stale state.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.as_deref(), Some(&b"live-bytes"[..]));
    assert!(!rt.core().has_pending_clipboard());
    assert!(!rt.core().has_pending_input());
    assert!(!rt.core().stale());
    assert!(PendingKind::InputAck { dispatched: 1, touched_keys: Vec::new() }.is_settled(rt.core()));
    assert!(PendingKind::ActionAck { action: "click", revision: 1 }.is_settled(rt.core()));
    assert!(idle_cond.matches(rt.core(), 2, true));

    // Live inspector redraws must clear quiet timer state and mark LoopFrame touched.
    let mut timer_frame = TimerFrame::default();
    timer_frame.asked_quiet_app();
    let mut loop_frame = LoopFrame::default();
    assert!(loop_frame.is_untouched());
    mark_inspect_surface_dirty(&mut timer_frame, &mut loop_frame);
    assert!(!timer_frame.take_quiet(), "inspector redraw must clear quiet timer state");
    assert_eq!(loop_frame.take_touch(), TouchKind::Other);

    // Offscreen Wait fallback arms for non-frame waits (e.g. idle/key/text) whenever offscreen is available.
    let now = crate::time::now();
    assert!(idle_cond.frame.is_none());
    assert_eq!(fallback_instant_for_state(false, true, now), None);
    assert_eq!(fallback_instant_for_state(true, true, now), Some(now));
    assert_eq!(
        fallback_instant_for_state(true, false, now),
        now.checked_add(OFFSCREEN_FALLBACK_DELAY),
    );
}

#[test]
fn live_inspect_offscreen_fallback_advances_or_disarms_without_busy_loop() {
    use super::super::offscreen::OFFSCREEN_FALLBACK_DELAY;
    use super::{fallback_instant_for_state, next_offscreen_fallback_at};

    let t0 = crate::time::now();
    // An occluded window arms an immediate first fallback attempt at `t0`.
    let mut fallback_at = fallback_instant_for_state(true, true, t0);
    assert_eq!(fallback_at, Some(t0));

    // When a due fallback attempt fails while offscreen rendering is still available (e.g. 0x0
    // transient size), `fallback_at` must advance strictly into the future instead of staying
    // expired at `t0` in a busy loop.
    fallback_at = next_offscreen_fallback_at(true, t0);
    let t1 = fallback_at.expect("still-available offscreen backs off by OFFSCREEN_FALLBACK_DELAY");
    assert_eq!(t1, t0 + OFFSCREEN_FALLBACK_DELAY);
    assert!(t1 > t0, "backoff instant must be strictly after now");

    // Repeated due attempts keep advancing strictly forward, never sticking at `<= now`.
    let t2 = next_offscreen_fallback_at(true, t1).expect("second backoff instant");
    assert_eq!(t2, t1 + OFFSCREEN_FALLBACK_DELAY);
    assert!(t2 > t1);

    // When offscreen rendering becomes unavailable (e.g. GPU lost or released), `fallback_at`
    // disarms completely to `None` so the event loop sleeps until the wait's own deadline.
    assert_eq!(next_offscreen_fallback_at(false, t2), None);
}

#[test]
fn live_inspect_resize_applies_immediate_wayland_surface_and_clamped_viewport() {
    use super::plan_live_inspect_resize;
    use crate::window::host::stepping::apply_immediate_resize;
    use crate::window::surface::CPU_MAX_SURFACE_DIM;

    // Pure anchor and clamping behavior of `plan_live_inspect_resize`.
    let mut resize_from = None;
    assert_eq!(plan_live_inspect_resize((800.0, 600.0), &mut resize_from, (0.0, 0.0), 1.0, CPU_MAX_SURFACE_DIM), (800.0, 600.0));
    assert_eq!(resize_from, Some((800.0, 600.0)));
    assert_eq!(plan_live_inspect_resize((800.0, 600.0), &mut resize_from, (200.0, 100.0), 1.0, CPU_MAX_SURFACE_DIM), (1000.0, 700.0));
    assert_eq!(plan_live_inspect_resize((800.0, 600.0), &mut resize_from, (f32::NAN, -1000.0), 1.0, CPU_MAX_SURFACE_DIM), (800.0, 1.0));
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut resize_from, (MAX_RESIZE_DIMENSION + 500.0, 0.0), 1.0, CPU_MAX_SURFACE_DIM),
        (MAX_RESIZE_DIMENSION, 600.0)
    );
    resize_from = None;
    assert_eq!(plan_live_inspect_resize((1000.0, 700.0), &mut resize_from, (50.0, -25.0), 1.0, CPU_MAX_SURFACE_DIM), (1050.0, 675.0));
    assert_eq!(resize_from, Some((1000.0, 700.0)));

    // Synchronous Wayland commit (`Some(phys)`) at 1.25x updates drawable and viewport together.
    let mut rt = new_runtime((1000.0, 700.0), 1.25);
    let mut surface = (1250u32, 875u32);
    let mut frame_move = None;
    let mut anchor = Some((1000.0, 700.0));
    let target = plan_live_inspect_resize(rt.core().window_viewport(), &mut anchor, (-100.0, -99.0), 1.25, CPU_MAX_SURFACE_DIM);
    assert_eq!(target, (900.0, 601.0));
    let changed = apply_immediate_resize(rt.core_mut(), &mut frame_move, (1125, 751), 1.25, |next| {
        let resized = surface != next;
        surface = next;
        (resized, surface)
    });
    assert!(changed);
    assert_eq!(surface, (1125, 751));
    assert_eq!(rt.core().window_viewport(), (900.0, 600.8));

    // When Wayland rejects/clamps a resize (e.g. tiled/maximized returning unchanged `phys`),
    // both surface and viewport stay at the committed size rather than drifting to `target`.
    let clamped_target = plan_live_inspect_resize(rt.core().window_viewport(), &mut anchor, (-300.0, -200.0), 1.25, CPU_MAX_SURFACE_DIM);
    assert_eq!(clamped_target, (700.0, 500.0));
    let changed = apply_immediate_resize(rt.core_mut(), &mut frame_move, (1125, 751), 1.25, |next| {
        let resized = surface != next;
        surface = next;
        (resized, surface)
    });
    assert!(!changed);
    assert_eq!(surface, (1125, 751));
    assert_eq!(rt.core().window_viewport(), (900.0, 600.8));

    // Asynchronous platforms (`None`) still fall back to updating `rt` directly without touching `surface`.
    let mut requested = None;
    apply_live_inspect_resize(rt.core_mut(), &mut anchor, (-300.0, -200.0), |t| requested = Some(t));
    assert_eq!(requested, Some((700.0, 500.0)));
    assert_eq!(surface, (1125, 751));
    assert_eq!(rt.core().window_viewport(), (700.0, 500.0));
}

#[test]
fn plan_live_inspect_resize_clamps_to_physical_surface_limit_across_scales() {
    use super::plan_live_inspect_resize;

    let mut anchor = None;
    // 2.0x HiDPI: floor(16_384 / 2.0) = 8_192 (8_192 * 2.0 = 16_384 <= 16_384).
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (20_000.0, 20_000.0), 2.0, 16_384),
        (8_192.0, 8_192.0)
    );
    // 1.5x fractional: floor(16_384 / 1.5) = 10_922 (round(10_922 * 1.5) = 16_383 <= 16_384).
    let scaled_15 =
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (20_000.0, 20_000.0), 1.5, 16_384);
    assert_eq!(scaled_15, (10_922.0, 10_922.0));
    assert!((f64::from(scaled_15.0) * 1.5).round() <= 16_384.0);
    // Smaller GPU texture limit (8_192) clamps proportionally.
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (20_000.0, 20_000.0), 1.5, 8_192),
        (5_461.0, 5_461.0)
    );
    // Sub-1.0 scale and larger GPU limit still stay capped at MAX_RESIZE_DIMENSION.
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (40_000.0, 40_000.0), 0.5, 16_384),
        (MAX_RESIZE_DIMENSION, MAX_RESIZE_DIMENSION)
    );
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (40_000.0, 40_000.0), 1.0, 32_768),
        (MAX_RESIZE_DIMENSION, MAX_RESIZE_DIMENSION)
    );
    // Non-positive and non-finite scales fall back to 1.0 without panicking.
    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            plan_live_inspect_resize((800.0, 600.0), &mut anchor, (20_000.0, 0.0), bad_scale, 8_192),
            (8_192.0, 600.0)
        );
    }
    // Huge scale where floor(max_physical / scale) < 1 clamps safely to 1.0.
    assert_eq!(
        plan_live_inspect_resize((800.0, 600.0), &mut anchor, (20_000.0, 20_000.0), 32_768.0, 16_384),
        (1.0, 1.0)
    );
}
