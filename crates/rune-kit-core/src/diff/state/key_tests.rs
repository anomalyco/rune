//! Focus-stop, annotation, and window-level routing tests for `DiffState::key` (#4302).

use super::*;

fn numbered(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn two_file_multi_hunk_diff() -> DiffState {
    let make = |name: &str| {
        let old = numbered(120);
        let new = old
            .replace("line 10\n", "line ten\n")
            .replace("line 60\n", "line sixty\n")
            .replace("line 110\n", "line one_ten\n");
        FileDiff::from_texts(name, &old, &new)
    };
    DiffState::new(vec![make("a.rs"), make("b.rs")])
}

fn text_key(ch: &str) -> rune::KeyEvent {
    rune::KeyEvent { key: rune::Key::Text(ch.into()), mods: rune::Mods::default() }
}

fn plain_key(key: rune::Key) -> rune::KeyEvent {
    rune::KeyEvent { key, mods: rune::Mods::default() }
}

fn settle_diff<S: 'static>(rt: &mut rune::Runtime<S>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn focused_el_key<S: 'static>(rt: &rune::Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn key_handles_nav_and_escape_from_wrapping_focus_stop_4302() {
    struct App {
        diff: DiffState,
        keyed_stop: bool,
        last_took: Option<bool>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
        let diff = crate::diff::DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .build(s, &crate::Kit::neutral(true));
        let mut stop = rune::el().w_full().h_full().focusable(true).on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
            let took = s.diff.key(ev, tx);
            s.last_took = Some(took);
            took
        });
        if s.keyed_stop {
            stop = stop.key("stop");
        }
        stop.child(diff)
    }

    for keyed_stop in [true, false] {
        let mut diff = two_file_multi_hunk_diff();
        let sel = LineRange::line(0, LineRef::new(Side::New, 10));
        diff.set_selection(Some(sel));
        let mut rt = rune::Runtime::new(
            App { diff, keyed_stop, last_took: None },
            view,
            (640.0, 320.0),
            rune::Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        settle_diff(&mut rt);

        // Exact #4302 repro: Tab focuses the wrapper stop, then ] moves to file 1.
        rt.key(plain_key(rune::Key::Tab));
        settle_diff(&mut rt);
        if keyed_stop {
            assert_eq!(focused_el_key(&rt).as_deref(), Some("stop"));
        } else {
            assert!(rt.elements().into_iter().any(|e| e.focused));
        }

        // Cmd-C copies line selection while the focus stop is focused.
        rt.key(rune::KeyEvent {
            key: rune::Key::Command('c'),
            mods: rune::Mods { cmd: true, ..rune::Mods::default() },
        });
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(true));
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("line ten"));

        // ] moves to file 1, [ moves back to file 0.
        rt.key(text_key("]"));
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(true));
        assert_eq!(rt.state.diff.visible_file(), 1, "keyed_stop={keyed_stop}");

        rt.key(text_key("["));
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(true));
        assert_eq!(rt.state.diff.visible_file(), 0, "keyed_stop={keyed_stop}");

        // j/k navigate forward and backward through hunks.
        rt.key(text_key("j"));
        settle_diff(&mut rt);
        let after_first_j = rt.state.diff.nav.expect("j sets nav row");
        assert_eq!(rt.state.last_took, Some(true));
        rt.key(text_key("j"));
        settle_diff(&mut rt);
        let after_second_j = rt.state.diff.nav.expect("second j sets nav row");
        assert!(after_second_j > after_first_j, "second j advances hunk: {after_first_j} -> {after_second_j}");
        rt.key(text_key("k"));
        settle_diff(&mut rt);
        assert_eq!(rt.state.diff.nav, Some(after_first_j), "k returns to prior hunk");

        // Escape clears the active line selection and returns false once already clear.
        rt.key(plain_key(rune::Key::Escape));
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(true));
        assert_eq!(rt.state.diff.selection(), None);

        rt.key(plain_key(rune::Key::Escape));
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(false));
    }
}

