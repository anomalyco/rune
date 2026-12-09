use rune_core::shape::{
    DiagramPaintKind, DiagramPathSpec, DiagramPathTransform, FillRule, PathBackendChoice,
    PathBudget, PathCommand, PathFallbackReason,
};

use super::*;
use crate::outline::coverage;
use crate::outline::store::{OutlineStore, Support, WIDTH};

fn vertical_bars(count: usize, height: f32) -> DiagramPathSpec {
    let mut cmds = Vec::with_capacity(count * 5);
    for i in 0..count {
        let x0 = i as f32 * 4.0;
        let x1 = x0 + 2.0;
        cmds.push(PathCommand::MoveTo([x0, 0.0]));
        cmds.push(PathCommand::LineTo([x1, 0.0]));
        cmds.push(PathCommand::LineTo([x1, height]));
        cmds.push(PathCommand::LineTo([x0, height]));
        cmds.push(PathCommand::Close);
    }
    DiagramPathSpec::new(cmds)
}

fn coincident_curves_in_one_band(count: usize) -> DiagramPathSpec {
    let mut cmds = Vec::with_capacity(count * 4);
    for i in 0..count {
        let jitter = i as f32 * 0.001;
        cmds.push(PathCommand::MoveTo([jitter, 0.0]));
        cmds.push(PathCommand::QuadTo([20.0 + jitter, 5.0], [10.0 + jitter, 10.0]));
        cmds.push(PathCommand::LineTo([jitter, 10.0]));
        cmds.push(PathCommand::Close);
    }
    DiagramPathSpec::new(cmds)
}

#[test]
fn fresh_outline_store_keeps_zero_diagram_cache_overhead() {
    let store = OutlineStore::default();
    assert!(!store.has_records());
    assert_eq!(store.rows(), 0);
    assert_eq!(store.diagram_cache().len(), 0);
    assert_eq!(store.diagram_cache().bytes(), 0);
    assert_eq!(store.diagram_cache().gauge_bytes(), 0);
}

#[test]
fn simple_closed_monochrome_shapes_compile_within_band_budget_and_shade_accurately() {
    let mut store = OutlineStore::default();
    let budget = PathBudget::DEFAULT;
    let shapes = [
        ("circle", DiagramPathSpec::ellipse([0.0, 0.0], 24.0, 24.0)),
        ("rounded", DiagramPathSpec::rounded_rect([-40.0, -20.0, 80.0, 40.0], 10.0)),
        ("stadium", DiagramPathSpec::rounded_rect([-50.0, -20.0, 100.0, 40.0], 20.0)),
        ("diamond", DiagramPathSpec::polygon(&[[0.0, -20.0], [40.0, 0.0], [0.0, 20.0], [-40.0, 0.0]])),
    ];

    for (name, spec) in shapes {
        let res = store.resolve_diagram_path(&spec, DiagramPathTransform::Uniform2D { scale: 1.0 }, &budget);
        let DiagramPathResolution::Analytic(resolved) = res else {
            panic!("{name} should select AnalyticFill, got {res:?}");
        };
        assert_eq!(res.choice(), PathBackendChoice::AnalyticFill);
        assert!(resolved.stats.band_count >= 1);
        assert!(resolved.stats.total_curves <= budget.max_total_curves);
        assert!(
            resolved.stats.max_curves_in_band <= budget.max_curves_per_band,
            "{name}: band curves {} > {}",
            resolved.stats.max_curves_in_band,
            budget.max_curves_per_band,
        );
        assert!(resolved.stats.texel_count <= u16::MAX as usize);

        let head = store.texel(resolved.record);
        assert_eq!(head[0] - resolved.record, 1);
        assert_eq!(head[1], resolved.stats.band_count);
        for b in 0..head[1] {
            let entry = store.texel(head[0] + b);
            assert!((entry[0] - resolved.record) as usize <= u16::MAX as usize);
            assert!(entry[1] as usize <= budget.max_curves_per_band);
        }

        for zoom in [1.0f32, 4.0f32] {
            let inside = coverage(&store, resolved.record, 0, [0.0, 0.0], zoom, 0.0, 0.5);
            let outside = coverage(&store, resolved.record, 0, [200.0 * zoom, 0.0], zoom, 0.0, 0.5);
            assert!((inside - 1.0).abs() < 1.0e-4, "{name} @ {zoom}x center cov={inside}");
            assert!(outside <= 1.0e-4, "{name} @ {zoom}x exterior cov={outside}");
        }
    }

    let ring = DiagramPathSpec::new(vec![
        PathCommand::MoveTo([-20.0, -20.0]),
        PathCommand::LineTo([20.0, -20.0]),
        PathCommand::LineTo([20.0, 20.0]),
        PathCommand::LineTo([-20.0, 20.0]),
        PathCommand::Close,
        PathCommand::MoveTo([-8.0, -8.0]),
        PathCommand::LineTo([-8.0, 8.0]),
        PathCommand::LineTo([8.0, 8.0]),
        PathCommand::LineTo([8.0, -8.0]),
        PathCommand::Close,
    ]);
    let DiagramPathResolution::Analytic(ring_res) =
        store.resolve_diagram_path(&ring, DiagramPathTransform::Uniform2D { scale: 2.0 }, &budget)
    else {
        panic!("disjoint hole under NonZero must select AnalyticFill");
    };
    assert!(coverage(&store, ring_res.record, 0, [0.0, 0.0], 2.0, 0.0, 0.5) <= 1.0e-4);
    assert!((coverage(&store, ring_res.record, 0, [28.0, 0.0], 2.0, 0.0, 0.5) - 1.0).abs() < 1.0e-4);
}

