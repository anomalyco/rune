//! `App::on_frame_stage`, `App::on_window_key`, and `App::on_window_focus`: zero-cost unset
//! defaults, `WindowSpec` inheritance/override, balanced nesting, re-entrancy & panic safety,
//! sequence correlation with `FrameEncoded`, and real `Runtime` / `rune-text` stage emission.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::frame::encoded::{FrameReports, OnFrameEncoded};
use crate::{App, AppSpec, Env, FrameOutcome, Runtime, WindowSpec, el, text};

fn spec() -> AppSpec<()> {
    AppSpec::new("stage-test", (160.0, 120.0), || (), |_, _| el())
}

#[test]
fn unset_hooks_are_none_and_do_not_activate_stage_tracking() {
    let app = App::new(spec());
    assert!(app.observability.on_frame_stage.is_none());
    assert!(app.observability.on_window_key.is_none());
    assert!(app.observability.on_window_focus.is_none());
    let win = WindowSpec::new("plain", spec());
    assert!(win.app.observability.on_frame_stage.is_none());
    assert!(win.app.observability.on_window_key.is_none());
    assert!(win.app.observability.on_window_focus.is_none());

    let mut obs = new_host_observability(WindowObservability::default(), Some("plain"));
    assert!(!obs.wants_stages());
    assert!(!active());
    {
        let _scope = obs.scope_stages(Some(0));
        assert!(!active(), "unset on_frame_stage must leave TLS flag false");
        let _guard = StageGuard::enter(FrameStage::Redraw);
    }
    obs.report_key(true, false, false, None);
    obs.report_focus(true);
    let reports = FrameReports::with_presented_seq(None, false, Some("plain"));
    assert_eq!(reports.next_seq(), None);
}

#[test]
fn window_spec_inherits_and_overrides_observability_hooks() {
    let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let a1 = log.clone();
    let a2 = log.clone();
    let a3 = log.clone();
    let mut w1 = WindowSpec::from_app(
        "main",
        App::new(spec())
            .on_frame_stage(move |_| a1.borrow_mut().push("app-stage"))
            .on_window_key(move |_| a2.borrow_mut().push("app-key"))
            .on_window_focus(move |_| a3.borrow_mut().push("app-focus")),
    );
    let mut obs1 = new_host_observability(w1.app.observability.take(), Some("main"));
    {
        let _s = obs1.scope_stages(Some(0));
        emit(FrameStage::Acquire, StageBoundary::Begin);
    }
    obs1.report_key(true, false, true, None);
    obs1.report_focus(true);
    assert_eq!(*log.borrow(), ["app-stage", "app-key", "app-focus"]);

    let wlog: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let b1 = wlog.clone();
    let b2 = wlog.clone();
    let b3 = wlog.clone();
    let mut w2 = WindowSpec::from_app(
        "inspector",
        App::new(spec())
            .on_frame_stage(|_| unreachable!())
            .on_window_key(|_| unreachable!())
            .on_window_focus(|_| unreachable!()),
    )
    .on_frame_stage(move |_| b1.borrow_mut().push("win-stage"))
    .on_window_key(move |_| b2.borrow_mut().push("win-key"))
    .on_window_focus(move |_| b3.borrow_mut().push("win-focus"));
    let mut obs2 = new_host_observability(w2.app.observability.take(), Some("inspector"));
    {
        let _s = obs2.scope_stages(Some(0));
        emit(FrameStage::Acquire, StageBoundary::Begin);
    }
    obs2.report_key(false, true, false, None);
    obs2.report_focus(false);
    assert_eq!(*wlog.borrow(), ["win-stage", "win-key", "win-focus"]);
}

#[test]
fn window_key_and_focus_report_non_sensitive_metadata_and_timestamps() {
    let keys = Rc::new(RefCell::new(Vec::<WindowKeyEvent>::new()));
    let focuses = Rc::new(RefCell::new(Vec::<WindowFocusEvent>::new()));
    let k_sink = keys.clone();
    let f_sink = focuses.clone();
    let mut app = App::new(spec())
        .on_window_key(move |e| k_sink.borrow_mut().push(e.clone()))
        .on_window_focus(move |e| f_sink.borrow_mut().push(e.clone()));
    let mut obs = new_host_observability(app.observability.take(), Some("editor"));

    let os_time = crate::time::now();
    obs.report_key(true, false, true, Some(os_time));
    obs.report_key(true, true, true, Some(os_time));
    obs.report_key(false, false, false, None);
    obs.report_focus(true);
    obs.report_focus(false);

    let keys = keys.borrow();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0].window(), Some("editor"));
    assert!((keys[0].pressed(), keys[0].repeat(), keys[0].has_focus()) == (true, false, true));
    assert_eq!(keys[0].input_time(), Some(os_time));
    assert!(keys[0].at() >= os_time);
    assert_eq!((keys[1].pressed(), keys[1].repeat(), keys[1].has_focus()), (true, true, true));
    assert_eq!((keys[2].pressed(), keys[2].repeat(), keys[2].has_focus(), keys[2].input_time()), (false, false, false, None));

    let focuses = focuses.borrow();
    assert_eq!(focuses.len(), 2);
    assert_eq!((focuses[0].window(), focuses[0].focused()), (Some("editor"), true));
    assert_eq!((focuses[1].window(), focuses[1].focused()), (Some("editor"), false));
    assert!(focuses[1].at() >= focuses[0].at());
}

