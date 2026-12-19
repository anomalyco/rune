//! Regression tests for whole-pixel scroll snapping under `outline_gliding == false` (low-tier
//! adapters) and live `own_paints` evaluation inside `soft_fade_isolate`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, Runtime, ScrollFade, ScrollSpec, Spring, TextStyle, col, el,
    text,
};

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

/// With `outline_gliding == false` (low-fill-rate integrated / mobile / software GPU), fractional
/// vertical scroll snaps rigid translations to whole physical pixels so `PaintKeep` (`shift::plan`)
/// reuses visible rows on every scroll step with zero mismatches, `TextQuads` stays on resting
/// phase 0 (`glide_len() == 0`), and Windfoil stays on `Emit::Atlas`.
#[test]
fn outline_gliding_off_snaps_scroll_for_paint_keep_while_keeping_non_scroll_glides_continuous() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                el().key(format!("row-{i}"))
                    .size(220.0, 26.0)
                    .fill(Color {
                        r: 0.2,
                        g: 0.3,
                        b: 0.4,
                        a: if i == 3 { 0.85 } else { 0.2 },
                    })
                    .child(
                        text(format!("Row {i:02} whole-pixel scroll"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let mut rt = Runtime::new((), scroll_view, (240.0, 200.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_outline_gliding(false);
    rt.frame(0.0);

    let row_y = |rt: &Runtime<()>| -> f32 {
        rt.instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.85).abs() < 0.02)
            .expect("row-3 rect")
            .rect[1]
    };

    let mut prev_y = row_y(&rt);
    assert!(whole(prev_y), "resting row starts on whole pixel: {prev_y}");

    let mut kept_frames = 0usize;
    let mut moved_frames = 0usize;
    for step in 1..=14 {
        // Fractional delta: 1.7 pt @ 1.5x = 2.55 px/frame.
        rt.wheel(120.0, 100.0, -1.7);
        rt.frame(1.0 / 120.0);
        let y = row_y(&rt);
        let dy = y - prev_y;
        assert!(whole(y), "step={step}: snapped scroll y must stay integer: {y}");
        assert!(whole(dy), "step={step}: snapped scroll dy must stay integer: {dy}");
        if dy != 0.0 {
            moved_frames += 1;
            if rt.paint_keep_last_kept() > 0 {
                kept_frames += 1;
            }
        }
        let glyphs: Vec<_> = rt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .collect();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "step={step}: outline_gliding=false scroll must stay on Emit::Atlas"
        );
        assert_eq!(
            rt.paint.text_quads.or_init().glide_len(),
            0,
            "step={step}: whole-pixel scroll must not allocate non-zero TextQuads glide phases"
        );
        assert_eq!(
            rt.paint_keep_mismatches(),
            0,
            "step={step}: PaintKeep mismatch under snapped scroll"
        );
        prev_y = y;
    }
    assert!(moved_frames >= 8, "expected multiple scroll steps, got {moved_frames}");
    assert!(
        kept_frames >= 6,
        "expected high PaintKeep reuse during snapped scroll, got {kept_frames}/{moved_frames}"
    );

    // Non-scroll `offset_motion` glides (e.g. sliding sidebar) stay untouched and still exercise
    // quantized `TextQuads` glide phases even when `outline_gliding == false`.
    fn sidebar_view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(320.0, 120.0).child(
            col()
                .key("sidebar-inner")
                .size(220.0, 100.0)
                .offset(*x, 0.0)
                .offset_motion(Spring::new(0.25, 0.0))
                .child(
                    text("Sliding sidebar label")
                        .font(TextStyle::new(13.0, 500.0))
                        .color(Color::WHITE)
                        .key("lbl"),
                ),
        )
    }

    let mut side = Runtime::new(-60.0f32, sidebar_view, (320.0, 120.0), Env::new(true, 1.5));
    side.set_system_reduced_motion(false);
    side.set_font_smoothing(FontSmoothing::WindfoilChromium);
    side.text.atlas.outlines.set_support(Support::Drawn);
    side.set_outline_gliding(false);
    side.frame(0.0);
    side.update(|x, _| *x = 20.0);

    let mut saw_glide_phase = false;
    for _ in 0..24 {
        side.paint.keep.or_insert().off_once = true;
        side.frame(1.0 / 120.0);
        if side.paint.text_quads.or_init().glide_len() > 0 {
            saw_glide_phase = true;
        }
        assert_eq!(side.paint_keep_mismatches(), 0);
    }
    assert!(
        saw_glide_phase,
        "non-scroll offset_motion glide must keep quantized TextQuads glide phases"
    );
}

