use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};

use crate::fonts::on_demand::{FetchStatus, LazyFont, LocalOnDemand, OnDemandState};
use crate::fonts_tests::system_fonts::tests::make_test_font;
use crate::{FontConfig, RichLayoutOptions, Span, SpanFamily, SpanStyle, TextSystem};

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

fn isolated_inter_system() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .system_fonts(false)
            .with_font(INTER_REGULAR.to_vec())
            .families("Inter", "Inter"),
    )
}

fn attach_local_on_demand(
    ts: &mut TextSystem,
    fonts: Vec<LazyFont>,
) -> Arc<Mutex<Vec<String>>> {
    let fetched = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&fetched);
    let mut state = OnDemandState::default();
    for font in fonts {
        state.register(font);
    }
    ts.font_state.local_on_demand = Some(Box::new(LocalOnDemand {
        state,
        fetcher: Some(Arc::new(move |url: &str| {
            recorded.lock().unwrap().push(url.to_owned());
        })),
    }));
    fetched
}

fn complete_local_load(
    ts: &mut TextSystem,
    url: &str,
    bytes: Vec<u8>,
    wake_count: &AtomicUsize,
) -> bool {
    let families = ts.add_font_bytes(bytes);
    if families.is_empty() {
        fail_local_load(ts, url);
        return false;
    }
    let Some(local) = ts.font_state.local_on_demand.as_deref_mut() else {
        return false;
    };
    let fb_grew = local.state.mark_loaded(url, families);
    if fb_grew {
        ts.drop_shaped();
    }
    wake_count.fetch_add(1, Ordering::AcqRel);
    true
}

fn fail_local_load(ts: &mut TextSystem, url: &str) {
    if let Some(local) = ts.font_state.local_on_demand.as_deref_mut() {
        local.state.mark_failed(url);
    }
}

fn glyph_ids_for(
    ts: &mut TextSystem,
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    style: TextStyle,
) -> Vec<(u32, String)> {
    let layout = ts.layout_rich_styled(
        text,
        spans,
        span_styles,
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                let font = gr.run().font();
                let face = rune_font::FontRef::from_index(font.blob.as_ref(), font.index).ok();
                let name = face
                    .and_then(|f| f.name().ok())
                    .and_then(|n| {
                        n.localized_strings(rune_font::name_id::FAMILY)
                            .english_or_first()
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                for g in gr.glyphs() {
                    out.push((g.id, name.clone()));
                }
            }
        }
    }
    out
}

#[test]
fn lazy_font_builders_and_normalization() {
    let f = LazyFont::for_family("Brand Display", "fonts/display.woff2")
        .with_weight_range(600.0..=800.0)
        .with_italic(true)
        .with_unicode_ranges([0x0020..=0x007E]);
    assert_eq!(f.family.as_deref(), Some("Brand Display"));
    assert_eq!(f.url, "fonts/display.woff2");
    assert!(f.matches_weight(700.0));
    assert!(!f.matches_weight(400.0));
    assert!(!f.matches_weight(f32::NAN));
    assert!(f.matches_italic(true));
    assert!(!f.matches_italic(false));
    assert!(f.matches_char('A'));
    assert!(!f.matches_char('世'));

    let mut state = OnDemandState::default();
    assert!(!state.register(LazyFont::for_family("Brand", "   ")));
    assert!(!state.register(LazyFont::for_ranges("fonts/empty.woff2", [])));
    assert!(!state.register(LazyFont::for_family("   ", "fonts/empty-family.woff2")));
    assert!(!state.register(LazyFont::for_family("BadWeight", "fonts/nan.woff2").with_weight(f32::NAN)));
    assert!(!state.has_idle());

    // Inverted weight range normalizes cleanly and duplicate case-insensitive rules deduplicate.
    assert!(state.register(
        LazyFont::for_family("Brand Display", "fonts/brand.woff2").with_weight_range(800.0..=600.0)
    ));
    assert!(!state.register(
        LazyFont::for_family("brand display", "fonts/brand.woff2").with_weight_range(600.0..=800.0)
    ));
    assert!(state.has_idle());
    assert_eq!(state.status_of("fonts/brand.woff2"), Some(FetchStatus::Idle));
}

