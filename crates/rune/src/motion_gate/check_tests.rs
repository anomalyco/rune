use super::*;

#[allow(clippy::type_complexity)]
fn rec(tracks: Vec<(&str, Vec<(usize, [f32; 4], f32)>)>, frames: usize) -> Recording {
    let mut r = Recording::new((1000.0, 1000.0), 120.0);
    r.frames = frames;
    for (path, fs) in tracks {
        let i = r.track(path, None);
        r.tracks[i].frames = fs.into_iter().map(|(k, rect, op)| (k, Snap { rect, vis: rect, text_rect: None, op, scale: 1.0, flags: INK, phase: f32::NAN, scrolled: [0.0; 2], stuck: 0.0, ..Snap::default() })).collect();
    }
    r
}

fn kinds(r: &Recording) -> Vec<&'static str> {
    check(r).into_iter().map(|f| f.kind).collect()
}

#[test]
fn a_spring_passes_and_a_snap_jumps() {
    let smooth: Vec<_> = (0..60).map(|k| { let p = 1.0 - (-(k as f32) / 8.0).exp(); (k, [0.0, 300.0 - 200.0 * p, 100.0, 40.0], 1.0) }).collect();
    assert!(kinds(&rec(vec![("a", smooth)], 60)).is_empty());
    let snap: Vec<_> = (0..60).map(|k| (k, [0.0, if k < 30 { 300.0 } else { 100.0 }, 100.0, 40.0], 1.0)).collect();
    assert_eq!(kinds(&rec(vec![("a", snap)], 60)), ["jump"]);
    // Gliding at 4 pt a frame, then lurching to 20.
    let mut y = 0.0;
    let lurch: Vec<_> = (0..60).map(|k| { if k > 0 && k < 40 { y += if k < 20 { 4.0 } else { 20.0 } } (k, [0.0, y, 100.0, 40.0], 1.0) }).collect();
    assert_eq!(kinds(&rec(vec![("a", lurch)], 60)), ["jerk"]);
}

/// Climbing 3 pt per word, a word every 0.3 s: as kicks that glide out and rest, or one glide.
#[test]
fn a_climb_in_kicks_is_stop_start_and_a_steady_one_passes() {
    let n = 600;
    // Drawn rects move in 1/128 pt steps.
    let path = |y: fn(usize) -> f32| -> Vec<_> { (0..n).map(|k| (k, [0.0, ((500.0 - y(k)) * 128.0).round() / 128.0, 100.0, 40.0], 1.0)).collect() };
    let mut kicks = rec(vec![("reply", path(|k| 3.0 * (k / 36) as f32 + 3.0 * (1.0 - (-((k % 36) as f32) / 3.0).exp())))], n);
    for k in (0..n).step_by(36) { kicks.inputs.push((k, "event".into())); }
    assert!(kinds(&kicks).contains(&"stop-start"), "{:?}", kinds(&kicks));
    let steady = rec(vec![("reply", path(|k| k.min(480) as f32 / 12.0))], n);
    assert!(kinds(&steady).is_empty(), "{:?}", kinds(&steady));
    // The last of a glide creeping in under a pixel a frame rests between steps, but isn't kicking.
    let creep = rec(vec![("reply", path(|k| 3.0 - 3.0 * (-(k as f32) / 240.0).exp()))], n);
    assert!(!kinds(&creep).contains(&"stop-start"), "{:?}", kinds(&creep));
    // Each kick answering a hand on the app is that hand's.
    for i in &mut kicks.inputs { i.1 = "tap".into(); }
    assert!(!kinds(&kicks).contains(&"stop-start"));
}

#[test]
fn an_instant_toggle_is_reported_where_the_height_changed() {
    let group: Vec<_> = (0..60).map(|k| (k, [0.0, 100.0, 100.0, if k < 30 { 28.0 } else { 84.0 }], 1.0)).collect();
    let below: Vec<_> = (0..60).map(|k| (k, [0.0, if k < 30 { 128.0 } else { 184.0 }, 100.0, 40.0], 1.0)).collect();
    let mut r = rec(vec![("g", group), ("b", below)], 60);
    assert_eq!(kinds(&r), ["jump", "jump"], "with no input, the row below jumps on its own");
    r.inputs.push((30, "tap".into()));
    let f = check(&r);
    assert_eq!(f.iter().map(|f| (f.kind, f.element.as_str())).collect::<Vec<_>>(), [("jump", "g")]);
}

#[test]
fn pops_overshoot_reversal_and_flicker() {
    let pop: Vec<_> = (20..60).map(|k| (k, [0.0, 0.0, 100.0, 40.0], 1.0)).collect();
    assert_eq!(kinds(&rec(vec![("a", pop)], 60)), ["pop-in"]);
    // A row mounting a sliver tall that opens slowly grows in.
    let opens: Vec<_> = (20..60).map(|k| (k, [0.0, 0.0, 100.0, 0.4 + 0.1 * (k - 20) as f32], 1.0)).collect();
    assert!(kinds(&rec(vec![("a", opens)], 60)).is_empty());
    let gone: Vec<_> = (0..20).map(|k| (k, [0.0, 0.0, 100.0, 40.0], 1.0)).collect();
    assert_eq!(kinds(&rec(vec![("a", gone)], 60)), ["pop-out"]);
    let over: Vec<_> = (0..60).map(|k| { let t = k as f32 / 8.0; (k, [0.0, 100.0 + 100.0 * (1.0 - (-t).exp() * (t * 1.5).cos()), 100.0, 40.0], 1.0) }).collect();
    let k = kinds(&rec(vec![("a", over)], 60));
    assert!(k.contains(&"overshoot"), "{k:?}");
    let dogleg: Vec<_> = (0..60).map(|k| { let t = k as f32 / 59.0; (k, [0.0, 100.0 - 40.0 * (t * 3.0).min(1.0) * (1.0 - t) * 4.0 + 200.0 * t * t, 100.0, 40.0], 1.0) }).collect();
    let k = kinds(&rec(vec![("a", dogleg)], 60));
    assert!(k.contains(&"reversal"), "{k:?}");
    let blink: Vec<_> = (0..60).map(|k| (k, [0.0, 0.0, 100.0, 40.0], if (20..24).contains(&k) { 0.3 } else { 1.0 })).collect();
    assert_eq!(kinds(&rec(vec![("a", blink.clone())], 60)), ["flicker"]);
    // A container whose contents are all hidden draws nothing as it dips.
    let mut r = rec(vec![("a", blink)], 60);
    for f in &mut r.tracks[0].frames { f.1.flags = 0; }
    assert!(kinds(&r).is_empty());
}

