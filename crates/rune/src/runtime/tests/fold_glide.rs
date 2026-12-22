use super::*;
use crate::el::GrowthSpec;

/// A growth stack whose middle row is 600 pt open or 40 pt shut, with `El::fold_glide` or else
/// `El::arrives_whole`.
fn stack(open: bool, fold: bool) -> El {
    let mut row = el().key("group").h(if open { 600.0 } else { 40.0 }).w_full();
    row = if fold { row.fold_glide(rune_motion::Spring::new(0.18, 0.0)) } else { row.arrives_whole() };
    col().key("root").child(col().key("stack").growth(GrowthSpec::default()).children([
        el().key("above").h(100.0).w_full(),
        row,
        el().key("below").h(100.0).w_full(),
    ]))
}

/// Seconds until the row shut from 600 pt is within half a point of shut, at 120 Hz.
fn shut_secs(fold: bool) -> f32 {
    fn folded(s: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        stack(s.0, s.1)
    }
    let mut rt = Runtime::new((true, fold), folded, (400.0, 900.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.state.0 = false;
    rt.commit.dirty = true;
    for k in 1..240 {
        rt.frame(1.0 / 120.0);
        if fold && k < 12 {
            assert!(rt.paint.row_mask.iter().any(|&m| m >= 0.0), "shutting, the row clips what it held");
        }
        let below = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("below")).unwrap();
        if (below.rect[1] - 140.0).abs() < 0.5 {
            return k as f32 / 120.0;
        }
    }
    panic!("still moving after 2 s");
}

#[test]
fn a_fold_glide_row_folds_on_its_own_spring() {
    let own = shut_secs(true);
    let stack = shut_secs(false);
    assert!(own < 0.3, "the row's own 0.18 s spring: {own} s");
    assert!(stack > own + 0.2, "the stack's 0.32 s spring, stretched for the distance: {stack} s");
}

/// The row's drawn top and height each frame of opening, in a 300 pt window with the stack
/// drawn at `zoom`.
fn opening(zoom: f32) -> Vec<(f32, f32)> {
    fn folded(s: &(bool, f32), _: &mut Cx<(bool, f32)>) -> El {
        col().key("zoom").scale(s.1).child(stack(s.0, true))
    }
    let mut rt = Runtime::new((false, zoom), folded, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    rt.state.0 = true;
    rt.commit.dirty = true;
    (0..60).map(|_| {
        rt.frame(1.0 / 120.0);
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("group")).unwrap();
        (row.rect[1], row.rect[3])
    }).collect()
}

#[test]
fn a_zoomed_fold_moves_only_what_shows_of_it() {
    let frames = opening(1.5);
    let (top, full) = (frames[0].0, 600.0 * 1.5);
    assert!(top < 300.0, "{frames:?}");
    assert!(frames.iter().all(|&(y, h)| y + h <= 300.5 || h == full), "glides to the window's edge, then lands: {frames:?}");
    assert!(frames[20].0 + frames[20].1 > 290.0 && frames[59].1 == full, "{frames:?}");
}

#[test]
fn a_fold_moves_only_what_shows_of_it() {
    fn folded(open: &bool, _: &mut Cx<bool>) -> El {
        stack(*open, true)
    }
    // The row starts 100 pt down a 300 pt window, so 200 pt of it shows.
    let mut rt = Runtime::new(false, folded, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    rt.state = true;
    rt.commit.dirty = true;
    let mut heights = Vec::new();
    for _ in 0..60 {
        rt.frame(1.0 / 120.0);
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("group")).unwrap();
        heights.push(row.rect[3]);
    }
    assert!(heights.iter().all(|&h| h <= 200.5 || h == 600.0), "glides to the window's edge, then lands: {heights:?}");
    assert!(heights[0] < 100.0 && heights[20] > 190.0 && heights[59] == 600.0, "{heights:?}");
}

/// Rows `a` (a fold, 600 pt open or 40 pt shut) and `b` (100 pt), in either order, between a
/// 100 pt row above and one below.
fn reordering(s: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
    let a = el().key("a").w_full().h(if s.0 { 600.0 } else { 40.0 }).fold_glide(rune_motion::Spring::new(0.18, 0.0));
    let b = el().key("b").w_full().h(100.0);
    let (first, second) = if s.1 { (b, a) } else { (a, b) };
    col().key("root").child(col().key("stack").w_full().growth(GrowthSpec::default()).children([
        el().key("above").h(100.0).w_full(),
        first,
        second,
        el().key("below").h(100.0).w_full(),
    ]))
}

/// Each key's (top, height) every frame for one second after `a` shuts and swaps with `b` in
/// one commit, in a window `window_h` tall.
#[allow(clippy::type_complexity)]
fn shut_and_swap(window_h: f32) -> (Runtime<(bool, bool)>, Vec<HashMap<&'static str, (f32, f32)>>) {
    let mut rt = Runtime::new((true, false), reordering, (400.0, window_h), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    rt.update(|s, _| *s = (false, true));
    let frames = (0..120).map(|_| {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        ["above", "a", "b", "below"].into_iter().map(|k| {
            let e = els.iter().find(|e| e.key.as_deref() == Some(k) && !e.exiting).unwrap();
            (k, (e.rect[1], e.rect[3]))
        }).collect()
    }).collect();
    (rt, frames)
}

#[test]
fn a_fold_that_reorders_in_the_same_commit_slides_and_folds_at_once() {
    // All on screen: the fold shuts on its spring while it and `b` slide into their new places,
    // without a jump, and everything lands where the new order lays it out.
    let (rt, frames) = shut_and_swap(900.0);
    for w in frames.windows(2) {
        for k in ["above", "a", "b", "below"] {
            let ((y0, h0), (y1, h1)) = (w[0][k], w[1][k]);
            assert!((y1 - y0).abs() < 60.0 && (h1 - h0).abs() < 60.0, "{k} jumps from {y0}+{h0} to {y1}+{h1}: {frames:?}");
        }
        assert!(w[1]["a"].1 <= w[0]["a"].1 + 1e-3, "the fold only shuts: {frames:?}");
    }
    let last = frames.last().unwrap();
    assert_eq!((last["above"], last["b"], last["a"], last["below"]), ((0.0, 100.0), (100.0, 100.0), (200.0, 40.0), (240.0, 100.0)));
    assert!(frames[36]["a"].1 < 41.0, "the fold shuts on its own 0.18 s spring: {:?}", frames[36]["a"]);
    assert!(!rt.animating);
    // The fold past the window's bottom: what shows of it still shuts and slides without a jump,
    // and `b`, drawn below the window, comes in from its edge rather than from far below it.
    let (_, frames) = shut_and_swap(300.0);
    for w in frames.windows(2) {
        let ((y0, h0), (y1, h1)) = (w[0]["a"], w[1]["a"]);
        assert!((y1 - y0).abs() < 60.0 && ((y1 + h1).min(300.0) - (y0 + h0).min(300.0)).abs() < 60.0, "a jumps from {y0}+{h0} to {y1}+{h1}: {frames:?}");
        assert!((w[1]["b"].0 - w[0]["b"].0).abs() < 60.0, "b jumps: {frames:?}");
    }
    assert!(frames[0]["b"].0 <= 300.0, "{:?}", frames[0]["b"]);
    let last = frames.last().unwrap();
    assert_eq!((last["b"], last["a"]), ((100.0, 100.0), (200.0, 40.0)));
}

/// A section in a fold row: a 28 pt header, sticky to the top, over 1,120 pt of steps when open,
/// 200 pt down a 200 pt scroll whose rows below are 100 pt each.
fn section(open: &bool, _: &mut Cx<bool>) -> El {
    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0).sticky_top(0.0));
    if *open {
        group = group.child(col().key("steps").w_full().children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
    }
    let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
        el().key("before").w_full().h(200.0),
        col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(group),
        el().key("after").w_full().h(100.0),
        el().key("tail").w_full().h(100.0),
    ]);
    col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

