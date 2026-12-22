//! Unit tests for pooled `TrisScratch`, the uniform-color fast path, and slot-indexed
//! undirected-edge anti-aliasing in `shape::tris`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::Color;
use rune_core::fx::FxHashMap;
use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use crate::render::Instance;
use crate::runtime::paint::blend::premul;
use crate::shape::{Op, Shape, TrisOp};

use super::super::{RectSnap, pts_local_on_grid, push_shape, push_triangles};
use super::{
    ACTIVE_TRIM_CAP, ACTIVE_TRIM_EDGE_CAP, EdgeSlot, KeptTri, MAX_RETAINED_CAP,
    MAX_RETAINED_EDGE_CAP, TRIS_REST_EPOCH, TRIS_SCRATCH, TrisScratch, park_scratch,
    push_ready_tris_at, push_tris_wide, release_tris_scratch, trim_tris_scratch, with_tris_scratch,
};

const CLIP: [f32; 4] = [0.0_f32, 0.0_f32, 256.0_f32, 256.0_f32];
const FADE: [f32; 4] = [1.0_f32, 2.0_f32, 3.0_f32, 4.0_f32];
const K1: [f32; 2] = [1.0_f32, 1.0_f32];

type ScratchStats = [(usize, usize); 4]; // [palette, edges, edge_slots, kept]

fn scratch_stats() -> Option<ScratchStats> {
    TRIS_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.palette.len(), s.palette.capacity()), (s.edges.len(), s.edges.capacity()),
                (s.edge_slots.len(), s.edge_slots.capacity()), (s.kept.len(), s.kept.capacity()),
            ])
        })
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 { TRIS_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }
fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color { Color { r, g, b, a } }
fn id_pt(p: [f32; 2]) -> [f32; 2] { p }

fn unit_quad(side: f32) -> [[f32; 2]; 6] {
    [[0.0_f32, 0.0_f32], [side, 0.0_f32], [side, side], [0.0_f32, 0.0_f32], [side, side], [0.0_f32, side]]
}

fn fill_dirty(s: &mut TrisScratch) {
    s.palette.push([1.0_f32; 4]); s.edges.insert(([0, 0], [1, 0]), 0);
    s.edge_slots.push(EdgeSlot { unique: true }); s.kept.push(KeptTri { tri: 0, edges: [0, 0, 0] });
}

fn assert_empty_scratch(s: &TrisScratch) { assert!(s.palette.is_empty() && s.edges.is_empty() && s.edge_slots.is_empty() && s.kept.is_empty()); }

fn assert_cleared(s: ScratchStats) { assert_eq!(s.map(|(len, _)| len), [0_usize; 4]); }

fn inst_bits(i: &Instance) -> [[u32; 4]; 8] {
    [
        i.rect.map(f32::to_bits), i.radii.map(f32::to_bits), i.fill.map(f32::to_bits),
        i.border.map(f32::to_bits), i.params.map(f32::to_bits), i.uv.map(f32::to_bits),
        i.clip.map(f32::to_bits), i.fade,
    ]
}

fn vec_bits(items: &[Instance]) -> Vec<[[u32; 4]; 8]> { items.iter().map(inst_bits).collect() }