#[test]
fn words_that_swap_in_place_are_a_text_swap_but_a_ticking_count_is_not() {
    let still: Vec<(usize, [f32; 4], f32)> = (0..60).map(|k| (k, [0.0, 0.0, 100.0, 20.0], 1.0)).collect();
    let with = |words: &[(usize, &str)]| {
        let mut r = rec(vec![("a", still.clone())], 60);
        r.tracks[0].words = words.iter().map(|(k, w)| (*k, w.to_string())).collect();
        kinds(&r)
    };
    assert_eq!(with(&[(0, "Read backoff.ts"), (30, "Grep retryBudget")]), ["text-swap"]);
    assert!(with(&[(0, "9s"), (30, "10s")]).is_empty(), "a clock ticks");
    assert!(with(&[(0, "Looks"), (30, "Looks right")]).is_empty(), "streaming words grow");
    assert!(with(&[(0, "run \u{2066}t\u{2069}"), (30, "run \u{2066}th\u{2069}")]).is_empty(), "words grow inside an isolate");
    assert_eq!(with(&[(0, "run \u{2066}test\u{2069}"), (30, "run \u{2066}build\u{2069}")]), ["text-swap"]);
    // A streaming link's box widens with its next word.
    let link: Vec<_> = (0..60).map(|k| (k, [0.0, 0.0, if k < 30 { 40.0 } else { 85.0 }, 20.0], 1.0)).collect();
    let mut r = rec(vec![("a", link)], 60);
    assert_eq!(kinds(&r), ["jump"]);
    r.tracks[0].words = vec![(0, "health".into()), (30, "health check".into())];
    assert!(kinds(&r).is_empty(), "{:?}", kinds(&r));
}

#[test]
fn a_loop_that_restarts_jumps_and_a_finished_run_goes_quiet() {
    let still: Vec<(usize, [f32; 4], f32)> = (0..120).map(|k| (k, [0.0, 0.0, 100.0, 20.0], 1.0)).collect();
    let looping = |restart: Option<usize>| {
        let mut r = rec(vec![("a", still.clone())], 120);
        for (k, f) in r.tracks[0].frames.iter_mut() {
            let t = restart.filter(|&at| *k >= at).map_or(*k, |at| *k - at);
            f.phase = (t as f32 / 144.0).rem_euclid(1.0);
        }
        r
    };
    // Wrapping round from 1 to 0 is a usual step.
    assert!(kinds(&looping(None)).is_empty());
    assert_eq!(kinds(&looping(Some(60))), ["loop-jump"]);
    let mut r = rec(vec![("a", (0..300).map(|k| (k, [0.0, 0.0, 100.0, 20.0], 1.0)).collect())], 300);
    r.quiet_from = Some(100);
    r.awake = (0..300).map(|k| k < 180).collect();
    assert!(kinds(&r).is_empty(), "settling within a second is fine");
    r.awake[260] = true;
    assert_eq!(kinds(&r), ["wakes-after-end"]);
}

#[test]
fn a_row_that_loses_its_key_remounts_but_one_that_becomes_another_element_does_not() {
    let fade = |from: usize, to: usize, out: bool| -> Vec<(usize, [f32; 4], f32)> {
        (from..to).map(|k| (k, [0.0, 0.0, 300.0, 20.0], if out && k >= 30 { 1.0 - (k - 29) as f32 / 10.0 } else if !out { ((k - 29) as f32 / 10.0).min(1.0) } else { 1.0 })).collect()
    };
    let found = |old: &str, new: &str| {
        let mut r = rec(vec![(old, fade(0, 40, true)), (new, fade(30, 60, false))], 60);
        for f in r.tracks[0].frames.iter_mut().filter(|f| f.0 >= 30) { f.1.flags |= EXITING; }
        for t in &mut r.tracks { t.text = Some("Got it, I'll look.".into()); }
        kinds(&r).contains(&"remount")
    };
    assert!(found("list/row-0/label", "list/row-1/label"));
    assert!(!found("tray/pending/label", "list/row/text"));
}

#[test]
fn a_pinned_scroll_that_stops_following_is_unpinned_unless_someone_scrolled() {
    let view: Vec<_> = (0..60).map(|k| (k, [0.0, 0.0, 100.0, 200.0], 1.0)).collect();
    let grows = |follows: bool| -> Vec<(usize, [f32; 4], f32)> {
        (0..60usize).map(|k| { let h = 400.0 + k.saturating_sub(30) as f32; (k, [0.0, if follows { 200.0 - h } else { -200.0 }, 100.0, h], 1.0) }).collect()
    };
    let unpinned = |follows: bool, input: Option<&str>| {
        let mut r = rec(vec![("scroll", view.clone()), ("scroll/content", grows(follows))], 60);
        r.tracks[1].parent = Some(0);
        for f in &mut r.tracks[1].frames { f.1.vis = [0.0, 0.0, 100.0, 200.0]; }
        r.inputs.extend(input.map(|what| (31, what.to_owned())));
        kinds(&r).contains(&"unpinned")
    };
    assert!(!unpinned(true, None));
    assert!(unpinned(false, None));
    assert!(unpinned(false, Some("event (3 left)")), "data arriving isn't a hand on the scroll");
    assert!(!unpinned(false, Some("scroll up")));
}

#[test]
fn a_second_sibling_under_one_key_shows_twice() {
    let row = |y: f32| -> Vec<(usize, [f32; 4], f32)> { (0..60).map(|k| (k, [0.0, y, 100.0, 20.0], 1.0)).collect() };
    assert!(kinds(&rec(vec![("list/row-7", row(0.0))], 60)).is_empty());
    assert_eq!(kinds(&rec(vec![("list/row-7", row(0.0)), ("list/row-7#dup1", row(20.0))], 60)), ["twice"]);
}

#[test]
fn a_flight_that_lands_under_a_clip_lands_unseen() {
    let flight: Vec<_> = (0..60).map(|k| {
        let t = (k as f32 / 30.0).min(1.0);
        (k, [0.0, 100.0 + 300.0 * t * t * (3.0 - 2.0 * t), 100.0, 40.0], 1.0)
    }).collect();
    let landed = |clipped: bool, moved: bool| {
        let fs = if moved { flight.clone() } else { (0..60).map(|k| (k, [0.0, 400.0, 100.0, 40.0], 1.0)).collect() };
        let mut r = rec(vec![("flight", fs)], 60);
        for f in r.tracks[0].frames.iter_mut().filter(|f| clipped && f.0 >= 40) { f.1.vis = [0.0, 0.0, 0.0, 0.0]; }
        kinds(&r)
    };
    assert!(landed(false, true).is_empty(), "{:?}", landed(false, true));
    assert_eq!(landed(true, true), ["lands-unseen"]);
    assert!(landed(true, false).is_empty(), "a still element a clip covers didn't fly there");
}

