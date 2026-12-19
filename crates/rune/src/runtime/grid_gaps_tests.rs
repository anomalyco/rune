use std::rc::Rc;

use crate::text::DecoPattern;
use crate::{
    CaretKind, Color, Cx, DecorationStyle, El, Env, GridRow, ImePurpose, Link, OptionAsAlt,
    PaintCommand, Runtime, Shape, Span, TextDecoration, TextStyle, col, grid,
};

fn premul_eq(got: [f32; 4], color: Color) -> bool {
    let want = crate::runtime::paint::blend::premul(color, 1.0, true);
    got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02)
}

#[test]
fn grid_default_color_precedence_and_drawn_row_cache_invalidation() {
    struct State {
        row_default: Rc<GridRow>,
        row_explicit: Rc<GridRow>,
        fg: Option<Color>,
        el_color: Option<Color>,
    }
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let fg_a = Color {
        r: 0.1,
        g: 0.2,
        b: 0.8,
        a: 1.0,
    };
    let fg_b = Color {
        r: 0.2,
        g: 0.7,
        b: 0.2,
        a: 1.0,
    };
    let el_c = Color {
        r: 0.85,
        g: 0.3,
        b: 0.1,
        a: 1.0,
    };
    let row_c = Color {
        r: 0.6,
        g: 0.1,
        b: 0.7,
        a: 1.0,
    };

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if let Some(fg) = s.fg {
            cx.foreground(fg);
        }
        let mut g = grid(
            12,
            8.0,
            18.0,
            vec![Rc::clone(&s.row_default), Rc::clone(&s.row_explicit)],
        );
        if let Some(c) = s.el_color {
            g = g.color(c);
        }
        col().size(200.0, 80.0).child(g)
    }

    let state = State {
        row_default: Rc::new(GridRow::new("AAAA", Vec::new(), style)),
        row_explicit: Rc::new(GridRow::new("BBBB", Vec::new(), style).color(row_c)),
        fg: Some(fg_a),
        el_color: None,
    };
    let mut rt = Runtime::new(state, view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let row_glyphs = |rt: &Runtime<State>, top_row: bool| -> Vec<[f32; 4]> {
        rt.instances
            .iter()
            .filter(|inst| inst.kind() == Some(crate::render::Kind::Glyph) && (inst.rect[1] < 18.0) == top_row)
            .map(|inst| inst.fill)
            .collect()
    };

    let top = row_glyphs(&rt, true);
    let bot = row_glyphs(&rt, false);
    assert!(!top.is_empty() && !bot.is_empty());
    assert!(
        top.iter().all(|&f| premul_eq(f, fg_a)),
        "uninked row must inherit Cx::foreground"
    );
    assert!(
        bot.iter().all(|&f| premul_eq(f, row_c)),
        "GridRow::color must override Cx::foreground"
    );

    // Switching Cx::foreground with the same Rc<GridRow> must invalidate DrawnRow.
    rt.update(|s, _| s.fg = Some(fg_b));
    rt.frame(0.0);
    assert!(row_glyphs(&rt, true).iter().all(|&f| premul_eq(f, fg_b)));
    assert!(row_glyphs(&rt, false).iter().all(|&f| premul_eq(f, row_c)));

    // El::color on grid() overrides Cx::foreground for uninked rows only.
    rt.update(|s, _| s.el_color = Some(el_c));
    rt.frame(0.0);
    assert!(row_glyphs(&rt, true).iter().all(|&f| premul_eq(f, el_c)));
    assert!(row_glyphs(&rt, false).iter().all(|&f| premul_eq(f, row_c)));
}