/// Verbatim baseline `Op::Tris` + `ready_triangles` oracle.
#[allow(clippy::too_many_arguments)]
fn ref_push_ready_tris(
    out: &mut Vec<Instance>, points: &[[f32; 2]], colors: &[Color], k: [f32; 2], quantize: bool,
    opacity: f32, srgb: bool, clip: [f32; 4], fade: [f32; 4], unshiftable: &mut bool,
    at: impl Fn([f32; 2]) -> [f32; 2],
) {
    if colors.is_empty() || points.len() < 3 { return; }
    let palette: Vec<[f32; 4]> = colors.iter().map(|&c| premul(c, opacity, srgb)).collect();
    if palette.iter().all(|f| f[3] <= 0.0005_f32) { return; }
    *unshiftable |= !pts_local_on_grid(points, k, quantize);
    let count = points.len() / 3;
    let finite = |p: [f32; 2]| p[0].is_finite() && p[1].is_finite();
    let quant = |p: [f32; 2]| [(p[0] * 64.0_f32).round() as i64, (p[1] * 64.0_f32).round() as i64];
    let edge = |u: [i64; 2], v: [i64; 2]| if u <= v { (u, v) } else { (v, u) };
    let mut edges: FxHashMap<([i64; 2], [i64; 2]), u32> =
        FxHashMap::with_capacity_and_hasher(count * 3, Default::default());
    let (mut kept, mut fills) = (Vec::with_capacity(count), Vec::with_capacity(count));
    for ti in 0..count {
        let fill = palette[ti.min(palette.len() - 1)];
        if fill[3] <= 0.0005_f32 { continue; }
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !finite(a) || !finite(b) || !finite(c) { continue; }
        let (qa, qb, qc) = (quant(a), quant(b), quant(c));
        *edges.entry(edge(qa, qb)).or_insert(0) += 1;
        *edges.entry(edge(qb, qc)).or_insert(0) += 1;
        *edges.entry(edge(qc, qa)).or_insert(0) += 1;
        kept.push(([base, base + 1, base + 2], (qa, qb, qc)));
        fills.push(fill);
    }
    let tris: Vec<([usize; 3], u32)> = kept.into_iter().map(|(idx, (qa, qb, qc))| {
        let aa = u32::from(edges[&edge(qa, qb)] == 1)
            | (u32::from(edges[&edge(qb, qc)] == 1) << 1)
            | (u32::from(edges[&edge(qc, qa)] == 1) << 2);
        (idx, aa)
    }).collect();
    push_triangles(out, points, &tris, true, at, |i| fills[i], clip, fade);
}

#[allow(clippy::too_many_arguments)]
fn assert_parity(
    label: &str, points: &[[f32; 2]], colors: &[Color], k: [f32; 2], quantize: bool, opacity: f32, srgb: bool,
) -> (Vec<Instance>, bool) {
    let (mut got, mut want, mut got_u, mut want_u) = (Vec::new(), Vec::new(), false, false);
    push_ready_tris_at(&mut got, points, colors, k, quantize, opacity, srgb, CLIP, FADE, &mut got_u, id_pt);
    ref_push_ready_tris(&mut want, points, colors, k, quantize, opacity, srgb, CLIP, FADE, &mut want_u, id_pt);
    assert_eq!(got_u, want_u, "{label}: unshiftable mismatch");
    assert_eq!(vec_bits(&got), vec_bits(&want), "{label}: instance bit mismatch");
    if !colors.is_empty() && points.len() >= 3 {
        let palette: Vec<[f32; 4]> = colors.iter().map(|&c| premul(c, opacity, srgb)).collect();
        let last = palette.len() - 1;
        let mut wide = Vec::new();
        push_tris_wide(&mut wide, points, points.len() / 3, CLIP, FADE, &id_pt, &|ti| palette[ti.min(last)]);
        assert_eq!(vec_bits(&wide), vec_bits(&want), "{label}: wide fallback bit mismatch");
    }
    (got, got_u)
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    *state = x;
    x
}

fn rand_color(seed: &mut u64, clear_mod: u64, alpha: f32) -> Color {
    let ch = |s: &mut u64| ((next_u64(s) % 5) as f32) * 0.25_f32;
    rgba(ch(seed), ch(seed), ch(seed), if next_u64(seed) % clear_mod == 0 { 0.0_f32 } else { alpha })
}

