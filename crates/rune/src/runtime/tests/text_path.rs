//! Headless Runtime, CPU-boot, clipping, LCD-safety, rich-span, view_box, and accessibility
//! tests for `El::text_path` (`TextPath`, `TextAnchor`).

use std::f32::consts::{FRAC_PI_4, PI};

use super::*;
use crate::color::Color;
use crate::edit::TextEdit;
use crate::el::{col, el, rich, text, text_input};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::{FontSmoothing, Path, Span, TextAnchor, TextPath, TextStyle};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn glyph_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect()
}

fn layer_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Layer) || i.kind() == Some(crate::render::Kind::LayerEnd))
        .count()
}

fn glyph_center_x(i: &crate::render::Instance) -> f32 {
    i.rect[0] + i.rect[2] * 0.5
}

fn glyph_center_y(i: &crate::render::Instance) -> f32 {
    i.rect[1] + i.rect[3] * 0.5
}

#[test]
fn text_path_builder_keeps_plain_cold_empty_clears_and_disables_selectable() {
    let plain = text("plain");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());
    assert!(!plain.text.as_ref().unwrap().has_text_path());

    // Selectable before or after `.text_path(..)` stays disabled.
    let tp = TextPath::arc([100.0, 100.0], 60.0, -2.0, -1.0)
        .anchor(TextAnchor::Middle)
        .start_offset_frac(0.5);
    assert_eq!(tp.text_anchor(), TextAnchor::Middle);
    assert_eq!(tp.view_box_size(), None);

    let before = text("curved").selectable(true).text_path(tp.clone());
    assert!(before.text.as_ref().unwrap().has_text_path());
    assert!(!before.text.as_ref().unwrap().selectable);

    let mut after = text("curved").text_path(tp.clone()).selectable(true);
    assert!(after.text.as_ref().unwrap().has_text_path());
    assert!(!after.text.as_ref().unwrap().selectable);

    after.set_text_path(None);
    assert!(!after.text.as_ref().unwrap().has_text_path());

    // Non-text elements and editable fields ignore text_path cleanly.
    let box_el = el().text_path(tp.clone());
    assert!(box_el.text.is_none());

    let edit = TextEdit::new("editable");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0)).text_path(tp);
    assert!(!field.text.as_ref().unwrap().has_text_path());

    // Invalid view_box clears to None; non-finite offsets normalize to 0.
    let guarded = TextPath::new(Path::new().move_to([0.0, 0.0]).line_to([100.0, 0.0]))
        .view_box(0.0, 100.0)
        .view_box(f32::NAN, 50.0)
        .start_offset(f32::NAN)
        .start_offset_frac(f32::INFINITY)
        .baseline_offset(f32::NEG_INFINITY);
    assert_eq!(guarded.view_box_size(), None);
    assert_eq!(guarded.resolve_start_px(100.0, 20.0, 1.0), 0.0);
}

