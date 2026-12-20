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
use rune_font::{FontRef, Tag};

use super::take_incremental_hits;
use crate::atlas::AtlasGlyph;
use crate::engine::breaker::splice::last_rebuilt_lines;
use crate::engine::breaker::{MASK_PLACED, MaskEpochStamp, PackedMask};
use crate::fonts::blob::FontBlob;
use crate::fonts_tests::system_fonts::tests::make_test_font;
use crate::fonts::trak::Traks;
use crate::layout::cache::{CACHES_GAUGE, LAYOUTS_GAUGE};
use crate::paragraphs::ParagraphLayout;
use crate::paragraphs::keying::hints::fx_hash_bytes;
use crate::{
    Affinity, Alignment, BrokenParagraph, Cursor, Flow, FontConfig, HangingIndent, Keep, TextDir,
    TextInput, TextLayout, TextSystem, cursor_from_point, cursor_geometry, range_boxes,
};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const CLEAN_GAP: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift     under a steady coastal breeze. Pebble willow ember tide along the breakwater ";

pub(super) fn next_test_model_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x8115_8116_1000);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn note_test_hint(text: &str, model: u64, rev: u64) {
    ParagraphLayout::note_edit_hint(
        text.as_ptr().addr(),
        text.len(),
        model,
        rev,
        fx_hash_bytes(text.as_bytes()),
        None,
    );
}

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

pub(super) fn isolated_inter() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .bundled_fonts(false)
            .families("Inter", "Inter")
            .system_fonts(false),
    )
}

