use std::borrow::Cow;

use rune::text::{RichLayoutOptions, measure_lines, measure_lines_with};
use rune::{
    Color, Cursor, Cx, El, Env, GrowthSpec, Key, KeyEvent, LineFill, Mods, Runtime, ScrollSpec,
    Span, TextEdit, TextHighlight, col, row,
};

use super::gutter::{GutterOptions, GutterPlan, visual_rows_per_logical_line};
use super::{
    CodeEditor, CodeView, LineNumberGutter, PAD_X, PAD_Y, gutter_width_for_digits,
    gutter_width_for_lines,
};
use crate::Kit;

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_path_ends<S: 'static>(rt: &Runtime<S>, suffix: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.path.ends_with(suffix))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text on element {key:?}"))
}

fn press_command<S: 'static>(rt: &mut Runtime<S>, ch: char) {
    rt.key(KeyEvent { key: Key::Command(ch), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
}

#[test]
fn measure_lines_with_wrap_anywhere_breaks_unbroken_token() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let token = "x".repeat(80);
    let width = 120.0;

    let word_wrapped = measure_lines(&token, style, Some(width));
    let default_opts = measure_lines_with(&token, style, Some(width), RichLayoutOptions::default());
    let anywhere =
        measure_lines_with(&token, style, Some(width), RichLayoutOptions::new().wrap_anywhere());

    assert_eq!(word_wrapped.len(), default_opts.len());
    assert_eq!(word_wrapped.len(), 1, "unbroken token stays on one line without wrap_anywhere");
    assert!(anywhere.len() >= 3, "wrap_anywhere must break long token, got {}", anywhere.len());

    // Normal space-separated words produce the same line ranges under both modes.
    let prose = "alpha beta gamma delta epsilon zeta";
    let p_word: Vec<_> = measure_lines(prose, style, Some(180.0)).into_iter().map(|(r, _)| r).collect();
    let p_any: Vec<_> =
        measure_lines_with(prose, style, Some(180.0), RichLayoutOptions::new().wrap_anywhere())
            .into_iter()
            .map(|(r, _)| r)
            .collect();
    assert_eq!(p_word, p_any);
}

#[test]
fn visual_rows_cache_distinguishes_wrap_anywhere_and_supports_line_starts() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let long_token = "a".repeat(90);
    let chunk = format!("{long_token}\n\nshort\r\nend");
    let width = 120.0;

    let word_rows = visual_rows_per_logical_line(&chunk, 4, style, width, false, None);
    let any_rows = visual_rows_per_logical_line(&chunk, 4, style, width, true, None);
    assert_eq!(word_rows[0], 1, "word wrap keeps unbroken line on 1 visual row");
    assert!(any_rows[0] >= 3, "wrap_anywhere wraps unbroken line, got {any_rows:?}");
    assert_eq!(&any_rows[1..], &[1, 1, 1]);
    // Re-querying word-wrap hits its own entry instead of returning the wrap_anywhere count.
    let word_rows_again = visual_rows_per_logical_line(&chunk, 4, style, width, false, None);
    assert_eq!(word_rows_again, word_rows);

    // Relative line_starts match byte-scanned row counts identically.
    let l1 = long_token.len() + 1;
    let l2 = l1 + 1;
    let l3 = l2 + "short\r\n".len();
    let rel_starts = [0usize, l1, l2, l3];
    let from_rel =
        visual_rows_per_logical_line(&chunk, 0, style, width, true, Some(&rel_starts));
    assert_eq!(from_rel, any_rows);

    // File-absolute sub-slice (non-zero base offset) rebases zero-copy and matches identically.
    let base = 1_048_576usize;
    let abs_starts = [base, base + l1, base + l2, base + l3];
    let from_abs =
        visual_rows_per_logical_line(&chunk, 0, style, width, true, Some(&abs_starts));
    assert_eq!(from_abs, any_rows);

    // Empty line_starts falls back to byte scanning.
    let from_empty = visual_rows_per_logical_line(&chunk, 4, style, width, true, Some(&[]));
    assert_eq!(from_empty, any_rows);

    // Trailing newline with caller-provided 2-line starts does not inflate line 2 to 2 rows.
    let with_nl = "alpha\nbeta\n";
    let two_lines = visual_rows_per_logical_line(with_nl, 0, style, width, false, Some(&[0, 6]));
    assert_eq!(&*two_lines, &[1, 1]);
    let three_lines =
        visual_rows_per_logical_line(with_nl, 0, style, width, false, Some(&[0, 6, 11]));
    assert_eq!(&*three_lines, &[1, 1, 1]);
}

