use super::*;

#[test]
fn a_scaled_layer_eases_to_the_grid_from_its_last_move() {
    let (id, frame) = (NodeId(1), 1.0 / 60.0);
    let mut g = Glides::default();
    let paint = |g: &mut Glides, t: f64, r: [f32; 4]| {
        g.begin_frame(t, [800.0, 600.0]);
        g.layer(id, (r, r, 1.0), [0.0; 2], 0, false);
        (g.layers[&id].phase, g.now[0].to)
    };
    let (a, b) = ([10.3, 10.3, 50.3, 50.3], [12.6, 10.3, 52.6, 50.3]);
    assert_eq!(paint(&mut g, 0.0, a), (LayerPhase::Rest { since: f64::NEG_INFINITY }, 1.0), "first seen still: snapped");
    assert_eq!(paint(&mut g, frame, b), (LayerPhase::Moving { last: frame }, 0.0));
    assert_eq!(g.layers[&id].outs[0], (LayerPose { rect: a, sc: 1.0 }, 1.0), "the rest it left, at the weight it drew");
    let (phase, to) = paint(&mut g, 2.0 * frame, b);
    assert_eq!(phase, LayerPhase::Rest { since: frame }, "at rest from the paint that drew it there");
    assert!(to > 0.0 && to < 1.0, "easing in: {to}");
    assert_eq!(paint(&mut g, frame + 2.0 * SETTLE, b).1, 1.0);
    assert_eq!(g.layers[&id].outs[0].1, 0.0, "the old rest let go once settled");
}

#[test]
fn a_node_at_rest_lets_go_of_its_glide_and_others_keep_theirs() {
    let (a, b, size) = (NodeId(7), NodeId(8), [800.0, 600.0]);
    let r = [10.3, 10.3, 50.3, 50.3];
    let m = Motion { by: [4.0, 0.0, 4.0, 0.0], rest: [12.3, 10.3, 52.3, 50.3], k: 1.0 };
    let still = snap(r, [0.0; 4], [0.0; 2], None, |_, c| c).0;
    let mut g = Glides::default();
    g.begin_frame(0.0, size);
    assert_eq!(g.at_rest(a, r, [0.0; 2], None, false).0, still);
    assert!(g.glides.is_empty() && g.gliding == 0, "nothing glides: at rest records nothing");

    g.begin_frame(1.0 / 60.0, size);
    g.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None);
    assert!(g.glides.contains_key(&a) && g.gliding & glide_bit(a) != 0);
    assert_eq!(g.at_rest(b, r, [0.0; 2], None, false).0, still);
    assert!(g.glides.contains_key(&a) && !g.glides.contains_key(&b), "another node at rest leaves a's glide");

    g.begin_frame(2.0 / 60.0, size);
    assert_eq!(g.at_rest(a, r, [0.0; 2], None, false).0, still);
    assert!(!g.glides.contains_key(&a), "a at rest lets go of its glide");

    // Gliding again starts over from where it draws at rest, as a node that never glided.
    let mut fresh = Glides::default();
    fresh.begin_frame(3.0 / 60.0, size);
    g.begin_frame(3.0 / 60.0, size);
    assert_eq!(g.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None).0, fresh.glide(a, m, r, RigidSnap::rigid_only([0.0; 2]), None).0);

    // Unseen for KEEP frames, a glide goes and its bit with it.
    for f in 0..KEEP { g.begin_frame(4.0 / 60.0 + f as f64 / 60.0, size); }
    assert!(g.glides.is_empty() && g.gliding == 0);
}