#[test]
fn stage_guards_nest_cleanly_guard_reentrancy_and_recover_from_panic() {
    let seen = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary, Option<u64>)>::new()));
    let sink = seen.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| {
        sink.borrow_mut().push((e.stage(), e.boundary(), e.seq()));
        // Re-entering emit from inside the callback must be ignored, never double-borrow or recurse.
        emit(FrameStage::Submit, StageBoundary::Begin);
    });
    let obs = new_host_observability(app.observability.take(), Some("main"));

    {
        let _scope = obs.scope_stages(Some(7));
        let mut redraw = StageGuard::enter(FrameStage::Redraw);
        {
            let _dl = StageGuard::enter(FrameStage::DisplayLink);
        }
        {
            let _acq = StageGuard::enter(FrameStage::Acquire);
        }
        redraw.end();
        redraw.end(); // idempotent
    }
    assert!(!active(), "TLS active flag must clear after scope drops");
    assert_eq!(
        *seen.borrow(),
        [
            (FrameStage::Redraw, StageBoundary::Begin, Some(7)),
            (FrameStage::DisplayLink, StageBoundary::Begin, Some(7)),
            (FrameStage::DisplayLink, StageBoundary::End, Some(7)),
            (FrameStage::Acquire, StageBoundary::Begin, Some(7)),
            (FrameStage::Acquire, StageBoundary::End, Some(7)),
            (FrameStage::Redraw, StageBoundary::End, Some(7)),
        ]
    );

    // Panic recovery: hook returns to HostObservability and TLS resets.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _scope = obs.scope_stages(Some(8));
        let _redraw = StageGuard::enter(FrameStage::Redraw);
        panic!("simulated stage panic");
    }));
    assert!(panicked.is_err());
    assert!(!active(), "TLS active flag must reset after panic unwind");
    // Redraw::End ran during unwind AND subsequent frames still receive events.
    {
        let _scope = obs.scope_stages(Some(9));
        let _p = StageGuard::enter(FrameStage::Present);
    }
    let tail: Vec<_> = seen.borrow().iter().skip(6).copied().collect();
    assert_eq!(
        tail,
        [
            (FrameStage::Redraw, StageBoundary::Begin, Some(8)),
            (FrameStage::Redraw, StageBoundary::End, Some(8)),
            (FrameStage::Present, StageBoundary::Begin, Some(9)),
            (FrameStage::Present, StageBoundary::End, Some(9)),
        ]
    );
}

