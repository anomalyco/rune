use rune_core::color::Color;
use rune_core::tok::TextStyle;

use super::{next_word_in, prev_word_in, runs, take_line_runs_stats};
use crate::{Block, Ime, Mark, RichStyle, TextEdit};

#[test]
fn word_motion_on_100k_space_line_segments_once_and_skips_space_interior() {
    let spaces = " ".repeat(100_000);
    let doc = format!("alpha{spaces}omega");
    let end = doc.len();
    let omega_start = 5 + 100_000;

    // Backward from after "omega" -> start of "omega" -> start of "alpha" (crosses 100k spaces).
    let _ = take_line_runs_stats();
    assert_eq!(prev_word_in(&doc, omega_start, &[]), 0);
    let (calls_back, seg_bytes_back) = take_line_runs_stats();
    assert_eq!(calls_back, 1, "prev_word_in across 100k spaces must compute line runs once");
    assert!(
        seg_bytes_back <= 32,
        "100k ASCII spaces should bypass byte-by-byte ICU segmentation (segmented {seg_bytes_back} bytes)"
    );
    assert_eq!(prev_word_in(&doc, end, &[]), omega_start);

    // Forward from 0 across "alpha" and 100k spaces.
    let _ = take_line_runs_stats();
    let fwd = next_word_in(&doc, 0, &[]);
    let (calls_fwd, seg_bytes_fwd) = take_line_runs_stats();
    assert_eq!(calls_fwd, 1, "next_word_in on one line must compute line runs once");
    assert!(seg_bytes_fwd <= 32);
    if cfg!(target_os = "macos") {
        assert_eq!(fwd, 5);
        let _ = take_line_runs_stats();
        assert_eq!(next_word_in(&doc, 5, &[]), end);
        let (calls_step2, seg_bytes_step2) = take_line_runs_stats();
        assert_eq!(calls_step2, 1);
        assert!(seg_bytes_step2 <= 32);
    } else {
        assert_eq!(fwd, omega_start);
    }

    // Pure 100k-space line after a newline stops at the line start on prev_word_in.
    let multi = format!("head\n{spaces}");
    let _ = take_line_runs_stats();
    assert_eq!(prev_word_in(&multi, multi.len(), &[]), 5);
    let (calls_multi, seg_bytes_multi) = take_line_runs_stats();
    assert_eq!(calls_multi, 1);
    assert_eq!(seg_bytes_multi, 0);

    // Stepping across multiple spaces + punctuation on one line still computes runs once.
    let many_ws = "word   \t   \u{00a0}   next";
    let _ = take_line_runs_stats();
    assert_eq!(prev_word_in(many_ws, many_ws.find("next").unwrap(), &[]), 0);
    let (calls_ws, _) = take_line_runs_stats();
    assert_eq!(calls_ws, 1);

    // Unicode edge cases: non-ASCII space before 128 ASCII spaces and WB4 combining mark after spaces.
    let en_quad = format!("\u{2000}{}ok", " ".repeat(128));
    assert_eq!(prev_word_in(&en_quad, en_quad.len() - 2, &[]), 0);
    let wb4 = format!("{}\u{0301} ok", " ".repeat(80));
    let short_wb4 = "   \u{0301} ok";
    assert_eq!(runs(&wb4).len(), runs(short_wb4).len());
}

#[test]
fn rich_display_specs_matches_with_and_without_ime_preedit() {
    let mut ed = TextEdit::new("bold line\ncode line\nlink line").rich();
    ed.set_selection(0, 4);
    ed.toggle_mark(Mark::Bold);
    ed.set_selection(20, 24);
    ed.set_link(Some("https://example.com"));
    ed.set_caret(12);
    ed.set_block(Block::Code);

    let base = TextStyle::new(14.0, 400.0);
    let rich = RichStyle {
        code_fg: Some(Color::WHITE),
        ..RichStyle::default()
    };

    let (spans_no_ime, strikes_no_ime, links_no_ime, blocks_no_ime) = ed.rich_display_specs(base, rich);
    assert_eq!(blocks_no_ime, vec![Block::Paragraph, Block::Code, Block::Paragraph]);
    assert_eq!(links_no_ime.len(), 1);
    assert!(strikes_no_ime.is_empty());
    assert!(spans_no_ime.iter().any(|s| s.mono && s.start == 10 && s.end == 19));

    // Active IME preedit splices into line 1 and widens its Block::Code mono span accordingly.
    ed.set_caret(14);
    ed.ime(&Ime::Preedit("XY".into(), Some((2, 2)), Vec::new()));
    let (spans_ime, _, _, blocks_ime) = ed.rich_display_specs(base, rich);
    assert_eq!(blocks_ime, vec![Block::Paragraph, Block::Code, Block::Paragraph]);
    assert!(spans_ime.iter().any(|s| s.mono && s.start == 10 && s.end == 21));
}