#[test]
fn concentrated_path_adversaries_fall_back_before_draw_without_truncation() {
    let mut store = OutlineStore::default();
    let budget = PathBudget::DEFAULT
        .with_max_total_curves(512)
        .with_max_curves_per_band(24)
        .with_max_projected_area_px(10_000_000.0);

    let grating = vertical_bars(120, 40.0);
    let choice = store
        .resolve_diagram_path(&grating, DiagramPathTransform::Uniform2D { scale: 1.0 }, &budget)
        .choice();
    assert_eq!(
        choice,
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::BandCurveBudgetExceeded),
    );
    assert!(!store.has_records(), "rejected grating must not upload any outline texels");
    assert!(store.diagram_cache().is_empty());

    let coincident = coincident_curves_in_one_band(150);
    let choice2 = store
        .resolve_diagram_path(&coincident, DiagramPathTransform::Uniform2D { scale: 1.0 }, &budget)
        .choice();
    assert_eq!(
        choice2,
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::BandCurveBudgetExceeded),
    );
    assert!(!store.has_records(), "rejected coincident adversary must not upload texels");
}

#[test]
fn unsupported_constructs_and_budgets_return_typed_fallback_reasons() {
    let mut store = OutlineStore::default();
    let budget = PathBudget::DEFAULT;
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };
    let circle = DiagramPathSpec::ellipse([0.0, 0.0], 20.0, 20.0);

    assert_eq!(
        store.resolve_diagram_path(&circle.clone().with_fill_rule(FillRule::EvenOdd), uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::UnsupportedFillRule),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle.clone().with_stroked(true), uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::StrokedPath),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle.clone().with_paint_kind(DiagramPaintKind::Gradient), uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::UnsupportedPaint),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle.clone().with_clip_or_mask(true), uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::UnsupportedClipOrMask),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle.clone().with_anti_alias(false), uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::AliasedFillRequested),
    );

    let open = DiagramPathSpec::new(vec![
        PathCommand::MoveTo([0.0, 0.0]),
        PathCommand::LineTo([20.0, 0.0]),
        PathCommand::LineTo([20.0, 20.0]),
    ]);
    assert_eq!(
        store.resolve_diagram_path(&open, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OpenContour),
    );

    assert_eq!(
        store.resolve_diagram_path(&circle, DiagramPathTransform::NonUniform { scale_x: 1.0, scale_y: 1.5 }, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle, DiagramPathTransform::Rotated, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::NonUniformOrProjectiveTransform),
    );
    assert_eq!(
        store.resolve_diagram_path(&circle, DiagramPathTransform::Projective, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::NonUniformOrProjectiveTransform),
    );

    let tight_total = budget.with_max_total_curves(3);
    let diamond = DiagramPathSpec::polygon(&[[0.0, -10.0], [10.0, 0.0], [0.0, 10.0], [-10.0, 0.0]]);
    assert_eq!(
        store.resolve_diagram_path(&diamond, uniform, &tight_total).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::TotalCurveBudgetExceeded),
    );

    assert_eq!(
        store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 20.0 }, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::ProjectedAreaBudgetExceeded),
    );

    let bowtie = DiagramPathSpec::polygon(&[[0.0, 0.0], [20.0, 20.0], [20.0, 0.0], [0.0, 20.0]]);
    assert_eq!(
        store.resolve_diagram_path(&bowtie, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::SelfIntersecting),
    );
    let hourglass = DiagramPathSpec::polygon(&[
        [0.0, 0.0], [20.0, 0.0], [10.0, 10.0], [20.0, 20.0], [0.0, 20.0], [10.0, 10.0],
    ]);
    assert_eq!(
        store.resolve_diagram_path(&hourglass, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::SelfIntersecting),
    );

    let huge_budget = PathBudget::DEFAULT
        .with_max_total_curves(600)
        .with_max_curves_per_band(600)
        .with_max_record_texels(1_000_000)
        .with_max_projected_area_px(100_000_000.0);
    let bars_300 = vertical_bars(300, 100.0);
    assert_eq!(
        compile_diagram_path(&bars_300, uniform, &huge_budget).unwrap_err(),
        PathFallbackReason::RecordOffsetOverflow,
    );

    let tiny_record = budget.with_max_record_texels(4);
    assert_eq!(
        compile_diagram_path(&circle, uniform, &tiny_record).unwrap_err(),
        PathFallbackReason::RecordOffsetOverflow,
    );

    store.set_support(Support::Unavailable);
    assert_eq!(
        store.resolve_diagram_path(&circle, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlinesUnavailable),
    );
    assert!(!store.has_records());
}

