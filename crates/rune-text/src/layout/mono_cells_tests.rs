use std::num::NonZeroU8;

use crate::Affinity;
use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};

use super::*;
use crate::layout::cursor::{cursor_geometry, range_boxes};
use crate::layout::rich::{mono_tab_stops, mono_tab_stops_with_styles};
use crate::{Color, GlyphQuad, RichLayoutOptions, Span, SpanFamily, SpanStyle, TextSystem};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

/// Builds a deterministic SFNT font derived from bundled IBM Plex Mono (UPEM = 1000) with a
/// Format 12 `cmap` mapping each `(char, advance_units)` pair to a distinct non-empty outline
/// glyph (`gid >= 4`) and writing its exact advance into `hmtx`.
fn make_advance_font(family: &str, glyphs: &[(char, u16)]) -> Vec<u8> {
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in PLEX[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, PLEX[off..off + len].to_vec()));
    }

    let mut entries_sorted: Vec<(u32, u16)> = glyphs.iter().map(|&(c, adv)| (c as u32, adv)).collect();
    entries_sorted.sort_unstable_by_key(|&(cp, _)| cp);
    entries_sorted.dedup_by_key(|(cp, _)| *cp);
    assert!(entries_sorted.len() <= 25, "test font fixture expects <= 25 glyphs");

    // Assign glyph IDs 4.. (all verified non-empty outlines in IBM Plex Mono) and patch `hmtx`.
    let hmtx = tables
        .iter_mut()
        .find(|(tag, _)| tag == b"hmtx")
        .map(|(_, data)| data)
        .expect("IBM Plex Mono must have hmtx");

    let sub_len = (16 + 12 * entries_sorted.len()) as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID (Windows)
    cmap.extend_from_slice(&10u16.to_be_bytes()); // encodingID (Unicode full)
    cmap.extend_from_slice(&12u32.to_be_bytes()); // subtableOffset
    cmap.extend_from_slice(&12u16.to_be_bytes()); // format 12
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reserved
    cmap.extend_from_slice(&sub_len.to_be_bytes()); // length
    cmap.extend_from_slice(&0u32.to_be_bytes()); // language
    cmap.extend_from_slice(&(entries_sorted.len() as u32).to_be_bytes()); // numGroups
    for (i, &(cp, adv)) in entries_sorted.iter().enumerate() {
        let gid = (4 + i) as u32;
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&gid.to_be_bytes());
        let hmtx_off = (gid as usize) * 4;
        hmtx[hmtx_off..hmtx_off + 2].copy_from_slice(&adv.to_be_bytes());
    }

    let ps = family.replace(' ', "");
    let name_entries: [(u16, &str); 5] = [
        (1, family),
        (2, "Regular"),
        (4, family),
        (6, &ps),
        (16, family),
    ];
    let mut str_data = Vec::new();
    let mut records = Vec::new();
    for (name_id, val) in name_entries {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        let len = (str_data.len() as u16) - offset;
        records.push((name_id, len, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);

    tables.retain(|(tag, _)| !matches!(tag, b"cmap" | b"name"));
    tables.push((*b"cmap", cmap));
    tables.push((*b"name", name));
    tables.sort_by_key(|(tag, _)| *tag);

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
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

/// Builds an isolated `TextSystem` with Inter, IBM Plex Mono (600/1000 cell), and a synthetic
/// proportional CJK/Hangul/Katakana fallback reproducing the real-world ~1.5x CJK, ~1.35x dense
/// Hangul, and ~0.58x half-width Katakana advances.
fn make_cjk_mono_system() -> TextSystem {
    let cjk = make_advance_font(
        "Test Proportional CJK",
        &[
            // Japanese (~1.5x of 600 = 900)
            ('日', 900),
            ('本', 900),
            ('語', 900),
            ('テ', 900),
            ('ス', 900),
            ('ト', 900),
            // Korean standard + dense Hangul (~1.35x of 600 = 810)
            ('한', 840),
            ('국', 840),
            ('어', 840),
            ('뷁', 810),
            ('쀍', 810),
            ('꿻', 810),
            ('힢', 810),
            // CJK Ext B surrogate pair (~1.5x)
            ('𠮷', 900),
            // Half-width Katakana (~0.58x of 600 = 348)
            ('ﾊ', 348),
            ('ﾝ', 348),
            ('ｶ', 348),
            ('ｸ', 348),
            ('ﾅ', 348),
            // RTL Hebrew letters (1x cell = 600) & fullwidth mirrored parens (~1.5x = 900)
            ('א', 600),
            ('ש', 600),
            ('（', 900),
            ('）', 900),
        ],
    );
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let added = ts.add_font_bytes(cjk);
    assert_eq!(added, vec!["Test Proportional CJK"]);
    ts.apply_families(
        "Inter, \"Test Proportional CJK\"",
        "IBM Plex Mono, \"Test Proportional CJK\"",
    );
    ts
}

fn quad_key(q: &GlyphQuad) -> ([u32; 4], [u32; 2], u32, u32, u32, bool) {
    (q.rect.map(f32::to_bits), q.uv.map(f32::to_bits), q.ink, q.byte, q.color, q.lcd)
}

fn cluster_advance_at(layout: &BrokenParagraph, byte: usize) -> f32 {
    layout.cluster_at_byte(byte)
        .unwrap_or_else(|| panic!("missing cluster at byte {byte}"))
        .advance()
}

#[test]
fn cluster_cell_count_classifies_wide_halfwidth_narrow_and_skips_ascii_pua_complex() {
    // Wide / Fullwidth -> 2 cells.
    for s in ["日", "本", "語", "简", "繁", "𠮷", "𠮟", "한", "뷁", "쀍", "あ", "ア", "Ａ", "　", "。", "\u{1112}\u{1161}\u{11AB}"] {
        assert_eq!(cluster_cell_count(s), Some(2), "{s:?} must occupy 2 cells");
    }
    // Halfwidth Katakana, narrow symbols, box drawing, Braille -> 1 cell.
    for s in ["ﾊ", "ﾝ", "ｶ", "ｸ", "ﾅ", "｡", "┌", "─", "┬", "┐", "│", "└", "┴", "┘", "é", "e\u{0301}", "≤", "→", "⣿"] {
        assert_eq!(cluster_cell_count(s), Some(1), "{s:?} must occupy 1 cell");
    }
    // Emoji & regional flags -> 2 cells; explicit VS15 text presentation on non-CJK -> 1 cell.
    for s in ["🦀", "👨‍👩‍👧‍👦", "🇯🇵", "❤️", "1\u{FE0F}\u{20E3}"] {
        assert_eq!(cluster_cell_count(s), Some(2), "emoji {s:?} must occupy 2 cells");
    }
    assert_eq!(cluster_cell_count("⭐\u{FE0E}"), Some(1));
    // ASCII, PUA, zero-width controls, Arabic Tatweel, and cursive/complex scripts -> None (untouched).
    for s in ["a", " ", "->", "\u{E0B0}", "\u{200B}", "\u{200E}", "\u{0301}", "\u{0640}", "ع", "א", "क", "ก"] {
        assert_eq!(cluster_cell_count(s), None, "{s:?} must not be quantized");
    }
}


#[test]
fn mono_cjk_and_hangul_quantize_to_exact_two_cells_and_center_glyphs() {
    let mut ts = make_cjk_mono_system();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);

    for scale in [1.0_f32, 1.5, 2.0] {
        let cell_px = 0.6 * style.size * scale;
        let text = "日本語뷁쀍꿻힢𠮷";
        let layout = ts.layout_rich(text, &[], style, scale, None);

        let mut expected_x = 0.0f32;
        for (byte, ch) in text.char_indices() {
            let adv = cluster_advance_at(&layout, byte);
            assert!(
                (adv - 2.0 * cell_px).abs() < 1e-3,
                "char {ch:?} at scale {scale}: expected 2*cell ({}), got {adv}",
                2.0 * cell_px
            );
            let cur = crate::Cursor::from_byte_index(&layout, byte, Affinity::Downstream);
            let cx = cursor_geometry(&cur, &layout, 1.0).x0;
            assert!(
                (cx - expected_x).abs() < 1e-2,
                "cursor before {ch:?} at scale {scale}: expected {expected_x}, got {cx}"
            );
            // Hit-testing left and right halves of the quantized 2-cell slot must map to the
            // same cluster on the expected side.
            let line_mid_y = layout.get(0).unwrap().metrics().baseline * 0.5;
            let left_cur = crate::cursor_from_point(&layout, expected_x + 0.5 * cell_px, line_mid_y);
            let right_cur = crate::cursor_from_point(&layout, expected_x + 1.5 * cell_px, line_mid_y);
            assert_eq!(left_cur.index(), byte);
            assert_eq!(right_cur.index(), byte + ch.len_utf8());
            let sel = range_boxes(&layout, byte, byte + ch.len_utf8(), false);
            assert_eq!(sel.len(), 1, "single quantized cluster {ch:?} must emit one selection box");
            assert_eq!(sel[0].1, 0);
            assert!(
                (sel[0].0.x0 - expected_x).abs() < 1e-2
                    && (sel[0].0.x1 - (expected_x + 2.0 * cell_px)).abs() < 1e-2,
                "selection box for {ch:?} at scale {scale}: expected [{expected_x}, {}), got [{}, {}]",
                expected_x + 2.0 * cell_px,
                sel[0].0.x0,
                sel[0].0.x1,
            );
            expected_x += 2.0 * cell_px;
        }
        // Multi-cluster selection across quantized CJK + Hangul spans exact 2-cell boundaries.
        let multi = range_boxes(&layout, "日".len(), "日本語뷁".len(), false);
        assert_eq!(multi.len(), 1);
        assert!((multi[0].0.x0 - 2.0 * cell_px).abs() < 1e-2);
        assert!((multi[0].0.x1 - 8.0 * cell_px).abs() < 1e-2);
        assert!(
            (layout.full_width() - expected_x).abs() < 1e-2,
            "total width at scale {scale}: expected {expected_x}, got {}",
            layout.full_width()
        );

        // Verify direct and cached glyph emission match bit-for-bit and center each glyph inside
        // its quantized 2-cell slot.
        let mut direct = Vec::new();
        ts.glyphs_for_layout(&layout, scale, [0.0, 0.0], true, &mut direct);
        let mut cached = Vec::new();
        ts.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, true, f32::NEG_INFINITY..f32::INFINITY, &mut cached);
        assert_eq!(direct.len(), text.chars().count());
        assert_eq!(
            direct.iter().map(quad_key).collect::<Vec<_>>(),
            cached.iter().map(quad_key).collect::<Vec<_>>(),
            "direct and cached glyph emission must match bit-for-bit"
        );

        // First glyph `'日'` has natural advance 0.9*size*scale and target 1.2*size*scale, so its
        // centering shift is +0.15*size*scale compared to the same unquantized glyph in Sans.
        let sans_layout = ts.layout_rich("日", &[], TextStyle::new(14.0, 400.0).family(Family::Sans), scale, None);
        let mut sans_quads = Vec::new();
        ts.glyphs_for_layout(&sans_layout, scale, [0.0, 0.0], true, &mut sans_quads);
        let expected_shift = (2.0 * cell_px - 0.9 * style.size * scale) * 0.5;
        let actual_shift = direct[0].rect[0] - sans_quads[0].rect[0];
        assert!(
            (actual_shift - expected_shift).abs() <= 1.25,
            "centered '日' at scale {scale}: expected shift ~{expected_shift:.2}px, got {actual_shift:.2}px"
        );
    }
}

