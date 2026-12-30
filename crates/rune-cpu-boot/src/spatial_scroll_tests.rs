//! Byte-for-byte pixel parity tests for spatial-aware scroll tile-shifting.

use rune_image::pixels::ImageAtlas;
use rune_paint::{Instance, KIND_RECT, NO_CLIP, SpatialNode, pack_clip_radii, pack_fade};
use rune_text::Atlas;

use crate::{CpuPainter, Painted, Scene, Target};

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

fn fresh_paint_sized(insts: &[Instance], nodes: &[SpatialNode], size: (u32, u32)) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let sc = Scene::new(insts, &atlas, &images, size, CLEAR).spatial_nodes(nodes);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&sc, &mut Target::new(&mut out, size.0, size.1)).expect("fresh spatial paint");
    out
}

fn fresh_paint(insts: &[Instance], nodes: &[SpatialNode]) -> Vec<u8> {
    fresh_paint_sized(insts, nodes, (320, 192))
}

fn paint_step(
    painter: &mut CpuPainter,
    buf: &mut [u8],
    insts: &[Instance],
    nodes: &[SpatialNode],
    size: (u32, u32),
    label: &str,
) -> Painted {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let sc = Scene::new(insts, &atlas, &images, size, CLEAR).spatial_nodes(nodes);
    let before = buf.to_vec();
    let painted = painter.paint(&sc, &mut Target::new(buf, size.0, size.1)).expect("spatial scroll paint");
    assert_eq!(buf, fresh_paint_sized(insts, nodes, size), "{label}: drifted from fresh paint");
    assert_rects_cover_changes(&before, buf, size, &painted.rects, label);
    painted
}

fn grid_rects(x0: f32, y0: f32, cols: usize, rows: usize, cw: f32, ch: f32, sid: u16) -> Vec<Instance> {
    let mut out = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        for c in 0..cols {
            let hue = ((r * 29 + c * 43 + 7) % 23) as f32 / 23.0;
            out.push(
                rect(
                    [x0 + c as f32 * cw, y0 + r as f32 * ch, cw - 4.0, ch - 4.0],
                    [0.15 + hue * 0.7, 0.25 + (1.0 - hue) * 0.4, 0.65 - hue * 0.35, 1.0],
                    NO_CLIP,
                    [0; 4],
                    [3.0; 4],
                )
                .with_spatial_id(sid),
            );
        }
    }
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

fn scroll_nodes(offset: [f32; 2], clip: [f32; 4], fade: [f32; 4], meta: u32) -> Vec<SpatialNode> {
    let mut scroll = node(clip, offset, 1.0, fade, [0.0; 4], 0);
    scroll.meta |= meta;
    vec![
        SpatialNode::IDENTITY,
        scroll,
        node([64.0, 0.0, 320.0, 36.0], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 0),
    ]
}

#[test]
fn spatial_scroll_moving_clip_horizontal_and_2d_parity() {
    let size = (320u32, 192u32);
    let tint = [0.85, 0.2, 0.2, 1.0];
    let insts = build_scene_instances(0.0, tint);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];

    let n0 = scroll_nodes([0.0, 0.0], [80.0, 16.0, 304.0, 184.0], [0.0; 4], 0);
    paint_step(&mut painter, &mut buf, &insts, &n0, size, "moving clip frame0");

    // Moving integral clip + horizontal offset by +16.
    let n1 = scroll_nodes([16.0, 0.0], [96.0, 16.0, 320.0, 184.0], [0.0; 4], 0);
    let p1 = paint_step(&mut painter, &mut buf, &insts, &n1, size, "moving clip horizontal");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((16, 0)), "horizontal scroll with moving clip must shift");

    // Moving integral clip + 2D offset by (-16, -16).
    let n2 = scroll_nodes([0.0, -16.0], [80.0, 0.0, 304.0, 168.0], [0.0; 4], 0);
    let p2 = paint_step(&mut painter, &mut buf, &insts, &n2, size, "moving clip 2d");
    assert_eq!(p2.scrolled.map(|(_, d)| d), Some((-16, -16)), "2D scroll with moving clip must shift");
}

