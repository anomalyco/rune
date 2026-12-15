//! The hinting instance a face's glyphs share at one size.

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

fn font() -> skrifa::FontRef<'static> {
    skrifa::FontRef::new(INTER).unwrap()
}

fn glyph(ch: char) -> u16 {
    use skrifa::MetadataProvider;
    font().charmap().map(ch).unwrap().to_u32() as u16
}

fn made() -> usize {
    HINTERS_MADE.get()
}

#[test]
fn a_faces_glyphs_at_one_size_share_one_hinting_instance() {
    let f = font();
    let before = made();
    for ch in "Lightsof".chars() {
        assert!(skrifa_hinted(&f, 1, 0, &[], glyph(ch), 13.0, HintKind::Vertical).is_some(), "{ch}");
    }
    assert_eq!(made() - before, 1, "eight glyphs, one instance");
    // Another size, another font and the other hinting modes each take their own.
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 14.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 2, 0, &[], glyph('L'), 13.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::Auto).unwrap();
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::TrueType).unwrap();
    assert_eq!(made() - before, 5);
    skrifa_hinted(&f, 1, 0, &[], glyph('i'), 13.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, 5, "the first one is still kept");
}

#[test]
fn a_kept_hinting_instance_draws_what_a_new_one_draws() {
    let f = font();
    // A new thread has kept nothing: each of its outlines comes from an instance made for it.
    let fresh = |ch: char| std::thread::spawn(move || skrifa_hinted(&font(), 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap()).join().unwrap();
    for ch in ['g', 'L', 'g', 'o', 'L'] {
        let kept = skrifa_hinted(&f, 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap();
        assert_eq!(format!("{kept:?}"), format!("{:?}", fresh(ch)), "{ch}");
    }
}

#[test]
fn the_stalest_hinting_instance_goes_when_one_more_than_the_thread_keeps_is_made() {
    let f = font();
    let before = made();
    for size in 0..HINTERS_KEPT {
        skrifa_hinted(&f, 4, 0, &[], glyph('a'), 10.0 + size as f32, HintKind::Vertical).unwrap();
    }
    // The first is used again, so the second is now the stalest.
    skrifa_hinted(&f, 4, 0, &[], glyph('b'), 10.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 40.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1);
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 10.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1, "the one used last stayed");
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 11.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 2, "the stalest went");
}

#[test]
fn trim_thread_scratch_shrinks_fill_scratch_and_clears_hinters_and_ink_on_idle() {
    fill::inflate_scratch_for_test(4096);
    assert!(
        fill::scratch_capacities_for_test().iter().all(|&c| c >= 4096),
        "inflated scratch capacities must exceed soft trim floors",
    );
    let f = font();
    assert!(skrifa_hinted(&f, 9001, 0, &[], glyph('a'), 15.0, HintKind::Vertical).is_some());
    assert!(hinters_len_for_test() > 0);
    assert!(crate::ink("A", crate::TextStyle::new(14.0, 400.0)).is_some());
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    // Soft trim shrinks all 11 fill scratch vecs to small working floors while keeping hot hinters and ink cache.
    trim_thread_scratch(false);
    let soft_floors = [64, 64, 128, 128, 64, 128, 128, 64, 128, 32, 128];
    for (cap, floor) in fill::scratch_capacities_for_test().into_iter().zip(soft_floors) {
        assert!(cap <= floor, "soft trim must shrink fill scratch cap {cap} <= {floor}");
    }
    assert!(hinters_len_for_test() > 0, "soft trim keeps warm hinting instances");
    assert!(crate::measure::ink::cache_len_for_test() > 0, "soft trim keeps warm ink cache");

    // Idle rest drops all 11 fill scratch vecs, hinting instances, and ink cache entries.
    trim_thread_scratch(true);
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);

    // End-to-end: `TextSystem::rest()` invokes `trim_thread_scratch(true)`.
    fill::inflate_scratch_for_test(2048);
    assert!(skrifa_hinted(&f, 9002, 0, &[], glyph('b'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("B", crate::TextStyle::new(14.0, 400.0)).is_some());
    let mut ts = crate::TextSystem::default();
    ts.rest();
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);
}
#[test]
fn release_hidden_clears_thread_scratch_and_feature_cache() {
    fill::inflate_scratch_for_test(2048);
    let f = font();
    assert!(skrifa_hinted(&f, 9003, 0, &[], glyph('c'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("C", crate::TextStyle::new(14.0, 400.0)).is_some());

    let mut ts = crate::TextSystem::default();
    let style = crate::TextStyle { features: "'tnum' 1", ..crate::TextStyle::new(14.0, 400.0) };
    let _ = ts.layout_rich("1234", &[], style, 1.0, None);
    assert_eq!(ts.feature_cache.len(), 1);
    assert!(hinters_len_for_test() > 0);
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    ts.release_hidden();
    assert_eq!(ts.feature_cache.len(), 0, "release_hidden must clear feature_cache");
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11], "release_hidden must shrink fill scratch");
    assert_eq!(hinters_len_for_test(), 0, "release_hidden must clear HINTERS");
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0, "release_hidden must clear ink cache");
}

