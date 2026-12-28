//! Tests for reusable scratch buffers, bit-exactness against a self-contained pre-change
//! allocating oracle, oversize shedding, `trim()`/`release()`, and `SMOOTHING_GAUGE` accounting
//! in [`super::Smoothing`].

use rune_font::FontRef;

use crate::raster::macos::smoothing::*;
use rune_core::color::Color;
use rune_font::{F2Dot14, GlyphId, GlyphScratch, OutlineSink};
use rune_svg::aaa::Mask;
use rune_svg::{Command, Format, Origin, Placement};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");

const ALL_PIPELINES: [ApplePipeline; 8] = [
    ApplePipeline { dilate: false, flatten: false, hint: false },
    ApplePipeline { dilate: false, flatten: false, hint: true },
    ApplePipeline { dilate: false, flatten: true, hint: false },
    ApplePipeline { dilate: false, flatten: true, hint: true },
    ApplePipeline { dilate: true, flatten: false, hint: false },
    ApplePipeline { dilate: true, flatten: false, hint: true },
    ApplePipeline { dilate: true, flatten: true, hint: false },
    ApplePipeline { dilate: true, flatten: true, hint: true },
];

const REF_QUAD_FLATNESS: f64 = 0.6400000000000001;
const REF_CUBIC_FLATNESS: f64 = 0.07111111111111111;
const REF_MAX_DEPTH: u32 = 22;

struct RefDesignPen {
    scale: f64,
    path: Path,
}

impl RefDesignPen {
    fn p(&self, x: f32, y: f32) -> Point {
        [x as f64 * self.scale, y as f64 * self.scale]
    }
}

impl OutlineSink for RefDesignPen {
    fn move_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Cmd::Move(a)); }
    fn line_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Cmd::Line(a)); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (a, b) = (self.p(cx0, cy0), self.p(x, y));
        self.path.push(Cmd::Quad(a, b));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (a, b, c) = (self.p(c0x, c0y), self.p(c1x, c1y), self.p(x, y));
        self.path.push(Cmd::Cubic(a, b, c));
    }
    fn close(&mut self) { self.path.push(Cmd::Close); }
}

fn ref_design_outline(font: &FontRef<'_>, coords: &[i16], glyph: u16, ppem: f64) -> Option<Path> {
    let upem = font.head().ok()?.units_per_em;
    let location: Vec<F2Dot14> = coords.iter().map(|&c| F2Dot14::from_raw(c)).collect();
    let mut pen = RefDesignPen { scale: ppem / upem as f64, path: Vec::new() };
    let mut scratch = GlyphScratch::new();
    font.outline_glyph(GlyphId::new(glyph), &location, &mut scratch, &mut pen).ok()?;
    Some(pen.path)
}

fn ref_normalize(path: &[Cmd]) -> Path {
    let mut area = 0.0;
    let mut prev = [0.0; 2];
    let mut first = prev;
    for c in path {
        match *c {
            Cmd::Move(p) => {
                prev = p;
                first = p;
            }
            Cmd::Line(p) => {
                area += prev[0] * p[1] - p[0] * prev[1];
                prev = p;
            }
            Cmd::Quad(q, p) => {
                area += curve_area([prev, lerp(prev, q, 2.0 / 3.0), lerp(p, q, 2.0 / 3.0), p]);
                prev = p;
            }
            Cmd::Cubic(a, b, p) => {
                area += curve_area([prev, a, b, p]);
                prev = p;
            }
            Cmd::Close => {
                area += prev[0] * first[1] - first[0] * prev[1];
                prev = first;
            }
        }
    }
    if area >= 0.0 {
        return path.to_vec();
    }
    fn flush(segs: &mut Vec<(Point, Cmd)>, out: &mut Path, cur: Point) {
        if segs.is_empty() {
            return;
        }
        out.push(Cmd::Move(cur));
        for (p, c) in segs.drain(..).rev() {
            out.push(match c {
                Cmd::Quad(a, _) => Cmd::Quad(a, p),
                Cmd::Cubic(a, b, _) => Cmd::Cubic(b, a, p),
                _ => Cmd::Line(p),
            });
        }
        out.push(Cmd::Close);
    }
    let mut out = vec![];
    let mut segs = vec![];
    let mut start = [0.0; 2];
    let mut cur = start;
    for c in path {
        match *c {
            Cmd::Move(p) => {
                flush(&mut segs, &mut out, cur);
                start = p;
                cur = p;
            }
            Cmd::Close => {
                flush(&mut segs, &mut out, cur);
                cur = start;
            }
            _ => {
                segs.push((cur, *c));
                cur = c.end().unwrap_or(cur);
            }
        }
    }
    flush(&mut segs, &mut out, cur);
    out
}