#[test]
fn stage_seq_correlates_with_frame_encoded_and_closes_before_encoded_fires() {
    let timeline = Rc::new(RefCell::new(Vec::<String>::new()));
    let s_log = timeline.clone();
    let e_log = timeline.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| {
        s_log.borrow_mut().push(format!("stage:{:?}:{:?}:{:?}", e.stage(), e.boundary(), e.seq()));
    });
    let obs = new_host_observability(app.observability.take(), Some("main"));
    let enc_hook: OnFrameEncoded = Box::new(move |f| {
        e_log.borrow_mut().push(format!("encoded:{:?}:{}", f.outcome(), f.seq()));
    });
    let mut reports = FrameReports::with_presented_seq(Some(enc_hook), obs.wants_stages(), Some("main"));

    // Frame 0: Drawn
    {
        let seq = reports.next_seq();
        let _scope = obs.scope_stages(seq);
        let mut redraw = StageGuard::enter(FrameStage::Redraw);
        { let _rt = StageGuard::enter(FrameStage::Runtime); }
        let stamp = reports.stamp();
        redraw.end();
        let drawn_seq = reports.drawn(stamp, None, crate::time::now(), 1.0);
        assert_eq!(drawn_seq, Some(0));
    }
    // Frame 1: Unchanged
    {
        let seq = reports.next_seq();
        let _scope = obs.scope_stages(seq);
        let mut redraw = StageGuard::enter(FrameStage::Redraw);
        redraw.end();
        reports.unchanged(None);
    }
    // Frame 2: Skipped
    {
        let seq = reports.next_seq();
        let _scope = obs.scope_stages(seq);
        let mut redraw = StageGuard::enter(FrameStage::Redraw);
        redraw.end();
        reports.skipped(crate::FrameSkip::Covered);
    }
    assert_eq!(
        *timeline.borrow(),
        [
            "stage:Redraw:Begin:Some(0)",
            "stage:Runtime:Begin:Some(0)",
            "stage:Runtime:End:Some(0)",
            "stage:Redraw:End:Some(0)",
            "encoded:Drawn:0",
            "stage:Redraw:Begin:Some(1)",
            "stage:Redraw:End:Some(1)",
            "encoded:Unchanged:1",
            "stage:Redraw:Begin:Some(2)",
            "stage:Redraw:End:Some(2)",
            "encoded:Skipped:2",
        ]
    );

    // Stage-only (without on_frame_encoded) still tracks seq without stamping encode clocks.
    let mut stage_only_reports = FrameReports::with_presented_seq(None, obs.wants_stages(), Some("main"));
    assert!(!stage_only_reports.wanted());
    assert_eq!(stage_only_reports.stamp(), None);
    assert_eq!(stage_only_reports.next_seq(), Some(0));
    assert_eq!(stage_only_reports.drawn(None, None, crate::time::now(), 0.0), Some(0));
    assert_eq!(stage_only_reports.next_seq(), Some(1));
    stage_only_reports.unchanged(None);
    assert_eq!(stage_only_reports.next_seq(), Some(2));
    stage_only_reports.skipped(crate::FrameSkip::Covered);
    assert_eq!(stage_only_reports.next_seq(), Some(3));
}

#[test]
fn runtime_frame_text_warm_glyph_atlas_and_system_fallback_emit_balanced_stages() {
    let events = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let sink = events.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| sink.borrow_mut().push(e.clone()));
    let obs = new_host_observability(app.observability.take(), Some("main"));

    // 1. Startup TextSystem construction emits TextWarm with seq == None.
    let mut rt = {
        let _startup = obs.scope_stages(None);
        Runtime::new(0u32, |count, _| el().child(text(format!("hello {count}"))), (200.0, 80.0), Env::new(true, 1.0))
    };
    let startup_warm: Vec<_> = events.borrow().iter()
        .filter(|e| e.stage() == FrameStage::TextWarm)
        .map(|e| (e.boundary(), e.seq(), e.window().map(str::to_owned)))
        .collect();
    assert!(
        startup_warm.len() >= 2
            && startup_warm[0] == (StageBoundary::Begin, None, Some("main".into()))
            && startup_warm.last() == Some(&(StageBoundary::End, None, Some("main".into()))),
        "TextSystem startup must emit balanced TextWarm with seq=None: {startup_warm:?}"
    );

    // 2. First runtime frame emits View, Commit, Layout, Text, Paint, Apply, and GlyphAtlas.
    events.borrow_mut().clear();
    {
        let _frame = obs.scope_stages(Some(0));
        let _rt_guard = StageGuard::enter(FrameStage::Runtime);
        rt.frame(0.0);
    }
    let frame0 = events.borrow().clone();
    assert_balanced(&frame0, Some(0));
    for required in [
        FrameStage::Runtime,
        FrameStage::View,
        FrameStage::Commit,
        FrameStage::Layout,
        FrameStage::Text,
        FrameStage::Paint,
        FrameStage::GlyphAtlas,
        FrameStage::Apply,
    ] {
        assert!(
            frame0.iter().any(|e| e.stage() == required && e.boundary() == StageBoundary::Begin),
            "frame 0 must emit {required:?}: {frame0:?}"
        );
    }

    // 3. Cached second frame (same text, no new glyphs) does not emit GlyphAtlas during Paint.
    events.borrow_mut().clear();
    {
        let _frame = obs.scope_stages(Some(1));
        let _rt_guard = StageGuard::enter(FrameStage::Runtime);
        rt.frame(0.016);
    }
    let frame1 = events.borrow().clone();
    assert_balanced(&frame1, Some(1));
    assert!(
        !frame1.iter().any(|e| e.stage() == FrameStage::GlyphAtlas),
        "steady cached frame must not emit spurious GlyphAtlas misses: {frame1:?}"
    );

    // 4. Idle prepare_text warming emits TextWarm with seq == None.
    events.borrow_mut().clear();
    {
        let _idle = obs.scope_stages(None);
        let _added = rt.prepare_text(|_, _| el().child(text("warmed transcript line")), (200.0, 80.0));
    }
    let idle_events = events.borrow().clone();
    assert_balanced(&idle_events, None);
    assert!(
        idle_events.iter().any(|e| e.stage() == FrameStage::TextWarm && e.boundary() == StageBoundary::Begin),
        "prepare_text must emit TextWarm: {idle_events:?}"
    );

    // 5. System font fallback emits SystemFontFallback even after first-frame marks are closed.
    let _marks = crate::marks::test_scope();
    let _ = crate::marks::presented();
    events.borrow_mut().clear();
    {
        let _fallback_scope = obs.scope_stages(Some(2));
        let mut ts = crate::text::TextSystem::new(&[b""], ("Rune Missing Family", "Rune Missing Mono"));
        // Also trigger load_fallbacks with a non-Latin character (CJK).
        let _ = ts.layout_rich("\u{6F22}\u{5B57}", &[], crate::TextStyle::new(14.0, 400.0), 1.0, None);
    }
    let fb_events = events.borrow().clone();
    assert_balanced(&fb_events, Some(2));
    assert!(
        fb_events.iter().any(|e| e.stage() == FrameStage::SystemFontFallback && e.boundary() == StageBoundary::Begin),
        "system-font fallback must emit SystemFontFallback after first-frame marks close: {fb_events:?}"
    );
}

