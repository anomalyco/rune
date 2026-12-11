use std::time::Duration;

use rune::time::Instant;
use rune::{Cx, El, Env, FrameOutcome, FrameStage, Runtime, StageBoundary, col};

use super::*;
use crate::{MemorySample, Usage};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mem_sample(at: Instant, resident_mb: u64, heap_mb: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_mb * 1024 * 1024);
    usage.resident_peak = Some((resident_mb + 12) * 1024 * 1024);
    usage.anonymous_resident = Some(resident_mb.saturating_sub(16) * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(heap_mb * 1024 * 1024),
    }
}

fn push_drawn_frame(panel: &PerfPanelState, at: Instant, seq: u64) {
    let obs = panel.observer();
    let dur = Duration::from_secs_f64(3.0 / 1_000.0);
    obs.observe_stage_parts_for_test(at, FrameStage::Paint, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, FrameStage::Paint, StageBoundary::End, Some(seq));
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(2.0),
        Some(1.0),
        Some(Duration::from_millis(2)),
        None,
    );
}

struct DockHarness {
    panel: PerfPanelState,
    auto_compact: bool,
    viewport_override: Option<[f32; 2]>,
    actions: Vec<PerfAction>,
}

fn dock_view(s: &DockHarness, cx: &mut Cx<DockHarness>) -> El {
    let mut builder = PerfPanel::new(&s.panel).auto_compact(s.auto_compact);
    if let Some([w, h]) = s.viewport_override {
        builder = builder.viewport(w, h);
    }
    col().w_full().h_full().child(
        builder.view(cx, |h: &mut DockHarness, act, _tx| {
            h.actions.push(act);
        }),
    )
}

fn elem_by_key<'a>(elems: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elems
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn click_key(rt: &mut Runtime<DockHarness>, key: &str) -> Vec<PerfAction> {
    rt.state.actions.clear();
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("missing interactive control key {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    std::mem::take(&mut rt.state.actions)
}

fn make_ready_panel(
    base: Instant,
    layout: PerfLayout,
) -> (PerfPanelState, PerfProcessFeed) {
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    assert!(feed.push_sample(mem_sample(base, 130, 65)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 132, 66)));

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(layout);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_frame(&panel, at_ms(base, 20), 1);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    (panel, feed)
}

