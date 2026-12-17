use rune_core::color::Color;
use rune_core::tok::TextStyle;

use super::{
    CaretMove, classify_caret_key_on, next_word_in, next_word_in_on, next_word_in_on_with_half,
    prev_word_in, prev_word_in_with_half, runs, take_line_runs_stats,
};
use crate::{Block, Ime, Key, KeyEvent, KeyPlatform, Mark, Mods, RichStyle, TextEdit, prev_backspace};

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

#[test]
fn classify_caret_key_on_paragraph_platform_modifier_matrix() {
    let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
    let none = Mods::default();
    let shift = Mods { shift: true, ..none };
    let alt = Mods { alt: true, ..none };
    let alt_shift = Mods { alt: true, shift: true, ..none };
    let cmd = Mods { cmd: true, ..none };
    let cmd_shift = Mods { cmd: true, shift: true, ..none };
    let logo = Mods { logo: true, ..none };
    let ctrl_only = Mods { ctrl: true, ..none };
    let ctrl_cmd = Mods { ctrl: true, cmd: true, ..none };
    let ctrl_only_shift = Mods { ctrl: true, shift: true, ..none };
    let ctrl_cmd_shift = Mods { ctrl: true, cmd: true, shift: true, ..none };
    let alt_cmd = Mods { alt: true, cmd: true, ..none };
    let alt_logo = Mods { alt: true, logo: true, ..none };
    let alt_ctrl = Mods { alt: true, ctrl: true, ..none };
    let ctrl_logo = Mods { ctrl: true, logo: true, ..none };

    // macOS: Option+Up/Down (+Shift) are paragraph jumps; Cmd/Logo+Up/Down stay DocStart/DocEnd;
    // Option+Logo / Option+Cmd stay DocStart/DocEnd; Ctrl+Up/Down stay plain Up/Down.
    let mac = KeyPlatform::Mac;
    assert_eq!(classify_caret_key_on(&ev(Key::Up, alt), mac, false), Some((CaretMove::ParagraphUp, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, alt), mac, false), Some((CaretMove::ParagraphDown, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_shift), mac, false), Some((CaretMove::ParagraphUp, true)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_shift), mac, false), Some((CaretMove::ParagraphDown, true)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, cmd), mac, false), Some((CaretMove::DocStart, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, cmd), mac, false), Some((CaretMove::DocEnd, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, cmd_shift), mac, false), Some((CaretMove::DocStart, true)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, cmd_shift), mac, false), Some((CaretMove::DocEnd, true)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, logo), mac, false), Some((CaretMove::DocStart, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, logo), mac, false), Some((CaretMove::DocEnd, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_cmd), mac, false), Some((CaretMove::DocStart, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_cmd), mac, false), Some((CaretMove::DocEnd, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_logo), mac, false), Some((CaretMove::DocStart, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_logo), mac, false), Some((CaretMove::DocEnd, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_only), mac, false), Some((CaretMove::Up, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_only), mac, false), Some((CaretMove::Down, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_ctrl), mac, false), Some((CaretMove::Up, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_ctrl), mac, false), Some((CaretMove::Down, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Up, none), mac, false), Some((CaretMove::Up, false)));
    assert_eq!(classify_caret_key_on(&ev(Key::Down, shift), mac, false), Some((CaretMove::Down, true)));

    // Windows & Linux: Ctrl+Up/Down (+Shift, with or without `cmd`) are paragraph jumps;
    // Alt+Up/Down stay plain Up/Down; Ctrl+Alt and Ctrl+Logo are excluded; bare Cmd stays DocStart/DocEnd.
    for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
        assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_cmd), platform, false), Some((CaretMove::ParagraphUp, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_cmd), platform, false), Some((CaretMove::ParagraphDown, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_only), platform, false), Some((CaretMove::ParagraphUp, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_only), platform, false), Some((CaretMove::ParagraphDown, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_cmd_shift), platform, false), Some((CaretMove::ParagraphUp, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_cmd_shift), platform, false), Some((CaretMove::ParagraphDown, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_only_shift), platform, false), Some((CaretMove::ParagraphUp, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_only_shift), platform, false), Some((CaretMove::ParagraphDown, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, alt), platform, false), Some((CaretMove::Up, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, alt), platform, false), Some((CaretMove::Down, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_shift), platform, false), Some((CaretMove::Up, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_shift), platform, false), Some((CaretMove::Down, true)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, alt_ctrl), platform, false), Some((CaretMove::Up, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, alt_ctrl), platform, false), Some((CaretMove::Down, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, ctrl_logo), platform, false), Some((CaretMove::Up, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, ctrl_logo), platform, false), Some((CaretMove::Down, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, cmd), platform, false), Some((CaretMove::DocStart, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, cmd), platform, false), Some((CaretMove::DocEnd, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Up, none), platform, false), Some((CaretMove::Up, false)));
        assert_eq!(classify_caret_key_on(&ev(Key::Down, shift), platform, false), Some((CaretMove::Down, true)));
    }
}

