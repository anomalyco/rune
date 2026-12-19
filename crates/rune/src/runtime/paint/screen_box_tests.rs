//! Deterministic tests for `El::screen_box` (issue #6084): keeping a whole composite box and its
//! subtree in screen units under ancestor `El::scale` / `El::live_scale` while preserving the
//! box's own scale, hit-testing, ancestor `El::cache`, `live_width` reflow, nesting, scaled
//! capture, and flights.

use std::mem::size_of;

use super::Inh;
use crate::el::ScreenUnitOverride;
#[cfg(target_pointer_width = "64")]
use crate::el::Visual;
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, NO_CLIP};
use crate::runtime::commit::memo_reuse::same_visual;
#[cfg(target_pointer_width = "64")]
use crate::runtime::types::Node;
use crate::text::FontSmoothing;
use crate::{
    Color, Cx, El, Env, LineCap, Live, Runtime, ScaleMode, Shape, Spring, SpringPair, TextStyle,
    Transition, Tx, col, el, row, text,
};

const BG: Color = Color { r: 0.05, g: 0.06, b: 0.08, a: 1.0 };
const PILL_BG: Color = Color { r: 0.14, g: 0.18, b: 0.24, a: 1.0 };
const DOT_FG: Color = Color { r: 0.25, g: 0.85, b: 0.45, a: 1.0 };
const CARD_BG: Color = Color { r: 0.18, g: 0.22, b: 0.28, a: 1.0 };

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn marked_instances(instances: &[Instance], marks: &[u32], mark: u32) -> Vec<Instance> {
    instances
        .iter()
        .zip(marks.iter())
        .filter_map(|(&inst, &m)| (m == mark).then_some(inst))
        .collect()
}

fn normalize_glyph_atlas_origin(instances: &[Instance]) -> Vec<Instance> {
    instances
        .iter()
        .copied()
        .map(|mut inst| {
            if inst.kind() == Some(crate::render::Kind::Glyph) && inst.radii[3] == 0.0 {
                inst.uv[0] = 0.0;
                inst.uv[1] = 0.0;
            }
            inst
        })
        .collect()
}

fn shift_instances(instances: &[Instance], dx: f32, dy: f32) -> Vec<Instance> {
    instances
        .iter()
        .copied()
        .map(|mut inst| {
            inst.rect[0] += dx;
            inst.rect[1] += dy;
            if inst.clip != NO_CLIP {
                inst.clip[0] += dx;
                inst.clip[1] += dy;
                inst.clip[2] += dx;
                inst.clip[3] += dy;
            }
            inst
        })
        .collect()
}

fn assert_instances_identical(actual: &[Instance], expected: &[Instance], label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(actual),
        bytemuck::cast_slice::<Instance, u8>(expected),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.len(),
        expected.len(),
    );
}

fn build_pill() -> El {
    row()
        .key("pill")
        .padding(6.0)
        .gap(4.0)
        .items_center()
        .radius(9.0)
        .fill(PILL_BG)
        .border(1.0, Color::WHITE)
        .shadow(2.0, 6.0, Color::BLACK.alpha(0.35))
        .origin(0.0, 0.0)
        .screen_box(true)
        .pin(Some(200.0), Some(80.0), None, None)
        .mark(1)
        .child(el().key("dot").size(6.0, 6.0).radius(3.0).fill(DOT_FG))
        .child(text("0:42").key("time").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE))
}

#[test]
fn screen_box_sizes_zero_alloc_and_same_visual() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<Visual>(), 32);
    #[cfg(target_pointer_width = "64")]
    assert!(size_of::<Node>() <= 104);
    assert!(size_of::<Tx>() <= 400, "Tx grew past 400 bytes: {}", size_of::<Tx>());
    assert!(size_of::<Inh>() <= 96, "Inh grew past 96 bytes: {}", size_of::<Inh>());
    assert_eq!(size_of::<ScreenUnitOverride>(), 1);

    // No-op false setter must not allocate VisualCold or VisualRare.
    let plain = el();
    let off = el().screen_box(false);
    assert!(plain.vis.cold.is_empty());
    assert!(off.vis.cold.is_empty());
    assert!(!plain.vis.screen_box());
    assert!(!off.vis.screen_box());

    let on = el().screen_box(true);
    let cleared = el().screen_box(true).screen_box(false);
    assert!(on.vis.screen_box());
    assert!(!cleared.vis.screen_box());
    assert!(!same_visual(&plain.vis, &on.vis));
    assert!(same_visual(&plain.vis, &cleared.vis));
    assert!(same_visual(&plain.vis, &off.vis));
}