#[test]
fn keep_on_screen_holds_a_stuck_header_while_its_fold_shuts() {
    let mut rt = Runtime::new(true, section, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 700.0));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let find = |rt: &Runtime<bool>, k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k) && !e.exiting).unwrap();
    assert!(find(&rt, "hdr").rect[1] == 0.0 && find(&rt, "hdr").stuck > 400.0, "{:?}", find(&rt, "hdr"));
    rt.update(|open, tx| { *open = false; tx.keep_on_screen("hdr"); });
    let mut after = Vec::new();
    for f in 0..120 {
        rt.frame(1.0 / 120.0);
        let hdr = find(&rt, "hdr").rect[1];
        assert!(hdr.abs() < 0.5, "frame {f}: the header moved to {hdr}");
        let a = find(&rt, "after").rect[1];
        // The row below never shows under the header, nor drops once it shows.
        assert!(a >= 28.0 - 0.5, "frame {f}: the row below rose to {a}, over the header");
        after.push(a);
    }
    let shown: Vec<f32> = after.iter().copied().skip_while(|&a| a >= 200.0).collect();
    assert!(shown.windows(2).all(|w| w[1] <= w[0] + 0.5), "the row below only rises once it shows: {after:?}");
    assert!(after[36] < 28.5, "it reaches the header on the fold's own spring: {after:?}");
    assert!(*after.last().unwrap() == 28.0 && !rt.scroll.requests.has_keeps() && !rt.animating, "{after:?}");
}

/// A fold shutting from 600 pt feathers its moving bottom edge to its `fold_feather` depth,
/// and nothing once it lands.
#[test]
fn a_fold_feathers_its_edge_shutting_too() {
    fn folded(open: &bool, _: &mut Cx<bool>) -> El {
        let row = el().key("group").h(if *open { 600.0 } else { 40.0 }).w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).fold_feather(16.0);
        col().key("root").child(col().key("stack").growth(GrowthSpec::default()).children([el().key("above").h(100.0).w_full(), row]))
    }
    let mut rt = Runtime::new(true, folded, (400.0, 900.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = false);
    let group = |rt: &Runtime<bool>| rt.tree.find_slot(|n| n.named("group")).unwrap();
    let masks: Vec<f32> = (0..60).map(|_| {
        rt.frame(1.0 / 120.0);
        rt.paint.row_mask_at(group(&rt))
    }).collect();
    let peak = masks.iter().copied().fold(0.0, f32::max);
    assert!((peak - 16.0).abs() < 1e-3, "shutting, the moving edge feathers {peak} pt deep: {masks:?}");
    assert!(masks.last().is_some_and(|&m| m < 0.0), "and nothing is feathered once it lands: {masks:?}");
}

/// A fold of 40 steps under a sticky 28 pt header, between a 200 pt row above and a row `after`
/// points tall below, in a 200 pt scroll.
fn held_section(s: &(bool, f32), _: &mut Cx<(bool, f32)>) -> El {
    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0).sticky_top(0.0));
    if s.0 {
        group = group.child(col().key("steps").w_full().children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
    }
    let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
        el().key("before").w_full().h(200.0),
        col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(group),
        el().key("after").w_full().h(s.1),
    ]);
    col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

/// A fold's group with 'steps' 28 pt rows under a 28 pt header, and a 100 pt row below.
fn tall_section(s: &(bool, usize, f32), _: &mut Cx<(bool, usize, f32)>) -> El {
    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0).sticky_top(0.0));
    if s.0 {
        group = group.child(col().key("steps").w_full().children((0..s.1).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
    }
    let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
        el().key("before").w_full().h(200.0),
        col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(group),
        el().key("after").w_full().h(s.2),
    ]);
    col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

