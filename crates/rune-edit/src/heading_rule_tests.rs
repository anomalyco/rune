//! Tests for `Block::Heading(1..=6)` and `Block::Rule` in `rune-edit`.

use super::*;

fn k(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn shift(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }
}

fn cmd(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } }
}

#[test]
fn heading_levels_clamp_and_same_kind_distinguishes_levels() {
    assert_eq!(Block::Heading(0).normalize(), Block::Heading(1));
    assert_eq!(Block::Heading(9).normalize(), Block::Heading(MAX_HEADING_LEVEL));
    assert_eq!(Block::Heading(0).heading_level(), Some(1));
    assert_eq!(Block::Heading(3).heading_level(), Some(3));
    assert_eq!(Block::Heading(99).heading_level(), Some(6));
    assert_eq!(Block::Paragraph.heading_level(), None);
    assert!(Block::Heading(2).is_heading() && !Block::Rule.is_heading());
    assert!(Block::Rule.is_rule() && !Block::Heading(1).is_rule());

    assert!(Block::Heading(1).same_kind(Block::Heading(1)));
    assert!(Block::Heading(0).same_kind(Block::Heading(1)));
    assert!(!Block::Heading(1).same_kind(Block::Heading(2)));
    assert!(Block::Rule.same_kind(Block::Rule));

    // Heading font sizes step down monotonically from H1 to H6.
    let sizes: Vec<f32> = (1..=MAX_HEADING_LEVEL)
        .map(|l| Block::Heading(l).heading_size(14.0).unwrap())
        .collect();
    assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "sizes: {sizes:?}");
    assert!(sizes[0] > 14.0 && sizes[1] > sizes[2]);

    // Clamping applies via from_parts, set_blocks, set_block, and toggle_block.
    let e = TextEdit::from_parts("a\nb", vec![], vec![Block::Heading(0), Block::Heading(99)]);
    assert_eq!(e.blocks(), &[Block::Heading(1), Block::Heading(6)]);
}

#[test]
fn heading_toggle_switches_levels_resets_and_round_trips_blocks() {
    let mut e = TextEdit::new("Title\nBody").rich();
    e.set_caret(0);
    e.toggle_block(Block::Heading(1));
    assert_eq!(e.blocks(), &[Block::Heading(1), Block::Paragraph]);
    assert_eq!(e.active_block(), Block::Heading(1));

    // Toggling Heading(2) on Heading(1) switches to Heading(2) instead of resetting.
    e.toggle_block(Block::Heading(2));
    assert_eq!(e.blocks(), &[Block::Heading(2), Block::Paragraph]);

    // Toggling Heading(2) again resets to Paragraph.
    e.toggle_block(Block::Heading(2));
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Paragraph]);

    // Undo / redo walks cleanly back through the transitions.
    e.undo();
    assert_eq!(e.blocks(), &[Block::Heading(2), Block::Paragraph]);
    e.undo();
    assert_eq!(e.blocks(), &[Block::Heading(1), Block::Paragraph]);
    e.undo();
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Paragraph]);
    e.redo();
    assert_eq!(e.blocks(), &[Block::Heading(1), Block::Paragraph]);

    // blocks() / set_blocks() round-trip.
    let saved = e.blocks().to_vec();
    let mut restored = TextEdit::new("Title\nBody").rich();
    restored.set_blocks(saved);
    assert_eq!(restored.blocks(), &[Block::Heading(1), Block::Paragraph]);
}

