//! End-to-end `TextSystem` incremental single-paragraph edit tests (`#8115` + `#8116`):
//! - 500+ PRNG single-char / paste / delete trace at 0-ULP parity vs fresh cold `TextSystem`
//!   across OpenType ASCII (`AV`/`To`/`WA`/`fi`/`ffi`), forced-HarfRust + synthetic `trak`+`STAT`,
//!   Unicode/CJK/emoji/ZWJ/RI/bidi (incl. `()` bracket fallback), fractional scales `1.0..=2.0`,
//!   and caret/hit-test/selection `range_boxes`;
//! - Deterministic 2K vs 32K work-counter & warm `MASK_PLACED` preservation scaling test;
//! - Gauge / `BrokenParagraphPool` ping-pong / `MinContent -> Definite(w)` / `ParagraphLayout` /
//!   `Keep::Secret` + `spec.redacted` `0 B` retention tests.

use std::rc::Rc;

use rune_core::tok::TextStyle;
use skrifa::FontRef;

use super::take_incremental_hits;
use crate::atlas::AtlasGlyph;
use crate::engine::breaker::splice::last_rebuilt_lines;
use crate::engine::breaker::{MASK_PLACED, MaskEpochStamp, PackedMask};
use crate::fonts::system_fonts::tests::make_test_font;
use crate::fonts::trak::Trak;
use crate::layout::cache::{CACHES_GAUGE, LAYOUTS_GAUGE};
use crate::paragraphs::ParagraphLayout;
use crate::paragraphs::keying::hints::fx_hash_bytes;
use crate::{
    Affinity, Alignment, BrokenParagraph, Cursor, Flow, FontConfig, HangingIndent, Keep, TextDir,
    TextInput, TextLayout, TextSystem, cursor_from_point, cursor_geometry, range_boxes,
};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, bound: usize) -> usize {
        if bound == 0 { 0 } else { (self.next() as usize) % bound }
    }
}

fn isolated_inter() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .bundled_fonts(false)
            .families("Inter", "Inter")
            .system_fonts(false),
    )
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
    for s in sizes { t.extend_from_slice(&fixed(s)); }
    for v in vals { t.extend_from_slice(&v.to_be_bytes()); }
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
    for (tag, data) in extra { tables.push((*tag, data.clone())); }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count { entry_sel += 1; }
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
        while !out.len().is_multiple_of(4) { out.push(0); }
    }
    out
}

fn make_trak_font_system() -> TextSystem {
    let cps: Vec<char> = (0x20u32..=0x7Eu32).filter_map(char::from_u32).collect();
    let base = make_test_font("TrakSans", &cps, false);
    let bytes = inject_sfnt_tables(
        &base,
        &[(*b"STAT", minimal_stat_table()), (*b"trak", system_like_trak_table())],
    );
    let fr = FontRef::from_index(&bytes, 0).expect("valid synthetic trak SFNT");
    assert!(Trak::of(&fr).is_some(), "synthetic font must carry STAT + trak");
    TextSystem::with_config(
        FontConfig::new()
            .with_font(bytes)
            .bundled_fonts(false)
            .families("TrakSans", "TrakSans")
            .system_fonts(false),
    )
}