#[test]
fn empty_short_invisible_and_single_triangle_skip_tls_parking() {
    release_tris_scratch();
    assert!(scratch_stats().is_none());
    let tri = [[0.0_f32, 0.0_f32], [10.0, 0.0], [0.0, 10.0]];
    let off = [[1.0_f32 / 128.0_f32, 0.0], [10.0, 0.0], [0.0, 10.0]];
    for (lbl, pts, cols, op, srgb) in [
        ("empty", &[][..], &[Color::WHITE][..], 1.0_f32, false),
        ("two_pts", &tri[..2], &[Color::WHITE][..], 1.0_f32, false),
        ("no_colors", &off[..], &[][..], 1.0_f32, false),
        ("alpha_cutoff", &off[..], &[rgba(1.0, 0.0, 0.0, 1.0)][..], 0.0005_f32, false),
        ("multi_clear", &off[..], &[rgba(1.0, 0.0, 0.0, 0.0), rgba(0.0, 1.0, 0.0, 0.0004)][..], 1.0_f32, true),
    ] {
        let (out, u) = assert_parity(lbl, pts, cols, K1, false, op, srgb);
        assert!(out.is_empty() && !u, "{lbl}");
    }
    let (out, u) = assert_parity("trailing_visible", &off, &[Color::TRANSPARENT, Color::WHITE], K1, false, 1.0, false);
    assert!(out.is_empty() && u);
    let (out, _) = assert_parity("above_cutoff", &tri, &[rgba(0.25, 0.5, 0.75, 0.0006)], K1, true, 1.0, false);
    assert_eq!((out.len(), out[0].params[0] as u32), (1, 0b111_u32));
    assert_eq!(assert_parity("nan_alpha", &tri, &[rgba(0.5, 0.5, 0.5, f32::NAN)], K1, true, 1.0, false).0.len(), 1);
    let (out, _) = assert_parity("collapsed_edge", &[[4.0_f32, 4.0], [4.001, 4.001], [12.0, 4.0]], &[Color::WHITE], K1, true, 1.0, false);
    assert_eq!((out.len(), out[0].params[0] as u32), (1, 0b001_u32));
    assert!(assert_parity("point_deg", &[[4.0_f32, 4.0]; 3], &[Color::WHITE], K1, true, 1.0, false).0.is_empty());
    assert!(assert_parity("nan_pt", &[[f32::NAN, 0.0_f32], [5.0, 0.0], [0.0, 5.0]], &[Color::WHITE], K1, true, 1.0, false).0.is_empty());
    let tail = [[0.0_f32, 0.0], [4.0, 0.0], [0.0, 4.0], [1.0_f32 / 128.0_f32, 0.0], [2.0, 0.0]];
    let (out, u) = assert_parity("trailing_pts", &tail, &[Color::WHITE], K1, false, 1.0, false);
    assert!(out.len() == 1 && u && scratch_stats().is_none());

    let mut fixed = Shape::new();
    fixed.fixed_arity = true;
    fixed.ops.push(Op::Tris(Box::new(TrisOp { points: tri.to_vec(), colors: vec![Color::TRANSPARENT] })));
    let mut fixed_out = Vec::new();
    push_shape(&mut fixed_out, &fixed, [3.0, 5.0], K1, 1.0, 1.0, RectSnap::Exact { origin: [3.0, 5.0] }, None, 1.0, false, CLIP, FADE, None);
    assert_eq!(fixed_out.len(), 1);
    assert_eq!(fixed_out[0].rect.map(f32::to_bits), [3.0_f32, 5.0_f32, 0.0_f32, 0.0_f32].map(f32::to_bits));
    assert!(scratch_stats().is_none());
}

