use super::*;

fn stored() -> (usize, usize) {
    MEMORY.with(|m| {
        let m = m.borrow();
        (m.labels.len(), m.bytes)
    })
}

#[test]
fn memory_is_bounded_and_a_label_built_every_frame_keeps_its_own() {
    for i in 0..10_000 {
        keys("busy", &format!("{}", i % 7), None, false);
        keys(&format!("row-{i}"), "0:30", None, false);
        assert!(stored().0 <= MAX_LABELS && stored().1 <= MAX_BYTES);
    }
    let (first, _) = keys("busy", "3", None, false);
    let (again, _) = keys("busy", "3", None, false);
    assert!(again[0].enter == Enter::Kept && again[0].id == first[0].id, "the busy label kept its memory");
    assert!(first[0].id > 1, "ids continued rather than restarting");
    let bytes: usize = MEMORY.with(|m| m.borrow().labels.iter().map(|(k, v)| v.bytes(k)).sum());
    assert_eq!(bytes, stored().1);
}

#[test]
fn long_labels_are_bounded_by_bytes() {
    let long = "x".repeat(5_000);
    for i in 0..200 {
        keys(&format!("long-{i}"), &long, None, false);
        assert!(stored().1 <= MAX_BYTES);
    }
}

fn kept(old: &str, new: &str) -> String {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.graphemes(true).collect(), new.graphemes(true).collect());
    diff(&o, &n, false).iter().zip(&n).map(|(m, c)| if m.is_some() { *c } else { "_" }).collect()
}

fn kept_end(old: &str, new: &str) -> String {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.graphemes(true).collect(), new.graphemes(true).collect());
    diff(&o, &n, true).iter().zip(&n).map(|(m, c)| if m.is_some() { *c } else { "_" }).collect()
}

#[test]
fn a_trailing_label_matches_from_the_right_like_an_odometer() {
    assert_eq!(kept_end("10s", "100s"), "__0s");
    assert_eq!(kept_end("19s", "100s"), "___s");
    assert_eq!(kept_end("9s", "10s"), "__s");
    assert_eq!(kept_end("$1.98", "$1.99"), "$1.9_");
    assert_eq!(kept_end("$9.99", "$10.00"), "$__.__");
    assert_eq!(kept_end("59s", "1m 00s"), "_____s");
}

#[test]
fn a_countdown_rolls_only_the_changed_digits() {
    assert_eq!(kept("0:30", "0:29"), "0:__");
    assert_eq!(kept("0:21", "0:20"), "0:2_");
    assert_eq!(kept("1:00", "0:59"), "_:__");
    assert_eq!(kept("9", "10"), "__");
}

#[test]
fn prefixes_suffixes_and_runs_keep_identity_but_lone_far_matches_roll() {
    assert_eq!(kept("Copy password", "Copied, clears in 0:30"), "Cop___________________");
    assert_eq!(kept("Copied, clears in 0:30", "Copy password"), "Cop__________");
    assert_eq!(kept("12 files", "3 files"), "_ files");
    assert_eq!(kept("Save draft", "Saved draft"), "Save_ draft");
    // The middle "ab" run moves as a pair.
    assert_eq!(kept("xxabyy", "xqqqabzyy"), "x___ab_yy");
}

#[test]
fn graphemes_are_one_glyph() {
    assert_eq!(kept("e\u{301}1", "e\u{301}2"), "e\u{301}_");
    assert_eq!(kept("👍🏽 1", "👍🏽 2"), "👍🏽 _");
}

#[test]
fn rebuilding_the_same_text_keeps_every_key() {
    let a: Vec<u64> = keys("same", "0:30", None, false).0.iter().map(|g| g.id).collect();
    let b: Vec<u64> = keys("same", "0:30", None, false).0.iter().map(|g| g.id).collect();
    assert_eq!(a, b);
    let c = keys("same", "0:29", None, false).0;
    assert_eq!((c[0].id, c[1].id), (a[0], a[1]));
    assert!(c[2].enter != Enter::Kept && c[3].enter != Enter::Kept && c[0].enter == Enter::Kept);
    assert!(c[2].id > a[3] && c[3].id > a[3], "new glyphs never reuse an exiting key");
}

