use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn build_doc_with_sep(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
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

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    pl
}

fn assert_layouts_bit_exact(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in inc.paragraphs.iter().zip(&cold.paragraphs).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
    }
    if let (Some(ik), Some(ck)) = (inc.keyed.as_ref(), cold.keyed.as_ref()) {
        assert_eq!(ik.width_top2, ck.width_top2, "{label}: width_top2");
        assert_eq!(ik.full_width_top2, ck.full_width_top2, "{label}: full_width_top2");
        assert_eq!(ik.exact_int_y, ck.exact_int_y, "{label}: exact_int_y");
    }
}

fn note_splice_edit(doc: &str, model: u64, prev_rev: u64, prev_hash: u64, at: usize, removed: usize, inserted: usize) -> u64 {
    let new_hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        prev_rev + 1,
        new_hash,
        Some((prev_rev, prev_rev + 1, prev_hash, new_hash, at as u32, removed as u32, inserted as u32)),
    );
    new_hash
}

// ---------------------------------------------------------------------------------------------
// Group 1: 600-line mixed-script lazy splice parity (typing, Backspace, Enter, join, replace, >64 KiB paste)
// ---------------------------------------------------------------------------------------------

#[test]
fn lazy_splice_600_lines_mixed_script_crlf_spans_matches_cold_build() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(460.0 * scale);
    let model = 7192u64;

    let (mut doc, ranges) = build_doc_with_sep(600, "\r\n", |i| match i {
        0 => "English visible head line with café UTF-8".into(),
        1 => "مرحبا بالعالم — Arabic line".into(),
        2 => "שלום עולם — Hebrew line".into(),
        3 => "Editable visible ASCII paragraph 003".into(),
        598 => "Trailing visible line 598".into(),
        599 => "Final visible line 599".into(),
        _ => format!("plain ascii waiting line {i:04} payload"),
    });
    let span_line0 = ranges[0];
    let mut spans = vec![Span::new(span_line0.0, span_line0.0 + 7).bold()];

    let mut ts = local_text_system();
    let mut rev = 1u64;
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);

    let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl.waiting(), "600-line doc must leave interior lines waiting");
    let initial_waiting_runs = pl.paragraphs.iter().filter(|p| !p.is_shaped()).count();
    assert!(initial_waiting_runs > 0);

    // Helper to apply an edit and assert lazy splice parity + minimal shaping + offscreen waiting preserved.
    let mut step_edit = |label: &str, at: usize, remove_len: usize, insert: &str, expect_lazy_splice: bool| {
        doc.replace_range(at..at + remove_len, insert);
        let delta = insert.len() as isize - remove_len as isize;
        for s in &mut spans {
            if (s.start as usize) >= at + remove_len {
                s.start = (s.start as isize + delta) as u32;
                s.end = (s.end as isize + delta) as u32;
            }
        }
        hash = note_splice_edit(&doc, model, rev, hash, at, remove_len, insert.len());
        rev += 1;

        let shaped_before = ts.shaped;
        let TextLayout::Paragraphs(next) = ts.layout_text_owned(
            &editor_input(&doc, &spans, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl.clone())),
        ) else {
            panic!("{label}: expected ParagraphLayout");
        };
        let shaped_delta = ts.shaped - shaped_before;
        if expect_lazy_splice {
            assert!(
                shaped_delta <= 2,
                "{label}: lazy splice must shape only dirty paragraphs, shaped {shaped_delta}"
            );
            assert!(next.waiting(), "{label}: offscreen waiting lines must stay deferred");
        }
        pl = next;

        // Verify parity against a cold build once filled on a cloned snapshot (keeping `pl` waiting!).
        let mut verify_ts = local_text_system();
        let filled_inc = finish_fill(&mut ts, pl.clone());
        let TextLayout::Paragraphs(cold_raw) = verify_ts.layout_text(
            &editor_input(&doc, &spans, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected cold ParagraphLayout");
        };
        let filled_cold = finish_fill(&mut verify_ts, cold_raw);
        assert_layouts_bit_exact(&filled_inc, &filled_cold, label);
    };

    // 1. Typing inside visible shaped line 3.
    let p3 = doc.find("Editable visible").unwrap() + 8;
    step_edit("typing-visible", p3, 0, "X", true);

    // 2. Backspace inside visible shaped line 3.
    step_edit("backspace-visible", p3, 1, "", true);

    // 3. Enter splitting visible shaped line 3 into two lines.
    step_edit("enter-split", p3, 0, "\r\n", true);

    // 4. Backspace joining the two lines back together.
    step_edit("backspace-join", p3, 2, "", true);

    // 5. Selection replacement crossing Arabic/Hebrew lines (lines 1..2).
    let ar_pos = doc.find("مرحبا").unwrap();
    let he_end = doc.find("שלום").unwrap() + "שלום".len();
    step_edit("selection-replace-bidi", ar_pos, he_end - ar_pos, "replaced-é-א", true);

    // 6. >64 KiB paste (> LAZY_MIN lines) declines fast splice cleanly and matches cold build.
    let big_paste: String = (0..1800)
        .map(|i| format!("pasted bulk line {i:04} with ascii content 0123456789\r\n"))
        .collect();
    assert!(big_paste.len() > 64 * 1024);
    let tail_edit = doc.find("Editable").unwrap();
    step_edit("paste-over-64kib", tail_edit, 0, &big_paste, false);
    assert!(pl.waiting(), "large paste should still defer offscreen lines");
    assert_eq!(
        pl.lazy.as_ref().expect("lazy").content.piece_count(),
        1,
        ">64 KiB paste must compact LazyContent to a single contiguous Rc<str>"
    );
}

