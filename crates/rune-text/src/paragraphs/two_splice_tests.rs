//! Regression tests verifying two-edit single-frame paragraph splicing (`#9177`).

use std::rc::Rc;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

pub(super) fn local_ts() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

pub(super) fn editor_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

pub(super) fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

pub(super) fn build_doc(
    count: usize,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

pub(super) fn splice_str(s: &str, lo: usize, hi: usize, ins: &str) -> String {
    let mut out = String::with_capacity(s.len() - (hi - lo) + ins.len());
    out.push_str(&s[..lo]);
    out.push_str(ins);
    out.push_str(&s[hi..]);
    out
}

pub(super) fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if pl.waiting() {
        let _ = ts.fill_paragraphs_in_place(
            &mut pl,
            std::time::Duration::MAX,
            (0.0, f32::INFINITY),
            f32::INFINITY,
        );
    }
    assert!(!pl.waiting());
    pl
}

pub(super) fn assert_bit_exact(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: len");
    assert_eq!(
        inc.height.to_bits(),
        cold.height.to_bits(),
        "{label}: height"
    );
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(
        inc.full_width.to_bits(),
        cold.full_width.to_bits(),
        "{label}: full_width"
    );
    for (i, (a, b)) in inc
        .resolved_paragraphs()
        .zip(cold.resolved_paragraphs())
        .enumerate()
    {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: p{i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: p{i} y");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: p{i} h");
        assert_eq!(
            a.widths[0].to_bits(),
            b.widths[0].to_bits(),
            "{label}: p{i} w"
        );
        assert_eq!(a.line_offset, b.line_offset, "{label}: p{i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: p{i} flow");
        assert_eq!(a.key, b.key, "{label}: p{i} key");
    }
}

pub(super) fn note_two(
    doc: &str,
    model: u64,
    e1: (u64, u64, u64, u64, u32, u32, u32),
    e2: (u64, u64, u64, u64, u32, u32, u32),
) {
    let ptr = doc.as_ptr().addr();
    ParagraphLayout::note_edit_hint(ptr, doc.len(), model, e2.1, e2.3, Some(e2));
    ParagraphLayout::note_prev_edit_hint(ptr, doc.len(), model, e2.1, Some(e1));
}

