use std::hash::{BuildHasher, RandomState};

use rune::color::hex;
use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, col};

use super::*;
use crate::Kit;

#[test]
fn ansi_log_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AnsiLog>();
    assert_send_sync::<AnsiLine>();
    assert_send_sync::<AnsiPalette>();
}

#[test]
fn plain_lines_keep_empty_runs() {
    let log = AnsiLog::parse("alpha\nbeta\ngamma\n");
    assert_eq!(log.line_count(), 3);
    assert!(log.has_trailing_newline());
    assert_eq!(log.plain_text(), "alpha\nbeta\ngamma\n");
    for line in log.lines() {
        assert!(line.is_plain());
        assert!(line.runs().is_empty());
        assert_eq!(line.runs.capacity(), 0, "plain lines must not allocate runs");
    }
}

#[test]
fn chunk_splits_at_every_single_byte_match_single_shot() {
    let sample = concat!(
        "\x1b[1;32mPASS\x1b[0m café ",
        "\x1b[38;5;196m256-red\x1b[39m ",
        "\x1b[38;2;12;180;255;48;2;10;20;30mrgb\x1b[0m\r\n",
        "\x1b[3;4;9;53mdecor\x1b[23;24;29;55m plain\n",
        "\x1b[4:2;58:2::255:128:0mdbl\x1b[0m ",
        "\x1b]8;;https://example.com/path?a=1&b=2\x07click\x1b]8;;\x07 ",
        "\x1b]8;;https://example.org\x1b\\st-link\x1b]8;;\x1b\\\n",
        "progress 10%\rprogress 50%\r\x1b[36mdone!\x1b[0m\r\n",
        "\x1b[31mcross-line\nstill-red\x1b[0m tail 😀\n",
        "trailing \x1b[33myellow \x1b[38;5;"
    );

    let expected = AnsiLog::parse(sample);
    let expected_lines: Vec<(&str, &[AnsiRun])> =
        expected.lines().map(|l| (l.text(), l.runs())).collect();

    // Every single UTF-8 char-boundary 2-way split with `push(&str)`.
    for (idx, _) in sample.char_indices() {
        let mut inc = AnsiLog::new();
        inc.push(&sample[..idx]);
        inc.push(&sample[idx..]);
        inc.finish();
        assert_eq!(inc.plain_text(), expected.plain_text(), "str split at {idx}");
        let got: Vec<(&str, &[AnsiRun])> = inc.lines().map(|l| (l.text(), l.runs())).collect();
        assert_eq!(got, expected_lines, "runs differ at str split {idx}");
        assert_eq!(inc.has_trailing_newline(), expected.has_trailing_newline());
    }

    // 1-byte-at-a-time streaming (including mid-UTF-8 and mid-CSI/OSC/CRLF) via `push_bytes`.
    let mut byte_by_byte = AnsiLog::new();
    for b in sample.as_bytes() {
        byte_by_byte.push_bytes(&[*b]);
    }
    byte_by_byte.finish();
    assert_eq!(byte_by_byte.plain_text(), expected.plain_text());
    let got_bytes: Vec<(&str, &[AnsiRun])> =
        byte_by_byte.lines().map(|l| (l.text(), l.runs())).collect();
    assert_eq!(got_bytes, expected_lines);
}

#[test]
fn push_bytes_replaces_invalid_utf8_consistently() {
    let raw: &[u8] = b"ok \xE2\x82a \xFF \xF0\x9F\x98\x80 end \xE2\x82";
    let single = AnsiLog::parse_bytes(raw);

    let mut streamed = AnsiLog::new();
    for &b in raw {
        streamed.push_bytes(&[b]);
    }
    streamed.finish();

    assert_eq!(streamed.plain_text(), single.plain_text());
    assert_eq!(single.plain_text(), "ok \u{FFFD}a \u{FFFD} 😀 end \u{FFFD}");
}

