use crate::edit::Affinity as EditAffinity;
use crate::text::Affinity;
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextGeometryLine, TextStyle, col,
    text_input,
};

fn key(k: Key) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods::default(),
    }
}

struct HistoryApp {
    edit: TextEdit,
    history: Vec<String>,
    hist_idx: Option<usize>,
    draft: String,
    seen: Vec<(Key, Option<(usize, usize)>, Option<bool>, Option<bool>)>,
    unmounted_seen: Option<(usize, usize)>,
    empty_key_seen: Option<(usize, usize)>,
    path_seen: Option<(usize, usize)>,
    single_line: bool,
    nowrap: bool,
    secure: bool,
    mounted: bool,
    width: f32,
}

impl HistoryApp {
    fn new(text: &str) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        Self {
            edit,
            history: vec!["prev-1".into(), "prev-2".into()],
            hist_idx: None,
            draft: String::new(),
            seen: Vec::new(),
            unmounted_seen: None,
            empty_key_seen: None,
            path_seen: None,
            single_line: false,
            nowrap: false,
            secure: false,
            mounted: true,
            width: 120.0,
        }
    }

    fn history_prev(&mut self) {
        let next = match self.hist_idx {
            None => {
                self.draft = self.edit.text.clone();
                self.history.len().checked_sub(1)
            }
            Some(i) => i.checked_sub(1),
        };
        if let Some(i) = next {
            self.hist_idx = Some(i);
            let len = self.history[i].len();
            self.edit.text = self.history[i].clone();
            self.edit.set_caret(len);
        }
    }

    fn history_next(&mut self) {
        let Some(i) = self.hist_idx else { return };
        if i + 1 < self.history.len() {
            self.hist_idx = Some(i + 1);
            let len = self.history[i + 1].len();
            self.edit.text = self.history[i + 1].clone();
            self.edit.set_caret(len);
        } else {
            self.hist_idx = None;
            let len = self.draft.len();
            self.edit.text = std::mem::take(&mut self.draft);
            self.edit.set_caret(len);
        }
    }
}

fn history_view(s: &HistoryApp, _: &mut Cx<HistoryApp>) -> El {
    let mut root = col().key("composer").size(s.width, 240.0);
    if s.mounted {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("prompt")
            .w_full()
            .on_edit(|s: &mut HistoryApp| &mut s.edit)
            .on_input_key(|s: &mut HistoryApp, ev, tx| {
                let vl = tx.input_visual_line("prompt");
                let top = tx.input_at_visual_edge("prompt", true);
                let bot = tx.input_at_visual_edge("prompt", false);
                s.unmounted_seen = tx.input_visual_line("missing");
                s.empty_key_seen = tx.input_visual_line("");
                s.path_seen = tx.input_visual_line("composer/prompt");
                s.seen.push((ev.key.clone(), vl, top, bot));
                match ev.key {
                    Key::Up if top == Some(true) => {
                        s.history_prev();
                        true
                    }
                    Key::Down if bot == Some(true) => {
                        s.history_next();
                        true
                    }
                    _ => false,
                }
            });
        if s.single_line {
            field = field.single_line();
        }
        if s.nowrap {
            field = field.nowrap();
        }
        if s.secure {
            field = field.secure();
        }
        root = root.child(field);
    }
    root
}

