use super::*;
use crate::{Cx, El, Env, Runtime, col, el, oklch, text};
use crate::motion_gate::{AllowRow, Job, Run, gate_rows_with_invariants};

#[derive(Clone, Copy, Default)]
struct Panel {
    state: u8,
    bad_mutex: bool,
    bad_implies: bool,
    bad_order: bool,
    late_move: bool,
    bounce: bool,
}

fn panel_view(p: &Panel, _: &mut Cx<Panel>) -> El {
    let ink = oklch(0.7, 0.1, 240.0);
    let mut root = col().w_full().h_full().fill(oklch(0.15, 0.01, 250.0));
    let upper_y = if p.bad_order { 140.0 } else { 40.0 };
    let lower_y = if p.bounce && p.state == 1 { 150.0 } else if p.late_move { 130.0 } else { 100.0 };
    root = root.child(
        el().key("upper")
            .motion_fact("row.upper")
            .absolute(20.0, upper_y)
            .size(120.0, 30.0)
            .fill(ink),
    );
    let mut lower = el()
        .key("lower")
        .motion_fact("row.lower")
        .motion_fact(if p.state == 0 { "mode.a" } else { "mode.b" })
        .absolute(20.0, lower_y)
        .size(120.0, 30.0)
        .fill(ink);
    if p.bad_mutex {
        lower = lower.motion_fact("mode.a").motion_fact("mode.b");
    }
    root = root.child(lower);
    if p.bad_implies {
        root = root.child(
            el().key("hint")
                .motion_fact("hint.shown")
                .absolute(160.0, 100.0)
                .size(80.0, 20.0)
                .fill(ink),
        );
    } else {
        root = root.child(
            el().key("hint")
                .motion_fact("hint.shown")
                .motion_fact("hint.allowed")
                .absolute(160.0, 100.0)
                .size(80.0, 20.0)
                .fill(ink),
        );
    }
    root.child(text("steady").key("lbl").absolute(20.0, 200.0).color(ink))
}

#[test]
fn motion_fact_samples_into_recording_and_all_five_invariants_fire_on_violations() {
    let invs = [
        Invariant::MutualExclusion { name: "single-mode", facts: &["mode.a", "mode.b"] },
        Invariant::Implies { name: "hint-needs-guard", antecedent: "hint.shown", consequent: "hint.allowed" },
        Invariant::VerticalOrder { name: "upper-above-lower", upper: "row.upper", lower: "row.lower" },
        Invariant::QuiescentAfter { name: "lower-quiescent", fact: "row.lower", event: "event.done", within_s: 0.2 },
        Invariant::MaxExcursion { name: "lower-monotonic", fact: "row.lower", max_pt: 2.0 },
    ];

    // Clean baseline passes every invariant and gate_rows_with_invariants.
    let clean = || {
        let mut r = Run::new(Runtime::new(Panel::default(), panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
        r.idle(0.2);
        r.step();
        r.rec.input("event.done");
        r.play(0.5);
        r.rec
    };
    let rec_clean = clean();
    assert!(!rec_clean.frame_facts.is_empty());
    assert!(rec_clean.frame_facts[0].contains_key("mode.a"));
    assert!(check_invariants(&rec_clean, &invs).is_empty(), "{:?}", check_invariants(&rec_clean, &invs));
    let out = gate_rows_with_invariants(vec![("panel/clean".into(), Box::new(clean) as Job)], &invs, &[] as &[AllowRow]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, "panel/clean");
    assert!(out[0].1.max_excursion_pt < 0.01);
    assert_eq!(out[0].1.ink_overlap_frames, 0);
    assert_eq!(out[0].1.transient_flaps, 0);

    // 1. MutualExclusion violation.
    let mut r = Run::new(Runtime::new(Panel { bad_mutex: true, ..Default::default() }, panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.1);
    r.step_n(12);
    let f = check_invariants(&r.rec, &invs);
    assert!(f.iter().any(|x| x.kind == "invariant" && x.element == "single-mode"), "{f:?}");

    // 2. Implies violation.
    let mut r = Run::new(Runtime::new(Panel { bad_implies: true, ..Default::default() }, panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.1);
    r.step_n(12);
    let f = check_invariants(&r.rec, &invs);
    assert!(f.iter().any(|x| x.kind == "invariant" && x.element == "hint-needs-guard"), "{f:?}");

    // 3. VerticalOrder violation.
    let mut r = Run::new(Runtime::new(Panel { bad_order: true, ..Default::default() }, panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.1);
    r.step_n(12);
    let f = check_invariants(&r.rec, &invs);
    assert!(f.iter().any(|x| x.kind == "invariant" && x.element == "upper-above-lower"), "{f:?}");

    // 4. QuiescentAfter violation (> 0.2 s after event.done).
    let mut r = Run::new(Runtime::new(Panel::default(), panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.1);
    r.step();
    r.rec.input("event.done");
    r.play(0.35);
    r.rt.update(|p, tx| { p.late_move = true; tx.instant(); });
    r.step_n(5);
    let f = check_invariants(&r.rec, &invs);
    assert!(f.iter().any(|x| x.kind == "invariant" && x.element == "lower-quiescent"), "{f:?}");

    // 5. MaxExcursion violation (smooth +50 pt then back -50 pt with rest in between).
    let mut r = Run::new(Runtime::new(Panel { bounce: true, ..Default::default() }, panel_view, (400.0, 300.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.1);
    r.step();
    r.rec.input("event.grow");
    r.rt.update(|p, _| p.state = 1);
    r.play(0.6);
    r.rec.input("event.shrink");
    r.rt.update(|p, _| p.state = 0);
    r.play(0.6);
    let f = check_invariants(&r.rec, &invs);
    assert!(f.iter().any(|x| x.kind == "invariant" && x.element == "lower-monotonic"), "{f:?}");
    assert!(metrics(&r.rec).max_excursion_pt > 40.0);
}