fn ref_dilate(path: &[Cmd], dx: f64, dy: f64) -> Path {
    let mut d = Dilator { out: vec![], cur: [0.0; 2], first: [0.0; 2], started: false, dx: dx as f32, dy: dy as f32 };
    for c in ref_normalize(path) {
        match c {
            Cmd::Move(p) => {
                d.close();
                d.cur = f32p(p);
                d.first = d.cur;
            }
            Cmd::Line(p) => d.emit(p, None),
            Cmd::Quad(q, p) => {
                let qc = q.map(|x| (2.0 * x / 3.0) as f32);
                let a = [(d.cur[0] as f32 / 3.0 + qc[0]) as f64, (d.cur[1] as f32 / 3.0 + qc[1]) as f64];
                let b = [p[0] / 3.0 + qc[0] as f64, p[1] / 3.0 + qc[1] as f64];
                d.cubic([d.cur, a, b, p]);
            }
            Cmd::Cubic(a, b, p) => d.cubic([d.cur, a, b, p]),
            Cmd::Close => d.close(),
        }
    }
    d.close();
    d.out
}

fn ref_flatten_cubic(p: [Point; 4], depth: u32, out: &mut Path) {
    let flat = (0..2).all(|k| {
        let a = (p[0][k] + p[2][k]) - 2.0 * p[1][k];
        let b = (p[1][k] + p[3][k]) - 2.0 * p[2][k];
        a * a <= REF_CUBIC_FLATNESS && b * b <= REF_CUBIC_FLATNESS
    });
    if flat || depth > REF_MAX_DEPTH {
        out.push(Cmd::Line(p[3]));
    } else {
        let (a, b) = split(p, 0.5);
        ref_flatten_cubic(a, depth + 1, out);
        ref_flatten_cubic(b, depth + 1, out);
    }
}

fn ref_flatten_quad(p: [Point; 3], depth: u32, out: &mut Path) {
    let flat = (0..2).all(|k| {
        let a = p[0][k] + p[2][k] - 2.0 * p[1][k];
        a * a <= REF_QUAD_FLATNESS
    });
    if flat || depth > REF_MAX_DEPTH {
        out.push(Cmd::Line(p[2]));
    } else {
        let a = lerp(p[0], p[1], 0.5);
        let b = lerp(p[1], p[2], 0.5);
        let m = lerp(a, b, 0.5);
        ref_flatten_quad([p[0], a, m], depth + 1, out);
        ref_flatten_quad([m, b, p[2]], depth + 1, out);
    }
}

fn ref_flatten(path: &[Cmd]) -> Path {
    let mut out = Vec::with_capacity(path.len() * 4);
    let mut cur = [0.0; 2];
    let mut first = cur;
    for c in path {
        match *c {
            Cmd::Move(p) => {
                cur = f32p(p);
                first = cur;
                out.push(Cmd::Move(cur));
            }
            Cmd::Line(p) => {
                cur = f32p(p);
                out.push(Cmd::Line(cur));
            }
            Cmd::Cubic(a, b, p) => {
                ref_flatten_cubic([cur, f32p(a), f32p(b), f32p(p)], 0, &mut out);
                cur = f32p(p);
            }
            Cmd::Quad(a, p) => {
                ref_flatten_quad([cur, f32p(a), f32p(p)], 0, &mut out);
                cur = f32p(p);
            }
            Cmd::Close => {
                out.push(Cmd::Close);
                cur = first;
            }
        }
    }
    out
}

