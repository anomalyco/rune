//! Byte-for-byte pixel parity tests for spatial-aware scroll tile-shifting.

use rune_image::pixels::ImageAtlas;
use rune_paint::{Instance, KIND_RECT, NO_CLIP, SpatialNode, pack_clip_radii, pack_fade};
use rune_text::Atlas;

use crate::{CpuPainter, Scene, Target};

const CLEAR: [f32; 4] = [0.06, 0.08, 0.12, 1.0];

fn rect(bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4], fade: [u32; 4], radii: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade,
    }
}

fn node(clip: [f32; 4], offset: [f32; 2], opacity: f32, width: [f32; 4], radii: [f32; 4], parent: u16) -> SpatialNode {
    let mut fade = pack_fade(width, clip, clip);
    if radii != [0.0; 4] {
        fade[3] = pack_clip_radii(clip, radii);
    }
    SpatialNode {
        offset,
        opacity,
        meta: u32::from(parent) << 8,
        clip,
        fade,
    }
}

fn sidebar_instances(sidebar_tint: [f32; 4]) -> Vec<Instance> {
    let mut out = Vec::new();
    for row in 0..6u32 {
        let y = row as f32 * 32.0;
        out.push(rect([6.0, y + 5.0, 52.0, 9.0], sidebar_tint, NO_CLIP, [0; 4], [0.0; 4]));
        out.push(rect([10.0, y + 18.0, 26.0, 10.0], [0.2, 0.6 + row as f32 * 0.04, 0.85, 1.0], NO_CLIP, [0; 4], [4.0; 4]));
    }
    out
}

fn scroll_content(scroll_y: f32) -> Vec<Instance> {
    let first = ((scroll_y + 4.0) / 32.0).floor().max(0.0) as i32;
    let mut out = Vec::new();
    for r in first..first + 8 {
        let local_y = r as f32 * 32.0 + 6.0;
        let hue = (r as f32 * 0.047).fract();
        out.push(rect([72.0, local_y, 108.0, 24.0], [0.25 + hue * 0.6, 0.35, 0.85 - hue * 0.4, 1.0], NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(1));
        out.push(rect([188.0, local_y + 3.0, 70.0, 18.0], [0.85 - hue * 0.5, 0.2 + hue * 0.5, 0.3, 0.9], NO_CLIP, [0; 4], [6.0, 3.0, 6.0, 3.0]).with_spatial_id(1));
    }
    out
}

fn header_instances() -> Vec<Instance> {
    vec![
        rect([66.0, 0.0, 252.0, 34.0], [0.92, 0.88, 0.2, 0.92], NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(2),
        rect([80.0, 7.0, 60.0, 16.0], [0.1, 0.25, 0.7, 1.0], NO_CLIP, [0; 4], [5.0; 4]).with_spatial_id(2),
    ]
}

fn build_scene_instances(scroll_y: f32, sidebar_tint: [f32; 4]) -> Vec<Instance> {
    let mut out = sidebar_instances(sidebar_tint);
    out.extend(scroll_content(scroll_y));
    out.extend(header_instances());
    out
}

fn build_nodes(scroll_y: f32, fade: [f32; 4]) -> Vec<SpatialNode> {
    vec![
        SpatialNode::IDENTITY,
        node([64.0, 0.0, 320.0, 192.0], [0.0, -scroll_y], 1.0, fade, [0.0; 4], 0),
        node([64.0, 0.0, 320.0, 36.0], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 0),
    ]
}

fn fresh_paint(insts: &[Instance], nodes: &[SpatialNode]) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (320u32, 192u32);
    let sc = Scene::new(insts, &atlas, &images, size, CLEAR).spatial_nodes(nodes);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&sc, &mut Target::new(&mut out, size.0, size.1)).expect("fresh spatial paint");
    out
}