#[test]
fn text_anchor_start_middle_end_and_baseline_offset_align_on_horizontal_path() {
    struct S {
        anchor: TextAnchor,
        frac: f32,
        baseline: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let line = Path::new().move_to([0.0, 60.0]).line_to([240.0, 60.0]);
        let tp = TextPath::new(line)
            .anchor(s.anchor)
            .start_offset_frac(s.frac)
            .baseline_offset(s.baseline);
        col().child(
            text("ABCDE")
                .key("h")
                .font(TextStyle::new(20.0, 500.0))
                .size(240.0, 120.0)
                .text_path(tp),
        )
    }

    let run = |anchor: TextAnchor, frac: f32, baseline: f32| -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let mut rt = Runtime::new(
            S { anchor, frac, baseline },
            view,
            (260.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(layer_count(&rt), 0, "text_path must not open offscreen layers");
        let gs = glyph_instances(&rt);
        assert_eq!(gs.len(), 5, "expected 5 glyphs for ABCDE");
        (
            gs.iter().map(|g| glyph_center_x(g)).collect(),
            gs.iter().map(|g| glyph_center_y(g)).collect(),
            gs.iter().map(|g| g.params[0]).collect(),
        )
    };

    let (sx, sy, sa) = run(TextAnchor::Start, 0.0, 0.0);
    let (mx, _, _) = run(TextAnchor::Middle, 0.5, 0.0);
    let (ex, _, _) = run(TextAnchor::End, 1.0, 0.0);

    // Strictly ordered left to right and unrotated along horizontal path.
    assert!(sx.windows(2).all(|w| w[1] > w[0]), "Start x strictly increases: {sx:?}");
    assert!(sa.iter().all(|&a| a == 0.0), "horizontal path has zero angle: {sa:?}");

    let mid_of = |xs: &[f32]| (xs[0] + xs[xs.len() - 1]) * 0.5;
    assert!(mid_of(&sx) < 60.0, "Start sits near left end: {sx:?}");
    assert!((mid_of(&mx) - 120.0).abs() < 6.0, "Middle centers near 120: {mx:?}");
    assert!(mid_of(&ex) > 180.0, "End sits near right end: {ex:?}");

    // Baseline offset shifts perpendicular (+y down, -y up).
    let (_, sy_down, _) = run(TextAnchor::Start, 0.0, 12.0);
    let (_, sy_up, _) = run(TextAnchor::Start, 0.0, -12.0);
    assert!((sy_down[0] - sy[0] - 12.0).abs() < 0.25, "down={sy_down:?} base={sy:?}");
    assert!((sy[0] - sy_up[0] - 12.0).abs() < 0.25, "up={sy_up:?} base={sy:?}");
}

#[test]
fn circular_arc_rotates_glyphs_without_offscreen_layers_and_paints_on_cpu() {
    fn view_cw(_: &(), _: &mut Cx<()>) -> El {
        let tp = TextPath::arc([140.0, 140.0], 90.0, -3.0 * FRAC_PI_4, -FRAC_PI_4)
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5);
        col().child(
            text("2026-12-10")
                .key("cw-arc")
                .font(TextStyle::new(18.0, 600.0))
                .color(Color::WHITE)
                .size(280.0, 280.0)
                .text_path(tp),
        )
    }

    let (w, h) = (280u32, 280u32);
    let mut rt = Runtime::new((), view_cw, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    assert_eq!(layer_count(&rt), 0, "curved text must emit zero offscreen KIND_LAYER instances");
    let gs = glyph_instances(&rt);
    assert_eq!(gs.len(), 10, "expected 10 glyphs for 2026-12-10");
    assert!(gs.first().unwrap().params[0] < -0.1, "left end tilts up-right: {}", gs[0].params[0]);
    assert!(gs.last().unwrap().params[0] > 0.1, "right end tilts down-right: {}", gs[9].params[0]);
    assert!(
        gs.windows(2).all(|w| w[1].params[0] >= w[0].params[0]),
        "CW arc tangent angles increase monotonically left-to-right"
    );
    for g in &gs {
        assert_eq!(g.radii, [0.0; 4], "curved glyph uses grayscale atlas mask (not LCD or outline)");
        assert!(g.uv[2] > 0.0 && g.uv[3] > 0.0, "curved glyph carries explicit bilinear UV span");
    }

    // CPU painter rasterizes visible pixels on both halves of the top arc, leaving corners clear.
    let px = render_cpu(&rt, w, h, [0.0, 0.0, 0.0, 0.0]);
    let (mut left_ink, mut right_ink, mut corner_ink) = (0usize, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let a = px[((y * w + x) * 4 + 3) as usize];
            if a == 0 {
                continue;
            }
            if (x < 20 && y < 20) || (x > w - 20 && y > h - 20) {
                corner_ink += 1;
            }
            if y < 120 {
                if x < 140 { left_ink += 1; } else { right_ink += 1; }
            }
        }
    }
    assert_eq!(corner_ink, 0, "corners outside curved text must stay transparent");
    assert!(left_ink > 30 && right_ink > 30, "both arc halves must draw ink: L={left_ink} R={right_ink}");

    // Bottom arc counter-clockwise: text reads left-to-right upright along the bottom.
    fn view_ccw(_: &(), _: &mut Cx<()>) -> El {
        let tp = TextPath::arc([140.0, 140.0], 90.0, 3.0 * FRAC_PI_4, FRAC_PI_4)
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5);
        col().child(
            text("BOTTOM")
                .key("ccw-arc")
                .font(TextStyle::new(18.0, 600.0))
                .size(280.0, 280.0)
                .text_path(tp),
        )
    }
    let mut rt_ccw = Runtime::new((), view_ccw, (280.0, 280.0), Env::new(true, 1.0));
    rt_ccw.frame(0.0);
    let ccw_gs = glyph_instances(&rt_ccw);
    assert_eq!(ccw_gs.len(), 6);
    assert!(
        ccw_gs.windows(2).all(|w| glyph_center_x(w[1]) > glyph_center_x(w[0])),
        "CCW bottom arc reads left-to-right"
    );
    assert!(ccw_gs.first().unwrap().params[0] > 0.1);
    assert!(ccw_gs.last().unwrap().params[0] < -0.1);
}