#[test]
fn state_machine_deduplicates_concurrent_and_failed_requests() {
    let state = Mutex::new(OnDemandState::default());
    {
        let mut s = state.lock().unwrap();
        assert!(s.register(LazyFont::for_family("ConcurrentFace", "fonts/concurrent.woff2")));
        assert!(s.register(LazyFont::for_family("FailFace", "fonts/fail.woff2")));
    }

    // 8 threads race to claim the same URL; exactly one must win `Idle -> Loading`.
    let won = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let mut s = state.lock().unwrap();
                if s.mark_loading(0).is_some() {
                    won.fetch_add(1, Ordering::AcqRel);
                }
            });
        }
    });
    assert_eq!(won.load(Ordering::Acquire), 1, "concurrent requests must deduplicate to 1 fetch");

    let mut s = state.lock().unwrap();
    assert_eq!(s.status_of("fonts/concurrent.woff2"), Some(FetchStatus::Loading));
    assert_eq!(s.mark_loading(0), None, "in-flight URL must not re-fetch");

    let fb_grew = s.mark_loaded("fonts/concurrent.woff2", vec!["ConcurrentFace".into()]);
    assert!(!fb_grew, "named family rule does not inject into global fallback list");
    assert_eq!(s.status_of("fonts/concurrent.woff2"), Some(FetchStatus::Loaded));
    assert_eq!(s.mark_loading(0), None, "loaded URL must not re-fetch");

    assert_eq!(s.mark_loading(1).as_deref(), Some("fonts/fail.woff2"));
    s.mark_failed("fonts/fail.woff2");
    assert_eq!(s.status_of("fonts/fail.woff2"), Some(FetchStatus::Failed));
    assert_eq!(s.mark_loading(1), None, "failed URL must not retry-loop");
    assert!(!s.has_idle());
}

#[test]
fn registered_lazy_family_stays_unfetched_until_referenced_then_upgrades() {
    let mut ts = isolated_inter_system();
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![LazyFont::for_family("Brand Display", "fonts/brand-display.woff2")],
    );
    let wakes = AtomicUsize::new(0);
    let sans = TextStyle::new(16.0, 400.0);
    let named = sans.family(Family::Named("Brand Display"));

    // Unrelated Inter runs never trigger the lazy family.
    let initial = glyph_ids_for(&mut ts, "Hello world", &[], &[], sans);
    assert!(!initial.is_empty());
    assert!(fetched.lock().unwrap().is_empty(), "lazy family must stay unfetched until referenced");
    assert_eq!(
        ts.font_state.local_on_demand.as_ref().unwrap().state.status_of("fonts/brand-display.woff2"),
        Some(FetchStatus::Idle)
    );

    // First run referencing "Brand Display" fires exactly one fetch.
    let before = glyph_ids_for(&mut ts, "Title", &[], &[], named);
    assert!(before.iter().all(|(_, f)| f == "Inter"));
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/brand-display.woff2"]);
    assert_eq!(
        ts.font_state.local_on_demand.as_ref().unwrap().state.status_of("fonts/brand-display.woff2"),
        Some(FetchStatus::Loading)
    );

    // Subsequent shaping while in flight must deduplicate and not re-fetch.
    let while_loading = glyph_ids_for(&mut ts, "Second title", &[], &[], named);
    assert!(!while_loading.is_empty());
    assert_eq!(fetched.lock().unwrap().len(), 1, "in-flight lazy family must not re-fetch");

    // Completing the load installs the face, bumps text_epoch, fires wake, and upgrades glyphs.
    let epoch_before = ts.text_epoch();
    let font_bytes = make_test_font("Brand Display", &['T', 'i', 't', 'l', 'e'], false);
    assert!(complete_local_load(&mut ts, "fonts/brand-display.woff2", font_bytes, &wakes));
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_ne!(ts.text_epoch(), epoch_before, "loading face must bump text_epoch");

    let upgraded = glyph_ids_for(&mut ts, "Title", &[], &[], named);
    assert!(!upgraded.is_empty());
    assert!(
        upgraded.iter().all(|(gid, f)| *gid != 0 && f == "Brand Display"),
        "loaded face must upgrade shaped run cleanly: {upgraded:?}"
    );
    assert_eq!(fetched.lock().unwrap().len(), 1, "loaded family must never re-fetch");
}