#[test]
fn zero_size_and_tiny_layers_compute_near_and_motion_from_scale() {
    let (id, child, frame, size) = (NodeId(21), NodeId(22), 1.0 / 60.0, [800.0, 600.0]);
    let mut g = Glides::default();

    // 0x0 wrapper at rest with scale 0.5: near == 0, child snaps to scaled edges (not unscaled).
    g.begin_frame(0.0, size);
    let anchor = [100.0, 80.0, 100.0, 80.0];
    let layer = g.layer(id, (anchor, anchor, 0.5), [0.0; 2], 0, false);
    assert_eq!(g.now[(layer - 1) as usize].near, 0.0);
    let child_unscaled = [140.3, 120.7, 240.3, 180.7];
    let child_scaled = [120.15, 100.35, 170.15, 130.35];
    let (out, _) = g.snapped(child, None, (child_scaled, child_unscaled), RigidSnap::default(), (layer, 0.5), None);
    assert_eq!(out, [120.0, 100.0, 170.0, 130.0]);

    // Changing scale on the 0x0 wrapper without moving its anchor counts as Moving, and its
    // inverse `outs` map sends current scaled coords back to the previous rest.
    g.begin_frame(frame, size);
    let layer = g.layer(id, (anchor, anchor, 0.75), [0.0; 2], 0, false);
    assert_eq!(g.layers[&id].phase, LayerPhase::Moving { last: frame });
    assert_eq!(g.now[(layer - 1) as usize].to, 0.0);
    let (map, w) = g.now[(layer - 1) as usize].outs[0];
    assert_eq!(w, 1.0);
    assert!((map[0] - (0.5 / 0.75)).abs() < 1e-6);
    assert!(((130.0 * map[0] + map[1]) - 120.0).abs() < 1e-4);

    // Scale collapsing to / leaving 0.0 on a 0x0 wrapper keeps near == 0 and marks Moving.
    g.begin_frame(2.0 * frame, size);
    let layer = g.layer(id, (anchor, anchor, 0.0), [0.0; 2], 0, false);
    assert_eq!(g.now[(layer - 1) as usize].near, 0.0);
    assert_eq!(g.now[(layer - 1) as usize].outs[0].1, 0.0);
    g.begin_frame(2.0 * frame + 2.0 * SETTLE, size);
    g.layer(id, (anchor, anchor, 0.0), [0.0; 2], 0, false);
    assert_eq!(g.now[0].to, 1.0);
    g.begin_frame(3.0 * frame + 2.0 * SETTLE, size);
    g.layer(id, (anchor, anchor, 0.5), [0.0; 2], 0, false);
    assert_eq!(g.now[0].to, 0.0);

    // Tiny 0x1, 1x0, 1x1 wrappers (own edges move 0.25 px < 1 px) still yield near == 0.
    for (k, (u, r)) in [
        ([50.0, 50.0, 50.0, 51.0], [50.0, 50.25, 50.0, 50.75]),
        ([50.0, 50.0, 51.0, 50.0], [50.25, 50.0, 50.75, 50.0]),
        ([50.0, 50.0, 51.0, 51.0], [50.25, 50.25, 50.75, 50.75]),
    ].into_iter().enumerate() {
        g.begin_frame(10.0 + k as f64, size);
        let li = g.layer(NodeId(30 + k as u64), (r, u, 0.5), [0.0; 2], 0, false);
        assert_eq!(g.now[(li - 1) as usize].near, 0.0, "case {k}");
    }

    // Far-panned 0x0 wrapper with sc = 0.999 moves visible window points by > 5 px -> near == 0.
    g.begin_frame(20.0, size);
    let far_anchor = [-5000.0, 0.0, -5000.0, 0.0];
    let li = g.layer(NodeId(40), (far_anchor, far_anchor, 0.999), [0.0; 2], 0, false);
    assert_eq!(g.now[(li - 1) as usize].near, 0.0);

    // Nested cancelling scale (sc == 1.0): shifted stays near == 0, unshifted yields near == 1.
    g.begin_frame(21.0, size);
    let l_shift = g.layer(NodeId(41), ([150.0, 100.0, 150.0, 100.0], [100.0, 100.0, 100.0, 100.0], 1.0), [0.0; 2], 0, false);
    let l_ident = g.layer(NodeId(42), ([100.0, 100.0, 100.0, 100.0], [100.0, 100.0, 100.0, 100.0], 1.0), [0.0; 2], 0, false);
    assert_eq!(g.now[(l_shift - 1) as usize].near, 0.0);
    assert_eq!(g.now[(l_ident - 1) as usize].near, 1.0);

    // Degenerate zero viewport still keeps near == 0 for non-unit scale.
    g.begin_frame(22.0, [0.0, 0.0]);
    let l_zero_vp = g.layer(NodeId(43), ([0.0; 4], [0.0; 4], 0.5), [0.0; 2], 0, false);
    assert_eq!(g.now[(l_zero_vp - 1) as usize].near, 0.0);
}

