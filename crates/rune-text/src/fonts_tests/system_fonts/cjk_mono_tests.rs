//! Regression tests for CJK fallback coverage and registration inside inline monospace spans
//! (`Span::mono()` and `SpanStyle` with `SpanFamily::Mono`) within mixed sans+mono paragraphs.

use std::ops::Range;

use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};
use rune_font::{FontRef, name_id};

use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
use crate::fonts::system_fonts::register_system_cjk_ids;
use crate::*;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &crate::engine::ShapedFace) -> String {
    FontRef::from_index(font.blob.as_ref(), font.index)
        .ok()
        .and_then(|f| f.name().ok())
        .and_then(|n| n.localized_strings(name_id::FAMILY).english_or_first())
        .map(|v| v.to_string())
        .unwrap_or_default()
}

/// Returns `(family_name, glyph_id)` for every shaped glyph whose cluster overlaps `range`.
fn glyphs_in_range(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                let fam = font_name_of(run.font());
                for cluster in run.visual_clusters() {
                    let cr = cluster.text_range();
                    if cr.start >= range.start && cr.end <= range.end {
                        for g in cluster.glyphs() {
                            out.push((fam.clone(), g.id));
                        }
                    }
                }
            }
        }
    }
    out
}

/// When `sans` includes a CJK-capable font and `mono` (such as IBM Plex Mono) lacks CJK,
/// `sync_cjk_fallbacks` keeps the CJK `sans` family registered in `cjk_families` (without
/// polluting `cjk_families` with Latin-only primary fonts) so CJK characters inside an inline
/// `Span::mono()` resolve to real non-zero CJK glyphs on the very first cold layout.
#[test]
fn mono_span_cjk_resolves_cold_when_sans_covers_cjk_and_mono_does_not() {
    let cjk_sans = make_test_font("Test CJK Sans", &['打', '开', '测', '试'], false);
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    assert!(
        ts.font_state.fallbacks.cjk_families.is_empty(),
        "Latin-only sans and mono must not pollute cjk_families: {:?}",
        ts.font_state.fallbacks.cjk_families
    );

    let cjk_id = register_test_font(&mut ts, cjk_sans);
    ts.apply_families("Inter, \"Test CJK Sans\"", "IBM Plex Mono");
    assert!(
        ts.font_state.fallbacks.cjk_families.contains(&cjk_id),
        "CJK-capable sans family absent from mono must be registered in cjk_families: {:?}",
        ts.font_state.fallbacks.cjk_families
    );
    assert_eq!(
        ts.font_state.fallbacks.cjk_families.len(),
        1,
        "Latin-only Inter and IBM Plex Mono must not be added to cjk_families: {:?}",
        ts.font_state.fallbacks.cjk_families
    );

    let text = "打开 测试.txt";
    let mono_start = text.find("测试.txt").unwrap();
    let mono_end = text.len();
    let cjk_in_mono = mono_start..mono_start + "测试".len();
    let ascii_in_mono = mono_start + "测试".len()..mono_end;
    let sans_cjk = 0.."打开".len();

    let spans = [Span::new(mono_start, mono_end).mono()];
    let layout = ts.layout_rich(text, &spans, TextStyle::new(16.0, 400.0), 2.0, None);

    let sans_glyphs = glyphs_in_range(&layout, sans_cjk);
    assert_eq!(sans_glyphs.len(), 2);
    assert!(
        sans_glyphs.iter().all(|(fam, gid)| fam == "Test CJK Sans" && *gid != 0),
        "sans prose CJK must shape in Test CJK Sans: {sans_glyphs:?}"
    );

    let mono_cjk_glyphs = glyphs_in_range(&layout, cjk_in_mono);
    assert_eq!(mono_cjk_glyphs.len(), 2, "every CJK char in Span::mono must emit a glyph");
    assert!(
        mono_cjk_glyphs.iter().all(|(fam, gid)| fam == "Test CJK Sans" && *gid != 0),
        "Span::mono CJK must fall back to non-zero CJK glyphs on cold layout, never .notdef: {mono_cjk_glyphs:?}"
    );

    let mono_ascii_glyphs = glyphs_in_range(&layout, ascii_in_mono);
    assert!(
        !mono_ascii_glyphs.is_empty() && mono_ascii_glyphs.iter().all(|(fam, gid)| fam == "IBM Plex Mono" && *gid != 0),
        "ASCII inside Span::mono must stay in IBM Plex Mono: {mono_ascii_glyphs:?}"
    );
}

