//! Fast pure-CPU unit tests for `GnoiseCell` gradient caching and `FxRenderer` draw batching.

use std::f32::consts::{SQRT_2, TAU};

use super::{AURORA_SAMPLES, AuroraParams, GnoiseCell, Rect, aurora, fin, fold_t, gnoise, grad_seeded, pcg, push_samples};
use crate::FxBlend;
use crate::pipes::blend_index;
use crate::renderer::draw::{BindDiff, DrawBatch, DrawBatcher, DrawKey, PassState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cmd {
    SetPipeline(usize, usize),
    BindFrame,
    SetBind(usize),
    Draw(u32, u32),
}

fn record_stream(items: &[(DrawKey, u32)]) -> (Vec<DrawBatch>, Vec<Cmd>) {
    let mut batcher = DrawBatcher::default();
    let mut state = PassState::default();
    let mut batches = Vec::new();
    let mut cmds = Vec::new();
    let mut emit = |batch: DrawBatch| {
        let diff: BindDiff = state.transition(batch.key);
        if let Some((kind, blend)) = diff.pipeline {
            cmds.push(Cmd::SetPipeline(kind, blend));
        }
        if diff.frame {
            cmds.push(Cmd::BindFrame);
        }
        if let Some(bind) = diff.bind {
            cmds.push(Cmd::SetBind(bind));
        }
        cmds.push(Cmd::Draw(batch.start, batch.end));
        batches.push(batch);
    };
    for &(key, instance) in items {
        if let Some(batch) = batcher.push(key, instance) {
            emit(batch);
        }
    }
    if let Some(batch) = batcher.finish() {
        emit(batch);
    }
    (batches, cmds)
}

fn key(kind: usize, blend: usize, bind: usize) -> DrawKey {
    DrawKey { kind, blend, bind }
}

fn ref_gnoise(x: f32, y: f32, per: i32, seed: u32) -> f32 {
    if !x.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x.floor(), y - y.floor());
    let (x0, x1) = if per > 0 {
        let a = ix.rem_euclid(per);
        (a, (a + 1) % per)
    } else {
        (ix, ix.wrapping_add(1))
    };
    let dot = |cx: i32, cy: i32, dx: f32, dy: f32| {
        let h = (pcg((cx as u32) ^ pcg((cy as u32) ^ pcg(seed))) >> 8) as f32 * (1.0 / 16777216.0);
        let (s, c) = (h * TAU).sin_cos();
        c * dx + s * dy
    };
    let fade = |f: f32| f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let iy1 = iy.wrapping_add(1);
    let a = dot(x0, iy, fx, fy);
    let b = dot(x1, iy, fx - 1.0, fy);
    let c = dot(x0, iy1, fx, fy - 1.0);
    let d = dot(x1, iy1, fx - 1.0, fy - 1.0);
    let (ux, uy) = (fade(fx), fade(fy));
    let ab = a + (b - a) * ux;
    let cd = c + (d - c) * ux;
    (ab + (cd - ab) * uy) * SQRT_2
}

fn ref_aurora(p: &AuroraParams, rect: Rect, t: f32, seed: u32) -> Vec<[f32; 4]> {
    let mut data = Vec::new();
    let tt = if t.is_finite() && p.speed.is_finite() { fold_t(t * p.speed) } else { 0.0 };
    let rx = fin(rect.x, 0.0);
    let rw = fin(rect.w, 0.0).max(0.0);
    let scale = fin(p.scale, 1.0).max(1.0);
    let mut ys = [0.0f32; AURORA_SAMPLES];
    let mut ws = [0.0f32; AURORA_SAMPLES];
    for k in 0..3u32 {
        let fk = k as f32;
        for i in 0..AURORA_SAMPLES {
            let x = rx + rw * i as f32 / (AURORA_SAMPLES - 1) as f32;
            let qx = x / scale;
            let mut s = 0.0f32;
            let mut a = 0.5f32;
            let (mut px, mut py) = (qx * 0.55 + tt * (0.25 + 0.12 * fk), fk * 3.1 + tt * 0.07);
            for o in 0..3u32 {
                s += a * ref_gnoise(px, py, 0, seed.wrapping_add(k).wrapping_add(o * 131));
                let (nx, ny) = (0.8 * px - 0.6 * py, 0.6 * px + 0.8 * py);
                px = nx * 2.02;
                py = ny * 2.02;
                a *= 0.5;
            }
            let wv = s / 0.875;
            ws[i] = wv;
            ys[i] = 0.3 + 0.2 * fk + 0.22 * wv;
        }
        push_samples(&mut data, &ys);
        push_samples(&mut data, &ws);
    }
    data
}

