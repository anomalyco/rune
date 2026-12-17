use super::memory::{self, MAX_BYTES, MAX_LABELS, Opts, diff, pair_runs, stored};
use super::tokens::{Kind, split};
use super::wheel::{self, Cascade, collapse, entry_ranks, roll_target};
use super::*;
use rune::text::segmenter::graphemes;

const OPTS: Opts = Opts { duration: 0.5, stagger: None, cascade: Cascade::Outward, trailing: false, flip: false, reduced: false };
const FONT: TextStyle = TextStyle::new(13.0, 400.0);

fn keys(text: &str) -> Vec<String> {
    split(text).tokens.into_iter().map(|t| if t.key.is_empty() { format!("'{}'", t.text) } else { t.key }).collect()
}

#[test]
fn digits_are_keyed_by_place_around_the_decimal_point() {
    assert_eq!(keys("5"), ["n0d0"]);
    assert_eq!(keys("15"), ["n0d1", "n0d0"]);
    assert_eq!(keys("$9.9"), ["n0c$", "n0d0", "n0p", "n0d-1"]);
    assert_eq!(keys("$10.9"), ["n0c$", "n0d1", "n0d0", "n0p", "n0d-1"]);
    assert_eq!(keys("1,000"), ["n0d3", "n0g3", "n0d2", "n0d1", "n0d0"]);
    assert_eq!(keys("-$42.10"), ["n0s-", "n0c$", "n0d1", "n0d0", "n0p", "n0d-1", "n0d-2"]);
    assert_eq!(keys("+$42.10")[0], "n0s+");
}

#[test]
fn prose_around_numbers_is_literal_and_numbers_count_from_the_left() {
    assert_eq!(keys("Used 12 tools"), ["'U'", "'s'", "'e'", "'d'", "' '", "n0d1", "n0d0", "' '", "'t'", "'o'", "'o'", "'l'", "'s'"]);
    assert_eq!(keys("0:30"), ["n0d0", "':'", "n1d1", "n1d0"]);
    assert_eq!(keys("2 files, 1 search")[..3], ["n0d0", "' '", "'f'"]);
    assert!(keys("2 files, 1 search").contains(&"n1d0".to_string()), "a comma before a space is prose");
    assert_eq!(keys("1,2"), ["n0d0", "','", "n1d0"], "a group needs three digits");
    assert_eq!(keys("x-1")[1], "'-'", "a hyphen after a word is no sign");
    assert_eq!(keys("v1.2.3"), ["'v'", "n0d0", "n0p", "n0d-1", "'.'", "n1d0"]);
}

#[test]
fn magnitude_trend_ignores_sign_like_rolling_number() {
    let m = |t: &str| split(t).numbers.remove(0);
    assert_eq!(m("9").trend(&m("10")), 1);
    assert_eq!(m("1,000").trend(&m("999")), -1);
    assert_eq!(m("$9.99").trend(&m("$10.00")), 1);
    assert_eq!(m("1.5").trend(&m("1.50")), 0);
    assert_eq!(m("-5").trend(&m("-6")), 1, "a negative number growing rolls up, as its digits do");
    assert_eq!(m("+$42.10").trend(&m("-$42.10")), 0);
}

#[test]
fn wheels_roll_only_the_way_the_number_moves() {
    assert_eq!(roll_target(9, 0, 1), 10, "9 → 10: one face up");
    assert_eq!(roll_target(0, 9, -1), -1, "0 → 9 counting down: one face down");
    assert_eq!(roll_target(5, 5, 1), 5, "an unchanged digit holds");
    assert_eq!(roll_target(14, 8, -1), 8);
    assert_eq!(roll_target(3, 7, 1), 7);
    assert_eq!(roll_target(3, 7, -1), -3);
    assert_eq!(roll_target(2, 9, 0), -1, "no direction: the short way");
    assert_eq!(wheel::face(-1), '9');
    assert_eq!(wheel::face(23), '3');
}

#[test]
fn new_glyphs_cascade_outward_from_the_digits_that_stay() {
    let r = entry_ranks(&[false, false, true, true], Cascade::Outward);
    assert_eq!(r, [2, 1, 0, 0]);
    let r = entry_ranks(&[true, false, false, true], Cascade::Outward);
    assert_eq!(r, [0, 1, 1, 0]);
    assert_eq!(entry_ranks(&[false, false, false], Cascade::Outward), [1, 2, 3], "left to right when nothing stays");
    assert_eq!(entry_ranks(&[false, true, false], Cascade::End), [2, 0, 1]);
    assert_eq!(entry_ranks(&[false, true, false], Cascade::None), [1, 0, 1]);
}

#[test]
fn new_columns_slide_from_the_next_kept_edge_and_trailing_ones_from_the_end() {
    let pos = |k: &str| match k { "a" => Some((0.0, 10.0)), "b" => Some((10.0, 10.0)), _ => None };
    let starts = collapse(&["x", "a", "y", "b", "z"], &pos, 0.0);
    assert_eq!(starts, [Some(0.0), None, Some(10.0), None, Some(20.0)]);
    assert_eq!(collapse(&["x"], &|_| None, -30.0), [Some(-30.0)]);
}