/// When the paragraph's own sans stack (`Family::Named`) covers CJK while `mono` does not and
/// no CJK fallback is registered yet, `load_fallbacks` must branch on `mono_spans` for CJK
/// characters (not falsely treat them as covered by sans) and trigger CJK fallback loading on
/// cold startup.
#[test]
fn mono_span_cjk_triggers_fallback_when_named_sans_covers_cjk() {
    let cjk_sans = make_test_font("Named CJK Sans", &['打', '开', '测', '试'], false);
    let text = "打开 测试.txt";
    let mono_start = text.find("测试.txt").unwrap();
    let cjk_in_mono = mono_start..mono_start + "测试".len();
    let style = TextStyle::new(16.0, 400.0).family(Family::Named("Named CJK Sans"));

    // Baseline: without Span::mono, Named CJK Sans covers all CJK chars so no system CJK loads.
    let mut sans_only = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut sans_only, cjk_sans.clone());
    let _ = sans_only.layout_rich(text, &[], style, 2.0, None);
    assert!(
        sans_only.font_state.fallbacks.cjk.is_empty() && sans_only.font_state.fallbacks.asked.is_empty(),
        "covered sans paragraph must not query CJK fallback: cjk={:?}, asked={:?}",
        sans_only.font_state.fallbacks.cjk,
        sans_only.font_state.fallbacks.asked
    );

    // With Span::mono on "测试.txt": IBM Plex Mono lacks '测'/'试', so CJK fallback must run.
    let mut mixed = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut mixed, cjk_sans);
    let spans = [Span::new(mono_start, text.len()).mono()];
    let layout = mixed.layout_rich(text, &spans, style, 2.0, None);
    assert!(
        !mixed.font_state.fallbacks.cjk.is_empty(),
        "Span::mono CJK must trigger CJK fallback loading even when surrounding sans covers CJK"
    );
    assert!(
        mixed.font_state.fallbacks.asked.contains(&'测') && mixed.font_state.fallbacks.asked.contains(&'试'),
        "missing mono-span CJK characters must be requested: {:?}",
        mixed.font_state.fallbacks.asked
    );

    #[cfg(any(windows, target_os = "macos"))]
    {
        let mono_cjk_glyphs = glyphs_in_range(&layout, cjk_in_mono);
        assert_eq!(mono_cjk_glyphs.len(), 2);
        assert!(
            mono_cjk_glyphs.iter().all(|(_, gid)| *gid != 0),
            "desktop host must resolve non-zero CJK fallback glyphs inside Span::mono: {mono_cjk_glyphs:?}"
        );
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (layout, cjk_in_mono);
}