#[test]
fn spatial_scroll_four_hop_chain_parity() {
    let size = (320u32, 192u32);
    let tint = [0.85, 0.2, 0.2, 1.0];
    let build = |scroll_y: f32| {
        let clip = [64.0, 0.0, 320.0, 192.0];
        let nodes = vec![
            SpatialNode::IDENTITY,
            node(clip, [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 0),
            node(clip, [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 1),
            node(clip, [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 2),
            node(clip, [0.0, -scroll_y], 1.0, [0.0; 4], [0.0; 4], 3),
            node([64.0, 0.0, 320.0, 36.0], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 0),
        ];
        let mut insts = sidebar_instances(tint);
        insts.extend(scroll_content(scroll_y).into_iter().map(|i| i.with_spatial_id(4)));
        insts.extend(header_instances().into_iter().map(|i| i.with_spatial_id(5)));
        (insts, nodes)
    };
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let (i0, n0) = build(0.0);
    paint_step(&mut painter, &mut buf, &i0, &n0, size, "4-hop frame0");
    let (i1, n1) = build(32.0);
    let p1 = paint_step(&mut painter, &mut buf, &i1, &n1, size, "4-hop frame1");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((0, -32)), "4-hop spatial chain should still shift");
}

#[test]
fn spatial_scroll_static_clip_cutting_tile_edges_parity() {
    let size = (320u32, 192u32);
    let tint = [0.85, 0.2, 0.2, 1.0];
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let clip = [64.0, 9.0, 313.0, 183.0];
    let build = |scroll_y: f32| {
        let insts = build_scene_instances(scroll_y, tint);
        let nodes = scroll_nodes([0.0, -scroll_y], clip, [0.0; 4], 0);
        (insts, nodes)
    };
    let (i0, n0) = build(0.0);
    paint_step(&mut painter, &mut buf, &i0, &n0, size, "static cut clip frame0");
    let (i1, n1) = build(32.0);
    let p1 = paint_step(&mut painter, &mut buf, &i1, &n1, size, "static cut clip frame1");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((0, -32)), "interior tiles should still shift under a static clip");
    assert!(p1.rects.iter().any(|r| r[2] > 256), "clip-cut right tile column must repaint: {:?}", p1.rects);
    assert!(p1.rects.iter().all(|r| r[0] >= 64), "sidebar must stay clean: {:?}", p1.rects);
}

#[test]
fn spatial_scroll_fractional_offset_integer_delta_parity() {
    let size = (320u32, 192u32);
    let tint = [0.85, 0.2, 0.2, 1.0];
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let build = |scroll_y: f32| {
        let insts = build_scene_instances(scroll_y, tint);
        let nodes = scroll_nodes([0.5, -scroll_y - 2.25], [64.0, 0.0, 320.0, 192.0], [0.0; 4], 0);
        (insts, nodes)
    };
    let (i0, n0) = build(4.0);
    paint_step(&mut painter, &mut buf, &i0, &n0, size, "fractional offset frame0");
    let (i1, n1) = build(20.0);
    let p1 = paint_step(&mut painter, &mut buf, &i1, &n1, size, "fractional offset frame1");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((0, -16)), "fractional offset with integer delta should shift");
}

#[test]
fn spatial_scroll_meta_flag_change_rejects_shift() {
    let size = (320u32, 192u32);
    let tint = [0.85, 0.2, 0.2, 1.0];
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let insts0 = build_scene_instances(0.0, tint);
    let n0 = scroll_nodes([0.0, 0.0], [64.0, 0.0, 320.0, 192.0], [0.0; 4], 0);
    paint_step(&mut painter, &mut buf, &insts0, &n0, size, "meta frame0");
    let insts1 = build_scene_instances(32.0, tint);
    let n1 = scroll_nodes([0.0, -32.0], [64.0, 0.0, 320.0, 192.0], [0.0; 4], 1);
    let p1 = paint_step(&mut painter, &mut buf, &insts1, &n1, size, "meta flag change");
    assert!(p1.scrolled.is_none(), "meta low-bit mismatch must conservatively reject scroll shift");
    assert!(p1.dirty_tiles > 0);
}

