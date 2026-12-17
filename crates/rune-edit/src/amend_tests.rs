//! `TextEdit::amend_text`: shaping or filtering edited text without losing undo history,
//! coalesced typing runs, active IME composition, marks/blocks, or caret positions.

use super::*;

fn typed(e: &mut TextEdit, s: &str) {
    e.key(&KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }, None);
}

fn turkish_upper(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == 'i' {
            out.push('İ');
        } else {
            out.extend(c.to_uppercase());
        }
    }
    out
}

fn digits_and_dot(s: &str) -> String {
    let mut seen_dot = false;
    s.chars()
        .filter(|&c| {
            if c.is_ascii_digit() {
                true
            } else if c == '.' && !seen_dot {
                seen_dot = true;
                true
            } else {
                false
            }
        })
        .collect()
}

#[test]
fn typing_run_uppercased_coalesces_into_one_undo_step_without_lowercase_intermediates() {
    let mut e = TextEdit::new("");
    for s in ["a", "b", "c"] {
        typed(&mut e, s);
        let up = e.text.to_uppercase();
        e.amend_text(up);
    }
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("ABC", 3, 3));
    assert_eq!(e.history_len(), (1, 0), "typing run stays one undo step");

    let mut seen = vec![e.text.clone()];
    while e.history_len().0 > 0 {
        e.undo();
        seen.push(e.text.clone());
    }
    assert_eq!(seen, ["ABC", ""], "undo never exposes unshaped lowercase intermediates");
    assert_eq!((e.anchor, e.focus), (0, 0));

    e.redo();
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("ABC", 3, 3));
}

#[test]
fn typing_in_middle_and_multibyte_turkish_expansion_keep_caret_after_typed_char() {
    let mut e = TextEdit::new("");
    for s in ["a", "c"] {
        typed(&mut e, s);
        let up = turkish_upper(&e.text);
        e.amend_text(up);
    }
    e.set_caret(1);
    e.break_history_group();
    typed(&mut e, "i");
    let up = turkish_upper(&e.text);
    e.amend_text(up);

    // 'A' (1 byte) + 'İ' (2 bytes) + 'C' (1 byte) = 4 bytes; caret sits right after 'İ' at byte 3.
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("AİC", 3, 3));
    assert_eq!(e.history_len(), (2, 0));

    // Continue typing in the same run right after 'İ'.
    typed(&mut e, "b");
    let up = turkish_upper(&e.text);
    e.amend_text(up);
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("AİBC", 4, 4));
    assert_eq!(e.history_len(), (2, 0), "subsequent keystroke still coalesces into the run");

    e.undo();
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("AC", 1, 1));
    e.redo();
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("AİBC", 4, 4));

    // German 'ß' -> "SS" (1 char / 2 bytes -> 2 chars / 2 bytes).
    let mut g = TextEdit::new("A");
    typed(&mut g, "ß");
    let up = g.text.to_uppercase();
    g.amend_text(up);
    assert_eq!((g.text.as_str(), g.anchor, g.focus), ("ASS", 3, 3));
    g.undo();
    assert_eq!((g.text.as_str(), g.focus), ("A", 1));
}

#[test]
fn rejected_keystroke_removes_noop_step_and_closes_run() {
    // Rejecting the very first keystroke removes the step completely.
    let mut e = TextEdit::new("12");
    e.set_caret(1);
    typed(&mut e, "x");
    let filtered = digits_and_dot(&e.text);
    e.amend_text(filtered);
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("12", 1, 1));
    assert_eq!(e.history_len(), (0, 0), "rejected keystroke leaves no phantom undo step");

    // Rejecting a keystroke after an earlier committed step does not merge the next valid key
    // into the earlier step.
    let mut e = TextEdit::new("");
    typed(&mut e, "1");
    e.amend_text(digits_and_dot(&e.text));
    e.break_history_group();
    typed(&mut e, "x");
    e.amend_text(digits_and_dot(&e.text));
    assert_eq!((e.text.as_str(), e.focus, e.history_len()), ("1", 1, (1, 0)));
    typed(&mut e, "2");
    e.amend_text(digits_and_dot(&e.text));
    assert_eq!((e.text.as_str(), e.focus, e.history_len()), ("12", 2, (2, 0)));
    e.undo();
    assert_eq!(e.text, "1");
    e.undo();
    assert_eq!(e.text, "");
}

#[test]
fn rejected_keystroke_mid_typing_run_keeps_run_alive() {
    let mut e = TextEdit::new("");
    for s in ["1", "2", "a", ".", "b", "5"] {
        typed(&mut e, s);
        let filtered = digits_and_dot(&e.text);
        e.amend_text(filtered);
    }
    assert_eq!((e.text.as_str(), e.focus), ("12.5", 4));
    assert_eq!(e.history_len(), (1, 0), "valid keys around rejected keys coalesce into one step");
    e.undo();
    assert_eq!(e.text, "");
    e.redo();
    assert_eq!((e.text.as_str(), e.focus), ("12.5", 4));
}

#[test]
fn replacing_selection_with_char_that_shapes_back_leaves_no_noop_step() {
    let mut e = TextEdit::new("AXC");
    e.set_selection(1, 2);
    typed(&mut e, "x");
    let up = e.text.to_uppercase();
    e.amend_text(up);
    assert_eq!((e.text.as_str(), e.anchor, e.focus), ("AXC", 2, 2));
    assert_eq!(e.history_len(), (0, 0), "net unchanged document pops the empty undo step");
}

#[test]
fn backspace_then_retype_shaped_back_collapses_noop_step() {
    let mut e = TextEdit::new("A");
    e.key(&KeyEvent { key: Key::Backspace, mods: Mods::default() }, None);
    typed(&mut e, "a");
    let up = e.text.to_uppercase();
    e.amend_text(up);
    assert_eq!((e.text.as_str(), e.focus), ("A", 1));
    assert_eq!(e.history_len(), (0, 0));
}

