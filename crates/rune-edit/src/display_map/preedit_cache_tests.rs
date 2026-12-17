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

#[test]
fn preedit_layout_navigation_and_kill_never_slice_mid_utf8_or_misfire_replacements() {
    use crate::{Affinity, Key, KeyEvent, KeyPlatform, Mods};
    use rune_text::{
        CaretSide, CaretStop, CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, TextFlow,
        VisualCluster,
    };

    // 1. Plain and revealed-secure offsets clamp mid-UTF-8 bytes to char boundaries.
    let plain = TextEdit::new("a🌍");
    assert_eq!(plain.display_index(3), 1);
    assert_eq!(plain.model_index(3), 1);
    assert_eq!(plain.display_index(99), 5);
    assert_eq!(plain.model_index(99), 5);
    let mut revealed = TextEdit::new("aé").secure();
    revealed.set_revealed(true);
    assert_eq!(revealed.display_index(2), 1);
    assert_eq!(revealed.model_index(2), 1);
    assert_eq!(revealed.model_index(99), 3);
    assert_eq!(revealed.replacement_at_display(0), None);

    // 2. Non-empty selection replaced by a preedit maps leading/trailing/nearest/stepping edges
    // and clamps every reverse lookup to UTF-8 char boundaries of `self.text`.
    let mut sel = TextEdit::new("a🌍é");
    sel.set_selection(1, 5);
    sel.ime(&Ime::Preedit("abcdef".into(), Some((0, 6)), Vec::new()));
    let (sel_disp, _) = sel.display();
    assert_eq!(sel_disp, "aabcdefé");
    assert_eq!(sel.display_index(0), 0);
    assert_eq!(sel.display_index(1), 1);
    assert_eq!(sel.display_index(5), 7);
    assert_eq!(sel.display_index(7), 9);
    assert_eq!(sel.model_index(2), 5);
    assert_eq!(sel.model_index_start(2), 1);
    assert_eq!(sel.model_index_nearest(2), 1);
    assert_eq!(sel.model_index_nearest(6), 5);
    assert_eq!(sel.model_index_stepping(3, false), 1);
    assert_eq!(sel.model_index_stepping(3, true), 5);
    assert_eq!(sel.model_index(8), 5);
    assert_eq!(sel.model_index_start(8), 5);
    assert_eq!(sel.model_index_nearest(8), 5);
    assert_eq!(sel.model_index_stepping(8, true), 5);
    assert_eq!(sel.model_index(9), 7);
    for d in 0..=sel_disp.len() + 4 {
        assert!(sel.text.is_char_boundary(sel.model_index(d)));
        assert!(sel.text.is_char_boundary(sel.model_index_start(d)));
        assert!(sel.text.is_char_boundary(sel.model_index_nearest(d)));
        assert!(sel.text.is_char_boundary(sel.model_index_stepping(d, true)));
        assert!(sel.text.is_char_boundary(sel.model_index_stepping(d, false)));
    }

    // 3. Soft-wrapped 10-byte display ("ax🌍" | "🌍" or "xa🌍" | "🌍") for 9-byte model "a🌍🌍".
    // Without preedit mapping, display byte 6 lands strictly inside the second '🌍' (5..9).
    let custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![
                MeasuredLine {
                    bytes: 0..6,
                    end: LineEnd::SoftWrap,
                    top: 0.0,
                    height: 20.0,
                    baseline: 16.0,
                    advance: 30.0,
                    full_advance: 30.0,
                    clusters: vec![
                        VisualCluster { bytes: 0..1, x: 0.0..10.0 },
                        VisualCluster { bytes: 1..2, x: 10.0..20.0 },
                        VisualCluster { bytes: 2..6, x: 20.0..30.0 },
                    ],
                    carets: vec![
                        CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 },
                        CaretStop { byte: 1, side: CaretSide::Downstream, x: 10.0 },
                        CaretStop { byte: 2, side: CaretSide::Downstream, x: 20.0 },
                        CaretStop { byte: 6, side: CaretSide::Upstream, x: 30.0 },
                    ],
                },
                MeasuredLine {
                    bytes: 6..10,
                    end: LineEnd::EndOfText,
                    top: 20.0,
                    height: 20.0,
                    baseline: 36.0,
                    advance: 10.0,
                    full_advance: 10.0,
                    clusters: vec![VisualCluster { bytes: 6..10, x: 0.0..10.0 }],
                    carets: vec![
                        CaretStop { byte: 6, side: CaretSide::Downstream, x: 0.0 },
                        CaretStop { byte: 10, side: CaretSide::Downstream, x: 10.0 },
                    ],
                },
            ],
        },
        1.0,
    );
    let raw_flow = TextFlow::Custom(&custom);
    let flow = rune_text_types::EditFlowRef(&raw_flow);

    // Ctrl-K on macOS kills the first '🌍' (1..5) instead of panicking at mid-UTF-8 byte 6.
    let mut kill = TextEdit::new("a🌍🌍");
    kill.set_caret(1);
    kill.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    assert_eq!(kill.display(), ("ax🌍🌍".into(), Some((1, 2))));
    kill.key_in_on(
        &KeyEvent { key: Key::Text("k".into()), mods: Mods { ctrl: true, ..Mods::default() } },
        Some(flow),
        KeyPlatform::Mac,
    );
    assert_eq!(kill.text, "a🌍");
    assert_eq!(kill.range(), (1, 1));
    assert!(kill.preedit().is_none());

    // End, Down, Shift+Down, Ctrl+A, and Right-collapse stay on char boundaries and drop the
    // stale PreeditMapCache entry even when no display transforms are active.
    let mut nav = TextEdit::new("a🌍🌍");
    nav.set_caret(1);
    nav.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    assert!(matches!(nav.display_map_cow(), Cow::Borrowed(_)));
    nav.key_in_on(&KeyEvent::from(Key::End), Some(flow), KeyPlatform::Linux);
    assert_eq!(nav.range(), (5, 5));
    assert_eq!(nav.affinity, Affinity::Upstream);
    assert!(matches!(nav.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(nav.display().0, "a🌍x🌍");
    assert_eq!(nav.model_index(6), 5);
    assert_eq!(nav.display_index(9), 10);

    let mut vert = TextEdit::new("a🌍🌍");
    vert.set_caret(0);
    vert.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    assert_eq!(vert.display(), ("xa🌍🌍".into(), Some((0, 1))));
    assert_eq!(vert.display_index(3), 2);
    assert!(matches!(vert.display_map_cow(), Cow::Borrowed(_)));
    vert.key_in_on(&KeyEvent::from(Key::Down), Some(flow), KeyPlatform::Linux);
    assert_eq!(vert.range(), (5, 5));
    assert!(matches!(vert.display_map_cow(), Cow::Borrowed(_)));

    let mut shift_vert = TextEdit::new("a🌍🌍");
    shift_vert.set_caret(0);
    shift_vert.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));
    shift_vert.key_in_on(
        &KeyEvent { key: Key::Down, mods: Mods { shift: true, ..Mods::default() } },
        Some(flow),
        KeyPlatform::Linux,
    );
    assert_eq!(shift_vert.range(), (0, 5));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(shift_vert.display_map_cow().display_len(), "x🌍".len());

    shift_vert.key_in_on(
        &KeyEvent { key: Key::Text("a".into()), mods: Mods { ctrl: true, ..Mods::default() } },
        None,
        KeyPlatform::Linux,
    );
    assert_eq!(shift_vert.range(), (0, 9));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(shift_vert.display_map_cow().display_len(), 1);

    shift_vert.key_in_on(&KeyEvent::from(Key::Right), None, KeyPlatform::Linux);
    assert_eq!(shift_vert.range(), (9, 9));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));
    assert_eq!(shift_vert.display_map_cow().display_len(), 10);

    shift_vert.set(2, false);
    assert_eq!(shift_vert.range(), (1, 1));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));
    shift_vert.finish_vertical_move(7, true, true, None);
    assert_eq!(shift_vert.range(), (1, 5));
    assert!(matches!(shift_vert.display_map_cow(), Cow::Borrowed(_)));

    // 4. Preedit-shifted replacements never misfire at old plain display bytes or inside preedit,
    // and display_selection_range respects the preedit shift for both forward and reversed spans.
    let mut rep = TextEdit::new("a[tok]é").with_replacements([(1..6, "TT")]);
    rep.set_caret(0);
    rep.ime(&Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
    assert_eq!(rep.display(), ("かなaTTé".into(), Some((0, 6))));
    for d in 0..7 {
        assert_eq!(rep.replacement_at_display(d), None, "unexpected hit at d={d}");
    }
    assert_eq!(rep.replacement_at_display(7), Some(1..6));
    assert_eq!(rep.replacement_at_display(8), Some(1..6));
    for d in 9..=12 {
        assert_eq!(rep.replacement_at_display(d), None, "unexpected hit at d={d}");
    }
    assert_eq!(rep.display_selection_range(0, 0), (0, 0));
    assert_eq!(rep.display_selection_range(1, 6), (7, 9));
    assert_eq!(rep.display_selection_range(6, 1), (9, 7));
    assert_eq!(rep.display_selection_range(1, 3), (7, 9));
    assert_eq!(rep.display_selection_range(3, 1), (9, 7));
    assert_eq!(rep.display_selection_range(0, 6), (0, 9));
    assert_eq!(rep.display_selection_range(6, 0), (9, 0));
    assert_eq!(rep.display_selection_range(1, 7), (7, 9));
    assert_eq!(rep.display_selection_range(7, 1), (9, 7));
    assert_eq!(rep.display_selection_range(6, 7), (9, 9));
    assert_eq!(rep.display_selection_range(1, 8), (7, 11));
    assert_eq!(rep.display_selection_range(8, 1), (11, 7));
}

