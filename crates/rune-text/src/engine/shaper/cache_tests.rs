//! Equivalence matrix, `SmallLru` oracle parity, and zero-materialization regression tests for
//! borrowed shaper cache keys (`#7874`).

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::sync::Arc;

use crate::engine::{
    AnalysisMode, BaseDirection, EngineScratch, FamilyStack, Feature, LineBreakConfig,
    ShapedParagraph, SpanInput, Variation,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontWeight, GenericFamily, Language};

use super::cache::test_counters::{
    KeyMaterializations, delta, snapshot, take_lru_retained_walks,
};
use super::cache::{
    ASCII_HOT_SLOTS, AsciiHotCache, AsciiHotKeyRef, DataKey, InstanceKey, InstanceKeyRef, LookupKey,
    MetricsKey, MetricsKeyRef, NormalizedCoords, PlanKey, PlanKeyRef, SmallLru, exact_masks_epoch,
};

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const INTER_VAR: &[u8] = include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

const CLEAN_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift \
    under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

fn feat(tag: &[u8; 4], val: u32) -> rune_font::Feature {
    rune_font::Feature::new(rune_font::Tag::new(*tag), val)
}

fn coord(bits: i16) -> rune_font::F2Dot14 {
    rune_font::F2Dot14::from_raw(bits)
}

fn make_static_collection() -> (FontCollection, FamilyId) {
    let mut col = FontCollection::new();
    for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let inter = col.family_id("Inter").expect("Inter registered");
    let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);
    (col, inter)
}

fn make_variable_collection() -> (FontCollection, FamilyId) {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_VAR), None);
    let inter = col.family_id("Inter").expect("InterVariable registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    (col, inter)
}

fn assert_shaped_bit_identical(expected: &ShapedParagraph, actual: &ShapedParagraph, label: &str) {
    assert_eq!(expected.runs.len(), actual.runs.len(), "{label}: run count");
    for (i, (er, ar)) in expected.runs.iter().zip(actual.runs.iter()).enumerate() {
        assert_eq!(er.byte_start, ar.byte_start, "{label}: run {i} byte_start");
        assert_eq!(er.byte_end, ar.byte_end, "{label}: run {i} byte_end");
        assert_eq!(er.cluster_start, ar.cluster_start, "{label}: run {i} cluster_start");
        assert_eq!(er.cluster_end, ar.cluster_end, "{label}: run {i} cluster_end");
        assert_eq!(er.glyph_start, ar.glyph_start, "{label}: run {i} glyph_start");
        assert_eq!(er.glyph_end, ar.glyph_end, "{label}: run {i} glyph_end");
        assert_eq!(er.span_id, ar.span_id, "{label}: run {i} span_id");
        assert_eq!(er.font_size.to_bits(), ar.font_size.to_bits(), "{label}: run {i} font_size");
        assert_eq!(er.advance.to_bits(), ar.advance.to_bits(), "{label}: run {i} advance");
        assert_eq!(er.bidi_level, ar.bidi_level, "{label}: run {i} bidi_level");
        assert_eq!(er.flags, ar.flags, "{label}: run {i} flags");
        assert_eq!(expected.run_coords(i), actual.run_coords(i), "{label}: run {i} coords");
    }
    assert_eq!(expected.clusters.len(), actual.clusters.len(), "{label}: cluster count");
    for (i, (ec, ac)) in expected.clusters.iter().zip(actual.clusters.iter()).enumerate() {
        assert_eq!(ec.byte_start, ac.byte_start, "{label}: cluster {i} byte_start");
        assert_eq!(ec.byte_len, ac.byte_len, "{label}: cluster {i} byte_len");
        assert_eq!(ec.advance.to_bits(), ac.advance.to_bits(), "{label}: cluster {i} advance");
        assert_eq!(ec.glyph_data, ac.glyph_data, "{label}: cluster {i} glyph_data");
        assert_eq!(ec.flags, ac.flags, "{label}: cluster {i} flags");
    }
    assert_eq!(expected.glyphs.len(), actual.glyphs.len(), "{label}: glyph count");
    for (i, (eg, ag)) in expected.glyphs.iter().zip(actual.glyphs.iter()).enumerate() {
        assert_eq!(eg.id, ag.id, "{label}: glyph {i} id");
        assert_eq!(eg.x.to_bits(), ag.x.to_bits(), "{label}: glyph {i} x");
        assert_eq!(eg.y.to_bits(), ag.y.to_bits(), "{label}: glyph {i} y");
        assert_eq!(eg.advance.to_bits(), ag.advance.to_bits(), "{label}: glyph {i} advance");
    }
    assert_eq!(expected.run_style_indices, actual.run_style_indices, "{label}: run_style_indices");
    assert_eq!(
        expected.cluster_style_indices(), actual.cluster_style_indices(),
        "{label}: cluster_style_indices"
    );
    assert_eq!(expected.normalized_coords, actual.normalized_coords, "{label}: normalized_coords");
    assert_eq!(
        expected.l1_resettable_clusters(), actual.l1_resettable_clusters(),
        "{label}: l1_resettable"
    );
    assert_eq!(expected.isolate_events, actual.isolate_events, "{label}: isolate_events");
}