fn make_rt(app: HistoryApp) -> Runtime<HistoryApp> {
    let w = app.width;
    let mut rt = Runtime::new(app, history_view, (w, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn find_soft_wrap_boundary(rt: &Runtime<HistoryApp>) -> usize {
    let first = rt.text_line("prompt", 0).expect("first line");
    first.next.expect("text must soft-wrap onto at least two lines")
}

#[test]
fn empty_and_single_line_fields_are_at_both_visual_edges() {
    let mut rt = make_rt(HistoryApp::new(""));
    assert_eq!(rt.input_visual_line("prompt"), Some((0, 1)));
    assert_eq!(rt.input_at_visual_edge("prompt", true), Some(true));
    assert_eq!(rt.input_at_visual_edge("prompt", false), Some(true));

    rt.key(key(Key::Up));
    rt.frame(0.0);
    let last = rt.state.seen.last().unwrap();
    assert_eq!((last.1, last.2, last.3), (Some((0, 1)), Some(true), Some(true)));
    assert_eq!(rt.state.path_seen, Some((0, 1)));
    assert_eq!(rt.state.unmounted_seen, None);
    assert_eq!(rt.state.empty_key_seen, None);
    assert_eq!(rt.state.edit.text, "prev-2", "Up on empty field loads previous history");

    // Explicit .single_line() stays (0, 1) even for long text that would otherwise wrap.
    let mut sl = HistoryApp::new("alpha beta gamma delta epsilon zeta eta theta");
    sl.single_line = true;
    sl.edit.set_caret(20);
    let mut rt = make_rt(sl);
    assert_eq!(rt.input_visual_line("prompt"), Some((0, 1)));
    rt.key(key(Key::Down));
    rt.frame(0.0);
    let last = rt.state.seen.last().unwrap();
    assert_eq!((last.1, last.2, last.3), (Some((0, 1)), Some(true), Some(true)));
}

#[test]
fn empty_field_with_wrapping_placeholder_still_reports_single_line() {
    struct S {
        edit: TextEdit,
        seen: Option<(usize, usize)>,
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        S { edit, seen: None },
        |s: &S, _: &mut Cx<S>| {
            col().size(80.0, 200.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("p")
                    .w_full()
                    .placeholder("a very long placeholder message that wraps across multiple lines", crate::Color::WHITE)
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_input_key(|s: &mut S, _, tx| {
                        s.seen = tx.input_visual_line("p");
                        true
                    }),
            )
        },
        (80.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.seen, Some((0, 1)));
}

#[test]
fn hard_wrapped_multiline_navigates_history_only_on_first_and_last_lines() {
    let mut app = HistoryApp::new("one\ntwo\nthree");
    app.edit.set_caret(5); // inside "two" (line 1 of 3)
    let mut rt = make_rt(app);
    assert_eq!(rt.input_visual_line("prompt"), Some((1, 3)));
    assert_eq!(rt.input_at_visual_edge("prompt", true), Some(false));
    assert_eq!(rt.input_at_visual_edge("prompt", false), Some(false));

    // Up from middle line lets the editor move to line 0 instead of triggering history.
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "one\ntwo\nthree");
    assert_eq!(rt.state.seen[0].1, Some((1, 3)));
    assert!(rt.state.edit.focus <= 3, "caret moved to first line: {}", rt.state.edit.focus);

    // Up again from line 0 triggers history synchronously and consumes the key.
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.seen[1].1, Some((0, 3)));
    assert_eq!(rt.state.edit.text, "prev-2");

    // Down on single-line history entry restores the draft.
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "one\ntwo\nthree");

    // Caret right after '\n' belongs to the next line for BOTH affinities.
    rt.state.edit.focus = 4;
    rt.state.edit.anchor = 4;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((1, 3)));
    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((1, 3)));

    // Trailing newline counts as an extra blank line on both wrapped and nowrap layouts.
    for nowrap in [false, true] {
        let mut a = HistoryApp::new("one\n");
        a.nowrap = nowrap;
        a.edit.set_caret(3); // before '\n'
        let mut r = make_rt(a);
        assert_eq!(r.input_visual_line("prompt"), Some((0, 2)), "nowrap={nowrap} before \\n");
        assert_eq!(r.input_at_visual_edge("prompt", false), Some(false));
        r.state.edit.set_caret(4); // after '\n'
        r.state.edit.affinity = EditAffinity::Upstream;
        r.invalidate();
        r.frame(0.0);
        assert_eq!(r.input_visual_line("prompt"), Some((1, 2)), "nowrap={nowrap} after \\n");
        assert_eq!(r.input_at_visual_edge("prompt", true), Some(false));
        assert_eq!(r.input_at_visual_edge("prompt", false), Some(true));
    }
}