#[test]
fn heading_reports_bold_active_and_ignores_bold_toggle_while_keeping_other_marks() {
    let mut e = TextEdit::new("Title\nBody").rich();
    e.set_caret(2);
    e.toggle_block(Block::Heading(1));

    // Caret inside heading reports Bold active.
    assert!(e.has_mark(&Mark::Bold));
    assert_eq!(e.active_marks(), vec![Mark::Bold]);

    // Selection inside heading also reports Bold active.
    e.set_selection(0, 5);
    assert!(e.has_mark(&Mark::Bold));

    // Toggling/removing/setting Bold on a heading is a no-op and records no undo step.
    #[cfg(feature = "json")]
    let hist_before = e.history_json(32, 64 * 1024);
    e.toggle_mark(Mark::Bold);
    e.remove_mark(&Mark::Bold);
    e.set_mark(Mark::Bold);
    e.key(&cmd('b'), None);
    assert!(e.has_mark(&Mark::Bold));
    assert!(e.marks().is_empty());
    #[cfg(feature = "json")]
    assert_eq!(e.history_json(32, 64 * 1024), hist_before);

    // Other inline marks (Italic, Underline, Code, Link) still apply normally on headings.
    e.toggle_mark(Mark::Italic);
    assert!(e.has_mark(&Mark::Bold));
    assert!(e.has_mark(&Mark::Italic));
    assert_eq!(e.marks(), &[MarkRange::new(0..5, Mark::Italic)]);

    // Turning the heading back into a Paragraph drops implicit Bold while keeping Italic.
    e.toggle_block(Block::Heading(1));
    assert_eq!(e.active_block(), Block::Paragraph);
    assert!(!e.has_mark(&Mark::Bold));
    assert!(e.has_mark(&Mark::Italic));

    // Mixed selection spanning Heading + Paragraph toggles Bold on the Paragraph portion only.
    e.set_caret(0);
    e.set_block(Block::Heading(2));
    e.set_selection(0, e.text.len());
    assert!(!e.has_mark(&Mark::Bold), "body line is not bold yet");
    e.toggle_mark(Mark::Bold);
    assert!(e.has_mark(&Mark::Bold));
    assert!(
        e.marks().iter().any(|m| m.mark == Mark::Bold && &e.text[m.range()] == "Body"),
        "paragraph portion gained bold: {:?}",
        e.marks()
    );
    assert!(
        !e.marks().iter().any(|m| m.mark == Mark::Bold && m.start < 5),
        "heading stores no redundant bold mark"
    );
    e.toggle_mark(Mark::Bold);
    assert!(!e.has_mark(&Mark::Bold));
    assert!(!e.marks().iter().any(|m| m.mark == Mark::Bold));

    // When a field disallows Mark::Bold, headings do not report it in active_marks().
    let mut no_bold = TextEdit::new("Title").rich().allow_marks([Mark::Italic]);
    no_bold.set_block(Block::Heading(1));
    assert!(!no_bold.has_mark(&Mark::Bold));
}

#[test]
fn heading_enter_starts_paragraph_and_backspace_at_start_unwraps_to_body() {
    let mut e = TextEdit::new("Title").rich();
    e.set_block(Block::Heading(1));
    e.set_caret(5);

    // Enter at the end of a heading starts an unbolded body Paragraph.
    let out = e.key(&k(Key::Enter), None);
    assert!(!out.submit);
    assert_eq!(e.text, "Title\n");
    assert_eq!(e.blocks(), &[Block::Heading(1), Block::Paragraph]);
    assert!(!e.has_mark(&Mark::Bold));

    // Typing on the new line stays regular body text.
    e.key(&k(Key::Text("body".into())), None);
    assert_eq!(e.text, "Title\nbody");
    assert!(e.marks().is_empty());

    // Enter in the middle of a heading splits into Heading + Paragraph.
    let mut mid = TextEdit::new("HelloWorld").rich();
    mid.set_block(Block::Heading(2));
    mid.set_caret(5);
    mid.key(&k(Key::Enter), None);
    assert_eq!(mid.text, "Hello\nWorld");
    assert_eq!(mid.blocks(), &[Block::Heading(2), Block::Paragraph]);

    // Enter on an empty heading resets it to Paragraph.
    let mut empty = TextEdit::new("").rich();
    empty.set_block(Block::Heading(3));
    empty.key(&k(Key::Enter), None);
    assert_eq!(empty.text, "");
    assert_eq!(empty.blocks(), &[Block::Paragraph]);

    // Shift+Enter in a rich heading inserts a soft break keeping the heading level.
    let mut soft = TextEdit::new("Line1").rich();
    soft.set_block(Block::Heading(1));
    soft.set_caret(5);
    soft.key(&shift(Key::Enter), None);
    assert_eq!(soft.text, "Line1\n");
    assert_eq!(soft.blocks(), &[Block::Heading(1), Block::Heading(1)]);
    assert_eq!(soft.soft_breaks(), &[1]);
    // Backspace on the soft-broken continuation rejoins the heading line.
    soft.key(&k(Key::Backspace), None);
    assert_eq!(soft.text, "Line1");
    assert_eq!(soft.blocks(), &[Block::Heading(1)]);
    assert!(soft.soft_breaks().is_empty());

    // Backspace at the start of a heading unwraps it to Paragraph (1 undo step), and a second
    // Backspace merges it with the previous line.
    let mut bs = TextEdit::from_parts("intro\nHeading", vec![], vec![Block::Paragraph, Block::Heading(1)]);
    bs.set_caret(6);
    bs.key(&k(Key::Backspace), None);
    assert_eq!(bs.text, "intro\nHeading");
    assert_eq!(bs.blocks(), &[Block::Paragraph, Block::Paragraph]);
    bs.undo();
    assert_eq!(bs.blocks(), &[Block::Paragraph, Block::Heading(1)]);
    bs.redo();
    bs.key(&k(Key::Backspace), None);
    assert_eq!(bs.text, "introHeading");
    assert_eq!(bs.blocks(), &[Block::Paragraph]);
}