#[test]
fn borrowed_vs_owned_key_equivalence_matrix_500_plus() {
    let nan_a = f32::from_bits(0x7fc0_0001);
    let nan_b = f32::from_bits(0x7fc0_0002);

    let c_empty: &[rune_font::F2Dot14] = &[];
    let c_zero = [coord(0)];
    let c_pos = [coord(16384)];
    let c_neg = [coord(-16384)];
    let c_pair_a = [coord(0), coord(8192)];
    let c_pair_b = [coord(8192), coord(0)];
    let c_dup = [coord(4096), coord(4096)];
    let c_single = [coord(4096)];
    let c_wide =
        [coord(1), coord(2), coord(3), coord(4), coord(5), coord(6), coord(7), coord(8), coord(9)];
    let coord_pool: &[&[rune_font::F2Dot14]] =
        &[c_empty, &c_zero, &c_pos, &c_neg, &c_pair_a, &c_pair_b, &c_dup, &c_single, &c_wide];

    let mut inst_refs = Vec::new();
    for &(blob_id, index) in &[(1, 0), (1, 1), (2, 0)] {
        for &coords in coord_pool {
            inst_refs.push(InstanceKeyRef { blob_id, index, coords });
        }
    }

    let inst_owned: Vec<InstanceKey> = inst_refs.iter().map(|k| k.to_owned_key()).collect();
    let mut checked = 0_usize;
    for (i, &lhs) in inst_refs.iter().enumerate() {
        for (j, rhs_owned) in inst_owned.iter().enumerate() {
            assert_eq!(
                lhs.matches(rhs_owned),
                inst_owned[i] == *rhs_owned,
                "InstanceKeyRef mismatch at ({i}, {j}): {lhs:?} vs {rhs_owned:?}"
            );
            checked += 1;
        }
    }
    assert!(inst_refs[0].matches(&inst_owned[0]), "empty coords must match");
    assert!(!inst_refs[4].matches(&inst_owned[5]), "swapped axis order must not match");
    assert!(inst_refs[8].matches(&inst_owned[8]), "wide (>8) coords must match");

    let f_empty: &[rune_font::Feature] = &[];
    let f_kern0 = [feat(b"kern", 0)];
    let f_kern1 = [feat(b"kern", 1)];
    let f_pair_a = [feat(b"liga", 0), feat(b"kern", 1)];
    let f_pair_b = [feat(b"kern", 1), feat(b"liga", 0)];
    let f_dup_a = [feat(b"ss01", 1), feat(b"ss01", 0)];
    let f_dup_b = [feat(b"ss01", 0), feat(b"ss01", 1)];
    let feat_pool: &[&[rune_font::Feature]] = &[
        f_empty, &f_kern0, &f_kern1, &f_pair_a, &f_pair_b, &f_dup_a, &f_dup_b,
    ];
    let lang_pool: &[Option<&str>] = &[None, Some("en"), Some("en-US"), Some("ar"), Some("zh-Hans")];
    let scripts: &[[u8; 4]] = &[*b"Latn", *b"Arab", *b"Cyrl"];

    let mut plan_refs = Vec::new();
    for &inst in &[inst_refs[0], inst_refs[1], inst_refs[2], inst_refs[5]] {
        for &dir in &[0_u8, 1_u8] {
            for &script in scripts {
                plan_refs.push(PlanKeyRef {
                    instance: inst,
                    dir,
                    script,
                    lang: lang_pool[0],
                    features: feat_pool[0],
                });
            }
        }
    }
    for &lang in &lang_pool[1..] {
        for &features in feat_pool {
            plan_refs.push(PlanKeyRef {
                instance: inst_refs[5],
                dir: 0,
                script: *b"Latn",
                lang,
                features,
            });
        }
    }
    let plan_owned: Vec<PlanKey> = plan_refs.iter().map(|k| k.to_owned_key()).collect();
    for (i, &lhs) in plan_refs.iter().enumerate() {
        for (j, rhs_owned) in plan_owned.iter().enumerate() {
            assert_eq!(
                lhs.matches(rhs_owned),
                plan_owned[i] == *rhs_owned,
                "PlanKeyRef mismatch at ({i}, {j})"
            );
            checked += 1;
        }
    }

    let size_pool: &[u32] = &[
        0.0_f32.to_bits(),
        (-0.0_f32).to_bits(),
        14.0_f32.to_bits(),
        nan_a.to_bits(),
        nan_b.to_bits(),
    ];

    let mut metrics_refs = Vec::new();
    for &(blob_id, index) in &[(1, 0), (1, 1), (2, 0)] {
        for &size_bits in size_pool {
            metrics_refs.push(MetricsKeyRef { blob_id, index, size_bits, coords: coord_pool[0] });
        }
    }
    for &coords in &coord_pool[1..] {
        metrics_refs.push(MetricsKeyRef {
            blob_id: 1,
            index: 0,
            size_bits: 14.0_f32.to_bits(),
            coords,
        });
    }
    let metrics_owned: Vec<MetricsKey> = metrics_refs.iter().map(|k| k.to_owned_key()).collect();
    for (i, &lhs) in metrics_refs.iter().enumerate() {
        for (j, rhs_owned) in metrics_owned.iter().enumerate() {
            assert_eq!(
                lhs.matches(rhs_owned),
                metrics_owned[i] == *rhs_owned,
                "MetricsKeyRef mismatch at ({i}, {j})"
            );
            checked += 1;
        }
    }

    assert!(checked >= 500, "expected >= 500 equivalence pairs checked, got {checked}");
}

