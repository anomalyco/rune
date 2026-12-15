//! Tests for reusable scratch buffers, bit-exactness against fresh allocations, oversize
//! shedding, `trim()`/`release()`, and `SMOOTHING_GAUGE` accounting in [`super::Smoothing`].

use skrifa::{FontRef, MetadataProvider};

use super::*;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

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

/// Fresh-allocation oracle mirroring the pre-scratch-reuse `Smoothing::mask` pipeline.
fn oracle_mask(pipeline: ApplePipeline, job: &Job<'_>) -> Option<(Vec<u8>, Placement)> {
    let path = design_outline(job.font, job.coords, job.glyph, job.ppem as f64)?;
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
    let mut path = prepare_outline(&path, pipeline, job.ppem as f64, job.radius, [job.phase_x as f64, 0.0], metrics);
    if job.shift_y != 0.0 {
        let dy = -job.shift_y as f64;
        path = path.into_iter().map(|c| c.map(|v| [v[0], v[1] + dy])).collect();
    }
    (!path.is_empty()).then(|| mask(&path))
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
    font.charmap().map(ch).expect("glyph in Inter Regular").to_u32() as u16
}

#[test]
fn scratch_reuse_matches_fresh_oracle_across_all_pipelines_and_inter_charset() {
    let font = FontRef::from_index(INTER, 0).unwrap();
    let mut glyphs: Vec<u16> = font
        .charmap()
        .mappings()
        .filter_map(|(_, gid)| u16::try_from(gid.to_u32()).ok())
        .collect();
    glyphs.sort_unstable();
    glyphs.dedup();
    assert!(glyphs.len() > 500, "expected full Inter charset, got {} glyphs", glyphs.len());

    let sizes = [12.0_f32, 14.0, 13.5, 24.0];
    let phases = [0.0_f32, 0.25, 0.5, 0.75];
    let shifts = [0.0_f32, 0.375, -0.25];
    let skews = [0_u8, 12];

    let mut smoothing = Smoothing::default();

    // Full Inter Regular charset sweep across all 8 pipelines and parameter combinations.
    for (idx, &glyph) in glyphs.iter().enumerate() {
        let pipeline = ALL_PIPELINES[idx % ALL_PIPELINES.len()];
        let ppem = sizes[(idx / 8) % sizes.len()];
        let phase_x = phases[idx % phases.len()];
        let shift_y = shifts[idx % shifts.len()];
        let bucket = (idx % 5) as u8;
        let skew = skews[(idx / 3) % skews.len()];
        let radius = if pipeline.dilate { radius_for_bucket(ppem as f64, bucket) } else { 0.0 };
        smoothing.set_pipeline(pipeline);
        let job = Job { font: &font, key: (1, 0, 0), coords: &[], glyph, ppem, phase_x, shift_y, radius, skew };
        let ctx = format!("charset idx={idx} g={glyph} {pipeline:?} ppem={ppem} px={phase_x} sy={shift_y} b={bucket} skew={skew}");
        assert_mask_exact(smoothing.mask(&job), oracle_mask(pipeline, &job), &ctx);
    }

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
    let want = prepare_outline(&neg_zero, pipeline, 14.0, 0.0, [0.0, 0.0], None);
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
    assert!(ts.apple.heap_bytes() > 0);
    assert!(ts.private_cache_bytes() >= ts.apple.heap_bytes() as u64);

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