#[test]
fn screen_box_pill_placement_size_and_instances_at_025x_and_2x() {
    // 1. Live zoom (`live_scale`): compare z = 0.25 and z = 2.0 against z = 1.0 shifted by (200(z-1), 80(z-1)).
    fn live_view(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        el().key("world")
            .size(800.0, 600.0)
            .origin(0.0, 0.0)
            .live_scale(z)
            .child(build_pill())
    }
    let zoom = Live::new(1.0);
    let mut rt = Runtime::new(zoom.clone(), live_view, (800.0, 600.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    let pill_1x_drawn = rt.core().paint.drawn[idx_of(&rt, "pill")];
    assert!((pill_1x_drawn[0] - 200.0).abs() <= 1e-3 && (pill_1x_drawn[1] - 80.0).abs() <= 1e-3);
    let pill_1x_insts = marked_instances(&rt.core().instances, &rt.core().marks, 1);
    assert!(pill_1x_insts.iter().any(|i| i.kind() == Some(crate::render::Kind::Shadow)), "pill must emit shadow");
    assert!(pill_1x_insts.iter().any(|i| i.kind() == Some(crate::render::Kind::Rect)), "pill must emit rects");
    assert!(pill_1x_insts.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph)), "pill must emit glyphs");

    for z in [0.25_f32, 2.0_f32] {
        zoom.set(z);
        rt.frame(1.0 / 60.0);
        let d = rt.core().paint.drawn[idx_of(&rt, "pill")];
        let exp_x = 200.0 * z;
        let exp_y = 80.0 * z;
        assert!(
            (d[0] - exp_x).abs() <= 1e-3
                && (d[1] - exp_y).abs() <= 1e-3
                && (d[2] - pill_1x_drawn[2]).abs() <= 1e-3
                && (d[3] - pill_1x_drawn[3]).abs() <= 1e-3,
            "live_scale z={z}: drawn={d:?}, expected [{exp_x}, {exp_y}, {}, {}]",
            pill_1x_drawn[2],
            pill_1x_drawn[3],
        );
        for key in ["pill", "dot", "time"] {
            assert_eq!(rt.core().paint.drawn_scale_at(idx_of(&rt, key)), 1.0, "live z={z} {key} scale");
        }
        let shifted = shift_instances(&pill_1x_insts, exp_x - 200.0, exp_y - 80.0);
        let actual = marked_instances(&rt.core().instances, &rt.core().marks, 1);
        assert_instances_identical(
            &normalize_glyph_atlas_origin(&actual),
            &normalize_glyph_atlas_origin(&shifted),
            &format!("live_scale z={z} pill instances vs shifted 1x"),
        );
    }

    // 2. Static `scale(z)`: fresh runtimes at z = 1.0, 0.25, 2.0 must match identically.
    fn static_view(z: &f32, _: &mut Cx<f32>) -> El {
        el().key("world")
            .size(800.0, 600.0)
            .origin(0.0, 0.0)
            .scale(*z)
            .child(build_pill())
    }
    let mut rt_base = Runtime::new(1.0_f32, static_view, (800.0, 600.0), Env::new(true, 1.0));
    rt_base.track_marks = true;
    rt_base.frame(0.0);
    let base_drawn = rt_base.core().paint.drawn[idx_of(&rt_base, "pill")];
    let base_insts = marked_instances(&rt_base.core().instances, &rt_base.core().marks, 1);

    for z in [0.25_f32, 2.0_f32] {
        let mut rt_z = Runtime::new(z, static_view, (800.0, 600.0), Env::new(true, 1.0));
        rt_z.track_marks = true;
        rt_z.frame(0.0);
        let d = rt_z.core().paint.drawn[idx_of(&rt_z, "pill")];
        let exp_x = 200.0 * z;
        let exp_y = 80.0 * z;
        assert!(
            (d[0] - exp_x).abs() <= 1e-3
                && (d[1] - exp_y).abs() <= 1e-3
                && (d[2] - base_drawn[2]).abs() <= 1e-3
                && (d[3] - base_drawn[3]).abs() <= 1e-3,
            "static scale z={z}: drawn={d:?}",
        );
        let shifted = shift_instances(&base_insts, exp_x - 200.0, exp_y - 80.0);
        let actual = marked_instances(&rt_z.core().instances, &rt_z.core().marks, 1);
        assert_instances_identical(
            &normalize_glyph_atlas_origin(&actual),
            &normalize_glyph_atlas_origin(&shifted),
            &format!("static scale z={z} pill instances vs shifted 1x"),
        );
    }
}