struct OracleLru<K, V> {
    entries: Vec<(K, V)>,
    cap: usize,
}

impl<K: Eq, V> OracleLru<K, V> {
    fn new(cap: usize) -> Self {
        Self { entries: Vec::with_capacity(cap), cap }
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        if pos > 0 {
            let item = self.entries.remove(pos);
            self.entries.insert(0, item);
        }
        Some(&mut self.entries[0].1)
    }

    fn get_or_insert_with(&mut self, key: K, f: impl FnOnce() -> V) -> (&mut V, bool) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            if pos > 0 {
                let item = self.entries.remove(pos);
                self.entries.insert(0, item);
            }
            return (&mut self.entries[0].1, false);
        }
        if self.entries.len() >= self.cap {
            self.entries.pop();
        }
        self.entries.insert(0, (key, f()));
        (&mut self.entries[0].1, true)
    }

    fn insert(&mut self, key: K, val: V) -> bool {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries[pos].1 = val;
            if pos > 0 {
                let item = self.entries.remove(pos);
                self.entries.insert(0, item);
            }
            return false;
        }
        if self.entries.len() >= self.cap {
            self.entries.pop();
        }
        self.entries.insert(0, (key, val));
        true
    }
}

#[test]
fn small_lru_mru_eviction_and_upgrade_matches_oracle_with_zero_hit_materializations() {
    let coords_nonempty = [coord(0), coord(6554)];
    let feats_a = [feat(b"kern", 1)];
    let feats_b = [feat(b"liga", 0), feat(b"kern", 1)];
    let keys: Vec<PlanKeyRef<'_>> = (0..8_u64)
        .map(|i| PlanKeyRef {
            instance: InstanceKeyRef {
                blob_id: 100 + (i / 2),
                index: (i % 2) as u32,
                coords: if i % 2 == 0 { &coords_nonempty } else { &[] },
            },
            dir: (i % 2) as u8,
            script: if i < 4 { *b"Latn" } else { *b"Arab" },
            lang: if i % 3 == 0 { Some("en-US") } else { None },
            features: if i % 2 == 0 { &feats_a } else { &feats_b },
        })
        .collect();
    let owned_keys: Vec<PlanKey> = keys.iter().map(|k| k.to_owned_key()).collect();

    let mut lru: SmallLru<PlanKey, u32> = SmallLru::new(4);
    let mut oracle: OracleLru<PlanKey, u32> = OracleLru::new(4);

    // Explicit Cold -> Ready overwrite upgrade must materialize 0 keys.
    let before_cold = snapshot();
    lru.insert(keys[0], 1);
    let _ = oracle.insert(owned_keys[0].clone(), 1);
    assert_eq!(delta(before_cold), KeyMaterializations { instance: 1, plan: 1, metrics: 0 });

    let before_upgrade = snapshot();
    lru.insert(keys[0], 2);
    let _ = oracle.insert(owned_keys[0].clone(), 2);
    assert_eq!(
        delta(before_upgrade),
        KeyMaterializations::default(),
        "in-place SmallLru::insert upgrade must not materialize owned PlanKey"
    );
    assert_eq!(lru.ordered_entries(), oracle.entries);

    // Deterministic LCG sweep across get_mut, get_or_insert_with, and insert (overwrite + evict).
    let mut rng: u64 = 0x5eed_cafe_1234_5678;
    for step in 0..250_u32 {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let idx = ((rng >> 33) as usize) % keys.len();
        let op = ((rng >> 41) % 3) as u8;
        let kref = keys[idx];
        let kown = owned_keys[idx].clone();
        let before = snapshot();
        match op {
            0 => {
                let got = lru.get_mut(kref).copied();
                let exp = oracle.get_mut(&kown).copied();
                assert_eq!(got, exp, "step {step}: get_mut mismatch");
                assert_eq!(
                    delta(before),
                    KeyMaterializations::default(),
                    "step {step}: get_mut must never materialize keys"
                );
            }
            1 => {
                let (v_got, ins_got) = lru.get_or_insert_with(kref, || step + 10);
                let v_got = *v_got;
                let (v_exp, ins_exp) = oracle.get_or_insert_with(kown, || step + 10);
                let v_exp = *v_exp;
                assert_eq!((v_got, ins_got), (v_exp, ins_exp), "step {step}: get_or_insert mismatch");
                let expected_mat = if ins_got {
                    KeyMaterializations { instance: 1, plan: 1, metrics: 0 }
                } else {
                    KeyMaterializations::default()
                };
                assert_eq!(delta(before), expected_mat, "step {step}: get_or_insert materializations");
            }
            _ => {
                let was_new = oracle.insert(kown, step + 100);
                lru.insert(kref, step + 100);
                let expected_mat = if was_new {
                    KeyMaterializations { instance: 1, plan: 1, metrics: 0 }
                } else {
                    KeyMaterializations::default()
                };
                assert_eq!(delta(before), expected_mat, "step {step}: insert materializations");
            }
        }
        assert_eq!(lru.ordered_entries(), oracle.entries, "step {step}: LRU order/entries diverged");
    }
}

