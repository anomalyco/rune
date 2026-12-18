use std::time::Duration;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

fn editor_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    let _ =
        ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(
        !pl.waiting(),
        "finish_fill must drain all waiting paragraphs"
    );
    pl
}

fn assert_layouts_bit_exact(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(
        inc.paragraphs.len(),
        cold.paragraphs.len(),
        "{label}: paragraph count"
    );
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
        assert_eq!(
            (a.start, a.end),
            (b.start, b.end),
            "{label}: para {i} range"
        );
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(
            a.y_frac.to_bits(),
            b.y_frac.to_bits(),
            "{label}: para {i} y_frac"
        );
        assert_eq!(
            a.height.to_bits(),
            b.height.to_bits(),
            "{label}: para {i} height"
        );
        assert_eq!(
            a.widths[0].to_bits(),
            b.widths[0].to_bits(),
            "{label}: para {i} width"
        );
        assert_eq!(
            a.widths[1].to_bits(),
            b.widths[1].to_bits(),
            "{label}: para {i} full_width"
        );
        assert_eq!(
            a.line_offset, b.line_offset,
            "{label}: para {i} line_offset"
        );
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
    }
}

#[test]
fn partial_compaction_avoids_full_copies_on_48_distant_edits_and_bounds_backing() {
    // Exact 10 MiB traversal shape from #9482: 163_840 * 64 = 10_485_760 bytes.
    let row = format!("{}abc\n", "words here. ".repeat(5));
    assert_eq!(row.len(), 64);
    let base = row.repeat(163_840);
    let mut doc = base.clone();
    doc.reserve(64);
    let snap0 = lazy::LazyContent::whole(Rc::from(base.as_str()));
    let mut lc = snap0.clone();

    let _ = lazy::take_compaction_stats();
    for j in 0..48usize {
        let at = 2_621_442 + j * 109_185;
        let old_len = doc.len();
        doc.insert(at, 'Q');
        lc = lc
            .splice_checked(old_len, at, at, "Q", &doc, true)
            .expect("valid certified splice");
        assert!(
            lc.piece_count() <= 32,
            "step {j}: piece_count={}",
            lc.piece_count()
        );
        assert!(
            (lc.backing_bytes() as u64) * 2 <= (doc.len() as u64) * 3,
            "step {j}: backing {} exceeded 1.5x live {}",
            lc.backing_bytes(),
            doc.len(),
        );
        let lo = at.saturating_sub(16);
        let hi = (at + 17).min(doc.len());
        assert_eq!(
            lc.slice(lo..hi).as_ref(),
            &doc[lo..hi],
            "step {j}: local slice mismatch"
        );
    }
    let stats = lazy::take_compaction_stats();
    assert_eq!(
        stats.whole_count, 0,
        "48 distant edits must avoid whole 10 MiB copies: {stats:?}"
    );
    assert!(
        stats.partial_count >= 1,
        "expected partial compactions: {stats:?}"
    );
    assert!(
        stats.max_copy_bytes <= 512 * 1024,
        "single partial copy exceeded cap: {stats:?}"
    );
    assert!(
        stats.partial_bytes < 6 * 1024 * 1024,
        "total copied bytes too high: {stats:?}"
    );
    assert!(
        lc.as_whole_rc().is_none(),
        "partially compacted content must not expose whole Rc"
    );
    assert!(lc.eq_str(&doc), "final 10 MiB content mismatch");
    assert!(
        snap0.eq_str(&base),
        "original 10 MiB snapshot must remain immutable"
    );

    // Permuted order `(j * 29) % 48` on a 1 MiB document also avoids full copies.
    let small_base = row.repeat(16_384); // 1_048_576 bytes
    let mut small_doc = small_base.clone();
    let mut small_lc = lazy::LazyContent::whole(Rc::from(small_base.as_str()));
    let mut inserted_left = Vec::with_capacity(48);
    let _ = lazy::take_compaction_stats();
    for j in 0..48usize {
        let orig = 262_144 + ((j * 29) % 48) * 10_918;
        let shift = inserted_left.iter().filter(|&&x| x <= orig).count();
        let at = orig + shift;
        inserted_left.push(orig);
        let old_len = small_doc.len();
        small_doc.insert(at, 'Q');
        small_lc = small_lc
            .splice_checked(old_len, at, at, "Q", &small_doc, true)
            .expect("permuted splice");
        assert!(small_lc.piece_count() <= 32);
        assert!((small_lc.backing_bytes() as u64) * 2 <= (small_doc.len() as u64) * 3);
    }
    let pstats = lazy::take_compaction_stats();
    assert_eq!(
        pstats.whole_count, 0,
        "permuted 48 edits must avoid full copies: {pstats:?}"
    );
    assert!(pstats.partial_count >= 1);
    assert!(small_lc.eq_str(&small_doc));

    // Bulk delete (>50%) still compacts back to 1 piece and exact live backing bytes.
    let del_start = small_doc.len() / 5;
    let del_end = (small_doc.len() * 4) / 5;
    let old_len = small_doc.len();
    small_doc.drain(del_start..del_end);
    let trimmed = small_lc
        .splice_checked(old_len, del_start, del_end, "", &small_doc, false)
        .expect("bulk delete after partial compaction");
    assert_eq!(trimmed.piece_count(), 1);
    assert_eq!(trimmed.backing_bytes(), small_doc.len());
    assert!(trimmed.eq_str(&small_doc));
}

