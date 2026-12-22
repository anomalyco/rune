//! Headless `Runtime` integration tests for per-instance [`FontConfig`] isolation and pluggable
//! [`TextMeasurer`] (`#3993`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::text::{
    CaretSide, CaretStop, FontConfig, LineEnd, MeasuredLine, MeasuredText, PlainWrap, Span,
    TextLayout, TextMeasureRequest, TextMeasurer, TextSystem, TextWidth, VisualCluster, advance,
    content_widths, measure,
};
use crate::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextGeometryLine, TextStyle, col, el, rich, row, text, text_input};

const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");

struct MockGridMeasurer {
    cell_w: Rc<Cell<f32>>,
    line_h: f32,
    decline_rtl: bool,
    seen: Rc<RefCell<Vec<(String, TextWidth, f32)>>>,
}

impl MockGridMeasurer {
    fn new(cell_w: f32, line_h: f32) -> (Rc<Self>, Rc<Cell<f32>>, Rc<RefCell<Vec<(String, TextWidth, f32)>>>) {
        let w = Rc::new(Cell::new(cell_w));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let m = Rc::new(Self {
            cell_w: Rc::clone(&w),
            line_h,
            decline_rtl: true,
            seen: Rc::clone(&seen),
        });
        (m, w, seen)
    }
}

impl TextMeasurer for MockGridMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        self.seen.borrow_mut().push((req.display.to_owned(), req.width, req.scale));
        if self.decline_rtl && req.display.chars().any(|c| ('\u{0590}'..='\u{06FF}').contains(&c)) {
            return None;
        }
        let cw = self.cell_w.get();
        let max_w = match req.width {
            TextWidth::MaxContent => f32::INFINITY,
            TextWidth::MinContent => 0.0,
            TextWidth::AtMost(w) => w.max(0.0),
        };
        let s = req.display;
        let bytes = s.as_bytes();
        let mut lines = Vec::new();
        let mut top = 0.0f32;
        let mut pstart = 0usize;
        loop {
            let nl = bytes[pstart..].iter().position(|&b| b == b'\n').map(|o| pstart + o);
            let pend = nl.unwrap_or(s.len());
            let para = &s[pstart..pend];
            let chars: Vec<(usize, usize)> = para.char_indices().map(|(i, c)| (i, i + c.len_utf8())).collect();
            if chars.is_empty() {
                lines.push(MeasuredLine {
                    bytes: pstart..pend,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: self.line_h,
                    baseline: top + self.line_h * 0.8,
                    advance: 0.0,
                    full_advance: 0.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: pstart, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += self.line_h;
            } else {
                let mut i = 0;
                while i < chars.len() {
                    let lstart = chars[i].0;
                    let mut x = 0.0f32;
                    let mut clusters = Vec::new();
                    let mut carets = vec![CaretStop { byte: pstart + lstart, side: CaretSide::Downstream, x: 0.0 }];
                    let mut lend = lstart;
                    let mut wrapped = false;
                    while i < chars.len() {
                        let (cs, ce) = chars[i];
                        if req.wrap != PlainWrap::NoWrap && !clusters.is_empty() && x + cw > max_w + 1e-4 {
                            wrapped = true;
                            break;
                        }
                        clusters.push(VisualCluster { bytes: (pstart + cs)..(pstart + ce), x: x..(x + cw) });
                        x += cw;
                        lend = ce;
                        i += 1;
                    }
                    for (ci, cl) in clusters.iter().enumerate() {
                        let soft_last = wrapped && ci + 1 == clusters.len();
                        carets.push(CaretStop {
                            byte: cl.bytes.end,
                            side: if soft_last { CaretSide::Upstream } else { CaretSide::Downstream },
                            x: cl.x.end,
                        });
                    }
                    lines.push(MeasuredLine {
                        bytes: (pstart + lstart)..(pstart + lend),
                        end: if wrapped { LineEnd::SoftWrap } else if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                        top,
                        height: self.line_h,
                        baseline: top + self.line_h * 0.8,
                        advance: x,
                        full_advance: x,
                        clusters,
                        carets,
                    });
                    top += self.line_h;
                }
            }
            match nl {
                Some(pos) => pstart = pos + 1,
                None => break,
            }
        }
        Some(MeasuredText { lines })
    }
}

