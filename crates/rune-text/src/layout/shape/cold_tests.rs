//! Bit-exact parity tests for the plain-ASCII single-paragraph cold-shaping fast path.

use super::ascii::take_plain_ascii_fast_hits;
use crate::{Color, GlyphQuad, BrokenParagraph, Span, TextStyle, TextSystem};

#[derive(Debug, PartialEq, Eq)]
struct LayoutSig {
    lines: usize,
    width: u32,
    full_width: u32,
    height: u32,
    rtl: bool,
    line_metrics: Vec<(usize, usize, u32, u32, u32, u32, u32, u32)>,
    runs: Vec<(u64, u32, u32, usize, usize, bool)>,
    clusters: Vec<(usize, usize, u32, bool, bool)>,
    glyphs: Vec<(u32, u32, u32, u32)>,
}

fn layout_sig(layout: &BrokenParagraph) -> LayoutSig {
    let mut line_metrics = Vec::new();
    let mut runs = Vec::new();
    let mut clusters = Vec::new();
    let mut glyphs = Vec::new();
    for line in layout.lines() {
        let m = line.metrics();
        let tr = line.text_range();
        line_metrics.push((
            tr.start,
            tr.end,
            m.baseline.to_bits(),
            m.advance.to_bits(),
            m.offset.to_bits(),
            m.inline_min_coord.to_bits(),
            m.block_min_coord.to_bits(),
            m.block_max_coord.to_bits(),
        ));
        for run in line.runs() {
            let f = run.font();
            let rtr = run.text_range();
            runs.push((
                f.blob.id(),
                f.index,
                run.font_size().to_bits(),
                rtr.start,
                rtr.end,
                run.is_rtl(),
            ));
            for cl in run.visual_clusters() {
                let ctr = cl.text_range();
                clusters.push((
                    ctr.start,
                    ctr.end,
                    cl.advance().to_bits(),
                    cl.is_word_boundary(),
                    cl.is_rtl(),
                ));
                for g in cl.glyphs() {
                    glyphs.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                }
            }
        }
    }
    LayoutSig {
        lines: layout.len(),
        width: layout.width().to_bits(),
        full_width: layout.full_width().to_bits(),
        height: layout.height().to_bits(),
        rtl: layout.is_rtl(),
        line_metrics,
        runs,
        clusters,
        glyphs,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct QuadSig {
    rect: [u32; 4],
    uv: [u32; 2],
    ink: u32,
    byte: u32,
    color: u32,
    outline: Option<([u32; 2], u32, u32, u32, u32, u32, u32)>,
    lcd: bool,
}

fn quad_sig(quads: &[GlyphQuad]) -> Vec<QuadSig> {
    quads
        .iter()
        .map(|q| {
            let GlyphQuad {
                rect,
                uv,
                ink,
                byte,
                color,
                outline,
                lcd,
            } = *q;
            QuadSig {
                rect: rect.map(f32::to_bits),
                uv: uv.map(f32::to_bits),
                ink,
                byte,
                color,
                outline: outline.map(|o| {
                    (
                        o.pen.map(f32::to_bits),
                        o.scale.to_bits(),
                        o.zoom.to_bits(),
                        o.record,
                        o.hint,
                        o.radius.to_bits(),
                        o.coverage,
                    )
                }),
                lcd,
            }
        })
        .collect()
}

#[test]
fn plain_ascii_single_line_fast_path_matches_full_path_bit_for_bit() {
    let cases: &[(&str, TextStyle, f32, Option<f32>)] = &[
        (
            "Row 12345 - Active status",
            TextStyle::new(14.0, 400.0),
            1.0,
            None,
        ),
        (
            "Bold italic tracked label!",
            TextStyle::new(15.0, 700.0).italic().tracking(0.5),
            2.0,
            None,
        ),
        (
            "fn main() -> usize { 42 }",
            TextStyle::new(13.0, 400.0).mono(),
            1.0,
            None,
        ),
        (
            "Constrained ASCII wrapping across words in a narrow column",
            TextStyle::new(14.0, 400.0),
            1.0,
            Some(120.0),
        ),
    ];

    let all = f32::NEG_INFINITY..f32::INFINITY;
    for &(sample, style, scale, max_width) in cases {
        let mut ts_fast = TextSystem::default();
        let mut ts_full = TextSystem::default();
        ts_fast.set_glyph_inks(Color::WHITE, &[]);
        ts_full.set_glyph_inks(Color::WHITE, &[]);

        take_plain_ascii_fast_hits();
        let l_fast = ts_fast.layout_rich(sample, &[], style, scale, max_width);
        let fast_hits = take_plain_ascii_fast_hits();
        if !(cfg!(target_os = "windows") && style.family == crate::Family::Mono) {
            assert_eq!(
                fast_hits, 1,
                "plain ASCII case {sample:?} must take try_layout_plain_ascii",
            );
        }

        // A default no-op Span covering the text bypasses the plain-ASCII fast path while
        // producing identical styling through the full rich shaping pipeline.
        let noop_span = [Span::new(0, sample.len())];
        let l_full = ts_full.layout_rich(sample, &noop_span, style, scale, max_width);
        assert_eq!(
            take_plain_ascii_fast_hits(),
            0,
            "span-bearing control must run the full rich path",
        );

        assert_eq!(
            layout_sig(&l_fast),
            layout_sig(&l_full),
            "plain-ASCII fast path must match full rich path bit-for-bit for {sample:?}",
        );

        let mut q_fast = Vec::new();
        let mut q_full = Vec::new();
        ts_fast.glyphs_in_band(&l_fast, [0.0, 0.0], 1.0, false, all.clone(), &mut q_fast);
        ts_full.glyphs_in_band(&l_full, [0.0, 0.0], 1.0, false, all.clone(), &mut q_full);
        assert_eq!(
            quad_sig(&q_fast),
            quad_sig(&q_full),
            "emitted GlyphQuads must match bit-for-bit for {sample:?}",
        );
    }

    // Verify an unconstrained fast-path layout preserves exact soft-wrap opportunities so a
    // subsequent narrower `try_rebreak_cached` wraps identically to the full path.
    let wrap_text = "alpha beta gamma delta epsilon zeta";
    let style = TextStyle::new(14.0, 400.0);
    let mut ts_fast = TextSystem::default();
    let mut ts_full = TextSystem::default();
    take_plain_ascii_fast_hits();
    drop(ts_fast.layout_rich(wrap_text, &[], style, 1.0, None));
    assert_eq!(take_plain_ascii_fast_hits(), 1);
    let rebroken_fast = ts_fast.layout_rich(wrap_text, &[], style, 1.0, Some(90.0));

    let noop_span = [Span::new(0, wrap_text.len())];
    drop(ts_full.layout_rich(wrap_text, &noop_span, style, 1.0, None));
    let rebroken_full = ts_full.layout_rich(wrap_text, &noop_span, style, 1.0, Some(90.0));

    assert!(
        rebroken_fast.len() > 1,
        "rebroken layout must wrap at narrow width"
    );
    assert_eq!(
        layout_sig(&rebroken_fast),
        layout_sig(&rebroken_full),
        "rebreaking a fast-path unconstrained layout must match full-path wrapping bit-for-bit",
    );
}

#[test]
fn plain_ascii_plan_cache_reuses_matches_cold_invalidates_and_tracks_heap_bytes() {
    use crate::Alignment;
    use rune_core::tok::Family;

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let mut reference = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );

    let sans = TextStyle::new(14.0, 400.0);
    let bold_italic = TextStyle::new(15.0, 700.0).italic();
    let mono_feat = TextStyle::new(13.0, 400.0).mono().features("'tnum' 1");
    let named = TextStyle {
        family: Family::Named("Inter"),
        ..TextStyle::new(14.0, 500.0)
    };
    let elem_feats: &[([u8; 4], u16)] = &[(*b"ss01", 1), (*b"zero", 1)];

    // Cold shape builds 1 plan; subsequent distinct texts hit the 1-slot front cache.
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 0);
    assert_eq!(ts.family_stacks.plain_ascii_plan_bytes(), 0);

    let l1 = ts.layout_rich("Cached ASCII plan label 001", &[], sans, 1.0, None);
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, 0);
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 1);
    assert!(ts.family_stacks.plain_ascii_plan_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.family_stacks.gauge_bytes(),
            ts.family_stacks.heap_bytes()
        );
    }

    let l2 = ts.layout_rich("Cached ASCII plan label 002", &[], sans, 1.0, None);
    let l3 = ts.layout_rich("Cached ASCII plan label 003", &[], sans, 2.0, Some(140.0));
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, 2);

    // 0-ULP bit-identical parity against the full span-bearing path across all style axes.
    let cases: &[(&str, TextStyle, &[([u8; 4], u16)], f32, Option<f32>)] = &[
        ("Cached ASCII plan label 001", sans, &[], 1.0, None),
        ("Cached ASCII plan label 002", sans, &[], 1.0, None),
        ("Cached ASCII plan label 003", sans, &[], 2.0, Some(140.0)),
        ("Bold italic cached plan check", bold_italic, &[], 1.0, None),
        ("0123456789 fn main() -> ()", mono_feat, &[], 1.0, None),
        ("Named family cached plan check", named, &[], 1.0, None),
        ("Element feature 0123456789", sans, elem_feats, 1.0, None),
    ];
    for &(sample, style, ef, scale, max_width) in cases {
        let mut input = crate::TextInput::plain(sample, &[], style);
        input.element_features = ef;
        let fast = ts.layout_input(
            &input,
            scale,
            max_width,
            Alignment::Start,
            crate::Keep::Cached,
        );

        let noop_span = [Span::new(0, sample.len())];
        let mut ref_input = crate::TextInput::plain(sample, &noop_span, style);
        ref_input.element_features = ef;
        let full = reference.layout_input(
            &ref_input,
            scale,
            max_width,
            Alignment::Start,
            crate::Keep::Cached,
        );
        assert_eq!(
            layout_sig(&fast),
            layout_sig(&full),
            "cached plain-ASCII plan must match full path 0-ULP for {sample:?}",
        );
    }
    drop((l1, l2, l3));

    // Repeating each distinct slot hits the bounded FxHashMap without rebuilding.
    let builds_before_rehit = ts.family_stacks.plain_ascii_plan.builds;
    let hits_before_rehit = ts.family_stacks.plain_ascii_plan.hits;
    for &(sample, style, ef, scale, max_width) in &[
        ("Rehit bold italic label", bold_italic, &[][..], 1.0, None),
        ("Rehit mono feat 9876543", mono_feat, &[][..], 1.0, None),
        ("Rehit named family text", named, &[][..], 1.0, None),
        ("Rehit elem feat 9876543", sans, elem_feats, 1.0, None),
    ] {
        let mut input = crate::TextInput::plain(sample, &[], style);
        input.element_features = ef;
        drop(ts.layout_input(
            &input,
            scale,
            max_width,
            Alignment::Start,
            crate::Keep::Cached,
        ));
    }
    assert_eq!(
        ts.family_stacks.plain_ascii_plan.builds,
        builds_before_rehit
    );
    assert_eq!(
        ts.family_stacks.plain_ascii_plan.hits,
        hits_before_rehit + 4
    );

    // Bounded to 32 entries across > 32 distinct weight slots.
    for i in 0..40 {
        let w = 200.0 + (i as f32) * 15.0;
        let s = format!("bounded weight slot {i}");
        drop(ts.layout_rich(&s, &[], TextStyle::new(14.0, w), 1.0, None));
        assert!(ts.family_stacks.plain_ascii_plan.len() <= 32);
    }

    // `drop_shaped()` invalidates the plan cache via `shaped_epoch` on the next shape.
    let builds_before_drop = ts.family_stacks.plain_ascii_plan.builds;
    ts.drop_shaped();
    drop(ts.layout_rich("after drop shaped", &[], sans, 1.0, None));
    assert_eq!(
        ts.family_stacks.plain_ascii_plan.builds,
        builds_before_drop + 1
    );
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 1);

    // `trim_unused()`, `rest()`, and `release_hidden()` clear plan cache back to 0 B.
    ts.trim_unused();
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 0);
    assert_eq!(ts.family_stacks.plain_ascii_plan_bytes(), 0);
    assert_eq!(ts.family_stacks.heap_bytes(), 0);
    assert_eq!(ts.family_stacks.gauge_bytes(), 0);

    // Desktop `ActiveSoft` keeps `incremental_edit` warm; clear it so the next layout repopulates `plain_ascii_plan`.
    ts.incremental_edit.clear();
    drop(ts.layout_rich("before rest", &[], sans, 1.0, None));
    assert!(ts.family_stacks.plain_ascii_plan_bytes() > 0);
    ts.rest();
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 0);
    assert_eq!(ts.family_stacks.heap_bytes(), 0);
    assert_eq!(ts.family_stacks.gauge_bytes(), 0);

    drop(ts.layout_rich("before release hidden", &[], sans, 1.0, None));
    assert!(ts.family_stacks.plain_ascii_plan_bytes() > 0);
    ts.release_hidden();
    assert_eq!(ts.family_stacks.plain_ascii_plan.len(), 0);
    assert_eq!(ts.family_stacks.heap_bytes(), 0);
    assert_eq!(ts.family_stacks.gauge_bytes(), 0);
}

