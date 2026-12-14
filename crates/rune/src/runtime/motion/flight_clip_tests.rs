use super::*;

fn blend_clip(
    from_pt: [f32; 4],
    dest_pt: [f32; 4],
    travel: [f32; 2],
    viewport: (f32, f32),
) -> [f32; 4] {
    blend_seen(
        Seen { clip: from_pt, fade: [0.0; 4], fade_origin: NO_CLIP },
        Seen { clip: dest_pt, fade: [0.0; 4], fade_origin: NO_CLIP },
        travel,
        viewport,
    )
    .clip
}

#[test]
fn blend_clip_unclipped_to_clipped_and_back() {
    let vp = (400.0, 300.0);
    let grid = [60.0, 60.0, 400.0, 300.0];
    assert_eq!(blend_clip(NO_CLIP, grid, [0.0, 0.0], vp), [0.0, 0.0, 400.0, 300.0]);
    assert_eq!(blend_clip(NO_CLIP, grid, [0.5, 0.5], vp), [30.0, 30.0, 400.0, 300.0]);
    assert_eq!(blend_clip(NO_CLIP, grid, [1.0, 1.0], vp), grid);
    // Overshoot clamps to destination without tightening past it.
    assert_eq!(blend_clip(NO_CLIP, grid, [1.2, -0.1], vp), [60.0, 0.0, 400.0, 300.0]);
    // Identical clips pass straight through untouched.
    assert_eq!(blend_clip(NO_CLIP, NO_CLIP, [0.5, 0.5], vp), NO_CLIP);
    assert_eq!(blend_clip(grid, grid, [0.5, 0.5], vp), grid);
    // Reverse flight opens smoothly and restores NO_CLIP at t = 1.
    assert_eq!(blend_clip(grid, NO_CLIP, [0.0, 0.0], vp), [60.0, 60.0, NO_CLIP[2], NO_CLIP[3]]);
    assert_eq!(blend_clip(grid, NO_CLIP, [0.5, 0.5], vp), [30.0, 30.0, NO_CLIP[2], NO_CLIP[3]]);
    assert_eq!(blend_clip(grid, NO_CLIP, [1.0, 1.0], vp), NO_CLIP);
}

#[test]
fn blend_clip_between_adjacent_panes_never_inverts() {
    let vp = (400.0, 300.0);
    let left = [0.0, 0.0, 200.0, 300.0];
    let right = [200.0, 0.0, 400.0, 300.0];
    let mid = blend_clip(left, right, [0.5, 0.5], vp);
    assert_eq!(mid, [100.0, 0.0, 300.0, 300.0]);
    assert!(mid[2] > mid[0]);
}

#[test]
fn clip_scale_conversion_preserves_unbounded_edges() {
    assert_eq!(clip_px_to_pt(NO_CLIP, 2.0), NO_CLIP);
    assert_eq!(clip_pt_to_px(NO_CLIP, 2.0), NO_CLIP);
    assert_eq!(clip_px_to_pt([120.0, 120.0, 800.0, 600.0], 2.0), [60.0, 60.0, 400.0, 300.0]);
    assert_eq!(clip_pt_to_px([60.0, 60.0, 400.0, 300.0], 2.0), [120.0, 120.0, 800.0, 600.0]);
}

