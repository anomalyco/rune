use std::path::PathBuf;
use std::sync::Arc;

use crate::{FontBlob as Blob, Language, PositionedItem};

use super::*;
use crate::fonts::full_faces::TestFaceRegistry;
use crate::fonts_tests::system_fonts::tests::make_test_font;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn isolated_inter_ts(system_fonts: bool) -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "Inter")
            .system_fonts(system_fonts),
    )
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn as_paragraphs(tl: &TextLayout) -> &Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected TextLayout::Paragraphs"),
    }
}

fn settle_pl(ts: &mut TextSystem, tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => two_splice_tests::finish_fill(ts, pl),
        _ => panic!("expected TextLayout::Paragraphs"),
    }
}

fn layout_ptrs(pl: &ParagraphLayout) -> Vec<usize> {
    pl.paragraphs
        .iter()
        .map(|p| Rc::as_ptr(&p.layout).addr())
        .collect()
}

fn layout_weaks(pl: &ParagraphLayout) -> Vec<std::rc::Weak<BrokenParagraph>> {
    pl.paragraphs
        .iter()
        .map(|p| Rc::downgrade(&p.layout))
        .collect()
}

fn glyph_snapshot(layout: &BrokenParagraph) -> Vec<(u64, u32, crate::fonts::locale::Synthesis, Vec<(u32, u32, u32)>)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                let run = gr.run();
                let font = run.font();
                let face_hash = keying::fx_hash_bytes(font.blob.as_ref());
                let glyphs = gr
                    .positioned_glyphs()
                    .map(|g| (g.id, g.x.to_bits(), g.y.to_bits()))
                    .collect();
                out.push((face_hash, font.index, run.synthesis(), glyphs));
            }
        }
    }
    out
}

fn count_notdef(layout: &BrokenParagraph) -> usize {
    let mut n = 0;
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                n += gr.glyphs().filter(|g| g.id == 0).count();
            }
        }
    }
    n
}

fn register_synthetic_cjk(ts: &mut TextSystem) {
    let blob = Blob::from_vec(make_test_font("Test CJK Fallback", &['に', '漢', '字'], false));
    assert!(ts.register_cjk_entries(vec![(PathBuf::from("test-cjk-fallback-7270.ttf"), blob)]));
    ts.invalidate_for_system_fallback();
}

fn register_synthetic_arabic(ts: &mut TextSystem) {
    let arab_idx = crate::fonts::fallback::SCRIPT_FONTS
        .iter()
        .position(|s| s.script == b"Arab")
        .expect("Arab script slot");
    let blob = Blob::new(Arc::new(make_test_font(
        "Test Arabic Fallback",
        &['م', 'ر', 'ح', 'ب', 'ا'],
        false,
    )));
    assert!(ts.register_script_entries(
        arab_idx,
        vec![(PathBuf::from("test-arab-fallback-7270.ttf"), blob)],
    ));
    ts.invalidate_for_system_fallback();
}

fn register_synthetic_emoji(ts: &mut TextSystem) {
    let blob = Blob::new(Arc::new(make_test_font(
        "Test Emoji Fallback",
        &['😀', '🚀'],
        true,
    )));
    ts.add_symbol_entries(vec![(PathBuf::from("test-emoji-fallback-7270.ttf"), blob)]);
    ts.invalidate_for_system_fallback();
}