#[test]
fn uniform_quad_winding_non_manifold_degenerate_and_multi_color_parity() {
    release_tris_scratch();
    let (red, blue) = (rgba(1.0, 0.0, 0.0, 0.8), rgba(0.0, 0.0, 1.0, 0.6));
    let quad_opp = [[0.0_f32, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 0.0], [20.002, 19.998], [0.0, 20.0]];
    let (out, _) = assert_parity("quad_opp", &quad_opp, &[red, red, red], K1, true, 1.0, true);
    assert_eq!((out.len(), out[0].params[0] as u32, out[1].params[0] as u32), (2, 0b011_u32, 0b110_u32));
    let warm = scratch_stats().expect("uniform quad warms TLS");
    assert_eq!(warm[0], (0, 0));
    assert_cleared(warm);

    let quad_same = [[0.0_f32, 0.0], [20.0, 0.0], [20.0, 20.0], [20.0, 20.0], [0.0, 0.0], [0.0, 20.0]];
    let (out, _) = assert_parity("quad_same", &quad_same, &[red], K1, true, 1.0, false);
    assert_eq!((out[0].params[0] as u32, out[1].params[0] as u32), (0b011_u32, 0b110_u32));

    let fan3 = [
        [0.0_f32, 0.0], [10.0, 0.0], [5.0, 8.0],
        [10.0, 0.0], [0.0, 0.0], [5.0, -8.0],
        [0.0, 0.0], [10.0, 0.0], [2.0, 4.0],
    ];
    let (out, _) = assert_parity("non_manifold_3", &fan3, &[red, blue], K1, true, 1.0, false);
    assert_eq!(out.iter().map(|i| i.params[0] as u32).collect::<Vec<u32>>(), [0b110_u32; 3]);

    let neighbors = [
        [0.0_f32, 0.0], [10.0, 0.0], [10.0, 10.0],
        [0.0, 0.0], [10.0, 10.0], [0.0, 10.0],
        [0.0, 0.0], [10.0, 0.0], [f32::INFINITY, 1.0],
    ];
    let (out, _) = assert_parity("clear_inf_neighbors", &neighbors, &[red, Color::TRANSPARENT, blue], K1, true, 1.0, false);
    assert_eq!((out.len(), out[0].params[0] as u32), (1, 0b111_u32));

    let dup_col = [[0.0_f32, 0.0], [5.0, 0.0], [10.0, 0.0], [0.0, 0.0], [5.0, 0.0], [10.0, 0.0]];
    assert!(assert_parity("dup_collinear", &dup_col, &[red], K1, true, 1.0, false).0.is_empty());
    assert_eq!(assert_parity("single_collinear", &dup_col[..3], &[red], K1, true, 1.0, false).0.len(), 1);

    let sz = [rgba(0.0, 0.25, 0.5, 1.0), rgba(-0.0, 0.25, 0.5, 1.0)];
    let (sz_lin, _) = assert_parity("signed_zero_lin", &quad_opp, &sz, K1, true, 1.0, false);
    assert_ne!(sz_lin[0].fill[0].to_bits(), sz_lin[1].fill[0].to_bits());
    assert_parity("signed_zero_srgb", &quad_opp, &sz, K1, true, 1.0, true);
    assert_parity("multi_nan_alpha", &quad_opp, &[rgba(0.5, 0.2, 0.1, f32::NAN), Color::TRANSPARENT], K1, true, 1.0, false);
    assert_eq!(assert_parity("uniform_prefix_tail", &quad_opp, &[red, red, blue], K1, false, 0.5, true).0.len(), 2);
    let (clr, clr_u) = assert_parity("clear_prefix_tail", &quad_opp, &[rgba(1.0, 0.0, 0.0, 0.0), rgba(0.0, 1.0, 0.0, 0.0), Color::WHITE], K1, false, 1.0, false);
    assert!(clr.is_empty() && clr_u);
    let extreme = [[f32::MAX, 0.0_f32], [0.0, f32::MAX], [-f32::MAX, 0.0], [f32::MAX, 0.0], [0.0, f32::MAX], [1.0, 1.0]];
    assert_eq!(assert_parity("extreme_finite", &extreme, &[red, blue], K1, true, 1.0, false).0.len(), 2);

    let shape = Shape::new().triangles(quad_opp, [red, blue]);
    let (mut got_s, mut ref_s, mut ref_u) = (Vec::new(), Vec::new(), false);
    let turn = (0.35_f32, [5.0_f32, 7.0_f32]);
    let (sin, cos) = turn.0.sin_cos();
    let snap = RectSnap::Window { origin_pt: None, s: 1.0, rigid: [0.0, 0.0], shift: [0.0, 0.0] };
    let flags = push_shape(&mut got_s, &shape, [2.0, 4.0], [1.5, 2.0], 1.5, 1.5, snap, Some(turn), 0.75, true, CLIP, FADE, None);
    ref_push_ready_tris(&mut ref_s, &quad_opp, &[red, blue], [1.5, 2.0], false, 0.75, true, CLIP, FADE, &mut ref_u, |p| {
        let (dx, dy) = (2.0_f32 + p[0] * 1.5_f32 - turn.1[0], 4.0_f32 + p[1] * 2.0_f32 - turn.1[1]);
        [turn.1[0] + cos * dx - sin * dy, turn.1[1] + sin * dx + cos * dy]
    });
    assert!(flags.unshiftable && flags.unquantized_tri && !flags.clip_culled);
    assert_eq!(vec_bits(&got_s), vec_bits(&ref_s));

    let prefix = inst_bits(&got_s[0]);
    push_shape(&mut got_s, &shape, [2.0, 4.0], [1.5, 2.0], 1.5, 1.5, RectSnap::Exact { origin: [2.0, 4.0] }, None, 1.0, false, CLIP, FADE, None);
    assert_eq!((got_s.len(), inst_bits(&got_s[0])), (4, prefix));
    release_tris_scratch();
}