/// Opening a 1,150–7,000 pt fold at a pinned end carries its own spring at most MAX_END_SWEEP
/// (viewport_h x 0.55, at most 320 pt) and lands the rest at once, rather than sweeping the
/// whole fold past the reader in a fifth of a second.
#[test]
fn a_tall_fold_opening_at_a_pinned_end_sweeps_no_further_than_the_cap() {
    for steps in [2, 40, 250] {
        let mut rt = Runtime::new((false, steps, 100.0), tall_section, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let max = rt.scroll.scrolls.values().next().unwrap().max as f32;
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, max));
        for _ in 0..4 {
            rt.frame(1.0 / 120.0);
        }
        rt.update(|s, tx| {
            s.0 = true;
            tx.keep_on_screen("turn");
        });
        rt.frame(0.0);
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("turn")).unwrap().id;
        let g = rt.motion.grows.get(&id).expect("the fold grows");
        let apex = (200.0f32 * 0.55).min(320.0);
        let travel = g.stop_at().map_or(g.target - g.h, |at| at - g.h);
        assert!(travel <= apex + 0.5, "{steps} steps: the spring travels {travel} pt, over the {apex} pt cap");
        if steps == 250 {
            assert!(g.stop_at().is_some(), "a 7,028 pt opening is capped");
            assert!(travel < 120.0, "a 7,028 pt fold is capped: {travel} pt");
        }
        for _ in 0..120 {
            rt.frame(1.0 / 120.0);
        }
        assert!(!rt.animating, "{steps}: it settles");
        let turn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("turn")).unwrap();
        assert_eq!(turn.rect[3], 28.0 + 28.0 * steps as f32, "{steps}: it ends fully open");
    }
}

/// The cap keeps the tall opening clear of the gate's jumps: the spring's short sweep is
/// smooth, and the rest lands where nothing that shows moves.
#[test]
fn a_tall_fold_opening_at_a_pinned_end_passes_the_motion_gate() {
    let mut run = crate::motion_gate::Run::new(
        Runtime::new((false, 250, 100.0), tall_section, (300.0, 200.0), Env::new(true, 1.0)),
        120.0,
    );
    run.rt.frame(0.0);
    let max = run.rt.scroll.scrolls.values().next().unwrap().max as f32;
    run.rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, max));
    run.idle(0.1);
    run.step();
    run.act("open", |rt| {
        rt.update(|s, tx| {
            s.0 = true;
            tx.keep_on_screen("turn");
        });
    });
    run.play(0.75);
    let findings = run.finish();
    let jumps: Vec<String> = findings.iter()
        .filter(|f| ["jump", "jerk", "stop-start", "reversal", "overshoot", "step-snap"].contains(&f.kind))
        .map(ToString::to_string)
        .collect();
    assert!(jumps.is_empty(), "{jumps:#?}");
    // The capped remainder lands offscreen: the pinned end follows it in one frame, carrying
    // every row that shows by the same delta, so nothing visible moves.
    let offsets: Vec<_> = findings.iter().filter(|f| f.kind == "offset-jump").collect();
    assert!(offsets.iter().all(|f| f.detail.contains("carrying")), "{offsets:#?}");
}

/// An app holding a header on screen (`Tx::keep_on_screen`) while a tall fold opens at a
/// pinned end: the header stays exactly where it shows and the fold opens down the viewport,
/// rather than the end riding the fold's top up out of view under the keep.
#[test]
fn a_tall_fold_opening_at_a_pinned_end_under_a_keep_leaves_its_header_where_it_shows() {
    let mut run = crate::motion_gate::Run::new(
        Runtime::new((false, 250, 100.0), tall_section, (300.0, 200.0), Env::new(true, 1.0)),
        120.0,
    );
    run.rt.frame(0.0);
    let max = run.rt.scroll.scrolls.values().next().unwrap().max as f32;
    run.rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, max));
    run.idle(0.1);
    run.step();
    assert!(run.rt.scroll.scrolls.values().next().is_some_and(|st| st.pinned()), "the viewport starts pinned to its end");
    let hdr = |rt: &Runtime<(bool, usize, f32)>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1];
    let top = hdr(&run.rt);
    assert!(top > 0.0 && top < 200.0, "the header shows {top} pt down the viewport");
    run.act("open", |rt| {
        rt.update(|s, tx| {
            s.0 = true;
            tx.keep_on_screen("hdr");
        });
    });
    let mut tops = Vec::new();
    for _ in 0..120 {
        run.step();
        tops.push(hdr(&run.rt));
    }
    let moved = tops.iter().copied().fold(0.0f32, |most, y| most.max((y - top).abs()));
    assert!(moved < 0.5, "the header moved {moved} pt from {top}: {tops:?}");
    let turn = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("turn")).unwrap();
    assert_eq!(turn.rect[3], 28.0 + 28.0 * 250.0, "the fold ends fully open");
    assert!(!run.rt.animating, "it settles");
    let findings = run.finish();
    let bad: Vec<String> = findings.iter()
        .filter(|f| ["jump", "jerk", "stop-start", "reversal", "overshoot", "step-snap"].contains(&f.kind))
        .map(ToString::to_string)
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Shuts the fold from its stuck header with the timeline scrolled to `offset`, holding the
/// header, and returns each frame's tops of the header, the rows around the fold and every step
/// that draws in the window.
fn shut_from_stuck(after: f32, offset: f32) -> Vec<HashMap<String, f32>> {
    let mut rt = Runtime::new((true, after), held_section, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, offset));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let hdr = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
    assert!(hdr.rect[1] == 0.0 && hdr.stuck > 400.0, "{hdr:?}");
    rt.update(|s, tx| { s.0 = false; tx.keep_on_screen("hdr"); });
    let frames = (0..90).map(|_| {
        rt.frame(1.0 / 120.0);
        rt.elements().into_iter().filter_map(|e| {
            let k = e.key.clone()?;
            let shows = e.rect[1] < 200.0 && e.rect[1] + e.rect[3] > 28.0;
            (["hdr", "before", "after"].contains(&k.as_str()) || (k.starts_with("step-") && shows)).then_some((k, e.rect[1]))
        }).collect()
    }).collect();
    assert!(!rt.animating && !rt.scroll.requests.has_keeps());
    frames
}

/// The most anything that shows moved in one frame, and the frame.
fn biggest_step(frames: &[HashMap<String, f32>]) -> (f32, usize) {
    let mut most = (0.0, 0);
    for (f, w) in frames.windows(2).enumerate() {
        for (k, &y1) in &w[1] {
            let Some(&y0) = w[0].get(k) else { continue };
            let seen = |y: f32| y > -28.0 && y < 200.0;
            if (seen(y0) || seen(y1)) && (y1 - y0).abs() > most.0 { most = ((y1 - y0).abs(), f + 1); }
        }
    }
    most
}