#[test]
fn settled_frame_snaps_moving_scaled_layer_without_easing() {
    let (id, frame, size) = (NodeId(50), 1.0 / 60.0, [800.0, 600.0]);
    let mut g = Glides::default();
    let a = [10.3, 10.3, 274.3, 42.3];
    let b = [10.3, 10.3, 327.1, 48.7];
    g.begin_frame(0.0, size);
    let _l0 = g.layer(id, (a, a, 1.02), [0.0; 2], 0, false);

    // Settled jump to scale 1.2 lands immediately at Rest with `to == 1.0` and `!easing()`.
    g.begin_frame(frame, size);
    g.set_settled(true);
    let l1 = g.layer(id, (b, a, 1.2), [0.0; 2], 0, false);
    assert_eq!(g.layers[&id].phase, LayerPhase::Rest { since: f64::NEG_INFINITY });
    assert_eq!(g.now[(l1 - 1) as usize].to, 1.0);
    assert_eq!(g.layers[&id].outs[0].1, 0.0);
    let _snapped = g.snapped(id, None, (b, a), RigidSnap::default(), (l1, 1.2), None);
    assert!(!g.easing(), "settled frame must not leave pixel_snap easing active");
}

#[test]
fn layer_settled_steady_and_hash_track_motion_easing_and_layer_fields() {
    use std::hash::Hasher;

    let hash_of = |g: &Glides, layer: u32| -> u64 {
        let mut h = rune_motion::Fx::default();
        g.hash_layer_snap(layer, &mut h);
        h.finish()
    };

    let (id1, id2, frame, size) = (NodeId(60), NodeId(61), 1.0 / 60.0, [800.0, 600.0]);
    let a = [10.3, 10.3, 110.3, 50.3];
    let b = [14.6, 10.3, 114.6, 50.3];
    let c = [200.2, 200.2, 300.2, 240.2];
    let mut g = Glides::default();

    // Frame 0: first seen at rest -> settled immediately, but not steady (no previous frame yet).
    g.begin_frame(0.0, size);
    let l1 = g.layer(id1, (a, a, 0.84), [0.0; 2], 0, false);
    assert!(g.layer_settled(l1));
    assert!(!g.layer_steady(l1));
    assert!(!g.layer_settled(0));
    assert!(!g.layer_steady(0));
    let h0 = hash_of(&g, l1);

    // Frame 1: exact same pose -> settled and steady, identical hash.
    g.begin_frame(frame, size);
    let l1 = g.layer(id1, (a, a, 0.84), [0.0; 2], 0, false);
    assert!(g.layer_settled(l1));
    assert!(g.layer_steady(l1));
    assert_eq!(hash_of(&g, l1), h0);

    // Frame 2: layer moves -> neither settled nor steady, hash changes.
    g.begin_frame(2.0 * frame, size);
    let l1 = g.layer(id1, (b, a, 0.84), [0.0; 2], 0, false);
    assert!(!g.layer_settled(l1));
    assert!(!g.layer_steady(l1));
    let h_moving = hash_of(&g, l1);
    assert_ne!(h_moving, h0);

    // Frame 3: layer holds at b while easing (`0 < to < 1`, fading rest non-zero) -> not settled/steady.
    g.begin_frame(3.0 * frame, size);
    let l1 = g.layer(id1, (b, a, 0.84), [0.0; 2], 0, false);
    assert!(g.now[0].to > 0.0 && g.now[0].to < 1.0);
    assert!(!g.layer_settled(l1));
    assert!(!g.layer_steady(l1));

    // Frame 4: past SETTLE -> first settled frame: settled is true, steady is false (prev was easing).
    let t_rest = 2.0 * frame + 2.0 * SETTLE;
    g.begin_frame(t_rest, size);
    let l1 = g.layer(id1, (b, a, 0.84), [0.0; 2], 0, false);
    assert!(g.layer_settled(l1));
    assert!(!g.layer_steady(l1));
    let h_settled = hash_of(&g, l1);

    // Frame 5: second consecutive settled frame -> steady is true, hash unchanged.
    g.begin_frame(t_rest + frame, size);
    let l1 = g.layer(id1, (b, a, 0.84), [0.0; 2], 0, false);
    assert!(g.layer_settled(l1));
    assert!(g.layer_steady(l1));
    assert_eq!(hash_of(&g, l1), h_settled);

    // Frame 6: layer rigid translation changes (e.g. outer scroll) -> `to` stays 1.0,
    // `layer_steady` becomes false, and `hash_layer_snap` changes.
    let b_scrolled = [b[0], b[1] - 12.0, b[2], b[3] - 12.0];
    g.begin_frame(t_rest + 2.0 * frame, size);
    let l1 = g.layer(id1, (b_scrolled, a, 0.84), [0.0, -12.0], 0, false);
    assert!(g.layer_settled(l1));
    assert!(!g.layer_steady(l1));
    assert_ne!(hash_of(&g, l1), h_settled);

    // Independent sibling scaled layers: layer 1 moving does not invalidate settled layer 2.
    g.begin_frame(t_rest + 3.0 * frame, size);
    let l1 = g.layer(id1, (b_scrolled, a, 0.84), [0.0, -12.0], 0, false);
    let l2 = g.layer(id2, (c, c, 0.75), [0.0; 2], 0, false);
    assert!(g.layer_settled(l1) && g.layer_settled(l2));
    g.begin_frame(t_rest + 4.0 * frame, size);
    let l1 = g.layer(id1, (a, a, 0.6), [0.0; 2], 0, false);
    let l2 = g.layer(id2, (c, c, 0.75), [0.0; 2], 0, false);
    assert!(!g.layer_settled(l1) && !g.layer_steady(l1));
    assert!(g.layer_settled(l2) && g.layer_steady(l2));
}

