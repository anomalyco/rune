use super::{Unit, extend, unit_at};

#[test]
fn units_cover_words_spaces_and_paragraphs() {
    let s = "opencode --port 4096\nnext line";
    assert_eq!(unit_at(s, 3, Unit::Word), (0, 8));
    assert_eq!(unit_at(s, 8, Unit::Word), (8, 9), "a space run is its own word");
    assert_eq!(unit_at(s, 12, Unit::Word), (11, 15));
    assert_eq!(unit_at(s, s.len(), Unit::Word), (26, 30), "past the end takes the last word");
    assert_eq!(unit_at(s, 5, Unit::Paragraph), (0, 21), "a paragraph takes its line break");
    assert_eq!(unit_at(s, 23, Unit::Paragraph), (21, s.len()));
    assert_eq!(unit_at("", 0, Unit::Word), (0, 0));
}

#[test]
fn words_break_as_chromium_breaks_them() {
    // A full stop or colon between letters ends a word; between digits, and an apostrophe, don't.
    let s = "foo.bar_baz qux";
    assert_eq!(unit_at(s, 1, Unit::Word), (0, 3));
    assert_eq!(unit_at(s, 3, Unit::Word), (3, 4));
    assert_eq!(unit_at(s, 6, Unit::Word), (4, 11));
    assert_eq!(unit_at("a:b c", 0, Unit::Word), (0, 1));
    assert_eq!(unit_at("1,000.50 x", 2, Unit::Word), (0, 8));
    assert_eq!(unit_at("can't stop", 1, Unit::Word), (0, 5));
    assert_eq!(unit_at("user@example.com", 7, Unit::Word), (5, 12));
}

#[test]
fn a_double_click_word_takes_its_trailing_spaces_on_windows() {
    let win = cfg!(target_os = "windows");
    assert_eq!(super::with_trailing_space("aaa bbb", (0, 3)), if win { (0, 4) } else { (0, 3) });
    assert_eq!(super::with_trailing_space("trail  ", (0, 5)), if win { (0, 7) } else { (0, 5) });
    assert_eq!(super::with_trailing_space("end\nnext", (0, 3)), (0, 3), "a line break stays out");
    assert_eq!(super::with_trailing_space("a  b", (1, 3)), (1, 3), "a run of spaces takes nothing more");
    let line = "var config = ParseConfig(path) ?? Default;";
    assert_eq!(super::units::with_trailing_space_if(line, (0, 3), true), (0, 4));
    assert_eq!(super::units::with_trailing_space_if(line, (0, 3), false), (0, 3));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 10), true), (4, 11));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 10), false), (4, 10));
    assert_eq!(super::units::with_trailing_space_if(line, (13, 24), true), (13, 24));
    assert_eq!(super::units::with_trailing_space_if("key\t\tval", (0, 3), true), (0, 5));
    assert_eq!(super::units::with_trailing_space_if("key\t\tval", (0, 3), false), (0, 3));
    assert_eq!(super::units::with_trailing_space_if("trail  ", (0, 5), false), (0, 5));
    assert_eq!(super::units::with_trailing_space_if("end\r\nnext", (0, 3), true), (0, 3));
    assert_eq!(super::units::with_trailing_space_if("a  b", (1, 3), true), (1, 3));
}

#[test]
fn line_ends_take_the_lines_last_word_and_paragraph() {
    let s = "first line\nsecond";
    assert_eq!(unit_at(s, 10, Unit::Word), (6, 10), "on the break: the line's last word");
    assert_eq!(unit_at("a\r\nb", 1, Unit::Word), (0, 1));
    assert_eq!(unit_at("first line\n", 11, Unit::Paragraph), (0, 11), "past the end: the last paragraph");
    assert_eq!(unit_at("first line\n", 11, Unit::Word), (6, 10));
    assert_eq!(unit_at("a\n\nb", 2, Unit::Word), (2, 3), "an empty line's break is its own word");
}

#[test]
fn offsets_inside_a_character_stay_on_its_boundary() {
    let s = "a —";
    for i in 0..=s.len() + 2 {
        for unit in [Unit::Char, Unit::Word, Unit::Paragraph] {
            let (a, b) = unit_at(s, i, unit);
            assert!(s.is_char_boundary(a) && s.is_char_boundary(b), "{i} {unit:?}");
        }
    }
}