fn minimal_stat_table() -> Vec<u8> {
    let mut t = Vec::with_capacity(20);
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&8u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    t.extend_from_slice(&2u16.to_be_bytes());
    t
}

fn system_like_trak_table() -> Vec<u8> {
    let sizes: [f32; 5] = [12.0, 13.0, 14.0, 24.0, 28.0];
    let vals: [i16; 5] = [0, -12, -22, 6, 28];
    let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
    let size_table = 12 + 8 + 8;
    let values = size_table + sizes.len() * 4;
    let mut t = vec![0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0];
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&(sizes.len() as u16).to_be_bytes());
    t.extend_from_slice(&(size_table as u32).to_be_bytes());
    t.extend_from_slice(&fixed(0.0));
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&(values as u16).to_be_bytes());
    for s in sizes {
        t.extend_from_slice(&fixed(s));
    }
    for v in vals {
        t.extend_from_slice(&v.to_be_bytes());
    }
    t
}

fn inject_sfnt_tables(base: &[u8], extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len());
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !extra.iter().any(|(t, _)| *t == tag) {
            tables.push((tag, base[off..off + len].to_vec()));
        }
    }
    for (tag, data) in extra {
        tables.push((*tag, data.clone()));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&base[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[test]
fn plain_ascii_plan_cache_marks_trak_font_ineligible_and_preserves_parity() {
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    let chars: Vec<char> = (' '..='~').collect();
    let base = make_test_font("TrackedTestSans", &chars, false);
    let trak_font = inject_sfnt_tables(
        &base,
        &[
            (*b"STAT", minimal_stat_table()),
            (*b"trak", system_like_trak_table()),
        ],
    );

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .families("TrackedTestSans", "IBM Plex Mono")
            .system_fonts(false)
            .with_font(trak_font.clone()),
    );
    let mut reference = TextSystem::with_config(
        crate::FontConfig::new()
            .families("TrackedTestSans", "IBM Plex Mono")
            .system_fonts(false)
            .with_font(trak_font),
    );
    let style = TextStyle::new(14.0, 400.0);

    take_plain_ascii_fast_hits();
    let l1 = ts.layout_rich("Tracked ASCII one", &[], style, 2.0, None);
    assert_eq!(
        take_plain_ascii_fast_hits(),
        0,
        "trak font must bypass plain-ASCII fast path"
    );
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, 0);

    // Second label hits the cached `Ineligible` entry without rebuilding or taking the fast path.
    let l2 = ts.layout_rich("Tracked ASCII two", &[], style, 2.0, None);
    assert_eq!(take_plain_ascii_fast_hits(), 0);
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, 1);

    let r1 = reference.layout_rich("Tracked ASCII one", &[Span::new(0, 17)], style, 2.0, None);
    let r2 = reference.layout_rich("Tracked ASCII two", &[Span::new(0, 17)], style, 2.0, None);
    let normalize_blob = |mut sig: LayoutSig| {
        for run in &mut sig.runs {
            run.0 = 0;
        }
        sig
    };
    assert_eq!(
        normalize_blob(layout_sig(&l1)),
        normalize_blob(layout_sig(&r1))
    );
    assert_eq!(
        normalize_blob(layout_sig(&l2)),
        normalize_blob(layout_sig(&r2))
    );
}