#[test]
fn paragraph_navigation_concealed_newlines_and_crlf() {
    let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
    let opt = Mods { alt: true, ..Mods::default() };
    let ctrl_cmd = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let ctrl_shift = Mods { ctrl: true, cmd: true, shift: true, ..Mods::default() };

    // Directional snapping across concealed newlines prevents trapping the caret on either edge.
    let mut e = TextEdit::new("a\nbcde\nz").with_concealed([1..6]);
    e.set_caret(1);
    e.key_in_on(&ev(Key::Down, ctrl_cmd), None, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus), (6, 6), "Ctrl+Down must snap forward past concealed 1..6");
    e.key_in_on(&ev(Key::Down, ctrl_cmd), None, KeyPlatform::Linux);
    assert_eq!(e.focus, 7);
    e.key_in_on(&ev(Key::Down, ctrl_cmd), None, KeyPlatform::Linux);
    assert_eq!(e.focus, 8);
    e.set_caret(6);
    e.key_in_on(&ev(Key::Up, ctrl_cmd), None, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus), (1, 1), "Ctrl+Up must snap backward past concealed 1..6");
    e.key_in_on(&ev(Key::Up, ctrl_cmd), None, KeyPlatform::Linux);
    assert_eq!(e.focus, 0);
    e.set_caret(1);
    e.key_in_on(&ev(Key::Down, ctrl_shift), None, KeyPlatform::Linux);
    assert_eq!((e.anchor, e.focus), (1, 6));

    // macOS Option+Down/Up over concealed range hiding both newlines (`1..7`).
    let mut mac_c = TextEdit::new("a\nbcde\nz").with_concealed([1..7]);
    mac_c.set_caret(1);
    mac_c.key_in_on(&ev(Key::Down, opt), None, KeyPlatform::Mac);
    assert_eq!(mac_c.focus, 7);
    mac_c.key_in_on(&ev(Key::Down, opt), None, KeyPlatform::Mac);
    assert_eq!(mac_c.focus, 8);
    mac_c.set_caret(7);
    mac_c.key_in_on(&ev(Key::Up, opt), None, KeyPlatform::Mac);
    assert_eq!(mac_c.focus, 1);
    mac_c.key_in_on(&ev(Key::Up, opt), None, KeyPlatform::Mac);
    assert_eq!(mac_c.focus, 0);

    // CRLF consistency: macOS Option+Down lands before `\r\n` (never between `\r` and `\n`),
    // and both platforms skip `\r\n` cleanly across non-empty and empty paragraphs.
    let mut crlf = TextEdit::new("abc\r\ndef\r\nghi");
    crlf.set_caret(1);
    for exp in [3, 8, 13] {
        crlf.key_in_on(&ev(Key::Down, opt), None, KeyPlatform::Mac);
        assert_eq!(crlf.focus, exp);
    }
    crlf.set_caret(11);
    for exp in [10, 5, 0] {
        crlf.key_in_on(&ev(Key::Up, opt), None, KeyPlatform::Mac);
        assert_eq!(crlf.focus, exp);
    }
    crlf.set_caret(1);
    for exp in [5, 10, 13] {
        crlf.key_in_on(&ev(Key::Down, ctrl_cmd), None, KeyPlatform::Windows);
        assert_eq!(crlf.focus, exp);
    }

    let mut empty_crlf = TextEdit::new("abc\r\n\r\ndef");
    empty_crlf.set_caret(0);
    for exp in [3, 5, 10] {
        empty_crlf.key_in_on(&ev(Key::Down, opt), None, KeyPlatform::Mac);
        assert_eq!(empty_crlf.focus, exp);
    }
    empty_crlf.set_caret(0);
    for exp in [5, 7, 10] {
        empty_crlf.key_in_on(&ev(Key::Down, ctrl_cmd), None, KeyPlatform::Windows);
        assert_eq!(empty_crlf.focus, exp);
    }
    empty_crlf.set_caret(7);
    for exp in [5, 0] {
        empty_crlf.key_in_on(&ev(Key::Up, ctrl_cmd), None, KeyPlatform::Windows);
        assert_eq!(empty_crlf.focus, exp);
    }
}

