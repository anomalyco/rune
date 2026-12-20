//! Unit tests for GPU-parity [`SpatialNode`] projection and fail-closed culling in `damaged::cull`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use super::super::hash::hash_spatial_nodes;
use super::super::{CullScratch, SpatialCullMode};
use crate::draw::{RunKind, RunPipeline, SpanRunPolicy, emit_culled_wide_runs, emit_span_draws};
use crate::{
    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LayerSpec, MAX_SPATIAL_NODES, NO_CLIP, SpatialNode,
    pack_kind_spatial, variant,
};

const UBER: SpatialCullMode = SpatialCullMode::UBER;
const FLAT_LAYERS: SpatialCullMode = SpatialCullMode { flatten_layers: true, clip_ancestors: true };
const FLAT_CORE: SpatialCullMode = SpatialCullMode { flatten_layers: true, clip_ancestors: false };

fn rect_inst(rect: [f32; 4], sid: u16) -> Instance {
    Instance {
        rect,
        fill: [0.3, 0.5, 0.7, 1.0],
        params: [0.0, pack_kind_spatial(Kind::Rect, sid), 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph_inst(rect: [f32; 4], angle: f32, sid: u16) -> Instance {
    Instance {
        rect,
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [angle, pack_kind_spatial(Kind::Glyph, sid), 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn shadow_inst(rect: [f32; 4], sigma: f32, sid: u16) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 0.5],
        params: [0.0, pack_kind_spatial(Kind::Shadow, sid), sigma, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn effect_inst(rect: [f32; 4], bleed: f32, sid: u16) -> Instance {
    Instance {
        rect,
        params: [0.0, pack_kind_spatial(Kind::Effect, sid), bleed, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sid: u16) -> Instance {
    Instance {
        rect,
        params: [8.0, pack_kind_spatial(Kind::BackdropBlur, sid), 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn runs_contain(runs: &[std::ops::Range<u32>], idx: u32) -> bool {
    runs.iter().any(|r| r.contains(&idx))
}

/// Independent exact-`f64` reference oracle modeling WGSL `base_vs` / `rect_fast` /
/// `glyph_compact*_unfaded` / `eval_spatial` directly without reusing production helpers.
fn oracle_may_hit_rect(
    inst: &Instance,
    nodes: &[SpatialNode],
    size: (u32, u32),
    damage: [i32; 4],
) -> bool {
    let finite_vs = |v: f32| (v.to_bits() & 0x7F80_0000) < 0x7100_0000;
    let vp_w = f64::from(size.0);
    let vp_h = f64::from(size.1);
    if vp_w <= 0.0 || vp_h <= 0.0 {
        return false;
    }
    let dx0 = f64::from(damage[0]).max(0.0).min(vp_w);
    let dy0 = f64::from(damage[1]).max(0.0).min(vp_h);
    let dx1 = f64::from(damage[2]).max(0.0).min(vp_w);
    let dy1 = f64::from(damage[3]).max(0.0).min(vp_h);
    if !(dx1 > dx0 && dy1 > dy0) {
        return false;
    }
    let Some(kind) = inst.kind() else {
        return true;
    };
    if !inst.rect.iter().all(|&v| finite_vs(v)) || !inst.clip.iter().all(|&v| finite_vs(v)) {
        return true;
    }
    let (rx, ry, rw, rh) = (
        f64::from(inst.rect[0]),
        f64::from(inst.rect[1]),
        f64::from(inst.rect[2]),
        f64::from(inst.rect[3]),
    );
    let (mut x0, mut y0, mut x1, mut y1) = match kind {
        Kind::Rect => {
            if !finite_vs(inst.params[2]) || inst.uv[2] < 0.0 || inst.uv[2].is_nan() {
                return true;
            }
            let g = 1.0 + f64::from(inst.params[2]) * 2.0;
            (rx - g, ry - g, rx + rw + g, ry + rh + g)
        }
        Kind::Shadow => {
            if !finite_vs(inst.params[2]) || inst.uv[2] < 0.0 || inst.uv[2].is_nan() {
                return true;
            }
            let g = 1.0 + f64::from(inst.params[2]) * 3.0;
            (rx - g, ry - g, rx + rw + g, ry + rh + g)
        }
        Kind::Glyph => {
            let angle = inst.params[0];
            if angle == 0.0 {
                (rx, ry, rx + rw, ry + rh)
            } else {
                if !finite_vs(angle) || rw < 0.0 || rh < 0.0 {
                    return true;
                }
                let (s, c) = f64::from(angle).sin_cos();
                let cx = rx + rw * 0.5;
                let cy = ry + rh * 0.5;
                let hw = (c.abs() * rw + s.abs() * rh) * 0.5;
                let hh = (s.abs() * rw + c.abs() * rh) * 0.5;
                (cx - hw, cy - hh, cx + hw, cy + hh)
            }
        }
        _ => return true,
    };
    if !(x1 > x0 && y1 > y0) {
        return false;
    }
    let c = inst.clip;
    let xl0 = c[0].abs() < 1.0e6;
    let yl0 = c[1].abs() < 1.0e6;
    let xl1 = c[2].abs() < 1.0e6;
    let yl1 = c[3].abs() < 1.0e6;
    if (xl0 && xl1 && c[2] <= c[0]) || (yl0 && yl1 && c[3] <= c[1]) {
        return false;
    }
    if xl0 { x0 = x0.max(f64::from(c[0]) - 0.5); }
    if yl0 { y0 = y0.max(f64::from(c[1]) - 0.5); }
    if xl1 { x1 = x1.min(f64::from(c[2]) + 0.5); }
    if yl1 { y1 = y1.min(f64::from(c[3]) + 0.5); }
    if !(x1 > x0 && y1 > y0) {
        return false;
    }
    let raw_sid = inst.spatial_id();
    let (mut cx0, mut cy0, mut cx1, mut cy1) = (dx0, dy0, dx1, dy1);
    let (ox, oy) = if raw_sid == 0 || usize::from(raw_sid) >= MAX_SPATIAL_NODES {
        (0.0, 0.0)
    } else if let Some(&sn0) = nodes.get(usize::from(raw_sid)) {
        if sn0.opacity.is_nan() || sn0.opacity <= 0.0 {
            return false;
        }
        if !finite_vs(sn0.offset[0]) || !finite_vs(sn0.offset[1]) {
            return true;
        }
        let mut cur = usize::from(raw_sid);
        for _ in 0..4 {
            let sn = nodes.get(cur).copied().unwrap_or(SpatialNode::IDENTITY);
            if !sn.clip.iter().all(|&v| finite_vs(v)) {
                return true;
            }
            if sn.clip[2] <= sn.clip[0] || sn.clip[3] <= sn.clip[1] {
                return false;
            }
            cx0 = cx0.max(f64::from(sn.clip[0]) - 0.5);
            cy0 = cy0.max(f64::from(sn.clip[1]) - 0.5);
            cx1 = cx1.min(f64::from(sn.clip[2]) + 0.5);
            cy1 = cy1.min(f64::from(sn.clip[3]) + 0.5);
            if !(cx1 > cx0 && cy1 > cy0) {
                return false;
            }
            let parent = ((sn.meta >> 8) & 0xFF) as usize;
            if parent == 0 {
                break;
            }
            cur = parent;
        }
        (f64::from(sn0.offset[0]), f64::from(sn0.offset[1]))
    } else {
        (0.0, 0.0)
    };
    let wx0 = x0 + ox;
    let wy0 = y0 + oy;
    let wx1 = x1 + ox;
    let wy1 = y1 + oy;
    wx1 > cx0 && wx0 < cx1 && wy1 > cy0 && wy0 < cy1
}

fn next_rng(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *state
}

#[test]
fn translated_spatial_node_culls_offscreen_and_keeps_onscreen() {
    let size = (400u32, 300u32);
    let damage = [[200, 100, 260, 160]];
    let nodes = [
        SpatialNode::IDENTITY,
        // Shifts local [210..240] offscreen to [-290..-260].
        SpatialNode { offset: [-500.0, 0.0], ..SpatialNode::IDENTITY },
        // Shifts local [10..40] into damage rect [210..240].
        SpatialNode { offset: [200.0, 0.0], ..SpatialNode::IDENTITY },
    ];
    let insts = [
        rect_inst([210.0, 110.0, 30.0, 30.0], 1),
        rect_inst([10.0, 110.0, 30.0, 30.0], 2),
        rect_inst([210.0, 110.0, 30.0, 30.0], 0),
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, layers) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("spatial cull");
    assert!(!layers);
    assert!(!runs_contain(&runs[0], 0), "shifted-offscreen rect must be culled");
    assert!(runs_contain(&runs[0], 1), "shifted-onscreen rect must be kept");
    assert!(runs_contain(&runs[0], 2), "identity onscreen rect must be kept");
}

#[test]
fn spatial_nodes_change_invalidates_cached_units_and_ignores_slot_zero() {
    let size = (400u32, 300u32);
    let damage = [[10, 10, 60, 60]];
    // Full 64-instance `UNIT_BLOCK` so verified-prefix hints genuinely skip block hashing on hit.
    let insts = [rect_inst([15.0, 15.0, 20.0, 20.0], 1); 64];
    let n_on = [SpatialNode::IDENTITY, SpatialNode::IDENTITY];
    let n_off = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [300.0, 0.0], ..SpatialNode::IDENTITY },
    ];
    let n_bogus_zero = [
        SpatialNode { offset: [999.0, 999.0], opacity: 0.0, ..SpatialNode::IDENTITY },
        SpatialNode::IDENTITY,
    ];
    let n_fade = [
        SpatialNode::IDENTITY,
        SpatialNode { fade: [0x1000, 0, 0, 0], ..SpatialNode::IDENTITY },
    ];
    let n_trailing_id = [SpatialNode::IDENTITY, SpatialNode::IDENTITY, SpatialNode::IDENTITY];
    assert_eq!(hash_spatial_nodes(&[]), None);
    assert_eq!(hash_spatial_nodes(&[SpatialNode::IDENTITY]), None);
    assert_eq!(hash_spatial_nodes(&n_on), hash_spatial_nodes(&n_bogus_zero));
    assert_ne!(hash_spatial_nodes(&n_on), hash_spatial_nodes(&n_off));
    assert_ne!(hash_spatial_nodes(&n_on), hash_spatial_nodes(&n_trailing_id));
    for word in 0..4 {
        let mut fade = [0u32; 4];
        fade[word] = 1 << (word + 1);
        let mutated = [SpatialNode::IDENTITY, SpatialNode { fade, ..SpatialNode::IDENTITY }];
        assert_ne!(hash_spatial_nodes(&n_on), hash_spatial_nodes(&mutated), "fade[{word}] must hash");
    }

    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let id = (insts.as_ptr().addr(), insts.len());

    scratch.set_pending_verified_prefix(0, 1, id, 0);
    let (r0, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_on, UBER)
        .expect("seed");
    assert!(runs_contain(&r0[0], 0));
    assert_eq!(scratch.full_rebuilds, 1);

    // Identical active slots with a modified slot 0 and matching stream_gen 1 -> 2 must hit cache.
    scratch.set_pending_verified_prefix(1, 2, id, insts.len());
    let (r1, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_bogus_zero, UBER)
        .expect("cache hit");
    assert!(runs_contain(&r1[0], 0));
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.skipped_blocks, 1);

    // Mutating slot 1 with a genuinely matching stream_gen 2 -> 3 hint must still full-rebuild.
    scratch.set_pending_verified_prefix(2, 3, id, insts.len());
    let (r2, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_off, UBER)
        .expect("invalidated");
    assert!(r2[0].is_empty());
    assert_eq!(scratch.full_rebuilds, 2);
    assert_eq!(scratch.skipped_blocks, 1);

    // Fade-only change on slot 1 invalidates cached units (matching `SpatialNode`'s full 48 B ABI).
    let _ = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_fade, UBER)
        .expect("fade invalidation");
    assert_eq!(scratch.full_rebuilds, 3);

    // Appending a trailing identity slot changes active slice length and invalidates cached units.
    let _ = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_on, UBER)
        .expect("back to n_on");
    assert_eq!(scratch.full_rebuilds, 4);
    let _ = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &n_trailing_id, UBER)
        .expect("trailing identity");
    assert_eq!(scratch.full_rebuilds, 5);

    // Dropping back to non-spatial (`&[]`) also invalidates cached spatial bounds.
    let (r3, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &[], UBER)
        .expect("non-spatial");
    assert!(runs_contain(&r3[0], 0));
    assert_eq!(scratch.full_rebuilds, 6);
}

#[test]
fn spatial_opacity_zero_and_nan_cull_while_ancestor_opacity_does_not() {
    let size = (200u32, 200u32);
    let damage = [[10, 10, 80, 80]];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { opacity: 0.0, ..SpatialNode::IDENTITY },
        SpatialNode { opacity: f32::NAN, ..SpatialNode::IDENTITY },
        SpatialNode { opacity: -0.25, ..SpatialNode::IDENTITY },
        // Child references ancestor 1 (opacity 0.0); `eval_spatial` checks `sn0.opacity` only.
        SpatialNode { opacity: 1.0, meta: 1 << 8, ..SpatialNode::IDENTITY },
    ];
    let insts = [
        rect_inst([20.0, 20.0, 20.0, 20.0], 1),
        rect_inst([20.0, 20.0, 20.0, 20.0], 2),
        rect_inst([20.0, 20.0, 20.0, 20.0], 3),
        rect_inst([20.0, 20.0, 20.0, 20.0], 4),
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("opacity");
    assert!(!runs_contain(&runs[0], 0));
    assert!(!runs_contain(&runs[0], 1));
    assert!(!runs_contain(&runs[0], 2));
    assert!(runs_contain(&runs[0], 3), "ancestor opacity must not cull child");
}

#[test]
fn spatial_fade_parent_walks_four_hops_and_terminates_on_cycles() {
    let size = (400u32, 400u32);
    let nodes = [
        SpatialNode::IDENTITY,
        // Hop chain 1 -> 2 -> 3 -> 4 -> 5 (5th hop is ignored by WGSL `depth < 4`).
        SpatialNode { meta: 2 << 8, clip: [0.0, 0.0, 300.0, 300.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 3 << 8, clip: [20.0, 20.0, 280.0, 280.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 4 << 8, clip: [40.0, 40.0, 200.0, 200.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 5 << 8, clip: [50.0, 50.0, 100.0, 100.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 0, clip: [350.0, 350.0, 380.0, 380.0], ..SpatialNode::IDENTITY },
        // Cycle 6 -> 7 -> 6.
        SpatialNode { meta: 7 << 8, clip: [10.0, 10.0, 120.0, 120.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 6 << 8, clip: [10.0, 10.0, 120.0, 120.0], ..SpatialNode::IDENTITY },
        // Self-cycle 8 -> 8 with non-intersecting damage.
        SpatialNode { meta: 8 << 8, clip: [250.0, 250.0, 290.0, 290.0], ..SpatialNode::IDENTITY },
    ];
    let insts = [
        rect_inst([0.0, 0.0, 300.0, 300.0], 1),
        rect_inst([0.0, 0.0, 300.0, 300.0], 6),
        rect_inst([0.0, 0.0, 300.0, 300.0], 8),
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(
            &mut fallback,
            &insts,
            size,
            &[[60, 60, 90, 90], [150, 150, 180, 180]],
            &nodes,
            UBER,
        )
        .expect("fade parent");
    // 4-hop intersection is [50..100]; 5th hop [350..380] is ignored.
    assert!(runs_contain(&runs[0], 0));
    assert!(!runs_contain(&runs[1], 0), "4th hop must clip out [150..180]");
    // Cycle 6 -> 7 -> 6 keeps [60..90] and skips [150..180].
    assert!(runs_contain(&runs[0], 1));
    assert!(!runs_contain(&runs[1], 1));
    // Self-cycle 8 misses both damage rects.
    assert!(!runs_contain(&runs[0], 2));
    assert!(!runs_contain(&runs[1], 2));
}

#[test]
fn sid_out_of_range_and_out_of_slice_fall_back_to_identity() {
    let size = (300u32, 300u32);
    let damage = [[20, 20, 60, 60]];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { opacity: 0.0, offset: [900.0, 900.0], ..SpatialNode::IDENTITY },
    ];
    let insts = [
        rect_inst([25.0, 25.0, 20.0, 20.0], 2),
        rect_inst([25.0, 25.0, 20.0, 20.0], 256),
        rect_inst([25.0, 25.0, 20.0, 20.0], u16::MAX),
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("sid identity");
    assert_eq!(runs[0], vec![0..3]);
}

#[test]
fn large_coords_rect_fast_collapse_and_non_finite_fail_closed() {
    let size = (300u32, 300u32);
    let damage = [[10, 10, 40, 40]];
    let exp_limit = f32::from_bits(0x7100_0000);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [-4_000_000.0, 0.0], ..SpatialNode::IDENTITY },
        SpatialNode { offset: [f32::NAN, 0.0], ..SpatialNode::IDENTITY },
        SpatialNode { offset: [exp_limit, 0.0], ..SpatialNode::IDENTITY },
        SpatialNode { clip: [0.0, 0.0, f32::INFINITY, 100.0], ..SpatialNode::IDENTITY },
        SpatialNode { clip: [0.0, 0.0, exp_limit, 100.0], ..SpatialNode::IDENTITY },
    ];
    // 0: `rect` > 2^22 fails closed.
    let over_limit = rect_inst([5_000_000.0, 15.0, 10.0, 10.0], 1);
    // 1: `Kind::Rect` whose `f32` quad collapses at 4_000_000.0 despite positive `f64` extent.
    let mut collapsed = rect_inst([4_000_000.0, 15.0, 0.01, 10.0], 1);
    collapsed.params[2] = -0.5;
    // 2: `Kind::Rect` with negative `uv[2]` inverted band clamp and zero `f32` extent fails closed.
    let mut banded = rect_inst([200.0, 200.0, 20.0, 20.0], 1);
    banded.uv = [15.0, 0.0, -5.0, 20.0];
    // 3: Non-finite `params[2]` fails closed.
    let mut nan_feather = rect_inst([200.0, 200.0, 10.0, 10.0], 1);
    nan_feather.params[2] = f32::NAN;
    // 4: Truly non-positive `Kind::Rect` (`grow = -199`) stays culled.
    let mut empty_rect = rect_inst([200.0, 200.0, 10.0, 10.0], 1);
    empty_rect.params[2] = -100.0;
    // 5: Collapsed `Kind::Glyph` with positive `rect.zw` fails closed for `glyph_compact*_unfaded`.
    let collapsed_glyph = glyph_inst([4_000_000.0, 15.0, 0.01, 10.0], 0.0, 1);
    // 6: Non-finite/exponent-limit offsets and clips fail closed.
    let bad_off_nan = rect_inst([200.0, 200.0, 10.0, 10.0], 2);
    let bad_off_exp = rect_inst([200.0, 200.0, 10.0, 10.0], 3);
    let bad_clip_inf = rect_inst([200.0, 200.0, 10.0, 10.0], 4);
    let bad_clip_exp = rect_inst([200.0, 200.0, 10.0, 10.0], 5);

    let mut scratch = CullScratch::default();
    let mut fallback = None;
    for (label, inst, expect_kept) in [
        ("over_limit", over_limit, true),
        ("collapsed_rect", collapsed, true),
        ("banded_rect", banded, true),
        ("nan_feather", nan_feather, true),
        ("empty_rect", empty_rect, false),
        ("collapsed_glyph", collapsed_glyph, true),
        ("bad_off_nan", bad_off_nan, true),
        ("bad_off_exp", bad_off_exp, true),
        ("bad_clip_inf", bad_clip_inf, true),
        ("bad_clip_exp", bad_clip_exp, true),
    ] {
        let (runs, _) = scratch
            .cull_instances_spatial(&mut fallback, &[inst], size, &damage, &nodes, UBER)
            .expect(label);
        assert_eq!(runs_contain(&runs[0], 0), expect_kept, "case {label}");
    }
}

#[test]
fn open_clip_edges_preserve_rect_fast_unshifted_semantics() {
    let size = (200u32, 200u32);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [-1.5e6, 0.0], ..SpatialNode::IDENTITY },
    ];
    let mut far = rect_inst([1.5e6, 20.0, 40.0, 20.0], 1);
    far.clip = [-1.0e6, 0.0, 1.0e6, 100.0];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(&mut fallback, &[far], size, &[[0, 0, 50, 50]], &nodes, UBER)
        .expect("open clip");
    assert!(runs_contain(&runs[0], 0));
}

#[test]
fn spatial_layers_preserve_blur_shadow_inheritance_and_flattening() {
    let size = (400u32, 300u32);
    let nodes = [
        SpatialNode::IDENTITY,
        // Shifts child at [0..20] off-viewport to [-45..-25]; blur sigma=12 bleeds 36 px to +11.
        SpatialNode { offset: [-45.0, 0.0], ..SpatialNode::IDENTITY },
        // Shifts child at [10..30] to [210..230].
        SpatialNode { offset: [200.0, 0.0], ..SpatialNode::IDENTITY },
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;

    // 1. Blurred layer with off-viewport spatial child whose blur bleeds into [0..12].
    let blurred = [
        Instance::begin_layer([0.0; 4], NO_CLIP, LayerSpec { blur: 12.0, ..Default::default() }),
        rect_inst([0.0, 20.0, 20.0, 20.0], 1),
        Instance::end_layer(),
    ];
    let (r_blur_hit, layers_hit) = scratch
        .cull_instances_spatial(&mut fallback, &blurred, size, &[[0, 0, 12, 80]], &nodes, UBER)
        .expect("blur hit");
    assert!(layers_hit);
    assert_eq!(r_blur_hit[0], vec![0..3]);
    let (r_blur_miss, _) = scratch
        .cull_instances_spatial(&mut fallback, &blurred, size, &[[300, 200, 350, 250]], &nodes, UBER)
        .expect("blur miss");
    assert!(r_blur_miss[0].is_empty());

    // 2. Drop-shadow layer under active spatial nodes fails closed to full viewport.
    let mut ds = Instance::begin_layer([0.0; 4], [0.0, 0.0, 40.0, 40.0], LayerSpec::default());
    ds.params[3] = LAYER_DROP_SHADOW_PARAM;
    let drop_shadow = [ds, rect_inst([10.0, 10.0, 10.0, 10.0], 0), Instance::end_layer()];
    let (r_ds, _) = scratch
        .cull_instances_spatial(&mut fallback, &drop_shadow, size, &[[350, 250, 390, 290]], &nodes, UBER)
        .expect("drop shadow");
    assert_eq!(r_ds[0], vec![0..3]);

    // 3. Tagged `Kind::Layer` (sid=2) propagates to untagged child (`sid=0`) and collapses paired.
    let tagged_layer = [
        Instance::begin_layer([0.0; 4], NO_CLIP, LayerSpec::default()).with_spatial_id(2),
        rect_inst([10.0, 20.0, 20.0, 20.0], 0),
        Instance::end_layer(),
    ];
    let (r_tag, _) = scratch
        .cull_instances_spatial(&mut fallback, &tagged_layer, size, &[[205, 15, 235, 45]], &nodes, UBER)
        .expect("tagged layer");
    assert_eq!(r_tag[0], vec![0..3]);

    // 4. Plain inline layer clip: FX clips in window space, `flatten_layers` leaves local clip un-applied.
    let inline = [
        Instance::begin_layer([0.0, 0.0, 100.0, 100.0], [0.0, 0.0, 100.0, 100.0], LayerSpec::default()),
        rect_inst([10.0, 20.0, 20.0, 20.0], 2),
        Instance::end_layer(),
    ];
    let (r_fx, _) = scratch
        .cull_instances_spatial(&mut fallback, &inline, size, &[[205, 15, 235, 45]], &nodes, UBER)
        .expect("inline fx");
    assert!(r_fx[0].is_empty(), "FX inline scissor clips in window space");
    let (r_flat, _) = scratch
        .cull_instances_spatial(&mut fallback, &inline, size, &[[205, 15, 235, 45]], &nodes, FLAT_LAYERS)
        .expect("inline flat");
    assert_eq!(r_flat[0], vec![1..2], "flattened layer clip is local-space so shifted child stays");

    // 5. Unmatched `Kind::Layer` and stray `Kind::LayerEnd` fail closed to `None` (unculled).
    let unclosed = [
        Instance::begin_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, LayerSpec::default()),
        rect_inst([10.0, 10.0, 10.0, 10.0], 2),
    ];
    assert!(scratch
        .cull_instances_spatial(&mut fallback, &unclosed, size, &[[0, 0, 50, 50]], &nodes, UBER)
        .is_none());
    let stray_end = [rect_inst([10.0, 10.0, 10.0, 10.0], 2), Instance::end_layer()];
    assert!(scratch
        .cull_instances_spatial(&mut fallback, &stray_end, size, &[[0, 0, 50, 50]], &nodes, UBER)
        .is_none());
}

#[test]
fn effect_and_backdrop_blur_cull_untagged_and_fail_closed_when_tagged() {
    let size = (400u32, 300u32);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [900.0, 900.0], opacity: 0.0, ..SpatialNode::IDENTITY },
    ];
    let insts = [
        effect_inst([10.0, 10.0, 20.0, 20.0], 4.0, 0),
        blur_inst([10.0, 10.0, 20.0, 20.0], 0),
        effect_inst([10.0, 10.0, 20.0, 20.0], 4.0, 1),
        blur_inst([10.0, 10.0, 20.0, 20.0], 1),
    ];
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &[[300, 200, 350, 250]], &nodes, UBER)
        .expect("effects");
    assert!(!runs_contain(&runs[0], 0));
    assert!(!runs_contain(&runs[0], 1));
    assert!(runs_contain(&runs[0], 2), "tagged Effect must fail closed");
    assert!(runs_contain(&runs[0], 3), "tagged BackdropBlur must fail closed");
}

#[test]
fn randomized_spatial_cull_never_drops_oracle_visible_instance() {
    let mut rng = 0x5EED_CAFE_1234_5678u64;
    let rand_f = |rng: &mut u64, lo: f32, hi: f32| {
        let u = (next_rng(rng) >> 40) as f32 / ((1u32 << 24) as f32);
        lo + u * (hi - lo)
    };
    let size = (320u32, 240u32);
    let mut scratch = CullScratch::default();
    let mut fallback = None;
    for _trial in 0..32 {
        let node_count = 2 + (next_rng(&mut rng) as usize % 8);
        let mut nodes = vec![SpatialNode::IDENTITY; node_count];
        for n in 1..node_count {
            let parent = if (next_rng(&mut rng) & 3) == 0 {
                (next_rng(&mut rng) as usize % node_count) as u32
            } else {
                0
            };
            let cx0 = rand_f(&mut rng, -100.0, 300.0);
            let cy0 = rand_f(&mut rng, -100.0, 220.0);
            let clip = if (next_rng(&mut rng) & 1) == 0 {
                NO_CLIP
            } else {
                [cx0, cy0, cx0 + rand_f(&mut rng, -20.0, 250.0), cy0 + rand_f(&mut rng, -20.0, 200.0)]
            };
            let opacity = match next_rng(&mut rng) & 7 {
                0 => 0.0,
                1 => f32::NAN,
                _ => 1.0,
            };
            nodes[n] = SpatialNode {
                offset: [rand_f(&mut rng, -400.0, 400.0), rand_f(&mut rng, -300.0, 300.0)],
                opacity,
                meta: parent << 8,
                clip,
                fade: [0; 4],
            };
        }
        let mut insts = Vec::with_capacity(48);
        for _ in 0..48 {
            let sid = match next_rng(&mut rng) & 15 {
                0 => 0,
                1 => 256,
                _ => (next_rng(&mut rng) as u16) % (node_count as u16),
            };
            let r = [
                rand_f(&mut rng, -200.0, 400.0),
                rand_f(&mut rng, -200.0, 300.0),
                rand_f(&mut rng, -4.0, 80.0),
                rand_f(&mut rng, -4.0, 80.0),
            ];
            let mut inst = match next_rng(&mut rng) % 4 {
                0 => rect_inst(r, sid),
                1 => glyph_inst(r, 0.0, sid),
                2 => glyph_inst([r[0], r[1], r[2].abs(), r[3].abs()], rand_f(&mut rng, -std::f32::consts::PI, std::f32::consts::PI), sid),
                _ => shadow_inst(r, rand_f(&mut rng, 0.0, 12.0), sid),
            };
            if (next_rng(&mut rng) & 3) == 0 {
                let x = rand_f(&mut rng, -200.0, 400.0);
                let y = rand_f(&mut rng, -200.0, 300.0);
                inst.clip = [x, y, x + rand_f(&mut rng, -10.0, 200.0), y + rand_f(&mut rng, -10.0, 200.0)];
            }
            insts.push(inst);
        }
        let rx = (next_rng(&mut rng) as i32).rem_euclid(260);
        let ry = (next_rng(&mut rng) as i32).rem_euclid(180);
        let damage = [rx, ry, rx + 60, ry + 60];
        let (runs, _) = scratch
            .cull_instances_spatial(&mut fallback, &insts, size, &[damage], &nodes, UBER)
            .expect("oracle trial");
        for (i, inst) in insts.iter().enumerate() {
            if oracle_may_hit_rect(inst, &nodes, size, damage) {
                assert!(
                    runs_contain(&runs[0], i as u32),
                    "false cull on inst {i}: {inst:?}, damage={damage:?}"
                );
            }
        }
    }
}

#[test]
fn incremental_patch_and_prefix_retain_spatial_bounds_without_full_rebuild() {
    let size = (400u32, 300u32);
    let damage = [[200, 10, 260, 60]];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [200.0, 0.0], ..SpatialNode::IDENTITY },
    ];
    let mut insts: Vec<Instance> = (0..128usize)
        .map(|_| rect_inst([10.0, 20.0, 20.0, 20.0], 0))
        .collect();
    // Move slot 70 (block 1) into `damage` via spatial node 1.
    insts[70] = rect_inst([10.0, 20.0, 20.0, 20.0], 1);

    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let id = (insts.as_ptr().addr(), insts.len());
    scratch.set_pending_verified_prefix(0, 10, id, 0);
    let (r0, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("seed");
    assert_eq!(r0[0], vec![70..71]);
    assert_eq!(scratch.full_rebuilds, 1);

    // Patch block 1 while spatial table is unchanged and block 0 is certified clean.
    insts[70] = rect_inst([10.0, 200.0, 20.0, 20.0], 1);
    insts[71] = rect_inst([15.0, 20.0, 20.0, 20.0], 1);
    scratch.set_pending_verified_prefix(10, 11, id, 64);
    let (r1, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("patch");
    assert_eq!(r1[0], vec![71..72]);
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.patched_blocks, 1);

    // Grow stream with certified prefix 64; rebuilt suffix must retain spatial projection.
    insts.resize(160, rect_inst([10.0, 200.0, 20.0, 20.0], 0));
    insts[150] = rect_inst([12.0, 20.0, 20.0, 20.0], 1);
    let id2 = (insts.as_ptr().addr(), insts.len());
    scratch.set_pending_verified_prefix(11, 12, id2, 64);
    let (r2, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("grow");
    assert!(runs_contain(&r2[0], 71));
    assert!(runs_contain(&r2[0], 150));
    assert!(!runs_contain(&r2[0], 70));
    assert_eq!(scratch.full_rebuilds, 1);

    let mut fresh = CullScratch::default();
    let mut fresh_fb = None;
    let (rf, _) = fresh
        .cull_instances_spatial(&mut fresh_fb, &insts, size, &damage, &nodes, UBER)
        .expect("fresh");
    assert_eq!(r2[0], rf[0]);
    assert_eq!(scratch.units, fresh.units);
}


#[test]
fn flat_core_ignores_disjoint_fade_parent_ancestor_clips_and_invalidates_on_toggle() {
    let size = (400u32, 400u32);
    let damage = [[15, 15, 55, 55]];
    let nodes = [
        SpatialNode::IDENTITY,
        // Immediate node clip covers [0..100], while its `fade_parent` (slot 2) is disjoint.
        SpatialNode { meta: 2 << 8, clip: [0.0, 0.0, 100.0, 100.0], ..SpatialNode::IDENTITY },
        SpatialNode { meta: 0, clip: [250.0, 250.0, 320.0, 320.0], ..SpatialNode::IDENTITY },
    ];
    let insts = [rect_inst([20.0, 20.0, 20.0, 20.0], 1)];
    let mut scratch = CullScratch::default();
    let mut fallback = None;

    // Uber shaders walk `fade_parent` via `eval_spatial`, so the disjoint parent culls the child.
    let (r_uber, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, UBER)
        .expect("uber");
    assert!(r_uber[0].is_empty());
    assert_eq!(scratch.full_rebuilds, 1);

    // `Uber::FlatCore` runs `rect_fast.wgsl`, reading only the immediate node; child must stay.
    let (r_flat, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, FLAT_CORE)
        .expect("flat core");
    assert_eq!(r_flat[0], vec![0..1]);
    assert_eq!(scratch.full_rebuilds, 2, "toggling clip_ancestors must invalidate cache");

    // Repeated `FLAT_CORE` call hits cache without rebuilding.
    let (r_flat2, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &damage, &nodes, FLAT_CORE)
        .expect("flat core hit");
    assert_eq!(r_flat2[0], vec![0..1]);
    assert_eq!(scratch.full_rebuilds, 2);
}

#[test]
fn culled_wide_runs_preserve_full_span_pipeline_and_lcd_classification() {
    // 64 offscreen fast rects + 1 visible fast rect at idx 64 (`x = 1.5e6`, `offset = -1.5e6`,
    // open `±1e6` clip edges) + 1 visible gradient at idx 65.
    let size = (200u32, 200u32);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [-1.5e6, 0.0], ..SpatialNode::IDENTITY },
    ];
    let mut insts = vec![rect_inst([0.0, -500.0, 20.0, 10.0], 0); 64];
    let mut vis_rect = rect_inst([1.5e6, 20.0, 40.0, 20.0], 1);
    vis_rect.clip = [-1.0e6, 0.0, 1.0e6, 100.0];
    insts.push(vis_rect);
    let mut grad = rect_inst([10.0, 20.0, 20.0, 20.0], 0);
    grad.params[1] = Kind::Gradient.as_f32();
    insts.push(grad);

    let mut scratch = CullScratch::default();
    let mut fallback = None;
    let (runs, _) = scratch
        .cull_instances_spatial(&mut fallback, &insts, size, &[[0, 0, 60, 60]], &nodes, UBER)
        .expect("cull 0..66");
    assert_eq!(runs[0], vec![64..66]);

    let mut kinds = vec![RunKind::RectFast; 65];
    kinds.push(RunKind::Other);
    let mut ready = [false; variant::PINNED_SLOTS];
    ready[variant::PINNED_SLOT_RECT_FAST] = true;

    let collect_raw = |span: std::ops::Range<u32>| {
        let mut out = Vec::new();
        emit_span_draws(&kinds, span, Some(ready), false, false, SpanRunPolicy::Standard, |r, s| {
            out.push((r, s));
        });
        out
    };
    assert_eq!(collect_raw(0..66), vec![(0..65, RunPipeline::PinnedRectFast), (65..66, RunPipeline::General)]);
    assert_eq!(collect_raw(64..66), vec![(64..66, RunPipeline::General)]);

    let mut culled = Vec::new();
    let mut resolve_calls = 0usize;
    emit_culled_wide_runs(
        &kinds,
        0..66,
        Some(ready),
        false,
        false,
        SpanRunPolicy::Standard,
        Some(&runs[0]),
        |full_run, _| {
            resolve_calls += 1;
            (full_run.start, full_run.end)
        },
        |sub_run, slot, full_run| culled.push((sub_run, full_run.0..full_run.1, slot)),
    );
    assert_eq!(resolve_calls, 2);
    assert_eq!(
        culled,
        vec![
            (64..65, 0..65, RunPipeline::PinnedRectFast),
            (65..66, 65..66, RunPipeline::General),
        ]
    );

    // LCD pass: preserve `full_run = 0..65` so `resolve_lcd` still sees the offscreen `Rect` at 64.
    let mut lcd_kinds = vec![RunKind::LcdGlyph; 64];
    lcd_kinds.push(RunKind::Rect);
    let mut lcd_out = Vec::new();
    emit_culled_wide_runs(
        &lcd_kinds,
        0..65,
        None,
        true,
        false,
        SpanRunPolicy::Standard,
        Some(&[0..32, 32..64]),
        |full_run, _| (full_run.start, full_run.end),
        |sub_run, slot, full_run| lcd_out.push((sub_run, full_run.0..full_run.1, slot)),
    );
    assert_eq!(lcd_out, vec![(0..64, 0..65, RunPipeline::Lcd)]);
}

#[test]
fn culled_wide_runs_resolves_pipeline_lazily_once_per_full_run() {
    let mut kinds = vec![RunKind::RectFast; 1024];
    kinds.push(RunKind::Other);
    kinds.extend(std::iter::repeat_n(RunKind::RectFast, 1024));
    let mut ready = [false; variant::PINNED_SLOTS];
    ready[variant::PINNED_SLOT_RECT_FAST] = true;

    // 50 disjoint visible ranges inside `0..1024`, none in `1024..2049`.
    let mut visible: Vec<std::ops::Range<u32>> = (0..50u32).map(|k| (k * 4)..(k * 4 + 2)).collect();
    let mut resolves = Vec::new();
    let mut emitted = Vec::new();
    emit_culled_wide_runs(
        &kinds,
        0..2049,
        Some(ready),
        false,
        false,
        SpanRunPolicy::Standard,
        Some(&visible),
        |full_run, slot| {
            let token = resolves.len();
            resolves.push((full_run.clone(), slot));
            token
        },
        |sub_run, slot, token| emitted.push((sub_run, slot, token)),
    );
    assert_eq!(resolves, vec![(0..1024, RunPipeline::PinnedRectFast)]);
    assert_eq!(emitted.len(), 50);
    assert!(emitted.iter().all(|(_, slot, token)| *slot == RunPipeline::PinnedRectFast && *token == 0));

    // Empty `visible_runs` resolves zero pipelines.
    let mut empty_resolves = 0usize;
    emit_culled_wide_runs(
        &kinds,
        0..2049,
        Some(ready),
        false,
        false,
        SpanRunPolicy::Standard,
        Some(&[]),
        |_, _| empty_resolves += 1,
        |_, _, _| unreachable!("no visible ranges"),
    );
    assert_eq!(empty_resolves, 0);

    // Adding one visible range in `1025..2049` resolves that second full run once too.
    visible.push(1500..1504);
    resolves.clear();
    emitted.clear();
    emit_culled_wide_runs(
        &kinds,
        0..2049,
        Some(ready),
        false,
        false,
        SpanRunPolicy::Standard,
        Some(&visible),
        |full_run, slot| {
            let token = resolves.len();
            resolves.push((full_run.clone(), slot));
            token
        },
        |sub_run, slot, token| emitted.push((sub_run, slot, token)),
    );
    assert_eq!(
        resolves,
        vec![
            (0..1024, RunPipeline::PinnedRectFast),
            (1025..2049, RunPipeline::PinnedRectFast),
        ]
    );
    assert_eq!(emitted.last(), Some(&(1500..1504, RunPipeline::PinnedRectFast, 1)));
}
