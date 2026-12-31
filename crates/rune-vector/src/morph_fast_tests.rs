use std::cell::Cell;
use std::f32::consts::TAU;
use std::ptr;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_motion::Easing;
use rune_shape::{Path, Subpath, dist, slice};

use super::scratch::{
    MORPH_REST_EPOCH, MORPH_SCRATCH, MorphScratchGuard, TRIM_POOLED_POINTS, TRIM_POOLED_SUBPATHS,
    release_morph_scratch, with_morph_scratch,
};
use super::{
    AlignedSubpath, EXACT_SHIFT_LIMIT, MAX_MORPH_SAMPLES, MAX_POOLED_POINTS, MAX_POOLED_SUBPATHS,
    MorphPath, best_cyclic_shift, centroid, ellipse_path, ellipse_path_into, lerp, morph_paths,
    rounded_rect_path, rounded_rect_path_into, subpath_length, trim_path,
};

struct Rng(u64);
impl Rng {
    fn u64(&mut self) -> u64 { let mut x = self.0; x ^= x << 13; x ^= x >> 7; x ^= x << 17; self.0 = x; x }
    fn f32(&mut self, s: f32) -> f32 { (((self.u64() >> 40) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0) * s }
    fn idx(&mut self, hi: usize) -> usize { (self.u64() as usize) % hi }
}

fn assert_bit_exact(got: &Path, want: &Path, ctx: &str) {
    assert_eq!(got.subpaths.len(), want.subpaths.len(), "{ctx}: subpaths");
    for (i, (g, w)) in got.subpaths.iter().zip(&want.subpaths).enumerate() {
        assert_eq!((g.closed, g.points.len()), (w.closed, w.points.len()), "{ctx}: sub {i}");
        for (j, (&gp, &wp)) in g.points.iter().zip(&w.points).enumerate() {
            assert_eq!((gp[0].to_bits(), gp[1].to_bits()), (wp[0].to_bits(), wp[1].to_bits()), "{ctx}: {i}/{j}");
        }
    }
}

fn ref_cost(a: &[[f32; 2]], b: &[[f32; 2]], sh: usize) -> f64 {
    (0..a.len()).fold(0.0f64, |sum, i| {
        let (dx, dy) = ((a[i][0] - b[(i + sh) % a.len()][0]) as f64, (a[i][1] - b[(i + sh) % a.len()][1]) as f64);
        sum + (dx * dx + dy * dy)
    })
}

fn ref_best_shift(a: &[[f32; 2]], b: &[[f32; 2]]) -> usize {
    let n = a.len();
    if n <= 1 || b.len() != n { return 0; }
    let pick = |b0: (usize, f64), it: &mut dyn Iterator<Item = usize>| it.fold(b0, |best, s| {
        let c = ref_cost(a, b, s); if c < best.1 { (s, c) } else { best }
    });
    let zero = (0, ref_cost(a, b, 0));
    if n <= EXACT_SHIFT_LIMIT { return pick(zero, &mut (1..n)).0; }
    let st = (n / 64).max(2);
    let coarse = pick(zero, &mut (st..n).step_by(st));
    pick(coarse, &mut (1..=st).flat_map(|d| [(coarse.0 + d) % n, (coarse.0 + n - (d % n)) % n])).0
}

fn ref_resample(pts: &[[f32; 2]], closed: bool, count: usize) -> Vec<[f32; 2]> {
    if count == 0 || pts.is_empty() { return Vec::new(); }
    let total = subpath_length(pts, closed);
    if pts.len() == 1 || count == 1 || !total.is_finite() || total <= 1e-6 { return vec![pts[0]; count]; }
    let open = usize::from(!closed);
    let (segs, denom, mut out) = (pts.len() - open, (count - open) as f32, Vec::with_capacity(count));
    let (mut idx, mut acc, mut sa, mut sb) = (0usize, 0.0f32, pts[0], pts[1 % pts.len()]);
    let mut slen = dist(sa, sb);
    for i in 0..count {
        let target = total * (i as f32 / denom);
        while idx + 1 < segs && acc + slen < target {
            acc += slen; idx += 1; sa = pts[idx]; sb = pts[(idx + 1) % pts.len()]; slen = dist(sa, sb);
        }
        out.push(lerp(sa, sb, if slen > 1e-6 { ((target - acc) / slen).clamp(0.0, 1.0) } else { 0.0 }));
    }
    out
}

fn ref_morph(from: &Path, to: &Path, t: f32) -> Path {
    if !t.is_finite() || t == 0.0 || from == to { return from.clone(); }
    if t == 1.0 { return to.clone(); }
    let (tc, mut subpaths) = (t.clamp(-0.5, 1.5), Vec::new());
    let lone = |s: &Subpath| { let n = s.points.len().min(MAX_MORPH_SAMPLES); (ref_resample(&s.points, s.closed, n), vec![centroid(&s.points); n]) };
    let mut push = |ra: Vec<[f32; 2]>, rb: Vec<[f32; 2]>, closed: bool| {
        subpaths.push(Subpath { points: ra.iter().zip(&rb).map(|(&a, &b)| lerp(a, b, tc)).collect(), closed });
    };
    for i in 0..from.subpaths.len().max(to.subpaths.len()) {
        match (from.subpaths.get(i), to.subpaths.get(i)) {
            (Some(sa), Some(sb)) if !(sa.points.is_empty() && sb.points.is_empty()) => {
                let closed = sa.closed || sb.closed;
                let min_pts = if closed { 3 } else { 2 };
                let (ra, mut rb) = if sa.points.len() == sb.points.len() && sa.closed == sb.closed && sa.points.len() >= min_pts && sa.points.len() <= MAX_MORPH_SAMPLES {
                    (sa.points.clone(), sb.points.clone())
                } else {
                    let n = sa.points.len().max(sb.points.len()).clamp(min_pts, MAX_MORPH_SAMPLES);
                    let ra = if sa.points.is_empty() { vec![centroid(&sb.points); n] } else { ref_resample(&sa.points, sa.closed, n) };
                    let rb = if sb.points.is_empty() { vec![centroid(&sa.points); n] } else { ref_resample(&sb.points, sb.closed, n) };
                    (ra, rb)
                };
                if closed {
                    let shift = ref_best_shift(&ra, &rb);
                    rb.rotate_left(shift);
                }
                push(ra, rb, closed);
            }
            (Some(sa), None) if !sa.points.is_empty() => { let (o, c) = lone(sa); push(o, c, sa.closed); }
            (None, Some(sb)) if !sb.points.is_empty() => { let (o, c) = lone(sb); push(c, o, sb.closed); }
            _ => {}
        }
    }
    Path { subpaths }
}

fn ref_trim(path: &Path, start: f32, end: f32, offset: f32) -> Path {
    let unit = |v: f32, d: f32| if v.is_nan() { d } else { v.clamp(0.0, 1.0) };
    let (s, e) = (unit(start, 0.0), unit(end, 1.0));
    let span = e - s;
    if span <= 1e-6 || path.subpaths.is_empty() { return Path::new(); }
    if span >= 1.0 - 1e-6 { return path.clone(); }
    let off = Some(offset.rem_euclid(1.0)).filter(|v| v.is_finite()).unwrap_or(0.0);
    let total: f32 = path.subpaths.iter().map(|p| subpath_length(&p.points, p.closed)).sum();
    if !total.is_finite() || total <= 1e-6 { return Path::new(); }
    let mut subpaths = Vec::new();
    let mut add = |a: f32, b: f32| {
        if b <= a + 1e-6 { return; }
        let mut done = 0.0f32;
        for sub in &path.subpaths {
            let len = subpath_length(&sub.points, sub.closed);
            if len <= 0.0 { continue; }
            let (lo, hi) = (a.max(done), b.min(done + len));
            if lo <= done + 1e-6 && hi >= done + len - 1e-6 { subpaths.push(sub.clone()); } else if hi > lo + 1e-6 {
                let mut ring = sub.points.clone();
                if sub.closed && let Some(&f) = sub.points.first() { ring.push(f); }
                let cut = slice(&ring, lo - done, hi - done);
                if cut.len() >= 2 { subpaths.push(Subpath { points: cut, closed: false }); }
            }
            done += len;
        }
    };
    let s0 = (s + off).rem_euclid(1.0);
    if s0 + span <= 1.0 { add(s0 * total, (s0 + span) * total); } else { add(s0 * total, total); add(0.0, (s0 + span - 1.0) * total); }
    Path { subpaths }
}

fn poly(n: usize, r: f32, phase: f32) -> Vec<[f32; 2]> {
    (0..n).map(|i| { let (s, c) = (phase + TAU * (i as f32 / n as f32)).sin_cos(); [r * c, r * s] }).collect()
}

fn warped(n: usize, r: f32, ph: f32, rng: &mut Rng) -> Vec<[f32; 2]> {
    (0..n).map(|i| { let (s, c) = (ph + TAU * (i as f32 / n as f32)).sin_cos(); let rr = r * (0.8 + 0.4 * ((i % 7) as f32 / 6.0)); [rr * c + rng.f32(0.25), rr * s + rng.f32(0.25)] }).collect()
}

struct Parked {
    l: *const f32, s: *const f32, r: *const [f32; 2], a: *const AlignedSubpath,
    cap_s: usize, sp_min: usize, sp: Vec<*const [f32; 2]>,
}

fn parked_at(ms: usize, mp: usize) -> Option<Parked> {
    MORPH_SCRATCH.try_with(|cell| {
        let slot = cell.borrow();
        let s = slot.as_ref()?;
        assert_eq!((s.lengths.len(), s.seg_dists.len(), s.ring.len(), s.aligned.len(), s.spare.iter().map(Vec::len).sum::<usize>()), (0, 0, 0, 0, 0));
        assert!(s.lengths.capacity() <= ms && s.aligned.capacity() <= ms && s.spare.len() <= ms && s.spare.capacity() <= ms);
        let sp_min = s.spare.iter().map(Vec::capacity).min().unwrap_or(0);
        assert!(s.seg_dists.capacity() <= mp && s.ring.capacity() <= mp && s.spare.iter().map(Vec::capacity).max().unwrap_or(0) <= mp);
        Some(Parked { l: s.lengths.as_ptr(), s: s.seg_dists.as_ptr(), r: s.ring.as_ptr(), a: s.aligned.as_ptr(), cap_s: s.seg_dists.capacity(), sp_min, sp: s.spare.iter().map(Vec::as_ptr).collect() })
    }).ok().flatten()
}
fn parked() -> Option<Parked> { parked_at(MAX_POOLED_SUBPATHS, MAX_POOLED_POINTS) }

fn epoch() -> u64 { MORPH_REST_EPOCH.try_with(Cell::get).expect("tls available") }

#[test]
fn best_cyclic_shift_bit_exact_ties_range_and_non_finite() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for n in 3..=512 {
        let a = warped(n, 25.0, 0.17, &mut rng);
        let b = warped(n, 24.5, 0.17 + (n as f32) * 0.11, &mut rng);
        assert_eq!(best_cyclic_shift(&a, &b), ref_best_shift(&a, &b), "warped {n}");
        let mut rot = a.clone();
        rot.rotate_right(n / 2);
        assert_eq!(best_cyclic_shift(&a, &rot), ref_best_shift(&a, &rot), "rot {n}");
    }
    for n in [3, 4, 5, 6, 8, 12, 16, 64, 128, 129, 200, 256, 512] {
        let (a, b) = (poly(n, 10.0, 0.0), poly(n, 10.0, TAU / (2.0 * n as f32)));
        assert_eq!(best_cyclic_shift(&a, &a), 0, "id tie {n}");
        assert_eq!(best_cyclic_shift(&a, &b), ref_best_shift(&a, &b), "half tie {n}");
    }
    for (a, b) in [
        ([[f32::NAN, 0.0], [1.0, 0.0], [0.0, 1.0]], [[1.0, 0.0], [0.0, 1.0], [2.0, 0.0]]),
        ([[f32::INFINITY, 0.0], [0.0, 1.0], [1.0, 0.0]], [[f32::INFINITY, 0.0], [1.0, 0.0], [0.0, 1.0]]),
        ([[f32::NEG_INFINITY, 1.0], [2.0, 3.0], [4.0, 5.0]], [[0.0, 0.0], [f32::INFINITY, 1.0], [2.0, 3.0]]),
        ([[f32::MAX, 0.0], [f32::MIN, 0.0], [0.0, 1.0]], [[f32::MIN, 0.0], [f32::MAX, 0.0], [0.0, 1.0]]),
    ] { assert_eq!(best_cyclic_shift(&a, &b), ref_best_shift(&a, &b)); }
    let (mut a16, mut b16) = (vec![[f32::MAX, 0.0]; 16], vec![[f32::MIN, 0.0]; 16]);
    (a16[11], b16[3]) = ([0.0, 0.0], [0.0, 0.0]);
    assert_eq!(best_cyclic_shift(&a16, &b16), ref_best_shift(&a16, &b16));
    a16[15][1] = f32::NAN;
    assert_eq!(best_cyclic_shift(&a16, &b16), ref_best_shift(&a16, &b16));
}

