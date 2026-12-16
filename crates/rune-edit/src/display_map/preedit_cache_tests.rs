use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use super::edit::{preedit_map_builds, reset_preedit_map_builds};
use crate::{Block, Caret, Ime, Mark, MarkRange, RichStyle, TextEdit};

fn hash_of(edit: &TextEdit) -> u64 {
    let mut h = DefaultHasher::new();
    edit.hash(&mut h);
    h.finish()
}

fn build_concealed_fixture(count: usize) -> (TextEdit, Vec<Range<usize>>, Vec<Range<usize>>) {
    // Each segment is "**tok**\n" (8 bytes): conceal the leading "**" (2 bytes) and style "tok".
    let mut text = String::with_capacity(count * 8);
    let mut concealed = Vec::with_capacity(count);
    let mut spans = Vec::with_capacity(count);
    for _ in 0..count {
        let base = text.len();
        text.push_str("**tok**\n");
        concealed.push(base..base + 2);
        spans.push(base + 2..base + 5);
    }
    let mut edit = TextEdit::new(text).with_concealed(concealed.clone());
    edit.set_caret(count / 2 * 8 + 3);
    (edit, concealed, spans)
}

#[test]
fn hoisted_preedit_display_map_matches_one_by_one_mapping_around_composition() {
    let mut e = TextEdit::new("**bold** [tok] étail end")
        .with_concealed([0..2, 6..8])
        .with_replacements([(9..14, "T")]);
    // Select across part of visible text ("éta") and compose multi-byte CJK preedit.
    let sel_start = e.text.find("étail").unwrap();
    let sel_end = sel_start + "éta".len();
    e.set_selection(sel_start, sel_end);
    e.ime(&Ime::Preedit("日本語変換".into(), Some((0, 9)), Vec::new()));

    let map = e.display_map_cow();
    assert!(matches!(&map, Cow::Borrowed(_)));
    let owned = e.display_map();
    assert_eq!(&*map, &owned);

    // Probe spans before, inside concealed, inside replacement, straddling preedit start/end,
    // strictly inside preedit-replaced selection, and after preedit.
    let probes = [
        (0, 2),
        (0, 8),
        (2, 6),
        (0, 14),
        (9, 14),
        (0, sel_start),
        (2, sel_start + "é".len()),
        (sel_start, sel_end),
        (sel_start + "é".len(), e.text.len()),
        (0, e.text.len()),
        (sel_end, e.text.len()),
        (e.text.len(), e.text.len()),
    ];
    for (s, end) in probes {
        let mut streamed = Vec::new();
        e.for_each_display_range_in(&map, s, end, |ds, de| streamed.push((ds, de)));
        assert_eq!(
            streamed,
            e.map_range_to_display(s, end),
            "parity mismatch for {s}..{end}",
        );
        assert_eq!(
            streamed,
            owned.map_range(s, end),
            "owned map parity mismatch for {s}..{end}",
        );
    }

    // Collapsed caret right on a boundary splits a span straddling the caret.
    let mut collapsed = TextEdit::new("**bold** end").with_concealed([0..2, 6..8]);
    collapsed.set_caret(8);
    collapsed.ime(&Ime::Preedit("かな".into(), None, Vec::new()));
    let cmap = collapsed.display_map_cow();
    let mut segs = Vec::new();
    collapsed.for_each_display_range_in(&cmap, 0, 12, |ds, de| segs.push((ds, de)));
    assert_eq!(segs, collapsed.map_range_to_display(0, 12));
    assert_eq!(segs, vec![(0, 4), (10, 14)]);
}

