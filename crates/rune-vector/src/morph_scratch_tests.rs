use std::f32::consts::TAU;

use rune_core::color::Color;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_motion::{Easing, Spring};
use rune_shape::{Area, FillRule, LineCap, Path, Shape, Subpath, rounded_rect_points, slice};

use super::{
    EXACT_SHIFT_LIMIT, EvalScratchStats, KAPPA, MAX_POOLED_POINTS, MAX_POOLED_SUBPATHS, MorphPath,
    TrimScratch, all_finite, best_cyclic_shift, ellipse_path, ellipse_path_into, f32_time_eps,
    lerp, recycle_points, rounded_rect_path, rounded_rect_path_into, shift_cost, subpath_length,
    trim_path, trim_path_into,
};
use crate::{
    Affine2, ResolvedPaint, Track, TrackEasing, TrackKey, VectorScene, VectorShape, VectorSink,
    VectorStroke,
};

fn ring_points(n: usize, cx: f32, cy: f32, radius: f32, phase: f32) -> Vec<[f32; 2]> {
    (0..n)
        .map(|i| {
            let a = phase + TAU * (i as f32 / n as f32);
            let r = radius * (1.0 + 0.1 * ((i % 5) as f32 - 2.0));
            let (s, c) = a.sin_cos();
            [cx + r * c, cy + r * s]
        })
        .collect()
}

fn naive_shift_cost(a: &[[f32; 2]], b: &[[f32; 2]], shift: usize) -> f64 {
    let n = a.len();
    let mut sum = 0.0f64;
    for i in 0..n {
        let (pa, pb) = (a[i], b[(i + shift) % n]);
        let (dx, dy) = ((pa[0] - pb[0]) as f64, (pa[1] - pb[1]) as f64);
        sum += dx * dx + dy * dy;
    }
    sum
}

fn naive_best_cyclic_shift(a: &[[f32; 2]], b: &[[f32; 2]]) -> usize {
    let n = a.len();
    if n <= 1 || b.len() != n {
        return 0;
    }
    let cheapest = |best: (usize, f64), shifts: &mut dyn Iterator<Item = usize>| {
        shifts.fold(best, |best, shift| {
            let cost = naive_shift_cost(a, b, shift);
            if cost < best.1 { (shift, cost) } else { best }
        })
    };
    let zero = (0, naive_shift_cost(a, b, 0));
    if n <= EXACT_SHIFT_LIMIT {
        return cheapest(zero, &mut (1..n)).0;
    }
    let stride = (n / 64).max(2);
    let coarse = cheapest(zero, &mut (stride..n).step_by(stride));
    let c = coarse.0;
    let mut near = (1..=stride).flat_map(|d| [(c + d) % n, (c + n - (d % n)) % n]);
    cheapest(coarse, &mut near).0
}

fn naive_ellipse_path(center: [f32; 2], radius: [f32; 2]) -> Path {
    let ([cx, cy], [rx, ry]) = (center, radius);
    if !all_finite(&[cx, cy, rx, ry]) || rx <= 0.0 || ry <= 0.0 {
        return Path::new();
    }
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    Path::new()
        .move_to([cx, cy - ry])
        .cubic_to([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy])
        .cubic_to([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry])
        .cubic_to([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy])
        .cubic_to([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry])
        .close()
}

fn naive_rounded_rect_path(rect: [f32; 4], radii: [f32; 4]) -> Path {
    let (pts, p) = (rounded_rect_points(rect, radii), Path::new());
    if pts.len() < 3 { p } else { p.polygon(pts) }
}

