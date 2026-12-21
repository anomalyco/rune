//! `set_system_fonts(false)` keeps text to the registered fonts. Lives in its own integration
//! test binary so the process-wide switch never reaches the unit tests that load system fonts.

use rune_core::tok::{Family, TextStyle};
use rune_text::{TextSystem, family_coverage, family_maps, measure, prewarm_system_fonts, set_system_fonts, system_fonts_enabled};

const INTER: &[u8] = include_bytes!("../../rune/assets/Inter-Regular.ttf");

#[test]
fn system_fonts_off_measures_with_registered_fonts_only() {
    set_system_fonts(false);
    assert!(!system_fonts_enabled());
    prewarm_system_fonts();
    assert_eq!(family_coverage("Arial", &['a']), None);
    assert_eq!(family_coverage("DejaVu Sans", &[]), None);
    assert_eq!(family_maps("Helvetica", 'a'), None);
    let _text = TextSystem::new(&[INTER], ("Inter", "ui-monospace"));
    let sans = TextStyle::new(14.0, 400.0);
    let sample = "iiii mmmm 0123";
    let width = measure(sample, &[], sans, None).0;
    assert!(width > 0.0);
    // `ui-monospace` and an installed family name no system font behind them: both are Inter.
    assert_eq!(measure(sample, &[], sans.family(Family::Mono), None).0, width);
    assert_eq!(measure(sample, &[], sans.family(Family::SystemMono), None).0, width);
    assert_eq!(measure(sample, &[], sans.family(Family::Named("DejaVu Sans Mono")), None).0, width);
    assert_eq!(measure(sample, &[], sans.family(Family::Named("Courier New")), None).0, width);
    // Characters Inter lacks load no fallback and still measure.
    assert!(measure("\u{4e2d}\u{6587} \u{2713} \u{1F600}", &[], sans, None).0 > 0.0);
}

const PLEX: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

/// Clones `PLEX` with a synthetic family name and format-12 `cmap` mapping `codepoints`.
fn make_sfnt(family: &str, codepoints: &[char]) -> Vec<u8> {
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in PLEX[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, PLEX[off..off + len].to_vec()));
    }
    let ps_name: String = family.chars().filter(|c| !c.is_whitespace()).collect();
    let entries: [(u16, &str); 5] = [
        (1, family),
        (2, "Regular"),
        (4, family),
        (6, &ps_name),
        (16, family),
    ];
    let mut name_table = Vec::new();
    let mut strings = Vec::new();
    name_table.extend_from_slice(&0u16.to_be_bytes());
    name_table.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    name_table.extend_from_slice(&((6 + 12 * entries.len()) as u16).to_be_bytes());
    for (id, s) in entries {
        let at = strings.len() as u16;
        for u in s.encode_utf16() {
            strings.extend_from_slice(&u.to_be_bytes());
        }
        let len = strings.len() as u16 - at;
        for v in [3u16, 1, 0x0409, id, len, at] {
            name_table.extend_from_slice(&v.to_be_bytes());
        }
    }
    name_table.extend_from_slice(&strings);
    if let Some((_, data)) = tables.iter_mut().find(|(t, _)| t == b"name") {
        *data = name_table;
    }
    let mut cps: Vec<u32> = codepoints.iter().map(|&c| c as u32).collect();
    cps.sort_unstable();
    cps.dedup();
    let sub_len = (16 + 12 * cps.len()) as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    for v in [sub_len, 0, cps.len() as u32] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    for (i, cp) in cps.into_iter().enumerate() {
        for v in [cp, cp, (i + 1) as u32] {
            cmap.extend_from_slice(&v.to_be_bytes());
        }
    }
    if let Some((_, data)) = tables.iter_mut().find(|(t, _)| t == b"cmap") {
        *data = cmap;
    }
    tables.sort_by_key(|(t, _)| *t);
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    let n = tables.len() as u16;
    let entry_selector = (15 - n.leading_zeros()) as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = n * 16 - search_range;
    for v in [n, search_range, entry_selector, range_shift] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut offset = 12 + 16 * tables.len() as u32;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() as u32).div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    out
}

fn families_of(layout: &rune_text::BrokenParagraph) -> Vec<String> {
    use rune_font::{FontRef, name_id};
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let rune_text::PositionedItem::GlyphRun(gr) = item else { continue };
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
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

#[test]
fn system_fonts_off_disables_platform_emoji_fallback() {
    use rune_text_fonts::fonts::FontState;
    use rune_text_fonts::fonts::blob::FontBlob;
    use rune_text_fonts::fonts::web_fallback::PLATFORM_FAMILY_NAME as PLATFORM;

    set_system_fonts(false);
    assert!(!system_fonts_enabled());

    let platform = make_sfnt(PLATFORM, &['\u{2600}', '\u{274C}']);
    let mut state = FontState::empty();
    state.fonts.register_fonts(FontBlob::from_vec(platform.clone()), None);
    assert!(state.fonts.family_id(PLATFORM).is_some());
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
    {
        state.fallbacks.platform_emoji_fallback = true;
    }
    assert!(!state.allows_system_fonts());
    assert!(state.fallback_emoji_families().is_empty());
    assert!(state.fallback_emoji_families_with(true).is_empty());

    let mut ts = TextSystem::with_config(
        rune_text::FontConfig::new()
            .bundled_fonts(false)
            .with_font(INTER.to_vec())
            .with_font(PLEX.to_vec())
            .with_font(platform)
            .families("Inter", "IBM Plex Mono"),
    );
    let style = TextStyle::new(16.0, 400.0);
    let sun = ts.layout_rich("\u{2600}\u{FE0F}", &[], style, 1.0, None);
    assert_eq!(families_of(&sun), ["Inter"]);
    let cross = ts.layout_rich("\u{274C}", &[], style.mono(), 1.0, None);
    assert_eq!(families_of(&cross), ["IBM Plex Mono"]);
}
