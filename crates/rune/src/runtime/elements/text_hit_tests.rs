use crate::text::PositionedText;
use crate::{
    Cx, Drag, El, Env, Runtime, ScrollSpec, TextAnchor, TextEdit, TextGeometryLine, TextHit,
    TextPath, TextStyle, Transition, col, positioned_text, row, text, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0)
}

#[test]
fn same_frame_cross_block_drag_zero_lag_skips_gutters_and_resolves_gaps() {
    struct Editor {
        b0: TextEdit,
        b2: TextEdit,
        hits: Vec<Option<TextHit>>,
        erased_hits: Vec<Option<TextHit>>,
    }

    fn view(s: &Editor, _: &mut Cx<Editor>) -> El {
        col()
            .key("doc")
            .size(300.0, 260.0)
            .pt(30.0)
            .gap(24.0)
            .on_drag(|_: &mut Editor, d: &mut Drag, tx| {
                let [wx, wy] = d.window_point();
                tx.text_at_in("doc", wx, wy, true, |s: &mut Editor, hit, _| {
                    s.hits.push(hit);
                });
                tx.text_at_in_erased("doc", wx, wy, true, |access, hit, _| {
                    if let Some(s) = access.cast::<Editor>() {
                        s.erased_hits.push(hit);
                    }
                });
            })
            .child(
                row()
                    .w_full()
                    .h(28.0)
                    .child(
                        text("1")
                            .key("gutter0")
                            .font(style())
                            .w(24.0)
                            .selection_enabled(false),
                    )
                    .child(
                        text_input(&s.b0, style())
                            .key("b0")
                            .w(220.0)
                            .h(28.0)
                            .on_edit(|s: &mut Editor| &mut s.b0),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .h(28.0)
                    .child(
                        text("•")
                            .key("marker1")
                            .font(style())
                            .w(24.0)
                            .selection_enabled(false),
                    )
                    .child(
                        text("beta paragraph")
                            .key("b1")
                            .font(style())
                            .w(220.0)
                            .h(28.0),
                    ),
            )
            .child(
                text_input(&s.b2, style())
                    .key("b2")
                    .w(220.0)
                    .h(28.0)
                    .on_edit(|s: &mut Editor| &mut s.b2),
            )
    }

    let mut rt = Runtime::new(
        Editor {
            b0: TextEdit::new("alpha line"),
            b2: TextEdit::new("gamma end"),
            hits: Vec::new(),
            erased_hits: Vec::new(),
        },
        view,
        (300.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (b0x, b0y) = rt.find("b0").unwrap();
    let (b1x, b1y) = rt.find("b1").unwrap();
    let (b2x, b2y) = rt.find("b2").unwrap();
    let (gx, gy) = rt.find("gutter0").unwrap();
    let (mx, my) = rt.find("marker1").unwrap();

    // Gutters / markers opted out with selection_enabled(false) are skipped:
    // direct hit (nearest: false) returns None, nearest: true picks the sibling text in the band.
    assert_eq!(rt.text_at_in("doc", gx, gy, false), None);
    let near_g = rt.text_at_in("doc", gx, gy, true).unwrap();
    assert_eq!(near_g.key(), Some("b0"));
    assert_eq!(rt.text_at_in("doc", mx, my, false), None);
    let near_m = rt.text_at_in("doc", mx, my, true).unwrap();
    assert_eq!(near_m.key(), Some("b1"));

    // Above first band and below last band: None for nearest: false, clamped endpoints for true.
    assert_eq!(rt.text_at_in("doc", b0x, 4.0, false), None);
    let above = rt.text_at_in("doc", b0x, 4.0, true).unwrap();
    assert_eq!((above.key(), above.offset()), (Some("b0"), 0));

    assert_eq!(rt.text_at_in("doc", b2x, 240.0, false), None);
    let below = rt.text_at_in("doc", b2x, 240.0, true).unwrap();
    assert_eq!((below.key(), below.offset()), (Some("b2"), "gamma end".len()));

    // Inter-band gap between b0 and b1: closer to b0 -> (b0, len), closer to b1 -> (b1, 0).
    let b0_rect = rt.presented("b0").unwrap().0;
    let b1_rect = rt.presented("b1").unwrap().0;
    let b0_bot = b0_rect[1] + b0_rect[3];
    let b1_top = b1_rect[1];
    assert!(b1_top - b0_bot >= 10.0, "expected clear vertical gap");
    let near_top_gap = rt.text_at_in("doc", b0x, b0_bot + 2.0, true).unwrap();
    assert_eq!((near_top_gap.key(), near_top_gap.offset()), (Some("b0"), "alpha line".len()));
    let near_bot_gap = rt.text_at_in("doc", b1x, b1_top - 2.0, true).unwrap();
    assert_eq!((near_bot_gap.key(), near_bot_gap.offset()), (Some("b1"), 0));

    // Same-frame drag across blocks resolves every phase with zero lag.
    rt.pointer_down(b1x, b1y);
    rt.frame(0.0);
    assert_eq!(rt.state.hits.last().and_then(|h| h.as_ref()).and_then(|t| t.key()), Some("b1"));

    rt.pointer_move(b0x, b0y);
    rt.frame(0.0);
    assert_eq!(rt.state.hits.last().and_then(|h| h.as_ref()).and_then(|t| t.key()), Some("b0"));

    rt.pointer_move(b2x, b2y);
    rt.frame(0.0);
    assert_eq!(rt.state.hits.last().and_then(|h| h.as_ref()).and_then(|t| t.key()), Some("b2"));

    rt.pointer_up(b2x, b2y);
    rt.frame(0.0);
    assert_eq!(rt.state.hits.last().and_then(|h| h.as_ref()).and_then(|t| t.key()), Some("b2"));
    assert_eq!(rt.state.hits.len(), 4);
    assert_eq!(rt.state.hits, rt.state.erased_hits);
}

#[test]
fn clipped_scrollport_excludes_scrolled_out_fields_from_nearest() {
    struct ScrollDoc {
        rows: [TextEdit; 4],
    }

    fn view(s: &ScrollDoc, _: &mut Cx<ScrollDoc>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("vp")
                .size(200.0, 60.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(text_input(&s.rows[0], style()).key("r0").size(180.0, 40.0))
                .child(text_input(&s.rows[1], style()).key("r1").size(180.0, 40.0))
                .child(text_input(&s.rows[2], style()).key("r2").size(180.0, 40.0))
                .child(text_input(&s.rows[3], style()).key("r3").size(180.0, 40.0)),
        )
    }

    let mut rt = Runtime::new(
        ScrollDoc {
            rows: [
                TextEdit::new("row zero"),
                TextEdit::new("row one"),
                TextEdit::new("row two"),
                TextEdit::new("row three"),
            ],
        },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // At scroll=0, r0 (0..40) and r1 (40..80, clipped to 40..60) are visible; r2/r3 are clipped out.
    let below = rt.text_at_in("vp", 40.0, 90.0, true).unwrap();
    assert_eq!((below.key(), below.offset()), (Some("r1"), "row one".len()));

    // Scroll down by 80pt: r0 and r1 are completely scrolled out above the viewport.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    rt.frame(0.0);
    let above = rt.text_at_in("vp", 40.0, -5.0, true).unwrap();
    assert_eq!((above.key(), above.offset()), (Some("r2"), 0));
    let below_scrolled = rt.text_at_in("vp", 40.0, 90.0, true).unwrap();
    assert_eq!((below_scrolled.key(), below_scrolled.offset()), (Some("r3"), "row three".len()));
}

#[test]
fn z_order_raise_wins_direct_text_hit() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("stage")
                .size(200.0, 80.0)
                .child(
                    text("raised text")
                        .key("lower_raised")
                        .font(style())
                        .absolute(10.0, 10.0)
                        .size(140.0, 30.0)
                        .raise(),
                )
                .child(
                    text("plain text")
                        .key("upper_plain")
                        .font(style())
                        .absolute(10.0, 10.0)
                        .size(140.0, 30.0),
                )
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let hit = rt.text_at_in("stage", 30.0, 20.0, false).unwrap();
    assert_eq!(hit.key(), Some("lower_raised"));
    assert!(hit.path().contains("lower_raised"));
    assert_eq!(hit.rect(), [10.0, 10.0, 140.0, 30.0]);
    assert_eq!(hit.local(), [20.0, 10.0]);
    assert!(hit.offset() <= "raised text".len());
    assert!("raised text".is_char_boundary(hit.offset()));
}

#[test]
fn guards_reject_secure_inert_exiting_opacity_zero_text_path_and_non_finite() {
    struct Guards {
        secret: TextEdit,
        show_exiting: bool,
    }

    fn view(s: &Guards, _: &mut Cx<Guards>) -> El {
        let mut root = col()
            .key("scope")
            .size(240.0, 220.0)
            .child(
                text_input(&s.secret, style())
                    .key("sec_in")
                    .size(180.0, 24.0)
                    .secure(),
            )
            .child(
                col()
                    .secure()
                    .child(text("secret label").key("sec_lbl").font(style()).size(180.0, 24.0)),
            )
            .child(
                text("inert label")
                    .key("inert_lbl")
                    .font(style())
                    .size(180.0, 24.0)
                    .inert(),
            )
            .child(
                text("invisible")
                    .key("zero_op")
                    .font(style())
                    .size(180.0, 24.0)
                    .opacity(0.0),
            )
            .child(
                text("curved")
                    .key("curved")
                    .font(style())
                    .size(180.0, 30.0)
                    .text_path(
                        TextPath::arc([90.0, 90.0], 50.0, -2.0, -1.0).anchor(TextAnchor::Middle),
                    ),
            );
        if s.show_exiting {
            root = root.child(
                text("fading out")
                    .key("bye")
                    .font(style())
                    .size(180.0, 24.0)
                    .transition(Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        Guards {
            secret: TextEdit::new("hunter2"),
            show_exiting: true,
        },
        view,
        (240.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // While mounted, "bye" is the only eligible text in scope.
    assert_eq!(rt.text_at_in("scope", 40.0, 10.0, true).unwrap().key(), Some("bye"));

    // Start exit transition on "bye": now zero eligible texts remain in scope.
    rt.update(|s, _| s.show_exiting = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.text_at_in("scope", 40.0, 10.0, false), None);
    assert_eq!(rt.text_at_in("scope", 40.0, 10.0, true), None);
    assert_eq!(rt.text_at_in("bye", 40.0, 10.0, true), None);
    assert_eq!(rt.text_at_in("", 40.0, 10.0, true), None);
    assert_eq!(rt.text_at_in("missing", 40.0, 10.0, true), None);
    assert_eq!(rt.text_at_in("scope", f32::NAN, 10.0, true), None);
    assert_eq!(rt.text_at_in("scope", 10.0, f32::INFINITY, true), None);

    assert_eq!(rt.text_offset_on_edge_line("sec_in", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("sec_lbl", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("bye", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("curved", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("missing", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("", true, 40.0), None);
    assert_eq!(rt.text_offset_on_edge_line("sec_in", true, f32::NEG_INFINITY), None);
}

#[test]
fn edge_line_handles_trailing_newline_pills_rtl_scale_rotate_positioned_and_geometry() {
    struct EdgeCases {
        trailing_nl: TextEdit,
        pilled: TextEdit,
        rtl: TextEdit,
        scaled: TextEdit,
        rotated: TextEdit,
        geom: TextEdit,
        pos: PositionedText,
    }

    let mut pilled = TextEdit::new("hi \nend");
    pilled.set_caret(3);
    pilled.insert_pill("p1", "Tag");

    let pos_text = "AB\nCD";
    let pos_rects = vec![
        [0.0, 0.0, 20.0, 20.0],
        [20.0, 0.0, 20.0, 20.0],
        [40.0, 0.0, 0.0, 20.0],
        [0.0, 24.0, 20.0, 20.0],
        [20.0, 24.0, 20.0, 20.0],
    ];
    let pos = PositionedText::new(pos_text, pos_rects).view_box(100.0, 48.0);

    fn view(s: &EdgeCases, _: &mut Cx<EdgeCases>) -> El {
        let geom_lines = vec![
            TextGeometryLine {
                range: 0..4,
                rect: [0.0, 0.0, 40.0, 16.0],
                carets: vec![0.0, 10.0, 20.0, 30.0, 40.0],
            },
            TextGeometryLine {
                range: 4..7,
                rect: [0.0, 18.0, 30.0, 16.0],
                carets: vec![0.0, 10.0, 20.0, 30.0],
            },
        ];
        col()
            .size(320.0, 420.0)
            .gap(8.0)
            .child(text_input(&s.trailing_nl, style()).key("nl").w(200.0))
            .child(
                text_input(&s.pilled, style())
                    .key("pilled")
                    .w(200.0)
                    .replace_range(0..2, "HELLO"),
            )
            .child(text_input(&s.rtl, style()).key("rtl").w(180.0))
            .child(text_input(&s.scaled, style()).key("scaled").w(160.0).scale(1.5))
            .child(text_input(&s.rotated, style()).key("rotated").w(160.0).rotate(0.2))
            .child(
                text_input(&s.geom, style())
                    .key("geom")
                    .size(120.0, 40.0)
                    .text_geometry(geom_lines),
            )
            .child(positioned_text(&s.pos).key("pos").size(100.0, 48.0))
    }

    let mut rt = Runtime::new(
        EdgeCases {
            trailing_nl: TextEdit::new("first line\n"),
            pilled,
            rtl: TextEdit::new("مرحبا بالعالم\nسطر ثاني"),
            scaled: TextEdit::new("abcdef\nghijkl"),
            rotated: TextEdit::new("abcdef\nghijkl"),
            geom: TextEdit::new("abc\ndef"),
            pos,
        },
        view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Trailing '\n' blank last line lands cleanly on content.len() (not line 0!).
    let nl_rect = rt.presented("nl").unwrap().0;
    let nl_top = rt.text_offset_on_edge_line("nl", true, nl_rect[0] + 25.0).unwrap();
    let nl_bot = rt.text_offset_on_edge_line("nl", false, nl_rect[0] + 25.0).unwrap();
    assert!(nl_top < "first line".len(), "top edge should hit first line: {nl_top}");
    assert_eq!(nl_bot, "first line\n".len(), "bottom edge must land on trailing blank line");
    assert_eq!(rt.text_offset_on_edge_line("nl", true, f32::NAN), None);

    // 2. DisplayMap replacement + pill: top & bottom edge return valid model char boundaries.
    let pill_rect = rt.presented("pilled").unwrap().0;
    let p_top = rt.text_offset_on_edge_line("pilled", true, pill_rect[0] + 60.0).unwrap();
    let p_bot = rt.text_offset_on_edge_line("pilled", false, pill_rect[0] + 10.0).unwrap();
    assert!(rt.state.pilled.text.is_char_boundary(p_top));
    assert!(rt.state.pilled.text.is_char_boundary(p_bot));
    let nl_pos = rt.state.pilled.text.find('\n').unwrap();
    assert!(p_top <= nl_pos && p_bot > nl_pos, "p_top={p_top}, p_bot={p_bot}, nl={nl_pos}");

    // 3. RTL: visual right maps closer to line start, visual left closer to line end.
    let rtl_rect = rt.presented("rtl").unwrap().0;
    let rtl_right = rt.text_offset_on_edge_line("rtl", true, rtl_rect[0] + rtl_rect[2] - 2.0).unwrap();
    let rtl_left = rt.text_offset_on_edge_line("rtl", true, rtl_rect[0] + 2.0).unwrap();
    assert!(rtl_right < rtl_left, "RTL top edge: right={rtl_right} < left={rtl_left}");
    let rtl_bot_right = rt.text_offset_on_edge_line("rtl", false, rtl_rect[0] + rtl_rect[2] - 2.0).unwrap();
    let rtl_bot_left = rt.text_offset_on_edge_line("rtl", false, rtl_rect[0] + 2.0).unwrap();
    let rtl_nl = rt.state.rtl.text.find('\n').unwrap();
    assert!(rtl_bot_right > rtl_nl && rtl_bot_right < rtl_bot_left);

    // 4. Scaled & rotated fields preserve exact interior column byte offsets on top & bottom lines.
    for key in ["scaled", "rotated"] {
        let edit_mut = |rt: &mut Runtime<EdgeCases>, at: usize| {
            let e = if key == "scaled" { &mut rt.state.scaled } else { &mut rt.state.rotated };
            e.set_caret(at);
            rt.invalidate();
            rt.frame(0.0);
        };
        edit_mut(&mut rt, 3);
        let cx_top = rt.input_caret(key).unwrap()[0];
        assert_eq!(
            rt.text_offset_on_edge_line(key, true, cx_top),
            Some(3),
            "{key}: exact top interior byte offset"
        );
        edit_mut(&mut rt, 10);
        let cx_bot = rt.input_caret(key).unwrap()[0];
        assert_eq!(
            rt.text_offset_on_edge_line(key, false, cx_bot),
            Some(10),
            "{key}: exact bottom interior byte offset"
        );
    }

    // Vertical (90-degree rotated) edge line falls back cleanly without NaN or panic.
    let mut rt_vert = Runtime::new(
        TextEdit::new("abcdef\nghijkl"),
        |e: &TextEdit, _: &mut Cx<TextEdit>| {
            col().size(200.0, 200.0).child(
                text_input(e, style())
                    .key("vert")
                    .w(120.0)
                    .rotate(std::f32::consts::FRAC_PI_2),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_vert.frame(0.0);
    let vt = rt_vert.text_offset_on_edge_line("vert", true, 60.0).unwrap();
    let vb = rt_vert.text_offset_on_edge_line("vert", false, 60.0).unwrap();
    assert!(vt <= 6 && rt_vert.state.text.is_char_boundary(vt));
    assert!((7..=13).contains(&vb) && rt_vert.state.text.is_char_boundary(vb));

    // 5. El::text_geometry hits first and last lines at exact caret stops.
    let gr = rt.presented("geom").unwrap().0;
    assert_eq!(rt.text_offset_on_edge_line("geom", true, gr[0] + 20.0), Some(2));
    assert_eq!(rt.text_offset_on_edge_line("geom", false, gr[0] + 20.0), Some(6));

    // 6. PositionedText hits first and last lines accurately.
    let pr = rt.presented("pos").unwrap().0;
    assert_eq!(rt.text_offset_on_edge_line("pos", true, pr[0] + 19.0), Some(1));
    assert_eq!(rt.text_offset_on_edge_line("pos", false, pr[0] + 19.0), Some(4));
}

#[test]
fn unselectable_markers_and_positioned_text_nearest_and_rotated_offsets_are_exact() {
    struct Doc {
        body: TextEdit,
        pos: PositionedText,
    }

    let pos_rects = vec![
        [0.0, 0.0, 20.0, 20.0],
        [20.0, 0.0, 20.0, 20.0],
        [40.0, 0.0, 0.0, 20.0],
        [0.0, 24.0, 20.0, 20.0],
        [20.0, 24.0, 20.0, 20.0],
    ];
    let pos = PositionedText::new("AB\nCD", pos_rects).view_box(100.0, 48.0);

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col()
            .key("doc")
            .size(260.0, 200.0)
            .gap(16.0)
            .child(
                row()
                    .w_full()
                    .h(28.0)
                    .child(text("•").key("bullet_direct").font(style()).w(20.0).unselectable())
                    .child(
                        row()
                            .w(20.0)
                            .unselectable()
                            .child(text("1").key("gutter_ancestor").font(style()).w(20.0)),
                    )
                    .child(
                        text_input(&s.body, style())
                            .key("body")
                            .w(180.0)
                            .h(28.0)
                            .on_edit(|s: &mut Doc| &mut s.body),
                    ),
            )
            .child(positioned_text(&s.pos).key("pos").size(100.0, 48.0))
    }

    let mut rt = Runtime::new(
        Doc {
            body: TextEdit::new("list item"),
            pos,
        },
        view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Direct .unselectable() and ancestor .unselectable() markers are skipped.
    for marker in ["bullet_direct", "gutter_ancestor"] {
        let (mx, my) = rt.find(marker).unwrap();
        assert_eq!(rt.text_at_in("doc", mx, my, false), None, "{marker} must be skipped");
        let near = rt.text_at_in("doc", mx, my, true).unwrap();
        assert_eq!(near.key(), Some("body"), "{marker} nearest fallback must pick sibling body");
    }

    // PositionedText direct hit & below-band nearest fallback return real content_str().len() (5, not 0!).
    let pr = rt.presented("pos").unwrap().0;
    let direct = rt.text_at_in("doc", pr[0] + 25.0, pr[1] + 10.0, false).unwrap();
    assert_eq!(direct.key(), Some("pos"));
    assert!(direct.offset() > 0 && direct.offset() <= "AB\nCD".len());

    let below = rt.text_at_in("doc", pr[0] + 10.0, pr[1] + pr[3] + 40.0, true).unwrap();
    assert_eq!(below.key(), Some("pos"));
    assert_eq!(below.offset(), "AB\nCD".len(), "PositionedText nearest end must use content_str().len()");
}