#[test]
fn noop_amend_does_not_clear_redo_or_alter_state() {
    let mut e = TextEdit::new("");
    typed(&mut e, "a");
    e.amend_text("A");
    e.undo();
    assert_eq!((e.text.as_str(), e.history_len()), ("", (0, 1)));
    // Calling amend_text with identical text must leave redo intact.
    e.amend_text("");
    assert_eq!(e.history_len(), (0, 1));
    e.redo();
    assert_eq!(e.text, "A");
}

#[test]
fn amend_after_undo_or_empty_history_or_direct_mutation_records_own_step() {
    // 1. Empty history: records a step of its own.
    let mut e = TextEdit::new("abc");
    e.amend_text("ABC");
    assert_eq!((e.text.as_str(), e.history_len()), ("ABC", (1, 0)));
    e.undo();
    assert_eq!(e.text, "abc");
    e.redo();
    assert_eq!(e.text, "ABC");

    // 2. Right after undo (redo non-empty): never mutates an older undo step; pushes new step
    // and clears redo.
    let mut e = TextEdit::new("a");
    typed(&mut e, "b");
    e.break_history_group();
    typed(&mut e, "c");
    assert_eq!(e.history_len(), (2, 0));
    e.undo();
    assert_eq!((e.text.as_str(), e.history_len()), ("ab", (1, 1)));
    e.amend_text("AB");
    assert_eq!((e.text.as_str(), e.history_len()), ("AB", (2, 0)));
    e.undo();
    assert_eq!(e.text, "ab");
    e.undo();
    assert_eq!(e.text, "a");

    // 3. Direct mutation of public `text` invalidating history: drops stale history and records
    // the amend cleanly.
    let mut e = TextEdit::new("one");
    typed(&mut e, "!");
    e.text = "direct".into();
    e.focus = 6;
    e.anchor = 6;
    e.amend_text("DIRECT");
    assert_eq!((e.text.as_str(), e.history_len()), ("DIRECT", (1, 0)));
    e.undo();
    assert_eq!(e.text, "direct");
}

#[test]
fn caret_inside_before_and_after_diff_span_and_extra_carets_map_accurately() {
    // Caret strictly inside a multi-character diff span maps by character count from span start.
    let mut e = TextEdit::new("aiö");
    e.set_caret(2); // after "ai" (2 chars)
    e.amend_text("AİÖ");
    assert_eq!(e.focus, "Aİ".len(), "2 chars from span start lands right after 'İ'");

    // Caret strictly inside a shrinking span clamps to the new span's end.
    let mut e = TextEdit::new("abcdef");
    e.set_caret(5);
    e.amend_text("aXf");
    assert_eq!(e.focus, 2, "clamped to end of shrunk differing span before 'f'");

    // Caret before span stays unchanged; caret after span shifts by byte delta.
    let mut e = TextEdit::new("aib");
    e.set_caret(0);
    assert!(e.add_caret(3));
    e.amend_text("aİb");
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(4)]);

    // Multi-caret typing with Turkish 'i' -> 'İ' keeps all carets aligned and undoes in one step.
    let mut e = TextEdit::new("AB\nCD");
    e.set_caret(1);
    assert!(e.add_caret(4));
    typed(&mut e, "i");
    let up = turkish_upper(&e.text);
    e.amend_text(up);
    assert_eq!(e.text, "AİB\nCİD");
    assert_eq!(e.carets(), vec![Caret::caret("Aİ".len()), Caret::caret("AİB\nCİ".len())]);
    assert_eq!(e.history_len(), (1, 0));
    e.undo();
    assert_eq!(e.text, "AB\nCD");
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(4)]);
    e.redo();
    assert_eq!(e.text, "AİB\nCİD");
    assert_eq!(e.carets(), vec![Caret::caret("Aİ".len()), Caret::caret("AİB\nCİ".len())]);
}

#[test]
fn keeps_ime_composition_pristine_flag_and_secure_invariants() {
    // 1. Active IME composition survives amend_text intact.
    let mut e = TextEdit::new("a");
    e.ime(&Ime::Preedit("かん".into(), Some((0, 6)), vec![Clause::new(0..6).target()]));
    assert!(e.is_composing());
    e.amend_text("A");
    assert_eq!(e.text, "A");
    assert!(e.is_composing(), "composition keeps running across amend_text");
    assert_eq!(e.preedit(), Some(("かん", Some((0, 6)))));
    assert_eq!(e.preedit_clauses(), vec![Clause::new(0..6).target()]);

    // Committing IME text and shaping via amend_text folds into the commit's undo step.
    e.ime(&Ime::Commit("bi".into()));
    let up = turkish_upper(&e.text);
    e.amend_text(up);
    assert_eq!((e.text.as_str(), e.focus), ("ABİ", 4));
    assert!(!e.is_composing());
    e.undo();
    assert_eq!(e.text, "A");

    // 2. Pristine state is preserved (unlike replace_text which resets it).
    let mut p = TextEdit::new("abc");
    assert!(p.is_pristine());
    p.amend_text("ABC");
    assert!(p.is_pristine(), "amend_text preserves pristine when already pristine");
    p.mark_edited();
    assert!(!p.is_pristine());
    p.amend_text("ABCD");
    assert!(!p.is_pristine(), "amend_text preserves edited state when already edited");

    // 3. Secure field: maps caret, records no history, preserves secure/revealed/pristine.
    let mut sec = TextEdit::new("a").secure().revealed(true);
    sec.set_caret(1);
    typed(&mut sec, "i");
    let up = turkish_upper(&sec.text);
    sec.amend_text(up);
    assert_eq!((sec.text.as_str(), sec.focus), ("Aİ", 3));
    assert_eq!(sec.history_len(), (0, 0), "secure field records no history");
    assert!(sec.is_secure() && sec.is_revealed());
}