fn assert_layout_0ulp(label: &str, a: &BrokenParagraph, b: &BrokenParagraph, text: &str, size: f32) {
    assert_eq!(a.len(), b.len(), "{label}: line count");
    assert_eq!(a.width().to_bits(), b.width().to_bits(), "{label}: width");
    assert_eq!(a.full_width().to_bits(), b.full_width().to_bits(), "{label}: full_width");
    assert_eq!(a.height().to_bits(), b.height().to_bits(), "{label}: height");
    assert_eq!(a.line_byte_ranges, b.line_byte_ranges, "{label}: line_byte_ranges");
    assert_eq!(a.shaped.runs.len(), b.shaped.runs.len(), "{label}: shaped.runs.len");
    for (ri, (ra, rb)) in a.shaped.runs.iter().zip(b.shaped.runs.iter()).enumerate() {
        assert_eq!(ra.advance.to_bits(), rb.advance.to_bits(), "{label}: shaped.runs[{ri}].advance");
    }
    for (li, (la, lb)) in a.lines().zip(b.lines()).enumerate() {
        let (ma, mb) = (la.metrics(), lb.metrics());
        assert_eq!(ma.baseline.to_bits(), mb.baseline.to_bits(), "{label}: line {li} baseline");
        assert_eq!(ma.advance.to_bits(), mb.advance.to_bits(), "{label}: line {li} advance");
        assert_eq!(ma.offset.to_bits(), mb.offset.to_bits(), "{label}: line {li} offset");
        assert_eq!(la.break_reason(), lb.break_reason(), "{label}: line {li} reason");
        assert_eq!(la.text_range(), lb.text_range(), "{label}: line {li} text_range");
    }
    assert_eq!(a.broken_glyphs.len(), b.broken_glyphs.len(), "{label}: broken_glyphs.len");
    for (i, (ga, gb)) in a.broken_glyphs.iter().zip(b.broken_glyphs.iter()).enumerate() {
        assert_eq!(
            (ga.pen_x.to_bits(), ga.y.to_bits(), ga.byte, ga.id, ga.run_meta),
            (gb.pen_x.to_bits(), gb.y.to_bits(), gb.byte, gb.id, gb.run_meta),
            "{label}: broken_glyph {i}",
        );
    }
    if !text.is_empty() {
        let mid = text.floor_char_boundary(text.len() / 2);
        let q1 = text.floor_char_boundary(text.len() / 4);
        let q3 = text.floor_char_boundary((text.len() * 3) / 4);
        for at in [0, q1, mid, q3, text.len()] {
            let ca = Cursor::from_byte_index(a, at, Affinity::Downstream);
            let cb = Cursor::from_byte_index(b, at, Affinity::Downstream);
            let ga = cursor_geometry(&ca, a, size);
            let gb = cursor_geometry(&cb, b, size);
            assert_eq!(
                (ga.x0.to_bits(), ga.y0.to_bits(), ga.x1.to_bits(), ga.y1.to_bits()),
                (gb.x0.to_bits(), gb.y0.to_bits(), gb.x1.to_bits(), gb.y1.to_bits()),
                "{label}: cursor_geometry at {at}",
            );
        }
        let mid_y = a.height() * 0.5;
        let ha = cursor_from_point(a, 120.0, mid_y);
        let hb = cursor_from_point(b, 120.0, mid_y);
        assert_eq!((ha.index(), ha.affinity()), (hb.index(), hb.affinity()), "{label}: hit-test");
        let ra = range_boxes(a, q1, q3, false);
        let rb = range_boxes(b, q1, q3, false);
        assert_eq!(ra.len(), rb.len(), "{label}: range_boxes len");
        for ((ba, la), (bb, lb)) in ra.iter().zip(rb.iter()) {
            assert_eq!(la, lb, "{label}: range_box line");
            assert_eq!(
                (ba.x0.to_bits(), ba.y0.to_bits(), ba.x1.to_bits(), ba.y1.to_bits()),
                (bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits()),
                "{label}: range_box rect",
            );
        }
    }
}

fn char_boundary_at(s: &str, idx: usize) -> usize {
    s.floor_char_boundary(idx.min(s.len()))
}