#[test]
fn sgr_colors_16_256_truecolor_and_attributes() {
    let input = concat!(
        "\x1b[31mred\x1b[91mbred\x1b[42mbg\x1b[104mbbg\x1b[0m",
        "\x1b[38;5;16mblk\x1b[38;5;208morg\x1b[38;5;244mgry\x1b[0m",
        "\x1b[38;2;255;128;0;48;2;16;32;64mtrue\x1b[0m",
        "\x1b[1;2;3;4;7;9;53mall\x1b[22;23;24;27;29;55mnone",
        "\x1b[21mdbl\x1b[58;5;201mpinkul\x1b[59;24m",
        "\x1b[38:2::10:20:30;48:5:232mcolon\x1b[0m",
        "\x1b[38:2:40:50:60mshort\x1b[0m",
        "\x1b[;1memptyreset\x1b[mplain"
    );
    let log = AnsiLog::parse(input);
    let line = log.line(0).expect("line 0");
    assert_eq!(
        line.text(),
        "redbredbgbbgblkorggrytrueallnonedblpinkulcolonshortemptyresetplain"
    );

    let runs = line.runs();
    assert_eq!(runs[0].style.fg, Some(AnsiColor::Indexed(1)));
    assert_eq!(runs[1].style.fg, Some(AnsiColor::Indexed(9)));
    assert_eq!(runs[2].style.bg, Some(AnsiColor::Indexed(2)));
    assert_eq!(runs[3].style.bg, Some(AnsiColor::Indexed(12)));
    assert_eq!(runs[4].style.fg, Some(AnsiColor::Indexed(16)));
    assert_eq!(runs[5].style.fg, Some(AnsiColor::Indexed(208)));
    assert_eq!(runs[6].style.fg, Some(AnsiColor::Indexed(244)));
    assert_eq!(runs[7].style.fg, Some(AnsiColor::Rgb(255, 128, 0)));
    assert_eq!(runs[7].style.bg, Some(AnsiColor::Rgb(16, 32, 64)));

    let all = runs[8].style;
    assert!(all.bold && all.dim && all.italic && all.inverse && all.strikethrough && all.overline);
    assert_eq!(all.underline, AnsiUnderline::Single);

    let dbl = runs[9].style;
    assert_eq!(dbl.underline, AnsiUnderline::Double);
    let pink = runs[10].style;
    assert_eq!(pink.underline, AnsiUnderline::Double);
    assert_eq!(pink.underline_color, Some(AnsiColor::Indexed(201)));

    assert_eq!(runs[11].style.fg, Some(AnsiColor::Rgb(10, 20, 30)));
    assert_eq!(runs[11].style.bg, Some(AnsiColor::Indexed(232)));
    assert_eq!(runs[12].style.fg, Some(AnsiColor::Rgb(40, 50, 60)));
    assert!(runs[13].style.bold && runs[13].style.fg.is_none());

    // Verify xterm cube/grayscale and sRGB->linear decoding.
    assert_eq!(AnsiPalette::xterm_rgb(0), None);
    assert_eq!(AnsiPalette::xterm_rgb(15), None);
    assert_eq!(AnsiPalette::xterm_rgb(16), Some((0, 0, 0)));
    assert_eq!(AnsiPalette::xterm_rgb(196), Some((255, 0, 0)));
    assert_eq!(AnsiPalette::xterm_rgb(208), Some((255, 135, 0)));
    assert_eq!(AnsiPalette::xterm_rgb(231), Some((255, 255, 255)));
    assert_eq!(AnsiPalette::xterm_rgb(232), Some((8, 8, 8)));
    assert_eq!(AnsiPalette::xterm_rgb(255), Some((238, 238, 238)));

    let pal = AnsiPalette::neutral(true);
    let decoded = pal.resolve(AnsiColor::Rgb(0x38, 0xbd, 0xf8));
    let expected = hex("#38bdf8").expect("valid hex");
    assert!((decoded.r - expected.r).abs() < 1e-6);
    assert!((decoded.g - expected.g).abs() < 1e-6);
    assert!((decoded.b - expected.b).abs() < 1e-6);
}

#[test]
fn resolve_inverse_dim_hidden_and_decorations() {
    let pal = AnsiPalette::neutral(true)
        .with_default_fg(Color::WHITE)
        .with_default_bg(Color::BLACK)
        .with_dim_alpha(0.5);
    let log = AnsiLog::parse("\x1b[7minv\x1b[0m\x1b[2mdim\x1b[0m\x1b[8mhid\x1b[0m\x1b[9;53;21mdec\x1b[0m");
    let resolved = log.line(0).expect("line 0").resolve(&pal);

    // inv: fg becomes default_bg, bg becomes default_fg.
    assert_eq!(resolved.spans[0].start, 0);
    assert_eq!(resolved.spans[0].end, 3);
    assert_eq!(resolved.spans[0].color, Some(Color::BLACK));
    assert_eq!(resolved.spans[0].bg, Some(Color::WHITE));

    // dim: default_fg alpha scaled by dim_alpha.
    assert_eq!(resolved.spans[1].start, 3);
    assert_eq!(resolved.spans[1].end, 6);
    assert_eq!(resolved.spans[1].color, Some(Color::WHITE.alpha(0.5)));

    // hidden: transparent ink while plain text stays copyable.
    assert_eq!(resolved.spans[2].color, Some(Color::TRANSPARENT));

    // strike + overline + double underline emitted into separate decoration vectors.
    assert_eq!(resolved.strikes, vec![(9, 12, None)]);
    assert_eq!(resolved.overlines, vec![(9, 12, None)]);
    assert_eq!(resolved.double_underlines, vec![(9, 12, None)]);
    assert_eq!(log.plain_text(), "invdimhiddec");
}

#[test]
fn active_style_persists_across_lines_and_chunks() {
    let mut log = AnsiLog::new();
    log.push("\x1b[1;34mline ");
    log.push("one\nline two\n");
    log.push("\x1b[0mplain");
    log.finish();

    assert_eq!(log.line_count(), 3);
    let l0 = log.line(0).unwrap();
    let l1 = log.line(1).unwrap();
    let l2 = log.line(2).unwrap();
    assert_eq!(l0.text(), "line one");
    assert_eq!(l0.runs().len(), 1, "adjacent identical chunks coalesce into one run");
    assert_eq!(l0.runs()[0].start, 0);
    assert_eq!(l0.runs()[0].end, 8);
    assert!(l0.runs()[0].style.bold);
    assert_eq!(l1.text(), "line two");
    assert_eq!(l1.runs().len(), 1);
    assert_eq!(l1.runs()[0].style, l0.runs()[0].style);
    assert_eq!(l2.text(), "plain");
    assert!(l2.is_plain());
}

#[test]
fn non_sgr_csi_osc_dcs_and_2byte_escapes_are_stripped() {
    let input = concat!(
        "\x1b]0;Window Title\x07",
        "\x1b]8;id=1;https://example.com\x07link-bel\x1b]8;;\x07 ",
        "\x1b]8;;https://example.com\x1b\\link-st\x1b]8;;\x1b\\ ",
        "\x1b[2J\x1b[H\x1b[?25l\x1b[1A\x1b[3B\x1b(B",
        "\x1bP1$r0m\x1b\\",
        "\x1b_Gi=1;AAAA\x1b\\",
        "\x1b7saved\x1b8",
        "\x1b[?4m\x1b[>4;2mclean"
    );
    let log = AnsiLog::parse(input);
    assert_eq!(log.plain_text(), "link-bel link-st savedclean");
    assert!(!log.plain_text().contains('\x1b'));
}