fn assert_rects_cover_changes(before: &[u8], after: &[u8], size: (u32, u32), rects: &[[u32; 4]], label: &str) {
    let (w, h) = size;
    assert!(rects.iter().all(|&[x0, y0, x1, y1]| x0 <= x1 && x1 <= w && y0 <= y1 && y1 <= h), "{label}: rect bounds");
    for y in 0..h {
        for x in 0..w {
            let off = (y as usize * w as usize + x as usize) * 4;
            if before[off..off + 4] != after[off..off + 4] {
                let inside = rects.iter().any(|&[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1);
                assert!(inside, "{label}: changed pixel ({x},{y}) outside damage rects {rects:?}");
            }
        }
    }
}

#[test]
fn spatial_incremental_scroll_matches_fresh_paint_and_keeps_stationary_tiles_clean() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (320u32, 192u32);
    let stride = size.0 as usize * 4;
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; stride * size.1 as usize];

    let paint_frame = |painter: &mut CpuPainter, buf: &mut [u8], scroll_y: f32, tint: [f32; 4], fade: [f32; 4], label: &str| -> Vec<[u32; 4]> {
        let nodes = build_nodes(scroll_y, fade);
        let insts = build_scene_instances(scroll_y, tint);
        let sc = Scene::new(&insts, &atlas, &images, size, CLEAR).spatial_nodes(&nodes);
        let before = buf.to_vec();
        let painted = painter.paint(&sc, &mut Target::new(buf, size.0, size.1)).expect("incremental spatial paint");
        let want = fresh_paint(&insts, &nodes);
        assert_eq!(buf, want, "{label}: drifted from fresh paint");
        assert_rects_cover_changes(&before, buf, size, &painted.rects, label);
        painted.rects.clone()
    };

    // Frame 0: initial full paint.
    let rects0 = paint_frame(&mut painter, &mut buf, 0.0, [0.85, 0.2, 0.2, 1.0], [0.0; 4], "frame0");
    assert!(!rects0.is_empty());

    // Frame 1: integer virtual-row scroll by 32 px (content moves up 32, dy = -32). The scroll
    // plan must fire, reuse shifted interior tiles, repaint boundary/header tiles only, and
    // never dirty the stationary sidebar column (x < 64).
    let nodes1 = build_nodes(32.0, [0.0; 4]);
    let insts1 = build_scene_instances(32.0, [0.85, 0.2, 0.2, 1.0]);
    let sc1 = Scene::new(&insts1, &atlas, &images, size, CLEAR).spatial_nodes(&nodes1);
    let before1 = buf.clone();
    let p1 = painter.paint(&sc1, &mut Target::new(&mut buf, size.0, size.1)).expect("scroll frame 1");
    assert_eq!(buf, fresh_paint(&insts1, &nodes1), "frame1 parity");
    assert_rects_cover_changes(&before1, &buf, size, &p1.rects, "frame1");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((0, -32)), "integer spatial scroll must trigger a scroll shift");
    assert!(p1.dirty_tiles < p1.tiles / 2, "scroll shift should skip interior tiles (dirty={} / {})", p1.dirty_tiles, p1.tiles);
    assert!(p1.rects.iter().all(|r| r[0] >= 64), "stationary sidebar tiles must stay clean: {:?}", p1.rects);
    let plan1 = painter.upload_plan_for(&p1, size, stride);
    assert!(plan1.blit.is_some(), "scroll shift must expose a validated self-blit");

    // Frame 2: fractional node offset delta (1.5 px) disables the shift; only viewport tiles
    // repaint, sidebar stays clean, and the buffer still matches a fresh paint byte for byte.
    let frac_y = 33.5f32;
    let nodes2 = build_nodes(frac_y, [0.0; 4]);
    let insts2 = build_scene_instances(frac_y, [0.85, 0.2, 0.2, 1.0]);
    let sc2 = Scene::new(&insts2, &atlas, &images, size, CLEAR).spatial_nodes(&nodes2);
    let before2 = buf.clone();
    let p2 = painter.paint(&sc2, &mut Target::new(&mut buf, size.0, size.1)).expect("fractional frame");
    assert_eq!(buf, fresh_paint(&insts2, &nodes2), "fractional parity");
    assert_rects_cover_changes(&before2, &buf, size, &p2.rects, "frame2");
    assert!(p2.scrolled.is_none(), "fractional spatial delta must not scroll-shift");
    assert!(p2.rects.iter().all(|r| r[0] >= 64), "fractional repaint must keep sidebar clean: {:?}", p2.rects);
    assert!(p2.dirty_tiles < p2.tiles, "sidebar tiles must stay clean");

    // Frame 3: stationary frame, only a sidebar recolour (spatial nodes byte-identical) ->
    // localized patch runs with active spatial nodes and only sidebar tiles are dirty.
    let nodes3 = build_nodes(frac_y, [0.0; 4]);
    let insts3 = build_scene_instances(frac_y, [0.2, 0.8, 0.7, 1.0]);
    let sc3 = Scene::new(&insts3, &atlas, &images, size, CLEAR).spatial_nodes(&nodes3);
    let before3 = buf.clone();
    let p3 = painter.paint(&sc3, &mut Target::new(&mut buf, size.0, size.1)).expect("sidebar recolour frame");
    assert_eq!(buf, fresh_paint(&insts3, &nodes3), "sidebar recolour parity");
    assert_rects_cover_changes(&before3, &buf, size, &p3.rects, "frame3");
    assert!(p3.rects.iter().all(|r| r[2] <= 64), "only sidebar tiles should dirty: {:?}", p3.rects);

    // Frame 4: fade width change alongside a spatial offset change, then Frame 5 integer scroll
    // with that fade active. Fade changes conservatively disable the shift (no stale pixels),
    // while the steady faded viewport still shifts cleanly on integer deltas.
    let nodes4 = build_nodes(64.5, [0.0, 18.0, 0.0, 14.0]);
    let insts4 = build_scene_instances(64.5, [0.2, 0.8, 0.7, 1.0]);
    let sc4 = Scene::new(&insts4, &atlas, &images, size, CLEAR).spatial_nodes(&nodes4);
    let before4 = buf.clone();
    let p4 = painter.paint(&sc4, &mut Target::new(&mut buf, size.0, size.1)).expect("fade change frame");
    assert_eq!(buf, fresh_paint(&insts4, &nodes4), "fade change parity");
    assert_rects_cover_changes(&before4, &buf, size, &p4.rects, "frame4");
    assert!(p4.scrolled.is_none(), "spatial fade change must conservatively disable scroll shift");
    assert!(p4.rects.iter().all(|r| r[0] >= 64), "fade frame must keep sidebar clean: {:?}", p4.rects);

    let fade = [0.0, 18.0, 0.0, 14.0];
    let nodes5 = build_nodes(80.5, fade);
    let insts5 = build_scene_instances(80.5, [0.2, 0.8, 0.7, 1.0]);
    let sc5 = Scene::new(&insts5, &atlas, &images, size, CLEAR).spatial_nodes(&nodes5);
    let before5 = buf.clone();
    let p5 = painter.paint(&sc5, &mut Target::new(&mut buf, size.0, size.1)).expect("faded integer scroll");
    assert_eq!(buf, fresh_paint(&insts5, &nodes5), "faded scroll parity");
    assert_rects_cover_changes(&before5, &buf, size, &p5.rects, "frame5");
    assert_eq!(p5.scrolled.map(|(_, d)| d), Some((0, -16)), "steady faded viewport should shift on integer delta");
    assert!(p5.rects.iter().all(|r| r[0] >= 64), "faded scroll must keep sidebar clean: {:?}", p5.rects);

    // Frame 6: reverse integer scroll (content moves back down 32 px -> dy = +32).
    let nodes6 = build_nodes(48.5, fade);
    let insts6 = build_scene_instances(48.5, [0.2, 0.8, 0.7, 1.0]);
    let sc6 = Scene::new(&insts6, &atlas, &images, size, CLEAR).spatial_nodes(&nodes6);
    let before6 = buf.clone();
    let p6 = painter.paint(&sc6, &mut Target::new(&mut buf, size.0, size.1)).expect("reverse scroll");
    assert_eq!(buf, fresh_paint(&insts6, &nodes6), "reverse scroll parity");
    assert_rects_cover_changes(&before6, &buf, size, &p6.rects, "frame6");
    assert_eq!(p6.scrolled.map(|(_, d)| d), Some((0, 32)), "reverse integer scroll must shift");
    assert!(p6.rects.iter().all(|r| r[0] >= 64), "reverse scroll must keep sidebar clean: {:?}", p6.rects);
}