fn naive_morph_sample(morph: &MorphPath, time_secs: f64) -> Path {
    let (Some(first), Some(last)) = (morph.segments.first(), morph.segments.last()) else {
        return morph.track.sample(time_secs);
    };
    let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
    let (first_t, last_t) = (first.t0 as f64, last.t1 as f64);
    if t <= first_t + f32_time_eps(first_t) || t + f32_time_eps(last_t) >= last_t {
        return morph.track.sample(t);
    }
    let idx = morph.segments[1..]
        .iter()
        .take_while(|seg| seg.t0 as f64 <= t + f32_time_eps(seg.t0 as f64))
        .count();
    let seg = &morph.segments[idx];
    let (t0, t1) = (seg.t0 as f64, seg.t1 as f64);
    let span = t1 - t0;
    if span <= 1e-9 || seg.aligned.is_empty() {
        return morph.track.sample(t);
    }
    let eased = seg.easing.eval(((t - t0) / span).clamp(0.0, 1.0), span);
    if eased == 0.0 || eased == 1.0 {
        return morph.track.sample(if eased == 0.0 { t0 } else { t1 });
    }
    let clamped = eased.clamp(-0.5, 1.5);
    let subpaths = seg
        .aligned
        .iter()
        .map(|sub| Subpath {
            points: sub.from.iter().zip(&sub.to).map(|(&a, &b)| lerp(a, b, clamped)).collect(),
            closed: sub.closed,
        })
        .collect();
    Path { subpaths }
}

fn naive_trim_path(path: &Path, start: f32, end: f32, offset: f32) -> Path {
    let unit = |v: f32, nan: f32| if v.is_nan() { nan } else { v.clamp(0.0, 1.0) };
    let (start, end) = (unit(start, 0.0), unit(end, 1.0));
    let span = end - start;
    if span <= 1e-6 || path.subpaths.is_empty() {
        return Path::new();
    }
    if span >= 1.0 - 1e-6 {
        return path.clone();
    }
    let off = offset.rem_euclid(1.0);
    let off = if off.is_finite() { off } else { 0.0 };
    let total: f32 = path
        .subpaths
        .iter()
        .map(|s| subpath_length(&s.points, s.closed))
        .sum();
    if !total.is_finite() || total <= 1e-6 {
        return Path::new();
    }
    let mut subpaths = Vec::new();
    let mut append = |from: f32, to: f32| {
        if to <= from + 1e-6 {
            return;
        }
        let mut done = 0.0f32;
        for sub in &path.subpaths {
            let len = subpath_length(&sub.points, sub.closed);
            if len > 0.0 {
                let lo = from.max(done);
                let hi = to.min(done + len);
                if lo <= done + 1e-6 && hi >= done + len - 1e-6 {
                    subpaths.push(sub.clone());
                } else if hi > lo + 1e-6 {
                    let mut ring = Vec::with_capacity(sub.points.len() + usize::from(sub.closed));
                    ring.extend_from_slice(&sub.points);
                    ring.extend(sub.points.first().filter(|_| sub.closed));
                    let cut = slice(&ring, lo - done, hi - done);
                    if cut.len() >= 2 {
                        subpaths.push(Subpath {
                            points: cut,
                            closed: false,
                        });
                    }
                }
                done += len;
            }
        }
    };
    let s0 = (start + off).rem_euclid(1.0);
    let e0 = s0 + span;
    if e0 <= 1.0 {
        append(s0 * total, e0 * total);
    } else {
        append(s0 * total, total);
        append(0.0, (e0 - 1.0) * total);
    }
    Path { subpaths }
}

fn assert_clean_and_bounded(st: &EvalScratchStats) {
    assert_eq!(st.geom_len, 0);
    assert!(st.geom_cap <= MAX_POOLED_SUBPATHS);
    assert_eq!(st.stroke_base_len, 0);
    assert!(st.stroke_base_cap <= MAX_POOLED_SUBPATHS);
    assert_eq!(st.trimmed_len, 0);
    assert!(st.trimmed_cap <= MAX_POOLED_SUBPATHS);
    assert_eq!(st.lengths_len, 0);
    assert!(st.lengths_cap <= MAX_POOLED_SUBPATHS);
    assert_eq!(st.ring_len, 0);
    assert!(st.ring_cap <= MAX_POOLED_POINTS);
    assert!(st.spare_len <= MAX_POOLED_SUBPATHS);
    assert!(st.spare_cap <= MAX_POOLED_SUBPATHS);
    assert!(st.spare_max_cap <= MAX_POOLED_POINTS);
    assert_eq!(st.spare_total_len, 0);
    if st.spare_len > 0 {
        assert!(st.spare_min_cap >= 1);
    } else {
        assert_eq!(st.spare_min_cap, 0);
    }
}