#[test]
fn where_counts_roll_a_ticking_count_is_a_text_swap_but_a_rolling_label_is_not() {
    let still: Vec<(usize, [f32; 4], f32)> = (0..60).map(|k| (k, [0.0, 0.0, 100.0, 20.0], 1.0)).collect();
    let mut r = rec(vec![("count", still.clone())], 60);
    r.tracks[0].words = vec![(0, "9s".into()), (30, "10s".into())];
    assert!(kinds(&r).is_empty());
    r.counts_roll = true;
    assert_eq!(kinds(&r), ["text-swap"], "a clock that snaps instead of rolling");
    // The label over its rolling glyphs reads "9s" then "10s" as its digits roll.
    let glyph = r.track("count/digit-1", Some(0));
    r.tracks[glyph].frames = (0..60).map(|k| (k, Snap { rect: [0.0, 0.0, 8.0, 20.0], vis: [0.0, 0.0, 8.0, 20.0], text_rect: None, op: 1.0, scale: 1.0, flags: INK, phase: f32::NAN, scrolled: [0.0; 2], stuck: 0.0, ..Snap::default() })).collect();
    assert!(kinds(&r).is_empty());
}

#[test]
fn motion_inside_a_scroll_is_judged_against_the_scroll() {
    // A list follows its growing end, carrying its content up 2 pt a frame, while a node in it
    // moves on its own. `scrolled` is how far the scroll carries the node.
    let offset = |k: usize| 2.0 * k as f32;
    let run = |own: &dyn Fn(usize) -> f32, flags: u8, told: bool| {
        let fs: Vec<_> = (0..60).map(|k| (k, [0.0, 300.0 + own(k) - offset(k), 100.0, 40.0], 1.0)).collect();
        let mut r = rec(vec![("list/node", fs)], 60);
        for (k, f) in &mut r.tracks[0].frames {
            f.flags |= flags;
            if told { f.scrolled = [0.0, offset(*k)]; }
        }
        kinds(&r)
    };
    // Gliding down 60 pt: fast at first, so on screen it falls, then rises with the scroll.
    let glide = |k: usize| 60.0 * (1.0 - (-(k as f32) / 8.0).exp());
    assert!(run(&glide, 0, false).contains(&"reversal"), "on screen the glide and the scroll turn back");
    assert!(run(&glide, 0, true).is_empty(), "against the scroll it is one glide");
    assert!(run(&glide, SCROLLING, true).is_empty());
    // Wobbling in place: on screen the scroll's 2 pt a frame hides the turns.
    let wobble = |k: usize| 2.5 * (k as f32 * 0.6).sin();
    assert!(run(&wobble, 0, false).is_empty(), "on screen it only ever rises");
    assert_eq!(run(&wobble, 0, true), ["jiggle"], "against the scroll it wobbles");
    assert_eq!(run(&wobble, SCROLLING, true), ["jiggle"], "a scroll that moves doesn't excuse it");
}

/// A list's content, scrolled into a 400 pt viewport at the window's top, and rows in it: each
/// track's rect per frame, its visible part the rect cut to the viewport.
fn scrolled_list(tracks: Vec<(&str, Vec<[f32; 4]>)>) -> Recording {
    let mut r = Recording::new((1000.0, 1000.0), 120.0);
    r.frames = 60;
    for (path, rects) in tracks {
        let parent = path.rsplit_once('/').map(|(p, _)| r.tracks.iter().position(|t| t.path == p).unwrap());
        let i = r.track(path, parent);
        r.tracks[i].frames = rects.into_iter().enumerate().map(|(k, rect)| {
            let (y0, y1) = (rect[1].max(0.0), (rect[1] + rect[3]).min(400.0));
            let vis = [rect[0], y0, rect[2], (y1 - y0).max(0.0)];
            (k, Snap { rect, vis, text_rect: None, op: 1.0, scale: 1.0, flags: INK, phase: f32::NAN, scrolled: [0.0, 600.0], stuck: 0.0, ..Snap::default() })
        }).collect();
    }
    r
}

#[test]
fn a_jump_is_what_shows_jumping() {
    let at = |k: usize, a: [f32; 4], b: [f32; 4]| if k < 30 { a } else { b };
    let still = |rect: [f32; 4]| vec![rect; 60];
    // A row teleported 100 pt while it shows, the list still.
    let list = still([0.0, -600.0, 100.0, 2000.0]);
    let row: Vec<_> = (0..60).map(|k| at(k, [0.0, 100.0, 100.0, 40.0], [0.0, 200.0, 100.0, 40.0])).collect();
    assert_eq!(kinds(&scrolled_list(vec![("list", list.clone()), ("list/row", row)])), ["jump"]);
    // A fold drops 900 pt above the window with the offset: the content's top and height step,
    // its visible part and the rows that show stay put.
    let content: Vec<_> = (0..60).map(|k| at(k, [0.0, -1100.0, 100.0, 1500.0], [0.0, -200.0, 100.0, 600.0])).collect();
    let fold: Vec<_> = (0..60).map(|k| at(k, [0.0, -900.0, 100.0, 1200.0], [0.0, 0.0, 100.0, 300.0])).collect();
    let shown = |y: f32| still([0.0, y, 100.0, 40.0]);
    let r = scrolled_list(vec![("list", content), ("list/fold", fold), ("list/fold/a", shown(100.0)), ("list/fold/b", shown(200.0)), ("list/c", shown(320.0))]);
    assert!(kinds(&r).is_empty(), "{:?}", check(&r));
    // The content jumps 100 pt and the rows that show jump with it: one offset jump.
    let content: Vec<_> = (0..60).map(|k| at(k, [0.0, -600.0, 100.0, 2000.0], [0.0, -500.0, 100.0, 2000.0])).collect();
    let row = |y: f32| (0..60).map(|k| at(k, [0.0, y, 100.0, 40.0], [0.0, y + 100.0, 100.0, 40.0])).collect::<Vec<_>>();
    assert_eq!(kinds(&scrolled_list(vec![("list", content), ("list/a", row(0.0)), ("list/b", row(100.0)), ("list/c", row(200.0))])), ["offset-jump"]);
}