fn isolated_inter_no_gsub() -> TextSystem {
    let bytes = rebuild_sfnt(INTER, &[*b"GSUB"], &[]);
    TextSystem::with_config(
        FontConfig::new()
            .with_font(bytes)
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

fn rebuild_sfnt(base: &[u8], drop_tags: &[[u8; 4]], extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len());
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        if drop_tags.contains(&tag) || extra.iter().any(|(t, _)| *t == tag) { continue; }
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, base[off..off + len].to_vec()));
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
    // Strip IBM Plex Mono's contextual GSUB so the synthetic STAT+trak face is window-safe.
    let bytes = rebuild_sfnt(
        &base,
        &[*b"GSUB"],
        &[(*b"STAT", minimal_stat_table()), (*b"trak", system_like_trak_table())],
    );
    let fr = FontRef::from_index(&bytes, 0).expect("valid synthetic trak SFNT");
    assert!(fr.table_data(Tag::new(*b"STAT")).is_some() && fr.table_data(Tag::new(*b"trak")).is_some());
    assert!(
        Traks::new().has_trak(&FontBlob::from_vec(bytes.clone()), 0),
        "synthetic font must carry STAT + trak"
    );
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
    assert_eq!(a.lines.iter().map(|l| (l.byte_start, l.byte_end)).collect::<Vec<_>>(), b.lines.iter().map(|l| (l.byte_start, l.byte_end)).collect::<Vec<_>>(), "{label}: line_byte_ranges");
    assert_eq!(a.shaped.runs.len(), b.shaped.runs.len(), "{label}: shaped.runs.len");
    for (ri, (ra, rb)) in a.shaped.runs.iter().zip(b.shaped.runs.iter()).enumerate() {
        assert_eq!(ra.advance.to_bits(), rb.advance.to_bits(), "{label}: shaped.runs[{ri}].advance");
    }
    assert_eq!(a.shaped.clusters.len(), b.shaped.clusters.len(), "{label}: shaped.clusters.len");
    for (ci, (ca, cb)) in a.shaped.clusters.iter().zip(b.shaped.clusters.iter()).enumerate() {
        assert_eq!(
            (ca.byte_start, a.shaped.cluster_byte_len(ci), ca.flags, ca.advance.to_bits()),
            (cb.byte_start, b.shaped.cluster_byte_len(ci), cb.flags, cb.advance.to_bits()),
            "{label}: shaped.clusters[{ci}]",
        );
        if ca.is_inline_glyph() {
            assert_eq!(ca.glyph_data, cb.glyph_data, "{label}: shaped.clusters[{ci}] inline glyph_id");
        } else {
            let (gla, glb) = (a.shaped.cluster_glyph_len(ci), b.shaped.cluster_glyph_len(ci));
            assert_eq!(gla, glb, "{label}: shaped.clusters[{ci}] glyph_len");
            for k in 0..gla {
                let (ga, gb) = (
                    a.shaped.glyphs[ca.glyph_data as usize + k],
                    b.shaped.glyphs[cb.glyph_data as usize + k],
                );
                assert_eq!(
                    (ga.id, ga.x.to_bits(), ga.y.to_bits(), ga.advance.to_bits()),
                    (gb.id, gb.x.to_bits(), gb.y.to_bits(), gb.advance.to_bits()),
                    "{label}: shaped.clusters[{ci}] glyph[{k}]",
                );
            }
        }
    }
    for (li, (la, lb)) in a.lines().zip(b.lines()).enumerate() {
        let (ma, mb) = (la.metrics(), lb.metrics());
        assert_eq!(ma.baseline.to_bits(), mb.baseline.to_bits(), "{label}: line {li} baseline");
        assert_eq!(ma.advance.to_bits(), mb.advance.to_bits(), "{label}: line {li} advance");
        assert_eq!(ma.offset.to_bits(), mb.offset.to_bits(), "{label}: line {li} offset");
        assert_eq!(la.break_reason(), lb.break_reason(), "{label}: line {li} reason");
        assert_eq!(la.text_range(), lb.text_range(), "{label}: line {li} text_range");
    }
    let mut bt = Vec::new();
    let sa = a.borrow_inline_glyphs(&mut bt).0;
    let sb = b.borrow_inline_glyphs(&mut bt).0;
    assert_eq!(sa.is_some(), sb.is_some(), "{label}: has_inline_glyphs");
    if let (Some(sa), Some(sb)) = (sa, sb) {
        assert_eq!(sa.broken_glyphs.len(), sb.broken_glyphs.len(), "{label}: broken_glyphs.len");
        for (i, (ga, gb)) in sa.broken_glyphs.iter().zip(sb.broken_glyphs.iter()).enumerate() {
            assert_eq!(
                (ga.pen_x.to_bits(), ga.y.to_bits(), ga.byte, ga.id, sa.glyph_id(i), ga.run_meta),
                (gb.pen_x.to_bits(), gb.y.to_bits(), gb.byte, gb.id, sb.glyph_id(i), gb.run_meta),
                "{label}: broken_glyph {i}",
            );
        }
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

    // 1a. 200 edits on non-contextual Inter (full GPOS kerning, GSUB stripped) across scales 1.0..=2.0.
    let mut total_edits = 0usize;
    let mut total_hits = 0usize;
    for &scale in &scales {
        let mut inc = isolated_inter_no_gsub();
        let mut text = "AV To WA fi ffi office workflow wraps across columns cleanly. ".repeat(14);
        let max_w = Some(280.0 * scale);
        let model = next_test_model_id();
        let _ = take_incremental_hits();
        note_test_hint(&text, model, 1);
        let _ = inc.layout_rich(&text, &[], style, scale, max_w);
        inc.end_commit();
        for step in 0..40 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(7)).min(text.len()));
            let ins = ascii_ops[rng.range(ascii_ops.len())];
            text.replace_range(pos..del_end, ins);
            note_test_hint(&text, model, (step + 2) as u64);
            let l_inc = inc.layout_rich(&text, &[], style, scale, max_w);
            inc.end_commit();
            let mut cold = isolated_inter_no_gsub();
            let l_cold = cold.layout_rich(&text, &[], style, scale, max_w);
            assert_layout_0ulp(&format!("inter_gpos scale={scale} step={step}"), &l_inc, &l_cold, &text, style.size * scale);
            total_edits += 1;
        }
        total_hits += take_incremental_hits().0;
    }

    // 1b. 100 edits on bundled contextual Inter: clean ASCII prose (certified via AsciiShapeTable)
    //     plus contextual AV/To/WA/fi/ffi parity edits (fail-closed when contextual pairs appear).
    {
        let clean_ops = ["a", "m", " ", "harbor ", "breeze ", ""];
        let mut inc = isolated_inter();
        let mut text = CLEAN_GAP.repeat(6);
        let max_w = Some(280.0);
        let model = next_test_model_id();
        note_test_hint(&text, model, 1);
        let _ = inc.layout_rich(&text, &[], style, 1.0, max_w);
        inc.end_commit();
        let _ = take_incremental_hits();
        for step in 0..50 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(5)).min(text.len()));
            text.replace_range(pos..del_end, clean_ops[rng.range(clean_ops.len())]);
            note_test_hint(&text, model, (step + 2) as u64);
            let l_inc = inc.layout_rich(&text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter();
            let l_cold = cold.layout_rich(&text, &[], style, 1.0, max_w);
            assert_layout_0ulp(&format!("inter_clean step={step}"), &l_inc, &l_cold, &text, style.size);
            total_edits += 1;
        }
        let (clean_hits, _) = take_incremental_hits();
        assert!(clean_hits >= 30, "clean ASCII on contextual Inter must stay incremental via AsciiShapeTable (got {clean_hits}/50)");
        total_hits += clean_hits;

        let mut lig_text = "AV To WA fi ffi office workflow a->b wraps cleanly. ".repeat(14);
        let lig_model = next_test_model_id();
        note_test_hint(&lig_text, lig_model, 1);
        let _ = inc.layout_rich(&lig_text, &[], style, 1.0, max_w);
        inc.end_commit();
        for step in 0..50 {
            let pos = char_boundary_at(&lig_text, rng.range(lig_text.len() + 1));
            let del_end = char_boundary_at(&lig_text, (pos + rng.range(5)).min(lig_text.len()));
            lig_text.replace_range(pos..del_end, ascii_ops[rng.range(ascii_ops.len())]);
            note_test_hint(&lig_text, lig_model, (step + 2) as u64);
            let l_inc = inc.layout_rich(&lig_text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter();
            let l_cold = cold.layout_rich(&lig_text, &[], style, 1.0, max_w);
            assert_layout_0ulp(&format!("inter_ctx step={step}"), &l_inc, &l_cold, &lig_text, style.size);
            total_edits += 1;
        }
    }

    // 2. 120 edits on forced-HarfRust + synthetic `STAT`+`trak` font at 1x and 2x scale.
    for scale in [1.0_f32, 2.0_f32] {
        let mut inc = make_trak_font_system();
        inc.engine_scratch.shaper.ascii_fast_path = false;
        let mut text = "Synthetic AAT trak font edits stay bit-exact at both 1x and 2x scale. ".repeat(12);
        let max_w = Some(260.0 * scale);
        let model = next_test_model_id();
        let _ = take_incremental_hits();
        note_test_hint(&text, model, 1);
        let _ = inc.layout_rich(&text, &[], style, scale, max_w);
        inc.end_commit();
        for step in 0..60 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(5)).min(text.len()));
            let ins = ascii_ops[rng.range(ascii_ops.len())];
            text.replace_range(pos..del_end, ins);
            note_test_hint(&text, model, (step + 2) as u64);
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
        let mut inc = isolated_inter_no_gsub();
        let mut text = concat!(
            "Hello café naïve 👨‍👩‍👧‍👦 🇺🇸 日本語テスト。 ",
            "مرحبا بالعالم mixed bidi text wraps across lines. ",
            "More Latin words for safe anchors and wrapping. ",
        )
        .repeat(6);
        let uni_ops = ["x", "é", " ", "word ", "مرحبا", "日本語", "🇺🇸", ""];
        let max_w = Some(290.0);
        let model = next_test_model_id();
        note_test_hint(&text, model, 1);
        let _ = inc.layout_rich(&text, &[], style, 1.0, max_w);
        inc.end_commit();
        let _ = take_incremental_hits();
        for step in 0..90 {
            let pos = char_boundary_at(&text, rng.range(text.len() + 1));
            let del_end = char_boundary_at(&text, (pos + rng.range(6)).min(text.len()));
            let ins = uni_ops[rng.range(uni_ops.len())];
            text.replace_range(pos..del_end, ins);
            note_test_hint(&text, model, (step + 2) as u64);
            let l_inc = inc.layout_rich(&text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter_no_gsub();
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
            note_test_hint(&bracket_text, model, (step + 100) as u64);
            let l_inc = inc.layout_rich(&bracket_text, &[], style, 1.0, max_w);
            inc.end_commit();
            let mut cold = isolated_inter_no_gsub();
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
        let mut ts = isolated_inter_no_gsub();
        ts.engine_scratch.shaper.ascii_fast_path = false;
        let mut text = seed.repeat(target_len / seed.len() + 1);
        text.truncate(target_len);
        let max_w = Some(340.0);

        let model = next_test_model_id();
        note_test_hint(&text, model, 1);
        let l0 = ts.layout_rich(&text, &[], style, 1.0, max_w);
        // Simulate warm inline masks when within MAX_INLINE_GLYPHS.
        let stamp = MaskEpochStamp { owner_id: 7, k_bits: 1.0_f32.to_bits(), ..MaskEpochStamp::default() };
        if l0.ensure_inline_glyphs(&mut Vec::new()) {
            let mask = PackedMask::pack_atlas(
                AtlasGlyph { x: 4, y: 8, w: 6, h: 10, left: 0, top: 8, page: 0, lcd: false },
                [0, 0],
                0,
            )
            .unwrap();
            if let Some(g0) = l0.inline_glyphs.borrow().as_deref() { for s in &g0.glyph_masks { s.set(mask); } g0.mask_stamp.set(stamp); }
        }
        ts.end_commit();

        let _ = take_incremental_hits();
        let before_analyzed = ts.engine_scratch.analyzer.analyzed_bytes();
        let before_harf = ts.engine_scratch.shaper.harf_bytes_submitted();

        let mid = text.len() / 2;
        let mut next = text.clone();
        next.insert(mid, 'q');
        note_test_hint(&next, model, 2);
        let l1 = ts.layout_rich(&next, &[], style, 1.0, max_w);
        let (inc_hits, _) = take_incremental_hits();
        let d_analyzed = ts.engine_scratch.analyzer.analyzed_bytes() - before_analyzed;
        let d_harf = ts.engine_scratch.shaper.harf_bytes_submitted() - before_harf;

        assert_eq!(inc_hits, 1, "len={target_len}: must hit incremental pipeline");
        assert!(d_analyzed <= 1_024, "len={target_len}: analyzed_bytes={d_analyzed} > 1024");
        assert!(d_harf <= 1_024, "len={target_len}: harf_bytes={d_harf} > 1024");
        assert!(last_rebuilt_lines() <= 6, "len={target_len}: rebuilt_lines={} > 6", last_rebuilt_lines());
        if l0.has_inline_glyphs() && l1.has_inline_glyphs() {
            let g1 = l1.inline_glyphs.borrow(); let g1 = g1.as_deref().unwrap();
            assert_eq!(g1.mask_stamp.get(), stamp);
            let pre_end = g1.line_glyph_ranges[0].1 as usize;
            let suf_start = g1.line_glyph_ranges.last().unwrap().0 as usize;
            assert!(g1.glyph_masks[..pre_end].iter().all(|m| m.get().state() == MASK_PLACED));
            assert!(g1.glyph_masks[suf_start..].iter().all(|m| m.get().state() == MASK_PLACED));
        }

        let mut cold = isolated_inter_no_gsub();
        cold.engine_scratch.shaper.ascii_fast_path = false;
        let l_cold = cold.layout_rich(&next, &[], style, 1.0, max_w);
        assert_layout_0ulp(&format!("scale_32k len={target_len}"), &l1, &l_cold, &next, style.size);
    }
}

