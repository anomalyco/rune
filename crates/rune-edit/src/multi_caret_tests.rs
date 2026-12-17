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

fn assert_no_mid_crlf(e: &TextEdit) {
    let b = e.text.as_bytes();
    for pos in e.carets().into_iter().flat_map(|c| [c.anchor, c.focus]) {
        assert!(pos <= b.len() && e.text.is_char_boundary(pos), "bad caret {pos}");
        assert!(!(pos > 0 && b.get(pos - 1) == Some(&b'\r') && b.get(pos) == Some(&b'\n')), "split CRLF at {pos}");
    }
}

#[test]
fn add_caret_above_below_and_multi_ctrl_k_never_split_crlf() {
    // "abcd"=0..4, "\r\n"=4..6, "ef"=6..8, "\r\n"=8..10, ""=10..10, "\r\n"=10..12, "ghi"=12..15.
    let mut e = TextEdit::new("abcd\r\nef\r\n\r\nghi");
    e.set_caret(4);
    assert!(e.add_caret_below(None));
    assert!(e.add_caret_below(None));
    assert!(e.add_caret_below(None));
    assert!(!e.add_caret_below(None));
    assert_eq!(e.carets(), vec![Caret::caret(4), Caret::caret(8), Caret::caret(10), Caret::caret(12)]);
    assert_no_mid_crlf(&e);

    // Stepping up from a longer line clamps before `\r\n`, and mid-CRLF carets snap before `\r`.
    // "abcd"=0..4, "\r\n"=4..6, "ef"=6..8, "\r\n"=8..10, "ghi"=10..13.
    let mut up = TextEdit::new("abcd\r\nef\r\nghi");
    up.set_caret(13);
    assert!(up.add_caret_above(None));
    assert!(up.add_caret_above(None));
    assert_eq!(up.carets(), vec![Caret::caret(13), Caret::caret(2), Caret::caret(8)]);
    assert_no_mid_crlf(&up);

    let mut mid_down = TextEdit::new("abcd\r\nef\r\nghi");
    mid_down.set_caret(5);
    assert!(mid_down.add_caret_below(None));
    assert_eq!(mid_down.carets(), vec![Caret::caret(5), Caret::caret(8)]);

    let mut mid_up = TextEdit::new("abcd\r\nef\r\nghi");
    mid_up.set_caret(9);
    assert!(mid_up.add_caret_above(None));
    assert_eq!(mid_up.carets(), vec![Caret::caret(9), Caret::caret(2)]);

    // Multi-byte UTF-8 and lone trailing `\r` on CRLF lines.
    // "ééé"=0..6, "\r\n"=6..8, "a"=8..9, "\r\n"=9..11.
    let mut utf8 = TextEdit::new("ééé\r\na\r\n");
    utf8.set_caret(6);
    assert!(utf8.add_caret_below(None));
    assert_eq!(utf8.carets(), vec![Caret::caret(6), Caret::caret(9)]);
    assert_no_mid_crlf(&utf8);

    // Two-step Ctrl+K on CRLF: first strips line text before `\r\n`, second deletes `\r\n` whole.
    // "ab1"=0..3, "\r\n"=3..5, "cd2"=5..8, "\r\n"=8..10, "ef3"=10..13.
    let mut k = TextEdit::new("ab1\r\ncd2\r\nef3");
    k.set_carets(Caret::caret(2), [Caret::caret(7), Caret::caret(12)]);
    k.key_in_on(&ctrl('k'), None, KeyPlatform::Mac);
    assert_eq!(k.text, "ab\r\ncd\r\nef");
    assert_eq!(k.carets(), vec![Caret::caret(2), Caret::caret(6), Caret::caret(10)]);
    assert_no_mid_crlf(&k);
    k.key_in_on(&ctrl('k'), None, KeyPlatform::Mac);
    assert_eq!(k.text, "abcdef");
    assert_eq!(k.carets(), vec![Caret::caret(2), Caret::caret(4), Caret::caret(6)]);
    k.undo();
    assert_eq!(k.text, "ab\r\ncd\r\nef");
    assert_eq!(k.carets(), vec![Caret::caret(2), Caret::caret(6), Caret::caret(10)]);
    k.undo();
    assert_eq!(k.text, "ab1\r\ncd2\r\nef3");
    k.redo();
    k.redo();
    assert_eq!(k.text, "abcdef");

    // Collapsed mid-CRLF carets (including overlapping `2` and `3`) delete `\r\n` atomically.
    // "ab"=0..2, "\r\n"=2..4, "cd"=4..6, "\r\n"=6..8, "ef"=8..10.
    for cmd_kind in [None, Some(EditCmd::DeleteToEndOfLine), Some(EditCmd::DeleteToEndOfParagraph)] {
        let mut m = TextEdit::new("ab\r\ncd\r\nef");
        m.set_carets(Caret::caret(2), [Caret::caret(3), Caret::caret(7)]);
        match cmd_kind {
            None => { m.key_in_on(&ctrl('k'), None, KeyPlatform::Mac); }
            Some(c) => { m.apply_command(c, None, false, None, 10); }
        }
        assert_eq!(m.text, "abcdef", "cmd={cmd_kind:?}");
        assert_eq!(m.carets(), vec![Caret::caret(2), Caret::caret(4)], "cmd={cmd_kind:?}");
        assert_no_mid_crlf(&m);
    }

    // Non-collapsed mid-CRLF selection (`1..2` or `2..3` in "a\r\nb") widens to remove `\r\n` whole.
    for cmd_kind in [None, Some(EditCmd::DeleteToEndOfLine), Some(EditCmd::DeleteToEndOfParagraph)] {
        let mut s = TextEdit::new("a\r\nb");
        s.set_carets(Caret::selection(1, 2), [Caret::caret(4)]);
        match cmd_kind {
            None => { s.key_in_on(&ctrl('k'), None, KeyPlatform::Mac); }
            Some(c) => { s.apply_command(c, None, false, None, 10); }
        }
        assert_eq!((s.text.as_str(), s.carets()), ("ab", vec![Caret::caret(1), Caret::caret(2)]));
    }
    let mut bs = TextEdit::new("a\r\nb");
    bs.set_carets(Caret::selection(2, 3), [Caret::caret(0)]);
    bs.key(&key(Key::Backspace), None);
    assert_eq!((bs.text.as_str(), bs.carets()), ("ab", vec![Caret::caret(1), Caret::caret(0)]));
}