#[test]
fn remaps_inline_marks_pills_blocks_soft_breaks_and_display_transforms() {
    // Inline marks expand cleanly with multi-byte shaping; pills outside the span shift and
    // pills modified inside drop.
    let mut e = TextEdit::from_parts(
        "ai @bot c",
        vec![
            MarkRange { start: 0, end: 2, mark: Mark::Bold },
            MarkRange { start: 3, end: 7, mark: Mark::Pill("bot:1".into()) },
            MarkRange { start: 8, end: 9, mark: Mark::Italic },
        ],
        vec![Block::Paragraph],
    );
    e.amend_text("Aİ @bot c");
    assert_eq!(
        e.marks(),
        &[
            MarkRange { start: 0, end: 3, mark: Mark::Bold },
            MarkRange { start: 4, end: 8, mark: Mark::Pill("bot:1".into()) },
            MarkRange { start: 9, end: 10, mark: Mark::Italic },
        ]
    );

    // Stripping a newline splices blocks and shifts soft_breaks cleanly.
    let mut multi = TextEdit::from_parts(
        "one\ntwo\nthree",
        vec![],
        vec![Block::Heading(1), Block::Paragraph, Block::Quote],
    )
    .with_soft_breaks(vec![2]);
    multi.amend_text("one two\nthree");
    assert_eq!(multi.blocks(), &[Block::Heading(1), Block::Quote]);
    assert_eq!(multi.soft_breaks(), &[1]);

    // Concealed ranges outside a disjoint amend survive undo/redo accurately.
    let hidden = 3..11;
    let mut d = TextEdit::new("ab [hidden] c").with_concealed(std::iter::once(hidden.clone()));
    d.set_caret(13);
    typed(&mut d, "d");
    // Disjoint amend: uppercase leading "ab" while keeping [hidden] untouched.
    d.amend_text("AB [hidden] cd");
    assert_eq!(d.concealed(), std::slice::from_ref(&hidden));
    d.undo();
    assert_eq!(d.text, "ab [hidden] c");
    assert_eq!(d.concealed(), std::slice::from_ref(&hidden));
    d.redo();
    assert_eq!(d.text, "AB [hidden] cd");
    assert_eq!(d.concealed(), std::slice::from_ref(&hidden));
}

#[cfg(feature = "json")]
#[test]
fn undo_group_and_history_json_round_trip_after_amend() {
    let mut e = TextEdit::new("ab");
    e.undo_group(|e| {
        e.insert("i");
        let up = turkish_upper(&e.text);
        e.amend_text(up);
        e.insert("c");
        let up = turkish_upper(&e.text);
        e.amend_text(up);
    });
    assert_eq!((e.text.as_str(), e.focus, e.history_len()), ("ABİC", 5, (1, 0)));

    let json = e.history_json(16, 1 << 20).expect("history json");
    let mut restored = TextEdit::new("ABİC");
    restored.set_caret(5);
    assert!(restored.restore_history_json(&json), "amended history passes chain validation");
    restored.undo();
    assert_eq!(restored.text, "ab");
    restored.redo();
    assert_eq!((restored.text.as_str(), restored.focus), ("ABİC", 5));
}