#[test]
fn headless_run_emits_correlated_frame_stages_and_frame_encoded() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    let stages = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let encoded = Rc::new(RefCell::new(Vec::<(u64, FrameOutcome)>::new()));
    let s_sink = stages.clone();
    let e_sink = encoded.clone();
    let app = App::new(AppSpec::new("stage-headless", (32.0, 24.0), || (), |_, _| el().child(text("hi"))))
        .cpu_first(crate::CpuFirst::Off)
        .on_frame_stage(move |e| s_sink.borrow_mut().push(e.clone()))
        .on_frame_encoded(move |f| e_sink.borrow_mut().push((f.seq(), f.outcome())));
    let snap = std::env::temp_dir().join(format!("rune-stage-headless-{}.png", std::process::id()));
    crate::tooling::headless(
        app,
        crate::tooling::Args { snap: Some(snap.clone()), at: Some(0.05), fps: 30.0, scale: Some(1.0), ..Default::default() },
    );
    std::fs::remove_file(snap).ok();

    let encoded = encoded.borrow();
    assert!(!encoded.is_empty());
    let stages = stages.borrow();
    assert!(stages.iter().any(|e| e.stage() == FrameStage::TextWarm && e.seq().is_none()));
    assert!(encoded.iter().any(|&(seq, _)| seq == 2), "expected captured snap frame seq=2: {encoded:?}");
    for &(seq, outcome) in encoded.iter() {
        assert_eq!(outcome, FrameOutcome::Drawn);
        let frame_events: Vec<_> = stages.iter().filter(|e| e.seq() == Some(seq)).cloned().collect();
        assert_balanced(&frame_events, Some(seq));
        let required: &[FrameStage] = if seq == 0 {
            &[FrameStage::Redraw, FrameStage::Runtime, FrameStage::Paint]
        } else if seq < 2 {
            &[FrameStage::Redraw, FrameStage::Runtime]
        } else {
            // Settled capture frame takes IdlePaintSkip (Paint already ran on seq=0).
            &[FrameStage::Redraw, FrameStage::Runtime, FrameStage::Motion, FrameStage::Upload, FrameStage::Encode, FrameStage::Submit]
        };
        for &stage in required {
            assert!(
                frame_events.iter().any(|e| e.stage() == stage && e.boundary() == StageBoundary::Begin),
                "headless frame {seq} missing {stage:?}: {frame_events:?}"
            );
        }
    }
}

fn assert_balanced(events: &[FrameStageEvent], expected_seq: Option<u64>) {
    let mut stack = Vec::new();
    for e in events {
        assert_eq!(e.seq(), expected_seq, "unexpected seq in {e:?}");
        match e.boundary() {
            StageBoundary::Begin => stack.push(e.stage()),
            StageBoundary::End => {
                let open = stack.pop();
                assert_eq!(open, Some(e.stage()), "unbalanced stage close {e:?} (open={open:?})");
            }
        }
    }
    assert!(stack.is_empty(), "unclosed stages: {stack:?}");
}

