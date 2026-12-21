//! Tests for opt-in `TextSystem::set_emoji_family` / `emoji_family`, precedence with
//! selected active-stack colour fonts, lazy system emoji loading, normalization, and `measure`.

use crate::fonts_tests::system_fonts::tests::{glyph_signature, make_test_font, register_test_font};
use crate::*;

/// Builds a synthetic test font whose glyphs all have advance width `advance_units` (in font
/// units, where IBM Plex Mono has UPM 1000) so switching emoji families visibly changes
/// `measure` widths too.
fn make_sized_test_font(family: &str, codepoints: &[char], is_color: bool, advance_units: u16) -> Vec<u8> {
    let base = make_test_font(family, codepoints, is_color);
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = [rec[0], rec[1], rec[2], rec[3]];
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        tables.push((tag, base[off..off + len].to_vec()));
    }
    let hhea_metrics = tables
        .iter()
        .find(|(t, _)| t == b"hhea")
        .map(|(_, d)| u16::from_be_bytes([d[34], d[35]]) as usize)
        .unwrap_or(1);
    if let Some((_, hmtx)) = tables.iter_mut().find(|(t, _)| t == b"hmtx") {
        for i in 0..hhea_metrics {
            let at = i * 4;
            if at + 2 <= hmtx.len() {
                hmtx[at..at + 2].copy_from_slice(&advance_units.to_be_bytes());
            }
        }
    }
    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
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

/// Default `emoji_family() == None` produces byte-identical glyph IDs, font families, colour
/// counts, and widths compared to eager fallback across all text categories, including RTL +
/// emoji, and never loads system emoji on non-emoji text.
#[test]
fn default_emoji_family_none_preserves_glyphs_fonts_and_lazy_loading() {
    let style = TextStyle::new(16.0, 400.0);
    let samples = [
        "Item - next threshold >= 95%",
        "Item · next… threshold ≥ 95%",
        "Hello 世界 日本語 한국어",
        "Launch 🚀",
        "Fly ✈️",
        "Heart ❤️",
        "Keycap 1\u{FE0F}\u{20E3}",
        "Flag 🏳\u{FE0F}\u{200D}🌈 Dev 👩🏽\u{200D}💻",
        "Brazil 🇧🇷",
        "مرحبا 🚀 🇧🇷",
        "Heart ❤",
        "Smile ☺\u{FE0E}",
        "Copy ⌘K",
        "Let 𝐀𝐁𝐂 𝑥𝑦𝑧 ℝℂ",
        "Missing \u{0378} end",
    ];

    let mut plain = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    assert_eq!(plain.emoji_family(), None);
    let epoch_before = plain.shaped_epoch;
    // Clearing when already None is a no-op.
    assert!(!plain.set_emoji_family(None));
    assert!(!plain.set_emoji_family(Some("")));
    assert!(!plain.set_emoji_family(Some("   ")));
    assert_eq!(plain.shaped_epoch, epoch_before);

    // Covered non-emoji text (ASCII, punctuation, monochrome heart) keeps system emoji unloaded.
    let _ = glyph_signature(&mut plain, "Hello world 0123 · … ≥ ❤", &[], style);
    assert!(plain.font_state.emoji.is_none(), "covered non-emoji text must not load system emoji");

    let mut eager = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    eager.load_symbol_fonts();
    let _ = eager.layout_rich("ℝ", &[], style, 2.0, None);
    for sample in samples {
        let mut fresh = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
        assert_eq!(fresh.emoji_family(), None);
        let got = glyph_signature(&mut fresh, sample, &[], style);
        let want = glyph_signature(&mut eager, sample, &[], style);
        assert_eq!(got, want, "default emoji_family(None) diverged for {sample:?}");
    }
}