#[test]
fn drag_anchor_remaps_across_amend_for_insert_delete_multibyte_and_additive() {
    assert_eq!(std::mem::size_of::<DragAnchorSlot>(), std::mem::size_of::<usize>());

    // Prefix insert shifts a character-drag anchor in lockstep with the selection.
    let mut e = TextEdit::new("a\none two three four\nlast");
    e.set_caret(7);
    e.set_drag_anchor(7, (7, 7), None);
    e.amend_text("abcdefg\none two three four\nlast");
    assert!(e.has_drag_anchor(7));
    e.extend_drag_anchor(7, (26, 26), Affinity::Downstream, false);
    assert_eq!((e.anchor, e.focus), (13, 26));
    assert_eq!(e.selected(), "wo three four");

    // Word-drag anchor survives multibyte expansion (`i` -> `İ`) and backward reversal.
    let mut w = TextEdit::new("i\none two three");
    w.set_selection(6, 9);
    w.set_drag_anchor(9, (6, 9), None);
    w.amend_text("İ\none two three");
    assert!(w.has_drag_anchor(9));
    w.extend_drag_anchor(9, (3, 6), Affinity::Downstream, false);
    assert_eq!((w.anchor, w.focus), (10, 3));
    assert_eq!(w.selected(), "one two");

    // Additive caret baseline remaps across prefix deletion, resets column/affinity, and restores
    // the earlier caret after dragging across and back off it.
    let mut a = TextEdit::new("abcdefg\none two three four");
    a.set_caret(12);
    let mut base = a.snapshot_carets();
    base[0].column = Column::Kept(42.0);
    base[0].affinity = Affinity::Upstream;
    a.set_primary_with_saved_carets(22, 22, Affinity::Upstream, &base);
    a.set_drag_anchor(3, (22, 22), Some(base));
    a.amend_text("a\none two three four");
    let remapped = a.drag_anchor.0.as_ref().unwrap().additive_base.as_ref().unwrap()[0];
    assert_eq!((remapped.anchor, remapped.focus), (6, 6));
    assert_eq!(remapped.column, Column::Free);
    assert_eq!(remapped.affinity, Affinity::Downstream);
    a.extend_drag_anchor(3, (2, 2), Affinity::Downstream, false);
    assert_eq!(a.carets(), vec![Caret::selection(16, 2)]);
    a.extend_drag_anchor(3, (10, 10), Affinity::Downstream, false);
    assert_eq!(a.carets(), vec![Caret::selection(16, 10), Caret::caret(6)]);
    // A secure node drops the additive baseline during extension.
    a.extend_drag_anchor(3, (10, 10), Affinity::Downstream, true);
    assert_eq!(a.carets(), vec![Caret::selection(16, 10)]);
    // No-op amend keeps the live anchor valid.
    a.amend_text("a\none two three four");
    assert!(a.has_drag_anchor(3));

    // map_amend_range_from folds incremental amend_text steps (including chained same-turn amends)
    // and fails closed on unknown revisions or step-buffer overflow.
    let mut shifted = TextEdit::new("a one two");
    let rev0 = shifted.content_revision();
    shifted.set_drag_anchor(1, (2, 2), None);
    shifted.amend_text("abcdefg one two");
    assert_eq!(shifted.map_amend_range_from(1, rev0, (6, 9)), Some((12, 15)));
    shifted.amend_text("abcdefg one two!");
    assert_eq!(shifted.map_amend_range_from(1, rev0, (2, 6)), Some((8, 12)));
    assert_eq!(shifted.map_amend_range_from(1, rev0 + 99, (2, 6)), None);
    shifted.prune_drag_amend_steps(1, shifted.content_revision());
    assert!(shifted.drag_anchor.0.as_ref().unwrap().steps.is_empty());
    let rev_base = shifted.content_revision();
    for n in 0..=MAX_DRAG_AMEND_STEPS {
        shifted.amend_text(format!("abcdefg one two!{n}"));
    }
    assert_eq!(shifted.map_amend_range_from(1, rev_base, (0, 2)), None);
    shifted.prune_drag_amend_steps(1, shifted.content_revision());
    assert!(!shifted.drag_anchor.0.as_ref().unwrap().steps_overflow);

    let mut wide = TextEdit::new("ix");
    let wide_rev = wide.content_revision();
    wide.set_drag_anchor(1, (0, 0), None);
    wide.amend_text("İx");
    assert_eq!(wide.map_amend_range_from(1, wide_rev, (1, 2)), Some((2, 3)));

    // Offsets strictly inside replaced spans keep map_offset's character-offset semantics across
    // chained amends for ASCII (no allocation) and multibyte width changes; secure fields omit
    // char-length metadata and fail closed inside the replaced span while mapping outside it.
    let mut ascii = TextEdit::new("abc");
    let ascii_rev = ascii.content_revision();
    ascii.set_drag_anchor(1, (0, 0), None);
    ascii.amend_text("ABC");
    ascii.amend_text("ABC!");
    assert!(matches!(ascii.drag_anchor.0.as_ref().unwrap().steps[0].span, AmendSpan::Ascii));
    assert_eq!(ascii.map_amend_range_from(1, ascii_rev, (1, 2)), Some((1, 2)));

    let mut mb = TextEdit::new("aé");
    let mb_rev = mb.content_revision();
    mb.set_drag_anchor(1, (0, 0), None);
    mb.amend_text("aÉ");
    mb.amend_text("aÉ!");
    assert_eq!(mb.map_amend_range_from(1, mb_rev, (1, 3)), Some((1, 3)));

    let mut expand = TextEdit::new("aix");
    let expand_rev = expand.content_revision();
    expand.set_drag_anchor(1, (0, 0), None);
    expand.amend_text("AİX");
    expand.amend_text("AİX!");
    assert_eq!(expand.map_amend_range_from(1, expand_rev, (1, 2)), Some((1, 3)));
    assert_eq!(expand.map_amend_range_from(1, expand_rev, (2, 3)), Some((3, 4)));

    let mut shrink = TextEdit::new("aİx");
    let shrink_rev = shrink.content_revision();
    shrink.set_drag_anchor(1, (0, 0), None);
    shrink.amend_text("AIX");
    shrink.amend_text("AIX!");
    assert_eq!(shrink.map_amend_range_from(1, shrink_rev, (1, 3)), Some((1, 2)));

    let mut sec = TextEdit::new("xabcy");
    sec.set_secure(true);
    let sec_rev = sec.content_revision();
    sec.set_drag_anchor(1, (0, 0), None);
    sec.amend_text("xABCDy");
    sec.amend_text("xABCDy!");
    assert!(matches!(sec.drag_anchor.0.as_ref().unwrap().steps[0].span, AmendSpan::Opaque));
    assert_eq!(sec.map_amend_range_from(1, sec_rev, (2, 3)), None);
    assert_eq!(sec.map_amend_range_from(1, sec_rev, (1, 2)), None);
    assert_eq!(sec.map_amend_range_from(1, sec_rev, (0, 1)), Some((0, 1)));
    assert_eq!(sec.map_amend_range_from(1, sec_rev, (4, 5)), Some((5, 6)));
}