#[test]
fn key_works_after_clicking_code_row_inside_wrapping_focus_stop() {
    struct App {
        diff: DiffState,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
        let diff = crate::diff::DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .build(s, &crate::Kit::neutral(true));
        rune::el()
            .key("stop")
            .w_full()
            .h_full()
            .focusable(true)
            .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| s.diff.key(ev, tx))
            .child(diff)
    }

    let mut rt = rune::Runtime::new(
        App { diff: two_file_multi_hunk_diff() },
        view,
        (640.0, 320.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_diff(&mut rt);

    let code = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("/code") && !e.exiting)
        .expect("mounted code cell");
    rt.pointer_down(code.rect[0] + 8.0, code.rect[1] + 8.0);
    rt.pointer_up(code.rect[0] + 8.0, code.rect[1] + 8.0);
    settle_diff(&mut rt);
    assert_eq!(focused_el_key(&rt).as_deref(), Some("stop"));

    rt.key(text_key("]"));
    settle_diff(&mut rt);
    assert_eq!(rt.state.diff.visible_file(), 1);
}

#[test]
fn key_blocks_inside_annotation_inputs_and_custom_note_editors() {
    struct App {
        diff: DiffState,
        note: rune::TextEdit,
        read_only_note: rune::TextEdit,
        search: rune::TextEdit,
        use_preview: bool,
        scroll_bar: bool,
        preview_took: Vec<bool>,
    }
    fn view(s: &App, cx: &mut rune::Cx<App>) -> rune::El {
        cx.web_focus();
        let k = crate::Kit::neutral(true);
        let mut dv = crate::diff::DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .annotation(|s: &App, a: &Annotation| {
                if a.id == "c1" {
                    rune::col()
                        .w_full()
                        .child(
                            rune::text_input(&s.note, rune::TextStyle::new(13.0, 400.0))
                                .key("note-input")
                                .size(240.0, 24.0)
                                .on_edit(|s: &mut App| &mut s.note),
                        )
                        .child(
                            rune::text_input(&s.read_only_note, rune::TextStyle::new(13.0, 400.0))
                                .key("note-ro")
                                .read_only(true)
                                .size(240.0, 24.0)
                                .on_edit(|s: &mut App| &mut s.read_only_note),
                        )
                        .child(
                            rune::el()
                                .key("note-custom")
                                .size(120.0, 24.0)
                                .focusable(true)
                                .tab_always(true),
                        )
                } else {
                    rune::el()
                }
            });
        if s.scroll_bar {
            dv = dv.scroll_bar(true);
        }
        let mut stop = rune::col()
            .key("stop")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .focusable(true)
            .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| s.diff.key(ev, tx))
            .child(dv.build(s, &k));
        if s.use_preview {
            stop = stop.on_key_preview(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                let took = s.diff.key(ev, tx);
                s.preview_took.push(took);
                took
            });
        }
        rune::col()
            .w_full()
            .h_full()
            .child(
                rune::text_input(&s.search, rune::TextStyle::new(13.0, 400.0))
                    .key("search")
                    .size(240.0, 24.0)
                    .on_edit(|s: &mut App| &mut s.search),
            )
            .child(stop)
    }

    for (mode, scroll_bar, use_preview) in [
        (DiffMode::Unified, false, false),
        (DiffMode::Unified, true, true),
        (DiffMode::Split, false, false),
        (DiffMode::Split, true, true),
    ] {
        let mut diff = two_file_multi_hunk_diff();
        diff.set_mode(mode);
        let at = LineRef::new(Side::New, 10);
        diff.set_annotations(vec![Annotation::new(0, at, "c1")]);
        let sel = LineRange::line(0, at);
        diff.set_selection(Some(sel));
        let mut rt = rune::Runtime::new(
            App {
                diff,
                note: rune::TextEdit::default(),
                read_only_note: rune::TextEdit::new("readonly"),
                search: rune::TextEdit::default(),
                use_preview,
                scroll_bar,
                preview_took: Vec::new(),
            },
            view,
            (800.0, 480.0),
            rune::Env::new(true, 1.0),
        );
        rt.on_key = Some(|s, ev, tx| s.diff.key(ev, tx));
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        settle_diff(&mut rt);

        // 1. Editable annotation text_input keeps typing, Escape, and its own Cmd-C selection.
        rt.update(|_, tx| tx.focus("note-input", true));
        settle_diff(&mut rt);
        assert!(rt.state.note.focused);
        for ch in ["j", "k", "]", "["] {
            rt.key(text_key(ch));
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.note.text, "jk][", "mode={mode:?} sb={scroll_bar} preview={use_preview}");
        assert_eq!(rt.state.diff.visible_file(), 0);
        assert_eq!(rt.state.diff.selection(), Some(sel));

        // Cmd-C with text selected inside the annotation input copies the input text when not intercepted by preview.
        if !use_preview {
            rt.update(|s, _| s.note.set_selection(0, 4));
            rt.frame(1.0 / 60.0);
            rt.key(rune::KeyEvent {
                key: rune::Key::Command('c'),
                mods: rune::Mods { cmd: true, ..rune::Mods::default() },
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("jk]["));
        }

        // Escape blurs the annotation input without clearing the diff selection.
        rt.key(plain_key(rune::Key::Escape));
        settle_diff(&mut rt);
        assert!(!rt.state.note.focused);
        assert_eq!(rt.state.diff.selection(), Some(sel));

        // 2. Read-only text_input inside annotation also blocks nav and Escape.
        rt.update(|_, tx| tx.focus("note-ro", true));
        settle_diff(&mut rt);
        for ev in [text_key("]"), text_key("j"), plain_key(rune::Key::Escape)] {
            rt.key(ev);
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.diff.visible_file(), 0);
        assert_eq!(rt.state.diff.selection(), Some(sel));

        // 3. Custom focusable non-input note widget inside annotation also blocks nav and Escape.
        rt.update(|_, tx| tx.focus("note-custom", true));
        settle_diff(&mut rt);
        assert_eq!(focused_el_key(&rt).as_deref(), Some("note-custom"));
        for ev in [text_key("]"), text_key("["), text_key("j"), text_key("k"), plain_key(rune::Key::Escape)] {
            rt.key(ev);
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.diff.visible_file(), 0, "custom note blocked ]: mode={mode:?} sb={scroll_bar}");
        assert_eq!(rt.state.diff.nav, None);
        assert_eq!(rt.state.diff.selection(), Some(sel));

        // 4. External search bar outside diff keeps typing and Escape.
        rt.update(|_, tx| tx.focus("search", true));
        settle_diff(&mut rt);
        for ch in ["]", "j", "k", "["] {
            rt.key(text_key(ch));
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.search.text, "]jk[");
        assert_eq!(rt.state.diff.visible_file(), 0);
        assert_eq!(rt.state.diff.selection(), Some(sel));

        if use_preview {
            assert!(
                rt.state.preview_took.iter().all(|&t| !t),
                "preview must not consume keys while annotation widgets hold focus: {:?}",
                rt.state.preview_took
            );
        }
    }
}