fn ref_prepare_outline(
    path: &[Cmd],
    pipeline: ApplePipeline,
    ppem: f64,
    radius: f64,
    phase: Point,
    metrics: Option<HintMetrics>,
) -> Path {
    let moved: Path = path.iter().map(|c| c.map(|v| [v[0] + phase[0], v[1] + phase[1]])).collect();
    let (mut out, radius) = if pipeline.dilate { (ref_dilate(&moved, radius, radius), radius) } else { (moved, 0.0) };
    if pipeline.hint && phase[1] == 0.0 && let Some(t) = metrics.and_then(|m| autohint(m, ppem, radius)) {
        out = out.into_iter().map(|c| c.map(|v| [v[0], t.apply(v[1])])).collect();
    }
    if pipeline.flatten { ref_flatten(&out) } else { out }
}

fn ref_mask(path: &[Cmd]) -> (Vec<u8>, Placement) {
    let p = |v: Point| rune_svg::Point::new(v[0] as f32, v[1] as f32);
    let cmds: Vec<Command> = path
        .iter()
        .map(|c| match *c {
            Cmd::Move(a) => Command::MoveTo(p(a)),
            Cmd::Line(a) => Command::LineTo(p(a)),
            Cmd::Quad(a, b) => Command::QuadTo(p(a), p(b)),
            Cmd::Cubic(a, b, c) => Command::CurveTo(p(a), p(b), p(c)),
            Cmd::Close => Command::Close,
        })
        .collect();
    Mask::new(&cmds[..]).format(Format::Alpha).origin(Origin::BottomLeft).cell_accumulation(true).render()
}

/// Self-contained pre-change allocating oracle independent of [`SmoothingScratch`].
fn oracle_mask(pipeline: ApplePipeline, job: &Job<'_>) -> Option<(Vec<u8>, Placement)> {
    let path = ref_design_outline(job.font, job.coords, job.glyph, job.ppem as f64)?;
    let path = if job.skew == 0 {
        path
    } else {
        let t = (job.skew as f64).to_radians().tan();
        path.into_iter().map(|c| c.map(|p| [p[1].mul_add(t, p[0]), p[1]])).collect()
    };
    let metrics = if pipeline.hint && job.skew == 0 && hint::eligible(job.ppem as f64) {
        truetype_metrics(job.font, job.coords)
    } else {
        None
    };
    let mut path = ref_prepare_outline(&path, pipeline, job.ppem as f64, job.radius, [job.phase_x as f64, 0.0], metrics);
    if job.shift_y != 0.0 {
        let dy = -job.shift_y as f64;
        path = path.into_iter().map(|c| c.map(|v| [v[0], v[1] + dy])).collect();
    }
    (!path.is_empty()).then(|| ref_mask(&path))
}

fn assert_mask_exact(got: Option<(Vec<u8>, Placement)>, want: Option<(Vec<u8>, Placement)>, ctx: &str) {
    match (got, want) {
        (None, None) => {}
        (Some((g_data, g_at)), Some((w_data, w_at))) => {
            assert_eq!(
                (g_at.left, g_at.top, g_at.width, g_at.height),
                (w_at.left, w_at.top, w_at.width, w_at.height),
                "{ctx}: placement mismatch"
            );
            assert_eq!(g_data, w_data, "{ctx}: coverage bytes mismatch");
        }
        (g, w) => panic!("{ctx}: Some/None mismatch (got {}, want {})", g.is_some(), w.is_some()),
    }
}

