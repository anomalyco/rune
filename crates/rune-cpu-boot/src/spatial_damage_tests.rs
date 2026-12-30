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

fn fresh_paint(insts: &[Instance], nodes: &[SpatialNode], size: (u32, u32)) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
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
        assert_eq!(buf, fresh_paint(&insts, &nodes, size), "{label}: drifted from fresh paint");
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
    assert_eq!(p4.report.bin_ns, 0, "localized_patch fast path must skip full binning");
    assert_eq!((p4.plan_ns, p4.move_ns), (0, 0), "localized_patch must skip scroll planning/moving");
    assert!(p4.rects.iter().all(|r| r[2] <= 64), "only sidebar tiles should dirty: {:?}", p4.rects);

    // Move node B only: A and sidebar stay clean.
    let p5 = frame(&mut painter, &mut buf, -16.5, -8.0, [0.0, 16.0, 0.0, 12.0], [0.2, 0.8, 0.7, 1.0], "frame5");
    assert!(p5.rects.iter().all(|r| r[0] >= 192), "only node B tiles should dirty: {:?}", p5.rects);
}

fn node_parent(clip: [f32; 4], offset: [f32; 2], opacity: f32, width: [f32; 4], parent: u16) -> SpatialNode {
    SpatialNode {
        offset,
        opacity,
        meta: u32::from(parent) << 8,
        clip,
        fade: pack_fade(width, clip, clip),
    }
}

fn frame_parity(
    painter: &mut CpuPainter,
    buf: &mut [u8],
    size: (u32, u32),
    insts: &[Instance],
    nodes: &[SpatialNode],
    label: &str,
) -> crate::Painted {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let sc = Scene::new(insts, &atlas, &images, size, CLEAR).spatial_nodes(nodes);
    let before = buf.to_vec();
    let painted = painter.paint(&sc, &mut Target::new(buf, size.0, size.1)).expect("spatial damage paint");
    let fresh = fresh_paint(insts, nodes, size);
    assert_eq!(buf, fresh, "{label}: drifted from fresh paint");
    assert_rects_cover_changes(&before, buf, size, &painted.rects, label);
    painted
}

#[test]
fn spatial_damage_deep_chain_clip_and_opacity_transitions() {
    let size = (192u32, 128u32);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let tint = [0.8, 0.3, 0.2, 1.0];
    let mut insts = sidebar(tint);
    insts.push(rect([80.0, 20.0, 84.0, 42.0], [0.2, 0.7, 0.8, 1.0], [6.0; 4]).with_spatial_id(4));
    insts.push(rect([90.0, 70.0, 50.0, 26.0], [0.9, 0.4, 0.3, 0.85], [0.0; 4]).with_spatial_id(4));

    let build_nodes = |fade: f32, clip_right: f32, opacity: f32| {
        vec![
            SpatialNode::IDENTITY,
            node_parent([64.0, 0.0, 192.0, 128.0], [0.0, 0.0], 1.0, [0.0, fade, 0.0, 0.0], 0),
            node_parent([68.0, 4.0, 188.0, 124.0], [0.5, -0.5], 1.0, [0.0; 4], 1),
            node_parent([72.0, 8.0, clip_right, 120.0], [0.0, 0.0], 1.0, [4.0, 0.0, 4.0, 0.0], 2),
            node_parent([76.0, 12.0, 182.0, 116.0], [1.0, 1.0], opacity, [0.0; 4], 3),
        ]
    };
    let n0 = build_nodes(0.0, 184.0, 1.0);
    frame_parity(&mut painter, &mut buf, size, &insts, &n0, "deep chain frame0");

    // Change a deep ancestor's fade only (bounds identical): chain hash must dirty its tiles.
    let n1 = build_nodes(16.0, 184.0, 1.0);
    let p1 = frame_parity(&mut painter, &mut buf, size, &insts, &n1, "deep chain fade");
    assert!(p1.dirty_tiles > 0 && p1.dirty_tiles < p1.tiles, "ancestor fade should dirty only node tiles");
    assert!(p1.rects.iter().all(|r| r[0] >= 64), "sidebar must stay clean: {:?}", p1.rects);

    // Clip-only change: same bounds for the instances, but changed spatial clip must dirty tiles.
    let n2 = build_nodes(16.0, 176.0, 1.0);
    let p2 = frame_parity(&mut painter, &mut buf, size, &insts, &n2, "deep chain clip");
    assert!(p2.rects.iter().all(|r| r[0] >= 64), "sidebar must stay clean: {:?}", p2.rects);

    // Opacity 1 -> 0 hides everything (bounds vanish) -> 1 restores it.
    let n3 = build_nodes(16.0, 176.0, 0.0);
    let p3 = frame_parity(&mut painter, &mut buf, size, &insts, &n3, "opacity 0");
    assert!(p3.rects.iter().all(|r| r[0] >= 64), "sidebar must stay clean: {:?}", p3.rects);
    let p4 = frame_parity(&mut painter, &mut buf, size, &insts, &n2, "opacity 1");
    assert!(p4.rects.iter().all(|r| r[0] >= 64), "sidebar must stay clean: {:?}", p4.rects);
}