#[test]
fn screen_box_zero_settle_pop_and_hit_testing_at_025x() {
    struct State {
        zoom: Live<f32>,
        clicks: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().key("world")
            .size(800.0, 600.0)
            .origin(0.0, 0.0)
            .live_scale(&s.zoom)
            .child(build_pill().on_press(|st: &mut State| st.clicks += 1))
    }

    let zoom = Live::new(1.0);
    let mut rt = Runtime::new(State { zoom: zoom.clone(), clicks: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    zoom.set(0.25);
    rt.frame(1.0 / 60.0);
    let first_frame = marked_instances(&rt.core().instances, &rt.core().marks, 1);
    assert!(!first_frame.is_empty());

    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let settled_frame = marked_instances(&rt.core().instances, &rt.core().marks, 1);
    assert_instances_identical(
        &settled_frame,
        &first_frame,
        "first frame after zoom.set(0.25) vs 60 frames later must have zero settle pop",
    );

    // Hit-test at 0.25x: 90% into drawn 1x box (past where a quarter-size pill would end) hits;
    // 1 pt past drawn right edge misses.
    let d = rt.core().paint.drawn[idx_of(&rt, "pill")];
    let hit_x = d[0] + d[2] * 0.9;
    let hit_y = d[1] + d[3] * 0.9;
    assert!(rt.contains("pill", hit_x, hit_y), "point ({hit_x}, {hit_y}) must hit 1x pill {d:?}");
    rt.pointer_move(hit_x, hit_y);
    rt.pointer_down(hit_x, hit_y);
    rt.pointer_up(hit_x, hit_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "press at 90% of drawn 1x pill must fire on_press");

    let miss_x = d[0] + d[2] + 1.0;
    let miss_y = d[1] + d[3] * 0.5;
    assert!(!rt.contains("pill", miss_x, miss_y), "point 1 pt past right edge must miss");
    rt.pointer_move(miss_x, miss_y);
    rt.pointer_down(miss_x, miss_y);
    rt.pointer_up(miss_x, miss_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "press 1 pt past drawn right edge must miss");
}

#[test]
fn screen_box_ancestor_el_cache_pan_reuse_and_zoom_reraster() {
    struct State {
        zoom: Live<f32>,
        pan: Live<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Place the pill near the world's bottom-right so at 0.25x its 1x box overhangs the
        // zoomed-out world rect, proving cache bounds expand to hold the 1x screen box.
        let pill = row()
            .key("pill")
            .padding(6.0)
            .gap(4.0)
            .items_center()
            .radius(9.0)
            .fill(PILL_BG)
            .border(1.0, Color::WHITE)
            .shadow(2.0, 6.0, Color::BLACK.alpha(0.35))
            .origin(0.0, 0.0)
            .screen_box(true)
            .pin(Some(140.0), Some(60.0), None, None)
            .child(el().size(6.0, 6.0).radius(3.0).fill(DOT_FG))
            .child(text("0:42").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE));
        let cached_world = el()
            .key("world")
            .size(160.0, 80.0)
            .fill(CARD_BG)
            .cache()
            .child(pill);
        let cam = el()
            .size(320.0, 200.0)
            .origin(0.0, 0.0)
            .live_offset(&s.pan)
            .live_scale(&s.zoom)
            .child(cached_world);
        el().size(320.0, 200.0).fill(BG).child(cam)
    }

    let zoom = Live::new(1.0);
    let pan = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new(State { zoom: zoom.clone(), pan: pan.clone() }, view, (320.0, 200.0), Env::new(true, 1.0));
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 320 * 200 * 4];

    let paint_frame = |rt: &mut Runtime<State>, painter: &mut CpuPainter, buf: &mut [u8]| {
        let core = rt.core();
        let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (320, 200), core.clear_color());
        let painted = painter.paint(&scene, &mut Target::new(buf, 320, 200)).expect("cpu paint");
        assert!(painted.dirty_tiles > 0 || !buf.is_empty());
        painter.sync_resident_caches(&mut rt.core_mut().text.atlas.resident_caches);
        painter.layer_cache_stats()
    };

    // Frame 1: initial raster at 1.0x.
    rt.frame(0.0);
    let s1 = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_eq!((s1.misses, s1.hits), (1, 0), "frame 1 initial raster");

    // Frame 2: pan at 1.0x => reuses cached raster.
    pan.set([12.0, 8.0]);
    rt.frame(1.0 / 60.0);
    let s2 = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_eq!((s2.misses, s2.hits), (1, 1), "pan at 1.0x must reuse cache");

    // Frame 3: zoom to 0.25x => re-rasterizes with cache bounds covering the pill's 1x box.
    zoom.set(0.25);
    rt.frame(1.0 / 60.0);
    let pill_d = rt.core().paint.drawn[idx_of(&rt, "pill")];
    let marker = rt
        .core()
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
        .expect("cache marker");
    assert!(
        marker.rect[0] <= pill_d[0] + 0.5
            && marker.rect[1] <= pill_d[1] + 0.5
            && marker.rect[0] + marker.rect[2] >= pill_d[0] + pill_d[2] - 0.5
            && marker.rect[1] + marker.rect[3] >= pill_d[1] + pill_d[3] - 0.5,
        "cache bounds {:?} must contain pill 1x box {pill_d:?}",
        marker.rect,
    );
    let s3 = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_eq!((s3.misses, s3.hits), (2, 1), "zoom to 0.25x must re-rasterize");

    // Frame 4: pan at 0.25x => reuses cached raster again.
    pan.set([24.0, 16.0]);
    rt.frame(1.0 / 60.0);
    let s4 = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_eq!((s4.misses, s4.hits), (2, 2), "pan at 0.25x must reuse cache");
}