#[test]
fn drag_anchor_invalidation_security_and_snapshot_semantics() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash_of = |e: &TextEdit| {
        let mut h = DefaultHasher::new();
        e.hash(&mut h);
        h.finish()
    };

    // Logical equality, Hash, and Debug ignore the active drag anchor.
    let plain = TextEdit::new("hello");
    let mut with_anchor = plain.clone();
    with_anchor.set_drag_anchor(4, (1, 3), None);
    assert_eq!(plain, with_anchor);
    assert_eq!(hash_of(&plain), hash_of(&with_anchor));
    assert_eq!(format!("{plain:?}"), format!("{with_anchor:?}"));

    // Clone preserves the drag anchor across functional clone + amend_text; snapshots and pool
    // resets clear it.
    let mut cloned = with_anchor.clone();
    cloned.amend_text("XXhello");
    assert!(cloned.has_drag_anchor(4));
    assert_eq!(cloned.drag_anchor.0.as_ref().unwrap().origin, (3, 5));

    let mut snap = with_anchor.view_snapshot();
    assert!(!snap.has_drag_anchor(4));
    let mut dst = with_anchor.clone();
    with_anchor.refresh_view_snapshot_into(&mut dst);
    assert!(dst.drag_anchor.0.is_none());
    let mut pooled = with_anchor.clone();
    assert!(pooled.reset_for_non_secure_pool());
    assert!(pooled.drag_anchor.0.is_none());

    // Zero id and mismatched id clear the anchor.
    let mut z = TextEdit::new("abc");
    z.set_drag_anchor(1, (1, 1), None);
    z.set_drag_anchor(0, (1, 1), None);
    assert!(z.drag_anchor.0.is_none());
    z.set_drag_anchor(1, (1, 1), None);
    assert!(!z.has_drag_anchor(2));
    assert!(!z.has_drag_anchor(1));

    // insert, replace_text, and same-text replace_text_recorded invalidate.
    let mut e = TextEdit::new("abc");
    e.set_drag_anchor(1, (1, 1), None);
    e.insert("d");
    assert!(!e.has_drag_anchor(1));

    e.set_drag_anchor(1, (1, 1), None);
    e.replace_text("abcd");
    assert!(e.drag_anchor.0.is_none());

    e.set_drag_anchor(1, (1, 1), None);
    e.replace_text_recorded("abcd");
    assert!(e.drag_anchor.0.is_none());

    // Undo/redo (including metadata-only undo that keeps content_revision unchanged) invalidate.
    let mut rich = TextEdit::new("hello").rich();
    rich.set_selection(0, 5);
    rich.toggle_mark(Mark::Bold);
    let rev = rich.content_revision();
    rich.set_drag_anchor(1, (1, 1), None);
    rich.undo();
    assert_eq!(rich.content_revision(), rev);
    assert!(rich.drag_anchor.0.is_none());
    rich.set_drag_anchor(1, (1, 1), None);
    rich.redo();
    assert!(rich.drag_anchor.0.is_none());

    // Direct same-length mutation invalidates both directly and before a no-op amend_text.
    let mut raw = TextEdit::new("abc");
    raw.set_drag_anchor(1, (1, 1), None);
    raw.text = "xyz".into();
    raw.amend_text("xyz");
    assert!(raw.drag_anchor.0.is_none());
    raw.text = "abc".into();
    assert!(!raw.has_drag_anchor(1));

    // Non-secure -> secure immediately drops any plaintext hash; secure amend remaps without
    // storing a plaintext hash; set_revealed and set_secure(false) invalidate.
    let mut sec = TextEdit::new("ab_cd");
    sec.set_drag_anchor(2, (3, 3), None);
    assert!(sec.drag_anchor.0.as_ref().unwrap().text_hash.is_some());
    sec.set_secure(true);
    assert!(sec.drag_anchor.0.is_none());
    sec.set_drag_anchor(5, (3, 3), None);
    assert!(sec.drag_anchor.0.as_ref().unwrap().text_hash.is_none());
    sec.amend_text("aXXb_cd");
    assert!(sec.drag_anchor.0.as_ref().unwrap().text_hash.is_none());
    assert!(sec.has_drag_anchor(5));
    sec.extend_drag_anchor(5, (7, 7), Affinity::Downstream, false);
    assert_eq!((sec.anchor, sec.focus), (5, 7));
    sec.set_revealed(true);
    assert!(!sec.has_drag_anchor(5));
    sec.set_drag_anchor(6, (1, 1), None);
    sec.set_secure(false);
    assert!(sec.drag_anchor.0.is_none());
}

#[test]
fn drag_anchor_step_validates_once_and_preserves_semantics() {
    let mut e = TextEdit::new("a one two");
    let rev0 = e.content_revision();
    e.set_caret(2);
    e.set_drag_anchor(7, (2, 2), None);
    e.amend_text("abcdefg one two");
    let rev1 = e.content_revision();
    assert_eq!(e.drag_anchor.0.as_ref().unwrap().steps.len(), 1);

    // Older drawn revision validates once, extends, and keeps recorded steps unpruned.
    let (valid, checks) = count_matches_live(|| {
        e.step_drag_anchor(7, rev0, false, |edit| {
            assert_eq!(edit.text, "abcdefg one two");
            Some(((12, 12), Affinity::Downstream))
        })
    });
    assert!(valid);
    assert_eq!(checks, 1);
    assert_eq!((e.anchor, e.focus), (8, 12));
    assert_eq!(e.selected(), "one ");
    assert_eq!(e.drag_anchor.0.as_ref().unwrap().steps.len(), 1);

    // Caught-up drawn revision with a missing hit validates once, prunes steps, and keeps both the
    // selection and the anchor alive.
    let (valid, checks) =
        count_matches_live(|| e.step_drag_anchor(7, rev1, false, |_| None));
    assert!(valid);
    assert_eq!(checks, 1);
    assert_eq!((e.anchor, e.focus), (8, 12));
    assert!(e.drag_anchor.0.as_ref().unwrap().steps.is_empty());

    // Caught-up step also clears overflow while reversing across the anchor.
    for n in 0..=MAX_DRAG_AMEND_STEPS {
        e.amend_text(format!("abcdefg one two!{n}"));
    }
    assert!(e.drag_anchor.0.as_ref().unwrap().steps_overflow);
    let rev_ov = e.content_revision();
    let (valid, checks) = count_matches_live(|| {
        e.step_drag_anchor(7, rev_ov, false, |_| Some(((4, 4), Affinity::Downstream)))
    });
    assert!(valid);
    assert_eq!(checks, 1);
    assert!(!e.drag_anchor.0.as_ref().unwrap().steps_overflow);
    assert!(e.drag_anchor.0.as_ref().unwrap().steps.is_empty());
    assert_eq!((e.anchor, e.focus), (8, 4));

    // Equal-length direct mutation cancels on the single live check without calling `resolve`.
    let mut raw = TextEdit::new("abc");
    raw.set_caret(1);
    raw.set_drag_anchor(5, (1, 1), None);
    let raw_rev = raw.content_revision();
    raw.text = "xyz".into();
    let mut resolved = false;
    let (valid, checks) = count_matches_live(|| {
        raw.step_drag_anchor(5, raw_rev, false, |_| {
            resolved = true;
            Some(((3, 3), Affinity::Downstream))
        })
    });
    assert!(!valid);
    assert_eq!(checks, 1);
    assert!(!resolved);
    assert!(raw.drag_anchor.0.is_none());
    assert_eq!((raw.anchor, raw.focus), (1, 1));

    // Mismatched id, zero id, and absent anchor skip `matches_live` and `resolve`.
    let mut z = TextEdit::new("abc");
    let z_rev = z.content_revision();
    z.set_drag_anchor(5, (1, 1), None);
    let (valid, checks) = count_matches_live(|| {
        z.step_drag_anchor(6, z_rev, false, |_| panic!("must not resolve mismatched id"))
    });
    assert!(!valid);
    assert_eq!(checks, 0);
    assert!(z.drag_anchor.0.is_none());

    z.set_drag_anchor(5, (1, 1), None);
    let (valid, checks) = count_matches_live(|| {
        z.step_drag_anchor(0, z_rev, false, |_| panic!("must not resolve zero id"))
    });
    assert!(!valid);
    assert_eq!(checks, 0);
    assert!(z.drag_anchor.0.is_none());

    let (valid, checks) = count_matches_live(|| {
        z.step_drag_anchor(5, z_rev, false, |_| panic!("must not resolve absent anchor"))
    });
    assert!(!valid);
    assert_eq!(checks, 0);

    // Matches `extend_drag_anchor` for additive multi-caret extension and `node_is_secure`.
    let mut expected = TextEdit::new("one two three four");
    expected.set_caret(2);
    let base = expected.snapshot_carets();
    expected.set_primary_with_saved_carets(14, 14, Affinity::Downstream, &base);
    expected.set_drag_anchor(3, (14, 14), Some(base));
    let mut actual = expected.clone();
    let rev = actual.content_revision();
    for (at, node_is_secure) in [((0, 0), false), ((8, 8), false), ((8, 8), true)] {
        expected.extend_drag_anchor(3, at, Affinity::Upstream, node_is_secure);
        let (valid, checks) = count_matches_live(|| {
            actual.step_drag_anchor(3, rev, node_is_secure, |_| Some((at, Affinity::Upstream)))
        });
        assert!(valid);
        assert_eq!(checks, 1);
        assert_eq!(actual.carets(), expected.carets());
    }

    // Secure fields validate once without storing a plaintext hash.
    let mut sec = TextEdit::new("secret");
    sec.set_secure(true);
    sec.set_drag_anchor(4, (2, 2), None);
    let sec_rev = sec.content_revision();
    let (valid, checks) = count_matches_live(|| {
        sec.step_drag_anchor(4, sec_rev, false, |_| Some(((5, 5), Affinity::Downstream)))
    });
    assert!(valid);
    assert_eq!(checks, 1);
    assert_eq!((sec.anchor, sec.focus), (2, 5));
    assert!(sec.drag_anchor.0.as_ref().unwrap().text_hash.is_none());
}

