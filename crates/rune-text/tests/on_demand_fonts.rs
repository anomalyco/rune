//! Process-wide on-demand font registration, deduplicated fetch hook, `font_epoch()` upgrade,
//! and failure latching. Lives in its own integration test binary so process-wide `add_font`
//! registrations never race with parallel unit tests asserting a stable `font_epoch()`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::tok::{Family, TextStyle};
use rune_text::{
    TextSystem, font_epoch, on_demand, register_lazy_font, register_lazy_font_for,
    set_system_fonts,
};

const INTER: &[u8] = include_bytes!("../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

/// Builds a minimal valid SFNT face cloned from `PLEX` with a single-character `cmap` and
/// custom family name for verifying Unicode-range fallback upgrades end-to-end.
fn make_single_char_sfnt(family: &str, ch: char) -> Vec<u8> {
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in PLEX[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, PLEX[off..off + len].to_vec()));
    }

    // Replace `name` with family name records (IDs 1, 4, 6, 16) + Regular (ID 2).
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

    // Replace `cmap` with format 12 mapping only `ch` to glyph ID 1.
    let cp = ch as u32;
    let mut cmap = Vec::with_capacity(48);
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, 1, cp, cp, 1] {
        cmap.extend_from_slice(&v.to_be_bytes());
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

#[test]
fn global_on_demand_fetch_deduplicates_upgrades_epoch_and_handles_failure() {
    set_system_fonts(false);
    let fetches: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fetches_hook = Arc::clone(&fetches);
    let wakes = Arc::new(AtomicUsize::new(0));

    let epoch0 = font_epoch();
    assert!(register_lazy_font("IBM Plex Mono", "https://cdn.example/plex.ttf"));
    assert!(register_lazy_font_for("https://cdn.example/cjk.ttf", [0x4E00..=0x9FFF]));
    assert!(register_lazy_font("Broken Face", "https://cdn.example/404.ttf"));
    assert_eq!(font_epoch(), epoch0, "registration alone must not advance font_epoch");

    on_demand::set_fetcher(Arc::new(move |url: &str| {
        fetches_hook.lock().unwrap().push(url.to_owned());
    }));

    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let sans = TextStyle::new(14.0, 400.0);
    let plex_named = sans.family(Family::Named("IBM Plex Mono"));
    let broken_named = sans.family(Family::Named("Broken Face"));

    // Plain Inter run triggers zero fetches.
    let latin_layout = ts.layout_rich("Hello world", &[], sans, 1.0, None);
    assert!(latin_layout.width() > 0.0);
    assert!(fetches.lock().unwrap().is_empty());

    // First run referencing "IBM Plex Mono" triggers one fetch; concurrent/repeat run deduplicates.
    let before_plex = ts.layout_rich("iiiiiiiiii", &[], plex_named, 1.0, None);
    assert_eq!(*fetches.lock().unwrap(), vec!["https://cdn.example/plex.ttf"]);
    let dup_plex = ts.layout_rich("mmmmmmmmmm", &[], plex_named, 1.0, None);
    assert!(dup_plex.width() > 0.0);
    assert_eq!(fetches.lock().unwrap().len(), 1);

    // Completing the load installs PLEX via add_font, advances font_epoch, wakes, and upgrades.
    let installed = on_demand::complete_load("https://cdn.example/plex.ttf", PLEX.to_vec());
    assert!(installed);
    wakes.fetch_add(1, Ordering::AcqRel);
    let epoch1 = font_epoch();
    assert_ne!(epoch1, epoch0, "loaded on-demand face must bump font_epoch");
    assert!(ts.families_behind());
    assert!(ts.follow_full_faces());
    let after_plex = ts.layout_rich("iiiiiiiiii", &[], plex_named, 1.0, None);
    assert!(
        (after_plex.width() - before_plex.width()).abs() > 1.0,
        "monospace IBM Plex Mono must replace proportional Inter fallback width"
    );
    assert_eq!(ts.resolved_family(Family::Named("IBM Plex Mono")).as_deref(), Some("IBM Plex Mono"));

    // Uncovered CJK character triggers one fetch for cjk.ttf, then upgrades fallback stack.
    let before_cjk = ts.layout_rich("世", &[], sans, 1.0, None);
    assert!(before_cjk.lines().next().is_some());
    assert_eq!(
        *fetches.lock().unwrap(),
        vec!["https://cdn.example/plex.ttf", "https://cdn.example/cjk.ttf"]
    );
    let cjk_bytes = make_single_char_sfnt("Global CJK Fallback", '世');
    assert!(on_demand::complete_load("https://cdn.example/cjk.ttf", cjk_bytes));
    wakes.fetch_add(1, Ordering::AcqRel);
    let epoch2 = font_epoch();
    assert_ne!(epoch2, epoch1, "loaded fallback face must bump font_epoch");
    assert!(ts.families_behind());
    assert!(ts.follow_full_faces());
    assert!(ts.follow_chosen());
    let after_cjk = ts.layout_rich("世", &[], sans, 1.0, None);
    let mut cjk_gids = Vec::new();
    for line in after_cjk.lines() {
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                cjk_gids.extend(gr.glyphs().map(|g| g.id));
            }
        }
    }
    assert_eq!(cjk_gids, vec![1], "CJK glyph must upgrade from .notdef to loaded fallback face");

    // Failed fetch does not advance font_epoch, does not wake, and never retries.
    let broken_before = ts.layout_rich("Missing", &[], broken_named, 1.0, None);
    assert!(broken_before.width() > 0.0);
    assert_eq!(fetches.lock().unwrap().len(), 3);
    on_demand::fail_load("https://cdn.example/404.ttf");
    assert_eq!(font_epoch(), epoch2);
    assert_eq!(wakes.load(Ordering::Acquire), 2);
    for _ in 0..3 {
        let retry = ts.layout_rich("Still missing", &[], broken_named, 1.0, None);
        assert!(retry.width() > 0.0);
    }
    assert_eq!(fetches.lock().unwrap().len(), 3, "failed URL must never retry-loop");
}