//! Deterministic unit tests for [`Runtime::frame_snapshot`] and the pre-rasterization semantic
//! [`FrameSnapshot`] API (`#3992`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::text::{Icon, Span, TextHighlight};
use crate::{
    Color, Cx, El, Env, FrameSnapshot, InlineIcon, PaintCommand, PillStyle, Pixels, Runtime,
    ScrollSpec, Shape, TextEdit, TextStyle, Transition, col, el, icon, rich, row, text, text_input,
};

static TEST_ICON: Icon = Icon {
    name: "test-check",
    view: 24.0,
    body: r#"<path d="M4 12l5 5L20 6" stroke="currentColor" stroke-width="2" fill="none"/>"#,
};

static COLOR_ICON: Icon = Icon {
    name: "test-badge",
    view: 16.0,
    body: r##"<circle cx="8" cy="8" r="6" fill="#ff3366"/>"##,
};

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn fill_keys(snap: &FrameSnapshot) -> Vec<&str> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill { key: Some(k), role: "surface", .. } => Some(k.as_ref()),
            _ => None,
        })
        .collect()
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_color(a: Color, b: Color, eps: f32) -> bool {
    approx(a.r, b.r, eps) && approx(a.g, b.g, eps) && approx(a.b, b.b, eps) && approx(a.a, b.a, eps)
}

#[test]
fn empty_scene_produces_balanced_empty_snapshot_without_panicking() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(320.0, 240.0)
    }
    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    assert!(!out.animating);
    assert_eq!(out.snapshot.viewport, [320.0, 240.0]);
    assert_eq!(out.snapshot.device_scale, 2.0);
    assert!(out.snapshot.srgb_blend);
    assert!(approx_color(out.snapshot.clear_color, Color::BLACK, 1e-4));
    assert!(out.snapshot.commands.is_empty());
    assert!(out.snapshot.diagnostics.is_empty());
    assert_eq!(rt.core().instances.len(), 0);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_balanced(&out.snapshot);
}

#[test]
fn painter_order_overlapping_siblings_paint_order_and_raise() {
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(200.0, 200.0)
            .fill(Color::BLACK)
            .child(
                col()
                    .key("group")
                    .size(150.0, 150.0)
                    .clip_rounded(10.0)
                    .opacity(0.5)
                    .child(el().key("back").size(40.0, 40.0).fill(RED).paint_order(2))
                    .child(el().key("first").size(40.0, 40.0).fill(GREEN).paint_order(1))
                    .child(el().key("raised").size(40.0, 40.0).fill(BLUE).raise()),
            )
            .child(el().key("sibling").size(40.0, 40.0).fill(Color::WHITE))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);

    // Exact painter order: root -> first (paint_order 1) -> back (paint_order 2) -> sibling -> raised.
    assert_eq!(fill_keys(snap), vec!["root", "first", "back", "sibling", "raised"]);

    // Raised child escaped the ancestor's opacity group, so it carries attenuated alpha directly
    // (0.5) while still replaying the ancestor's rounded clip (radius 10).
    let raised_idx = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == "raised"))
        .expect("raised fill present");
    if let PaintCommand::Fill { color, .. } = snap.commands[raised_idx] {
        assert!(approx(color.a, 0.5, 1e-3), "raised alpha={}", color.a);
    }
    let has_replayed_round_clip = snap.commands[..raised_idx]
        .iter()
        .rev()
        .take_while(|c| !matches!(c, PaintCommand::Fill { .. }))
        .any(|c| matches!(c, PaintCommand::PushClip(rb) if approx(rb.radii[0], 10.0, 1e-3)));
    assert!(has_replayed_round_clip, "raised child must replay ancestor rounded clip");
}