/// Interactive rows inside a `ScrollFade` region that configure `hover_fill` / `hover_border`
/// without a resting fill must count only their live paints (`live_own_paints == 1` while
/// unhovered), avoiding false `soft_fade_isolate` `BeginLayer` passes until hover activates.
#[test]
fn soft_fade_isolate_uses_live_own_paints_for_unhovered_hover_fill_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::strength(36.0))
            .children((0..12).map(|i| {
                text(format!("Interactive row {i:02}"))
                    .key(format!("row-{i}"))
                    .w(220.0)
                    .h(24.0)
                    .hover_fill(Color {
                        r: 0.3,
                        g: 0.4,
                        b: 0.6,
                        a: 0.5,
                    })
                    .hover_border(Color::WHITE)
                    .border(1.0, Color::TRANSPARENT)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE)
            }))
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    // Scroll down slightly so the top soft-fade band (`36 pt`) actively overlaps rows.
    rt.wheel(120.0, 80.0, -12.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let layer_count = |rt: &Runtime<()>| -> usize {
        rt.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Layer))
            .count()
    };

    // Unhovered: rows in the soft-fade band paint only text (`live_own_paints == 1`), so zero
    // offscreen isolation layers are opened.
    assert_eq!(
        layer_count(&rt),
        0,
        "unhovered hover_fill + text rows inside ScrollFade must not open soft_fade_isolate layers"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Hover a row sitting inside the top 36 pt fade band: hover_fill activates (`live_own_paints >= 2`)
    // and opens a `soft_fade_isolate` layer for that row cleanly.
    rt.pointer_move(80.0, 14.0);
    rt.frame(1.0 / 60.0);
    assert!(
        layer_count(&rt) >= 1,
        "hovering a row inside ScrollFade must activate soft_fade_isolate once hover_fill paints"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Move pointer away and let hover fade settle back to 0: isolation drops back to 0 cleanly.
    rt.pointer_move(239.0, 159.0);
    rt.pointer_leave();
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(
        layer_count(&rt),
        0,
        "settling hover back to 0 must drop soft_fade_isolate layers back to 0"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

/// Material-backed rows (which can synthesize a fallback fill even when `fill.a == 0`), icon + fill
/// rows, and outline + text rows inside `ScrollFade` must still isolate (`live_own_paints >= 2`).
#[test]
fn soft_fade_isolate_preserves_isolation_for_material_icon_and_outline_rows() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    static TEST_ICON: crate::text::Icon = crate::text::Icon {
        name: "test-fade-icon",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::strength(48.0))
            .child(
                text("Material row")
                    .key("mat-row")
                    .w(220.0)
                    .h(20.0)
                    .system_material(crate::SystemMaterial::Popover)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE),
            )
            .child(
                crate::el::icon(&TEST_ICON, 14.0)
                    .key("icon-row")
                    .size(220.0, 20.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 0.8 }),
            )
            .child(
                text("Outlined row")
                    .key("outline-row")
                    .w(220.0)
                    .h(20.0)
                    .outline(1.0, 0.0, Color::WHITE)
                    .font(TextStyle::new(13.0, 500.0))
                    .color(Color::WHITE),
            )
            .children((0..10).map(|i| {
                el().key(format!("pad-{i}")).size(220.0, 24.0)
            }))
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    // Scroll slightly so the top soft-fade band (`48 pt`) actively covers all three rows.
    rt.wheel(120.0, 80.0, -4.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let layers = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Layer))
        .count();
    assert!(
        layers >= 3,
        "material + text, fill + icon, and outline + text rows inside ScrollFade must all keep soft_fade_isolate layers (got {layers})"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