fn check_multi_parity(base: TextEdit, ops: Vec<(usize, bool, (usize, usize), String)>, soft: bool, label: &str) {
    let (mut actual, mut expected) = (base.clone(), base);
    actual.apply_multi_replace(ops.clone(), EditKind::Other, None, soft, EditOrigin::Programmatic);
    expected.sync_invariants();
    let mut edits = ops;
    for (_, _, r, _) in &mut edits {
        let a = TextEdit::clamp_char_boundary(&expected.text, r.0.min(r.1));
        let b = TextEdit::clamp_char_boundary(&expected.text, r.1.max(r.0));
        *r = expected.cover_pills(a, b);
    }
    edits.sort_unstable_by_key(|&(i, p, (a, b), _)| (a, b, !p, i));
    let mut merged: Vec<(bool, (usize, usize), String)> = Vec::with_capacity(edits.len());
    for (_, p, (a, b), s) in edits {
        if let Some(prev) = merged.last_mut() && ranges_overlap(prev.1, (a, b)) {
            prev.0 |= p;
            prev.1 = (prev.1.0.min(a), prev.1.1.max(b));
            if prev.2.is_empty() && !s.is_empty() { prev.2 = s; }
            continue;
        }
        merged.push((p, (a, b), s));
    }
    expected.break_history_group();
    let before = expected.snapshot();
    expected.typing = Typing::Inherited;
    let (mut new_pos, mut delta, mut shifts) = (Vec::new(), 0isize, Vec::new());
    for &(p, (a, b), ref s) in &merged {
        let pos = (a as isize + delta + s.len() as isize).max(0) as usize;
        new_pos.push((p, pos));
        delta += s.len() as isize - (b - a) as isize;
    }
    for &(_, (a, b), ref s) in merged.iter().rev() {
        let ins = if s.is_empty() { Vec::new() } else { expected.replacement_marks(a, b) };
        expected.apply_text_and_attr_replace((a, b), s, &ins, None, soft);
        shifts.push(crate::display_map::TransformShift { at: a, del: b - a, ins: s.len() });
    }
    expected.secondary.clear();
    let mut primary_set = false;
    for (p, pos) in new_pos {
        if p && !primary_set { (expected.anchor, expected.focus, primary_set) = (pos, pos, true); }
        else { expected.secondary.push(SecondaryCaret::new(pos, pos)); }
    }
    (expected.column, expected.affinity) = (Column::Free, Affinity::Downstream);
    expected.sync_invariants();
    expected.mark_edited();
    expected.record_change_with_shifts(before, EditKind::Other, &shifts);

    for phase in ["after", "undo", "redo"] {
        if phase == "undo" { actual.undo(); expected.undo(); }
        if phase == "redo" { actual.redo(); expected.redo(); }
        assert_eq!((&actual.text, actual.carets(), actual.marks()), (&expected.text, expected.carets(), expected.marks()), "{label}/{phase}");
        assert_eq!((actual.blocks(), actual.soft_breaks(), actual.concealed(), actual.replacements()), (expected.blocks(), expected.soft_breaks(), expected.concealed(), expected.replacements()), "{label}/{phase}");
    }
}