#[test]
fn logical_coordinates_radii_border_sides_dash_and_outline_at_hidpi() {
    const FILL: Color = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    const BORDER: Color = Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 };
    const OUTLINE: Color = Color { r: 0.1, g: 0.9, b: 0.3, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).fill(Color::BLACK)
            .child(
                el().key("card")
                    .size(120.0, 60.0)
                    .fill(FILL)
                    .corners([4.0, 8.0, 12.0, 16.0])
                    .border_sides([1.0, 2.0, 3.0, 4.0], BORDER)
                    .outline(2.0, 3.0, OUTLINE),
            )
            .child(
                el().key("dashed")
                    .size(80.0, 40.0)
                    .border(2.0, BORDER)
                    .border_dash(6.0, 3.0),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(snap.device_scale, 2.0);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);

    let card_fill = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), shape, color, role: "surface", .. } if k.as_ref() == "card" => {
                Some((*shape, *color))
            }
            _ => None,
        })
        .expect("card fill");
    assert_eq!(card_fill.0.rect, [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(card_fill.0.radii, [4.0, 8.0, 12.0, 16.0]);
    assert!(approx_color(card_fill.1, FILL, 1e-4));

    let borders: Vec<_> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Border { shape, widths, color, dash, .. } => Some((*shape, *widths, *color, *dash)),
            _ => None,
        })
        .collect();
    assert_eq!(borders.len(), 2);
    assert_eq!(borders[0].1, [1.0, 2.0, 3.0, 4.0]);
    assert!(approx_color(borders[0].2, BORDER, 1e-4));
    assert_eq!(borders[0].3, None);
    assert_eq!(borders[1].1, [2.0, 2.0, 2.0, 2.0]);
    assert_eq!(borders[1].3, Some([6.0, 3.0]));

    let outline = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Outline { shape, width, offset, color, .. } => Some((*shape, *width, *offset, *color)),
            _ => None,
        })
        .expect("card outline");
    assert_eq!(outline.0.rect, [0.0, 0.0, 120.0, 60.0]);
    assert!(approx(outline.1, 2.0, 1e-4));
    assert!(approx(outline.2, 3.0, 1e-4));
    assert!(approx_color(outline.3, OUTLINE, 1e-4));
}

#[test]
fn scroll_clip_rounded_clip_and_rotated_child_transforms() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("scroller")
                .size(100.0, 80.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    el().key("rotated")
                        .size(40.0, 40.0)
                        .fill(Color::WHITE)
                        .rotate(std::f32::consts::FRAC_PI_2),
                )
                .child(el().key("below").size(40.0, 200.0).fill(Color::BLACK)),
        )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);

    let clip_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::PushClip(rb) if rb.rect == [0.0, 0.0, 100.0, 80.0]))
        .expect("scroll viewport PushClip in logical points");
    let turn_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::PushTransform(_)))
        .expect("rotated child PushTransform");
    let fill_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == "rotated"))
        .expect("rotated fill");
    assert!(clip_pos < turn_pos && turn_pos < fill_pos);

    if let PaintCommand::PushTransform(m) = snap.commands[turn_pos] {
        // 90 deg clockwise around (20, 20) in logical points: [0, -1, 1, 0, 40, 0].
        assert!(approx(m[0], 0.0, 1e-4) && approx(m[1], -1.0, 1e-4));
        assert!(approx(m[2], 1.0, 1e-4) && approx(m[3], 0.0, 1e-4));
        assert!(approx(m[4], 40.0, 1e-3) && approx(m[5], 0.0, 1e-3));
    }
}

#[test]
fn isolated_opacity_group_keeps_internal_alpha_unattenuated() {
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(
                row().key("grp").size(100.0, 50.0).opacity(0.4)
                    .child(el().key("c1").size(40.0, 40.0).fill(RED))
                    .child(el().key("c2").size(40.0, 40.0).fill(BLUE)),
            )
            .child(el().key("leaf").size(40.0, 40.0).fill(RED).opacity(0.4))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);

    let op_groups: Vec<f32> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::PushOpacityGroup(a) => Some(*a),
            _ => None,
        })
        .collect();
    assert_eq!(op_groups.len(), 1);
    assert!(approx(op_groups[0], 0.4, 1e-4));

    // Children inside `grp` stay at alpha 1.0; standalone `leaf` takes 0.4 directly.
    for cmd in &snap.commands {
        if let PaintCommand::Fill { key: Some(k), color, .. } = cmd {
            match k.as_ref() {
                "c1" | "c2" => assert!(approx(color.a, 1.0, 1e-4), "{k} alpha={}", color.a),
                "leaf" => assert!(approx(color.a, 0.4, 1e-4), "leaf alpha={}", color.a),
                _ => {}
            }
        }
    }
}