#[test]
fn allow_blocks_gates_headings_per_level_and_rules() {
    let mut e = TextEdit::new("a\nb").rich().allow_blocks([
        Block::Heading(1),
        Block::Heading(2),
        Block::Heading(3),
        Block::Quote,
    ]);
    assert!(e.allows_block(Block::Heading(1)));
    assert!(e.allows_block(Block::Heading(3)));
    assert!(!e.allows_block(Block::Heading(4)));
    assert!(!e.allows_block(Block::Rule));

    e.set_caret(0);
    e.toggle_block(Block::Heading(4));
    assert_eq!(e.blocks()[0], Block::Paragraph);
    e.toggle_block(Block::Heading(2));
    assert_eq!(e.blocks()[0], Block::Heading(2));
    e.insert_rule();
    assert_eq!(e.text, "a\nb", "disallowed rule is not inserted");

    // Paste downgrades disallowed H4 and Rule to Paragraph while keeping H2.
    let mut dest = TextEdit::new("").rich().allow_blocks([Block::Heading(2)]);
    dest.paste_html("<h2>Keep</h2><h4>Drop</h4><hr><p>End</p>", "Keep\nDrop\nEnd");
    assert_eq!(dest.blocks(), &[Block::Heading(2), Block::Paragraph, Block::Paragraph, Block::Paragraph]);

    // Excluding all headings makes toggle_block(Heading(1)) a no-op.
    let mut no_h = TextEdit::new("plain").rich().allow_blocks([Block::Quote]);
    no_h.toggle_block(Block::Heading(1));
    assert_eq!(no_h.blocks(), &[Block::Paragraph]);
}

#[test]
fn horizontal_rule_insertion_caret_stepping_deletion_and_undo() {
    // Insert rule at end of line places caret on editable Paragraph after it.
    let mut e = TextEdit::new("above").rich();
    e.set_caret(5);
    e.insert_rule();
    assert_eq!(e.text, "above\n\n");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);
    assert_eq!(e.range(), (7, 7));

    e.key(&k(Key::Text("below".into())), None);
    assert_eq!(e.text, "above\n\nbelow");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);

    // Caret steps over the rule with Left and Right.
    e.set_caret(5);
    e.key(&k(Key::Right), None);
    assert_eq!(e.range(), (7, 7), "Right steps over rule to start of 'below'");
    e.key(&k(Key::Left), None);
    assert_eq!(e.range(), (5, 5), "Left steps over rule to end of 'above'");

    // set_caret landing on the rule snaps off it.
    e.set_caret(6);
    assert_ne!(e.range(), (6, 6));

    // Backspace at start of 'below' deletes the rule in one step, and undo restores it.
    e.set_caret(7);
    e.key(&k(Key::Backspace), None);
    assert_eq!(e.text, "above\nbelow");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Paragraph]);
    assert_eq!(e.range(), (6, 6));
    e.undo();
    assert_eq!(e.text, "above\n\nbelow");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);

    // Forward Delete at end of 'above' deletes the rule in one step.
    e.set_caret(5);
    e.key(&k(Key::Delete), None);
    assert_eq!(e.text, "above\nbelow");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Paragraph]);
    e.undo();
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);

    // Right / Down before a trailing rule adds an editable Paragraph after it (undoable).
    let mut trailing = TextEdit::from_parts("top\n", vec![], vec![Block::Paragraph, Block::Rule]);
    assert_eq!(trailing.range(), (3, 3), "initial caret snaps off trailing rule");
    trailing.key(&k(Key::Right), None);
    assert_eq!(trailing.text, "top\n\n");
    assert_eq!(trailing.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);
    assert_eq!(trailing.range(), (5, 5));
    trailing.undo();
    assert_eq!(trailing.text, "top\n");
    assert_eq!(trailing.blocks(), &[Block::Paragraph, Block::Rule]);

    // Insert rule on empty document creates [Rule, Paragraph] with caret on Paragraph; 1 undo restores "".
    let mut empty = TextEdit::new("").rich();
    empty.insert_rule();
    assert_eq!(empty.text, "\n");
    assert_eq!(empty.blocks(), &[Block::Rule, Block::Paragraph]);
    assert_eq!(empty.range(), (1, 1));
    empty.undo();
    assert_eq!(empty.text, "");
    assert_eq!(empty.blocks(), &[Block::Paragraph]);

    // toggle_block(Block::Rule) on non-empty text preserves the text by inserting a rule.
    let mut tb = TextEdit::new("keep").rich();
    tb.set_caret(4);
    tb.toggle_block(Block::Rule);
    assert_eq!(tb.text, "keep\n\n");
    assert_eq!(tb.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);

    // Non-empty Rule line passed via from_parts/set_blocks is demoted to Paragraph.
    let bad = TextEdit::from_parts("not empty", vec![], vec![Block::Rule]);
    assert_eq!(bad.blocks(), &[Block::Paragraph]);
}

