use super::*;

#[test]
fn a_word_split_across_chunks_continues_instead_of_restarting() {
    let mut starts = Vec::new();
    word_starts("hello", 3, &mut starts);
    assert!(starts.is_empty(), "`hel` + `lo` is one word, so no fade restarts mid-word: {starts:?}");
    word_starts("hello world", 3, &mut starts);
    assert_eq!(starts, [6], "a space still starts the next word");
    let mut unicode = Vec::new();
    word_starts("héllo there", "hé".len(), &mut unicode);
    assert_eq!(unicode, ["héllo ".len() as u32], "a split after a multibyte character also continues");
}

#[test]
fn a_tick_drops_the_words_that_have_finished() {
    let mut phase = RevealPhase::Fading {
        shown: 12,
        prefix_hash: 0,
        words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(5, 0.05, 0.1), FadingUnit::new(9, 0.3, 0.1)],
    };
    phase.step(RevealEvent::Tick { now: 0.2 });
    assert_eq!(phase.words(), [FadingUnit::new(9, 0.3, 0.1)], "only the still-fading word is kept");
    assert_eq!(phase.shown(), 12, "shown never moves backwards");
    let fade = phase.fade().expect("one word still fades");
    assert_eq!(fade.alpha(0, 0.2), 1.0, "a dropped word is simply full alpha");
    assert_eq!(fade.alpha(5, 0.2), 1.0);
    phase.step(RevealEvent::Tick { now: 0.5 });
    assert!(!phase.fading(), "every word finished, so the phase is idle");
    assert_eq!(phase.shown(), 12);
}

#[test]
fn a_commit_drops_the_words_that_finished_before_appending() {
    let mut phase = RevealPhase::Fading {
        shown: 10,
        prefix_hash: prefix_hash(b"0123456789"),
        words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(5, 0.05, 0.1)],
    };
    phase.step(RevealEvent::Commit {
        content: "0123456789 next",
        fade: 0.1,
        unit: crate::el::RevealUnit::Word,
        arrival: Arrival::Kept,
        chain: None,
        now: 0.2,
        reduced_motion: false,
    });
    assert_eq!(phase.words(), [FadingUnit::new(11, 0.2, 0.1)], "the finished words left and the new word started");
    assert_eq!(phase.shown(), "0123456789 next".len());
    let fade = phase.fade().expect("the new word fades");
    assert_eq!(fade.alpha(0, 0.2), 1.0, "the dropped words keep their full alpha");
}

#[test]
fn grapheme_starts_keep_combining_marks_and_zwj_clusters_intact() {
    let s = "e\u{0301}👨‍👩‍👧‍👦!";
    let mut starts = Vec::new();
    grapheme_starts(s, 0, &mut starts);
    assert_eq!(starts, [0, "e\u{0301}".len() as u32, "e\u{0301}👨‍👩‍👧‍👦".len() as u32]);

    // Appending a combining mark onto an already-started base continues that cluster.
    let mut cont = Vec::new();
    grapheme_starts("e\u{0301}!", 1, &mut cont);
    assert_eq!(cont, ["e\u{0301}".len() as u32]);

    // Appending a ZWJ continuation onto an emoji continues that cluster without splitting.
    let mut zwj = Vec::new();
    grapheme_starts("👩\u{200d}🚀!", "👩".len(), &mut zwj);
    assert_eq!(zwj, ["👩\u{200d}🚀".len() as u32]);
}

#[test]
fn grapheme_mode_schedules_unspaced_cjk_append_and_accelerates_long_bursts() {
    let mut phase = RevealPhase::default();
    let burst = "山河日月".repeat(64);
    phase.step(RevealEvent::Commit {
        content: &burst,
        fade: 0.16,
        unit: crate::el::RevealUnit::Grapheme,
        arrival: Arrival::Kept,
        chain: None,
        now: 0.0,
        reduced_motion: false,
    });
    assert_eq!(phase.words().len(), 256, "each CJK grapheme gets its own fade start");
    let burst_step = phase.words()[1].start - phase.words()[0].start;
    let burst_span = phase.words().last().unwrap().start - phase.words()[0].start;
    assert!(burst_step > 0.0, "grapheme starts are strictly increasing");
    assert!(burst_span <= 0.46, "long burst accelerates to catch up gracefully: span={burst_span}");

    // After the burst finishes, appending unspaced CJK schedules 2 new starts at smoother pace.
    phase.step(RevealEvent::Tick { now: 2.0 });
    assert!(!phase.fading());
    let mut full = burst;
    full.push_str("星辰");
    phase.step(RevealEvent::Commit {
        content: &full,
        fade: 0.16,
        unit: crate::el::RevealUnit::Grapheme,
        arrival: Arrival::Kept,
        chain: None,
        now: 2.0,
        reduced_motion: false,
    });
    assert_eq!(phase.words().len(), 2, "appended unspaced CJK schedules 2 new fade starts");
    let short_step = phase.words()[1].start - phase.words()[0].start;
    assert!(short_step > burst_step * 5.0, "short append paces slower ({short_step}) than 256-char burst ({burst_step})");
}