#[test]
fn a_drag_keeps_the_unit_it_began_on_whole() {
    assert_eq!(extend((8, 12), (20, 24)), (8, 24));
    assert_eq!(extend((8, 12), (0, 4)), (12, 0));
    assert_eq!(extend((8, 12), (9, 10)), (8, 12));
    assert_eq!(extend((5, 5), (2, 2)), (5, 2));
}

#[test]
fn group_bands_keep_rounding_hair_overlaps_separate() {
    // Exact #4595 drawn bounds at 3x: bottom 288.32294 vs next top 288.3229.
    let boxes = [
        (1, [0.0, 97.921875, 390.0, 288.32294]),
        (2, [0.0, 288.3229, 390.0, 355.5208]),
    ];
    let bands = super::group_bands(&boxes);
    assert_eq!(bands.len(), 2, "subpixel rounding overlap must not merge bands");
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(2), 100.0, 298.3229), Some(2));
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(1), 100.0, 150.0), Some(1));
    // Inside the 1-ULP overlap sliver [288.3229, 288.32294), both bands contain y; anchor wins.
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(2), 100.0, 288.3229), Some(2));
    assert_eq!(super::pick_band_text(&boxes, &bands, Some(1), 100.0, 288.3229), Some(1));

    // Exact 1/64 pt grid overlap stays split, keeping right-margin hits on the narrower lower line.
    let grid = [
        (1, [0.0, 100.0, 390.0, 200.0 + 1.0 / 64.0]),
        (2, [0.0, 200.0, 150.0, 240.0]),
    ];
    let grid_bands = super::group_bands(&grid);
    assert_eq!(grid_bands.len(), 2);
    assert_eq!(super::pick_band_text(&grid, &grid_bands, Some(2), 250.0, 220.0), Some(2));

    // Real overlap past the grid merges into one band, and in-band ranking still prefers
    // containment, then x distance, then y distance, then the anchor node.
    let stacked = [
        (1, [0.0, 100.0, 390.0, 200.0]),
        (2, [0.0, 196.0, 390.0, 260.0]),
    ];
    let stacked_bands = super::group_bands(&stacked);
    assert_eq!(stacked_bands.len(), 1);
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 100.0, 220.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 420.0, 220.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(2), 100.0, 198.0), Some(2));
    assert_eq!(super::pick_band_text(&stacked, &stacked_bands, Some(1), 100.0, 198.0), Some(1));

    // Table rows keep pointing below a short cell beside a tall cell in the short cell.
    let row = [
        (1, [16.0, 38.0, 104.0, 58.0]),
        (2, [116.0, 38.0, 204.0, 98.0]),
    ];
    let row_bands = super::group_bands(&row);
    assert_eq!(row_bands.len(), 1);
    assert_eq!(super::pick_band_text(&row, &row_bands, Some(1), 103.0, 94.0), Some(1));
    assert_eq!(super::pick_band_text(&row, &row_bands, Some(1), 150.0, 94.0), Some(2));

    // Touching side-by-side cells follow half-open containment on their shared edge.
    let touching = [
        (1, [0.0, 100.0, 120.0, 120.0]),
        (2, [120.0, 100.0, 240.0, 120.0]),
    ];
    let touching_bands = super::group_bands(&touching);
    assert_eq!(touching_bands.len(), 1);
    assert_eq!(super::pick_band_text(&touching, &touching_bands, Some(2), 120.0, 110.0), Some(2));
}