#[test]
fn spatial_damage_forget_and_resize_match_fresh() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (128u32, 96u32);
    let nodes = build_nodes(-4.0, 0.0, [0.0, 12.0, 0.0, 8.0]);
    let insts = build_instances([0.7, 0.2, 0.4, 1.0], 0.3, 0.7);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let sc = Scene::new(&insts, &atlas, &images, size, CLEAR).spatial_nodes(&nodes);
    let p0 = painter.paint(&sc, &mut Target::new(&mut buf, size.0, size.1)).expect("frame0");
    assert_eq!(buf, fresh_paint(&insts, &nodes, size));
    assert_eq!(p0.dirty_tiles, p0.tiles);

    // forget() invalidates every tile even when the scene and spatial nodes are unchanged.
    painter.forget();
    let p1 = painter.paint(&sc, &mut Target::new(&mut buf, size.0, size.1)).expect("after forget");
    assert_eq!(buf, fresh_paint(&insts, &nodes, size));
    assert_eq!(p1.dirty_tiles, p1.tiles, "forget must repaint every tile");

    // Resize to a new buffer/size after forget: matches a brand-new painter byte for byte.
    let size2 = (160u32, 112u32);
    let mut buf2 = vec![0u8; (size2.0 * size2.1 * 4) as usize];
    let sc2 = Scene::new(&insts, &atlas, &images, size2, CLEAR).spatial_nodes(&nodes);
    painter.forget();
    let p2 = painter.paint(&sc2, &mut Target::new(&mut buf2, size2.0, size2.1)).expect("resized paint");
    let mut fresh = vec![0u8; buf2.len()];
    let mut fresh_painter = CpuPainter::new(1);
    fresh_painter.paint(&sc2, &mut Target::new(&mut fresh, size2.0, size2.1)).expect("fresh resized paint");
    assert_eq!(buf2, fresh);
    assert_eq!(p2.dirty_tiles, p2.tiles);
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

fn rnd_f32(state: &mut u64, lo: f32, hi: f32) -> f32 {
    let u = (splitmix(state) >> 40) as f32 / 16_777_216.0;
    lo + u * (hi - lo)
}