#[test]
fn a_value_rolls_the_way_it_moves() {
    let falls = |text: &str, v: Option<f64>| keys("dir", text, v, false).1;
    assert!(!falls("9s", Some(9.0)), "the first build rolls nowhere, as counting up");
    assert!(!falls("10s", Some(10.0)), "rising");
    assert!(falls("8s", Some(8.0)), "falling");
    assert!(!falls("8 s", Some(8.0)), "new text with the same value rolls by the text rule");
    assert!(!falls("8s", None), "so does a build without a value");
    assert!(!falls("-", Some(f64::NAN)) && !falls("∞", Some(f64::NEG_INFINITY)), "no direction for NaN or infinity");
    assert!(falls("7s", Some(7.0)), "and they don't replace the last value");
    assert!(!falls("12s", Some(12.0)), "rising again");
}

#[test]
fn pure_insertions_fade_in_place_while_replacements_roll() {
    let _ = keys("plural", "1 command", Some(1.0), false);
    let g = keys("plural", "2 commands", Some(2.0), false).0;
    // "2" replaces "1": it rolls.
    assert_eq!(g[0].enter, Enter::Rolled, "replaced digit rolls");
    // Appended "s" has no removed partner: it fades in at the baseline.
    let last = g.last().unwrap();
    assert_eq!(last.cluster, "s");
    assert_eq!(last.enter, Enter::Faded, "appended plural s fades in place");
}

fn enters(key: &str, old: &str, new: &str, trailing: bool) -> String {
    let _ = keys(key, old, None, trailing);
    keys(key, new, None, trailing)
        .0
        .iter()
        .map(|g| match g.enter {
            Enter::Kept => '.',
            Enter::Faded => 'f',
            Enter::Rolled => 'r',
        })
        .collect()
}

#[test]
fn a_new_label_enters_whole() {
    let g = keys("fresh-label", "12 files", None, false).0;
    assert!(g.iter().all(|g| g.enter == Enter::Kept));
}

#[test]
fn a_trailing_count_rolls_its_paired_digits_and_fades_the_extra_one() {
    // "9" → "10": the "9" pairs with the new last digit; the new leading "1" has no partner.
    assert_eq!(enters("trail-up", "9", "10", true), "fr");
    assert_eq!(enters("trail-down", "10", "9", true), "r");
    assert_eq!(enters("lead-up", "9", "10", false), "rf");
}

#[test]
fn each_changed_run_pairs_on_its_own() {
    assert_eq!(enters("gaps", "1 of 9", "2 of 10", false), "r....rf");
    assert_eq!(enters("gaps-trail", "1 of 9", "2 of 10", true), "r....fr");
}

#[test]
fn multi_byte_clusters_pair_as_one_glyph() {
    assert_eq!(enters("emoji", "👍🏽 1", "👎🏽 22", false), "r.rf");
    assert_eq!(enters("accent", "e\u{301}1", "e\u{301}2", false), ".r");
}

/// In a right-to-left window a count keeps its digits in reading order (12, not 21), and a label
/// that opens with right-to-left text lays its cells out right to left.
#[test]
fn digits_keep_their_order_in_a_right_to_left_window() {
    fn view(label: &&'static str, _: &mut rune::Cx<&'static str>) -> El {
        let k = Kit::neutral(true);
        rune::col().dir(Direction::Rtl).w(300.0).child(RollingText::new("rtl-count", *label).build(&k))
    }
    let xs = |label: &'static str| {
        let mut rt = rune::Runtime::new(label, view, (300.0, 100.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        let mut cells: Vec<(String, f32)> = rt.elements().into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("rtl-count.")))
            .map(|e| (e.text.clone().unwrap_or_default(), e.rect[0])).collect();
        cells.sort_by(|a, b| a.1.total_cmp(&b.1));
        cells.into_iter().map(|c| c.0).collect::<String>()
    };
    assert_eq!(xs("12"), "12", "digits read left to right");
    assert_eq!(xs("אב"), "בא", "right-to-left text reads from the right");
}
