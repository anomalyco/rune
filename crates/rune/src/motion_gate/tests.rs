use super::*;
use crate::{Cx, El, Env, MotionIntent, Spring, col, el, oklch, text};

#[derive(Default)]
struct S {
    right: bool,
    shown: bool,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let ink = oklch(0.6, 0.15, 25.0);
    let mover = el().key("mover").size(100.0, 40.0).fill(ink).motion(Spring::new(0.3, 0.0));
    let mover = if s.right { mover.ml(300.0) } else { mover };
    let mut page = col().w_full().h_full().child(mover);
    if s.shown {
        page = page.child(el().key("box").size(100.0, 40.0).fill(ink));
    }
    page
}

fn cell(change: fn(&mut S, &mut crate::Tx)) -> Recording {
    let mut r = Run::new(Runtime::new(S::default(), view, (600.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    r.act("change", |rt| rt.update(change));
    r.play(1.0);
    r.rec
}

fn kinds(rec: &Recording) -> Vec<&'static str> {
    check(rec).into_iter().map(|f| f.kind).collect()
}

#[test]
fn a_run_records_a_spring_as_clean_and_a_snap_as_a_jump() {
    let spring = cell(|s, _| s.right = true);
    assert_eq!(spring.frames, 122, "the settled start, the input's frame and a second");
    assert!(kinds(&spring).is_empty(), "{:?}", check(&spring));
    let snap = cell(|s, tx| {
        s.right = true;
        tx.instant();
    });
    assert_eq!(kinds(&snap), ["jump"], "{:?}", check(&snap));
}

#[test]
fn a_box_that_mounts_with_no_transition_pops_in_unless_allowed() {
    let rec = cell(|s, tx| {
        s.shown = true;
        tx.instant();
    });
    let findings = check(&rec);
    assert!(findings.iter().any(|f| f.kind == "pop-in" && f.element.contains("box")), "{findings:?}");
    let cells = [Cell { name: "show/wide".into(), frames: rec.frames, skipped: false, findings }];
    let open = report(&cells, &[], false, 0.0);
    assert!(open.failing > 0 && open.text.contains("pop-in") && open.text.contains("mounts at or above"));
    const ALLOW: &[Allow] = &[("pop-in", "box", "show/", "the box appears at once, by design")];
    let allowed = report(&cells, ALLOW, true, 0.0);
    assert_eq!((allowed.failing, allowed.allowed), (0, 1));
    assert!(allowed.text.contains("allowed") && allowed.text.contains("by design"));
    assert_eq!(report(&cells, &[("pop-in", "box", "narrow", "")], false, 0.0).failing, 1, "the cell must match too");
}

#[test]
fn allow_rows_cap_what_they_cover_and_report_when_unused() {
    let f = |el: &str| Finding { kind: "flash", element: el.into(), frame: 3, detail: String::new() };
    let cells = [
        Cell { name: "island-auto/dark".into(), frames: 10, skipped: false, findings: vec![f("plate"), f("plate")] },
        Cell { name: "parks/dark".into(), frames: 10, skipped: false, findings: vec![] },
    ];
    let one = [AllowRow::new("flash", "plate", "island-auto|island-click", "the plate's hand-off").max(1)];
    let r = report_rows(&cells, &one, false, 0.0);
    assert_eq!((r.failing, r.allowed, r.unused), (1, 1, 0));
    assert!(r.text.contains("past its allow row's max of 1"), "{}", r.text);
    let rows = [AllowRow::new("", "plate", "island-auto", "any kind"), AllowRow::new("jump", "x", "parks", "stale"), AllowRow::new("jump", "x", "game", "not run")];
    let r = report_rows(&cells, &rows, false, 0.0);
    assert_eq!((r.failing, r.allowed, r.unused), (0, 2, 1), "only a row whose cells ran counts as unused");
    assert!(r.text.contains("unused allow row (\"jump\", \"x\", \"parks\")"), "{}", r.text);
}

#[test]
fn run_keeps_the_filtered_cells_in_order_and_flags_one_that_recorded_nothing() {
    let jobs: Vec<(String, Job)> = vec![
        ("move/wide".into(), Box::new(|| cell(|s, _| s.right = true))),
        ("move/narrow".into(), Box::new(|| cell(|s, _| s.right = true))),
        ("empty/wide".into(), Box::new(|| Recording::new((10.0, 10.0), 120.0))),
        ("show/wide".into(), Box::new(|| panic!("filtered out"))),
    ];
    let cells = run(jobs, "m");
    let names: Vec<&str> = cells.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["move/wide", "move/narrow", "empty/wide"]);
    assert!(cells[2].skipped && !cells[0].skipped);
    assert_eq!(report(&cells, &[], false, 0.0).failing, 1);
}

struct Feed {
    polls_change: bool,
}

fn feed(_: &Feed, _: &mut Cx<Feed>) -> El {
    let rows = (0..40).fold(col().w_full(), |c, i| c.child(el().key(format!("row{i}")).w_full().h(40.0).fill(oklch(0.3, 0.02, 250.0))));
    col().w_full().h_full().child(col().key("feed").w_full().h(300.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

fn scroll_cell(polls_change: bool) -> Recording {
    let mut rt = Runtime::new(Feed { polls_change }, feed, (400.0, 300.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _, _| s.polls_change);
    let mut r = Run::new(rt, 120.0);
    r.idle(0.5);
    r.step();
    for _ in 0..30 {
        r.act("wheel", |rt| rt.wheel(200.0, 150.0, -12.0));
    }
    r.play(0.5);
    r.rec
}

#[test]
fn an_app_that_runs_its_view_through_a_scroll_fails_the_gate() {
    let still = scroll_cell(false);
    assert!(!kinds(&still).contains(&"scroll-commit"), "{:?}", check(&still));
    let busy = scroll_cell(true);
    let f: Vec<_> = check(&busy).into_iter().filter(|f| f.kind == "scroll-commit").collect();
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].detail.contains("(poll)"), "it names the cause: {}", f[0].detail);
}

/// Rows in a list drawn at 1.6×, each gliding on `spring` when the first drops by `drop`.
#[derive(Clone, Copy)]
struct Zoomed {
    drop: f32,
    spring: Spring,
    down: bool,
}

fn zoomed(s: &Zoomed, _: &mut Cx<Zoomed>) -> El {
    let ink = oklch(0.6, 0.15, 25.0);
    let rows = (0..30).fold(col().key("rows").w_full(), |c, i| {
        let row = el().key(format!("row{i}")).w_full().h(40.0).fill(ink).motion(s.spring);
        c.child(if i == 0 && s.down { row.mt(s.drop) } else { row })
    });
    col().key("zoom").w_full().h_full().scale(1.6)
        .child(col().key("feed").w_full().h_full().scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

fn zoomed_cell(drop: f32, spring: Spring) -> Recording {
    let mut r = Run::new(Runtime::new(Zoomed { drop, spring, down: false }, zoomed, (600.0, 600.0), Env::new(true, 1.0)), 120.0);
    r.rt.update(|_, tx| tx.scroll_to_instant("feed", 0.0, 200.0));
    r.idle(0.5);
    r.step();
    // Data arriving, not a hand: an input would excuse a path that turns.
    r.rt.update(|s, tx| { s.down = true; tx.scroll_to("feed", 0.0, 400.0); });
    r.play(1.0);
    r.rec
}

#[test]
fn motion_inside_a_zoomed_scroll_is_judged_against_the_scroll() {
    // A glide carries the rows up 200 pt, 320 pt on screen, while they glide 60 pt down the
    // list: on screen they only rise, and against the list they only move down. Taking the
    // scroll back at the list's own scale, not the window's, turns that into a dip and climb.
    let paths = |rec: &Recording, kinds: &[&str]| -> Vec<String> {
        check(rec).into_iter().filter(|f| kinds.contains(&f.kind)).map(|f| f.to_string()).collect()
    };
    let glide = zoomed_cell(60.0, Spring::new(0.2, 0.0));
    let row = glide.tracks.iter().find(|t| t.path.ends_with("row12")).unwrap();
    assert!(row.frames.windows(2).all(|w| w[1].1.rect[1] <= w[0].1.rect[1] + 0.01), "on screen it only rises");
    let turns = paths(&glide, &["reversal", "jiggle", "overshoot"]);
    assert!(turns.is_empty(), "{turns:#?}");
    // A row that overshoots its place in the list still does, the scroll subtracted.
    let wobble = zoomed_cell(60.0, Spring::new(0.3, 0.5));
    let turns = paths(&wobble, &["reversal", "jiggle", "overshoot"]);
    assert!(turns.iter().any(|f| f.contains("row12")), "{turns:#?}");
}

/// A 300 pt list whose first row starts just under the viewport, below 300 pt of padding.
fn padded(_: &(), _: &mut Cx<()>) -> El {
    let rows = (0..20).fold(col().key("rows").w_full().pt(300.0), |c, i| c.child(el().key(format!("row{i}")).w_full().h(40.0).fill(oklch(0.3, 0.02, 250.0))));
    col().w_full().h_full().child(col().key("list").w_full().h(300.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

/// The jumps, jerks and steps `scroll` makes in the padded list, as the gate reports them.
fn padded_jumps(scroll: fn(&mut Run<()>)) -> Vec<String> {
    let mut r = Run::new(Runtime::new((), padded, (400.0, 400.0), Env::new(true, 1.0)), 120.0);
    r.idle(0.5);
    r.step();
    scroll(&mut r);
    r.play(1.0);
    r.finish().into_iter().filter(|f| ["jump", "offset-jump", "jerk", "appear-then-jump"].contains(&f.kind)).map(|f| f.to_string()).collect()
}

#[test]
fn a_scroll_that_teleports_a_row_into_view_with_no_input_jumps() {
    // The offset jumps 40 pt with no hand on the app: the first row, just off screen, pops
    // 40 pt into view, though nothing showed on both frames to be seen moving.
    let instant = padded_jumps(|r| {
        r.rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 40.0));
        r.step();
    });
    assert_eq!(instant.len(), 1, "{instant:#?}");
    assert!(instant[0].starts_with("jump") && instant[0].contains("rows"), "{instant:#?}");
    // A wheel, a scroll a tap asks for and a glide bring it in as you'd expect.
    let wheel = padded_jumps(|r| for _ in 0..4 { r.act("wheel", |rt| rt.wheel(200.0, 150.0, -10.0)) });
    assert!(wheel.is_empty(), "{wheel:#?}");
    let tapped = padded_jumps(|r| r.act("tap", |rt| rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 40.0))));
    assert!(tapped.is_empty(), "{tapped:#?}");
    let glide = padded_jumps(|r| {
        r.rt.update(|_, tx| tx.scroll_to("list", 0.0, 40.0));
        r.step();
    });
    assert!(glide.is_empty(), "{glide:#?}");
}

fn overlap_findings(view: fn(&(), &mut Cx<()>) -> El) -> Vec<Finding> {
    let mut run = Run::new(Runtime::new((), view, (300.0, 120.0), Env::new(false, 1.0)), 60.0);
    run.play(0.25);
    check(&run.rec).into_iter().filter(|f| f.kind == "ink-overlap").collect()
}

#[test]
fn empty_text_leaf_over_placeholder_does_not_report_ink_overlap() {
    fn empty_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("").key("empty").absolute(0.0, 0.0).size(120.0, 30.0))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let findings = overlap_findings(empty_over_placeholder);
    assert!(findings.is_empty(), "{findings:?}");

    // Wrapped empty text also has no painted ink.
    fn wrapped_empty_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("").wrap().key("empty").absolute(0.0, 0.0).size(120.0, 30.0))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let wrapped_findings = overlap_findings(wrapped_empty_over_placeholder);
    assert!(wrapped_findings.is_empty(), "{wrapped_findings:?}");

    // A transparent fill on an empty text node also draws no ink.
    fn clear_fill_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("").key("clear").absolute(0.0, 0.0).size(120.0, 30.0).fill(oklch(0.6, 0.15, 25.0).alpha(0.0)))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let clear_findings = overlap_findings(clear_fill_over_placeholder);
    assert!(clear_findings.is_empty(), "{clear_findings:?}");

    // Direct Recording::sample (without Paint snapshots) also skips empty text leaves.
    let mut rt = Runtime::new((), empty_over_placeholder, (300.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut rec = Recording::new((300.0, 120.0), 60.0);
    rec.sample(&rt.elements());
    let sampled: Vec<_> = check(&rec).into_iter().filter(|f| f.kind == "ink-overlap").collect();
    assert!(sampled.is_empty(), "{sampled:?}");
}

#[test]
fn non_empty_or_painted_text_leaf_over_placeholder_still_reports_ink_overlap() {
    fn typed_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("Typed").key("value").absolute(0.0, 0.0).size(120.0, 30.0))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let typed = overlap_findings(typed_over_placeholder);
    assert!(!typed.is_empty(), "non-empty text overlapping placeholder must report ink-overlap");

    fn filled_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("").key("filled").absolute(0.0, 0.0).size(120.0, 30.0).fill(oklch(0.6, 0.15, 25.0)))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let filled = overlap_findings(filled_over_placeholder);
    assert!(!filled.is_empty(), "filled empty text box overlapping placeholder must report ink-overlap");

    fn bordered_over_placeholder(_: &(), _: &mut Cx<()>) -> El {
        el().child(text("").key("bordered").absolute(0.0, 0.0).size(120.0, 30.0).border(1.0, oklch(0.6, 0.15, 25.0)))
            .child(text("Placeholder").key("placeholder").absolute(3.0, 0.0))
    }
    let bordered = overlap_findings(bordered_over_placeholder);
    assert!(!bordered.is_empty(), "bordered empty text box overlapping placeholder must report ink-overlap");
}

#[test]
fn motion_intent_composite_exempts_same_visual_layers_but_catches_external_overlaps() {
    fn word_layers(key: &'static str, composite: bool) -> El {
        let mut word = el()
            .key(key)
            .absolute(20.0, 20.0)
            .size(160.0, 36.0)
            .child(text("Hello").key("tap3").absolute(0.0, 0.0).blur(4.0))
            .child(text("Hello").key("core").absolute(0.0, 0.0));
        if composite {
            word = word.motion_intent(MotionIntent::COMPOSITE);
        }
        word
    }

    // Default (unmarked) behavior is unchanged: overlapping blurred trail + sharp core still report.
    fn unmarked_word(_: &(), _: &mut Cx<()>) -> El {
        el().child(word_layers("f0", false))
    }
    let unmarked = overlap_findings(unmarked_word);
    assert!(!unmarked.is_empty(), "unmarked overlapping layers must still report ink-overlap");

    // Marking the shared container as MotionIntent::COMPOSITE treats its layers as one visual.
    fn marked_word(_: &(), _: &mut Cx<()>) -> El {
        el().child(word_layers("f0", true))
    }
    let mut run = Run::new(Runtime::new((), marked_word, (300.0, 120.0), Env::new(false, 1.0)), 60.0);
    run.play(0.25);
    let marked: Vec<_> = check(&run.rec).into_iter().filter(|f| f.kind == "ink-overlap").collect();
    assert!(marked.is_empty(), "layers inside one MotionIntent::COMPOSITE container must not report ink-overlap: {marked:?}");
    assert_eq!(metrics(&run.rec).ink_overlap_frames, 0);

    // Nested wrappers inside the same COMPOSITE container still count as one visual.
    fn nested_marked_word(_: &(), _: &mut Cx<()>) -> El {
        el().child(
            el().key("f0")
                .motion_intent(MotionIntent::COMPOSITE)
                .absolute(20.0, 20.0)
                .size(160.0, 36.0)
                .child(el().key("trail").absolute(0.0, 0.0).child(text("Hello").key("tap3").blur(4.0)))
                .child(text("Hello").key("core").absolute(0.0, 0.0)),
        )
    }
    let nested = overlap_findings(nested_marked_word);
    assert!(nested.is_empty(), "nested layers under one COMPOSITE ancestor must not report ink-overlap: {nested:?}");

    // An unrelated text element outside the composited container overlapping f0/core still reports.
    fn composite_overlapping_unrelated(_: &(), _: &mut Cx<()>) -> El {
        el().child(word_layers("f0", true))
            .child(text("Unrelated").key("title").absolute(20.0, 20.0))
    }
    let external = overlap_findings(composite_overlapping_unrelated);
    assert!(!external.is_empty(), "unrelated text overlapping a COMPOSITE visual must report ink-overlap");
    assert!(
        external.iter().any(|f| f.element.contains("title") || f.detail.contains("title")),
        "expected overlap involving unrelated title, got: {external:?}",
    );

    // Two separate COMPOSITE containers overlapping each other still report ink-overlap.
    fn two_separate_composites(_: &(), _: &mut Cx<()>) -> El {
        el().child(word_layers("f0", true))
            .child(word_layers("f1", true))
    }
    let separate = overlap_findings(two_separate_composites);
    assert!(!separate.is_empty(), "two distinct COMPOSITE visuals overlapping each other must report ink-overlap");
    assert!(
        separate.iter().all(|f| !(f.element.starts_with("f0/") && f.detail.contains("f0/")
            || f.element.starts_with("f1/") && f.detail.contains("f1/"))),
        "only cross-composite pairs should report, got: {separate:?}",
    );

    // Marking COMPOSITE on a single leaf alone (without marking the shared ancestor) does not exempt siblings.
    fn leaf_only_marked(_: &(), _: &mut Cx<()>) -> El {
        el().child(
            el().key("f0")
                .absolute(20.0, 20.0)
                .size(160.0, 36.0)
                .child(text("Hello").key("tap3").absolute(0.0, 0.0).blur(4.0))
                .child(text("Hello").key("core").absolute(0.0, 0.0).motion_intent(MotionIntent::COMPOSITE)),
        )
    }
    let leaf_only = overlap_findings(leaf_only_marked);
    assert!(!leaf_only.is_empty(), "marking only a single leaf must not suppress overlap with unmarked siblings");
}

#[test]
fn motion_intent_composite_propagates_through_memo_reuse_and_toggle() {
    fn view(&composite: &bool, _: &mut Cx<bool>) -> El {
        let word = crate::memo("word", composite, move || {
            let mut w = el()
                .key("f0")
                .absolute(20.0, 20.0)
                .size(160.0, 36.0)
                .child(text("Hello").key("tap3").absolute(0.0, 0.0).blur(4.0))
                .child(text("Hello").key("core").absolute(0.0, 0.0));
            if composite {
                w = w.motion_intent(MotionIntent::COMPOSITE);
            }
            w
        });
        el().child(word)
    }

    let mut run = Run::new(Runtime::new(true, view, (300.0, 120.0), Env::new(false, 1.0)), 60.0);
    run.step_n(6);
    assert_eq!(metrics(&run.rec).ink_overlap_frames, 0, "memoized COMPOSITE container should stay exempt");

    // Toggle COMPOSITE off on the memoized container: memo must update and overlap must now be caught.
    run.act("disable composite", |rt| rt.update(|c, tx| { *c = false; tx.instant(); }));
    run.step_n(6);
    let after = metrics(&run.rec).ink_overlap_frames;
    assert!(after >= 6, "disabling COMPOSITE on memoized container must report ink-overlap (got {after} frames)");
}

#[test]
fn centered_chevron_rotation_has_zero_vertical_excursion() {
    fn view(&open: &bool, _: &mut Cx<bool>) -> El {
        el().key("root").size(200.0, 200.0).child(
            el().key("chevron")
                .absolute(100.0, 100.0)
                .size(12.0, 12.0)
                .fill(oklch(0.6, 0.15, 25.0))
                .rotate(if open { std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .rotate_motion(Spring::new(0.25, 0.0)),
        )
    }

    for input_name in ["toggle", "event.expand"] {
        let mut run = Run::new(Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0)), 120.0);
        run.idle(0.3);
        run.step();
        run.act(input_name, |rt| rt.update(|open, _| *open = true));
        run.play(1.0);

        let track = run.rec.tracks.iter().find(|t| t.path.ends_with("chevron")).unwrap();
        let min_y = track.frames.iter().map(|(_, s)| s.rect[1]).fold(f32::INFINITY, f32::min);
        let max_h = track.frames.iter().map(|(_, s)| s.rect[3]).fold(0.0f32, f32::max);
        assert!(min_y < 98.0 && max_h > 16.0, "{input_name}: expected rotated AABB expansion (min_y={min_y}, max_h={max_h})");

        let geo_bad: Vec<_> = check(&run.rec)
            .into_iter()
            .filter(|f| ["excursion", "reversal", "overshoot", "jiggle", "jump", "step-snap", "jerk"].contains(&f.kind))
            .collect();
        assert!(geo_bad.is_empty(), "{input_name}: centered icon rotation must not trigger geometry findings: {geo_bad:?}");
        assert!(
            metrics(&run.rec).max_excursion_pt < 0.05,
            "{input_name}: expected ~0 excursion, got {:?}",
            metrics(&run.rec)
        );
    }
}