fn random_mutation_frame(state: &mut u64, insts: &mut Vec<Instance>, frame: usize) -> Vec<SpatialNode> {
    let (w, h) = (192.0f32, 128.0f32);
    let mut nodes = vec![SpatialNode::IDENTITY];
    for i in 0..8u32 {
        let parent = if i > 0 && rnd_u32(state, 3) != 0 {
            (rnd_u32(state, i) + 1) as u16
        } else {
            0
        };
        let x0 = rnd_f32(state, 65.0, 84.0);
        let y0 = rnd_f32(state, 0.0, 50.0);
        let x1 = rnd_f32(state, 100.0, w);
        let y1 = rnd_f32(state, 80.0, h);
        let width = match rnd_u32(state, 4) {
            0 => [0.0; 4],
            1 => [0.0, rnd_f32(state, 4.0, 18.0), 0.0, rnd_f32(state, 4.0, 18.0)],
            2 => [rnd_f32(state, 4.0, 18.0), 0.0, rnd_f32(state, 4.0, 18.0), 0.0],
            _ => [0.0; 4],
        };
        let opacity = match rnd_u32(state, 8) {
            0 => 0.0,
            1 => rnd_f32(state, 1.0, 1.2),
            _ => rnd_f32(state, 0.3, 1.0),
        };
        nodes.push(node_parent(
            [x0, y0, x1, y1],
            [rnd_f32(state, -14.0, 14.0), rnd_f32(state, -14.0, 14.0)],
            opacity,
            width,
            parent,
        ));
    }
    // Preserve the first two non-spatial sidebar instances and mutate the dynamic tail.
    while insts.len() < 2 {
        insts.push(rect([4.0, 8.0 + insts.len() as f32 * 30.0, 24.0, 14.0], [0.2, 0.6, 0.8, 1.0], [3.0; 4]));
    }
    while insts.len() > 22 {
        insts.pop();
    }
    let action = rnd_u32(state, 10);
    if action == 0 && insts.len() < 22 {
        let sid = 1 + rnd_u32(state, 8) as u16;
        insts.push(rect([64.0, 20.0, 30.0, 18.0], [0.8, 0.2, 0.3, 0.9], [2.0; 4]).with_spatial_id(sid));
    } else if action == 1 && insts.len() > 4 {
        insts.pop();
    } else if !insts.is_empty() {
        let idx = (2 + rnd_u32(state, (insts.len() - 2).max(1) as u32) as usize).min(insts.len() - 1);
        if let Some(inst) = insts.get_mut(idx) {
            match rnd_u32(state, 4) {
                0 => {
                    inst.rect[0] = rnd_f32(state, 40.0, 140.0);
                    inst.rect[1] = rnd_f32(state, 10.0, 80.0);
                }
                1 => inst.fill = [rnd_f32(state, 0.0, 0.8), rnd_f32(state, 0.2, 0.9), rnd_f32(state, 0.1, 0.7), rnd_f32(state, 0.4, 1.0)],
                2 => inst.rect[2] = rnd_f32(state, 8.0, 44.0),
                _ => inst.fill[3] = rnd_f32(state, 0.3, 1.0),
            }
        }
    }
    if frame == 0 {
        for idx in 2..insts.len().min(18) {
            let sid = 1 + (idx % 8) as u16;
            insts[idx] = insts[idx].with_spatial_id(sid);
        }
    }
    nodes
}

#[test]
fn spatial_damage_seeded_randomized_multiframe_parity() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let size = (192u32, 128u32);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut insts = vec![
        rect([4.0, 8.0, 24.0, 14.0], [0.7, 0.2, 0.2, 1.0], [3.0; 4]),
        rect([4.0, 38.0, 24.0, 14.0], [0.2, 0.7, 0.4, 1.0], [3.0; 4]),
    ];
    insts.push(rect([60.0, 24.0, 40.0, 24.0], [0.6, 0.3, 0.8, 0.9], [4.0; 4]));
    let mut st = 0x1234_5678_9abc_def0u64;
    for frame in 0..200usize {
        let nodes = random_mutation_frame(&mut st, &mut insts, frame);
        let sc = Scene::new(&insts, &atlas, &images, size, CLEAR).spatial_nodes(&nodes);
        let before = buf.clone();
        let painted = painter.paint(&sc, &mut Target::new(&mut buf, size.0, size.1)).expect("random damage paint");
        let mut fresh = vec![0u8; buf.len()];
        let mut fresh_painter = CpuPainter::new(1);
        fresh_painter.paint(&sc, &mut Target::new(&mut fresh, size.0, size.1)).expect("random fresh paint");
        assert_eq!(buf, fresh, "random damage frame {frame} drifted from fresh paint");
        assert_rects_cover_changes(&before, &buf, size, &painted.rects, &format!("random damage frame {frame}"));
        if frame > 0 {
            // The stationary sidebar column (x < 64) must stay out of damage on every frame.
            assert!(
                painted.rects.iter().all(|r| r[0] >= 64),
                "frame {frame}: sidebar changed or damage rect straddled sidebar: {:?}",
                painted.rects
            );
        }
    }
}