#[test]
fn exported_backspace_and_word_stepping_never_panic_on_mid_utf8_or_oob_offsets() {
    let s = "aé日😀👨‍👩‍👧‍👦\r\nfoo";
    let len = s.len();
    let crlf_mid = s.find("\r\n").unwrap() + 1;
    let is_mid_crlf = |text: &str, at: usize| {
        let b = text.as_bytes();
        at > 0 && b.get(at - 1) == Some(&b'\r') && b.get(at) == Some(&b'\n')
    };
    let raw_pills = [
        (0, crlf_mid),
        (crlf_mid, len),
        (0, 0),
        (2, 2),
        (1, 2),
        (2, 1),
        (2, 5),
        (4, 8),
        (7, 12),
        (12, len + 10),
        (len + 2, len + 9),
        (usize::MAX, 0),
        (usize::MAX, usize::MAX),
    ];
    let norm_pills: Vec<(usize, usize)> = raw_pills
        .iter()
        .filter_map(|&(a, b)| {
            let ca = s.floor_char_boundary(a.min(len));
            let cb = s.floor_char_boundary(b.min(len));
            (ca < cb).then_some((ca, cb))
        })
        .collect();
    let empty_only_pills = [
        (0, 0),
        (1, 2),
        (4, 5),
        (9, 2),
        (len, len + 4),
        (usize::MAX, 1),
    ];
    let platforms = [KeyPlatform::Mac, KeyPlatform::Linux, KeyPlatform::Windows];

    for i in 0..=len + 8 {
        let clamped = s.floor_char_boundary(i.min(len));
        let bs = prev_backspace(s, i);
        assert!(bs <= clamped && s.is_char_boundary(bs), "prev_backspace({i}) = {bs}");
        assert_eq!(bs, prev_backspace(s, clamped), "prev_backspace({i}) must match clamped {clamped}");

        let pw_empty = prev_word_in(s, i, &[]);
        assert!(pw_empty <= clamped && s.is_char_boundary(pw_empty) && !is_mid_crlf(s, pw_empty), "prev_word_in({i}, &[]) = {pw_empty}");
        assert_eq!(pw_empty, prev_word_in(s, clamped, &[]));
        assert_eq!(prev_word_in(s, i, &empty_only_pills), pw_empty);

        let pw_pills = prev_word_in(s, i, &raw_pills);
        assert!(pw_pills <= clamped && s.is_char_boundary(pw_pills) && !is_mid_crlf(s, pw_pills), "prev_word_in({i}, raw) = {pw_pills}");
        assert_eq!(pw_pills, prev_word_in(s, clamped, &norm_pills));

        let nw_cur = next_word_in(s, i, &raw_pills);
        assert!(nw_cur >= clamped && nw_cur <= len && s.is_char_boundary(nw_cur) && !is_mid_crlf(s, nw_cur));

        for platform in platforms {
            let nw_empty = next_word_in_on(s, i, &[], platform);
            assert!(nw_empty >= clamped && nw_empty <= len && s.is_char_boundary(nw_empty) && !is_mid_crlf(s, nw_empty));
            assert_eq!(nw_empty, next_word_in_on(s, clamped, &[], platform));
            assert_eq!(next_word_in_on(s, i, &empty_only_pills, platform), nw_empty);

            let nw_pills = next_word_in_on(s, i, &raw_pills, platform);
            assert!(nw_pills >= clamped && nw_pills <= len && s.is_char_boundary(nw_pills) && !is_mid_crlf(s, nw_pills));
            assert_eq!(nw_pills, next_word_in_on(s, clamped, &norm_pills, platform));
        }
    }

    assert_eq!(prev_backspace(s, usize::MAX), prev_backspace(s, len));
    assert_eq!(prev_backspace("", 5), 0);
    assert_eq!(prev_backspace("aé\r\n", 99), "aé".len());
    assert_eq!(prev_word_in("", 5, &[(0, 9), (3, 1)]), 0);
    assert_eq!(next_word_in_on("", 5, &[(0, 9), (3, 1)], KeyPlatform::Mac), 0);

    // Forward and backward word navigation never land strictly between `\r` and `\n`.
    for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
        assert_eq!(next_word_in_on("ab\r\ncd", 0, &[], platform), 2);
        assert_eq!(next_word_in_on("ab\r\ncd", 2, &[], platform), 4);
        assert_eq!(next_word_in_on("ab\r\ncd", 3, &[], platform), 4);
        assert_eq!(next_word_in_on("ab \r\ncd", 2, &[], platform), 3);
        assert_eq!(next_word_in_on("ab \r\ncd", 3, &[], platform), 5);
        assert_eq!(next_word_in_on("ab\r\ncd", 0, &[(0, 3)], platform), 4);
    }
    assert_eq!(next_word_in_on("ab\r\ncd", 2, &[], KeyPlatform::Mac), 6);
    assert_eq!(next_word_in_on("ab\r\ncd", 3, &[], KeyPlatform::Mac), 6);
    assert_eq!(prev_word_in("ab\r\ncd", 3, &[]), 0);
    assert_eq!(prev_word_in("xy\r\nab\r\ncd", 7, &[]), 4);
    assert_eq!(prev_word_in("ab\r\ncd", 6, &[(3, 6)]), 2);
    assert_eq!(prev_word_in("\r\ncd", 1, &[]), 0);
}