#[test]
fn prng_500_edit_trace_0ulp_parity_ascii_trak_unicode_bidi_and_scales() {
    let mut rng = XorShift64(0x8115_8116_CAFE_BABEu64);
    let ascii_ops = ["a", "AV", "To", "WA", "fi", "ffi", " ", "office ", "WAV ", ""];
    let scales = [1.0_f32, 1.25, 1.5, 1.75, 2.0];
    let style = TextStyle::new(14.0, 400.0);

    // 1. 300 edits on OpenType Inter ASCII across fractional scales 1.0..=2.0.
    let mut total_edits = 0usize;
    let mut total_hits = 0usize;
    for &scale in &scales {
        let mut inc = isolated_inter();
        let mut text = "AV To WA fi ffi office workflow wraps across columns cleanly. ".repeat(14);
        let max_w = Some(280.0 * scale);
        let _ = take_incremental_hits();
        let _ = inc.layout_rich(&text, &[], style, scale, max_w);
        inc.end_commit();
        for step in 0..60 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(7)).min(text.len()));
            let ins = ascii_ops[rng.range(ascii_ops.len())];
            text.replace_range(pos..del_end, ins);
            let l_inc = inc.layout_rich(&text, &[], style, scale, max_w);
            inc.end_commit();
            let mut cold = isolated_inter();
            let l_cold = cold.layout_rich(&text, &[], style, scale, max_w);
            assert_layout_0ulp(&format!("inter scale={scale} step={step}"), &l_inc, &l_cold, &text, style.size * scale);
            total_edits += 1;
        }
        total_hits += take_incremental_hits().0;
    }

    // 2. 120 edits on forced-HarfRust + synthetic `STAT`+`trak` font at 1x and 2x scale.
    for scale in [1.0_f32, 2.0_f32] {
        let mut inc = make_trak_font_system();
        inc.engine_scratch.shaper.ascii_fast_path = false;
        let mut text = "Synthetic AAT trak font edits stay bit-exact at both 1x and 2x scale. ".repeat(12);
        let max_w = Some(260.0 * scale);
        let _ = take_incremental_hits();
        let _ = inc.layout_rich(&text, &[], style, scale, max_w);
        inc.end_commit();
        for step in 0..60 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(5)).min(text.len()));
            let ins = ascii_ops[rng.range(ascii_ops.len())];
            text.replace_range(pos..del_end, ins);
            let l_inc = inc.layout_rich(&text, &[], style, scale, max_w);
            inc.end_commit();
            let mut cold = make_trak_font_system();
            cold.engine_scratch.shaper.ascii_fast_path = false;
            let l_cold = cold.layout_rich(&text, &[], style, scale, max_w);
            assert_layout_0ulp(&format!("trak scale={scale} step={step}"), &l_inc, &l_cold, &text, style.size * scale);
            total_edits += 1;
        }
        let (h, _) = take_incremental_hits();
        assert!(h >= 50, "synthetic trak font must hit incremental (got {h}/60 at scale={scale})");
        total_hits += h;
    }

    // 3a. 90 edits on Unicode / CJK / emoji / ZWJ / RI / bidi asserting active incremental hits.
    {
        let mut inc = isolated_inter();
        let mut text = concat!(
            "Hello café naïve 👨‍👩‍👧‍👦 🇺🇸 日本語テスト。 ",
            "مرحبا بالعالم mixed bidi text wraps across lines. ",
            "More Latin words for safe anchors and wrapping. ",
        )
        .repeat(6);
        let uni_ops = ["x", "é", " ", "word ", "مرحبا", "日本語", "🇺🇸", ""];
        let max_w = Some(290.0);
        let _ = inc.layout_rich(&text, &[], style, 1.0, max_w);
        inc.end_commit();
        let _ = take_incremental_hits();
        for step in 0..90 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(6)).min(text.len()));
            let ins = uni_ops[rng.range(uni_ops.len())];
            text.replace_range(pos..del_end, ins);
            let l_inc = inc.layout_rich(&text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter();
            let l_cold = cold.layout_rich(&text, &[], style, 1.0, max_w);
            assert_layout_0ulp(&format!("unicode step={step}"), &l_inc, &l_cold, &text, style.size);
            total_edits += 1;
        }
        let (uni_hits, _) = take_incremental_hits();
        assert!(uni_hits > 0, "Unicode/CJK/emoji/bidi edit trace must hit incremental path (got 0/90)");
        total_hits += uni_hits;

        // 3b. 10 edits introducing `()` bidi brackets must fail closed with 0-ULP parity.
        let mut bracket_text = text;
        for step in 0..10 {
            let pos = char_boundary_at(&bracket_text, bracket_text.len() / 2);
            bracket_text.insert_str(pos, if step == 0 { "()" } else { "x" });
            let l_inc = inc.layout_rich(&bracket_text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter();
            let l_cold = cold.layout_rich(&bracket_text, &[], style, 1.0, max_w);
            assert_layout_0ulp(&format!("bidi_bracket step={step}"), &l_inc, &l_cold, &bracket_text, style.size);
            total_edits += 1;
        }
        let (bracket_hits, _) = take_incremental_hits();
        assert_eq!(bracket_hits, 0, "bidi paragraphs with () brackets must fail closed to cold");
    }

    assert!(total_edits >= 520);
    assert!(total_hits >= 350, "expected strong incremental hit rate (got {total_hits})");
}