#[test]
fn grid_styled_decorations_and_pinned_cell_spans_paint_and_account_retained_bytes() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let red = Color {
        r: 0.9,
        g: 0.1,
        b: 0.1,
        a: 1.0,
    };
    let blue = Color {
        r: 0.1,
        g: 0.3,
        b: 0.9,
        a: 1.0,
    };
    let green = Color {
        r: 0.1,
        g: 0.8,
        b: 0.2,
        a: 1.0,
    };

    let row = Rc::new(
        GridRow::new("wave strike over  ", Vec::new(), style)
            .text_decoration(TextDecoration::underline(0..4).wavy().color(red))
            .text_decoration(TextDecoration::strikethrough(5..11).color(blue))
            .text_decoration(TextDecoration::overline(12..16).color(green))
            .cell_rich(
                16,
                2,
                "W",
                vec![Span::new(0, 1).underline(red).color(green)],
                style,
                Color::WHITE,
            )
            .cell_decoration(16, TextDecoration::underline(0..1).wavy().color(blue)),
    );
    let plain_row = Rc::new(GridRow::new("wave strike over  ", Vec::new(), style).cell(
        16,
        2,
        "W",
        style,
        Color::WHITE,
    ));
    let make_grid = |r: Rc<GridRow>| crate::el::grid::Grid {
        cols: 20,
        cell: [8.0, 18.0],
        rows: vec![r],
        caret: None,
    };
    assert!(make_grid(Rc::clone(&row)).retained_bytes() > make_grid(plain_row).retained_bytes());

    let mut rt = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            col()
                .size(200.0, 40.0)
                .child(grid(20, 8.0, 18.0, vec![Rc::clone(r)]))
        },
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let has_wavy = |c: Color| {
        rt.instances.iter().any(|i| {
            i.kind() == Some(crate::render::Kind::Dashed) && i.uv[3] == DecoPattern::WAVY && premul_eq(i.fill, c)
        })
    };
    let has_rect = |c: Color| {
        rt.instances
            .iter()
            .any(|i| i.kind() == Some(crate::render::Kind::Rect) && premul_eq(i.fill, c))
    };
    assert!(
        has_wavy(red),
        "row wavy TextDecoration must emit KIND_DASHED"
    );
    assert!(
        has_wavy(blue),
        "pinned-cell wavy decoration must emit KIND_DASHED"
    );
    assert!(has_rect(blue), "row strikethrough must emit KIND_RECT");
    assert!(has_rect(green), "row overline must emit KIND_RECT");
    assert!(
        has_rect(red),
        "pinned-cell Span::underline must emit KIND_RECT"
    );
}