#[test]
fn screen_box_spanning_caption_live_width_reflow() {
    struct State {
        zoom: Live<f32>,
        cap_w: Live<f32>,
    }
    const CAPTION: &str = "Composite labels stay crisp on screen while live width reflows every wrapped word cleanly along the card foot.";
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let caption = col()
            .key("caption")
            .screen_box(true)
            .origin(0.0, 1.0)
            .padding(6.0)
            .pin(Some(0.0), None, None, Some(0.0))
            .w(300.0)
            .live_width(&s.cap_w)
            .fill(PILL_BG)
            .child(
                text(CAPTION)
                    .key("cap_text")
                    .font(TextStyle::new(13.0, 400.0))
                    .w_full()
                    .wrap()
                    .color(Color::WHITE),
            );
        let card = el()
            .key("card")
            .size(300.0, 200.0)
            .fill(CARD_BG)
            .pin(Some(100.0), Some(100.0), None, None)
            .child(caption);
        el().key("world")
            .size(800.0, 600.0)
            .origin(0.0, 0.0)
            .live_scale(&s.zoom)
            .child(card)
    }

    let zoom = Live::new(1.0);
    let cap_w = Live::new(300.0);
    let mut rt = Runtime::new(
        State { zoom: zoom.clone(), cap_w: cap_w.clone() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );

    let mut line_counts = Vec::new();
    for z in [1.0_f32, 0.5_f32, 1.5_f32] {
        zoom.set(z);
        cap_w.set(300.0 * z);
        rt.frame(1.0 / 60.0);

        let card_d = rt.core().paint.drawn[idx_of(&rt, "card")];
        let cap_d = rt.core().paint.drawn[idx_of(&rt, "caption")];
        let txt_idx = idx_of(&rt, "cap_text");
        let txt_d = rt.core().paint.drawn[txt_idx];

        // Caption spans the card's drawn width along the card's bottom edge.
        assert!((cap_d[0] - card_d[0]).abs() <= 0.5, "z={z}: cap left {} vs card left {}", cap_d[0], card_d[0]);
        assert!((cap_d[2] - card_d[2]).abs() <= 0.5, "z={z}: cap width {} vs card width {}", cap_d[2], card_d[2]);
        assert!(
            ((cap_d[1] + cap_d[3]) - (card_d[1] + card_d[3])).abs() <= 0.5,
            "z={z}: cap bottom {} vs card bottom {}",
            cap_d[1] + cap_d[3],
            card_d[1] + card_d[3],
        );
        // Padding draws at 6 pt in screen units on all sides.
        assert!((txt_d[0] - cap_d[0] - 6.0).abs() <= 0.5, "z={z}: left pad");
        assert!((txt_d[1] - cap_d[1] - 6.0).abs() <= 0.5, "z={z}: top pad");
        assert!(((cap_d[0] + cap_d[2]) - (txt_d[0] + txt_d[2]) - 6.0).abs() <= 0.5, "z={z}: right pad");
        assert!(((cap_d[1] + cap_d[3]) - (txt_d[1] + txt_d[3]) - 6.0).abs() <= 0.5, "z={z}: bottom pad");
        assert_eq!(rt.core().paint.drawn_scale_at(txt_idx), 1.0, "z={z}: caption text stays 1x");

        let lines = rt.core().tree.nodes[txt_idx]
            .text_layout()
            .and_then(crate::text::TextLayout::single)
            .expect("wrapped text layout")
            .len();
        line_counts.push(lines);
    }

    let [lines_10, lines_05, lines_15] = [line_counts[0], line_counts[1], line_counts[2]];
    assert!(lines_10 >= 2, "expected multi-line caption at 1.0x, got {lines_10}");
    assert!(lines_05 > lines_10, "at 0.5x measure caption must wrap to more lines ({lines_05} vs {lines_10})");
    assert!(lines_15 < lines_10, "at 1.5x measure caption must wrap to fewer lines ({lines_15} vs {lines_10})");
}