#[test]
fn scaling_2k_vs_32k_bounded_work_and_warm_mask_preservation() {
    let style = TextStyle::new(14.0, 400.0);
    let seed = "The quick brown fox jumps over the lazy dog with AV To WA fi ffi kerning. ";
    for target_len in [2_048_usize, 32_768_usize] {
        let mut ts = isolated_inter();
        ts.engine_scratch.shaper.ascii_fast_path = false;
        let mut text = seed.repeat(target_len / seed.len() + 1);
        text.truncate(target_len);
        let max_w = Some(340.0);

        let l0 = ts.layout_rich(&text, &[], style, 1.0, max_w);
        // Simulate warm inline masks when within MAX_INLINE_GLYPHS.
        let stamp = MaskEpochStamp { owner_id: 7, k_bits: 1.0_f32.to_bits(), ..MaskEpochStamp::default() };
        if l0.has_inline_glyphs() {
            let mask = PackedMask::pack_atlas(
                AtlasGlyph { x: 4, y: 8, w: 6, h: 10, left: 0, top: 8, page: 0, lcd: false },
                [0, 0],
                0,
            )
            .unwrap();
            for s in &l0.glyph_masks { s.set(mask); }
            l0.mask_stamp.set(stamp);
        }
        ts.end_commit();

        let _ = take_incremental_hits();
        let before_analyzed = ts.engine_scratch.analyzer.analyzed_bytes();
        let before_harf = ts.engine_scratch.shaper.harf_bytes_submitted();

        let mid = text.len() / 2;
        let mut next = text.clone();
        next.insert_str(mid, "q");
        let l1 = ts.layout_rich(&next, &[], style, 1.0, max_w);
        let (inc_hits, _) = take_incremental_hits();
        let d_analyzed = ts.engine_scratch.analyzer.analyzed_bytes() - before_analyzed;
        let d_harf = ts.engine_scratch.shaper.harf_bytes_submitted() - before_harf;

        assert_eq!(inc_hits, 1, "len={target_len}: must hit incremental pipeline");
        assert!(d_analyzed <= 1_024, "len={target_len}: analyzed_bytes={d_analyzed} > 1024");
        assert!(d_harf <= 1_024, "len={target_len}: harf_bytes={d_harf} > 1024");
        assert!(last_rebuilt_lines() <= 6, "len={target_len}: rebuilt_lines={} > 6", last_rebuilt_lines());
        if l0.has_inline_glyphs() && l1.has_inline_glyphs() {
            assert_eq!(l1.mask_stamp.get(), stamp);
            let pre_end = l1.line_glyph_ranges[0].1 as usize;
            let suf_start = l1.line_glyph_ranges.last().unwrap().0 as usize;
            assert!(l1.glyph_masks[..pre_end].iter().all(|m| m.get().state() == MASK_PLACED));
            assert!(l1.glyph_masks[suf_start..].iter().all(|m| m.get().state() == MASK_PLACED));
        }

        let mut cold = isolated_inter();
        cold.engine_scratch.shaper.ascii_fast_path = false;
        let l_cold = cold.layout_rich(&next, &[], style, 1.0, max_w);
        assert_layout_0ulp(&format!("scale_32k len={target_len}"), &l1, &l_cold, &next, style.size);
    }
}