#[test]
fn the_entrance_holds_for_fourteen_percent_then_rises_without_overshoot() {
    let e = wheel::ENTRANCE.as_slice();
    assert_eq!(e.len(), 49);
    assert!(e.iter().take_while(|p| p[0] <= wheel::HOLD).all(|p| p[1] == 0.0), "holds below the slot");
    assert!(e.windows(2).all(|w| w[1][1] >= w[0][1] && w[1][0] > w[0][0]), "rises monotonically");
    assert_eq!(e[48], [1.0, 1.0]);
}

#[test]
fn the_spring_is_rolling_numbers_critically_damped_curve() {
    let s = wheel::spring(0.5);
    assert!((s.omega() - 20.0).abs() < 1e-3 && s.bounce == 0.0);
    assert!((wheel::duration_of(RollingText::SPRING) - 0.5).abs() < 1e-5);
    // x(t) = (d + 10d·t)·e^(−10t) in durations, from rest.
    for t in [0.1_f32, 0.25, 0.5] {
        let (x, _) = s.sample(1.0, 0.0, 0.0, t * 0.5);
        let want = (1.0 + 10.0 * t) * (-10.0 * t).exp();
        assert!((x - want).abs() < 1e-3, "t {t}: {x} vs {want}");
    }
}

fn plan(key: &str, text: &str) -> std::rc::Rc<memory::Plan> {
    memory::plan(key, text, FONT, OPTS)
}

fn wheel_of<'a>(p: &'a memory::Plan, token: &str) -> &'a memory::Wheel {
    p.cols.iter().find(|c| c.token == token).and_then(|c| c.wheel.as_ref()).unwrap()
}

#[test]
fn a_carry_rolls_every_changed_wheel_one_face_up_together() {
    plan("carry", "199");
    let p = plan("carry", "200");
    for (place, moved) in [("n0d2", 1), ("n0d1", 1), ("n0d0", 1)] {
        let w = wheel_of(&p, place);
        assert_eq!((w.moved, w.delay), (moved, 0.0), "{place}");
    }
    assert!(p.cols.iter().all(|c| !c.enters && c.delay == 0.0), "the digits that stay roll together, with no lag");
    let p = plan("carry", "199");
    assert_eq!(wheel_of(&p, "n0d0").moved, -1, "and back down one face");
}

#[test]
fn growing_past_a_thousand_keeps_the_wheels_and_brings_a_digit_and_a_separator() {
    plan("grow", "999");
    let p = plan("grow", "1,000");
    let entering: Vec<&str> = p.cols.iter().filter(|c| c.enters).map(|c| c.token.as_str()).collect();
    assert_eq!(entering, ["n0d3", "n0g3"]);
    let one = &p.cols[0];
    assert_eq!(one.dx, 0.0, "the new 1 slides out from where the old 9 was: the left edge");
    let comma = &p.cols[1];
    let one_w = rune::text::advance("1", FONT);
    assert!((comma.dx + one_w).abs() < 0.01, "the comma slides out from there too: {} vs {one_w}", comma.dx);
    assert_eq!(comma.delay, 0.0, "the comma sits next to the 9s that stay; it waits only for the hold");
    assert!(one.delay > 0.0 && one.delay <= 0.5 * 0.3, "the 1 cascades after it: {}", one.delay);
    assert_eq!(p.cols.iter().filter(|c| c.wheel.as_ref().is_some_and(|w| w.moved == 1)).count(), 3);
}

#[test]
fn unchanged_digits_hold_and_decimals_keep_their_places() {
    plan("cash", "$9.9");
    let p = plan("cash", "$10.9");
    assert_eq!(wheel_of(&p, "n0d-1").moved, 0, ".9 holds");
    assert_eq!(wheel_of(&p, "n0d0").moved, 1, "9 → 0 rolls one face up");
    assert!(p.cols.iter().find(|c| c.token == "n0d1").unwrap().enters);
}

#[test]
fn a_changed_sign_crossfades_in_its_role() {
    plan("sign", "+$42.10");
    let p = plan("sign", "-$42.10");
    let minus = p.cols.iter().find(|c| c.token == "n0s-").unwrap();
    assert!(minus.enters && minus.replaces && minus.dx.abs() < 0.01, "the minus crossfades where the plus was");
    assert!(p.kiss);
    assert!(p.cols.iter().filter_map(|c| c.wheel.as_ref()).all(|w| w.moved == 0), "the digits hold");
}

#[test]
fn a_plural_s_fades_in_and_the_count_rolls() {
    plan("plural", "Used 1 tool");
    let p = plan("plural", "Used 2 tools");
    assert_eq!(wheel_of(&p, "n0d0").moved, 1);
    let entering: Vec<&str> = p.cols.iter().filter(|c| c.enters).map(|c| c.text.as_str()).collect();
    assert_eq!(entering, ["s"]);
    assert!(!p.cols.last().unwrap().replaces);
}

#[test]
fn a_new_label_shows_whole_and_the_same_text_changes_nothing() {
    let p = plan("whole", "12 files");
    assert!(p.cols.iter().all(|c| !c.enters));
    let again = plan("whole", "12 files");
    assert!(again.cols.iter().all(|c| !c.enters));
    assert_eq!(p.cols.iter().map(|c| c.id).collect::<Vec<_>>(), again.cols.iter().map(|c| c.id).collect::<Vec<_>>());
}