fn glyph_id(font: &FontRef<'_>, ch: char) -> u16 {
    font.cmap().unwrap().map(ch).expect("glyph in Inter Regular").to_u16()
}

#[test]
fn scratch_reuse_matches_fresh_oracle_across_all_pipelines_and_inter_charset() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let glyphs: Vec<u16> = (0..font.maxp().unwrap().num_glyphs).collect();
    assert!(glyphs.len() > 500, "expected full Inter charset, got {} glyphs", glyphs.len());

    let sizes = [12.0_f32, 14.0, 13.5, 24.0];
    let phases = [0.0_f32, 0.25, 0.5, 0.75];
    let shifts = [0.0_f32, 0.375, -0.25];
    let skews = [0_u8, 12];

    let mut smoothing = Smoothing::default();

    let no_op = ApplePipeline { dilate: false, flatten: false, hint: false };
    let mut oracle_checked = 0usize;

    // Sweep every glyph in the bundled Inter Regular charset across all 8 pipelines.
    for (pi, pipeline) in ALL_PIPELINES.into_iter().enumerate() {
        smoothing.set_pipeline(pipeline);
        for (idx, &glyph) in glyphs.iter().enumerate() {
            let mix = idx.wrapping_add(pi.wrapping_mul(3));
            let ppem = sizes[mix % sizes.len()];
            let phase_x = phases[idx % phases.len()];
            let shift_y = shifts[mix % shifts.len()];
            let bucket = (mix % 5) as u8;
            let skew = skews[(idx + pi) % skews.len()];
            let radius = if pipeline.dilate { radius_for_bucket(ppem as f64, bucket) } else { 0.0 };
            let job = Job { font: &font, key: (1, 0, 0), coords: &[], glyph, ppem, phase_x, shift_y, radius, skew };
            let ctx = format!("charset idx={idx} g={glyph} {pipeline:?} ppem={ppem} px={phase_x} sy={shift_y} b={bucket} skew={skew}");
            let got = smoothing.mask(&job);
            let mut fresh = Smoothing::default();
            fresh.set_pipeline(pipeline);
            assert_mask_exact(got.clone(), fresh.mask(&job), &ctx);

            // `oracle_mask` predates non-zero overlap resolution, so compare against it on every
            // glyph whose outline is untouched by the overlap pass (e.g. skipping composite glyphs
            // whose diacritic overlaps the base contour with the same winding).
            let plain = ref_design_outline(job.font, job.coords, job.glyph, job.ppem as f64).is_none_or(|raw| {
                let skewed: Path = if job.skew == 0 {
                    raw
                } else {
                    let t = (job.skew as f64).to_radians().tan();
                    raw.into_iter().map(|c| c.map(|p| [p[1].mul_add(t, p[0]), p[1]])).collect()
                };
                let probe = if pipeline.dilate {
                    skewed.into_iter().map(|c| c.map(|v| [v[0] + phase_x as f64, v[1]])).collect()
                } else {
                    let metrics = if pipeline.hint && job.skew == 0 && hint::eligible(job.ppem as f64) {
                        truetype_metrics(job.font, job.coords)
                    } else {
                        None
                    };
                    ref_prepare_outline(&skewed, pipeline, job.ppem as f64, 0.0, [phase_x as f64, 0.0], metrics)
                };
                prepare_outline(&probe, no_op, job.ppem as f64, 0.0, [0.0, 0.0], None) == probe
            });
            if plain {
                assert_mask_exact(got, oracle_mask(pipeline, &job), &ctx);
                oracle_checked += 1;
            }
        }
    }
    assert!(
        oracle_checked > glyphs.len() * 6,
        "expected most Inter glyphs to remain plain and match the allocating oracle, got {oracle_checked}/{}",
        glyphs.len() * ALL_PIPELINES.len()
    );

    // Exhaustive 8-pipeline matrix over representative glyphs, sizes, phases, shifts, radii, skews.
    let sample = [glyph_id(&font, ' '), glyph_id(&font, 'g'), glyph_id(&font, '@'), glyph_id(&font, 'Q')];
    for pipeline in ALL_PIPELINES {
        smoothing.set_pipeline(pipeline);
        for ppem in sizes {
            for (gi, glyph) in sample.into_iter().enumerate() {
                for phase_x in [0.0_f32, 0.25] {
                    for shift_y in [0.0_f32, 0.375] {
                        for skew in skews {
                            let bucket = ((gi + skew as usize) % 5) as u8;
                            let radius = radius_for_bucket(ppem as f64, bucket);
                            let job = Job { font: &font, key: (1, 0, 0), coords: &[], glyph, ppem, phase_x, shift_y, radius, skew };
                            let ctx = format!("matrix g={glyph} {pipeline:?} ppem={ppem} px={phase_x} sy={shift_y} b={bucket} skew={skew}");
                            assert_mask_exact(smoothing.mask(&job), oracle_mask(pipeline, &job), &ctx);
                        }
                    }
                }
            }
            for bucket in 0..=4u8 {
                let radius = radius_for_bucket(ppem as f64, bucket);
                for glyph in [glyph_id(&font, '@'), glyph_id(&font, 'g')] {
                    let job = Job { font: &font, key: (1, 0, 0), coords: &[], glyph, ppem, phase_x: 0.25, shift_y: 0.0, radius, skew: 0 };
                    let ctx = format!("bucket g={glyph} {pipeline:?} ppem={ppem} b={bucket}");
                    assert_mask_exact(smoothing.mask(&job), oracle_mask(pipeline, &job), &ctx);
                }
            }
        }
    }

    // Heap fallback path for > 16 variation coordinates matches oracle bit-for-bit.
    let many_coords = [0_i16; 20];
    smoothing.set_pipeline(ApplePipeline::SMOOTHED);
    let job = Job {
        font: &font,
        key: (1, 0, 99),
        coords: &many_coords,
        glyph: glyph_id(&font, '@'),
        ppem: 14.0,
        phase_x: 0.0,
        shift_y: 0.0,
        radius: radius_for_bucket(14.0, 2),
        skew: 0,
    };
    assert_mask_exact(smoothing.mask(&job), oracle_mask(ApplePipeline::SMOOTHED, &job), "coords > 16");
}