#[test]
fn gauge_pool_mincontent_to_definite_paragraph_layout_and_secret_zero_retention() {
    let style = TextStyle::new(14.0, 400.0);
    let base = "Incremental editing keeps Weak count zero, recycles buffers, and handles two-pass Taffy. ".repeat(12);

    // 1. Keep::Secret and spec.redacted retain exact 0 B in IncrementalEditCache.
    {
        let mut ts = isolated_inter();
        let mut redacted = TextInput::plain(&base, &[], style);
        redacted.redacted = true;
        let _ = ts.layout_input(&redacted, 1.0, Some(280.0), Alignment::Start, Keep::Cached);
        assert_eq!(ts.incremental_edit.slot_count(), 0);
        assert_eq!(ts.incremental_edit.gauge_bytes(), 0);

        let plain = TextInput::plain(&base, &[], style);
        let _ = ts.layout_input(&plain, 1.0, Some(280.0), Alignment::Start, Keep::Secret);
        assert_eq!(ts.incremental_edit.slot_count(), 0);
        assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
    }

    // 2. Zero Weak count, BrokenParagraphPool ping-pong, and two-pass MinContent -> Definite(w).
    {
        let mut ts = isolated_inter();
        let l0 = ts.layout_rich(&base, &[], style, 1.0, Some(300.0));
        assert_eq!(Rc::weak_count(&l0), 0, "IncrementalEditCache must NEVER hold Weak<BrokenParagraph>");
        assert!(ts.incremental_edit.gauge_bytes() > 0);
        drop(l0);
        ts.end_commit();

        let _ = take_incremental_hits();
        let mut edited = base.clone();
        edited.insert_str(edited.len() / 2, "Z");
        // Pass 1: Taffy MinContent probe (Some(0.0)).
        let _min_l = ts.layout_rich(&edited, &[], style, 1.0, Some(0.0));
        // Pass 2: Taffy Definite(w) layout in the SAME commit hits same_commit_diff!
        let def_l = ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
        let (inc_hits, same_commit_hits) = take_incremental_hits();
        assert_eq!(inc_hits, 1, "Pass 1 must hit Stage-1 incremental");
        assert_eq!(same_commit_hits, 1, "Pass 2 MinContent->Definite must hit Stage-2 incremental");
        assert_eq!(Rc::weak_count(&def_l), 0);

        let mut cold = isolated_inter();
        let cold_l = cold.layout_rich(&edited, &[], style, 1.0, Some(300.0));
        assert_layout_0ulp("mincontent_to_definite", &def_l, &cold_l, &edited, style.size);

        // Release via rest_held_only, release_hidden, and Drop.
        drop(_min_l);
        drop(def_l);
        ts.end_commit();
        ts.rest_held_only();
        assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
        assert_eq!(ts.cached_layout_count(), 0);
        assert!(LAYOUTS_GAUGE.get() >= 0);
        assert!(CACHES_GAUGE.get() >= 0);

        let _ = ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
        assert!(ts.incremental_edit.gauge_bytes() > 0);
        ts.release_hidden();
        assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
        assert_eq!(ts.cached_layout_count(), 0);
        drop(ts);
        assert!(LAYOUTS_GAUGE.get() >= 0);
        assert!(CACHES_GAUGE.get() >= 0);
    }

    // 3. ParagraphLayout mid-paragraph edit hits incremental via `layout_input_with_prev`.
    {
        let mut ts = isolated_inter();
        let p0 = "First short paragraph.";
        let p1 = "Second long wrapped paragraph that edits in the middle via ParagraphLayout splice. ".repeat(14);
        let p2 = "Third trailing paragraph.";
        let doc0 = format!("{p0}\n{p1}\n{p2}");
        let model = 0x8115_8116_0001u64;
        let h0 = fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let in0 = TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            ..TextInput::plain(&doc0, &[], style)
        };
        let TextLayout::Paragraphs(pl0) =
            ts.layout_text(&in0, true, 1.0, Some(280.0), Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert_eq!(pl0.paragraphs.len(), 3);
        ts.end_commit();

        let _ = take_incremental_hits();
        let mut p1_edit = p1.clone();
        p1_edit.insert_str(p1_edit.len() / 2, "!");
        let doc1 = format!("{p0}\n{p1_edit}\n{p2}");
        let h1 = fx_hash_bytes(doc1.as_bytes());
        let edit_at = p0.len() + 1 + p1.len() / 2;
        ParagraphLayout::note_edit_hint(
            doc1.as_ptr().addr(),
            doc1.len(),
            model,
            2,
            h1,
            Some((1, 2, h0, h1, edit_at as u32, 0, 1)),
        );
        let in1 = TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            ..TextInput::plain(&doc1, &[], style)
        };
        let prev_tl = TextLayout::Paragraphs(pl0.clone());
        let TextLayout::Paragraphs(pl1) =
            ts.layout_text(&in1, true, 1.0, Some(280.0), Alignment::Start, Some(&prev_tl))
        else {
            panic!("expected ParagraphLayout");
        };
        let (inc_hits, _) = take_incremental_hits();
        assert_eq!(inc_hits, 1, "ParagraphLayout mid-paragraph edit must hit incremental path");

        let mut cold = isolated_inter();
        let l_cold = cold.layout_rich(&p1_edit, &[], style, 1.0, Some(280.0));
        assert_layout_0ulp("paragraph_layout_mid_edit", &pl1.paragraphs[1].layout, &l_cold, &p1_edit, style.size);
    }
}