#[test]
fn a_fold_shut_from_its_stuck_header_at_the_end_slides_up_under_it() {
    // 1,120 pt of steps, the header stuck at the top, the last steps and the row below in view:
    // shut, the timeline ends 128 pt down what it shows, so the header comes down to 72.
    let frames = shut_from_stuck(100.0, 1100.0);
    let (most, at) = biggest_step(&frames);
    assert!(most < 24.0, "nothing that shows moves {most} pt in a frame (frame {at}): {:?}", &frames[at.saturating_sub(1)..=at]);
    let after: Vec<f32> = frames.iter().map(|f| f["after"]).collect();
    assert!(after.windows(2).all(|w| w[1] <= w[0] + 0.01), "the row below only rises: {after:?}");
    // The steps that show ride up with the row below the whole way, slowing as the header
    // comes down over them.
    for w in frames.windows(2) {
        for (k, &y1) in w[1].iter().filter(|(k, _)| k.starts_with("step-")) {
            if let Some(&y0) = w[0].get(k) { assert!(y1 <= y0 + 0.01, "{k} moves down, {y0} to {y1}"); }
        }
    }
    let last = frames.last().unwrap();
    assert_eq!((last["hdr"], last["after"], last["before"]), (72.0, 100.0, -128.0));
    assert!(frames[40]["hdr"] > 71.0, "it lands on the fold's own spring: {:?}", frames[40]);
}

#[test]
fn a_fold_shut_from_its_stuck_header_mid_timeline_still_glides() {
    // The rows below fill the window: the header stays, and what shows slides up under it on
    // the fold's spring with the row below, instead of vanishing.
    let frames = shut_from_stuck(300.0, 1100.0);
    let (most, at) = biggest_step(&frames);
    assert!(most < 24.0, "nothing that shows moves {most} pt in a frame (frame {at}): {:?}", &frames[at.saturating_sub(1)..=at]);
    assert!(frames.iter().all(|f| f["hdr"].abs() < 0.01), "the header holds");
    let after: Vec<f32> = frames.iter().map(|f| f["after"]).collect();
    assert!(after[2] > 100.0 && after[12] < 100.0 && after[40] < 28.5, "glides, rather than landing at once: {after:?}");
    assert!(frames[4].keys().any(|k| k.starts_with("step-")), "the steps still show as it shuts: {:?}", frames[4]);
    assert_eq!(*after.last().unwrap(), 28.0);
}

#[test]
fn a_long_fold_shut_from_its_stuck_header_at_the_end_is_one_motion() {
    // The rehearsal's long tool group: shut from its stuck header with the timeline's end just
    // below the window. What shows used to ride the bottom edge up for 2 or 3 frames, stop dead
    // when the end held the row below, and leave the header to come down over it alone, so the
    // steps it covered landed out of sight. Now the steps slow as the header comes down, without
    // a dead stop, nothing moves faster than the fold's own spring, and nothing lands unseen.
    // Down to a few points short of the end, where a frame's shut is more than the end has
    // left to give, and the viewport clamps at its end before the header's hold moves it.
    for short in [130.0, 80.0, 40.0, 20.0, 8.0] {
        let mut rt = Runtime::new((true, 100.0), held_section, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let max = rt.scroll.scrolls.values().next().unwrap().max as f32;
        let offset = max - short;
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, offset));
        for _ in 0..4 { rt.frame(1.0 / 120.0); }
        rt.update(|s, tx| { s.0 = false; tx.keep_on_screen("hdr"); });
        // Each frame: the fold's height, and each element's top, visible height and height.
        #[allow(clippy::type_complexity)]
        let mut frames: Vec<(f32, HashMap<String, (f32, f32, f32)>)> = Vec::new();
        for _ in 0..120 {
            rt.frame(1.0 / 120.0);
            let els = rt.elements();
            let turn = els.iter().find(|e| e.key.as_deref() == Some("turn")).unwrap().rect[3];
            frames.push((turn, els.into_iter().filter_map(|e| {
                let k = e.key.clone()?;
                (k == "hdr" || k == "after" || k.starts_with("step-")).then_some((k, (e.rect[1], e.visible[3], e.rect[3])))
            }).collect()));
        }
        assert!(!rt.animating, "{offset}: it settles");
        let at = |f: usize, k: &str| frames[f].1.get(k).copied();
        for f in 2..frames.len() {
            let spring = (frames[f].0 - frames[f - 1].0).abs();
            for (k, &(y, seen, _)) in &frames[f].1 {
                let (Some((y1, seen1, _)), Some((y0, _, _))) = (at(f - 1, k), at(f - 2, k)) else { continue };
                if seen < 0.5 && seen1 < 0.5 { continue; }
                let (v0, v) = (y1 - y0, y - y1);
                assert!(v.abs() <= spring + 0.5, "{offset}: {k} moves {v} pt in frame {f}, the fold {spring}");
                // Still in view, it doesn't go from moving to stopped (or turn back) in a frame.
                if seen > 0.5 && v0.abs() > 2.0 {
                    assert!(v * v0.signum() >= 0.5 * v0.abs(), "{offset}: {k} goes from {v0} to {v} pt a frame in frame {f}");
                }
            }
        }
        // Nothing travels 40 pt in plain view and then drops out of it in one frame where it rests.
        let last = &frames.last().unwrap().1;
        for (k, &(rest, _, _)) in last.iter().filter(|(k, _)| k.starts_with("step-")) {
            let mut travelled = 0.0;
            for f in 1..frames.len() {
                let (Some((y0, seen0, h)), Some((y, seen, _))) = (at(f - 1, k), at(f, k)) else { continue };
                if seen0 >= h - 0.5 { travelled += (y - y0).abs(); }
                assert!(!(travelled >= 40.0 && seen0 > h * 0.5 && seen < 0.5 && (y - rest).abs() < 0.5),
                    "{offset}: {k} travels {travelled} pt in view, then is cut from view where it rests in frame {f}");
            }
        }
    }
}