fn amend_checks(e: &mut TextEdit, next: &str) -> usize {
    count_matches_live(|| e.amend_text(next)).1
}

fn want_last(prev_rev: u64, prev_hash: u64, new_hash: u64, at: u32, removed: u32, inserted: u32) -> Option<LastEdit> {
    Some(LastEdit { prev_rev, new_rev: prev_rev + 1, prev_hash, new_hash, at, removed, inserted })
}

#[test]
fn drag_amend_records_verified_last_edit_and_preserves_undo_redo() {
    let mut e = TextEdit::new("a\nb\nc");
    e.set_drag_anchor(7, (2, 3), None);
    let (rev0, h0) = (e.content_revision(), e.text_fingerprint().1);
    assert_eq!(amend_checks(&mut e, "xa\nb\nc"), 0);
    let (rev1, h1) = (e.content_revision(), e.text_fingerprint().1);
    assert_eq!(e.last_edit(), want_last(rev0, h0, h1, 0, 0, 1));
    assert_eq!((e.cached_text_hash(), e.certified_text_hash()), (Some(h1), None));
    assert_eq!(e.drag_anchor.0.as_ref().unwrap().text_hash, Some(h1));
    assert!(e.has_drag_anchor(7));

    let mut single = e.clone();
    single.undo();
    assert_eq!((single.text.as_str(), single.drag_anchor.0.is_none()), ("a\nb\nc", true));
    assert_eq!(single.last_edit(), want_last(rev1, h1, h0, 0, 1, 0));
    single.redo();
    assert_eq!(single.text, "xa\nb\nc");
    assert_eq!(single.last_edit(), want_last(rev1 + 1, h0, h1, 0, 0, 1));

    // Chained drag amend reuses the updated anchor hash without calling matches_live.
    assert_eq!(amend_checks(&mut e, "xa\nb!\nc"), 0);
    assert_eq!(e.last_edit(), want_last(rev1, h1, e.text_fingerprint().1, 4, 0, 1));
    assert!(e.has_drag_anchor(7));
    e.undo();
    assert_eq!((e.text.as_str(), e.drag_anchor.0.is_none()), ("a\nb\nc", true));
    e.redo();
    assert_eq!(e.text, "xa\nb!\nc");

    // Drag amend folding into a typed edit still publishes the delta and keeps undo/redo intact.
    let mut folded = TextEdit::new("");
    typed(&mut folded, "a");
    folded.set_drag_anchor(2, (0, 0), None);
    let (fr0, fh0) = (folded.content_revision(), folded.text_fingerprint().1);
    assert_eq!(amend_checks(&mut folded, "A"), 0);
    assert_eq!(folded.last_edit(), want_last(fr0, fh0, folded.text_fingerprint().1, 0, 1, 1));
    assert_eq!(folded.history_len(), (1, 0));
    folded.undo();
    assert_eq!(folded.text, "");
    folded.redo();
    assert_eq!(folded.text, "A");

    // Empty <-> non-empty transitions under a live drag anchor.
    let mut emp = TextEdit::new("");
    emp.set_drag_anchor(3, (0, 0), None);
    let (er0, eh0) = (emp.content_revision(), emp.text_fingerprint().1);
    assert_eq!(amend_checks(&mut emp, "hi"), 0);
    let (er1, eh1) = (emp.content_revision(), emp.text_fingerprint().1);
    assert_eq!(emp.last_edit(), want_last(er0, eh0, eh1, 0, 0, 2));
    assert_eq!(amend_checks(&mut emp, ""), 0);
    assert_eq!(emp.last_edit(), want_last(er1, eh1, eh0, 0, 2, 0));
    assert!(emp.has_drag_anchor(3));
}

