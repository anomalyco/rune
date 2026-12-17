use rune_core::tok::TextStyle;
use rune_text::TextSystem;

use super::*;

fn doc_with_rules(text: &str, blocks: Vec<Block>) -> TextEdit {
    TextEdit::from_parts(text, Vec::new(), blocks)
}

fn assert_carets_valid(edit: &TextEdit) {
    let text = &edit.text;
    assert!(
        edit.anchor <= text.len() && text.is_char_boundary(edit.anchor),
        "primary anchor {} out of bounds or mid-UTF-8 in {:?}",
        edit.anchor,
        text,
    );
    assert!(
        edit.focus <= text.len() && text.is_char_boundary(edit.focus),
        "primary focus {} out of bounds or mid-UTF-8 in {:?}",
        edit.focus,
        text,
    );
    for c in &edit.secondary {
        assert!(
            c.anchor <= text.len() && text.is_char_boundary(c.anchor),
            "secondary anchor {} out of bounds or mid-UTF-8 in {:?}",
            c.anchor,
            text,
        );
        assert!(
            c.focus <= text.len() && text.is_char_boundary(c.focus),
            "secondary focus {} out of bounds or mid-UTF-8 in {:?}",
            c.focus,
            text,
        );
    }
    for c in edit.carets() {
        assert!(c.anchor <= text.len() && text.is_char_boundary(c.anchor));
        assert!(c.focus <= text.len() && text.is_char_boundary(c.focus));
    }
}

#[test]
fn direct_utf8_text_shrink_under_pill_keeps_valid_boundaries_through_set_carets_and_page_down() {
    // 1. Direct `normalize_carets` without `sync_invariants` must ignore stale pill endpoints.
    let mut raw = TextEdit::new("ab cd").rich();
    raw.replace_with_pill(0..2, "p:raw", "ab");
    assert_eq!(raw.collect_pill_ranges(), vec![(0, 2)]);
    raw.set_caret(0);
    assert!(raw.add_caret(5));

    // In `"aé"` (bytes: 'a' 0..1, 'é' 1..3), byte 2 splits 'é'.
    raw.text = "aé".into();
    assert!(raw.collect_pill_ranges().is_empty(), "stale mid-UTF-8 pill must be filtered out");
    raw.anchor = 1;
    raw.focus = 1;
    raw.normalize_carets();
    assert_carets_valid(&raw);
    assert_eq!(raw.carets(), vec![Caret::caret(1), Caret::caret(3)]);
    assert_eq!(raw.selected(), "");

    raw.text = "x".into();
    assert!(raw.collect_pill_ranges().is_empty(), "stale out-of-bounds pill must be filtered out");
    raw.text = "a\nb".into();
    assert!(raw.collect_pill_ranges().is_empty(), "stale newline-spanning pill must be filtered out");

    // 2. `set_carets` syncs invariants and preserves valid boundaries into multi-caret `PageDown`.
    let mut e = TextEdit::new("ab cd\nef gh").rich();
    e.replace_with_pill(0..2, "p:1", "ab");
    // Bytes: 'a' 0..1, 'é' 1..3, '\n' 3..4, 'é' 4..6, 'b' 6..7.
    e.text = "aé\néb".into();
    e.set_carets(Caret::caret(1), [Caret::caret(4)]);
    assert_carets_valid(&e);
    assert_eq!(e.carets(), vec![Caret::caret(1), Caret::caret(4)]);
    assert_eq!(e.selected(), "");

    e.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 1);
    assert_carets_valid(&e);
    assert_eq!(e.carets(), vec![Caret::caret(6), Caret::caret(7)]);

    // 3. Pill extending past the shrunk UTF-8 text length clamps cleanly during `set_carets`.
    let mut shrunk = TextEdit::new("abcdef").rich();
    shrunk.replace_with_pill(0..6, "p:2", "abcdef");
    shrunk.text = "aé".into();
    assert!(shrunk.collect_pill_ranges().is_empty());
    shrunk.set_carets(Caret::caret(2), [Caret::caret(6)]);
    assert_carets_valid(&shrunk);
    assert_eq!(shrunk.carets(), vec![Caret::caret(0), Caret::caret(3)]);

    shrunk.apply_command(EditCmd::PageDown { extend: false }, None, false, None, 1);
    assert_carets_valid(&shrunk);
    assert_eq!(shrunk.carets(), vec![Caret::caret(3)]);
}