#[test]
fn weight_italic_and_span_predicates_gate_on_demand_fetch() {
    let mut ts = isolated_inter_system();
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![
            LazyFont::for_family("Brand", "fonts/brand-bold.woff2")
                .with_weight_range(600.0..=900.0)
                .with_italic(false),
            LazyFont::for_family("Brand", "fonts/brand-italic.woff2").with_italic(true),
            LazyFont::for_family("Span Display", "fonts/span-display.woff2"),
        ],
    );
    let base_brand = TextStyle::new(14.0, 400.0).family(Family::Named("Brand"));

    // Regular upright 400 matches neither bold nor italic nor Span Display.
    let regular = glyph_ids_for(&mut ts, "Hello world", &[], &[], base_brand);
    assert!(!regular.is_empty());
    assert!(fetched.lock().unwrap().is_empty());

    // Bold span triggers only the bold URL.
    let bold_spans = [Span::new(6, 11).weight(700.0)];
    let bold_res = glyph_ids_for(&mut ts, "Hello world", &bold_spans, &[], base_brand);
    assert!(!bold_res.is_empty());
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/brand-bold.woff2"]);

    // Italic span triggers only the italic URL.
    let italic_spans = [Span::new(0, 5).italic()];
    let italic_res = glyph_ids_for(&mut ts, "Hello world", &italic_spans, &[], base_brand);
    assert!(!italic_res.is_empty());
    assert_eq!(
        *fetched.lock().unwrap(),
        vec!["fonts/brand-bold.woff2", "fonts/brand-italic.woff2"]
    );

    // Per-span SpanStyle family triggers Span Display even when base family is Inter.
    let span_styles = [SpanStyle::new(6, 11).font_family(SpanFamily::Named("Span Display".into()))];
    let styled_res = glyph_ids_for(
        &mut ts,
        "Hello world",
        &[],
        &span_styles,
        TextStyle::new(14.0, 400.0),
    );
    assert!(!styled_res.is_empty());
    assert_eq!(
        *fetched.lock().unwrap(),
        vec![
            "fonts/brand-bold.woff2",
            "fonts/brand-italic.woff2",
            "fonts/span-display.woff2",
        ]
    );
}

#[test]
fn unicode_range_fallback_fetches_once_on_uncovered_cjk_and_upgrades() {
    let mut ts = isolated_inter_system();
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![LazyFont::for_ranges("fonts/noto-cjk.woff2", [0x4E00..=0x9FFF])],
    );
    let wakes = AtomicUsize::new(0);
    let sans = TextStyle::new(16.0, 400.0);

    // Pure Latin text is covered by Inter: CJK font stays Idle and unfetched.
    let latin = glyph_ids_for(&mut ts, "Hello Latin 123", &[], &[], sans);
    assert!(latin.iter().all(|(gid, _)| *gid != 0));
    assert!(fetched.lock().unwrap().is_empty());

    // First CJK run has uncovered code points in 0x4E00..=0x9FFF -> exactly one fetch.
    let before = glyph_ids_for(&mut ts, "世界", &[], &[], sans);
    assert!(before.iter().any(|(gid, _)| *gid == 0), "uncovered CJK must fall back before load");
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/noto-cjk.woff2"]);

    // Repeat CJK shaping while loading must deduplicate.
    let repeat = glyph_ids_for(&mut ts, "漢字", &[], &[], sans);
    assert!(!repeat.is_empty());
    assert_eq!(fetched.lock().unwrap().len(), 1);

    // Deliver CJK font: installs face, exposes fallback family, bumps epoch, wakes, upgrades.
    let epoch_before = ts.text_epoch();
    let cjk_bytes = make_test_font("Test CJK", &['世', '界', '漢', '字'], false);
    assert!(complete_local_load(&mut ts, "fonts/noto-cjk.woff2", cjk_bytes, &wakes));
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_ne!(ts.text_epoch(), epoch_before);

    let after = glyph_ids_for(&mut ts, "世界", &[], &[], sans);
    assert_eq!(after.len(), 2);
    assert!(
        after.iter().all(|(gid, f)| *gid != 0 && f == "Test CJK"),
        "CJK glyphs must upgrade to fetched fallback face: {after:?}"
    );
    assert_eq!(fetched.lock().unwrap().len(), 1);
}