#[test]
fn a_burst_keeps_the_faces_the_reel_may_still_be_between() {
    plan("burst", "1");
    for n in ["2", "3", "4", "5", "14", "8"] {
        plan("burst", n);
    }
    let w = wheel_of(&plan("burst", "8"), "n0d0").clone();
    assert_eq!(w.target, 8, "14 → 8 rolls down six faces, not up four");
    let (lo, hi) = w.span();
    assert!(lo <= 1 && hi >= 14, "without an intervening paint the first face must still be present");
    let p = plan("burst", "7");
    let w = wheel_of(&p, "n0d0");
    assert!(w.span().1 >= 14, "another unpainted reversal discarded the high face");
    paint_wheel(w, 1.0);
    assert!(wheel_of(&plan("burst", "6"), "n0d0").span().1 < 14, "advanced past the delayed departure");
}

fn paint_wheel(w: &memory::Wheel, lines: f32) {
    let t = w.track.as_ref().unwrap();
    t.slot.set([0.0, 50.0, 10.0, 20.0]);
    t.reel.set([0.0, 50.0 - 20.0 * lines, 10.0, 20.0]);
}

#[test]
fn a_delayed_or_still_reversing_wheel_does_not_start_at_cruising_speed() {
    let spring = RollingText::SPRING;
    let opts = Opts { cascade: Cascade::Start, stagger: Some(0.05), ..OPTS };
    let delayed = |s| memory::plan("delayed", s, FONT, opts);
    delayed("10");
    let p = delayed("26");
    let w = wheel_of(&p, "n0d0");
    assert!(w.delay > 0.0);
    paint_wheel(w, 0.0);
    assert_eq!(wheel_of(&delayed("37"), "n0d0").curve(spring), Curve::Spring(spring));

    // The second downward pull finds both targets below the reel, but its
    // incoming velocity is still positive as it brakes from the first pull.
    plan("turn", "10");
    let p = plan("turn", "19");
    paint_wheel(wheel_of(&p, "n0d0"), 5.0);
    let p = plan("turn", "12");
    paint_wheel(wheel_of(&p, "n0d0"), 5.5);
    let p = plan("turn", "11");
    let w = wheel_of(&p, "n0d0");
    assert_eq!(w.curve(spring), Curve::Spring(spring));
    paint_wheel(w, 5.0);
    assert!(matches!(wheel_of(&plan("turn", "10"), "n0d0").curve(spring), Curve::Hermite { .. }));
}

#[test]
fn a_running_reel_does_not_wait_for_the_next_cascade() {
    let spring = wheel::spring(0.36);
    let opts = Opts { duration: 0.36, cascade: Cascade::Start, stagger: Some(0.05), ..OPTS };
    let roll = |s| memory::plan("cascade", s, FONT, opts);
    roll("10");
    let first = roll("21");
    let w = wheel_of(&first, "n0d0");
    assert!(w.delay > 0.0);
    paint_wheel(w, 0.0);
    let queued = roll("30");
    let w = wheel_of(&queued, "n0d0");
    assert!(w.delay > 0.0, "no departure yet");
    paint_wheel(w, 0.58);
    let moving = roll("41");
    let w = wheel_of(&moving, "n0d0");
    assert_eq!(w.delay, 0.0);
    assert!(matches!(w.curve(spring), Curve::Hermite { .. }));
    assert_eq!(wheel_of(&roll("52"), "n0d0").delay, 0.0, "another update in the same paint");
    paint_wheel(w, 0.84);
    let braking = roll("45");
    let w = wheel_of(&braking, "n0d0");
    assert!(w.travel() > 0.0 && w.moved < 0, "new target still ahead");
    assert_eq!(w.delay, 0.0);
    assert_eq!(w.curve(spring), Curve::Spring(spring));
    paint_wheel(w, 5.0);
    assert!(wheel_of(&roll("56"), "n0d0").delay > 0.0, "depart from rest");
}

#[test]
fn reversing_a_long_pull_brakes_toward_the_nearer_copy_of_the_face() {
    for (key, start, pull, back, dir) in [("up", "10", "19", "18", 1.0), ("down", "29", "20", "21", -1.0)] {
        plan(key, start);
        let p = plan(key, pull);
        paint_wheel(wheel_of(&p, "n0d0"), 0.75 * dir);
        let p = plan(key, back);
        let w = wheel_of(&p, "n0d0");
        assert_eq!(w.travel() * dir, -2.75, "the same digit is 7.25 faces ahead");
        assert_eq!(w.curve(RollingText::SPRING), Curve::Spring(RollingText::SPRING));
    }
}

#[test]
fn smear_tracks_the_cruise_speed_and_stays_sharp_at_a_standing_start() {
    let smear = |roll| wheel::blur_beats(roll, 0.18).1.unwrap();
    assert_eq!(smear(wheel::Roll::FromRest(7))[0].opacity, 0.0);
    let normal = smear(wheel::Roll::Cruise(36));
    let fast = smear(wheel::Roll::Cruise(100));
    assert_eq!(normal[0].opacity, 1.0);
    assert!(normal[40].opacity < fast[40].opacity);
    assert_eq!(fast[48].opacity, 0.0);
    assert!(wheel::blur_beats(wheel::Roll::Cruise(2000), 0.003).1.is_none());
}