#[test]
fn drag_amend_edge_cases_security_overwrite_stale_utf8_and_repeats() {
    // Ordinary amend without a live drag anchor skips hashing and clears last_edit.
    let mut plain = TextEdit::new("abc");
    plain.insert("!");
    let r0 = plain.content_revision();
    assert_eq!(amend_checks(&mut plain, "!abX"), 0);
    assert_eq!((plain.content_revision(), plain.last_edit(), plain.cached_text_hash()), (r0 + 1, None, None));

    // Unchanged/no-op amend validates the live anchor and preserves rev and last_edit.
    let mut noop = TextEdit::new("abc");
    noop.set_drag_anchor(1, (1, 1), None);
    noop.amend_text("axc");
    let (want_rev, want_edit) = (noop.content_revision(), noop.last_edit());
    assert!(want_edit.is_some());
    assert_eq!(amend_checks(&mut noop, "axc"), 1);
    assert_eq!((noop.content_revision(), noop.last_edit(), noop.has_drag_anchor(1)), (want_rev, want_edit, true));

    // Direct same-length overwrite invalidates both no-op and changing amends.
    let mut raw_noop = TextEdit::new("abc");
    raw_noop.set_drag_anchor(1, (1, 1), None);
    let r0 = raw_noop.content_revision();
    raw_noop.text = "xyz".into();
    assert_eq!(amend_checks(&mut raw_noop, "xyz"), 1);
    assert_eq!((raw_noop.content_revision(), raw_noop.last_edit(), raw_noop.drag_anchor.0.is_none()), (r0, None, true));

    let mut raw_chg = TextEdit::new("abc");
    raw_chg.set_drag_anchor(1, (1, 1), None);
    let r0 = raw_chg.content_revision();
    raw_chg.text = "xyz".into();
    assert_eq!(amend_checks(&mut raw_chg, "xyzw"), 0);
    assert_eq!((raw_chg.content_revision(), raw_chg.last_edit(), raw_chg.cached_text_hash()), (r0 + 1, None, None));
    assert!(raw_chg.drag_anchor.0.is_none());

    // Stale anchor after insert (rev mismatch) and unhashed non-secure anchor clear without last_edit.
    let mut stale = TextEdit::new("abc");
    stale.set_caret(1);
    stale.set_drag_anchor(1, (1, 1), None);
    stale.insert("!");
    assert!(stale.drag_anchor.0.is_some() && stale.last_edit().is_some());
    let r0 = stale.content_revision();
    assert_eq!(amend_checks(&mut stale, "a!bc?"), 0);
    assert_eq!((stale.content_revision(), stale.last_edit(), stale.drag_anchor.0.is_none()), (r0 + 1, None, true));

    let mut unhashed = TextEdit::new("abc");
    unhashed.set_drag_anchor(1, (1, 1), None);
    unhashed.drag_anchor.0.as_mut().unwrap().text_hash = None;
    let r0 = unhashed.content_revision();
    assert_eq!(amend_checks(&mut unhashed, "axc"), 0);
    assert_eq!((unhashed.content_revision(), unhashed.last_edit(), unhashed.drag_anchor.0.is_none()), (r0 + 1, None, true));

    // Secure fields never retain plaintext hashes or publish last_edit.
    let mut sec = TextEdit::new("ab_cd").secure();
    sec.set_drag_anchor(5, (3, 3), None);
    let r0 = sec.content_revision();
    assert_eq!(amend_checks(&mut sec, "aXXb_cd"), 1);
    assert_eq!((sec.content_revision(), sec.last_edit(), sec.cached_text_hash()), (r0 + 1, None, None));
    assert!(sec.drag_anchor.0.as_ref().unwrap().text_hash.is_none());
    assert_eq!(amend_checks(&mut sec, "aXXb_cd"), 1);
    assert_eq!((sec.content_revision(), sec.last_edit(), sec.has_drag_anchor(5)), (r0 + 1, None, true));

    // Multi-byte UTF-8 and repeated-char runs keep char-boundary spans and exact hashes.
    for (before, after, at, removed, inserted) in [
        ("aéb", "aèb", 1u32, 2u32, 2u32),
        ("aèb", "aéb", 1, 2, 2),
        ("aib", "aİb", 1, 1, 2),
        ("a😀b", "a🚀b", 1, 4, 4),
        ("aaaaaa", "aaaaaaa", 6, 0, 1),
        ("aaaaaaa", "aaaaa", 5, 2, 0),
        ("abababab", "abXbabab", 2, 1, 1),
    ] {
        let mut u = TextEdit::new(before);
        u.set_drag_anchor(9, (0, before.len()), None);
        let (r0, h0) = (u.content_revision(), u.text_fingerprint().1);
        assert_eq!(amend_checks(&mut u, after), 0, "{before:?} -> {after:?}");
        assert_eq!(u.last_edit(), want_last(r0, h0, u.text_fingerprint().1, at, removed, inserted), "{before:?} -> {after:?}");
        assert!(u.text.is_char_boundary(at as usize) && u.text.is_char_boundary((at + inserted) as usize));
        assert!(u.has_drag_anchor(9), "{before:?} -> {after:?}");
    }
}