#[test]
fn display_soft_breaks_remaps_across_preedits_multiline_replacements_and_direct_shrinks() {
    // 1. Multi-line preedit shifts later soft breaks without duplicating breaks at its start,
    // and replacing a soft-broken newline drops that break.
    let mut e = TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![1, 2]);
    e.set_caret(1);
    e.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_eq!(e.display_soft_breaks(), vec![2, 3]);

    e.set_caret(2);
    assert_eq!(e.display_soft_breaks(), vec![1, 3]);

    e.set_selection(1, 3);
    e.ime(&Ime::Preedit("X".into(), None, Vec::new()));
    assert_eq!(e.display_soft_breaks(), vec![1]);

    // 2. Multi-line replacement on a soft-broken line skips internal newlines and composes with
    // an earlier multi-line preedit.
    let mut rep = TextEdit::new("a\n[rep]\nc")
        .rich()
        .with_soft_breaks(vec![1, 2])
        .with_replacements([(2..7, "R1\nR2\nR3")]);
    assert_eq!(rep.display_soft_breaks(), vec![1, 4]);
    rep.set_caret(0);
    rep.ime(&Ime::Preedit("p\nq".into(), None, Vec::new()));
    assert_eq!(rep.display_soft_breaks(), vec![2, 5]);

    // 3. Direct text shrinks, unsorted/duplicate/zero entries, and secure fields stay canonical.
    let mut shrunk = TextEdit::new("a\nb\nc\nd").rich().with_soft_breaks(vec![1, 2, 3]);
    assert_eq!(shrunk.display_soft_breaks(), vec![1, 2, 3]);
    shrunk.text = "a\nb".into();
    assert_eq!(shrunk.display_soft_breaks(), vec![1]);
    shrunk.text = "only".into();
    assert!(shrunk.display_soft_breaks().is_empty());

    shrunk.text = "a\nb\nc".into();
    shrunk.soft_breaks = crate::SharedSlice::from_vec(vec![2, 0, 2, 5, 1]);
    assert_eq!(shrunk.display_soft_breaks(), vec![1, 2]);

    let mut shrunk_pre = TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![1, 2]);
    shrunk_pre.set_caret(0);
    shrunk_pre.ime(&Ime::Preedit("p\nq".into(), None, Vec::new()));
    assert_eq!(shrunk_pre.display_soft_breaks(), vec![2, 3]);
    shrunk_pre.text = "a\nb".into();
    assert_eq!(shrunk_pre.display_soft_breaks(), vec![2]);
    shrunk_pre.text = "a".into();
    assert!(shrunk_pre.display_soft_breaks().is_empty());

    let mut sec = TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![1, 2]).secure();
    sec.soft_breaks = crate::SharedSlice::from_vec(vec![1, 2]);
    assert!(sec.display_soft_breaks().is_empty());
}