#[test]
fn a_nine_face_spring_at_peak_speed_hands_off_without_overshoot() {
    for duration in [0.36, 0.25, 0.18] {
        let spring = wheel::spring(duration);
        for (start, first, last, sign) in [("10", "19", "20", 1.0), ("29", "20", "19", -1.0)] {
            let key = format!("peak-{duration}-{start}");
            plan(&key, start);
            let p = plan(&key, first);
            let mut reel = rune_motion::Animated::new(0.0_f32);
            reel.animate_to(sign * 9.0, spring, 0.0);
            let peak = 1.0 / f64::from(spring.omega());
            let speed = reel.velocity(peak);
            paint_wheel(wheel_of(&p, "n0d0"), reel.sample(peak));
            let next = plan(&key, last);
            let curve = wheel_of(&next, "n0d0").curve(spring);
            assert!(matches!(curve, Curve::Hermite { .. }));
            reel.animate_to(sign * 10.0, curve, peak);
            assert!((reel.velocity(peak) - speed).abs() < 1e-3);
            let mut previous = sign * reel.sample(peak);
            for frame in 1..=120 {
                let pos = sign * reel.sample(peak + frame as f64 / 120.0);
                assert!(pos >= previous - 1e-5 && pos <= 10.00001, "{duration}s, frame {frame}: {previous} → {pos}");
                previous = pos;
            }
            assert!((previous - 10.0).abs() < 1e-5);
        }
    }
}

#[test]
fn memory_is_bounded_and_a_label_built_every_frame_keeps_its_own() {
    for i in 0..3_000 {
        plan("busy", &format!("{}", i % 7));
        plan(&format!("row-{i}"), "0:30");
        assert!(stored().0 <= MAX_LABELS && stored().1 <= MAX_BYTES);
    }
    let first = plan("busy", "3");
    let again = plan("busy", "3");
    assert!(again.cols[0].id == first.cols[0].id, "the busy label kept its memory");
}

#[test]
fn long_labels_are_bounded_by_bytes() {
    let long = "x".repeat(2_000);
    for i in 0..200 {
        plan(&format!("long-{i}"), &long);
        assert!(stored().1 <= MAX_BYTES);
    }
}

fn kept(old: &str, new: &str) -> String {
    let (o, n): (Vec<&str>, Vec<&str>) = (graphemes(old).collect(), graphemes(new).collect());
    diff(&o, &n, false).iter().zip(&n).map(|(m, c)| if m.is_some() { *c } else { "_" }).collect()
}

#[test]
fn prose_keeps_its_prefixes_suffixes_and_runs() {
    assert_eq!(kept("Copy password", "Copied, clears in 0:30"), "Cop___________________");
    assert_eq!(kept("Save draft", "Saved draft"), "Save_ draft");
    assert_eq!(kept("xxabyy", "xqqqabzyy"), "x___ab_yy");
    assert_eq!(kept("e\u{301}x", "e\u{301}y"), "e\u{301}_");
}

fn kept_in(old: &str, new: &str, trailing: bool) -> String {
    let (o, n): (Vec<&str>, Vec<&str>) = (graphemes(old).collect(), graphemes(new).collect());
    diff(&o, &n, trailing).iter().zip(&n).map(|(m, c)| if m.is_some() { *c } else { "_" }).collect()
}

/// The literal segment before a number is diffed on its own: "Copy password" against
/// "Copied, clears in ", whose "a" and "s" sit the same distance from the end as in "password".
#[test]
fn a_leading_label_holds_lone_letters_in_place_from_its_start() {
    let seg = |t: &str| split(t).segments[0].iter().map(|(_, g)| g.clone()).collect::<String>();
    assert_eq!(seg("Copied, clears in 0:30"), "Copied, clears in ");
    assert_eq!(kept_in("Copy password", "Copied, clears in ", false), "Cop_______________");
    assert_eq!(kept_in("ab:x", "cd:y", false), "__:_", "a lone match in the same place from the start holds");
    assert_eq!(kept_in("ab:x", "c:y", false), "___", "one that only lines up from the end changes");
    assert_eq!(kept_in("ab:x", "c:y", true), "_:_", "a trailing label counts places from its end");
    assert_eq!(kept_in("hello world", "hi world", false), "h_ world");
    assert_eq!(kept_in("hello world", "hi world", true), "h_ world");
}