#[test]
fn rich_text_runs_decorations_highlights_and_elision_without_atlas_writes() {
    const ACCENT: Color = Color { r: 0.1, g: 0.5, b: 1.0, a: 1.0 };
    const BG: Color = Color { r: 0.2, g: 0.2, b: 0.2, a: 0.5 };
    const HL: Color = Color { r: 1.0, g: 0.9, b: 0.0, a: 0.4 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut s_bold = Span::new(6, 10).bold();
        s_bold.color = Some(ACCENT);
        s_bold.underline = Some(ACCENT);
        let mut s_code = Span::new(11, 15);
        s_code.mono = true;
        s_code.bg = Some(BG);

        col().size(260.0, 200.0)
            .child(
                rich("Hello bold code\nsecond line", vec![s_bold, s_code])
                    .key("rich")
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::WHITE)
                    .strike(0, 5, Some(Color::WHITE))
                    .highlight_texts(|content| {
                        content.find("second").map(|pos| TextHighlight::new(pos..pos + 6, HL))
                    }),
            )
            .child(
                text("A very long label that will certainly be truncated here")
                    .key("trunc")
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::WHITE)
                    .size(60.0, 24.0)
                    .truncate(),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 200.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0, "snapshot must not rasterize glyphs");
    assert_eq!(rt.core().instances.len(), 0);

    let roles: Vec<&str> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { role, .. } => Some(*role),
            _ => None,
        })
        .collect();
    assert!(roles.contains(&"underline"), "missing underline in {roles:?}");
    assert!(roles.contains(&"strikethrough"), "missing strikethrough in {roles:?}");
    assert!(roles.contains(&"span_background"), "missing span_background in {roles:?}");
    assert!(roles.contains(&"highlight"), "missing highlight in {roles:?}");

    let rich_runs: Vec<_> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("rich") => Some(r),
            _ => None,
        })
        .collect();
    assert!(rich_runs.len() >= 3, "expected multiple styled/multiline runs, got {}", rich_runs.len());
    for run in &rich_runs {
        assert!(!run.resolved_family.is_empty());
        assert!(!run.placeholder);
        assert!(!run.redacted);
        let _ = &run.display[run.bytes.clone()];
        for cl in &run.clusters {
            let _ = &run.display[cl.bytes.clone()];
            assert!(cl.advance >= 0.0);
        }
    }
    assert!(rich_runs.iter().any(|r| approx_color(r.color, ACCENT, 1e-4) && approx(r.style.weight, 600.0, 1.0)));

    let trunc_run = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("trunc") => Some(r),
            _ => None,
        })
        .expect("truncated text run");
    assert!(trunc_run.display.contains('…'), "expected ellipsis in {:?}", trunc_run.display);
}

#[test]
fn text_input_placeholder_caret_selection_and_secure_redaction() {
    struct State {
        empty: TextEdit,
        selected: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 160.0)
            .child(
                text_input(&s.empty, TextStyle::new(14.0, 400.0))
                    .key("empty")
                    .single_line()
                    .placeholder("Type here", Color::WHITE.alpha(0.5))
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.empty),
            )
            .child(
                text_input(&s.selected, TextStyle::new(14.0, 400.0))
                    .key("selected")
                    .single_line()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.selected),
            )
            .child(
                text_input(&s.secret, TextStyle::new(14.0, 400.0))
                    .key("secret")
                    .single_line()
                    .secure()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.secret),
            )
    }

    let mut empty = TextEdit::new("");
    empty.focused = true;
    let mut selected = TextEdit::new("hello world");
    selected.focused = false;
    let secret = TextEdit::new("s3cr3t!").secure();
    let mut rt = Runtime::new(State { empty, selected, secret }, view, (240.0, 160.0), Env::new(true, 1.0));
    rt.window_focus(true);

    let out = rt.frame_snapshot(0.0);
    assert_balanced(&out.snapshot);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Empty focused field shows placeholder + caret.
    assert!(out.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Text(r) if r.key.as_deref() == Some("empty") && r.placeholder && r.display.as_ref() == "Type here"
    )));
    assert!(out.snapshot.commands.iter().any(|c| matches!(c, PaintCommand::Caret { .. })));

    // Secure field NEVER exposes the raw secret.
    let sec_runs: Vec<_> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some("secret") => Some(r),
            _ => None,
        })
        .collect();
    assert!(!sec_runs.is_empty());
    for r in sec_runs {
        assert!(r.redacted);
        assert!(!r.display.contains("s3cr3t"));
        assert_eq!(r.display.as_ref(), "•••••••");
    }

    // Focus selected field with a range selection: emits selection Fill and hides caret.
    rt.update(|s, _| {
        s.empty.focused = false;
        s.selected.focused = true;
        s.selected.anchor = 0;
        s.selected.focus = 5;
    });
    let out2 = rt.frame_snapshot(0.0);
    assert_balanced(&out2.snapshot);
    assert!(out2.snapshot.commands.iter().any(|c| matches!(
        c,
        PaintCommand::Fill { key: Some(k), role: "selection", .. } if k.as_ref() == "selected"
    )));
    assert!(!out2.snapshot.commands.iter().any(|c| matches!(c, PaintCommand::Caret { .. })));
}