fn node_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    let i = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing node {key}"));
    rt.node_target(i)
}

#[test]
fn two_runtimes_independent_measurers_reflow_invalidation_and_view_parity() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    #[derive(Default)]
    struct S {
        view_w: Cell<f32>,
        view_adv: Cell<f32>,
        view_cw: Cell<(f32, f32)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        s.view_w.set(measure("hello", &[], style, None).0);
        s.view_adv.set(advance("hello", style));
        s.view_cw.set(content_widths("abcd", &[], style));
        col().w_full().child(
            row()
                .child(text("hello").key("label").font(style))
                .child(el().key("sibling").size(20.0, 10.0)),
        ).child(
            text("abcdef").key("wrapped").font(style).w_full().wrap().wrap_anywhere(),
        )
    }

    let (m_a, cell_a, seen_a) = MockGridMeasurer::new(10.0, 18.0);
    let (m_b, _, _) = MockGridMeasurer::new(16.0, 24.0);

    let ts_a = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m_a));
    let ts_b = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m_b));

    let mut rt_a = Runtime::with_text(S::default(), view, (60.0, 200.0), Env::new(true, 2.0), ts_a);
    let mut rt_b = Runtime::with_text(S::default(), view, (60.0, 200.0), Env::new(true, 1.0), ts_b);
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // View-time measure* matches each runtime's own measurer.
    assert_eq!(rt_a.state.view_w.get(), 50.0);
    assert_eq!(rt_a.state.view_adv.get(), 50.0);
    assert_eq!(rt_a.state.view_cw.get(), (10.0, 40.0));
    assert_eq!(rt_b.state.view_w.get(), 80.0);
    assert_eq!(rt_b.state.view_adv.get(), 80.0);
    assert_eq!(rt_b.state.view_cw.get(), (16.0, 64.0));

    // Exact custom layout size and sibling placement.
    let ra = node_rect(&rt_a, "label");
    let sa = node_rect(&rt_a, "sibling");
    assert_eq!((ra[2] - ra[0], ra[3] - ra[1]), (50.0, 18.0));
    assert_eq!(sa[0], 50.0);

    let rb = node_rect(&rt_b, "label");
    let sb = node_rect(&rt_b, "sibling");
    assert_eq!((rb[2] - rb[0], rb[3] - rb[1]), (80.0, 24.0));
    assert_eq!(sb[0], 80.0);

    // Zero Parley shaping and zero native glyph quads for custom-measured leaves.
    assert_eq!(rt_a.text.shaped, 0);
    assert_eq!(rt_b.text.shaped, 0);
    assert_eq!(rt_a.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count(), 0);

    // Scale was forwarded to provider.
    assert!(seen_a.borrow().iter().any(|(_, _, sc)| (*sc - 2.0).abs() < 1e-4));

    // Narrow viewport reflows wrapped custom text (60pt -> 1 line, 30pt -> 2 lines of 18pt = 36pt).
    let wa_wide = node_rect(&rt_a, "wrapped");
    assert_eq!(wa_wide[3] - wa_wide[1], 18.0);
    rt_a.set_viewport((30.0, 200.0), 2.0);
    rt_a.frame(1.0 / 60.0);
    let wa_narrow = node_rect(&rt_a, "wrapped");
    assert_eq!(wa_narrow[3] - wa_narrow[1], 36.0);

    // `invalidate_text_measurements()` picks up changed provider metrics on next frame.
    cell_a.set(14.0);
    rt_a.invalidate_text_measurements();
    rt_a.frame(1.0 / 60.0);
    let ra2 = node_rect(&rt_a, "label");
    assert_eq!(ra2[2] - ra2[0], 70.0);
    assert_eq!(rt_a.state.view_w.get(), 70.0);

    // Accessibility tree builds cleanly over `TextLayout::Custom` without panicking.
    let _tree = rt_a.accessibility_tree();
}