#[test]
fn morph_and_trim_bit_exact_across_compound_edges() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let sub = |points: Vec<[f32; 2]>, closed: bool| Subpath { points, closed };
    let fixtures = [
        Path::new(),
        Path { subpaths: vec![sub(Vec::new(), false), sub(vec![[3.0, -4.0]], true)] },
        Path { subpaths: vec![sub(vec![[0.0, 0.0], [10.0, 5.0]], true)] },
        Path { subpaths: vec![sub(vec![[2.0, 2.0]; 5], true), sub(vec![[0.0, 0.0], [1e-8, 0.0]], false)] },
        Path { subpaths: vec![sub(poly(6, 20.0, 0.0), false), sub(poly(8, 12.0, 0.2), true)] },
        Path { subpaths: vec![sub(poly(129, 15.0, 0.3), true), sub(vec![[1.0, 2.0], [9.0, 4.0], [3.0, 11.0]], false), sub(poly(4, 5.0, 0.0), true)] },
        Path { subpaths: vec![sub(vec![[f32::NAN, 0.0], [10.0, 0.0], [0.0, 10.0]], true), sub(vec![[f32::INFINITY, 1.0], [2.0, 3.0]], false)] },
        Path { subpaths: vec![sub(poly(600, 30.0, -0.4), true)] },
    ];
    let ts: [f32; 12] = [-0.8, -0.5, -0.0, 0.0, 0.37, 0.5, 1.0, 1.35, 1.5, 2.0, f32::NAN, f32::INFINITY];
    for (i, a) in fixtures.iter().enumerate() {
        for (j, b) in fixtures.iter().enumerate() { for &t in &ts { assert_bit_exact(&morph_paths(a, b, t), &ref_morph(a, b, t), &format!("m {i}/{j}")); } }
        for &(s, e, o) in &[(0.0, 0.0, 0.0), (0.0, 1.0, 0.2), (0.15, 0.72, 0.0), (0.2, 0.85, 0.65), (0.1, 0.4, -1.3), (f32::NAN, 0.5, f32::INFINITY)] {
            assert_bit_exact(&trim_path(a, s, e, o), &ref_trim(a, s, e, o), &format!("tr {i}"));
        }
    }
    let mk = |r: &mut Rng| Path { subpaths: (0..r.idx(5)).map(|_| sub((0..r.idx(24)).map(|_| [r.f32(50.0), r.f32(50.0)]).collect(), r.u64() & 1 == 0)).collect() };
    for k in 0..80 { let (a, b, t) = (mk(&mut rng), mk(&mut rng), rng.f32(1.5)); assert_bit_exact(&morph_paths(&a, &b, t), &ref_morph(&a, &b, t), &format!("r {k}")); }
}