#[test]
fn icon_and_pixels_image_bypass_atlases() {
    const TINT: Color = Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 };
    let px = Pixels::from_rgba(2, 2, vec![255; 16]);

    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        row().size(200.0, 100.0)
            .child(icon(&TEST_ICON, 24.0).color(TINT).key("mono_ic"))
            .child(icon(&COLOR_ICON, 16.0).key("color_ic"))
            .child(el().key("img").size(40.0, 40.0).pixels(px).pixels_tint(TINT))
    }

    let mut rt = Runtime::new(px, view, (200.0, 100.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0, "snapshot must not upload into ImageAtlas");
    assert_eq!(rt.core().instances.len(), 0);

    let icons: Vec<_> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Icon { rect, name, svg, view_box, tint, rotation, .. } => {
                Some((*rect, name.as_ref(), svg.as_ref(), *view_box, *tint, *rotation))
            }
            _ => None,
        })
        .collect();
    assert_eq!(icons.len(), 2);
    assert_eq!(icons[0].1, "test-check");
    assert_eq!(icons[0].2, TEST_ICON.body);
    assert_eq!(icons[0].3, [0.0, 0.0, 24.0, 24.0]);
    assert!(icons[0].4.is_some_and(|c| approx_color(c, TINT, 1e-4)));
    assert_eq!(icons[1].1, "test-badge");
    assert_eq!(icons[1].4, None, "color SVG icon should stay untinted");

    let img = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Image { rect, size_px, rgba8, tint, .. } => Some((*rect, *size_px, rgba8.clone(), *tint)),
            _ => None,
        })
        .expect("image command");
    assert_eq!(img.1, [2, 2]);
    assert_eq!(img.2.len(), 16);
    assert!(img.3.is_some_and(|c| approx_color(c, TINT, 1e-4)));
}