#[test]
fn named_family_unicode_range_subset_fetches_only_when_uncovered() {
    let mut ts = isolated_inter_system();
    let latin_subset = make_test_font("Subset Brand", &['A', 'B', ' '], false);
    assert_eq!(ts.add_font_bytes(latin_subset), vec!["Subset Brand"]);

    let fetched = attach_local_on_demand(
        &mut ts,
        vec![
            LazyFont::for_family("Subset Brand", "fonts/subset-greek.woff2")
                .with_unicode_ranges([0x0370..=0x03FF]),
        ],
    );
    let wakes = AtomicUsize::new(0);
    let style = TextStyle::new(16.0, 400.0).family(Family::Named("Subset Brand"));

    // Covered Latin subset never triggers the Greek subset fetch.
    let latin_only = glyph_ids_for(&mut ts, "AB", &[], &[], style);
    assert!(latin_only.iter().all(|(gid, f)| *gid != 0 && f == "Subset Brand"));
    assert!(fetched.lock().unwrap().is_empty());

    // Shaping Greek 'Ω' (U+03A9) triggers the Greek subset fetch once.
    let mixed_before = glyph_ids_for(&mut ts, "A Ω", &[], &[], style);
    assert!(!mixed_before.is_empty());
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/subset-greek.woff2"]);

    let greek_subset = make_test_font("Subset Brand", &['Ω'], false);
    assert!(complete_local_load(&mut ts, "fonts/subset-greek.woff2", greek_subset, &wakes));
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    let mixed_after = glyph_ids_for(&mut ts, "A Ω", &[], &[], style);
    assert!(
        mixed_after.iter().all(|(gid, f)| *gid != 0 && f == "Subset Brand"),
        "both Latin and Greek subsets must coexist cleanly: {mixed_after:?}"
    );
}

#[test]
fn fetch_failure_and_corrupt_payload_do_not_retry_loop() {
    let mut ts = isolated_inter_system();
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![
            LazyFont::for_family("Missing Family", "fonts/404.woff2"),
            LazyFont::for_ranges("fonts/corrupt-cjk.woff2", [0x4E00..=0x9FFF]),
        ],
    );
    let wakes = AtomicUsize::new(0);
    let missing_style = TextStyle::new(14.0, 400.0).family(Family::Named("Missing Family"));
    let cjk_style = TextStyle::new(14.0, 400.0);

    let first_missing = glyph_ids_for(&mut ts, "Missing", &[], &[], missing_style);
    assert!(!first_missing.is_empty());
    let first_cjk = glyph_ids_for(&mut ts, "世界", &[], &[], cjk_style);
    assert!(!first_cjk.is_empty());
    assert_eq!(
        *fetched.lock().unwrap(),
        vec!["fonts/404.woff2", "fonts/corrupt-cjk.woff2"]
    );

    let epoch_before = ts.text_epoch();
    fail_local_load(&mut ts, "fonts/404.woff2");
    assert!(!complete_local_load(
        &mut ts,
        "fonts/corrupt-cjk.woff2",
        b"not a valid sfnt".to_vec(),
        &wakes,
    ));
    assert_eq!(wakes.load(Ordering::Acquire), 0, "failed loads must not wake");
    assert_eq!(ts.text_epoch(), epoch_before, "failed loads must not bump text_epoch");

    // Repeated shaping must never retry failed URLs.
    for _ in 0..4 {
        let m = glyph_ids_for(&mut ts, "Missing again", &[], &[], missing_style);
        let c = glyph_ids_for(&mut ts, "漢字", &[], &[], cjk_style);
        assert!(!m.is_empty());
        assert!(!c.is_empty());
    }
    assert_eq!(
        fetched.lock().unwrap().len(),
        2,
        "failed URLs must never retry-loop"
    );
}