#[test]
fn custom_measurer_text_edit_click_drag_keys_scroll_placeholder_and_preedit() {
    struct State {
        multi: TextEdit,
        single: TextEdit,
        empty: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .w_full()
            .child(
                text_input(&s.multi, style)
                    .key("multi")
                    .w(200.0)
                    .h(60.0)
                    .on_edit(|st: &mut State| &mut st.multi),
            )
            .child(
                text_input(&s.single, style)
                    .key("single")
                    .single_line()
                    .w(50.0)
                    .h(20.0)
                    .on_edit(|st: &mut State| &mut st.single),
            )
            .child(
                text_input(&s.empty, style)
                    .key("empty")
                    .placeholder("type here", crate::Color::WHITE)
                    .w(120.0)
                    .h(20.0)
                    .on_edit(|st: &mut State| &mut st.empty),
            )
    }

    let (m, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m));
    let mut rt = Runtime::with_text(
        State {
            multi: TextEdit::new("abcd\nef"),
            single: TextEdit::new("0123456789"),
            empty: TextEdit::new(""),
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.set_key_platform(crate::KeyPlatform::Linux);
    rt.frame(0.0);
    assert_eq!(rt.text.shaped, 0, "placeholder and fields must invoke zero Parley shaping");

    // Click at x = 31pt (nearest caret is col 3 = byte 3 on line 0 of `multi`).
    let mr = node_rect(&rt, "multi");
    rt.pointer_down(mr[0] + 31.0, mr[1] + 10.0);
    rt.pointer_up(mr[0] + 31.0, mr[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 3);

    // Home / End move to line start/end.
    rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 0);
    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 4);

    // Down keeps goal-x across shorter line 1 ("ef" -> byte 7), Up returns to byte 4.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 7);
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 4);

    // Drag selection across line 0 bytes 1..3.
    rt.pointer_down(mr[0] + 10.0, mr[1] + 10.0);
    rt.pointer_move(mr[0] + 30.0, mr[1] + 10.0);
    rt.pointer_up(mr[0] + 30.0, mr[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.range(), (1, 3));

    // IME preedit renders cleanly through custom measurer with zero Parley shaping.
    rt.ime(Ime::Preedit("xy".into(), Some((2, 2)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.preedit().map(|(p, _)| p), Some("xy"));
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(1.0 / 60.0);

    // Single-line scroll shifts when caret moves past 50pt box in 100pt text ("0123456789").
    let sr = node_rect(&rt, "single");
    rt.pointer_down(sr[0] + 5.0, sr[1] + 10.0);
    rt.pointer_up(sr[0] + 5.0, sr[1] + 10.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single.focus, 10);
    let caret = rt.core().focused_index().and_then(|i| rt.core().caret_rect(&rt.core().tree.nodes, i)).expect("focused single-line caret rect");
    assert!(caret[0] <= sr[0] + 51.0, "single_line_scroll must keep caret inside 50pt box, got {caret:?}");
    assert!(caret[0] >= sr[0] + 40.0, "caret should sit near right edge of 50pt box, got {caret:?}");
    assert_eq!(rt.text.shaped, 0);
}

#[test]
fn custom_measurer_fallback_secure_masking_and_text_geometry_precedence() {
    struct State {
        secret: TextEdit,
        app_drawn: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let geom = vec![TextGeometryLine {
            range: 0..2,
            rect: [0.0, 0.0, 100.0, 30.0],
            carets: vec![0.0, 50.0, 100.0],
        }];
        col()
            .child(rich("bold", vec![Span::new(0, 4).bold()]).key("rich").font(style))
            .child(text("שלום").key("bidi").font(style))
            .child(
                text_input(&s.secret, style)
                    .key("secret")
                    .single_line()
                    .secure()
                    .w(120.0)
                    .h(20.0)
                    .on_edit(|st: &mut State| &mut st.secret),
            )
            .child(
                text_input(&s.app_drawn, style)
                    .key("geom")
                    .text_geometry(geom)
                    .w(100.0)
                    .h(30.0)
                    .on_edit(|st: &mut State| &mut st.app_drawn),
            )
    }

    let (m, _, seen) = MockGridMeasurer::new(10.0, 20.0);
    let ts_custom = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m));
    let ts_native = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));

    let mk_state = || {
        let mut secret = TextEdit::new("hunter2");
        secret.set_secure(true);
        State { secret, app_drawn: TextEdit::new("hi") }
    };

    let mut rt_c = Runtime::with_text(mk_state(), view, (300.0, 200.0), Env::new(true, 1.0), ts_custom);
    let mut rt_n = Runtime::with_text(mk_state(), view, (300.0, 200.0), Env::new(true, 1.0), ts_native);
    rt_c.frame(0.0);
    rt_n.frame(0.0);

    // Rich and declined bidi leaves match native `Runtime::with_text` identically.
    assert_eq!(node_rect(&rt_c, "rich"), node_rect(&rt_n, "rich"));
    assert_eq!(node_rect(&rt_c, "bidi"), node_rect(&rt_n, "bidi"));
    assert!(matches!(
        rt_c.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("rich")).unwrap().text_layout(),
        Some(TextLayout::Single(_))
    ));
    assert!(matches!(
        rt_c.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("bidi")).unwrap().text_layout(),
        Some(TextLayout::Single(_))
    ));

    // Secure field NEVER exposes the raw secret value to `TextMeasurer`.
    let saw_secret = seen.borrow().iter().any(|(s, _, _)| s.contains("hunter"));
    assert!(!saw_secret, "raw secret leaked to TextMeasurer: {:?}", *seen.borrow());
    assert!(seen.borrow().iter().any(|(s, _, _)| s.chars().all(|c| c == '•') && s.chars().count() == 7));

    // Focus secret field and send Home/End; `focused_layout` still never exposes raw secret.
    let sec_r = node_rect(&rt_c, "secret");
    rt_c.pointer_down(sec_r[0] + 15.0, sec_r[1] + 10.0);
    rt_c.pointer_up(sec_r[0] + 15.0, sec_r[1] + 10.0);
    rt_c.frame(1.0 / 60.0);
    rt_c.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt_c.frame(1.0 / 60.0);
    assert!(!seen.borrow().iter().any(|(s, _, _)| s.contains("hunter")));

    // Explicit `El::text_geometry` retains precedence over `TextMeasurer` (50pt per char vs 10pt).
    let gr = node_rect(&rt_c, "geom");
    rt_c.pointer_down(gr[0] + 45.0, gr[1] + 15.0);
    rt_c.pointer_up(gr[0] + 45.0, gr[1] + 15.0);
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.state.app_drawn.focus, 1);
    let caret = rt_c.core().focused_index().and_then(|i| rt_c.core().caret_rect(&rt_c.core().tree.nodes, i)).expect("focused text_geometry caret rect");
    assert!((caret[0] - (gr[0] + 50.0)).abs() <= 2.0, "expected 50pt caret from text_geometry, got {caret:?}");
}