#[test]
fn unsupported_gpu_features_report_diagnostics_without_aborting_frame() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0)
            .child(el().key("sh").size(20.0, 20.0).fill(Color::WHITE).shadow(2.0, 4.0, Color::BLACK))
            .child(el().key("gr").size(20.0, 20.0).gradient(Color::WHITE, Color::BLACK))
            .child(el().key("lg").size(20.0, 20.0).linear_gradient(0.5, [(0.0, Color::WHITE), (1.0, Color::BLACK)]))
            .child(el().key("rg").size(20.0, 20.0).radial_gradient([0.5, 0.5], 10.0, [(0.0, Color::WHITE), (1.0, Color::BLACK)]))
            .child(el().key("cg").size(20.0, 20.0).conic_gradient([0.5, 0.5], 0.0, [(0.0, Color::WHITE), (1.0, Color::BLACK)]))
            .child(el().key("bg").size(20.0, 20.0).border_gradient(2.0, Color::WHITE, Color::BLACK))
            .child(el().key("bb").size(20.0, 20.0).fill(Color::WHITE.alpha(0.5)).backdrop_blur(8.0))
            .child(el().key("sl").size(20.0, 20.0).fill(Color::WHITE).slant(0.2))
            .child(el().key("sp").size(20.0, 20.0).shape(Shape::new().rect([0.0, 0.0, 10.0, 10.0], Color::WHITE)))
            .child(el().key("co").size(20.0, 20.0).fill(Color::WHITE).cutout_circle([10.0, 10.0], 2.0, 4.0))
            .child(el().key("cc").size(20.0, 20.0).fill(Color::WHITE).radius(6.0).continuous_corners())
            .child(el().key("lb").size(20.0, 20.0).fill(Color::WHITE).blur(3.0))
            .child(el().key("plain").size(20.0, 20.0).fill(Color::WHITE))
    }

    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);

    let has = |feat: &str, key: &str| {
        snap.diagnostics
            .iter()
            .any(|d| d.feature == feat && d.element_key.as_deref() == Some(key))
    };
    for (feat, key) in [
        ("shadow", "sh"),
        ("gradient", "gr"),
        ("linear_gradient", "lg"),
        ("radial_gradient", "rg"),
        ("conic_gradient", "cg"),
        ("border_gradient", "bg"),
        ("backdrop_blur", "bb"),
        ("slant", "sl"),
        ("shape", "sp"),
        ("cutout", "co"),
        ("continuous_corners", "cc"),
        ("layer_blur", "lb"),
    ] {
        assert!(has(feat, key), "missing diagnostic ({feat}, {key}) in {:?}", snap.diagnostics);
    }
    // Plain sibling still emitted cleanly.
    assert!(fill_keys(snap).contains(&"plain"));
}

#[test]
fn warm_frames_memo_cache_and_normal_frame_roundtrip() {
    struct State {
        counter: usize,
        views: Arc<AtomicUsize>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col().key("root").size(200.0, 120.0).fill(Color::BLACK)
            .child(crate::memo::region("stable", || {
                col().key("cached").size(100.0, 40.0).cache()
                    .child(el().key("inner").size(80.0, 30.0).fill(Color::WHITE))
                    .child(text("Stable label").key("lbl").font(TextStyle::new(13.0, 400.0)).color(Color::BLACK))
            }))
            .child(text(format!("n={}", s.counter)).key("count").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE))
    }

    let views_snap = Arc::new(AtomicUsize::new(0));
    let views_gpu = Arc::new(AtomicUsize::new(0));
    let mut rt_snap = Runtime::new(State { counter: 0, views: views_snap.clone() }, view, (200.0, 120.0), Env::new(true, 1.0));
    let mut rt_gpu = Runtime::new(State { counter: 0, views: views_gpu.clone() }, view, (200.0, 120.0), Env::new(true, 1.0));

    let cold = rt_snap.frame_snapshot(0.0);
    let warm = rt_snap.frame_snapshot(1.0 / 60.0);
    rt_gpu.frame(0.0);
    rt_gpu.frame(1.0 / 60.0);

    // Cold and warm snapshots must be identical and complete (no PaintKeep / El::cache elision).
    assert_eq!(cold.snapshot, warm.snapshot);
    assert_eq!(views_snap.load(Ordering::Relaxed), views_gpu.load(Ordering::Relaxed));
    assert_eq!(rt_snap.core().text.atlas.rasterized(), 0);
    assert!(fill_keys(&warm.snapshot).contains(&"inner"));

    // Transitioning to a regular GPU frame after `frame_snapshot` rebuilds valid instances.
    rt_snap.frame(0.0);
    assert!(!rt_snap.core().instances.is_empty(), "regular frame must rebuild GPU instances");
    let atlas_after_gpu = rt_snap.core().text.atlas.rasterized();
    assert!(atlas_after_gpu > 0);

    // Calling `frame_snapshot` again after a GPU frame adds zero new atlas writes and stays complete.
    let again = rt_snap.frame_snapshot(0.0);
    assert_eq!(rt_snap.core().text.atlas.rasterized(), atlas_after_gpu);
    assert_eq!(again.snapshot, cold.snapshot);
}