/// `set_emoji_family` puts the opt-in family ahead of system emoji across `Family::Sans`,
/// `Family::Mono`, `Family::Named`, inline mono spans, and RTL runs, falls back to system emoji
/// for uncovered emoji, and keeps plain text symbols on monochrome text fonts.
#[test]
fn set_emoji_family_precedes_system_emoji_across_slots_and_preserves_text_symbols() {
    let app_emoji = make_test_font(
        "App Emoji",
        &['\u{2764}', '\u{1F680}', '\u{1F1E7}', '\u{1F1F7}', '\u{1F3F3}', '\u{1F308}', '\u{20E3}'],
        true,
    );
    let sys_emoji = make_test_font(
        "Sys Emoji",
        &['\u{2764}', '\u{1F680}', '\u{1F1E7}', '\u{1F1F7}', '\u{1F3F3}', '\u{1F308}', '\u{1F389}'],
        true,
    );
    let style = TextStyle::new(16.0, 400.0);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    register_test_font(&mut ts, app_emoji);
    register_test_font(&mut ts, sys_emoji);
    ts.font_state.emoji = Some("Sys Emoji");
    ts.font_state.push_symbol_family_for_test("Sys Emoji", true);
    ts.font_state.fallbacks.symbols = true;
    ts.font_state.fallbacks.asked.insert('\u{FE0F}');
    ts.apply_emoji_family(Some("App Emoji"));
    assert_eq!(ts.emoji_family(), Some("App Emoji"));

    // Sans slot does not mention "App Emoji", yet every Route::Emoji sample shapes from it.
    for (sample, label) in [
        ("Launch 🚀", "default presentation"),
        ("Heart ❤️", "explicit U+FE0F"),
        ("Brazil 🇧🇷", "regional indicator flag"),
        ("Flag 🏳\u{FE0F}\u{200D}🌈", "ZWJ sequence"),
        ("مرحبا 🚀 🇧🇷", "RTL with emoji and flag"),
    ] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(
            glyphs.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0),
            "{label} ({sample:?}) must shape with App Emoji: {glyphs:?}"
        );
        assert!(
            !glyphs.iter().any(|(fam, _)| fam == "Sys Emoji"),
            "{label} ({sample:?}) must not be overridden by Sys Emoji: {glyphs:?}"
        );
    }

    // Mono slot, Family::Named, and inline mono spans all follow preferred_emoji too.
    let (mono_glyphs, _, _) = glyph_signature(&mut ts, "Launch 🚀", &[], style.mono());
    assert!(mono_glyphs.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0), "Family::Mono: {mono_glyphs:?}");
    assert!(!mono_glyphs.iter().any(|(fam, _)| fam == "Sys Emoji"), "Family::Mono: {mono_glyphs:?}");

    let (named_glyphs, _, _) = glyph_signature(&mut ts, "Brazil 🇧🇷", &[], style.family(Family::Named("Inter")));
    assert!(named_glyphs.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0), "Family::Named: {named_glyphs:?}");
    assert!(!named_glyphs.iter().any(|(fam, _)| fam == "Sys Emoji"), "Family::Named: {named_glyphs:?}");

    let text = "a 🚀 b";
    let span = [Span::new(0, text.len()).mono()];
    let (span_glyphs, _, _) = glyph_signature(&mut ts, text, &span, style);
    assert!(span_glyphs.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0), "mono span: {span_glyphs:?}");
    assert!(!span_glyphs.iter().any(|(fam, _)| fam == "Sys Emoji"), "mono span: {span_glyphs:?}");

    // Uncovered emoji falls back to Sys Emoji.
    let (party, _, _) = glyph_signature(&mut ts, "Party 🎉", &[], style);
    assert!(party.iter().any(|(fam, gid)| fam == "Sys Emoji" && *gid != 0), "uncovered emoji must fall back: {party:?}");

    // Plain text symbols without U+FE0F stay on monochrome text faces (App Emoji is excluded).
    let (plain_heart, _, _) = glyph_signature(&mut ts, "Heart ❤", &[], style);
    assert!(
        plain_heart.iter().all(|(fam, gid)| fam == "Inter" && *gid != 0),
        "plain text heart must stay on Inter: {plain_heart:?}"
    );
    let (text_smile, _, _) = glyph_signature(&mut ts, "Smile ☺\u{FE0E}", &[], style);
    assert!(
        !text_smile.iter().any(|(fam, _)| fam == "App Emoji"),
        "U+FE0E text presentation must not use preferred_emoji: {text_smile:?}"
    );

    // Clearing restores Sys Emoji.
    ts.apply_emoji_family(None);
    assert_eq!(ts.emoji_family(), None);
    let (restored, _, _) = glyph_signature(&mut ts, "Launch 🚀", &[], style);
    assert!(restored.iter().any(|(fam, gid)| fam == "Sys Emoji" && *gid != 0), "cleared emoji_family must restore Sys Emoji: {restored:?}");
    assert!(!restored.iter().any(|(fam, _)| fam == "App Emoji"));
}