#[test]
fn soft_wrapped_boundary_distinguishes_upstream_and_downstream_affinity() {
    let text = "alpha beta gamma delta epsilon zeta eta theta";
    let mut rt = make_rt(HistoryApp::new(text));
    let wrap_byte = find_soft_wrap_boundary(&rt);
    let (_, total) = rt.input_visual_line("prompt").unwrap();
    assert!(total >= 3, "expected at least 3 wrapped visual lines, got {total}");

    // At the first soft-wrap boundary:
    // - Affinity::Upstream sits at the end of visual line 0 -> top edge = true -> Up triggers history!
    // - Affinity::Downstream sits at the start of visual line 1 -> top edge = false -> Up moves caret!
    rt.state.edit.anchor = wrap_byte;
    rt.state.edit.focus = wrap_byte;
    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.key(key(Key::Up)); // also exercises live access() reading mutated focus/affinity before commit!
    rt.frame(0.0);
    let first = &rt.state.seen[0];
    assert_eq!(first.1, Some((1, total)), "Downstream at first wrap is line 1");
    assert_eq!(first.2, Some(false), "Downstream at first wrap is NOT at top edge");
    assert_eq!(rt.state.edit.text, text, "Up declined so editor moved caret up");
    assert!(rt.state.edit.focus < wrap_byte, "editor moved caret onto line 0");

    // Now set the exact same byte with Affinity::Upstream (no frame() needed before key!).
    rt.state.edit.anchor = wrap_byte;
    rt.state.edit.focus = wrap_byte;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.key(key(Key::Up));
    rt.frame(0.0);
    let second = &rt.state.seen[1];
    assert_eq!(second.1, Some((0, total)), "Upstream at first wrap is line 0");
    assert_eq!(second.2, Some(true), "Upstream at first wrap IS at top edge");
    assert_eq!(rt.state.edit.text, "prev-2", "Up consumed to navigate history");

    // Check the last soft-wrap boundary for bottom edge.
    let mut rt = make_rt(HistoryApp::new(text));
    let mut last_start = 0;
    while let Some(next) = rt.text_line("prompt", last_start).unwrap().next {
        last_start = next;
    }
    let (_, total) = rt.input_visual_line("prompt").unwrap();
    assert!(last_start > 0);

    rt.state.edit.anchor = last_start;
    rt.state.edit.focus = last_start;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((total - 2, total)));
    assert_eq!(rt.input_at_visual_edge("prompt", false), Some(false));

    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((total - 1, total)));
    assert_eq!(rt.input_at_visual_edge("prompt", false), Some(true));
}

#[test]
fn soft_wrapped_paragraph_inside_multiline_layout_respects_affinity() {
    // Presence of '\n' forces TextLayout::Paragraphs on wrapped text_input.
    let text = "alpha beta gamma delta epsilon\nshort\nzeta eta theta iota kappa";
    let mut rt = make_rt(HistoryApp::new(text));
    let wrap_p0 = find_soft_wrap_boundary(&rt);
    let nl0 = text.find('\n').unwrap();
    assert!(wrap_p0 < nl0, "first paragraph must soft-wrap before first \\n");
    let (_, total) = rt.input_visual_line("prompt").unwrap();
    assert!(total >= 4, "expected >= 4 visual lines across 3 paragraphs, got {total}");

    rt.state.edit.anchor = wrap_p0;
    rt.state.edit.focus = wrap_p0;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.seen[0].1, Some((0, total)));
    assert_eq!(rt.state.seen[0].2, Some(true));
    assert_eq!(rt.state.edit.text, "prev-2");

    let mut rt = make_rt(HistoryApp::new(text));
    rt.state.edit.anchor = wrap_p0;
    rt.state.edit.focus = wrap_p0;
    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.seen[0].1, Some((1, total)));
    assert_eq!(rt.state.seen[0].2, Some(false));
    assert_eq!(rt.state.edit.text, text);
}