#[test]
fn outline_store_headroom_exhaustion_falls_back_without_resetting_glyphs() {
    let mut store = OutlineStore::default();
    store.limit_rows(4);
    let circle = DiagramPathSpec::ellipse([0.0, 0.0], 16.0, 16.0);

    let choice = store
        .resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 1.0 }, &PathBudget::DEFAULT)
        .choice();
    assert_eq!(
        choice,
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity),
    );
    assert!(!store.has_records());
    assert!(!store.begin_frame(false), "diagram headroom rejection must not trigger store overflow reset");

    let low_reserve = PathBudget::DEFAULT.with_min_store_headroom_texels(0);
    let first = store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 1.0 }, &low_reserve);
    let DiagramPathResolution::Analytic(r1) = first else { panic!("expected analytic upload") };
    assert_eq!(store.diagram_cache().misses(), 2);
    assert_eq!(store.diagram_cache().hits(), 0);

    let zoomed = store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 3.0 }, &low_reserve);
    let DiagramPathResolution::Analytic(r2) = zoomed else { panic!("expected cached analytic hit") };
    assert_eq!(r1.record, r2.record);
    assert_eq!(store.diagram_cache().hits(), 1);

    let strict = low_reserve.with_max_curves_per_band(2);
    assert_eq!(
        store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 1.0 }, &strict).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::BandCurveBudgetExceeded),
    );

    let mut wide_store = OutlineStore::default();
    wide_store.limit_rows(2);
    let DiagramPathResolution::Analytic(_) =
        wide_store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 1.0 }, &low_reserve)
    else {
        panic!("expected analytic upload in wide_store");
    };
    let g0 = wide_store.generation();
    for i in 0..400u32 {
        let _ = wide_store.hint([i as f64; 11]);
    }
    assert!(wide_store.used_texels().len() > WIDTH as usize);
    wide_store.limit_rows(1);
    assert!(wide_store.begin_frame(false));
    assert_eq!(wide_store.generation(), g0 + 1);
    let hits_before = wide_store.diagram_cache().hits();
    let reuploaded = wide_store.resolve_diagram_path(&circle, DiagramPathTransform::Uniform2D { scale: 1.0 }, &low_reserve);
    assert!(matches!(reuploaded, DiagramPathResolution::Analytic(_)));
    assert_eq!(wide_store.diagram_cache().hits(), hits_before + 1, "re-upload reuses cached compiled texels");
}