/// Shuts the fold from its stuck header as `shut_from_stuck` does, then `at` frames later (0:
/// in the same tick, before a frame draws) opens it again holding its top, and returns each
/// frame's tops of the header, the rows around the fold and every step, from the shut on. No
/// step ever shows above the header.
fn reopen_from_stuck(after: f32, offset: f32, at: usize) -> Vec<HashMap<String, f32>> {
    let mut rt = Runtime::new((true, after), held_section, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, offset));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    rt.update(|s, tx| { s.0 = false; tx.keep_on_screen("hdr"); });
    let mut frames = Vec::new();
    for f in 0..at + 120 {
        if f == at { rt.update(|s, tx| { s.0 = true; tx.keep_on_screen("turn"); }); }
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let hdr = els.iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1];
        for e in els.iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("step-")) && e.visible[3] > 0.5) {
            assert!(e.visible[1] >= hdr - 0.5, "frame {f}: {:?} shows from {} above the header at {hdr}", e.key, e.visible[1]);
        }
        frames.push(els.into_iter().filter_map(|e| {
            let k = e.key.clone()?;
            (["hdr", "before", "after"].contains(&k.as_str()) || k.starts_with("step-")).then_some((k, e.rect[1]))
        }).collect());
    }
    assert!(!rt.animating, "it settles");
    let turn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("turn")).unwrap();
    assert_eq!(turn.rect[3], 28.0 + 40.0 * 28.0, "it ends fully open");
    frames
}

/// The most anything with more than two points in view moved in one frame (a glide opening
/// past the window lands the rest once its edge is within a point or so), and the frame.
fn biggest_reopen_step(frames: &[HashMap<String, f32>]) -> (f32, usize, String) {
    let mut most = (0.0, 0, String::new());
    for (f, w) in frames.windows(2).enumerate() {
        for (k, &y1) in &w[1] {
            let Some(&y0) = w[0].get(k) else { continue };
            let seen = |y: f32| y > -26.0 && y < 198.0;
            if (seen(y0) || seen(y1)) && (y1 - y0).abs() > most.0 { most = ((y1 - y0).abs(), f + 1, k.clone()); }
        }
    }
    most
}

#[test]
fn a_fold_reopened_as_it_shuts_from_its_stuck_header_never_jumps() {
    // At the end (the header comes down once the end holds the row below) and mid-timeline,
    // opened again in the shut's own tick, while its contents ride up under the header, and
    // once the header is coming down: nothing in view moves more than a frame's spring, and
    // what was hidden above comes back above.
    for (after, label) in [(100.0, "at the end"), (300.0, "mid-timeline")] {
        for at in [0, 1, 3, 8, 16, 30] {
            let frames = reopen_from_stuck(after, 1100.0, at);
            let (most, f, key) = biggest_reopen_step(&frames);
            assert!(most < 24.0, "{label}, reopened {at} frames in: {key} moves {most} pt in frame {f}: {:?} -> {:?}",
                frames[f - 1].get(&key), frames[f].get(&key));
            let last = frames.last().unwrap();
            assert!(last.contains_key("step-0") && last["after"] > 0.0, "{label}, {at}: {last:?}");
        }
    }
}

#[test]
fn a_fold_shut_from_its_stuck_header_makes_no_jump_that_shows() {
    // What drops above the window drops in one frame, with the scroll offset by as much: the
    // fold's top and height step, but nothing that shows moves. Shut by a tap or by data, with
    // no input to excuse what the offset brings into view.
    for (after, tap) in [(100.0, true), (300.0, true), (100.0, false), (300.0, false)] {
        let mut run = crate::motion_gate::Run::new(Runtime::new((true, after), held_section, (300.0, 200.0), Env::new(true, 1.0)), 120.0);
        run.rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1100.0));
        run.idle(0.1);
        run.step();
        let shut = |rt: &mut Runtime<(bool, f32)>| rt.update(|s, tx| { s.0 = false; tx.keep_on_screen("hdr"); });
        if tap { run.act("shut", shut) } else { shut(&mut run.rt); run.step() }
        run.play(0.75);
        let jumps: Vec<String> = run.finish().iter().filter(|f| ["jump", "jerk", "offset-jump"].contains(&f.kind)).map(|f| f.to_string()).collect();
        assert!(jumps.is_empty(), "after {after}, tap {tap}: {jumps:#?}");
    }
}