#[test]
fn frame_gate_samples_once_per_attempt_and_never_splits_begin_end_pairs() {
    let gate = crate::FrameGate::new(true);
    let gate_in_cb = gate.clone();
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = seen.clone();

    let mut app = App::new(spec()).on_frame_observation_when(gate.clone(), move |obs| match obs {
        crate::FrameObservation::Stage(e) => {
            if e.stage() == FrameStage::Runtime && e.boundary() == StageBoundary::Begin {
                // Toggle gate OFF mid-frame: must NOT cut off Runtime::End, Redraw::End, or Encoded!
                gate_in_cb.set_enabled(false);
            }
            sink.borrow_mut().push(format!("S:{:?}:{:?}:{:?}", e.stage(), e.boundary(), e.seq()));
        }
        crate::FrameObservation::Encoded(f) => {
            sink.borrow_mut().push(format!("E:{:?}:{}", f.outcome(), f.seq()));
        }
        crate::FrameObservation::Interrupted => {
            sink.borrow_mut().push("I".into());
        }
        _ => {}
    });

    let obs = new_host_observability(app.observability.take(), Some("main"));
    let mut reports = FrameReports::with_observability(None, obs.wants_stages(), obs.observation_slot(), Some("main"));

    // Frame 0 starts enabled; gate flips OFF inside Runtime::Begin, yet Frame 0 finishes whole.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let started = crate::time::now();
        {
            let _rt = StageGuard::enter(FrameStage::Runtime);
        }
        let stamp = reports.stamp();
        scope.end();
        reports.drawn(stamp, None, started, 0.5);
        reports.end_attempt(scope.saved_attempt());
    }
    assert!(!gate.enabled());

    // Frame 1 starts disabled; gate flips ON mid-frame, yet Frame 1 stays completely silent and seq still advances!
    {
        let mut scope = obs.enter_frame(&mut reports);
        assert!(!active(), "disabled frame must keep TLS ACTIVE false");
        assert_eq!(reports.stamp(), None);
        gate.set_enabled(true);
        {
            let _rt = StageGuard::enter(FrameStage::Runtime);
        }
        scope.end();
        reports.drawn(None, None, crate::time::now(), 0.5);
        reports.end_attempt(scope.saved_attempt());
    }
    assert_eq!(reports.next_seq(), Some(2), "seq must advance continuously across disabled frames");

    // Frame 2 starts enabled again and receives seq 2.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let started = crate::time::now();
        let stamp = reports.stamp();
        scope.end();
        reports.drawn(stamp, None, started, 0.2);
        reports.end_attempt(scope.saved_attempt());
    }

    assert_eq!(
        *seen.borrow(),
        vec![
            "S:Redraw:Begin:Some(0)",
            "S:Runtime:Begin:Some(0)",
            "S:Runtime:End:Some(0)",
            "S:Redraw:End:Some(0)",
            "E:Drawn:0",
            "S:Redraw:Begin:Some(2)",
            "S:Redraw:End:Some(2)",
            "E:Drawn:2",
        ]
    );
}

#[test]
fn nested_disabled_window_masks_outer_sink_notifies_interrupted_once_and_restores_on_panic() {
    let outer_gate = crate::FrameGate::new(true);
    let inner_gate = crate::FrameGate::new(false);
    let outer_seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let inner_seen = Rc::new(RefCell::new(Vec::<String>::new()));

    let o_sink = outer_seen.clone();
    let mut outer_app = App::new(spec()).on_frame_observation_when(outer_gate, move |obs| match obs {
        crate::FrameObservation::Stage(e) => o_sink.borrow_mut().push(format!("{:?}:{:?}", e.stage(), e.boundary())),
        crate::FrameObservation::Interrupted => o_sink.borrow_mut().push("Interrupted".into()),
        crate::FrameObservation::Encoded(_) => {}
        _ => {}
    });
    let i_sink = inner_seen.clone();
    let mut inner_app = App::new(spec()).on_frame_stage_when(inner_gate.clone(), move |e| {
        i_sink.borrow_mut().push(format!("{:?}:{:?}", e.stage(), e.boundary()));
    });

    let outer_obs = new_host_observability(outer_app.observability.take(), Some("win"));
    let inner_obs = new_host_observability(inner_app.observability.take(), Some("win"));
    let mut outer_reports = FrameReports::with_observability(None, outer_obs.wants_stages(), outer_obs.observation_slot(), Some("win"));
    let mut inner_reports = FrameReports::with_observability(None, inner_obs.wants_stages(), None, Some("win"));

    // Active outer -> nested disabled inner (panics) -> outer still restores cleanly!
    {
        let mut outer_scope = outer_obs.enter_frame(&mut outer_reports);
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _inner_scope = inner_obs.enter_frame(&mut inner_reports);
            assert!(!active(), "disabled nested window must mask outer TLS sink");
            let _leaked = StageGuard::enter(FrameStage::Paint);
            panic!("inner unwind");
        }));
        assert!(panic_res.is_err());
        assert!(active(), "outer TLS sink must restore after inner panic unwind");
        // Second nested window does NOT emit duplicate Interrupted for the same outer attempt.
        {
            let _inner_scope2 = inner_obs.enter_frame(&mut inner_reports);
            let _leaked2 = StageGuard::enter(FrameStage::Layout);
        }
        let _outer_after = StageGuard::enter(FrameStage::Encode);
        drop(_outer_after);
        outer_scope.end();
    }

    assert!(inner_seen.borrow().is_empty());
    assert_eq!(
        *outer_seen.borrow(),
        vec!["Redraw:Begin", "Interrupted", "Encode:Begin", "Encode:End", "Redraw:End"]
    );

    // Disabled outer -> enabled inner works cleanly without leaking.
    inner_gate.set_enabled(true);
    let disabled_outer = new_host_observability(WindowObservability::default(), Some("plain"));
    {
        let _outer = disabled_outer.scope_stages(Some(0));
        assert!(!active());
        {
            let _inner = inner_obs.scope_stages(Some(5));
            assert!(active());
            let _p = StageGuard::enter(FrameStage::Paint);
        }
        assert!(!active());
    }
    assert_eq!(*inner_seen.borrow(), vec!["Paint:Begin", "Paint:End"]);
}