#[test]
fn mono_halfwidth_katakana_and_box_drawing_quantize_to_exact_one_cell() {
    let mut ts = make_cjk_mono_system();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let scale = 1.5;
    let cell_px = 0.6 * style.size * scale;

    let katakana = "ﾊﾝｶｸｶﾅ";
    let k_layout = ts.layout_rich(katakana, &[], style, scale, None);
    for (byte, ch) in katakana.char_indices() {
        let adv = cluster_advance_at(&k_layout, byte);
        assert!(
            (adv - cell_px).abs() < 1e-3,
            "halfwidth {ch:?}: expected 1*cell ({cell_px}), got {adv}"
        );
    }
    assert!((k_layout.full_width() - 6.0 * cell_px).abs() < 1e-2);

    // Verify centering shift on `'ﾊ'` (natural 0.348*size*scale vs target 0.6*size*scale).
    let mut mono_quads = Vec::new();
    ts.glyphs_for_layout(&k_layout, scale, [0.0, 0.0], true, &mut mono_quads);
    let sans_layout = ts.layout_rich("ﾊ", &[], TextStyle::new(14.0, 400.0).family(Family::Sans), scale, None);
    let mut sans_quads = Vec::new();
    ts.glyphs_for_layout(&sans_layout, scale, [0.0, 0.0], true, &mut sans_quads);
    let expected_shift = (cell_px - 0.348 * style.size * scale) * 0.5;
    let actual_shift = mono_quads[0].rect[0] - sans_quads[0].rect[0];
    assert!(
        (actual_shift - expected_shift).abs() <= 1.25,
        "centered 'ﾊ': expected shift ~{expected_shift:.2}px, got {actual_shift:.2}px"
    );

    // ASCII and box-drawing stay exact 1-cell advances.
    let box_line = "┌──┬──┐│A0│";
    let b_layout = ts.layout_rich(box_line, &[], style, scale, None);
    for (byte, ch) in box_line.char_indices() {
        let adv = cluster_advance_at(&b_layout, byte);
        assert!(
            (adv - cell_px).abs() < 1e-3,
            "ASCII/box {ch:?}: expected 1*cell ({cell_px}), got {adv}"
        );
    }
}