/// "Copy password" → "Copied, clears in 0:30" keeps "Cop" where it was; nothing else in the old
/// label slides across to a new place.
#[test]
fn copy_password_keeps_only_its_prefix_and_glides_nothing_across() {
    let before = plan("copy-password", "Copy password");
    let after = plan("copy-password", "Copied, clears in 0:30");
    let old: std::collections::HashMap<&str, &memory::Col> = before.cols.iter().map(|c| (c.token.as_str(), c)).collect();
    let stayed: Vec<(&memory::Col, &memory::Col)> = after.cols.iter().filter_map(|c| old.get(c.token.as_str()).map(|o| (*o, c))).collect();
    assert_eq!(stayed.iter().map(|(_, c)| c.text.as_str()).collect::<String>(), "Cop");
    for (o, c) in &stayed {
        assert!(!c.enters && (c.x - o.x).abs() < 0.01, "{:?} moved from {} to {}", c.text, o.x, c.x);
    }
    let a = after.cols.iter().find(|c| c.text == "a").unwrap();
    let s = after.cols.iter().find(|c| c.text == "s").unwrap();
    assert!(a.enters && s.enters, "the a and s of \"clears\" are new, not \"password\"'s gliding over");
    let password_a = before.cols.iter().find(|c| c.text == "a").unwrap();
    assert!(after.cols.iter().all(|c| c.id != password_a.id), "the old a leaves");
    assert!(after.cols.iter().filter(|c| c.replaces).all(|c| c.dx.abs() < 20.0), "replacements crossfade near where they land");
}

#[test]
fn replaced_prose_pairs_within_each_changed_run() {
    let m = [Some(0), None, None, Some(2)];
    assert_eq!(pair_runs(3, &m, false), [None, Some(1), None, None]);
    assert_eq!(pair_runs(3, &m, true), [None, None, Some(1), None]);
}

#[test]
fn bidi_text_is_one_text() {
    assert!(tokens::bidi("אב 12") && !tokens::bidi("Used 12 tools"));
    let _ = Kind::Symbol;
}

/// In a right-to-left window a count keeps its digits in reading order (12, not 21).
#[test]
fn digits_keep_their_order_in_a_right_to_left_window() {
    fn view(label: &&'static str, _: &mut rune::Cx<&'static str>) -> El {
        let k = Kit::neutral(true);
        rune::col().dir(Direction::Rtl).w(300.0).child(RollingText::new("rtl-count", *label).build(&k))
    }
    let mut rt = rune::Runtime::new("12", view, (300.0, 100.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let top = els.iter().find(|e| e.key.as_deref() == Some("rtl-count")).unwrap().rect[1];
    // Each wheel's face at rest sits level with the label; the rest of its reel is clipped away.
    let mut cells: Vec<(String, f32)> = els.into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("rtl-count.") && k.contains(".t.")) && (e.rect[1] - top).abs() < 0.5)
        .map(|e| (e.text.clone().unwrap_or_default(), e.rect[0])).collect();
    cells.sort_by(|a, b| a.1.total_cmp(&b.1));
    assert_eq!(cells.into_iter().map(|c| c.0).collect::<String>(), "12");
}

#[test]
fn magnitude_trend_compares_padded_fractions_and_grouped_integers_accurately() {
    let mag = |s: &str| tokens::split(s).numbers.into_iter().next().unwrap();
    assert_eq!(mag("1.2").trend(&mag("1.5")), 1);
    assert_eq!(mag("1.5").trend(&mag("1.2")), -1);
    assert_eq!(mag("1.2").trend(&mag("1.20")), 0);
    assert_eq!(mag("1.20").trend(&mag("1.2")), 0);
    assert_eq!(mag("1.2").trend(&mag("1.25")), 1);
    assert_eq!(mag("1.25").trend(&mag("1.2")), -1);
    assert_eq!(mag("$1,234.50").trend(&mag("$1,234.501")), 1);
    assert_eq!(mag("$1,234.501").trend(&mag("$1,234.5")), -1);
}

#[test]
fn memory_isolates_same_key_across_runtimes_on_one_thread() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct State {
        text: &'static str,
        last: Rc<RefCell<Option<(u64, memory::Wheel)>>>,
    }

    fn view(s: &State, _: &mut rune::Cx<State>) -> El {
        let p = memory::plan("shared-rt-key", s.text, FONT, OPTS);
        let w = wheel_of(&p, "n0d0").clone();
        *s.last.borrow_mut() = Some((rune::current_runtime_id(), w));
        rune::el()
    }

    let last_a = Rc::new(RefCell::new(None));
    let last_b = Rc::new(RefCell::new(None));
    let mut rt_a = rune::Runtime::new(
        State { text: "1", last: last_a.clone() },
        view,
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    let mut rt_b = rune::Runtime::new(
        State { text: "5", last: last_b.clone() },
        view,
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );

    rt_a.frame(0.0);
    let (id_a, wa1) = last_a.borrow().clone().unwrap();
    assert_ne!(id_a, 0);
    assert_eq!((wa1.base, wa1.target, wa1.moved, wa1.rolls), (1, 1, 0, 0));

    // A second runtime on the same thread using the same key starts fresh rather than rolling from rt_a.
    rt_b.frame(0.0);
    let (id_b, wb1) = last_b.borrow().clone().unwrap();
    assert_ne!(id_b, 0);
    assert_ne!(id_a, id_b);
    assert_eq!((wb1.base, wb1.target, wb1.moved, wb1.rolls), (5, 5, 0, 0));

    // Updating rt_a rolls from its own previous "1" -> "2", unaffected by rt_b's "5".
    rt_a.update(|s, _| s.text = "2");
    rt_a.frame(0.0);
    let (_, wa2) = last_a.borrow().clone().unwrap();
    assert_eq!((wa2.base, wa2.target, wa2.moved, wa2.rolls), (1, 2, 1, 1));

    // Updating rt_b rolls from its own previous "5" -> "6", unaffected by rt_a's "2".
    rt_b.update(|s, _| s.text = "6");
    rt_b.frame(0.0);
    let (_, wb2) = last_b.borrow().clone().unwrap();
    assert_eq!((wb2.base, wb2.target, wb2.moved, wb2.rolls), (5, 6, 1, 1));
}