#[test]
fn large_25k_line_multi_caret_splice_and_wrapped_occurrences_match_reference() {
    use std::fmt::Write;

    // 1. Rich parity vs sequential reverse replacement: UTF-8, adjacent links, pill, code, heading,
    //    concealed ranges, replacements, abutting selections, and newline mark stripping.
    let src = "H1\nabé cd ef\nlet x = 1;\n@p foo bar\nxy zw";
    let (l1, l2, l3, l4) = (src.find("abé").unwrap(), src.find("let").unwrap(), src.find("@p").unwrap(), src.find("xy").unwrap());
    let link_mid = l1 + "abé ".len();
    let marks = vec![
        MarkRange::new(l1..l1 + "abé cd".len(), Mark::Bold),
        MarkRange::new(l1 + 2..l1 + "abé cd ef".len(), Mark::Italic),
        MarkRange::new(l1..link_mid, Mark::Link("https://a.example".into())),
        MarkRange::new(link_mid..link_mid + 3, Mark::Link("https://b.example".into())),
        MarkRange::new(l3..l3 + 2, Mark::Pill("p:1".into())),
    ];
    let blocks = vec![Block::Heading(1), Block::Paragraph, Block::Code, Block::Paragraph, Block::Paragraph];
    let mut base = TextEdit::from_parts(src, marks, blocks);
    base.set_concealed([l3 + 7..l3 + 10]);
    base.set_replacements([(l4..l4 + 2, "R")]);
    let ops = vec![
        (0, true, (1, 1), "!".into()),
        (1, false, (link_mid - 1, link_mid), "Q".into()),
        (2, false, (link_mid, link_mid + 2), "🦀".into()),
        (3, false, (l2 + 4, l2 + 5), "y".into()),
        (4, false, (l3 + 1, l3 + 4), "".into()),
        (5, false, (l4 + 3, l4 + 5), "ZZ".into()),
    ];
    check_multi_parity(base, ops, false, "rich-mixed");

    // Pure newline insertion at trailing edge of Bold when a later Code line absorbs the next Bold.
    for soft in [false, true] {
        let mut nl_base = TextEdit::from_parts(
            "ab\ncd\nef",
            vec![MarkRange::new(0..2, Mark::Bold), MarkRange::new(6..8, Mark::Bold)],
            vec![Block::Paragraph, Block::Code, Block::Paragraph],
        );
        nl_base.soft_breaks = SharedSlice::from_vec(vec![2]);
        let nl_ops = vec![(0, true, (2, 2), "\n".into()), (1, false, (5, 6), String::new())];
        check_multi_parity(nl_base, nl_ops, soft, if soft { "nl-strip-soft" } else { "nl-strip" });
    }

    // Cascading `takes_line_b` across adjacent newline deletions with soft breaks.
    let mut cas = TextEdit::from_parts("\n\nend", vec![], vec![Block::Paragraph, Block::Heading(2), Block::Code]);
    cas.soft_breaks = SharedSlice::from_vec(vec![1, 2]);
    check_multi_parity(cas, vec![(0, true, (0, 1), String::new()), (1, false, (1, 2), String::new())], false, "cascade");

    // Transient Code/Heading merge strips marks during intermediate reverse steps (even same-len).
    for rep in ["", " "] {
        let code_mid = TextEdit::from_parts("a\nb\nc", vec![MarkRange::new(4..5, Mark::Bold)], vec![Block::Paragraph, Block::Code, Block::Paragraph]);
        check_multi_parity(code_mid, vec![(0, true, (1, 2), rep.into()), (1, false, (3, 4), rep.into())], false, "transient-code");
    }
    let h_mid = TextEdit::from_parts("a\nb\nc", vec![MarkRange::new(4..5, Mark::Bold), MarkRange::new(4..5, Mark::Italic)], vec![Block::Paragraph, Block::Heading(1), Block::Paragraph]);
    check_multi_parity(h_mid, vec![(0, true, (1, 2), String::new()), (1, false, (3, 4), String::new())], false, "transient-heading");

    // 2. Single mutating span preserves `last_edit`; zero mutating spans skip `content_revision`.
    let mut single = TextEdit::new("foo bar foo");
    let (rev0, h0) = (single.content_revision(), single.text_fingerprint().1);
    single.apply_multi_replace(
        vec![(0, true, (0, 3), "foo".into()), (1, false, (8, 11), "foo".into())],
        EditKind::Other, None, false, EditOrigin::Programmatic,
    );
    assert_eq!(single.content_revision(), rev0);
    single.apply_multi_replace(
        vec![(0, true, (0, 3), "foo".into()), (1, false, (8, 11), "baz".into())],
        EditKind::Other, None, false, EditOrigin::Programmatic,
    );
    assert_eq!(single.content_revision(), rev0 + 1);
    assert_eq!(
        single.last_edit(),
        Some(LastEdit { prev_rev: rev0, new_rev: rev0 + 1, prev_hash: h0, new_hash: single.text_fingerprint().1, at: 8, removed: 3, inserted: 3 })
    );

    // 3. `undo_group` rebases concealed and replacement ranges across multi-caret shifts.
    let mut grp = TextEdit::new("aa_cc_bb_rr_dd");
    grp.set_concealed([3..5]);
    grp.set_replacements([(9..11, "RR")]);
    grp.undo_group(|e| {
        e.set_carets(Caret::caret(0), [Caret::caret(6), Caret::caret(14)]);
        e.insert("12");
        e.set_caret(0);
        e.insert("!");
    });
    assert_eq!(grp.text, "!12aa_cc_12bb_rr_dd12");
    assert_eq!(grp.concealed(), &[6..8]);
    assert_eq!(grp.replacements(), &[(14..16, "RR".to_owned())]);
    grp.undo();
    assert_eq!((grp.text.as_str(), grp.concealed()), ("aa_cc_bb_rr_dd", &[3..5][..]));
    assert_eq!(grp.replacements(), &[(9..11, "RR".to_owned())]);
    grp.redo();
    assert_eq!(grp.concealed(), &[6..8]);
    assert_eq!(grp.replacements(), &[(14..16, "RR".to_owned())]);

    // 4. Gap-based `add_next_occurrence` rejects matches touching collapsed carets (incl. UTF-8).
    let mut touch = TextEdit::new("foo bar foo");
    touch.set_carets(Caret::selection(0, 3), [Caret::caret(8)]);
    assert!(!touch.add_next_occurrence());
    touch.set_carets(Caret::selection(0, 3), [Caret::caret(11)]);
    assert!(!touch.add_next_occurrence());
    let mut utf_gap = TextEdit::new("éfoo foo");
    utf_gap.set_carets(Caret::selection(6, 9), [Caret::caret(0)]);
    assert!(utf_gap.add_next_occurrence());
    assert_eq!(utf_gap.carets(), vec![Caret::selection(6, 9), Caret::caret(0), Caret::selection(2, 5)]);
    let mut phase = TextEdit::new("aaaaaa");
    phase.set_carets(Caret::selection(0, 2), [Caret::caret(3)]);
    assert!(!phase.add_next_occurrence());
    let mut self_ov = TextEdit::new("ababa xaba");
    self_ov.set_carets(Caret::selection(7, 10), [Caret::caret(0)]);
    assert!(!self_ov.add_next_occurrence());

    // 5. 25,000-line plain & rich multi-caret splice with 1,000 wrapped occurrences.
    let mut big = String::with_capacity(25_000 * 11);
    let mut tok_ranges = Vec::with_capacity(1_000);
    for i in 0..25_000usize {
        if i > 0 { big.push('\n'); }
        write!(&mut big, "l{i:05} ").unwrap();
        if i % 25 == 0 {
            let ts = big.len();
            big.push_str("tok");
            tok_ranges.push((ts, big.len()));
        } else {
            big.push_str("---");
        }
    }
    assert_eq!(tok_ranges.len(), 1_000);

    let mut plain = TextEdit::new(big.clone());
    plain.set_selection(tok_ranges[500].0, tok_ranges[500].1);
    for _ in 0..999 { assert!(plain.add_next_occurrence()); }
    assert!(!plain.add_next_occurrence());
    let orig_carets = plain.carets();
    assert_eq!(orig_carets.len(), 1_000);
    let rev_before = plain.content_revision();
    plain.insert("TOKEN_é");
    assert_eq!(plain.content_revision(), rev_before + 1);
    assert!(plain.last_edit().is_none());
    assert!(!plain.text.contains("tok"));
    assert_eq!(plain.text.matches("TOKEN_é").count(), 1_000);
    plain.undo();
    assert_eq!((plain.text.as_str(), plain.carets()), (big.as_str(), orig_carets));
    plain.redo();
    assert_eq!(plain.text.matches("TOKEN_é").count(), 1_000);

    // Rich 25k-line splice with dense alternating runs, inline marks, and 1,000 newline inserts.
    let mut rich_blocks = vec![Block::Paragraph; 25_000];
    for (i, blk) in rich_blocks.iter_mut().enumerate() {
        if i % 2 == 1 { *blk = Block::Quote; }
    }
    rich_blocks[1] = Block::Heading(1);
    rich_blocks[12_501] = Block::Code;
    let rich_marks: Vec<MarkRange> = tok_ranges.iter().map(|&(s, e)| MarkRange::new(s..e, Mark::Bold)).collect();
    let mut rich = TextEdit::from_parts(big.clone(), rich_marks, rich_blocks);
    rich.set_carets(
        Caret::selection(tok_ranges[0].0, tok_ranges[0].1),
        tok_ranges[1..].iter().map(|&(s, e)| Caret::selection(s, e)),
    );
    rich.insert("X\nY");
    assert_eq!(rich.blocks().len(), 26_000);
    assert_eq!((rich.blocks()[2], rich.blocks()[4], rich.blocks()[13_002]), (Block::Heading(1), Block::Quote, Block::Code));
    assert_eq!(rich.marks().len(), 1_000);
    assert!(rich.marks().iter().all(|m| m.mark == Mark::Bold && &rich.text[m.range()] == "X\nY"));
    rich.undo();
    assert_eq!((rich.text.as_str(), rich.blocks().len(), rich.marks().len()), (big.as_str(), 25_000, 1_000));
    rich.redo();
    assert_eq!((rich.blocks().len(), rich.blocks()[13_002], rich.marks().len()), (26_000, Block::Code, 1_000));
}