/// Per-span `SpanStyle` overrides with `SpanFamily::Mono` follow the same rule as `Span::mono()`:
/// a surrounding sans stack that covers CJK must never suppress CJK fallback loading for an inline
/// `SpanFamily::Mono` range.
#[test]
fn span_style_mono_cjk_triggers_fallback_when_named_sans_covers_cjk() {
    let cjk_sans = make_test_font("Named CJK Sans", &['打', '开', '测', '试'], false);
    let text = "打开 测试.txt";
    let mono_start = text.find("测试.txt").unwrap();
    let cjk_in_mono = mono_start..mono_start + "测试".len();
    let style = TextStyle::new(16.0, 400.0).family(Family::Named("Named CJK Sans"));

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    register_test_font(&mut ts, cjk_sans);
    let span_styles = [SpanStyle::new(mono_start, text.len()).family(SpanFamily::Mono)];
    let layout = ts.layout_rich_styled(text, &[], &span_styles, style, 2.0, None, RichLayoutOptions::default());

    assert!(
        !ts.font_state.fallbacks.cjk.is_empty() && ts.font_state.fallbacks.asked.contains(&'测') && ts.font_state.fallbacks.asked.contains(&'试'),
        "SpanFamily::Mono CJK must trigger CJK fallback even when paragraph sans covers CJK: cjk={:?}, asked={:?}",
        ts.font_state.fallbacks.cjk,
        ts.font_state.fallbacks.asked
    );

    #[cfg(any(windows, target_os = "macos"))]
    {
        let mono_cjk_glyphs = glyphs_in_range(&layout, cjk_in_mono);
        assert_eq!(mono_cjk_glyphs.len(), 2);
        assert!(
            mono_cjk_glyphs.iter().all(|(_, gid)| *gid != 0),
            "desktop host must resolve non-zero CJK fallback glyphs inside SpanFamily::Mono: {mono_cjk_glyphs:?}"
        );
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (layout, cjk_in_mono);
}

/// When the OS CJK fallback family is also configured in the `sans` slot (e.g. Microsoft YaHei or
/// PingFang SC in `sans` with a non-CJK `mono` font), `register_system_cjk_ids` and
/// `sync_cjk_fallbacks` must keep that family registered in `cjk_families` rather than stripping
/// it as a primary family.
#[test]
fn system_cjk_matching_sans_slot_stays_registered_for_mono_and_across_switches() {
    let sys_cjk = make_test_font("System CJK", &['测', '试'], false);
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let sys_id = register_test_font(&mut ts, sys_cjk);

    // 1. Registering via `register_system_cjk_ids` when `sans` == "System CJK" and `mono` == "IBM Plex Mono"
    //    must keep `sys_id` in `cjk_families` and on every CJK FallbackKey script.
    let mut all = Vec::new();
    register_system_cjk_ids(
        &mut ts.font_state.fonts,
        &ts.font_state.family_aliases,
        vec![sys_id],
        ("System CJK", "IBM Plex Mono"),
        &mut all,
    );
    assert_eq!(all, vec![sys_id], "sans-only system CJK family must remain in cjk_families");
    for script in [b"Hani", b"Hira", b"Kana", b"Hang", b"Bopo"] {
        let registered: Vec<FamilyId> = ts
            .font_state.fonts
            .fallback_families(FallbackKey::new(Script::from_bytes(*script), None));
        assert_eq!(registered, vec![sys_id]);
    }

    // 2. Only when a family is in *both* `sans` and `mono` is it excluded from `cjk_families`.
    let mut both = Vec::new();
    register_system_cjk_ids(
        &mut ts.font_state.fonts,
        &ts.font_state.family_aliases,
        vec![sys_id],
        ("System CJK", "System CJK"),
        &mut both,
    );
    assert!(both.is_empty(), "family shared by both sans and mono is already on every stack: {both:?}");

    // 3. `record_system_cjk_ids` remembers `sys_id` in `system_cjk` even if `sync_cjk_fallbacks`
    //    already put it into `cjk_families`, so switching `sans` back to Latin keeps `sys_id`.
    ts.apply_families("System CJK", "IBM Plex Mono");
    assert!(ts.font_state.fallbacks.cjk_families.contains(&sys_id));
    ts.font_state.record_system_cjk_ids(vec![sys_id]);
    assert!(ts.font_state.fallbacks.system_cjk.contains(&sys_id));
    ts.apply_families("Inter", "IBM Plex Mono");
    assert!(
        ts.font_state.fallbacks.cjk_families.contains(&sys_id),
        "switching sans back to Latin must retain recorded system_cjk family: {:?}",
        ts.font_state.fallbacks.cjk_families
    );
}

/// End-to-end desktop check mirroring a Chinese Windows/macOS cold startup where `sans` is set
/// to the platform's own CJK family and `mono` is a non-CJK font: an inline `Span::mono()` CJK
/// filename inside a mixed paragraph must render zero `.notdef` glyphs on the very first layout.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn desktop_cjk_sans_with_non_cjk_mono_span_renders_nonzero_glyphs_on_cold_startup() {
    #[cfg(windows)]
    let sans = "Inter, \"Microsoft YaHei\"";
    #[cfg(target_os = "macos")]
    let sans = "Inter, \"PingFang SC\"";

    let mut ts = TextSystem::new_local(&[INTER, PLEX], (sans, "IBM Plex Mono"));
    let text = "已读取文件 测试文件.txt 并完成检查";
    let mono_start = text.find("测试文件.txt").unwrap();
    let mono_end = mono_start + "测试文件.txt".len();
    let cjk_in_mono = mono_start..mono_start + "测试文件".len();
    let ascii_in_mono = mono_start + "测试文件".len()..mono_end;

    let spans = [Span::new(mono_start, mono_end).mono()];
    let layout = ts.layout_rich(text, &spans, TextStyle::new(16.0, 400.0), 2.0, None);

    let mono_cjk = glyphs_in_range(&layout, cjk_in_mono);
    assert_eq!(mono_cjk.len(), 4, "all four CJK chars inside Span::mono must shape");
    assert!(
        mono_cjk.iter().all(|(_, gid)| *gid != 0),
        "cold startup Span::mono CJK must never produce .notdef glyph 0: {mono_cjk:?}"
    );
    let mono_ascii = glyphs_in_range(&layout, ascii_in_mono);
    assert!(
        !mono_ascii.is_empty() && mono_ascii.iter().all(|(fam, gid)| fam == "IBM Plex Mono" && *gid != 0),
        "ASCII suffix inside Span::mono must remain in IBM Plex Mono: {mono_ascii:?}"
    );
}