#[test]
fn reducing_motion_does_not_move_the_face_inside_a_settled_reel() {
    fn view(s: &(&'static str, bool), _: &mut rune::Cx<(&'static str, bool)>) -> El {
        let k = Kit::neutral(true);
        rune::row().child(RollingText::new("count", s.0).reduced_motion(s.1).build(&k))
    }
    let mut rt = rune::Runtime::new(("15", false), view, (240.0, 80.0), rune::Env::new(true, 2.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.update(|s, _| s.0 = "16");
    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
    }
    rt.update(|s, _| *s = ("26", true));
    for _ in 0..60 {
        rt.frame(1.0 / 120.0);
        let nodes = rt.elements();
        let y = |key: &str| nodes.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect[1];
        assert!((y("count.2.t.6") - y("count.2.r")).abs() < 0.01);
    }
}

/// Repeatedly retarget faster than a wheel can settle. Every slot must keep
/// painting digits, even when no recent destination is on screen any more.
#[test]
fn bursts_keep_ink_and_carry_speed_until_the_last_digit_lands() {
    fn view(n: &usize, _: &mut rune::Cx<usize>) -> El {
        rune::col().size(360.0, 100.0).padding(12.0).child(
            RollingText::new("burst-counter", n.to_string())
                .font(TextStyle::new(32.0, 500.0).lh(44.0).features("\"tnum\""))
                .spring(Spring::new(0.36, 0.0))
                .trailing()
                .build(&Kit::neutral(true)),
        )
    }
    let mut rt = rune::Runtime::new(1000, view, (360.0, 100.0), rune::Env::new(true, 1.25));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let mut last = 0.0;
    let mut fastest = 0.0_f32;
    let mut blank = 0;
    let mut previous_speed = 0.0_f32;
    let mut ripple = 0.0_f32;
    for frame in 0..510 {
        if frame < 240 && frame % 3 == 0 {
            rt.update(|n, _| *n += 7);
        } else if (240..360).contains(&frame) && frame % 6 == 0 {
            rt.update(|n, _| *n -= 1);
        }
        rt.frame(1.0 / 120.0);
        let nodes = rt.elements();
        let get = |key: &str| nodes.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let slot = get("burst-counter.4.r");
        let reel = get("burst-counter.4.t");
        let pos = (slot[1] - reel[1]) / slot[3];
        let speed = (pos - last) * 120.0;
        fastest = fastest.max(speed.abs());
        if (50..240).contains(&frame) {
            ripple = ripple.max((speed - previous_speed).abs());
        }
        previous_speed = speed;
        last = pos;
        let covered = nodes.iter().any(|e| {
            e.key.as_deref().is_some_and(|k| k.starts_with("burst-counter.4.t."))
                && (e.rect[1] - slot[1]).abs() <= slot[3] * 0.501
        });
        blank += usize::from(!covered);
    }
    assert_eq!(blank, 0, "frames without a face at the centre of the slot");
    assert!(fastest < 48.0, "peak {fastest} faces/s");
    assert!(ripple < 6.0, "single-frame speed change {ripple} faces/s");
    assert!((last - (last / 10.0).round() * 10.0).abs() < 0.001, "1540 must land on 0, got {last}");
    assert!(!rt.animating(), "settled counters must stop requesting frames");
}

/// Rolled digits ("9" -> "10" -> "11" -> "12") must land on the exact same device-pixel baseline
/// as unrolled digits and plain `text(...)` at every fractional scale: a reel's internal
/// `El::offset` cancels its face's `El::absolute` and must not shift rolled digits via
/// `offset_delta_px`.
#[test]
fn rolled_digits_keep_identical_baseline_at_fractional_scales() {
    use rune::render::KIND_GLYPH;
    const UI: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
    const SCALES: [f32; 9] = [1.0, 1.1, 1.25, 1.3333334, 1.5, 1.6666666, 1.75, 1.8, 2.0];

    struct State {
        key: &'static str,
        label: &'static str,
    }

    fn view(s: &State, _: &mut rune::Cx<State>) -> El {
        let k = Kit::neutral(true);
        rune::col().size(240.0, 80.0).pt(20.25).child(
            rune::row()
                .key("line")
                .h(28.0)
                .gap(12.0)
                .center_y()
                .child(RollingText::new(s.key, s.label).font(UI).color(Color::WHITE).build(&k))
                .child(rune::text(s.label).key("plain").font(UI.features("\"tnum\"")).color(Color::WHITE)),
        )
    }

    const KEYS: [&str; 9] = ["odo-a0", "odo-a1", "odo-a2", "odo-a3", "odo-a4", "odo-a5", "odo-a6", "odo-a7", "odo-a8"];
    for (idx, scale) in SCALES.into_iter().enumerate() {
        let key = KEYS[idx];
        let mut rt = rune::Runtime::new(
            State { key, label: "9" },
            view,
            (240.0, 80.0),
            rune::Env::new(true, scale),
        );
        rt.frame(0.0);
        for next in ["10", "11", "12", "11"] {
            rt.update(move |s, _| s.label = next);
            for f in 0..80 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
            }
            let plain = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("plain")).unwrap();
            let split_x = plain.rect[0] * scale - 2.0;
            let odo_ys: Vec<f32> = rt.instances.iter()
                .filter(|q| q.params[1] == KIND_GLYPH && q.rect[0] < split_x && q.fill[3] > 0.5)
                .map(|q| q.rect[1])
                .collect();
            let plain_ys: Vec<f32> = rt.instances.iter()
                .filter(|q| q.params[1] == KIND_GLYPH && q.rect[0] >= split_x && q.fill[3] > 0.5)
                .map(|q| q.rect[1])
                .collect();
            assert_eq!(odo_ys.len(), 2, "scale={scale} next={next}: expected 2 rolled digit glyphs, got {odo_ys:?}");
            assert_eq!(plain_ys.len(), 2, "scale={scale} next={next}: expected 2 plain digit glyphs, got {plain_ys:?}");
            assert_eq!(
                odo_ys, plain_ys,
                "scale={scale} next={next}: rolled digits misaligned vs plain text: odo={odo_ys:?} plain={plain_ys:?}"
            );
        }
    }
}