#[test]
fn custom_text_inline_links_hit_test_hover_and_open_url() {
    #[derive(Default)]
    struct S {
        clicked: Vec<String>,
        hovered: Vec<Option<String>>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 80.0).child(
            text("go home")
                .key("lnk")
                .font(TextStyle::new(14.0, 400.0))
                .size(120.0, 20.0)
                .link(crate::Link::new(0..2, "https://example.com"))
                .on_link(|s: &mut S, url, tx| {
                    s.clicked.push(url.to_owned());
                    assert!(tx.open_url(url).is_ok());
                })
                .on_link_hover(|s: &mut S, url, _, _| {
                    s.hovered.push(url.map(str::to_owned));
                }),
        )
    }

    let (m, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m));
    let mut rt = Runtime::with_text(S::default(), view, (200.0, 80.0), Env::new(true, 1.0), ts);
    rt.frame(1.0 / 60.0);

    let idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("lnk"))
        .expect("lnk node");
    assert!(matches!(rt.tree.node(idx).text_layout(), Some(TextLayout::Custom(_))));
    assert_eq!(rt.core().text.shaped, 0);

    let r = node_rect(&rt, "lnk");
    // Hover cell 0 ("g", inside 0..2 link) -> pointer cursor and on_link_hover fire.
    rt.pointer_move(r[0] + 5.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), crate::Cursor::Pointer);
    assert_eq!(rt.state.hovered.last().and_then(|u| u.as_deref()), Some("https://example.com"));

    // Click cell 0 -> fires on_link and take_url_requests().
    rt.pointer_down(r[0] + 5.0, r[1] + 10.0);
    rt.pointer_up(r[0] + 5.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked, vec!["https://example.com"]);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com"]);

    // Moving onto non-link "home" (cell 4) clears hover and clicking does not trigger on_link.
    rt.pointer_move(r[0] + 45.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), crate::Cursor::Default);
    assert_eq!(rt.state.hovered.last().and_then(|u| u.as_deref()), None);
    rt.pointer_down(r[0] + 45.0, r[1] + 10.0);
    rt.pointer_up(r[0] + 45.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicked.len(), 1);
}