#[test]
fn html_round_trip_and_history_json_for_headings_and_rules() {
    let html = "<h1>One</h1><h2>Two <em>em</em></h2><h3>Three</h3><h4>Four</h4><h5>Five</h5><h6>Six</h6><hr><p>Body</p><hr>";
    let e = TextEdit::from_html(html);
    assert_eq!(e.text, "One\nTwo em\nThree\nFour\nFive\nSix\n\nBody\n");
    assert_eq!(
        e.blocks(),
        &[
            Block::Heading(1),
            Block::Heading(2),
            Block::Heading(3),
            Block::Heading(4),
            Block::Heading(5),
            Block::Heading(6),
            Block::Rule,
            Block::Paragraph,
            Block::Rule,
        ]
    );
    assert_eq!(e.marks(), &[MarkRange::new(8..10, Mark::Italic)]);
    assert_eq!(e.to_html(), html);

    // Leading and consecutive <hr> round-trip cleanly.
    let hrs = TextEdit::from_html("<hr><hr><p>after</p>");
    assert_eq!(hrs.text, "\n\nafter");
    assert_eq!(hrs.blocks(), &[Block::Rule, Block::Rule, Block::Paragraph]);
    assert_eq!(hrs.to_html(), "<hr><hr><p>after</p>");

    // Standalone <hr> round-trips cleanly.
    let solo = TextEdit::from_html("<hr>");
    assert_eq!(solo.text, "");
    assert_eq!(solo.blocks(), &[Block::Rule]);
    assert_eq!(solo.to_html(), "<hr>");

    #[cfg(feature = "json")]
    {
        // History JSON preserves Heading levels and Rule across undo/redo.
        let mut h = TextEdit::new("Title").rich();
        h.set_block(Block::Heading(2));
        h.set_caret(5);
        h.insert_rule();
        let json = h.history_json(32, 64 * 1024).expect("history json");
        let mut loaded = TextEdit::from_parts(h.text.clone(), h.marks().to_vec(), h.blocks().to_vec());
        assert!(loaded.restore_history_json(&json));
        loaded.undo();
        assert_eq!(loaded.text, "Title");
        assert_eq!(loaded.blocks(), &[Block::Heading(2)]);
        loaded.redo();
        assert_eq!(loaded.text, "Title\n\n");
        assert_eq!(loaded.blocks(), &[Block::Heading(2), Block::Rule, Block::Paragraph]);
    }
}

#[test]
fn rich_display_specs_styles_headings_with_size_bold_and_inline_marks_and_ime() {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let mut e = TextEdit::from_html("<h1>Big <em>it</em></h1><hr><p>Body</p>");
    let (spans, _, _, blocks) = e.rich_display_specs(base, RichStyle::default());
    assert_eq!(blocks, vec![Block::Heading(1), Block::Rule, Block::Paragraph]);
    let flat = rune_text::flatten_spans(&spans);
    assert_eq!(flat.len(), 2);
    assert_eq!(flat[0].start..flat[0].end, 0..4);
    assert_eq!(flat[0].size, Block::Heading(1).heading_size(14.0));
    assert_eq!(flat[0].weight, Some(650.0));
    assert!(!flat[0].italic);
    assert_eq!(flat[1].start..flat[1].end, 4..6);
    assert_eq!(flat[1].size, Block::Heading(1).heading_size(14.0));
    assert_eq!(flat[1].weight, Some(650.0));
    assert!(flat[1].italic);

    // Active IME preedit inside a heading keeps the heading's size and bold weight.
    e.set_caret(3);
    e.ime(&Ime::Preedit("日".into(), None, Vec::new()));
    let (spans_ime, _, _, blocks_ime) = e.rich_display_specs(base, RichStyle::default());
    assert_eq!(blocks_ime, vec![Block::Heading(1), Block::Rule, Block::Paragraph]);
    let flat_ime = rune_text::flatten_spans(&spans_ime);
    assert!(flat_ime.iter().any(|s| s.start <= 3 && s.end >= 6 && s.size == Block::Heading(1).heading_size(14.0) && s.weight == Some(650.0)));
}
