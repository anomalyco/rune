//! Bit-exact parity, steady-state reuse, and burst-trim tests for `LightningScratch`.

use super::*;
use crate::{ElectricParams, ElectricStyle, Fx, Shape};

fn caps(s: &LightningScratch) -> [usize; 7] {
    [
        s.paths[0].capacity(),
        s.paths[1].capacity(),
        s.paths[2].capacity(),
        s.mpd.a.capacity(),
        s.mpd.b.capacity(),
        s.blur.a.capacity(),
        s.blur.b.capacity(),
    ]
}

fn slot(v: &Vec<f32>) -> (usize, usize) {
    (v.as_ptr().addr(), v.capacity())
}

fn sorted_pair(p: &PingPong) -> [(usize, usize); 2] {
    let mut pair = [slot(&p.a), slot(&p.b)];
    pair.sort_unstable();
    pair
}

/// Captures backing pointers and capacities, canonicalizing ping-pong pairs so odd swap counts match.
fn snapshot(s: &LightningScratch) -> ([(usize, usize); MAX_STRANDS], [(usize, usize); 2], [(usize, usize); 2]) {
    ([slot(&s.paths[0]), slot(&s.paths[1]), slot(&s.paths[2])], sorted_pair(&s.mpd), sorted_pair(&s.blur))
}

fn assert_vec4_bits_eq(got: &[[f32; 4]], want: &[[f32; 4]], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: length mismatch");
    for (idx, (g, w)) in got.iter().zip(want).enumerate() {
        assert_eq!(g.map(f32::to_bits), w.map(f32::to_bits), "{label}: mismatch at vec4 {idx}");
    }
}

#[test]
fn electric_with_scratch_matches_fresh_bits_across_variants_sizes_and_seeds() {
    let mut scratch = LightningScratch::default();
    let cases = [
        ("border-large", ElectricParams { style: ElectricStyle::Border, strands: 3, glow: 8.0, frequency: 4.5, forks: 1.0, ..Default::default() }, Shape::rounded(0.0, 0.0, 800.0, 400.0, 12.0)),
        ("arc-large", ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [900.0, 220.0] }, strands: 3, glow: 6.0, frequency: 6.0, forks: 1.0, ..Default::default() }, Shape::rounded(0.0, 0.0, 100.0, 100.0, 4.0)),
        ("charged-large", ElectricParams { strands: 3, glow: 5.0, ..ElectricParams::charged() }, Shape::rounded(10.0, 20.0, 600.0, 240.0, 16.0)),
        ("border-nonfinite", ElectricParams { style: ElectricStyle::Border, amplitude: f32::MAX, frequency: f32::INFINITY, speed: f32::NAN, glow: f32::INFINITY, forks: 1.0, flicker: f32::NAN, fork_len: -5.0, strands: 3, ..Default::default() }, Shape::rounded(0.0, 0.0, 300.0, 150.0, 8.0)),
        ("arc-small-1", ElectricParams { style: ElectricStyle::Arc { a: [4.0, 8.0], b: [28.0, 12.0] }, strands: 1, glow: 2.0, forks: 1.0, ..Default::default() }, Shape::rounded(0.0, 0.0, 40.0, 40.0, 0.0)),
        ("arc-zap", ElectricParams { style: ElectricStyle::Arc { a: [0.0, 10.0], b: [260.0, 40.0] }, strands: 3, glow: 4.0, forks: 1.0, zap: Some(0.4), ..Default::default() }, Shape::rounded(0.0, 0.0, 260.0, 50.0, 0.0)),
        ("border-no-glow", ElectricParams { style: ElectricStyle::Border, strands: 2, glow: 0.0, forks: 0.8, ..Default::default() }, Shape::rounded(0.0, 0.0, 120.0, 60.0, 6.0)),
        ("border-flat", ElectricParams { style: ElectricStyle::Border, amplitude: 0.0, strands: 2, glow: 5.0, forks: 1.0, ..Default::default() }, Shape::rounded(0.0, 0.0, 90.0, 50.0, 2.0)),
        ("border-zero-rect", ElectricParams { style: ElectricStyle::Border, strands: 2, glow: 5.0, ..Default::default() }, Shape::rounded(0.0, 0.0, 0.0, 0.0, 0.0)),
        ("charged-small", ElectricParams::charged(), Shape::rounded(0.0, 0.0, 32.0, 20.0, 4.0)),
    ];
    let prefix = [[1.25f32, -2.5, 3.75, -0.0], [0.5, 0.25, 0.125, 4.0]];
    for (name, params, shape) in cases {
        for reduced in [false, true] {
            for seed in [0u32, 3, 42, u32::MAX] {
                for t in [0.0f32, 0.03, 0.42, 1.7, 9.5, f32::NAN] {
                    let mut got = prefix.to_vec();
                    let mut want = prefix.to_vec();
                    let xf_got = electric_with_scratch(&params, shape, t, seed, reduced, &mut got, &mut scratch);
                    let xf_want = electric(&params, shape, t, seed, reduced, &mut want);
                    assert_eq!(xf_got.map(f32::to_bits), xf_want.map(f32::to_bits), "{name} r={reduced} s={seed} t={t}");
                    assert_vec4_bits_eq(&got, &want, name);
                }
            }
        }
    }
}