#[test]
fn custom_text_newline_only_selection_emits_visible_selection_fill() {
    struct S {
        field: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(160.0, 80.0).child(
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("nl_field")
                .size(120.0, 60.0)
                .on_edit(|st: &mut S| &mut st.field),
        )
    }

    let (m, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m));
    let mut field = TextEdit::new("a\nb");
    field.focused = true;
    field.anchor = 1;
    field.focus = 2;

    let mut rt = Runtime::with_text(S { field }, view, (160.0, 80.0), Env::new(true, 1.0), ts);
    rt.window_focus(true);
    let out = rt.frame_snapshot(0.0);
    assert_eq!(rt.core().text.shaped, 0);

    let sel_fills: Vec<_> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            crate::PaintCommand::Fill {
                key: Some(k),
                role: "selection",
                shape,
                text_line_index,
                ..
            } if k.as_ref() == "nl_field" => Some((shape.rect, *text_line_index)),
            _ => None,
        })
        .collect();
    assert_eq!(sel_fills.len(), 1, "expected 1 selection fill for newline-only 1..2, got {sel_fills:?}");
    assert_eq!(sel_fills[0].1, Some(0));
    assert!(sel_fills[0].0[2] > 0.0, "expected positive selection fill width, got {:?}", sel_fills[0].0);
}