#[test]
fn non_finite_and_invalid_spring_blur_and_edge_fade_are_guarded() {
    let default_spring = wheel::spring(RollingText::DURATION);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(wheel::spring(bad), default_spring);
    }
    assert_eq!(wheel::spring(0.0), wheel::spring(1e-3));
    assert_eq!(wheel::spring(-2.0), wheel::spring(1e-3));
    assert_eq!(wheel::spring(1e9), wheel::spring(10.0));

    let none = RollingText::new("sp-none", "1").spring(Spring::NONE);
    assert_eq!((none.spring, none.duration), (Spring::NONE, 0.01));

    let tiny = Spring::new(1e-5, 0.2);
    let rt_tiny = RollingText::new("sp-tiny", "1").spring(tiny);
    assert_eq!((rt_tiny.spring, rt_tiny.duration), (tiny, 0.01));

    let slow = Spring::new(5000.0, 0.0);
    let rt_slow = RollingText::new("sp-slow", "1").spring(slow);
    assert_eq!((rt_slow.spring, rt_slow.duration), (slow, 10.0));

    let valid = Spring::new(0.4, 0.1);
    let rt_valid = RollingText::new("sp-valid", "1").spring(valid);
    assert_eq!(rt_valid.spring, valid);
    assert!((rt_valid.duration - wheel::duration_of(valid)).abs() < 1e-6);

    for bad in [
        Spring { duration: 0.0, bounce: 0.0 },
        Spring { duration: -0.5, bounce: 0.0 },
        Spring { duration: 1e4, bounce: 0.0 },
        Spring { duration: f32::NAN, bounce: 0.0 },
        Spring { duration: f32::INFINITY, bounce: 0.0 },
        Spring { duration: 0.5, bounce: 1.0 },
        Spring { duration: 0.5, bounce: -1.0 },
        Spring { duration: 0.5, bounce: f32::NAN },
    ] {
        let rt = RollingText::new("sp-bad", "1").spring(bad);
        assert_eq!((rt.spring, rt.duration), (RollingText::SPRING, RollingText::DURATION));
    }

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.5] {
        assert_eq!(wheel::blur_beats(wheel::Roll::FromRest(5), bad), (None, None));
        assert_eq!(wheel::blur_beats(wheel::Roll::Cruise(48), bad), (None, None));
    }

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0] {
        assert_eq!(RollingText::new("ef-bad", "1").edge_fade(bad).edge, Some(0.0));
    }
    assert_eq!(RollingText::new("ef-ok", "1").edge_fade(4.5).edge, Some(4.5));

    plan("smear-guard", "1");
    let p = plan("smear-guard", "9");
    let col = p.cols.iter().find(|c| c.token == "n0d0").unwrap().clone();
    let mut w = col.wheel.clone().unwrap();
    let look = Look {
        font: FONT,
        color: Color::WHITE,
        h: 16.0,
        d: RollingText::DURATION,
        rise: 1.0,
        run: Run::new("9"),
        spring: RollingText::SPRING,
        reduced: false,
        blur: true,
        trailing: false,
        edge: Some(100.0),
    };
    let mut key_buf = KeyBuf::new("smear-guard");
    key_buf.set_col(col.id);
    for bad_delay in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
        w.delay = bad_delay;
        let slot = look.wheel(&mut key_buf, &col, &w);
        assert_eq!(slot.vis.clip, Some([0.0, -8.0, 0.0, -8.0]));
        let mut entering = col.clone();
        entering.enters = true;
        entering.delay = bad_delay;
        entering.dx = 10.0;
        let _ = look.wheel(&mut key_buf, &entering, &w);
        let _ = look.symbol(&mut key_buf, &entering);
    }

    let w_nan = w.clone().with_test_state(f32::NAN, (1, 9));
    let (sharp, _) = look.smear(&mut key_buf, &w_nan, 1, 9, Anim::INSTANT);
    assert!(sharp.is_none());
}

