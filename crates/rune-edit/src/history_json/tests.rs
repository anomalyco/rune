use super::MAX_HISTORY_JSON_VALUES;
use crate::{Block, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, TextEdit};

#[test]
fn restore_history_json_str_round_trips_and_rejects_invalid_json() {
    let mut source = TextEdit::new("hello");
    source.set_caret(source.text.len());
    source.insert(" world");
    let json = source
        .history_json(8, 1 << 20)
        .expect("history json")
        .to_string();

    let mut restored = TextEdit::new("hello world");
    assert!(!restored.restore_history_json_str(""));
    assert!(!restored.restore_history_json_str("{not json"));
    assert!(!restored.restore_history_json_str("{}"));
    assert_eq!(restored.history_len(), (0, 0));

    assert!(restored.restore_history_json_str(&json));
    assert_eq!(restored.history_len(), (1, 0));

    assert!(!restored.restore_history_json_str("{bad"));
    assert_eq!(restored.history_len(), (1, 0));

    restored.undo();
    assert_eq!(restored.text, "hello");
    restored.redo();
    assert_eq!(restored.text, "hello world");
}

#[test]
fn restore_history_json_clamps_wide_list_and_heading_levels_without_wrapping() {
    let blocks = vec![
        Block::Bullet(MAX_LIST_LEVEL),
        Block::Numbered(MAX_LIST_LEVEL),
        Block::Heading(MAX_HEADING_LEVEL),
        Block::Heading(MAX_HEADING_LEVEL),
        Block::Heading(1),
    ];
    let mut src = TextEdit::from_parts("a\nb\nc\nd\ne", vec![], blocks.clone());
    src.set_caret(src.text.len());
    src.insert("!");
    let mut v = src.history_json(8, 1 << 20).expect("history json");
    let raw = rune_json::json!([
        ["b", 256u64],
        ["n", 257u64],
        ["h", 256u64],
        ["h", u64::MAX],
        ["h", 0u64],
    ]);
    v["undo"][0]["b"]["k"] = raw.clone();
    v["undo"][0]["a"]["k"] = raw;

    let mut from_val = TextEdit::from_parts("a\nb\nc\nd\ne!", vec![], blocks.clone());
    assert!(from_val.restore_history_json(&v));
    from_val.undo();
    assert_eq!(from_val.blocks(), blocks.as_slice());

    let serialized = v.to_string();
    let mut from_str = TextEdit::from_parts("a\nb\nc\nd\ne!", vec![], blocks.clone());
    assert!(from_str.restore_history_json_str(&serialized));
    from_str.undo();
    assert_eq!(from_str.blocks(), blocks.as_slice());
}