#[test]
fn web_hinting_options_uses_interpreter_only_for_hinted_truetype_and_never_autohints() {
    use skrifa::outline::{Engine, OutlineGlyphFormat, SmoothMode, Target};

    let tt = web_hinting_options(HintKind::TrueType, Some(OutlineGlyphFormat::Glyf), true)
        .expect("hinted TrueType uses Interpreter on browser wasm32");
    assert!(matches!(tt.engine, Engine::Interpreter));
    assert_eq!(
        tt.target,
        Target::Smooth {
            mode: SmoothMode::Lcd,
            symmetric_rendering: true,
            preserve_linear_metrics: true,
        }
    );

    let vert = web_hinting_options(HintKind::Vertical, Some(OutlineGlyphFormat::Glyf), true)
        .expect("vertical TrueType uses Interpreter on browser wasm32");
    assert!(matches!(vert.engine, Engine::Interpreter));
    assert_eq!(
        vert.target,
        Target::Smooth {
            mode: SmoothMode::Normal,
            symmetric_rendering: true,
            preserve_linear_metrics: true,
        }
    );

    assert!(
        web_hinting_options(HintKind::Auto, Some(OutlineGlyphFormat::Glyf), true).is_none(),
        "HintKind::Auto falls back to unhinted outlines on browser wasm32"
    );
    assert!(
        web_hinting_options(HintKind::TrueType, Some(OutlineGlyphFormat::Glyf), false).is_none(),
        "unhinted TrueType (no fpgm/prep) falls back to unhinted outlines on browser wasm32"
    );
    for fmt in [Some(OutlineGlyphFormat::Cff), Some(OutlineGlyphFormat::Cff2), None] {
        for kind in [HintKind::TrueType, HintKind::Vertical, HintKind::Auto] {
            assert!(
                web_hinting_options(kind, fmt, true).is_none(),
                "CFF/CFF2/missing outlines fall back to unhinted outlines on browser wasm32"
            );
        }
    }
}