#[test]
fn word_motion_on_100k_prose_line_segments_only_local_window() {
    let doc = "alpha beta gamma delta ".repeat(4_500);
    for &pos in &[0, 7, doc.len() / 2, doc.len() - 3, doc.len()] {
        let _ = take_line_runs_stats();
        let _ = prev_word_in(&doc, pos, &[]);
        let (calls, seg_bytes) = take_line_runs_stats();
        assert!(calls <= 1, "prev pos={pos} calls={calls}");
        assert!(seg_bytes <= 1024, "prev pos={pos} seg_bytes={seg_bytes}");
        for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
            let _ = take_line_runs_stats();
            let _ = next_word_in_on(&doc, pos, &[], platform);
            let (calls, seg_bytes) = take_line_runs_stats();
            assert!(calls <= 1, "next {platform:?} pos={pos} calls={calls}");
            assert!(seg_bytes <= 1024, "next {platform:?} pos={pos} seg_bytes={seg_bytes}");
        }
    }
}

#[test]
fn windowed_word_motion_matches_full_line_across_unicode_and_pills() {
    let pad = "alpha beta gamma delta ".repeat(16);
    let sample = format!(
        "{pad}foo.bar a:b 1.5 1,000.50 can't foo   bar\t\u{00a0}baz a \u{0301} b \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} \u{1F1FA}\u{1F1F8}\u{1F1EC}\u{1F1E7} 日本語 ภาษาไทย {pad}\r\nnext   line\n\r\n{pad}end"
    );
    let p_a = sample.find("foo.bar").unwrap();
    let p_b = sample.find("日本語").unwrap();
    let pills = [(p_a, p_a + 7), (p_b, p_b + "日本語".len())];
    for (i, _) in sample.char_indices().chain([(sample.len(), '\0')]) {
        let want_prev = prev_word_in_with_half(&sample, i, &pills, usize::MAX);
        assert_eq!(prev_word_in_with_half(&sample, i, &pills, 8), want_prev, "prev half=8 @{i}");
        assert_eq!(prev_word_in(&sample, i, &pills), want_prev, "prev default @{i}");
        for platform in [KeyPlatform::Mac, KeyPlatform::Windows] {
            let want_next = next_word_in_on_with_half(&sample, i, &pills, platform, usize::MAX);
            assert_eq!(next_word_in_on_with_half(&sample, i, &pills, platform, 8), want_next, "next {platform:?} half=8 @{i}");
            assert_eq!(next_word_in_on(&sample, i, &pills, platform), want_next, "next {platform:?} default @{i}");
        }
    }
    // VT (`0x0b`) must coalesce with a trailing ASCII space instead of splitting at the window edge.
    let vt = format!("{} foo", "\x0b".repeat(256));
    assert_eq!(next_word_in_on(&vt, 0, &[], KeyPlatform::Windows), 257);
    assert_eq!(next_word_in_on(&vt, 0, &[], KeyPlatform::Mac), vt.len());
    assert_eq!(
        next_word_in_on(&vt, 0, &[], KeyPlatform::Windows),
        next_word_in_on_with_half(&vt, 0, &[], KeyPlatform::Windows, usize::MAX),
    );
}