#[test]
fn grid_intrinsic_size_ime_cursor_and_opt_in_caret_render() {
    struct State {
        caret_color: Option<Color>,
    }
    let caret_c = Color {
        r: 0.9,
        g: 0.7,
        b: 0.1,
        a: 1.0,
    };

    let mut rt = Runtime::new(
        State { caret_color: None },
        |s: &State, _: &mut Cx<State>| {
            let style = TextStyle::new(14.0, 400.0).lh(18.0);
            let rows = vec![
                Rc::new(GridRow::new("abc", Vec::new(), style)),
                Rc::new(GridRow::new("def", Vec::new(), style)),
                Rc::new(GridRow::new("ghi", Vec::new(), style)),
            ];
            let mut g = grid(10, 8.0, 18.0, rows)
                .key("term")
                .grid_caret(3, 1)
                .ime_cursor()
                .ime_option_as_alt_mode(OptionAsAlt::Left)
                .ime_purpose(ImePurpose::Terminal);
            if let Some(c) = s.caret_color {
                g = g.grid_caret_color(c);
            }
            col().size(200.0, 120.0).child(g)
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("term"))
        .unwrap();
    assert_eq!(info.rect, [0.0, 0.0, 80.0, 54.0]);
    assert_eq!(rt.ime_area(), Some([24.0, 18.0, 8.0, 18.0]));
    assert_eq!(rt.ime_option_as_alt(), OptionAsAlt::Left);
    assert_eq!(rt.ime_purpose(), ImePurpose::Terminal);
    assert!(
        !rt.instances
            .iter()
            .any(|i| i.kind() == Some(crate::render::Kind::Rect) && premul_eq(i.fill, caret_c))
    );

    rt.update(|s, _| s.caret_color = Some(caret_c));
    rt.frame(0.0);
    assert!(rt.instances.iter().any(|i| {
        i.kind() == Some(crate::render::Kind::Rect) && premul_eq(i.fill, caret_c) && i.rect == [24.0, 18.0, 8.0, 18.0]
    }));
}

#[test]
fn grid_frame_snapshot_emits_commands_without_grid_warning() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let bg = Color {
        r: 0.1,
        g: 0.2,
        b: 0.3,
        a: 1.0,
    };
    let ink = Color {
        r: 0.2,
        g: 0.2,
        b: 0.2,
        a: 1.0,
    };
    let red = Color {
        r: 0.8,
        g: 0.1,
        b: 0.1,
        a: 1.0,
    };
    const CARET_C: Color = Color {
        r: 0.9,
        g: 0.5,
        b: 0.0,
        a: 1.0,
    };

    let plain = Rc::new(
        GridRow::new("open link  ", Vec::new(), style)
            .color(ink)
            .fill(0, 4, bg)
            .text_decoration(TextDecoration::underline(0..4).wavy().color(red))
            .link(Link::new(5..9, "https://example.com"))
            .cell_rich(9, 2, "X", vec![Span::new(0, 1).underline(red)], style, ink),
    );
    let mut rt = Runtime::new(
        plain,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            col().size(200.0, 40.0).child(
                grid(12, 8.0, 18.0, vec![Rc::clone(r)])
                    .key("term")
                    .grid_caret(1, 0)
                    .grid_caret_color(CARET_C),
            )
        },
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(!snap.diagnostics.iter().any(|d| d.feature == "grid"));
    assert!(
        snap.diagnostics.is_empty(),
        "plain grid must emit zero diagnostics: {:?}",
        snap.diagnostics
    );
    assert!(snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            role: "grid_fill",
            ..
        }
    )));
    assert!(snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            role: "underline",
            decoration_style: Some(DecorationStyle::Wavy),
            ..
        }
    )));
    assert!(snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Text(run) if run.link_url.as_deref() == Some("https://example.com")
    )));
    assert!(snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Text(run) if run.display.as_ref() == "X" && run.underline == Some(DecorationStyle::Solid)
    )));
    assert!(snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Caret {
            kind: CaretKind::Primary,
            line_index: Some(0),
            ..
        }
    )));

    // A vector overlay emits the standard "shape" diagnostic, never "grid".
    let shaped = Rc::new(
        GridRow::new("ok", Vec::new(), style).shape(Shape::new().stroke(
            [[0.0, 0.0], [8.0, 0.0]],
            1.0,
            red,
        )),
    );
    let mut rt_shape = Runtime::new(
        shaped,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            col()
                .size(100.0, 40.0)
                .child(grid(8, 8.0, 18.0, vec![Rc::clone(r)]))
        },
        (100.0, 40.0),
        Env::new(true, 1.0),
    );
    let shape_snap = rt_shape.frame_snapshot(0.0).snapshot;
    assert!(shape_snap.diagnostics.iter().any(|d| d.feature == "shape"));
    assert!(!shape_snap.diagnostics.iter().any(|d| d.feature == "grid"));
}
#[test]
fn grid_zero_columns_explicitly_sized_emits_nothing_in_paint_and_snapshot() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let bg = Color {
        r: 0.2,
        g: 0.4,
        b: 0.8,
        a: 1.0,
    };
    let red = Color {
        r: 0.9,
        g: 0.1,
        b: 0.1,
        a: 1.0,
    };
    const CARET_C: Color = Color {
        r: 0.9,
        g: 0.8,
        b: 0.1,
        a: 1.0,
    };
    let row = Rc::new(
        GridRow::new("ABCD", Vec::new(), style)
            .fill(0, 4, bg)
            .cell(0, 1, "Z", style, Color::WHITE)
            .text_decoration(TextDecoration::underline(0..2).wavy().color(red))
            .shape(Shape::new().stroke([[0.0, 0.0], [8.0, 0.0]], 1.0, red)),
    );
    let mut rt = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            col().size(120.0, 40.0).child(
                grid(0, 8.0, 18.0, vec![Rc::clone(r)])
                    .size(120.0, 40.0)
                    .grid_caret(0, 0)
                    .grid_caret_color(CARET_C)
                    .ime_cursor(),
            )
        },
        (120.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.instances.is_empty(),
        "zero-column explicitly-sized grid must emit zero paint instances, got {}",
        rt.instances.len()
    );
    assert_eq!(rt.ime_area(), None);

    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(!snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill { .. } | PaintCommand::Text(_) | PaintCommand::Caret { .. }
    )));
    assert!(snap.diagnostics.is_empty());
}