#[test]
fn phase_zero_normalizes_neg_zero_and_positive_area_avoids_copy() {
    let neg_zero = vec![
        Cmd::Move([-0.0, -0.0]),
        Cmd::Line([10.0, -0.0]),
        Cmd::Line([10.0, 10.0]),
        Cmd::Close,
    ];
    let pipeline = ApplePipeline { dilate: false, flatten: false, hint: false };
    let mut scratch = SmoothingScratch::default();
    scratch.path_a.extend_from_slice(&neg_zero);
    prepare_outline_into(&mut scratch, pipeline, 14.0, 0.0, [0.0, 0.0], None);
    let want = ref_prepare_outline(&neg_zero, pipeline, 14.0, 0.0, [0.0, 0.0], None);
    assert_eq!(scratch.path_a.len(), want.len());
    for (g, w) in scratch.path_a.iter().zip(&want) {
        match (*g, *w) {
            (Cmd::Move(a), Cmd::Move(b)) | (Cmd::Line(a), Cmd::Line(b)) => {
                assert_eq!((a[0].to_bits(), a[1].to_bits()), (b[0].to_bits(), b[1].to_bits()));
                assert!(!a[0].is_sign_negative() && !a[1].is_sign_negative());
            }
            (Cmd::Close, Cmd::Close) => {}
            _ => panic!("unexpected cmd mismatch: {g:?} vs {w:?}"),
        }
    }

    // Positive signed area leaves `path_a` untouched with zero copy or swap.
    let ptr_before = scratch.path_a.as_ptr();
    assert_eq!(scratch.path_b.capacity(), 0);
    normalize_into(&mut scratch);
    assert_eq!(scratch.path_a.as_ptr(), ptr_before);
    assert_eq!(scratch.path_b.capacity(), 0);
}