/// Explicit `emoji_family` takes precedence over a colour font named in the active family stack
/// (PR #2050), while emoji uncovered by `emoji_family` fall back to the active-stack colour font
/// first (still without loading system emoji), and then to the system emoji font.
#[test]
fn explicit_emoji_family_precedes_selected_active_stack_color_font() {
    let explicit = make_test_font("Explicit Emoji", &['\u{1F680}', '\u{1F1E7}', '\u{1F1F7}'], true);
    let stack_color = make_test_font("Stack Color", &['\u{1F680}', '\u{1F1E7}', '\u{1F1F7}', '\u{2764}'], true);
    let sys_emoji = make_test_font("Sys Emoji", &['\u{1F680}', '\u{2764}', '\u{1F389}'], true);
    let style = TextStyle::new(16.0, 400.0);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    register_test_font(&mut ts, explicit);
    register_test_font(&mut ts, stack_color);
    register_test_font(&mut ts, sys_emoji);
    ts.apply_families(r#"Inter, "Stack Color""#, "ui-monospace");
    ts.apply_emoji_family(Some("Explicit Emoji"));

    // 1. Covered by Explicit Emoji -> Explicit Emoji wins over Stack Color and never loads system emoji.
    for sample in ["Launch 🚀", "Brazil 🇧🇷"] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(glyphs.iter().any(|(fam, gid)| fam == "Explicit Emoji" && *gid != 0), "{sample:?}: {glyphs:?}");
        assert!(!glyphs.iter().any(|(fam, _)| fam == "Stack Color"), "{sample:?}: {glyphs:?}");
        assert!(ts.font_state.emoji.is_none(), "covered {sample:?} must not load system emoji");
    }

    // Also wins when Stack Color is named via Family::Named.
    let (named, _, _) = glyph_signature(&mut ts, "Launch 🚀", &[], style.family(Family::Named("Stack Color")));
    assert!(named.iter().any(|(fam, gid)| fam == "Explicit Emoji" && *gid != 0), "Family::Named: {named:?}");
    assert!(!named.iter().any(|(fam, _)| fam == "Stack Color"), "Family::Named: {named:?}");

    // 2. Absent from Explicit Emoji, present in Stack Color -> falls back to Stack Color, still no system emoji load.
    let (heart, _, _) = glyph_signature(&mut ts, "Heart ❤️", &[], style);
    assert!(heart.iter().any(|(fam, gid)| fam == "Stack Color" && *gid != 0), "fallback to Stack Color: {heart:?}");
    assert!(ts.font_state.emoji.is_none(), "Stack Color fallback must still keep system emoji unloaded");

    // 3. Absent from both -> falls back to system emoji.
    ts.font_state.emoji = Some("Sys Emoji");
    ts.font_state.push_symbol_family_for_test("Sys Emoji", true);
    ts.font_state.fallbacks.asked.insert('\u{FE0F}');
    let (party, _, _) = glyph_signature(&mut ts, "Party 🎉", &[], style);
    assert!(party.iter().any(|(fam, gid)| fam == "Sys Emoji" && *gid != 0), "fallback to Sys Emoji: {party:?}");
}

/// Preserves #2008 lazy loading: setting `emoji_family` never loads system emoji on ASCII/non-emoji
/// text, and when `preferred_emoji` covers every emoji in the text, system `self.emoji` stays
/// unloaded until an uncovered emoji appears.
#[test]
fn preferred_emoji_preserves_lazy_system_emoji_loading() {
    let app_emoji = make_test_font("App Emoji", &['\u{2764}', '\u{1F680}', '\u{1F1E7}', '\u{1F1F7}'], true);
    let style = TextStyle::new(16.0, 400.0);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    register_test_font(&mut ts, app_emoji);
    ts.apply_emoji_family(Some("App Emoji"));
    assert!(ts.font_state.emoji.is_none(), "setting emoji_family must not load system emoji");
    assert!(ts.font_state.font_files.is_empty(), "setting emoji_family must not open system font files");

    // ASCII and plain text symbols open no system font files and leave ts.emoji None.
    let _ = glyph_signature(&mut ts, "Hello 0123 ❤", &[], style);
    assert!(ts.font_state.emoji.is_none());
    assert!(ts.font_state.font_files.is_empty());

    // Covered emoji shapes from App Emoji without loading system emoji.
    for sample in ["Launch 🚀", "Heart ❤️", "Brazil 🇧🇷"] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(ts.font_state.emoji.is_none(), "covered {sample:?} must not load system emoji: {:?}", ts.font_state.emoji);
        assert!(ts.font_state.fallbacks.asked.is_empty(), "covered {sample:?} must not ask fallback: {:?}", ts.font_state.fallbacks.asked);
        assert!(glyphs.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0), "{sample:?}: {glyphs:?}");
    }

    // Uncovered emoji triggers lazy system emoji lookup.
    let _ = glyph_signature(&mut ts, "Party 🎉", &[], style);
    assert!(ts.font_state.fallbacks.asked.contains(&'\u{FE0F}'), "uncovered emoji must trigger system emoji lookup");
}