#[test]
fn plain_ascii_plan_cache_invalidates_across_sibling_shared_collection_weight_registration() {
    const INTER_REGULAR: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");

    let shared = crate::system::shared_fonts::SharedDefaultFonts::with_fonts(&[INTER_REGULAR]);
    let mut ts_a = TextSystem::new_with_shared_custom(&shared, ("Inter", "Inter"));
    let mut ts_b = TextSystem::new_with_shared_custom(&shared, ("Inter", "Inter"));
    let semi_style = TextStyle::new(14.0, 600.0);

    // Sibling B shapes with only Inter-Regular registered and caches the weight-600 plan.
    let before = ts_b.layout_rich("Sibling weight label 1", &[], semi_style, 1.0, None);
    let before_blob = layout_sig(&before).runs[0].0;
    assert_eq!(ts_b.family_stacks.plain_ascii_plan.builds, 1);

    let families_before = ts_b.font_state.fonts.family_count();
    let epoch_before = ts_b.shaped_epoch;

    // Sibling A registers Inter-SemiBold into the EXISTING shared "Inter" family.
    let added = ts_a.add_static_font_bytes(INTER_SEMIBOLD);
    assert!(added.iter().any(|n| n.eq_ignore_ascii_case("Inter")));
    assert_eq!(
        ts_b.font_state.fonts.family_count(),
        families_before,
        "adding a new weight to an existing family must not change family count",
    );
    assert_eq!(
        ts_b.shaped_epoch, epoch_before,
        "sibling A registration does not bump sibling B's local shaped_epoch",
    );

    // Sibling B must detect the shared collection mutation epoch, invalidate its cached plan +
    // primary caches, rebuild with Inter-SemiBold, and match a fresh dual-weight TextSystem 0-ULP.
    let after = ts_b.layout_rich("Sibling weight label 2", &[], semi_style, 1.0, None);
    let after_sig = layout_sig(&after);
    assert_eq!(ts_b.family_stacks.plain_ascii_plan.builds, 2);
    assert_ne!(
        after_sig.runs[0].0, before_blob,
        "sibling B must resolve the newly registered Inter-SemiBold face instead of stale Inter-Regular",
    );

    let mut fresh = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "Inter")
            .system_fonts(false)
            .fonts(&[INTER_REGULAR, INTER_SEMIBOLD]),
    );
    let expected = fresh.layout_rich(
        "Sibling weight label 2",
        &[Span::new(0, 22)],
        semi_style,
        1.0,
        None,
    );
    let normalize_blob = |mut sig: LayoutSig| {
        for run in &mut sig.runs {
            run.0 = 0;
        }
        sig
    };
    assert_eq!(
        normalize_blob(after_sig),
        normalize_blob(layout_sig(&expected))
    );
}