#[test]
fn mono_box_drawing_table_aligns_ascii_cjk_hangul_and_halfwidth_rows_exactly() {
    let mut ts = make_cjk_mono_system();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let scale = 1.5;
    let cell_px = 0.6 * style.size * scale;

    // Each row spans exactly 16 monospace cells:
    //   "┌──────────────┐" = 1 + 14 + 1 = 16
    //   "│ ASCII 123456 │" = 1 + 14 + 1 = 16
    //   "│ 日本語テスト │" = 1 + 1 + 6*2 + 1 + 1 = 16
    //   "│ 한국어 뷁쀍  │" = 1 + 1 + 3*2 + 1 + 2*2 + 2 + 1 = 16
    //   "│ ﾊﾝｶｸｶﾅ123456 │" = 1 + 1 + 6*1 + 6*1 + 1 + 1 = 16
    //   "└──────────────┘" = 1 + 14 + 1 = 16
    let table = concat!(
        "┌──────────────┐\n",
        "│ ASCII 123456 │\n",
        "│ 日本語テスト │\n",
        "│ 한국어 뷁쀍  │\n",
        "│ ﾊﾝｶｸｶﾅ123456 │\n",
        "└──────────────┘",
    );
    let layout = ts.layout_rich(table, &[], style, scale, None);
    assert_eq!(layout.len(), 6, "table must stay 6 lines");

    let expected_row_w = 16.0 * cell_px;
    let expected_right_col_x = 15.0 * cell_px;
    let mut row_start = 0usize;
    for (row_idx, (row, line)) in table.split('\n').zip(layout.lines()).enumerate() {
        let w = line.metrics().advance;
        assert!(
            (w - expected_row_w).abs() < 1e-2,
            "row {row_idx} advance {w} must equal 16*cell ({expected_row_w})"
        );
        let border_byte = row_start + row.rfind(['┐', '│', '┘']).expect("row right border");
        let cur = crate::Cursor::from_byte_index(&layout, border_byte, Affinity::Downstream);
        let right_x = cursor_geometry(&cur, &layout, 1.0).x0;
        assert!(
            (right_x - expected_right_col_x).abs() < 1e-2,
            "row {row_idx} right border x {right_x} must align with ASCII column 15 ({expected_right_col_x})"
        );
        row_start += row.len() + 1;
    }
}