#[test]
fn same_window_redraw_inside_none_event_turn_rebinds_seq_and_shares_single_timestamp() {
    let stage_times = Rc::new(RefCell::new(Vec::<(Option<u64>, crate::time::Instant)>::new()));
    let obs_times = Rc::new(RefCell::new(Vec::<(Option<u64>, crate::time::Instant)>::new()));
    let s_ref = stage_times.clone();
    let o_ref = obs_times.clone();

    let gate = crate::FrameGate::new(true);
    let mut app = App::new(spec())
        .on_frame_stage(move |e| s_ref.borrow_mut().push((e.seq(), e.at())))
        .on_frame_observation_when(gate, move |obs| {
            if let crate::FrameObservation::Stage(e) = obs {
                o_ref.borrow_mut().push((e.seq(), e.at()));
            }
        });

    let obs = new_host_observability(app.observability.take(), Some("main"));
    let mut reports = FrameReports::with_observability(None, obs.wants_stages(), obs.observation_slot(), Some("main"));

    {
        let _event_turn = obs.scope_stages(None);
        {
            let _warm = StageGuard::enter(FrameStage::TextWarm);
        }
        // Reentrant same-window redraw inside `seq == None` event turn must bind `Some(0)`!
        {
            let mut redraw = obs.enter_frame(&mut reports);
            let _rt = StageGuard::enter(FrameStage::Runtime);
            drop(_rt);
            redraw.end();
        }
        // Returning to outer `seq == None` turn restores `None` seq!
        {
            let _warm2 = StageGuard::enter(FrameStage::TextWarm);
        }
    }

    let s = stage_times.borrow();
    let o = obs_times.borrow();
    assert_eq!(*s, *o, "both hooks on the same boundary must receive identical seq and single timestamp");
    let seqs: Vec<_> = s.iter().map(|(seq, _)| *seq).collect();
    assert_eq!(seqs, vec![None, None, Some(0), Some(0), Some(0), Some(0), None, None]);
}

