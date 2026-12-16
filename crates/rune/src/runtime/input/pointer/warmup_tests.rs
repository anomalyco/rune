use super::*;
use super::warmup::{InputWarmupScratch, WarmupStage};
use crate::runtime::input::hit::GRID_THRESHOLD;
use crate::runtime::selection::selectable::phase;
use crate::{Drag, ScrollSpec, TextEdit, TextStyle, col, el, text, text_input};

struct LiveState {
    edit: TextEdit,
    presses: usize,
    drags: usize,
    hover_changes: usize,
}

impl Default for LiveState {
    fn default() -> Self {
        Self {
            edit: TextEdit::new("hello world"),
            presses: 0,
            drags: 0,
            hover_changes: 0,
        }
    }
}

fn live_view(s: &LiveState, _: &mut Cx<LiveState>) -> El {
    let field = text_input(&s.edit, TextStyle::new(13.0, 400.0))
        .key("field")
        .label("Live field")
        .w_full()
        .h(28.0)
        .on_edit(|s: &mut LiveState| &mut s.edit);
    let selectable = text("selectable sample line")
        .key("sel")
        .font(TextStyle::new(14.0, 400.0))
        .w_full()
        .selectable(true);
    let btn = el()
        .key("btn")
        .label("Live button")
        .size(160.0, 28.0)
        .on_press(|s: &mut LiveState| s.presses += 1)
        .on_hover_change(|s: &mut LiveState, _, _| s.hover_changes += 1);
    let dragger = el()
        .key("dragger")
        .label("Live dragger")
        .size(160.0, 28.0)
        .on_drag(|s: &mut LiveState, _: &mut Drag, _| s.drags += 1);
    let list = col()
        .key("live_list")
        .w_full()
        .h(120.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .children((0..16).map(|i| el().key(format!("live_row_{i}")).w_full().h(24.0)));

    col()
        .size(300.0, 300.0)
        .child(field)
        .child(selectable)
        .child(btn)
        .child(dragger)
        .child(list)
}

#[test]
fn warmup_stages_exercise_hit_grid_press_release_scroll_and_desktop_pointer() {
    let mut scratch = Box::new(InputWarmupScratch::new());
    assert!(scratch.core().wall_start.is_some(), "scratch runtime must set wall_start");

    let d1 = scratch.run_stage(WarmupStage::TouchDownAndHit);
    assert!(scratch.hits_len() >= GRID_THRESHOLD, "expected >= {GRID_THRESHOLD} hits, got {}", scratch.hits_len());
    assert!(scratch.hits_grid_rebuilds() >= 1, "Stage 1 must build the lazy spatial hit grid");
    assert!(scratch.pressing(), "Stage 1 must hold press on touch down");
    assert!(scratch.touching(), "Stage 1 must keep finger touching until Stage 2");

    let d2 = scratch.run_stage(WarmupStage::TouchReleaseAndSelection);
    assert!(!scratch.pressing(), "Stage 2 must release the held press");
    assert!(!scratch.touching(), "Stage 2 must end the active touch");
    assert!(scratch.presses() >= 1, "Stage 2 must commit the tapped target press");

    let d3 = scratch.run_stage(WarmupStage::ScrollAndDesktopPointer);
    assert!(scratch.drags() >= 1, "Stage 3 must exercise on_drag");
    assert!(scratch.scroll_y() > 0.0, "Stage 3 must exercise touch pan / wheel scroll");
    assert!(scratch.presses() >= 2, "Stage 3 must exercise desktop pointer press/release");
    assert!(!scratch.pressing());
    assert!(!scratch.touching());
    assert_ne!((d1, d2, d3), (0, 0, 0));

    // Dropping the boxed scratch runtime frees all owned buffers and procwatch leases.
    drop(scratch);
}

#[test]
fn warmup_is_strictly_isolated_from_live_runtime_and_thread_state() {
    crate::el::InputSpec::clear_pool();
    let mut live = Runtime::new(LiveState::default(), live_view, (300.0, 300.0), Env::new(true, 1.0));
    live.set_wheel_glide(false);
    live.frame(0.0);

    // Establish non-trivial live state: focus, caret/IME area, pooled InputSpec entry, selectable
    // text selection, hover, scroll, and PrimaryPointer::Touch.
    live.update(|s, tx| {
        s.edit.insert("!");
        tx.focus("field", true);
    });
    live.frame(1.0 / 60.0);
    live.update(|_, tx| tx.select_text("sel", 0..10));
    let (bx, by) = live.find("btn").expect("live btn");
    live.pointer_move(bx, by);
    let (lx, ly) = live.find("live_list").expect("live list");
    live.wheel(lx, ly, -40.0);
    live.frame(1.0 / 60.0);
    assert!(live.core_mut().host.set_primary_pointer(crate::runtime::cx::PrimaryPointer::Touch));

    // Record exact live state snapshot before warmup.
    let presses_before = live.state.presses;
    let drags_before = live.state.drags;
    let hovers_before = live.state.hover_changes;
    let focus_before = live.core().kbd.focus.clone();
    let ime_before = live.ime_area();
    let caret_before = live.core().edit.caret.clone();
    let sel_before = live.selected_text();
    let copy_before = live.copy_text();
    let hovered_before = live.core().pointer.hovered.clone();
    let scroll_before = live.scroll_offset_f64("live_list");
    let primary_before = live.core().host.primary_pointer;
    let commits_before = crate::runtime_commit_generation();
    let input_pool_before = crate::el::InputSpec::pool_len();
    let gauges_before = (
        live.core().paint.paint_gauge.bytes(),
        live.core().paint.interaction_gauge.bytes(),
        live.core().commit.virtuals_gauge_bytes(),
        live.core().commit.scene_gauge_bytes(),
    );
    assert!(focus_before.path().is_some(), "live field should be focused");
    assert!(ime_before.is_some(), "live field should report caret IME area");
    assert_eq!(input_pool_before, 1, "live field edit should populate shared InputSpec pool");
    assert_eq!(sel_before.as_deref(), Some("selectable"));
    assert!(hovered_before.is_some(), "live button should be hovered");
    assert!(scroll_before.is_some_and(|(_, y)| y > 0.0), "live list should be scrolled");

    // Run all three warmup stages while the live runtime exists on the same thread.
    let mut scratch = Box::new(InputWarmupScratch::new());
    let _ = scratch.run_stage(WarmupStage::TouchDownAndHit);
    assert_eq!(
        crate::runtime_commit_generation(),
        commits_before,
        "Stage 1 must restore thread-local COMMITS"
    );
    // Scratch runtime must detach itself from THREAD_RUNTIMES immediately after each stage so
    // live runtimes can still observe `mark_at_rest() == true` between idle slices.
    assert!(
        live.core().host.companion.mark_at_rest(),
        "scratch runtime must not block live mark_at_rest() between stages"
    );

    let _ = scratch.run_stage(WarmupStage::TouchReleaseAndSelection);
    assert_eq!(crate::runtime_commit_generation(), commits_before);
    assert!(live.core().host.companion.mark_at_rest());

    let _ = scratch.run_stage(WarmupStage::ScrollAndDesktopPointer);
    assert_eq!(crate::runtime_commit_generation(), commits_before);
    assert!(live.core().host.companion.mark_at_rest());
    drop(scratch);

    // Every piece of live runtime state and per-runtime procwatch heap accounting is untouched.
    assert_eq!(live.state.presses, presses_before, "zero live on_press callbacks");
    assert_eq!(live.state.drags, drags_before, "zero live on_drag callbacks");
    assert_eq!(live.state.hover_changes, hovers_before, "zero live hover callbacks");
    assert_eq!(live.core().kbd.focus, focus_before, "live focus unchanged");
    assert_eq!(live.ime_area(), ime_before, "live caret IME area unchanged");
    assert_eq!(live.core().edit.caret, caret_before, "live caret unchanged");
    assert_eq!(live.selected_text(), sel_before, "live selection unchanged");
    assert_eq!(live.copy_text(), copy_before, "live copy text unchanged");
    assert_eq!(live.core().pointer.hovered, hovered_before, "live hover unchanged");
    assert_eq!(live.scroll_offset_f64("live_list"), scroll_before, "live scroll unchanged");
    assert_eq!(live.core().host.primary_pointer, primary_before, "live PrimaryPointer unchanged");
    assert_eq!(crate::runtime_commit_generation(), commits_before, "commit_generation() unchanged");
    assert_eq!(
        crate::el::InputSpec::pool_len(),
        input_pool_before,
        "dropping InputWarmupScratch must preserve the live thread's shared InputSpec pool",
    );
    assert_eq!(
        (
            live.core().paint.paint_gauge.bytes(),
            live.core().paint.interaction_gauge.bytes(),
            live.core().commit.virtuals_gauge_bytes(),
            live.core().commit.scene_gauge_bytes(),
        ),
        gauges_before,
        "live runtime procwatch heap leases unchanged",
    );
}

#[test]
fn plain_tap_release_fast_exit_matches_full_selection_release_semantics() {
    let mut rt = Runtime::new(LiveState::default(), live_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Plain tap fast-exit: Phase::Empty + idle edge scroll + no pending caret seek + no frozen
    //    texts resets goal_x/affinity without bumping selection revision or stepping edge scroll.
    assert!(rt.core().edit.selectable.edge.is_idle());
    rt.core_mut().edit.selectable.goal_x = Some(42.0);
    rt.core_mut().edit.selectable.affinity = crate::text::Affinity::Upstream;
    let rev_before = rt.core().edit.selectable.revision;

    rt.core_mut().select_step(phase::Event::Release);

    assert_eq!(rt.core().edit.selectable.goal_x, None);
    assert_eq!(rt.core().edit.selectable.affinity, crate::text::Affinity::Downstream);
    assert_eq!(rt.core().edit.selectable.revision, rev_before);
    assert!(matches!(rt.core().edit.selectable.phase, phase::Phase::Empty));
    assert!(rt.core().edit.selectable.edge.is_idle());

    // 2. Non-empty Dragging selection must NOT take the fast-exit: Release transitions Dragging -> Placed.
    rt.core_mut().select_step(phase::Event::Press {
        path: "root/sel".to_owned(),
        content: "selectable sample line".to_owned(),
        unit: crate::runtime::selection::selectable::Unit::Char,
        origin: (0, 10),
    });
    assert!(matches!(rt.core().edit.selectable.phase, phase::Phase::Dragging { .. }));
    rt.core_mut().select_step(phase::Event::Release);
    assert!(
        matches!(rt.core().edit.selectable.phase, phase::Phase::Placed(_)),
        "active selection drag must still transition to Placed on Release",
    );

    // 3. Clearing returns to Phase::Empty and stop_edge_scroll remains safe when already idle.
    rt.core_mut().select_step(phase::Event::Clear);
    assert!(matches!(rt.core().edit.selectable.phase, phase::Phase::Empty));
    rt.core_mut().edit.stop_edge_scroll();
    assert!(rt.core().edit.selectable.edge.is_idle());
}