#[test]
fn malformed_and_unterminated_escapes_stay_bounded_without_panicking() {
    // Huge unterminated CSI stays strictly bounded by max_escape_bytes.
    let mut log = AnsiLog::new().max_escape_bytes(16);
    log.push("\x1b[");
    assert!(log.has_pending_escape());
    for _ in 0..500 {
        log.push("1;");
        assert!(log.pending_escape_bytes() <= 16, "pending buffer must stay capped");
    }
    log.finish();
    assert!(!log.has_pending_escape());
    assert!(!log.plain_text().contains('\x1b'));

    // Huge unterminated OSC stays bounded and recovers.
    let mut osc = AnsiLog::new().max_escape_bytes(32);
    osc.push("\x1b]8;;");
    let big = "a".repeat(2048);
    osc.push(&big);
    assert!(osc.pending_escape_bytes() <= 32);
    osc.finish();
    assert!(!osc.plain_text().contains('\x1b'));

    // Newline inside unterminated OSC recovers immediately without swallowing subsequent lines.
    let osc_nl = AnsiLog::parse("before\x1b]0;broken\nafter\n");
    assert_eq!(osc_nl.line_count(), 2);
    assert_eq!(osc_nl.line(1).unwrap().text(), "after");
    assert!(!osc_nl.plain_text().contains('\x1b'));

    // Out-of-range RGB values must NOT leak trailing numbers into subsequent SGR codes.
    let bad_rgb = AnsiLog::parse("\x1b[38;2;300;1;2mnormal\x1b[38;5;999mstill\x1b[38;2;1mtrunc\x1b[999999999999999999mhi");
    assert_eq!(bad_rgb.plain_text(), "normalstilltrunchi");
    assert!(bad_rgb.line(0).unwrap().is_plain());

    // ESC cancelling an incomplete CSI applies the new valid SGR.
    let cancel = AnsiLog::parse("\x1b[31\x1b[32mok");
    assert_eq!(cancel.plain_text(), "ok");
    assert_eq!(cancel.line(0).unwrap().runs()[0].style.fg, Some(AnsiColor::Indexed(2)));

    // CAN (0x18) cancels active escape cleanly.
    let can = AnsiLog::parse("a\x1b[31\x18b");
    assert_eq!(can.plain_text(), "ab");
    assert!(can.line(0).unwrap().is_plain());

    // Unterminated trailing CSI flushed on finish without raw ESC.
    let mut tail = AnsiLog::new();
    tail.push("hi \x1b[31");
    assert_eq!(tail.plain_text(), "hi ");
    assert!(tail.has_pending_escape());
    tail.finish();
    assert!(!tail.has_pending_escape());
    assert_eq!(tail.plain_text(), "hi [31");
    assert!(!tail.plain_text().contains('\x1b'));
}

#[test]
fn carriage_return_overwrite_and_crlf_handling() {
    // Progress bar overwrite across chunks.
    let mut log = AnsiLog::new();
    log.push("Downloading 10% [==        ]\r");
    // Trailing CR alone does not erase visible progress before replacement arrives.
    assert_eq!(log.line(0).unwrap().text(), "Downloading 10% [==        ]");
    log.push("Downloading 50% [=====     ]\r");
    log.push("\x1b[32mDone\x1b[0m\r");
    log.push("\nNext line\r\x1b[0m\n");
    log.push("Erase me\x1b[2KFresh\n");
    log.push("Clear after cr\r\x1b[K");
    log.finish();

    assert_eq!(log.line_count(), 4);
    assert_eq!(log.line(0).unwrap().text(), "Done");
    assert_eq!(log.line(0).unwrap().runs()[0].style.fg, Some(AnsiColor::Indexed(2)));
    assert_eq!(log.line(1).unwrap().text(), "Next line");
    assert_eq!(log.line(2).unwrap().text(), "Fresh");
    assert_eq!(log.line(3).unwrap().text(), "");

    // Trailing CR followed by finish keeps the line intact.
    let trail = AnsiLog::parse("keep me\r");
    assert_eq!(trail.plain_text(), "keep me");

    // Disabled overwrite_cr strips bare CR without erasing earlier text.
    let mut no_ow = AnsiLog::new().overwrite_cr(false);
    no_ow.push("foo\rbar\r\nbaz");
    no_ow.finish();
    assert_eq!(no_ow.line_count(), 2);
    assert_eq!(no_ow.line(0).unwrap().text(), "foobar");
    assert_eq!(no_ow.line(1).unwrap().text(), "baz");
}

#[test]
fn max_lines_ring_buffer_evicts_oldest_and_preserves_line_numbers() {
    let mut log = AnsiLog::with_max_lines(3);
    let v0 = log.structure_version();
    log.push("line 1\nline 2\nline 3\n");
    assert_eq!(log.structure_version(), v0, "pure appends must not bump structure_version");
    assert_eq!(log.line_count(), 3);
    assert_eq!(log.evicted_lines(), 0);

    // Overwriting current open line must not evict older lines.
    log.push("temp 4\rfinal 4\n");
    assert_eq!(log.line_count(), 3);
    assert_eq!(log.evicted_lines(), 1);
    assert!(log.structure_version() > v0, "eviction must bump structure_version");
    assert_eq!(log.line(0).unwrap().line_number(), 2);
    assert_eq!(log.line(0).unwrap().text(), "line 2");
    assert_eq!(log.line(2).unwrap().line_number(), 4);
    assert_eq!(log.line(2).unwrap().text(), "final 4");
    assert_eq!(log.row_key(0).as_deref(), Some("l-1"));

    // Shrinking cap dynamically evicts excess lines immediately.
    let v1 = log.structure_version();
    log.set_max_lines(Some(1));
    assert_eq!(log.line_count(), 1);
    assert_eq!(log.evicted_lines(), 3);
    assert!(log.structure_version() > v1);
    assert_eq!(log.line(0).unwrap().text(), "final 4");
    assert_eq!(log.line(0).unwrap().line_number(), 4);

    // Zero cap drops everything safely.
    let mut zero = AnsiLog::with_max_lines(0);
    zero.push("ignored\nlines\n");
    assert!(zero.is_empty());
    assert_eq!(zero.evicted_lines(), 2);
}