fn next_u32(state: &mut u32) -> u32 {
    *state = state.wrapping_add(1);
    pcg(*state)
}

#[test]
fn draw_batcher_handles_empty_single_and_contiguous_runs() {
    let (batches, cmds) = record_stream(&[]);
    assert!(batches.is_empty());
    assert!(cmds.is_empty());

    let k = key(2, 1, 3);
    let (batches, cmds) = record_stream(&[(k, 7)]);
    assert_eq!(batches, [DrawBatch { key: k, start: 7, end: 8 }]);
    assert_eq!(cmds, [Cmd::SetPipeline(2, 1), Cmd::BindFrame, Cmd::SetBind(3), Cmd::Draw(7, 8)]);

    let run = [(k, 10), (k, 11), (k, 12), (k, 13), (k, 14)];
    let (batches, cmds) = record_stream(&run);
    assert_eq!(batches, [DrawBatch { key: k, start: 10, end: 15 }]);
    assert_eq!(cmds, [Cmd::SetPipeline(2, 1), Cmd::BindFrame, Cmd::SetBind(3), Cmd::Draw(10, 15)]);
}

#[test]
fn draw_batcher_splits_on_state_and_elides_unchanged_bindings() {
    let a = key(0, 0, 1);
    let diff_kind = key(1, 0, 1);
    let diff_blend = key(1, 1, 1);
    let diff_bind = key(1, 1, 2);
    let (batches, cmds) = record_stream(&[
        (a, 0),
        (a, 1),
        (diff_kind, 2),
        (diff_blend, 3),
        (diff_bind, 4),
        (diff_bind, 5),
    ]);
    assert_eq!(
        batches,
        [
            DrawBatch { key: a, start: 0, end: 2 },
            DrawBatch { key: diff_kind, start: 2, end: 3 },
            DrawBatch { key: diff_blend, start: 3, end: 4 },
            DrawBatch { key: diff_bind, start: 4, end: 6 },
        ]
    );
    assert_eq!(
        cmds,
        [
            Cmd::SetPipeline(0, 0),
            Cmd::BindFrame,
            Cmd::SetBind(1),
            Cmd::Draw(0, 2),
            Cmd::SetPipeline(1, 0),
            Cmd::Draw(2, 3),
            Cmd::SetPipeline(1, 1),
            Cmd::Draw(3, 4),
            Cmd::SetBind(2),
            Cmd::Draw(4, 6),
        ]
    );
}

#[test]
fn draw_batcher_splits_gaps_preserves_order_and_guards_u32_max() {
    let a = key(0, 0, 0);
    let b = key(3, 0, 0);

    // Gap at instance 2 (e.g. skipped layer from another Place) splits the draw without rebinding.
    let (batches, cmds) = record_stream(&[(a, 0), (a, 1), (a, 3), (a, 4)]);
    assert_eq!(batches, [DrawBatch { key: a, start: 0, end: 2 }, DrawBatch { key: a, start: 3, end: 5 }]);
    assert_eq!(cmds, [Cmd::SetPipeline(0, 0), Cmd::BindFrame, Cmd::SetBind(0), Cmd::Draw(0, 2), Cmd::Draw(3, 5)]);

    // Interleaved A-B-A stays three draws; duplicate and reverse indices never coalesce.
    let (batches, cmds) = record_stream(&[(a, 0), (b, 1), (a, 2), (a, 2), (a, 1)]);
    assert_eq!(
        batches,
        [
            DrawBatch { key: a, start: 0, end: 1 },
            DrawBatch { key: b, start: 1, end: 2 },
            DrawBatch { key: a, start: 2, end: 3 },
            DrawBatch { key: a, start: 2, end: 3 },
            DrawBatch { key: a, start: 1, end: 2 },
        ]
    );
    assert_eq!(cmds.iter().filter(|c| matches!(c, Cmd::BindFrame)).count(), 1);
    assert_eq!(cmds.iter().filter(|c| matches!(c, Cmd::SetBind(_))).count(), 1);

    // u32::MAX flushes the prior batch without overflowing or coalescing across the skipped slot.
    let (batches, _) = record_stream(&[(a, u32::MAX - 2), (a, u32::MAX - 1), (a, u32::MAX), (a, 0)]);
    assert_eq!(batches, [DrawBatch { key: a, start: u32::MAX - 2, end: u32::MAX }, DrawBatch { key: a, start: 0, end: 1 }]);

    // Pipeline blend index groups Normal/Multiply/Overlay/SoftLight and separates Screen.
    for blend in [FxBlend::Normal, FxBlend::Multiply, FxBlend::Overlay, FxBlend::SoftLight] {
        assert_eq!(blend_index(blend), 0);
    }
    assert_eq!(blend_index(FxBlend::Screen), 1);
}