/// Names with digits, spaces, quotes, CSS fallback lists, and missing names all resolve cleanly.
#[test]
fn emoji_family_parsing_digits_quotes_lists_and_missing_fallback() {
    let digits = make_test_font("Twemoji 17", &['\u{1F680}'], true);
    let backup = make_test_font("Backup Emoji", &['\u{1F389}'], true);
    let sys = make_test_font("Sys Emoji", &['\u{1F680}', '\u{1F389}', '\u{2764}'], true);
    let style = TextStyle::new(16.0, 400.0);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    register_test_font(&mut ts, digits);
    register_test_font(&mut ts, backup);
    register_test_font(&mut ts, sys);
    ts.font_state.emoji = Some("Sys Emoji");
    ts.font_state.push_symbol_family_for_test("Sys Emoji", true);
    ts.font_state.fallbacks.asked.insert('\u{FE0F}');

    // Unquoted name with space and digits.
    ts.apply_emoji_family(Some("  Twemoji 17  "));
    assert_eq!(ts.emoji_family(), Some("Twemoji 17"));
    let (g, _, _) = glyph_signature(&mut ts, "🚀", &[], style);
    assert!(g.iter().any(|(f, id)| f == "Twemoji 17" && *id != 0), "digits name: {g:?}");

    // Quoted single name.
    ts.apply_emoji_family(Some(r#""Twemoji 17""#));
    let (g, _, _) = glyph_signature(&mut ts, "🚀", &[], style);
    assert!(g.iter().any(|(f, id)| f == "Twemoji 17" && *id != 0), "quoted name: {g:?}");

    // Comma-separated CSS fallback list tries families in order, then falls back to Sys Emoji.
    ts.apply_emoji_family(Some(r#""Twemoji 17", "Backup Emoji""#));
    let (rocket, _, _) = glyph_signature(&mut ts, "🚀", &[], style);
    assert!(rocket.iter().any(|(f, id)| f == "Twemoji 17" && *id != 0), "list first: {rocket:?}");
    let (party, _, _) = glyph_signature(&mut ts, "🎉", &[], style);
    assert!(party.iter().any(|(f, id)| f == "Backup Emoji" && *id != 0), "list second: {party:?}");
    let (heart, _, _) = glyph_signature(&mut ts, "❤️", &[], style);
    assert!(heart.iter().any(|(f, id)| f == "Sys Emoji" && *id != 0), "list fallback: {heart:?}");

    // Missing family falls back gracefully to Sys Emoji without panicking.
    ts.apply_emoji_family(Some("Rune Missing Emoji Family"));
    let (missing, _, _) = glyph_signature(&mut ts, "🚀", &[], style);
    assert!(missing.iter().any(|(f, id)| f == "Sys Emoji" && *id != 0), "missing fallback: {missing:?}");
}

fn sized_emoji_measure_fonts() -> &'static [&'static [u8]] {
    static FONTS: std::sync::OnceLock<[&'static [u8]; 3]> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        let narrow: &'static [u8] = Box::leak(
            make_sized_test_font("Narrow Emoji Measure", &['\u{1F680}'], true, 500).into_boxed_slice(),
        );
        let wide: &'static [u8] = Box::leak(
            make_sized_test_font("Wide Emoji Measure", &['\u{1F680}'], true, 2000).into_boxed_slice(),
        );
        [INTER, narrow, wide]
    })
}

/// `TextSystem::set_emoji_family` updates `font_epoch()` and `measure::measure`, is a no-op when
/// unchanged, and stays isolated inside `with_fonts` without mutating process-wide `full_faces`.
#[test]
fn set_emoji_family_syncs_font_epoch_and_measure() {
    let fonts = sized_emoji_measure_fonts();
    let style = TextStyle::new(16.0, 400.0);
    let _guard = crate::with_fonts(fonts, ("Inter", "ui-monospace"));
    let mut ts = TextSystem::new(fonts, ("Inter", "ui-monospace"));

    let ep0 = crate::font_epoch();
    assert!(ts.set_emoji_family(Some("Narrow Emoji Measure")));
    let ep1 = crate::font_epoch();
    assert_ne!(ep0, ep1, "changing emoji_family must advance font_epoch");
    assert!(!ts.set_emoji_family(Some("Narrow Emoji Measure")));
    assert_eq!(crate::font_epoch(), ep1, "repeating same emoji_family must not advance font_epoch");

    let narrow_w = crate::measure("🚀", &[], style, None).0;
    assert!(ts.set_emoji_family(Some("Wide Emoji Measure")));
    let ep2 = crate::font_epoch();
    assert_ne!(ep1, ep2);
    let wide_w = crate::measure("🚀", &[], style, None).0;
    assert!(
        wide_w > narrow_w * 2.0,
        "measure must reflect switched emoji_family widths: narrow={narrow_w}, wide={wide_w}"
    );

    assert!(ts.set_emoji_family(Some("")));
    assert_eq!(ts.emoji_family(), None);
    let ep3 = crate::font_epoch();
    assert_ne!(ep2, ep3);
}

/// Two `TextSystem`s on separate threads calling `set_emoji_family` concurrently stay isolated:
/// neither disturbs the other's `measure` widths or `font_epoch`.
#[test]
fn concurrent_text_systems_set_emoji_family_do_not_disturb_each_other() {
    let fonts = sized_emoji_measure_fonts();
    let style = TextStyle::new(16.0, 400.0);
    let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
    let done = std::sync::Arc::new(std::sync::Barrier::new(2));

    let r1 = ready.clone();
    let d1 = done.clone();
    let narrow_thread = std::thread::spawn(move || {
        let _guard = crate::with_fonts(fonts, ("Inter", "ui-monospace"));
        let mut ts = TextSystem::new(fonts, ("Inter", "ui-monospace"));
        assert!(ts.set_emoji_family(Some("Narrow Emoji Measure")));
        let before = crate::measure("🚀", &[], style, None).0;
        let ep_before = crate::font_epoch();
        r1.wait();
        d1.wait();
        let after = crate::measure("🚀", &[], style, None).0;
        let ep_after = crate::font_epoch();
        (before, after, ep_before, ep_after)
    });

    let wide_thread = std::thread::spawn(move || {
        ready.wait();
        let _guard = crate::with_fonts(fonts, ("Inter", "ui-monospace"));
        let mut ts = TextSystem::new(fonts, ("Inter", "ui-monospace"));
        assert!(ts.set_emoji_family(Some("Wide Emoji Measure")));
        let wide_w = crate::measure("🚀", &[], style, None).0;
        let ep_wide = crate::font_epoch();
        assert!(ts.set_emoji_family(None));
        let ep_cleared = crate::font_epoch();
        done.wait();
        (wide_w, ep_wide, ep_cleared)
    });

    let (before, after, ep_before, ep_after) = narrow_thread.join().unwrap();
    let (wide_w, ep_wide, ep_cleared) = wide_thread.join().unwrap();
    assert!(wide_w > before * 2.0, "wide emoji must measure wider than narrow: narrow={before}, wide={wide_w}");
    assert_eq!(before, after, "another thread's set_emoji_family changed this thread's measure");
    assert_eq!(ep_before, ep_after, "another thread's set_emoji_family changed this thread's font_epoch");
    assert_ne!(ep_wide, ep_cleared, "clearing emoji_family advanced the writer thread's own font_epoch");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
fn families_covering_range(layout: &crate::BrokenParagraph, range: std::ops::Range<usize>) -> Vec<String> {
    use rune_font::{FontRef, name_id};
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let crate::PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start < range.end && r.end > range.start {
                let font = gr.run().font();
                let name = FontRef::from_index(font.blob.as_ref(), font.index)
                    .ok()
                    .and_then(|f| f.name().ok())
                    .and_then(|names| {
                        names
                            .localized_strings(name_id::TYPO_FAMILY)
                            .english_or_first()
                            .or_else(|| names.localized_strings(name_id::FAMILY).english_or_first())
                            .map(|v| v.to_string())
                    })
                    .unwrap_or_default();
                if out.last().is_none_or(|prev| prev != &name) {
                    out.push(name);
                }
            }
        }
    }
    out
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[test]
fn browser_platform_emoji_fallback_uses_preregistered_face() {
    use crate::fonts::web_fallback::PLATFORM_FAMILY_NAME as PLATFORM;
    if !crate::system_fonts_enabled() {
        return;
    }
    let mut ts = TextSystem::with_config(FontConfig::new().bundled_fonts(false).system_fonts(true));
    assert_eq!(ts.font_state.fallback_emoji_families(), &[PLATFORM][..]);
    assert!(ts.font_state.fallback_emoji_families_with(false).is_empty());
    ts.font_state.system_fonts = Some(false);
    assert!(ts.font_state.fallback_emoji_families().is_empty());
}

/// Browser-style `"Rune Platform"` fallback routes `Route::Emoji` clusters ahead of monochrome
/// text faces that map the same base code points, keeps `emoji_family()` / `font_state.emoji` as
/// `None` and out of `symbol_families`, respects per-instance `system_fonts(false)` (process-wide
/// `set_system_fonts(false)` is covered in `tests/no_system_fonts.rs`), and ranks explicit `emoji_family` and loaded on-demand
/// colour (not monochrome) fallback fonts ahead of it.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
#[test]
fn platform_emoji_fallback_routes_emoji_ahead_of_text_faces_and_respects_precedence() {
    use crate::fonts::on_demand::{LazyFont, LocalOnDemand, OnDemandState};
    use crate::fonts::web_fallback::PLATFORM_FAMILY_NAME as PLATFORM;

    if !crate::system_fonts_enabled() {
        return;
    }

    let mock_sans = make_test_font(
        "Mock Sans",
        &[' ', '1', 'a', 'b', 'c', '\u{2600}', '\u{2764}', '\u{2B1C}', '\u{2318}'],
        false,
    );
    let mock_mono = make_test_font("Mock Mono", &[' ', 'a', '\u{274C}'], false);
    let platform = make_test_font(
        PLATFORM,
        &[
            ' ', '1', 'a', '\u{2600}', '\u{2764}', '\u{2705}', '\u{274C}', '\u{2B1C}', '\u{1F600}',
            '\u{20E3}', '\u{2318}',
        ],
        false,
    );

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .system_fonts(true)
            .with_font(mock_sans)
            .with_font(mock_mono)
            .families("Mock Sans", "Mock Mono"),
    );
    assert!(ts.font_state.fallback_emoji_families_with(true).is_empty());

    register_test_font(&mut ts, platform.clone());
    assert!(ts.font_state.fallback_emoji_families_with(false).is_empty());
    assert_eq!(ts.font_state.fallback_emoji_families_with(true), &[PLATFORM][..]);
    ts.font_state.fallbacks.platform_emoji_fallback = true;
    ts.font_state.fallbacks.symbols = true;
    ts.font_state.fallbacks.asked.extend([
        '\u{FE0F}', '\u{2600}', '\u{2764}', '\u{2705}', '\u{274C}', '\u{2B1C}', '\u{1F600}',
        '\u{20E3}', '\u{2318}',
    ]);

    let style = TextStyle::new(16.0, 400.0);
    for sample in [
        "\u{2600}\u{FE0F}",
        "\u{2764}\u{FE0F}",
        "\u{2705}",
        "\u{274C}",
        "\u{2B1C}",
        "\u{1F600}",
        "1\u{FE0F}\u{20E3}",
    ] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(
            glyphs.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0)
                && !glyphs.iter().any(|(fam, _)| fam == "Mock Sans" || fam == "Mock Mono"),
            "emoji {sample:?} must route to {PLATFORM}: {glyphs:?}"
        );
    }

    // Mono-covered default-presentation emoji also routes to "Rune Platform" in mono.
    let (mono_cross, _, _) = glyph_signature(&mut ts, "\u{274C}", &[], style.mono());
    assert!(
        mono_cross.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0)
            && !mono_cross.iter().any(|(fam, _)| fam == "Mock Mono"),
        "mono U+274C must route to {PLATFORM}: {mono_cross:?}"
    );
    let (mono_ascii, _, _) = glyph_signature(&mut ts, "a", &[], style.mono());
    assert!(mono_ascii.iter().all(|(fam, gid)| fam == "Mock Mono" && *gid != 0), "{mono_ascii:?}");

    // Public reset semantics stay intact and "Rune Platform" is never added to `symbol_families`.
    assert_eq!(ts.emoji_family(), None);
    assert_eq!(ts.font_state.emoji, None);
    assert!(!ts.font_state.symbol_families.contains(&PLATFORM));

    // Plain ASCII and text-presentation symbols stay on the text face.
    for sample in ["abc", "\u{2600}", "\u{2600}\u{FE0E}", "\u{2764}", "\u{2318}"] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(
            glyphs.iter().all(|(fam, _)| fam == "Mock Sans")
                && glyphs.iter().any(|(_, gid)| *gid != 0),
            "text {sample:?} must stay on Mock Sans: {glyphs:?}"
        );
    }

    // Per-instance disabling suppresses the platform emoji fallback.
    ts.font_state.system_fonts = Some(false);
    assert!(ts.font_state.fallback_emoji_families().is_empty());
    ts.font_state.system_fonts = Some(true);

    // Loaded on-demand colour fallback fonts outrank "Rune Platform"; monochrome ones stay behind.
    let mut od = OnDemandState::default();
    od.register(LazyFont::for_ranges("fonts/lazy-color.woff2", [0x2600..=0x2600, 0x1F600..=0x1F600]));
    od.register(LazyFont::for_ranges("fonts/lazy-mono.woff2", [0x2705..=0x2705]));
    ts.font_state.local_on_demand = Some(Box::new(LocalOnDemand { state: od, fetcher: None }));
    let color_fams = ts.add_font_bytes(make_test_font("Lazy Color Emoji", &['\u{2600}', '\u{1F600}'], true));
    let mono_fams = ts.add_font_bytes(make_test_font("Lazy Mono Sym", &['\u{2705}'], false));
    let local = ts.font_state.local_on_demand.as_deref_mut().unwrap();
    assert!(local.state.mark_loaded("fonts/lazy-color.woff2", color_fams));
    assert!(local.state.mark_loaded("fonts/lazy-mono.woff2", mono_fams));
    ts.drop_shaped();

    for sample in ["\u{2600}\u{FE0F}", "\u{1F600}"] {
        let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], style);
        assert!(
            glyphs.iter().any(|(fam, gid)| fam == "Lazy Color Emoji" && *gid != 0)
                && !glyphs.iter().any(|(fam, _)| fam == PLATFORM),
            "on-demand colour emoji must outrank {PLATFORM} for {sample:?}: {glyphs:?}"
        );
    }
    let (check_glyphs, _, _) = glyph_signature(&mut ts, "\u{2705}", &[], style);
    assert!(
        check_glyphs.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0)
            && !check_glyphs.iter().any(|(fam, _)| fam == "Lazy Mono Sym"),
        "monochrome on-demand fallback must stay behind {PLATFORM}: {check_glyphs:?}"
    );
    let (heart_glyphs, _, _) = glyph_signature(&mut ts, "\u{2764}\u{FE0F}", &[], style);
    assert!(
        heart_glyphs.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0),
        "uncovered emoji must fall back to {PLATFORM}: {heart_glyphs:?}"
    );

    // Explicit `emoji_family` outranks both on-demand colour fonts and "Rune Platform".
    register_test_font(&mut ts, make_test_font("App Emoji", &['\u{1F600}'], true));
    ts.apply_emoji_family(Some("App Emoji"));
    let (grin, _, _) = glyph_signature(&mut ts, "\u{1F600}", &[], style);
    assert!(grin.iter().any(|(fam, gid)| fam == "App Emoji" && *gid != 0), "{grin:?}");
    let (sun, _, _) = glyph_signature(&mut ts, "\u{2600}\u{FE0F}", &[], style);
    assert!(sun.iter().any(|(fam, gid)| fam == "Lazy Color Emoji" && *gid != 0), "{sun:?}");
    ts.apply_emoji_family(None);
    assert_eq!(ts.emoji_family(), None);

    // An explicitly loaded system `emoji` family supersedes the platform fallback slice.
    ts.font_state.emoji = Some("Sys Emoji");
    assert_eq!(ts.font_state.fallback_emoji_families_with(true), &["Sys Emoji"][..]);

    // Bundled Inter + IBM Plex Mono: U+2600 U+FE0F / U+2764 U+FE0F / U+2B1C route to
    // "Rune Platform", U+2600 / U+2764 stay Inter, and per-instance `system_fonts(false)` clears
    // `fallback_emoji_families()` and keeps U+2600 U+FE0F on Inter and U+274C on IBM Plex Mono.
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");
    let mut bundled = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .with_font(INTER.to_vec())
            .with_font(PLEX.to_vec())
            .families("Inter", "IBM Plex Mono"),
    );
    register_test_font(&mut bundled, platform);
    bundled.font_state.fallbacks.platform_emoji_fallback = true;
    bundled.font_state.fallbacks.symbols = true;
    bundled.font_state.fallbacks.asked.extend(['\u{FE0F}', '\u{2600}', '\u{2764}', '\u{2B1C}', '\u{274C}']);
    assert_eq!(bundled.font_state.fallback_emoji_families(), &[PLATFORM][..]);
    for sample in ["\u{2600}\u{FE0F}", "\u{2764}\u{FE0F}", "\u{2B1C}"] {
        let (b_emoji, _, _) = glyph_signature(&mut bundled, sample, &[], style);
        assert!(
            b_emoji.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0)
                && !b_emoji.iter().any(|(fam, _)| fam == "Inter"),
            "bundled Inter {sample:?} must route to {PLATFORM}: {b_emoji:?}"
        );
    }
    let (b_cross, _, _) = glyph_signature(&mut bundled, "\u{274C}", &[], style.mono());
    assert!(
        b_cross.iter().any(|(fam, gid)| fam == PLATFORM && *gid != 0)
            && !b_cross.iter().any(|(fam, _)| fam == "IBM Plex Mono"),
        "bundled IBM Plex Mono U+274C must route to {PLATFORM}: {b_cross:?}"
    );
    for sample in ["\u{2600}", "\u{2764}"] {
        let (b_text, _, _) = glyph_signature(&mut bundled, sample, &[], style);
        assert!(b_text.iter().all(|(fam, gid)| fam == "Inter" && *gid != 0), "{sample:?}: {b_text:?}");
    }
    bundled.font_state.system_fonts = Some(false);
    bundled.drop_shaped();
    assert!(bundled.font_state.fallback_emoji_families().is_empty());
    let (sun_off, _, _) = glyph_signature(&mut bundled, "\u{2600}\u{FE0F}", &[], style);
    assert!(
        sun_off.iter().all(|(fam, _)| fam == "Inter") && sun_off.iter().any(|(_, gid)| *gid != 0),
        "U+2600 U+FE0F must stay on Inter when system_fonts is false: {sun_off:?}"
    );
    let (cross_off, _, _) = glyph_signature(&mut bundled, "\u{274C}", &[], style.mono());
    assert!(
        cross_off.iter().all(|(fam, _)| fam == "IBM Plex Mono")
            && cross_off.iter().any(|(_, gid)| *gid != 0),
        "U+274C must stay on IBM Plex Mono when system_fonts is false: {cross_off:?}"
    );
    bundled.font_state.system_fonts = None;
    assert_eq!(bundled.font_state.fallback_emoji_families(), &[PLATFORM][..]);
}