#[test]
fn scratch_pointers_and_capacities_stabilize_on_reuse() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let mut smoothing = Smoothing::default();
    smoothing.set_pipeline(ApplePipeline::SMOOTHED);

    // Two warmup rounds ensure both ping-pong path buffers (`path_a` and `path_b`), `segs`, and
    // `cmds` reach high-water capacity on complex 24 px glyphs.
    for _ in 0..2 {
        for ch in ['@', '&', '%', 'W'] {
            let job = Job {
                font: &font,
                key: (7, 0, 0),
                coords: &[],
                glyph: glyph_id(&font, ch),
                ppem: 24.0,
                phase_x: 0.25,
                shift_y: 0.0,
                radius: radius_for_bucket(24.0, 4),
                skew: 0,
            };
            assert!(smoothing.mask(&job).is_some());
        }
    }

    // `path_a` and `path_b` ping-pong across odd-swap pipelines; compare their sorted pair.
    let snapshot = |s: &Smoothing| {
        let mut paths = [
            (s.scratch.path_a.as_ptr(), s.scratch.path_a.capacity()),
            (s.scratch.path_b.as_ptr(), s.scratch.path_b.capacity()),
        ];
        paths.sort_unstable();
        (
            paths,
            (s.scratch.segs.as_ptr(), s.scratch.segs.capacity()),
            (s.scratch.cmds.as_ptr(), s.scratch.cmds.capacity()),
        )
    };
    let warmed = snapshot(&smoothing);
    assert!(warmed.0[0].1 > 0 && warmed.0[1].1 > 0 && warmed.1.1 > 0 && warmed.2.1 > 0);
    assert!(smoothing.scratch.heap_bytes() <= MAX_SCRATCH_BYTES);

    for pipeline in [ApplePipeline::SMOOTHED, ApplePipeline::UNSMOOTHED] {
        smoothing.set_pipeline(pipeline);
        for ppem in [12.0_f32, 14.0] {
            for ch in ['a', 'e', 'i', 'o', 'u', 'H', 'l', '1'] {
                let job = Job {
                    font: &font,
                    key: (7, 0, 0),
                    coords: &[],
                    glyph: glyph_id(&font, ch),
                    ppem,
                    phase_x: 0.5,
                    shift_y: 0.25,
                    radius: if pipeline.dilate { radius_for_bucket(ppem as f64, 2) } else { 0.0 },
                    skew: 0,
                };
                assert!(smoothing.mask(&job).is_some());
                assert_eq!(snapshot(&smoothing), warmed, "unexpected scratch reallocation on '{ch}' at {ppem}px");
                assert!(
                    smoothing.scratch.path_a.is_empty()
                        && smoothing.scratch.path_b.is_empty()
                        && smoothing.scratch.segs.is_empty()
                        && smoothing.scratch.cmds.is_empty()
                );
            }
        }
    }
}