#[test]
fn window_and_ancestor_on_key_protect_unrelated_controls_while_allowing_unfocused_and_diff_chrome() {
    struct App {
        left: DiffState,
        right: DiffState,
        window_took: Option<bool>,
        left_took: Option<bool>,
        right_took: Option<bool>,
        pane_took: Option<bool>,
    }
    fn view(s: &App, cx: &mut rune::Cx<App>) -> rune::El {
        cx.web_focus();
        let k = crate::Kit::neutral(true);
        let left = crate::diff::DiffView::new(|s: &App| &s.left, |s: &mut App| &mut s.left)
            .key("left-diff")
            .build(s, &k);
        let right = crate::diff::DiffView::new(|s: &App| &s.right, |s: &mut App| &mut s.right)
            .key("right-diff")
            .build(s, &k);
        rune::col()
            .w_full()
            .h_full()
            .child(
                rune::el()
                    .key("outside-btn")
                    .role("button")
                    .label("Outside")
                    .size(80.0, 24.0)
                    .on_press(|_: &mut App| {}),
            )
            .child(
                rune::col()
                    .key("pane")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                        let took = s.left.key(ev, tx);
                        s.pane_took = Some(took);
                        took
                    })
                    .child(
                        rune::el()
                            .key("sibling-btn")
                            .role("button")
                            .label("Sibling")
                            .size(80.0, 24.0)
                            .on_press(|_: &mut App| {}),
                    )
                    .child(left),
            )
            .child(right)
    }

    let compact = || {
        DiffState::new(vec![
            FileDiff::from_texts("a.rs", "old a\n", "line ten\n"),
            FileDiff::from_texts("b.rs", "old b\n", "new b\n"),
        ])
    };
    let mut left = compact();
    let sel = LineRange::line(0, LineRef::new(Side::New, 1));
    left.set_selection(Some(sel));
    let right = compact();
    let mut rt = rune::Runtime::new(
        App { left, right, window_took: None, left_took: None, right_took: None, pane_took: None },
        view,
        (800.0, 600.0),
        rune::Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, tx| {
        let lt = s.left.key(ev, tx);
        let rt_took = !lt && s.right.key(ev, tx);
        s.left_took = Some(lt);
        s.right_took = Some(rt_took);
        let took = lt || rt_took;
        s.window_took = Some(took);
        took
    });
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);
    settle_diff(&mut rt);

    // 1. Window-level on_key with nothing focused (tx.focused() == None) works.
    assert_eq!(focused_el_key(&rt), None);
    rt.key(text_key("]"));
    settle_diff(&mut rt);
    assert_eq!(rt.state.window_took, Some(true));
    assert_eq!(rt.state.left.visible_file(), 1);
    rt.key(text_key("["));
    settle_diff(&mut rt);
    assert_eq!(rt.state.left.visible_file(), 0);

    // 2. Window-level on_key refuses j/k/]/[/Escape when an unrelated button has focus.
    rt.update(|_, tx| tx.focus("outside-btn", true));
    settle_diff(&mut rt);
    assert_eq!(focused_el_key(&rt).as_deref(), Some("outside-btn"));
    for ev in [text_key("]"), text_key("["), text_key("j"), text_key("k"), plain_key(rune::Key::Escape)] {
        rt.state.window_took = None;
        rt.key(ev);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.window_took, Some(false));
    }
    assert_eq!(rt.state.left.visible_file(), 0);
    assert_eq!(rt.state.right.visible_file(), 0);
    assert_eq!(rt.state.left.selection(), Some(sel));

    // Cmd-C still copies selected diff lines when an unrelated button is focused (unchanged behavior).
    rt.key(rune::KeyEvent {
        key: rune::Key::Command('c'),
        mods: rune::Mods { ctrl: true, ..rune::Mods::default() },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.window_took, Some(true));
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("line ten"));

    // 3. Ancestor pane's on_key refuses keys bubbled from a sibling button outside left-diff.
    rt.update(|_, tx| tx.focus("sibling-btn", true));
    settle_diff(&mut rt);
    assert_eq!(focused_el_key(&rt).as_deref(), Some("sibling-btn"));
    rt.state.pane_took = None;
    rt.state.window_took = None;
    rt.key(text_key("]"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pane_took, Some(false));
    assert_eq!(rt.state.window_took, Some(false));
    assert_eq!(rt.state.left.visible_file(), 0);

    let tab_to_suffix = |rt: &mut rune::Runtime<App>, suffix: &str| {
        let mut seen = Vec::new();
        for _ in 0..40 {
            if let Some(el) = rt.elements().into_iter().find(|e| e.focused) {
                if el.path.ends_with(suffix) { return; }
                seen.push(el.path);
            }
            rt.key(plain_key(rune::Key::Tab));
            settle_diff(rt);
        }
        panic!("Tab did not reach {suffix}; seen: {seen:?}");
    };

    // 4. Focusing a built-in toggle inside left-diff bubbles through pane's on_key and moves left-diff.
    tab_to_suffix(&mut rt, "left-diff/scroll/rows/df0/inner/toggle");
    assert_eq!(rt.state.left.visible_file(), 0);
    rt.state.pane_took = None;
    rt.key(text_key("]"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pane_took, Some(true));
    assert_eq!(rt.state.left.visible_file(), 1);
    assert_eq!(rt.state.right.visible_file(), 0);

    // 5. Focusing a built-in toggle inside right-diff routes to right-diff only (not left-diff).
    tab_to_suffix(&mut rt, "right-diff/scroll/rows/df0/inner/toggle");
    let left_nav_before = rt.state.left.nav;
    rt.state.left_took = None;
    rt.state.right_took = None;
    rt.key(text_key("]"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.left_took, Some(false), "left-diff refuses key focused in right-diff");
    assert_eq!(rt.state.right_took, Some(true), "right-diff handles key focused in right-diff");
    assert_eq!(rt.state.left.nav, left_nav_before, "left-diff nav untouched");
    assert_eq!(rt.state.right.visible_file(), 1, "right-diff moves to file 1");

    // Size invariant: Tx remains within its 400-byte budget.
    assert!(std::mem::size_of::<rune::Tx>() <= 400);
}

#[test]
fn copy_prefers_active_text_selection_over_selected_lines_12883() {
    struct App {
        diff: DiffState,
        focusable: bool,
        whole: bool,
        wrap_stop: bool,
        last_took: Option<bool>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
        let mut dv = crate::diff::DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .focusable(s.focusable);
        if s.whole {
            dv = dv.whole(true);
        }
        let built = dv.build(s, &crate::Kit::neutral(true));
        if s.wrap_stop {
            rune::el()
                .key("stop")
                .w_full()
                .h_full()
                .focusable(true)
                .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
                    let took = s.diff.key(ev, tx);
                    s.last_took = Some(took);
                    took
                })
                .child(built)
        } else {
            rune::col().w_full().h_full().child(built)
        }
    }

    let find = |rt: &rune::Runtime<App>, suffix: &str| {
        let want = format!("/{suffix}");
        rt.elements()
            .into_iter()
            .find(|e| (e.path == suffix || e.path.ends_with(&want)) && !e.exiting)
            .unwrap_or_else(|| panic!("element ending with `{suffix}` not found"))
    };
    let drag_points = |rt: &mut rune::Runtime<App>, (x0, y0): (f32, f32), (x1, y1): (f32, f32)| {
        rt.pointer_move(x0, y0);
        settle_diff(rt);
        rt.pointer_down(x0, y0);
        settle_diff(rt);
        for i in 1..=6 {
            let t = i as f32 / 6.0;
            rt.pointer_move(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x1, y1);
        settle_diff(rt);
    };
    let copy_ev = rune::KeyEvent {
        key: rune::Key::Command('c'),
        mods: rune::Mods { cmd: true, ..rune::Mods::default() },
    };

    // 1. Exact #12883 repro across virtualized unified, split, and non-virtualized `whole(true)`.
    for (mode, whole) in [
        (DiffMode::Unified, false),
        (DiffMode::Split, false),
        (DiffMode::Unified, true),
    ] {
        let mut diff = DiffState::new(vec![FileDiff::from_texts(
            "a.rs",
            "alpha one\nbeta old\ngamma three\n",
            "alpha one\nbeta word\ngamma three\n",
        )]);
        diff.set_mode(mode);
        let mut rt = rune::Runtime::new(
            App { diff, focusable: true, whole, wrap_stop: false, last_took: None },
            view,
            (800.0, 400.0),
            rune::Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        settle_diff(&mut rt);

        // Focus the diff root.
        rt.key(plain_key(rune::Key::Tab));
        settle_diff(&mut rt);
        assert_eq!(focused_el_key(&rt).as_deref(), Some("diff"));

        // Step 1: Drag over line numbers to select lines 1..=2 on the new side.
        let (g0, g1) = if mode == DiffMode::Split {
            (find(&rt, "df0.c1/new/n"), find(&rt, "df0.o2/new/n"))
        } else {
            (find(&rt, "df0.c1/gutter/nn"), find(&rt, "df0.n2/gutter/nn"))
        };
        drag_points(
            &mut rt,
            (g0.rect[0] + g0.rect[2] * 0.5, g0.rect[1] + g0.rect[3] * 0.5),
            (g1.rect[0] + g1.rect[2] * 0.5, g1.rect[1] + g1.rect[3] * 0.5),
        );
        let line_sel = rt.state.diff.selection().expect("lines selected");
        assert_eq!(rt.state.diff.selected_text().as_deref(), Some("alpha one\nbeta word"));

        // With only lines selected, Cmd/Ctrl+C copies the selected lines.
        rt.key(copy_ev.clone());
        settle_diff(&mut rt);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("alpha one\nbeta word"),
            "mode={mode:?} whole={whole}: lines copied when no text is selected"
        );

        // Step 2: Drag over a word in the code to select it; line selection stays active.
        let code_suffix = if mode == DiffMode::Split { "df0.o2/new/code/text" } else { "df0.n2/code/text" };
        let code = find(&rt, code_suffix);
        let mid_y = code.rect[1] + code.rect[3] * 0.5;
        drag_points(&mut rt, (code.rect[0] + 1.0, mid_y), (code.rect[0] + 34.0, mid_y));
        assert_eq!(rt.state.diff.selection(), Some(line_sel), "lines stay selected after dragging code text");
        let word = rt.selected_text().expect("code text selected");
        assert!(
            !word.is_empty() && word != "alpha one\nbeta word",
            "mode={mode:?} whole={whole}: expected partial code selection, got {word:?}"
        );

        // Step 3: Cmd/Ctrl+C copies the selected text instead of the lines.
        clipboard.set_text("sentinel");
        rt.key(copy_ev.clone());
        settle_diff(&mut rt);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(word.as_str()),
            "mode={mode:?} whole={whole}: Cmd/Ctrl+C must copy active text selection"
        );

        // Non-macOS Ctrl+Insert also yields to the active text selection.
        #[cfg(not(target_os = "macos"))]
        {
            clipboard.set_text("sentinel-ins");
            rt.key(rune::KeyEvent {
                key: rune::Key::Insert,
                mods: rune::Mods { ctrl: true, ..rune::Mods::default() },
            });
            settle_diff(&mut rt);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some(word.as_str()),
                "mode={mode:?} whole={whole}: Ctrl+Insert must copy active text selection"
            );
        }

        // Reverse order (mouse): dragging line numbers again clears text selection and copies lines.
        drag_points(
            &mut rt,
            (g0.rect[0] + g0.rect[2] * 0.5, g0.rect[1] + g0.rect[3] * 0.5),
            (g1.rect[0] + g1.rect[2] * 0.5, g1.rect[1] + g1.rect[3] * 0.5),
        );
        assert_eq!(rt.selected_text(), None, "gutter drag clears text selection");
        clipboard.set_text("sentinel-gutter");
        rt.key(copy_ev.clone());
        settle_diff(&mut rt);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("alpha one\nbeta word"),
            "mode={mode:?} whole={whole}: gutter selection after text selection copies lines"
        );

        // Reverse order (keyboard): selecting a line via Space/Shift+Down clears older text selection.
        drag_points(&mut rt, (code.rect[0] + 1.0, mid_y), (code.rect[0] + 34.0, mid_y));
        assert_eq!(rt.selected_text().as_deref(), Some(word.as_str()));
        rt.key(plain_key(rune::Key::Down));
        rt.key(text_key(" "));
        settle_diff(&mut rt);
        assert_eq!(rt.selected_text(), None, "keyboard line selection clears older text selection");
        let expected_line = rt.state.diff.selected_text().expect("keyboard-selected line");
        clipboard.set_text("sentinel-kbd");
        rt.key(copy_ev.clone());
        settle_diff(&mut rt);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(expected_line.as_str()),
            "mode={mode:?} whole={whole}: keyboard line selection after text selection copies lines"
        );
    }

    // 2. Wrapping focus stop / window `on_key` calling `DiffState::key` yields too.
    for wrap_stop in [true, false] {
        let mut diff = DiffState::new(vec![FileDiff::from_texts("a.rs", "old line\n", "hello world\n")]);
        diff.set_selection(Some(LineRange::line(0, LineRef::new(Side::New, 1))));
        let mut rt = rune::Runtime::new(
            App { diff, focusable: false, whole: false, wrap_stop, last_took: None },
            view,
            (800.0, 400.0),
            rune::Env::new(true, 1.0),
        );
        if !wrap_stop {
            rt.on_key = Some(|s, ev, tx| {
                let took = s.diff.key(ev, tx);
                s.last_took = Some(took);
                took
            });
        }
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        settle_diff(&mut rt);
        if wrap_stop {
            rt.key(plain_key(rune::Key::Tab));
            settle_diff(&mut rt);
        }
        rt.update(|_, tx| tx.select_text("df0.n1/code/text", 0..5));
        settle_diff(&mut rt);
        assert_eq!(rt.selected_text().as_deref(), Some("hello"));

        rt.key(copy_ev.clone());
        settle_diff(&mut rt);
        assert_eq!(rt.state.last_took, Some(false), "wrap_stop={wrap_stop}: DiffState::key yields copy");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("hello"),
            "wrap_stop={wrap_stop}: runtime copies selected text"
        );
    }
}