#[test]
fn spatial_scroll_sid_mismatch_and_out_of_range_sid_parity() {
    let size = (384u32, 192u32);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    // Voters occupy cols 1..3 (x 64..256) across all tile rows; the special instance lives in
    // the isolated col-4 tile column so any damage reaching x > 256 proves it was rejected cleanly.
    let mut insts = grid_rects(68.0, 4.0, 3, 8, 62.0, 24.0, 1);
    let special = rect([282.0, 140.0, 24.0, 12.0], [0.9, 0.3, 0.4, 1.0], NO_CLIP, [0; 4], [2.0; 4]);
    insts.push(special);
    let build_nodes = |scroll_y: f32| {
        vec![
            SpatialNode::IDENTITY,
            node([64.0, 0.0, 256.0, 192.0], [0.0, -scroll_y], 1.0, [0.0; 4], [0.0; 4], 0),
            node([64.0, 0.0, 256.0, 192.0], [0.0, -scroll_y], 1.0, [0.0; 4], [0.0; 4], 0),
        ]
    };
    let n0 = build_nodes(0.0);
    paint_step(&mut painter, &mut buf, &insts, &n0, size, "sid mismatch frame0");

    // Change only the special instance's sid from 1 to 2 (nodes identical geometry).
    let mut insts1 = insts.clone();
    let last = insts1.len() - 1;
    insts1[last] = insts1[last].with_spatial_id(2);
    let n1 = build_nodes(16.0);
    let p1 = paint_step(&mut painter, &mut buf, &insts1, &n1, size, "sid mismatch frame1");
    assert_eq!(p1.scrolled.map(|(_, d)| d), Some((0, -16)), "other voters should still shift");
    assert!(p1.rects.iter().any(|r| r[2] > 256), "sid-mismatched instance tile must repaint: {:?}", p1.rects);

    // Change the special instance to an out-of-range sid (identity fallback, offset 0).
    let mut insts2 = insts.clone();
    insts2[last] = insts2[last].with_spatial_id(300);
    let n2 = build_nodes(32.0);
    let p2 = paint_step(&mut painter, &mut buf, &insts2, &n2, size, "out of range sid frame2");
    assert_eq!(p2.scrolled.map(|(_, d)| d), Some((0, -16)));
    assert!(p2.rects.iter().any(|r| r[2] > 256), "out-of-range sid instance tile must repaint: {:?}", p2.rects);
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn rnd_u32(state: &mut u64, bound: u32) -> u32 {
    ((splitmix(state) >> 32) % u64::from(bound)) as u32
}

fn scroll_scene(
    scroll: [f32; 2],
    clip_off: [f32; 2],
    fade_width: f32,
    opacity: f32,
    sticky_opacity: f32,
) -> (Vec<Instance>, Vec<SpatialNode>) {
    let (w, h) = (256.0f32, 128.0f32);
    const CW: f32 = 80.0;
    const CH: f32 = 40.0;
    let c0 = ((-scroll[0] - CW) / CW).floor() as i32;
    let c1 = ((w - scroll[0] + CW) / CW).ceil() as i32;
    let r0 = ((-scroll[1] - CH) / CH).floor() as i32;
    let r1 = ((h - scroll[1] + CH) / CH).ceil() as i32;
    let mut insts = Vec::new();
    for r in r0..r1 {
        for c in c0..c1 {
            let hue = (((r as i64 * 29 + c as i64 * 43 + 7).rem_euclid(23)) as f32) / 23.0;
            insts.push(
                rect(
                    [c as f32 * CW + 4.0, r as f32 * CH + 4.0, CW - 8.0, CH - 8.0],
                    [0.15 + hue * 0.7, 0.25 + (1.0 - hue) * 0.4, 0.65 - hue * 0.35, 1.0],
                    NO_CLIP,
                    [0; 4],
                    [4.0; 4],
                )
                .with_spatial_id(4),
            );
        }
    }
    // Stationary sticky header overlay drawn over the top tile row.
    insts.push(rect([0.0, 0.0, 256.0, 30.0], [0.92, 0.88, 0.2, 0.9], NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(5));
    insts.push(rect([8.0, 6.0, 44.0, 16.0], [0.1, 0.25, 0.7, 1.0], NO_CLIP, [0; 4], [5.0; 4]).with_spatial_id(5));

    let clip = [clip_off[0], clip_off[1], clip_off[0] + w, clip_off[1] + h];
    let fade = [0.0, fade_width, 0.0, fade_width];
    let nodes = vec![
        SpatialNode::IDENTITY,
        node([0.0, 0.0, w, h], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 0),
        node([0.0, 0.0, w, h], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 1),
        node([0.0, 0.0, w, h], [0.0, 0.0], 1.0, [0.0; 4], [0.0; 4], 2),
        node(clip, scroll, opacity, fade, [0.0; 4], 3),
        node([0.0, 0.0, w, 32.0], [0.0, 0.0], sticky_opacity, [0.0; 4], [0.0; 4], 0),
    ];
    (insts, nodes)
}

#[test]
fn spatial_scroll_seeded_randomized_multiframe_parity() {
    let size = (256u32, 128u32);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut st = 0xfeed_face_1234_5678u64;
    let mut scroll = [0.0f32, 0.0];
    let mut clip_off = [0.0f32, 0.0];
    let mut fade_width = 0.0f32;
    let mut opacity = 1.0f32;
    let mut sticky_opacity = 1.0f32;
    let mut last_delta = [0.0f32, 0.0f32];
    let (mut shifts, mut fractional, mut clip_moves, mut fade_changes, mut reverse, mut two_d, mut horizontal) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    for frame in 0..200usize {
        let mode = rnd_u32(&mut st, 10);
        let (dx, mut dy) = match mode {
            0 => (0.0, 0.0),
            1 => (0.0, -16.0),
            2 => (0.0, 16.0),
            3 => (-16.0, 0.0),
            4 => (16.0, 0.0),
            5 => (-16.0, -16.0),
            6 => (0.5, 0.0),
            7 => (0.0, 0.25),
            8 => (-last_delta[0], -last_delta[1]),
            _ => if rnd_u32(&mut st, 2) == 0 { (0.0, -32.0) } else { (32.0, 0.0) },
        };
        if mode == 8 {
            reverse += 1;
            if dx == 0.0 && dy == 0.0 { dy = -16.0; }
        }
        if mode == 5 { two_d += 1; }
        if mode == 3 || mode == 4 || (mode == 9 && dx != 0.0) { horizontal += 1; }
        if mode == 6 || mode == 7 { fractional += 1; }

        if frame % 23 == 0 {
            fade_width = if fade_width == 0.0 { 12.0 } else { 0.0 };
            fade_changes += 1;
        }
        if frame % 17 == 0 {
            opacity = if opacity == 1.0 { 0.85 } else { 1.0 };
        }
        if frame % 19 == 0 {
            sticky_opacity = if sticky_opacity == 1.0 { 0.8 } else { 1.0 };
        }
        let integer_delta = dx.fract() == 0.0 && dy.fract() == 0.0 && (dx != 0.0 || dy != 0.0);
        if integer_delta && rnd_u32(&mut st, 3) == 0 {
            let next = [clip_off[0] + dx, clip_off[1] + dy];
            if next[0].abs() <= 32.0 && next[1].abs() <= 32.0 {
                clip_off = next;
                clip_moves += 1;
            }
        }
        scroll[0] += dx;
        scroll[1] += dy;
        last_delta = [dx, dy];
        let (insts, nodes) = scroll_scene(scroll, clip_off, fade_width, opacity, sticky_opacity);
        let p = paint_step(&mut painter, &mut buf, &insts, &nodes, size, &format!("random scroll frame {frame}"));
        if p.scrolled.is_some() {
            shifts += 1;
        }
        if dx.fract() != 0.0 || dy.fract() != 0.0 {
            assert!(p.scrolled.is_none(), "frame {frame}: fractional scroll delta must not shift");
        }
    }
    assert!(shifts >= 20, "expected integer scroll shifts, got {shifts}");
    assert!(fractional >= 10, "expected fractional scroll frames, got {fractional}");
    assert!(clip_moves >= 5, "expected moving-clip frames, got {clip_moves}");
    assert!(fade_changes >= 5, "expected fade changes, got {fade_changes}");
    assert!(reverse >= 10, "expected reverse scrolls, got {reverse}");
    assert!(two_d >= 5, "expected 2D scrolls, got {two_d}");
    assert!(horizontal >= 10, "expected horizontal scrolls, got {horizontal}");
}