#[test]
fn manifest_gates_skrifa_autohint_shaping_behind_opt_in_feature() {
    let root_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
        .expect("read workspace Cargo.toml");
    assert!(
        root_manifest.contains(r#"skrifa = { version = "0.44", default-features = false, features = ["std"] }"#),
        "workspace skrifa must disable default features so autohint_shaping stays opt-in"
    );
    let text_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-text/Cargo.toml");
    let features_section = text_manifest
        .split("[features]")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("rune-text [features] table");
    assert!(
        features_section.contains(r#"autohint-shaping = ["skrifa/autohint_shaping"]"#),
        "rune-text must expose opt-in autohint-shaping feature forwarding skrifa/autohint_shaping"
    );
    let default_line = features_section
        .lines()
        .find(|line| line.trim_start().starts_with("default ="))
        .expect("rune-text default feature list");
    assert!(
        !default_line.contains("autohint-shaping"),
        "rune-text default features must not enable autohint-shaping"
    );
    let deps_and_targets = text_manifest
        .split("[dependencies]")
        .nth(1)
        .expect("rune-text dependencies sections");
    assert!(
        !deps_and_targets.contains("autohint_shaping"),
        "rune-text must not unconditionally enable skrifa/autohint_shaping in any target dependency table"
    );
}

#[test]
fn build_into_with_scratch_matches_reference_zero_ulp_across_inter_and_post_close_edges() {
    let f = font();
    let upem = f.head().unwrap().units_per_em();
    let num_glyphs = f.maxp().unwrap().num_glyphs();
    assert!(num_glyphs > 100, "embedded Inter-Regular.ttf must expose full glyph set");

    let modes = [
        (Hinting::None, 0u8),
        (Hinting::TrueType(15.0), 0u8),
        (Hinting::Auto(15.0), 0u8),
        (Hinting::Vertical(15.0), 0u8),
        (Hinting::None, 12u8),
    ];

    let mut build_scratch = build::BuildScratch::new();
    let mut commands = Vec::new();
    let mut location = Vec::new();
    let mut scratch_texels = Vec::new();
    let mut into_texels = Vec::new();

    for (mode_idx, (hinting, skew)) in modes.into_iter().enumerate() {
        let lean = if skew == 0 { 0.0 } else { (skew as f64).to_radians().tan() };
        let mut ref_store = OutlineStore::default();
        let mut scratch_store = OutlineStore::default();
        let mut non_empty = 0usize;

        for gid in 0..num_glyphs {
            if ref_store.remaining_texels() < 8192 {
                assert_eq!(scratch_store.used_texels(), ref_store.used_texels());
                ref_store = OutlineStore::default();
                scratch_store = OutlineStore::default();
            }
            let unit = extract_commands_into(&f, 7855, 0, &[], gid, upem, hinting, &mut commands, &mut location);
            let ref_built = unit.and_then(|u| {
                let mut b = build::build(commands.iter().copied(), u, lean)?;
                b.upem = upem as f32;
                Some(b)
            });
            let scratch_bbox = unit.and_then(|u| {
                build::build_into_with_scratch(commands.iter().copied(), u, lean, &mut build_scratch, &mut scratch_texels)
            });
            match (&ref_built, scratch_bbox) {
                (Some(rb), Some(sb)) => {
                    non_empty += 1;
                    assert_eq!(sb.map(f32::to_bits), rb.bbox.map(f32::to_bits), "bbox mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(scratch_texels, rb.texels, "texels mismatch mode={mode_idx} gid={gid}");
                }
                (None, None) => {}
                _ => panic!("presence mismatch mode={mode_idx} gid={gid}"),
            }

            let key = Key { font: 7855, index: 0, glyph: u32::from(gid), coords: 0, skew, hinted: hinting.key() };
            let ref_found = ref_store.glyph(key, || ref_built.clone());
            let mut misses = 0usize;
            let scratch_found = extract_into_store(&mut scratch_store, key, &f, 7855, 0, &[], gid, skew, hinting, || {
                misses += 1;
            });
            assert_eq!(misses, 1, "first lookup must miss mode={mode_idx} gid={gid}");
            match (ref_found, scratch_found) {
                (Found::Outline(rg), Found::Outline(sg)) => {
                    assert_eq!(sg.record, rg.record, "record mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(sg.bbox.map(f32::to_bits), rg.bbox.map(f32::to_bits), "store bbox mismatch mode={mode_idx} gid={gid}");
                    assert_eq!(sg.upem.to_bits(), rg.upem.to_bits(), "upem mismatch mode={mode_idx} gid={gid}");
                }
                (Found::Empty, Found::Empty) => {}
                _ => panic!("store Found mismatch mode={mode_idx} gid={gid}"),
            }
        }
        assert!(non_empty > 100, "mode={mode_idx} must exercise non-empty glyphs");
        assert_eq!(scratch_store.used_texels(), ref_store.used_texels(), "store texel stream mismatch mode={mode_idx}");

        for ch in "AgMWQ@&08il1%(){}[]?!#+-*/=<> ".chars() {
            let gid = glyph(ch);
            let unit = extract_commands_into(&f, 7855, 0, &[], gid, upem, hinting, &mut commands, &mut location);
            let ref_built = unit.and_then(|u| {
                let mut b = build::build(commands.iter().copied(), u, lean)?;
                b.upem = upem as f32;
                Some(b)
            });
            let via_extract = extract(&f, 7855, 0, &[], gid, skew, hinting);
            let via_into = extract_into(&f, 7855, 0, &[], gid, skew, hinting, &mut into_texels);
            match (ref_built, via_extract, via_into) {
                (Some(rb), Some(eb), Some(meta)) => {
                    assert_eq!(eb.bbox.map(f32::to_bits), rb.bbox.map(f32::to_bits));
                    assert_eq!(eb.upem.to_bits(), rb.upem.to_bits());
                    assert_eq!(eb.texels, rb.texels);
                    assert_eq!(meta.bbox.map(f32::to_bits), rb.bbox.map(f32::to_bits));
                    assert_eq!(meta.upem.to_bits(), rb.upem.to_bits());
                    assert_eq!(into_texels, rb.texels);
                }
                (None, None, None) => {}
                _ => panic!("extract/extract_into presence mismatch mode={mode_idx} ch={ch:?}"),
            }
        }
    }

    // Synthetic post-Close trailing segment & CW winding reversal parity cases.
    let edge_cases: [&[zeno::Command]; 3] = [
        // Leading LineTo before MoveTo + LineTo/QuadTo/CurveTo after Close without a new MoveTo.
        &[
            zeno::Command::LineTo([5.0, 5.0].into()),
            zeno::Command::MoveTo([0.0, 0.0].into()),
            zeno::Command::LineTo([100.0, 0.0].into()),
            zeno::Command::LineTo([100.0, 80.0].into()),
            zeno::Command::Close,
            zeno::Command::LineTo([40.0, 120.0].into()),
            zeno::Command::QuadTo([20.0, 140.0].into(), [10.0, 90.0].into()),
            zeno::Command::CurveTo([0.0, 60.0].into(), [5.0, 20.0].into(), [0.0, 0.0].into()),
        ],
        // MoveTo immediately followed by Close, then trailing segments (empty-before-close parity).
        &[
            zeno::Command::MoveTo([10.0, 10.0].into()),
            zeno::Command::Close,
            zeno::Command::LineTo([90.0, 10.0].into()),
            zeno::Command::LineTo([50.0, 110.0].into()),
        ],
        // Clockwise negative-area multi-contour triggering in-place per-contour reversal.
        &[
            zeno::Command::MoveTo([0.0, 0.0].into()),
            zeno::Command::LineTo([0.0, 200.0].into()),
            zeno::Command::LineTo([200.0, 200.0].into()),
            zeno::Command::LineTo([200.0, 0.0].into()),
            zeno::Command::Close,
            zeno::Command::MoveTo([50.0, 50.0].into()),
            zeno::Command::LineTo([150.0, 50.0].into()),
            zeno::Command::LineTo([150.0, 150.0].into()),
            zeno::Command::LineTo([50.0, 150.0].into()),
            zeno::Command::Close,
        ],
    ];
    for (idx, cmds) in edge_cases.into_iter().enumerate() {
        let rb = build::build(cmds.iter().copied(), 1.0, 0.15).expect("non-empty synthetic edge case");
        let sb = build::build_into_with_scratch(cmds.iter().copied(), 1.0, 0.15, &mut build_scratch, &mut scratch_texels)
            .expect("scratch synthetic edge case");
        assert_eq!(sb.map(f32::to_bits), rb.bbox.map(f32::to_bits), "edge bbox mismatch idx={idx}");
        assert_eq!(scratch_texels, rb.texels, "edge texels mismatch idx={idx}");
    }
}

#[test]
fn extract_into_store_cache_hits_skip_on_miss_and_never_touch_scratch() {
    let f = font();
    let mut store = OutlineStore::default();
    let gid_g = glyph('g');
    let gid_space = glyph(' ');
    let key_g = Key { font: 78551, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    let key_space = Key { font: 78551, index: 0, glyph: u32::from(gid_space), coords: 0, skew: 0, hinted: 0 };

    trim_thread_scratch(true);
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]));

    let mut misses = 0usize;
    let Found::Outline(g1) = extract_into_store(&mut store, key_g, &f, 78551, 0, &[], gid_g, 0, Hinting::None, || {
        misses += 1;
    }) else {
        panic!("expected outlined glyph for 'g'");
    };
    assert!(matches!(
        extract_into_store(&mut store, key_space, &f, 78551, 0, &[], gid_space, 0, Hinting::None, || {
            misses += 1;
        }),
        Found::Empty
    ));
    assert_eq!(misses, 2);

    // Clear thread-local scratch completely, then re-query both cached entries.
    trim_thread_scratch(true);
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]));
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0));

    let Found::Outline(g2) = extract_into_store(&mut store, key_g, &f, 78551, 0, &[], gid_g, 0, Hinting::None, || {
        misses += 1;
    }) else {
        panic!("expected cached outlined glyph for 'g'");
    };
    assert!(matches!(
        extract_into_store(&mut store, key_space, &f, 78551, 0, &[], gid_space, 0, Hinting::None, || {
            misses += 1;
        }),
        Found::Empty
    ));
    assert_eq!(misses, 2, "outlined and empty cache hits must never invoke on_miss");
    assert_eq!(g2.record, g1.record);
    assert_eq!(g2.bbox.map(f32::to_bits), g1.bbox.map(f32::to_bits));
    assert_eq!(g2.upem.to_bits(), g1.upem.to_bits());
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]), "cache hits must not touch EXTRACT_SCRATCH");
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0), "cache hits must leave EXTRACT_SCRATCH gauge at 0");
}