fn assert_preedit_commit_specs_match(edit: &TextEdit, text: &str, expected: &[Block]) {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let pre = edit.rich_display_specs(base, RichStyle::default());
    assert_eq!(pre.3.as_slice(), expected);
    let mut committed = edit.clone();
    committed.ime(&Ime::Commit(text.into()));
    let post = committed.rich_display_specs(base, RichStyle::default());
    assert_eq!((&pre.0, &pre.1, &pre.3), (&post.0, &post.1, &post.3));
    assert!(pre.2.is_empty() && post.2.is_empty());
}

#[test]
fn multiline_preedit_splices_display_blocks_without_shifting_trailing_lines() {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let mut e = TextEdit::from_parts(
        "h1\ntail\nend",
        vec![],
        vec![Block::Heading(1), Block::Code, Block::Quote],
    );
    e.set_caret(2);
    e.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    let (spans, _, _, blocks) = e.rich_display_specs(base, RichStyle::default());
    let expected_h1 = &[Block::Heading(1), Block::Paragraph, Block::Code, Block::Quote][..];
    assert_eq!(blocks.as_slice(), expected_h1);
    assert!(spans.iter().any(|s| s.mono && s.start == 8 && s.end == 12));
    assert!(!spans.iter().any(|s| s.size.is_some() && s.start == 5 && s.end == 7));
    let mut committed_h1 = e.clone();
    committed_h1.ime(&Ime::Commit("p1\np2".into()));
    assert_eq!(committed_h1.rich_display_specs(base, RichStyle::default()).3.as_slice(), expected_h1);

    e.ime(&Ime::Preedit("p1\n".into(), None, Vec::new()));
    assert_eq!(e.rich_display_specs(base, RichStyle::default()).3.as_slice(), expected_h1);

    e.set_selection(1, 5);
    e.ime(&Ime::Preedit("p1\np2\np3".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(
        &e,
        "p1\np2\np3",
        &[Block::Heading(1), Block::Paragraph, Block::Paragraph, Block::Quote],
    );

    e.set_selection(1, 10);
    e.ime(&Ime::Preedit("x".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(&e, "x", &[Block::Heading(1)]);

    let mut code = TextEdit::from_parts(
        "c1\ntail\nend",
        vec![],
        vec![Block::Code, Block::Quote, Block::Heading(1)],
    );
    code.set_caret(2);
    code.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(
        &code,
        "p1\np2",
        &[Block::Code, Block::Code, Block::Quote, Block::Heading(1)],
    );

    let mut quote = TextEdit::from_parts(
        "q\ntail\nend",
        vec![],
        vec![Block::Quote, Block::Code, Block::Heading(1)],
    );
    quote.set_caret(1);
    quote.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(
        &quote,
        "p1\np2",
        &[Block::Quote, Block::Paragraph, Block::Code, Block::Heading(1)],
    );
}

#[test]
fn remap_lines_and_blocks_handle_equal_line_count_preedit_with_and_without_transforms() {
    let expected_blocks = &[Block::Heading(1), Block::Paragraph, Block::Quote][..];

    let mut plain = TextEdit::from_parts(
        "h1\ncode\ntail",
        vec![],
        vec![Block::Heading(1), Block::Code, Block::Quote],
    );
    plain.set_selection(1, 5);
    plain.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_eq!(plain.remap_lines(&[10u8, 20, 30], 0), vec![10, 10, 30]);
    assert_preedit_commit_specs_match(&plain, "p1\np2", expected_blocks);

    // Shorter caller slices stay in bounds when `line_b` or `line_a` passes `items.len()`.
    plain.set_selection(1, 10);
    assert_eq!(plain.remap_lines(&[10u8, 20], 0), vec![10, 10]);
    plain.set_caret(10);
    assert_eq!(plain.remap_lines(&[10u8, 20], 0), vec![10, 20]);

    let mut xform = TextEdit::from_parts(
        "h1\ncode\n[xx]tail",
        vec![],
        vec![Block::Heading(1), Block::Code, Block::Quote],
    )
    .with_concealed([8..12]);
    xform.set_selection(1, 5);
    xform.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_eq!(xform.display().0, "hp1\np2de\ntail");
    assert_eq!(xform.remap_lines(&[10u8, 20, 30], 0), vec![10, 10, 30]);
    assert_preedit_commit_specs_match(&xform, "p1\np2", expected_blocks);

    // A trailing newline in the preedit starts the next display line at `pe`.
    xform.ime(&Ime::Preedit("p1\n".into(), None, Vec::new()));
    assert_eq!(xform.display(), (String::from("hp1\nde\ntail"), Some((1, 4))));
    assert_eq!(xform.remap_lines(&[10u8, 20, 30], 0), vec![10, 10, 30]);
    assert_preedit_commit_specs_match(&xform, "p1\n", expected_blocks);

    let mut xform_code = TextEdit::from_parts(
        "code\nh1\n[xx]tail",
        vec![],
        vec![Block::Code, Block::Heading(1), Block::Quote],
    )
    .with_concealed([8..12]);
    xform_code.set_selection(1, 6);
    xform_code.ime(&Ime::Preedit("p1\np2".into(), None, Vec::new()));
    assert_eq!(xform_code.remap_lines(&[10u8, 20, 30], 0), vec![10, 10, 30]);
    assert_preedit_commit_specs_match(&xform_code, "p1\np2", &[Block::Code, Block::Code, Block::Quote]);

    xform.set_selection(0, 1);
    xform.ime(&Ime::Preedit("H".into(), None, Vec::new()));
    assert_eq!(xform.remap_lines(&[10u8, 20, 30], 0), vec![10, 20, 30]);
    assert_preedit_commit_specs_match(&xform, "H", &[Block::Heading(1), Block::Code, Block::Quote]);
}

#[test]
fn preedit_replacing_empty_leading_line_inherits_next_line_block() {
    let mut e = TextEdit::from_parts("\ncode", vec![], vec![Block::Paragraph, Block::Code]);
    e.set_selection(0, 1);
    e.ime(&Ime::Preedit("x\ny".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(&e, "x\ny", &[Block::Code, Block::Code]);
    e.ime(&Ime::Preedit("x".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(&e, "x", &[Block::Code]);

    let mut xform = TextEdit::from_parts("\ncode[xx]", vec![], vec![Block::Paragraph, Block::Code])
        .with_concealed([5..9]);
    xform.set_selection(0, 1);
    xform.ime(&Ime::Preedit("x\ny".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(&xform, "x\ny", &[Block::Code, Block::Code]);

    let mut h1 = TextEdit::from_parts("\nh1[xx]", vec![], vec![Block::Paragraph, Block::Heading(1)])
        .with_concealed([3..7]);
    h1.set_selection(0, 1);
    h1.ime(&Ime::Preedit("x\ny".into(), None, Vec::new()));
    assert_preedit_commit_specs_match(&h1, "x\ny", &[Block::Heading(1), Block::Paragraph]);
}

#[test]
fn concealed_soft_break_does_not_leak_onto_preceding_hard_break() {
    let concealed_soft = TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![2]).with_concealed([2..4]);
    assert_eq!(concealed_soft.display().0, "a\nc");
    assert!(concealed_soft.display_soft_breaks().is_empty());

    let keep_after_concealed =
        TextEdit::new("aXX\nb").rich().with_soft_breaks(vec![1]).with_concealed([1..3]);
    assert_eq!(keep_after_concealed.display_soft_breaks(), vec![1]);

    let keep_visible_soft =
        TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![2]).with_concealed([1..3]);
    assert_eq!(keep_visible_soft.display_soft_breaks(), vec![1]);

    let keep_first_soft =
        TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![1]).with_concealed([2..4]);
    assert_eq!(keep_first_soft.display_soft_breaks(), vec![1]);

    let mut pre = TextEdit::new("a\nb\nc").rich().with_soft_breaks(vec![2]).with_concealed([2..4]);
    pre.set_caret(1);
    pre.ime(&Ime::Preedit("p\n".into(), None, Vec::new()));
    assert!(pre.display_soft_breaks().is_empty());
}

#[test]
fn selection_preedit_inline_marks_match_ime_commit() {
    let base = rune_core::tok::TextStyle::new(14.0, 400.0);
    let summary = |spans: &[rune_text::Span]| {
        rune_text::flatten_spans(spans)
            .into_iter()
            .map(|s| (s.start, s.end, s.weight.is_some(), s.italic, s.underline.is_some()))
            .collect::<Vec<_>>()
    };

    let make = || {
        TextEdit::from_parts(
            "abcd",
            vec![MarkRange::new(0..2, Mark::Italic), MarkRange::new(2..4, Mark::Bold)],
            vec![Block::Paragraph],
        )
    };

    let mut fwd = make();
    fwd.set_selection(1, 3);
    fwd.ime(&Ime::Preedit("XY".into(), None, Vec::new()));
    let pre_fwd = summary(&fwd.rich_display_specs(base, RichStyle::default()).0);
    fwd.ime(&Ime::Commit("XY".into()));
    let post_fwd = summary(&fwd.rich_display_specs(base, RichStyle::default()).0);
    assert_eq!(fwd.text, "aXYd");
    assert_eq!(pre_fwd, vec![(0, 3, false, true, false), (3, 4, true, false, false)]);
    assert_eq!(pre_fwd, post_fwd);

    let mut rev = make();
    rev.set_selection(3, 1);
    rev.ime(&Ime::Preedit("XY".into(), None, Vec::new()));
    let pre_rev = summary(&rev.rich_display_specs(base, RichStyle::default()).0);
    rev.ime(&Ime::Commit("XY".into()));
    let post_rev = summary(&rev.rich_display_specs(base, RichStyle::default()).0);
    assert_eq!(pre_rev, post_fwd);
    assert_eq!(pre_rev, post_rev);

    let mut armed = make();
    armed.set_selection(1, 3);
    armed.typing = crate::Typing::Armed { at: (1, 3), marks: vec![Mark::Underline] };
    armed.ime(&Ime::Preedit("XY".into(), None, Vec::new()));
    let pre_armed = summary(&armed.rich_display_specs(base, RichStyle::default()).0);
    armed.ime(&Ime::Commit("XY".into()));
    let post_armed = summary(&armed.rich_display_specs(base, RichStyle::default()).0);
    assert_eq!(pre_armed, post_armed);
    assert!(armed.marks().contains(&MarkRange::new(1..3, Mark::Underline)));

    let mut plain_lead = TextEdit::from_parts(
        "ab\ncd",
        vec![MarkRange::new(3..5, Mark::Bold)],
        vec![Block::Paragraph, Block::Paragraph],
    );
    plain_lead.set_selection(1, 4);
    plain_lead.ime(&Ime::Preedit("XY".into(), None, Vec::new()));
    let pre_plain = summary(&plain_lead.rich_display_specs(base, RichStyle::default()).0);
    plain_lead.ime(&Ime::Commit("XY".into()));
    let post_plain = summary(&plain_lead.rich_display_specs(base, RichStyle::default()).0);
    assert_eq!(pre_plain, post_plain);
}