#[test]
fn rtl_and_multibyte_utf8_wrapped_lines_respect_affinity() {
    // Multi-byte UTF-8 (accented Latin + Greek + emoji/symbols rendered by bundled fallback).
    let utf8 = "café résumé naïve über façade résumé café naïve";
    let mut rt = make_rt(HistoryApp::new(utf8));
    let wrap = find_soft_wrap_boundary(&rt);
    assert!(utf8.is_char_boundary(wrap));
    let (_, total) = rt.input_visual_line("prompt").unwrap();
    assert!(total >= 2);

    rt.state.edit.anchor = wrap;
    rt.state.edit.focus = wrap;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((0, total)));
    assert_eq!(rt.input_at_visual_edge("prompt", true), Some(true));
    rt.state.edit.affinity = EditAffinity::Downstream;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((1, total)));
    assert_eq!(rt.input_at_visual_edge("prompt", true), Some(false));

    // RTL Arabic with explicit newline + soft wrap at narrow width.
    let rtl = "مرحبا بالعالم مرحبا بالعالم مرحبا بالعالم\nسطر ثاني";
    let mut app = HistoryApp::new(rtl);
    app.width = 70.0;
    let mut rt = make_rt(app);
    let nl = rtl.find('\n').unwrap();
    let (_, total) = rt.input_visual_line("prompt").unwrap();
    assert!(total >= 2);

    // Byte 0 is always on visual line 0 (even in RTL before an explicit break).
    rt.state.edit.set_caret(0);
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.input_visual_line("prompt"), Some((0, total)));
    assert_eq!(rt.input_at_visual_edge("prompt", true), Some(true));

    // Byte after '\n' is on the second paragraph (not line 0).
    let after_nl = nl + 1;
    rt.state.edit.anchor = after_nl;
    rt.state.edit.focus = after_nl;
    rt.state.edit.affinity = EditAffinity::Upstream;
    rt.invalidate();
    rt.frame(0.0);
    let (line_after, _) = rt.input_visual_line("prompt").unwrap();
    assert!(line_after >= 1, "after RTL \\n must not be line 0: {line_after}");

    // If the first Arabic paragraph soft-wrapped, verify Upstream/Downstream differ there too.
    if let Some(rtl_wrap) = rt.text_line("prompt", 0).unwrap().next.filter(|&b| b < nl) {
        rt.state.edit.anchor = rtl_wrap;
        rt.state.edit.focus = rtl_wrap;
        rt.state.edit.affinity = EditAffinity::Upstream;
        rt.invalidate();
        rt.frame(0.0);
        assert_eq!(rt.input_visual_line("prompt"), Some((0, total)));
        rt.state.edit.affinity = EditAffinity::Downstream;
        rt.invalidate();
        rt.frame(0.0);
        assert_eq!(rt.input_visual_line("prompt"), Some((1, total)));
    }
}