#[test]
fn sticky_header_and_exiting_element_order_and_animating_flag() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        show: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col()
            .key("list")
            .size(160.0, 80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("hdr").size(160.0, 20.0).fill(Color::WHITE).sticky_top(0.0))
            .child(el().key("row1").size(160.0, 40.0).fill(Color::BLACK))
            .child(el().key("row2").size(160.0, 40.0).fill(Color::BLACK));
        if s.show {
            list = list.child(
                el().key("badge")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(0.0, 12.0)),
            );
        }
        col().size(160.0, 80.0).child(list)
    }

    let mut rt_snap = Runtime::new(State { show: true }, view, (160.0, 80.0), Env::new(true, 1.0));
    let mut rt_gpu = Runtime::new(State { show: true }, view, (160.0, 80.0), Env::new(true, 1.0));
    let first = rt_snap.frame_snapshot(0.0);
    let first_gpu = rt_gpu.frame(0.0);
    assert_eq!(first.animating, first_gpu);
    assert_balanced(&first.snapshot);

    // Sticky header paints after normal scrolled rows.
    let keys = fill_keys(&first.snapshot);
    let r1 = keys.iter().position(|&k| k == "row1").expect("row1");
    let hdr = keys.iter().position(|&k| k == "hdr").expect("hdr");
    assert!(hdr > r1, "sticky header should paint after scrolled siblings: {keys:?}");

    // Trigger exit animation and confirm identical `animating` flag and exiting presence.
    rt_snap.update(|s, _| s.show = false);
    rt_gpu.update(|s, _| s.show = false);
    let mid = rt_snap.frame_snapshot(1.0 / 60.0);
    let mid_gpu = rt_gpu.frame(1.0 / 60.0);
    assert_eq!(mid.animating, mid_gpu);
    assert_balanced(&mid.snapshot);
}