#[test]
fn matched_handover_pairs_source_and_target_and_rejects_broken_or_unrecorded_remounts() {
    let smooth = |from: [f32; 4], to: [f32; 4], start: usize, len: usize| -> Vec<(usize, [f32; 4], f32)> {
        (0..len).map(|j| {
            let t = (j + 1) as f32 / 8.0;
            let p = 1.0 - (1.0 + t) * (-t).exp();
            let rect = std::array::from_fn(|a| from[a] + (to[a] - from[a]) * p);
            (start + j, rect, 1.0)
        }).collect()
    };
    let src_rect = [180.0, 115.0, 50.0, 25.0];
    let dst_end = [120.0, 20.0, 160.0, 80.0];
    let before: Vec<_> = (0..30).map(|k| (k, src_rect, 1.0)).collect();
    let after = smooth(src_rect, dst_end, 30, 30);

    // 1. Clean morphing handover (like matched-zoom): 0 findings.
    let mut r = rec(vec![("board/card", before.clone()), ("card", after.clone())], 60);
    r.handover(30, "board/card", "card", src_rect, after[0].1);
    assert!(kinds(&r).is_empty(), "clean morphing handover: {:?}", check(&r));

    // 2. Clean same-size flight: no pop-out, pop-in, or appear-then-jump.
    let same_end = [260.0, 115.0, 50.0, 25.0];
    let same_after = smooth(src_rect, same_end, 30, 30);
    let mut r = rec(vec![("left/card", before.clone()), ("right/card", same_after.clone())], 60);
    r.handover(30, "left/card", "right/card", src_rect, same_after[0].1);
    assert!(kinds(&r).is_empty(), "clean same-size handover: {:?}", check(&r));

    // 3. Handover with target one frame late: bad-handover (and pop-out).
    let late = smooth(src_rect, dst_end, 31, 29);
    let mut r = rec(vec![("board/card", before.clone()), ("card", late.clone())], 60);
    r.handover(30, "board/card", "card", src_rect, late[0].1);
    let ks = kinds(&r);
    assert!(ks.contains(&"bad-handover"), "late target must report bad-handover: {ks:?}");
    assert!(ks.contains(&"pop-out"), "late target must not excuse pop-out: {ks:?}");

    // 4. Handover with target already mounted (early): bad-handover.
    let mut early = vec![(29, src_rect, 1.0)];
    early.extend(after.iter().copied());
    let mut r = rec(vec![("board/card", before.clone()), ("card", early)], 60);
    r.handover(30, "board/card", "card", src_rect, after[0].1);
    assert!(kinds(&r).contains(&"bad-handover"), "early target: {:?}", check(&r));

    // 5. Handover to a rect 5 px away: bad-handover.
    let shifted_start = [185.0, 115.0, 50.0, 25.0];
    let shifted = smooth(shifted_start, dst_end, 30, 30);
    let mut r = rec(vec![("board/card", before.clone()), ("card", shifted.clone())], 60);
    r.handover(30, "board/card", "card", src_rect, shifted[0].1);
    assert!(kinds(&r).contains(&"bad-handover"), "5 px jump: {:?}", check(&r));

    // 6. Handover with mismatched opacity: bad-handover.
    let mut dim = after.clone();
    dim[0].2 = 0.5;
    let mut r = rec(vec![("board/card", before.clone()), ("card", dim)], 60);
    r.handover(30, "board/card", "card", src_rect, after[0].1);
    assert!(kinds(&r).contains(&"bad-handover"), "opacity mismatch: {:?}", check(&r));

    // 7. Plain remount with no recorded handover: still a pop-out (and pop-in for same-size).
    let plain_still: Vec<_> = (30..60).map(|k| (k, src_rect, 1.0)).collect();
    let r = rec(vec![("board/card", before), ("card", plain_still)], 60);
    let ks = kinds(&r);
    assert!(ks.contains(&"pop-out"), "plain remount must still report pop-out: {ks:?}");
    assert!(ks.contains(&"pop-in"), "plain remount must still report pop-in: {ks:?}");
}

#[test]
fn excursion_catches_expand_hold_collapse_and_passes_monotonic_expand() {
    // Smooth +30 pt expand (30 frames), 0.5 s hold (60 frames), -30 pt collapse (30 frames) at 120 Hz.
    let mut bounce = Vec::new();
    for k in 0..160 {
        let y = if k < 20 {
            200.0
        } else if k < 50 {
            let t = (k - 20) as f32 / 30.0;
            200.0 - 30.0 * t * t * (3.0 - 2.0 * t)
        } else if k < 110 {
            170.0
        } else if k < 140 {
            let t = (k - 110) as f32 / 30.0;
            170.0 + 30.0 * t * t * (3.0 - 2.0 * t)
        } else {
            200.0
        };
        bounce.push((k, [0.0, y, 200.0, 24.0], 1.0));
    }
    let mut r = rec(vec![("row", bounce)], 160);
    // "event" inputs do NOT reset the excursion window.
    r.inputs.push((20, "event.expand".into()));
    r.inputs.push((110, "event.collapse".into()));
    let f = check(&r);
    assert!(f.iter().any(|x| x.kind == "excursion" && x.detail.contains("60.0 pt")), "{f:?}");

    // User input mid-window excuses it.
    let mut user = rec(vec![("row", r.tracks[0].frames.iter().map(|(k, s)| (*k, s.rect, s.op)).collect())], 160);
    user.inputs.push((110, "tap".into()));
    assert!(!kinds(&user).contains(&"excursion"), "{:?}", check(&user));

    // Monotonic +30 pt expand scores 0 excursion.
    let mono: Vec<_> = (0usize..120).map(|k| {
        let t = (k.saturating_sub(20).min(30)) as f32 / 30.0;
        let y = 200.0 - 30.0 * t * t * (3.0 - 2.0 * t);
        (k, [0.0, y, 200.0, 24.0], 1.0)
    }).collect();
    let r_mono = rec(vec![("row", mono)], 120);
    assert!(!kinds(&r_mono).contains(&"excursion"), "{:?}", check(&r_mono));
    assert_eq!(excursion::max_track_excursion(&r_mono, &r_mono.tracks[0]).map_or(0.0, |x| x.0), 0.0);
}