#[test]
fn plain_ascii_plan_cache_accounts_evicted_named_stacks_and_caps_element_features() {
    use crate::Alignment;
    use rune_core::tok::Family;

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let mut reference = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );

    // 1. Oversized element_features (> 16 entries) must bypass plan caching while matching 0-ULP.
    let huge_features: Vec<([u8; 4], u16)> = (0..20u8)
        .map(|i| ([b's', b's', b'0' + (i / 10), b'0' + (i % 10)], 1))
        .collect();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Oversized element features bypass cache 0123456789";
    let mut input = crate::TextInput::plain(sample, &[], style);
    input.element_features = &huge_features;
    let fast = ts.layout_input(&input, 1.0, None, Alignment::Start, crate::Keep::Cached);
    assert_eq!(
        ts.family_stacks.plain_ascii_plan.len(),
        0,
        "oversized element_features must not be cached in PlainAsciiPlanCache",
    );

    let noop_span = [Span::new(0, sample.len())];
    let mut ref_input = crate::TextInput::plain(sample, &noop_span, style);
    ref_input.element_features = &huge_features;
    let full = reference.layout_input(&ref_input, 1.0, None, Alignment::Start, crate::Keep::Cached);
    assert_eq!(layout_sig(&fast), layout_sig(&full));

    // 2. When `FamilyStackCache::named` evicts at its 32-entry cap while `PlainAsciiPlanCache`
    // still retains an `Rc` to the evicted named stack, `plain_ascii_plan_bytes()` must account
    // for that `Rc` slice without under-counting or double-counting.
    let named_first = TextStyle {
        family: Family::Named("Inter"),
        ..style
    };
    drop(ts.layout_rich("named stack retention probe", &[], named_first, 1.0, None));
    let plan_bytes_shared = ts.family_stacks.plain_ascii_plan_bytes();
    assert!(plan_bytes_shared > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.family_stacks.gauge_bytes(),
            ts.family_stacks.heap_bytes()
        );
    }

    // Fill `family_stacks.named` with 32 other named stacks via the span-bearing path (bypassing
    // `plain_ascii_plan`) so `named` clears `"Inter"` while `plain_ascii_plan` still holds its Rc.
    const EVICT_NAMES: [&str; 33] = [
        "EvictNamed00",
        "EvictNamed01",
        "EvictNamed02",
        "EvictNamed03",
        "EvictNamed04",
        "EvictNamed05",
        "EvictNamed06",
        "EvictNamed07",
        "EvictNamed08",
        "EvictNamed09",
        "EvictNamed10",
        "EvictNamed11",
        "EvictNamed12",
        "EvictNamed13",
        "EvictNamed14",
        "EvictNamed15",
        "EvictNamed16",
        "EvictNamed17",
        "EvictNamed18",
        "EvictNamed19",
        "EvictNamed20",
        "EvictNamed21",
        "EvictNamed22",
        "EvictNamed23",
        "EvictNamed24",
        "EvictNamed25",
        "EvictNamed26",
        "EvictNamed27",
        "EvictNamed28",
        "EvictNamed29",
        "EvictNamed30",
        "EvictNamed31",
        "EvictNamed32",
    ];
    let span = [Span::new(0, 5)];
    for &name in &EVICT_NAMES {
        let s = TextStyle {
            family: Family::Named(name),
            ..style
        };
        drop(ts.layout_rich("hello", &span, s, 1.0, None));
    }
    let plan_bytes_after_evict = ts.family_stacks.plain_ascii_plan_bytes();
    assert!(
        plan_bytes_after_evict > plan_bytes_shared,
        "evicting the named stack from FamilyStackCache::named must transfer its Rc byte accounting to plain_ascii_plan ({plan_bytes_shared} -> {plan_bytes_after_evict})",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.family_stacks.gauge_bytes(),
            ts.family_stacks.heap_bytes()
        );
    }

    ts.rest();
    assert_eq!(ts.family_stacks.plain_ascii_plan_bytes(), 0);
    assert_eq!(ts.family_stacks.heap_bytes(), 0);
    assert_eq!(ts.family_stacks.gauge_bytes(), 0);
}