#[test]
fn preview_kept_x_glide_matches_glide_when_from_ne_to_and_rejects_diverging_spans() {
    let (size, m_rest) = ([800.0, 600.0], [10.25, 20.0, 110.25, 60.0]);
    let mut g = Glides::default();

    // Constant-width horizontal translation with g.from != g.to (from = +0.25, to = -0.25).
    let id = NodeId(70);
    let prev_by = [4.5, 0.0, 4.5, 0.0];
    let prev_r = [14.75, 20.0, 114.75, 60.0];
    let cur_by = [3.375, 0.0, 3.375, 0.0];
    let cur_r = [13.625, 20.0, 113.625, 60.0];
    g.begin_frame(0.0, size);
    let (prev_out, _) = g.glide(id, Motion { by: prev_by, rest: m_rest, k: 1.0 }, prev_r, RigidSnap::rigid_only([0.0; 2]), None);
    let rec = g.glides[&id];
    assert_ne!(rec.from[0].to_bits(), rec.to[0].to_bits(), "test requires g.from[0] != g.to[0]");
    assert_ne!(rec.from[2].to_bits(), rec.to[2].to_bits(), "test requires g.from[2] != g.to[2]");

    g.begin_frame(1.0 / 60.0, size);
    let pv = g
        .preview_kept_x_glide(
            id,
            m_rest,
            [cur_r[0], cur_r[2]],
            [prev_r[0], prev_r[2]],
            [cur_by[0], cur_by[2]],
            [prev_by[0], prev_by[2]],
            0.0,
            0.0,
            None,
            false,
        )
        .expect("constant-width horizontal glide with g.from != g.to should preview");
    let (fresh_out, fresh_parent) = g.glide(id, Motion { by: cur_by, rest: m_rest, k: 1.0 }, cur_r, RigidSnap::rigid_only([0.0; 2]), None);
    assert_eq!(pv.prev_out_x.map(f32::to_bits), [prev_out[0].to_bits(), prev_out[2].to_bits()]);
    assert_eq!(pv.out_x.map(f32::to_bits), [fresh_out[0].to_bits(), fresh_out[2].to_bits()]);
    assert_eq!(pv.left.map(f32::to_bits), fresh_parent.left.map(f32::to_bits));

    // Diverging horizontal edge spans (span[0] = 4.5 != span[2] = 9.5) must fail closed.
    let id_div = NodeId(71);
    let div_prev_by = [4.5, 0.0, 9.5, 0.0];
    let div_prev_r = [14.75, 20.0, 119.75, 60.0];
    let div_cur_by = [2.25, 0.0, 7.25, 0.0];
    let div_cur_r = [12.5, 20.0, 117.5, 60.0];
    g.begin_frame(2.0 / 60.0, size);
    g.glide(id_div, Motion { by: div_prev_by, rest: m_rest, k: 1.0 }, div_prev_r, RigidSnap::rigid_only([0.0; 2]), None);
    g.begin_frame(3.0 / 60.0, size);
    assert!(
        g.preview_kept_x_glide(
            id_div,
            m_rest,
            [div_cur_r[0], div_cur_r[2]],
            [div_prev_r[0], div_prev_r[2]],
            [div_cur_by[0], div_cur_by[2]],
            [div_prev_by[0], div_prev_by[2]],
            0.0,
            0.0,
            None,
            false,
        )
        .is_none(),
        "diverging horizontal glide spans must fail closed"
    );

    // Unequal horizontal spans whose snapped edges coincidentally translate by the same -0.5 px
    // (resting [10.25, 110.25], initial spans [0.75, 1.5], current motion [0.375, 1.125]) must
    // still fail closed rather than slipping past the shift equality check.
    let id_coinc = NodeId(72);
    let coinc_prev_by = [0.75, 0.0, 1.5, 0.0];
    let coinc_prev_r = [11.0, 20.0, 111.75, 60.0];
    let coinc_cur_by = [0.375, 0.0, 1.125, 0.0];
    let coinc_cur_r = [10.625, 20.0, 111.375, 60.0];
    g.begin_frame(4.0 / 60.0, size);
    let (coinc_out0, _) = g.glide(id_coinc, Motion { by: coinc_prev_by, rest: m_rest, k: 1.0 }, coinc_prev_r, RigidSnap::rigid_only([0.0; 2]), None);
    g.begin_frame(5.0 / 60.0, size);
    assert!(
        g.preview_kept_x_glide(
            id_coinc,
            m_rest,
            [coinc_cur_r[0], coinc_cur_r[2]],
            [coinc_prev_r[0], coinc_prev_r[2]],
            [coinc_cur_by[0], coinc_cur_by[2]],
            [coinc_prev_by[0], coinc_prev_by[2]],
            0.0,
            0.0,
            None,
            false,
        )
        .is_none(),
        "unequal horizontal spans with coincidental equal -0.5 px edge shift must fail closed"
    );
    let (coinc_out1, _) = g.glide(id_coinc, Motion { by: coinc_cur_by, rest: m_rest, k: 1.0 }, coinc_cur_r, RigidSnap::rigid_only([0.0; 2]), None);
    assert_eq!(coinc_out1[0] - coinc_out0[0], -0.5);
    assert_eq!(coinc_out1[2] - coinc_out0[2], -0.5);
}