#[test]
fn portrait_side_dock_recovers_via_rt_flip_without_lock_in() {
    let base = launch_origin();
    let (panel, feed) = make_ready_panel(base, PerfLayout::BottomFull);

    let mut rt = Runtime::new(
        DockHarness {
            panel,
            auto_compact: true,
            viewport_override: None,
            actions: Vec::new(),
        },
        dock_view,
        (408.0, 890.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.find("perf-bottom-full").is_some());
    assert!(rt.find("bf-flip").is_some());

    // Side-docking on a portrait phone (< 508 pt) saves RightFull and renders RightTape.
    let actions = click_key(&mut rt, "bf-flip");
    assert_eq!(actions, vec![PerfAction::SetLayout(PerfLayout::RightFull)]);
    assert_eq!(
        rt.state
            .panel
            .apply_action(actions[0], at_ms(base, 450), &feed),
        None
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.panel.layout(), PerfLayout::RightFull);
    assert!(rt.find("perf-right-tape").is_some());
    assert!(rt.find("perf-right-full").is_none());
    assert!(rt.find("perf-right-toggle").is_none());
    assert!(rt.find("rt-flip").is_some());

    // Verify rt-flip and close fit cleanly inside the 52 pt RightTape card without overlap.
    let elems = rt.elements();
    let card = elem_by_key(&elems, "perf-right-card").rect;
    let flip = elem_by_key(&elems, "rt-flip").rect;
    let close = elem_by_key(&elems, "perf-right-close").rect;
    assert!(flip[0] >= card[0] - 0.5, "flip={flip:?} card={card:?}");
    assert!(
        flip[0] + flip[2] <= close[0] + 0.5,
        "rt-flip overlapped close: flip={flip:?} close={close:?}"
    );
    assert!(
        close[0] + close[2] <= card[0] + card[2] + 0.5,
        "close overflowed card: close={close:?} card={card:?}"
    );

    // Clicking rt-flip returns directly to BottomFull.
    let actions = click_key(&mut rt, "rt-flip");
    assert_eq!(actions, vec![PerfAction::SetLayout(PerfLayout::BottomFull)]);
    assert_eq!(
        rt.state
            .panel
            .apply_action(actions[0], at_ms(base, 500), &feed),
        None
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.panel.layout(), PerfLayout::BottomFull);
    assert!(rt.find("perf-bottom-full").is_some());
    assert!(rt.find("perf-right-tape").is_none());

    rt.state.panel.close();
}

#[test]
fn portrait_saved_right_tape_updates_dock_memo_and_recovers_to_bottom_tape() {
    let base = launch_origin();
    let (panel, feed) = make_ready_panel(base, PerfLayout::RightFull);

    let mut rt = Runtime::new(
        DockHarness {
            panel,
            auto_compact: true,
            viewport_override: None,
            actions: Vec::new(),
        },
        dock_view,
        (408.0, 890.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    rt.frame(0.0);
    assert_eq!(
        click_key(&mut rt, "rt-flip"),
        vec![PerfAction::SetLayout(PerfLayout::BottomFull)]
    );

    // Switching saved layout from RightFull -> RightTape while both render as forced-compact
    // RightTape must invalidate the dock memo and target BottomTape instead of BottomFull.
    rt.state.panel.set_layout(PerfLayout::RightTape);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());

    let actions = click_key(&mut rt, "rt-flip");
    assert_eq!(actions, vec![PerfAction::SetLayout(PerfLayout::BottomTape)]);
    assert_eq!(
        rt.state
            .panel
            .apply_action(actions[0], at_ms(base, 500), &feed),
        None
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.panel.layout(), PerfLayout::BottomTape);
    assert!(rt.find("perf-bottom-tape").is_some());
    assert!(rt.find("perf-bottom-toggle").is_some());

    // Even on a short + narrow viewport (408x260), rt-flip remains available in RightTape.
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.state.viewport_override = Some([408.0, 260.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-right-tape").is_some());
    assert!(rt.find("perf-right-toggle").is_none());
    assert!(rt.find("rt-flip").is_some());

    rt.state.panel.close();
}

#[test]
fn wide_right_tape_and_non_auto_compact_preserve_existing_dock_controls() {
    let base = launch_origin();
    let (panel, _feed) = make_ready_panel(base, PerfLayout::RightTape);

    let mut rt = Runtime::new(
        DockHarness {
            panel,
            auto_compact: true,
            viewport_override: Some([1_100.0, 680.0]),
            actions: Vec::new(),
        },
        dock_view,
        (1_100.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Wide RightTape keeps its expand chevron and omits rt-flip.
    assert!(rt.find("perf-right-tape").is_some());
    assert!(rt.find("perf-right-toggle").is_some());
    assert!(rt.find("rt-flip").is_none());

    // Rotating / narrowing below 508 pt swaps the absent expand chevron for rt-flip.
    rt.state.viewport_override = Some([408.0, 680.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-right-toggle").is_none());
    assert!(rt.find("rt-flip").is_some());

    // Widening back restores expand chevron and removes rt-flip.
    rt.state.viewport_override = Some([1_100.0, 680.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-right-toggle").is_some());
    assert!(rt.find("rt-flip").is_none());

    // With auto_compact disabled, narrow RightFull stays expanded and keeps rf-flip.
    rt.state.auto_compact = false;
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.state.viewport_override = Some([408.0, 680.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-right-full").is_some());
    assert!(rt.find("rf-flip").is_some());
    assert!(rt.find("rt-flip").is_none());

    rt.state.panel.close();
}