#[test]
fn randomized_parity_and_cold_warm_reentrant_determinism() {
    release_tris_scratch();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let (mut pts, mut colors) = (Vec::new(), Vec::new());
    for case in 0_usize..120 {
        pts.clear();
        colors.clear();
        let tris = if case == 119 { ACTIVE_TRIM_CAP + 40 } else { (next_u64(&mut seed) % 18) as usize };
        for _ in 0..(tris * 3 + (next_u64(&mut seed) % 3) as usize) {
            let tag = next_u64(&mut seed) % 40;
            let p = match tag {
                0 => [f32::NAN, 1.0_f32],
                1 => [0.0_f32, f32::NEG_INFINITY],
                _ => {
                    let jit = if next_u64(&mut seed) % 8 == 0 { 1.0_f32 / 128.0_f32 } else { 0.0_f32 };
                    [((next_u64(&mut seed) % 5) as f32) * 4.0_f32 + jit, ((next_u64(&mut seed) % 5) as f32) * 4.0_f32]
                }
            };
            pts.push(p);
        }
        let n_colors = (next_u64(&mut seed) % 8) as usize;
        let uniform = next_u64(&mut seed) % 3 == 0;
        let base_c = rand_color(&mut seed, 6, 0.8_f32);
        for _ in 0..n_colors {
            colors.push(if uniform { base_c } else { rand_color(&mut seed, 4, 0.7_f32) });
        }
        assert_parity("rand", &pts, &colors, K1, case % 2 == 0, if case % 11 == 0 { 0.0_f32 } else { 0.9_f32 }, case % 3 == 0);
    }

    let quad = unit_quad(8.0_f32);
    let inner_m = [[1.0_f32, 1.0], [5.0, 1.0], [3.0, 6.0], [1.0, 1.0], [3.0, 6.0], [0.0, 4.0]];
    let (c0, c1) = (rgba(0.8, 0.2, 0.1, 1.0), rgba(0.1, 0.4, 0.9, 0.7));
    let shift = |p: [f32; 2]| [p[0] + 3.0_f32, p[1] - 2.0_f32];
    let (mut want_o, mut want_ou, mut want_i, mut want_iu) = (Vec::new(), false, Vec::new(), false);
    ref_push_ready_tris(&mut want_o, &quad, &[c0], K1, true, 1.0, false, CLIP, FADE, &mut want_ou, shift);
    ref_push_ready_tris(&mut want_i, &inner_m, &[c0, c1], K1, true, 0.75, true, CLIP, FADE, &mut want_iu, id_pt);

    release_tris_scratch();
    for pass in 0_u8..2 {
        assert_eq!(scratch_stats().is_some(), pass == 1);
        let (fired, inner_out, inner_u) = (Cell::new(false), RefCell::new(Vec::new()), Cell::new(false));
        let (mut outer_out, mut outer_u) = (Vec::new(), false);
        push_ready_tris_at(&mut outer_out, &quad, &[c0], K1, true, 1.0, false, CLIP, FADE, &mut outer_u, |p| {
            if !fired.replace(true) {
                let mut u = false;
                push_ready_tris_at(&mut inner_out.borrow_mut(), &inner_m, &[c0, c1], K1, true, 0.75, true, CLIP, FADE, &mut u, id_pt);
                inner_u.set(u);
            }
            shift(p)
        });
        assert!(fired.get() && outer_u == want_ou && inner_u.get() == want_iu);
        assert_eq!((vec_bits(&outer_out), vec_bits(inner_out.borrow().as_slice())), (vec_bits(&want_o), vec_bits(&want_i)));
    }
    release_tris_scratch();
}