#[test]
fn custom_text_truncate_and_max_lines_elision_emits_ellipsis() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 200.0)
            .child(text("abcdef").key("trunc_end").font(style).size(40.0, 20.0).truncate())
            .child(text("abcdefgh").key("trunc_mid").font(style).size(50.0, 20.0).truncate_middle())
            .child(text("abcdef").key("trunc_head").font(style).size(40.0, 20.0).truncate_head())
            .child(text("ab\ncd").key("clamp_nl").font(style).size(100.0, 40.0).max_lines(1))
            .child(text("abcdef").key("clamp_wrap").font(style).size(40.0, 40.0).max_lines(1))
    }

    let (m, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m));
    let mut rt = Runtime::with_text((), view, (200.0, 200.0), Env::new(true, 1.0), ts);
    let out = rt.frame_snapshot(0.0);
    assert_eq!(rt.core().text.shaped, 0);

    let run_text = |key: &str| -> String {
        out.snapshot
            .commands
            .iter()
            .filter_map(|c| match c {
                crate::PaintCommand::Text(r) if r.key.as_deref() == Some(key) => {
                    Some(&r.display[r.bytes.clone()])
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    };

    for (key, expected) in [
        ("trunc_end", "abc…"),
        ("trunc_mid", "ab…gh"),
        ("trunc_head", "…def"),
        ("clamp_nl", "ab…"),
        ("clamp_wrap", "abc…"),
    ] {
        let node = rt
            .tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"));
        assert!(matches!(node.text_layout(), Some(TextLayout::Custom(_))), "{key} must stay Custom");
        assert!(node.elided.is_some(), "{key} must record Elision");
        assert_eq!(run_text(key), expected, "{key} emitted text mismatch");
    }
}

#[test]
fn custom_text_max_lines_preserves_hard_break_before_empty_line_and_falls_back_on_declined_ellipsis() {
    struct DecliningEllipsisMeasurer {
        inner: Rc<MockGridMeasurer>,
        decline_dots: bool,
    }

    impl TextMeasurer for DecliningEllipsisMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            if req.display.contains('…') || (self.decline_dots && req.display.contains('.')) {
                return None;
            }
            self.inner.layout(req)
        }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 200.0)
            .child(text("a\n\nb").key("blank_nl").font(style).size(100.0, 80.0).max_lines(2))
            .child(text("abcdef").key("trunc_end").font(style).size(50.0, 20.0).truncate())
            .child(text("ab\ncd").key("clamp_one").font(style).size(100.0, 40.0).max_lines(1))
    }

    let text_runs = |snap: &crate::FrameSnapshot, key: &str| -> Vec<(usize, String, String)> {
        snap.commands
            .iter()
            .filter_map(|c| match c {
                crate::PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some((
                    r.line_index,
                    r.display.as_ref().to_owned(),
                    r.display[r.bytes.clone()].to_owned(),
                )),
                _ => None,
            })
            .collect()
    };

    // 1. Default measurer: `"a\n\nb".max_lines(2)` keeps the preceding hard break -> `"a\n…"`, not `"a…"`.
    let (m_ok, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let ts_ok = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m_ok));
    let mut rt_ok = Runtime::with_text((), view, (200.0, 200.0), Env::new(true, 1.0), ts_ok);
    let out_ok = rt_ok.frame_snapshot(0.0);
    assert_eq!(rt_ok.core().text.shaped, 0);
    let blank_runs = text_runs(&out_ok.snapshot, "blank_nl");
    assert_eq!(
        blank_runs,
        vec![
            (0, "a\n…".to_owned(), "a".to_owned()),
            (1, "a\n…".to_owned(), "…".to_owned()),
        ]
    );
    let blank_node = rt_ok.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("blank_nl")).expect("blank_nl");
    assert!(matches!(blank_node.text_layout(), Some(TextLayout::Custom(_))));
    assert_eq!(blank_node.elided.expect("blank_nl elided").head, 2);

    // 2. Measurer declining `"…"` falls back cleanly to ASCII `"..."` without leaving text unelided.
    let (m_base, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let m_ascii = Rc::new(DecliningEllipsisMeasurer { inner: m_base, decline_dots: false });
    let ts_ascii = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m_ascii));
    let mut rt_ascii = Runtime::with_text((), view, (200.0, 200.0), Env::new(true, 1.0), ts_ascii);
    let out_ascii = rt_ascii.frame_snapshot(0.0);
    assert_eq!(rt_ascii.core().text.shaped, 0);
    assert_eq!(
        text_runs(&out_ascii.snapshot, "blank_nl"),
        vec![
            (0, "a\n...".to_owned(), "a".to_owned()),
            (1, "a\n...".to_owned(), "...".to_owned()),
        ]
    );
    assert_eq!(
        text_runs(&out_ascii.snapshot, "trunc_end"),
        vec![(0, "ab...".to_owned(), "ab...".to_owned())]
    );
    assert_eq!(
        text_runs(&out_ascii.snapshot, "clamp_one"),
        vec![(0, "ab...".to_owned(), "ab...".to_owned())]
    );

    // 3. Measurer declining both `"…"` and `"."` falls back cleanly to an empty ellipsis `""`.
    let (m_base2, _, _) = MockGridMeasurer::new(10.0, 20.0);
    let m_empty = Rc::new(DecliningEllipsisMeasurer { inner: m_base2, decline_dots: true });
    let ts_empty = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m_empty));
    let mut rt_empty = Runtime::with_text((), view, (200.0, 200.0), Env::new(true, 1.0), ts_empty);
    let out_empty = rt_empty.frame_snapshot(0.0);
    assert_eq!(rt_empty.core().text.shaped, 0);
    assert_eq!(
        text_runs(&out_empty.snapshot, "trunc_end"),
        vec![(0, "abcde".to_owned(), "abcde".to_owned())]
    );
    assert_eq!(
        text_runs(&out_empty.snapshot, "clamp_one"),
        vec![(0, "ab".to_owned(), "ab".to_owned())]
    );
    let empty_blank = rt_empty.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("blank_nl")).expect("blank_nl");
    assert_eq!(empty_blank.elided.expect("blank_nl elided").ellipsis_len, 0);
    assert_eq!(
        text_runs(&out_empty.snapshot, "blank_nl"),
        vec![(0, "a\n".to_owned(), "a".to_owned())]
    );
}