#[test]
fn distant_two_edits_in_one_frame_hit_dual_splice_and_preserve_middle() {
    let style = editor_style();
    for (label, lazy, reverse_order, hdr_ins, mid_ins, model) in [
        ("settled-mid-then-top", false, false, "X", "Q", 91_7701u64),
        (
            "settled-top-then-mid-grow",
            false,
            true,
            "MARKER",
            "!",
            91_7702,
        ),
        ("settled-shrink-and-grow", false, false, "", "LONG", 91_7703),
        ("lazy-mid-then-top", true, false, "X", "Q", 91_7704),
        ("lazy-top-then-mid-grow", true, true, "HDR:", "Q", 91_7705),
    ] {
        let (doc0, ranges) = build_doc(160, |i| {
            format!("0 words here. words here. words here. words here. words here. {i:04}")
        });
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let mut pl0 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc0, &[], style),
                true,
                1.0,
                Some(660.0),
                Alignment::Start,
                None,
            ),
            label,
        );
        if lazy {
            assert!(pl0.waiting(), "{label}: expected lazy layout");
            // Shape a middle band so the middle edit hits a shaped row while surrounding rows wait.
            let _ = ts.fill_paragraphs_in_place(
                &mut pl0,
                std::time::Duration::MAX,
                (75.0 * 20.0, 85.0 * 20.0),
                0.0,
            );
            assert!(
                pl0.waiting(),
                "{label}: surrounding rows must remain waiting after fill"
            );
            let p80 = pl0
                .partition_point_start_byte_le(ranges[80].0)
                .saturating_sub(1);
            assert!(
                pl0.paragraphs[p80].is_shaped(),
                "{label}: middle edited row must be shaped"
            );
        } else {
            pl0 = finish_fill(&mut ts, pl0);
        }
        let keep_ptr = if !lazy {
            Some(Rc::as_ptr(&pl0.paragraphs[40].layout))
        } else {
            None
        };

        let mid_at0 = ranges[80].0 + 4;
        let (doc2, e1, e2) = if reverse_order {
            let doc1 = splice_str(&doc0, 0, 1, hdr_ins);
            let h1 = keying::fx_hash_bytes(doc1.as_bytes());
            let delta1 = hdr_ins.len() as isize - 1;
            let mid_at1 = mid_at0.checked_add_signed(delta1).unwrap();
            let doc2 = splice_str(&doc1, mid_at1, mid_at1, mid_ins);
            let h2 = keying::fx_hash_bytes(doc2.as_bytes());
            (
                doc2,
                (1, 2, h0, h1, 0, 1, hdr_ins.len() as u32),
                (2, 3, h1, h2, mid_at1 as u32, 0, mid_ins.len() as u32),
            )
        } else {
            let doc1 = splice_str(&doc0, mid_at0, mid_at0, mid_ins);
            let h1 = keying::fx_hash_bytes(doc1.as_bytes());
            let doc2 = splice_str(&doc1, 0, 1, hdr_ins);
            let h2 = keying::fx_hash_bytes(doc2.as_bytes());
            (
                doc2,
                (1, 2, h0, h1, mid_at0 as u32, 0, mid_ins.len() as u32),
                (2, 3, h1, h2, 0, 1, hdr_ins.len() as u32),
            )
        };
        note_two(&doc2, model, e1, e2);
        let _ = splice::take_two_splice_hits();
        let _ = layout::take_staged_found_stats();
        let _ = splice::take_tail_records_visited();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(660.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            label,
        );
        assert_eq!(
            splice::take_two_splice_hits(),
            1,
            "{label}: must hit dual splice"
        );
        assert_eq!(
            layout::take_staged_found_stats().0,
            0,
            "{label}: no fallback staging"
        );
        if let Some(ptr) = keep_ptr {
            assert_eq!(
                Rc::as_ptr(&pl1.paragraphs[40].layout),
                ptr,
                "{label}: untouched middle paragraph must reuse layout Rc"
            );
        }
        if lazy {
            assert!(
                pl1.waiting(),
                "{label}: dual splice must preserve waiting rows"
            );
        }
        let settled = finish_fill(&mut ts, pl1);
        let mut cold_ts = local_ts();
        let cold_raw = expect_pl(
            cold_ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(660.0),
                Alignment::Start,
                None,
            ),
            label,
        );
        let cold = finish_fill(&mut cold_ts, cold_raw);
        assert_bit_exact(&settled, &cold, label);
    }
}