#[test]
fn scratch_starts_empty_and_reuses_allocations_on_steady_or_smaller_calls() {
    let mut scratch = LightningScratch::default();
    assert_eq!(caps(&scratch), [0; 7]);

    let mut data = Vec::new();
    let warm_shape = Shape::rounded(0.0, 0.0, 800.0, 400.0, 0.0);
    let warm_border = ElectricParams { style: ElectricStyle::Border, strands: 3, glow: 8.0, frequency: 4.0, forks: 1.0, ..Default::default() };
    electric_with_scratch(&warm_border, warm_shape, 0.25, 7, false, &mut data, &mut scratch);
    assert!(caps(&scratch).into_iter().all(|c| c > 0), "expected all 7 scratch buffers to warm: {:?}", caps(&scratch));
    let warm = snapshot(&scratch);

    let follow_ups = [
        (warm_border, warm_shape),
        (ElectricParams { style: ElectricStyle::Border, strands: 2, glow: 5.0, frequency: 2.4, ..Default::default() }, Shape::rounded(0.0, 0.0, 200.0, 100.0, 8.0)),
        (ElectricParams { style: ElectricStyle::Border, strands: 1, glow: 0.0, frequency: 1.5, ..Default::default() }, Shape::rounded(0.0, 0.0, 60.0, 40.0, 0.0)),
        (ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [600.0, 0.0] }, strands: 3, glow: 6.0, frequency: 8.0, ..Default::default() }, warm_shape),
        (ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [40.0, 0.0] }, strands: 1, glow: 2.0, frequency: 2.0, ..Default::default() }, warm_shape),
        (ElectricParams::charged(), Shape::rounded(0.0, 0.0, 300.0, 120.0, 6.0)),
    ];
    for step in 0..16u32 {
        let (params, shape) = &follow_ups[step as usize % follow_ups.len()];
        data.clear();
        electric_with_scratch(params, *shape, step as f32 * 0.13, step, false, &mut data, &mut scratch);
        assert_eq!(snapshot(&scratch), warm, "scratch reallocated or grew on steady step {step}");
    }
}

#[test]
fn scratch_clear_and_finish_frame_drop_burst_capacity() {
    let mut scratch = LightningScratch::default();
    let mut data = Vec::new();
    let huge_shape = Shape::rounded(0.0, 0.0, 2000.0, 2000.0, 0.0);
    let huge_border = ElectricParams { style: ElectricStyle::Border, strands: 3, glow: 16.0, frequency: 80.0, ..Default::default() };
    let small_shape = Shape::rounded(0.0, 0.0, 20.0, 20.0, 0.0);
    let small_border = ElectricParams { style: ElectricStyle::Border, strands: 1, glow: 4.0, frequency: 2.4, ..Default::default() };
    let tiny_arc = ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [20.0, 0.0] }, strands: 1, glow: 2.0, ..Default::default() };

    scratch.begin_frame();
    electric_with_scratch(&huge_border, huge_shape, 0.5, 1, false, &mut data, &mut scratch);
    scratch.finish_frame();
    let burst = caps(&scratch);
    let burst_snap = snapshot(&scratch);
    assert!(burst[0] >= 2048 && burst[1] >= 2048 && burst[2] >= 2048);
    assert!(burst[3] >= 32_768 && burst[4] >= 32_768);
    assert!(burst[5] >= 2048 && burst[6] >= 2048);

    // Mixing a huge layer and a tiny layer in the same frame preserves the frame peak (no thrash).
    scratch.begin_frame();
    data.clear();
    electric_with_scratch(&huge_border, huge_shape, 0.6, 1, false, &mut data, &mut scratch);
    electric_with_scratch(&tiny_arc, small_shape, 0.6, 2, false, &mut data, &mut scratch);
    scratch.finish_frame();
    assert_eq!(snapshot(&scratch), burst_snap);

    // Dropping to a small 1-strand border shrinks by 4x hysteresis and frees the unused 3rd strand.
    scratch.begin_frame();
    data.clear();
    electric_with_scratch(&small_border, small_shape, 0.7, 3, false, &mut data, &mut scratch);
    scratch.finish_frame();
    let shrunk = caps(&scratch);
    assert!(shrunk[0] >= 80 && shrunk[0] < burst[0], "path[0] did not shrink: {shrunk:?}");
    assert!(shrunk[1] >= 80 && shrunk[1] < burst[1], "path[1] did not shrink: {shrunk:?}");
    assert_eq!(shrunk[2], 0, "unused 3rd strand should be released");
    assert!(shrunk[3] >= 24 && shrunk[3] < burst[3], "mpd.a did not shrink: {shrunk:?}");
    assert!(shrunk[4] >= 24 && shrunk[4] < burst[4], "mpd.b did not shrink: {shrunk:?}");
    assert!(shrunk[5] >= 80 && shrunk[5] < burst[5], "blur.a did not shrink: {shrunk:?}");
    assert!(shrunk[6] >= 80 && shrunk[6] < burst[6], "blur.b did not shrink: {shrunk:?}");

    // A Charged-only frame frees mpd and secondary path buffers while retaining path[0].
    scratch.begin_frame();
    data.clear();
    electric_with_scratch(&ElectricParams::charged(), small_shape, 0.8, 4, false, &mut data, &mut scratch);
    scratch.finish_frame();
    let charged = caps(&scratch);
    assert!(charged[0] >= 80);
    assert_eq!((charged[1], charged[2], charged[3], charged[4]), (0, 0, 0, 0));
    assert!(charged[5] >= 80 && charged[6] >= 80);

    // `clear()` drops every retained buffer to zero and remains reusable with bit-exact output.
    scratch.clear();
    assert_eq!(caps(&scratch), [0; 7]);
    let mut got = Vec::new();
    let mut want = Vec::new();
    let xf_got = electric_with_scratch(&small_border, small_shape, 0.9, 5, false, &mut got, &mut scratch);
    let xf_want = electric(&small_border, small_shape, 0.9, 5, false, &mut want);
    assert_eq!(xf_got.map(f32::to_bits), xf_want.map(f32::to_bits));
    assert_vec4_bits_eq(&got, &want, "post-clear");
}

