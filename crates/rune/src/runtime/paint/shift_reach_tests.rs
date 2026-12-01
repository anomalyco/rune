use super::*;

fn quad(kind: f32, p0: f32, p2: f32) -> Instance {
    Instance { rect: [100.0, 100.0, 40.0, 20.0], params: [p0, kind, p2, 0.0], clip: [0.0, 0.0, 400.0, 600.0], ..bytemuck::Zeroable::zeroed() }
}

/// dev's per-instance pad in `note_painted`, transcribed.
fn dev_reach(q: &Instance) -> [f32; 4] {
    let pad = if q.params[1] == crate::render::KIND_SHADOW { q.params[2] * 3.0 + 2.0 } else { 2.0 };
    [q.rect[0] - pad, q.rect[1] - pad, q.rect[0] + q.rect[2] + pad, q.rect[1] + q.rect[3] + pad]
}

#[test]
fn reach_covers_softness_bleed_and_turned_glyphs_and_never_shrinks() {
    use crate::render::{KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SEGMENT, KIND_SHADOW};
    for q in [quad(KIND_RECT, 0.0, 0.0), quad(KIND_RECT, 1.0, 0.5), quad(KIND_SHADOW, 0.0, 6.0), quad(KIND_GLYPH, 0.0, 0.0),
        quad(KIND_SEGMENT, 1.5, 1.0), quad(KIND_IMAGE, 0.0, 1.0)] {
        assert_eq!(reach(&q), dev_reach(&q), "{:?}", q.params);
    }
    // A soft edge of 10 px reaches 1 + 2 * 10 past the rect, where dev stopped at 2.
    let soft = quad(KIND_RECT, 0.0, 10.0);
    assert_eq!(reach(&soft), [79.0, 79.0, 161.0, 141.0]);
    // An effect slot's bleed.
    let effect = quad(KIND_EFFECT, 0.0, 24.0);
    assert_eq!(reach(&effect), [75.0, 75.0, 165.0, 145.0]);
    // A glyph turned a quarter turn about its centre stands 40 tall.
    let turned = quad(KIND_GLYPH, std::f32::consts::FRAC_PI_2, 0.0);
    let r = reach(&turned);
    assert!(r[1] <= 90.0 + 1e-3 && r[3] >= 130.0 - 1e-3, "{r:?}");
    assert!(dev_reach(&turned)[1] > 90.0);
}

#[test]
fn a_shifted_copy_moves_every_point_and_only_inner_clips() {
    use crate::render::{KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SEGMENT};
    let plan = |flags: u8| ShiftPlan {
        mode: ShiftMode::Visible, ddx: 0.0, ddy: -24.0, ddx_px: 0.0, ddy_px: -24.0, shift_x: 0.0, shift_y: -24.0,
        outer_clip: [0.0, 0.0, 400.0, 600.0], outer_paint_clip: [0.0, 0.0, 400.0, 600.0], outer_group_rect: [0.0; 4],
        group_rect_moved: false, inh_base: 0, inh_full: 0, flags,
    };
    let shifted = |q: Instance, flags: u8| { let mut q = q; shift_instance(&mut q, &plan(flags)); q };
    let wrapped = Instance { border: [12.0, 34.0, 50.0, 60.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..quad(KIND_IMAGE, 0.0, 1.0) };
    assert_eq!(shifted(wrapped, 0).border, [12.0, 10.0, 50.0, 60.0], "a wrapped image's placement moves with it");
    let outline = Instance { radii: [101.5, 116.0, 0.75, 1.5], ..quad(KIND_GLYPH, 0.0, 0.0) };
    assert_eq!(shifted(outline, 0).radii, [101.5, 92.0, 0.75, 1.5], "an outline glyph's pen moves with it");
    let segment = Instance { radii: [100.0, 104.0, 140.0, 118.0], ..quad(KIND_SEGMENT, 1.5, 1.0) };
    assert_eq!(shifted(segment, 0).radii, [100.0, 80.0, 140.0, 94.0]);
    // Must not change: the rect moves, the outer clip stays, an inner clip edge moves.
    let rect = quad(KIND_RECT, 0.0, 0.0);
    let moved = shifted(rect, 0);
    assert_eq!((moved.rect, moved.clip), ([100.0, 76.0, 40.0, 20.0], rect.clip));
    let inner = Instance { clip: [0.0, 50.0, 400.0, 600.0], ..rect };
    assert_eq!(shifted(inner, INNER_CLIP).clip, [0.0, 26.0, 400.0, 600.0]);
    assert_eq!(shifted(inner, 0).clip, inner.clip);
}