#[test]
fn set_carets_and_add_caret_snap_collapsed_carets_off_rules_and_merge_collisions() {
    // Bytes: "above" 0..5, '\n' 5, rule line at 6 ('\n' 6), "below" 7..12.
    let blocks = vec![Block::Paragraph, Block::Rule, Block::Paragraph];
    let mut e = doc_with_rules("above\n\nbelow", blocks.clone());
    assert!(e.on_rule(6));
    assert!(!e.on_rule(5) && !e.on_rule(7));

    // `set_carets` snaps collapsed primary carets in the movement direction.
    e.set_caret(0);
    e.set_carets(Caret::caret(6), []);
    assert_eq!(e.carets(), vec![Caret::caret(7)]);

    e.set_caret(12);
    e.set_carets(Caret::caret(6), []);
    assert_eq!(e.carets(), vec![Caret::caret(5)]);

    // `set_carets` snaps collapsed secondary carets off rules and merges collisions.
    e.set_caret(0);
    e.set_carets(Caret::caret(0), [Caret::caret(6)]);
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(7)]);

    e.set_caret(0);
    e.set_carets(Caret::caret(7), [Caret::caret(6)]);
    assert_eq!(e.carets(), vec![Caret::caret(7)]);

    e.set_caret(0);
    e.set_carets(Caret::caret(6), [Caret::caret(6), Caret::caret(7)]);
    assert_eq!(e.carets(), vec![Caret::caret(7)]);

    // Non-empty selections spanning a rule remain intact.
    e.set_caret(0);
    e.set_carets(Caret::selection(2, 9), [Caret::caret(11)]);
    assert_eq!(e.carets(), vec![Caret::selection(2, 9), Caret::caret(11)]);
    e.set_carets(Caret::caret(0), [Caret::selection(2, 9)]);
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::selection(2, 9)]);

    // `add_caret` snaps away from the primary focus and returns `false` on duplicate merge.
    e.set_caret(0);
    assert!(e.add_caret(6));
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(7)]);
    assert!(!e.add_caret(6));

    e.set_caret(12);
    assert!(e.add_caret(6));
    assert_eq!(e.carets(), vec![Caret::caret(12), Caret::caret(5)]);
    assert!(!e.add_caret(6));

    e.set_caret(5);
    assert!(e.add_caret(6));
    assert_eq!(e.carets(), vec![Caret::caret(5), Caret::caret(7)]);

    e.set_caret(7);
    assert!(e.add_caret(6));
    assert_eq!(e.carets(), vec![Caret::caret(7), Caret::caret(5)]);

    // Non-empty secondary selection spanning a rule is allowed.
    e.set_caret(0);
    assert!(e.add_selection(2, 9));
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::selection(2, 9)]);

    // `set_blocks` promoting an empty line with a secondary caret to `Block::Rule` snaps & merges.
    let mut promoted = TextEdit::new("above\n\nbelow").rich();
    promoted.set_caret(7);
    assert!(promoted.add_caret(6));
    promoted.set_blocks(blocks.clone());
    assert_eq!(promoted.carets(), vec![Caret::caret(7)]);

    // Trailing and leading rules fall back to the only adjacent editable line.
    let mut trailing = doc_with_rules("top\n", vec![Block::Paragraph, Block::Rule]);
    assert!(trailing.on_rule(4));
    trailing.set_caret(0);
    assert!(trailing.add_caret(4));
    assert_eq!(trailing.carets(), vec![Caret::caret(0), Caret::caret(3)]);
    trailing.set_caret(3);
    assert!(!trailing.add_caret(4));
    trailing.set_carets(Caret::caret(0), [Caret::caret(4)]);
    assert_eq!(trailing.carets(), vec![Caret::caret(0), Caret::caret(3)]);

    let mut leading = doc_with_rules("\nbot", vec![Block::Rule, Block::Paragraph]);
    assert!(leading.on_rule(0));
    leading.set_caret(4);
    assert!(leading.add_caret(0));
    assert_eq!(leading.carets(), vec![Caret::caret(4), Caret::caret(1)]);
    leading.set_caret(1);
    assert!(!leading.add_caret(0));
    leading.set_carets(Caret::caret(4), [Caret::caret(0)]);
    assert_eq!(leading.carets(), vec![Caret::caret(4), Caret::caret(1)]);

    // Direct `normalize_carets` snaps a collapsed secondary caret stranded on a rule.
    e.set_caret(0);
    e.secondary.push(SecondaryCaret::new(6, 6));
    e.normalize_carets();
    assert_eq!(e.carets(), vec![Caret::caret(0), Caret::caret(7)]);
    assert_eq!(e.blocks(), blocks.as_slice());

    // `set_blocks` promoting the primary caret's empty line snaps primary off `Block::Rule`.
    let mut primary_single = TextEdit::new("above\n\nbelow").rich();
    primary_single.set_caret(6);
    primary_single.set_blocks(blocks.clone());
    assert_eq!(primary_single.carets(), vec![Caret::caret(7)]);

    let mut primary_multi = TextEdit::new("above\n\nbelow").rich();
    primary_multi.set_caret(6);
    assert!(primary_multi.add_caret(0));
    primary_multi.set_blocks(blocks.clone());
    assert_eq!(primary_multi.carets(), vec![Caret::caret(7), Caret::caret(0)]);

    let mut primary_merge = TextEdit::new("above\n\nbelow").rich();
    primary_merge.set_caret(6);
    assert!(primary_merge.add_caret(7));
    primary_merge.set_blocks(blocks);
    assert_eq!(primary_merge.carets(), vec![Caret::caret(7)]);

    let mut primary_trailing = TextEdit::new("top\n").rich();
    primary_trailing.set_caret(4);
    primary_trailing.set_blocks(vec![Block::Paragraph, Block::Rule]);
    assert_eq!(primary_trailing.carets(), vec![Caret::caret(3)]);

    // All-rule documents keep the primary caret, reject collapsed secondary adds, and drop
    // collapsed secondary carets during normalization (while keeping non-empty selections).
    let mut all_rules = doc_with_rules("\n\n", vec![Block::Rule; 3]);
    assert_eq!(all_rules.carets(), vec![Caret::caret(2)]);
    assert!(!all_rules.add_caret(0));
    assert!(!all_rules.add_caret(1));
    assert!(!all_rules.add_selection(0, 0));
    assert_eq!(all_rules.carets(), vec![Caret::caret(2)]);
    all_rules.set_carets(Caret::caret(0), [Caret::caret(1), Caret::caret(2)]);
    assert_eq!(all_rules.carets(), vec![Caret::caret(0)]);
    all_rules.secondary.push(SecondaryCaret::new(1, 1));
    all_rules.normalize_carets();
    assert_eq!(all_rules.carets(), vec![Caret::caret(0)]);
    assert!(all_rules.add_selection(1, 2));
    assert_eq!(all_rules.carets(), vec![Caret::caret(0), Caret::selection(1, 2)]);

    let mut all_promoted = TextEdit::new("\n\n").rich();
    all_promoted.set_caret(1);
    assert!(all_promoted.add_caret(0));
    assert!(all_promoted.add_caret(2));
    all_promoted.set_blocks(vec![Block::Rule; 3]);
    assert_eq!(all_promoted.carets(), vec![Caret::caret(1)]);

    let mut solo_rule = doc_with_rules("", vec![Block::Rule]);
    assert!(!solo_rule.add_caret(0));
    assert_eq!(solo_rule.carets(), vec![Caret::caret(0)]);
}