#[test]
fn legacy_encoded_stays_active_when_observation_gate_is_off_and_shared_spec_is_send() {
    let legacy = Rc::new(RefCell::new(Vec::<u64>::new()));
    let obs_seen = Rc::new(RefCell::new(Vec::<u64>::new()));
    let l_ref = legacy.clone();
    let o_ref = obs_seen.clone();

    let gate = crate::FrameGate::new(false);
    let mut app = App::new(spec())
        .on_frame_encoded(move |f| l_ref.borrow_mut().push(f.seq()))
        .on_frame_observation_when(gate.clone(), move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                o_ref.borrow_mut().push(f.seq());
            }
        });
    let obs = new_host_observability(app.observability.take(), Some("main"));
    let mut reports = FrameReports::with_observability(
        app.on_frame_encoded.take(),
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );

    // Frame 0 with obs gate OFF: legacy still runs and receives seq 0!
    let mut scope0 = obs.enter_frame(&mut reports);
    assert!(reports.wanted(), "legacy encoded consumer stays wanted when obs gate is off");
    let s0 = reports.stamp();
    scope0.end();
    reports.drawn(s0, None, crate::time::now(), 0.2);

    // Frame 1 with obs gate ON: both legacy and obs receive seq 1!
    gate.set_enabled(true);
    let mut scope1 = obs.enter_frame(&mut reports);
    let s1 = reports.stamp();
    scope1.end();
    reports.drawn(s1, None, crate::time::now(), 0.2);

    assert_eq!(*legacy.borrow(), vec![0, 1]);
    assert_eq!(*obs_seen.borrow(), vec![1]);

    // Verify SharedWindowSpec gated builders enforce + Send.
    fn assert_send<T: Send>(_v: &T) {}
    let shared_gate = crate::FrameGate::new(false);
    let shared = crate::SharedWindowSpec::new("sec", "Secondary", (300.0, 200.0), |_: &(), _| el())
        .on_frame_stage_when(shared_gate.clone(), |_| {})
        .on_frame_observation_when(shared_gate, |_| {});
    assert_send(&shared.on_frame_stage);
    assert_send(&shared.on_frame_observation);
}
#[test]
fn synchronous_redraw_nested_inside_none_scope_delivers_both_stages_and_encoded() {
    let gate = crate::FrameGate::new(true);
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = seen.clone();

    let mut app = App::new(spec()).on_frame_observation_when(gate, move |obs| match obs {
        crate::FrameObservation::Stage(e) => {
            sink.borrow_mut().push(format!("S:{:?}:{:?}:{:?}", e.stage(), e.boundary(), e.seq()));
        }
        crate::FrameObservation::Encoded(f) => {
            sink.borrow_mut().push(format!("E:{:?}:{}", f.outcome(), f.seq()));
        }
        crate::FrameObservation::Interrupted => {
            sink.borrow_mut().push("I".into());
        }
        _ => {}
    });

    let obs = new_host_observability(app.observability.take(), Some("main"));
    let mut reports = FrameReports::with_observability(None, obs.wants_stages(), obs.observation_slot(), Some("main"));

    // Outer event-turn scope (`seq == None`) encloses a synchronous resize redraw (`seq == Some(0)`).
    {
        let _event_turn = obs.scope_stages(None);
        {
            let _warm = StageGuard::enter(FrameStage::TextWarm);
        }
        {
            let mut scope = obs.enter_frame(&mut reports);
            let started = crate::time::now();
            {
                let _rt = StageGuard::enter(FrameStage::Runtime);
            }
            let stamp = reports.stamp();
            scope.end();
            reports.drawn(stamp, None, started, 0.4);
            reports.end_attempt(scope.saved_attempt());
        }
        // Outer `seq == None` scope must remain intact after the synchronous redraw finishes.
        {
            let _warm2 = StageGuard::enter(FrameStage::TextWarm);
        }
    }

    assert_eq!(
        *seen.borrow(),
        vec![
            "S:TextWarm:Begin:None",
            "S:TextWarm:End:None",
            "S:Redraw:Begin:Some(0)",
            "S:Runtime:Begin:Some(0)",
            "S:Runtime:End:Some(0)",
            "S:Redraw:End:Some(0)",
            "E:Drawn:0",
            "S:TextWarm:Begin:None",
            "S:TextWarm:End:None",
        ]
    );
}

#[test]
fn runtime_sub_stages_nest_cleanly_without_spurious_idle_input() {
    let events = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let sink = events.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| sink.borrow_mut().push(e.clone()));
    let obs = new_host_observability(app.observability.take(), Some("main"));

    let mut rt = Runtime::new(
        0u32,
        |count, _| {
            el().key("btn")
                .size(80.0, 30.0)
                .on_press(|c: &mut u32| *c += 1)
                .child(text(format!("count {count}")))
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );

    // Frame 0: initial commit + layout + paint + motion.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(0));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(0.0);
    }
    let frame0 = events.borrow().clone();
    assert_balanced(&frame0, Some(0));

    // Frame 1: steady idle frame with empty queue must stay balanced and emit no spurious Input.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(1));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(1.0 / 60.0);
    }
    let idle = events.borrow().clone();
    assert_balanced(&idle, Some(1));
    assert!(
        !idle.iter().any(|e| e.stage() == FrameStage::Input),
        "steady idle frame must not emit spurious FrameStage::Input: {idle:?}"
    );
    assert!(
        idle.iter()
            .any(|e| e.stage() == FrameStage::Motion && e.boundary() == StageBoundary::Begin),
        "idle frame must still emit FrameStage::Motion: {idle:?}"
    );

    // Frame 2: pointer press -> Input + Commit + Motion all nest cleanly inside Runtime.
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(2));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(1.0 / 60.0);
    }
    let active = events.borrow().clone();
    assert_balanced(&active, Some(2));
    assert_eq!(rt.state, 1);
    for required in [
        FrameStage::Runtime,
        FrameStage::Input,
        FrameStage::Commit,
        FrameStage::Motion,
    ] {
        assert!(
            active
                .iter()
                .any(|e| e.stage() == required && e.boundary() == StageBoundary::Begin),
            "interactive frame must emit {required:?}: {active:?}"
        );
    }
}