#[test]
fn partial_compaction_handles_dual_splice_utf8_and_matches_backing_cap_on_96_edits() {
    // 100 blocks of ~6 KiB starting with multi-byte UTF-8 (`é`, `中`, `🚀`) -> ~601 KiB >= 512 KiB.
    let block = format!("é-中-🚀-{}\n", "x".repeat(6_000));
    let mut doc = block.repeat(100);
    let mut lc = lazy::LazyContent::whole(Rc::from(doc.as_str()));
    let _ = lazy::take_compaction_stats();
    for k in 0..20usize {
        let b1 = k * 2;
        let b2 = 50 + k * 2;
        // Compute exact current byte offset right after `é` (2 bytes) in blocks b1 and b2.
        let at1 = b1 * block.len() + k + 2;
        let at2 = b2 * block.len() + k * 2 + 2;
        let old_len = doc.len();
        doc.insert(at2, 'B');
        doc.insert(at1, 'A');
        lc = lc
            .splice_checked_two(old_len, (at1, at1, "A"), (at2, at2, "B"), &doc, true)
            .expect("dual splice utf8");
        assert!(
            lc.piece_count() <= 32,
            "dual step {k}: piece_count={}",
            lc.piece_count()
        );
        assert!((lc.backing_bytes() as u64) * 2 <= (doc.len() as u64) * 3);
        let lo1 = at1.saturating_sub(2);
        let hi1 = (at1 + 1 + 1 + 3).min(doc.len());
        assert_eq!(lc.slice(lo1..hi1).as_ref(), &doc[lo1..hi1]);
    }
    let stats = lazy::take_compaction_stats();
    assert_eq!(
        stats.whole_count, 0,
        "dual splice 601 KiB must avoid whole copy: {stats:?}"
    );
    assert!(stats.partial_count >= 1);
    assert!(lc.eq_str(&doc));

    // 96 distant edits across 1 MiB stay strictly within MAX_PIECES and 1.5x backing,
    // triggering whole compaction once partial merges would exceed the 1.5x cap.
    let row = "a".repeat(63) + "\n";
    let mut doc96 = row.repeat(16_384);
    let mut lc96 = lazy::LazyContent::whole(Rc::from(doc96.as_str()));
    let _ = lazy::take_compaction_stats();
    for j in 0..96usize {
        let at = 1_000 + j * 10_001;
        let old_len = doc96.len();
        doc96.insert(at, 'Z');
        lc96 = lc96
            .splice_checked(old_len, at, at, "Z", &doc96, true)
            .expect("96-edit splice");
        assert!(lc96.piece_count() <= 32);
        assert!(
            (lc96.backing_bytes() as u64) * 2 <= (doc96.len() as u64) * 3,
            "step {j}: backing {} exceeded 1.5x live {}",
            lc96.backing_bytes(),
            doc96.len(),
        );
    }
    let s96 = lazy::take_compaction_stats();
    assert!(
        s96.whole_count <= 2,
        "expected far fewer full copies than stock (6): {s96:?}"
    );
    assert!(s96.partial_count >= 1);
    assert!(lc96.eq_str(&doc96));
}