#[test]
fn inline_mono_span_quantizes_while_proportional_ui_text_is_untouched() {
    let mut ts = make_cjk_mono_system();
    let sans = TextStyle::new(14.0, 400.0).family(Family::Sans);
    let scale = 2.0;
    let mono_cell_px = 0.6 * sans.size * scale;

    // 1. Pure proportional UI text must keep raw font advances (0.9*em CJK, 0.348*em Katakana)
    //    with zero quantization and zero center shift.
    let prop_text = "日本語ﾊﾝ";
    let prop = ts.layout_rich(prop_text, &[], sans, scale, None);
    let expected_cjk = 0.9 * sans.size * scale;
    let expected_hw = 0.348 * sans.size * scale;
    assert!(
        (cluster_advance_at(&prop, 0) - expected_cjk).abs() < 1e-3,
        "proportional CJK advance must stay untouched: expected {expected_cjk}, got {}",
        cluster_advance_at(&prop, 0)
    );
    let hw_byte = prop_text.find('ﾊ').unwrap();
    assert!(
        (cluster_advance_at(&prop, hw_byte) - expected_hw).abs() < 1e-3,
        "proportional halfwidth Katakana must stay untouched: expected {expected_hw}, got {}",
        cluster_advance_at(&prop, hw_byte)
    );
    for line in prop.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                assert_eq!(
                    gr.mono_shift_px(),
                    0.0,
                    "proportional runs must never carry mono centering shift"
                );
            }
        }
    }

    // 2. Inline `Span::mono()` with background decoration quantizes inside the span while
    //    keeping surrounding proportional CJK untouched and preserving the span's decoration.
    let mixed = "日 日本ﾊ 日";
    let mono_start = mixed.find("日本ﾊ").unwrap();
    let mono_end = mono_start + "日本ﾊ".len();
    let bg = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
    let spans = [Span::new(mono_start, mono_end).mono().bg(bg, 2.0)];
    let mixed_layout = ts.layout_rich(mixed, &spans, sans, scale, None);
    assert!((cluster_advance_at(&mixed_layout, 0) - expected_cjk).abs() < 1e-3);
    assert!((cluster_advance_at(&mixed_layout, mono_start) - 2.0 * mono_cell_px).abs() < 1e-3);
    assert!((cluster_advance_at(&mixed_layout, mono_start + "日本".len()) - mono_cell_px).abs() < 1e-3);
    assert!((cluster_advance_at(&mixed_layout, mixed.rfind('日').unwrap()) - expected_cjk).abs() < 1e-3);

    let mut decos = Vec::new();
    ts.decorations(&mixed_layout, &spans, scale, [0.0, 0.0], &mut decos);
    assert_eq!(decos.len(), 1, "quantized inline mono span must still emit its background decoration");
    assert_eq!(decos[0].color, bg);

    // 3. `SpanStyle::family(SpanFamily::Mono)` in prose likewise quantizes only its range.
    let styled = ts.layout_rich_styled(
        mixed,
        &[],
        &[SpanStyle::new(mono_start, mono_end).family(SpanFamily::Mono)],
        sans,
        scale,
        None,
        RichLayoutOptions::default(),
    );
    assert!((cluster_advance_at(&styled, 0) - expected_cjk).abs() < 1e-3);
    assert!((cluster_advance_at(&styled, mono_start) - 2.0 * mono_cell_px).abs() < 1e-3);
    assert!((cluster_advance_at(&styled, mono_start + "日本".len()) - mono_cell_px).abs() < 1e-3);
}