/// Where `below` is drawn on each of the first `n` frames at 120 Hz after the middle row (a
/// fold, or a plain row) leaves the stack.
fn after_removal(fold: bool, n: usize) -> Vec<f32> {
    fn view(s: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        let (present, fold) = *s;
        let mut rows = vec![el().key("above").h(100.0).w_full()];
        if present {
            let row = el().key("group").h(40.0).w_full();
            rows.push(if fold { row.fold_glide(rune_motion::Spring::new(0.3, 0.0)) } else { row });
        }
        rows.push(el().key("below").h(100.0).w_full());
        col().key("root").child(col().key("stack").growth(GrowthSpec::default()).children(rows))
    }
    let mut rt = Runtime::new((true, fold), view, (400.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.state.0 = false;
    rt.commit.dirty = true;
    (0..n).map(|_| {
        rt.frame(1.0 / 120.0);
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("below")).unwrap().rect[1]
    }).collect()
}

#[test]
fn a_fold_glide_row_that_leaves_shuts_at_once() {
    let fold = after_removal(true, 12);
    assert!(fold[1] < 140.0 - 0.5, "the fold starts shutting within two frames: {fold:?}");
    assert!(fold.windows(2).all(|w| w[1] <= w[0]), "and shuts monotonically: {fold:?}");
    let plain = after_removal(false, 12);
    assert!(plain.iter().all(|&y| (y - 140.0).abs() < 1e-3), "a plain row still holds its space while it fades: {plain:?}");
}

/// Each frame at 120 Hz after rows `r0`–`r2` (20 pt folds) come into or leave the stack
/// together: their drawn heights, and where `below` is drawn.
fn block(opening: bool, frames: usize) -> Vec<([f32; 3], f32)> {
    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        let mut rows = vec![el().key("above").h(100.0).w_full()];
        if *present {
            rows.extend((0..3).map(|i| el().key(format!("r{i}")).h(20.0).w_full().fold_glide(rune_motion::Spring::new(0.3, 0.0))));
        }
        rows.push(el().key("below").h(100.0).w_full());
        col().key("root").child(col().key("stack").growth(GrowthSpec::default()).children(rows))
    }
    let mut rt = Runtime::new(!opening, view, (400.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.state = opening;
    rt.commit.dirty = true;
    (0..frames).map(|_| {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let h = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).map_or(0.0, |e| e.rect[3]);
        ([h("r0"), h("r1"), h("r2")], els.iter().find(|e| e.key.as_deref() == Some("below")).unwrap().rect[1])
    }).collect()
}

#[test]
fn fold_rows_that_open_together_fill_top_to_bottom() {
    let frames = block(true, 90);
    for (k, (hs, _)) in frames.iter().enumerate() {
        let part = hs.iter().filter(|&&h| h > 0.01 && h < 19.99).count();
        assert!(part <= 1, "frame {k}: one row at the edge at a time: {hs:?}");
        assert!(hs.windows(2).all(|w| w[1] <= 0.01 || w[0] >= 19.99), "frame {k}: a row opens once the one above is open: {hs:?}");
    }
    assert!(frames.windows(2).all(|w| w[1].1 >= w[0].1), "below moves down, never back: {frames:?}");
    assert!(frames[8].0[0] > 19.99 && frames[8].0[2] < 0.01, "a third in, the top row is open and the last still shut: {:?}", frames[8]);
    assert_eq!(frames.last().unwrap(), &([20.0; 3], 160.0));
}

#[test]
fn fold_rows_that_leave_together_empty_bottom_to_top() {
    let frames = block(false, 90);
    for (k, (hs, _)) in frames.iter().enumerate() {
        let part = hs.iter().filter(|&&h| h > 0.01 && h < 19.99).count();
        assert!(part <= 1, "frame {k}: one row at the edge at a time: {hs:?}");
    }
    assert!(frames.windows(2).all(|w| w[1].1 <= w[0].1), "below moves up, never back: {frames:?}");
    assert!(frames[1].1 < 160.0, "the block starts shutting at once: {:?}", frames[1]);
    assert!((frames.last().unwrap().1 - 100.0).abs() < 1e-3);
}

/// Exact reproducer for issue #3097: a `stick_bottom` viewport pinned to its end opens a
/// `fold_glide` row with `Tx::keep_on_screen("hdr")` vs without a keep.
fn pinned_fold_view(open: &bool, _: &mut Cx<bool>) -> El {
    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0));
    if *open {
        group = group.child(col().key("steps").w_full()
            .children((0..4).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
    }
    let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
        el().key("before").w_full().h(400.0),
        col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.3, 0.0)).child(group),
        el().key("after").w_full().h(100.0),
    ]);
    col().key("scroll").size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

#[test]
fn keep_on_screen_holds_fold_header_when_stick_bottom_starts_pinned() {
    let hdr_y = |rt: &Runtime<bool>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1]
    };

    // With explicit `keep_on_screen("hdr")`: unpins and holds the header still on every frame.
    let mut rt = Runtime::new(false, pinned_fold_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let scroll_id = rt.node("scroll").unwrap().id;
    assert!(rt.scroll.scrolls[&scroll_id].pinned());
    let before = hdr_y(&rt);
    assert!((before - 172.0).abs() < 0.5, "starts at 172 pt: {before}");

    rt.update(|open, tx| { *open = true; tx.keep_on_screen("hdr"); });
    for f in 0..90 {
        rt.frame(1.0 / 60.0);
        let y = hdr_y(&rt);
        assert!((y - before).abs() < 0.5, "frame {f}: kept header drifted from {before} to {y}");
    }
    assert!(!rt.scroll.scrolls[&scroll_id].pinned(), "viewport unpinned cleanly to hold header");
    assert!(!rt.animating, "fold settled");

    // Without `keep_on_screen`: default behavior rides up from the pinned end on its spring.
    let mut rt = Runtime::new(false, pinned_fold_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let scroll_id = rt.node("scroll").unwrap().id;
    rt.update(|open, _| { *open = true; });
    let mut ys = Vec::new();
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        ys.push(hdr_y(&rt));
    }
    assert!(rt.scroll.scrolls[&scroll_id].pinned(), "default fold stays pinned to end");
    assert!(ys[0] > 60.5 && ys[0] < 172.0, "default fold glides up rather than snapping: {:?}", &ys[..6]);
    assert!((*ys.last().unwrap() - 60.0).abs() < 0.5, "default fold rides up by 112 pt: {:?}", ys.last());
}