// ---------------------------------------------------------------------------------------------
// Group 2: Partial-fill placement, outward cursors across split_run (k < mid, k == mid, k > mid),
// Top2Width, cache_cost, fractional scales (1.25x, 1.3333334x), and min-content probe Some(0.0)
// ---------------------------------------------------------------------------------------------

#[test]
fn partial_fill_outward_cursors_and_top2_parity_across_scales_and_min_content() {
    let style = TextStyle::new(13.0, 400.0).mono();
    let (doc, _ranges) = build_doc_with_sep(700, "\n", |i| {
        if i % 97 == 0 {
            format!("line {i:04} widest_token_0123456789_abcdef")
        } else {
            format!("line {i:04} mid")
        }
    });

    for (scale, max_w, label) in [
        (1.0f32, Some(420.0f32), "scale-1.0-int"),
        (1.25f32, Some(420.0 * 1.25), "scale-1.25-frac"),
        (1.3333334f32, Some(420.0 * 1.3333334), "scale-1.3333334-frac"),
        (1.0f32, Some(0.0f32), "min-content-0.0"),
    ] {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
            &editor_input(&doc, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected ParagraphLayout");
        };
        assert!(pl.waiting(), "{label}: 700-line doc must start waiting");
        let lh = pl.waiting_ascii().expect("waiting ascii").height;

        // Exercise k == mid (middle of run), k > mid (below), and k < mid (above) in sequence!
        let windows = [
            (320.0 * lh, 340.0 * lh),
            (560.0 * lh, 585.0 * lh),
            (80.0 * lh, 110.0 * lh),
            (200.0 * lh, 230.0 * lh),
        ];
        for (step, rows) in windows.into_iter().enumerate() {
            let moved = ts
                .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, rows, 0.0)
                .expect("waiting fill");
            if max_w != Some(0.0) {
                assert!(!moved, "{label} step {step}: waiting height must be exact");
            }
            let (wt, fwt) = types::Top2Width::scan_paragraphs(&pl.paragraphs);
            let keyed = pl.keyed.as_ref().expect("keyed");
            assert_eq!(keyed.width_top2, wt, "{label} step {step}: width_top2");
            assert_eq!(keyed.full_width_top2, fwt, "{label} step {step}: full_width_top2");
            assert_eq!(pl.width.to_bits(), wt.max.to_bits(), "{label} step {step}: width");
            assert_eq!(pl.full_width.to_bits(), fwt.max.to_bits(), "{label} step {step}: full_width");
            assert_eq!(pl.cache_cost_fast(), pl.cache_cost(), "{label} step {step}: cache_cost");
            if let Some(lazy) = pl.lazy.as_deref() {
                let cached = ts.paragraphs.get(&lazy.cache_key).expect("cached entry");
                let want_cost = Entry::new((), 0, pl.cache_cost(), 0).cost;
                assert_eq!(cached.cost, want_cost, "{label} step {step}: cache entry cost");
            }
        }

        // Drain the rest and verify bit-exact parity against a fresh cold build.
        let filled = finish_fill(&mut ts, pl);
        assert!(!filled.waiting(), "{label}: fully filled");
        let mut cold_ts = local_text_system();
        let TextLayout::Paragraphs(cold_raw) = cold_ts.layout_text(
            &editor_input(&doc, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected cold ParagraphLayout");
        };
        let cold_filled = finish_fill(&mut cold_ts, cold_raw);
        assert_layouts_bit_exact(&filled, &cold_filled, label);
    }
}