#[test]
fn snapshot_reveal_fades_multi_paragraph_pill_bare_and_color_icons() {
    const CHIP: Color = Color { r: 0.20, g: 0.22, b: 0.26, a: 1.0 };
    const FG: Color = Color { r: 0.30, g: 0.90, b: 0.55, a: 1.0 };

    fn view(src: &String, _: &mut Cx<String>) -> El {
        let mut t = text(src.clone()).w(360.0).wrap().by_line().reveal(0.24);
        for tag in ["@p1", "@p2"] {
            if let Some(i) = src.find(tag) {
                t = t.pill(i..i + tag.len(), PillStyle::new().icon(&TEST_ICON).bg(CHIP).fg(FG));
            }
        }
        if let Some(i) = src.find("@col") {
            t = t.pill(i..i + 4, PillStyle::new().icon(&COLOR_ICON).bg(CHIP).fg(FG));
        }
        if let Some(i) = src.find("baremono") {
            t = t.inline_icon(i, InlineIcon::glyph(&TEST_ICON).color(FG).size(14.0));
        }
        if let Some(i) = src.find("barecol") {
            t = t.inline_icon(i, InlineIcon::glyph(&COLOR_ICON).size(14.0));
        }
        col().w(360.0).child(t)
    }

    // Extract `(icon_name, effective_alpha, used_opacity_group)` for each emitted `PaintCommand::Icon`.
    fn inspect_icons(snap: &FrameSnapshot) -> Vec<(String, f32, bool)> {
        let mut group_stack: Vec<f32> = Vec::new();
        let mut kind_stack: Vec<bool> = Vec::new();
        let mut out = Vec::new();
        for cmd in &snap.commands {
            match cmd {
                PaintCommand::PushOpacityGroup(a) => {
                    group_stack.push(*a);
                    kind_stack.push(true);
                }
                PaintCommand::PushTransform(_) | PaintCommand::PushClip(_) => {
                    kind_stack.push(false);
                }
                PaintCommand::Pop => {
                    if kind_stack.pop() == Some(true) {
                        group_stack.pop();
                    }
                }
                PaintCommand::Icon { name, tint, .. } => {
                    let group_a: f32 = group_stack.iter().copied().product();
                    let used_group = !group_stack.is_empty();
                    let a = tint.map_or(group_a, |c| c.a * group_a);
                    out.push((name.to_string(), a, used_group));
                }
                _ => {}
            }
        }
        out
    }

    // Paragraph 1 ("Lead @p1\n") puts `@p1` at piece-local byte 5; settle it completely.
    let mut rt = Runtime::new("Lead @p1\n".to_owned(), view, (360.0, 160.0), Env::new(true, 2.0));
    let _ = rt.frame_snapshot(0.0);
    for _ in 0..40 {
        let _ = rt.frame_snapshot(1.0 / 120.0);
    }

    // Paragraph 2 ("Next @p2 @col baremono barecol") also puts `@p2` at piece-local byte 5!
    rt.update(|s, _| s.push_str("Next @p2 @col baremono barecol"));
    let t0 = rt.frame_snapshot(0.0);
    assert_balanced(&t0.snapshot);
    let icons_t0 = inspect_icons(&t0.snapshot);
    assert_eq!(
        icons_t0.len(),
        1,
        "at dt=0 only settled paragraph 1 icon may emit (unrevealed para 2 pill/bare/color icons must stay <= 0.0005): {icons_t0:?}"
    );
    assert!((icons_t0[0].1 - 1.0).abs() < 1e-3);

    // Advance until all 4 paragraph-2 icons have entered their mid-fade ramp.
    let mut saw_all_mid = false;
    for _ in 0..40 {
        let mid = rt.frame_snapshot(1.0 / 120.0);
        assert_balanced(&mid.snapshot);
        let icons = inspect_icons(&mid.snapshot);
        if icons.len() == 5 {
            let p2 = &icons[1..];
            let all_ramping = p2.iter().all(|(_, a, _)| *a > 0.02 && *a < 0.98);
            let color_wrapped = p2
                .iter()
                .filter(|(n, _, _)| n == "test-badge")
                .all(|(_, _, used_group)| *used_group);
            let mono_tinted = p2
                .iter()
                .filter(|(n, _, _)| n == "test-check")
                .all(|(_, _, used_group)| !*used_group);
            if all_ramping && color_wrapped && mono_tinted {
                saw_all_mid = true;
                break;
            }
        }
    }
    assert!(saw_all_mid, "all 4 paragraph-2 pill/bare mono & color icons must fade smoothly in snapshots");

    // Settle completely: all 5 icons at alpha 1.0 with zero PushOpacityGroup wrappers needed at rest.
    for _ in 0..80 {
        let _ = rt.frame_snapshot(1.0 / 120.0);
    }
    let settled = rt.frame_snapshot(0.0);
    assert_balanced(&settled.snapshot);
    let icons_end = inspect_icons(&settled.snapshot);
    assert_eq!(icons_end.len(), 5, "{icons_end:?}");
    for (name, a, used_group) in &icons_end {
        assert!((*a - 1.0).abs() < 1e-3, "{name} expected alpha 1.0, got {a}");
        assert!(!*used_group, "{name} at full opacity must not wrap in PushOpacityGroup");
    }
}

#[test]
fn snapshot_isolates_mono_span_features_and_preserves_mono_element_features() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let prose = TextStyle::new(14.0, 400.0).features("'cv05' 1");
        col().size(320.0, 120.0)
            .child(rich("hi tag code", vec![Span::new(3, 6).color(Color::WHITE), Span::new(7, 11).mono()]).key("prose").font(prose).color(Color::WHITE))
            .child(text("mono code").key("mono").font(prose.mono()).color(Color::WHITE))
    }
    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    let snap = rt.frame_snapshot(0.0).snapshot;
    let runs = |k: &str| snap.commands.iter().filter_map(|c| match c { PaintCommand::Text(r) if r.key.as_deref() == Some(k) => Some(r), _ => None }).collect::<Vec<_>>();
    let prose_runs = runs("prose");
    let code = prose_runs.iter().find(|r| &r.display[r.bytes.clone()] == "code").expect("inline mono run");
    assert_eq!((code.style.family, code.style.features), (crate::tok::Family::Mono, ""));
    let plain = prose_runs.iter().find(|r| r.display[r.bytes.clone()].contains("hi")).expect("prose run");
    assert_eq!((plain.style.family, plain.style.features), (crate::tok::Family::Sans, "'cv05' 1"));
    let mono = runs("mono").into_iter().next().expect("mono element run");
    assert_eq!((mono.style.family, mono.style.features), (crate::tok::Family::Mono, "'cv05' 1"));
}