#[test]
fn keep_on_screen_holds_header_in_pinned_virtual_list_and_late_fold_glide() {
    let check_held = |label: &str, mut rt: Runtime<bool>| {
        rt.frame(0.0);
        for _ in 0..4 { rt.frame(1.0 / 60.0); }
        let scroll_id = rt.node("scroll").unwrap().id;
        assert!(rt.scroll.scrolls[&scroll_id].pinned(), "{label}: starts pinned");
        let hdr_y = |rt: &Runtime<bool>| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1]
        };
        let before = hdr_y(&rt);
        rt.update(|open, tx| { *open = true; tx.keep_on_screen("hdr"); });
        for f in 0..90 {
            rt.frame(1.0 / 60.0);
            let y = hdr_y(&rt);
            assert!((y - before).abs() < 0.5, "{label} frame {f}: header drifted from {before} to {y}");
        }
        assert!(!rt.scroll.scrolls[&scroll_id].pinned(), "{label}: unpinned cleanly");
        assert!(!rt.animating, "{label}: settled");
    };

    // 1. virtual_rows + whole_rows where the row only gets fold_glide in the commit that opens it.
    fn virtual_late_glide(open: &bool, _: &mut Cx<bool>) -> El {
        let open = *open;
        let rows = col().key("stack").w_full().growth(GrowthSpec::default()).whole_rows()
            .virtual_rows(60, 40.0,
                |_: &bool, i| format!("r{i}").into(),
                move |_: &bool, i| {
                    if i != 56 { return el().w_full().h(40.0); }
                    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0));
                    if open {
                        group = group.child(col().key("steps").w_full()
                            .children((0..20).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
                    }
                    let row = col().w_full().child(group);
                    if open { row.fold_glide(rune_motion::Spring::new(0.3, 0.0)) } else { row }
                });
        col().key("scroll").size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    check_held("virtual_late_glide", Runtime::new(false, virtual_late_glide, (300.0, 300.0), Env::new(true, 1.0)));

    // 2. virtual_rows + whole_rows with a nested growth stack + fold_glide inside a virtual row.
    fn virtual_nested_growth(open: &bool, _: &mut Cx<bool>) -> El {
        let open = *open;
        let keys = ["before", "turn", "after"];
        let rows = col().key("stack").w_full().growth(GrowthSpec::default()).whole_rows()
            .virtual_rows(3, 100.0, move |_: &bool, i| keys[i].into(), move |_: &bool, i| match i {
                0 => el().w_full().h(400.0),
                1 => {
                    let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0));
                    if open {
                        group = group.child(col().key("steps").w_full()
                            .children((0..4).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
                    }
                    col().key("inner_stack").w_full().growth(GrowthSpec::default())
                        .child(col().key("inner_fold").w_full().fold_glide(rune_motion::Spring::new(0.3, 0.0)).child(group))
                }
                _ => el().w_full().h(100.0),
            });
        col().key("scroll").size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(rows)
    }
    check_held("virtual_nested_growth", Runtime::new(false, virtual_nested_growth, (300.0, 300.0), Env::new(true, 1.0)));

    // 3. Growth stack inside a wrapper column under a stick_bottom viewport.
    fn wrapped_stack(open: &bool, _: &mut Cx<bool>) -> El {
        let mut group = col().key("group").w_full().child(el().key("hdr").w_full().h(28.0));
        if *open {
            group = group.child(col().key("steps").w_full()
                .children((0..4).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(400.0),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.3, 0.0)).child(group),
            el().key("after").w_full().h(100.0),
        ]);
        col().key("scroll").size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true })
            .child(col().key("wrap").w_full().child(stack))
    }
    check_held("wrapped_stack", Runtime::new(false, wrapped_stack, (300.0, 300.0), Env::new(true, 1.0)));
}