#[test]
fn configured_emoji_family_skips_plain_text_and_fetches_on_emoji() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .system_fonts(false)
            .with_font(INTER_REGULAR.to_vec())
            .families("Inter", "Inter")
            .emoji_family("App Emoji"),
    );
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![LazyFont::for_family("App Emoji", "fonts/app-emoji.woff2")],
    );
    let wakes = AtomicUsize::new(0);
    let sans = TextStyle::new(16.0, 400.0);

    // Plain ASCII and Latin/text-presentation runs must never fetch the fallback emoji font.
    let ascii = glyph_ids_for(&mut ts, "Hello world", &[], &[], sans);
    assert!(!ascii.is_empty());
    let latin = glyph_ids_for(&mut ts, "Café — plain text ☺\u{FE0E}", &[], &[], sans);
    assert!(!latin.is_empty());
    assert!(
        fetched.lock().unwrap().is_empty(),
        "plain ASCII/Latin shaping must trigger 0 emoji fetches"
    );
    assert_eq!(
        ts.font_state.local_on_demand.as_ref().unwrap().state.status_of("fonts/app-emoji.woff2"),
        Some(FetchStatus::Idle)
    );

    // A segment containing an emoji grapheme triggers the configured emoji family fetch once.
    let before = glyph_ids_for(&mut ts, "Launch 🚀", &[], &[], sans);
    assert!(!before.is_empty());
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/app-emoji.woff2"]);
    assert_eq!(
        ts.font_state.local_on_demand.as_ref().unwrap().state.status_of("fonts/app-emoji.woff2"),
        Some(FetchStatus::Loading)
    );

    // Completing the load installs the emoji font and upgrades the emoji run cleanly.
    let epoch_before = ts.text_epoch();
    let emoji_bytes = make_test_font("App Emoji", &['🚀'], true);
    assert!(complete_local_load(&mut ts, "fonts/app-emoji.woff2", emoji_bytes, &wakes));
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_ne!(ts.text_epoch(), epoch_before);

    let upgraded = glyph_ids_for(&mut ts, "Launch 🚀", &[], &[], sans);
    assert!(
        upgraded.iter().any(|(gid, f)| *gid != 0 && f == "App Emoji"),
        "loaded emoji face must upgrade emoji run cleanly: {upgraded:?}"
    );
    assert!(
        upgraded.iter().any(|(gid, f)| *gid != 0 && f == "Inter"),
        "plain ASCII prefix must stay on Inter: {upgraded:?}"
    );
    assert_eq!(fetched.lock().unwrap().len(), 1);
}

#[test]
fn explicitly_requested_emoji_family_and_quoted_emoji_list_gate_correctly() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .system_fonts(false)
            .with_font(INTER_REGULAR.to_vec())
            .families("Inter", "Inter")
            .emoji_family(r#""App Emoji", "Backup Emoji""#),
    );
    let fetched = attach_local_on_demand(
        &mut ts,
        vec![
            LazyFont::for_family("App Emoji", "fonts/app-emoji.woff2"),
            LazyFont::for_family("Backup Emoji", "fonts/backup-emoji.woff2"),
        ],
    );
    let sans = TextStyle::new(16.0, 400.0);

    // Plain ASCII with default sans stack fetches neither fallback emoji family.
    let ascii = glyph_ids_for(&mut ts, "Plain ASCII", &[], &[], sans);
    assert!(!ascii.is_empty());
    assert!(fetched.lock().unwrap().is_empty());

    // Explicitly requesting the emoji family on plain ASCII fetches that requested family.
    let explicit = sans.family(Family::Named("App Emoji"));
    let named = glyph_ids_for(&mut ts, "Explicit", &[], &[], explicit);
    assert!(!named.is_empty());
    assert_eq!(*fetched.lock().unwrap(), vec!["fonts/app-emoji.woff2"]);

    // An emoji segment also resolves the quoted CSS list fallback family.
    let emoji = glyph_ids_for(&mut ts, "🚀", &[], &[], sans);
    assert!(!emoji.is_empty());
    assert_eq!(
        *fetched.lock().unwrap(),
        vec!["fonts/app-emoji.woff2", "fonts/backup-emoji.woff2"]
    );
}