#[test]
fn gutter_plan_first_line_digits_and_explicit_width_behave_safely() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;

    // first_line(0) clamps to 1.
    let clamped = GutterPlan::build_with(
        "a\nb",
        2,
        style,
        GutterOptions {
            first_line: 0,
            min_digits: None,
            explicit_width: None,
            active_line: None,
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
            format_numbers: true,
        },
    );
    assert_eq!(clamped.gutter_text, "1\n2");
    assert_eq!(clamped.gutter_width, gutter_width_for_lines(2, style));

    // first_line(4201) auto-widens for 4 digits and never clips under smaller min_digits.
    let chunk = GutterPlan::build_with(
        "a\nb\nc",
        3,
        style,
        GutterOptions {
            first_line: 4201,
            min_digits: Some(2),
            explicit_width: None,
            active_line: Some(1),
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
            format_numbers: true,
        },
    );
    assert_eq!(chunk.gutter_text, "4201\n4202\n4203");
    assert_eq!(&chunk.gutter_text[chunk.active_num_range.clone()], "4202");
    assert_eq!(chunk.gutter_width, gutter_width_for_digits(4, style));
    assert!(chunk.gutter_width > gutter_width_for_digits(2, style));

    // Explicit width overrides measurement; invalid widths fall back to auto width.
    let fixed = GutterPlan::build_with(
        "a\nb",
        2,
        style,
        GutterOptions {
            first_line: 1,
            min_digits: None,
            explicit_width: Some(88.0),
            active_line: None,
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
            format_numbers: true,
        },
    );
    assert_eq!(fixed.gutter_width, 88.0);

    for bad in [0.0, -12.0, f32::NAN, f32::INFINITY] {
        let fallback = GutterPlan::build_with(
            "a\nb",
            2,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: Some(bad),
                active_line: None,
                wrap_width: None,
                wrap_anywhere: false,
                line_starts: None,
                format_numbers: true,
            },
        );
        assert_eq!(fallback.gutter_width, gutter_width_for_lines(2, style));
    }

    // Near usize::MAX saturates instead of panicking on overflow.
    let saturated = GutterPlan::build_with(
        "a\nb",
        2,
        style,
        GutterOptions {
            first_line: usize::MAX,
            min_digits: None,
            explicit_width: None,
            active_line: None,
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
            format_numbers: true,
        },
    );
    assert_eq!(saturated.gutter_text, format!("{}\n{}", usize::MAX, usize::MAX));
}