#[test]
fn gnoise_cell_matches_reference_bit_for_bit() {
    let specials = [
        0.0f32, -0.0f32, -f32::MIN_POSITIVE, -1.0e-20f32, 1.0e-20f32, -3.0f32, -1.0f32, 1.0f32,
        2.0f32, 2_147_483_520.0f32, -2_147_483_648.0f32, f32::MAX, -f32::MAX, f32::NAN,
        f32::INFINITY, f32::NEG_INFINITY,
    ];
    for seed in [0u32, 1, 42, 0x9E37_79B9, u32::MAX] {
        let mut cell = GnoiseCell::new(seed);
        for per in [-5i32, 0, 1, 2, 3, 7, 16, i32::MAX] {
            for y in specials {
                for x in specials {
                    let want = ref_gnoise(x, y, per, seed).to_bits();
                    assert_eq!(cell.sample(x, y, per).to_bits(), want, "cell seed={seed} per={per} ({x}, {y})");
                    assert_eq!(gnoise(x, y, per, seed).to_bits(), want, "fn seed={seed} per={per} ({x}, {y})");
                }
            }
        }
    }

    // Mixed scanlines: horizontal, diagonal, backward, and jumps across negative coordinates.
    let mut rng = 0x1234_5678u32;
    for per in [0i32, 1, 2, 5, 13] {
        let seed = next_u32(&mut rng);
        let mut cell = GnoiseCell::new(seed);
        let mut x = -12.5f32;
        let mut y = -4.25f32;
        for step in 0..512u32 {
            let r = next_u32(&mut rng);
            match r & 3 {
                0 => x += 0.13,
                1 => {
                    x -= 0.37;
                    y += 0.19;
                }
                2 => {
                    x = f32::from((r >> 8) as i16) * 0.01;
                    y = f32::from((r >> 20) as i8) * 0.25;
                }
                _ => y -= 1.0,
            }
            let cur_per = if step % 17 == 0 { 0 } else { per };
            assert_eq!(cell.sample(x, y, cur_per).to_bits(), ref_gnoise(x, y, cur_per, seed).to_bits());
        }
    }
}