#[test]
fn oversize_cap_trim_release_and_drop_update_smoothing_gauge() {
    assert_eq!(SMOOTHING_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let font = FontRef::from_index(INTER, 0).unwrap();
    let mut smoothing = Smoothing::default();
    smoothing.set_pipeline(ApplePipeline::SMOOTHED);
    assert_eq!(smoothing.heap_bytes(), 0);
    assert_eq!(smoothing.scratch.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), 0);
    }

    let make_job = |glyph: u16| Job {
        font: &font,
        key: (42, 0, 0),
        coords: &[],
        glyph,
        ppem: 16.0,
        phase_x: 0.0,
        shift_y: 0.0,
        radius: radius_for_bucket(16.0, 4),
        skew: 0,
    };
    let at_glyph = glyph_id(&font, '@');
    smoothing.set_inks(Color::WHITE, &[]);
    assert!(smoothing.mask(&make_job(at_glyph)).is_some());
    assert!(smoothing.scratch.heap_bytes() > 0 && smoothing.scratch.heap_bytes() <= MAX_SCRATCH_BYTES);
    assert!(smoothing.heap_bytes() >= smoothing.scratch.heap_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), smoothing.heap_bytes());
        assert!(SMOOTHING_GAUGE.get() >= smoothing.heap_bytes() as i64);
    }

    // Exceeding the 512 KiB cap sheds all scratch buffers on both normal and early-None returns.
    let over_cmds = MAX_SCRATCH_BYTES / std::mem::size_of::<Cmd>() + 64;
    smoothing.scratch.path_a.reserve(over_cmds);
    assert!(smoothing.scratch.heap_bytes() > MAX_SCRATCH_BYTES);
    assert!(smoothing.mask(&make_job(at_glyph)).is_some());
    assert_eq!(smoothing.scratch.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), smoothing.heap_bytes());
    }

    smoothing.scratch.path_a.reserve(over_cmds);
    assert!(smoothing.scratch.heap_bytes() > MAX_SCRATCH_BYTES);
    assert!(smoothing.mask(&make_job(u16::MAX)).is_none());
    assert_eq!(smoothing.scratch.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), smoothing.heap_bytes());
    }

    // `trim()` drops all scratch buffers to 0 capacity while keeping metrics and syncing gauge.
    assert!(smoothing.mask(&make_job(at_glyph)).is_some());
    assert!(smoothing.scratch.heap_bytes() > 0);
    smoothing.trim();
    assert_eq!(smoothing.scratch.heap_bytes(), 0);
    assert!(!smoothing.metrics.is_empty());
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), smoothing.heap_bytes());
    }

    // `release()` drops inks, metrics, and scratch to 0 and zeroes the gauge lease.
    assert!(smoothing.mask(&make_job(at_glyph)).is_some());
    smoothing.release();
    assert_eq!(smoothing.scratch.heap_bytes(), 0);
    assert_eq!(smoothing.heap_bytes(), 0);
    assert_eq!(smoothing.inks.capacity(), 0);
    assert_eq!(smoothing.metrics.capacity(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(smoothing.gauge.bytes(), 0);
    }

    // `TextSystem::private_cache_bytes` accounts for live `apple.heap_bytes()`.
    let mut ts = crate::TextSystem::default();
    ts.set_font_smoothing(crate::FontSmoothing::On);
    ts.set_apple_pipeline(ApplePipeline::SMOOTHED);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let mut quads = Vec::new();
    ts.glyphs("Hamburg@", rune_core::tok::TextStyle::new(16.0, 400.0), 1.0, [0.0, 0.0], &mut quads);
    assert!(ts.raster.apple.heap_bytes() > 0);
    assert!(ts.private_cache_bytes() >= ts.raster.apple.heap_bytes() as u64);

    // `Drop` returns the exact leased bytes to the gauge.
    static DROP_TEST_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.rune.text.smoothing.drop");
    {
        let mut scoped = Smoothing::default();
        scoped.gauge = procwatch::Lease::empty(&DROP_TEST_GAUGE);
        scoped.set_pipeline(ApplePipeline::SMOOTHED);
        scoped.set_inks(Color::WHITE, &[]);
        assert!(scoped.mask(&make_job(at_glyph)).is_some());
        let retained = scoped.heap_bytes();
        assert!(retained > 0);
        if procwatch::gauges_enabled() {
            assert_eq!(scoped.gauge.bytes(), retained);
            assert_eq!(DROP_TEST_GAUGE.get(), retained as i64);
        }
    }
    if procwatch::gauges_enabled() {
        assert_eq!(DROP_TEST_GAUGE.get(), 0);
        assert!(SMOOTHING_GAUGE.get() >= 0);
    }
}