#[test]
fn blend_seen_carries_source_fade_and_anchors_shared_viewport_edges() {
    let vp = (400.0, 300.0);
    let grid = Seen {
        clip: [60.0, 60.0, 400.0, 300.0],
        fade: [16.0; 4],
        fade_origin: [60.0, 60.0, 400.0, 300.0],
    };
    // Out of soft-edged grid into unfaded window: frame 0 matches source on all 4 edges.
    let out0 = blend_seen(grid, Seen::UNCLIPPED, [0.0, 0.0], vp);
    assert_eq!(out0, grid);
    let out_mid = blend_seen(grid, Seen::UNCLIPPED, [0.5, 0.5], vp);
    assert_eq!(out_mid.clip, [30.0, 30.0, 400.0, 300.0]);
    assert_eq!(out_mid.fade, [8.0; 4]);
    assert_eq!(out_mid.fade_origin, [30.0, 30.0, 400.0, 300.0]);
    assert_eq!(blend_seen(grid, Seen::UNCLIPPED, [1.0, 1.0], vp), Seen::UNCLIPPED);

    // Into soft-edged grid from unfaded window: shared right/bottom edges start at 0, not 16.
    let in0 = blend_seen(Seen::UNCLIPPED, grid, [0.0, 0.0], vp);
    assert_eq!(in0.clip, [0.0, 0.0, 400.0, 300.0]);
    assert_eq!(in0.fade, [0.0; 4]);
    let in_mid = blend_seen(Seen::UNCLIPPED, grid, [0.5, 0.5], vp);
    assert_eq!(in_mid.clip, [30.0, 30.0, 400.0, 300.0]);
    assert_eq!(in_mid.fade, [8.0; 4]);
    assert_eq!(in_mid.fade_origin, [30.0, 30.0, 400.0, 300.0]);
    assert_eq!(blend_seen(Seen::UNCLIPPED, grid, [1.0, 1.0], vp), grid);
}

#[test]
fn blend_seen_fade_kinds_and_stops_scale_roundtrip() {
    let vp = (400.0, 300.0);
    let stop = crate::render::STOP_FADE_BIAS;
    let from = Seen {
        clip: [0.0, 60.0, 60.0, 300.0],
        fade: [-8.0, stop + 8.0, 8.0, stop + 12.0],
        fade_origin: [0.0, 60.0, 60.0, 300.0],
    };
    let dest = Seen {
        clip: [60.0, 60.0, 400.0, 300.0],
        fade: [16.0, -16.0, stop + 16.0, 0.0],
        fade_origin: [60.0, 60.0, 400.0, NO_CLIP[3]],
    };
    let mid = blend_seen(from, dest, [0.5, 0.5], vp);
    // Destination kind wins where destination has a fade; source kind holds where dest is 0.
    assert_eq!(mid.fade, [12.0, -12.0, stop + 12.0, stop + 6.0]);
    assert_eq!(mid.fade_origin, [30.0, 60.0, 230.0, 300.0]);

    // Scale conversion preserves linear and STOP_FADE_BIAS tags across HiDPI scales.
    let px = [32.0, -24.0, stop + 16.0, 0.0];
    let pt = fade_px_to_pt(px, 2.0);
    assert_eq!(pt, [16.0, -12.0, stop + 8.0, 0.0]);
    assert_eq!(pt.map(|w| fade_edge_pt_to_px(w, 2.0)), px);
    // Sub-ULP explicit-stop extent never collapses onto `STOP_FADE_BIAS` itself.
    let tiny = tag_fade(stop + 16.0, 1e-4);
    assert!(tiny > 0.0 && tiny < 1.0);
}

#[test]
fn apply_preserves_bitwise_dest_at_non_dyadic_scale_and_tracks_live_drawn() {
    let mut clips = FlightClips::default();
    let id = NodeId(7);
    let scale = 1.5f32;
    let dest_px = [90.0, 90.0, 600.0, 450.0];
    let dest_fade_px = [24.0; 4];
    let dest_origin_px = [90.0, 90.0, 600.0, 450.0];
    let same_from = Seen {
        clip: clip_px_to_pt(dest_px, scale),
        fade: fade_px_to_pt(dest_fade_px, scale),
        fade_origin: clip_px_to_pt(dest_origin_px, scale),
    };
    clips.set(id, same_from, None);

    let mut pinh_clips = (dest_px, dest_px);
    let mut pcold = InhCold {
        fade: dest_fade_px,
        fade_origin: dest_origin_px,
        paint_fade: dest_fade_px,
        paint_fade_origin: dest_origin_px,
        ..InhCold::DEFAULT
    };
    clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
    assert_eq!(pinh_clips.0.map(f32::to_bits), dest_px.map(f32::to_bits));
    assert_eq!(pcold.fade.map(f32::to_bits), dest_fade_px.map(f32::to_bits));
    assert_eq!(pcold.fade_origin.map(f32::to_bits), dest_origin_px.map(f32::to_bits));

    // Non-live apply (`paint_at_scale`) leaves `drawn` unchanged (using isolated pass state).
    clips.set(id, Seen::UNCLIPPED, None);
    let before_drawn = clips.drawn(id).unwrap();
    let (mut non_live_clips, mut non_live_cold) = (pinh_clips, pcold);
    clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), false, &mut non_live_clips, &mut non_live_cold);
    assert_eq!(clips.drawn(id).unwrap(), before_drawn);
    clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
    let after_drawn = clips.drawn(id).unwrap();
    assert!((after_drawn.fade[0] - 8.0).abs() < 1e-4);
}