#[test]
fn mono_tabs_account_for_double_width_cjk_columns() {
    let tab4 = NonZeroU8::new(4).unwrap();
    assert_eq!(mono_tab_stops("日\tx", &[], true, tab4), vec![("日".len(), 2)]);
    assert_eq!(mono_tab_stops("日本\tx", &[], true, tab4), vec![("日本".len(), 4)]);
    assert_eq!(mono_tab_stops("ﾊ\tx", &[], true, tab4), vec![("ﾊ".len(), 3)]);

    // Inline `SpanStyle::family(SpanFamily::Mono)` recognizes mono tab stops (and non-mono
    // `SpanStyle::family(SpanFamily::Sans)` overrides disable them within their range).
    let text = "日\tx";
    let mono_style_span = [SpanStyle::new(0, text.len()).family(SpanFamily::Mono)];
    assert_eq!(
        mono_tab_stops_with_styles(text, &[], &mono_style_span, false, tab4),
        vec![("日".len(), 2)]
    );
    let sans_override = [SpanStyle::new(0, text.len()).family(SpanFamily::Sans)];
    assert!(mono_tab_stops_with_styles(text, &[], &sans_override, true, tab4).is_empty());

    // End-to-end: `日\tx` in an inline `SpanStyle::family(Mono)` span aligns `x` to column 4 (not 3).
    let mut ts = make_cjk_mono_system();
    let sans = TextStyle::new(14.0, 400.0).family(Family::Sans);
    let scale = 2.0;
    let cell_px = 0.6 * sans.size * scale;
    let layout = ts.layout_rich_styled(
        text,
        &[],
        &mono_style_span,
        sans,
        scale,
        None,
        RichLayoutOptions::default(),
    );
    assert!((cluster_advance_at(&layout, 0) - 2.0 * cell_px).abs() < 1e-3);
    let x_byte = text.find('x').unwrap();
    let cur = crate::Cursor::from_byte_index(&layout, x_byte, Affinity::Downstream);
    let x_pos = cursor_geometry(&cur, &layout, 1.0).x0;
    assert!(
        (x_pos - 4.0 * cell_px).abs() < 1e-2,
        "x in inline SpanStyle::family(Mono) \"日\\tx\" must align to column 4 ({}), got {x_pos}",
        4.0 * cell_px
    );
    assert!(
        (layout.full_width() - 5.0 * cell_px).abs() < 1e-2,
        "\"日\\tx\" total width must equal 5*cell ({}), got {}",
        5.0 * cell_px,
        layout.full_width()
    );
}