#[test]
fn preedit_display_map_builds_once_across_512_concealed_ranges_and_512_spans() {
    let (mut e, _concealed, spans) = build_concealed_fixture(512);
    let mid = 256 * 8 + 3;
    e.set_caret(mid);
    e.set_marks(vec![
        MarkRange { start: 2, end: 5, mark: Mark::Bold },
        MarkRange { start: mid - 1, end: mid + 2, mark: Mark::Italic },
    ]);
    e.set_blocks(vec![Block::Code; 513]);
    e.set_soft_breaks(vec![10, 260, 500]);
    e.ime(&Ime::Preedit("変換中".into(), Some((0, 9)), Vec::new()));

    reset_preedit_map_builds();

    let first_map = e.display_map_cow();
    assert!(matches!(&first_map, Cow::Borrowed(_)));
    let first_ptr: *const _ = &*first_map;
    assert_eq!(preedit_map_builds(), 1, "first lookup warms the preedit cache once");

    // Repeated display_map_cow, 512 streamed ranges, 512 map_range_to_display calls, and all
    // display helpers reuse the same cached DisplayMap without rebuilding.
    let mut total_mapped = 0usize;
    for r in &spans {
        let mut via_stream = Vec::new();
        e.for_each_display_range_in(&first_map, r.start, r.end, |ds, de| via_stream.push((ds, de)));
        let via_method = e.map_range_to_display(r.start, r.end);
        assert_eq!(via_stream, via_method);
        total_mapped += via_stream.len();
    }
    assert!(total_mapped >= 512);

    let second_map = e.display_map_cow();
    assert!(matches!(&second_map, Cow::Borrowed(_)));
    assert!(std::ptr::eq(first_ptr, &*second_map));

    assert_eq!(
        e.rich_display_specs(rune_core::tok::TextStyle::new(14.0, 400.0), RichStyle::default()).3.len(),
        513,
    );
    assert!(e.display_pills().is_empty());
    assert_eq!(e.remap_lines(&[1u8; 513], 0u8).len(), 513);
    assert_eq!(e.display_soft_breaks(), vec![10, 260, 500]);
    assert_eq!(preedit_map_builds(), 1, "all 512+ queries must share the single preedit map build");

    // Per-frame TextEdit::clone shares the warm Arc with zero extra builds.
    let frame = e.clone();
    let frame_map = frame.display_map_cow();
    assert!(matches!(&frame_map, Cow::Borrowed(_)));
    assert!(std::ptr::eq(first_ptr, &*frame_map));
    assert_eq!(preedit_map_builds(), 1, "cloning a warm TextEdit must reuse the cached Arc");
}

#[test]
fn preedit_display_map_invalidates_on_every_preedit_transform_caret_and_text_mutation() {
    let mut e = TextEdit::new("aa bb cc dd").with_concealed([0..2]);
    e.set_caret(5);
    e.ime(&Ime::Preedit("か".into(), None, Vec::new()));

    // 1. Preedit text update invalidates and reflects new length.
    let m1_len = e.display_map_cow().display_len();
    assert_eq!(m1_len, e.display().0.len());
    e.ime(&Ime::Preedit("かんじ".into(), None, Vec::new()));
    let m2 = e.display_map_cow();
    assert!(matches!(&m2, Cow::Borrowed(_)));
    assert_eq!(m2.display_len(), e.display().0.len());
    assert_eq!(m2.display_len(), m1_len + "んじ".len());

    // 2. Concealed mutation during active preedit invalidates immediately.
    e.set_concealed([0..2, 6..8]);
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    assert_eq!(e.map_range_to_display(6, 8), Vec::<(u32, u32)>::new());

    // 3. Replacement mutation during active preedit invalidates immediately.
    e.set_replacements([(9..11, "XXXX")]);
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    e.clear_replacements();
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    e.clear_concealed();
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    // 4. Selection / caret moves during active preedit invalidate immediately.
    e.set_concealed([0..2]);
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    e.set_selection(3, 5);
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    e.set_carets(Caret::caret(8), []);
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    // 5. Direct pub field mutations (anchor/focus/text) never return stale offsets,
    // and sync_invariants drops the stale cache so subsequent queries borrow again.
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    e.anchor = 2;
    e.focus = 5;
    let moved = e.display_map_cow();
    assert!(matches!(&moved, Cow::Owned(_)));
    assert_eq!(moved.display_len(), e.display().0.len());
    e.sync_invariants();
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.text.push_str(" ee");
    let grown = e.display_map_cow();
    assert!(matches!(&grown, Cow::Owned(_)));
    assert_eq!(grown.model_len(), e.text.len());
    assert_eq!(grown.display_len(), e.display().0.len());
    e.sync_invariants();
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    // 6. Cancelling via empty preedit, cancel_composition, finish_composition, commit, undo/redo,
    // and set_secure all drop the preedit map cleanly.
    e.ime(&Ime::Preedit(String::new(), None, Vec::new()));
    assert!(e.preedit().is_none());
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.ime(&Ime::Preedit("漢".into(), None, Vec::new()));
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    e.cancel_composition();
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.ime(&Ime::Preedit("字".into(), None, Vec::new()));
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());
    assert!(e.finish_composition());
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.ime(&Ime::Preedit("仮".into(), None, Vec::new()));
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    e.undo();
    assert!(e.preedit().is_none());
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.ime(&Ime::Preedit("名".into(), None, Vec::new()));
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    e.insert("Z");
    assert!(e.preedit().is_none());
    assert_eq!(e.display_map_cow().display_len(), e.display().0.len());

    e.ime(&Ime::Preedit("秘".into(), None, Vec::new()));
    assert!(matches!(e.display_map_cow(), Cow::Borrowed(_)));
    e.set_secure(true);
    assert!(e.preedit().is_none());
    assert!(e.display_map_cow().is_identity());
}