#[test]
fn changing_text_or_hanging_indent_alongside_edit_never_reuses_stale_positions() {
    let style = TextStyle::new(14.0, 400.0);
    let base = "Indented wrapped paragraphs must recompute line x-offsets whenever indentation changes alongside an edit. ".repeat(10);
    let mut ts = isolated_inter();
    let in0 = TextInput {
        text_indent: 18.0,
        hanging_indent: HangingIndent::Points(12.0),
        ..TextInput::plain(&base, &[], style)
    };
    let _ = ts.layout_input(&in0, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    ts.end_commit();

    // Edit text AND change text_indent + hanging_indent in the same step.
    let mut edited = base.clone();
    edited.insert_str(edited.len() / 2, "UPDATED ");
    let in1 = TextInput {
        text_indent: 4.0,
        hanging_indent: HangingIndent::Points(24.0),
        ..TextInput::plain(&edited, &[], style)
    };
    let _ = take_incremental_hits();
    let l_inc = ts.layout_input(&in1, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    let (hits_on_indent_change, _) = take_incremental_hits();
    assert_eq!(hits_on_indent_change, 0, "indent change must bypass stale IncrementalConfigKey slot");

    let mut cold = isolated_inter();
    let l_cold = cold.layout_input(&in1, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    assert_layout_0ulp("indent_change_with_edit", &l_inc, &l_cold, &edited, style.size);

    // Subsequent edit at the new indentation hits incremental with 0-ULP parity.
    ts.end_commit();
    let mut edited2 = edited.clone();
    edited2.insert_str(edited2.len() / 2, "!");
    let in2 = TextInput {
        text_indent: 4.0,
        hanging_indent: HangingIndent::Points(24.0),
        ..TextInput::plain(&edited2, &[], style)
    };
    let l_inc2 = ts.layout_input(&in2, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    let (hits_steady, _) = take_incremental_hits();
    assert_eq!(hits_steady, 1, "steady edit at new indentation must hit incremental");
    let mut cold2 = isolated_inter();
    let l_cold2 = cold2.layout_input(&in2, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    assert_layout_0ulp("indent_steady_edit", &l_inc2, &l_cold2, &edited2, style.size);
}

#[test]
fn run_advance_0ulp_parity_2048_n_to_h_14px_kern_disabled() {
    let style = TextStyle::new(14.0, 400.0);
    let no_kern = [(*b"kern", 0u16)];
    let old_text = "n".repeat(2_048);
    let mut new_text = old_text.clone();
    new_text.replace_range(1_024..1_025, "h");

    let mut inc = isolated_inter();
    let in0 = TextInput { element_features: &no_kern, ..TextInput::plain(&old_text, &[], style) };
    let _ = inc.layout_input(&in0, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    inc.end_commit();

    let _ = take_incremental_hits();
    let in1 = TextInput { element_features: &no_kern, ..TextInput::plain(&new_text, &[], style) };
    let l_inc = inc.layout_input(&in1, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    let (hits, _) = take_incremental_hits();
    assert_eq!(hits, 1, "2048 'n'->'h' edit must hit incremental path");

    let mut cold = isolated_inter();
    let l_cold = cold.layout_input(&in1, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    assert_layout_0ulp("layout_2048_n_to_h_no_kern", &l_inc, &l_cold, &new_text, style.size);
}