#[test]
fn mono_rtl_wide_punctuation_quantizes_consistently_with_tab_stops() {
    let mut ts = make_cjk_mono_system();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let scale = 1.5;
    let cell_px = 0.6 * style.size * scale;
    let tab4 = NonZeroU8::new(4).unwrap();

    // Fullwidth `（` between strong RTL Hebrew letters resolves into an RTL run; quantizing it to
    // 2 cells keeps laid-out advances consistent with `mono_tab_stops` (cols: a=1, ש=1, （=2,
    // ש=1 -> col 5 -> tab fills 3 cells -> x at col 8).
    let text = "aש（ש\tx";
    let paren_byte = text.find('（').unwrap();
    let tab_byte = text.find('\t').unwrap();
    let x_byte = text.find('x').unwrap();
    assert_eq!(mono_tab_stops(text, &[], true, tab4), vec![(tab_byte, 3)]);

    let layout = ts.layout_rich(text, &[], style, scale, None);
    let paren_cl = layout.cluster_at_byte( paren_byte).expect("wide paren cluster");
    assert!(paren_cl.is_rtl(), "wide punctuation between Hebrew letters must stay in an RTL run");
    assert!(
        (paren_cl.advance() - 2.0 * cell_px).abs() < 1e-3,
        "RTL wide punctuation advance must quantize to 2*cell ({}), got {}",
        2.0 * cell_px,
        paren_cl.advance()
    );
    let cur = crate::Cursor::from_byte_index(&layout, x_byte, Affinity::Downstream);
    let x_pos = cursor_geometry(&cur, &layout, 1.0).x0;
    assert!(
        (x_pos - 8.0 * cell_px).abs() < 1e-2,
        "x after RTL wide punctuation + tab must align to column 8 ({}), got {x_pos}",
        8.0 * cell_px
    );
    assert!(
        (layout.full_width() - 9.0 * cell_px).abs() < 1e-2,
        "total width must equal 9*cell ({}), got {}",
        9.0 * cell_px,
        layout.full_width()
    );
}

#[test]
fn mono_cell_cache_stays_inline_up_to_four_and_spills_without_losing_entries() {
    let mut cache = MonoCellCache::new();
    let keys: [MonoCellKey; 6] = [
        (Family::Mono, 12.0f32.to_bits(), 400.0f32.to_bits(), false),
        (Family::Mono, 14.0f32.to_bits(), 400.0f32.to_bits(), false),
        (Family::Mono, 14.0f32.to_bits(), 700.0f32.to_bits(), false),
        (
            Family::SystemMono,
            14.0f32.to_bits(),
            400.0f32.to_bits(),
            true,
        ),
        (Family::Mono, 16.0f32.to_bits(), 400.0f32.to_bits(), false),
        (Family::Mono, 18.0f32.to_bits(), 400.0f32.to_bits(), true),
    ];
    let vals: [Option<f32>; 6] = [Some(7.2), None, Some(8.4), Some(8.4), Some(9.6), None];

    for i in 0..INLINE_MONO_CELLS {
        assert_eq!(cache.get(keys[i]), None);
        cache.insert(keys[i], vals[i]);
    }
    assert!(matches!(
        cache,
        MonoCellCache::Inline {
            len: INLINE_MONO_CELLS,
            ..
        }
    ));

    for i in INLINE_MONO_CELLS..keys.len() {
        assert_eq!(cache.get(keys[i]), None);
        cache.insert(keys[i], vals[i]);
    }
    assert!(matches!(cache, MonoCellCache::Heap(_)));

    for (k, expected) in keys.into_iter().zip(vals) {
        assert_eq!(cache.get(k), Some(expected));
    }
    let missing = (Family::Sans, 20.0f32.to_bits(), 400.0f32.to_bits(), false);
    assert_eq!(cache.get(missing), None);
}