#[test]
fn layer_fill_with_scratch_matches_layer_fill() {
    let shape = Shape::rounded(12.0, 24.0, 180.0, 90.0, 8.0);
    let styles = [
        ElectricParams { style: ElectricStyle::Arc { a: [12.0, 24.0], b: [192.0, 114.0] }, strands: 3, forks: 1.0, ..Default::default() },
        ElectricParams { style: ElectricStyle::Border, strands: 2, forks: 0.9, ..Default::default() },
        ElectricParams::charged(),
    ];
    let mut scratch = LightningScratch::default();
    for (idx, params) in styles.into_iter().enumerate() {
        let layer = Fx::electric(params).on(shape).at(0.35 + idx as f32 * 0.2).seed(idx as u32 + 11);
        let (_, mut i_got, _) = layer.pack().expect("electric layer packs");
        let (_, mut i_want, _) = layer.pack().expect("electric layer packs");
        let (mut d_got, mut d_want) = (Vec::new(), Vec::new());
        let (mut bn_got, mut bn_want) = (None, None);
        layer.fill_with_scratch(&mut i_got, &mut d_got, &mut bn_got, &mut scratch);
        layer.fill(&mut i_want, &mut d_want, &mut bn_want);
        assert_eq!(i_got.to_words(), i_want.to_words());
        assert_eq!(bn_got, bn_want);
        assert_vec4_bits_eq(&d_got, &d_want, "layer_fill_with_scratch");
    }
}

#[test]
fn blur3_noop_returns_input_without_allocating_scratch() {
    let mut blur = PingPong::default();
    let short = [1.0f32, 2.0, 3.0];
    let steady = [1.0f32, -2.0, 3.5, 4.0, -5.0, 6.0, 7.0, -8.0];
    assert_eq!(blur3(&short, 5.0, false, &mut blur), short.as_slice());
    assert_eq!(blur3(&short, 5.0, true, &mut blur), short.as_slice());
    for radius in [0.0f32, -1.0, f32::NAN, f32::INFINITY, 0.5] {
        assert_eq!(blur3(&steady, radius, false, &mut blur), steady.as_slice());
        assert_eq!(blur3(&steady, radius, true, &mut blur), steady.as_slice());
    }
    assert_eq!((blur.a.capacity(), blur.b.capacity(), blur.peak), (0, 0, 0));

    // Stale NaN/garbage entries in `blur` must not leak into blurred output.
    let mut dirty = PingPong { a: vec![f32::NAN; 16], b: vec![999.0; 16], peak: 0 };
    let mut clean = PingPong::default();
    for wrap in [false, true] {
        let got = blur3(&steady, 4.0, wrap, &mut dirty);
        let want = blur3(&steady, 4.0, wrap, &mut clean);
        assert_eq!(got.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }
}