#[test]
fn warm_preedit_cache_does_not_affect_equality_or_hash() {
    let mut cold = TextEdit::new("hello world").with_concealed([0..2]);
    cold.set_caret(6);
    cold.ime(&Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));

    let warm = cold.clone();
    assert!(matches!(warm.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(cold, warm, "warming the preedit cache must not change PartialEq");
    assert_eq!(hash_of(&cold), hash_of(&warm), "warming the preedit cache must not change Hash");
}

fn assert_rich_specs_on_utf8_boundaries(e: &TextEdit, disp: &str) {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let (spans, strikes, links, blocks) = e.rich_display_specs(base, RichStyle::default());
    assert_eq!(blocks.len(), disp.bytes().filter(|&b| b == b'\n').count() + 1);
    for sp in &spans {
        let (s, end) = (sp.start as usize, sp.end as usize);
        assert!(
            s < end && disp.get(s..end).is_some(),
            "span {s}..{end} must slice UTF-8 boundaries of {disp:?}",
        );
    }
    for &(s, end, _) in &strikes {
        let (s, end) = (s as usize, end as usize);
        assert!(
            s < end && disp.get(s..end).is_some(),
            "strike {s}..{end} must slice UTF-8 boundaries of {disp:?}",
        );
    }
    for link in &links {
        let (s, end) = (link.start as usize, link.end as usize);
        assert!(
            s < end && disp.get(s..end).is_some(),
            "link {s}..{end} must slice UTF-8 boundaries of {disp:?}",
        );
    }
}

fn assert_display_state_valid(e: &TextEdit) {
    let (disp, pre) = e.display();
    let plain = e.display_plain();
    let map = e.display_map_cow();
    assert_eq!(map.model_len(), e.text.len());
    assert_eq!(map.display_len(), disp.len());
    for sp in map.spans() {
        assert!(
            sp.model.start <= sp.model.end && e.text.get(sp.model.clone()).is_some(),
            "model span {:?} must sit on UTF-8 boundaries of {:?}",
            sp.model,
            e.text,
        );
        assert!(
            sp.display.start <= sp.display.end && disp.get(sp.display.clone()).is_some(),
            "display span {:?} must sit on UTF-8 boundaries of {:?}",
            sp.display,
            disp,
        );
    }
    if let Some((ps, pe)) = pre {
        assert_eq!(e.display_preedit_start(), ps);
        assert!(ps <= pe && disp.get(ps..pe).is_some());
    }
    let plain_map = e.display_map_plain();
    assert_eq!(plain_map.model_len(), e.text.len());
    assert_eq!(plain_map.display_len(), plain.len());
    for sp in plain_map.spans() {
        assert!(
            sp.model.start <= sp.model.end && e.text.get(sp.model.clone()).is_some(),
            "plain model span {:?} must sit on UTF-8 boundaries of {:?}",
            sp.model,
            e.text,
        );
    }
    assert_rich_specs_on_utf8_boundaries(e, &disp);
    let newline_count = disp.bytes().filter(|&b| b == b'\n').count();
    assert!(!e.remap_lines(&[1u8, 2, 3, 4], 0u8).is_empty());
    assert!(
        e.display_soft_breaks()
            .into_iter()
            .all(|idx| idx > 0 && (idx as usize) <= newline_count),
    );
}

#[test]
fn preedit_overlapping_replacement_keeps_display_preedit_start_and_link_spans_on_utf8_boundaries() {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);

    // 1. Collapsed caret strictly inside a multi-byte replacement ("éc" at 1..4 in "aécd").
    let mut e = TextEdit::new("aécd").rich().allow_color(true);
    e.set_marks(vec![
        MarkRange { start: 0, end: 5, mark: Mark::Bold },
        MarkRange { start: 0, end: 5, mark: Mark::Strike },
        MarkRange { start: 0, end: 5, mark: Mark::Color("#d93025".into()) },
        MarkRange { start: 0, end: 5, mark: Mark::Link("https://example.com".into()) },
    ]);
    e.set_caret(3);
    e.ime(&Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    e.set_replacements([(1..4, "R")]);
    assert_eq!(e.range(), (3, 3));

    let (disp, pre) = e.display();
    assert_eq!(disp, "aéかcd");
    assert_eq!(pre, Some((3, 6)));
    assert_eq!(e.display_preedit_start(), 3);
    assert_eq!(e.display_map().display_len(), disp.len());
    let (spans, strikes, links, _) = e.rich_display_specs(base, RichStyle::default());
    assert!(spans.iter().any(|sp| (sp.start, sp.end) == (3, 6) && sp.weight.is_some()));
    assert!(spans.iter().any(|sp| (sp.start, sp.end) == (3, 6) && sp.color.is_some()));
    assert!(strikes.iter().any(|&(s, end, _)| (s, end) == (3, 6)));
    assert!(links.iter().any(|l| (l.start, l.end) == (3, 6)));
    assert_rich_specs_on_utf8_boundaries(&e, &disp);

    // 2. Selection partially overlapping a multi-byte replacement ("[αβ]" at 2..8 in "**[αβ]**")
    //    with surrounding concealed delimiters.
    let mut sel = TextEdit::new("**[αβ]**").rich().allow_color(true);
    sel.set_marks(vec![
        MarkRange { start: 0, end: 10, mark: Mark::Bold },
        MarkRange { start: 0, end: 10, mark: Mark::Strike },
        MarkRange { start: 0, end: 10, mark: Mark::Color("#1a73e8".into()) },
        MarkRange { start: 0, end: 10, mark: Mark::Link("https://example.org".into()) },
    ]);
    sel.set_selection(5, 7);
    sel.ime(&Ime::Preedit("日本語".into(), Some((0, 9)), Vec::new()));
    sel.set_concealed([0..2, 8..10]);
    sel.set_replacements([(2..8, "TOK")]);
    assert_eq!(sel.range(), (5, 7));

    let (disp, pre) = sel.display();
    assert_eq!(disp, "[α日本語]");
    assert_eq!(pre, Some((3, 12)));
    assert_eq!(sel.display_preedit_start(), 3);
    assert_eq!(sel.display_map().display_len(), disp.len());
    let (_, strikes, links, _) = sel.rich_display_specs(base, RichStyle::default());
    assert!(strikes.iter().any(|&(s, end, _)| (s, end) == (3, 12)));
    assert!(links.iter().any(|l| (l.start, l.end) == (3, 12)));
    assert_rich_specs_on_utf8_boundaries(&sel, &disp);

    // 3. Collapsed caret right at replacement trailing edge keeps the replacement active, while
    //    a collapsed caret inside a concealed range still omits its concealed prefix.
    let mut at_end = TextEdit::new("abécd");
    at_end.set_caret(4);
    at_end.set_replacements([(1..4, "LONG")]);
    at_end.ime(&Ime::Preedit("か".into(), None, Vec::new()));
    let (disp, pre) = at_end.display();
    assert_eq!(disp, "aLONGかcd");
    assert_eq!(pre, Some((5, 8)));
    assert_eq!(at_end.display_preedit_start(), 5);
    assert_eq!(at_end.display_map().display_len(), disp.len());

    let mut in_concealed = TextEdit::new("abécd");
    in_concealed.set_caret(2);
    in_concealed.ime(&Ime::Preedit("か".into(), None, Vec::new()));
    in_concealed.set_concealed([1..4]);
    assert_eq!(in_concealed.range(), (2, 2));
    let (disp, pre) = in_concealed.display();
    assert_eq!(disp, "aかcd");
    assert_eq!(pre, Some((1, 4)));
    assert_eq!(in_concealed.display_preedit_start(), 1);
    assert_eq!(in_concealed.display_map().display_len(), disp.len());
}

#[test]
fn direct_text_shrink_and_same_length_utf8_overwrite_never_panic_or_serve_mid_scalar_cached_map() {
    // 1. Warm PlainMapCache on 6-byte multiline ASCII with concealed, replacement, marks, blocks,
    //    and a live soft break.
    let mut e = TextEdit::new("ab\ncde")
        .rich()
        .allow_color(true)
        .with_concealed([1..3])
        .with_replacements([(3..5, "XYZ")]);
    e.set_marks(vec![
        MarkRange { start: 0, end: 6, mark: Mark::Bold },
        MarkRange { start: 1, end: 5, mark: Mark::Strike },
        MarkRange { start: 2, end: 6, mark: Mark::Color("#0b8043".into()) },
        MarkRange { start: 0, end: 4, mark: Mark::Link("https://example.com".into()) },
    ]);
    e.set_blocks(vec![Block::Paragraph, Block::Heading(1)]);
    e.set_soft_breaks(vec![1]);
    e.anchor = 2;
    e.focus = 5;
    assert!(matches!(e.display_map_plain(), Cow::Borrowed(_)));
    assert_eq!(e.display_plain(), "aXYZe");
    assert_display_state_valid(&e);

    // Same-byte-length (6 B) multi-byte overwrites where stored endpoints land mid-scalar.
    e.text = "a🌍b".into();
    assert_eq!(e.text.len(), 6);
    assert!(matches!(e.display_map_plain(), Cow::Owned(_)));
    assert_eq!(e.display_plain(), "aXYZb");
    assert_display_state_valid(&e);

    e.text = "ééé".into();
    assert_eq!(e.text.len(), 6);
    assert!(matches!(e.display_map_plain(), Cow::Owned(_)));
    assert_eq!(e.display_plain(), "XYZé");
    assert_display_state_valid(&e);

    // Shortened, multiline, and empty overwrites with stale out-of-bounds anchor/focus.
    for next in ["é!", "é", "é\né", "a\nb", "x", ""] {
        e.text = next.into();
        e.anchor = 99;
        e.focus = 3;
        assert_display_state_valid(&e);
    }

    // Restoring 6-byte ASCII before `sync_invariants` still borrows cleanly; syncing after a
    // mid-scalar overwrite drops the stale cache so subsequent reads borrow again.
    e.text = "ab\ncde".into();
    assert_eq!(e.display_plain(), "aXYZe");
    assert!(matches!(e.display_map_plain(), Cow::Borrowed(_)));
    e.text = "ééé".into();
    e.sync_invariants();
    assert!(matches!(e.display_map_plain(), Cow::Borrowed(_)));
    assert_eq!(e.display_plain(), "XYZé");
    assert_display_state_valid(&e);

    // 2. Warm PreeditMapCache with `sel == (0, 0)` and same-byte-length UTF-8 overwrites.
    let mut comp = TextEdit::new("abcdef")
        .rich()
        .allow_color(true)
        .with_replacements([(2..5, "R")]);
    comp.set_marks(vec![
        MarkRange { start: 0, end: 6, mark: Mark::Bold },
        MarkRange { start: 0, end: 6, mark: Mark::Link("https://example.com".into()) },
    ]);
    comp.set_caret(0);
    comp.ime(&Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
    assert!(matches!(comp.display_map_cow(), Cow::Borrowed(_)));
    assert_display_state_valid(&comp);

    comp.text = "a🌍b".into();
    assert!(matches!(comp.display_map_cow(), Cow::Owned(_)));
    let (disp, pre) = comp.display();
    assert_eq!(disp, "かなaRb");
    assert_eq!(pre, Some((0, 6)));
    assert_display_state_valid(&comp);

    comp.text = "ééé".into();
    assert!(matches!(comp.display_map_cow(), Cow::Owned(_)));
    let (disp, pre) = comp.display();
    assert_eq!(disp, "かなéRé");
    assert_eq!(pre, Some((0, 6)));
    assert_display_state_valid(&comp);

    comp.anchor = 2;
    comp.focus = 4;
    comp.text = "a🌍b".into();
    assert!(matches!(comp.display_map_cow(), Cow::Owned(_)));
    assert_display_state_valid(&comp);

    for next in ["é!", "é", "a\nb", "x", ""] {
        comp.text = next.into();
        comp.anchor = 50;
        comp.focus = 2;
        assert_display_state_valid(&comp);
    }

    // 3. Cold caches must not be poisoned when queried while `text` leaves transforms mid-scalar.
    let mut cold = TextEdit::new("abcdef").with_replacements([(2..5, "R")]);
    cold.set_caret(0);
    cold.ime(&Ime::Preedit("か".into(), None, Vec::new()));
    cold.text = "a🌍b".into();
    assert!(matches!(cold.display_map_plain(), Cow::Owned(_)));
    assert!(matches!(cold.display_map_cow(), Cow::Owned(_)));
    cold.text = "abcdef".into();
    let plain_map = cold.display_map_plain();
    assert!(matches!(plain_map, Cow::Borrowed(_)));
    assert_eq!(plain_map.spans()[0].model, 2..5);
    let pre_map = cold.display_map_cow();
    assert!(matches!(pre_map, Cow::Borrowed(_)));
    assert_eq!(pre_map.spans()[1].model, 2..5);
    let (disp, pre) = cold.display();
    assert_eq!(disp, "かabRf");
    assert_eq!(pre, Some((0, 3)));
    assert_display_state_valid(&cold);
}