#[test]
fn instant_layer_lands_at_once_and_stays_landed_when_instant_clears() {
    let (id, frame, size) = (NodeId(80), 1.0 / 60.0, [800.0, 600.0]);
    let u = [10.3, 10.3, 110.3, 50.3];
    let a = [10.3, 10.3, 115.3, 52.3];
    let b = [12.6, 10.3, 127.6, 56.3];
    let c = [16.4, 10.3, 141.4, 60.3];
    let d = [20.2, 10.3, 155.2, 64.3];
    let e = [24.7, 10.3, 169.7, 68.3];
    let mut g = Glides::default();

    g.begin_frame(0.0, size);
    let _ = g.layer(id, (a, u, 1.05), [0.0; 2], 0, false);

    // While actively moving, `instant` still draws exact sub-pixel edges (`to == 0.0`).
    g.begin_frame(frame, size);
    let l1 = g.layer(id, (b, u, 1.15), [0.0; 2], 0, true);
    assert_eq!(g.layers[&id].phase, LayerPhase::Moving { last: frame });
    assert_eq!(g.now[(l1 - 1) as usize].to, 0.0);

    // First still frame with `instant == true` lands immediately at `to == 1.0` with no easing.
    g.begin_frame(2.0 * frame, size);
    let l2 = g.layer(id, (b, u, 1.15), [0.0; 2], 0, true);
    assert_eq!(g.layers[&id].phase, LayerPhase::Rest { since: f64::NEG_INFINITY });
    assert_eq!(g.now[(l2 - 1) as usize].to, 1.0);
    assert_eq!(g.layers[&id].outs[0].1, 0.0);
    assert!(g.layer_settled(l2));
    let _ = g.snapped(id, None, (b, u), RigidSnap::default(), (l2, 1.15), None);
    assert!(!g.easing(), "instant landing must not request another easing frame");

    // Clearing `instant` before `SETTLE` elapses (scroller stops) must not rewind `to` below 1.0.
    assert!(2.0 * frame < SETTLE);
    g.begin_frame(3.0 * frame, size);
    let l3 = g.layer(id, (b, u, 1.15), [0.0; 2], 0, false);
    assert_eq!(g.now[(l3 - 1) as usize].to, 1.0);
    assert!(g.layer_settled(l3) && g.layer_steady(l3));
    let _ = g.snapped(id, None, (b, u), RigidSnap::default(), (l3, 1.15), None);
    assert!(!g.easing());

    // Starting `instant` mid-ease finishes the ease immediately on that frame.
    g.begin_frame(1.0, size);
    let _ = g.layer(id, (c, u, 1.25), [0.0; 2], 0, false);
    g.begin_frame(1.0 + frame, size);
    let lc = g.layer(id, (c, u, 1.25), [0.0; 2], 0, false);
    let mid = g.now[(lc - 1) as usize].to;
    assert!(mid > 0.0 && mid < 1.0, "expected mid-ease before instant, got {mid}");
    g.begin_frame(1.0 + 2.0 * frame, size);
    let lc2 = g.layer(id, (c, u, 1.25), [0.0; 2], 0, true);
    assert_eq!(g.layers[&id].phase, LayerPhase::Rest { since: f64::NEG_INFINITY });
    assert_eq!(g.now[(lc2 - 1) as usize].to, 1.0);
    assert!(g.layer_settled(lc2));

    // Leaving a mid-ease rest on the same frame `instant` turns true records the eased weight
    // actually reached rather than 1.0.
    g.begin_frame(2.0, size);
    let _ = g.layer(id, (d, u, 1.35), [0.0; 2], 0, false);
    g.begin_frame(2.0 + frame, size);
    let _ = g.layer(id, (d, u, 1.35), [0.0; 2], 0, false);
    g.begin_frame(2.0 + 2.0 * frame, size);
    let _ = g.layer(id, (e, u, 1.45), [0.0; 2], 0, true);
    let d_weight = g.layers[&id]
        .outs
        .iter()
        .find(|(pose, _)| pose.rect == d)
        .map(|(_, w)| *w)
        .expect("previous mid-ease rest should be retained in outs");
    assert!(d_weight > 0.0 && d_weight < 1.0, "expected partial weight for d, got {d_weight}");
}

