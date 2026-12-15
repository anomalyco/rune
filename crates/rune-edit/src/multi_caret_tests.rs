use super::*;

fn key(k: Key) -> KeyEvent { KeyEvent::from(k) }
fn shift(k: Key) -> KeyEvent { KeyEvent { key: k, mods: Mods { shift: true, ..Mods::default() } } }
fn cmd(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() } }
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent { key: Key::Text(c.to_string()), mods: Mods { ctrl: true, ..Mods::default() } }
}

#[test]
fn add_carets_deduplicates_merges_overlaps_and_keeps_abutting_selections() {
    let mut e = TextEdit::new("aaaa bbbb");
    e.set_caret(0);
    assert!(!e.has_extra_carets());
    assert!(!e.add_caret(0), "duplicate primary caret does not change set");
    assert!(e.add_caret(5));
    assert!(e.has_extra_carets());
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(5)]);
    assert!(!e.add_caret(5), "duplicate secondary caret ignored");

    // Overlapping selection merges with primary and preserves primary identity.
    e.set_selection(1, 3);
    assert!(e.add_selection(2, 4));
    assert_eq!(e.carets(), vec![Caret::selection(1, 4)]);
    assert!(!e.has_extra_carets());

    // Abutting non-empty selections stay distinct (e.g. Ctrl+D on "aaaa").
    e.set_selection(0, 2);
    assert!(e.add_selection(2, 4));
    assert_eq!(e.carets(), vec![Caret::selection(0, 2), Caret::selection(2, 4)]);

    // Collapsed caret inside a selection merges into that selection.
    assert!(!e.add_caret(1));
    assert_eq!(e.carets(), vec![Caret::selection(0, 2), Caret::selection(2, 4)]);
}