#[test]
fn visible_cutoff_tracks_first_unstarted_unit() {
    let phase = RevealPhase::Fading {
        shown: 11,
        prefix_hash: 0,
        words: vec![FadingUnit::new(0, 0.0, 0.1), FadingUnit::new(6, 0.05, 0.1)],
    };
    let fade = phase.fade().unwrap();
    assert_eq!(fade.visible_cutoff(0.0), Some(0));
    assert_eq!(fade.visible_cutoff(0.02), Some(6));
    assert_eq!(fade.visible_cutoff(0.05), Some(6));
    assert_eq!(fade.visible_cutoff(0.06), None);
}

#[test]
fn first_fading_byte_advances_as_settled_prefix_prunes() {
    let mut phase = RevealPhase::Fading {
        shown: 18,
        prefix_hash: 0,
        words: vec![
            FadingUnit::new(0, 0.0, 0.1),
            FadingUnit::new(6, 0.05, 0.1),
            FadingUnit::new(12, 0.25, 0.1),
        ],
    };
    assert_eq!(phase.fade().unwrap().first_fading_byte(), Some(0));

    phase.step(RevealEvent::Tick { now: 0.2 });
    let fade = phase.fade().expect("trailing word still fading");
    assert_eq!(fade.first_fading_byte(), Some(12));
    for b in 0..12 {
        assert_eq!(fade.alpha(b, 0.2), 1.0, "byte {b} < 12 must have alpha 1.0");
    }
    assert!(fade.alpha(12, 0.2) < 1.0);

    phase.step(RevealEvent::Tick { now: 0.4 });
    assert!(phase.fade().is_none());
}
#[test]
fn per_word_fade_keeps_in_flight_alpha_continuous_and_prefix_rewrite_replaces() {
    use crate::runtime::motion::tracks::MotionState;
    use rune_motion::NodeId;

    let mut phase = RevealPhase::default();
    phase.step(RevealEvent::Commit {
        content: "alpha beta",
        fade: 0.15,
        unit: crate::el::RevealUnit::Word,
        arrival: Arrival::Entering,
        chain: None,
        now: 0.0,
        reduced_motion: true,
    });
    let alpha_before = phase.fade().unwrap().alpha(0, 0.09);
    phase.step(RevealEvent::Commit {
        content: "alpha beta gamma",
        fade: 0.30,
        unit: crate::el::RevealUnit::Word,
        arrival: Arrival::Kept,
        chain: None,
        now: 0.09,
        reduced_motion: false,
    });
    let fade = phase.fade().unwrap();
    let alpha_after = fade.alpha(0, 0.09);
    assert!(
        (alpha_after - alpha_before).abs() < 1e-6,
        "existing word alpha jumped on fade duration change: {alpha_before} -> {alpha_after}"
    );
    assert_eq!(fade.alpha(0, 0.20), 1.0);
    let gamma_alpha = fade.alpha(11, 0.20);
    assert!(gamma_alpha > 0.1 && gamma_alpha < 0.9, "new word uses 0.30 s fade: {gamma_alpha}");

    let mut motion = MotionState::new();
    let id = NodeId(99);
    motion.commit_reveal(id, "aaaa", 0.25, crate::el::RevealUnit::Word, 0.0, false, false, true, false, false, false);
    motion.commit_reveal(id, "aaaa bbbb cccc", 0.25, crate::el::RevealUnit::Word, 0.1, false, true, false, false, false, false);
    assert!(motion.reveal_fading(id), "appended chunk fades");
    motion.commit_reveal(id, "xxxx yyyy zzzz", 0.25, crate::el::RevealUnit::Word, 0.12, false, true, false, false, false, false);
    assert!(
        !motion.reveal_fading(id) && motion.reveal_caught_up(id, 14),
        "equal-length prefix rewrite must replace stale fading word offsets"
    );
}