#[test]
fn wheel_track_position_retarget_and_span_guard_non_finite_and_extreme_values() {
    // Test `position_of` directly because `Live::set` drops `NaN` and clamps `±Inf`.
    for (top, y, h, height) in [
        (50.0, 40.0, 1e-6, 20.0),
        (50.0, 40.0, 0.49, 20.0),
        (50.0, 40.0, 20.0, 0.25),
        (f32::NAN, 40.0, 20.0, 20.0),
        (50.0, f32::NAN, 20.0, 20.0),
        (50.0, 40.0, f32::NAN, 20.0),
        (50.0, 40.0, 20.0, f32::NAN),
        (f32::INFINITY, 40.0, 20.0, 20.0),
        (50.0, f32::NEG_INFINITY, 20.0, 20.0),
        (50.0, 40.0, f32::INFINITY, 20.0),
        (50.0, 40.0, 20.0, f32::NEG_INFINITY),
        (f32::MAX, -f32::MAX, 1.0, 1.0),
    ] {
        assert!(memory::position_of(top, y, h, height).is_none(), "({top}, {y}, {h}, {height})");
    }
    assert_eq!(memory::position_of(50.0, 40.0, 20.0, 20.0), Some(0.5));

    let mut w = memory::Wheel::new(1).retarget(2, 1, 0.0, false);
    let track = w.track.as_ref().unwrap();
    for (slot, reel) in [
        ([0.0, 50.0, 10.0, 0.49], [0.0, 40.0, 10.0, 20.0]),
        ([0.0, 50.0, 10.0, 20.0], [0.0, 40.0, 10.0, 0.25]),
        ([0.0, f32::MAX, 10.0, 1.0], [0.0, -f32::MAX, 10.0, 1.0]),
    ] {
        track.slot.set(slot);
        track.reel.set(reel);
        assert!(track.position().is_none(), "slot={slot:?} reel={reel:?}");
    }

    // Extreme finite track readings clamp within ±20 faces of [pending.0.min(target), pending.1.max(target)].
    track.slot.set([0.0, 10_000.0, 10.0, 1.0]);
    track.reel.set([0.0, 0.0, 10.0, 1.0]);
    assert_eq!(track.position(), Some(10_000.0));
    assert_eq!(w.retarget(3, 1, 0.0, false).painted(), 21.0);
    track.slot.set([0.0, -10_000.0, 10.0, 1.0]);
    assert_eq!(w.retarget(3, 1, 0.0, false).painted(), -20.0);

    // Non-finite `self.painted` recovers to `(target - base) as f32` and invalid delay sanitizes to 0.0.
    track.slot.set([0.0, 0.0, 0.0, 0.0]);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let poisoned = w.clone().with_test_state(bad, (1, 2));
        assert_eq!(poisoned.retarget(2, 0, f32::NAN, false).painted(), 1.0);
        let moved = poisoned.retarget(5, 1, f32::NAN, false);
        assert_eq!((moved.painted(), moved.delay), (1.0, 0.0));
        let (lo, hi) = poisoned.span();
        assert!(hi.saturating_sub(lo) <= 64 && lo <= poisoned.target && poisoned.target <= hi);
    }

    // `Wheel::span` caps spans to at most 64 faces wide, centered on `target`, without i64 overflow.
    w = w.with_test_state(1e20, (-500, 500));
    let (lo, hi) = w.span();
    assert_eq!((lo, hi), (w.target - 32, w.target + 32));
    assert!(hi.saturating_sub(lo) <= 64);

    assert_eq!(roll_target(i64::MIN, 0, -1), i64::MIN);
    assert_eq!(roll_target(i64::MIN, 0, 1), i64::MIN + 8);
    assert_eq!(roll_target(i64::MIN, 5, 1), i64::MIN + 3);
    assert_eq!(roll_target(i64::MAX, 9, 1), i64::MAX);
    assert_eq!(roll_target(i64::MAX, 9, -1), i64::MAX - 8);
    assert_eq!(roll_target(i64::MAX, 5, -1), i64::MAX - 2);

    let mut extreme = w.clone().with_test_state(1e20, (i64::MIN, i64::MAX));
    extreme.base = i64::MAX;
    extreme.target = i64::MAX;
    assert_eq!(extreme.span(), (i64::MAX - 32, i64::MAX));
    let at_max = extreme.clone().with_test_state(0.0, (i64::MAX, i64::MAX));
    assert_eq!(at_max.retarget(9, 1, 0.0, false).target, i64::MAX);
    assert_eq!(at_max.retarget(9, -1, 0.0, false).target, i64::MAX - 8);
    extreme.base = i64::MIN;
    extreme.target = i64::MIN;
    let extreme_min = extreme.with_test_state(-1e20, (i64::MIN, i64::MAX));
    assert_eq!(extreme_min.span(), (i64::MIN, i64::MIN + 32));
    let at_min = extreme_min.with_test_state(0.0, (i64::MIN, i64::MIN));
    assert_eq!(at_min.retarget(0, -1, 0.0, false).target, i64::MIN);
    assert_eq!(at_min.retarget(0, 1, 0.0, false).target, i64::MIN + 8);
}