#[test]
fn all_three_shaping_paths_zero_key_materializations_and_bit_identical_output() {
    let (static_col, static_inter) = make_static_collection();
    let kern_off = [Feature::new(*b"kern", 0)];
    let wght_var = [Variation::new(*b"wght", 600.0)];

    // 1. Plain ASCII fast path: warm Cold(1..4) -> Ready, then verify 0 materializations on hit.
    let mut ascii_span = SpanInput::plain(FamilyStack::from_slice(&[static_inter]), 14.0);
    ascii_span.features = &kern_off;
    ascii_span.variations = &wght_var;

    let mut eng = EngineScratch::new();
    let mut ref_eng = EngineScratch::new();
    ref_eng.shaper.ascii_fast_path = false;

    for _ in 0..3 {
        let _ = eng.shape_paragraph(
            "Amber lantern orchard quiet harbor", &ascii_span, &[], &[], &[],
            BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
        );
    }
    // 4th run upgrades ascii_cache Cold(4) -> Ready in place with 0 key materializations.
    let upgrade_mat_before = snapshot();
    let _ = eng.shape_paragraph(
        "Amber lantern orchard quiet harbor", &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    assert_eq!(
        delta(upgrade_mat_before),
        KeyMaterializations::default(),
        "ascii_cache Cold -> Ready upgrade must materialize 0 owned cache keys"
    );
    let retained_before_ascii = eng.shaper.retained_bytes();
    let hits_before = eng.shaper.ascii_hits;
    let mat_before = snapshot();
    let plain_actual = eng.shape_paragraph(
        CLEAN_GAP, &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    assert_eq!(
        delta(mat_before),
        KeyMaterializations::default(),
        "warmed plain ASCII hit must materialize 0 owned cache keys"
    );
    assert_eq!(eng.shaper.ascii_hits - hits_before, 1, "expected plain ASCII fast-path hit");
    assert_eq!(eng.shaper.retained_bytes(), retained_before_ascii, "plain ASCII retained_bytes stable");
    let plain_expected = ref_eng.shape_paragraph(
        CLEAN_GAP, &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    assert_shaped_bit_identical(&plain_expected, &plain_actual, "plain ASCII");

    // 2. Segmented ASCII reuse path: prime 4 dirty spans, then clean-gap edit with 0 materializations.
    let mut seg_base = String::new();
    for i in 0..4 {
        write!(&mut seg_base, "[{i:06}] {CLEAN_GAP}").expect("write to String");
    }
    let _ = eng.shape_paragraph(
        &seg_base, &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    let mut seg_edited = seg_base.clone();
    let edit_pos = seg_edited.find("[000002] ").expect("mid tag") + 9 + 90;
    seg_edited.insert_str(edit_pos, "steady ");
    let calls_before = eng.shaper.ascii_segmented_harf_calls();
    let reused_before = eng.shaper.ascii_segmented_reused_spans();
    let seg_mat_before = snapshot();
    let seg_actual = eng.shape_paragraph(
        &seg_edited, &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    assert_eq!(
        delta(seg_mat_before),
        KeyMaterializations::default(),
        "warmed segmented ASCII clean-edit hit must materialize 0 owned cache keys"
    );
    assert_eq!(eng.shaper.ascii_segmented_harf_calls() - calls_before, 0);
    assert_eq!(eng.shaper.ascii_segmented_reused_spans() - reused_before, 4);
    let seg_expected = ref_eng.shape_paragraph(
        &seg_edited, &ascii_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &static_col,
    );
    assert_shaped_bit_identical(&seg_expected, &seg_actual, "segmented ASCII");

    // 3. Mixed-script rune-font path with variable font, synthesis, variations, locale, features, RTL.
    let (var_col, var_inter) = make_variable_collection();
    let var_feats = [Feature::new(*b"kern", 1), Feature::new(*b"ss01", 1)];
    let var_axes = [Variation::new(*b"opsz", 18.0)];
    let mut mixed_span = SpanInput::plain(FamilyStack::from_slice(&[var_inter]), 16.0);
    mixed_span.weight = FontWeight::new(650.0);
    mixed_span.locale = Some(Language::parse("zh-Hans").expect("valid BCP-47 locale"));
    mixed_span.features = &var_feats;
    mixed_span.variations = &var_axes;
    mixed_span.letter_spacing = 0.5;

    let mixed_text = "Hello Привет Γειά שלום مرحبا Hello Привет Γειά שלום مرحبا";
    let mut var_eng = EngineScratch::new();
    let cold_shaped: Arc<ShapedParagraph> = var_eng.shape_paragraph(
        mixed_text, &mixed_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &var_col,
    );
    // Second pass settles Latin ascii_cache Cold(1..4) -> Ready/Ineligible before hit measurement.
    let _ = var_eng.shape_paragraph(
        mixed_text, &mixed_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &var_col,
    );
    assert!(cold_shaped.runs.len() >= 8, "expected multi-script itemized runs");
    assert!(
        !cold_shaped.normalized_coords.is_empty(),
        "variable font must emit non-empty normalized_coords"
    );
    assert!(
        cold_shaped.runs.iter().any(|r| r.bidi_level.is_rtl()),
        "mixed-script sample must include RTL runs"
    );

    let retained_before_mixed = var_eng.shaper.retained_bytes();
    let mixed_mat_before = snapshot();
    let warm_shaped = var_eng.shape_paragraph(
        mixed_text, &mixed_span, &[], &[], &[],
        BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &var_col,
    );
    assert_eq!(
        delta(mixed_mat_before),
        KeyMaterializations::default(),
        "warmed mixed-script variable-font hit must materialize 0 owned cache keys"
    );
    assert_eq!(
        var_eng.shaper.retained_bytes(),
        retained_before_mixed,
        "warmed mixed-script hit must keep retained_bytes bit-identical"
    );
    assert_shaped_bit_identical(&cold_shaped, &warm_shaped, "mixed-script variable-font");
}

#[test]
fn instance_key_normalizes_and_deduplicates_clamped_opsz_and_static_fonts() {
    let var_font = rune_font::FontRef::from_data(INTER_VAR).expect("InterVariable");
    let static_font = rune_font::FontRef::from_data(INTER_REG).expect("Inter-Regular");

    for opsz in [11.0_f32, 12.0, 13.0, 14.0] {
        assert!(
            NormalizedCoords::resolve(Some(&var_font), &[], &[Variation::new(*b"opsz", opsz)])
                .as_slice()
                .is_empty(),
            "clamped default opsz={opsz} must canonicalize to empty"
        );
    }
    let w600_11 = NormalizedCoords::resolve(
        Some(&var_font),
        &[(*b"wght", 600.0)],
        &[Variation::new(*b"opsz", 11.0)],
    );
    let w600_14 = NormalizedCoords::resolve(
        Some(&var_font),
        &[(*b"wght", 600.0)],
        &[Variation::new(*b"opsz", 14.0)],
    );
    let w600_18 = NormalizedCoords::resolve(
        Some(&var_font),
        &[(*b"wght", 600.0)],
        &[Variation::new(*b"opsz", 18.0)],
    );
    assert_eq!(w600_11.as_slice().len(), 2);
    assert_eq!(w600_11.as_slice(), w600_14.as_slice());
    assert_ne!(w600_14.as_slice(), w600_18.as_slice());

    let dup_last = NormalizedCoords::resolve(
        Some(&var_font),
        &[],
        &[Variation::new(*b"wght", 700.0), Variation::new(*b"wght", 500.0)],
    );
    let w500 =
        NormalizedCoords::resolve(Some(&var_font), &[], &[Variation::new(*b"wght", 500.0)]);
    let w500_synth = NormalizedCoords::resolve(Some(&var_font), &[(*b"wght", 500.0)], &[]);
    assert_eq!(dup_last.as_slice(), w500.as_slice());
    assert_eq!(w500_synth.as_slice(), w500.as_slice());

    let vars_override = NormalizedCoords::resolve(
        Some(&var_font),
        &[(*b"wght", 500.0)],
        &[Variation::new(*b"wght", 700.0)],
    );
    let w700 =
        NormalizedCoords::resolve(Some(&var_font), &[], &[Variation::new(*b"wght", 700.0)]);
    assert_eq!(vars_override.as_slice(), w700.as_slice());

    let reordered = NormalizedCoords::resolve(
        Some(&var_font),
        &[],
        &[Variation::new(*b"opsz", 18.0), Variation::new(*b"wght", 600.0)],
    );
    assert_eq!(reordered.as_slice(), w600_18.as_slice());

    assert!(
        NormalizedCoords::resolve(
            Some(&var_font),
            &[],
            &[Variation::new(*b"xxxx", 42.0), Variation::new(*b"opsz", 12.0)],
        )
        .as_slice()
        .is_empty()
    );
    assert!(
        NormalizedCoords::resolve(
            Some(&var_font),
            &[],
            &[Variation::new(*b"wght", f32::NAN), Variation::new(*b"opsz", f32::INFINITY)],
        )
        .as_slice()
        .is_empty()
    );
    for (tag, val) in [(*b"opsz", 11.0_f32), (*b"opsz", 24.0), (*b"wght", 700.0)] {
        assert!(
            NormalizedCoords::resolve(Some(&static_font), &[], &[Variation::new(tag, val)])
                .as_slice()
                .is_empty()
        );
    }

    let (var_col, var_inter) = make_variable_collection();
    let mut eng = EngineScratch::new();
    let mut ref_eng = EngineScratch::new();
    ref_eng.shaper.ascii_fast_path = false;
    for size in [11.0_f32, 12.0, 13.0, 14.0] {
        let vars = [Variation::new(*b"opsz", size)];
        let mut span = SpanInput::plain(FamilyStack::from_slice(&[var_inter]), size);
        span.weight = FontWeight::new(600.0);
        span.variations = &vars;
        let got = eng.shape_paragraph(
            CLEAN_GAP, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
            LineBreakConfig::default(), true, &var_col,
        );
        let exp = ref_eng.shape_paragraph(
            CLEAN_GAP, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
            LineBreakConfig::default(), true, &var_col,
        );
        assert_shaped_bit_identical(&exp, &got, &format!("InterVariable size={size}"));
    }
    assert_eq!(eng.shaper.instance_cache.entries.len(), 1);
    assert_eq!(eng.shaper.plan_cache.entries.len(), 1);
    assert_eq!(eng.shaper.ascii_cache.entries.len(), 1);
    assert_eq!(eng.shaper.ascii_hits, 4);

    let vars_18 = [Variation::new(*b"opsz", 18.0)];
    let mut span_18 = SpanInput::plain(FamilyStack::from_slice(&[var_inter]), 18.0);
    span_18.weight = FontWeight::new(600.0);
    span_18.variations = &vars_18;
    let _ = eng.shape_paragraph(
        CLEAN_GAP, &span_18, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
        LineBreakConfig::default(), true, &var_col,
    );
    assert_eq!(eng.shaper.instance_cache.entries.len(), 2);
    assert_eq!(eng.shaper.plan_cache.entries.len(), 1);
    assert_eq!(eng.shaper.ascii_cache.entries.len(), 2);
    assert_eq!(eng.shaper.ascii_hits, 5);

    let (static_col, static_inter) = make_static_collection();
    let mut s_eng = EngineScratch::new();
    for size in [11.0_f32, 12.0, 13.0, 14.0, 24.0] {
        let vars = [Variation::new(*b"opsz", size)];
        let mut span = SpanInput::plain(FamilyStack::from_slice(&[static_inter]), size);
        span.variations = &vars;
        let _ = s_eng.shape_paragraph(
            CLEAN_GAP, &span, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(),
            LineBreakConfig::default(), true, &static_col,
        );
    }
    assert_eq!(s_eng.shaper.instance_cache.entries.len(), 1);
    assert_eq!(s_eng.shaper.plan_cache.entries.len(), 1);
    assert_eq!(s_eng.shaper.ascii_cache.entries.len(), 1);
    assert_eq!(s_eng.shaper.ascii_hits, 5);
}

#[test]
fn shaper_retained_bytes_gauge_exact_and_skips_walk_when_clean() {
    fn mk(blob_id: u64, coords: &[rune_font::F2Dot14]) -> MetricsKeyRef<'_> {
        MetricsKeyRef { blob_id, index: 0, size_bits: 14.0_f32.to_bits(), coords }
    }

    let (col, inter) = make_static_collection();
    let mut eng = EngineScratch::new();
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    for sample in [
        CLEAN_GAP,
        "Claude Opus",
        "Claude Sonnet",
        "Claude Haiku",
        "Draft prompt",
        "Run checks",
        "Open file",
    ] {
        let _ = eng.shape_paragraph(
            sample,
            &span,
            &[],
            &[],
            &[],
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            true,
            &col,
        );
        assert_eq!(eng.shaper.last_reported_bytes, eng.shaper.retained_bytes());
    }
    let ready_table = eng
        .shaper
        .ascii_cache
        .entries
        .iter()
        .find_map(|(_, v, _)| match v {
            super::AsciiTableState::Ready(t, _) => Some(Arc::clone(t)),
            super::AsciiTableState::Cold(_) | super::AsciiTableState::Ineligible => None,
        })
        .expect("CLEAN_GAP under Inter-Regular must build a Ready AsciiShapeTable");

    let _ = take_lru_retained_walks();
    let epoch_before = exact_masks_epoch();
    for label in ["Alpha label", "Beta label", "Gamma label", "Delta label", "Epsilon"] {
        let _ = eng.shape_paragraph(
            label,
            &span,
            &[],
            &[],
            &[],
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            true,
            &col,
        );
    }
    let epoch_delta = exact_masks_epoch().wrapping_sub(epoch_before);
    assert!(
        take_lru_retained_walks() <= epoch_delta,
        "steady-state cold shapes must not walk SmallLru tables",
    );
    assert_eq!(eng.shaper.last_reported_bytes, eng.shaper.retained_bytes());
    assert!(super::total_retained_bytes() >= eng.shaper.retained_bytes());

    let before_scratch = eng.shaper.retained_bytes();
    let epoch_scratch = exact_masks_epoch();
    eng.shaper.features_scratch.reserve(64);
    eng.shaper.sync_retained_bytes();
    assert!(
        take_lru_retained_walks() <= exact_masks_epoch().wrapping_sub(epoch_scratch),
        "scratch growth must not walk SmallLru tables",
    );
    assert!(eng.shaper.retained_bytes() > before_scratch);
    assert_eq!(eng.shaper.last_reported_bytes, eng.shaper.retained_bytes());

    // Exercise insert, hit, failed try_get_or_insert_with, full-LRU evict (grow/shrink),
    // in-place replace, lazy exact_masks epoch bump, and clear_caches on bounded tables.
    let mut shaper = super::Shaper::new();
    shaper.metrics_cache = SmallLru::new(2);
    shaper.ascii_cache = SmallLru::new(2);
    shaper.sync_retained_bytes();
    assert_eq!(shaper.last_reported_bytes, 0);
    assert_eq!(shaper.retained_bytes(), 0);
    let _ = take_lru_retained_walks();

    let c0: [rune_font::F2Dot14; 0] = [];
    let c16 = [coord(100); 16];
    let c64 = [coord(200); 64];
    let fm = (crate::engine::FontMetrics::fallback(14.0), 1000.0);

    let (_, ins1) = shaper.metrics_cache.get_or_insert_with(mk(1, &c0), || fm);
    let (_, ins2) = shaper.metrics_cache.get_or_insert_with(mk(2, &c16), || fm);
    assert!(ins1 && ins2);
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    let (_, ins_hit) = shaper.metrics_cache.get_or_insert_with(mk(1, &c0), || fm);
    assert!(!ins_hit);
    assert!(shaper.metrics_cache.get_mut(mk(2, &c16)).is_some());
    let err: Result<_, ()> =
        shaper.metrics_cache.try_get_or_insert_with(mk(9, &c64), || Err(()));
    assert!(err.is_err());
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 0);
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    let before_evict_grow = shaper.retained_bytes();
    let (_, ins3) = shaper.metrics_cache.get_or_insert_with(mk(3, &c64), || fm);
    assert!(ins3);
    assert_eq!(shaper.metrics_cache.entries.len(), 2);
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert!(shaper.retained_bytes() > before_evict_grow);
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    let before_evict_shrink = shaper.retained_bytes();
    let (_, ins4) = shaper.metrics_cache.get_or_insert_with(mk(4, &c0), || fm);
    assert!(ins4);
    assert_eq!(shaper.metrics_cache.entries.len(), 2);
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert!(shaper.retained_bytes() < before_evict_shrink);
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    let pk = PlanKeyRef {
        instance: InstanceKeyRef { blob_id: 7, index: 0, coords: &c0 },
        dir: 0,
        script: *b"Latn",
        lang: Some("en"),
        features: &[],
    };
    shaper.ascii_cache.insert(pk, super::AsciiTableState::Cold(1));
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    let cold_bytes = shaper.retained_bytes();
    assert_eq!(shaper.last_reported_bytes, cold_bytes);

    shaper.ascii_cache.insert(pk, super::AsciiTableState::Ready(Arc::clone(&ready_table), None));
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert_eq!(shaper.retained_bytes(), cold_bytes + ready_table.heap_bytes());
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    shaper.ascii_cache.insert(pk, super::AsciiTableState::Ineligible);
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert_eq!(shaper.retained_bytes(), cold_bytes);
    assert_eq!(shaper.last_reported_bytes, cold_bytes);

    shaper.exact_masks_epoch = shaper.exact_masks_epoch.wrapping_sub(1);
    shaper.sync_retained_bytes();
    assert_eq!(take_lru_retained_walks(), 1);
    assert_eq!(shaper.last_reported_bytes, shaper.retained_bytes());

    shaper.clear_caches();
    assert_eq!(take_lru_retained_walks(), 1);
    assert_eq!(shaper.retained_bytes(), 0);
    assert_eq!(shaper.last_reported_bytes, 0);

    shaper.clear_caches();
    assert_eq!(take_lru_retained_walks(), 0);
    assert_eq!(shaper.last_reported_bytes, 0);
}

#[test]
fn shaped_paragraph_keeps_rare_none_on_plain_ascii_and_tracks_heap_bytes() {
    use crate::engine::shaped::ShapedParagraphBuilder;
    use crate::engine::{BidiLevel, ShapedRare};

    assert!(std::mem::size_of::<ShapedParagraph>() <= 352);
    let empty = ShapedParagraph::empty();
    assert!(empty.rare.is_none());
    assert_eq!(empty.heap_bytes(), std::mem::size_of::<ShapedParagraph>());

    let (col, inter) = make_static_collection();
    let mut eng = EngineScratch::new();
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let plain = eng.shape_paragraph(
        "Claude Opus",
        &span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
    );
    assert!(plain.rare.is_none(), "static plain ASCII label must leave rare as None");

    let (var_col, var_inter) = make_variable_collection();
    let var_axes = [Variation::new(*b"opsz", 18.0)];
    let mut var_span = SpanInput::plain(FamilyStack::from_slice(&[var_inter]), 16.0);
    var_span.weight = FontWeight::new(650.0);
    var_span.variations = &var_axes;
    let var_plain = eng.shape_paragraph(
        "Claude Opus",
        &var_span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &var_col,
    );
    assert!(
        !var_plain.normalized_coords.is_empty(),
        "variable font label must emit non-empty normalized_coords",
    );
    assert!(var_plain.rare.is_none(), "variable-font plain ASCII label must leave rare as None");

    let mut b_l1 = ShapedParagraphBuilder::new(0, BidiLevel::new(0), true);
    b_l1.l1_resettable_clusters.push(0);
    let l1_only = b_l1.finish(&[]);
    assert!(l1_only.rare.is_none(), "l1_resettable_clusters alone stays inline without ShapedRare");
    assert_eq!(l1_only.l1_resettable_clusters(), &[0]);

    let mut b = ShapedParagraphBuilder::new(0, BidiLevel::new(0), true);
    b.l1_resettable_clusters.reserve_exact(4);
    b.l1_resettable_clusters.push(0);
    b.ligature_advances.reserve_exact(2);
    b.ligature_advances.push((0, 12.5));
    let rare_shaped = b.finish(&[]);
    let rare_ref = rare_shaped.rare.as_deref().expect("non-empty rare tables must allocate Box");
    let rare_ptr = std::ptr::from_ref(rare_ref);
    let l1_cap = rare_shaped.l1_resettable_clusters.capacity();
    let expected_extra_bytes = std::mem::size_of::<ShapedRare>()
        + l1_cap * std::mem::size_of::<u32>()
        + rare_ref.ligature_advances.capacity() * std::mem::size_of::<(u32, f32)>();
    assert_eq!(rare_shaped.heap_bytes(), std::mem::size_of::<ShapedParagraph>() + expected_extra_bytes);
    assert_eq!(rare_shaped.l1_resettable_clusters(), &[0]);
    assert_eq!(rare_shaped.ligature_advances(), &[(0, 12.5)]);
    let arc_ptr = Arc::as_ptr(&rare_shaped);

    let (mut b2, rec_arc, rec_boxes, rec_items) =
        ShapedParagraphBuilder::from_recycled(0, BidiLevel::new(0), true, Some(rare_shaped));
    assert_eq!(b2.l1_resettable_clusters.capacity(), l1_cap);
    b2.l1_resettable_clusters.push(1);
    b2.ligature_advances.push((1, 8.0));
    let mut reused_rare =
        b2.finish_with_graphemes_into("", &[], &[], rec_arc, rec_boxes, rec_items);
    assert_eq!(Arc::as_ptr(&reused_rare), arc_ptr);
    let reused_ref = reused_rare.rare.as_deref().expect("rare -> rare recycle must stay Some");
    assert_eq!(std::ptr::from_ref(reused_ref), rare_ptr);
    assert_eq!(reused_rare.l1_resettable_clusters(), &[1]);
    assert_eq!(reused_rare.ligature_advances(), &[(1, 8.0)]);

    let bytes_before_clear = reused_rare.heap_bytes();
    Arc::get_mut(&mut reused_rare).expect("unique Arc").clear();
    assert!(reused_rare.l1_resettable_clusters().is_empty());
    assert_eq!(reused_rare.heap_bytes(), bytes_before_clear);

    let (b3, rec_arc3, rec_boxes3, rec_items3) =
        ShapedParagraphBuilder::from_recycled(0, BidiLevel::new(0), true, Some(reused_rare));
    let reused_plain =
        b3.finish_with_graphemes_into("", &[], &[], rec_arc3, rec_boxes3, rec_items3);
    assert_eq!(Arc::as_ptr(&reused_plain), arc_ptr);
    assert!(reused_plain.rare.is_none());
    assert_eq!(
        reused_plain.heap_bytes(),
        std::mem::size_of::<ShapedParagraph>() + l1_cap * std::mem::size_of::<u32>(),
    );
}

#[test]
fn ascii_hot_cache_touch_eviction_and_capture_bypass() {
    let mut lru: SmallLru<DataKey, u32> = SmallLru::new(2);
    let k = |id| DataKey { blob_id: id, index: 0 };
    assert!(!lru.insert(k(1), 10));
    assert!(!lru.insert(k(2), 20));
    lru.touch(0); // keeps k(1) newer than k(2)
    assert!(lru.insert(k(3), 30)); // evicts k(2)
    assert_eq!(lru.ordered_entries(), vec![(k(3), 30), (k(1), 10)]);
    assert!(lru.insert(k(1), 11)); // in-place overwrite signals invalidation

    let mut hot = AsciiHotCache::default();
    let hk = |sz: u32| AsciiHotKeyRef::try_new(1, 0, sz, false, &[], &[], &[]).unwrap();
    for i in 0..ASCII_HOT_SLOTS as u32 { hot.insert(&hk(i), 0, i as usize); }
    assert_eq!(hot.get(&hk(0)), Some((0, 0))); // promote oldest
    hot.insert(&hk(99), 0, 99); // evicts hk(1)
    assert_eq!(hot.len(), ASCII_HOT_SLOTS);
    assert!(hot.get(&hk(1)).is_none() && hot.get(&hk(0)) == Some((0, 0)));

    let (col, inter) = make_static_collection();
    let span_a = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut span_ls = span_a.clone();
    span_ls.letter_spacing = 1.0;
    let mut eng = EngineScratch::new();
    let mut ref_eng = EngineScratch::new();
    ref_eng.shaper.ascii_fast_path = false;
    let shape = |e: &mut EngineScratch, s: &SpanInput<'_>, t: &str| {
        e.shape_paragraph(t, s, &[], &[], &[], BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), true, &col)
    };
    let _ = shape(&mut eng, &span_a, CLEAN_GAP);
    // Building span_ls overwrites its Cold slot in place, clearing span_a from ascii_hot.
    let _ = shape(&mut eng, &span_ls, CLEAN_GAP);
    assert_eq!(eng.shaper.ascii_hot.len(), 1);
    let _ = shape(&mut eng, &span_a, "Warm a");
    assert_eq!(eng.shaper.ascii_hot.len(), 2);
    assert!(eng.shaper.take_last_ascii_table().is_none());

    // Armed capture stays on ascii_hot while refreshing both last_ascii_table and last_features.
    eng.shaper.clear_last_ascii_table();
    let _ = shape(&mut eng, &span_a, "Hello world");
    assert!(eng.shaper.take_last_ascii_table().is_some());
    assert!(eng.shaper.last_features().is_empty());
    eng.shaper.clear_last_ascii_table();
    let _ = shape(&mut eng, &span_ls, "Hello world");
    assert!(eng.shaper.take_last_ascii_table().is_some());
    assert_eq!(eng.shaper.last_features().len(), 4);
    let _ = shape(&mut eng, &span_a, "Unarmed hit");
    assert!(eng.shaper.take_last_ascii_table().is_none());

    // Overflowing metrics_cache evicts 14pt's slot, clears ascii_hot, and stays bit-identical.
    for i in 0..super::METRICS_CACHE_CAP {
        let s = SpanInput::plain(FamilyStack::from_slice(&[inter]), 20.0 + i as f32 * 0.25);
        let _ = shape(&mut eng, &s, "Hi");
    }
    let got = shape(&mut eng, &span_a, "Amber lantern");
    let exp = shape(&mut ref_eng, &span_a, "Amber lantern");
    assert_shaped_bit_identical(&exp, &got, "post metrics_cache eviction");
    eng.shaper.clear_caches();
    assert_eq!(eng.shaper.ascii_hot.len(), 0);
    assert_eq!(eng.shaper.retained_bytes(), 0);
}