#[test]
fn poll_stage_brackets_app_poll_and_non_committing_interaction_skips_commit_stage() {
    let events = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let sink = events.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| sink.borrow_mut().push(e.clone()));
    let obs = new_host_observability(app.observability.take(), Some("poll-test"));

    fn noop_poll(_s: &mut u32, _t: f64, _tx: &mut crate::Tx) -> bool {
        false
    }
    let mut rt = Runtime::new(
        0u32,
        |count, _| {
            el().key("btn")
                .size(80.0, 30.0)
                .child(text(format!("count {count}")))
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(noop_poll);

    // Frame 0: initial commit + poll inside Runtime.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(0));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(0.0);
    }
    let frame0 = events.borrow().clone();
    assert_balanced(&frame0, Some(0));
    assert!(
        frame0
            .iter()
            .any(|e| e.stage() == FrameStage::Poll && e.boundary() == StageBoundary::Begin),
        "app poll must emit FrameStage::Poll: {frame0:?}"
    );

    // Frame 1: pointer hover over non-interactive box triggers interaction check without commit ->
    // Poll must fire, and FrameStage::Commit must NOT fire when commits == commits0.
    rt.pointer_move(10.0, 10.0);
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(1));
        let _rt = StageGuard::enter(FrameStage::Runtime);
        rt.frame(1.0 / 60.0);
    }
    let frame1 = events.borrow().clone();
    assert_balanced(&frame1, Some(1));
    assert!(
        frame1
            .iter()
            .any(|e| e.stage() == FrameStage::Poll && e.boundary() == StageBoundary::Begin),
        "poll frame must emit FrameStage::Poll: {frame1:?}"
    );
    assert!(
        !frame1.iter().any(|e| e.stage() == FrameStage::Commit),
        "non-committing interaction frame must not emit spurious FrameStage::Commit: {frame1:?}"
    );
}

#[test]
fn upload_decomposes_damage_occlude_and_layers_stages_cleanly() {
    let events = Rc::new(RefCell::new(Vec::<FrameStageEvent>::new()));
    let sink = events.clone();
    let mut app = App::new(spec()).on_frame_stage(move |e| sink.borrow_mut().push(e.clone()));
    let obs = new_host_observability(app.observability.take(), Some("upload-stages"));

    // Explicit nesting contract: Damage, Occlude, and Layers nest cleanly inside Upload.
    events.borrow_mut().clear();
    {
        let _scope = obs.scope_stages(Some(5));
        let _up = StageGuard::enter(FrameStage::Upload);
        {
            let _dmg = StageGuard::enter(FrameStage::Damage);
        }
        {
            let _occ = StageGuard::enter(FrameStage::Occlude);
        }
        {
            let _lay = StageGuard::enter(FrameStage::Layers);
        }
    }
    let staged = events.borrow().clone();
    assert_balanced(&staged, Some(5));
    for required in [
        FrameStage::Upload,
        FrameStage::Damage,
        FrameStage::Occlude,
        FrameStage::Layers,
    ] {
        assert!(
            staged
                .iter()
                .any(|e| e.stage() == required && e.boundary() == StageBoundary::Begin),
            "expected {required:?} in {staged:?}"
        );
    }

    // Exercise real Renderer::prepare_ui when a headless wgpu adapter is available.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(gpu) = crate::render::Gpu::test_headless_wgpu() {
        let mut renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
        let mut rt = Runtime::new(
            (),
            |_, _| el().size(80.0, 40.0).fill(crate::Color::WHITE),
            (160.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        events.borrow_mut().clear();
        {
            let _scope = obs.scope_stages(Some(6));
            let _up = StageGuard::enter(FrameStage::Upload);
            let paint = rt.core_mut().paint_buffers_mut();
            renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, (160, 120));
        }
        let real_events = events.borrow().clone();
        assert_balanced(&real_events, Some(6));
        assert!(
            real_events
                .iter()
                .any(|e| e.stage() == FrameStage::Occlude && e.boundary() == StageBoundary::Begin),
            "Renderer::prepare_ui must emit FrameStage::Occlude: {real_events:?}"
        );
        assert!(
            real_events
                .iter()
                .any(|e| e.stage() == FrameStage::Layers && e.boundary() == StageBoundary::Begin),
            "Renderer::prepare_ui must emit FrameStage::Layers: {real_events:?}"
        );
    }
}