#[test]
fn unmounted_unlaid_out_secure_and_preview_handlers_behave_cleanly() {
    // Before first frame (not yet laid out): returns None.
    let rt_unlaid = Runtime::new(
        HistoryApp::new("hello"),
        history_view,
        (120.0, 240.0),
        Env::new(true, 1.0),
    );
    assert_eq!(rt_unlaid.input_visual_line("prompt"), None);
    assert_eq!(rt_unlaid.input_at_visual_edge("prompt", true), None);

    // Unmounted after frame: returns None.
    let mut app = HistoryApp::new("hello");
    app.mounted = false;
    let rt_unmounted = make_rt(app);
    assert_eq!(rt_unmounted.input_visual_line("prompt"), None);

    // Secure field: returns None both on Runtime and inside on_input_key.
    let mut sec = HistoryApp::new("secret\nsecond");
    sec.secure = true;
    let mut rt_sec = make_rt(sec);
    assert_eq!(rt_sec.input_visual_line("prompt"), None);
    rt_sec.key(key(Key::Up));
    rt_sec.frame(0.0);
    assert_eq!(rt_sec.state.seen[0].1, None);
    assert_eq!(rt_sec.state.seen[0].2, None);
    assert_eq!(rt_sec.state.seen[0].3, None);

    // Outside key handlers (e.g. Runtime::update): Tx returns None while Runtime reads the layout.
    let mut rt = make_rt(HistoryApp::new("one\ntwo"));
    let mut from_update = Some((99, 99));
    rt.update(|_, tx| from_update = tx.input_visual_line("prompt"));
    assert_eq!(from_update, None);
    assert_eq!(rt.input_visual_line("prompt"), Some((1, 2)));

    // Readable inside ancestor El::on_key_preview while the field holds focus.
    struct Preview {
        edit: TextEdit,
        seen: Option<(usize, usize)>,
    }
    let mut edit = TextEdit::new("one\ntwo");
    edit.focused = true;
    edit.set_caret(0);
    let mut rt_prev = Runtime::new(
        Preview { edit, seen: None },
        |s: &Preview, _: &mut Cx<Preview>| {
            col()
                .size(120.0, 120.0)
                .on_key_preview(|s: &mut Preview, _, tx| {
                    s.seen = tx.input_visual_line("p");
                    true
                })
                .child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("p")
                        .w_full()
                        .on_edit(|s: &mut Preview| &mut s.edit),
                )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_prev.frame(0.0);
    rt_prev.key(key(Key::Up));
    rt_prev.frame(0.0);
    assert_eq!(rt_prev.state.seen, Some((0, 2)));
}

#[test]
fn same_frame_consecutive_keys_see_live_caret_and_custom_geometry_respects_affinity() {
    let mut app = HistoryApp::new("one\ntwo");
    app.edit.set_caret(5); // line 1 of 2
    let mut rt = make_rt(app);
    // Queue two Ups in a single frame without calling frame() in between.
    rt.key(key(Key::Up));
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.seen.len(), 2);
    assert_eq!(rt.state.seen[0].1, Some((1, 2)), "first Up sees line 1");
    assert_eq!(rt.state.seen[1].1, Some((0, 2)), "second Up sees live moved caret on line 0");
    assert_eq!(rt.state.edit.text, "prev-2");

    // Custom TextGeometryLine soft-wrap vs explicit newline boundary.
    let soft = "hello world";
    let soft_lines = [
        TextGeometryLine { range: 0..6, rect: [0.0, 0.0, 60.0, 16.0], carets: vec![0.0; 7] },
        TextGeometryLine { range: 6..11, rect: [0.0, 16.0, 50.0, 16.0], carets: vec![0.0; 6] },
    ];
    assert_eq!(TextGeometryLine::visual_line(&soft_lines, soft, 6, Affinity::Upstream), Some((0, 2)));
    assert_eq!(TextGeometryLine::visual_line(&soft_lines, soft, 6, Affinity::Downstream), Some((1, 2)));

    let hard = "hello\nworld";
    let hard_lines = [
        TextGeometryLine { range: 0..6, rect: [0.0, 0.0, 60.0, 16.0], carets: vec![0.0; 7] },
        TextGeometryLine { range: 6..11, rect: [0.0, 16.0, 50.0, 16.0], carets: vec![0.0; 6] },
    ];
    assert_eq!(TextGeometryLine::visual_line(&hard_lines, hard, 6, Affinity::Upstream), Some((1, 2)));
    assert_eq!(TextGeometryLine::visual_line(&hard_lines, hard, 6, Affinity::Downstream), Some((1, 2)));
    assert_eq!(TextGeometryLine::visual_line(&[], "", 0, Affinity::Downstream), None);
}