#[test]
fn morph_scratch_lifecycle_reuse_trim_rest_and_epochs() {
    release_morph_scratch();
    assert!(parked().is_none());
    let p0 = Path { subpaths: vec![Subpath { points: poly(32, 10.0, 0.0), closed: true }] };
    let p1 = Path { subpaths: vec![Subpath { points: poly(32, 14.0, 0.4), closed: true }] };
    assert_eq!(morph_paths(&p0, &p1, 0.4).subpaths.len(), 1);
    let s1 = parked().expect("pooled");
    assert_eq!(s1.sp.len(), 2);
    assert_eq!(morph_paths(&p0, &p1, 0.6).subpaths.len(), 1);
    let s2 = parked().expect("reused");
    assert!(ptr::eq(s1.s, s2.s) && ptr::eq(s1.a, s2.a) && s2.sp.len() == 2);
    assert!((ptr::eq(s2.sp[0], s1.sp[0]) && ptr::eq(s2.sp[1], s1.sp[1])) || (ptr::eq(s2.sp[0], s1.sp[1]) && ptr::eq(s2.sp[1], s1.sp[0])));
    assert!(!trim_path(&p0, 0.1, 0.7, 0.5).subpaths.is_empty());
    let t1 = parked().expect("trimmed");
    assert!(!trim_path(&p0, 0.2, 0.8, 0.9).subpaths.is_empty());
    let t2 = parked().expect("trim reused");
    assert!(ptr::eq(t1.l, t2.l) && ptr::eq(t1.r, t2.r));

    let seed = |cap: usize| -> *const [f32; 2] {
        let mut p: *const [f32; 2] = ptr::null();
        with_morph_scratch(|s| { s.spare.clear(); let v = Vec::with_capacity(cap); p = v.as_ptr(); s.spare.push(v); });
        p
    };
    let (mut want, morph) = (Path::new(), MorphPath::between(p0.clone(), p1.clone(), 1.0, Easing::LINEAR));
    let mut check_pop = |cap: usize, tag: &str, build: &dyn Fn() -> Path, ref_into: &dyn Fn(&mut Path)| {
        let p = seed(cap);
        ref_into(&mut want);
        let got = build();
        assert_bit_exact(&got, &want, tag);
        assert!(ptr::eq(got.subpaths[0].points.as_ptr(), p), "{tag} reuse");
    };
    check_pop(256, "ellipse", &|| ellipse_path([1.0, 2.0], [4.0, 6.0]), &|o| ellipse_path_into([1.0, 2.0], [4.0, 6.0], &mut Vec::new(), o));
    check_pop(64, "rect", &|| rounded_rect_path([0.0, 0.0, 12.0, 8.0], [0.0; 4]), &|o| rounded_rect_path_into([0.0, 0.0, 12.0, 8.0], [0.0; 4], &mut Vec::new(), o));
    check_pop(128, "sample", &|| morph.sample(0.5), &|o| morph.sample_into(0.5, &mut Vec::new(), o));
    rounded_rect_path_into([0.0, 0.0, 12.0, 8.0], [2.0; 4], &mut Vec::new(), &mut want);
    assert_bit_exact(&rounded_rect_path([0.0, 0.0, 12.0, 8.0], [2.0; 4]), &want, "rrect");

    with_morph_scratch(|s| {
        s.spare.clear();
        s.aligned.push(AlignedSubpath { from: vec![[0.0, 0.0]; 12], to: vec![[1.0, 1.0]; 12], closed: false });
    });
    let rec = parked().expect("recycled");
    assert!(rec.sp.len() == 2 && rec.sp_min >= 12);
    with_morph_scratch(|s| {
        s.lengths.reserve(64); s.seg_dists.reserve(2048); s.ring.reserve(2048); s.aligned.reserve(64);
        for _ in 0..40 { s.spare.push(Vec::with_capacity(2048)); }
    });
    drop(parked());
    let e0 = epoch(); run_thread_trim_hooks(); assert_eq!(epoch(), e0.wrapping_add(1));
    drop(parked_at(TRIM_POOLED_SUBPATHS, TRIM_POOLED_POINTS));
    release_morph_scratch();
    with_morph_scratch(|s| { s.seg_dists.reserve(32); s.spare.push(Vec::with_capacity(32)); });
    run_thread_trim_hooks();
    let kept = parked_at(TRIM_POOLED_SUBPATHS, TRIM_POOLED_POINTS).expect("small kept");
    assert!(kept.cap_s >= 32 && kept.sp.len() == 1);

    for _ in 0..8 { assert_eq!(morph_paths(&p0, &p1, 0.25).subpaths.len(), 1); }
    let e1 = epoch();
    run_thread_rest_hooks();
    assert!(parked().is_none() && epoch() == e1.wrapping_add(1));

    for drop_a_first in [true, false] {
        release_morph_scratch();
        let mut a = MorphScratchGuard::checkout(); a.scratch.seg_dists.reserve(64);
        run_thread_rest_hooks();
        let mut b = MorphScratchGuard::checkout(); b.scratch.seg_dists.reserve(16); let bp = b.scratch.seg_dists.as_ptr();
        if drop_a_first { drop(a); assert!(parked().is_none()); drop(b); } else { drop(b); drop(a); }
        assert!(ptr::eq(parked().expect("B kept").s, bp));
    }
    let mut a = MorphScratchGuard::checkout(); a.scratch.seg_dists.reserve(64);
    run_thread_trim_hooks(); drop(a); assert!(parked().is_none());
    run_thread_rest_hooks();
}