#[test]
fn palette_adapts_to_light_and_dark_kits_and_hashes_consistently() {
    let dark = AnsiPalette::from_kit(&Kit::neutral(true));
    let light = AnsiPalette::from_kit(&Kit::neutral(false));
    assert_ne!(dark.colors, light.colors);
    assert_ne!(dark.default_fg, light.default_fg);
    assert_ne!(dark.default_bg, light.default_bg);

    let custom = dark.with_color(1, Color::WHITE).with_dim_alpha(0.4);
    assert_eq!(custom.colors[1], Color::WHITE);
    assert!((custom.dim_alpha - 0.4).abs() < 1e-6);

    let rs = RandomState::new();
    assert_eq!(rs.hash_one(dark.with_dim_alpha(0.0)), rs.hash_one(dark.with_dim_alpha(-0.0)));
    assert_ne!(rs.hash_one(dark), rs.hash_one(light));
}

#[test]
fn slice_lines_copy_virtual_range_and_find_matches() {
    let log = AnsiLog::parse("\x1b[32mHello café\x1b[0m\nMiddle LINE\n\x1b[31mEnd line\x1b[0m\n");
    assert_eq!(log.slice_lines(0, 6, 0, 11).as_deref(), Some("café"));
    assert_eq!(log.slice_lines(0, 6, 2, 3).as_deref(), Some("café\nMiddle LINE\nEnd"));
    assert_eq!(log.slice_lines(3, 0, 3, 0), None);

    // Clamping mid-UTF-8 byte offsets safely rounds down to char boundaries.
    assert_eq!(log.slice_lines(0, 10, 0, 11).as_deref(), Some("é"));

    let folded = log.find_matches("line", false);
    assert_eq!(folded.len(), 2);
    assert_eq!(folded[0], AnsiMatch { line: 1, range: 7..11 });
    assert_eq!(folded[1], AnsiMatch { line: 2, range: 4..8 });

    let exact = log.find_matches("LINE", true);
    assert_eq!(exact, vec![AnsiMatch { line: 1, range: 7..11 }]);

    // Accent-folded Unicode match via rune-kit's Fold.
    let accent = log.find_matches("cafe", false);
    assert_eq!(accent.len(), 1);
    assert_eq!(accent[0].line, 0);
}