#[test]
fn same_commit_up_down_caret_column_preservation_across_wrapped_blocks() {
    struct Blocks {
        a: TextEdit,
        b: TextEdit,
        transfers: usize,
        erased_off: Option<usize>,
    }

    fn view(s: &Blocks, _: &mut Cx<Blocks>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(130.0, 260.0)
            .gap(12.0)
            .child(
                text_input(&s.a, st)
                    .key("a")
                    .w_full()
                    .on_edit(|s: &mut Blocks| &mut s.a)
                    .on_input_key(|_: &mut Blocks, ev, tx| {
                        if ev.key == Key::Down && tx.input_at_visual_edge("a", false) == Some(true) {
                            let cx = tx.input_caret("a").expect("focused caret rect")[0];
                            tx.focus("b", false);
                            tx.text_offset_on_edge_line("b", true, cx, |s: &mut Blocks, off, _| {
                                s.a.focused = false;
                                s.b.focused = true;
                                s.b.set_caret(off.expect("edge offset on b"));
                                s.transfers += 1;
                            });
                            tx.text_offset_on_edge_line_erased("b", true, cx, |mut access, off, _| {
                                if let Some(s) = access.cast::<Blocks>() {
                                    s.erased_off = off;
                                }
                            });
                            return true;
                        }
                        false
                    }),
            )
            .child(
                text_input(&s.b, st)
                    .key("b")
                    .w_full()
                    .on_edit(|s: &mut Blocks| &mut s.b)
                    .on_input_key(|_: &mut Blocks, ev, tx| {
                        if ev.key == Key::Up && tx.input_at_visual_edge("b", true) == Some(true) {
                            let cx = tx.input_caret("b").expect("focused caret rect")[0];
                            tx.focus("a", false);
                            tx.text_offset_on_edge_line("a", false, cx, |s: &mut Blocks, off, _| {
                                s.b.focused = false;
                                s.a.focused = true;
                                s.a.set_caret(off.expect("edge offset on a"));
                                s.transfers += 1;
                            });
                            return true;
                        }
                        false
                    }),
            )
    }

    let mut a = TextEdit::new("alpha beta gamma delta epsilon zeta");
    a.focused = true;
    let b = TextEdit::new("one two three four five six seven eight");
    let mut rt = Runtime::new(
        Blocks {
            a,
            b,
            transfers: 0,
            erased_off: None,
        },
        view,
        (130.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Ensure both blocks actually soft-wrap onto multiple visual lines.
    let (_, a_total) = rt.input_visual_line("a").unwrap();
    let (_, b_total) = rt.input_visual_line("b").unwrap();
    assert!(a_total >= 2 && b_total >= 2, "expected wrapped blocks: a={a_total}, b={b_total}");

    // Place caret mid-way along block `a`'s last visual line.
    let a_end = rt.state.a.text.len();
    let a_last_start = rt.text_line("a", a_end).unwrap().start;
    let mid_a = rt.state.a.text.floor_char_boundary((a_last_start + a_end) / 2);
    assert!(mid_a > a_last_start && mid_a < a_end);
    rt.state.a.set_caret(mid_a);
    rt.invalidate();
    rt.frame(0.0);
    let a_caret_x = rt.input_caret("a").unwrap()[0];
    assert!(a_caret_x > 10.0, "caret should sit inside the line, not at x=0: {a_caret_x}");

    // Single Down key -> single frame(): lands directly at matching column on `b`'s first line
    // with ZERO intermediate byte-0 frame.
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.transfers, 1);
    assert!(rt.state.b.focused && !rt.state.a.focused);
    assert_eq!(rt.state.erased_off, Some(rt.state.b.focus));
    assert!(rt.state.b.focus > 0, "must not pass through byte 0 on first commit");
    assert_eq!(rt.input_visual_line("b").unwrap().0, 0, "must land on first visual line of b");
    let b_caret_x = rt.input_caret("b").unwrap()[0];
    assert!(
        (b_caret_x - a_caret_x).abs() <= 12.0,
        "column drifted on Down: a={a_caret_x}, b={b_caret_x}"
    );

    // Single Up key -> single frame(): returns directly to `a`'s last visual line near same column.
    rt.key(key(Key::Up));
    rt.frame(0.0);
    assert_eq!(rt.state.transfers, 2);
    assert!(rt.state.a.focused && !rt.state.b.focused);
    assert_eq!(rt.input_visual_line("a").unwrap().0 + 1, a_total);
    let a_back_x = rt.input_caret("a").unwrap()[0];
    assert!(
        (a_back_x - b_caret_x).abs() <= 12.0,
        "column drifted on Up: b={b_caret_x}, a_back={a_back_x}"
    );
}

#[test]
fn input_caret_matches_cx_caret_across_scroll_hscroll_ime_geometry_and_shift_selection() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct Parity {
        edit: TextEdit,
        single_line: bool,
        use_geom: bool,
        cx_caret: Rc<Cell<Option<[f32; 4]>>>,
        tx_caret: Option<[f32; 4]>,
    }

    fn view(s: &Parity, cx: &mut Cx<Parity>) -> El {
        s.cx_caret.set(cx.caret("field"));
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .w(120.0)
            .on_edit(|s: &mut Parity| &mut s.edit)
            .on_input_key(|s: &mut Parity, _, tx| {
                s.tx_caret = tx.input_caret("field");
                true
            });
        if s.single_line {
            field = field.single_line().h(26.0);
        }
        if s.use_geom {
            let lines = vec![TextGeometryLine {
                range: 0..s.edit.text.len(),
                rect: [0.0, 0.0, 100.0, 18.0],
                carets: (0..=s.edit.text.chars().count()).map(|k| k as f32 * 8.0).collect(),
            }];
            field = field.text_geometry(lines).size(120.0, 26.0);
        }
        col()
            .key("vp")
            .size(160.0, 50.0)
            .scroll(crate::ScrollSpec { stick_bottom: false })
            .child(crate::el().h(40.0))
            .child(field)
            .child(crate::el().h(80.0))
    }

    // 1. Vertical scroll + Shift selection (anchor != focus) parity.
    let mut edit = TextEdit::new("hello world\nsecond line");
    edit.focused = true;
    edit.anchor = 0;
    edit.focus = 6;
    let cx_caret = Rc::new(Cell::new(None));
    let mut rt = Runtime::new(
        Parity {
            edit,
            single_line: false,
            use_geom: false,
            cx_caret: cx_caret.clone(),
            tx_caret: None,
        },
        view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 25.0));
    rt.frame(0.0);
    rt.invalidate();
    rt.frame(0.0);
    let rt_rect = rt.input_caret("field").expect("runtime caret");
    assert_eq!(cx_caret.get(), Some(rt_rect), "vertical scroll Cx::caret parity");
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods { shift: true, ..Mods::default() },
    });
    rt.frame(0.0);
    assert_eq!(rt.state.tx_caret, Some(rt_rect), "non-empty Shift selection still reads active focus x");

    // 2. Active IME preedit parity.
    rt.state.edit.set_caret(5);
    rt.invalidate();
    rt.frame(0.0);
    rt.ime(crate::Ime::Preedit("かん".into(), Some((3, 3)), Vec::new()));
    rt.frame(0.0);
    rt.invalidate();
    rt.frame(0.0);
    let ime_rt = rt.input_caret("field").expect("ime caret");
    assert_eq!(cx_caret.get(), Some(ime_rt), "IME preedit Cx::caret parity");
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.tx_caret, Some(ime_rt));
    rt.ime(crate::Ime::Commit("漢".into()));
    rt.frame(0.0);

    // 3. Single-line horizontal scroll parity.
    let mut long = TextEdit::new("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    long.focused = true;
    long.set_caret(long.text.len());
    rt.state.edit = long;
    rt.state.single_line = true;
    rt.invalidate();
    rt.frame(0.0);
    rt.invalidate();
    rt.frame(0.0);
    let hscroll_rt = rt.input_caret("field").expect("hscroll caret");
    assert_eq!(cx_caret.get(), Some(hscroll_rt), "single-line hscroll Cx::caret parity");
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.tx_caret, Some(hscroll_rt));

    // 4. Custom El::text_geometry parity.
    let mut g_edit = TextEdit::new("abcdef");
    g_edit.focused = true;
    g_edit.set_caret(3);
    rt.state.edit = g_edit;
    rt.state.single_line = false;
    rt.state.use_geom = true;
    rt.invalidate();
    rt.frame(0.0);
    rt.invalidate();
    rt.frame(0.0);
    let geom_rt = rt.input_caret("field").expect("geom caret");
    assert_eq!(cx_caret.get(), Some(geom_rt), "text_geometry Cx::caret parity");
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.tx_caret, Some(geom_rt));
}