fn oversized_closed_path() -> Path {
    let mut subpaths = Vec::with_capacity(40);
    for i in 0..39 {
        subpaths.push(Subpath {
            points: ring_points(16, (i as f32) * 30.0, 0.0, 10.0, 0.0),
            closed: true,
        });
    }
    subpaths.push(Subpath {
        points: ring_points(1200, 0.0, 300.0, 200.0, 0.2),
        closed: true,
    });
    Path { subpaths }
}

struct NoopSink;

impl VectorSink for NoopSink {
    fn fill_path(&mut self, _: &Path, _: FillRule, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {}
    fn fill_area(&mut self, _: &Area, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {}
    fn fill_rect(
        &mut self,
        _: [f32; 4],
        _: [f32; 4],
        _: bool,
        _: ResolvedPaint,
        _: Affine2,
        _: f32,
    ) {
    }
    fn stroke_path(
        &mut self,
        _: &Path,
        _: f32,
        _: LineCap,
        _: Color,
        _: bool,
        _: Affine2,
        _: f32,
    ) {
    }
}

struct HookSink<F: FnMut()> {
    on_stroke: F,
}

impl<F: FnMut()> VectorSink for HookSink<F> {
    fn fill_path(&mut self, _: &Path, _: FillRule, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {}
    fn fill_area(&mut self, _: &Area, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {}
    fn fill_rect(
        &mut self,
        _: [f32; 4],
        _: [f32; 4],
        _: bool,
        _: ResolvedPaint,
        _: Affine2,
        _: f32,
    ) {
    }
    fn stroke_path(
        &mut self,
        _: &Path,
        _: f32,
        _: LineCap,
        _: Color,
        _: bool,
        _: Affine2,
        _: f32,
    ) {
        (self.on_stroke)();
    }
}

#[test]
fn shift_cost_and_best_cyclic_shift_match_modulo_reference() {
    assert_eq!(shift_cost(&[], &[], 0).to_bits(), 0.0f64.to_bits());
    assert_eq!(best_cyclic_shift(&[], &[]), 0);
    assert_eq!(best_cyclic_shift(&[[1.0, 2.0]], &[[1.0, 2.0]]), 0);
    assert_eq!(
        best_cyclic_shift(&[[0.0, 0.0], [1.0, 0.0]], &[[0.0, 0.0]]),
        0
    );

    for n in 1..=300 {
        let a = ring_points(n, 3.5, -2.25, 17.0, 0.13);
        let b = ring_points(n, 3.25, -2.0, 16.5, 0.13 + (n as f32) * 0.07);
        for shift in 0..n {
            assert_eq!(
                shift_cost(&a, &b, shift).to_bits(),
                naive_shift_cost(&a, &b, shift).to_bits(),
                "n={n} shift={shift}"
            );
        }
        assert_eq!(
            best_cyclic_shift(&a, &b),
            naive_best_cyclic_shift(&a, &b),
            "n={n}"
        );
    }

    for n in [16usize, 200] {
        let flat = vec![[1.0f32, -2.0]; n];
        assert_eq!(best_cyclic_shift(&flat, &flat), 0);
    }
}

#[test]
fn into_helpers_match_reference_and_reuse_dirty_buffers() {
    let mut spare = Vec::new();
    recycle_points(Vec::new(), &mut spare);
    assert!(spare.is_empty());

    let mut out = Path::new().polygon([[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]]);
    for (center, radius) in [
        ([10.0, 20.0], [5.0, 8.0]),
        ([0.0, 0.0], [0.0, 5.0]),
        ([0.0, 0.0], [5.0, -1.0]),
        ([f32::NAN, 0.0], [5.0, 5.0]),
        ([1.0, 2.0], [f32::INFINITY, 5.0]),
        ([-15.0, 42.0], [60.0, 12.0]),
        ([2.0, 3.0], [18.0, 18.0]),
    ] {
        ellipse_path_into(center, radius, &mut spare, &mut out);
        let want = naive_ellipse_path(center, radius);
        assert_eq!(out, want);
        assert_eq!(ellipse_path(center, radius), want);
    }
    assert!(out.subpaths.capacity() > 0);
    ellipse_path_into([0.0, 0.0], [0.0, 0.0], &mut spare, &mut out);
    assert!(out.subpaths.is_empty());
    assert!(!spare.is_empty());
    let before_spare = spare.len();
    rounded_rect_path_into([0.0, 0.0, 10.0, 10.0], [0.0; 4], &mut spare, &mut out);
    assert_eq!(spare.len(), before_spare - 1);

    for (rect, radii) in [
        ([0.0, 0.0, 0.0, 10.0], [0.0; 4]),
        ([0.0, 0.0, 10.0, -2.0], [2.0; 4]),
        ([f32::NAN, 0.0, 10.0, 10.0], [0.0; 4]),
        ([5.0, 6.0, 40.0, 20.0], [0.0; 4]),
        ([5.0, 6.0, 40.0, 20.0], [-0.0, f32::NAN, -3.0, f32::INFINITY]),
        ([0.0, 0.0, 50.0, 30.0], [4.0, 0.0, 12.0, 2.0]),
        ([0.0, 0.0, 20.0, 20.0], [500.0; 4]),
    ] {
        rounded_rect_path_into(rect, radii, &mut spare, &mut out);
        let want = naive_rounded_rect_path(rect, radii);
        assert_eq!(out, want);
        assert_eq!(rounded_rect_path(rect, radii), want);
    }

    let open = Path::new().move_to([0.0, 0.0]).line_to([40.0, 0.0]).line_to([40.0, 20.0]);
    let tri = Path::new().polygon([[0.0, 0.0], [20.0, 0.0], [10.0, 18.0]]);
    let quad = Path::new().polygon([[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]]);
    let two = quad
        .clone()
        .polygon([[30.0, 30.0], [40.0, 30.0], [40.0, 40.0], [30.0, 40.0]]);
    let empty = Path::new();
    let keyed = Track::try_from_keys([
        TrackKey::with_easing(0.0, open.clone(), TrackEasing::Linear),
        TrackKey::with_easing(0.0, tri.clone(), TrackEasing::Linear),
        TrackKey::with_easing(1.0, quad.clone(), TrackEasing::Hold),
        TrackKey::with_easing(1.5, two.clone(), TrackEasing::Linear),
        TrackKey::with_easing(1.5, two.clone(), TrackEasing::Spring(Spring::BOUNCY)),
        TrackKey::with_easing(2.5, empty.clone(), TrackEasing::Linear),
        TrackKey::with_easing(3.0, empty.clone(), TrackEasing::Linear),
        TrackKey::with_easing(3.0, tri.clone(), TrackEasing::Linear),
    ])
    .expect("valid morph keys");
    let morphs = [
        MorphPath::from_track(Track::constant(two.clone())),
        MorphPath::from_track(Track::at(1.0, quad.clone())),
        MorphPath::between(open.clone(), quad.clone(), 1.0, Easing::LINEAR),
        MorphPath::between(two.clone(), tri.clone(), 1.0, Spring::BOUNCY),
        MorphPath::from_track(keyed),
    ];
    let times = [
        -1.0,
        f64::NAN,
        0.0,
        1e-8,
        0.25,
        0.5,
        1.0,
        1.25,
        1.5,
        1.85,
        2.5,
        2.75,
        3.0,
        9.0,
        f64::INFINITY,
    ];
    for morph in &morphs {
        for &t in &times {
            morph.sample_into(t, &mut spare, &mut out);
            let want = naive_morph_sample(morph, t);
            assert_eq!(out, want, "t={t}");
            assert_eq!(morph.sample(t), want, "t={t}");
        }
    }

    let mixed = Path {
        subpaths: vec![
            Subpath {
                points: Vec::new(),
                closed: false,
            },
            Subpath {
                points: vec![[5.0, 5.0]],
                closed: false,
            },
            Subpath {
                points: vec![[0.0, 0.0], [100.0, 0.0]],
                closed: false,
            },
            Subpath {
                points: vec![[0.0, 10.0], [20.0, 10.0], [20.0, 30.0], [0.0, 30.0]],
                closed: true,
            },
            Subpath {
                points: vec![[50.0, 0.0], [50.0, 50.0]],
                closed: false,
            },
        ],
    };
    let mut lengths = vec![99.0, 88.0];
    let mut ring = vec![[7.0, 7.0]; 3];
    for path in [&empty, &open, &quad, &mixed] {
        for &(s, e, off) in &[
            (0.5, 0.5, 0.0),
            (0.8, 0.2, 0.0),
            (f32::NAN, f32::NAN, f32::NAN),
            (0.0, 1.0, 0.0),
            (0.0, 1.0, 0.3),
            (0.1, 0.6, 0.0),
            (0.0, 0.5, 0.75),
            (0.2, 0.9, -0.35),
            (0.3, 0.8, f32::INFINITY),
            (0.0, 0.999, 0.0),
            (0.05, 0.15, 0.0),
        ] {
            let mut scratch = TrimScratch {
                lengths: &mut lengths,
                ring: &mut ring,
                spare: &mut spare,
            };
            trim_path_into(path, s, e, off, &mut scratch, &mut out);
            let want = naive_trim_path(path, s, e, off);
            assert_eq!(out, want, "s={s} e={e} off={off}");
            assert_eq!(trim_path(path, s, e, off), want);
        }
    }
}

#[test]
fn reentrant_sink_preserves_exact_output_and_all_geometry_variants() {
    let sq = Path::new().polygon([[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]]);
    let tri = Path::new().polygon([[0.0, 0.0], [24.0, 0.0], [12.0, 22.0]]);
    let area = Area::new(&sq, FillRule::NonZero);
    let inner = VectorScene::new(64.0, 64.0)
        .shape(
            VectorShape::morph(MorphPath::between(tri.clone(), sq.clone(), 1.0, Easing::LINEAR))
                .fill_color(Color::WHITE)
                .stroke(VectorStroke::new(Color::BLACK, 1.5).trim(0.15, 0.7).trim_offset(0.6)),
        )
        .shape(
            VectorShape::ellipse([32.0, 32.0], [12.0, 8.0])
                .stroke(VectorStroke::new(Color::WHITE, 2.0).trim(0.0, 0.5).trim_offset(0.8)),
        );
    let outer = VectorScene::new(100.0, 100.0)
        .shape(
            VectorShape::morph(MorphPath::between(sq.clone(), tri.clone(), 1.0, Easing::LINEAR))
                .fill_color(Color::WHITE)
                .stroke(VectorStroke::new(Color::BLACK, 2.0).trim(0.2, 0.8).trim_offset(0.75)),
        )
        .shape(
            VectorShape::ellipse([50.0, 50.0], [20.0, 10.0])
                .fill_color(Color::BLACK)
                .stroke(VectorStroke::new(Color::WHITE, 1.0)),
        )
        .shape(
            VectorShape::area(area.clone())
                .stroke(VectorStroke::new(Color::WHITE, 2.0).trim(0.1, 0.9)),
        )
        .shape(
            VectorShape::area(area).stroke(VectorStroke::new(Color::BLACK, 1.0)),
        )
        .shape(
            VectorShape::rect([4.0, 4.0, 30.0, 16.0])
                .stroke_first(true)
                .fill_color(Color::WHITE)
                .stroke(
                    VectorStroke::new(Color::BLACK, 2.0)
                        .cap(LineCap::Square)
                        .trim(0.25, 0.75),
                ),
        )
        .shape(
            VectorShape::rounded_rect([8.0, 8.0, 24.0, 12.0], 4.0)
                .stroke(VectorStroke::new(Color::WHITE, 1.5)),
        )
        .shape(
            VectorShape::path(sq)
                .fill_color(Color::WHITE)
                .stroke(VectorStroke::new(Color::BLACK, 1.0).trim(0.5, 0.5)),
        )
        .shape(VectorShape::path(tri).fill_color(Color::BLACK));

    let expected_inner = inner.sample_shape(0.4);

    struct RecordSink<'a> {
        fills: Vec<Path>,
        strokes: Vec<Path>,
        nested: Option<(&'a VectorScene, &'a Shape, Shape, usize)>,
    }
    impl VectorSink for RecordSink<'_> {
        fn fill_path(
            &mut self,
            path: &Path,
            _: FillRule,
            _: bool,
            _: ResolvedPaint,
            _: Affine2,
            _: f32,
        ) {
            self.fills.push(path.clone());
            if let Some((scene, want, buf, count)) = &mut self.nested {
                scene.sample_into(0.4, buf);
                assert_eq!(&*buf, *want);
                *count += 1;
            }
        }
        fn fill_area(&mut self, _: &Area, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {}
        fn fill_rect(
            &mut self,
            _: [f32; 4],
            _: [f32; 4],
            _: bool,
            _: ResolvedPaint,
            _: Affine2,
            _: f32,
        ) {
        }
        fn stroke_path(
            &mut self,
            path: &Path,
            _: f32,
            _: LineCap,
            _: Color,
            _: bool,
            _: Affine2,
            _: f32,
        ) {
            self.strokes.push(path.clone());
            if let Some((scene, want, buf, count)) = &mut self.nested {
                scene.sample_into(0.4, buf);
                assert_eq!(&*buf, *want);
                *count += 1;
            }
        }
    }

    let mut plain = RecordSink {
        fills: Vec::new(),
        strokes: Vec::new(),
        nested: None,
    };
    outer.evaluate(0.35, &mut plain);

    let mut reentrant = RecordSink {
        fills: Vec::new(),
        strokes: Vec::new(),
        nested: Some((&inner, &expected_inner, Shape::default(), 0)),
    };
    outer.evaluate(0.35, &mut reentrant);

    assert_eq!(reentrant.fills, plain.fills);
    assert_eq!(reentrant.strokes, plain.strokes);
    let nested_calls = reentrant.nested.expect("nested state").3;
    assert_eq!(nested_calls, plain.fills.len() + plain.strokes.len());
    assert!(nested_calls >= 8);
}

#[test]
fn eval_scratch_caps_oversized_buffers_and_releases_on_trim_and_rest_hooks() {
    run_thread_rest_hooks();
    assert!(VectorShape::eval_scratch_stats().is_none());

    // Single oversized subpath is dropped rather than recycled into `spare_points`.
    let pair = Path {
        subpaths: vec![
            Subpath {
                points: ring_points(1200, 0.0, 0.0, 200.0, 0.0),
                closed: true,
            },
            Subpath {
                points: ring_points(16, 0.0, 0.0, 10.0, 0.0),
                closed: true,
            },
        ],
    };
    let pair_scene = VectorScene::new(100.0, 100.0).shape(
        VectorShape::morph(MorphPath::from_track(Track::constant(pair))).fill_color(Color::WHITE),
    );
    let mut noop = NoopSink;
    pair_scene.evaluate(0.0, &mut noop);
    let st = VectorShape::eval_scratch_stats().expect("pooled after pair scene");
    assert_clean_and_bounded(&st);
    assert_eq!(st.spare_len, 1);

    // 40 subpaths + 1200-vertex ring + 40-contour stroked Area exercise every cap.
    let mut squares = Path::new();
    for i in 0..40 {
        let x = (i as f32) * 20.0;
        squares = squares.polygon([[x, 0.0], [x + 10.0, 0.0], [x + 10.0, 10.0], [x, 10.0]]);
    }
    let big_scene = VectorScene::new(100.0, 100.0)
        .shape(
            VectorShape::morph(MorphPath::from_track(Track::constant(oversized_closed_path())))
                .fill_color(Color::WHITE)
                .stroke(VectorStroke::new(Color::WHITE, 2.0).trim(0.0, 0.999)),
        )
        .shape(
            VectorShape::area(Area::new(&squares, FillRule::NonZero))
                .stroke(VectorStroke::new(Color::BLACK, 1.0).trim(0.0, 0.999)),
        );
    big_scene.evaluate(0.0, &mut noop);
    let st = VectorShape::eval_scratch_stats().expect("pooled after big scene");
    assert_clean_and_bounded(&st);
    assert!(st.geom_cap > 0 && st.stroke_base_cap > 0 && st.trimmed_cap > 0);
    assert!(st.lengths_cap > 0 && st.ring_cap > 0);
    assert_eq!(st.spare_len, MAX_POOLED_SUBPATHS);

    // Trim hook drops parked scratch to `None` (`0 B` retained) and bumps epoch once.
    let e0 = VectorShape::eval_scratch_rest_epoch();
    run_thread_trim_hooks();
    assert!(VectorShape::eval_scratch_stats().is_none());
    assert_eq!(VectorShape::eval_scratch_rest_epoch(), e0.wrapping_add(1));

    // Repeated calls do not duplicate hook registration.
    for _ in 0..8 {
        pair_scene.evaluate(0.0, &mut noop);
    }
    assert!(VectorShape::eval_scratch_stats().is_some());
    let e1 = VectorShape::eval_scratch_rest_epoch();
    run_thread_rest_hooks();
    assert!(VectorShape::eval_scratch_stats().is_none());
    assert_eq!(VectorShape::eval_scratch_rest_epoch(), e1.wrapping_add(1));

    // Mid-scope trim and rest hooks reject returning the checked-out scratch.
    let outer = VectorScene::new(100.0, 100.0).shape(
        VectorShape::morph(MorphPath::from_track(Track::constant(Path {
            subpaths: (0..8)
                .map(|i| Subpath {
                    points: ring_points(6, (i as f32) * 15.0, 0.0, 5.0, 0.0),
                    closed: true,
                })
                .collect(),
        })))
        .stroke_first(true)
        .stroke(VectorStroke::new(Color::WHITE, 2.0).trim(0.0, 0.5)),
    );
    outer.evaluate(
        0.0,
        &mut HookSink {
            on_stroke: run_thread_trim_hooks,
        },
    );
    assert!(VectorShape::eval_scratch_stats().is_none());

    outer.evaluate(
        0.0,
        &mut HookSink {
            on_stroke: run_thread_rest_hooks,
        },
    );
    assert!(VectorShape::eval_scratch_stats().is_none());

    // A stale outer guard cannot overwrite a newer inner scratch parked after the rest hook.
    let inner = VectorScene::new(100.0, 100.0).shape(
        VectorShape::morph(MorphPath::from_track(Track::constant(
            Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]]),
        )))
        .fill_color(Color::WHITE),
    );
    outer.evaluate(
        0.0,
        &mut HookSink {
            on_stroke: || {
                run_thread_rest_hooks();
                inner.evaluate(0.0, &mut NoopSink);
            },
        },
    );
    let st = VectorShape::eval_scratch_stats().expect("post-hook inner scratch retained");
    assert_clean_and_bounded(&st);
    assert!(st.geom_cap >= 1);
    assert_eq!(st.lengths_cap, 0);

    run_thread_rest_hooks();
    assert!(VectorShape::eval_scratch_stats().is_none());
}

#[cfg(panic = "unwind")]
#[test]
fn eval_scratch_panic_clears_caps_and_returns_slot() {
    run_thread_rest_hooks();
    let res = std::panic::catch_unwind(|| {
        let scene = VectorScene::new(100.0, 100.0).shape(
            VectorShape::morph(MorphPath::from_track(Track::constant(oversized_closed_path())))
                .stroke(VectorStroke::new(Color::WHITE, 2.0).trim(0.0, 0.999)),
        );
        scene.evaluate(
            0.0,
            &mut HookSink {
                on_stroke: || panic!("simulated eval panic"),
            },
        );
    });
    let err = res.expect_err("stroke sink must panic");
    assert_eq!(
        err.downcast_ref::<&str>().copied(),
        Some("simulated eval panic")
    );
    let st = VectorShape::eval_scratch_stats().expect("guard returns scratch on unwind");
    assert_clean_and_bounded(&st);
    assert_eq!(st.spare_len, MAX_POOLED_SUBPATHS);

    run_thread_rest_hooks();
}