#[test]
fn ansi_log_view_headless_select_and_copy_strips_escapes_and_gutter() {
    struct App {
        log: AnsiLog,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            AnsiLogView::new(&s.log)
                .line_numbers(true)
                .search_query("warn")
                .active_match(Some(0))
                .height(200.0)
                .label("Build output")
                .build(&k)
                .key("ansi"),
        )
    }

    let log = AnsiLog::parse("\x1b[32mOK\x1b[0m build\n\x1b[33mWARN\x1b[0m unused var\n");
    let mut rt = Runtime::new(App { log }, view, (480.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    rt.update(|_, tx| tx.select_all_text("ansi/scroll/body/scroll-x/pane/content"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);

    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(copied, "OK build\nWARN unused var\n");
    assert!(!copied.contains('\x1b'));
}

#[test]
fn virtual_log_view_mounts_window_follows_tail_and_copies_clean_text() {
    struct App {
        log: AnsiLog,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            LogView::new(|st: &App| &st.log)
                .stick_bottom(true)
                .line_numbers(true)
                .wrap(true)
                .search_query("row")
                .active_match_at(Some((0, 0)))
                .height(120.0)
                .label("Stream log")
                .build(s, &k)
                .key("vlog"),
        )
    }

    // Small log: verify multi-line cross-row copy strips ANSI escapes AND excludes line numbers.
    let small = AnsiLog::parse("\x1b[31mrow one\x1b[0m\n\x1b[1;34mrow two\x1b[0m\nplain three\n");
    let mut rt_small = Runtime::new(App { log: small }, view, (420.0, 180.0), Env::new(true, 1.0));
    rt_small.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt_small.use_clipboard(&clipboard);

    rt_small.update(|_, tx| tx.select_all_text("vlog/scroll/rows"));
    rt_small.frame(1.0 / 60.0);
    rt_small.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt_small.frame(1.0 / 60.0);

    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(copied, "row one\nrow two\nplain three");
    assert!(!copied.contains('\x1b'));

    let vrange = rt_small.virtual_document_selection().expect("virtual selection range");
    assert_eq!(rt_small.state.log.copy_virtual_range(&vrange).as_deref(), Some("row one\nrow two\nplain three"));

    // Large log (500 lines): verify virtualization mounts only a window of rows, not all 500.
    let mut large = AnsiLog::with_max_lines(500);
    for i in 0..600 {
        large.push(&format!("\x1b[90m[{i:04}]\x1b[0m \x1b[32mINFO\x1b[0m row {i}\n"));
    }
    large.finish();
    assert_eq!(large.line_count(), 500);
    assert_eq!(large.evicted_lines(), 100);

    let mut rt_large = Runtime::new(App { log: large }, view, (420.0, 180.0), Env::new(true, 1.0));
    rt_large.frame(0.0);
    let mounted_texts = rt_large
        .elements()
        .iter()
        .filter(|e| e.path.ends_with("/cell/text"))
        .count();
    assert!(mounted_texts > 0 && mounted_texts < 120, "expected virtualized window, got {mounted_texts} mounted rows");

    // Incremental append while pinned at bottom updates cleanly without panics.
    rt_large.update(|s, _| {
        s.log.push("\x1b[33mWARN\x1b[0m appended tail line\n");
    });
    rt_large.frame(1.0 / 60.0);
    assert_eq!(rt_large.state.log.line_count(), 500);
    assert_eq!(rt_large.state.log.evicted_lines(), 101);
}

#[test]
fn resolve_with_options_enforces_span_budget_and_bold_weight() {
    let pal = AnsiPalette::neutral(true);
    let log = AnsiLog::parse(concat!(
        "\x1b[1;31;9;53;21mone\x1b[0m ",
        "\x1b[32mtwo\x1b[0m\n",
        "\x1b[33mthree\x1b[0m ",
        "\x1b[34mfour\x1b[0m\n",
    ));
    let expected_plain = log.plain_text();
    assert_eq!(expected_plain, "one two\nthree four\n");

    // Full resolution counts spans + strikes + overlines + double_underlines (4 + 1 + 1 + 1 = 7).
    let (full_text, full) = log.resolve_with_options(&pal, 500.0, None);
    assert_eq!(full_text, expected_plain);
    assert_eq!(full.entry_count(), 7);
    assert_eq!(full.spans[0].weight, Some(500.0), "explicit bold_weight < 600.0 must be honored directly");

    // Non-finite falls back to 600.0; out-of-range clamps to 100.0..=900.0.
    let line0 = log.line(0).expect("line 0");
    assert_eq!(line0.resolve_with_options(&pal, f32::NAN, None).spans[0].weight, Some(600.0));
    assert_eq!(line0.resolve_with_options(&pal, 40.0, None).spans[0].weight, Some(100.0));
    assert_eq!(line0.resolve_with_options(&pal, 999.0, None).spans[0].weight, Some(900.0));

    // Every span_budget cap preserves 100% of decoded plain text and bounds entry_count().
    for budget in [0usize, 1, 2, 3, 5, 7, 20] {
        let (txt, res) = log.resolve_with_options(&pal, 520.0, Some(budget));
        assert_eq!(txt, expected_plain, "plain text must stay intact at budget {budget}");
        assert_eq!(res.entry_count(), budget.min(7), "entry_count mismatch at budget {budget}");
        let line_res = line0.resolve_with_options(&pal, 520.0, Some(budget));
        assert_eq!(line_res.entry_count(), budget.min(5), "line entry_count mismatch at budget {budget}");
    }
}

#[test]
fn ansi_log_view_bold_weight_span_budget_and_internal_scroll() {
    struct App {
        log: AnsiLog,
        wrap: bool,
        line_numbers: bool,
        internal_scroll: bool,
        bold_weight: f32,
        span_budget: Option<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let pal = AnsiPalette::neutral(true)
            .with_default_fg(Color::WHITE)
            .with_color(1, Color::p3(0.95, 0.2, 0.2))
            .with_color(2, Color::p3(0.2, 0.9, 0.3));
        let mut v = AnsiLogView::new(&s.log)
            .palette(pal)
            .bold_weight(s.bold_weight)
            .wrap(s.wrap)
            .line_numbers(s.line_numbers)
            .internal_scroll(s.internal_scroll)
            .height(90.0);
        if let Some(budget) = s.span_budget {
            v = v.span_budget(budget);
        }
        col().key("outer").size(200.0, 110.0).scroll_xy().child(v.build(&k).key("ansi"))
    }

    let wide = format!("\x1b[1;31mBOLD\x1b[0m \x1b[32m{}\x1b[0m", "0123456789".repeat(8));
    let mut log = AnsiLog::new();
    log.push(&format!("{wide}\n"));
    for i in 1..10 {
        log.push(&format!("\x1b[31mr{i}\x1b[0m \x1b[32mg{i}\x1b[0m\n"));
    }
    log.finish();

    let mut rt = Runtime::new(
        App {
            log,
            wrap: false,
            line_numbers: false,
            internal_scroll: false,
            bold_weight: 500.0,
            span_budget: Some(2),
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    let snap = rt.frame_snapshot(0.0).snapshot;
    let els = rt.elements();

    // internal_scroll(false): omits inner scroll/scroll-x wrappers and outer rounded clip, expanding to natural size.
    assert!(els.iter().all(|e| e.key.as_deref() != Some("scroll")));
    assert!(els.iter().all(|e| e.key.as_deref() != Some("scroll-x")));
    let ansi_el = els.iter().find(|e| e.key.as_deref() == Some("ansi")).expect("ansi root");
    let has_root_rounded_clip = snap.commands.iter().any(|cmd| {
        matches!(cmd, PaintCommand::PushClip(b) if b.radii.iter().any(|&r| r > 0.0) && (b.rect[0] - ansi_el.rect[0]).abs() < 1.0)
    });
    assert!(!has_root_rounded_clip, "internal_scroll(false) must omit outer clip_rounded");
    let content_el = els.iter().find(|e| e.key.as_deref() == Some("content")).expect("content el");
    assert!(content_el.rect[2] > 200.0, "unwrapped content expands naturally for outer scroll_xy");

    // bold_weight(500.0) is honored directly (< 600.0) and single-block span_budget(2) caps colored runs at 2.
    let mut bold_weights = Vec::new();
    let mut colored_runs = 0usize;
    for cmd in &snap.commands {
        let PaintCommand::Text(run) = cmd else { continue };
        if run.key.as_deref() != Some("content") {
            continue;
        }
        if &run.display[run.bytes.clone()] == "BOLD" {
            bold_weights.push(run.style.weight);
        }
        if run.color != Color::WHITE {
            colored_runs += 1;
        }
    }
    assert_eq!(bold_weights, vec![500.0], "explicit bold_weight(500.0) must not clamp up to 600.0");
    assert_eq!(colored_runs, 2, "single-block span_budget(2) must cap colored runs at 2");

    // Per-line `line_numbers && wrap` branch enforces span_budget across lines while keeping all text.
    rt.update(|s, _| {
        s.log = AnsiLog::parse(concat!(
            "\x1b[31ma1\x1b[0m \x1b[32mb1\x1b[0m\n",
            "\x1b[31ma2\x1b[0m \x1b[32mb2\x1b[0m\n",
            "\x1b[31ma3\x1b[0m \x1b[32mb3\x1b[0m\n",
        ));
        s.wrap = true;
        s.line_numbers = true;
        s.internal_scroll = true;
        s.span_budget = Some(3);
    });
    let wrapped_snap = rt.frame_snapshot(1.0 / 60.0).snapshot;
    let wrapped_els = rt.elements();
    assert!(wrapped_els.iter().any(|e| e.key.as_deref() == Some("scroll")));
    let ansi_wrapped = wrapped_els.iter().find(|e| e.key.as_deref() == Some("ansi")).expect("ansi root");
    let has_wrapped_clip = wrapped_snap.commands.iter().any(|cmd| {
        matches!(cmd, PaintCommand::PushClip(b) if b.radii.iter().any(|&r| r > 0.0) && (b.rect[0] - ansi_wrapped.rect[0]).abs() < 1.0)
    });
    assert!(has_wrapped_clip, "internal_scroll(true) keeps outer clip_rounded");

    let mut per_line_colored = 0usize;
    let mut seen_a3_b3 = false;
    for cmd in &wrapped_snap.commands {
        let PaintCommand::Text(run) = cmd else { continue };
        if run.key.as_deref() != Some("text") {
            continue;
        }
        if run.color != Color::WHITE {
            per_line_colored += 1;
        }
        if run.display.as_ref() == "a3 b3" {
            seen_a3_b3 = true;
        }
    }
    assert_eq!(per_line_colored, 3, "line_numbers && wrap must enforce view-wide span_budget(3)");
    assert!(seen_a3_b3, "tail line text must remain intact after span_budget is exhausted");
}

#[test]
fn log_view_invalidates_row_memo_and_enforces_per_row_span_budget() {
    struct App {
        log: AnsiLog,
        bold_weight: f32,
        span_budget: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let pal = AnsiPalette::neutral(true)
            .with_default_fg(Color::WHITE)
            .with_color(1, Color::p3(0.95, 0.2, 0.2))
            .with_color(2, Color::p3(0.2, 0.9, 0.3))
            .with_color(3, Color::p3(0.95, 0.85, 0.2));
        col().size(320.0, 120.0).child(
            LogView::new(|st: &App| &st.log)
                .palette(pal)
                .bold_weight(s.bold_weight)
                .span_budget(s.span_budget)
                .height(100.0)
                .build(s, &k)
                .key("vlog"),
        )
    }

    let log = AnsiLog::parse(concat!(
        "\x1b[1;31mHEAD\x1b[0m \x1b[32mB1\x1b[0m \x1b[33mC1\x1b[0m\n",
        "\x1b[31mR2A\x1b[0m \x1b[32mR2B\x1b[0m \x1b[33mR2C\x1b[0m\n",
    ));
    let mut rt = Runtime::new(
        App { log, bold_weight: 500.0, span_budget: 2 },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    let snap0 = rt.frame_snapshot(0.0).snapshot;
    let head0 = snap0
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("text") && &r.display[r.bytes.clone()] == "HEAD" => Some(r),
            _ => None,
        })
        .expect("HEAD run frame 0");
    assert_eq!(head0.style.weight, 500.0);
    assert_ne!(head0.color, Color::WHITE);

    // Per-row budget(2): each mounted row keeps its first 2 colored runs and drops its 3rd run
    // back to default_fg while preserving 100% of decoded plain text on both rows.
    let colored_in_row = |snap: &rune::FrameSnapshot, row_text: &str| -> usize {
        snap.commands
            .iter()
            .filter(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("text") && r.display.as_ref() == row_text && r.color != Color::WHITE))
            .count()
    };
    assert_eq!(colored_in_row(&snap0, "HEAD B1 C1"), 2, "row 0 capped at 2 entries");
    assert_eq!(colored_in_row(&snap0, "R2A R2B R2C"), 2, "row 1 independently capped at 2 entries");

    // Changing bold_weight invalidates RowLook.hash and updates the memoized row.
    rt.update(|s, _| s.bold_weight = 750.0);
    let snap1 = rt.frame_snapshot(1.0 / 60.0).snapshot;
    let head1 = snap1
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("text") && &r.display[r.bytes.clone()] == "HEAD" => Some(r),
            _ => None,
        })
        .expect("HEAD run frame 1");
    assert_eq!(head1.style.weight, 750.0);

    // Changing span_budget to 0 invalidates RowLook.hash and drops styled spans while keeping plain text.
    rt.update(|s, _| s.span_budget = 0);
    let snap2 = rt.frame_snapshot(2.0 / 60.0).snapshot;
    assert_eq!(colored_in_row(&snap2, "HEAD B1 C1"), 0);
    assert_eq!(colored_in_row(&snap2, "R2A R2B R2C"), 0);
    let row_runs: Vec<_> = snap2
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("text") => Some(r),
            _ => None,
        })
        .collect();
    assert!(row_runs.iter().any(|r| r.display.as_ref() == "HEAD B1 C1"));
    assert!(row_runs.iter().any(|r| r.display.as_ref() == "R2A R2B R2C"));
}