#[test]
fn custom_text_mixed_bidi_link_does_not_activate_on_unlinked_middle_clusters() {
    struct BidiLinkMeasurer;

    impl TextMeasurer for BidiLinkMeasurer {
        fn layout(&self, _req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            Some(MeasuredText {
                lines: vec![MeasuredLine {
                    bytes: 0..6,
                    end: LineEnd::EndOfText,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: 60.0,
                    full_advance: 60.0,
                    clusters: vec![
                        VisualCluster { bytes: 0..1, x: 0.0..10.0 },
                        VisualCluster { bytes: 1..2, x: 10.0..20.0 },
                        VisualCluster { bytes: 4..5, x: 20.0..30.0 },
                        VisualCluster { bytes: 5..6, x: 30.0..40.0 },
                        VisualCluster { bytes: 3..4, x: 40.0..50.0 },
                        VisualCluster { bytes: 2..3, x: 50.0..60.0 },
                    ],
                    carets: Vec::new(),
                }],
            })
        }
    }

    #[derive(Default)]
    struct S {
        clicked: Vec<String>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 80.0).child(
            text("abXYcd")
                .key("bidi_lnk")
                .font(TextStyle::new(14.0, 400.0))
                .size(120.0, 20.0)
                .link(crate::Link::new(0..4, "https://example.com/bidi"))
                .on_link(|s: &mut S, url, _| {
                    s.clicked.push(url.to_owned());
                }),
        )
    }

    let ts = TextSystem::with_config(
        FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(Rc::new(BidiLinkMeasurer)),
    );
    let mut rt = Runtime::with_text(S::default(), view, (200.0, 80.0), Env::new(true, 1.0), ts);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().text.shaped, 0);

    let r = node_rect(&rt, "bidi_lnk");
    // Unlinked middle clusters (bytes 4..6 at x=20..40) must NOT hover or activate link 0..4.
    rt.pointer_move(r[0] + 25.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), crate::Cursor::Default);
    rt.pointer_down(r[0] + 25.0, r[1] + 10.0);
    rt.pointer_up(r[0] + 25.0, r[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.clicked.is_empty());

    // Both disjoint visual segments of link 0..4 (x=0..20 and x=40..60) activate the link.
    for x in [15.0, 55.0] {
        rt.pointer_move(r[0] + x, r[1] + 10.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), crate::Cursor::Pointer);
        rt.pointer_down(r[0] + x, r[1] + 10.0);
        rt.pointer_up(r[0] + x, r[1] + 10.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.clicked, vec!["https://example.com/bidi", "https://example.com/bidi"]);
}

#[test]
fn custom_measurer_declines_fixed_rtl_so_nowrap_aligns_right() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 80.0)
            .child(text("123").key("rtl_digits").font(style).w_full().nowrap().dir(crate::Direction::Rtl))
            .child(text("123").key("ltr_digits").font(style).w_full().nowrap().dir(crate::Direction::Ltr))
    }

    let measurer = Rc::new(MockGridMeasurer {
        cell_w: Rc::new(Cell::new(10.0)),
        line_h: 20.0,
        decline_rtl: false,
        seen: Rc::new(RefCell::new(Vec::new())),
    });
    let ts_custom = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(measurer));
    let ts_base = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    let mut rt = Runtime::with_text((), view, (200.0, 80.0), Env::new(true, 1.0), ts_custom);
    let mut base = Runtime::with_text((), view, (200.0, 80.0), Env::new(true, 1.0), ts_base);
    let snap = rt.frame_snapshot(0.0).snapshot;
    let base_snap = base.frame_snapshot(0.0).snapshot;

    let node_of = |key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
    assert!(matches!(node_of("rtl_digits").text_layout(), Some(TextLayout::Single(_))));
    assert!(matches!(node_of("ltr_digits").text_layout(), Some(TextLayout::Custom(_))));

    let origin_x = |s: &crate::FrameSnapshot, key: &str| -> f32 {
        s.commands
            .iter()
            .find_map(|c| match c {
                crate::PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some(r.baseline_origin[0]),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text run for {key}"))
    };
    let rtl_x = origin_x(&snap, "rtl_digits");
    let base_rtl_x = origin_x(&base_snap, "rtl_digits");
    assert!(rtl_x > 100.0, "fixed RTL nowrap text must right-align, got x={rtl_x}");
    assert!((rtl_x - base_rtl_x).abs() <= 1e-2, "RTL x={rtl_x} should match Parley baseline {base_rtl_x}");
    assert!(origin_x(&snap, "ltr_digits") < 1.0, "fixed LTR text must stay left-aligned");
}