// ---------------------------------------------------------------------------------------------
// Group 3: LazyContent multi-site reuse, CRLF at tail_start, >50% bulk delete compaction,
// >32 piece compaction, and stale/colliding hint fallback
// ---------------------------------------------------------------------------------------------

#[test]
fn lazy_content_piece_bounds_coalescing_crlf_compaction_and_stale_fallback() {
    let base: String = (0..800).map(|i| format!("row {i:04} payload text\r\n")).collect();
    let mut doc = base.clone();
    let mut lc = lazy::LazyContent::whole(Rc::from(base.as_str()));
    assert_eq!(lc.piece_count(), 1);
    assert!(lc.eq_str(&doc));

    // 1. Sequential typing at one site coalesces into <= 3 pieces without full-doc copy.
    let site0 = doc.find("row 0010").unwrap() + 8;
    for ch in ['a', 'b', 'c', 'd', 'e', 'f'] {
        let old_len = doc.len();
        doc.insert(site0, ch);
        let s = ch.to_string();
        lc = lc.splice_checked(old_len, site0, site0, &s, &doc);
        assert!(lc.eq_str(&doc));
        assert!(lc.piece_count() <= 3, "sequential typing must coalesce: got {}", lc.piece_count());
    }

    // 2. Multi-site edits (5 distinct sites) stay piece-backed (<= 32) and slice accurately across boundaries.
    for row in [50, 150, 300, 450, 650] {
        let needle = format!("row {row:04}");
        let pos = doc.find(&needle).unwrap() + needle.len();
        let old_len = doc.len();
        doc.insert_str(pos, " [edited]");
        lc = lc.splice_checked(old_len, pos, pos, " [edited]", &doc);
        assert!(lc.eq_str(&doc));
        assert!(lc.piece_count() <= 32);
        // Verify slice across piece boundary matches `doc` byte-for-byte.
        let lo = pos.saturating_sub(12);
        let hi = (pos + 20).min(doc.len());
        assert_eq!(lc.slice(lo..hi).as_ref(), &doc[lo..hi]);
        assert_eq!(lc.count_newlines_in(0..doc.len()), doc.bytes().filter(|&b| b == b'\n').count());
    }

    // 3. CRLF separator right at `tail_start` boundary.
    let crlf_pos = doc.find("\r\n").unwrap();
    let old_len = doc.len();
    doc.replace_range(crlf_pos..crlf_pos + 2, "!\r\n");
    lc = lc.splice_checked(old_len, crlf_pos, crlf_pos + 2, "!\r\n", &doc);
    assert!(lc.eq_str(&doc));
    assert_eq!(lc.slice(0..crlf_pos + 3).as_ref(), &doc[..crlf_pos + 3]);

    // 4. Stale/colliding hint fallback: tampered prefix byte outside `[at..t_old]` forces `whole`.
    let mut tampered = doc.clone();
    tampered.replace_range(0..1, "Z");
    let mid_pos = doc.len() / 2;
    let recovered = lc.splice_checked(doc.len(), mid_pos, mid_pos, "", &tampered);
    assert!(recovered.eq_str(&tampered));
    assert_eq!(recovered.piece_count(), 1, "mismatched boundary check must fall back to whole");

    // 5. >50% bulk delete compacts backing capacity back to live length.
    let del_start = doc.len() / 5;
    let del_end = (doc.len() * 4) / 5;
    let del_start = doc.floor_char_boundary(del_start);
    let del_end = doc.ceil_char_boundary(del_end);
    let old_len = doc.len();
    doc.drain(del_start..del_end);
    let compacted = lc.splice_checked(old_len, del_start, del_end, "", &doc);
    assert!(compacted.eq_str(&doc));
    assert_eq!(compacted.piece_count(), 1, ">50% delete must compact to 1 piece");
    assert_eq!(compacted.backing_bytes(), doc.len(), "compacted backing bytes must equal live len");

    // 6. >32 distinct edit sites compacts cleanly back to 1 piece.
    let big: String = (0..400).map(|i| format!("line-{i:04}-payload-text-0123456789\n")).collect();
    let mut many_doc = big.clone();
    let mut many_lc = lazy::LazyContent::whole(Rc::from(big.as_str()));
    let mut saw_compaction = false;
    for k in 0..20usize {
        let needle = format!("line-{:04}-", k * 18 + 5);
        let at = many_doc.find(&needle).unwrap() + needle.len();
        let old_len = many_doc.len();
        many_doc.insert_str(at, "X");
        let prev_pieces = many_lc.piece_count();
        many_lc = many_lc.splice_checked(old_len, at, at, "X", &many_doc);
        assert!(many_lc.eq_str(&many_doc));
        assert!(many_lc.piece_count() <= 32);
        if prev_pieces >= 31 && many_lc.piece_count() == 1 {
            saw_compaction = true;
        }
    }
    assert!(saw_compaction, "exceeding 32 pieces must compact back to 1 piece");
}