#[test]
fn push_flushes_incomplete_utf8_from_push_bytes_in_order() {
    let mut log = AnsiLog::new();
    log.push_bytes(&[0xE2, 0x82]);
    assert!(log.has_pending_escape());
    assert_eq!(log.pending_escape_bytes(), 2);
    log.push("ok");
    assert!(!log.has_pending_escape());
    assert_eq!(log.plain_text(), "\u{FFFD}ok");
    // A trailing continuation byte must not splice with the already-flushed prefix.
    log.push_bytes(&[0xAC]);
    log.finish();
    assert_eq!(log.plain_text(), "\u{FFFD}ok\u{FFFD}");

    // Empty `push("")` remains a no-op and does not split an in-flight UTF-8 sequence.
    let mut empty_mid = AnsiLog::new();
    empty_mid.push_bytes(&[0xE2, 0x82]);
    empty_mid.push("");
    assert!(empty_mid.has_pending_escape());
    assert_eq!(empty_mid.plain_text(), "");
    empty_mid.push_bytes(&[0xAC]);
    empty_mid.finish();
    assert_eq!(empty_mid.plain_text(), "€");

    // Replacement character inherits the active style prior to escapes in the new `push`.
    let mut styled = AnsiLog::new();
    styled.push_bytes(b"\x1b[32m\xF0\x9F");
    styled.push("\x1b[31mred");
    styled.finish();
    let line = styled.line(0).expect("line 0");
    assert_eq!(line.text(), "\u{FFFD}red");
    let runs = line.runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(&line.text()[runs[0].start..runs[0].end], "\u{FFFD}");
    assert_eq!(runs[0].style.fg, Some(AnsiColor::Indexed(2)));
    assert_eq!(&line.text()[runs[1].start..runs[1].end], "red");
    assert_eq!(runs[1].style.fg, Some(AnsiColor::Indexed(1)));

    // Trailing incomplete UTF-8 still flushes cleanly on `finish()` alone.
    let mut tail = AnsiLog::new();
    tail.push_bytes(b"hi\xE2");
    tail.finish();
    assert_eq!(tail.plain_text(), "hi\u{FFFD}");
    assert!(!tail.has_pending_escape());
}

