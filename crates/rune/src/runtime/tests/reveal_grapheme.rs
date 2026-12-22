//! Tests for opt-in Unicode grapheme-cluster streaming text reveal (`RevealUnit::Grapheme`,
//! `El::reveal_graphemes`, `El::reveal_unit`) and trailing visible grapheme caret tracking
//! (`El::reveal_caret_into`, `Runtime::reveal_caret`, `Tx::read_reveal_caret`).

use super::*;
use crate::el::{TextCold, TextSpec, col};
use crate::{Direction, Live, RevealUnit, TextStyle, text};

#[derive(Clone)]
struct RevealDoc {
    content: String,
    fade: f32,
    unit: RevealUnit,
    reduced: bool,
    width: f32,
    dir: Option<Direction>,
    cursor: Live<[f32; 4]>,
    read_caret: Option<[f32; 4]>,
}

impl RevealDoc {
    fn new(content: &str, fade: f32, unit: RevealUnit) -> Self {
        Self {
            content: content.to_owned(),
            fade,
            unit,
            reduced: false,
            width: 300.0,
            dir: None,
            cursor: Live::new([0.0; 4]),
            read_caret: None,
        }
    }
}

fn doc_view(s: &RevealDoc, cx: &mut Cx<RevealDoc>) -> El {
    cx.reduced_motion(s.reduced);
    let mut t = text(s.content.clone())
        .key("t")
        .w_full()
        .wrap()
        .font(TextStyle::new(14.0, 400.0))
        .reveal(s.fade)
        .reveal_unit(s.unit)
        .reveal_caret_into(&s.cursor);
    if let Some(dir) = s.dir {
        t = t.dir(dir);
    }
    col().key("root").w(s.width).h(600.0).child(t)
}

fn reveal_words(rt: &Runtime<RevealDoc>, key: &str) -> Vec<(u32, f64)> {
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.motion.reveals_map().get(&id).map_or_else(Vec::new, |p| p.words().iter().map(|w| (w.byte, w.start)).collect())
}

fn reveal_fading(rt: &Runtime<RevealDoc>, key: &str) -> bool {
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.motion.reveals_map().get(&id).is_some_and(RevealPhase::fading)
}

#[test]
fn size_invariants_hold_for_reveal_unit_and_caret() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert_eq!(std::mem::size_of::<TextSpec>(), 112);
    assert!(std::mem::size_of::<TextCold>() <= 96);
}

#[test]
fn cjk_unspaced_burst_and_append_schedule_grapheme_starts_with_burst_acceleration() {
    let mut rt = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let burst = "山河日月".repeat(64);
    rt.update(|s, _| s.content = burst.clone());
    rt.frame(0.0);

    let starts = reveal_words(&rt, "t");
    assert_eq!(starts.len(), 256, "256 CJK graphemes schedule 256 fade starts");
    assert_eq!(starts[0].0, 0);
    assert_eq!(starts[1].0, "山".len() as u32);
    for pair in starts.windows(2) {
        assert!(pair[1].0 > pair[0].0, "byte offsets strictly increase");
        assert!(pair[1].1 > pair[0].1, "start times strictly increase");
    }
    let burst_step = starts[1].1 - starts[0].1;
    let burst_span = starts.last().unwrap().1 - starts[0].1;
    assert!(
        burst_span <= 0.46,
        "256-char burst accelerates to catch up gracefully (span={burst_span})"
    );

    // Let the burst finish completely.
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!(!reveal_fading(&rt, "t"), "burst fade finishes cleanly");

    // Append unspaced CJK characters directly to the same keyed string.
    rt.update(|s, _| s.content.push_str("星辰"));
    rt.frame(0.0);

    let appended = reveal_words(&rt, "t");
    assert_eq!(appended.len(), 2, "appending 星辰 schedules 2 new fade starts");
    assert_eq!(appended[0].0, burst.len() as u32);
    assert_eq!(appended[1].0, (burst.len() + "星".len()) as u32);
    let short_step = appended[1].1 - appended[0].1;
    assert!(
        short_step > burst_step * 5.0,
        "short append ({short_step}) paces slower than accelerated 256-char burst ({burst_step})"
    );
}