#[test]
fn excursion_ignores_centered_rotation_aabb_and_catches_real_vertical_bounce() {
    // A 12x12 chevron rotating 0 -> 90 deg about its center (106, 106): its rotated AABB
    // expands to 12*sqrt(2) (~17 pt) at 45 deg, shifting rect[1] by ~(sqrt(2)-1)/2*12 (~2.5 pt)
    // out and back (~5 pt TV) while its vertical center stays fixed.
    let rotated = |cy_at: &dyn Fn(f32) -> f32| -> Vec<(usize, [f32; 4], f32)> {
        (0usize..90).map(|k| {
            let t = ((k.saturating_sub(15) as f32) / 40.0).clamp(0.0, 1.0);
            let p = t * t * (3.0 - 2.0 * t);
            let angle = p * std::f32::consts::FRAC_PI_2;
            let side = 12.0 * (angle.cos().abs() + angle.sin().abs());
            let cx = 106.0;
            let cy = cy_at(p);
            (k, [cx - side * 0.5, cy - side * 0.5, side, side], 1.0)
        }).collect()
    };

    // Pure centered rotation: 0 excursion and no false reversal/overshoot/jiggle.
    let r_pure = rec(vec![("chevron", rotated(&|_| 106.0))], 90);
    assert!(
        excursion::max_track_excursion(&r_pure, &r_pure.tracks[0]).map_or(0.0, |x| x.0) < 1e-3,
        "centered rotation must score ~0 excursion"
    );
    assert!(kinds(&r_pure).is_empty(), "pure centered rotation must pass: {:?}", check(&r_pure));

    // Centered rotation while gliding monotonically upward 30 pt: still 0 excursion and clean.
    let r_glide = rec(vec![("chevron", rotated(&|p| 106.0 - 30.0 * p))], 90);
    assert!(
        excursion::max_track_excursion(&r_glide, &r_glide.tracks[0]).map_or(0.0, |x| x.0) < 1e-3,
        "rotating during monotonic glide must score ~0 excursion"
    );
    assert!(kinds(&r_glide).is_empty(), "rotating monotonic glide must pass: {:?}", check(&r_glide));

    // Centered rotation combined with a real 6 pt vertical center bounce (12 pt excursion): caught.
    let r_bounce = rec(vec![("chevron", rotated(&|p| 106.0 - 6.0 * (p * std::f32::consts::PI).sin()))], 90);
    let f = check(&r_bounce);
    assert!(
        f.iter().any(|x| x.kind == "excursion" && x.detail.contains("12.0 pt")),
        "real vertical bounce during rotation must still report excursion: {f:?}"
    );

    // Non-rotating centered scale pulse (scale changes 1.0 -> 1.3 -> 1.0) is not mistaken for rotation.
    let scale_pulse: Vec<_> = (0usize..90).map(|k| {
        let t = ((k.saturating_sub(15) as f32) / 40.0).clamp(0.0, 1.0);
        let s = 1.0 + 0.3 * (t * std::f32::consts::PI).sin();
        let side = 20.0 * s;
        (k, [100.0 - side * 0.5, 100.0 - side * 0.5, side, side], 1.0)
    }).collect();
    let mut r_scale = rec(vec![("badge", scale_pulse)], 90);
    for (k, snap) in &mut r_scale.tracks[0].frames {
        let t = ((k.saturating_sub(15) as f32) / 40.0).clamp(0.0, 1.0);
        snap.scale = 1.0 + 0.3 * (t * std::f32::consts::PI).sin();
    }
    assert!(
        kinds(&r_scale).contains(&"reversal"),
        "non-rotating centered scale pulse must still report reversal: {:?}",
        check(&r_scale)
    );
}

#[test]
fn step_snap_catches_one_frame_snap_followed_by_spring_settle_even_while_scrolling_or_live() {
    let mut fs = Vec::new();
    let mut y = 200.0f32;
    for k in 0..80 {
        if k == 30 {
            y += 40.0; // 1-frame +40 pt snap from rest
        } else if k == 31 {
            y += 6.0; // spring settle frame (blocked jump because after >= 0.5)
        } else if k == 32 {
            y += 3.0;
        } else if k == 33 {
            y += 1.0;
        }
        fs.push((k, [0.0, y, 200.0, 30.0], 1.0));
    }
    let mut r = rec(vec![("row", fs)], 80);
    // Still caught with SCROLLING | LIVE flags and "event" input!
    for (_, s) in &mut r.tracks[0].frames {
        s.flags |= SCROLLING | LIVE;
    }
    r.inputs.push((30, "event.retry_cleared".into()));
    let f = check(&r);
    assert!(f.iter().any(|x| x.kind == "step-snap" && x.frame == 30), "{f:?}");

    // Excused by Tx::instant() on frame 30.
    r.instant = vec![false; 80];
    r.instant[30] = true;
    assert!(!kinds(&r).contains(&"step-snap"), "Tx::instant must excuse step-snap: {:?}", check(&r));

    // Excused by user input on frame 30.
    r.instant[30] = false;
    r.inputs.push((30, "tap".into()));
    assert!(!kinds(&r).contains(&"step-snap"), "user input must excuse step-snap: {:?}", check(&r));
}

#[test]
fn ink_overlap_catches_overlapping_text_nodes_and_skips_faint_or_tooltips() {
    let a: Vec<_> = (0..30).map(|k| (k, [20.0, 100.0, 80.0, 16.0], 0.65)).collect();
    let b: Vec<_> = (0..30).map(|k| (k, [20.0, 100.0, 130.0, 16.0], 0.65)).collect();
    let mut r = rec(vec![("lane/slot0", a), ("lane/slot1", b)], 30);
    for t in &mut r.tracks {
        t.role = "text";
        for (_, s) in &mut t.frames {
            s.flags |= TEXT;
            s.text_rect = Some(s.rect);
        }
    }
    let f = check(&r);
    assert!(f.iter().any(|x| x.kind == "ink-overlap"), "{f:?}");
    assert_eq!(overlap::overlap_frames(&r), 30);

    // Below 0.15 opacity: no overlap.
    for (_, s) in &mut r.tracks[1].frames {
        s.op = 0.10;
    }
    assert!(!kinds(&r).contains(&"ink-overlap"));

    // Tooltip role: skipped.
    for (_, s) in &mut r.tracks[1].frames {
        s.op = 0.9;
    }
    r.tracks[1].role = "tooltip";
    assert!(!kinds(&r).contains(&"ink-overlap"));
}