#[test]
fn colon_sgr_truecolor_handles_nine_parts_and_rejects_omitted_channels() {
    let valid = AnsiLog::parse(concat!(
        "\x1b[38:2::1:2:3;48:2:0:10:20:30:0:5:1;58:2:1:40:50:60:0:0:0ma",
        "\x1b[38:2::0:0:0mb",
        "\x1b[38:2:7:8:9mc",
        "\x1b[38:2:0:11:22:33:0:0:0:9md",
    ));
    let runs = valid.line(0).expect("line 0").runs();
    assert_eq!(runs.len(), 4);
    assert_eq!(runs[0].style.fg, Some(AnsiColor::Rgb(1, 2, 3)));
    assert_eq!(runs[0].style.bg, Some(AnsiColor::Rgb(10, 20, 30)));
    assert_eq!(runs[0].style.underline_color, Some(AnsiColor::Rgb(40, 50, 60)));
    assert_eq!(runs[1].style.fg, Some(AnsiColor::Rgb(0, 0, 0)));
    assert_eq!(runs[2].style.fg, Some(AnsiColor::Rgb(7, 8, 9)));
    assert_eq!(runs[3].style.fg, Some(AnsiColor::Rgb(11, 22, 33)));

    let invalid_cases = [
        "\x1b[38:2::::m",
        "\x1b[48:2::::m",
        "\x1b[58:2::::m",
        "\x1b[38:2::10::30m",
        "\x1b[38:2::10:20:m",
        "\x1b[38:2:0::20:30m",
        "\x1b[38:2:10:20:m",
        "\x1b[38:2:0:10:20::0:0:0m",
        "\x1b[38:2::256:0:0m",
    ];
    let mut seeded = AnsiLog::new();
    seeded.push("\x1b[31;42;58;5;3m");
    for seq in invalid_cases {
        seeded.push(seq);
        assert_eq!(seeded.active_style().fg, Some(AnsiColor::Indexed(1)), "seq={seq:?}");
        assert_eq!(seeded.active_style().bg, Some(AnsiColor::Indexed(2)), "seq={seq:?}");
        assert_eq!(seeded.active_style().underline_color, Some(AnsiColor::Indexed(3)), "seq={seq:?}");
    }

    let plain = AnsiLog::parse("\x1b[38:2::::mplain");
    assert!(plain.line(0).expect("line 0").is_plain());
}