#[test]
fn code_view_renders_readonly_str_with_wrap_anywhere_and_first_line() {
    struct S {
        src: String,
        wrap_anywhere: bool,
        first_line: usize,
        active: Option<usize>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let red = Color::p3(0.9, 0.2, 0.2);
        let hl = Color::p3(0.2, 0.5, 0.9).alpha(0.25);
        col().w(220.0).child(
            CodeView::new(&s.src)
                .label("Source viewer")
                .description("Read-only log")
                .width(Some(220.0))
                .first_line(s.first_line)
                .active_line(s.active)
                .wrap(true)
                .wrap_anywhere(s.wrap_anywhere)
                .highlight_key(1u8)
                .highlight_spans(move |text| {
                    if text.len() >= 4 { vec![Span::new(0, 4).color(red)] } else { Vec::new() }
                })
                .spans(vec![Span::new(0, 2).bold()])
                .line_fill(LineFill::new(0, 4).bg(hl))
                .text_highlight(TextHighlight::new(0..4, hl))
                .selection_color(hl)
                .by_line(true)
                .build(&k)
                .key("cv"),
        )
    }

    let long_line = "z".repeat(72);
    let src = format!("{long_line}\ntail");
    let mut rt = Runtime::new(
        S { src, wrap_anywhere: false, first_line: 4201, active: Some(0) },
        view,
        (260.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    // Root uses role "code", inner element is selectable text ("code"), not an editable input.
    let root = find(&rt, "cv").expect("CodeView root");
    assert_eq!(root.role, "code");
    assert_eq!(root.label.as_deref(), Some("Source viewer"));
    assert!(find(&rt, "input").is_none(), "CodeView must not create a text_input");
    let code_el = find(&rt, "code").expect("inner code text");
    assert_eq!(code_el.role, "text");

    // Word-wrap mode keeps unbroken token on 1 visual row.
    assert_eq!(find_text(&rt, "gutter-numbers"), "4201\n4202");

    // Toggling wrap_anywhere(true) wraps the unbroken line and adds continuation rows in gutter.
    rt.update(|s, tx| {
        s.wrap_anywhere = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let wrapped_gutter = find_text(&rt, "gutter-numbers");
    assert!(
        wrapped_gutter.starts_with("4201\n\n"),
        "expected continuation lines under wrap_anywhere, got {wrapped_gutter:?}"
    );
    assert!(wrapped_gutter.ends_with("\n4202"));
    let wrapped_rows = wrapped_gutter.matches('\n').count();
    assert!(wrapped_rows >= 3);

    let code_rect = find(&rt, "code").expect("code rect").rect;
    assert!(code_rect[0] + code_rect[2] <= 220.5, "code must not overflow 220pt box: {code_rect:?}");

    // Active-line band spans all wrapped visual rows of line 4201 in both gutter and code pane.
    let g_active = find(&rt, "gutter-active-line").expect("gutter active").rect;
    let c_active = find(&rt, "active-line").expect("code active").rect;
    assert!((g_active[1] - c_active[1]).abs() < 0.5);
    assert!((c_active[3] - wrapped_rows as f32 * line_px).abs() < 0.5);
    assert!((g_active[3] - c_active[3]).abs() < 0.5);

    // Clearing active_line removes both bands.
    rt.update(|s, tx| {
        s.active = None;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(find(&rt, "gutter-active-line").is_none());
    assert!(find(&rt, "active-line").is_none());
}

#[test]
fn code_view_explicit_wrap_width_aligns_on_first_frame() {
    struct S {
        src: String,
        outer_w: f32,
        shared_gutter: f32,
        text_w: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeView::new(&s.src)
            .plain()
            .pad_y(0.0)
            .width(Some(s.outer_w))
            .first_line(10_001)
            .gutter_width(s.shared_gutter)
            .wrap_anywhere(true)
            .wrap_width(Some(s.text_w))
            .build(&k)
    }

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let shared_gutter = gutter_width_for_lines(100_000, style);
    let outer_w = 240.0;
    let text_w = outer_w - shared_gutter - 2.0 * PAD_X;
    let src = format!("{}\nline_two", "m".repeat(80));

    let mut rt = Runtime::new(
        S { src, outer_w, shared_gutter, text_w },
        view,
        (280.0, 260.0),
        Env::new(true, 1.0),
    );
    // Only ONE frame: explicit wrap_width skips the extra layout round-trip.
    rt.frame(0.0);
    let gutter = find_text(&rt, "gutter-numbers");
    assert!(gutter.starts_with("10001\n\n"), "first frame must already align: {gutter:?}");
    assert!(gutter.ends_with("\n10002"));
    assert_eq!(find(&rt, "gutter").expect("gutter").rect[2], shared_gutter);
}

#[test]
fn code_view_virtual_rows_chunks_share_gutter_width_and_stack_seamlessly() {
    struct Chunk {
        text: String,
        first_line: usize,
        starts: Vec<usize>,
    }
    struct S {
        chunks: Vec<Chunk>,
        shared_gutter: f32,
    }

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let line_px = style.line_px();
    let shared_gutter = gutter_width_for_lines(500_000, style);

    let chunks = vec![
        Chunk {
            text: "first_a\nfirst_b".into(),
            first_line: 1,
            starts: vec![0, 8],
        },
        Chunk {
            text: "mid_a\nmid_b\nmid_c".into(),
            first_line: 4201,
            // File-absolute offsets rebased automatically from starts[0].
            starts: vec![200_000, 200_006, 200_012],
        },
    ];

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let count = s.chunks.len();
        let gutter_w = s.shared_gutter;
        col()
            .key("scroll")
            .w(320.0)
            .h(240.0)
            .selection_group(true)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        count,
                        48.0,
                        |_, i| Cow::Owned(format!("chunk-{i}")),
                        move |st: &S, i| {
                            let k = Kit::neutral(true);
                            let ch = &st.chunks[i];
                            CodeView::new(&ch.text)
                                .plain()
                                .pad_y(0.0)
                                .first_line(ch.first_line)
                                .gutter_width(gutter_w)
                                .line_starts(&ch.starts)
                                .build(&k)
                        },
                    ),
            )
    }

    let mut rt = Runtime::new(S { chunks, shared_gutter }, view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let g0 = find_path_ends(&rt, "chunk-0/body/gutter").expect("chunk-0 gutter");
    let g1 = find_path_ends(&rt, "chunk-1/body/gutter").expect("chunk-1 gutter");
    assert!((g0.rect[2] - shared_gutter).abs() < 0.5);
    assert!((g0.rect[2] - g1.rect[2]).abs() < 0.01, "chunks must share identical gutter width");
    // pad_y(0.0) stacks chunk-1 immediately below chunk-0 with no inter-chunk vertical gap.
    assert!(
        (g1.rect[1] - (g0.rect[1] + g0.rect[3])).abs() < 0.5,
        "chunks must touch vertically: g0={:?} g1={:?}",
        g0.rect,
        g1.rect
    );
    assert!((g0.rect[3] - 2.0 * line_px).abs() < 0.5);
    assert!((g1.rect[3] - 3.0 * line_px).abs() < 0.5);

    let n0 = find_path_ends(&rt, "chunk-0/body/gutter/gutter-numbers").expect("n0");
    let n1 = find_path_ends(&rt, "chunk-1/body/gutter/gutter-numbers").expect("n1");
    assert_eq!(n0.text.as_deref(), Some("1\n2"));
    assert_eq!(n1.text.as_deref(), Some("4201\n4202\n4203"));

    // Hovering code shows I-beam cursor; drag + Cmd/Ctrl+A selects code across chunks without line numbers.
    let c0 = find_path_ends(&rt, "chunk-0/body/scroll-x/code-pane/code").expect("c0 code");
    let (x0, y0) = (c0.rect[0] + 2.0, c0.rect[1] + 6.0);
    let x1 = c0.rect[0] + 32.0;
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Text);
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    for step in 1..=4 {
        let f = step as f32 / 4.0;
        rt.pointer_move(x0 + (x1 - x0) * f, y0);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(x1, y0);
    rt.frame(1.0 / 60.0);
    press_command(&mut rt, 'a');
    let selected = rt.selected_text().unwrap_or_default();
    assert_eq!(selected, "first_a\nfirst_b\nmid_a\nmid_b\nmid_c");
}

#[test]
fn code_editor_supports_wrap_anywhere_first_line_and_gutter_sizing() {
    struct S {
        code: TextEdit,
        wrap_anywhere: bool,
        wrap: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .label("Offset editor")
            .width(Some(220.0))
            .rows(4)
            .first_line(900)
            .gutter_digits(5)
            .on_edit(|s: &mut S| &mut s.code);
        if s.wrap_anywhere {
            ed = ed.wrap_anywhere(true);
        } else {
            ed = ed.wrap(s.wrap);
        }
        ed.build(&k)
    }

    let long = "w".repeat(72);
    let mut code = TextEdit::new(&format!("{long}\nnext"));
    code.set_caret(0);
    let mut rt = Runtime::new(
        S { code, wrap_anywhere: true, wrap: false },
        view,
        (260.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let line_px = style.line_px();
    let gutter_r = find(&rt, "gutter").expect("gutter").rect;
    assert_eq!(gutter_r[2], gutter_width_for_digits(5, style));

    let nums = find_text(&rt, "gutter-numbers");
    assert!(nums.starts_with("900\n\n"), "wrap_anywhere(true) alone must enable wrap: {nums:?}");
    assert!(nums.ends_with("\n901"));
    let wrapped_rows = nums.matches('\n').count();
    let active_r = find(&rt, "active-line").expect("active line").rect;
    assert!((active_r[3] - wrapped_rows as f32 * line_px).abs() < 0.5);

    // wrap(false) clears wrap_anywhere and returns to single row per logical line.
    rt.update(|s, tx| {
        s.wrap_anywhere = false;
        s.wrap = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "900\n901");

    // Verify builder chaining semantics: wrap_anywhere(true).wrap(false) disables both.
    let ed_off = CodeEditor::new(&rt.state.code).wrap_anywhere(true).wrap(false);
    assert!(!ed_off.wrap && !ed_off.wrap_anywhere);
    // wrap(true).wrap_anywhere(false) preserves word wrap.
    let ed_word = CodeEditor::new(&rt.state.code).wrap(true).wrap_anywhere(false);
    assert!(ed_word.wrap && !ed_word.wrap_anywhere);
    // Explicit gutter_width overrides gutter_digits.
    let ed_w = CodeEditor::new(&rt.state.code).gutter_digits(5).gutter_width(72.0);
    assert_eq!(ed_w.gutter_width, Some(72.0));
}

#[test]
fn standalone_line_number_gutter_aligns_wrapped_and_active_rows() {
    let long = "q".repeat(80);
    let src = format!("{long}\nsecond");
    let starts = [500usize, 500 + long.len() + 1];
    let mut rt = Runtime::new(
        (src, starts),
        |s, _| {
            let k = Kit::neutral(true);
            row().items_start().child(
                LineNumberGutter::new(&s.0)
                    .first_line(1200)
                    .digits(6)
                    .line_starts(&s.1)
                    .wrap_width(Some(120.0))
                    .wrap_anywhere(true)
                    .active_line(Some(1))
                    .pad_y(PAD_Y)
                    .build(&k),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let line_px = style.line_px();
    let g = find(&rt, "gutter").expect("gutter").rect;
    assert_eq!(g[2], gutter_width_for_digits(6, style));

    let nums = find_text(&rt, "gutter-numbers");
    assert!(nums.starts_with("1200\n\n"), "expected continuation rows, got {nums:?}");
    assert!(nums.ends_with("\n1201"));
    let first_rows = nums.matches('\n').count();

    let active = find(&rt, "gutter-active-line").expect("gutter active").rect;
    assert!((active[1] - (g[1] + PAD_Y + first_rows as f32 * line_px)).abs() < 0.5);
    assert!((active[3] - line_px).abs() < 0.5);
}

#[cfg(feature = "syntax")]
#[test]
fn code_view_builtin_syntax_highlighting_builds_cleanly() {
    let mut rt = Runtime::new(
        "fn main() {\n    let x = 42;\n}",
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(s).language("rust").selectable(false).build(&k)
        },
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2\n3");
    assert_eq!(find_text(&rt, "code"), "fn main() {\n    let x = 42;\n}");
}

#[test]
fn wrap_rows_registers_rest_hook_without_touching_wrap_widths() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let sample = "alpha beta gamma delta epsilon zeta eta theta";
        let _ = visual_rows_per_logical_line(sample, 1, style, 80.0, false, None);
        assert!(super::gutter::wrap_rows_bytes() > 0);

        let mut rt = Runtime::new(
            (),
            |_, _: &mut Cx<()>| rune::el(),
            (100.0, 50.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.rest();
        assert_eq!(
            super::gutter::wrap_rows_bytes(),
            0,
            "rest must clear WRAP_ROWS even if WRAP_WIDTHS was never initialized on this thread"
        );
    })
    .join()
    .expect("worker thread panicked");
}