#[test]
fn grid_clamps_out_of_range_fills_and_pinned_cells_to_cols() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let partial_c = Color {
        r: 0.1,
        g: 0.7,
        b: 0.2,
        a: 1.0,
    };
    let past_c = Color {
        r: 0.9,
        g: 0.1,
        b: 0.1,
        a: 1.0,
    };
    let in_c = Color {
        r: 0.1,
        g: 0.3,
        b: 0.9,
        a: 1.0,
    };
    let wide_c = Color {
        r: 0.8,
        g: 0.6,
        b: 0.1,
        a: 1.0,
    };
    let out_c = Color {
        r: 0.9,
        g: 0.1,
        b: 0.8,
        a: 1.0,
    };
    let row = Rc::new(
        GridRow::new("", Vec::new(), style)
            .fill(2, 10, partial_c)
            .fill(4, 9, past_c)
            .cell(1, 1, "A", style, in_c)
            .cell(3, 2, "W", style, wide_c)
            .cell(4, 1, "X", style, out_c)
            .cell_decoration(4, TextDecoration::underline(0..1).wavy().color(out_c))
            .cell(8, 1, "Y", style, out_c),
    );
    let mut rt = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            col()
                .size(160.0, 40.0)
                .child(grid(4, 8.0, 18.0, vec![Rc::clone(r)]).size(160.0, 40.0))
        },
        (160.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let partial_rects: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && premul_eq(i.fill, partial_c))
        .map(|i| i.rect)
        .collect();
    assert_eq!(partial_rects, vec![[16.0, 0.0, 16.0, 18.0]]);
    assert!(
        !rt.instances
            .iter()
            .any(|i| i.kind() == Some(crate::render::Kind::Rect) && premul_eq(i.fill, past_c)),
        "fill starting at or past g.cols must be skipped"
    );
    assert!(
        rt.instances
            .iter()
            .any(|i| i.kind() == Some(crate::render::Kind::Glyph) && premul_eq(i.fill, in_c))
    );
    let wide_glyphs: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && premul_eq(i.fill, wide_c))
        .map(|i| i.clip)
        .collect();
    assert!(!wide_glyphs.is_empty());
    assert!(
        wide_glyphs.iter().all(|c| c[2] <= 32.0),
        "wide cell extending past g.cols must clip to grid width: {wide_glyphs:?}"
    );
    assert!(
        !rt.instances.iter().any(|i| {
            (i.kind() == Some(crate::render::Kind::Glyph) || i.kind() == Some(crate::render::Kind::Dashed)) && premul_eq(i.fill, out_c)
        }),
        "pinned cells at or past g.cols must emit nothing"
    );

    let snap = rt.frame_snapshot(0.0).snapshot;
    let color_eq = |a: Color, b: Color| {
        (a.r - b.r).abs() < 0.02
            && (a.g - b.g).abs() < 0.02
            && (a.b - b.b).abs() < 0.02
            && (a.a - b.a).abs() < 0.02
    };
    let snap_fills: Vec<[f32; 4]> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill {
                role: "grid_fill",
                shape,
                color,
                ..
            } if color_eq(*color, partial_c) => Some(shape.rect),
            _ => None,
        })
        .collect();
    assert_eq!(snap_fills, vec![[16.0, 0.0, 16.0, 18.0]]);
    assert!(!snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill {
            role: "grid_fill",
            color,
            ..
        } if color_eq(*color, past_c)
    )));
    assert!(!snap.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Text(run) if run.display.as_ref() == "X" || run.display.as_ref() == "Y"
    )));
}