#[test]
fn morph_scratch_reentrancy_and_borrow_contention() {
    release_morph_scratch();
    let mut inner_ptr: *const f32 = ptr::null();
    with_morph_scratch(|outer| {
        outer.seg_dists.reserve(64); let op = outer.seg_dists.as_ptr();
        with_morph_scratch(|inner| { inner.seg_dists.reserve(16); inner_ptr = inner.seg_dists.as_ptr(); assert!(!ptr::eq(op, inner_ptr)); });
        assert!(ptr::eq(parked().expect("inner").s, inner_ptr));
    });
    assert!(ptr::eq(parked().expect("keeps inner").s, inner_ptr));
    MORPH_SCRATCH.try_with(|cell| {
        let held = cell.borrow();
        let a = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]]);
        let b = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
        assert_eq!(morph_paths(&a, &b, 0.5).subpaths.len(), 1);
        drop(held);
    }).expect("tls available");
    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn morph_scratch_discards_on_unwind() {
    use std::panic::catch_unwind;
    release_morph_scratch();
    with_morph_scratch(|s| s.seg_dists.reserve(32));
    let res = catch_unwind(|| { with_morph_scratch(|s| { s.seg_dists.push(1.0); panic!("boom"); }); });
    assert!(res.is_err() && parked().is_none());
    run_thread_rest_hooks();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn morph_scratch_isolated_across_threads() {
    use std::thread;
    release_morph_scratch();
    with_morph_scratch(|s| s.seg_dists.reserve(16));
    let mp = parked().expect("main").s;
    thread::spawn(|| { assert!(parked().is_none()); with_morph_scratch(|s| s.seg_dists.reserve(16)); run_thread_rest_hooks(); assert!(parked().is_none()); }).join().expect("worker");
    assert!(ptr::eq(parked().expect("main intact").s, mp));
    run_thread_rest_hooks();
}