#[test]
fn flight_clips_retains_and_releases_explicit_fade_stops() {
    let mut clips = FlightClips::default();
    let id = NodeId(9);
    let stops = [1234.0, 5678.0];
    let other = [4321.0, 8765.0];
    let stop_seen = Seen {
        clip: [0.0, 60.0, 280.0, 260.0],
        fade: [0.0, crate::render::STOP_FADE_BIAS + 20.0, 0.0, 0.0],
        fade_origin: [NO_CLIP[0], 60.0, NO_CLIP[2], NO_CLIP[3]],
    };
    assert!(has_stop_fade(stop_seen.fade));
    assert!(!has_stop_fade([16.0, -16.0, 0.0, 0.0]));
    assert_eq!(clips.fade_stops(), None);
    assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), None);

    clips.set(id, stop_seen, Some(stops));
    assert_eq!(clips.fade_stops(), Some(stops));
    assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, stops), None);
    assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), Some(stops));
    assert_eq!(clips.drawn_with_stops(id), Some((stop_seen, Some(stops), Some(stops))));

    // Unfaded destination mid-flight: differs from `other` -> isolates flight's own curve.
    let mut pinh_clips = (NO_CLIP, NO_CLIP);
    let mut pcold = InhCold::DEFAULT;
    clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
    let mid_drawn = clips.drawn(id).unwrap();
    assert!(has_stop_fade(mid_drawn.fade));
    assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, stops), None);
    assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, other), Some(stops));
    assert_eq!(clips.drawn_with_stops(id), Some((mid_drawn, Some(stops), Some(stops))));

    // Non-live apply (`paint_at_scale`) with a stop-faded destination leaves live state intact.
    let stop_dest_fade = [0.0, crate::render::STOP_FADE_BIAS + 16.0, 0.0, 0.0];
    let mut stop_clips = ([0.0, 40.0, 280.0, 260.0], [0.0, 40.0, 280.0, 260.0]);
    let mut stop_cold = InhCold {
        fade: stop_dest_fade,
        fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
        paint_fade: stop_dest_fade,
        paint_fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
        ..InhCold::DEFAULT
    };
    clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), false, &mut stop_clips, &mut stop_cold);
    assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, other), Some(stops));

    // Live apply into a stop-faded destination yields to the destination's curve.
    stop_clips = ([0.0, 40.0, 280.0, 260.0], [0.0, 40.0, 280.0, 260.0]);
    stop_cold = InhCold {
        fade: stop_dest_fade,
        fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
        paint_fade: stop_dest_fade,
        paint_fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
        ..InhCold::DEFAULT
    };
    clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), true, &mut stop_clips, &mut stop_cold);
    let dest_stop_drawn = clips.drawn(id).unwrap();
    assert_eq!(clips.isolated_fade_stops(id, dest_stop_drawn.fade, other), None);
    assert_eq!(clips.fade_stops(), Some(stops));
    assert_eq!(clips.drawn_with_stops(id), Some((dest_stop_drawn, None, Some(stops))));

    // Reaching t = 1 against an unfaded destination clears the stop tag.
    pinh_clips = (NO_CLIP, NO_CLIP);
    pcold = InhCold::DEFAULT;
    clips.apply(id, [1.0, 1.0], 1.0, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
    assert_eq!(clips.isolated_fade_stops(id, pcold.fade, other), None);

    clips.keep(&[]);
    assert_eq!(clips.fade_stops(), None);
    assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), None);
    assert_eq!(clips.drawn_with_stops(id), None);
}