#[test]
fn grid_ime_area_ignores_out_of_range_caret_and_empty_grids() {
    struct State {
        cols: u16,
        row_count: usize,
        caret: (u16, u16),
    }
    let mut rt = Runtime::new(
        State {
            cols: 4,
            row_count: 2,
            caret: (4, 0),
        },
        |s: &State, _: &mut Cx<State>| {
            let style = TextStyle::new(14.0, 400.0).lh(18.0);
            let rows = (0..s.row_count)
                .map(|_| Rc::new(GridRow::new("abcd", Vec::new(), style)))
                .collect();
            col().size(160.0, 80.0).child(
                grid(s.cols, 8.0, 18.0, rows)
                    .size(160.0, 80.0)
                    .grid_caret(s.caret.0, s.caret.1)
                    .ime_cursor(),
            )
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );

    for (cols, row_count, caret) in [
        (4, 2, (4, 0)),
        (4, 2, (99, 0)),
        (4, 2, (0, 2)),
        (4, 2, (0, 99)),
        (0, 2, (0, 0)),
        (4, 0, (0, 0)),
    ] {
        rt.update(|s, _| {
            s.cols = cols;
            s.row_count = row_count;
            s.caret = caret;
        });
        rt.frame(0.0);
        assert_eq!(
            rt.ime_area(),
            None,
            "expected None for cols={cols}, rows={row_count}, caret={caret:?}"
        );
    }

    rt.update(|s, _| {
        s.cols = 4;
        s.row_count = 2;
        s.caret = (3, 1);
    });
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), Some([24.0, 18.0, 8.0, 18.0]));

    rt.update(|s, _| s.caret = (4, 1));
    rt.frame(0.0);
    assert_eq!(rt.ime_area(), None);
}

#[test]
fn grid_same_visual_tracks_color_and_caret_color_and_retained_bytes_counts_cell_extras() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let c1 = Color {
        r: 0.2,
        g: 0.3,
        b: 0.4,
        a: 1.0,
    };
    let c2 = Color {
        r: 0.8,
        g: 0.2,
        b: 0.1,
        a: 1.0,
    };
    let row = Rc::new(GridRow::new("abc", Vec::new(), style));
    let base_el = grid(8, 8.0, 18.0, vec![Rc::clone(&row)]);
    assert!(!crate::runtime::same_visual(
        &base_el.vis,
        &base_el.clone().color(c1).vis
    ));
    assert!(!crate::runtime::same_visual(
        &base_el.vis,
        &base_el.clone().grid_caret_color(c2).vis
    ));

    let plain = Rc::new(GridRow::new("abc ", Vec::new(), style).cell(3, 1, "W", style, c1));
    let rich = Rc::new(GridRow::new("abc ", Vec::new(), style).cell_rich(
        3,
        1,
        "W",
        vec![Span::new(0, 1).underline(c2)],
        style,
        c1,
    ));
    let make_grid = |r: Rc<GridRow>| crate::el::grid::Grid {
        cols: 8,
        cell: [8.0, 18.0],
        rows: vec![r],
        caret: None,
    };
    assert!(make_grid(rich).retained_bytes() > make_grid(plain).retained_bytes());
}