/// Suite 1: Unaffected settled and waiting multiline notes preserve their paragraphs (0 shapes on
/// settled note, identical `Rc::ptr_eq` across every shaped paragraph) across consecutive CJK,
/// Arabic, and emoji system fallback arrivals.
#[test]
fn unaffected_settled_and_waiting_notes_preserve_paragraphs_across_fallback_arrivals() {
    let mut ts = isolated_inter_ts(false);
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;

    // 1a. Settled wrapping note (drained before recording baseline pointers).
    let settled_doc: String = (0..120)
        .map(|i| {
            format!(
                "Paragraph {i:03}: unaffected Latin prose with enough words to wrap cleanly across multiple visual lines"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let settled_w = Some(220.0);
    let settled0 = ts.layout_text_owned(
        &editor_input(&settled_doc, &[], style),
        true,
        scale,
        settled_w,
        Alignment::Start,
        None,
    );
    let pl_s0 = settle_pl(&mut ts, settled0);
    assert!(!pl_s0.waiting(), "wrapping settled note must have 0 waiting lines");
    assert_eq!(pl_s0.paragraphs.len(), 120);
    let settled_ptrs0 = layout_ptrs(&pl_s0);

    // 1b. Waiting long note (short single-line ASCII lines -> deferred waiting runs).
    let waiting_doc: String = (0..220)
        .map(|i| format!("short note line {i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let waiting_w = Some(500.0);
    let waiting0 = ts.layout_text_owned(
        &editor_input(&waiting_doc, &[], style),
        true,
        scale,
        waiting_w,
        Alignment::Start,
        None,
    );
    let pl_w0 = as_paragraphs(&waiting0).clone();
    assert!(pl_w0.waiting(), "long short-line note must leave offscreen runs waiting");
    let waiting_ptrs0 = layout_ptrs(&pl_w0);
    let waiting_shaped0: Vec<bool> = pl_w0.paragraphs.iter().map(Paragraph::is_shaped).collect();

    // Consecutive additive fallback arrivals (CJK -> Arabic -> Emoji) extend `fallback_chain`.
    let epoch0 = ts.text_epoch();
    register_synthetic_cjk(&mut ts);
    register_synthetic_arabic(&mut ts);
    register_synthetic_emoji(&mut ts);
    assert_eq!(ts.text_epoch(), epoch0 + 3);

    // Settled note promotes in O(1) with literally 0 shapes and identical Rc pointers.
    let shaped_before_settled = ts.shaped;
    let settled1 = ts.layout_text_owned(
        &editor_input(&settled_doc, &[], style),
        true,
        scale,
        settled_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(Rc::clone(&pl_s0))),
    );
    assert_eq!(
        ts.shaped, shaped_before_settled,
        "settled unaffected note must perform 0 shapes after CJK/Arabic/emoji arrivals"
    );
    let pl_s1 = as_paragraphs(&settled1);
    assert!(!pl_s1.waiting());
    assert_eq!(layout_ptrs(pl_s1), settled_ptrs0);
    assert_eq!(pl_s1.shaped_epoch.get(), ts.text_epoch());

    // Waiting note verifies `AsciiLine` (at most 2 probe shapes once for the style) and shapes 0
    // paragraphs, preserving waiting state and every paragraph's `Rc<Layout>` pointer.
    let shaped_before_waiting = ts.shaped;
    let waiting1 = ts.layout_text_owned(
        &editor_input(&waiting_doc, &[], style),
        true,
        scale,
        waiting_w,
        Alignment::Start,
        Some(waiting0),
    );
    assert!(
        ts.shaped - shaped_before_waiting <= 2,
        "waiting note may only re-probe AsciiLine (<=2), not reshape paragraphs; got {}",
        ts.shaped - shaped_before_waiting
    );
    let pl_w1 = as_paragraphs(&waiting1);
    assert!(pl_w1.waiting(), "waiting note must stay waiting without forcing eager rebuild");
    assert_eq!(layout_ptrs(pl_w1), waiting_ptrs0);
    assert_eq!(
        pl_w1.paragraphs.iter().map(Paragraph::is_shaped).collect::<Vec<_>>(),
        waiting_shaped0
    );
    assert_eq!(pl_w1.shaped_epoch.get(), ts.text_epoch());
}

/// Suite 2: A mixed note containing clean Latin paragraphs plus `.notdef` CJK and emoji lines
/// reshapes ONLY the dirty lines on fallback arrival (matching a cold fresh layout bit-for-bit),
/// and on an edit+arrival frame keeps clean unedited paragraphs while reshaping only edited + unclean.
#[test]
fn mixed_note_reshapes_only_unclean_lines_matching_cold_layout_bit_for_bit() {
    let mut ts = isolated_inter_ts(false);
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(240.0);

    let mut lines: Vec<String> = (0..60)
        .map(|i| {
            format!(
                "Clean paragraph {i:02}: wrapping ASCII body text that remains untouched across fallback arrivals"
            )
        })
        .collect();
    lines[7] = "Mixed CJK line: に漢字 and Latin tail wrapping across width".to_owned();
    lines[41] = "Mixed emoji line: 😀 🚀 and Latin tail wrapping across width".to_owned();
    let doc = lines.join("\n");

    let tl0 = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let pl0 = settle_pl(&mut ts, tl0);
    assert!(!pl0.waiting());
    assert_eq!(pl0.paragraphs.len(), 60);
    assert!(count_notdef(&pl0.paragraphs[7].layout) > 0, "CJK line must start with .notdef");
    assert!(count_notdef(&pl0.paragraphs[41].layout) > 0, "emoji line must start with .notdef");
    let ptrs0 = layout_ptrs(&pl0);

    // Arrive both CJK and emoji fallbacks.
    register_synthetic_cjk(&mut ts);
    register_synthetic_emoji(&mut ts);

    let shaped_before = ts.shaped;
    let tl1 = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(Rc::clone(&pl0))),
    );
    let reshaped = ts.shaped - shaped_before;
    assert_eq!(
        reshaped, 2,
        "Tier 2 must reshape ONLY the 2 unclean lines (7 and 41), got {reshaped}"
    );
    let pl1 = as_paragraphs(&tl1);
    assert_eq!(count_notdef(&pl1.paragraphs[7].layout), 0, "CJK line must resolve .notdef");
    assert_eq!(count_notdef(&pl1.paragraphs[41].layout), 0, "emoji line must resolve .notdef");
    for i in 0..60 {
        if i == 7 || i == 41 {
            assert_ne!(
                Rc::as_ptr(&pl1.paragraphs[i].layout).addr(),
                ptrs0[i],
                "dirty paragraph {i} must receive a fresh Layout"
            );
        } else {
            assert_eq!(
                Rc::as_ptr(&pl1.paragraphs[i].layout).addr(),
                ptrs0[i],
                "clean paragraph {i} must keep identical Rc<Layout> pointer"
            );
        }
    }

    // Compare bit-for-bit against a cold layout on a fresh TextSystem with the same fonts.
    let mut cold = isolated_inter_ts(false);
    register_synthetic_cjk(&mut cold);
    register_synthetic_emoji(&mut cold);
    let cold_tl = cold.layout_text(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let cold_pl = settle_pl(&mut cold, cold_tl);
    assert_eq!(pl1.width.to_bits(), cold_pl.width.to_bits());
    assert_eq!(pl1.full_width.to_bits(), cold_pl.full_width.to_bits());
    assert_eq!(pl1.height.to_bits(), cold_pl.height.to_bits());
    assert_eq!(pl1.paragraphs.len(), cold_pl.paragraphs.len());
    for (i, (a, b)) in pl1.resolved_paragraphs().zip(cold_pl.resolved_paragraphs()).enumerate() {
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "para {i} y mismatch");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "para {i} y_frac mismatch");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "para {i} height mismatch");
        assert_eq!(a.line_offset, b.line_offset, "para {i} line_offset mismatch");
        assert_eq!(
            glyph_snapshot(&a.layout),
            glyph_snapshot(&b.layout),
            "para {i} glyphs mismatch"
        );
    }

    // Edit + arrival on the same frame: paragraph 7 & 41 are unclean, paragraph 25 is edited.
    let mut ts2 = isolated_inter_ts(false);
    let base_tl = ts2.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let base_pl = settle_pl(&mut ts2, base_tl);
    let base_ptrs = layout_ptrs(&base_pl);
    let base_weaks = layout_weaks(&base_pl);
    register_synthetic_cjk(&mut ts2);
    register_synthetic_emoji(&mut ts2);

    let mut edited_lines = lines.clone();
    edited_lines[25] = "Clean paragraph 25: edited text on the exact same frame as fallback arrival".to_owned();
    let edited_doc = edited_lines.join("\n");
    // Poisoned edit+arrival clears `keyed`, triggering full keying of the 60-line doc (> LAZY_MIN),
    // which probes `AsciiLine` once (2 shapes) when `self.ascii` is cold. Warm it explicitly so
    // the paragraph reshape count below isolates exact paragraph work.
    let before_probe = ts2.shaped;
    assert!(ts2.ascii_line_with(style, scale, false, &[]).is_some());
    assert_eq!(ts2.shaped - before_probe, 2, "cold AsciiLine probe shapes sample + empty");
    let shaped_before_edit = ts2.shaped;
    let edited_tl = ts2.layout_text_owned(
        &editor_input(&edited_doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(base_pl)),
    );
    assert_eq!(
        ts2.shaped - shaped_before_edit,
        3,
        "edit+arrival must reshape only the 2 unclean lines + 1 edited line"
    );
    let edited_pl = as_paragraphs(&edited_tl);
    for i in 0..60 {
        if i == 7 || i == 25 || i == 41 {
            assert_ne!(Rc::as_ptr(&edited_pl.paragraphs[i].layout).addr(), base_ptrs[i]);
        } else {
            assert_eq!(
                Rc::as_ptr(&edited_pl.paragraphs[i].layout).addr(),
                base_ptrs[i],
                "clean unedited paragraph {i} must survive edit+arrival"
            );
        }
    }
    drop(base_weaks);
}