#[test]
fn captured_family_stack_primary_len_survives_later_symbol_registry_growth() {
    use super::compose::resolve_family_stack_split;
    use crate::Family;
    use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

    let mut ts = TextSystem::new_local(&[INTER], ("Inter", "ui-monospace"));
    ts.font_state.symbol_families.clear();
    register_test_font(&mut ts, make_test_font("Mock Sym Initial", &['？'], false));
    register_test_font(&mut ts, make_test_font("Explicit Extra", &['A'], false));
    ts.font_state.push_symbol_family_for_test("Mock Sym Initial", false);

    let (sans_stack, _) = ts.resolve_base_family_stacks(Family::Sans, false);
    let (named_stack, _) = ts.resolve_base_family_stacks(Family::Named("Explicit Extra"), false);
    assert_eq!(sans_stack.primary_len(), 1);
    assert_eq!(sans_stack.tail_len(), 1);
    assert_eq!(named_stack.primary_len(), 2);
    assert_eq!(named_stack.tail_len(), 1);

    // Mutate the symbol registry after stack construction; previously captured split boundaries
    // must remain fixed so explicit families are never reclassified as fallback entries.
    for extra in ["Mock Sym Late A", "Mock Sym Late B", "Mock Sym Late C"] {
        register_test_font(&mut ts, make_test_font(extra, &['？'], false));
        ts.font_state.push_symbol_family_for_test(extra, false);
    }
    let resolved_sans = resolve_family_stack_split(
        &ts.font_state.fonts, &ts.font_state.family_aliases, sans_stack.as_slice(), sans_stack.primary_len(),
    );
    let resolved_named = resolve_family_stack_split(
        &ts.font_state.fonts, &ts.font_state.family_aliases, named_stack.as_slice(), named_stack.primary_len(),
    );
    assert_eq!(resolved_sans.explicit_len(), 1);
    assert_eq!(resolved_named.explicit_len(), 2);
}