#[test]
fn copy_join_size_and_blank_line_joining() {
    use super::CopyJoin;
    use crate::el::TextSpec;

    #[cfg(target_pointer_width = "64")]
    assert!(
        std::mem::size_of::<CopyJoin>() <= 48,
        "CopyJoin grew past 48 bytes: {}",
        std::mem::size_of::<CopyJoin>()
    );

    let spec = |s: &str, breaks: [u8; 2]| {
        let mut t = TextSpec::new(s.into());
        t.cold.copy_breaks = breaks;
        t
    };

    // Single blank line between lines (default [1, 1]): "A\n\nB"
    let mut j = CopyJoin::default();
    let a = spec("A", [1, 1]);
    let empty = spec("", [1, 1]);
    let b = spec("B", [1, 1]);
    assert!(!j.push(&a, 0..1, "A", false, usize::MAX));
    j.push_empty(&empty, false);
    assert!(!j.push(&b, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\n\nB");

    // Multiple consecutive blank lines: ["A", "", "", "B"] -> "A\n\n\nB"
    let mut j = CopyJoin::default();
    assert!(!j.push(&a, 0..1, "A", false, usize::MAX));
    j.push_empty(&empty, false);
    j.push_empty(&empty, false);
    assert!(!j.push(&b, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\n\n\nB");

    // Leading and trailing empties never emit leading/trailing newlines; single partial piece still drops prefix.
    let mut j = CopyJoin::default();
    let mut prefixed = spec("hello", [1, 1]);
    prefixed.cold.copy_prefix = Some("- ".into());
    j.push_empty(&empty, false);
    assert!(!j.push(&prefixed, 0..2, "he", false, usize::MAX));
    j.push_empty(&empty, false);
    assert_eq!(j.finish(), "he");

    // Only empties produce empty output.
    let mut j = CopyJoin::default();
    j.push_empty(&empty, false);
    j.push_empty(&empty, false);
    assert_eq!(j.finish(), "");

    // copy_breaks(0, 2) on every line: 1 empty row -> 2 newlines, 2 empty rows -> 3 newlines.
    let a02 = spec("A", [0, 2]);
    let e02 = spec("", [0, 2]);
    let b02 = spec("B", [0, 2]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&a02, 0..1, "A", false, usize::MAX));
    j.push_empty(&e02, false);
    assert!(!j.push(&b02, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\n\nB");

    let mut j = CopyJoin::default();
    assert!(!j.push(&a02, 0..1, "A", false, usize::MAX));
    j.push_empty(&e02, false);
    j.push_empty(&e02, false);
    assert!(!j.push(&b02, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\n\n\nB");

    // copy_breaks(0, 3) on row A with 1 empty row -> max(step_want=3, row_steps=2) == 3 newlines.
    let a03 = spec("A", [0, 3]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&a03, 0..1, "A", false, usize::MAX));
    j.push_empty(&empty, false);
    assert!(!j.push(&b, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\n\n\nB");

    // Empty [2, 2] block between [2, 2] paragraphs stays "Before.\n\nAfter.".
    let p0 = spec("Before.", [2, 2]);
    let pe = spec("", [2, 2]);
    let p1 = spec("After.", [2, 2]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&p0, 0..7, "Before.", false, usize::MAX));
    j.push_empty(&pe, false);
    assert!(!j.push(&p1, 0..6, "After.", false, usize::MAX));
    assert_eq!(j.finish(), "Before.\n\nAfter.");

    // Table cells: paragraph [2, 2] + ["", "West", "Centre"] -> "Before.\n\nWest\tCentre".
    let west = spec("West", [1, 1]);
    let centre = spec("Centre", [1, 1]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&p0, 0..7, "Before.", false, usize::MAX));
    j.push_empty(&empty, false);
    assert!(!j.push(&west, 0..4, "West", true, usize::MAX));
    assert!(!j.push(&centre, 0..6, "Centre", true, usize::MAX));
    assert_eq!(j.finish(), "Before.\n\nWest\tCentre");

    // Table row with middle empty cell: ["North", "", "Centre"] -> "North\tCentre".
    let north = spec("North", [1, 1]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&north, 0..5, "North", false, usize::MAX));
    j.push_empty(&empty, true);
    assert!(!j.push(&centre, 0..6, "Centre", true, usize::MAX));
    assert_eq!(j.finish(), "North\tCentre");

    // All-empty table row between two populated rows: ["A", "B"], ["", "", ""], ["C", "D"] -> "A\tB\n\nC\tD".
    let c = spec("C", [1, 1]);
    let d = spec("D", [1, 1]);
    let mut j = CopyJoin::default();
    assert!(!j.push(&a, 0..1, "A", false, usize::MAX));
    assert!(!j.push(&b, 0..1, "B", true, usize::MAX));
    j.push_empty(&empty, false);
    j.push_empty(&empty, true);
    j.push_empty(&empty, true);
    assert!(!j.push(&c, 0..1, "C", false, usize::MAX));
    assert!(!j.push(&d, 0..1, "D", true, usize::MAX));
    assert_eq!(j.finish(), "A\tB\n\nC\tD");

    // Non-empty text whose entire range is stripped by .uncopied(...) must NOT insert a phantom blank line.
    let mut uncopied = spec("hidden", [1, 1]);
    uncopied.cold.uncopied = vec![(0, 6)];
    let mut j = CopyJoin::default();
    assert!(!j.push(&a, 0..1, "A", false, usize::MAX));
    assert!(!j.push(&uncopied, 0..6, "", false, usize::MAX));
    assert!(!j.push(&b, 0..1, "B", false, usize::MAX));
    assert_eq!(j.finish(), "A\nB");

    // Partial first piece with cap smaller than prefix.len() must never panic in finish().
    for cap in [0usize, 1, 2, 3, 4] {
        let mut j = CopyJoin::default();
        let mut pref = spec("hello", [1, 1]);
        pref.cold.copy_prefix = Some("• ".into()); // 4 UTF-8 bytes
        assert!(j.push(&pref, 0..2, "he", false, cap));
        let out = j.finish();
        assert!(out.len() <= cap, "cap={cap} produced {out:?}");
    }
}

#[test]
fn copy_text_preserves_blank_lines_across_mounted_and_unmounted_paths() {
    use crate::{
        Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, SelectionCopyBudget, SelectionCopyStep,
        TextStyle, VirtualSelectionEndpoint, col, text,
    };

    fn finish_copy<S: 'static>(rt: &Runtime<S>) -> String {
        let mut job = rt.begin_selection_copy().expect("begin_selection_copy");
        loop {
            match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(2)) {
                SelectionCopyStep::Pending(_) => {}
                SelectionCopyStep::Complete(res) => return res.text().to_owned(),
                SelectionCopyStep::Invalidated(why) => panic!("copy invalidated: {why:?}"),
            }
        }
    }

    // Mounted #7054 exact repro with auto-width .truncate() and rt.copy_text().
    struct Mounted;
    fn mounted_view(_: &Mounted, _: &mut Cx<Mounted>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("root")
            .size(400.0, 200.0)
            .selection_group(true)
            .child(text("Welcome. Read it.").key("l0").font(style).truncate().selectable(true))
            .child(text("").key("l1").font(style).truncate().selectable(true))
            .child(text("An unresolved link").key("l2").font(style).truncate().selectable(true))
    }
    let mut rt = Runtime::new(Mounted, mounted_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("root"));
    rt.frame(0.016);
    let expected = "Welcome. Read it.\n\nAn unresolved link";
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert_eq!(rt.selection().unwrap().text(), expected);
    assert_eq!(rt.copy_text().as_deref(), Some(expected));
    assert_eq!(finish_copy(&rt), expected);

    // Unmounted virtual_rows spanning mounted -> unmounted blank row(s) -> unmounted non-empty -> mounted end,
    // exercising rt.selection(), rt.copy_text(), VirtualSpan incremental copy, and host virtual selection.
    struct VirtApp {
        lines: Vec<&'static str>,
    }
    fn virt_view(s: &VirtApp, _: &mut Cx<VirtApp>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(360.0, 100.0).child(
            col()
                .key("scroll")
                .size(360.0, 100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            s.lines.len(),
                            24.0,
                            |_: &VirtApp, i| format!("r{i:02}").into(),
                            move |s, i| {
                                col().w_full().h(24.0).child(
                                    text(s.lines[i])
                                        .key("t")
                                        .font(style)
                                        .truncate()
                                        .selectable(true),
                                )
                            },
                        ),
                ),
        )
    }
    let lines = vec![
        "L0", "", "L2", "", "", "L5", "L6", "", "L8", "", "", "L11", "L12", "", "L14",
    ];
    let mut vrt = Runtime::new(VirtApp { lines }, virt_view, (360.0, 100.0), Env::new(true, 1.0));
    vrt.frame(0.0);
    vrt.update(|_, tx| tx.select_all_text("rows"));
    vrt.frame(0.016);
    let expected_virt = "L0\n\nL2\n\n\nL5\nL6\n\nL8\n\n\nL11\nL12\n\nL14";
    assert_eq!(vrt.selected_text().as_deref(), Some(expected_virt));
    assert_eq!(vrt.selection().unwrap().text(), expected_virt);
    assert_eq!(vrt.copy_text().as_deref(), Some(expected_virt));
    assert_eq!(finish_copy(&vrt), expected_virt);

    // Host virtual selection (set_virtual_selection + virtual_selection_text + HostVirtual incremental copy).
    let list_path = "root/scroll/rows";
    let anchor = VirtualSelectionEndpoint::new(list_path, "r00", "t", 0);
    let focus = VirtualSelectionEndpoint::new(list_path, "r14", "t", 3);
    assert_eq!(vrt.virtual_selection_text(&anchor, &focus).as_deref(), Some(expected_virt));
    assert!(vrt.set_virtual_selection(anchor, focus));
    vrt.frame(0.016);
    assert_eq!(vrt.selected_text().as_deref(), Some(expected_virt));
    assert_eq!(vrt.selection().unwrap().text(), expected_virt);
    assert_eq!(vrt.copy_text().as_deref(), Some(expected_virt));
    assert_eq!(finish_copy(&vrt), expected_virt);
}

#[test]
fn trim_uncopied_in_and_with_trailing_space_if_stay_on_utf8_char_boundaries() {
    let padded = "\u{202f}café\u{202f}";
    assert_eq!(super::trim_uncopied_in(padded, &[(0, 2), (9, 11)], (0, padded.len())), (3, 8));
    assert_eq!(super::trim_uncopied_in(padded, &[(1, 3), (8, 10)], (0, padded.len())), (3, 8));
    assert_eq!(&padded[3..8], "café");

    assert_eq!(super::trim_uncopied_in("éa", &[(0, 1)], (0, 3)), (2, 3));
    assert_eq!(super::trim_uncopied_in("éa", &[(1, 2)], (0, 3)), (2, 3));
    assert_eq!(super::trim_uncopied_in("café", &[(4, 5)], (0, 5)), (0, 3));
    assert_eq!(super::trim_uncopied_in("café", &[(3, 4)], (0, 5)), (0, 3));
    assert_eq!(super::trim_uncopied_in("é", &[(0, 1)], (0, 2)), (0, 2));
    assert_eq!(super::trim_uncopied_in("é", &[(0, 1)], (0, 1)), (0, 0));
    assert_eq!(super::trim_uncopied_in("éa", &[], (1, 3)), (0, 3));
    assert_eq!(super::trim_uncopied_in("aé", &[], (0, 2)), (0, 1));
    assert_eq!(super::trim_uncopied_in("aé", &[(0, 1)], (3, 1)), (3, 1));
    assert_eq!(super::trim_uncopied_in("éa", &[(1, 1), (2, 1)], (0, 3)), (0, 3));
    assert_eq!(super::trim_uncopied_in("abXcd", &[(1, 2), (0, 1), (3, 4), (4, 5)], (0, 5)), (2, 3));
    assert_eq!(super::trim_uncopied_in("café", &[(4, u32::MAX)], (0, 99)), (0, 3));

    let mut wrapped = crate::el::TextSpec::new("éhelloé".into());
    wrapped.cold.uncopied = vec![(0, 1), (8, 9)];
    assert_eq!(super::copy_slice_aligned(&wrapped, 0, wrapped.content.len()).as_deref(), Some("hello"));
    assert_eq!(super::copy_slice_aligned(&wrapped, 0, 2).as_deref(), Some(""));
    assert_eq!(super::copy_slice_aligned(&wrapped, 2, 7).as_deref(), Some("hello"));
    let mut mid = crate::el::TextSpec::new("aéb".into());
    mid.cold.uncopied = vec![(1, 2)];
    assert_eq!(super::copy_slice_aligned(&mid, 0, mid.content.len()).as_deref(), Some("ab"));
    wrapped.redacted = true;
    assert_eq!(super::copy_slice_aligned(&wrapped, 0, wrapped.content.len()), None);

    let mut srt = crate::Runtime::new(
        (),
        |_: &(), _| {
            crate::col().size(200.0, 40.0).child(
                crate::text("éhelloé")
                    .key("wrapped")
                    .font(crate::TextStyle::new(14.0, 400.0))
                    .selectable(true)
                    .uncopied(0..1)
                    .uncopied(8..9),
            )
        },
        (200.0, 40.0),
        crate::Env::new(true, 1.0),
    );
    srt.frame(0.0);
    srt.update(|_, tx| tx.select_all_text("wrapped"));
    srt.frame(0.016);
    let sel = srt.selection().expect("selection");
    assert!(sel.texts()[0].is_whole());
    assert_eq!(sel.texts()[0].text(), "hello");
    assert_eq!(sel.text(), "hello");

    let sample = "aé🦀";
    let span_sets: [&[(u32, u32)]; 4] = [&[], &[(0, 1), (4, 5)], &[(1, 2), (2, 3)], &[(0, 100)]];
    for spans in span_sets {
        for raw_a in 0..=sample.len() + 2 {
            for raw_b in 0..=sample.len() + 2 {
                let (a, b) = super::trim_uncopied_in(sample, spans, (raw_a, raw_b));
                assert!(
                    sample.is_char_boundary(a) && sample.is_char_boundary(b),
                    "spans={spans:?} raw=({raw_a}, {raw_b}) -> ({a}, {b})"
                );
                if raw_a <= raw_b {
                    assert!(a <= b && sample.get(a..b).is_some());
                }
            }
        }
    }

    let line = "café  —";
    assert_eq!(super::units::with_trailing_space_if(line, (0, 5), true), (0, 7));
    assert_eq!(super::units::with_trailing_space_if(line, (0, 5), false), (0, 5));
    assert_eq!(super::units::with_trailing_space_if(line, (0, 4), true), (0, 4));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 5), true), (4, 5));
    assert_eq!(super::units::with_trailing_space_if(line, (4, 8), true), (4, 8));
    assert_eq!(super::units::with_trailing_space_if(line, (7, 8), true), (7, 8));
    assert_eq!(super::units::with_trailing_space_if(line, (5, 2), true), (5, 2));
    assert_eq!(super::units::with_trailing_space_if(line, (0, 99), true), (0, 99));
    assert_eq!(super::units::with_trailing_space_if(line, (99, 100), true), (99, 100));

    for a in 0..=line.len() + 2 {
        for b in 0..=line.len() + 2 {
            let got = super::units::with_trailing_space_if(line, (a, b), true);
            if !line.is_char_boundary(a) || !line.is_char_boundary(b) || a > b {
                assert_eq!(got, (a, b), "invalid range ({a}, {b}) must be returned unchanged");
            }
        }
    }
}