#[test]
fn partial_compaction_waiting_layout_stays_bit_exact_to_cold_build() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(680.0);
    let model = 9482u64;
    let row = format!("{}abc\n", "words here. ".repeat(5));
    let mut doc = row.repeat(9_000); // 576_000 bytes >= 512 KiB
    doc.reserve(64);
    let mut ts = local_text_system();
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash, None);
    let mut pl = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ),
        "init",
    );
    assert!(pl.waiting(), "9_000-line doc must start waiting");

    let _ = lazy::take_compaction_stats();
    for j in 0..20usize {
        let target_row = 200 + j * 300;
        let y = (target_row as f32) * 20.0;
        let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (y, y + 20.0), 0.0);
        let at = target_row * 64 + 10 + j;
        doc.insert(at, 'Q');
        let new_hash = keying::fx_hash_bytes(doc.as_bytes());
        let rev = (j + 1) as u64;
        ParagraphLayout::note_edit_hint(
            doc.as_ptr().addr(),
            doc.len(),
            model,
            rev + 1,
            new_hash,
            Some((rev, rev + 1, hash, new_hash, at as u32, 0, 1)),
        );
        hash = new_hash;
        pl = expect_pl(
            ts.layout_text_owned(
                &editor_input(&doc, style),
                true,
                scale,
                max_w,
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl)),
            ),
            "edit",
        );
    }
    let stats = lazy::take_compaction_stats();
    assert!(
        pl.waiting(),
        "layout should remain waiting after 20 distant edits"
    );
    let lz = pl.lazy.as_deref().expect("lazy");
    assert!(lz.content.eq_str(&doc));
    assert!(lz.content.piece_count() <= 32);
    assert!((lz.content.backing_bytes() as u64) * 2 <= (doc.len() as u64) * 3);
    assert_eq!(
        stats.whole_count, 0,
        "expected partial compaction only: {stats:?}"
    );
    assert!(
        stats.partial_count >= 1,
        "expected at least one partial compaction: {stats:?}"
    );

    let drained_inc = finish_fill(&mut ts, pl);
    let mut cold_ts = local_text_system();
    let cold_raw = expect_pl(
        cold_ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ),
        "cold",
    );
    let drained_cold = finish_fill(&mut cold_ts, cold_raw);
    assert_layouts_bit_exact(&drained_inc, &drained_cold, "post-partial-compaction");
}

#[test]
fn live_ratio_guard_runs_before_partial_compaction_over_piece_limit() {
    let orig_len = 2 * 1024 * 1024;
    let chunk_len = 20 * 1024;
    let keep = 8 * 1024;

    let mut doc = "a".repeat(orig_len);
    let mut lc = lazy::LazyContent::whole(Rc::from(doc.as_str()));
    assert_eq!(lc.piece_count(), 1);

    let _ = lazy::take_compaction_stats();
    for i in 0..31usize {
        let ch = (b'b' + (i % 25) as u8) as char;
        let chunk = std::iter::repeat_n(ch, chunk_len).collect::<String>();
        let old_len = doc.len();
        doc.push_str(&chunk);
        lc = lc
            .splice_checked(old_len, old_len, old_len, &chunk, &doc, true)
            .expect("append 20 KiB chunk");
    }
    assert_eq!(lc.piece_count(), 32);
    let pre = lazy::take_compaction_stats();
    assert_eq!((pre.whole_count, pre.partial_count), (0, 0));

    // Delete the middle of the original 2 MiB buffer, keeping 8 KiB at each end:
    // 33 pending pieces (2 original slices + 31 appends), 636 KiB live (< 50% of ~2.6 MiB backing).
    let old_len = doc.len();
    let del_start = keep;
    let del_end = orig_len - keep;
    doc.drain(del_start..del_end);
    lc = lc
        .splice_checked(old_len, del_start, del_end, "", &doc, false)
        .expect("delete middle of original buffer");

    let stats = lazy::take_compaction_stats();
    assert_eq!(doc.len(), 636 * 1024);
    assert_eq!(
        stats.whole_count, 1,
        "50% live-ratio guard must trigger whole compaction before partial compaction: {stats:?}"
    );
    assert_eq!(stats.partial_count, 0);
    assert_eq!(lc.piece_count(), 1);
    assert_eq!(lc.backing_bytes(), doc.len());
    assert!(lc.eq_str(&doc));
}