#[test]
fn gauge_pool_mincontent_to_definite_paragraph_layout_and_secret_zero_retention() {
    let style = TextStyle::new(14.0, 400.0);
    let base = CLEAN_GAP.repeat(8);

    // 1. Keep::Secret and spec.redacted retain exact 0 B in IncrementalEditCache.
    {
        let mut ts = isolated_inter();
        note_test_hint(&base, next_test_model_id(), 1);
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

    // 2. Zero extra Weak count (isolating L1's 1 Weak), BrokenParagraphPool recycling, and
    //    two-pass MinContent -> Definite(w).
    {
        let mut ts = isolated_inter();
        let model = next_test_model_id();
        note_test_hint(&base, model, 1);
        let l0 = ts.layout_rich(&base, &[], style, 1.0, Some(300.0));
        let sk0 = ts.layouts.values().next().expect("cached layout").shape();
        let mut ref_ts = isolated_inter();
        let mut ref_in = TextInput::plain(&base, &[], style);
        ref_in.redacted = true; // bypasses IncrementalEditCache while populating the same L1 cache
        let l_ref = ref_ts.layout_input(&ref_in, 1.0, Some(300.0), Alignment::Start, Keep::Cached);
        assert_eq!(ref_ts.incremental_edit.slot_count(), 0);
        assert_eq!(
            Rc::weak_count(&l0),
            Rc::weak_count(&l_ref),
            "IncrementalEditCache must add 0 Weak<BrokenParagraph> handles beyond L1's single Weak",
        );
        assert!(ts.incremental_edit.gauge_bytes() > 0);
        drop(l0);
        ts.end_commit();

        let _ = take_incremental_hits();
        let mut edited = base.clone();
        edited.insert(edited.len() / 2, 'm');
        note_test_hint(&edited, model, 2);
        ts.supersede(sk0);
        // Pass 1: Taffy MinContent probe (Some(0.0)).
        let min_l = ts.layout_rich(&edited, &[], style, 1.0, Some(0.0));
        // Pass 2: Taffy Definite(w) layout in the SAME commit hits same_commit_diff!
        let def_l = ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
        let (inc_hits, same_commit_hits) = take_incremental_hits();
        assert_eq!(inc_hits, 1, "Pass 1 must hit Stage-1 incremental");
        assert_eq!(same_commit_hits, 1, "Pass 2 MinContent->Definite must hit Stage-2 incremental");
        assert_eq!(Rc::weak_count(&def_l), Rc::weak_count(&l_ref));

        let mut cold = isolated_inter();
        let cold_l = cold.layout_rich(&edited, &[], style, 1.0, Some(300.0));
        assert_layout_0ulp("mincontent_to_definite", &def_l, &cold_l, &edited, style.size);

        // Supersede + end_commit evicts L1's Weak and recycles the superseded BrokenParagraph into BrokenParagraphPool.
        drop(min_l);
        drop(def_l);
        ts.end_commit();
        assert!(
            ts.layouts.recycled_count() > 0,
            "superseded BrokenParagraph must recycle into BrokenParagraphPool",
        );
        ts.rest_held_only();
        assert_eq!(ts.incremental_edit.gauge_bytes(), 0);
        assert_eq!(ts.cached_layout_count(), 0);
        assert!(LAYOUTS_GAUGE.get() >= 0);
        assert!(CACHES_GAUGE.get() >= 0);

        note_test_hint(&edited, model, 3);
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
        let p1 = CLEAN_GAP.repeat(8);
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
        p1_edit.insert(p1_edit.len() / 2, 'm');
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
        let TextLayout::Paragraphs(cold_pl) =
            cold.layout_text(&in1, true, 1.0, Some(280.0), Alignment::Start, None)
        else {
            panic!("expected cold ParagraphLayout");
        };
        assert_layout_0ulp(
            "paragraph_layout_mid_edit",
            &pl1.paragraphs[1].layout,
            &cold_pl.paragraphs[1].layout,
            &p1_edit,
            style.size,
        );
    }
}

#[test]
fn changing_text_or_hanging_indent_alongside_edit_never_reuses_stale_positions() {
    let style = TextStyle::new(14.0, 400.0);
    let base = CLEAN_GAP.repeat(8);
    let mut ts = isolated_inter();
    let model = next_test_model_id();
    let in0 = TextInput {
        text_indent: 18.0,
        hanging_indent: HangingIndent::Points(12.0),
        ..TextInput::plain(&base, &[], style)
    };
    note_test_hint(&base, model, 1);
    let _ = ts.layout_input(&in0, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    ts.end_commit();

    // Edit text AND change text_indent + hanging_indent in the same step.
    let mut edited = base.clone();
    edited.insert_str(edited.len() / 2, "harbor ");
    let in1 = TextInput {
        text_indent: 4.0,
        hanging_indent: HangingIndent::Points(24.0),
        ..TextInput::plain(&edited, &[], style)
    };
    let _ = take_incremental_hits();
    note_test_hint(&edited, model, 2);
    let l_inc = ts.layout_input(&in1, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    let (hits_on_indent_change, _) = take_incremental_hits();
    assert_eq!(hits_on_indent_change, 0, "indent change must bypass stale IncrementalConfigKey slot");

    let mut cold = isolated_inter();
    let l_cold = cold.layout_input(&in1, 1.0, Some(260.0), Alignment::Start, Keep::Cached);
    assert_layout_0ulp("indent_change_with_edit", &l_inc, &l_cold, &edited, style.size);

    // Subsequent edit at the new indentation hits incremental with 0-ULP parity.
    ts.end_commit();
    let mut edited2 = edited.clone();
    edited2.insert(edited2.len() / 2, 'm');
    let in2 = TextInput {
        text_indent: 4.0,
        hanging_indent: HangingIndent::Points(24.0),
        ..TextInput::plain(&edited2, &[], style)
    };
    note_test_hint(&edited2, model, 3);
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
    let model = next_test_model_id();
    let in0 = TextInput { element_features: &no_kern, ..TextInput::plain(&old_text, &[], style) };
    note_test_hint(&old_text, model, 1);
    let _ = inc.layout_input(&in0, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    inc.end_commit();

    let _ = take_incremental_hits();
    let in1 = TextInput { element_features: &no_kern, ..TextInput::plain(&new_text, &[], style) };
    note_test_hint(&new_text, model, 2);
    let l_inc = inc.layout_input(&in1, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    let (hits, _) = take_incremental_hits();
    assert_eq!(hits, 1, "2048 'n'->'h' edit must hit incremental path");

    let mut cold = isolated_inter();
    let l_cold = cold.layout_input(&in1, 1.0, Some(320.0), Alignment::Start, Keep::Cached);
    assert_layout_0ulp("layout_2048_n_to_h_no_kern", &l_inc, &l_cold, &new_text, style.size);
}

/// Builds a minimal OpenType `GSUB` v1.0 table with default `calt` rule `sub A' b*40 d by Z;`
/// using Lookup 0 (`SingleSubst` Format 2) and Lookup 1 (`ChainedSequenceContext` Format 3).
fn build_calt_long_lookahead_gsub(gid_a: u16, gid_z: u16, gid_b: u16, gid_d: u16) -> Vec<u8> {
    let mut g = Vec::new();
    let push_u16 = |buf: &mut Vec<u8>, v: u16| buf.extend_from_slice(&v.to_be_bytes());
    let cov1 = |gid: u16| -> [u8; 6] {
        let mut b = [0u8; 6];
        b[0..2].copy_from_slice(&1u16.to_be_bytes());
        b[2..4].copy_from_slice(&1u16.to_be_bytes());
        b[4..6].copy_from_slice(&gid.to_be_bytes());
        b
    };

    // GSUB header (10 bytes): version 1.0, ScriptList=10, FeatureList=36, LookupList=50.
    push_u16(&mut g, 1);
    push_u16(&mut g, 0);
    push_u16(&mut g, 10);
    push_u16(&mut g, 36);
    push_u16(&mut g, 50);

    // ScriptList at 10 (26 bytes): DFLT + latn -> Script(14) -> LangSys(18) -> feature [0].
    push_u16(&mut g, 2);
    g.extend_from_slice(b"DFLT");
    push_u16(&mut g, 14);
    g.extend_from_slice(b"latn");
    push_u16(&mut g, 14);
    push_u16(&mut g, 4); // defaultLangSysOffset from Script(14) -> 18
    push_u16(&mut g, 0); // langSysCount
    push_u16(&mut g, 0); // lookupOrderOffset
    push_u16(&mut g, 0xFFFF); // requiredFeatureIndex
    push_u16(&mut g, 1); // featureIndexCount
    push_u16(&mut g, 0); // featureIndices[0]

    // FeatureList at 36 (14 bytes): calt -> Feature(8) -> lookup [1].
    push_u16(&mut g, 1);
    g.extend_from_slice(b"calt");
    push_u16(&mut g, 8);
    push_u16(&mut g, 0); // featureParamsOffset
    push_u16(&mut g, 1); // lookupIndexCount
    push_u16(&mut g, 1); // lookupListIndices[0] = ChainContext Lookup 1

    // LookupList at 50: count=2, offsets [6, 28].
    push_u16(&mut g, 2);
    push_u16(&mut g, 6);  // Lookup 0 offset (22 bytes)
    push_u16(&mut g, 28); // Lookup 1 offset

    // Lookup 0: SingleSubst Format 2 (A -> Z), 22 bytes total (8B header + 8B subtable + 6B cov).
    push_u16(&mut g, 1); // lookupType = SingleSubst
    push_u16(&mut g, 0); // lookupFlag
    push_u16(&mut g, 1); // subTableCount
    push_u16(&mut g, 8); // subtableOffset
    push_u16(&mut g, 2); // substFormat = 2
    push_u16(&mut g, 8); // coverageOffset
    push_u16(&mut g, 1); // glyphCount
    push_u16(&mut g, gid_z);
    g.extend_from_slice(&cov1(gid_a));

    // Lookup 1: ChainedSequenceContext Format 3 (`sub A' b*40 d by Z;`).
    push_u16(&mut g, 6); // lookupType = ChainContext
    push_u16(&mut g, 0); // lookupFlag
    push_u16(&mut g, 1); // subTableCount
    push_u16(&mut g, 8); // subtableOffset
    let cov_a_off = 98u16; // 2*5 + 1*2 + 41*2 + 4 = 98
    let cov_b_off = cov_a_off + 6;
    let cov_d_off = cov_b_off + 6;
    push_u16(&mut g, 3);  // substFormat = 3
    push_u16(&mut g, 0);  // backtrackGlyphCount
    push_u16(&mut g, 1);  // inputGlyphCount
    push_u16(&mut g, cov_a_off);
    push_u16(&mut g, 41); // lookaheadGlyphCount (40 'b' + 1 'd')
    for _ in 0..40 {
        push_u16(&mut g, cov_b_off);
    }
    push_u16(&mut g, cov_d_off);
    push_u16(&mut g, 1); // seqLookupCount
    push_u16(&mut g, 0); // sequenceIndex = 0 ('A')
    push_u16(&mut g, 0); // lookupListIndex = 0 (A -> Z)
    g.extend_from_slice(&cov1(gid_a));
    g.extend_from_slice(&cov1(gid_b));
    g.extend_from_slice(&cov1(gid_d));
    g
}

fn make_calt_long_lookahead_system() -> TextSystem {
    // Sorted unique codepoints -> gids 1..=95 in IBM Plex Mono (all 'A'..'q' have equal advance 600).
    let cps: Vec<char> = (0x20u32..=0x7Eu32).filter_map(char::from_u32).collect();
    let base = make_test_font("CaltLongSans", &cps, false);
    let gid = |b: u8| (b - 0x20 + 1) as u16;
    let gsub = build_calt_long_lookahead_gsub(gid(b'A'), gid(b'Z'), gid(b'b'), gid(b'd'));
    let bytes = rebuild_sfnt(&base, &[*b"GPOS", *b"GDEF"], &[(*b"GSUB", gsub)]);
    let fr = FontRef::from_index(&bytes, 0).expect("valid synthetic calt SFNT");
    assert!(fr.table_data(Tag::new(*b"GSUB")).is_some());
    assert!(!crate::engine::incremental::face_is_window_safe(&bytes, 0), "calt ChainContext font must fail window-safe audit");
    let kerx_bytes = rebuild_sfnt(&base, &[*b"GSUB", *b"GPOS", *b"GDEF"], &[(*b"kerx", vec![0u8; 8])]);
    assert!(!crate::engine::incremental::face_is_window_safe(&kerx_bytes, 0), "AAT kerx font must fail window-safe audit");
    TextSystem::with_config(
        FontConfig::new()
            .with_font(bytes)
            .bundled_fonts(false)
            .families("CaltLongSans", "CaltLongSans")
            .system_fonts(false),
    )
}

#[test]
fn contextual_calt_long_lookahead_never_leaves_stale_glyph_at_index_512() {
    let style = TextStyle::new(14.0, 400.0);
    let mut old_text = "q".repeat(512);
    old_text.push('A');
    old_text.push_str(&"b".repeat(40));
    old_text.push('c');

    let mut new_text = old_text.clone();
    new_text.pop();
    new_text.push('d');

    let mut ts = make_calt_long_lookahead_system();
    let model = next_test_model_id();
    note_test_hint(&old_text, model, 1);
    let l0 = ts.layout_rich(&old_text, &[], style, 1.0, Some(600.0));
    let before_gid = l0.borrow_inline_glyphs(&mut Vec::new()).0.unwrap().broken_glyphs[512].id;
    drop(l0);
    ts.end_commit();

    let _ = take_incremental_hits();
    note_test_hint(&new_text, model, 2);
    let l1 = ts.layout_rich(&new_text, &[], style, 1.0, Some(600.0));
    let (hits, _) = take_incremental_hits();
    assert_eq!(hits, 0, "contextual calt rule touching 'A'+'b' must fail closed to full-run shaping");

    let mut fresh_ts = make_calt_long_lookahead_system();
    let fresh = fresh_ts.layout_rich(&new_text, &[], style, 1.0, Some(600.0));
    let fresh_gid = fresh.borrow_inline_glyphs(&mut Vec::new()).0.unwrap().broken_glyphs[512].id;
    let l1_gid = l1.borrow_inline_glyphs(&mut Vec::new()).0.unwrap().broken_glyphs[512].id;
    assert_ne!(
        fresh_gid,
        before_gid,
        "sanity: calt rule sub A' b*40 d by Z must substitute 'A' -> 'Z' when 'c' becomes 'd'",
    );
    assert_eq!(
        l1_gid,
        fresh_gid,
        "broken_glyphs[512].id must not remain stale after distant c->d edit",
    );
    assert_layout_0ulp("calt_long_lookahead", &l1, &fresh, &new_text, style.size);
}

#[test]
fn fallback_rebreak_rebinds_moved_incremental_slot_without_binding_ineligible() {
    let style = TextStyle::new(13.0, 400.0);
    let base = CLEAN_GAP.repeat(140); // ~20 KB single wrapping paragraph
    assert!(base.len() > 16 * 1024);

    // 1. Cold two-pass MinContent -> Definite(w) where MinContent is dropped before Definite(w)
    //    (evicted via Source::Moved): rebinding unlocks both Stage-1 and Stage-2 hits on edit 1.
    let mut ts = isolated_inter();
    let model1 = next_test_model_id();
    note_test_hint(&base, model1, 1);
    let min0 = ts.layout_rich(&base, &[], style, 1.0, Some(0.0));
    drop(min0);
    let def0 = ts.layout_rich(&base, &[], style, 1.0, Some(300.0));
    drop(def0);
    ts.end_commit();

    let mut edited = base.clone();
    edited.push('a');
    let _ = take_incremental_hits();
    note_test_hint(&edited, model1, 2);
    let min1 = ts.layout_rich(&edited, &[], style, 1.0, Some(0.0));
    drop(min1);
    let def1 = ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
    let (inc_hits, same_commit_hits) = take_incremental_hits();
    assert!(inc_hits >= 1, "expected Stage-1 incremental hit after cold two-pass rebreak, got {inc_hits}");
    assert!(same_commit_hits >= 1, "expected Stage-2 same-commit rebreak hit, got {same_commit_hits}");

    let mut cold = isolated_inter();
    let cold1 = cold.layout_rich(&edited, &[], style, 1.0, Some(300.0));
    assert_layout_0ulp("rebind_moved_rebreak", &def1, &cold1, &edited, style.size);

    // 2. When a caller keeps an Rc clone of MinContent alive across Definite(w), can_rebreak_in_place
    //    declines moving it so MinContent stays live in self.layouts and still gets an incremental hit.
    let mut held_ts = isolated_inter();
    let model2 = next_test_model_id();
    note_test_hint(&base, model2, 1);
    let held_min0 = held_ts.layout_rich(&base, &[], style, 1.0, Some(0.0));
    let held_def0 = held_ts.layout_rich(&base, &[], style, 1.0, Some(300.0));
    let _ = held_def0;
    drop(held_min0);
    held_ts.end_commit();
    let _ = take_incremental_hits();
    note_test_hint(&edited, model2, 2);
    let held_min1 = held_ts.layout_rich(&edited, &[], style, 1.0, Some(0.0));
    drop(held_min1);
    let held_def1 = held_ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
    assert!(take_incremental_hits().0 >= 1, "retained MinContent entry must still yield an incremental hit");
    assert_layout_0ulp("rebind_held_mincontent", &held_def1, &cold1, &edited, style.size);

    // 3. Ineligible rebreak (pretty = true) must NOT bind the slot to the pretty layout.
    let mut p_ts = isolated_inter();
    let model3 = next_test_model_id();
    note_test_hint(&base, model3, 1);
    let p_min = p_ts.layout_rich(&base, &[], style, 1.0, Some(0.0));
    drop(p_min);
    let pretty_in = TextInput { pretty: true, ..TextInput::plain(&base, &[], style) };
    let _ = p_ts.layout_input(&pretty_in, 1.0, Some(300.0), Alignment::Start, Keep::Cached);
    p_ts.end_commit();
    let _ = take_incremental_hits();
    note_test_hint(&edited, model3, 2);
    let _ = p_ts.layout_rich(&edited, &[], style, 1.0, Some(300.0));
    assert_eq!(take_incremental_hits().0, 0, "ineligible pretty rebreak must not rebind incremental slot");

    // 4. Evicting a same_commit_diff's prev_definite entry clears same_commit_diff instead of pointing at a new width.
    drop(def1);
    ts.end_commit();
    let mut edited2 = edited.clone();
    edited2.push('b');
    note_test_hint(&edited2, model1, 3);
    let _min2 = ts.layout_rich(&edited2, &[], style, 1.0, Some(0.0));
    let prev_def = ts.incremental_edit.slots.iter().flatten().find_map(|s| s.same_commit_diff).expect("same_commit_diff recorded");
    ts.rebind_moved_rebreak(prev_def.prev_definite_key, prev_def.prev_definite_layout_id, 999_999, 999_999, true);
    assert!(ts.incremental_edit.slots.iter().flatten().all(|s| s.same_commit_diff.is_none()), "same_commit_diff referencing evicted definite entry must be cleared");
}
#[test]
fn short_unhinted_and_distinct_model_strings_bypass_incremental_cache() {
    let style = TextStyle::new(14.0, 400.0);

    // 1. Short strings below `MIN_INCR_TEXT_BYTES` bypass incremental retention even when hinted.
    let mut ts = isolated_inter();
    let short_model = next_test_model_id();
    let s0 = "slot-0 #12";
    let s1 = "slot-1 #12";
    note_test_hint(s0, short_model, 1);
    drop(ts.layout_rich(s0, &[], style, 1.0, None));
    assert_eq!(ts.incremental_edit.slot_count(), 0);
    ts.end_commit();
    let _ = take_incremental_hits();
    note_test_hint(s1, short_model, 2);
    drop(ts.layout_rich(s1, &[], style, 1.0, None));
    assert_eq!(take_incremental_hits().0, 0);

    // 2. Unhinted long sibling strings do not populate or hijack `IncrementalEditCache`.
    let body = CLEAN_GAP.repeat(4);
    assert!(body.len() >= super::MIN_INCR_TEXT_BYTES);
    let u0 = format!("[000000] {body}");
    let u1 = format!("[000001] {body}");
    drop(ts.layout_rich(&u0, &[], style, 1.0, Some(360.0)));
    assert_eq!(ts.incremental_edit.slot_count(), 0);
    ts.end_commit();
    let _ = take_incremental_hits();
    drop(ts.layout_rich(&u1, &[], style, 1.0, Some(360.0)));
    assert_eq!(take_incremental_hits().0, 0);

    // 3. Distinct edit models with identical style/config never cross-match slots.
    let mut ts = isolated_inter();
    let model_a = next_test_model_id();
    let model_b = next_test_model_id();
    note_test_hint(&u0, model_a, 1);
    drop(ts.layout_rich(&u0, &[], style, 1.0, Some(360.0)));
    assert_eq!(ts.incremental_edit.slot_count(), 1);
    ts.end_commit();
    let _ = take_incremental_hits();
    note_test_hint(&u1, model_b, 1);
    drop(ts.layout_rich(&u1, &[], style, 1.0, Some(360.0)));
    assert_eq!(take_incremental_hits().0, 0);
}