#[test]
fn cache_respects_entry_and_byte_caps_evicts_lru_and_tracks_gauge() {
    let budget = PathBudget::DEFAULT;
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };
    let make = |r: f32| {
        let spec = DiagramPathSpec::ellipse([0.0, 0.0], r, r * 0.8);
        let compiled = compile_diagram_path(&spec, uniform, &budget).expect("valid ellipse");
        (spec, compiled)
    };

    let mut cache = DiagramPathCache::new(3, 1024 * 1024);
    let (s1, c1) = make(10.0);
    let (s2, c2) = make(12.0);
    let (s3, c3) = make(14.0);
    let (s4, c4) = make(16.0);
    assert!(cache.insert_compiled(s1.clone(), c1));
    assert!(cache.insert_compiled(s2.clone(), c2));
    assert!(cache.insert_compiled(s3.clone(), c3));
    assert_eq!(cache.len(), 3);
    assert!(cache.lookup_compiled(&s1).is_some());
    assert!(cache.insert_compiled(s4.clone(), c4));
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.evictions(), 1);
    assert!(cache.contains(&s1));
    assert!(!cache.contains(&s2), "least-recently-used entry must be evicted first");
    assert!(cache.contains(&s3));
    assert!(cache.contains(&s4));
    assert!(cache.gauge_bytes() >= cache.bytes());
    if procwatch::gauges_enabled() {
        assert!(DIAGRAM_PATH_GAUGE.get() >= cache.gauge_bytes() as i64);
    }

    let single_bytes = cache.bytes() / 3 + 128;
    cache.set_limits(64, single_bytes * 2);
    assert!(cache.bytes() <= cache.max_bytes());
    assert!(cache.len() <= 2);

    let mut tiny = DiagramPathCache::new(8, 32);
    let (s5, c5) = make(20.0);
    assert!(!tiny.insert_compiled(s5, c5));
    assert_eq!(tiny.len(), 0);
    assert_eq!(tiny.bytes(), 0);

    cache.release();
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.bytes(), 0);
    assert_eq!(cache.gauge_bytes(), 0);
    cache.trim_unused();
    assert_eq!(cache.gauge_bytes(), 0);
}

#[test]
fn classify_diagram_path_matches_store_headroom_without_mutation() {
    let mut store = OutlineStore::default();
    let circle = DiagramPathSpec::ellipse([0.0, 0.0], 15.0, 15.0);
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };

    assert_eq!(
        classify_diagram_path(&circle, uniform, &PathBudget::DEFAULT, Some(&store)),
        PathBackendChoice::AnalyticFill,
    );
    assert!(!store.has_records(), "classify must be read-only");

    store.limit_rows(1);
    assert_eq!(
        classify_diagram_path(&circle, uniform, &PathBudget::DEFAULT, Some(&store)),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity),
    );
}