#[test]
fn plain_ascii_pretty_wrap_matches_full_path_and_skips_incremental_slot() {
    use crate::{Alignment, Keep, TextInput};

    let make_ts = || {
        TextSystem::with_config(
            crate::FontConfig::new()
                .families("Inter", "IBM Plex Mono")
                .system_fonts(false),
        )
    };
    let style = TextStyle::new(14.0, 400.0);
    let prose = "A short prose paragraph designed to end with a single orphan word.";
    let noop = [Span::new(0, prose.len())];

    let mut probe_greedy = make_ts();
    let mut probe_pretty = make_ts();
    let full_w = probe_greedy
        .layout_input(
            &TextInput::plain(prose, &noop, style),
            1.0,
            None,
            Alignment::Start,
            Keep::Cached,
        )
        .full_width();
    let mut no_orphan_w = None;
    let mut orphan_w = None;
    let start_w = (full_w * 0.45).floor() as i32;
    let end_w = (full_w + 4.0).ceil() as i32;
    for wi in (start_w..=end_w).step_by(2) {
        let w = Some(wi as f32);
        let mut g_in = TextInput::plain(prose, &noop, style);
        g_in.pretty = false;
        let g = probe_greedy.layout_input(&g_in, 1.0, w, Alignment::Start, Keep::Cached);
        let mut p_in = TextInput::plain(prose, &noop, style);
        p_in.pretty = true;
        let p = probe_pretty.layout_input(&p_in, 1.0, w, Alignment::Start, Keep::Cached);
        if p.len() >= 2 {
            let same = layout_sig(&g) == layout_sig(&p);
            if same && no_orphan_w.is_none() {
                no_orphan_w = w;
            } else if !same && orphan_w.is_none() {
                orphan_w = w;
            }
        }
        if no_orphan_w.is_some() && orphan_w.is_some() {
            break;
        }
    }
    let no_orphan_w = no_orphan_w.expect("expected a multi-line width with no orphan");
    let orphan_w = orphan_w.expect("expected a multi-line width where pretty shifts an orphan");

    let cases: &[(&str, &str, Option<f32>, bool)] = &[
        (
            "single-line",
            "Short pretty ASCII heading",
            Some(full_w + 200.0),
            false,
        ),
        ("multi-line-no-orphan", prose, Some(no_orphan_w), true),
        ("multi-line-orphan", prose, Some(orphan_w), true),
    ];
    for &(label, text, max_width, expect_multiline) in cases {
        let mut ts_fast = make_ts();
        let mut ts_full = make_ts();
        let mut fast_in = TextInput::plain(text, &[], style);
        fast_in.pretty = true;
        let span = [Span::new(0, text.len())];
        let mut full_in = TextInput::plain(text, &span, style);
        full_in.pretty = true;

        take_plain_ascii_fast_hits();
        let fast = ts_fast.layout_input(&fast_in, 1.0, max_width, Alignment::Start, Keep::Cached);
        assert_eq!(
            take_plain_ascii_fast_hits(),
            1,
            "pretty case {label} must take try_layout_plain_ascii",
        );
        if expect_multiline {
            assert!(fast.len() >= 2, "pretty case {label} must wrap");
        } else {
            assert_eq!(fast.len(), 1, "pretty case {label} must stay single-line");
        }

        let full = ts_full.layout_input(&full_in, 1.0, max_width, Alignment::Start, Keep::Cached);
        assert_eq!(take_plain_ascii_fast_hits(), 0);
        assert_eq!(
            layout_sig(&fast),
            layout_sig(&full),
            "pretty case {label} must match full cold path bit-for-bit",
        );
    }

    // Pretty layouts must never populate the incremental edit slot; greedy ones still do.
    let long = "amber lantern orchard quiet harbor "
        .repeat(super::super::incremental::MIN_INCR_TEXT_BYTES / 35 + 2);
    let mut ts_owned = make_ts();
    let mut owned_in = TextInput::plain(&long, &[], style);
    owned_in.pretty = true;
    take_plain_ascii_fast_hits();
    let _pretty_owned =
        ts_owned.layout_input(&owned_in, 1.0, Some(220.0), Alignment::Start, Keep::Owned);
    assert_eq!(take_plain_ascii_fast_hits(), 1);
    assert!(
        ts_owned.incremental_edit.slots.iter().all(Option::is_none),
        "pretty-wrapped layout must not populate incremental edit slot",
    );

    owned_in.pretty = false;
    let _greedy_owned =
        ts_owned.layout_input(&owned_in, 1.0, Some(220.0), Alignment::Start, Keep::Owned);
    assert!(
        ts_owned.incremental_edit.slots.iter().any(Option::is_some),
        "non-pretty owned layout must populate incremental edit slot",
    );
}