#[test]
fn clipping_empty_zero_length_and_nan_paths_behave_safely() {
    struct S {
        tp: TextPath,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().child(
            text("ABCDEFGHIJ")
                .key("clip")
                .font(TextStyle::new(20.0, 500.0))
                .size(200.0, 100.0)
                .text_path(s.tp.clone()),
        )
    }

    let count_for = |tp: TextPath| -> usize {
        let mut rt = Runtime::new(S { tp }, view, (220.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let gs = glyph_instances(&rt);
        for g in &gs {
            assert!(g.rect.iter().all(|v| v.is_finite()), "finite rect: {:?}", g.rect);
            assert!(g.params.iter().all(|v| v.is_finite()), "finite params: {:?}", g.params);
        }
        gs.len()
    };

    // Short path clips overflowing trailing glyphs.
    let short_n = count_for(TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([24.0, 40.0])));
    assert!(short_n > 0 && short_n < 10, "expected partial clip on short path, got {short_n}");

    // Negative start_offset clips leading glyphs while keeping trailing ones inside the path.
    let neg_n = count_for(
        TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([200.0, 40.0])).start_offset(-40.0),
    );
    assert!(neg_n > 0 && neg_n < 10, "expected leading clip on negative offset, got {neg_n}");

    // Offset past path end clips everything.
    assert_eq!(
        count_for(
            TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([200.0, 40.0]))
                .start_offset_frac(2.0),
        ),
        0
    );

    // Empty, zero-length, zero-radius, zero-sweep, and NaN paths emit zero glyphs safely.
    assert_eq!(count_for(TextPath::new(Path::new())), 0);
    assert_eq!(count_for(TextPath::new(Path::new().move_to([10.0, 10.0]).line_to([10.0, 10.0]))), 0);
    assert_eq!(count_for(TextPath::arc([50.0, 50.0], 0.0, 0.0, PI)), 0);
    assert_eq!(count_for(TextPath::arc([50.0, 50.0], 50.0, 1.0, 1.0)), 0);
    assert_eq!(count_for(TextPath::arc([f32::NAN, 50.0], 50.0, 0.0, PI)), 0);
}

#[test]
fn view_box_scales_path_and_rich_spans_preserve_colors() {
    struct S {
        w: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let tp = TextPath::new(Path::new().move_to([0.0, 50.0]).line_to([100.0, 50.0]))
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5)
            .view_box(100.0, 100.0);
        col().child(
            rich("RED BLUE", vec![Span::new(0, 3).color(RED), Span::new(4, 8).color(BLUE)])
                .key("rich-vb")
                .font(TextStyle::new(16.0, 600.0))
                .size(s.w, 100.0)
                .text_path(tp),
        )
    }

    let mut rt_100 = Runtime::new(S { w: 100.0 }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt_100.frame(0.0);
    let g100 = glyph_instances(&rt_100);
    let mid_100 = (glyph_center_x(g100.first().unwrap()) + glyph_center_x(g100.last().unwrap())) * 0.5;

    let mut rt_200 = Runtime::new(S { w: 200.0 }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt_200.frame(0.0);
    let g200 = glyph_instances(&rt_200);
    let mid_200 = (glyph_center_x(g200.first().unwrap()) + glyph_center_x(g200.last().unwrap())) * 0.5;

    assert!((mid_100 - 50.0).abs() < 6.0, "100pt view_box midpoint ≈ 50, got {mid_100}");
    assert!((mid_200 - 100.0).abs() < 6.0, "200pt stretched view_box midpoint ≈ 100, got {mid_200}");

    // First 3 glyphs ("RED") are red, last 4 glyphs ("BLUE") are blue.
    assert_eq!(g200.len(), 7, "7 non-space glyphs in 'RED BLUE'");
    for g in &g200[..3] {
        assert!(g.fill[0] > 0.9 && g.fill[2] < 0.1, "expected red span glyph: {:?}", g.fill);
    }
    for g in &g200[3..] {
        assert!(g.fill[2] > 0.9 && g.fill[0] < 0.1, "expected blue span glyph: {:?}", g.fill);
    }
}

#[test]
fn lcd_smoothing_falls_back_to_grayscale_and_restores_state() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text("ARC")
                .key("lcd-arc")
                .font(TextStyle::new(20.0, 500.0))
                .size(200.0, 200.0)
                .text_path(TextPath::arc([100.0, 100.0], 70.0, -2.2, -0.9).anchor(TextAnchor::Middle).start_offset_frac(0.5)),
        )
    }

    let mut rt = Runtime::new((), view, (220.0, 220.0), Env::new(true, 1.0));
    rt.text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    rt.text.atlas.lcd = true;
    rt.text.atlas.lcd_wanted = true;
    rt.frame(0.0);

    let gs = glyph_instances(&rt);
    assert_eq!(gs.len(), 3);
    assert!(gs.iter().all(|g| g.radii[0] == 0.0), "curved glyphs must never carry LCD radii flag");
    assert!(rt.text.atlas.lcd, "atlas.lcd must be restored after painting text_path");
    assert!(rt.text.atlas.lcd_wanted, "atlas.lcd_wanted must be restored after painting text_path");
}