// ---------------------------------------------------------------------------------------------
// Group 4: Single-owner `as_ptr()` in-place reuse, held Rc snapshot immutability,
// competing widths, font `shaped_epoch` bump, and LayoutTracker 0-byte balance on `clear()`
// ---------------------------------------------------------------------------------------------

#[test]
fn single_owner_inplace_reuse_snapshot_immutability_competing_widths_epoch_and_tracker_balance() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(360.0);
    let model = 9001u64;

    let (mut doc, ranges) = build_doc_with_sep(300, "\n", |i| format!("line {i:04} single owner test"));
    let mut ts = local_text_system();
    let mut rev = 1u64;
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);

    let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl.waiting());

    // 1. Single-owner `fill_paragraphs_in_place` mutates the same `Rc<ParagraphLayout>` allocation
    //    in place, stamps a fresh `ParagraphLayoutId`, and preserves `PROMOTED_BIT`.
    let cache_key = pl.lazy.as_ref().expect("lazy").cache_key;
    ts.paragraphs.get_mut(&cache_key).expect("cached").touch(ts.generation.wrapping_add(1));
    assert!(ts.paragraphs.get(&cache_key).unwrap().is_promoted());
    let rc_ptr_before = Rc::as_ptr(&pl);
    let id_before = pl.id();
    let lh = pl.waiting_ascii().expect("ascii").height;
    let moved = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (120.0 * lh, 130.0 * lh), 0.0)
        .expect("in-place fill");
    assert!(!moved);
    assert_eq!(Rc::as_ptr(&pl), rc_ptr_before, "sole-owner fill_paragraphs_in_place must mutate Rc in place");
    assert!(pl.id() > id_before, "in-place fill must still bump ParagraphLayoutId");
    assert!(
        ts.paragraphs.get(&cache_key).expect("re-cached").is_promoted(),
        "in-place fill must preserve PROMOTED_BIT"
    );

    // 2. Held `Rc` snapshot stays 100% immutable when `fill_paragraphs_in_place` runs.
    let snapshot = pl.clone();
    let snap_shaped_before = snapshot.paragraphs.iter().filter(|p| p.is_shaped()).count();
    let snap_id = snapshot.id();
    let moved2 = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (200.0 * lh, 210.0 * lh), 0.0)
        .expect("snapshot fill");
    assert!(!moved2);
    assert_ne!(Rc::as_ptr(&pl), Rc::as_ptr(&snapshot), "held snapshot must force copy-on-write");
    assert_eq!(snapshot.id(), snap_id);
    assert_eq!(
        snapshot.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        snap_shaped_before,
        "held snapshot must remain completely immutable"
    );
    drop(snapshot);

    // 3. Single-owner `layout_text_owned` transfers `Vec<Paragraph>` in place (same `as_ptr()`!).
    let vec_ptr_before = pl.paragraphs.as_ptr();
    let edit_at = ranges[1].0 + 5;
    doc.replace_range(edit_at..edit_at + 1, "Z");
    hash = note_splice_edit(&doc, model, rev, hash, edit_at, 1, 1);
    rev += 1;
    let TextLayout::Paragraphs(pl_edited) = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(
        pl_edited.paragraphs.as_ptr(),
        vec_ptr_before,
        "single-owner same-line edit must splice Vec<Paragraph> in place with zero Vec reallocation"
    );
    assert!(pl_edited.waiting());

    // 4. Held `Rc` snapshot stays immutable during `layout_text_owned` AND competing widths coexist cleanly.
    let snap2 = pl_edited.clone();
    let snap2_para1_key = snap2.paragraphs[1].key;
    let TextLayout::Paragraphs(narrow_pl) = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        Some(180.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_edited.clone())),
    ) else {
        panic!("expected narrow ParagraphLayout");
    };
    assert_ne!(Rc::as_ptr(&narrow_pl), Rc::as_ptr(&snap2));
    doc.replace_range(edit_at..edit_at + 1, "Q");
    let _hash2 = note_splice_edit(&doc, model, rev, hash, edit_at, 1, 1);
    let TextLayout::Paragraphs(mut pl_after_snap) = ts.layout_text_owned(
        &editor_input(&doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_edited)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(snap2.paragraphs[1].key, snap2_para1_key, "held snapshot must stay immutable across layout_text_owned");
    drop(snap2);
    drop(narrow_pl);

    // 5. Font `shaped_epoch` bump (`drop_shaped`) causes `fill_paragraphs_in_place` to return `None`
    //    without mutating or clearing the caller's `Rc<ParagraphLayout>`.
    let id_before_drop = pl_after_snap.id();
    let ptr_before_drop = Rc::as_ptr(&pl_after_snap);
    ts.drop_shaped();
    assert!(
        ts.fill_paragraphs_in_place(&mut pl_after_snap, std::time::Duration::MAX, (0.0, 200.0), 0.0).is_none(),
        "stale shaped_epoch must cause fill_paragraphs_in_place to return None"
    );
    assert_eq!(pl_after_snap.id(), id_before_drop);
    assert_eq!(Rc::as_ptr(&pl_after_snap), ptr_before_drop);
    drop(pl_after_snap);

    // 6. `LayoutTracker` 0-byte balance after `clear()` across both in-place splice and in-place fill.
    let mut ts_clean = local_text_system();
    let (mut doc_c, ranges_c) = build_doc_with_sep(220, "\n", |i| format!("tracker line {i:03} ok"));
    let h_c0 = keying::fx_hash_bytes(doc_c.as_bytes());
    ParagraphLayout::note_edit_hint(doc_c.as_ptr().addr(), doc_c.len(), 9901, 1, h_c0, None);
    let TextLayout::Paragraphs(mut pl_c) = ts_clean.layout_text_owned(
        &editor_input(&doc_c, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let lh_c = pl_c.waiting_ascii().expect("ascii").height;
    let _ = ts_clean.fill_paragraphs_in_place(&mut pl_c, std::time::Duration::MAX, (60.0 * lh_c, 80.0 * lh_c), 0.0);
    let at_c = ranges_c[0].0 + 4;
    doc_c.replace_range(at_c..at_c + 1, "X");
    let _ = note_splice_edit(&doc_c, 9901, 1, h_c0, at_c, 1, 1);
    let TextLayout::Paragraphs(pl_c2) = ts_clean.layout_text_owned(
        &editor_input(&doc_c, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_c)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    drop(pl_c2);
    ts_clean.last_paragraphs = None;
    ts_clean.paragraphs.clear();
    ts_clean.layouts.clear();
    assert_eq!(ts_clean.paragraphs.tracked_active_bytes(), 0, "active tracked bytes must return to 0 after clear()");
    assert_eq!(ts_clean.paragraphs.detached_bytes(), 0, "detached tracked bytes must return to 0 after clear()");
}