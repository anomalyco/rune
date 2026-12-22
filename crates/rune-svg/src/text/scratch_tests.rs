//! Regression tests for cached `LoadedFace` metrics, per-compile `TextCompileScratch` reuse,
//! bounded `ShapePlanCache` key isolation / LRU eviction, and direct glyph outline rollback.

use std::sync::Arc;

use rune_font::{Direction, F2Dot14, FeatureSetting, FontRef, GlyphId, OutlineSink, Tag, tags};

use crate::compile::DrawCmd;
use crate::geom::Point;
use crate::path_stroke::{PathBuf, PathBuilder, Segment, Verb};
use crate::{CompiledSvg, SvgOptions, compile_svg};

use super::scratch::{SHAPE_PLAN_CACHE_CAP, ShapePlanCache, ShapePlanKeyRef, outline_glyph_into};
use super::{FontSet, TextCompileScratch, shape_run_to_path};

fn load_repo_font(rel: &str) -> Option<Vec<u8>> {
    let path = format!("{}/{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(path).ok()
}

fn collect_draw_paths(compiled: &CompiledSvg) -> Vec<&PathBuf> {
    compiled
        .cmds
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::DrawPath { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

fn base_plan_key() -> ShapePlanKeyRef<'static> {
    ShapePlanKeyRef {
        blob_id: 1,
        face_index: 0,
        script: tags::LATN,
        language: None,
        direction: Direction::Ltr,
        features: &[],
        coords: &[],
    }
}

#[test]
fn font_set_is_send_sync_and_fresh_scratch_does_not_allocate() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FontSet>();

    let scratch = TextCompileScratch::new();
    assert_eq!(scratch.plans.len(), 0);
    assert_eq!(scratch.plans.hits(), 0);
    assert_eq!(scratch.plans.misses(), 0);
    assert_eq!(scratch.shape.allocated_bytes(), 0);
    assert_eq!(scratch.glyph.allocated_bytes(), 0);
    assert_eq!(scratch.coords_heap.capacity(), 0);
}

#[test]
fn cached_face_metrics_match_font_tables_and_blob_ids_stay_distinct() {
    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let font = FontRef::from_index(&inter, 0).expect("parse Inter");
    let head = font.head().expect("head");
    let os2 = font.os2().ok();
    let expected_line = if let Some(os2) = os2
        && os2.use_typo_metrics()
    {
        (
            f32::from(os2.s_typo_ascender),
            f32::from(os2.s_typo_descender),
        )
    } else {
        let hhea = font.hhea().expect("hhea");
        let (asc, desc) = (f32::from(hhea.ascender), f32::from(hhea.descender));
        if asc == 0.0
            && desc == 0.0
            && let Some(os2) = os2
        {
            if os2.s_typo_ascender != 0 || os2.s_typo_descender != 0 {
                (
                    f32::from(os2.s_typo_ascender),
                    f32::from(os2.s_typo_descender),
                )
            } else {
                (f32::from(os2.us_win_ascent), -f32::from(os2.us_win_descent))
            }
        } else {
            (asc, desc)
        }
    };

    let mut set_a = FontSet::new();
    set_a.add_font_bytes(inter.clone()).expect("load Inter A");
    let cloned = set_a.clone();
    let mut set_b = FontSet::new();
    set_b.add_font_bytes(inter).expect("load Inter B");

    let face_a = set_a.select_face("Inter", 400, false).expect("face A");
    let face_cloned = cloned.select_face("Inter", 400, false).expect("face cloned");
    let face_b = set_b.select_face("Inter", 400, false).expect("face B");

    assert_eq!(face_a.blob_id, face_cloned.blob_id);
    assert_ne!(face_a.blob_id, face_b.blob_id);

    let metrics = face_a.metrics.expect("cached metrics");
    assert_eq!(metrics.units_per_em, head.units_per_em);
    assert_eq!(metrics.ascender.to_bits(), expected_line.0.to_bits());
    assert_eq!(metrics.descender.to_bits(), expected_line.1.to_bits());
    assert!(!metrics.has_fvar);

    if let Some(var_bytes) = load_repo_font("../../themes/opencode/assets/fonts/InterVariable.ttf") {
        let mut var_set = FontSet::new();
        var_set
            .add_font_bytes(var_bytes)
            .expect("load InterVariable");
        let var_face = var_set
            .select_face("Inter", 400, false)
            .expect("variable face");
        let var_metrics = var_face.metrics.expect("variable cached metrics");
        assert!(var_metrics.has_fvar);

        let mut scratch = TextCompileScratch::new();
        shape_run_to_path(var_face, "Hi", 24.0, 400, 0.0, 0.0, 20.0, &mut scratch)
            .expect("var 400");
        shape_run_to_path(var_face, "Hi", 24.0, 700, 0.0, 0.0, 20.0, &mut scratch)
            .expect("var 700");
        assert_eq!(
            scratch.plans.len(),
            2,
            "distinct variable weights must not share a ShapePlan entry"
        );
    }
}

#[test]
fn repeated_runs_and_multi_tspan_compile_reuse_scratch_with_identical_paths() {
    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let mut set = FontSet::new();
    set.add_font_bytes(inter).expect("load Inter");
    set.set_fallback_family("Inter");
    let face = set.select_face("Inter", 400, false).expect("Inter face");

    let mut scratch = TextCompileScratch::new();
    let samples = [
        ("The quick brown fox jumps over the lazy dog", 20.0, 0.0, 24.0),
        ("Hello Rune SVG", 16.0, 4.0, 48.0),
        ("Hi", 32.0, 12.0, 80.0),
        ("Repeated run 123", 14.0, 0.0, 96.0),
    ];

    let mut warmed_shape_cap = 0usize;
    let mut warmed_glyph_bytes = 0usize;
    for (idx, &(text, size, ox, oy)) in samples.iter().enumerate() {
        let (path_r, adv_r, asc_r, desc_r) =
            shape_run_to_path(face, text, size, 400, 0.5, ox, oy, &mut scratch)
                .expect("shape reused");
        let mut fresh = TextCompileScratch::new();
        let (path_f, adv_f, asc_f, desc_f) =
            shape_run_to_path(face, text, size, 400, 0.5, ox, oy, &mut fresh)
                .expect("shape fresh");

        assert_eq!(path_r, path_f);
        assert_eq!(adv_r.to_bits(), adv_f.to_bits());
        assert_eq!(asc_r.to_bits(), asc_f.to_bits());
        assert_eq!(desc_r.to_bits(), desc_f.to_bits());
        assert_eq!(scratch.plans.len(), 1);
        assert_eq!(scratch.plans.misses(), 1);
        assert_eq!(scratch.plans.hits(), idx);

        if idx == 0 {
            warmed_shape_cap = scratch.shape.capacity();
            warmed_glyph_bytes = scratch.glyph.allocated_bytes();
            assert!(warmed_shape_cap >= 40);
            assert!(warmed_glyph_bytes > 0);
        } else {
            assert_eq!(scratch.shape.capacity(), warmed_shape_cap);
            assert!(scratch.glyph.allocated_bytes() >= warmed_glyph_bytes);
        }
    }
    assert_eq!(scratch.shape.len(), "Repeated run 123".len());

    let mut opts = SvgOptions::default();
    opts.fonts = Some(Arc::new(set));
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="120">
        <text x="10" y="30" font-family="Inter" font-size="18" fill="#111111">
            Alpha <tspan dx="4" fill="#cc0000">Beta</tspan> <tspan x="10" y="56">Gamma</tspan>
        </text>
        <text x="10" y="90" font-family="Inter" font-size="18" fill="#111111">Delta</text>
    </svg>"##;
    let first = compile_svg(svg, &opts).expect("first compile");
    let second = compile_svg(svg, &opts).expect("second compile");
    let paths_a = collect_draw_paths(&first);
    let paths_b = collect_draw_paths(&second);
    assert_eq!(paths_a.len(), 4);
    assert_eq!(paths_a, paths_b);
}

#[test]
fn shape_plan_cache_differentiates_all_key_fields_and_evicts_lru_above_cap() {
    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let font = FontRef::from_index(&inter, 0).expect("parse Inter");
    let mut cache = ShapePlanCache::new();
    let base = base_plan_key();

    cache.get_or_insert(&font, base).expect("base insert");
    assert_eq!((cache.len(), cache.hits(), cache.misses()), (1, 0, 1));

    // Exact repeat is a hit.
    cache.get_or_insert(&font, base).expect("base hit");
    assert_eq!((cache.len(), cache.hits(), cache.misses()), (1, 1, 1));

    // Varying every single field must produce a cache miss (no stale-plan collision).
    let feat_liga_off = [FeatureSetting::off(tags::LIGA)];
    let feat_tnum_on = [FeatureSetting::on(tags::TNUM)];
    let feat_order_a = [
        FeatureSetting::on(tags::LIGA),
        FeatureSetting::off(tags::LIGA),
    ];
    let feat_order_b = [
        FeatureSetting::off(tags::LIGA),
        FeatureSetting::on(tags::LIGA),
    ];
    let coords_pos = [F2Dot14::ZERO, F2Dot14::ONE];
    let coords_neg = [F2Dot14::ZERO, F2Dot14::MINUS_ONE];

    let distinct = [
        ShapePlanKeyRef { blob_id: 2, ..base },
        ShapePlanKeyRef { face_index: 1, ..base },
        ShapePlanKeyRef { script: tags::ARAB, ..base },
        ShapePlanKeyRef { language: Some(Tag::new(*b"TRK ")), ..base },
        ShapePlanKeyRef { language: Some(Tag::new(*b"ENG ")), ..base },
        ShapePlanKeyRef { direction: Direction::Rtl, ..base },
        ShapePlanKeyRef { features: &feat_liga_off, ..base },
        ShapePlanKeyRef { features: &feat_tnum_on, ..base },
        ShapePlanKeyRef { features: &feat_order_a, ..base },
        ShapePlanKeyRef { features: &feat_order_b, ..base },
        ShapePlanKeyRef { coords: &coords_pos, ..base },
        ShapePlanKeyRef { coords: &coords_neg, ..base },
    ];
    for (idx, key) in distinct.iter().enumerate() {
        cache.get_or_insert(&font, *key).expect("distinct insert");
        assert_eq!(cache.misses(), idx + 2);
        assert_eq!(cache.hits(), 1);
    }
    assert_eq!(cache.len(), distinct.len() + 1);

    // Verify LRU eviction strictly honors SHAPE_PLAN_CACHE_CAP (16).
    let mut lru = ShapePlanCache::new();
    let script_tag =
        |i: usize| Tag::new([b'S', b'0', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8]);
    for i in 0..SHAPE_PLAN_CACHE_CAP {
        let key = ShapePlanKeyRef { script: script_tag(i), ..base };
        lru.get_or_insert(&font, key).expect("fill cache");
    }
    assert_eq!(lru.len(), SHAPE_PLAN_CACHE_CAP);
    assert_eq!(lru.misses(), SHAPE_PLAN_CACHE_CAP);
    assert_eq!(lru.hits(), 0);

    // Touch slot 0 so slot 1 becomes least-recently-used.
    lru.get_or_insert(&font, ShapePlanKeyRef { script: script_tag(0), ..base })
        .expect("touch 0");
    assert_eq!(lru.hits(), 1);

    // Insert 17th key -> evicts slot 1, keeps slot 0.
    lru.get_or_insert(
        &font,
        ShapePlanKeyRef { script: script_tag(SHAPE_PLAN_CACHE_CAP), ..base },
    )
    .expect("insert 17th");
    assert_eq!(lru.len(), SHAPE_PLAN_CACHE_CAP);
    assert_eq!(lru.misses(), SHAPE_PLAN_CACHE_CAP + 1);

    lru.get_or_insert(&font, ShapePlanKeyRef { script: script_tag(0), ..base })
        .expect("0 retained");
    assert_eq!(lru.hits(), 2);
    assert_eq!(lru.misses(), SHAPE_PLAN_CACHE_CAP + 1);

    lru.get_or_insert(&font, ShapePlanKeyRef { script: script_tag(1), ..base })
        .expect("1 evicted");
    assert_eq!(lru.misses(), SHAPE_PLAN_CACHE_CAP + 2);
    assert!(lru.len() <= SHAPE_PLAN_CACHE_CAP);

    for i in (SHAPE_PLAN_CACHE_CAP + 1)..(SHAPE_PLAN_CACHE_CAP + 12) {
        lru.get_or_insert(&font, ShapePlanKeyRef { script: script_tag(i), ..base })
            .expect("evict overflow");
        assert!(lru.len() <= SHAPE_PLAN_CACHE_CAP);
    }
}

#[test]
fn empty_whitespace_and_missing_glyph_runs_are_handled_cleanly() {
    let Some(inter) = load_repo_font("../rune-text-fonts/assets/Inter-Regular.ttf") else {
        return;
    };
    let mut set = FontSet::new();
    set.add_font_bytes(inter).expect("load Inter");
    let face = set.select_face("Inter", 400, false).expect("Inter face");

    let mut scratch = TextCompileScratch::new();
    let (empty_path, empty_adv, _, _) =
        shape_run_to_path(face, "", 20.0, 400, 0.0, 0.0, 20.0, &mut scratch).expect("empty run");
    assert!(empty_path.is_none());
    assert_eq!(empty_adv, 0.0);
    assert_eq!(scratch.plans.len(), 0);

    let (ws_path, ws_adv, _, _) =
        shape_run_to_path(face, "   ", 20.0, 400, 0.0, 0.0, 20.0, &mut scratch).expect("ws run");
    assert!(ws_path.is_none());
    assert!(ws_adv > 0.0);

    // U+10FFFF is an unmapped noncharacter and resolves to `.notdef` (gid 0).
    let notdef_reused =
        shape_run_to_path(face, "\u{10FFFF}", 20.0, 400, 0.0, 5.0, 20.0, &mut scratch)
            .expect("notdef reused");
    assert_eq!(scratch.shape.len(), 1);
    assert_eq!(scratch.shape.glyphs()[0].gid, GlyphId::NOTDEF);
    let mut fresh = TextCompileScratch::new();
    let notdef_fresh =
        shape_run_to_path(face, "\u{10FFFF}", 20.0, 400, 0.0, 5.0, 20.0, &mut fresh)
            .expect("notdef fresh");
    assert_eq!(notdef_reused.0, notdef_fresh.0);
    assert_eq!(notdef_reused.1.to_bits(), notdef_fresh.1.to_bits());

    let mut opts = SvgOptions::default();
    opts.fonts = Some(Arc::new(set));
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="80">
        <text x="10" y="30" font-family="Inter" font-size="18"></text>
        <text x="10" y="50" font-family="Inter" font-size="18">   </text>
    </svg>"##;
    let compiled = compile_svg(svg, &opts).expect("compile empty text svg");
    assert!(collect_draw_paths(&compiled).is_empty());
}

#[test]
fn outline_glyph_into_rolls_back_errors_empty_glyphs_and_isolates_contours() {
    // 1. Failing glyph into empty builder leaves it empty.
    let mut empty = PathBuilder::new();
    let kept = outline_glyph_into(&mut empty, 10.0, 20.0, |sink| {
        sink.move_to(0.0, 0.0);
        sink.line_to(5.0, 0.0);
        sink.quad_to(6.0, 2.0, 5.0, 5.0);
        sink.curve_to(4.0, 6.0, 1.0, 6.0, 0.0, 5.0);
        Err::<(), ()>(())
    });
    assert!(!kept);
    assert!(empty.is_empty() && empty.points.is_empty() && empty.weights.is_empty());
    assert!(empty.finish().is_none());

    // 2. Failing glyph mid-outline restores exact prior triangle and a later glyph appends cleanly.
    let mut pb = PathBuilder::new();
    assert!(outline_glyph_into(&mut pb, 10.0, 50.0, |sink| {
        sink.move_to(2.0, 3.0);
        sink.line_to(4.0, 7.0);
        sink.line_to(6.0, 3.0);
        sink.close();
        Ok::<(), ()>(())
    }));
    let saved_verbs = pb.verbs.clone();
    let saved_points = pb.points.clone();
    let saved_weights = pb.weights.clone();
    assert_eq!(saved_points[0], Point::new(12.0, 47.0));
    assert_eq!(saved_points[1], Point::new(14.0, 43.0));

    assert!(!outline_glyph_into(&mut pb, 30.0, 50.0, |sink| {
        sink.move_to(0.0, 0.0);
        sink.line_to(8.0, 0.0);
        sink.close();
        sink.move_to(1.0, 1.0);
        sink.line_to(2.0, 2.0);
        Err::<(), ()>(())
    }));
    assert_eq!(pb.verbs, saved_verbs);
    assert_eq!(pb.points, saved_points);
    assert_eq!(pb.weights, saved_weights);

    // Empty and move-only glyphs also roll back without leaving stray verbs.
    assert!(!outline_glyph_into(&mut pb, 40.0, 50.0, |_| Ok::<(), ()>(())));
    assert!(!outline_glyph_into(&mut pb, 40.0, 50.0, |sink| {
        sink.move_to(9.0, 9.0);
        Ok::<(), ()>(())
    }));
    assert_eq!(pb.verbs, saved_verbs);
    assert_eq!(pb.points, saved_points);

    // Subsequent valid glyph appends directly with no stray MoveTo/LineTo.
    assert!(outline_glyph_into(&mut pb, 20.0, 50.0, |sink| {
        sink.move_to(0.0, 0.0);
        sink.line_to(5.0, 0.0);
        sink.close();
        Ok::<(), ()>(())
    }));
    assert_eq!(
        pb.verbs,
        vec![
            Verb::Move,
            Verb::Line,
            Verb::Line,
            Verb::Close,
            Verb::Move,
            Verb::Line,
            Verb::Close,
        ]
    );

    // 3. Trailing orphan Move overwritten in place is restored on error and move-only rollback.
    let mut orphan = PathBuilder::new();
    orphan.move_to(1.0, 2.0);
    assert!(!outline_glyph_into(&mut orphan, 0.0, 0.0, |sink| {
        sink.move_to(99.0, -88.0);
        sink.line_to(77.0, -66.0);
        Err::<(), ()>(())
    }));
    assert_eq!(orphan.verbs, vec![Verb::Move]);
    assert_eq!(orphan.points, vec![Point::new(1.0, 2.0)]);
    assert!(!outline_glyph_into(&mut orphan, 0.0, 0.0, |sink| {
        sink.move_to(44.0, -55.0);
        Ok::<(), ()>(())
    }));
    assert_eq!(orphan.verbs, vec![Verb::Move]);
    assert_eq!(orphan.points, vec![Point::new(1.0, 2.0)]);

    // 4. Rollback restores `move_to_required = false` on an open contour.
    let mut open = PathBuilder::new();
    open.move_to(1.0, 2.0);
    open.line_to(3.0, 4.0);
    assert!(!outline_glyph_into(&mut open, 0.0, 0.0, |sink| {
        sink.move_to(10.0, -20.0);
        sink.line_to(30.0, -40.0);
        sink.close();
        Err::<(), ()>(())
    }));
    open.line_to(5.0, 6.0);
    assert_eq!(open.verbs, vec![Verb::Move, Verb::Line, Verb::Line]);

    // 5. Rollback restores `move_to_required = true` and `last_move_to_index` on a closed contour.
    let mut closed = PathBuilder::new();
    closed.move_to(1.0, 2.0);
    closed.line_to(3.0, 4.0);
    closed.close();
    assert!(!outline_glyph_into(&mut closed, 0.0, 0.0, |sink| {
        sink.move_to(10.0, -20.0);
        sink.line_to(30.0, -40.0);
        Err::<(), ()>(())
    }));
    closed.line_to(5.0, 6.0);
    let segs: Vec<Segment> = closed.finish().expect("closed path").segments().collect();
    assert_eq!(segs[segs.len() - 2], Segment::MoveTo(Point::new(1.0, 2.0)));
    assert_eq!(segs[segs.len() - 1], Segment::LineTo(Point::new(5.0, 6.0)));

    // 6. Malformed glyph starting with `close()` then `line_to()` stays isolated from prior glyph.
    let mut isolated = PathBuilder::new();
    isolated.move_to(1.0, 2.0);
    isolated.line_to(3.0, 4.0);
    assert!(outline_glyph_into(&mut isolated, 10.0, 20.0, |sink| {
        sink.close();
        sink.line_to(5.0, 6.0);
        Ok::<(), ()>(())
    }));
    assert_eq!(
        isolated.verbs,
        vec![Verb::Move, Verb::Line, Verb::Move, Verb::Line]
    );
    assert_eq!(
        isolated.points,
        vec![
            Point::new(1.0, 2.0),
            Point::new(3.0, 4.0),
            Point::new(0.0, 0.0),
            Point::new(15.0, 14.0),
        ]
    );
}