#[test]
fn gnoise_cell_counts_gradient_evaluations_across_transitions() {
    let seed = 17u32;
    let seed_hash = pcg(seed);
    let mut cell = GnoiseCell::new(seed);
    let mut calls = 0usize;
    let mut sample = |x: f32, y: f32, per: i32| -> usize {
        let got = cell.sample_with_grad(x, y, per, |cx, cy| {
            calls += 1;
            grad_seeded(cx, cy, seed_hash)
        });
        assert_eq!(got.to_bits(), ref_gnoise(x, y, per, seed).to_bits());
        calls
    };

    // 64 points strictly inside cell (0, 0): 4 gradient evaluations instead of 256.
    let mut last = 0usize;
    for i in 0..64u32 {
        last = sample(0.1 + i as f32 * 0.01, 0.5, 0);
    }
    assert_eq!(last, 4);

    // Non-finite inputs return 0.0 without evicting or re-evaluating the cached cell.
    assert_eq!(sample(f32::NAN, 0.5, 0), 4);
    assert_eq!(sample(0.5, f32::INFINITY, 0), 4);
    assert_eq!(sample(0.25, 0.75, 0), 4);

    // Cardinal shifts reuse 2 corners; diagonal reuses 1; distant jump computes all 4.
    assert_eq!(sample(1.25, 0.5, 0), 6);
    assert_eq!(sample(0.25, 0.5, 0), 8);
    assert_eq!(sample(0.25, 1.5, 0), 10);
    assert_eq!(sample(0.25, 0.5, 0), 12);
    assert_eq!(sample(1.25, 1.5, 0), 15);
    assert_eq!(sample(10.25, 10.5, 0), 19);

    // Periodic period 1 evaluates only 2 distinct corners across any x run; period 2 evaluates 4.
    for (per, want_calls) in [(1i32, 2usize), (2i32, 4usize)] {
        let mut pcell = GnoiseCell::new(seed);
        let mut count = 0usize;
        for i in 0..32u32 {
            let x = -10.25f32 + i as f32 * 0.73;
            let val = pcell.sample_with_grad(x, 0.5, per, |cx, cy| {
                count += 1;
                grad_seeded(cx, cy, seed_hash)
            });
            assert_eq!(val.to_bits(), ref_gnoise(x, 0.5, per, seed).to_bits());
        }
        assert_eq!(count, want_calls);
    }
}

#[test]
fn aurora_matches_uncached_reference_bit_for_bit() {
    let cases = [
        (AuroraParams::default(), Rect::new(0.0, 0.0, 480.0, 120.0), 0.5f32, 7u32),
        (AuroraParams::default(), Rect::new(-320.0, 10.0, 1200.0, 80.0), 1.25f32, 1u32),
        (AuroraParams::default(), Rect::new(12.0, 0.0, 0.0, 40.0), 0.5f32, 99u32),
        (AuroraParams { scale: 1.0, speed: 3.5, ..AuroraParams::default() }, Rect::new(0.0, 0.0, 64.0, 32.0), -12.3f32, u32::MAX - 1),
        (AuroraParams { scale: f32::NAN, speed: f32::INFINITY, ..AuroraParams::default() }, Rect::new(f32::NAN, 0.0, f32::INFINITY, 10.0), f32::NAN, 0u32),
    ];
    for (params, rect, t, seed) in cases {
        let mut got = vec![[1.0f32; 4]];
        let first = aurora(&params, rect, t, seed, &mut got);
        let want = ref_aurora(&params, rect, t, seed);
        assert_eq!(first.to_bits(), 1.0f32.to_bits());
        assert_eq!(got.len(), want.len() + 1);
        for (idx, (&a, &b)) in got[1..].iter().zip(&want).enumerate() {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "aurora seed={seed} t={t} vec4={idx}");
        }
    }

    // Representative 3-curtain x 3-octave x 64-sample aurora trajectory (2,304 uncached calls).
    let mut grad_calls = 0usize;
    let tt = fold_t(0.5f32 * 0.25f32);
    for k in 0..3u32 {
        let fk = k as f32;
        let base = 7u32.wrapping_add(k);
        let mut cells = [
            (GnoiseCell::new(base), pcg(base)),
            (GnoiseCell::new(base.wrapping_add(131)), pcg(base.wrapping_add(131))),
            (GnoiseCell::new(base.wrapping_add(262)), pcg(base.wrapping_add(262))),
        ];
        for i in 0..AURORA_SAMPLES {
            let x = 480.0f32 * i as f32 / (AURORA_SAMPLES - 1) as f32;
            let mut px = (x / 120.0f32) * 0.55f32 + tt * (0.25f32 + 0.12f32 * fk);
            let mut py = fk * 3.1f32 + tt * 0.07f32;
            for (cell, seed_hash) in &mut cells {
                let sh = *seed_hash;
                let v = cell.sample_with_grad(px, py, 0, |cx, cy| {
                    grad_calls += 1;
                    grad_seeded(cx, cy, sh)
                });
                assert!(v.is_finite());
                let (nx, ny) = (0.8f32 * px - 0.6f32 * py, 0.6f32 * px + 0.8f32 * py);
                px = nx * 2.02f32;
                py = ny * 2.02f32;
            }
        }
    }
    assert_eq!(grad_calls, 143);
}