/// Suite 3: Shared-family priority (`"RuneTestArrivingSans7270, Inter"`), same-family bold arrival
/// (`Inter-SemiBold.ttf` for `weight = 600`), and `Generic(_)` family prefixes ALWAYS invalidate
/// even on pure-ASCII paragraphs.
#[test]
fn shared_family_priority_same_family_bold_and_generic_prefix_force_invalidation() {
    let ascii_chars: Vec<char> = (0x20u8..=0x7Eu8).map(char::from).collect();
    let doc = "iiiiiiiiii 0123456789\niiiiiiiiii 0123456789\niiiiiiiiii 0123456789";
    let assert_rebuilt_shared = |pl: &ParagraphLayout, old: &[usize], label: &str| {
        let ptrs = layout_ptrs(pl);
        assert_eq!(ptrs.len(), 3, "{label}: expected 3 paragraphs");
        assert!(ptrs.iter().all(|p| !old.contains(p)), "{label}: every line must get a new Rc");
        assert!(ptrs.iter().all(|&p| p == ptrs[0]), "{label}: adjacent identical lines share one Rc");
    };

    // 3a. Shared-family priority: "RuneTestArrivingSans7270, Inter" starts on Inter, then
    //     "RuneTestArrivingSans7270" arrives via follow_async_fallbacks() -> must fully rebuild.
    let mut ts_prio = isolated_inter_ts(true);
    ts_prio.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts_prio.font_state.installed.insert("runetestarrivingsans7270".to_owned());
    let prio_style = TextStyle {
        family: Family::Named("RuneTestArrivingSans7270, Inter"),
        ..TextStyle::new(14.0, 400.0)
    };
    let prio0 = ts_prio.layout_text_owned(
        &editor_input(doc, &[], prio_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    );
    let prio0_pl = as_paragraphs(&prio0).clone();
    let prio0_ptrs = layout_ptrs(&prio0_pl);
    let prio0_w = prio0_pl.full_width;

    let custom_blob = Blob::new(Arc::new(make_test_font(
        "RuneTestArrivingSans7270",
        &ascii_chars,
        false,
    )));
    ts_prio.push_installed_family_for_test(
        "RuneTestArrivingSans7270".to_owned(),
        vec![(PathBuf::from("arriving-custom-sans-7270.ttf"), custom_blob)],
    );
    assert!(ts_prio.follow_async_fallbacks());

    let shaped_before = ts_prio.shaped;
    let prio1 = ts_prio.layout_text_owned(
        &editor_input(doc, &[], prio_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        Some(prio0),
    );
    let prio1_pl = as_paragraphs(&prio1);
    assert_eq!(ts_prio.shaped - shaped_before, 1, "3 identical lines shape once and share Rc via fresh reuse after invalidation");
    assert_rebuilt_shared(prio1_pl, &prio0_ptrs, "3a");
    assert!(
        (prio1_pl.full_width - prio0_w).abs() > 10.0,
        "monospace custom family width {} must replace proportional Inter width {}",
        prio1_pl.full_width,
        prio0_w
    );

    // 3b. Same-family bold arrival: Inter-Regular only -> weight 600 note & weight 400 note ->
    //     Inter-SemiBold arrives -> weight 600 MUST rebuild, weight 400 stays promoted (0 shapes)!
    let mut ts_bold = isolated_inter_ts(true);
    ts_bold.set_async_fallback_waker(Some(Arc::new(|| {})));
    let bold_style = TextStyle::new(14.0, 600.0);
    let reg_style = TextStyle::new(14.0, 400.0);
    let bold0 = ts_bold.layout_text_owned(
        &editor_input(doc, &[], bold_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    );
    let reg0 = ts_bold.layout_text_owned(
        &editor_input(doc, &[], reg_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    );
    let bold0_ptrs = layout_ptrs(as_paragraphs(&bold0));
    let bold0_weaks = layout_weaks(as_paragraphs(&bold0));
    let reg0_ptrs = layout_ptrs(as_paragraphs(&reg0));

    let semi_blob = Blob::new(Arc::new(INTER_SEMI));
    ts_bold.push_installed_family_for_test(
        "Inter".to_owned(),
        vec![(PathBuf::from("inter-semibold-7270.ttf"), semi_blob)],
    );
    assert!(ts_bold.follow_async_fallbacks());

    let shaped_before_bold = ts_bold.shaped;
    let bold1 = ts_bold.layout_text_owned(
        &editor_input(doc, &[], bold_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        Some(bold0),
    );
    assert_eq!(ts_bold.shaped - shaped_before_bold, 1, "weight 600 identical lines shape once and share Rc on Inter-SemiBold arrival");
    assert_rebuilt_shared(as_paragraphs(&bold1), &bold0_ptrs, "3b");
    assert!(bold0_weaks.iter().all(|w| w.upgrade().is_none()));

    let shaped_before_reg = ts_bold.shaped;
    let reg1 = ts_bold.layout_text_owned(
        &editor_input(doc, &[], reg_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        Some(reg0),
    );
    assert_eq!(ts_bold.shaped, shaped_before_reg, "weight 400 note with unchanged face must still promote with 0 shapes");
    assert_eq!(layout_ptrs(as_paragraphs(&reg1)), reg0_ptrs);

    // 3c. Generic prefix (`"sans-serif, Inter"`) rejects stable primary face -> full invalidation.
    let mut ts_gen = isolated_inter_ts(false);
    let gen_style = TextStyle {
        family: Family::Named("sans-serif, Inter"),
        ..TextStyle::new(14.0, 400.0)
    };
    let gen0 = ts_gen.layout_text_owned(
        &editor_input(doc, &[], gen_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        None,
    );
    let gen0_ptrs = layout_ptrs(as_paragraphs(&gen0));
    let gen0_weaks = layout_weaks(as_paragraphs(&gen0));
    register_synthetic_cjk(&mut ts_gen);
    let shaped_before_gen = ts_gen.shaped;
    let gen1 = ts_gen.layout_text_owned(
        &editor_input(doc, &[], gen_style),
        true,
        1.0,
        Some(600.0),
        Alignment::Start,
        Some(gen0),
    );
    assert_eq!(ts_gen.shaped - shaped_before_gen, 1, "Generic(_) prefix identical lines shape once and share Rc on full rebuild");
    assert_rebuilt_shared(as_paragraphs(&gen1), &gen0_ptrs, "3c");
    assert!(gen0_weaks.iter().all(|w| w.upgrade().is_none()));
}

/// Suite 4: Non-fallback invalidations (`set_language`, `set_script_fallback`,
/// `set_family_features`, `set_families`, `set_emoji_family`, and `add_font`) retain full
/// invalidation, resetting `fallback_chain` and clearing `self.paragraphs`.
#[test]
fn non_fallback_font_mutations_retain_full_invalidation() {
    let doc = "alpha line one\nbeta line two\ngamma line three";
    let style = TextStyle::new(14.0, 400.0);

    let check_full_invalidation = |label: &str, isolated: bool, mutate: fn(&mut TextSystem)| {
        let mut ts = if isolated {
            TextSystem::with_config(
                FontConfig::new()
                    .fonts(&[INTER, PLEX])
                    .families("Inter", "IBM Plex Mono")
                    .system_fonts(false),
            )
        } else {
            TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
        };
        let tl0 = ts.layout_text_owned(
            &editor_input(doc, &[], style),
            true,
            1.0,
            Some(400.0),
            Alignment::Start,
            None,
        );
        let ptrs0 = layout_ptrs(as_paragraphs(&tl0));
        let old_weaks = layout_weaks(as_paragraphs(&tl0));
        let ep0 = ts.text_epoch();
        mutate(&mut ts);
        assert!(ts.text_epoch() > ep0, "{label}: must advance shaped_epoch");
        assert!(
            !ts.is_system_fallback_epoch(ep0),
            "{label}: must reset fallback_chain instead of treating as additive fallback"
        );
        let shaped_before = ts.shaped;
        let tl1 = ts.layout_text_owned(
            &editor_input(doc, &[], style),
            true,
            1.0,
            Some(400.0),
            Alignment::Start,
            Some(tl0),
        );
        assert_eq!(ts.shaped - shaped_before, 3, "{label}: must rebuild all 3 paragraphs");
        assert_ne!(layout_ptrs(as_paragraphs(&tl1)), ptrs0, "{label}: must not reuse old Layout Rcs");
        assert!(old_weaks.iter().all(|w| w.upgrade().is_none()), "{label}: old Layout Rcs must be dropped");
    };

    check_full_invalidation("set_language", true, |ts| {
        assert!(ts.set_language(Language::parse("ja").ok()));
    });
    check_full_invalidation("set_script_fallback", true, |ts| {
        assert!(ts.set_script_fallback(*b"Hani", "Inter"));
    });
    check_full_invalidation("set_family_features", true, |ts| {
        assert!(ts.set_family_features("Inter", "'ss01' 1"));
    });
    check_full_invalidation("set_families", true, |ts| {
        assert!(ts.set_families("IBM Plex Mono", "Inter"));
    });
    check_full_invalidation("set_emoji_family", true, |ts| {
        assert!(ts.set_emoji_family(Some("Inter")));
    });
    check_full_invalidation("add_font", false, |ts| {
        let reg = TestFaceRegistry::new();
        reg.add_font(INTER_SEMI);
        assert!(reg.follow(&mut ts.font_state, (&ts.sans, &ts.mono)));
        ts.flush_font_effects();
    });
}

/// Suite 5: `LayoutTracker` active & detached byte gauges remain 0-balanced across Tier 1
/// promotion (sole-owner and externally-shared snapshot), Tier 2 partial refresh, and `rest()`.
#[test]
fn layout_tracker_stays_zero_balanced_across_promotion_refresh_and_rest() {
    let mut ts = isolated_inter_ts(false);
    let style = TextStyle::new(14.0, 400.0);
    let max_w = Some(240.0);

    // Tier 1 sole-owner promotion + externally-shared snapshot promotion (including shared blanks).
    let clean_doc: String = (0..40)
        .map(|i| if i % 8 == 3 { String::new() } else { format!("Tracker clean line {i:02}: wrapping prose for sole-owner and shared promotion") })
        .collect::<Vec<_>>()
        .join("\n");
    let clean0 = ts.layout_text_owned(
        &editor_input(&clean_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        None,
    );
    let active_after_build = ts.paragraphs.tracked_active_bytes();
    let total_bytes_after_build = ts.paragraphs.total_bytes();
    assert!(active_after_build > 0 && total_bytes_after_build > 0);
    register_synthetic_cjk(&mut ts);
    let clean1 = ts.layout_text_owned(
        &editor_input(&clean_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        Some(clean0),
    );
    assert_eq!(
        ts.paragraphs.total_bytes(),
        total_bytes_after_build,
        "Tier 1 promotion must preserve Entry::cost (total_bytes) without double-scaling"
    );
    assert_eq!(
        ts.paragraphs.tracked_active_bytes(),
        active_after_build,
        "Tier 1 promotion must keep tracked_active_bytes invariant"
    );
    // Hold an external snapshot across a second arrival: Cell<u64> epoch promotion must stay O(1)
    // with identical Rc pointer (zero Vec<Paragraph> clone) and invariant total_bytes / tracked bytes.
    let snapshot = clean1.clone();
    register_synthetic_arabic(&mut ts);
    let clean2 = ts.layout_text_owned(
        &editor_input(&clean_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        Some(clean1),
    );
    assert!(
        Rc::ptr_eq(as_paragraphs(&clean2), as_paragraphs(&snapshot)),
        "shared-snapshot Tier 1 promotion must bump epoch via Cell<u64> with zero Vec<Paragraph> clone"
    );
    assert_eq!(
        ts.paragraphs.total_bytes(),
        total_bytes_after_build,
        "repeated Tier 1 promotions must keep total_bytes invariant"
    );
    assert_eq!(
        ts.paragraphs.tracked_active_bytes(),
        active_after_build,
        "repeated Tier 1 promotions must keep tracked_active_bytes invariant"
    );
    // Evict from `self.paragraphs` and promote from `prev` (single detached record -> O(1) re-insert).
    drop(snapshot);
    ts.paragraphs.clear();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_count(), 1, "standalone evicted layout must fold into 1 detached record");
    assert_eq!(ts.paragraphs.detached_bytes(), active_after_build);
    ts.invalidate_for_system_fallback();
    let clean3 = ts.layout_text_owned(
        &editor_input(&clean_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        Some(clean2),
    );
    assert_eq!(
        ts.paragraphs.total_bytes(),
        total_bytes_after_build,
        "uncached Tier 1 promotion must preserve total_bytes via Keyed::cost_units"
    );
    assert_eq!(
        ts.paragraphs.tracked_active_bytes(),
        active_after_build,
        "uncached Tier 1 reinsertion must restore exact deduplicated active gauge bytes (including shared blanks)"
    );
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);

    // Shared snapshot with overlapping paint-only spans stays immutable when promoted with disjoint
    // spans, while sharing the exact same `Rc<Vec<Paragraph>>` in O(1).
    let overlap_spans = [
        Span::new(0, 12).color(rune_core::color::Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 }),
        Span::new(4, 16).color(rune_core::color::Color { r: 0.2, g: 0.8, b: 0.2, a: 1.0 }),
    ];
    let snap_overlap = ts.layout_text(
        &editor_input(&clean_doc, &overlap_spans, style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        None,
    );
    let snap_overlap_pl = as_paragraphs(&snap_overlap).clone();
    assert!(!snap_overlap_pl.disjoint_spans);
    let snap_overlap_id = snap_overlap_pl.id();
    ts.invalidate_for_system_fallback();
    let promoted_disjoint = ts.layout_text(
        &editor_input(&clean_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        None,
    );
    let promoted_disjoint_pl = as_paragraphs(&promoted_disjoint);
    assert!(promoted_disjoint_pl.disjoint_spans);
    assert!(!snap_overlap_pl.disjoint_spans, "shared older snapshot must keep disjoint_spans=false");
    assert_eq!(snap_overlap_pl.id(), snap_overlap_id, "shared older snapshot id must stay immutable");
    assert_ne!(promoted_disjoint_pl.id(), snap_overlap_id);
    assert!(
        Rc::ptr_eq(&snap_overlap_pl.paragraphs, &promoted_disjoint_pl.paragraphs),
        "O(1) with_span_proof must share Rc<Vec<Paragraph>> without cloning Vec<Paragraph>"
    );
    drop(snap_overlap);
    drop(snap_overlap_pl);
    drop(promoted_disjoint);
    drop(clean3);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);

    // Partially shared two-revision detached reinsertion via a new `with_span_proof` outer shell:
    // evicting rev 1 (overlapping paint-only spans) while rev 2 stays active detaches container +
    // unique line (2 entries); promoting rev 1 with disjoint spans creates a new outer shell
    // sharing `Rc<Vec<Paragraph>>` and must reclaim both detached entries without double-counting.
    let rev1_doc: String = (0..12)
        .map(|i| format!("Shared revision line {i:02}: clean wrapping prose"))
        .collect::<Vec<_>>()
        .join("\n");
    let rev2_doc = rev1_doc.replacen("line 00", "line XX", 1);
    let rev1_tl = ts.layout_text(&editor_input(&rev1_doc, &overlap_spans, style), true, 1.0, max_w, Alignment::Start, None);
    let rev1_shape = rev1_tl.content_key().expect("rev1 shape");
    let rev2_tl = ts.layout_text(&editor_input(&rev2_doc, &[], style), true, 1.0, max_w, Alignment::Start, Some(&rev1_tl));
    let active_both = ts.paragraphs.tracked_active_bytes();
    ts.end_commit();
    ts.supersede(rev1_shape);
    ts.end_commit();
    assert_eq!(ts.paragraphs.detached_count(), 2, "evicting shared rev1 must detach container + unique line");
    assert!(ts.paragraphs.detached_bytes() > 0);
    ts.invalidate_for_system_fallback();
    let rev1_shell = ts.layout_text(
        &editor_input(&rev1_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        Some(&rev1_tl),
    );
    assert!(
        Rc::ptr_eq(&as_paragraphs(&rev1_shell).paragraphs, &as_paragraphs(&rev1_tl).paragraphs)
            && !Rc::ptr_eq(as_paragraphs(&rev1_shell), as_paragraphs(&rev1_tl)),
        "shared detached proof promotion must wrap same Rc<Vec<Paragraph>> in a new outer shell"
    );
    assert!(!as_paragraphs(&rev1_tl).disjoint_spans && as_paragraphs(&rev1_shell).disjoint_spans);
    assert_eq!(ts.paragraphs.detached_count(), 0, "new shell must reclaim detached inner Rc<Vec<Paragraph>> + unique line");
    assert_eq!(ts.paragraphs.detached_bytes(), 0, "unique shaped line must move back from detached to active");
    assert_eq!(ts.paragraphs.tracked_active_bytes(), active_both, "deduplicated active gauge bytes must restore with zero double-counting");
    drop(rev1_shell);
    drop(rev1_tl);
    drop(rev2_tl);

    // Tier 2 partial refresh with superseded `.notdef` layout recycling.
    let mut mixed_lines: Vec<String> = (0..25)
        .map(|i| format!("Tracker mixed line {i:02}: clean wrapping Latin text"))
        .collect();
    mixed_lines[10] = "Tracker mixed emoji line: 😀 🚀 wrapping tail".to_owned();
    let mixed_doc = mixed_lines.join("\n");
    let mixed0 = ts.layout_text_owned(
        &editor_input(&mixed_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        None,
    );
    register_synthetic_emoji(&mut ts);
    let mixed1 = ts.layout_text_owned(
        &editor_input(&mixed_doc, &[], style),
        true,
        1.0,
        max_w,
        Alignment::Start,
        Some(mixed0),
    );
    drop(mixed1);

    // Idle rest + cache clear must return both active and detached tracked bytes to 0.
    ts.last_paragraphs = None;
    let _ = ts.rest();
    ts.paragraphs.clear();
    ts.layouts.clear();
    assert_eq!(
        ts.paragraphs.tracked_active_bytes(),
        0,
        "active LayoutTracker bytes must return to 0 after promotion, refresh, and rest"
    );
    assert_eq!(
        ts.paragraphs.detached_bytes(),
        0,
        "detached LayoutTracker bytes must return to 0 after promotion, refresh, and rest"
    );
}

/// Clones `INTER` and injects a synthetic `fvar` table exposing a single `slnt` axis `[-10.0, 0.0]`.
fn make_slnt_inter_font() -> Vec<u8> {
    let num = u16::from_be_bytes([INTER[4], INTER[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = INTER[12..12 + num * 16]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|rec| {
            let tag: [u8; 4] = rec[0..4].try_into().unwrap();
            let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            (tag, INTER[off..off + len].to_vec())
        })
        .collect();
    let mut fvar = Vec::with_capacity(36);
    for v in [1u16, 0, 16, 2, 1, 20, 0, 8] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    fvar.extend_from_slice(b"slnt");
    for val in [-10i32, 0, 0] {
        fvar.extend_from_slice(&(val << 16).to_be_bytes());
    }
    for v in [0u16, 256] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    tables.push((*b"fvar", fvar));
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut es = 0u16;
    while (1u16 << (es + 1)) <= count {
        es += 1;
    }
    let sr = (1u16 << es) * 16;
    let mut out = vec![0u8, 1, 0, 0];
    for v in [count, sr, es, count * 16 - sr] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        for v in [0u32, off as u32, data.len() as u32] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        out.resize((out.len() + 3) & !3, 0);
    }
    out
}

#[test]
fn slnt_variable_italic_paragraph_stays_base_clean_across_fontique_sign_bridge() {
    use crate::fonts::locale::Synthesis;

    // Direct unit check on `synthesis_matches_fontique`: opposite `slnt` signs match, others do not.
    let mut fontique_s = Synthesis::default();
    fontique_s.vars[0] = (*b"slnt", 14.0);
    fontique_s.len = 1;
    let mut primary_s = Synthesis::default();
    primary_s.vars[0] = (*b"slnt", -14.0);
    primary_s.len = 1;
    assert!(fallback_retain::synthesis_matches_fontique(fontique_s, primary_s));
    let mut wrong_tag = Synthesis::default();
    wrong_tag.vars[0] = (*b"wght", -700.0);
    wrong_tag.len = 1;
    let mut pos_wght = Synthesis::default();
    pos_wght.vars[0] = (*b"wght", 700.0);
    pos_wght.len = 1;
    assert!(!fallback_retain::synthesis_matches_fontique(pos_wght, wrong_tag));

    // End-to-end: synthetic Inter with `fvar` `slnt` [-10, 0] laid out italic stays base-clean and
    // retains identical Rc pointers across an additive CJK fallback arrival.
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .with_font(make_slnt_inter_font())
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    let style = TextStyle { italic: true, ..TextStyle::new(14.0, 400.0) };
    let primary = fallback_retain::resolve_stable_primary_face(&mut ts, style.family, style.weight, style.italic)
        .expect("slnt primary face");
    assert_eq!(primary.synthesis.variation_settings(), &[(*b"slnt", -14.0)]);

    let doc = "Italic slnt paragraph one with enough words to wrap cleanly\nItalic slnt paragraph two with enough words to wrap cleanly";
    let tl0 = ts.layout_text_owned(&editor_input(doc, &[], style), true, 1.0, Some(220.0), Alignment::Start, None);
    let pl0 = as_paragraphs(&tl0).clone();
    assert_eq!(pl0.paragraphs.len(), 2);
    assert!(
        pl0.paragraphs.iter().all(Paragraph::is_base_clean),
        "italic variable-slnt paragraphs must be marked base-clean even while fontique emits positive slnt",
    );
    assert!(fallback_retain::is_paragraph_base_clean(
        &pl0.paragraphs[0].layout,
        "Italic slnt paragraph one with enough words to wrap cleanly",
        primary,
        true,
    ));

    let ptrs0 = layout_ptrs(&pl0);
    register_synthetic_cjk(&mut ts);
    let shaped_before = ts.shaped;
    let tl1 = ts.layout_text_owned(&editor_input(doc, &[], style), true, 1.0, Some(220.0), Alignment::Start, Some(tl0));
    let pl1 = as_paragraphs(&tl1);
    assert_eq!(ts.shaped, shaped_before, "base-clean slnt italic layout must promote with 0 shapes");
    assert_eq!(layout_ptrs(pl1), ptrs0);
}

#[test]
fn fill_paragraphs_refreshes_stale_waiting_layout_after_additive_fallback() {
    let mut ts = isolated_inter_ts(false);
    let style = TextStyle::new(14.0, 400.0);
    let doc: String = (0..120)
        .map(|i| if i == 0 { "ime line 000 漢字".to_owned() } else { format!("ascii line {i:03} payload") })
        .collect::<Vec<_>>()
        .join("\n");
    let tl0 = ts.layout_text_owned(&editor_input(&doc, &[], style), true, 1.0, Some(420.0), Alignment::Start, None);
    let mut pl = as_paragraphs(&tl0).clone();
    let snap = pl.clone();
    assert!(pl.waiting() && count_notdef(&pl.paragraphs[0].layout) > 0);
    register_synthetic_cjk(&mut ts);

    let (filled_ref, _) = ts.fill_paragraphs(&snap, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("stale fill_paragraphs");
    assert!(!filled_ref.waiting() && count_notdef(&filled_ref.paragraphs[0].layout) == 0);
    assert!(snap.waiting() && count_notdef(&snap.paragraphs[0].layout) > 0, "snapshot must stay immutable");

    assert!(ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_some());
    assert!(!pl.waiting() && pl.shaped_epoch.get() == ts.text_epoch() && count_notdef(&pl.paragraphs[0].layout) == 0);

    // Hard reset must still reject stale fills.
    let mut ts_hard = isolated_inter_ts(false);
    let mut pl_hard = as_paragraphs(&ts_hard.layout_text_owned(&editor_input(&doc, &[], style), true, 1.0, Some(420.0), Alignment::Start, None)).clone();
    ts_hard.drop_shaped();
    assert!(ts_hard.fill_paragraphs(&pl_hard, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_none());
    assert!(ts_hard.fill_paragraphs_in_place(&mut pl_hard, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_none());
}

#[test]
fn edit_after_fallback_retains_boot_ascii_bold_span_and_skips_double_shape() {
    let mut ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER, INTER_SEMI]).families("Inter", "Inter").system_fonts(false));
    let style = TextStyle::new(14.0, 400.0);
    let mut doc: String = (0..120)
        .map(|i| match i {
            0 => "line 000 café 漢字".to_owned(),
            27 => "spanned target line 027".to_owned(),
            _ => format!("ascii line {i:03} payload"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let l27_s = doc.find("spanned target line 027").expect("l27 start");
    let l27_e = l27_s + "spanned target line 027".len();
    let spans = vec![Span::new(l27_s, l27_s + 7).bold()];
    let mut pl = as_paragraphs(&ts.layout_text_owned(&editor_input(&doc, &spans, style), true, 1.0, Some(420.0), Alignment::Start, None)).clone();
    let lh = pl.waiting_ascii().expect("ascii").height;
    assert!(ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (25.5 * lh, 30.5 * lh), 0.0).is_some());
    let line27_rc = pl.resolved_paragraphs().find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped()).expect("l27").layout.clone();

    register_synthetic_cjk(&mut ts);
    let e_at = doc.find('é').expect("e acute");
    doc.replace_range(e_at..e_at + 'é'.len_utf8(), "ê");
    let shaped_before = ts.shaped;
    let tl1 = ts.layout_text_owned(&editor_input(&doc, &spans, style), true, 1.0, Some(420.0), Alignment::Start, Some(TextLayout::Paragraphs(pl)));
    assert_eq!(ts.shaped - shaped_before, 1, "edit after fallback must shape only the edited line");
    let pl1 = as_paragraphs(&tl1);
    assert!(pl1.waiting() && count_notdef(&pl1.paragraphs[0].layout) == 0);
    let l27_after = pl1.resolved_paragraphs().find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped()).expect("l27 after");
    assert!(Rc::ptr_eq(&l27_after.layout, &line27_rc), "boot-ASCII bold span must keep identical Rc<BrokenParagraph>");
}