#[test]
fn add_caret_above_and_below_skip_consecutive_rules_preserving_column_and_rule_blocks() {
    // Bytes: "alpha" 0..5, '\n' 5, rule 6 ('\n' 6), rule 7 ('\n' 7), "omega" 8..13.
    let blocks = vec![Block::Paragraph, Block::Rule, Block::Rule, Block::Paragraph];
    let mut down = doc_with_rules("alpha\n\n\nomega", blocks.clone());
    down.set_caret(3); // "alp|ha"
    assert!(down.add_caret_below(None));
    assert_eq!(down.carets(), vec![Caret::caret(3), Caret::caret(11)]);
    assert!(!down.add_caret_below(None));

    // Typing with both carets leaves both horizontal rules intact.
    down.key(&KeyEvent::from(Key::Text("X".into())), None);
    assert_eq!(down.text, "alpXha\n\n\nomeXga");
    assert_eq!(down.blocks(), blocks.as_slice());
    assert_eq!(down.carets(), vec![Caret::caret(4), Caret::caret(13)]);

    // Stepping upward skips consecutive rules and preserves character column.
    let mut up = doc_with_rules("alpha\n\n\nomega", blocks.clone());
    up.set_caret(11); // "ome|ga"
    assert!(up.add_caret_above(None));
    assert_eq!(up.carets(), vec![Caret::caret(11), Caret::caret(3)]);
    assert!(!up.add_caret_above(None));

    // UTF-8 character column is preserved across rules and clamped onto shorter lines.
    // Line 0: 'a' 0..1, 'é' 1..3, '🦀' 3..7, 'z' 7..8; rules at 9, 10; line 3 starts at 11.
    let mut utf8 = doc_with_rules("aé🦀z\n\n\nxé🦀w", blocks.clone());
    utf8.set_caret(3);
    assert!(utf8.add_caret_below(None));
    assert_eq!(utf8.carets(), vec![Caret::caret(3), Caret::caret(14)]);
    utf8.insert("!");
    assert_eq!(utf8.text, "aé!🦀z\n\n\nxé!🦀w");
    assert_eq!(utf8.blocks(), blocks.as_slice());

    let mut short = doc_with_rules("aé🦀z\n\n\nxy", blocks.clone());
    short.set_caret(7);
    assert!(short.add_caret_below(None));
    assert_eq!(short.carets(), vec![Caret::caret(7), Caret::caret(13)]);

    // Trailing and leading rule-only lines return `false` without altering carets or blocks.
    let trailing_blocks = vec![Block::Paragraph, Block::Rule, Block::Rule];
    let mut trailing = doc_with_rules("top\n\n", trailing_blocks.clone());
    trailing.set_caret(2);
    assert!(!trailing.add_caret_below(None));
    assert_eq!(trailing.carets(), vec![Caret::caret(2)]);
    assert_eq!(trailing.blocks(), trailing_blocks.as_slice());

    let leading_blocks = vec![Block::Rule, Block::Rule, Block::Paragraph];
    let mut leading = doc_with_rules("\n\nbot", leading_blocks.clone());
    leading.set_caret(4);
    assert!(!leading.add_caret_above(None));
    assert_eq!(leading.carets(), vec![Caret::caret(4)]);
    assert_eq!(leading.blocks(), leading_blocks.as_slice());

    // Layout-backed vertical stepping skips consecutive rules while preserving visual column.
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let mut laid = doc_with_rules("aaaaa\n\n\naaaaa", blocks.clone());
    let layout = ts.layout_rich(&laid.text, &[], style, 1.0, None);
    laid.set_caret(3);
    assert!(laid.add_caret_below(Some(&layout as &dyn rune_text_types::EditParagraph)));
    assert_eq!(laid.carets(), vec![Caret::caret(3), Caret::caret(11)]);
    assert!(!laid.add_caret_below(Some(&layout as &dyn rune_text_types::EditParagraph)));

    laid.set_caret(11);
    assert!(laid.add_caret_above(Some(&layout as &dyn rune_text_types::EditParagraph)));
    assert_eq!(laid.carets(), vec![Caret::caret(11), Caret::caret(3)]);

    let mut laid_trailing = doc_with_rules("aaaaa\n\n", trailing_blocks);
    let trailing_layout = ts.layout_rich(&laid_trailing.text, &[], style, 1.0, None);
    laid_trailing.set_caret(3);
    assert!(!laid_trailing.add_caret_below(Some(&trailing_layout as &dyn rune_text_types::EditParagraph)));
    assert_eq!(laid_trailing.carets(), vec![Caret::caret(3)]);

    let mut laid_leading = doc_with_rules("\n\naaaaa", leading_blocks);
    let leading_layout = ts.layout_rich(&laid_leading.text, &[], style, 1.0, None);
    laid_leading.set_caret(5);
    assert!(!laid_leading.add_caret_above(Some(&leading_layout as &dyn rune_text_types::EditParagraph)));
    assert_eq!(laid_leading.carets(), vec![Caret::caret(5)]);
}