#[test]
fn english_dialogue_wait_and_ellipsis_schedule_each_grapheme() {
    let mut rt = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| s.content = "Wait".to_owned());
    rt.frame(0.0);
    let wait_starts = reveal_words(&rt, "t");
    assert_eq!(
        wait_starts.iter().map(|w| w.0).collect::<Vec<_>>(),
        [0, 1, 2, 3],
        "Wait schedules 4 per-grapheme starts"
    );

    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(!reveal_fading(&rt, "t"));

    rt.update(|s, _| s.content.push_str("..."));
    rt.frame(0.0);
    let dot_starts = reveal_words(&rt, "t");
    assert_eq!(
        dot_starts.iter().map(|w| w.0).collect::<Vec<_>>(),
        [4, 5, 6],
        "appending ... schedules 3 new per-dot starts"
    );
    assert!(dot_starts[1].1 > dot_starts[0].1 && dot_starts[2].1 > dot_starts[1].1);

    // Single-update "Wait..." schedules all 7 graphemes in order.
    let mut single = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    single.frame(0.0);
    single.frame(1.0 / 60.0);
    single.update(|s, _| s.content = "Wait...".to_owned());
    single.frame(0.0);
    assert_eq!(
        reveal_words(&single, "t").iter().map(|w| w.0).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn combining_marks_and_zwj_emoji_never_split_mid_grapheme() {
    let mut rt = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let sample = "e\u{0301}👨‍👩‍👧‍👦!";
    rt.update(|s, _| s.content = sample.to_owned());
    rt.frame(0.0);
    assert_eq!(
        reveal_words(&rt, "t").iter().map(|w| w.0).collect::<Vec<_>>(),
        [0, "e\u{0301}".len() as u32, "e\u{0301}👨‍👩‍👧‍👦".len() as u32],
        "combining mark and ZWJ family emoji stay intact as single grapheme starts"
    );

    // Splitting a combining mark or ZWJ sequence across streaming chunks never restarts mid-cluster.
    let mut split = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    split.frame(0.0);
    split.frame(1.0 / 60.0);
    split.update(|s, _| s.content = "e".to_owned());
    split.frame(0.0);
    assert_eq!(reveal_words(&split, "t").iter().map(|w| w.0).collect::<Vec<_>>(), [0]);

    split.update(|s, _| s.content.push('\u{0301}'));
    split.frame(0.0);
    assert_eq!(
        reveal_words(&split, "t").iter().map(|w| w.0).collect::<Vec<_>>(),
        [0],
        "appended combining mark continues its base grapheme instead of restarting"
    );

    split.update(|s, _| s.content.push('👩'));
    split.frame(0.0);
    let woman_off = "e\u{0301}".len() as u32;
    assert_eq!(reveal_words(&split, "t").iter().map(|w| w.0).collect::<Vec<_>>(), [0, woman_off]);

    split.update(|s, _| s.content.push_str("\u{200d}🚀!"));
    split.frame(0.0);
    let bang_off = "e\u{0301}👩\u{200d}🚀".len() as u32;
    assert_eq!(
        reveal_words(&split, "t").iter().map(|w| w.0).collect::<Vec<_>>(),
        [0, woman_off, bang_off],
        "ZWJ continuation joins existing emoji and only trailing ! schedules a new start"
    );
}

#[test]
fn word_mode_default_unchanged_and_builder_order_independent() {
    let mut rt = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Word),
        doc_view,
        (300.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let burst = "山河日月".repeat(64);
    rt.update(|s, _| s.content = burst);
    rt.frame(0.0);
    assert_eq!(reveal_words(&rt, "t").len(), 1, "default word mode schedules 1 start for unspaced CJK");

    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| s.content.push_str("星辰"));
    rt.frame(0.0);
    assert!(reveal_words(&rt, "t").is_empty(), "default word mode schedules 0 starts on unspaced append");

    // `.reveal_unit` and `.reveal` are order-independent, and `.reveal_graphemes` sets both.
    let a = text("hi").reveal_unit(RevealUnit::Grapheme).reveal(0.2);
    let b = text("hi").reveal(0.2).reveal_unit(RevealUnit::Grapheme);
    let c = text("hi").reveal_graphemes(0.2);
    for el in [a, b, c] {
        let spec = el.text.as_deref().unwrap();
        assert_eq!(spec.reveal, 0.2);
        assert_eq!(spec.reveal_unit, RevealUnit::Grapheme);
    }
}