#[test]
fn screen_box_own_scale_hover_scale_and_nesting() {
    // 1. Own hover_scale(1.1) on a screen_box under scale(0.5), plus a screen_box inside a card
    //    with hover_scale(1.2), plus nested screen_box(true) and non-inheritance.
    struct State {
        hover_clicks: usize,
        inner_clicks: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().size(600.0, 400.0)
            .origin(0.0, 0.0)
            .scale(0.5)
            .child(
                // Screen box with its own hover_scale(1.1).
                el().key("hover_box")
                    .size(80.0, 30.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .hover_scale(1.1)
                    .fill(PILL_BG)
                    .pin(Some(40.0), Some(40.0), None, None)
                    .on_press(|st: &mut State| st.hover_clicks += 1),
            )
            .child(
                // Card with hover_scale(1.2) containing a screen_box child that stays 1x.
                el().key("hover_card")
                    .size(200.0, 120.0)
                    .origin(0.0, 0.0)
                    .hover_scale(1.2)
                    .fill(CARD_BG)
                    .pin(Some(300.0), Some(40.0), None, None)
                    .child(
                        el().key("card_pill")
                            .size(60.0, 24.0)
                            .origin(0.0, 0.0)
                            .screen_box(true)
                            .fill(DOT_FG)
                            .pin(Some(10.0), Some(10.0), None, None)
                            .on_press(|st: &mut State| st.inner_clicks += 1),
                    ),
            )
            .child(
                // Nested screen_box(true) inside screen_box(true) under scale(0.5) => both 1x.
                el().key("outer_1x")
                    .size(120.0, 60.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .fill(PILL_BG)
                    .pin(Some(40.0), Some(240.0), None, None)
                    .child(
                        el().key("nested_1x")
                            .size(40.0, 20.0)
                            .origin(0.0, 0.0)
                            .screen_box(true)
                            .fill(DOT_FG)
                            .pin(Some(10.0), Some(10.0), None, None),
                    ),
            )
            .child(
                // Outer screen_box with own scale(1.5): ordinary child inherits 1.5x, while nested
                // screen_box cancels it back to 1x (proving screen_box is not inherited).
                el().key("outer_scaled")
                    .size(100.0, 50.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .scale(1.5)
                    .fill(PILL_BG)
                    .pin(Some(320.0), Some(240.0), None, None)
                    .child(el().key("ordinary_child").size(20.0, 10.0).pin(Some(0.0), Some(0.0), None, None))
                    .child(
                        el().key("nested_cancel")
                            .size(20.0, 10.0)
                            .origin(0.0, 0.0)
                            .screen_box(true)
                            .pin(Some(30.0), Some(0.0), None, None),
                    ),
            )
    }

    let mut rt = Runtime::new(State { hover_clicks: 0, inner_clicks: 0 }, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Resting hover_box is 80x30 at (20, 20).
    let rest_hb = rt.core().paint.drawn[idx_of(&rt, "hover_box")];
    assert!((rest_hb[0] - 20.0).abs() <= 0.5 && (rest_hb[1] - 20.0).abs() <= 0.5);
    assert!((rest_hb[2] - 80.0).abs() <= 0.5 && (rest_hb[3] - 30.0).abs() <= 0.5);

    // Hover over hover_box and let its hover_scale(1.1) spring settle.
    rt.pointer_move(rest_hb[0] + 40.0, rest_hb[1] + 15.0);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let hov_hb = rt.core().paint.drawn[idx_of(&rt, "hover_box")];
    assert!(
        (hov_hb[2] - 88.0).abs() <= 0.5 && (hov_hb[3] - 33.0).abs() <= 0.5,
        "hovered screen_box must grow to 1.1x of 1x size (88x33), got {hov_hb:?}",
    );
    assert!((rt.core().paint.drawn_scale_at(idx_of(&rt, "hover_box")) - 1.1).abs() <= 0.01);
    rt.pointer_down(rest_hb[0] + 70.0, rest_hb[1] + 15.0);
    rt.pointer_up(rest_hb[0] + 70.0, rest_hb[1] + 15.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover_clicks, 1);

    // Hover over hover_card: card grows to 1.2x (from 100x60 to 120x72), while card_pill stays 60x24.
    let card_rest = rt.core().paint.drawn[idx_of(&rt, "hover_card")];
    rt.pointer_move(card_rest[0] + 50.0, card_rest[1] + 40.0);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let card_hov = rt.core().paint.drawn[idx_of(&rt, "hover_card")];
    let pill_hov = rt.core().paint.drawn[idx_of(&rt, "card_pill")];
    assert!((card_hov[2] - 120.0).abs() <= 0.5, "hover_card must scale to 1.2x: {card_hov:?}");
    assert!(
        (pill_hov[2] - 60.0).abs() <= 0.5 && (pill_hov[3] - 24.0).abs() <= 0.5,
        "screen_box inside hovered card must stay 1x (60x24): {pill_hov:?}",
    );
    // Click near the right edge of card_pill (past 60/1.2 = 50 pt): must hit without being shrunk
    // by the ancestor card's hover_scale(1.2).
    let px = pill_hov[0] + 55.0;
    let py = pill_hov[1] + 12.0;
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner_clicks, 1, "hit-testing inside hover_scale ancestor must not shrink screen_box");

    // Nested screen_box under scale(0.5): both 1x.
    let o1 = rt.core().paint.drawn[idx_of(&rt, "outer_1x")];
    let n1 = rt.core().paint.drawn[idx_of(&rt, "nested_1x")];
    assert!((o1[2] - 120.0).abs() <= 0.5 && (o1[3] - 60.0).abs() <= 0.5, "outer_1x={o1:?}");
    assert!((n1[2] - 40.0).abs() <= 0.5 && (n1[3] - 20.0).abs() <= 0.5, "nested_1x={n1:?}");

    // Non-inheritance + nested cancellation under outer screen_box.scale(1.5).
    let os = rt.core().paint.drawn[idx_of(&rt, "outer_scaled")];
    let oc = rt.core().paint.drawn[idx_of(&rt, "ordinary_child")];
    let nc = rt.core().paint.drawn[idx_of(&rt, "nested_cancel")];
    assert!((os[2] - 150.0).abs() <= 0.5 && (os[3] - 75.0).abs() <= 0.5, "outer_scaled={os:?}");
    assert!((oc[2] - 30.0).abs() <= 0.5 && (oc[3] - 15.0).abs() <= 0.5, "ordinary_child={oc:?}");
    assert!((nc[2] - 20.0).abs() <= 0.5 && (nc[3] - 10.0).abs() <= 0.5, "nested_cancel={nc:?}");
}

#[test]
fn screen_box_preserves_screen_text_strokes_flights_scaled_paint_and_keep() {
    // 1. Coexistence with ScaleMode::ScreenUnits (non_scaling_strokes + screen_text), plus
    //    paint_at_scale(3.0) and paint_subtree_at_scale("pill", 3.0).
    fn combo_view(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let stroke = Shape::new().line([0.0, 4.0], [80.0, 4.0], 2.0, LineCap::Butt, Color::WHITE);
        el().size(400.0, 300.0)
            .origin(0.0, 0.0)
            .live_scale(z)
            .scale_mode(ScaleMode::ScreenUnits)
            .child(el().key("stroke").size(80.0, 10.0).shape(stroke).pin(Some(10.0), Some(10.0), None, None).mark(2))
            .child(text("Label").key("lbl").font(TextStyle::new(14.0, 400.0)).pin(Some(10.0), Some(40.0), None, None))
            .child(build_pill())
    }
    let zoom = Live::new(0.5);
    let mut rt = Runtime::new(zoom.clone(), combo_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);

    // Stroke stays 2 pt; screen_text stays 1x; screen_box pill stays 1x.
    let seg = marked_instances(&rt.core().instances, &rt.core().marks, 2)
        .into_iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Segment))
        .expect("non-scaling stroke");
    assert!((seg.params[0] * 2.0 - 2.0).abs() <= 1e-4, "non_scaling_strokes width drifted");
    assert_eq!(rt.core().paint.drawn_scale_at(idx_of(&rt, "lbl")), 1.0);
    assert_eq!(rt.core().paint.drawn_scale_at(idx_of(&rt, "pill")), 1.0);

    // Scaled paint pass (3x): screen_box pill draws at 3x native points (not 0.5 * 3x).
    let scaled = rt.paint_at_scale(3.0).expect("3x scaled paint");
    let pill_1x_w = rt.core().paint.drawn[idx_of(&rt, "pill")][2];
    let pill_3x_rect = marked_instances(&scaled.instances, &scaled.marks, 1)
        .into_iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.border[3] > 0.5)
        .expect("3x pill border box");
    assert!(
        (pill_3x_rect.rect[2] - pill_1x_w * 3.0).abs() <= 1.5,
        "3x scaled pill width {} expected ~{}",
        pill_3x_rect.rect[2],
        pill_1x_w * 3.0,
    );
    let sub = rt.paint_subtree_at_scale("pill", 3.0).expect("3x pill subtree");
    assert!(
        (sub.size.0 as f32 - pill_1x_w * 3.0).abs() <= 20.0 && sub.size.0 as f32 >= pill_1x_w * 3.0 - 2.0,
        "3x pill subtree width {} must hold 3x pill {}",
        sub.size.0,
        pill_1x_w * 3.0,
    );

    // Zero scale collapses screen_box cleanly without panics or stray size.
    zoom.set(0.0);
    rt.frame(1.0 / 60.0);
    let zero_d = rt.core().paint.drawn[idx_of(&rt, "pill")];
    assert_eq!((zero_d[2], zero_d[3]), (0.0, 0.0), "zero scale must collapse screen_box");

    // 2. Flight of a screen_box draws scaled mid-flight, matching a flight of screen_text.
    fn flight_view(moved: &bool, _: &mut Cx<bool>) -> El {
        let make_chip = |key: &str| {
            el().key(key)
                .matched("fly_box")
                .size(60.0, 24.0)
                .origin(0.0, 0.0)
                .screen_box(true)
                .fill(PILL_BG)
        };
        let make_lbl = |key: &str| {
            text("Fly")
                .key(key)
                .matched("fly_text")
                .size(60.0, 24.0)
                .origin(0.0, 0.0)
                .screen_text(true)
        };
        let mut world = el().size(400.0, 300.0).origin(0.0, 0.0).scale(0.5);
        if !*moved {
            world = world
                .child(make_chip("chip_a").pin(Some(20.0), Some(20.0), None, None))
                .child(make_lbl("lbl_a").pin(Some(20.0), Some(80.0), None, None));
        } else {
            world = world
                .child(make_chip("chip_b").pin(Some(240.0), Some(20.0), None, None))
                .child(make_lbl("lbl_b").pin(Some(240.0), Some(80.0), None, None));
        }
        world
    }
    let mut rt_fly = Runtime::new(false, flight_view, (400.0, 300.0), Env::new(true, 1.0));
    rt_fly.frame(0.0);
    rt_fly.update(|moved, _| *moved = true);
    rt_fly.frame(1.0 / 60.0);
    rt_fly.frame(4.0 / 60.0);
    let chip_idx = idx_of(&rt_fly, "chip_b");
    let lbl_idx = idx_of(&rt_fly, "lbl_b");
    let fly_box_scale = rt_fly.core().paint.inh_mod_of(&rt_fly.core().paint.inh_scratch[chip_idx]).scale;
    let fly_text_scale = rt_fly.core().paint.inh_mod_of(&rt_fly.core().paint.inh_scratch[lbl_idx]).scale;
    let fly_box_w_scale = rt_fly.core().paint.drawn[chip_idx][2] / 60.0;
    let fly_text_w_scale = rt_fly.core().paint.drawn[lbl_idx][2] / 60.0;
    assert!(
        (fly_box_scale - fly_text_scale).abs() <= 1e-4
            && (fly_box_w_scale - fly_text_w_scale).abs() <= 1e-4
            && fly_box_scale < 0.99
            && fly_box_w_scale < 0.99,
        "mid-flight screen_box ({fly_box_scale}/{fly_box_w_scale}) must draw scaled like screen_text ({fly_text_scale}/{fly_text_w_scale})",
    );

    // 3. Paint-keep toggle (screen_box false <-> true) matches a fresh runtime bit-for-bit.
    struct ToggleState {
        on: bool,
        zoom: Live<f32>,
    }
    fn toggle_view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        el().size(300.0, 200.0)
            .origin(0.0, 0.0)
            .live_scale(&s.zoom)
            .child(
                row()
                    .key("box")
                    .padding(4.0)
                    .fill(PILL_BG)
                    .origin(0.0, 0.0)
                    .screen_box(s.on)
                    .pin(Some(80.0), Some(40.0), None, None)
                    .child(text("Toggle").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE)),
            )
    }
    let tz = Live::new(0.5);
    let mut rt_tog = Runtime::new(ToggleState { on: false, zoom: tz }, toggle_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_tog.frame(0.0);
    for on in [true, false, true] {
        rt_tog.state.on = on;
        rt_tog.core_mut().commit.dirty = true;
        rt_tog.frame(0.25);
        rt_tog.frame(0.25);
        let mut fresh = Runtime::new(
            ToggleState { on, zoom: Live::new(0.5) },
            toggle_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        fresh.frame(0.0);
        fresh.frame(0.25);
        assert_instances_identical(
            &normalize_glyph_atlas_origin(&rt_tog.core().instances),
            &normalize_glyph_atlas_origin(&fresh.core().instances),
            &format!("toggled screen_box={on} vs fresh runtime"),
        );
    }

    // 4. Descendant screen_box(true) blocks GPU presence-scale affine layer hoisting.
    let mut rt_pres = Runtime::new(
        false,
        |open: &bool, _: &mut Cx<bool>| {
            let mut root = col().key("root").size(240.0, 180.0);
            if *open {
                let tr = Transition::opacity()
                    .combined(Transition::scale(0.85))
                    .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0)));
                root = root.child(
                    col().key("panel").size(200.0, 120.0).fill(CARD_BG).transition(tr).child(
                        row().padding(4.0).screen_box(true).child(text("Pinned").color(Color::WHITE)),
                    ),
                );
            }
            root
        },
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt_pres.frame(0.0);
    rt_pres.update(|open, _| *open = true);
    rt_pres.frame(1.0 / 60.0);
    rt_pres.frame(2.0 / 60.0);
    assert!(
        rt_pres.core().instances.iter().all(|q| !q.is_affine_layer()),
        "subtree with screen_box(true) descendant must not hoist presence scale onto GPU affine layer",
    );
}