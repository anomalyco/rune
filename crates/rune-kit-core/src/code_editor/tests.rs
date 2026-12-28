use std::cell::Cell;
use std::rc::Rc;

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Span, TextEdit, col};

use super::*;
use crate::syntax::{Paint, Syntax};
use crate::{Button, Kit};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text on element {key:?}"))
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn press_shift<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
}

fn press_primary<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    let mods = if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    };
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn focus_input<S: 'static>(rt: &mut Runtime<S>) {
    let r = find(rt, "input").expect("input element").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(0.0);
}

#[test]
fn gutter_renders_line_numbers_aligned_and_toggles_off() {
    struct S {
        code: TextEdit,
        show_numbers: bool,
        show_active: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(8.0).child(
            CodeEditor::new(&s.code)
                .label("Code")
                .width(Some(320.0))
                .rows(5)
                .line_numbers(s.show_numbers)
                .highlight_active_line(s.show_active)
                .on_edit(|s: &mut S| &mut s.code)
                .build(&k)
                .key("ed"),
        )
    }

    let mut code = TextEdit::new("let a = 1;\nlet b = 2;\nlet c = 3;");
    code.set_caret(0);
    let mut rt = Runtime::new(
        S { code, show_numbers: true, show_active: true },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2\n3");

    let g_active = find(&rt, "gutter-active-line").expect("gutter active line").rect;
    let c_active = find(&rt, "active-line").expect("code active line").rect;
    assert!((g_active[1] - c_active[1]).abs() < 0.5, "gutter & code active bands share y");
    assert!((g_active[3] - line_px).abs() < 0.5);
    assert!((c_active[3] - line_px).abs() < 0.5);

    // Move caret to line 2 (index 1): active bands shift down by exactly one line height.
    let y0 = c_active[1];
    rt.update(|s, _| s.code.set_caret(11));
    rt.frame(0.0);
    let g_active_1 = find(&rt, "gutter-active-line").unwrap().rect;
    let c_active_1 = find(&rt, "active-line").unwrap().rect;
    assert!((c_active_1[1] - (y0 + line_px)).abs() < 0.5);
    assert!((g_active_1[1] - c_active_1[1]).abs() < 0.5);

    // Empty middle line still gets a full active-line band.
    rt.update(|s, _| {
        s.code.replace_text("a\n\nb");
        s.code.set_caret(2);
    });
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2\n3");
    assert!((find(&rt, "active-line").unwrap().rect[1] - (y0 + line_px)).abs() < 0.5);

    // Trailing newline adds a numbered empty line.
    rt.update(|s, _| s.code.replace_text("a\n"));
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2");

    // Empty buffer still shows line 1.
    rt.update(|s, _| s.code.replace_text(""));
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1");

    // Toggling line_numbers(false) removes gutter, highlight_active_line(false) removes bands.
    rt.update(|s, tx| {
        s.show_numbers = false;
        s.show_active = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(find(&rt, "gutter").is_none());
    assert!(find(&rt, "active-line").is_none());
}

#[test]
fn soft_wrapped_lines_align_gutter_and_active_band() {
    struct S {
        code: TextEdit,
        fixed_width: Option<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().w(180.0).child(
            CodeEditor::new(&s.code)
                .label("Wrapped code")
                .width(s.fixed_width)
                .wrap(true)
                .rows(6)
                .on_edit(|s: &mut S| &mut s.code)
                .build(&k),
        )
    }

    let long_first = "let very_long_identifier = compute_value(alpha, beta, gamma);";
    let src = format!("{long_first}\nlet second = 2;");
    let mut code = TextEdit::new(&src);
    code.set_caret(0);
    let mut rt = Runtime::new(
        S { code, fixed_width: Some(180.0) },
        view,
        (240.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let gutter = find_text(&rt, "gutter-numbers");
    // Line 1 wraps across multiple visual rows, inserting blank continuation lines before '2'.
    assert!(gutter.starts_with("1\n\n"), "expected continuation newlines for wrapped line 1, got {gutter:?}");
    assert!(gutter.ends_with("\n2"), "expected line 2 after continuations, got {gutter:?}");
    let wrapped_rows = gutter.matches('\n').count();
    assert!(wrapped_rows >= 2);

    // Active-line highlight on wrapped line 1 spans all its visual rows.
    let active_1 = find(&rt, "active-line").unwrap().rect;
    let g_active_1 = find(&rt, "gutter-active-line").unwrap().rect;
    assert!((active_1[3] - wrapped_rows as f32 * line_px).abs() < 0.5);
    assert!((g_active_1[3] - active_1[3]).abs() < 0.5);

    // Moving caret to line 2 positions the active band right below all wrapped rows of line 1.
    rt.update(|s, _| s.code.set_caret(long_first.len() + 1));
    rt.frame(0.0);
    let active_2 = find(&rt, "active-line").unwrap().rect;
    assert!((active_2[1] - (active_1[1] + active_1[3])).abs() < 0.5);
    assert!((active_2[3] - line_px).abs() < 0.5);

    // Flex-width (width(None)) also aligns after layout measurement.
    rt.update(|s, tx| {
        s.fixed_width = None;
        tx.instant();
    });
    rt.frame(0.0);
    rt.frame(0.0);
    let flex_gutter = find_text(&rt, "gutter-numbers");
    let inp_r = find(&rt, "input").unwrap().rect;
    let pane_r = find(&rt, "code-pane").unwrap().rect;
    assert!(
        flex_gutter.starts_with("1\n\n"),
        "flex wrapped gutter: {flex_gutter:?}, input={inp_r:?}, pane={pane_r:?}"
    );
}

#[test]
fn tab_and_shift_tab_indent_outdent_single_and_multiline() {
    // Single caret tab-stop alignment with Spaces(4).
    let mut e = TextEdit::new("ab");
    e.set_caret(2);
    indent_selection(&mut e, IndentStyle::Spaces(4));
    assert_eq!(e.text, "ab  ");
    assert_eq!(e.focus, 4);

    // Single caret with Tabs.
    let mut e = TextEdit::new("x");
    e.set_caret(0);
    indent_selection(&mut e, IndentStyle::Tabs);
    assert_eq!(e.text, "\tx");
    assert_eq!(e.focus, 1);

    // Single-line selection indent & outdent.
    let mut e = TextEdit::new("alpha");
    e.set_selection(0, 5);
    indent_selection(&mut e, IndentStyle::Spaces(2));
    assert_eq!(e.text, "  alpha");
    assert_eq!(e.range(), (0, 7));
    assert!(outdent_selection(&mut e, IndentStyle::Spaces(2)));
    assert_eq!(e.text, "alpha");
    assert_eq!(e.range(), (0, 5));

    // Multi-line selection indent, trailing-newline boundary, outdent, and single-step undo.
    let mut e = TextEdit::new("one\ntwo\nthree");
    e.set_selection(0, 8); // "one\ntwo\n" — must NOT indent "three"
    indent_selection(&mut e, IndentStyle::Spaces(4));
    assert_eq!(e.text, "    one\n    two\nthree");
    assert_eq!(e.range(), (0, 16));
    e.undo();
    assert_eq!(e.text, "one\ntwo\nthree");

    // Outdent handles mixed partial spaces and leading tabs across multiple lines.
    let mut e = TextEdit::new("  one\n\ttwo\n      three");
    e.set_selection(2, e.text.len());
    assert!(outdent_selection(&mut e, IndentStyle::Spaces(4)));
    assert_eq!(e.text, "one\ntwo\n  three");
    // Outdenting when no line has leading whitespace returns false.
    let mut e = TextEdit::new("plain");
    e.set_caret(3);
    assert!(!outdent_selection(&mut e, IndentStyle::Spaces(4)));
}

#[test]
fn runtime_tab_indents_and_fires_on_change_while_opt_out_moves_focus() {
    struct S {
        code: TextEdit,
        changes: usize,
        indent_tab: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .tab_width(2)
                    .indent_with_tab(s.indent_tab)
                    .on_edit(|s: &mut S| &mut s.code)
                    .on_change(|s: &mut S, _| s.changes += 1)
                    .build(&k),
            )
            .child(Button::new("Next").build(&k).key("next-btn"))
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("a\nb"), changes: 0, indent_tab: true },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_selection(0, 3));
    rt.frame(0.0);

    press(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "  a\n  b");
    assert_eq!(rt.state.changes, 1);
    assert!(rt.state.code.focused, "Tab must keep focus in editor when indent_with_tab is on");

    press_shift(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "a\nb");
    assert_eq!(rt.state.changes, 2);

    // With indent_with_tab(false), Tab moves focus away to Next button.
    rt.update(|s, _| s.indent_tab = false);
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert!(!rt.state.code.focused, "Tab moves focus out when indent_with_tab is false");
    assert_eq!(rt.state.code.text, "a\nb");
}

#[test]
fn auto_indent_on_enter_and_cmd_enter_submit() {
    // Preserves current leading whitespace.
    let mut e = TextEdit::new("    let x = 1;");
    e.set_caret(e.text.len());
    auto_indent_enter(&mut e, IndentStyle::Spaces(4));
    assert_eq!(e.text, "    let x = 1;\n    ");

    // Adds one indent level after opening brace or colon.
    let mut e = TextEdit::new("  if ok:");
    e.set_caret(e.text.len());
    auto_indent_enter(&mut e, IndentStyle::Spaces(2));
    assert_eq!(e.text, "  if ok:\n    ");

    // Splits adjacent bracket pair {|} onto its own indented middle line.
    let mut e = TextEdit::new("  fn main() {}");
    e.set_caret(13); // between '{' and '}'
    auto_indent_enter(&mut e, IndentStyle::Spaces(4));
    assert_eq!(e.text, "  fn main() {\n      \n  }");
    assert_eq!(e.focus, 20);

    // Caret in the middle of leading spaces only copies indent before caret.
    let mut e = TextEdit::new("    abc");
    e.set_caret(2);
    auto_indent_enter(&mut e, IndentStyle::Spaces(4));
    assert_eq!(e.text, "  \n    abc");

    // Runtime: plain Enter auto-indents, Cmd/Ctrl+Enter submits, auto_indent(false) inserts plain newline.
    struct S {
        code: TextEdit,
        submitted: usize,
        auto: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .auto_indent(s.auto)
            .on_edit(|s: &mut S| &mut s.code)
            .on_submit(|s: &mut S, _| s.submitted += 1)
            .build(&k)
    }
    let mut code = TextEdit::new("    hi");
    code.set_caret(6);
    let mut rt = Runtime::new(
        S { code, submitted: 0, auto: true },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(6));
    rt.frame(0.0);

    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    hi\n    ");
    assert_eq!(rt.state.submitted, 0);

    press_primary(&mut rt, Key::Enter);
    assert_eq!(rt.state.submitted, 1);

    rt.update(|s, _| {
        s.auto = false;
        s.code.replace_text("    plain");
        s.code.set_caret(9);
    });
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    plain\n");
}

#[test]
fn bracket_matching_and_opt_in_auto_close_pairs() {
    // Unit checks for bracket matching including nested pairs, strings, and Rust lifetimes.
    let rust = "fn f<'a>(s: &'a str) { let v = [\"}\", ')', (1 + 2)]; }";
    let open_brace = rust.find('{').unwrap();
    let close_brace = rust.rfind('}').unwrap();
    assert_eq!(match_bracket(rust, open_brace), Some((open_brace, close_brace)));
    assert_eq!(match_bracket(rust, close_brace + 1), Some((open_brace, close_brace)));
    assert_eq!(match_bracket("((unclosed", 0), None);

    // Runtime: matching bracket emits paint-only TextHighlights; auto_close_pairs is opt-in.
    struct S {
        code: TextEdit,
        auto_close: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .auto_close_pairs(s.auto_close)
            .on_edit(|s: &mut S| &mut s.code)
            .build(&k)
    }
    let mut rt = Runtime::new(
        S { code: TextEdit::new(""), auto_close: false },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);

    // Off by default: typing '(' inserts only '('.
    press(&mut rt, Key::Text("(".into()));
    assert_eq!(rt.state.code.text, "(");

    // Opt-in: typing '(' inserts '()' with caret between, typing ')' overtypes, Backspace deletes pair.
    rt.update(|s, _| {
        s.auto_close = true;
        s.code.replace_text("");
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text("(".into()));
    assert_eq!(rt.state.code.text, "()");
    assert_eq!(rt.state.code.focus, 1);
    press(&mut rt, Key::Text(")".into()));
    assert_eq!(rt.state.code.text, "()");
    assert_eq!(rt.state.code.focus, 2);

    // Caret between empty pair: Backspace removes both.
    rt.update(|s, _| s.code.set_caret(1));
    rt.frame(0.0);
    press(&mut rt, Key::Backspace);
    assert_eq!(rt.state.code.text, "");

    // Non-empty selection wraps cleanly in quotes.
    rt.update(|s, _| {
        s.code.replace_text("word");
        s.code.set_selection(0, 4);
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text("\"".into()));
    assert_eq!(rt.state.code.text, "\"word\"");
    assert_eq!(rt.state.code.range(), (1, 5));

    // Apostrophe after identifier does NOT auto-close.
    rt.update(|s, _| {
        s.code.replace_text("don");
        s.code.set_caret(3);
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text("'".into()));
    assert_eq!(rt.state.code.text, "don'");
}

#[test]
fn custom_span_highlighter_caches_per_revision_and_merges_user_spans() {
    let calls = Rc::new(Cell::new(0usize));

    struct S {
        code: TextEdit,
        key: u32,
        calls: Rc<Cell<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let counter = s.calls.clone();
        CodeEditor::new(&s.code)
            .highlight_spans(move |src| {
                counter.set(counter.get() + 1);
                src.find("SELECT")
                    .map(|i| vec![Span::new(i, i + 6).color(Color { r: 0.4, g: 0.7, b: 1.0, a: 1.0 })])
                    .unwrap_or_default()
            })
            .highlight_key(s.key)
            .spans([Span::new(0, 1).bold()])
            .on_edit(|s: &mut S| &mut s.code)
            .build(&k)
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("SELECT 1;"), key: 1, calls: calls.clone() },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(calls.get(), 1);

    // Moving the caret rebuilds the view but hits the span cache without re-invoking the callback.
    rt.update(|s, _| s.code.set_caret(4));
    rt.frame(0.0);
    assert_eq!(calls.get(), 1, "caret move must not re-run highlighter");

    // Changing highlight_key invalidates the cache.
    rt.update(|s, _| s.key = 2);
    rt.frame(0.0);
    assert_eq!(calls.get(), 2);

    // Editing text invalidates the cache and re-highlights once.
    rt.update(|s, _| s.code.replace_text("SELECT 2;"));
    rt.frame(0.0);
    assert_eq!(calls.get(), 3);
}

#[test]
fn highlight_with_custom_syntax_highlighter_works_without_builtin_lang() {
    struct S { code: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .language("toy")
            .highlight_with(|lang, src| {
                if lang == Some("toy") && src.starts_with("LET") {
                    vec![(0..3, Paint::Kind(Syntax::Keyword))]
                } else {
                    Vec::new()
                }
            })
            .build(&k)
    }
    let mut rt = Runtime::new(
        S { code: TextEdit::new("LET x = 1") },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));
    let kw = SyntaxTheme::from_kit(&k).color(Syntax::Keyword);
    let has_kw = rt.instances.iter().any(|i| {
        i.params[1] == rune::render::KIND_GLYPH
            && (i.fill[0] - kw.r).abs() < 0.02
            && (i.fill[1] - kw.g).abs() < 0.02
            && (i.fill[2] - kw.b).abs() < 0.02
    });
    assert!(has_kw, "custom highlight_with should colour keyword glyphs");
}

#[cfg(feature = "syntax")]
#[test]
fn builtin_rune_highlights_colours_rust_keywords() {
    struct S { code: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code).language("rust").build(&k)
    }
    let mut rt = Runtime::new(
        S { code: TextEdit::new("fn main() { let x = 42; }") },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));
    let kw = SyntaxTheme::from_kit(&k).color(Syntax::Keyword);
    let has_kw = rt.instances.iter().any(|i| {
        i.params[1] == rune::render::KIND_GLYPH
            && (i.fill[0] - kw.r).abs() < 0.02
            && (i.fill[1] - kw.g).abs() < 0.02
            && (i.fill[2] - kw.b).abs() < 0.02
    });
    assert!(has_kw, "built-in rune-highlights should colour Rust keywords");
}

#[test]
fn wrap_toggle_switches_horizontal_scroll_viewport_and_wrapping() {
    struct S {
        code: TextEdit,
        wrap: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .width(Some(200.0))
            .wrap(s.wrap)
            .on_edit(|s: &mut S| &mut s.code)
            .build(&k)
    }

    let long_line = "let very_wide_code_line = alpha + beta + gamma + delta + epsilon;";
    let mut rt = Runtime::new(
        S { code: TextEdit::new(long_line), wrap: false },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    // Default wrap(false): horizontal scroll viewport exists and unwrapped code stays 1 line tall.
    assert!(find(&rt, "scroll-x").is_some(), "unwrapped editor creates horizontal scroll viewport");
    let input_unwrapped = find(&rt, "input").unwrap().rect;
    let scroll_x = find(&rt, "scroll-x").unwrap().rect;
    assert!(input_unwrapped[2] > scroll_x[2], "long unwrapped line overflows scroll-x width");

    // Toggling wrap(true) removes scroll-x and wraps inside viewport width.
    rt.update(|s, tx| {
        s.wrap = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(find(&rt, "scroll-x").is_none());
    let active_wrapped = find(&rt, "active-line").unwrap().rect;
    assert!(active_wrapped[3] >= 2.0 * line_px - 0.5, "wrapped long line spans multiple rows");
}

#[test]
fn read_only_allows_selection_and_focus_traversal_without_editing() {
    struct S { code: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .read_only(true)
                    .auto_close_pairs(true)
                    .on_edit(|s: &mut S| &mut s.code)
                    .build(&k),
            )
            .child(Button::new("After").build(&k).key("after"))
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("const X = 1;") },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    assert!(rt.state.code.focused);

    // Select all still works in read-only mode.
    press_primary(&mut rt, Key::Command('a'));
    assert_eq!(rt.state.code.selected(), "const X = 1;");

    // Typing, Enter, and auto-close pairs are ignored.
    press(&mut rt, Key::Text("(".into()));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "const X = 1;");

    // Tab moves focus out instead of indenting in read-only mode.
    press(&mut rt, Key::Tab);
    assert_eq!(rt.state.code.text, "const X = 1;");
    assert!(!rt.state.code.focused);
}

#[test]
fn user_on_key_runs_before_builtin_code_keys() {
    struct S {
        code: TextEdit,
        intercepted: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .on_edit(|s: &mut S| &mut s.code)
            .on_key(|s: &mut S, ev, _| {
                if ev.key == Key::Tab {
                    s.intercepted += 1;
                    return true;
                }
                false
            })
            .build(&k)
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("abc"), intercepted: 0 },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    press(&mut rt, Key::Tab);
    assert_eq!(rt.state.intercepted, 1);
    assert_eq!(rt.state.code.text, "abc");
}

#[test]
fn highlight_key_is_builder_order_independent_for_syntax_and_span_highlighters() {
    fn make_syntax_hl(mode: bool) -> crate::syntax::Highlighter {
        crate::syntax::Highlighter::new(move |_lang, code| {
            let kind = if mode { Syntax::Keyword } else { Syntax::String };
            vec![(0..code.len(), Paint::Kind(kind))]
        })
    }
    fn make_span_hl(color: Color) -> impl Fn(&str) -> Vec<Span> {
        move |code| vec![Span::new(0, code.len()).color(color)]
    }

    let k = Kit::neutral(true);
    let theme = crate::syntax::SyntaxTheme::from_kit(&k);
    let edit = TextEdit::new("let x = 1;");

    // `.highlight_key(k).highlighter(h)` must NOT drop `k` across same-closure-type highlighters.
    let ed_kw = CodeEditor::new(&edit)
        .language("rust")
        .highlight_key("kw")
        .highlighter(make_syntax_hl(true));
    let ed_str = CodeEditor::new(&edit)
        .language("rust")
        .highlight_key("str")
        .highlighter(make_syntax_hl(false));
    let spans_kw = highlight::resolve_spans(
        ed_kw.highlighter.as_ref(),
        ed_kw.highlight_key,
        ed_kw.language.as_deref(),
        &theme,
        &edit.text,
    );
    let spans_str = highlight::resolve_spans(
        ed_str.highlighter.as_ref(),
        ed_str.highlight_key,
        ed_str.language.as_deref(),
        &theme,
        &edit.text,
    );
    assert_eq!(spans_kw[0].color, Some(theme.color(Syntax::Keyword)));
    assert_eq!(spans_str[0].color, Some(theme.color(Syntax::String)));

    // Same for `.highlight_key(k).highlight_spans(f)` vs `.highlight_spans(f).highlight_key(k)`.
    let red = Color::p3(1.0, 0.0, 0.0);
    let blue = Color::p3(0.0, 0.0, 1.0);
    let ed_red = CodeEditor::new(&edit).highlight_key(1u32).highlight_spans(make_span_hl(red));
    let ed_blue = CodeEditor::new(&edit).highlight_key(2u32).highlight_spans(make_span_hl(blue));
    let s_red = highlight::resolve_spans(ed_red.highlighter.as_ref(), ed_red.highlight_key, None, &theme, &edit.text);
    let s_blue = highlight::resolve_spans(ed_blue.highlighter.as_ref(), ed_blue.highlight_key, None, &theme, &edit.text);
    assert_eq!(s_red[0].color, Some(red));
    assert_eq!(s_blue[0].color, Some(blue));
}

#[test]
fn plain_display_borrows_zero_copy_and_active_line_tracks_concealed_and_preedit_lines() {
    let mut plain = TextEdit::new("fn a() {}\nfn b() {}");
    plain.set_caret(10);
    let (disp, caret) = view::display_text_and_caret(&plain);
    assert!(matches!(disp, std::borrow::Cow::Borrowed(_)), "plain buffer must borrow zero-copy");
    assert_eq!(disp.as_ptr(), plain.text.as_ptr());
    assert_eq!(caret, 10);

    // Conceal model lines 1..=2 ("hidden1\nhidden2\n"): caret on model line 3 ("visible")
    // must highlight display line 1, not model line 3.
    struct S {
        code: TextEdit,
    }
    fn build_view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .width(Some(300.0))
            .on_edit(|s: &mut S| &mut s.code)
            .build(&k)
    }

    let mut folded = TextEdit::new("top\nhidden1\nhidden2\nvisible");
    let hide_start = folded.text.find("hidden1").unwrap();
    let vis_start = folded.text.find("visible").unwrap();
    folded.set_concealed([hide_start..vis_start]);
    folded.set_caret(vis_start + 2);

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let mut rt = Runtime::new(S { code: folded }, build_view, (340.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2");
    let pane_y = find(&rt, "code-pane").unwrap().rect[1];
    let active_y = find(&rt, "active-line").unwrap().rect[1];
    assert!((active_y - (pane_y + PAD_Y + line_px)).abs() < 0.5, "active_y={active_y}, expected {}", pane_y + PAD_Y + line_px);

    // Multi-line IME preedit advances active display line to the preedit cursor line.
    focus_input(&mut rt);
    rt.update(|s, _| {
        s.code.clear_concealed();
        s.code.replace_text("first\nlast");
        s.code.set_caret(5);
    });
    rt.frame(0.0);
    rt.ime(rune::Ime::Preedit("\ninserted".into(), Some((9, 9)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "1\n2\n3");
    let active_ime_y = find(&rt, "active-line").unwrap().rect[1];
    assert!((active_ime_y - (pane_y + PAD_Y + line_px)).abs() < 0.5);

    // GutterPlan with format_numbers=false skips string formatting while matching active geometry.
    let style = k.ty.mono;
    let p_num = gutter::GutterPlan::build("a\nb\nc", 3, style, 2, None, true);
    let p_no_num = gutter::GutterPlan::build("a\nb\nc", 3, style, 2, None, false);
    assert!(p_no_num.gutter_text.is_empty());
    assert_eq!(p_no_num.active_y, p_num.active_y);
    assert_eq!(p_no_num.active_h, p_num.active_h);
    assert_eq!(gutter::gutter_width_for_lines(3, style), p_num.gutter_width);
}

#[test]
fn code_editor_span_cache_shares_rc_str_with_syntax_cache_and_caches_over_max_source_prefix() {
    std::thread::spawn(|| {
        crate::syntax::rest_syntax_cache();
        highlight::rest_span_cache();
        let hl = crate::syntax::Highlighter::new(|_, code| vec![(0..code.len().min(3), Paint::Kind(Syntax::Keyword))]);
        let source = highlight::HighlightSource::Syntax(hl.clone());
        let theme = crate::syntax::SyntaxTheme::neutral(true);
        let src = "let value = 42;\n".repeat(1200);
        assert!(src.len() > 16 * 1024);

        let s1 = highlight::resolve_spans(Some(&source), None, Some("rust"), &theme, &src);
        let s2 = highlight::resolve_spans(Some(&source), None, Some("rust"), &theme, &src);
        assert!(Rc::ptr_eq(&s1, &s2), "repeated resolve_spans must hit SPAN_CACHE");

        let syntax_src = crate::syntax::cached_src(hl.id(), Some("rust"), &src).expect("syntax::CACHE entry present");
        let editor_src =
            highlight::cached_syntax_src(&hl, None, Some("rust"), &theme, &src).expect("SPAN_CACHE entry present");
        assert!(
            Rc::ptr_eq(&syntax_src, &editor_src),
            "code_editor::SPAN_CACHE must share SharedSource with syntax::CACHE"
        );
        assert_eq!(syntax_src.leased_bytes(), src.len());

        // SPAN_CACHE charges src.len() against its 1 MiB eviction cap while leaving SYNTAX_GAUGE
        // source accounting to SharedSource's single Lease.
        let (entries, budget_bytes, gauge_payload, _) = highlight::span_cache_stats();
        assert_eq!(entries, 1);
        assert!(budget_bytes >= src.len(), "SPAN_CACHE eviction budget must bound shared src.len()");
        assert!(gauge_payload < src.len(), "SPAN_CACHE Budget lease must not double-count SharedSource");

        // Evicting syntax::CACHE first keeps SharedSource and its SYNTAX_GAUGE lease alive until
        // SPAN_CACHE also evicts it.
        let weak_src = Rc::downgrade(&syntax_src);
        drop((syntax_src, editor_src));
        crate::syntax::rest_syntax_cache();
        let pinned = weak_src.upgrade().expect("SharedSource stays leased while SPAN_CACHE holds it");
        assert_eq!(pinned.leased_bytes(), src.len());
        drop(pinned);
        highlight::rest_span_cache();
        assert_eq!(highlight::span_cache_stats(), (0, 0, 0, 0));
        assert!(weak_src.upgrade().is_none(), "SharedSource lease must drop once SPAN_CACHE also rests");

        // Builtin highlighter skips caching plain/non-code tags in SPAN_CACHE, while unknown
        // code tags resolve through Lang::AUTO and `blood` uses Lang::BLOOD.
        for lang in [None, Some(""), Some("plain"), Some("text"), Some("logs")] {
            assert!(highlight::resolve_spans(None, None, lang, &theme, &src).is_empty());
        }
        assert_eq!(highlight::span_cache_stats().0, 0);
        #[cfg(feature = "syntax")]
        {
            assert!(!highlight::resolve_spans(None, None, Some("capnp"), &theme, &src).is_empty());
            assert!(!highlight::resolve_spans(None, None, Some("blood"), &theme, &src).is_empty());
        }
        highlight::rest_span_cache();
        crate::syntax::rest_syntax_cache();

        // Custom HighlightSource::Spans bounds src.len() in SPAN_CACHE and clears cleanly on rest.
        let custom_spans = highlight::HighlightSource::custom_spans(|code| vec![Span::new(0, code.len().min(3))]);
        let _ = highlight::resolve_spans(Some(&custom_spans), None, None, &theme, &src);
        assert!(highlight::span_cache_stats().1 >= src.len());
        highlight::rest_span_cache();
        assert_eq!(highlight::span_cache_stats(), (0, 0, 0, 0));

        // Buffers exceeding MAX_SOURCE (128 KiB) still hit SPAN_CACHE and share the coloured prefix.
        let huge = "let long_line = 1234567890;\n".repeat(5_500);
        assert!(huge.len() > 128 * 1024);
        let h1 = highlight::resolve_spans(Some(&source), None, Some("rust"), &theme, &huge);
        let h2 = highlight::resolve_spans(Some(&source), None, Some("rust"), &theme, &huge);
        assert!(Rc::ptr_eq(&h1, &h2), "over-128 KiB buffer must hit SPAN_CACHE on its coloured prefix");
        let huge_syntax_src =
            crate::syntax::cached_src(hl.id(), Some("rust"), &huge).expect("huge syntax::CACHE entry");
        let huge_editor_src =
            highlight::cached_syntax_src(&hl, None, Some("rust"), &theme, &huge).expect("huge SPAN_CACHE entry");
        assert!(Rc::ptr_eq(&huge_syntax_src, &huge_editor_src));
    })
    .join()
    .unwrap();
}

#[test]
fn code_editor_defaults_multi_caret_click_primary_and_allows_override() {
    struct S {
        code: TextEdit,
        override_mode: Option<rune::MultiCaretClick>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .label("Code")
            .width(Some(320.0))
            .rows(4)
            .on_edit(|s: &mut S| &mut s.code);
        if let Some(mode) = s.override_mode {
            ed = ed.multi_caret_click(mode);
        }
        col().padding(8.0).child(ed.build(&k))
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("let a = 1;\nlet b = 2;\nlet c = 3;"), override_mode: None },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(rune::KeyPlatform::Linux);
    rt.frame(0.0);

    let click_at = |rt: &mut Runtime<S>, dx: f32, dy: f32, mods: Mods| {
        let r = find(rt, "input").expect("input element").rect;
        let (x, y) = (r[0] + dx, r[1] + dy);
        rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
        rt.frame(1.0);
    };
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };

    // Default CodeEditor::new uses MultiCaretClick::Primary.
    click_at(&mut rt, 4.0, 6.0, Mods::default());
    assert_eq!(rt.state.code.carets().len(), 1);
    click_at(&mut rt, 56.0, 42.0, ctrl);
    assert_eq!(rt.state.code.carets().len(), 2, "CodeEditor defaults to MultiCaretClick::Primary");

    // Explicit Off disables additive click.
    rt.update(|s, _| {
        s.override_mode = Some(rune::MultiCaretClick::Off);
        s.code.set_caret(0);
    });
    rt.frame(1.0);
    click_at(&mut rt, 56.0, 42.0, ctrl);
    assert_eq!(rt.state.code.carets().len(), 1, "CodeEditor::multi_caret_click(Off) disables additive click");

    // Explicit Alt switches to Alt+click.
    rt.update(|s, _| {
        s.override_mode = Some(rune::MultiCaretClick::Alt);
        s.code.set_caret(0);
    });
    rt.frame(1.0);
    click_at(&mut rt, 56.0, 42.0, alt);
    assert_eq!(rt.state.code.carets().len(), 2, "CodeEditor::multi_caret_click(Alt) enables Alt+click");
}

#[test]
fn swar_count_newlines_matches_scalar_across_alignments_and_utf8() {
    let cases: [&[u8]; 9] = [
        b"",
        b"\n",
        b"\n\x0babcdef",
        b"\n\x0b\n\x0b\n\x0b\n\x0b",
        b"\n\n\n\n\n\n\n\n\n",
        b"no newlines at all",
        b"a\nb\nc\nd\ne\nf\ng\nh\ni",
        b"1234567\n12345678\n123456789\n",
        "日本語\nemoji 🙂\nfn main() {\n    println!(\"hi\");\n}\n".as_bytes(),
    ];
    for bytes in cases {
        let want = bytes.iter().filter(|&&b| b == b'\n').count();
        assert_eq!(super::view::count_newlines(bytes), want, "case {bytes:?}");
    }
    // Exhaustively test every adjacent byte `(b'\n', x)` and `(x, b'\n')` across all 8 lanes.
    for x in 0u8..=255 {
        for pos in 0..7 {
            let mut w1 = [b'a'; 8];
            w1[pos] = b'\n';
            w1[pos + 1] = x;
            let want1 = w1.iter().filter(|&&b| b == b'\n').count();
            assert_eq!(super::view::count_newlines(&w1), want1, "pair (\\n, {x:#04x}) at {pos}");

            let mut w2 = [b'a'; 8];
            w2[pos] = x;
            w2[pos + 1] = b'\n';
            let want2 = w2.iter().filter(|&&b| b == b'\n').count();
            assert_eq!(super::view::count_newlines(&w2), want2, "pair ({x:#04x}, \\n) at {pos}");
        }
    }
    let big = "let x = 42;\n".repeat(4099);
    assert_eq!(super::view::count_newlines(big.as_bytes()), 4099);
}

#[test]
fn code_editor_suppresses_smart_period_substitution() {
    struct S { code: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().padding(8.0).child(
            CodeEditor::new(&s.code)
                .label("Code")
                .width(Some(320.0))
                .rows(3)
                .on_edit(|s: &mut S| &mut s.code)
                .build(&k)
                .key("ed"),
        )
    }
    let mut code = TextEdit::new("let").with_substitutions(rune::TextSubstitutions::PROSE);
    code.set_caret(3);
    let mut rt = Runtime::new(S { code }, view, (400.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(3));
    rt.frame(0.0);
    press(&mut rt, Key::Text(" ".into()));
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.code.text, "let  ");
}