#[test]
fn drag_amend_keeps_exact_snapshot_capacity_until_real_splice() {
    let base = "a".repeat(128 * 1024);
    let mut fresh = TextEdit::new(base.clone());
    fresh.set_drag_anchor(4, (16, 16), None);
    let mut fresh_next = base.clone();
    fresh_next.insert_str(0, "prefix");
    fresh.amend_text(fresh_next);
    assert!(fresh.last_edit().is_some());
    assert_eq!(fresh.view_snapshot().text.capacity(), fresh.text.len());

    let mut e = TextEdit::new(base);
    e.set_caret(0);
    e.insert("z");
    assert_eq!(e.view_snapshot().text.capacity(), non_secure_snapshot_capacity(e.text.len()));
    e.set_drag_anchor(7, (10, 10), None);
    let mut amended = e.text.clone();
    amended.insert_str(0, "prefix");
    e.amend_text(amended);
    let after_amend = e.last_edit().expect("drag amend records last_edit");
    assert_eq!(after_amend.new_hash, e.text_fingerprint().1);
    assert_eq!(e.view_snapshot().text.capacity(), e.text.len());
    let rev = e.content_revision();
    assert!(e.step_drag_anchor(7, rev, false, |_| Some(((64, 64), Affinity::Downstream))));
    assert_eq!(e.view_snapshot().text.capacity(), e.text.len());
    e.extend_drag_anchor(7, (128, 128), Affinity::Downstream, false);
    assert_eq!(e.view_snapshot().text.capacity(), e.text.len());

    e.set_caret(e.text.len());
    e.insert("!");
    let after_insert = e.last_edit().expect("insert records last_edit");
    assert_eq!((after_insert.prev_rev, after_insert.prev_hash), (after_amend.new_rev, after_amend.new_hash));
    assert_eq!(e.view_snapshot().text.capacity(), non_secure_snapshot_capacity(e.text.len()));
}

#[test]
fn drag_amend_last_edit_hint_is_consumed_by_paragraph_layout() {
    use std::rc::Rc;
    use rune_text::{Alignment, Flow, ParagraphLayout, TextDir, TextInput, TextLayout, TextSystem};

    fn para_input(content: &str) -> TextInput<'_> {
        TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            ..TextInput::plain(content, &[], rune_core::tok::TextStyle::new(14.0, 400.0))
        }
    }
    fn note(snap: &mut TextEdit) -> u64 {
        let hash = snap.certify_text_hash();
        let last = snap.last_edit().map(|l| (l.prev_rev, l.new_rev, l.prev_hash, l.new_hash, l.at, l.removed, l.inserted));
        ParagraphLayout::note_edit_hint(snap.text.as_ptr().addr(), snap.text.len(), snap.model_id(), snap.content_revision(), hash, last);
        hash
    }

    let doc0 = "para zero\npara one\npara two\npara three\npara four\npara five";
    let edit_at = doc0.find("two").unwrap() + 1;
    let mut doc1 = doc0.to_owned();
    doc1.insert(edit_at, 'X');

    let mut edit = TextEdit::new(doc0);
    let mut ts = TextSystem::default();
    let mut snap0 = edit.view_snapshot();
    let h0 = note(&mut snap0);
    let tl0 = ts.layout_text(&para_input(&snap0.text), true, 2.0, Some(600.0), Alignment::Start, None);
    let TextLayout::Paragraphs(pl0) = &tl0 else { panic!("expected ParagraphLayout") };

    edit.set_drag_anchor(7, (12, 12), None);
    edit.amend_text(doc1);
    assert!(edit.has_drag_anchor(7));
    let le = edit.last_edit().expect("drag amend should publish last_edit");
    let mut snap1 = edit.view_snapshot();
    let h1 = note(&mut snap1);
    assert_eq!(Some(le), want_last(0, h0, h1, edit_at as u32, 0, 1));
    let hint = rune_text_types::edit::hints::lookup_edit_hint(&snap1.text).expect("edit hint registered");
    let sp = hint.last_edit.expect("drag amend splice present in hint");
    assert_eq!(
        (hint.text_hash, sp.prev_rev, sp.new_rev, sp.prev_hash, sp.new_hash, sp.at, sp.removed, sp.inserted),
        (h1, 0, 1, h0, h1, edit_at as u32, 0, 1),
    );

    let shaped = ts.shaped;
    let tl1 = ts.layout_text(&para_input(&snap1.text), true, 2.0, Some(600.0), Alignment::Start, Some(&tl0));
    let TextLayout::Paragraphs(pl1) = &tl1 else { panic!("expected ParagraphLayout") };
    assert_eq!(ts.shaped - shaped, 1);
    assert!(!Rc::ptr_eq(&pl0.paragraphs[2].layout, &pl1.paragraphs[2].layout));
    for i in [0usize, 1, 3, 4, 5] {
        assert!(Rc::ptr_eq(&pl0.paragraphs[i].layout, &pl1.paragraphs[i].layout), "para {i} reused");
    }

    edit.set_caret(0);
    edit.insert("!");
    let mut snap2 = edit.view_snapshot();
    note(&mut snap2);
    let shaped = ts.shaped;
    let tl2 = ts.layout_text(&para_input(&snap2.text), true, 2.0, Some(600.0), Alignment::Start, Some(&tl1));
    let TextLayout::Paragraphs(pl2) = &tl2 else { panic!("expected ParagraphLayout") };
    assert_eq!(ts.shaped - shaped, 1);
    assert!(!Rc::ptr_eq(&pl1.paragraphs[0].layout, &pl2.paragraphs[0].layout));
    for i in 1..6 {
        assert!(Rc::ptr_eq(&pl1.paragraphs[i].layout, &pl2.paragraphs[i].layout), "para {i} reused");
    }

    ParagraphLayout::evict_model_edit_hints(edit.model_id());
    let mut cold_ts = TextSystem::default();
    let TextLayout::Paragraphs(cold1) = cold_ts.layout_text(&para_input(&snap1.text), true, 2.0, Some(600.0), Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl1.paragraphs.len(), cold1.paragraphs.len());
    for (a, b) in pl1.resolved_paragraphs().zip(cold1.resolved_paragraphs()) {
        assert_eq!(
            (a.start, a.end, a.y.to_bits(), a.height.to_bits(), a.line_offset, a.flow()),
            (b.start, b.end, b.y.to_bits(), b.height.to_bits(), b.line_offset, b.flow()),
        );
    }
}