#[test]
fn ink_overlap_respects_per_frame_composite_ancestor() {
    use super::paint::Paint;
    use crate::el::motion::MotionIntent;

    let frames: Vec<_> = (0..30).map(|k| (k, [20.0, 100.0, 80.0, 16.0], 0.9)).collect();
    let mut r = rec(
        vec![("f0", frames.clone()), ("f0/tap3", frames.clone()), ("f0/core", frames)],
        30,
    );
    r.tracks[1].parent = Some(0);
    r.tracks[2].parent = Some(0);
    for t in &mut r.tracks[1..] {
        t.role = "text";
        for (_, s) in &mut t.frames {
            s.flags |= TEXT;
            s.text_rect = Some(s.rect);
        }
    }
    // Mark container f0 as COMPOSITE on frames 0..15, unmarked on frames 15..30.
    r.tracks[0].paint = (0..30)
        .map(|k| {
            Some(Paint {
                intent: if k < 15 { MotionIntent::COMPOSITE.bits() } else { 0 },
                ..Paint::default()
            })
        })
        .collect();
    assert_eq!(overlap::overlap_frames(&r), 15);
    let overlaps: Vec<_> = check(&r).into_iter().filter(|f| f.kind == "ink-overlap").collect();
    assert_eq!(overlaps.len(), 1, "{overlaps:?}");
    assert_eq!(overlaps[0].frame, 15, "{overlaps:?}");
}