#[test]
fn plain_ascii_windows_per_family_eligibility() {
    use std::path::PathBuf;

    use crate::Family;
    use crate::fonts::blob::FontBlob;
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    let mut fvar = Vec::with_capacity(36);
    for x in [1u16, 0, 16, 2, 1, 20, 0, 8] {
        fvar.extend_from_slice(&x.to_be_bytes());
    }
    fvar.extend_from_slice(b"wght");
    for x in [100u32, 400, 900] {
        fvar.extend_from_slice(&(x << 16).to_be_bytes());
    }
    for x in [0u16, 256] {
        fvar.extend_from_slice(&x.to_be_bytes());
    }

    let ascii_chars: Vec<char> = (' '..='~').collect();
    let partial_bytes = make_test_font("MockPartialBundled", &['A', 'B'], false);
    let sys_sym = FontBlob::from_vec(make_test_font("MockSysSym", &['\u{2605}'], false));
    let sys_static = FontBlob::from_vec(make_test_font("MockSysStatic", &ascii_chars, false));
    let sys_var = FontBlob::from_vec(inject_sfnt_tables(
        &make_test_font("MockSysVar", &ascii_chars, false),
        &[(*b"fvar", fvar)],
    ));

    let make_ts = || {
        let mut ts = TextSystem::with_config(
            crate::FontConfig::new()
                .families("Inter", "IBM Plex Mono")
                .bundled_fonts(true)
                .system_fonts(false)
                .with_font(partial_bytes.clone()),
        );
        let _ = ts.font_state.load_preloaded_fonts([
            (PathBuf::from("mock-sys-sym.ttf"), sys_sym.clone()),
            (PathBuf::from("mock-sys-static.ttf"), sys_static.clone()),
            (PathBuf::from("mock-sys-var.ttf"), sys_var.clone()),
        ]);
        ts
    };

    let mut ts = make_ts();
    let mut reference = make_ts();
    assert_eq!(ts.font_state.font_files.len(), 3);

    {
        let (fonts, sys_ids) = ts.font_state.fonts_and_loaded_family_ids();
        let inter_id = fonts.family_id("Inter").expect("bundled Inter");
        let partial_id = fonts.family_id("MockPartialBundled").expect("bundled partial");
        let static_id = fonts.family_id("MockSysStatic").expect("static system");
        let var_id = fonts.family_id("MockSysVar").expect("variable system");
        assert!(fonts.family(var_id).unwrap().fonts().iter().any(|f| f.has_weight_axis()));
        assert!(!super::ascii::is_non_variable_system_family(fonts, sys_ids, inter_id));
        assert!(!super::ascii::is_non_variable_system_family(fonts, sys_ids, partial_id));
        assert!(super::ascii::is_non_variable_system_family(fonts, sys_ids, static_id));
        assert!(!super::ascii::is_non_variable_system_family(fonts, sys_ids, var_id));
    }

    let normalize_blob = |mut sig: LayoutSig| {
        for run in &mut sig.runs {
            run.0 = 0;
        }
        sig
    };

    // Bundled Inter and variable system fonts stay eligible even with system font files loaded.
    let inter_style = TextStyle::new(14.0, 400.0);
    take_plain_ascii_fast_hits();
    let inter_fast = ts.layout_rich("Bundled Inter stays fast", &[], inter_style, 1.0, None);
    assert_eq!(take_plain_ascii_fast_hits(), 1);
    let inter_ref = reference.layout_rich(
        "Bundled Inter stays fast",
        &[Span::new(0, 24)],
        inter_style,
        1.0,
        None,
    );
    assert_eq!(normalize_blob(layout_sig(&inter_fast)), normalize_blob(layout_sig(&inter_ref)));

    let var_style = TextStyle {
        family: Family::Named("MockSysVar"),
        ..TextStyle::new(14.0, 700.0)
    };
    take_plain_ascii_fast_hits();
    let var_fast = ts.layout_rich("Variable sys font fast", &[], var_style, 1.0, None);
    assert_eq!(take_plain_ascii_fast_hits(), 1);
    let var_ref = reference.layout_rich("Variable sys font fast", &[Span::new(0, 22)], var_style, 1.0, None);
    assert_eq!(normalize_blob(layout_sig(&var_fast)), normalize_blob(layout_sig(&var_ref)));

    // Non-variable system font is Ineligible on Windows (cached) and matches DirectWrite path.
    let static_style = TextStyle {
        family: Family::Named("MockSysStatic"),
        ..TextStyle::new(14.0, 700.0)
    };
    let expected_static_hits = usize::from(!cfg!(target_os = "windows"));
    let builds0 = ts.family_stacks.plain_ascii_plan.builds;
    let hits0 = ts.family_stacks.plain_ascii_plan.hits;
    take_plain_ascii_fast_hits();
    let s1 = ts.layout_rich("Static sys bold one", &[], static_style, 1.0, None);
    assert_eq!(take_plain_ascii_fast_hits(), expected_static_hits);
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, builds0 + 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, hits0);

    let s2 = ts.layout_rich("Static sys bold two", &[], static_style, 1.0, None);
    assert_eq!(take_plain_ascii_fast_hits(), expected_static_hits);
    assert_eq!(ts.family_stacks.plain_ascii_plan.builds, builds0 + 1);
    assert_eq!(ts.family_stacks.plain_ascii_plan.hits, hits0 + 1);

    let r1 = reference.layout_rich("Static sys bold one", &[Span::new(0, 19)], static_style, 1.0, None);
    let r2 = reference.layout_rich("Static sys bold two", &[Span::new(0, 19)], static_style, 1.0, None);
    assert_eq!(normalize_blob(layout_sig(&s1)), normalize_blob(layout_sig(&r1)));
    assert_eq!(normalize_blob(layout_sig(&s2)), normalize_blob(layout_sig(&r2)));

    // Partial primary falling back to a non-variable system font also stays bit-identical.
    let fallback_style = TextStyle {
        family: Family::Named("MockPartialBundled, MockSysStatic"),
        ..TextStyle::new(14.0, 700.0)
    };
    take_plain_ascii_fast_hits();
    let fb_fast = ts.layout_rich("hello", &[], fallback_style, 1.0, None);
    let fb_hits = take_plain_ascii_fast_hits();
    if cfg!(target_os = "windows") {
        assert_eq!(fb_hits, 0);
    }
    let fb_ref = reference.layout_rich("hello", &[Span::new(0, 5)], fallback_style, 1.0, None);
    assert_eq!(normalize_blob(layout_sig(&fb_fast)), normalize_blob(layout_sig(&fb_ref)));
}