#[test]
fn extract_scratch_enforces_outlier_caps_soft_trim_and_rest_zeroes_gauge() {
    let f = font();
    let gid_g = glyph('g');
    let mut store = OutlineStore::default();

    // 1. Inflate beyond the 32 KiB commands/texels and 64 KiB build outlier caps.
    inflate_extract_scratch_for_test(2048, 8, 4096, 2048, 64, 64);
    let (heap_before, build_before, gauge_before) = extract_scratch_bytes_for_test();
    assert!(build_before > EXTRACT_BUILD_MAX_BYTES, "inflated build scratch must exceed 64 KiB cap");
    assert_eq!(gauge_before, heap_before, "lease must mirror scratch heap bytes");

    let key1 = Key { font: 78552, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    assert!(matches!(
        extract_into_store(&mut store, key1, &f, 78552, 0, &[], gid_g, 0, Hinting::None, || ()),
        Found::Outline(_)
    ));
    assert_eq!(extract_scratch_lens_for_test(), ([0; 3], [0; 5]), "finish_call must clear active scratch vecs");
    let ([cmd_cap, _, texel_cap], _) = extract_scratch_caps_for_test();
    let (heap_after, build_after, gauge_after) = extract_scratch_bytes_for_test();
    assert!(cmd_cap * std::mem::size_of::<zeno::Command>() <= EXTRACT_COMMANDS_MAX_BYTES);
    assert!(texel_cap * std::mem::size_of::<[u32; 4]>() <= EXTRACT_TEXELS_MAX_BYTES);
    assert!(build_after <= EXTRACT_BUILD_MAX_BYTES);
    assert_eq!(gauge_after, heap_after, "post-cap lease must match trimmed heap bytes");

    // 2. Soft trim shrinks above-floor working capacities while keeping small scratch warm.
    inflate_extract_scratch_for_test(700, 48, 1200, 600, 32, 96);
    trim_thread_scratch(false);
    let ([cmd_soft, loc_soft, texel_soft], [q_soft, cr_soft, el_soft, p_soft, bk_soft, bk_inner_soft]) =
        extract_scratch_caps_for_test();
    assert!(cmd_soft <= 256);
    assert!(loc_soft <= 16);
    assert!(texel_soft <= 512);
    assert!(q_soft <= 128 && cr_soft <= 16 && el_soft <= 256 && p_soft <= 128 && bk_soft <= 16);
    assert!(bk_inner_soft <= 16 * 32);
    let (heap_soft, _, gauge_soft) = extract_scratch_bytes_for_test();
    assert_eq!(gauge_soft, heap_soft);

    // 3. End-to-end TextSystem::rest() drops every scratch buffer and zeroes the OUTLINE_GAUGE lease.
    let key2 = Key { font: 78553, index: 0, glyph: u32::from(gid_g), coords: 0, skew: 0, hinted: 0 };
    assert!(matches!(
        extract_into_store(&mut store, key2, &f, 78553, 0, &[], gid_g, 0, Hinting::None, || ()),
        Found::Outline(_)
    ));
    let (heap_warm, _, gauge_warm) = extract_scratch_bytes_for_test();
    assert!(heap_warm > 0 && gauge_warm == heap_warm);
    if procwatch::gauges_enabled() {
        assert!(store::OUTLINE_GAUGE.get() >= gauge_warm as i64);
    }

    let mut ts = crate::TextSystem::default();
    ts.rest();
    assert_eq!(extract_scratch_caps_for_test(), ([0; 3], [0; 6]), "TextSystem::rest() must zero all scratch capacities");
    assert_eq!(extract_scratch_bytes_for_test(), (0, 0, 0), "TextSystem::rest() must zero OUTLINE_GAUGE lease");
}