#[test]
fn reveal_fades_multi_paragraph_pill_and_bare_images_in_live_and_snapshot() {

    #[derive(Clone)]
    struct Streamed {
        extended: bool,
        badge: Pixels,
    }
    fn view(s: &Streamed, _: &mut Cx<Streamed>) -> El {
        let src = if s.extended {
            "first paragraph\nsecond @logo bareimg"
        } else {
            "first paragraph"
        };
        let mut t = text(src).key("msg").w(360.0).wrap().by_line().reveal(0.40);
        if let Some(i) = src.find("@logo") {
            t = t.pill_with_image(i..i + 5, PillStyle::new().bg(Color::WHITE), s.badge.clone());
        }
        if let Some(i) = src.find("bareimg") {
            t = t.inline_icon(i, InlineIcon::image(s.badge.clone()).size(14.0));
        }
        col().size(360.0, 120.0).child(t)
    }

    let init = Streamed {
        extended: false,
        badge: Pixels::from_rgba(4, 4, vec![255; 64]),
    };
    let mut rt_snap = Runtime::new(init.clone(), view, (360.0, 120.0), Env::new(true, 1.0));
    let mut rt_gpu = Runtime::new(init, view, (360.0, 120.0), Env::new(true, 1.0));
    rt_snap.frame_snapshot(0.0);
    rt_gpu.frame(0.0);

    rt_snap.update(|s, _| s.extended = true);
    rt_gpu.update(|s, _| s.extended = true);

    // At dt=0.0 before their staggered start times, unstarted inline images have o == 0.0 and
    // emit zero KIND_IMAGE instances or snapshot Image commands.
    let pre = rt_snap.frame_snapshot(0.0);
    rt_gpu.frame(0.0);
    assert!(
        !pre.snapshot.commands.iter().any(|c| matches!(c, PaintCommand::Image { .. })),
        "unrevealed inline images must emit no snapshot Image command at o == 0"
    );
    assert!(
        !rt_gpu.instances.iter().any(|inst| inst.kind() == Some(crate::render::Kind::Image)),
        "unrevealed inline images must emit no GPU KIND_IMAGE instance at o == 0"
    );

    // Step 40 ms into the 400 ms reveal: both paragraph-2 images (pill leading image + bare inline image)
    // must fade with their words rather than flashing at full opacity 1.0.
    let mid = rt_snap.frame_snapshot(0.04);
    assert!(rt_gpu.frame(0.04));
    assert_balanced(&mid.snapshot);

    let mut snap_img_alphas = Vec::new();
    let mut active_group: Option<f32> = None;
    for cmd in &mid.snapshot.commands {
        match cmd {
            PaintCommand::PushOpacityGroup(a) => active_group = Some(*a),
            PaintCommand::Pop => active_group = None,
            PaintCommand::Image { .. } => snap_img_alphas.push(active_group.unwrap_or(1.0)),
            _ => {}
        }
    }
    assert!(
        !snap_img_alphas.is_empty() && snap_img_alphas.iter().all(|&a| a < 0.85),
        "pill and bare images in snapshot must fade with reveal, got {snap_img_alphas:?}"
    );

    let gpu_img_alphas: Vec<f32> = rt_gpu
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Image))
        .map(|inst| inst.fill[3])
        .collect();
    assert_eq!(gpu_img_alphas.len(), 2, "expected 2 inline KIND_IMAGE instances");
    assert!(
        gpu_img_alphas.iter().all(|&a| a < 0.85),
        "live GPU pill and bare image instances must fade with reveal, got {gpu_img_alphas:?}"
    );

    // After settling, both images reach full opacity 1.0 with no PushOpacityGroup needed.
    let settled = rt_snap.frame_snapshot(0.60);
    assert!(!rt_gpu.frame(0.60));
    assert_balanced(&settled.snapshot);
    let settled_gpu: Vec<f32> = rt_gpu
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Image))
        .map(|inst| inst.fill[3])
        .collect();
    assert!(
        settled_gpu.iter().all(|&a| (a - 1.0).abs() < 1e-4),
        "settled pill and bare image instances reach full alpha: {settled_gpu:?}"
    );
}
