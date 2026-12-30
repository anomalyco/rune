//! Byte-for-byte pixel parity tests for per-tile spatial-aware damage hashing.

use rune_image::pixels::ImageAtlas;
use rune_paint::{Instance, KIND_RECT, NO_CLIP, SpatialNode, pack_fade};
use rune_text::Atlas;

use crate::{CpuPainter, Scene, Target};

const CLEAR: [f32; 4] = [0.06, 0.08, 0.12, 1.0];

fn rect(bounds: [f32; 4], fill: [f32; 4], radii: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn node(clip: [f32; 4], offset: [f32; 2], width: [f32; 4]) -> SpatialNode {
    SpatialNode {
        offset,
        opacity: 1.0,
        meta: 0,
        clip,
        fade: pack_fade(width, clip, clip),
    }
}

fn sidebar(tint: [f32; 4]) -> Vec<Instance> {
    let mut out = Vec::new();
    for row in 0..6u32 {
        let y = row as f32 * 32.0;
        out.push(rect([6.0, y + 5.0, 52.0, 9.0], tint, [0.0; 4]));
        out.push(rect([10.0, y + 18.0, 26.0, 10.0], [0.2, 0.6 + row as f32 * 0.04, 0.85, 1.0], [4.0; 4]));
    }
    out
}

fn pane(x0: f32, x1: f32, sid: u16, tint: f32) -> Vec<Instance> {
    let mut out = Vec::new();
    for r in 0..6i32 {
        let local_y = r as f32 * 32.0 + 6.0;
        out.push(
            rect([x0 + 8.0, local_y, x1 - x0 - 16.0, 22.0], [0.2 + tint * 0.5, 0.35, 0.85 - tint * 0.4, 1.0], [0.0; 4])
                .with_spatial_id(sid),
        );
        out.push(
            rect([x0 + 4.0, local_y + 4.0, 18.0, 11.0], [0.85, 0.2 + tint * 0.4, 0.3, 0.9], [5.0, 2.0, 5.0, 2.0])
                .with_spatial_id(sid),
        );
    }
    out
}

fn build_instances(tint: [f32; 4], a_tint: f32, b_tint: f32) -> Vec<Instance> {
    let mut out = sidebar(tint);
    out.extend(pane(64.0, 192.0, 1, a_tint));
    out.extend(pane(192.0, 320.0, 2, b_tint));
    out
}

fn build_nodes(a_offset: f32, b_offset: f32, a_fade: [f32; 4]) -> Vec<SpatialNode> {
    vec![
        SpatialNode::IDENTITY,
        node([64.0, 0.0, 192.0, 192.0], [0.0, a_offset], a_fade),
        node([192.0, 0.0, 320.0, 192.0], [0.0, b_offset], [0.0; 4]),
    ]
}

fn fresh_paint(insts: &[Instance], nodes: &[SpatialNode]) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (320u32, 192u32);
    let sc = Scene::new(insts, &atlas, &images, size, CLEAR).spatial_nodes(nodes);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&sc, &mut Target::new(&mut out, size.0, size.1)).expect("fresh spatial damage paint");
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
fn spatial_node_changes_only_dirty_the_tiles_that_reference_them() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (320u32, 192u32);
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let tint = [0.85, 0.2, 0.2, 1.0];

    let frame = |painter: &mut CpuPainter, buf: &mut [u8], a_offset: f32, b_offset: f32, a_fade: [f32; 4], tint: [f32; 4], label: &str| {
        let nodes = build_nodes(a_offset, b_offset, a_fade);
        let insts = build_instances(tint, 0.3, 0.7);
        let sc = Scene::new(&insts, &atlas, &images, size, CLEAR).spatial_nodes(&nodes);
        let before = buf.to_vec();
        let painted = painter.paint(&sc, &mut Target::new(buf, size.0, size.1)).expect("spatial damage paint");
        assert_eq!(buf, fresh_paint(&insts, &nodes), "{label}: drifted from fresh paint");
        assert_rects_cover_changes(&before, buf, size, &painted.rects, label);
        painted
    };

    // Initial full paint.
    frame(&mut painter, &mut buf, 0.0, 0.0, [0.0; 4], tint, "frame0");

    // Move only spatial node A (cols 1..2, x 64..192). Node B (cols 3..4) and the non-spatial
    // sidebar (col 0) must keep identical tile hashes and stay out of the damage rects.
    let p1 = frame(&mut painter, &mut buf, -16.0, 0.0, [0.0; 4], tint, "frame1");
    assert!(p1.dirty_tiles > 0 && p1.dirty_tiles < p1.tiles / 2, "only node A tiles repaint: {} / {}", p1.dirty_tiles, p1.tiles);
    assert!(p1.rects.iter().all(|r| r[0] >= 64 && r[2] <= 192), "stationary sidebar and node B must stay clean: {:?}", p1.rects);

    // Fractional offset on A: still only A's tiles dirty.
    let p2 = frame(&mut painter, &mut buf, -16.5, 0.0, [0.0; 4], tint, "frame2");
    assert!(p2.dirty_tiles > 0 && p2.dirty_tiles < p2.tiles / 2, "fractional node A tiles repaint: {} / {}", p2.dirty_tiles, p2.tiles);
    assert!(p2.rects.iter().all(|r| r[0] >= 64 && r[2] <= 192), "stationary sidebar and node B must stay clean: {:?}", p2.rects);

    // Fade change on A only dirties A's tiles.
    let p3 = frame(&mut painter, &mut buf, -16.5, 0.0, [0.0, 16.0, 0.0, 12.0], tint, "frame3");
    assert!(p3.rects.iter().all(|r| r[0] >= 64 && r[2] <= 192), "fade change on node A must not dirty sidebar/B: {:?}", p3.rects);

    // Recolour only the non-spatial sidebar with spatial nodes byte-identical: localized patch
    // runs and only sidebar tiles are dirty.
    let p4 = frame(&mut painter, &mut buf, -16.5, 0.0, [0.0, 16.0, 0.0, 12.0], [0.2, 0.8, 0.7, 1.0], "frame4");
    assert!(p4.rects.iter().all(|r| r[2] <= 64), "only sidebar tiles should dirty: {:?}", p4.rects);

    // Move node B only: A and sidebar stay clean.
    let p5 = frame(&mut painter, &mut buf, -16.5, -8.0, [0.0, 16.0, 0.0, 12.0], [0.2, 0.8, 0.7, 1.0], "frame5");
    assert!(p5.rects.iter().all(|r| r[0] >= 192), "only node B tiles should dirty: {:?}", p5.rects);
}