#[test]
fn dual_splice_falls_back_cleanly_for_adjacent_third_edit_width_change_and_bidi_flip() {
    let style = editor_style();
    let (doc0, ranges) = build_doc(40, |i| format!("0 line {i:02} alpha beta"));

    // 1. Adjacent edits (row 0 and row 1) fall back to single splice using two-edit envelope.
    {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 91_7710, 1, h0, None);
        let pl0_raw = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc0, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "adj",
        );
        let pl0 = finish_fill(&mut ts, pl0_raw);
        let doc1 = splice_str(&doc0, 0, 1, "X");
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let doc2 = splice_str(&doc1, ranges[1].0, ranges[1].0 + 1, "Y");
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        note_two(
            &doc2,
            91_7710,
            (1, 2, h0, h1, 0, 1, 1),
            (2, 3, h1, h2, ranges[1].0 as u32, 1, 1),
        );
        let _ = splice::take_two_splice_hits();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            "adj",
        );
        assert_eq!(splice::take_two_splice_hits(), 0);
        let mut cold_ts = local_ts();
        let cold = expect_pl(
            cold_ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "adj-cold",
        );
        let pl1 = finish_fill(&mut ts, pl1);
        let cold = finish_fill(&mut cold_ts, cold);
        assert_bit_exact(&pl1, &cold, "adj");
    }

    // 2. Width change + retained reader.
    {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 91_7711, 1, h0, None);
        let pl0_raw = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc0, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "width",
        );
        let pl0 = finish_fill(&mut ts, pl0_raw);
        let retained = Rc::clone(&pl0);
        let retained_h = retained.height;
        let doc1 = splice_str(&doc0, ranges[20].0, ranges[20].0, "Q");
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let doc2 = splice_str(&doc1, 0, 1, "X");
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        note_two(
            &doc2,
            91_7711,
            (1, 2, h0, h1, ranges[20].0 as u32, 0, 1),
            (2, 3, h1, h2, 0, 1, 1),
        );
        let _ = splice::take_two_splice_hits();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(160.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            "width",
        );
        assert_eq!(splice::take_two_splice_hits(), 0);
        assert_eq!(retained.height.to_bits(), retained_h.to_bits());
        let mut cold_ts = local_ts();
        let cold = expect_pl(
            cold_ts.layout_text_owned(
                &editor_input(&doc2, &[], style),
                true,
                1.0,
                Some(160.0),
                Alignment::Start,
                None,
            ),
            "width-cold",
        );
        let pl1 = finish_fill(&mut ts, pl1);
        let cold = finish_fill(&mut cold_ts, cold);
        assert_bit_exact(&pl1, &cold, "width");
    }

    // 3. Unexpected third edit (chain rev 2..4 does not connect to rev 1) falls back cleanly.
    {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 91_7712, 1, h0, None);
        let pl0_raw = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc0, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "third",
        );
        let pl0 = finish_fill(&mut ts, pl0_raw);
        let doc1 = splice_str(&doc0, 0, 1, "X");
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let doc2 = splice_str(&doc1, ranges[10].0, ranges[10].0, "Y");
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        let doc3 = splice_str(&doc2, ranges[25].0 + 1, ranges[25].0 + 1, "Z");
        let h3 = keying::fx_hash_bytes(doc3.as_bytes());
        note_two(
            &doc3,
            91_7712,
            (2, 3, h1, h2, ranges[10].0 as u32, 0, 1),
            (3, 4, h2, h3, (ranges[25].0 + 1) as u32, 0, 1),
        );
        let _ = splice::take_two_splice_hits();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc3, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            "third",
        );
        assert_eq!(splice::take_two_splice_hits(), 0);
        let mut cold_ts = local_ts();
        let cold = expect_pl(
            cold_ts.layout_text_owned(
                &editor_input(&doc3, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "third-cold",
        );
        let pl1 = finish_fill(&mut ts, pl1);
        let cold = finish_fill(&mut cold_ts, cold);
        assert_bit_exact(&pl1, &cold, "third");
    }

    // 4. Bidi direction flip on row 0 falls back cleanly and matches cold layout.
    {
        let (bidi0, br) = build_doc(12, |i| format!("12345 {i:02}"));
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(bidi0.as_bytes());
        ParagraphLayout::note_edit_hint(bidi0.as_ptr().addr(), bidi0.len(), 91_7713, 1, h0, None);
        let pl0_raw = expect_pl(
            ts.layout_text_owned(
                &editor_input(&bidi0, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "bidi",
        );
        let pl0 = finish_fill(&mut ts, pl0_raw);
        let rtl = "ש";
        let bidi1 = splice_str(&bidi0, br[8].0, br[8].0, "9");
        let h1 = keying::fx_hash_bytes(bidi1.as_bytes());
        let bidi2 = splice_str(&bidi1, 0, 0, rtl);
        let h2 = keying::fx_hash_bytes(bidi2.as_bytes());
        note_two(
            &bidi2,
            91_7713,
            (1, 2, h0, h1, br[8].0 as u32, 0, 1),
            (2, 3, h1, h2, 0, 0, rtl.len() as u32),
        );
        let _ = splice::take_two_splice_hits();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &editor_input(&bidi2, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            "bidi",
        );
        assert_eq!(splice::take_two_splice_hits(), 0);
        let mut cold_ts = local_ts();
        let cold = expect_pl(
            cold_ts.layout_text_owned(
                &editor_input(&bidi2, &[], style),
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                None,
            ),
            "bidi-cold",
        );
        let pl1 = finish_fill(&mut ts, pl1);
        let cold = finish_fill(&mut cold_ts, cold);
        assert_bit_exact(&pl1, &cold, "bidi");
    }
}

#[test]
fn splice_checked_two_and_dual_splice_reject_unreported_deep_middle_mutation() {
    let style = editor_style();
    let model = 91_7720u64;
    let (doc0, ranges) = build_doc(200, |i| {
        format!("0 deep verification payload line {i:04} with steady ascii content here")
    });
    let mut ts = local_ts();
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let mut pl0 = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            1.0,
            Some(660.0),
            Alignment::Start,
            None,
        ),
        "stale-base",
    );
    assert!(pl0.waiting());
    // Shape row 0 and row 150 so neither edit sits inside a packed waiting run exceeding
    // CLASSIFIED_SPLICE_MAX_NEWLINES, while leaving the deep middle around row 75 waiting.
    let _ = ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (0.0, 5.0 * 20.0), 0.0);
    let _ = ts.fill_paragraphs_in_place(
        &mut pl0,
        std::time::Duration::MAX,
        (145.0 * 20.0, 155.0 * 20.0),
        0.0,
    );
    assert!(
        pl0.waiting(),
        "middle rows around row 75 must remain waiting"
    );
    let p0 = pl0.partition_point_start_byte_le(0).saturating_sub(1);
    let p150 = pl0
        .partition_point_start_byte_le(ranges[150].0)
        .saturating_sub(1);
    assert!(pl0.paragraphs[p0].is_shaped(), "row 0 must be shaped");
    assert!(pl0.paragraphs[p150].is_shaped(), "row 150 must be shaped");

    // Two disjoint edits (row 0 and row 150) plus a same-length 1-byte mutation at row 75
    // (> 2,000 bytes from both edits and EOF, strictly outside every 64-byte boundary window).
    let at2 = ranges[150].0 + 4;
    let doc1 = splice_str(&doc0, 0, 1, "X");
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    let mut tampered = splice_str(&doc1, at2, at2, "Q");
    let deep = ranges[75].0 + 12;
    assert!(deep > ranges[1].0 + 2_000 && deep + 2_000 < at2);
    let orig = tampered.as_bytes()[deep];
    tampered.replace_range(deep..deep + 1, if orig == b'Z' { "M" } else { "Z" });

    // Untampered control must hit the dual splice under the same shaped/waiting layout.
    let clean = splice_str(&doc1, at2, at2, "Q");
    let h_clean = keying::fx_hash_bytes(clean.as_bytes());
    note_two(
        &clean,
        model,
        (1, 2, h0, h1, 0, 1, 1),
        (2, 3, h1, h_clean, at2 as u32, 0, 1),
    );
    let _ = splice::take_two_splice_hits();
    let ctrl_pl = expect_pl(
        ts.layout_text_owned(
            &editor_input(&clean, &[], style),
            true,
            1.0,
            Some(660.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(Rc::clone(&pl0))),
        ),
        "stale-control",
    );
    assert_eq!(
        splice::take_two_splice_hits(),
        1,
        "untampered control must hit dual splice"
    );
    assert!(
        ctrl_pl.waiting(),
        "untampered control must preserve waiting rows"
    );
    drop(ctrl_pl);

    let lc = &pl0.lazy.as_ref().expect("lazy").content;
    assert!(
        lc.splice_checked_two(
            doc0.len(),
            (0, ranges[1].0, &tampered[0..ranges[1].0]),
            (
                ranges[150].0,
                ranges[151].0,
                &tampered[ranges[150].0..ranges[151].0 + 1]
            ),
            &tampered,
            false,
        )
        .is_none(),
        "uncertified splice_checked_two must reject deep same-length middle mutation"
    );

    // Boundary-window mutation inside the middle region is rejected even when certified = true.
    let mut bnd = splice_str(&doc1, at2, at2, "Q");
    let bnd_idx = ranges[1].0 + 8;
    let bo = bnd.as_bytes()[bnd_idx];
    bnd.replace_range(bnd_idx..bnd_idx + 1, if bo == b'Z' { "M" } else { "Z" });
    assert!(
        lc.splice_checked_two(
            doc0.len(),
            (0, ranges[1].0, &bnd[0..ranges[1].0]),
            (
                ranges[150].0,
                ranges[151].0,
                &bnd[ranges[150].0..ranges[151].0 + 1]
            ),
            &bnd,
            true,
        )
        .is_none(),
        "certified splice_checked_two must reject mutation inside boundary window"
    );

    // Calling note_prev_edit_hint after certify_edit_hint_shape clears certification so the
    // end-to-end dual splice runs full bytes_eq, rejects the deep mutation, and matches cold.
    let ht = keying::fx_hash_bytes(tampered.as_bytes());
    let ptr = tampered.as_ptr().addr();
    let sk = 0x9177_cafe_0000_0001u64;
    ParagraphLayout::note_edit_hint(
        ptr,
        tampered.len(),
        model,
        3,
        ht,
        Some((2, 3, h1, ht, at2 as u32, 0, 1)),
    );
    ParagraphLayout::certify_edit_hint_shape(ptr, tampered.len(), ht, sk);
    ParagraphLayout::note_prev_edit_hint(
        ptr,
        tampered.len(),
        model,
        3,
        Some((1, 2, h0, h1, 0, 1, 1)),
    );
    let mut inp = editor_input(&tampered, &[], style);
    inp.shape_key = Some(sk);
    let _ = splice::take_two_splice_hits();
    let pl1_raw = expect_pl(
        ts.layout_text_owned(
            &inp,
            true,
            1.0,
            Some(660.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        "stale-inc",
    );
    assert_eq!(
        splice::take_two_splice_hits(),
        0,
        "tampered dual splice must be rejected"
    );
    let pl1 = finish_fill(&mut ts, pl1_raw);
    let mut cold_ts = local_ts();
    let cold_raw = expect_pl(
        cold_ts.layout_text_owned(
            &editor_input(&tampered, &[], style),
            true,
            1.0,
            Some(660.0),
            Alignment::Start,
            None,
        ),
        "stale-cold",
    );
    let cold = finish_fill(&mut cold_ts, cold_raw);
    assert_bit_exact(&pl1, &cold, "stale-deep-middle");
}

pub(super) fn layout_doc(
    ts: &mut TextSystem,
    doc: &str,
    style: TextStyle,
    mw: f32,
    prev: Option<Rc<ParagraphLayout>>,
    label: &str,
) -> Rc<ParagraphLayout> {
    expect_pl(
        ts.layout_text_owned(
            &editor_input(doc, &[], style),
            true,
            1.0,
            Some(mw),
            Alignment::Start,
            prev.map(TextLayout::Paragraphs),
        ),
        label,
    )
}

pub(super) fn cold_settled(
    doc: &str,
    style: TextStyle,
    mw: f32,
    label: &str,
) -> Rc<ParagraphLayout> {
    let mut ts = local_ts();
    let raw = layout_doc(&mut ts, doc, style, mw, None, label);
    finish_fill(&mut ts, raw)
}

pub(super) fn build_doc_sep(
    count: usize,
    sep: &str,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

#[test]
fn dual_splice_narrows_wrap_cache_edit_for_lf_crlf_and_accented() {
    let style = editor_style();
    let mw = 320.0f32;
    for (label, sep, rem1, ins1, model) in [
        ("lf", "\n", 0usize, "Q", 91_7730u64),
        ("crlf-grow", "\r\n", 0usize, "LONG", 91_7731u64),
        ("accented", "\n", 1usize, "é", 91_7732u64),
    ] {
        // 1,100 lines with a blank 9th line (index 8) puts lines 4..8 into a 4-row packed
        // fixed-wrap waiting run and keeps > 512 deferred rows so FixedWrapCache is chunked.
        let (doc0, ranges) = build_doc_sep(1_100, sep, |i| {
            if i == 8 {
                String::new()
            } else {
                format!(
                    "row {i:04} alpha beta gamma delta epsilon zeta eta theta iota word word word end"
                )
            }
        });
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0 = layout_doc(&mut ts, &doc0, style, mw, None, label);
        assert!(pl0.waiting(), "{label}: base layout must be waiting");
        assert!(
            pl0.lazy
                .as_deref()
                .and_then(|l| l.wrap_cache.as_ref())
                .is_some(),
            "{label}: base layout must populate wrap_cache"
        );
        let r5 = pl0
            .partition_point_start_byte_le(ranges[5].0)
            .saturating_sub(1);
        assert!(
            !pl0.paragraphs[r5].is_shaped() && pl0.paragraphs[r5].is_run(),
            "{label}: line 5 must sit inside the 4-row packed waiting record"
        );
        let held = Rc::clone(&pl0);

        let at1 = ranges[5].0 + 9;
        assert_eq!(doc0.as_bytes()[at1], b'a');
        let doc1 = splice_str(&doc0, at1, at1 + rem1, ins1);
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let delta1 = ins1.len() as isize - rem1 as isize;
        let at2 = (ranges[1_099].0 + 4).checked_add_signed(delta1).unwrap();
        let doc2 = splice_str(&doc1, at2, at2, "Z");
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        note_two(
            &doc2,
            model,
            (1, 2, h0, h1, at1 as u32, rem1 as u32, ins1.len() as u32),
            (2, 3, h1, h2, at2 as u32, 0, 1),
        );

        let _ = splice::take_two_splice_hits();
        let _ = lazy::take_row_chunk_allocs();
        let pl1 = layout_doc(&mut ts, &doc2, style, mw, Some(pl0), label);
        assert_eq!(
            splice::take_two_splice_hits(),
            1,
            "{label}: must hit dual splice"
        );
        assert_eq!(
            lazy::take_row_chunk_allocs(),
            1,
            "{label}: shared CoW narrow wrap-cache splice must allocate only 1 RowChunk"
        );

        // Held snapshot stays bit-exact with a fresh layout of doc0 after draining both.
        let mut held_ts = local_ts();
        let held_settled = finish_fill(&mut held_ts, held);
        assert_bit_exact(
            &held_settled,
            &cold_settled(&doc0, style, mw, label),
            &format!("{label}-held"),
        );

        // Drained updated layout matches fresh cold layout at base, narrowed, and widened widths.
        for (tag, w) in [("base", mw), ("narrow", 220.0), ("wide", 480.0)] {
            let resized = if (w - mw).abs() < f32::EPSILON {
                Rc::clone(&pl1)
            } else {
                layout_doc(&mut ts, &doc2, style, w, Some(Rc::clone(&pl1)), tag)
            };
            let settled = finish_fill(&mut ts, resized);
            assert_bit_exact(
                &settled,
                &cold_settled(&doc2, style, w, tag),
                &format!("{label}-{tag}"),
            );
        }
    }
}

#[test]
fn dual_splice_hits_inside_large_waiting_run_over_64_lines() {
    let style = editor_style();
    let (doc0, ranges) = build_doc(300, |i| {
        format!("0 words here. words here. words here. words here. words here. {i:04}")
    });
    let cap = splice::CLASSIFIED_SPLICE_MAX_NEWLINES as u32;

    for (label, mw, evict_top, same_run, model) in [
        ("unwrapped-distant", 660.0f32, false, false, 91_7740u64),
        ("fixed-wrap-distant", 320.0f32, false, false, 91_7741u64),
        ("unwrapped-evicted-row0", 660.0f32, true, false, 91_7742u64),
        ("fixed-wrap-evicted-row0", 320.0f32, true, false, 91_7743u64),
        ("unwrapped-same-run", 660.0f32, false, true, 91_7744u64),
    ] {
        let mut ts = local_ts();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let mut pl0 = layout_doc(&mut ts, &doc0, style, mw, None, label);
        if evict_top {
            let est_y = pl0.height * (200.0 / 300.0);
            let keep = (est_y - 40.0, est_y + 160.0);
            let _ = ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, keep, 0.0);
            let p200 = pl0
                .partition_point_start_byte_le(ranges[200].0)
                .saturating_sub(1);
            assert!(
                pl0.paragraphs[p200].is_shaped(),
                "{label}: row 200 must be shaped before eviction"
            );
            assert!(
                ts.evict_offscreen_paragraphs_in_place(
                    &mut pl0,
                    &doc0,
                    keep,
                    &[],
                    std::time::Duration::MAX,
                ),
                "{label}: expected top rows to evict"
            );
        }
        let (row1, row2) = if evict_top {
            (0usize, 200usize)
        } else if same_run {
            (10usize, 200usize)
        } else {
            (10usize, 299usize)
        };
        let r1 = pl0
            .partition_point_start_byte_le(ranges[row1].0)
            .saturating_sub(1);
        assert!(
            !pl0.paragraphs[r1].is_shaped()
                && pl0.paragraphs[r1].is_run()
                && pl0.paragraphs[r1].lines > cap,
            "{label}: row {row1} must sit in a >{cap}-line packed waiting run (got lines={})",
            pl0.paragraphs[r1].lines
        );

        let at1 = ranges[row1].0;
        let doc1 = splice_str(&doc0, at1, at1 + 1, "X");
        let h1 = keying::fx_hash_bytes(doc1.as_bytes());
        let at2 = ranges[row2].0 + 4;
        let doc2 = splice_str(&doc1, at2, at2, "Q");
        let h2 = keying::fx_hash_bytes(doc2.as_bytes());
        note_two(
            &doc2,
            model,
            (1, 2, h0, h1, at1 as u32, 1, 1),
            (2, 3, h1, h2, at2 as u32, 0, 1),
        );
        let _ = splice::take_two_splice_hits();
        let _ = layout::take_staged_found_stats();
        let pl1 = layout_doc(&mut ts, &doc2, style, mw, Some(pl0), label);
        assert_eq!(
            splice::take_two_splice_hits(),
            1,
            "{label}: must hit dual splice"
        );
        assert_eq!(
            layout::take_staged_found_stats().0,
            0,
            "{label}: must not fall back"
        );
        assert!(
            pl1.waiting(),
            "{label}: untouched waiting rows must stay packed"
        );
        let settled = finish_fill(&mut ts, pl1);
        assert_bit_exact(&settled, &cold_settled(&doc2, style, mw, label), label);
    }

    // Single edit inside a >64-line packed waiting run also stays on the incremental splice path.
    let mut ts = local_ts();
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 91_7745, 1, h0, None);
    let pl0 = layout_doc(&mut ts, &doc0, style, 660.0, None, "single-large");
    let at = ranges[12].0;
    let doc1 = splice_str(&doc0, at, at + 1, "Y");
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc1.as_ptr().addr(),
        doc1.len(),
        91_7745,
        2,
        h1,
        Some((1, 2, h0, h1, at as u32, 1, 1)),
    );
    let _ = layout::take_staged_found_stats();
    let pl1 = layout_doc(&mut ts, &doc1, style, 660.0, Some(pl0), "single-large");
    assert_eq!(
        layout::take_staged_found_stats().0,
        0,
        "single edit must not fall back"
    );
    assert!(pl1.waiting());
    let settled = finish_fill(&mut ts, pl1);
    assert_bit_exact(
        &settled,
        &cold_settled(&doc1, style, 660.0, "single-large-cold"),
        "single-large",
    );
}