#[test]
fn accessibility_exposes_single_label_node_with_no_text_runs() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text("2026-12-10")
                .key("date-arc")
                .selectable(true)
                .font(TextStyle::new(16.0, 500.0))
                .size(220.0, 220.0)
                .text_path(
                    TextPath::arc([110.0, 110.0], 80.0, -2.5, -0.6)
                        .anchor(TextAnchor::Middle)
                        .start_offset_frac(0.5),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let matches: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.author_id() == Some("date-arc"))
        .collect();
    assert_eq!(matches.len(), 1, "expected exactly one accessible node for curved text");
    let (_, node) = matches[0];
    assert_eq!(node.role(), rune_a11y::Role::Label);
    assert_eq!(node.value(), Some("2026-12-10"));
    assert!(node.children().is_empty(), "curved text node must not split into child nodes");

    let text_runs = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == rune_a11y::Role::TextRun)
        .count();
    assert_eq!(text_runs, 0, "non-selectable curved text must not emit per-glyph/line TextRuns");
}
/// Builds a minimal SFNT colour font from bundled IBM Plex Mono where `'X'` (glyph ID 56) paints
/// through `COLR` v0 + `CPAL` v0 (`q.color != 0` -> `KIND_IMAGE`) while other ASCII glyphs remain
/// monochrome (`KIND_GLYPH`).
fn make_colr_x_font() -> Vec<u8> {
    const BASE: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let num = u16::from_be_bytes([BASE[4], BASE[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + 2);
    for rec in BASE[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !matches!(&tag, b"name" | b"COLR" | b"CPAL") {
            tables.push((tag, BASE[off..off + len].to_vec()));
        }
    }
    let entries = [
        (0x0409u16, 1u16, "RuneTextPathColr"),
        (0x0409u16, 2u16, "Regular"),
        (0x0409u16, 4u16, "RuneTextPathColr Regular"),
        (0x0409u16, 6u16, "RuneTextPathColr-Regular"),
    ];
    let mut str_data = Vec::new();
    let mut records = Vec::with_capacity(entries.len());
    for (lang_id, name_id, val) in entries {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        let len = (str_data.len() as u16) - offset;
        records.push((lang_id, name_id, len, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (lang_id, name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&lang_id.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);

    let mut cpal = Vec::with_capacity(18);
    cpal.extend_from_slice(&0u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&14u32.to_be_bytes());
    cpal.extend_from_slice(&0u16.to_be_bytes());
    cpal.extend_from_slice(&[0x30, 0x90, 0xFF, 0xFF]);

    let mut colr = Vec::with_capacity(24);
    colr.extend_from_slice(&0u16.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&14u32.to_be_bytes());
    colr.extend_from_slice(&20u32.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&56u16.to_be_bytes());
    colr.extend_from_slice(&0u16.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&56u16.to_be_bytes());
    colr.extend_from_slice(&0u16.to_be_bytes());

    tables.push((*b"name", name));
    tables.push((*b"CPAL", cpal));
    tables.push((*b"COLR", colr));
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[test]
fn color_glyph_rotates_via_turned_layer_on_curve_and_stays_layerless_when_upright() {
    use std::f32::consts::FRAC_PI_2;
    use crate::render::NO_CLIP;
    use crate::text::{FontConfig, TextSystem};
    use crate::Family;

    struct S {
        tp: TextPath,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().child(
            text("AXB")
                .key("colr-path")
                .font(TextStyle::new(22.0, 500.0))
                .color(Color::WHITE)
                .span_family(1..2, Family::Named("RuneTextPathColr"))
                .size(240.0, 240.0)
                .text_path(s.tp.clone()),
        )
    }

    let colr_font = std::sync::Arc::<[u8]>::from(make_colr_x_font());
    let make_rt = |tp: TextPath| {
        let ts = TextSystem::with_config(
            FontConfig::new()
                .bundled_fonts(true)
                .with_font(colr_font.clone())
                .system_fonts(false),
        );
        let mut rt = Runtime::with_text(S { tp }, view, (240.0, 240.0), Env::new(true, 1.0), ts);
        rt.frame(0.0);
        rt
    };

    // 1. Horizontal path (angle == 0): colour glyph emits a bare KIND_IMAGE with zero layers.
    let horiz = make_rt(
        TextPath::new(Path::new().move_to([20.0, 100.0]).line_to([220.0, 100.0]))
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5),
    );
    assert_eq!(layer_count(&horiz), 0, "upright colour glyph needs no turned layer");
    assert_eq!(glyph_instances(&horiz).len(), 2, "'A' and 'B' remain monochrome KIND_GLYPH");
    assert_eq!(
        horiz.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Image)).count(),
        1,
        "'X' emits one KIND_IMAGE"
    );

    // 2. Vertical downward path (angle == π/2): colour glyph wraps its KIND_IMAGE in a turned
    //    layer rotated by +π/2 about its centre, while monochrome siblings stay layerless, and
    //    cpu_boot renders the exact quarter-turned colour glyph natively.
    let vert = make_rt(
        TextPath::new(Path::new().move_to([120.0, 20.0]).line_to([120.0, 220.0]))
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5),
    );
    assert_eq!(glyph_instances(&vert).len(), 2);
    let layer_idx = vert
        .instances
        .iter()
        .position(|i| i.kind() == Some(crate::render::Kind::Layer))
        .expect("rotated colour glyph must emit turned KIND_LAYER");
    let layer = &vert.instances[layer_idx];
    let img = &vert.instances[layer_idx + 1];
    let end = &vert.instances[layer_idx + 2];
    assert_eq!(img.kind(), Some(crate::render::Kind::Image));
    assert_eq!(img.clip, NO_CLIP);
    assert_eq!(end.kind(), Some(crate::render::Kind::LayerEnd));
    assert!((layer.border[1] - FRAC_PI_2).abs() < 1e-4, "turned layer angle: {}", layer.border[1]);
    assert!(
        (layer.border[2] - glyph_center_x(img)).abs() < 1e-3
            && (layer.border[3] - glyph_center_y(img)).abs() < 1e-3,
        "turned layer pivot {:?} must match colour glyph centre",
        &layer.border[2..4]
    );
    let px = render_cpu(&vert, 240, 240, [0.0, 0.0, 0.0, 0.0]);
    let colored_px = px
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|&&[b, g, r, a]| a > 128 && r > b.saturating_add(40) && g < 200)
        .count();
    assert!(colored_px > 10, "cpu_boot must draw rotated COLR glyph pixels (got {colored_px})");

    // 3. Curved quarter-arc (-π/2 .. 0): middle colour glyph 'X' sits at angle ≈ +π/4.
    let arc = make_rt(
        TextPath::arc([120.0, 120.0], 80.0, -FRAC_PI_2, 0.0)
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5),
    );
    let arc_layer = arc
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer))
        .expect("curved colour glyph must emit turned KIND_LAYER");
    assert!(
        (arc_layer.border[1] - FRAC_PI_4).abs() < 0.08,
        "curved colour glyph angle {} must follow +π/4 arc tangent",
        arc_layer.border[1]
    );
}