#[test]
fn keep_on_screen_on_row_above_fold_unpins_while_row_below_keeps_end() {
    let y_of = |rt: &Runtime<bool>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect[1]
    };

    // Keep on a row above the fold: unpins and holds both the row above and the fold's header.
    let mut rt = Runtime::new(false, pinned_fold_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let scroll_id = rt.node("scroll").unwrap().id;
    let before = y_of(&rt, "before");
    rt.update(|open, tx| { *open = true; tx.keep_on_screen("before"); });
    for f in 0..90 {
        rt.frame(1.0 / 60.0);
        assert!((y_of(&rt, "before") - before).abs() < 0.5, "frame {f}: row above drifted");
    }
    assert!(!rt.scroll.scrolls[&scroll_id].pinned());

    // Keep on a row below the fold: the fold rides up from the end while `after` stays put.
    let mut rt = Runtime::new(false, pinned_fold_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let scroll_id = rt.node("scroll").unwrap().id;
    let after_y = y_of(&rt, "after");
    rt.update(|open, tx| { *open = true; tx.keep_on_screen("after"); });
    for f in 0..90 {
        rt.frame(1.0 / 60.0);
        assert!((y_of(&rt, "after") - after_y).abs() < 0.5, "frame {f}: row below drifted");
    }
    assert!(rt.scroll.scrolls[&scroll_id].pinned());
}

/// Opening a fold taller than `max_end_sweep` (320 pt) inside a short `stick_bottom` viewport
/// that still fits (or only slightly overflows) must expand downward into the empty room without
/// lifting the header into the gap above or snapping at settle.
#[test]
fn a_fold_opening_into_spare_room_at_a_pinned_end_never_lifts_or_snaps() {
    fn short_session(s: &(bool, usize), _: &mut Cx<(bool, usize)>) -> El {
        let mut group = col().key("group").w_full().pt(26.0).child(el().key("hdr").w_full().h(28.0));
        if s.0 {
            group = group.child(col().key("steps").w_full()
                .children((0..s.1).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(160.0),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group),
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 720.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    // 1. Fits completely when open (15 * 28 = 420 pt body > 320 pt cap, total 674 <= 720):
    // header never moves and the motion gate sees zero jumps or reversals.
    let mut run = crate::motion_gate::Run::new(
        Runtime::new((false, 15), short_session, (300.0, 720.0), Env::new(true, 1.0)),
        120.0,
    );
    run.rt.frame(0.0);
    run.idle(0.1);
    run.step();
    let y_of = |rt: &Runtime<(bool, usize)>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect[1]
    };
    let hdr_start = y_of(&run.rt, "hdr");
    let before_start = y_of(&run.rt, "before");
    run.act("open", |rt| rt.update(|s, _| s.0 = true));
    for f in 0..180 {
        run.step();
        let hdr_y = y_of(&run.rt, "hdr");
        let before_y = y_of(&run.rt, "before");
        assert!((hdr_y - hdr_start).abs() < 0.5, "fits frame {f}: hdr drifted from {hdr_start} to {hdr_y}");
        assert!((before_y - before_start).abs() < 0.5, "fits frame {f}: before drifted from {before_start} to {before_y}");
    }
    assert!(!run.rt.animating);
    let bad: Vec<String> = run.finish().iter()
        .filter(|f| ["jump", "stop-start", "reversal", "overshoot", "step-snap"].contains(&f.kind))
        .map(ToString::to_string)
        .collect();
    assert!(bad.is_empty(), "fits: {bad:#?}");

    // 2. Slightly overflows when open (18 * 28 = 504 pt body, total 758 > 720, overflow 38 pt):
    // header stays locked to `before` (gap never shrinks) and glides smoothly up by 38 pt once
    // the content reaches the viewport bottom.
    let mut run = crate::motion_gate::Run::new(
        Runtime::new((false, 18), short_session, (300.0, 720.0), Env::new(true, 1.0)),
        120.0,
    );
    run.rt.frame(0.0);
    run.idle(0.1);
    run.step();
    let gap = y_of(&run.rt, "hdr") - y_of(&run.rt, "before");
    run.act("open", |rt| rt.update(|s, _| s.0 = true));
    let mut prev_hdr = y_of(&run.rt, "hdr");
    for f in 0..180 {
        run.step();
        let hdr_y = y_of(&run.rt, "hdr");
        let before_y = y_of(&run.rt, "before");
        assert!(((hdr_y - before_y) - gap).abs() < 0.5, "slight overflow frame {f}: gap changed from {gap} to {}", hdr_y - before_y);
        assert!(hdr_y <= prev_hdr + 0.5, "slight overflow frame {f}: hdr reversed down from {prev_hdr} to {hdr_y}");
        prev_hdr = hdr_y;
    }
    assert!((prev_hdr - (hdr_start - 38.0)).abs() < 0.5, "settled at -38 pt: {prev_hdr} vs {}", hdr_start - 38.0);
    assert!(!run.rt.animating);
    let bad: Vec<String> = run.finish().iter()
        .filter(|f| ["jump", "jerk", "stop-start", "reversal", "overshoot", "step-snap"].contains(&f.kind))
        .map(ToString::to_string)
        .collect();
    assert!(bad.is_empty(), "slight overflow: {bad:#?}");

    // 3. Overflows past `spare + max_end_sweep` (40 * 28 = 1120 pt body, spare = 466, end > 0):
    // gap holds while `spare` is filled, and landing at `StopAt` settles at full height cleanly
    // without jumping `after` (which stays pinned to the bottom once `spare` fills).
    let mut rt = Runtime::new((false, 40), short_session, (300.0, 720.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let mut prev_after = y_of(&rt, "after");
    rt.update(|s, _| s.0 = true);
    for f in 0..180 {
        rt.frame(1.0 / 120.0);
        let after_y = y_of(&rt, "after");
        if after_y < 679.0 {
            // Still filling spare room: header stays completely unlifted.
            let hdr_y = y_of(&rt, "hdr");
            assert!((hdr_y - hdr_start).abs() < 0.5, "tall spare frame {f}: hdr lifted from {hdr_start} to {hdr_y}");
        }
        assert!(after_y >= prev_after - 0.5, "tall spare frame {f}: after jumped up from {prev_after} to {after_y}");
        prev_after = after_y;
    }
    assert!(!rt.animating);
    let turn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("turn")).unwrap();
    assert_eq!(turn.rect[3], 26.0 + 28.0 + 40.0 * 28.0);
}

/// Shutting a fold whose row carries top padding above its sticky header (`pt(26.0)`, as in
/// OpenCode's `turns::group`) must clip lifted steps at the header's top rather than letting
/// them peek out above the header in the row's top padding while the fold closes.
#[test]
fn a_padded_fold_shut_from_its_stuck_header_clips_lifted_steps_at_the_header_top() {
    fn padded_section(open: &bool, _: &mut Cx<bool>) -> El {
        let mut group = col().key("group").w_full().pt(26.0).child(el().key("hdr").w_full().h(28.0).sticky_top(0.0));
        if *open {
            group = group.child(col().key("steps").w_full()
                .children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(120.0),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group),
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 260.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    let mut rt = Runtime::new(true, padded_section, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let max = rt.scroll.scrolls.values().next().unwrap().max as f32;
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, max));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let hdr = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
    assert!(hdr.stuck > 400.0, "header starts stuck: {hdr:?}");

    rt.update(|open, tx| { *open = false; tx.keep_on_screen("hdr"); });
    for f in 0..120 {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let hdr_top = els.iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1];
        for e in els.iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("step-")) && e.visible[3] > 0.5) {
            assert!(
                e.visible[1] >= hdr_top - 0.5,
                "frame {f}: {:?} peeked above hdr ({hdr_top}) at visible={:?}",
                e.key, e.visible
            );
        }
    }
    assert!(!rt.animating);
}

/// Opening a tall fold at a pinned `stick_bottom` end (`ride_from_end`) must keep its leading
/// `StickyEdge::Top` header pinned at the rising row's top edge instead of subtracting `lift`.
#[test]
fn a_fold_opening_from_a_pinned_end_keeps_its_sticky_top_header_visible() {
    fn view(s: &(bool, f32), _: &mut Cx<(bool, f32)>) -> El {
        let mut group = col().key("group").w_full().pt(26.0).child(el().key("hdr").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0));
        if s.0 {
            group = group.child(col().key("steps").w_full().children((0..40).map(|k| el().key(format!("step-{k}")).w_full().h(28.0))));
        }
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([
            el().key("before").w_full().h(s.1),
            col().key("turn").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group),
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    for before_h in [620.0_f32, 160.0] {
        let mut run = crate::motion_gate::Run::new(Runtime::new((false, before_h), view, (300.0, 600.0), Env::new(true, 1.0)), 120.0);
        run.idle(0.1);
        run.step();
        let mut prev_y = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap().rect[1];
        run.act("open", |rt| rt.update(|s, _| s.0 = true));
        for f in 0..180 {
            run.step();
            let hdr = run.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
            let unclipped = (hdr.visible[3] - 28.0).abs() <= 0.5 + 1e-3;
            run.assert_invariant("group/hdr", unclipped, "sticky top header stays unclipped");
            assert!(unclipped, "before_h={before_h} frame {f}: hdr clipped: {:?}", hdr.visible);
            assert!(hdr.rect[1] <= prev_y + 0.5, "before_h={before_h} frame {f}: hdr reversed {prev_y} -> {}", hdr.rect[1]);
            prev_y = hdr.rect[1];
        }
        assert!(!run.rt.animating && prev_y.abs() < 0.5, "before_h={before_h}: settled at top: {prev_y}");
        let bad: Vec<_> = run.finish().into_iter().filter(|f| ["jump", "reversal", "overshoot", "step-snap", "invariant"].contains(&f.kind)).collect();
        assert!(bad.is_empty(), "before_h={before_h}: {bad:#?}");
    }
}