#[test]
fn scroll_fight_catches_opposing_deltas_and_rapid_sign_flip() {
    // Opposing Δmax_y (+5) and Δoffset_y (-3) for 3 frames while pinned.
    let mut r = Recording::new((400.0, 300.0), 120.0);
    r.frames = 40;
    for k in 0..40 {
        let (max_y, offset_y) = if k < 10 {
            (500.0, 500.0)
        } else if k < 14 {
            let d = (k - 9) as f32;
            (500.0 + 5.0 * d, 500.0 - 3.0 * d)
        } else {
            (520.0, 488.0)
        };
        r.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y,
            max_y,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(kinds(&r).contains(&"scroll-fight"), "{:?}", check(&r));

    // Rapid sign flip (+6 pt then -6 pt within 0.2 s) while pinned.
    let mut flip = Recording::new((400.0, 300.0), 120.0);
    flip.frames = 40;
    for k in 0..40 {
        let off = if k < 10 {
            500.0
        } else if k < 16 {
            500.0 + (k - 9) as f32
        } else if k < 22 {
            506.0 - (k - 15) as f32
        } else {
            500.0
        };
        flip.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y: off,
            max_y: off,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(kinds(&flip).contains(&"scroll-fight"), "{:?}", check(&flip));

    // +250 pt followed by > 0.5 s idle (80 frames @ 120 Hz) then -25 pt must NOT trigger scroll-fight.
    let mut delayed = Recording::new((400.0, 300.0), 120.0);
    delayed.frames = 140;
    for k in 0..140 {
        let off = if k < 10 {
            500.0
        } else if k < 35 {
            500.0 + (k - 9) as f32 * 10.0
        } else if k < 115 {
            750.0
        } else if k < 120 {
            750.0 - (k - 114) as f32 * 5.0
        } else {
            725.0
        };
        delayed.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y: off,
            max_y: off,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(!kinds(&delayed).contains(&"scroll-fight"), "{:?}", check(&delayed));
}

#[test]
fn scroll_fight_follows_the_pinned_extreme_through_fractional_steps() {
    // The tail gives space back faster than the first line of a reply grows.
    // Each retreat is < 0.32 pt, and a tiny counterstep splits the return.
    let offsets = [
        914.773, 914.797, 914.703, 914.438, 914.125, 913.852, 913.711, 913.742,
        913.961, 913.941, 914.188, 914.375, 915.0,
    ];
    let mut r = Recording::new((400.0, 300.0), 120.0);
    r.frames = offsets.len();
    for y in offsets {
        r.scroll_tracks.push(vec![ScrollSample::basic("scroll", y, y, true)]);
    }
    r.inputs.push((6, "event: new reply".into()));
    let turns = |r: &Recording| {
        check(r).into_iter().filter(|f| f.kind == "scroll-fight").map(|f| f.frame).collect::<Vec<_>>()
    };
    assert_eq!(turns(&r), [11]);
    r.inputs.push((6, "wheel".into()));
    assert!(turns(&r).is_empty());
    r.inputs.clear();
    r.scroll_tracks[6][0].pinned = false;
    assert!(turns(&r).is_empty());

    r.scroll_tracks = [10., 11., 10.75, 10.5, 10.75, 10.5, 11., 12.]
        .map(|y| vec![ScrollSample::basic("scroll", y, y, true)]).into();
    r.frames = r.scroll_tracks.len();
    assert!(turns(&r).is_empty(), "a half-point plateau is not a reversal");
}

#[test]
fn scroll_fight_resets_at_rest_and_measures_what_moved_on_screen() {
    let pinned = |offsets: &[f32]| {
        let mut r = Recording::new((400.0, 300.0), 120.0);
        r.frames = offsets.len();
        for &y in offsets {
            r.scroll_tracks.push(vec![ScrollSample::basic("scroll", y, y, true)]);
        }
        r
    };
    let turns = |r: &Recording| kinds(r).contains(&"scroll-fight");
    for growth in [250.0, 0.49] {
        let mut y = [500.0 + growth; 85];
        y[0] = 500.0;
        y[83] += 0.025;
        y[84] -= 25.0;
        assert!(!turns(&pinned(&y)), "a nudge after rest revived stale movement");
    }
    let mut r = pinned(&[10., 12., 11., 10.]);
    assert!(turns(&r));
    r.scroll_tracks[2][0].user_scrolling = true;
    assert!(!turns(&r));
    r.scroll_tracks[2][0].user_scrolling = false;
    r.loads.push(2);
    assert!(!turns(&r));

    let mut rebased = pinned(&[10., 13., 8., 9.]);
    rebased.scroll_tracks[2][0].committed_keep_y = -5.;
    assert!(!turns(&rebased));
    rebased.scroll_tracks[2][0].committed_keep_y = -4.;
    assert!(turns(&rebased), "real backslide during a keep was lost");

    for scale in [1.25, 1.5, 1.75, 2.25, 3.0] {
        let grid = 64.0 * scale;
        let peak = 1037.0 / grid;
        let bottom = (1037.0 - 0.5 * grid) / grid;
        let mut plateau = pinned(&[0., peak, bottom]);
        plateau.frame_meta = vec![FrameMeta { scale, ..FrameMeta::default() }; 3];
        assert!(!turns(&plateau), "half-point hold at {scale}x");
        plateau.scroll_tracks[2][0].offset_y -= 1.0 / grid;
        assert!(turns(&plateau), "one more quantum at {scale}x");
    }
}

#[test]
fn transient_dwell_catches_brief_flap_and_allows_streaming_append() {
    // Non-streaming word flap within 50 ms (6 frames at 120 Hz).
    let still: Vec<_> = (0..60).map(|k| (k, [0.0, 0.0, 120.0, 18.0], 1.0)).collect();
    let mut flap = rec(vec![("status", still.clone())], 60);
    flap.tracks[0].words = vec![(0, "Waiting".into()), (20, "Working".into()), (26, "Waiting".into())];
    assert!(kinds(&flap).contains(&"transient-dwell"), "{:?}", check(&flap));

    // Streaming append every 2 frames: clean (not a transient-dwell).
    let mut stream = rec(vec![("reply", still)], 60);
    stream.tracks[0].words = vec![
        (0, "Hello".into()),
        (20, "Hello world".into()),
        (22, "Hello world again".into()),
    ];
    assert!(!kinds(&stream).contains(&"transient-dwell"), "{:?}", check(&stream));

    // Brief 60 ms mount & vanish of a leaf element.
    let brief: Vec<_> = (20..27).map(|k| (k, [10.0, 10.0, 60.0, 18.0], 0.8)).collect();
    let r_brief = rec(vec![("hint", brief)], 60);
    assert!(kinds(&r_brief).contains(&"transient-dwell"), "{:?}", check(&r_brief));
}

#[test]
fn assert_invariant_emits_coalesced_finding_on_failure_and_nothing_when_ok() {
    let still: Vec<_> = (0..10).map(|k| (k, [0.0, 0.0, 80.0, 20.0], 1.0)).collect();
    let mut r = rec(vec![("root/hdr", still)], 10);
    r.assert_invariant("root/hdr", true, "header stays visible");
    assert!(!kinds(&r).contains(&"invariant"));

    r.frames = 4;
    r.assert_invariant("root/hdr", false, "header clipped above row");
    r.frames = 5;
    r.assert_invariant("root/hdr", false, "header clipped above row");
    let findings = check(&r);
    let inv: Vec<_> = findings.iter().filter(|f| f.kind == "invariant").collect();
    assert_eq!(inv.len(), 1, "{findings:?}");
    assert_eq!(inv[0].frame, 3);
    assert_eq!(inv[0].element, "root/hdr");
    assert!(inv[0].detail.contains("header clipped above row") && inv[0].detail.contains("1 later frames"), "{:?}", inv[0]);

    // A one-frame offscreen scroll-origin rebase (lift handed off to `scrolled` while screen `y`
    // stays continuous) must not fabricate a `reversal` on the lifted child.
    let mut rebase = rec(
        vec![(
            "turn/steps",
            (0..30).map(|k| (k, [0.0, 500.0 - 8.0 * (k.min(20) as f32), 200.0, 400.0], 1.0)).collect(),
        )],
        30,
    );
    for (k, s) in &mut rebase.tracks[0].frames {
        s.scrolled = [0.0, if *k < 20 { 4.0 * (*k as f32) } else { 80.0 + 160.0 }];
    }
    assert!(!kinds(&rebase).contains(&"reversal"), "{:?}", check(&rebase));
}

#[test]
fn pinned_tail_jitter_catches_footer_jump_and_sibling_lurch_while_scrolling() {
    let make_pinned = |ys: &[f32], input_frame: Option<usize>| {
        let n = ys.len();
        let vp_frames: Vec<_> = (0..n).map(|k| (k, [0.0, 0.0, 400.0, 600.0], 1.0)).collect();
        let row_frames: Vec<_> = ys.iter().enumerate().map(|(k, &y)| (k, [0.0, y, 400.0, 32.0], 1.0)).collect();
        let mut r = rec(vec![("vp", vp_frames), ("vp/row", row_frames)], n);
        r.tracks[1].parent = Some(0);
        r.start = 1;
        if let Some(kf) = input_frame {
            r.inputs.push((kf, "toggle".into()));
        }
        for k in 0..n {
            r.scroll_tracks.push(vec![ScrollSample {
                path: "vp".into(),
                offset_y: 500.0 - (k as f32) * 4.0,
                max_y: 500.0 - (k as f32) * 4.0,
                pinned: true,
                ..ScrollSample::default()
            }]);
            if k >= 5 {
                r.tracks[1].frames[k].1.flags |= SCROLLING;
            }
        }
        r
    };

    // 1. Pinned footer jumps +37 px on click frame 6 and returns to rest: caught even while SCROLLING.
    let mut jump_ys = vec![540.0; 20];
    jump_ys[6] = 577.0;
    jump_ys[7] = 560.0;
    jump_ys[8] = 548.0;
    let r_jump = make_pinned(&jump_ys, Some(6));
    assert!(kinds(&r_jump).contains(&"pinned-tail-jitter"), "{:?}", check(&r_jump));

    // 2. Stationary sibling drifts -1.0 px then returns while SCROLLING: caught (>= 0.75 px).
    let mut jitter_ys = vec![400.0; 20];
    jitter_ys[8] = 399.0;
    jitter_ys[9] = 400.0;
    let r_jitter = make_pinned(&jitter_ys, None);
    assert!(kinds(&r_jitter).contains(&"pinned-tail-jitter"), "{:?}", check(&r_jitter));

    // 3. Monotonic scroll movement while pinned: clean (0 round-trip drift).
    let mono_ys: Vec<f32> = (0..20).map(|k| if k < 6 { 300.0 } else { 300.0 - (k - 5) as f32 * 8.0 }).collect();
    let r_mono = make_pinned(&mono_ys, Some(6));
    assert!(!kinds(&r_mono).contains(&"pinned-tail-jitter"), "{:?}", check(&r_mono));
}

#[test]
fn fold_header_overlap_catches_sliver_peek_and_transparent_collision() {
    let make_fold = |body_y: f32, opaque_hdr: bool| {
        let n = 12;
        let fold: Vec<_> = (0..n).map(|k| (k, [0.0, 0.0, 400.0, 400.0 - (k as f32) * 20.0], 1.0)).collect();
        let hdr: Vec<_> = (0..n).map(|k| (k, [0.0, 28.0, 400.0, 28.0], 1.0)).collect();
        let body: Vec<_> = (0..n).map(|k| (k, [0.0, if k < 4 { 60.0 } else { body_y }, 400.0, 18.0], 1.0)).collect();
        let mut r = rec(vec![("fold", fold), ("fold/hdr", hdr), ("fold/body", body)], n);
        r.tracks[1].parent = Some(0);
        r.tracks[2].parent = Some(0);
        r.tracks[2].role = "text";
        for k in 0..n {
            r.tracks[0].frames[k].1.flags |= GROWING;
            r.tracks[1].frames[k].1.stuck = 120.0;
            r.tracks[2].frames[k].1.flags |= TEXT;
            r.tracks[2].frames[k].1.text_rect = Some(r.tracks[2].frames[k].1.vis);
        }
        if opaque_hdr {
            r.tracks[1].paint = (0..n)
                .map(|_| {
                    let mut p = Paint::default();
                    p.colors[paint::C_FILL] = crate::Color::WHITE;
                    Some(p)
                })
                .collect();
        }
        r
    };

    // 1. 1.5 px clipped sliver peeking above an opaque sticky header: caught.
    let mut r_sliver = make_fold(26.5, true);
    for k in 4..12 {
        r_sliver.tracks[2].frames[k].1.vis = [0.0, 26.5, 400.0, 1.5];
        r_sliver.tracks[2].frames[k].1.text_rect = Some([0.0, 26.5, 400.0, 1.5]);
    }
    assert!(kinds(&r_sliver).contains(&"fold-header-overlap"), "{:?}", check(&r_sliver));

    // 2. 1.0 px (0.5 pt) sliver at 2x DPI above an opaque sticky header: caught (no 2x blind spot).
    let mut r_sliver_2x = make_fold(27.5, true);
    for k in 0..12 {
        if let Some(Some(p)) = r_sliver_2x.tracks[1].paint.get_mut(k) {
            p.exact_px = Some([0.0, 56.0, 800.0, 112.0]);
        }
        if k >= 4 {
            r_sliver_2x.tracks[2].frames[k].1.vis = [0.0, 27.5, 400.0, 0.5];
            r_sliver_2x.tracks[2].frames[k].1.text_rect = Some([0.0, 27.5, 400.0, 0.5]);
        }
    }
    assert!(kinds(&r_sliver_2x).contains(&"fold-header-overlap"), "{:?}", check(&r_sliver_2x));

    // 3. Body text sliding behind an opaque sticky header cleanly clipped at hdr top: clean.
    let mut r_clean = make_fold(28.0, true);
    for k in 4..12 {
        r_clean.tracks[2].frames[k].1.vis = [0.0, 28.0, 400.0, 18.0];
        r_clean.tracks[2].frames[k].1.text_rect = Some([0.0, 28.0, 400.0, 18.0]);
    }
    assert!(!kinds(&r_clean).contains(&"fold-header-overlap"), "{:?}", check(&r_clean));
}

#[test]
fn duplicate_container_frame_keys_keep_fold_sweep_detection() {
    let mut r = rec(
        vec![
            (
                "fold",
                vec![
                    (0, [0.0, 0.0, 400.0, 200.0], 1.0),
                    (0, [0.0, 0.0, 400.0, 200.0], 1.0),
                    (1, [0.0, 0.0, 400.0, 200.0], 1.0),
                ],
            ),
            (
                "fold/row",
                vec![
                    (0, [0.0, 20.0, 400.0, 20.0], 1.0),
                    (1, [0.0, 80.0, 400.0, 20.0], 1.0),
                ],
            ),
        ],
        2,
    );
    r.tracks[0].frames[0].1.flags |= GROWING;
    r.tracks[1].parent = Some(0);
    r.watch_fold(FoldWitness::new("fold", "fold/row"));
    let direct = check(&r);
    assert!(
        direct.iter().any(|f| f.kind == "fold-sweep" && f.frame == 1),
        "expected fold-sweep at frame 1 from first duplicate frame-0 sample: {direct:?}"
    );
    let replayed = check_json(&r.to_json()).expect("replay duplicate container frames");
    assert_eq!(
        direct.iter().map(|f| (f.kind, f.element.as_str(), f.frame, f.detail.as_str())).collect::<Vec<_>>(),
        replayed.iter().map(|f| (f.kind, f.element.as_str(), f.frame, f.detail.as_str())).collect::<Vec<_>>(),
    );
}

#[test]
fn duplicate_frame_keys_in_pushed_match_track_at() {
    for (dup_29, dup_30, short_group) in [
        ([28.0, 84.0], [84.0, 84.0], false),
        ([84.0, 28.0], [84.0, 84.0], false),
        ([28.0, 28.0], [84.0, 28.0], false),
        ([28.0, 28.0], [28.0, 84.0], false),
        ([28.0, 84.0], [84.0, 84.0], true),
        ([84.0, 28.0], [84.0, 84.0], true),
    ] {
        let mut group = Vec::new();
        for k in if short_group { 28..32 } else { 0..60 } {
            if k == 29 {
                group.push((29, [0.0, 100.0, 100.0, dup_29[0]], 1.0));
                group.push((29, [0.0, 100.0, 100.0, dup_29[1]], 1.0));
            } else if k == 30 {
                group.push((30, [0.0, 100.0, 100.0, dup_30[0]], 1.0));
                group.push((30, [0.0, 100.0, 100.0, dup_30[1]], 1.0));
            } else {
                group.push((k, [0.0, 100.0, 100.0, if k < 30 { 28.0 } else { 84.0 }], 1.0));
            }
        }
        let below: Vec<_> = (0..60)
            .map(|k| (k, [0.0, if k < 30 { 128.0 } else { 184.0 }, 100.0, 40.0], 1.0))
            .collect();
        let mut r = rec(vec![("g", group), ("b", below)], 60);
        r.inputs.push((30, "tap".into()));
        let expected_pushed = match (r.tracks[0].at(29), r.tracks[0].at(30)) {
            (Some(oa), Some(ob)) => {
                ((ob.rect[3] - oa.rect[3]).abs() - 56.0).abs() <= 0.25
                    && oa.rect[1] + oa.rect[3] <= 128.0 + 0.5
                    && (ob.rect[1] + ob.rect[3] - oa.rect[1] - oa.rect[3] - 56.0).abs() < 0.25
            }
            _ => false,
        };
        let findings = check(&r);
        let below_jumped = findings.iter().any(|f| f.element == "b" && f.kind == "jump" && f.frame == 30);
        assert_eq!(below_jumped, !expected_pushed, "dup_29={dup_29:?} dup_30={dup_30:?} short={short_group}: {findings:?}");
    }
}