#[test]
fn concave_bow_rect_with_tangent_cusp_is_not_false_positive_self_intersection() {
    const K: f32 = 0.552_284_8;
    let (w, h) = (100.0f32, 40.0f32);
    let (rx, ry, cy) = (h * 0.25, h * 0.5, h * 0.5);
    let bow = DiagramPathSpec::new(vec![
        PathCommand::MoveTo([w, 0.0]),
        PathCommand::CubicTo([w - rx * K, 0.0], [w - rx, cy - ry * K], [w - rx, cy]),
        PathCommand::CubicTo([w - rx, cy + ry * K], [w - rx * K, h], [w, h]),
        PathCommand::LineTo([rx, h]),
        PathCommand::CubicTo([rx - rx * K, h], [0.0, cy + ry * K], [0.0, cy]),
        PathCommand::CubicTo([0.0, cy - ry * K], [rx - rx * K, 0.0], [rx, 0.0]),
        PathCommand::Close,
    ]);
    let compiled = compile_diagram_path(&bow, DiagramPathTransform::Uniform2D { scale: 1.0 }, &PathBudget::DEFAULT);
    assert!(compiled.is_ok(), "BowRect must compile cleanly: {compiled:?}");
}
#[test]
fn three_hundred_distinct_paths_across_thousand_frames_stay_bounded_without_reupload() {
    let mut store = OutlineStore::default();
    let budget = PathBudget::DEFAULT;
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };
    // Exceed the 256-entry compiled CPU LRU so every frame cycles past LRU capacity.
    let specs: Vec<DiagramPathSpec> = (0..300)
        .map(|i| {
            let r = 8.0 + (i as f32) * 0.25;
            DiagramPathSpec::rounded_rect([0.0, 0.0, r * 2.0, 20.0 + (i % 7) as f32], 4.0)
        })
        .collect();

    for spec in &specs {
        assert_eq!(
            store.resolve_diagram_path(spec, uniform, &budget).choice(),
            PathBackendChoice::AnalyticFill,
        );
    }
    let used_after_frame_1 = store.used_texels().len();
    let diagram_texels_frame_1 = store.diagram_texels_used();
    assert!(used_after_frame_1 > 1);
    assert_eq!(store.diagram_cache().len(), DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES);
    assert_eq!(store.diagram_cache().resident_len(), 300);
    assert!(store.diagram_cache().evictions() >= 44);

    for _frame in 1..1_000 {
        for spec in &specs {
            assert_eq!(
                store.resolve_diagram_path(spec, uniform, &budget).choice(),
                PathBackendChoice::AnalyticFill,
            );
        }
    }
    assert_eq!(
        store.used_texels().len(),
        used_after_frame_1,
        "LRU eviction must not re-upload duplicate texels across 1,000 frames",
    );
    assert_eq!(store.diagram_texels_used(), diagram_texels_frame_1);
    assert!(store.diagram_texels_used() <= store.max_diagram_texels());
    assert!(!store.begin_frame(false), "bounded diagram drawing must not set store.full");
}

#[test]
fn uncacheable_entries_and_diagram_texel_cap_never_upload_orphaned_texels() {
    let circle = DiagramPathSpec::ellipse([0.0, 0.0], 16.0, 16.0);
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };
    let budget = PathBudget::DEFAULT;

    // Zero-entry cache rejects BEFORE pushing texels.
    let mut zero_cap = OutlineStore::default();
    zero_cap.diagram_cache_mut().set_limits(0, 0);
    for _ in 0..16 {
        assert_eq!(
            zero_cap.resolve_diagram_path(&circle, uniform, &budget).choice(),
            PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity),
        );
    }
    assert!(!zero_cap.has_records());
    assert_eq!(zero_cap.used_texels().len(), 0);
    assert_eq!(zero_cap.diagram_texels_used(), 0);

    // Byte cap smaller than one record rejects BEFORE pushing texels.
    let mut tiny_bytes = OutlineStore::default();
    tiny_bytes.diagram_cache_mut().set_limits(32, 32);
    assert_eq!(
        classify_diagram_path(&circle, uniform, &budget, Some(&tiny_bytes)),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity),
    );
    assert_eq!(
        tiny_bytes.resolve_diagram_path(&circle, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity),
    );
    assert!(!tiny_bytes.has_records());
    assert_eq!(tiny_bytes.diagram_texels_used(), 0);

    // Per-generation diagram texel ceiling protects the 32 MiB glyph outline store.
    let mut capped = OutlineStore::default();
    capped.set_max_diagram_texels(120);
    let mut analytic_count = 0usize;
    let mut fallback_count = 0usize;
    for i in 0..40 {
        let s = DiagramPathSpec::ellipse([0.0, 0.0], 10.0 + i as f32 * 0.3, 12.0);
        match capped.resolve_diagram_path(&s, uniform, &budget).choice() {
            PathBackendChoice::AnalyticFill => analytic_count += 1,
            PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity) => {
                fallback_count += 1;
            }
            other => panic!("unexpected choice: {other:?}"),
        }
    }
    assert!(analytic_count >= 1 && fallback_count >= 1);
    assert!(capped.diagram_texels_used() <= 120);
    assert!(capped.used_texels().len() <= 121);
    assert!(!capped.begin_frame(false), "diagram texel cap must not trigger glyph reset");
}