#[test]
fn scaled_and_rotated_source_fields_preserve_caret_column_via_input_caret() {
    struct Transformed {
        plain: TextEdit,
        scaled: TextEdit,
        rotated: TextEdit,
        dst: TextEdit,
        tx_scaled_caret: Option<[f32; 4]>,
        tx_rotated_caret: Option<[f32; 4]>,
        rotated_roundtrip: Option<usize>,
    }

    fn view(s: &Transformed, _: &mut Cx<Transformed>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 320.0)
            .gap(16.0)
            .child(
                text_input(&s.plain, st)
                    .key("plain")
                    .w(160.0)
                    .on_edit(|s: &mut Transformed| &mut s.plain),
            )
            .child(
                text_input(&s.scaled, st)
                    .key("scaled")
                    .w(160.0)
                    .origin(0.0, 0.0)
                    .scale(1.5)
                    .on_edit(|s: &mut Transformed| &mut s.scaled)
                    .on_input_key(|s: &mut Transformed, ev, tx| {
                        s.tx_scaled_caret = tx.input_caret("scaled");
                        if ev.key == Key::Down && tx.input_at_visual_edge("scaled", false) == Some(true) {
                            let cx = tx.input_caret("scaled").unwrap()[0];
                            tx.focus("dst", false);
                            tx.text_offset_on_edge_line("dst", true, cx, |s: &mut Transformed, off, _| {
                                s.scaled.focused = false;
                                s.dst.focused = true;
                                s.dst.set_caret(off.unwrap());
                            });
                            return true;
                        }
                        false
                    }),
            )
            .child(
                text_input(&s.dst, st)
                    .key("dst")
                    .w(240.0)
                    .on_edit(|s: &mut Transformed| &mut s.dst),
            )
            .child(
                text_input(&s.rotated, st)
                    .key("rotated")
                    .w(160.0)
                    .rotate(0.25)
                    .on_edit(|s: &mut Transformed| &mut s.rotated)
                    .on_input_key(|s: &mut Transformed, _, tx| {
                        s.tx_rotated_caret = tx.input_caret("rotated");
                        let cx = s.tx_rotated_caret.unwrap()[0];
                        tx.text_offset_on_edge_line("rotated", false, cx, |s: &mut Transformed, off, _| {
                            s.rotated_roundtrip = off;
                        });
                        true
                    }),
            )
    }

    let mut plain = TextEdit::new("abcdef\nghijkl");
    plain.set_caret(10);
    let mut scaled = TextEdit::new("abcdef\nghijkl");
    scaled.focused = true;
    scaled.set_caret(10);
    let mut rotated = TextEdit::new("abcdef\nghijkl");
    rotated.set_caret(10);
    let dst = TextEdit::new("0123456789abcdefghij");

    let mut rt = Runtime::new(
        Transformed {
            plain,
            scaled,
            rotated,
            dst,
            tx_scaled_caret: None,
            tx_rotated_caret: None,
            rotated_roundtrip: None,
        },
        view,
        (300.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Scaled input_caret reflects 1.5x height & horizontal advance vs unscaled twin.
    let plain_rect = rt.input_caret("plain").unwrap();
    let plain_box = rt.presented("plain").unwrap().0;
    let scaled_rect = rt.input_caret("scaled").unwrap();
    let scaled_box = rt.presented("scaled").unwrap().0;
    let plain_dx = plain_rect[0] - plain_box[0];
    let scaled_dx = scaled_rect[0] - scaled_box[0];
    assert!(
        (scaled_dx - plain_dx * 1.5).abs() <= 1.0,
        "scaled caret x offset must scale by 1.5x: plain_dx={plain_dx}, scaled_dx={scaled_dx}"
    );
    assert!(
        (scaled_rect[3] - plain_rect[3] * 1.5).abs() <= 1.0,
        "scaled caret height must scale by 1.5x: plain_h={}, scaled_h={}",
        plain_rect[3],
        scaled_rect[3]
    );

    // Down from scaled source field preserves screen x column onto upright `dst` in one commit.
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.tx_scaled_caret, Some(scaled_rect));
    assert!(rt.state.dst.focused && rt.state.dst.focus > 0);
    let dst_x = rt.input_caret("dst").unwrap()[0];
    assert!(
        (dst_x - scaled_rect[0]).abs() <= 10.0,
        "Down from scaled field must preserve screen x: scaled={}, dst={dst_x}",
        scaled_rect[0]
    );

    // 2. Rotated source field input_caret round-trips through text_offset_on_edge_line to exact byte 10.
    rt.state.dst.focused = false;
    rt.state.rotated.focused = true;
    rt.state.rotated.set_caret(10);
    rt.invalidate();
    rt.frame(0.0);
    let rot_rect = rt.input_caret("rotated").unwrap();
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.tx_rotated_caret, Some(rot_rect));
    assert_eq!(rt.state.rotated_roundtrip, Some(10), "rotated input_caret must invert to exact byte 10");
}

#[test]
fn el_and_tx_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}