#[test]
fn restore_history_json_str_handles_escapes_growth_v1_and_multi_hunk() {
    let initial = "alpha\n\"beta\"\\gamma ".repeat(32);
    let mut source = TextEdit::new(initial.clone());
    source.set_selection(0, source.text.len());
    source.insert("z");
    source.break_history_group();
    source.set_caret(1);
    source.insert("!");
    source.undo();
    let json = source
        .history_json(8, 1 << 20)
        .expect("history json")
        .to_string();

    let mut restored = TextEdit::new("z");
    assert!(restored.restore_history_json_str(&json));
    restored.undo();
    assert_eq!(restored.text, initial);
    restored.redo();
    restored.redo();
    assert_eq!(restored.text, "z!");

    // Secure fields and malformed escaped payloads reject without mutating history.
    let mut secure = TextEdit::new("z").secure();
    assert!(!secure.restore_history_json_str(&json));
    assert_eq!(secure.history_len(), (0, 0));

    let mut target = TextEdit::new("z");
    assert!(target.restore_history_json_str(&json));
    assert!(!target.restore_history_json_str(r#"{"v":2,"d":"secret\ntail"#));
    assert_eq!(target.history_len(), (1, 1));

    // Version 1 snapshot history restores via tape cursor.
    let v1 = r#"{"v":1,"undo":[{"b":{"t":"hi","a":2,"f":2,"m":[],"k":[],"s":[]},"a":{"t":"hi!","a":3,"f":3,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
    let mut from_v1 = TextEdit::new("hi!");
    assert!(from_v1.restore_history_json_str(v1));
    from_v1.undo();
    assert_eq!(from_v1.text, "hi");

    // Multi-hunk undo that shrinks below `doc.len()` before the redo walk starts.
    let multi = r#"{"v":2,"d":"1111X2222","undo":[{"h":[[0,"a","1111"],[2,"b","2222"]],"bl":3,"al":9,"b":{"a":0,"f":0,"m":[],"k":[],"s":[]},"a":{"a":0,"f":0,"m":[],"k":[],"s":[]}}],"redo":[{"at":9,"r":"","i":"!","bl":9,"al":10,"b":{"a":0,"f":0,"m":[],"k":[],"s":[]},"a":{"a":10,"f":10,"m":[],"k":[],"s":[]}}]}"#;
    let mut from_multi = TextEdit::new("1111X2222");
    assert!(from_multi.restore_history_json_str(multi));
    from_multi.undo();
    assert_eq!(from_multi.text, "aXb");
    from_multi.redo();
    from_multi.redo();
    assert_eq!(from_multi.text, "1111X2222!");
}

#[test]
fn restore_history_json_str_rejects_excessive_values() {
    let mut source = TextEdit::new("hello");
    source.set_caret(source.text.len());
    source.insert(" world");
    let json = source
        .history_json(8, 1 << 20)
        .expect("history json")
        .to_string();
    let prefix = json.strip_suffix('}').expect("history json object");

    let small = format!("{prefix},\"pad\":[0]}}");
    let mut ok = TextEdit::new("hello world");
    assert!(ok.restore_history_json_str(&small));

    let mut huge = String::with_capacity(prefix.len() + 12 + MAX_HISTORY_JSON_VALUES * 2);
    huge.push_str(prefix);
    huge.push_str(",\"pad\":[");
    for i in 0..MAX_HISTORY_JSON_VALUES {
        if i > 0 {
            huge.push(',');
        }
        huge.push('0');
    }
    huge.push_str("]}");

    let mut rejected = TextEdit::new("hello world");
    assert!(!rejected.restore_history_json_str(&huge));
    assert_eq!(rejected.history_len(), (0, 0));
}

#[test]
#[allow(unsafe_code)]
fn wipe_tape_buffers_zeroes_words_and_arena_full_capacity() {
    let mut tape = rune_json::Tape::with_capacity(32, 128);
    let root = tape
        .parse(r#"{"n":123456789012345,"k":"secret\nvalue"}"#)
        .expect("valid json");
    assert_eq!(
        root.get("n").and_then(rune_json::Node::as_u64),
        Some(123_456_789_012_345)
    );
    let (mut words, mut arena) = tape.clear_and_take_buffers();
    assert!(words.contains(&123_456_789_012_345));
    assert!(arena.contains("secret\nvalue"));
    let (w_ptr, w_cap) = (words.as_ptr(), words.capacity());
    let (a_ptr, a_cap) = (arena.as_ptr(), arena.capacity());
    super::wipe_tape_buffers(&mut words, &mut arena);
    assert!(words.is_empty());
    assert_eq!((words.as_ptr(), words.capacity()), (w_ptr, w_cap));
    assert!(arena.is_empty());
    assert_eq!((arena.as_ptr(), arena.capacity()), (a_ptr, a_cap));
    // SAFETY: `wipe_tape_buffers` wrote zeros across all `w_cap` words of `words` and kept
    // the allocation live at `w_ptr`.
    let raw_words = unsafe { std::slice::from_raw_parts(w_ptr, w_cap) };
    // SAFETY: `wipe_tape_buffers` wrote zeros across all `a_cap` bytes of `arena` and kept
    // the allocation live at `a_ptr`.
    let raw_arena = unsafe { std::slice::from_raw_parts(a_ptr, a_cap) };
    assert!(raw_words.iter().all(|&w| w == 0));
    assert!(raw_arena.iter().all(|&b| b == 0));

    // Failed parses clear lengths to 0; wiping must still scrub full capacity.
    let mut failing = rune_json::Tape::with_capacity(32, 128);
    assert!(
        failing
            .parse(r#"{"n":987654321098765,"k":"secret\n"#)
            .is_err()
    );
    let (mut fw, mut fa) = failing.clear_and_take_buffers();
    assert!(fw.is_empty());
    assert!(fa.is_empty());
    let (fw_ptr, fw_cap) = (fw.as_ptr(), fw.capacity());
    let (fa_ptr, fa_cap) = (fa.as_ptr(), fa.capacity());
    assert!(fw_cap >= 32 && fa_cap >= 128);
    super::wipe_tape_buffers(&mut fw, &mut fa);
    // SAFETY: `wipe_tape_buffers` initialized all `fw_cap` words of `fw` to 0 at `fw_ptr`.
    let raw_fw = unsafe { std::slice::from_raw_parts(fw_ptr, fw_cap) };
    // SAFETY: `wipe_tape_buffers` initialized all `fa_cap` bytes of `fa` to 0 at `fa_ptr`.
    let raw_fa = unsafe { std::slice::from_raw_parts(fa_ptr, fa_cap) };
    assert!(raw_fw.iter().all(|&w| w == 0));
    assert!(raw_fa.iter().all(|&b| b == 0));

    // Pre-sized tape does not reallocate and retains partial lengths on error until wiped.
    let bad = r#"{"n":987654321098765,"k":"secret\n"#;
    let wcap = super::tape_word_capacity(bad.len(), MAX_HISTORY_JSON_VALUES);
    let mut retained = rune_json::Tape::with_capacity(wcap, bad.len());
    let (init_wcap, init_acap) = (retained.word_capacity(), retained.arena_capacity());
    let opts = rune_json::ParseOptions::new().max_values(MAX_HISTORY_JSON_VALUES);
    assert!(retained.parse_with_retain_on_error(bad, opts).is_err());
    assert_eq!(retained.word_capacity(), init_wcap);
    assert_eq!(retained.arena_capacity(), init_acap);
    assert!(!retained.is_empty());
    let (mut rw, mut ra) = retained.clear_and_take_buffers();
    assert!(!rw.is_empty());
    super::wipe_tape_buffers(&mut rw, &mut ra);
    let (rw_ptr, rw_cap) = (rw.as_ptr(), rw.capacity());
    let (ra_ptr, ra_cap) = (ra.as_ptr(), ra.capacity());
    // SAFETY: `wipe_tape_buffers` wrote zeros across all `rw_cap` words of `rw` at `rw_ptr`.
    let raw_rw = unsafe { std::slice::from_raw_parts(rw_ptr, rw_cap) };
    // SAFETY: `wipe_tape_buffers` wrote zeros across all `ra_cap` bytes of `ra` at `ra_ptr`.
    let raw_ra = unsafe { std::slice::from_raw_parts(ra_ptr, ra_cap) };
    assert!(raw_rw.iter().all(|&w| w == 0));
    assert!(raw_ra.iter().all(|&b| b == 0));
}

#[test]
#[allow(unsafe_code)]
fn wipe_guard_and_meta_zeroize_link_pill_and_color_strings() {
    use std::cell::Cell;

    struct Spy<'a>(&'a Cell<bool>);
    impl super::Wipe for Spy<'_> {
        fn wipe(&mut self) {
            self.0.set(true);
        }
    }

    let dropped_wiped = Cell::new(false);
    drop(super::WipeGuard::new(Spy(&dropped_wiped)));
    assert!(dropped_wiped.get(), "WipeGuard must wipe on drop");

    let kept_wiped = Cell::new(false);
    let _ = super::WipeGuard::new(Spy(&kept_wiped)).into_inner();
    assert!(!kept_wiped.get(), "WipeGuard::into_inner must disarm wipe");

    let mut meta = crate::history::Meta {
        anchor: 0,
        focus: 0,
        secondary: crate::SharedSlice::EMPTY,
        marks: crate::SharedSlice::from_vec(vec![
            crate::MarkRange::new(0..1, crate::Mark::Link("https://secret.example/tok".into())),
            crate::MarkRange::new(1..2, crate::Mark::Pill("pill-secret-token".into())),
            crate::MarkRange::new(2..3, crate::Mark::Color("#abcdef".into())),
        ]),
        blocks: crate::SparseBlocks::from_dense(&[]),
        soft_breaks: crate::SharedSlice::EMPTY,
    };
    let spans: Vec<(*const u8, usize)> = meta
        .marks
        .iter()
        .map(|r| match &r.mark {
            crate::Mark::Link(s) | crate::Mark::Pill(s) | crate::Mark::Color(s) => {
                assert!(s.capacity() > 0);
                (s.as_ptr(), s.capacity())
            }
            _ => unreachable!(),
        })
        .collect();
    super::Wipe::wipe(&mut meta);
    for (r, (ptr, cap)) in meta.marks.iter().zip(spans) {
        let s = match &r.mark {
            crate::Mark::Link(s) | crate::Mark::Pill(s) | crate::Mark::Color(s) => s,
            _ => unreachable!(),
        };
        assert!(s.is_empty());
        assert_eq!((s.as_ptr(), s.capacity()), (ptr, cap));
        // SAFETY: `Wipe::wipe` zeroed all `cap` bytes of `s`'s still-live allocation.
        let raw = unsafe { std::slice::from_raw_parts(ptr, cap) };
        assert!(raw.iter().all(|&b| b == 0));
    }

    // End-to-end: rejected payload with link/pill/color marks leaves history untouched.
    let bad = r##"{"v":2,"d":"abc","undo":[{"at":0,"r":"","i":"abc","bl":0,"al":3,"b":{"a":0,"f":0,"m":[[0,1,["l","https://secret.example"]],[1,2,["p","pill-1"]],[2,3,["fg","#112233"]]],"k":[],"s":[]},"a":{"a":3,"f":3,"m":[],"k":[],"s":[]}}],"redo":[]}"##;
    let mut target = TextEdit::new("abc");
    assert!(!target.restore_history_json_str(bad));
    assert_eq!(target.history_len(), (0, 0));
}

#[test]
fn restore_history_json_rejects_unsafe_link_schemes() {
    for bad in [
        "javascript:void(0)",
        "java\\tscript:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "",
    ] {
        let hist = format!(
            r#"{{"v":2,"d":"click!","undo":[{{"at":5,"r":"","i":"!","bl":5,"al":6,"b":{{"a":5,"f":5,"m":[[0,5,["l","{bad}"]]],"k":[],"s":[]}},"a":{{"a":5,"f":6,"m":[],"k":[],"s":[]}}}}],"redo":[]}}"#
        );
        let mut ed = TextEdit::new("click!").rich();
        assert!(!ed.restore_history_json_str(&hist), "accepted unsafe link {bad:?}");
        assert_eq!(ed.history_len(), (0, 0));
    }

    let safe = r#"{"v":2,"d":"click!","undo":[{"at":5,"r":"","i":"!","bl":5,"al":6,"b":{"a":5,"f":5,"m":[[0,5,["l","https://example.com"]]],"k":[],"s":[]},"a":{"a":5,"f":6,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
    let mut ed = TextEdit::new("click!").rich();
    assert!(ed.restore_history_json_str(safe));
    ed.undo();
    assert_eq!(ed.to_html(), r#"<p><a href="https://example.com">click</a></p>"#);
}

#[test]
fn restore_history_json_rejects_excessive_steps_and_replay_work() {
    let make_chain = |doc: &str, count: usize| {
        let mut steps = Vec::with_capacity(count);
        let base = doc.len();
        // Walk forward so the final step ends at `doc` (which starts with 'a').
        for idx in 0..count {
            let from_end = count - 1 - idx;
            let (r, i, bl, al) = if from_end % 2 == 0 {
                ("aa", "a", base + 1, base)
            } else {
                ("a", "aa", base, base + 1)
            };
            steps.push(format!(
                r#"{{"at":0,"r":"{r}","i":"{i}","bl":{bl},"al":{al},"b":{{"a":0,"f":0,"m":[],"k":[],"s":[]}},"a":{{"a":0,"f":0,"m":[],"k":[],"s":[]}}}}"#
            ));
        }
        format!(r#"{{"v":2,"d":"{doc}","undo":[{}],"redo":[]}}"#, steps.join(","))
    };

    // Up to MAX_HISTORY_STEPS succeeds; MAX_HISTORY_STEPS + 1 is rejected before replay.
    let at_cap = make_chain("a", TextEdit::MAX_HISTORY_STEPS);
    let mut ok = TextEdit::new("a");
    assert!(ok.restore_history_json_str(&at_cap));
    assert_eq!(ok.history_len(), (TextEdit::MAX_HISTORY_STEPS, 0));

    let over_cap = make_chain("a", TextEdit::MAX_HISTORY_STEPS + 1);
    let mut rejected = TextEdit::new("a");
    assert!(!rejected.restore_history_json_str(&over_cap));
    assert_eq!(rejected.history_len(), (0, 0));

    // Redo stack over MAX_HISTORY_STEPS is also rejected.
    let mut redo_steps = Vec::with_capacity(TextEdit::MAX_HISTORY_STEPS + 1);
    for idx in 0..=TextEdit::MAX_HISTORY_STEPS {
        let from_end = TextEdit::MAX_HISTORY_STEPS - idx;
        let (r, i, bl, al) = if from_end % 2 == 0 { ("a", "aa", 1, 2) } else { ("aa", "a", 2, 1) };
        redo_steps.push(format!(
            r#"{{"at":0,"r":"{r}","i":"{i}","bl":{bl},"al":{al},"b":{{"a":0,"f":0,"m":[],"k":[],"s":[]}},"a":{{"a":0,"f":0,"m":[],"k":[],"s":[]}}}}"#
        ));
    }
    let over_redo = format!(r#"{{"v":2,"d":"a","undo":[],"redo":[{}]}}"#, redo_steps.join(","));
    assert!(!rejected.restore_history_json_str(&over_redo));

    // Even within MAX_HISTORY_STEPS, cumulative replay work above MAX_HISTORY_REPLAY_BYTES fails.
    let big_len = 2 << 20;
    let big_doc = "a".repeat(big_len);
    let steps_needed = (super::MAX_HISTORY_REPLAY_BYTES / big_len) + 2;
    assert!(steps_needed <= TextEdit::MAX_HISTORY_STEPS);
    let heavy = make_chain(&big_doc, steps_needed);
    let mut big_ed = TextEdit::new(big_doc);
    assert!(!big_ed.restore_history_json_str(&heavy));
    assert_eq!(big_ed.history_len(), (0, 0));
}

#[test]
fn restore_history_json_tracks_line_counts_incrementally_across_hunks() {
    // Multi-hunk undo removes two newlines (3 lines -> 1 line); redo adds one newline (3 -> 4).
    let valid = r#"{"v":2,"d":"a\nb\nc","undo":[{"h":[[0,"x","a\n"],[2,"y","\nc"]],"bl":3,"al":5,"b":{"a":0,"f":0,"m":[],"k":["p"],"s":[]},"a":{"a":0,"f":0,"m":[],"k":["p","p","p"],"s":[1]}}],"redo":[{"at":5,"r":"","i":"\nd","bl":5,"al":7,"b":{"a":0,"f":0,"m":[],"k":["p","p","p"],"s":[1]},"a":{"a":7,"f":7,"m":[],"k":["p","p","p","p"],"s":[3]}}]}"#;
    let mut ed = TextEdit::from_parts("a\nb\nc", vec![], vec![Block::Paragraph; 3])
        .with_soft_breaks(vec![1]);
    assert!(ed.restore_history_json_str(valid));
    ed.undo();
    assert_eq!(ed.text, "xby");

    // Wrong block count on the `before` side after removing newlines must be rejected.
    let bad_blocks = valid.replace(r#""k":["p"]"#, r#""k":["p","p"]"#);
    let mut ed_bad = TextEdit::from_parts("a\nb\nc", vec![], vec![Block::Paragraph; 3])
        .with_soft_breaks(vec![1]);
    assert!(!ed_bad.restore_history_json_str(&bad_blocks));
}

#[test]
fn restore_history_json_rejects_mismatched_single_hunk_lengths() {
    let bad_undo_bl = r#"{"v":2,"d":"ab","undo":[{"at":1,"r":"","i":"b","bl":999,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
    let bad_redo_al = r#"{"v":2,"d":"a","undo":[],"redo":[{"at":1,"r":"","i":"b","bl":1,"al":999,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}]}"#;
    let bad_at = r#"{"v":2,"d":"ab","undo":[{"at":5,"r":"","i":"b","bl":1,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
    let mut undo_target = TextEdit::new("ab");
    assert!(!undo_target.restore_history_json_str(bad_undo_bl));
    assert!(!undo_target.restore_history_json_str(bad_at));
    assert_eq!(undo_target.history_len(), (0, 0));

    let mut redo_target = TextEdit::new("a");
    assert!(!redo_target.restore_history_json_str(bad_redo_al));
    assert_eq!(redo_target.history_len(), (0, 0));

    let valid = r#"{"v":2,"d":"ab","undo":[{"at":1,"r":"","i":"b","bl":1,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
    assert!(undo_target.restore_history_json_str(valid));
    assert!(!undo_target.restore_history_json_str(bad_undo_bl));
    assert_eq!(undo_target.history_len(), (1, 0));
    undo_target.undo();
    assert_eq!(undo_target.text, "a");
    undo_target.redo();
    assert_eq!(undo_target.text, "ab");
}