#[test]
fn negative_rejection_cache_skips_recompilation_and_raw_command_cap_bounds_degenerate_floods() {
    let mut store = OutlineStore::default();
    let uniform = DiagramPathTransform::Uniform2D { scale: 1.0 };
    let budget = PathBudget::DEFAULT;

    // Self-intersecting bowtie is cached negatively without growing positive entries or texels.
    let bowtie = DiagramPathSpec::polygon(&[[0.0, 0.0], [20.0, 20.0], [20.0, 0.0], [0.0, 20.0]]);
    assert_eq!(
        store.resolve_diagram_path(&bowtie, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::SelfIntersecting),
    );
    let misses_after_first = store.diagram_cache().misses();
    assert_eq!(store.diagram_cache().rejected_len(), 1);
    assert_eq!(
        store.resolve_diagram_path(&bowtie, uniform, &budget).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::SelfIntersecting),
    );
    assert_eq!(store.diagram_cache().misses(), misses_after_first);
    assert_eq!(store.diagram_cache().negative_hits(), 1);

    // Budget-bound rejection hits on same budget, recompiles and succeeds when budget widens.
    let grating = vertical_bars(20, 40.0); // 40 vertical curves in every band.
    let tight = budget.with_max_total_curves(256).with_max_curves_per_band(16);
    assert_eq!(
        store.resolve_diagram_path(&grating, uniform, &tight).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::BandCurveBudgetExceeded),
    );
    let neg_before = store.diagram_cache().negative_hits();
    assert_eq!(
        store.resolve_diagram_path(&grating, uniform, &tight).choice(),
        PathBackendChoice::FallbackTriangulated(PathFallbackReason::BandCurveBudgetExceeded),
    );
    assert_eq!(store.diagram_cache().negative_hits(), neg_before + 1);

    let wide = budget.with_max_total_curves(256).with_max_curves_per_band(64);
    assert_eq!(
        store.resolve_diagram_path(&grating, uniform, &wide).choice(),
        PathBackendChoice::AnalyticFill,
    );

    // Zero-length/degenerate command flood exceeds hard 4,096 raw command cap even with huge budget.
    let mut flood = Vec::with_capacity(5_005);
    flood.push(PathCommand::MoveTo([0.0, 0.0]));
    for _ in 0..5_000 {
        flood.push(PathCommand::LineTo([0.0, 0.0]));
    }
    flood.push(PathCommand::LineTo([10.0, 0.0]));
    flood.push(PathCommand::LineTo([10.0, 10.0]));
    flood.push(PathCommand::Close);
    let huge = budget.with_max_total_curves(100_000);
    assert_eq!(
        compile_diagram_path(&DiagramPathSpec::new(flood), uniform, &huge).unwrap_err(),
        PathFallbackReason::TotalCurveBudgetExceeded,
    );

    // Release clears negative cache and gauge back to 0 B.
    store.release();
    assert_eq!(store.diagram_cache().rejected_len(), 0);
    assert_eq!(store.diagram_cache().resident_len(), 0);
    assert_eq!(store.diagram_cache().gauge_bytes(), 0);
}