fn plex_with_fvar_axes(axis_count: u16) -> Vec<u8> {
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + 1);
    for rec in PLEX[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, PLEX[off..off + len].to_vec()));
    }
    let mut fvar = Vec::with_capacity(16 + axis_count as usize * 20);
    fvar.extend_from_slice(&1u16.to_be_bytes());
    fvar.extend_from_slice(&0u16.to_be_bytes());
    fvar.extend_from_slice(&16u16.to_be_bytes());
    fvar.extend_from_slice(&2u16.to_be_bytes());
    fvar.extend_from_slice(&axis_count.to_be_bytes());
    fvar.extend_from_slice(&20u16.to_be_bytes());
    fvar.extend_from_slice(&0u16.to_be_bytes());
    fvar.extend_from_slice(&(4u16 + axis_count * 4).to_be_bytes());
    for i in 0..axis_count {
        let tag = [b'a', b'x', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        fvar.extend_from_slice(&tag);
        fvar.extend_from_slice(&(100i32 << 16).to_be_bytes());
        fvar.extend_from_slice(&(400i32 << 16).to_be_bytes());
        fvar.extend_from_slice(&(900i32 << 16).to_be_bytes());
        fvar.extend_from_slice(&0u16.to_be_bytes());
        fvar.extend_from_slice(&256u16.to_be_bytes());
    }
    tables.retain(|(tag, _)| tag != b"fvar");
    tables.push((*b"fvar", fvar));
    tables.sort_by_key(|(tag, _)| *tag);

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
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[test]
fn advance_width_with_vars_matches_normalize_coords_inline_and_overflow() {
    let fonts: [Vec<u8>; 4] = [
        PLEX.to_vec(),
        plex_with_fvar_axes(4),
        plex_with_fvar_axes(INLINE_VAR_COORDS as u16),
        plex_with_fvar_axes(INLINE_VAR_COORDS as u16 + 3),
    ];
    let setting_counts = [0usize, 1, INLINE_VAR_SETTINGS, INLINE_VAR_SETTINGS + 2, 10];
    let mut vars = Vec::new();
    for (fi, bytes) in fonts.iter().enumerate() {
        let face = FontRef::from_data(bytes).expect("valid font");
        if fi > 0 {
            let expected_axes = [
                0u16,
                4,
                INLINE_VAR_COORDS as u16,
                INLINE_VAR_COORDS as u16 + 3,
            ][fi];
            assert_eq!(face.fvar().unwrap().unwrap().axis_count(), expected_axes);
        }
        let gid = face.cmap().unwrap().map('0').expect("digit zero glyph");
        for &n in &setting_counts {
            vars.clear();
            for i in 0..n {
                let tag = [b'a', b'x', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
                vars.push((tag, 250.0 + (i as f32) * 50.0));
            }
            let settings: Vec<(Tag, f32)> = vars.iter().map(|&(t, v)| (Tag::new(t), v)).collect();
            let mut coords = Vec::new();
            let expected = face
                .normalize_coords(&settings, &mut coords)
                .ok()
                .and_then(|()| face.advance_width(gid, Some(16.0), &coords));
            let got = advance_width_with_vars(&face, gid, 16.0, &vars);
            assert!(
                got.is_some(),
                "font={fi} setting_count={n} must resolve advance"
            );
            assert_eq!(
                got.map(f32::to_bits),
                expected.map(f32::to_bits),
                "font={fi} setting_count={n} expected {expected:?}, got {got:?}"
            );
        }
    }
}

#[test]
fn mono_cell_quantization_handles_more_than_four_distinct_mono_sizes() {
    let mut ts = make_cjk_mono_system();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
    let scale = 2.0;
    let sizes = [10.0f32, 12.0, 14.0, 16.0, 18.0, 20.0];
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut offsets = Vec::new();
    for &sz in &sizes {
        let start = text.len();
        text.push('日');
        spans.push(Span::new(start, text.len()).mono().size(sz));
        offsets.push((start, sz));
    }
    let repeat_start = text.len();
    text.push('本');
    spans.push(Span::new(repeat_start, text.len()).mono().size(12.0));

    let layout = ts.layout_rich(&text, &spans, style, scale, None);
    for (start, sz) in offsets {
        let expected = 2.0 * 0.6 * sz * scale;
        let got = cluster_advance_at(&layout, start);
        assert!(
            (got - expected).abs() < 1e-2,
            "size={sz}: expected {expected}, got {got}"
        );
    }
    let repeat_expected = 2.0 * 0.6 * 12.0 * scale;
    let repeat_got = cluster_advance_at(&layout, repeat_start);
    assert!(
        (repeat_got - repeat_expected).abs() < 1e-2,
        "repeated size=12: expected {repeat_expected}, got {repeat_got}"
    );
}
#[test]
fn mono_cell_quantization_quantizes_nnbsp_only_inside_mono_and_skips_when_ascii_only() {
    assert_eq!(cluster_cell_count("\u{202F}"), Some(1));
    let narrow_mono = make_advance_font(
        "TestNarrowNnbspMono",
        &[('0', 600), ('a', 600), ('b', 600), ('\u{202F}', 180), ('日', 900)],
    );
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    assert_eq!(ts.add_font_bytes(narrow_mono), vec!["TestNarrowNnbspMono"]);
    ts.apply_families("Inter", "TestNarrowNnbspMono");

    let style = TextStyle::new(14.0, 400.0);
    let cell_px = 0.6 * 14.0;
    let plain = ts.layout_rich("\u{202F}b", &[], style, 1.0, None);
    let natural_sans_nnbsp = cluster_advance_at(&plain, 0);

    // `U+202F` solely outside an ASCII mono span skips `mono_cell_quantization` and stays unquantized.
    let calls0 = ts.family_stacks.mono_quant_calls;
    let outside = ts.layout_rich("a\u{202F}b", &[Span::new(0, 1).mono()], style, 1.0, None);
    assert_eq!(ts.family_stacks.mono_quant_calls, calls0);
    assert_eq!(cluster_advance_at(&outside, 1).to_bits(), natural_sans_nnbsp.to_bits());

    // Zero-width format controls alone inside a mono span skip `mono_cell_quantization`.
    let zw = "a\u{200B}\u{2066}b\u{2069}";
    let _ = ts.layout_rich(zw, &[Span::new(0, zw.len()).mono()], style, 1.0, None);
    assert_eq!(ts.family_stacks.mono_quant_calls, calls0);

    // `U+202F` inside a mono span runs `mono_cell_quantization` and is quantized to 1 cell.
    let inside = ts.layout_rich("a\u{202F}b", &[Span::new(0, 4).mono()], style, 1.0, None);
    assert_eq!(ts.family_stacks.mono_quant_calls, calls0 + 1);
    assert!((cluster_advance_at(&inside, 1) - cell_px).abs() < 1e-2);

    // Non-char-boundary mono span endpoint fails closed (does not skip `mono_cell_quantization`).
    let _ = ts.layout_rich("a\u{202F}b", &[Span::new(0, 2).mono()], style, 1.0, None);
    assert_eq!(ts.family_stacks.mono_quant_calls, calls0 + 2);

    // When `mono_cell_quantization` runs for mono CJK, non-mono `U+202F` stays unquantized.
    let mixed = ts.layout_rich("\u{202F}日", &[Span::new(3, 6).mono()], style, 1.0, None);
    assert_eq!(ts.family_stacks.mono_quant_calls, calls0 + 3);
    assert_eq!(cluster_advance_at(&mixed, 0).to_bits(), natural_sans_nnbsp.to_bits());
    assert!((cluster_advance_at(&mixed, 3) - 2.0 * cell_px).abs() < 1e-2);
}