#[test]
fn reveal_caret_only_requests_a_follow_up_for_a_bound_follower() {
    fn with_follower(s: &RevealDoc, cx: &mut Cx<RevealDoc>) -> El {
        doc_view(s, cx).child(crate::el().absolute(0.0, 0.0).live_rect(&s.cursor))
    }
    for bound in [false, true] {
        let mut rt = Runtime::new(
            RevealDoc::new("hello", 0.16, RevealUnit::Word),
            if bound { with_follower } else { doc_view },
            (300.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let caret = rt.reveal_caret("t").unwrap();
        rt.state.cursor.set([0.0; 4]);
        rt.core().live_notifier()(); // An unrelated pending live publication.
        assert!(rt.live_pending());
        assert_eq!(rt.core_mut().write_drawn_rects(), bound);
        assert_eq!(rt.state.cursor.get(), caret);
    }
}

#[test]
fn reveal_caret_advances_across_wrapped_lines_without_new_chunks_and_settles_at_end() {
    let sentence = "we can still reach the station before the last train leaves if we keep walking along the river until we see the lights on the platform";
    let mut doc = RevealDoc::new("", 0.16, RevealUnit::Word);
    doc.width = 180.0;
    let mut rt = Runtime::new(doc, doc_view, (180.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Empty string still exposes a valid start-of-text caret rect.
    let empty_caret = rt.reveal_caret("t").expect("empty text exposes start caret");
    assert!(empty_caret[3] > 0.0, "empty caret has positive line height: {empty_caret:?}");

    rt.update(|s, _| s.content = sentence.to_owned());
    rt.frame(1.0 / 60.0);

    let mut samples = Vec::new();
    for _ in 0..45 {
        let caret = rt.reveal_caret("t").expect("caret present while revealing");
        assert_eq!(caret, rt.state.cursor.get(), "reveal_caret_into matches Runtime::reveal_caret");
        samples.push(caret);
        rt.frame(1.0 / 60.0);
    }

    assert!(!reveal_fading(&rt, "t"), "word reveal finished");
    let final_caret = rt.reveal_caret("t").expect("caret present after reveal completes");
    assert_eq!(final_caret, rt.state.cursor.get());

    // Without any new chunks arriving, the caret advanced across multiple wrapped lines.
    let first = samples[0];
    let distinct_lines: Vec<i32> = {
        let mut ys: Vec<i32> = samples.iter().map(|r| (r[1] * 10.0).round() as i32).collect();
        ys.dedup();
        ys
    };
    assert!(
        distinct_lines.len() >= 3,
        "caret should advance down through >= 3 wrapped lines without new chunks: {distinct_lines:?}"
    );
    assert!(
        final_caret[1] > first[1],
        "final caret y ({}) sits below initial line y ({})",
        final_caret[1],
        first[1]
    );
    for pair in samples.windows(2) {
        let same_line = (pair[1][1] - pair[0][1]).abs() < 0.5;
        assert!(
            pair[1][1] >= pair[0][1] - 0.5,
            "caret never moves up to an earlier line: {:?} -> {:?}",
            pair[0],
            pair[1]
        );
        if same_line {
            assert!(
                pair[1][0] >= pair[0][0] - 0.5,
                "caret never moves left on the same LTR line: {:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    // `Tx::read_reveal_caret` returns the exact same caret rect from a handler.
    rt.update(|_, tx| {
        tx.read_reveal_caret("t", |s: &mut RevealDoc, caret, _| s.read_caret = caret);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.read_caret, Some(final_caret));
}

#[test]
fn reveal_caret_tracks_cjk_graphemes_zwj_rtl_reduced_motion_and_paragraphs() {
    // 1. CJK wrapped grapheme mode advances across wrapped lines without new chunks.
    let mut doc = RevealDoc::new("", 0.16, RevealUnit::Grapheme);
    doc.width = 120.0;
    let mut rt = Runtime::new(doc, doc_view, (120.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| s.content = "山河日月".repeat(24));
    rt.frame(1.0 / 60.0);
    let early = rt.reveal_caret("t").unwrap();
    for _ in 0..50 {
        rt.frame(1.0 / 60.0);
    }
    let settled = rt.reveal_caret("t").unwrap();
    assert!(settled[1] > early[1], "CJK grapheme caret advances down wrapped lines: {early:?} -> {settled:?}");

    // 2. Combining marks + ZWJ emoji advance monotonically without splitting mid-cluster.
    let mut zwj_rt = Runtime::new(
        RevealDoc::new("", 0.16, RevealUnit::Grapheme),
        doc_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    zwj_rt.frame(0.0);
    zwj_rt.frame(1.0 / 60.0);
    zwj_rt.update(|s, _| s.content = "e\u{0301}👨‍👩‍👧‍👦!".to_owned());
    zwj_rt.frame(0.005);
    let c1 = zwj_rt.reveal_caret("t").unwrap();
    zwj_rt.frame(0.025);
    let c2 = zwj_rt.reveal_caret("t").unwrap();
    zwj_rt.frame(0.050);
    let c3 = zwj_rt.reveal_caret("t").unwrap();
    assert!(c1[0] > 0.0 && c2[0] >= c1[0] && c3[0] > c1[0], "combining+ZWJ caret advances: {c1:?} {c2:?} {c3:?}");

    // 3. Reduced motion settles immediately at text end on the first stepped frame.
    let mut rm = RevealDoc::new("", 0.16, RevealUnit::Grapheme);
    rm.reduced = true;
    rm.width = 140.0;
    let mut rm_rt = Runtime::new(rm, doc_view, (140.0, 400.0), Env::new(true, 1.0));
    rm_rt.frame(0.0);
    rm_rt.frame(1.0 / 60.0);
    rm_rt.update(|s, _| s.content = "one two three four five six seven eight nine ten".to_owned());
    rm_rt.frame(1.0 / 60.0);
    let rm_first = rm_rt.reveal_caret("t").unwrap();
    for _ in 0..20 {
        rm_rt.frame(1.0 / 60.0);
    }
    let rm_done = rm_rt.reveal_caret("t").unwrap();
    assert_eq!(rm_first, rm_done, "under reduced motion, caret lands at text end immediately");

    // 4. RTL text moves visually right-to-left on the same line as words reveal.
    let mut rtl = RevealDoc::new("", 0.16, RevealUnit::Word);
    rtl.dir = Some(Direction::Rtl);
    rtl.width = 360.0;
    let mut rtl_rt = Runtime::new(rtl, doc_view, (360.0, 200.0), Env::new(true, 1.0));
    rtl_rt.frame(0.0);
    rtl_rt.frame(1.0 / 60.0);
    rtl_rt.update(|s, _| s.content = "مرحبا بالعالم اليوم".to_owned());
    rtl_rt.frame(0.005);
    let rtl_early = rtl_rt.reveal_caret("t").unwrap();
    for _ in 0..30 {
        rtl_rt.frame(1.0 / 60.0);
    }
    let rtl_done = rtl_rt.reveal_caret("t").unwrap();
    assert!(
        rtl_done[0] < rtl_early[0],
        "RTL reveal caret advances right-to-left: {rtl_early:?} -> {rtl_done:?}"
    );

    // 5. Multi-paragraph container tracks across paragraph boundaries in reading order.
    struct MultiPara {
        paras: Vec<String>,
        cursor: Live<[f32; 4]>,
    }
    let mp_view = |s: &MultiPara, _: &mut Cx<MultiPara>| -> El {
        col()
            .key("doc")
            .w(260.0)
            .h(400.0)
            .reveal_caret_into(&s.cursor)
            .children(s.paras.iter().enumerate().map(|(i, p)| {
                text(p.clone())
                    .key(format!("p{i}"))
                    .w_full()
                    .wrap()
                    .font(TextStyle::new(14.0, 400.0))
                    .reveal(0.2)
            }))
    };
    let mut mp_rt = Runtime::new(
        MultiPara { paras: vec![String::new()], cursor: Live::new([0.0; 4]) },
        mp_view,
        (260.0, 400.0),
        Env::new(true, 1.0),
    );
    mp_rt.frame(0.0);
    mp_rt.frame(1.0 / 60.0);
    mp_rt.update(|s, _| {
        s.paras = vec![
            "alpha beta gamma delta epsilon zeta".to_owned(),
            "second paragraph arrives behind first".to_owned(),
        ];
    });
    mp_rt.frame(0.01);
    let p0_caret = mp_rt.reveal_caret("doc").unwrap();
    let p0_only = mp_rt.reveal_caret("p0").unwrap();
    assert_eq!(p0_caret, p0_only, "while p1 has not started, container caret tracks p0");

    for _ in 0..45 {
        mp_rt.frame(1.0 / 60.0);
    }
    let end_caret = mp_rt.reveal_caret("doc").unwrap();
    let p1_only = mp_rt.reveal_caret("p1").unwrap();
    assert_eq!(end_caret, p1_only, "once p1 reveals, container caret lands at p1 end");
    assert_eq!(mp_rt.state.cursor.get(), end_caret);
    assert!(end_caret[1] > p0_caret[1], "caret crossed paragraph boundary downward");
    assert_eq!(mp_rt.reveal_caret("missing"), None);
}