#[test]
fn osc8_links_levels_timestamps_paths_and_matching_lines() {
    let mut log = AnsiLog::new();
    log.push("see \x1b]8;id=1;https://example.com\x07\x1b[1mfi");
    log.push("rst\x1b[0m\x1b]8;;\x07 and \x1b]8;;https://example.org\x1b\\sec\x1b]8;;\x1b\\ ");
    log.push("\x1b]8;;javascript:alert(1)\x07bad\x1b]8;;\x07\n");
    log.push("\x1b]8;;https://old.example\x07wip\x1b]8;;\x07\rplain\n");
    let l0 = log.line(0).expect("line 0");
    assert_eq!(l0.text(), "see first and sec bad");
    assert!(!l0.is_plain());
    assert_eq!(
        l0.links(),
        &[
            AnsiLink { start: 4, end: 9, uri: "https://example.com".to_owned() },
            AnsiLink { start: 14, end: 17, uri: "https://example.org".to_owned() },
        ]
    );
    let l1 = log.line(1).expect("line 1");
    assert_eq!(l1.text(), "plain");
    assert!(l1.links().is_empty());
    assert!(l1.is_plain());

    // Unsafe schemes close any previously open link without attaching the rejected URI.
    let spoof = AnsiLog::parse("\x1b]8;;https://ok.example\x07ok\x1b]8;;data:text/html,x\x07nope\x1b]8;;\x07");
    assert_eq!(spoof.line(0).unwrap().links().len(), 1);

    let structured = AnsiLog::parse(concat!(
        "2026-12-18T12:34:56.789Z INFO started\n",
        "[12:34:57.001] WARN slow query\n",
        "ERROR failed at src/main.rs:42:7 (see https://example.com/a.rs)\n",
        "error_count=0 ok\n",
    ));
    let s0 = structured.line(0).unwrap();
    assert_eq!(s0.level(), Some(LogLevel::Info));
    assert_eq!(s0.timestamp().map(|r| &s0.text()[r]), Some("2026-12-18T12:34:56.789Z"));
    let s1 = structured.line(1).unwrap();
    assert_eq!(s1.level(), Some(LogLevel::Warn));
    assert_eq!(s1.timestamp().map(|r| &s1.text()[r]), Some("12:34:57.001"));
    assert_eq!(structured.line(2).unwrap().level(), Some(LogLevel::Error));
    assert_eq!(structured.line(3).unwrap().level(), None);

    assert_eq!(
        detect_file_paths(structured.line(2).unwrap().text()),
        vec![FilePathSpan { range: 16..32, path: "src/main.rs".to_owned(), line: Some(42), column: Some(7) }]
    );
    assert_eq!(structured.matching_lines(Some(LogLevel::Warn), None, false), vec![1, 2]);
    assert_eq!(structured.matching_lines(Some(LogLevel::Warn), Some("QUERY"), false), vec![1]);
    assert_eq!(structured.matching_lines(Some(LogLevel::Warn), Some("QUERY"), true), Vec::<usize>::new());
    assert_eq!(detect_file_paths(")]}>"), Vec::<FilePathSpan>::new());
    assert_eq!(
        detect_file_paths("(src/a.rs:1) [src/b.rs] {src/c.rs} <src/d.rs>")
            .into_iter()
            .map(|s| (s.path, s.line))
            .collect::<Vec<_>>(),
        vec![
            ("src/a.rs".to_owned(), Some(1)),
            ("src/b.rs".to_owned(), None),
            ("src/c.rs".to_owned(), None),
            ("src/d.rs".to_owned(), None),
        ]
    );
}

#[test]
fn osc8_rejects_whitespace_controls_and_invalid_schemes_while_keeping_valid_uris() {
    let rejected = [
        // Direct and mixed-case denylisted schemes
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "data:text/html,x",
        "vbscript:msgbox(1)",
        // Leading ASCII space bypasses (issue #12250)
        " javascript:alert(1)",
        "   JaVaScRiPt:alert(1)",
        " data:text/html,<svg onload=alert(1)>",
        " data:text/html,x",
        " vbscript:msgbox(1)",
        // Leading Unicode whitespace
        "\u{00a0}javascript:alert(1)",
        "\u{2003}data:text/plain,x",
        "\u{3000}vbscript:msgbox(1)",
        "\u{00a0}https://example.com",
        // C0, DEL, and C1 control characters
        "\tjavascript:alert(1)",
        "\x01javascript:alert(1)",
        "\x7fjavascript:alert(1)",
        "\u{0085}javascript:alert(1)",
        "\u{009b}javascript:alert(1)",
        "\thttps://example.com",
        "\u{0085}https://example.com",
        // Invisible/non-token scheme chars and embedded whitespace
        "\u{feff}javascript:alert(1)",
        "java\u{200b}script:alert(1)",
        "java script:alert(1)",
        "https://example.com/a b",
        // Whitespace-only, scheme-less, invalid scheme, or empty body
        "   ",
        "//evil.example/path",
        "/etc/passwd",
        "relative/path",
        ":alert(1)",
        "1abc:foo",
        "c:/Windows/System32",
        "http:",
        "javascript:",
    ];

    for uri in rejected {
        for (term_name, term) in [("BEL", "\x07"), ("ST", "\x1b\\")] {
            let mut log = AnsiLog::new();
            log.push(&format!("\x1b]8;;{uri}{term}label\x1b]8;;{term}\n"));
            log.finish();
            let line = log.line(0).expect("line 0");
            assert_eq!(line.text(), "label", "uri={uri:?} term={term_name}");
            assert!(
                line.links().is_empty(),
                "expected rejected OSC 8 link for uri={uri:?} ({term_name}), got {:?}",
                line.links()
            );
        }
    }

    // Rejected leading-space URI closes any previously open link without attaching the bad URI.
    let closed = AnsiLog::parse(
        "\x1b]8;;https://ok.example\x07ok\x1b]8;; javascript:alert(1)\x07nope\x1b]8;;\x07",
    );
    assert_eq!(
        closed.line(0).expect("line 0").links(),
        &[AnsiLink { start: 0, end: 2, uri: "https://ok.example".to_owned() }]
    );

    // Valid RFC 3986 URIs (including terminal file:// and editor deep links) continue to work.
    let accepted = [
        ("https://example.com/path?a=1&b=2#frag", "https://example.com/path?a=1&b=2#frag"),
        ("http://example.com", "http://example.com"),
        ("file:///repo/src/lib.rs", "file:///repo/src/lib.rs"),
        ("mailto:user@example.com", "mailto:user@example.com"),
        ("vscode://file/src/lib.rs:10:5", "vscode://file/src/lib.rs:10:5"),
        ("custom+v1.0-rc:target", "custom+v1.0-rc:target"),
        (" https://example.com/trimmed ", "https://example.com/trimmed"),
    ];
    for (raw, expected) in accepted {
        for (term_name, term) in [("BEL", "\x07"), ("ST", "\x1b\\")] {
            let log = AnsiLog::parse(&format!("\x1b]8;;{raw}{term}go\x1b]8;;{term}"));
            assert_eq!(
                log.line(0).expect("line 0").links(),
                &[AnsiLink { start: 0, end: 2, uri: expected.to_owned() }],
                "raw={raw:?} term={term_name}"
            );
        }
    }
}