#[test]
fn scaled_card_in_moving_scroller_lands_without_settle_easing() {
    use crate::runtime::paint::PaintSlotExt as _;
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, Spring, col, el, row};

    #[derive(Clone, Copy)]
    struct State {
        card_scale: f32,
        outside_scale: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let fast = Spring::new(0.08, 0.0);
        let card = el()
            .key("card")
            .size(120.3, 80.3)
            .scale(s.card_scale)
            .scale_motion(fast)
            .fill(Color::WHITE)
            .child(el().size(40.3, 20.3).fill(Color::BLACK));
        let shelf = row()
            .key("shelf")
            .size(320.0, 120.0)
            .scroll_x()
            .child(el().size(220.0, 100.0))
            .child(card)
            .child(el().size(900.0, 100.0));
        let page = col()
            .key("page")
            .size(320.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(320.0, 180.0))
            .child(shelf)
            .child(el().size(320.0, 900.0));
        let outside = el()
            .key("outside")
            .size(60.3, 40.3)
            .scale(s.outside_scale)
            .scale_motion(fast)
            .fill(Color::WHITE);
        col().size(320.0, 320.0).child(outside).child(page)
    }

    let layer_to = |rt: &Runtime<State>, key: &str| -> Option<(f32, bool)> {
        let core = rt.core();
        let idx = core.tree.find_slot(|n| n.key.as_deref() == Some(key))?;
        let layer = core.paint.inh_cold_of(&core.paint.inh_scratch[idx]).snap_layer;
        if layer == 0 {
            return None;
        }
        let ps = core.paint.pixel_snap.get()?;
        let snap = ps.now.get((layer - 1) as usize)?;
        Some((snap.to, ps.layer_settled(layer)))
    };

    let dt = 1.0 / 120.0;
    let make = || {
        let mut rt = Runtime::new(
            State { card_scale: 1.05, outside_scale: 1.05 },
            view,
            (320.0, 320.0),
            Env::new(true, 2.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        // Position the card comfortably inside both viewports and let everything settle.
        rt.update(|_, tx| {
            tx.scroll_to_instant("page", 0.0, 100.0);
            tx.scroll_to_instant("shelf", 120.0, 0.0);
        });
        for _ in 0..4 {
            rt.frame(dt);
        }
        rt
    };

    // 1. Baseline: with both scrollers still, the card eases onto the grid (`0 < to < 1`).
    {
        let mut rt = make();
        rt.update(|s, _| s.card_scale = 1.17);
        let mut saw_partial = false;
        let mut saw_settled = false;
        for _ in 0..120 {
            rt.frame(dt);
            assert_eq!(rt.paint_keep_mismatches(), 0);
            if let Some((to, settled)) = layer_to(&rt, "card") {
                if to > 0.0 && to < 1.0 {
                    saw_partial = true;
                }
                if saw_partial && settled {
                    saw_settled = true;
                }
            }
        }
        assert!(saw_partial && saw_settled, "still scroller should ease scaled card over SETTLE");
    }

    // 2. Moving horizontal shelf or moving outer vertical page: the card lands directly at
    //    `to == 1.0` once its scale stops moving, while an unrelated card outside still eases.
    for (target_key, to_x, to_y) in [("shelf", 220.0, 0.0), ("page", 0.0, 180.0)] {
        let mut rt = make();
        rt.update(move |s, tx| {
            s.card_scale = 1.17;
            s.outside_scale = 1.17;
            tx.scroll_to_with(target_key, to_x, to_y, Spring::new(0.8, 0.0));
        });
        let mut saw_card_moving = false;
        let mut saw_card_settled_while_scrolling = false;
        let mut saw_outside_partial = false;
        for f in 0..120 {
            rt.frame(dt);
            assert_eq!(rt.paint_keep_mismatches(), 0, "{target_key} f={f}");
            let scrolling = rt.core().scrolling();
            if let Some((to, settled)) = layer_to(&rt, "card") {
                if to == 0.0 {
                    saw_card_moving = true;
                }
                if scrolling {
                    assert!(
                        to == 0.0 || to == 1.0,
                        "{target_key} f={f}: card inside moving scroller must not ease (to={to})",
                    );
                }
                if saw_card_moving && scrolling && settled {
                    saw_card_settled_while_scrolling = true;
                }
            }
            if let Some((to, _)) = layer_to(&rt, "outside")
                && to > 0.0
                && to < 1.0
            {
                saw_outside_partial = true;
            }
        }
        assert!(saw_card_moving, "{target_key}: expected card scale to move");
        assert!(
            saw_card_settled_while_scrolling,
            "{target_key}: expected card to land settled while scroller was still moving",
        );
        assert!(saw_outside_partial, "{target_key}: card outside scroller should still ease");

        // 3. Once scrolling has completely stopped, a later scale change eases normally again.
        for _ in 0..300 {
            if !rt.frame(dt) {
                break;
            }
        }
        assert!(!rt.core().scrolling(), "{target_key}: scroller should have come to rest");
        rt.update(|s, _| s.card_scale = 1.29);
        let mut saw_partial_after = false;
        for _ in 0..120 {
            rt.frame(dt);
            assert_eq!(rt.paint_keep_mismatches(), 0);
            if let Some((to, _)) = layer_to(&rt, "card")
                && to > 0.0
                && to < 1.0
            {
                saw_partial_after = true;
            }
        }
        assert!(saw_partial_after, "{target_key}: card should ease again after scroller stops");
    }
}