#[test]
fn select_text_span_restores_backward_and_cross_node_selections() {
    let mut rt = crate::Runtime::new(
        (),
        |_: &(), _| {
            let style = crate::TextStyle::new(14.0, 400.0);
            crate::col()
                .size(320.0, 160.0)
                .child(
                    crate::col()
                        .key("doc")
                        .selection_group(true)
                        .child(crate::text("First paragraph").key("p0").font(style).selectable(true))
                        .child(crate::text("Second paragraph").key("p1").font(style).selectable(true))
                        .child(crate::text("café").key("p2").font(style).selectable(true)),
                )
                .child(crate::text("Outside").key("outside").font(style).selectable(true))
        },
        (320.0, 160.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Backward selection within one text node.
    rt.update(|_, tx| tx.select_text_span("p0", 15, "p0", 6));
    rt.frame(0.016);
    let sel = rt.selection().expect("single-node backward selection");
    assert!(sel.backward());
    assert_eq!(sel.texts().len(), 1);
    assert_eq!(sel.texts()[0].key(), Some("p0"));
    assert_eq!(sel.texts()[0].range(), 6..15);
    assert_eq!(sel.text(), "paragraph");

    // Backward selection across two nodes in the same selection_group.
    rt.update(|_, tx| tx.select_text_span("p1", 6, "p0", 6));
    rt.frame(0.016);
    let sel = rt.selection().expect("cross-node backward selection");
    assert!(sel.backward());
    assert_eq!(sel.texts().len(), 2);
    assert_eq!(sel.texts()[0].key(), Some("p0"));
    assert_eq!(sel.texts()[0].range(), 6..15);
    assert_eq!(sel.texts()[1].key(), Some("p1"));
    assert_eq!(sel.texts()[1].range(), 0..6);
    assert_eq!(sel.text(), "paragraph\nSecond");
    assert_eq!(rt.copy_text().as_deref(), Some("paragraph\nSecond"));

    // Forward selection across two nodes preserves backward() == false.
    rt.update(|_, tx| tx.select_text_span("p0", 6, "p1", 6));
    rt.frame(0.016);
    let sel = rt.selection().expect("cross-node forward selection");
    assert!(!sel.backward());
    assert_eq!(sel.text(), "paragraph\nSecond");

    // Endpoints outside the same selection_group are ignored, keeping the active selection.
    rt.update(|_, tx| tx.select_text_span("p0", 0, "outside", 4));
    rt.frame(0.016);
    assert_eq!(rt.selection().expect("unchanged selection").text(), "paragraph\nSecond");

    // Offsets clamp to UTF-8 character boundaries and text length.
    rt.update(|_, tx| tx.select_text_span("p2", 99, "p2", 4));
    rt.frame(0.016);
    let sel = rt.selection().expect("clamped backward selection");
    assert!(sel.backward());
    assert_eq!(sel.texts()[0].range(), 3..5);
    assert_eq!(sel.text(), "é");
}

#[test]
fn group_point_cache_invalidates_on_opacity_snap_and_bypasses_modal_scope() {
    use super::phase::TextSel;
    use super::virtual_selection::EndRef;

    // `TextSel` remains constructible with struct-update syntax outside `rune-runtime`.
    let sel = TextSel { shift: true, ..Default::default() };
    assert!(sel.shift);

    let mut rt = crate::Runtime::new(
        (),
        |_: &(), _| {
            let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
            crate::col()
                .key("grp")
                .size(200.0, 100.0)
                .gap(8.0)
                .selection_group(true)
                .child(crate::text("top line").key("a").font(style).selectable(true))
                .child(crate::text("bottom line").key("b").font(style).selectable(true))
        },
        (200.0, 100.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let core = rt.core_mut();
    assert!(core.tree.built);
    let g = core.tree.find_slot(|n| n.key.as_deref() == Some("grp")).unwrap();
    let a = core.tree.find_slot(|n| n.key.as_deref() == Some("a")).unwrap();
    let b = core.tree.find_slot(|n| n.key.as_deref() == Some("b")).unwrap();
    let b_id = core.tree.node(b).id;
    let a_box = core.shown_box(a).expect("a visible");
    let b_box = core.shown_box(b).expect("b visible");
    assert!(b_box[1] > a_box[3], "expected gap between a={a_box:?} and b={b_box:?}");
    let (x, y) = ((b_box[0] + b_box[2]) * 0.5, (b_box[1] + b_box[3]) * 0.5);
    let anchor = EndRef::Mounted(a);
    let fresh = |core: &mut crate::runtime::RuntimeCore| {
        core.edit.rest();
        core.group_point(g, anchor, x, y)
    };

    // Warm cache: pointer on bottom line picks `b`.
    let initial = core.group_point(g, anchor, x, y);
    assert_eq!(initial.map(|(j, _)| j), Some(b));

    // Snap opacity to 0.0 and drain via `scene.frame()` without spatial touch or `build()`.
    let touch_before = core.scene.store().touch_seq();
    let any_before = core.scene.store().any_touch_seq();
    core.scene_snap(b_id, rune_motion::prop::OPACITY, 0.0);
    core.scene.frame();
    assert_eq!(core.scene.store().active_len(), 0);
    assert!(!core.scene.has_pending_present());
    assert_eq!(core.scene.store().touch_seq(), touch_before);
    assert_ne!(core.scene.store().any_touch_seq(), any_before);
    let hidden_cached = core.group_point(g, anchor, x, y);
    assert_eq!(hidden_cached, fresh(core));
    assert_eq!(hidden_cached, Some((a, "top line".len())));

    // Restore opacity to 1.0 and drain via `scene.frame()`; cache must see `b` again.
    core.scene_snap(b_id, rune_motion::prop::OPACITY, 1.0);
    core.scene.frame();
    assert!(!core.scene.has_pending_present());
    let restored_cached = core.group_point(g, anchor, x, y);
    assert_eq!(restored_cached, fresh(core));
    assert_eq!(restored_cached.map(|(j, _)| j), Some(b));

    // Installing a `ModalScope` without bumping tree/commit gens must bypass the cache.
    let mut members = vec![false; core.tree.live_len()].into_boxed_slice();
    members[a] = true;
    core.kbd.set_modal_scope(Some(crate::runtime::input::focus::ModalScope {
        layers: Vec::new(),
        members,
        outer_non_menu_blocked: None,
        outer_wheel_blocked: None,
        has_window_modal: false,
        exempt: None,
        exempt_surface_nodes: Vec::new(),
        nodes_gen: core.tree.nodes_gen(),
    }));
    let modal_cached = core.group_point(g, anchor, x, y);
    assert_eq!(modal_cached, fresh(core));
    assert_eq!(modal_cached, Some((a, "top line".len())));

    core.kbd.set_modal_scope(None);
    assert_eq!(core.group_point(g, anchor, x, y).map(|(j, _)| j), Some(b));
}