/// Inline `SpanFamily::Named` colour fonts outrank `"Rune Platform"`, inline named monochrome
/// base stacks remain intact behind the emoji fallback, and coalesced adjacent emoji split at
/// sans/mono and `SpanFamily::Named` grapheme boundaries without splitting mid-grapheme.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
#[test]
fn route_emoji_preserves_inline_named_span_color_and_splits_family_boundaries() {
    use crate::fonts::web_fallback::PLATFORM_FAMILY_NAME as PLATFORM;

    if !crate::system_fonts_enabled() {
        return;
    }

    let mock_sans = make_test_font("Mock Sans", &[' ', 'a', '\u{2600}', '\u{274C}'], false);
    let mock_mono = make_test_font("Mock Mono", &[' ', 'a', '\u{2600}', '\u{274C}'], false);
    let span_color = make_test_font("Span Color Emoji", &['\u{2600}', '\u{274C}'], true);
    let sans_color = make_test_font("Sans Color Emoji", &['\u{2600}', '\u{274C}'], true);
    let mono_color = make_test_font("Mono Color Emoji", &['\u{2600}', '\u{274C}'], true);
    let sys_other = make_test_font("Sys Other Emoji", &['\u{1F600}'], true);
    let platform = make_test_font(PLATFORM, &['\u{2600}', '\u{274C}', '\u{1F600}'], false);
    let style = TextStyle::new(16.0, 400.0);

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .system_fonts(true)
            .with_font(mock_sans)
            .with_font(mock_mono)
            .with_font(span_color)
            .with_font(sans_color)
            .with_font(mono_color)
            .with_font(sys_other)
            .families("Mock Sans", "Mock Mono"),
    );
    register_test_font(&mut ts, platform);
    ts.font_state.fallbacks.platform_emoji_fallback = true;
    ts.font_state.fallbacks.symbols = true;
    ts.font_state.fallbacks.asked.extend(['\u{FE0F}', '\u{2600}', '\u{274C}', '\u{1F600}']);

    // Inline `SpanFamily::Named` colour font outranks both leading monochrome "Mock Sans" and
    // "Rune Platform", while an unstyled emoji in the same paragraph still uses "Rune Platform".
    let text = "a \u{2600}\u{FE0F} \u{274C}";
    let sun_start = "a ".len();
    let sun_end = sun_start + "\u{2600}\u{FE0F}".len();
    let cross_start = sun_end + " ".len();
    let cross_end = cross_start + "\u{274C}".len();
    let span_styles = [SpanStyle::new(sun_start, sun_end).family("Mock Sans, \"Span Color Emoji\"")];
    let layout = ts.layout_rich_styled(
        text,
        &[],
        &span_styles,
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&layout, sun_start..sun_end), ["Span Color Emoji"]);
    assert_eq!(families_covering_range(&layout, cross_start..cross_end), [PLATFORM]);

    // Adjacent sans + `SpanFamily::Named` emoji (no space) split at the boundary.
    let adj = "\u{2600}\u{FE0F}\u{274C}";
    let mid = "\u{2600}\u{FE0F}".len();
    let adj_span_styles = [SpanStyle::new(mid, adj.len()).family("Span Color Emoji")];
    let adj_span_layout = ts.layout_rich_styled(
        adj,
        &[],
        &adj_span_styles,
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&adj_span_layout, 0..mid), [PLATFORM]);
    assert_eq!(families_covering_range(&adj_span_layout, mid..adj.len()), ["Span Color Emoji"]);

    // Adjacent sans + mono emoji (no space) split at the boundary instead of forcing mono on both.
    ts.apply_families("Mock Sans, \"Sans Color Emoji\"", "Mock Mono, \"Mono Color Emoji\"");
    let adj_mono_spans = [Span::new(mid, adj.len()).mono()];
    let adj_mono_layout = ts.layout_rich_styled(
        adj,
        &adj_mono_spans,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&adj_mono_layout, 0..mid), ["Sans Color Emoji"]);
    assert_eq!(families_covering_range(&adj_mono_layout, mid..adj.len()), ["Mono Color Emoji"]);

    // A mid-grapheme span cut advances to the next grapheme start so the first cluster stays
    // intact while a trailing emoji still picks up the new family.
    let sun = "\u{2600}\u{FE0F}";
    let fe0f_off = "\u{2600}".len();
    let mid_cut_spans = [Span::new(fe0f_off, sun.len()).mono()];
    let mid_cut_layout = ts.layout_rich_styled(
        sun,
        &mid_cut_spans,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&mid_cut_layout, 0..sun.len()), ["Sans Color Emoji"]);

    let mid_adj_mono = [Span::new(fe0f_off, adj.len()).mono()];
    let mid_adj_mono_layout = ts.layout_rich_styled(
        adj,
        &mid_adj_mono,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&mid_adj_mono_layout, 0..mid), ["Sans Color Emoji"]);
    assert_eq!(families_covering_range(&mid_adj_mono_layout, mid..adj.len()), ["Mono Color Emoji"]);

    let mid_adj_named = [SpanStyle::new(fe0f_off, adj.len()).family("Span Color Emoji")];
    let mid_adj_named_layout = ts.layout_rich_styled(
        adj,
        &[],
        &mid_adj_named,
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&mid_adj_named_layout, 0..mid), ["Sans Color Emoji"]);
    assert_eq!(families_covering_range(&mid_adj_named_layout, mid..adj.len()), ["Span Color Emoji"]);

    // When the fallback emoji family lacks a glyph inside a monochrome named span, fallback keeps
    // the span's own base family ("Mock Mono") instead of dropping back to paragraph "Mock Sans".
    ts.apply_families("Mock Sans", "Mock Mono");
    ts.font_state.emoji = Some("Sys Other Emoji");
    let mono_named = [SpanStyle::new(0, sun.len()).family("Mock Mono")];
    let mono_named_layout = ts.layout_rich_styled(
        sun,
        &[],
        &mono_named,
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering_range(&mono_named_layout, 0..sun.len()), ["Mock Mono"]);
}