#[test]
fn add_caret_above_below_and_simultaneous_typing_backspace_delete_undo_redo() {
    let mut e = TextEdit::new("alpha
beta
gamma");
    e.set_caret(2); // "al|pha"
    assert!(!e.add_caret_above(None), "already on first line");
    assert!(e.add_caret_below(None)); // "be|ta" -> offset 6+2 = 8
    assert!(e.add_caret_below(None)); // "ga|mma" -> offset 11+2 = 13
    assert!(!e.add_caret_below(None), "already on last line");
    assert_eq!(e.carets(), vec![Caret::caret(2), Caret::caret(8), Caret::caret(13)]);

    // Simultaneous typing joins into one undo run.
    e.key(&key(Key::Text("X".into())), None);
    e.key(&key(Key::Text("Y".into())), None);
    assert_eq!(e.text, "alXYpha
beXYta
gaXYmma");
    assert_eq!(e.carets(), vec![Caret::caret(4), Caret::caret(12), Caret::caret(19)]);

    // Single undo restores both text AND all 3 caret positions.
    e.undo();
    assert_eq!(e.text, "alpha
beta
gamma");
    assert_eq!(e.carets(), vec![Caret::caret(2), Caret::caret(8), Caret::caret(13)]);

    // Redo restores text AND all 3 caret positions.
    e.redo();
    assert_eq!(e.text, "alXYpha
beXYta
gaXYmma");
    assert_eq!(e.carets(), vec![Caret::caret(4), Caret::caret(12), Caret::caret(19)]);

    // Simultaneous Backspace and Delete.
    e.key(&key(Key::Backspace), None);
    assert_eq!(e.text, "alXpha
beXta
gaXmma");
    e.key(&key(Key::Delete), None);
    assert_eq!(e.text, "alXha
beXa
gaXma");

    #[cfg(feature = "json")]
    {
        // History JSON roundtrip preserves secondary carets.
        let json = e.history_json(128, 1024 * 1024).expect("history json");
        let mut restored = TextEdit::new(&e.text);
        restored.set_carets(Caret::caret(3), [Caret::caret(9), Caret::caret(14)]);
        assert!(restored.restore_history_json(&json));
        restored.undo();
        assert_eq!(restored.text, "alXYpha
beXYta
gaXYmma");
        assert_eq!(restored.carets(), vec![Caret::caret(4), Caret::caret(12), Caret::caret(19)]);
    }
}

#[test]
fn add_next_occurrence_copy_cut_paste_and_escape_collapse() {
    let mut e = TextEdit::new("foo bar foo baz foo");
    e.set_caret(1); // inside first "foo"
    assert!(e.add_next_occurrence());
    assert_eq!(e.carets(), vec![Caret::selection(0, 3)]);
    assert!(e.add_next_occurrence());
    assert_eq!(e.carets(), vec![Caret::selection(0, 3), Caret::selection(8, 11)]);
    assert!(e.add_next_occurrence());
    assert_eq!(e.carets(), vec![Caret::selection(0, 3), Caret::selection(8, 11), Caret::selection(16, 19)]);
    assert!(!e.add_next_occurrence(), "all occurrences already selected");

    // Copy joins non-empty selections in document order with newline.
    let out = e.key(&cmd('c'), None);
    assert_eq!(out.copy.as_deref(), Some("foo
foo
foo"));

    // Line-matched paste distributes one line per caret.
    e.paste("one
two
three");
    assert_eq!(e.text, "one bar two baz three");
    assert_eq!(e.carets(), vec![Caret::caret(3), Caret::caret(11), Caret::caret(21)]);

    // Non-matching paste inserts full string at every caret.
    e.paste("!");
    assert_eq!(e.text, "one! bar two! baz three!");

    // Cut copies all selections and deletes them in one undo step.
    e.set_carets(Caret::selection(0, 3), [Caret::selection(9, 12)]);
    let cut = e.key(&cmd('x'), None);
    assert_eq!(cut.copy.as_deref(), Some("one
two"));
    assert_eq!(e.text, "! bar ! baz three!");
    e.undo();
    assert_eq!(e.text, "one! bar two! baz three!");

    // First Escape collapses extra carets without blurring; second Escape blurs.
    assert!(e.has_extra_carets());
    let esc1 = e.key(&key(Key::Escape), None);
    assert!(!esc1.blur);
    assert!(!e.has_extra_carets());
    let esc2 = e.key(&key(Key::Escape), None);
    assert!(esc2.blur);
}

#[test]
fn multi_navigation_merges_collisions_and_ime_commit_and_secure_guard() {
    let mut e = TextEdit::new("ab
cd");
    e.set_caret(1);
    e.add_caret(4);
    e.key(&shift(Key::Right), None);
    assert_eq!(e.carets(), vec![Caret::selection(1, 2), Caret::selection(4, 5)]);

    // IME commit replaces at every active caret.
    e.ime(&Ime::Commit("Z".into()));
    assert_eq!(e.text, "aZ
cZ");

    // Moving all carets to document start merges them into one caret at 0.
    for _ in 0..5 {
        e.key(&key(Key::Left), None);
    }
    assert_eq!(e.carets(), vec![Caret::caret(0)]);
    assert!(!e.has_extra_carets());

    // Secure fields refuse and clear extra carets.
    e.add_caret(2);
    assert!(e.has_extra_carets());
    e.set_secure(true);
    assert!(!e.has_extra_carets());
    assert!(!e.add_caret(1));
}

#[test]
fn browser_keys_are_ignored_by_text_edit() {
    let mut e = TextEdit::new("hello");
    e.set_caret(2);
    for k in [Key::BrowserBack, Key::BrowserForward] {
        let out = e.key(&key(k), None);
        assert_eq!(out, EditOutcome::default());
        assert_eq!(e.text, "hello");
        assert_eq!((e.anchor, e.focus), (2, 2));
    }
}

#[test]
fn stale_extra_carets_after_a_direct_text_replacement_are_clamped_before_slicing() {
    // `TextEdit::text` and the caret fields are public, so an app may replace the text and leave
    // extra carets past its end or inside a character. Typing and pasting clamp each caret first.
    let mut e = TextEdit::new("héllo");
    e.set_caret(0);
    assert!(e.add_caret(5));
    e.text.truncate(1); // "h": the extra caret is now out of bounds
    e.insert("x");
    assert_eq!(e.text, "xhx");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(3)], "both carets stay after their own insert");

    // A stale offset that lands inside a multi-byte character floors to its start.
    let mut e = TextEdit::new("abc");
    e.set_caret(0);
    assert!(e.add_caret(2));
    e.text = "aé".to_owned(); // the second caret's byte is now the middle of "é"
    e.paste("y");
    assert_eq!(e.text, "yayé");
    for c in e.carets() {
        assert!(c.anchor <= e.text.len() && e.text.is_char_boundary(c.anchor), "caret {c:?} in {:?}", e.text);
        assert!(c.focus <= e.text.len() && e.text.is_char_boundary(c.focus), "caret {c:?} in {:?}", e.text);
    }
}

#[test]
fn rich_paste_and_pill_replace_drop_extra_carets() {
    // Both edit one range at the primary caret; extra carets would be left pointing at text the
    // paste never went into.
    let mut e = TextEdit::new("hello world").rich();
    e.set_caret(0);
    assert!(e.add_caret(6));
    e.paste_html("<b>x</b>", "x");
    assert_eq!(e.text, "xhello world");
    assert!(!e.has_extra_carets(), "a rich paste is one caret's edit");
    e.insert("T");
    assert_eq!((e.text.as_str(), e.carets()), ("xThello world", vec![Caret::caret(2)]), "typing lands after the paste");

    let mut e = TextEdit::new("a b").rich();
    e.set_selection(0, 1);
    assert!(e.add_selection(2, 3));
    e.replace_with_pill(0..1, "file:1", "@f");
    assert_eq!(e.text, "@f b");
    assert!(!e.has_extra_carets(), "a pill replaces one range");
}

#[test]
fn a_two_byte_replacement_under_two_carets_still_inserts_and_pastes() {
    // Two carets on a seven-byte document, then the app replaces `text` with "é".
    let mut e = TextEdit::new("one\ntwo");
    e.set_caret(0);
    assert!(e.add_caret(7));
    e.text = "é".into();
    e.insert("y");
    assert_eq!(e.text, "yéy");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(4)]);

    let mut e = TextEdit::new("one\ntwo");
    e.set_caret(0);
    assert!(e.add_caret(7));
    e.text = "é".into();
    e.paste("z");
    assert_eq!(e.text, "zéz");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(4)]);
    for c in e.carets() {
        assert!(c.anchor <= e.text.len() && e.text.is_char_boundary(c.anchor), "caret {c:?} in {:?}", e.text);
        assert!(c.focus <= e.text.len() && e.text.is_char_boundary(c.focus), "caret {c:?} in {:?}", e.text);
    }
}

#[test]
fn snapshot_and_set_primary_with_saved_carets_restores_crossed_caret_and_affinity() {
    let mut e = TextEdit::new("alpha beta gamma");
    e.set_caret(2);
    e.affinity = Affinity::Upstream;
    assert!(e.add_caret(8));

    let base = e.snapshot_carets();
    // Adding a new primary caret at 13 keeps prior carets as secondary, preserving affinity.
    e.set_primary_with_saved_carets(13, 13, Affinity::Downstream, &base);
    assert_eq!(e.carets(), vec![Caret::caret(13), Caret::caret(2), Caret::caret(8)]);
    let sec: Vec<_> = e.secondary_carets().collect();
    assert_eq!(sec[0], (2, 2, Affinity::Upstream));
    assert_eq!(sec[1], (8, 8, Affinity::Downstream));

    // Extending the new primary backward across caret 8 merges caret 8 into (13, 6).
    e.set_primary_with_saved_carets(13, 6, Affinity::Downstream, &base);
    assert_eq!(e.carets(), vec![Caret::selection(13, 6), Caret::caret(2)]);

    // Dragging forward back off caret 8 restores caret 8 losslessly from `base`.
    e.set_primary_with_saved_carets(13, 10, Affinity::Downstream, &base);
    assert_eq!(e.carets(), vec![Caret::selection(13, 10), Caret::caret(2), Caret::caret(8)]);
    let sec_after: Vec<_> = e.secondary_carets().collect();
    assert_eq!(sec_after[0], (2, 2, Affinity::Upstream));

    // Secure fields ignore secondary carets even if passed in `base`.
    let mut sec_edit = TextEdit::new("secret password").secure();
    sec_edit.set_caret(1);
    let sec_base = sec_edit.snapshot_carets();
    sec_edit.set_primary_with_saved_carets(6, 6, Affinity::Downstream, &sec_base);
    assert_eq!(sec_edit.carets(), vec![Caret::caret(6)]);
    assert!(!sec_edit.has_extra_carets());
}

#[test]
fn remove_collapsed_caret_at_toggles_secondary_and_promotes_last_secondary_on_primary_removal() {
    let mut e = TextEdit::new("one two three four");
    e.set_caret(0);
    assert!(e.add_caret(4));
    assert!(e.add_caret(8));
    let base = e.snapshot_carets();
    e.set_primary_with_saved_carets(14, 14, Affinity::Downstream, &base);
    // Primary is 14; secondary in document order is [0, 4, 8].
    assert_eq!(
        e.carets(),
        vec![Caret::caret(14), Caret::caret(0), Caret::caret(4), Caret::caret(8)]
    );

    // Toggle off a secondary caret.
    assert!(e.remove_collapsed_caret_at(4));
    assert_eq!(e.carets(), vec![Caret::caret(14), Caret::caret(0), Caret::caret(8)]);

    // Toggle off primary -> promotes last remaining secondary caret (8) to primary.
    assert!(e.remove_collapsed_caret_at(14));
    assert_eq!(e.carets(), vec![Caret::caret(8), Caret::caret(0)]);

    // Toggle off primary again -> promotes 0 to primary (single caret left).
    assert!(e.remove_collapsed_caret_at(8));
    assert_eq!(e.carets(), vec![Caret::caret(0)]);
    assert!(!e.has_extra_carets());

    // Final remaining caret is never removed so >= 1 caret always remains.
    assert!(!e.remove_collapsed_caret_at(0));
    assert_eq!(e.carets(), vec![Caret::caret(0)]);

    // A non-empty selection is not treated as a collapsed caret for toggle removal.
    e.set_selection(0, 3);
    assert!(e.add_caret(8));
    assert!(!e.remove_collapsed_caret_at(3));
    assert!(!e.remove_collapsed_caret_at(0));
    assert_eq!(e.carets(), vec![Caret::selection(0, 3), Caret::caret(8)]);
}

#[test]
fn set_primary_with_saved_carets_snaps_collapsed_caret_off_horizontal_rules() {
    let mut e = TextEdit::new("above").rich();
    e.set_caret(5);
    e.insert_rule();
    e.insert("below");
    assert_eq!(e.text, "above\n\nbelow");
    assert!(e.on_rule(6), "line 1 (byte 6) is a horizontal rule");

    // Moving forward from byte 0 onto the rule line snaps forward to byte 7 ("below").
    e.set_caret(0);
    let base = e.snapshot_carets();
    e.set_primary_with_saved_carets(6, 6, Affinity::Downstream, &base);
    assert!(!e.on_rule(e.focus), "collapsed additive caret must not stay on a rule line");
    assert_eq!(e.carets(), vec![Caret::caret(7), Caret::caret(0)]);

    // Moving backward from byte 12 onto the rule line snaps backward to byte 5 (end of "above").
    e.set_caret(12);
    let base = e.snapshot_carets();
    e.set_primary_with_saved_carets(6, 6, Affinity::Downstream, &base);
    assert!(!e.on_rule(e.focus), "collapsed additive caret must not stay on a rule line");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(12)]);

    // A non-empty selection may still span across the rule line.
    e.set_caret(0);
    let base = e.snapshot_carets();
    e.set_primary_with_saved_carets(2, 9, Affinity::Downstream, &base);
    assert_eq!(e.carets(), vec![Caret::selection(2, 9), Caret::caret(0)]);
}

#[test]
fn saved_caret_accessors_return_anchor_focus_and_caret() {
    let mut e = TextEdit::new("alpha beta gamma");
    e.set_selection(5, 0);
    assert!(e.add_caret(7));
    assert!(e.add_selection(11, 16));

    let saved = e.snapshot_carets();
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[0].anchor(), 5);
    assert_eq!(saved[0].focus(), 0);
    assert_eq!(saved[0].as_caret(), Caret::selection(5, 0));

    assert_eq!(saved[1].anchor(), 7);
    assert_eq!(saved[1].focus(), 7);
    assert_eq!(saved[1].as_caret(), Caret::caret(7));

    assert_eq!(saved[2].anchor(), 11);
    assert_eq!(saved[2].focus(), 16);
    assert_eq!(saved[2].as_caret(), Caret::selection(11, 16));

    let as_carets: Vec<Caret> = saved.iter().map(SavedCaret::as_caret).collect();
    assert_eq!(as_carets, e.carets());
}

#[test]
fn restore_carets_empty_slice_is_noop() {
    let mut e = TextEdit::new("alpha\nbeta\ngamma");
    e.set_caret(3);
    e.column = Column::Kept(42.0);
    e.affinity = Affinity::Upstream;
    assert!(e.add_caret(8));
    e.secondary[0].column = Column::Kept(18.5);
    e.secondary[0].affinity = Affinity::Upstream;

    e.restore_carets(&[]);
    assert_eq!(e.carets(), vec![Caret::caret(3), Caret::caret(8)]);
    assert_eq!(e.column, Column::Kept(42.0));
    assert_eq!(e.affinity, Affinity::Upstream);
    assert_eq!(e.secondary[0].column, Column::Kept(18.5));
    assert_eq!(e.secondary[0].affinity, Affinity::Upstream);

    let mut sec = TextEdit::new("secret").secure();
    sec.set_selection(1, 4);
    sec.restore_carets(&[]);
    assert_eq!(sec.carets(), vec![Caret::selection(1, 4)]);
}

#[test]
fn restore_carets_round_trips_single_and_multi_caret_column_and_affinity() {
    let mut e = TextEdit::new("alpha\nbeta\ngamma");

    // Single-caret round-trip preserves preferred vertical column and bidi affinity.
    e.set_caret(3);
    e.column = Column::Kept(24.5);
    e.affinity = Affinity::Upstream;
    let single = e.snapshot_carets();

    e.set_selection(6, 10);
    assert!(e.add_caret(12));
    e.restore_carets(&single);
    assert_eq!(e.carets(), vec![Caret::caret(3)]);
    assert!(!e.has_extra_carets());
    assert_eq!(e.column, Column::Kept(24.5));
    assert_eq!(e.affinity, Affinity::Upstream);

    // Multi-caret round-trip preserves primary + secondary offsets, columns, and affinities.
    e.set_caret(2);
    e.column = Column::Kept(16.0);
    e.affinity = Affinity::Upstream;
    assert!(e.add_caret(8));
    assert!(e.add_selection(16, 11));
    e.secondary[0].column = Column::Kept(32.0);
    e.secondary[0].affinity = Affinity::Upstream;
    e.secondary[1].column = Column::Kept(64.0);
    let multi = e.snapshot_carets();

    e.set_caret(0);
    e.column = Column::Free;
    e.affinity = Affinity::Downstream;
    e.restore_carets(&multi);
    assert_eq!(
        e.carets(),
        vec![Caret::caret(2), Caret::caret(8), Caret::selection(16, 11)]
    );
    assert_eq!(e.column, Column::Kept(16.0));
    assert_eq!(e.affinity, Affinity::Upstream);
    assert_eq!(e.secondary.len(), 2);
    assert_eq!(e.secondary[0].column, Column::Kept(32.0));
    assert_eq!(e.secondary[0].affinity, Affinity::Upstream);
    assert_eq!(e.secondary[1].column, Column::Kept(64.0));
    assert_eq!(e.snapshot_carets(), multi);
}

#[test]
fn restore_carets_preserves_non_collapsed_primary_upstream_affinity() {
    let mut e = TextEdit::new("alpha beta gamma");

    // Single non-collapsed primary selection with Upstream affinity (e.g. wrapped line end).
    e.set_selection(0, 6);
    e.column = Column::Kept(48.0);
    e.affinity = Affinity::Upstream;
    let single = e.snapshot_carets();

    e.set_caret(0);
    assert_eq!(e.affinity, Affinity::Downstream);
    e.restore_carets(&single);
    assert_eq!(e.carets(), vec![Caret::selection(0, 6)]);
    assert_eq!(e.column, Column::Kept(48.0));
    assert_eq!(e.affinity, Affinity::Upstream);
    assert_eq!(e.snapshot_carets(), single);

    // Multi-caret snapshot with a non-collapsed primary selection and secondary selection.
    assert!(e.add_selection(11, 16));
    e.secondary[0].affinity = Affinity::Upstream;
    let multi = e.snapshot_carets();

    e.set_caret(2);
    e.restore_carets(&multi);
    assert_eq!(e.carets(), vec![Caret::selection(0, 6), Caret::selection(11, 16)]);
    assert_eq!(e.column, Column::Kept(48.0));
    assert_eq!(e.affinity, Affinity::Upstream);
    assert_eq!(e.secondary[0].affinity, Affinity::Upstream);
    assert_eq!(e.snapshot_carets(), multi);
}

#[test]
fn restore_carets_on_secure_field_collapses_to_primary_only() {
    let mut plain = TextEdit::new("0123456789abcdef");
    plain.set_selection(1, 5);
    assert!(plain.add_caret(9));
    let multi = plain.snapshot_carets();

    let mut sec = TextEdit::new("super secret").secure();
    sec.set_caret(0);
    sec.restore_carets(&multi);
    assert_eq!(sec.carets(), vec![Caret::selection(1, 5)]);
    assert!(!sec.has_extra_carets());
    assert_eq!(sec.column, Column::Free);
    assert_eq!(sec.affinity, Affinity::Downstream);

    // Stale primary offsets past the end of a shorter secure field clamp safely.
    let mut short_sec = TextEdit::new("ab").secure();
    short_sec.restore_carets(&multi);
    assert_eq!(short_sec.carets(), vec![Caret::selection(1, 2)]);
    assert!(!short_sec.has_extra_carets());
}

#[test]
fn restore_carets_clamps_stale_offsets_snaps_utf8_and_rules() {
    // Stale offsets after text shrink clamp to the new length and merge collisions.
    let mut e = TextEdit::new("0123456789abcdef");
    e.set_selection(2, 12);
    assert!(e.add_caret(14));
    assert!(e.add_caret(16));
    let saved = e.snapshot_carets();

    e.text = "01234".into();
    e.restore_carets(&saved);
    assert_eq!(e.carets(), vec![Caret::selection(2, 5)]);
    assert!(!e.has_extra_carets());

    // Two secondary carets past EOF collapse into one secondary caret at EOF.
    let mut e2 = TextEdit::new("0123456789abcdef");
    e2.set_caret(0);
    assert!(e2.add_caret(14));
    assert!(e2.add_caret(16));
    let saved2 = e2.snapshot_carets();

    e2.text = "01234".into();
    e2.restore_carets(&saved2);
    assert_eq!(e2.carets(), vec![Caret::caret(0), Caret::caret(5)]);

    // Mid-UTF-8 offsets from ASCII text snap to char boundaries without panicking.
    let mut ascii = TextEdit::new("01234567");
    ascii.set_caret(1);
    assert!(ascii.add_selection(5, 7));
    let saved_utf8 = ascii.snapshot_carets();

    // 'é' is 0..2, '🦀' is 2..6, '!' is 6..7.
    let mut utf8 = TextEdit::new("é🦀!");
    utf8.restore_carets(&saved_utf8);
    assert_eq!(utf8.carets(), vec![Caret::caret(0), Caret::selection(2, 7)]);
    for c in utf8.carets() {
        assert!(c.anchor <= utf8.text.len() && utf8.text.is_char_boundary(c.anchor));
        assert!(c.focus <= utf8.text.len() && utf8.text.is_char_boundary(c.focus));
    }

    // Restoring a collapsed caret onto a horizontal rule line snaps it off the rule.
    let mut rich = TextEdit::new("above").rich();
    rich.set_caret(5);
    rich.insert_rule();
    rich.insert("below");
    assert_eq!(rich.text, "above\n\nbelow");
    assert!(rich.on_rule(6));

    let mut plain = TextEdit::new("above\n\nbelow");
    plain.set_caret(6);
    assert!(plain.add_caret(0));
    let saved_on_rule = plain.snapshot_carets();

    rich.set_caret(0);
    rich.restore_carets(&saved_on_rule);
    assert!(!rich.on_rule(rich.focus));
    assert_eq!(rich.carets(), vec![Caret::caret(7), Caret::caret(0)]);
}

#[test]
fn macos_ctrl_k_multi_caret_plain_eol_and_utf8_round_trips_undo_redo() {
    let mut e = TextEdit::new("alpha one\nbeta two\ngamma three");
    e.set_caret(5); // "alpha| one"
    assert!(e.add_caret(14)); // "beta| two"
    assert!(e.add_caret(24)); // "gamma| three"

    // First Ctrl+K kills to end of each line in one atomic undo step.
    e.key_in_on(&ctrl('k'), None, KeyPlatform::Mac);
    assert_eq!(e.text, "alpha\nbeta\ngamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(10), Caret::caret(16)]);

    // Second Ctrl+K at EOL kills each line break atomically without disturbing EOF caret.
    e.key_in_on(&ctrl('k'), None, KeyPlatform::Mac);
    assert_eq!(e.text, "alphabetagamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(9), Caret::caret(14)]);

    e.undo();
    assert_eq!(e.text, "alpha\nbeta\ngamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(10), Caret::caret(16)]);

    e.undo();
    assert_eq!(e.text, "alpha one\nbeta two\ngamma three");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(14), Caret::caret(24)]);

    e.redo();
    assert_eq!(e.text, "alpha\nbeta\ngamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(10), Caret::caret(16)]);

    e.redo();
    assert_eq!(e.text, "alphabetagamma");
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(9), Caret::caret(14)]);

    // Multibyte UTF-8 text preserves valid char boundaries in primary and secondary carets.
    let mut u = TextEdit::new("héllo world\nfóo bar");
    let first = "hé".len(); // 3
    let second = "héllo world\nfó".len(); // 16
    u.set_caret(first);
    assert!(u.add_caret(second));

    u.key_in_on(&ctrl('k'), None, KeyPlatform::Mac);
    assert_eq!(u.text, "hé\nfó");
    assert_eq!(u.carets(), vec![Caret::caret(3), Caret::caret(7)]);
    for c in u.carets() {
        assert!(c.anchor <= u.text.len() && u.text.is_char_boundary(c.anchor));
        assert!(c.focus <= u.text.len() && u.text.is_char_boundary(c.focus));
    }
    for s in &u.secondary {
        assert!(s.anchor <= u.text.len() && u.text.is_char_boundary(s.anchor));
        assert!(s.focus <= u.text.len() && u.text.is_char_boundary(s.focus));
    }

    u.undo();
    assert_eq!(u.text, "héllo world\nfóo bar");
    assert_eq!(u.carets(), vec![Caret::caret(first), Caret::caret(second)]);

    u.redo();
    assert_eq!(u.text, "hé\nfó");
    assert_eq!(u.carets(), vec![Caret::caret(3), Caret::caret(7)]);
}

#[test]
fn code_block_tab_and_insert_tab_multi_caret_collapsed_and_selected_undo_redo() {
    // Collapsed carets in a multiline code block insert tabs atomically on Key::Tab.
    let mut e = TextEdit::from_parts("foo\nbar\nbaz", vec![], vec![Block::Code; 3]);
    e.set_caret(0);
    assert!(e.add_caret(4));
    assert!(e.add_caret(8));

    e.key(&key(Key::Tab), None);
    assert_eq!(e.text, "\tfoo\n\tbar\n\tbaz");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(6), Caret::caret(11)]);

    e.undo();
    assert_eq!(e.text, "foo\nbar\nbaz");
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(4), Caret::caret(8)]);

    e.redo();
    assert_eq!(e.text, "\tfoo\n\tbar\n\tbaz");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(6), Caret::caret(11)]);

    // Non-empty selections replace all ranges with tabs via Key::Tab and EditCmd::InsertTab.
    let mut sel_key = TextEdit::from_parts("aa_x\nbb_y", vec![], vec![Block::Code; 2]);
    sel_key.set_selection(2, 4);
    assert!(sel_key.add_selection(7, 9));

    sel_key.key(&key(Key::Tab), None);
    assert_eq!(sel_key.text, "aa\t\nbb\t");
    assert_eq!(sel_key.carets(), vec![Caret::caret(3), Caret::caret(7)]);

    sel_key.undo();
    assert_eq!(sel_key.text, "aa_x\nbb_y");
    assert_eq!(sel_key.carets(), vec![Caret::selection(2, 4), Caret::selection(7, 9)]);

    sel_key.redo();
    assert_eq!(sel_key.text, "aa\t\nbb\t");
    assert_eq!(sel_key.carets(), vec![Caret::caret(3), Caret::caret(7)]);

    let mut sel_cmd = TextEdit::from_parts("aa_x\nbb_y", vec![], vec![Block::Code; 2]);
    sel_cmd.set_selection(2, 4);
    assert!(sel_cmd.add_selection(7, 9));

    sel_cmd.apply_command(EditCmd::InsertTab, None, false, None, 10);
    assert_eq!(sel_cmd.text, "aa\t\nbb\t");
    assert_eq!(sel_cmd.carets(), vec![Caret::caret(3), Caret::caret(7)]);

    sel_cmd.undo();
    assert_eq!(sel_cmd.text, "aa_x\nbb_y");
    assert_eq!(sel_cmd.carets(), vec![Caret::selection(2, 4), Caret::selection(7, 9)]);

    sel_cmd.redo();
    assert_eq!(sel_cmd.text, "aa\t\nbb\t");
    assert_eq!(sel_cmd.carets(), vec![Caret::caret(3), Caret::caret(7)]);
}