#[test]
fn reentrant_checkout_clear_on_checkout_and_borrow_contention() {
    release_tris_scratch();
    with_tris_scratch(|outer| {
        assert!(scratch_stats().is_none());
        fill_dirty(outer);
        with_tris_scratch(|inner| {
            assert_empty_scratch(inner);
            inner.palette.push([0.5_f32; 4]);
            inner.edges.insert(([2, 2], [3, 3]), 0);
        });
        assert_eq!((outer.palette.len(), outer.edges.len(), outer.edge_slots.len(), outer.kept.len()), (1, 1, 1, 1));
        assert_cleared(scratch_stats().expect("inner parked cleared scratch"));
    });
    assert_cleared(scratch_stats().expect("slot retains cleared scratch"));

    release_tris_scratch();
    let mut dirty = TrisScratch::default();
    fill_dirty(&mut dirty);
    park_scratch(dirty, rest_epoch());
    with_tris_scratch(|s| assert_empty_scratch(s));

    let quad = unit_quad(6.0_f32);
    TRIS_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            assert_parity("contended_uniform", &quad, &[Color::WHITE], K1, true, 1.0, false);
            assert_parity("contended_multi", &quad, &[Color::WHITE, Color::BLACK], K1, true, 1.0, false);
            trim_tris_scratch();
            release_tris_scratch();
        })
        .expect("TLS available");
    release_tris_scratch();
}

fn assert_trim_rest_and_stale_epoch_lifecycle() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());
    let n = MAX_RETAINED_CAP + 128;
    let (mut pts, mut colors) = (Vec::with_capacity(n * 3), Vec::with_capacity(n));
    for i in 0..n {
        let x = (i as f32) * 10.0_f32;
        pts.extend_from_slice(&[[x, 0.0_f32], [x + 4.0_f32, 0.0_f32], [x, 4.0_f32]]);
        colors.push(rgba(((i % 7) as f32) * 0.1_f32, 0.5_f32, 0.25_f32, 1.0_f32));
    }
    assert_eq!(assert_parity("large_mesh", &pts, &colors, K1, true, 1.0, false).0.len(), n);

    let (max_e, trim_e) = (hash_usable_cap(MAX_RETAINED_EDGE_CAP), hash_usable_cap(ACTIVE_TRIM_EDGE_CAP));
    let warm = scratch_stats().expect("large mesh warms and parks capped scratch");
    assert_cleared(warm);
    assert!(warm[0].1 <= MAX_RETAINED_CAP && warm[0].1 > ACTIVE_TRIM_CAP);
    assert!(warm[3].1 <= MAX_RETAINED_CAP && warm[3].1 > ACTIVE_TRIM_CAP);
    assert!(warm[2].1 <= MAX_RETAINED_EDGE_CAP && warm[2].1 > ACTIVE_TRIM_EDGE_CAP);
    assert!(warm[1].1 <= max_e && warm[1].1 > trim_e);

    let epoch = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), epoch.wrapping_add(1));
    let trimmed = scratch_stats().expect("trimmed scratch stays parked");
    assert_cleared(trimmed);
    assert!(trimmed[0].1 <= ACTIVE_TRIM_CAP && trimmed[3].1 <= ACTIVE_TRIM_CAP);
    assert!(trimmed[2].1 <= ACTIVE_TRIM_EDGE_CAP && trimmed[1].1 <= trim_e);
    run_thread_trim_hooks();
    assert_eq!(scratch_stats(), Some(trimmed));

    let before_rest = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), before_rest.wrapping_add(1));
    assert!(scratch_stats().is_none());

    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_tris_scratch(|s| { s.palette.reserve(16); s.edges.reserve(32); s.edge_slots.reserve(32); s.kept.reserve(16); hook(); });
        assert!(scratch_stats().is_none());
    }
    let mut stale = TrisScratch::default();
    stale.kept.reserve(8);
    park_scratch(stale, rest_epoch().wrapping_sub(1));
    assert!(scratch_stats().is_none());
    run_thread_rest_hooks();
}

#[test]
fn trim_rest_hooks_large_mesh_cap_and_stale_epoch_rejection() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_trim_rest_and_stale_epoch_lifecycle).join().expect("fresh thread completed");
    #[cfg(target_arch = "wasm32")]
    assert_trim_rest_and_stale_epoch_lifecycle();
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_inside_checkout_leaves_slot_empty_and_usable() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    release_tris_scratch();
    let panicked = catch_unwind(AssertUnwindSafe(|| with_tris_scratch(|s| { fill_dirty(s); panic!("tris scratch unwind"); }))).is_err();
    assert!(panicked && scratch_stats().is_none());
    let quad = unit_quad(4.0_f32);
    assert_eq!(assert_parity("post_unwind", &quad, &[Color::WHITE], K1, true, 1.0, false).0.len(), 2);
    assert!(scratch_stats().is_some());
    release_tris_scratch();
}
