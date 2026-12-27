use super::*;

fn numbered(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn sample() -> DiffState {
    let old = numbered(100);
    let new = old.replace("line 50\n", "line fifty\n");
    DiffState::new(vec![FileDiff::from_texts("a.txt", &old, &new)])
}

fn shown(s: &DiffState) -> Vec<String> {
    s.rows
        .iter()
        .map(|&r| match r {
            Row::File(_) => "file".into(),
            Row::Note(_) => "note".into(),
            Row::Gap { gap, .. } => format!("gap{gap}:{}", s.hidden(0, gap as usize).unwrap()),
            Row::Ctx { old, new, .. } => format!("{old}={new}"),
            Row::EditTail { new, .. } => format!("-|{new}"),
            Row::Line { .. } | Row::Pair { .. } => {
                let (o, n) = (s.row_line(r, Side::Old), s.row_line(r, Side::New));
                format!(
                    "{}|{}",
                    o.map_or_else(|| "-".into(), |v| v.to_string()),
                    n.map_or_else(|| "-".into(), |v| v.to_string())
                )
            }
        })
        .collect()
}

#[test]
fn collapsed_ranges_expand_by_twenty_and_all() {
    let mut s = sample();
    assert_eq!(shown(&s)[..3], ["file", "gap0:46", "47|47"]);
    assert_eq!(s.hidden(0, 1), Some(47));
    s.expand(0, 0, Expand::Up);
    assert_eq!(s.hidden(0, 0), Some(26));
    let rows = shown(&s);
    assert_eq!(rows[1..4], ["gap0:26", "27=27", "28=28"]);
    s.expand(0, 1, Expand::Down);
    let rows = shown(&s);
    let after = rows.iter().position(|r| r == "53|53").unwrap();
    assert_eq!(rows[after + 1..after + 3], ["54=54", "55=55"]);
    assert_eq!(rows.last().unwrap(), "gap1:27");
    s.expand(0, 1, Expand::All);
    assert_eq!(s.hidden(0, 1), Some(0));
    assert_eq!(shown(&s).last().unwrap(), "100=100");
    s.expand(0, 0, Expand::All);
    assert_eq!(shown(&s).len(), 1 + 101);
    assert_eq!(s.side_line(0, Side::Old, 10), Some("line 10"));
    assert_eq!(s.side_line(0, Side::New, 50), Some("line fifty"));
}

#[test]
fn split_pairs_changes_and_keeps_keys() {
    let old = "a\nb\nc\nd\n";
    let new = "a\nB\nC\nX\nd\n";
    let mut s = DiffState::new(vec![FileDiff::from_texts("x", old, new)]);
    let unified = shown(&s);
    assert_eq!(unified, ["file", "1|1", "2|-", "3|-", "-|2", "-|3", "-|4", "4|5"]);
    let key_b = s.keys[2];
    s.set_mode(DiffMode::Split);
    assert_eq!(shown(&s), ["file", "1|1", "2|2", "3|3", "-|4", "4|5"]);
    assert_eq!(s.keys[2], key_b);
}

#[test]
fn wrap_setting_applies_to_both_unified_and_split() {
    let f0 = FileDiff::from_texts("short.txt", "abc\n", "abcd\n");
    let f1 = FileDiff::from_texts("wide.txt", &"x".repeat(120), &"y".repeat(140));
    let mut s = DiffState::new(vec![f0, f1]);
    let font = rune::TextStyle { size: 13.0, line_height: 20.0, ..crate::Kit::neutral(true).ty.mono };
    let w0 = s.file_code_width(0, font);
    let w1 = s.file_code_width(1, font);
    assert!(w0 > 0.0 && w1 > w0 * 10.0, "measured file widths track widest line: w0={w0} w1={w1}");
    assert!(!s.wrap() && !s.wraps());

    s.set_mode(DiffMode::Split);
    assert!(!s.wrap() && !s.wraps(), "split mode respects wrap(false)");

    s.set_wrap(true);
    assert!(s.wrap() && s.wraps(), "split mode wraps when wrap(true)");

    s.set_wrap(false);
    assert!(!s.wrap() && !s.wraps(), "toggling wrap back off unwraps split mode");
}

#[test]
fn file_code_width_measures_actual_font_metrics_tabs_cjk_and_tracking() {
    let k = crate::Kit::neutral(true);
    let mono = rune::TextStyle { size: 13.0, line_height: 20.0, ..k.ty.mono };
    let tracked = rune::TextStyle { tracking: 4.0, ..mono };
    let sans = rune::TextStyle { size: 13.0, line_height: 20.0, ..k.ty.ui };

    let ascii = "a line too wide for a split column ".repeat(5) + "!";
    let tabbed = format!("\t\t{}", "x".repeat(40));
    let cjk = "日本語テスト文字列".repeat(12);
    let wide_sans = "W".repeat(80);
    let narrow_sans = "i".repeat(100);

    let files = vec![
        FileDiff::from_texts("ascii.txt", "short\n", &ascii),
        FileDiff::from_texts("tab.txt", "short\n", &tabbed),
        FileDiff::from_texts("cjk.txt", &"a".repeat(60), &cjk),
        FileDiff::from_texts("prop.txt", &narrow_sans, &wide_sans),
        FileDiff::from_texts("same.txt", &ascii, &ascii),
    ];
    let mut s = DiffState::new(files);

    let expected_ascii = rune::text::measure(&ascii, &[], mono, None).0;
    assert_eq!(s.file_code_width(0, mono), expected_ascii, "ASCII width matches Parley");

    let expected_tracked = rune::text::measure(&ascii, &[], tracked, None).0;
    assert_eq!(s.file_code_width(0, tracked), expected_tracked, "tracked font width matches Parley");
    assert!(expected_tracked > expected_ascii + 500.0, "tracking widens measured width");

    let expected_tab = rune::text::measure(&crate::diff::view::expand_tabs(&tabbed), &[], mono, None).0;
    assert_eq!(s.file_code_width(1, mono), expected_tab, "tabbed line matches expanded measure");

    let expected_cjk = rune::text::measure(&cjk, &[], mono, None).0;
    assert_eq!(s.file_code_width(2, mono), expected_cjk, "CJK line beats shorter ASCII upper bound");

    let expected_wide_sans = rune::text::measure(&wide_sans, &[], sans, None).0;
    assert_eq!(s.file_code_width(3, sans), expected_wide_sans, "proportional font picks wider W run over longer i run");

    assert_eq!(s.file_code_width(4, mono), 0.0, "unchanged file with no hunks has zero code width");

    // Replacing files invalidates cached widths.
    s.set_files(vec![FileDiff::from_texts("tiny.txt", "a\n", "ab\n")]);
    assert_eq!(s.file_code_width(0, mono), rune::text::measure("ab", &[], mono, None).0);
}

#[test]
fn line_selection_copies_one_side() {
    let old = "keep\nold one\nold two\nend\n";
    let new = "keep\nnew one\nnew two\nend\n";
    let mut s = DiffState::new(vec![FileDiff::from_texts("x", old, new)]);
    s.press_line(0, LineRef::new(Side::New, 1), false);
    s.release_line();
    s.press_line(0, LineRef::new(Side::New, 4), true);
    s.release_line();
    assert_eq!(s.selected_text().as_deref(), Some("keep\nnew one\nnew two\nend"));
    s.set_selection(Some(LineRange { file: 0, start: LineRef::new(Side::Old, 3), end: LineRef::new(Side::Old, 2) }));
    assert_eq!(s.selected_text().as_deref(), Some("old one\nold two"));
    // Pressing the one selected line clears it, unless the press drags.
    let one = LineRange::line(0, LineRef::new(Side::New, 1));
    s.press_line(0, one.start, false);
    s.release_line();
    s.press_line(0, one.start, false);
    assert_eq!(s.release_line(), None);
    s.press_line(0, one.start, false);
    s.release_line();
    s.press_line(0, one.start, false);
    s.drag_to(0, LineRef::new(Side::New, 2));
    assert_eq!(s.release_line(), Some(LineRange { end: LineRef::new(Side::New, 2), ..one }));
}

#[test]
fn cancelling_a_gutter_drag_restores_the_selection_before_the_press() {
    let mut s = sample();
    for original in [None, Some(LineRange::line(0, LineRef::new(Side::Old, 2)))] {
        s.set_selection(original);
        s.press_line(0, LineRef::new(Side::New, 1), false);
        s.drag_to(0, LineRef::new(Side::New, 3));
        s.cancel_line();
        assert_eq!(s.selection(), original);
        assert!(!s.lines.tracking());
    }
}

#[test]
fn new_files_end_a_gutter_press_so_its_cancel_restores_nothing_from_the_old_ones() {
    let mut s = sample();
    s.set_selection(Some(LineRange::line(0, LineRef::new(Side::Old, 2))));
    s.press_line(0, LineRef::new(Side::New, 1), false);
    s.set_files(vec![FileDiff::from_texts("y", "a\n", "b\n")]);
    s.cancel_line();
    assert_eq!(s.selection(), None, "the old files' range doesn't come back");
    s.drag_to(0, LineRef::new(Side::New, 1));
    assert_eq!(s.selection(), None, "nor does a drag the new files never saw pressed");
}

#[test]
fn copy_follows_the_hovered_side_unless_a_press_holds_the_other() {
    let mut s = sample();
    let a = CompactDiffKey::new(0, DiffKeyKind::Old, 1, 0);
    let b = CompactDiffKey::new(0, DiffKeyKind::New, 2, 0);
    let c = CompactDiffKey::new(0, DiffKeyKind::New, 3, 0);
    s.hover_text(Side::Old, a, true, false);
    assert_eq!(s.copy_side(), Side::Old);
    // A drag that started on the old side enters a new-side cell: the old one stays held.
    s.hover_text(Side::New, b, true, false);
    assert_eq!(s.copy_side(), Side::Old);
    s.hover_text(Side::Old, a, false, false);
    s.hover_text(Side::New, b, false, false);
    // An active text selection keeps the side fixed when hovering the other side.
    assert!(!s.hover_text(Side::New, c, true, true));
    assert_eq!(s.copy_side(), Side::Old);
    assert!(s.press_text(Side::New));
    assert_eq!(s.copy_side(), Side::New);
    assert!(!s.press_text(Side::New));
    s.hover_text(Side::New, c, false, false);
    assert!(s.hover_text(Side::Old, a, true, false));
    assert_eq!(s.copy_side(), Side::Old);
    s.hover_text(Side::Old, a, false, false);
    assert!(s.hover_text(Side::New, c, true, false));
    assert_eq!(s.copy_side(), Side::New);
}

#[test]
fn the_visible_file_follows_rows_at_the_top() {
    // Rows: f0 header 0, lines 1-2; f1 header 3, lines 4-5; f2 header 6, lines 7-8.
    let files = (0..3).map(|i| FileDiff::from_texts(format!("f{i}"), "a\n", "b\n")).collect();
    let mut s = DiffState::new(files);
    assert_eq!(s.rows.len(), 9);
    assert_eq!(s.set_visible_rows(0..6), (Some(0), false));
    assert_eq!(s.sticky(), None);
    // Scrolled past file 0's header: file 0 sticks at the top.
    assert_eq!(s.set_visible_rows(1..7), (None, true));
    assert_eq!((s.visible_file(), s.sticky()), (0, Some(0)));
    // At file 1's header: file 1 is visible, its own header row is at the top.
    assert_eq!(s.set_visible_rows(3..9), (Some(1), true));
    assert_eq!((s.visible_file(), s.sticky()), (1, None));
    // Past file 1's header: file 1 sticks.
    assert_eq!(s.set_visible_rows(4..9), (None, true));
    assert_eq!((s.visible_file(), s.sticky()), (1, Some(1)));
    // A jump into file 2's lines.
    assert_eq!(s.set_visible_rows(7..9), (Some(2), true));
    assert_eq!((s.visible_file(), s.sticky()), (2, Some(2)));
    assert_eq!(s.row_from(7, 25.0), Some(8));
}

#[test]
fn row_from_follows_the_views_line_height() {
    // Every line changes: header row 0, then 60 line rows with no folds between them.
    let old = numbered(30);
    let new: String = (1..=30).map(|i| format!("new {i}\n")).collect();
    let s = DiffState::new(vec![FileDiff::from_texts("a.txt", &old, &new)]);
    assert_eq!(s.rows.len(), 61);
    assert_eq!(s.row_from(1, 200.0), Some(11), "20 pt lines by default");
    s.set_line_height(28.0);
    assert_eq!(s.row_from(1, 280.0), Some(11), "ten 28 pt lines down is ten rows");
    assert_eq!(s.row_from(11, -280.0), Some(1));
    s.set_line_height(0.0);
    assert_eq!(s.row_from(1, 200.0), Some(11), "a zero height falls back to 20 pt");
}

fn render_diff(state: DiffState) -> rune::Runtime<DiffState> {
    fn view(s: &DiffState, _: &mut rune::Cx<DiffState>) -> rune::El {
        let k = crate::Kit::neutral(true);
        rune::col().w_full().h_full().child(crate::diff::DiffView::new(|s: &DiffState| s, |s: &mut DiffState| s).build(s, &k))
    }
    let mut rt = rune::Runtime::new(state, view, (640.0, 480.0), rune::Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        if matches!(&ev.key, rune::Key::Text(t) if t == "g") {
            s.scroll_to_line(0, LineRef::new(Side::Old, u32::MAX), tx);
            s.scroll_to_line(0, LineRef::new(Side::New, 4_294_967_000), tx);
            return true;
        }
        s.key(ev, tx)
    });
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn assert_unique_keys(s: &DiffState) {
    let unique: std::collections::HashSet<String> = s.keys.iter().map(|k| k.to_key_string()).collect();
    assert_eq!(unique.len(), s.keys.len(), "duplicate virtual row keys: {:?}", s.keys);
}

#[test]
fn hostile_u32_max_hunks_highlight_lookup_and_render() {
    let patch = concat!(
        "diff --git a/max.rs b/max.rs\n",
        "--- a/max.rs\n",
        "+++ b/max.rs\n",
        "@@ -4294967169,2 +4294967169,2 @@ fn chunk_edge()\n",
        " let edge = 1;\n",
        "-let old_edge = 2;\n",
        "+let new_edge = 3;\n",
        "@@ -4294967294,3 +4294967294,3 @@ fn crossing()\n",
        " let near = 4;\n",
        "-let prev = 5;\n",
        "+let next = 6;\n",
        " let sat = 7;\n",
        "@@ -4294967295,2 +4294967295,2 @@ fn at_max()\n",
        " let first_max = \"ascii\";\n",
        "-let del_max = 10;\n",
        "+let add_max = \"日本語\";\n",
        " 日本語();\n",
        "@@ -4294967295,0 +4294967295,0 @@\n",
    );
    let files = crate::diff::parse(patch);
    let mut s = DiffState::new(files);
    assert_eq!(s.side_line(0, Side::Old, 4_294_967_169), Some("let edge = 1;"));
    assert_eq!(s.side_line(0, Side::Old, u32::MAX), Some("let prev = 5;"));
    assert_eq!(s.side_line(0, Side::New, u32::MAX), Some("let next = 6;"));
    assert!(!s.highlights(0, Side::New, 4_294_967_169).is_empty());
    assert!(!s.highlights(0, Side::New, u32::MAX).is_empty());
    assert_unique_keys(&s);

    for mode in [DiffMode::Unified, DiffMode::Split] {
        s.set_mode(mode);
        assert_unique_keys(&s);
        let mut rt = render_diff(DiffState::new(s.files().to_vec()));
        rt.state.set_mode(mode);
        rt.frame(1.0 / 60.0);
        let j = rune::KeyEvent { key: rune::Key::Text("j".into()), mods: rune::Mods::default() };
        let k = rune::KeyEvent { key: rune::Key::Text("k".into()), mods: rune::Mods::default() };
        let g = rune::KeyEvent { key: rune::Key::Text("g".into()), mods: rune::Mods::default() };
        rt.key(j.clone());
        rt.key(j);
        rt.key(k);
        rt.key(g);
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn hostile_overlapping_out_of_order_zero_length_and_mismatched_hunks_never_panic() {
    let cases = [
        // Duplicate, partially overlapping, and nested overlapping hunks with UTF-8 collisions.
        concat!(
            "diff --git a/overlap.rs b/overlap.rs\n",
            "--- a/overlap.rs\n",
            "+++ b/overlap.rs\n",
            "@@ -1,4 +1,4 @@\n",
            " let alpha = \"very long ascii line\";\n",
            "-let beta = 2;\n",
            "+let gamma = 3;\n",
            " let delta = 4;\n",
            " let eps = 5;\n",
            "@@ -1,4 +1,4 @@\n",
            " 日本語\n",
            "-removed_dup\n",
            "+added_dup\n",
            " ctx_dup\n",
            " tail_dup\n",
            "@@ -2,2 +2,2 @@\n",
            " nested_a\n",
            " nested_b\n",
        ),
        // Out-of-order hunks.
        concat!(
            "diff --git a/order.rs b/order.rs\n",
            "--- a/order.rs\n",
            "+++ b/order.rs\n",
            "@@ -200,2 +200,2 @@\n",
            " line_200\n",
            "-old_201\n",
            "+new_201\n",
            "@@ -5,2 +5,2 @@\n",
            " line_5\n",
            "-old_6\n",
            "+new_6\n",
            "@@ -10000,2 +10000,2 @@\n",
            " line_10000\n",
            "-old_10001\n",
            "+new_10001\n",
            "@@ -1,2 +1,2 @@\n",
            " line_1\n",
            "-old_2\n",
            "+new_2\n",
        ),
        // Zero-length hunks alone (no rows under file header) and at large offsets.
        concat!(
            "diff --git a/zero.rs b/zero.rs\n",
            "--- a/zero.rs\n",
            "+++ b/zero.rs\n",
            "@@ -0,0 +0,0 @@\n",
        ),
        concat!(
            "diff --git a/zero_mid.rs b/zero_mid.rs\n",
            "--- a/zero_mid.rs\n",
            "+++ b/zero_mid.rs\n",
            "@@ -50,0 +50,0 @@\n",
            "@@ -4294967295,0 +4294967295,0 @@\n",
        ),
        // Counts disagreeing with following lines (too large, too small, zero on one side, empty body).
        concat!(
            "diff --git a/counts.rs b/counts.rs\n",
            "--- a/counts.rs\n",
            "+++ b/counts.rs\n",
            "@@ -1,999999 +1,999999 @@\n",
            "-only_old\n",
            "+only_new\n",
            "@@ -10,5 +10,5 @@\n",
            "@@ -20,1 +20,1 @@\n",
            "-a\n",
            "-extra_a\n",
            "+b\n",
            "+extra_b\n",
            "@@ -30,0 +30,2 @@\n",
            "-wrong_side\n",
            "+right_side\n",
        ),
        // Hunk past the end of a file.
        concat!(
            "diff --git a/past_eof.rs b/past_eof.rs\n",
            "--- a/past_eof.rs\n",
            "+++ b/past_eof.rs\n",
            "@@ -1000000,2 +1000000,2 @@\n",
            " let far = 1;\n",
            "-let gone = 2;\n",
            "+let here = 3;\n",
        ),
    ];

    for patch in cases {
        for mode in [DiffMode::Unified, DiffMode::Split] {
            let mut s = DiffState::new(crate::diff::parse(patch));
            s.set_mode(mode);
            assert_unique_keys(&s);
            let mut rt = render_diff(s);
            let j = rune::KeyEvent { key: rune::Key::Text("j".into()), mods: rune::Mods::default() };
            let k = rune::KeyEvent { key: rune::Key::Text("k".into()), mods: rune::Mods::default() };
            rt.key(j);
            rt.key(k);
            rt.frame(1.0 / 60.0);
        }
    }

    // Out-of-order hunks: side_line finds lines in earlier-numbered later hunks, and digits covers the max line.
    let ordered_state = DiffState::new(crate::diff::parse(cases[1]));
    assert_eq!(ordered_state.side_line(0, Side::Old, 5), Some("line_5"));
    assert_eq!(ordered_state.side_line(0, Side::New, 2), Some("new_2"));
    assert_eq!(ordered_state.side_line(0, Side::Old, 10000), Some("line_10000"));
    assert!(ordered_state.digits(0) >= 5, "digits {} should fit 10001", ordered_state.digits(0));

    // Hunk past EOF on an expandable file (with whole texts): expanding stays bounded to the real file length.
    let mut past = FileDiff::from_texts("short.rs", "let a = 1;\nlet b = 2;\n", "let a = 1;\nlet b = 2;\n");
    let mut extra = crate::diff::parse("--- a/short.rs\n+++ b/short.rs\n@@ -4294967295,2 +4294967295,2 @@\n-old\n+new\n");
    past.hunks.extend(extra.pop().unwrap().hunks);
    let mut st = DiffState::new(vec![past]);
    assert_eq!(st.hidden(0, 0), Some(2));
    st.expand(0, 0, Expand::All);
    assert_unique_keys(&st);
    let _ = render_diff(st);

    // Manually mismatched hunk counts vs lines never panic.
    let mut bad = crate::diff::parse("--- a/m.rs\n+++ b/m.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n");
    bad[0].hunks[0].old_count = u32::MAX;
    bad[0].hunks[0].new_count = 0;
    let st = DiffState::new(bad);
    let _ = st.side_line(0, Side::Old, 1);
    let _ = st.side_line(0, Side::Old, u32::MAX);
    let _ = st.side_line(0, Side::New, 1);
    let _ = st.highlights(0, Side::Old, 1);
    let _ = st.highlights(0, Side::Old, u32::MAX);
    assert_unique_keys(&st);
    let _ = render_diff(st);
}

fn plain_highlighter() -> crate::syntax::Highlighter {
    crate::syntax::Highlighter::new(|_, _| Vec::new())
}

fn touch_chunk(s: &DiffState, c: u32) {
    let _ = s.highlights(0, Side::New, c * layout::CHUNK + 1);
}

#[test]
fn chunk_cache_drops_only_the_oldest_past_its_entry_bound() {
    let mut s = sample();
    s.set_highlighter(plain_highlighter());
    for c in 0..600 {
        touch_chunk(&s, c);
    }
    let cache = s.chunks.borrow();
    assert_eq!(cache.len(), 512, "a full cache drops one chunk per new one, not all of them");
    assert!(cache.contains(&(0, Side::New, 599)));
    assert!(cache.contains(&(0, Side::New, 88)));
    assert!(!cache.contains(&(0, Side::New, 87)));
}

#[test]
fn chunk_cache_drops_the_oldest_past_its_byte_bound_but_keeps_the_newest() {
    let mut s = sample();
    s.set_highlighter(plain_highlighter());
    touch_chunk(&s, 0);
    let one = s.chunks.borrow().bytes();
    assert!(one > 0);
    s.chunks = RefCell::new(ChunkCache::with_limits(512, one * 3));
    for c in 0..10 {
        touch_chunk(&s, c);
    }
    assert_eq!(s.chunks.borrow().len(), 3);
    assert!(s.chunks.borrow().bytes() <= one * 3);
    assert!(s.chunks.borrow().contains(&(0, Side::New, 9)));
    s.chunks = RefCell::new(ChunkCache::with_limits(512, 1));
    touch_chunk(&s, 0);
    touch_chunk(&s, 1);
    assert_eq!(s.chunks.borrow().len(), 1, "the newest chunk stays even alone over the bound");
    assert!(s.chunks.borrow().contains(&(0, Side::New, 1)));
}

#[test]
fn chunk_cache_hits_reuse_the_chunk_and_new_files_or_highlighters_clear_it() {
    let mut s = sample();
    s.set_highlighter(plain_highlighter());
    touch_chunk(&s, 0);
    let first = s.chunks.borrow().get(&(0, Side::New, 0)).unwrap();
    touch_chunk(&s, 0);
    assert!(std::rc::Rc::ptr_eq(&first, &s.chunks.borrow().get(&(0, Side::New, 0)).unwrap()));
    assert_eq!(s.chunks.borrow().len(), 1);
    s.set_highlighter(plain_highlighter());
    assert_eq!(s.chunks.borrow().len(), 0);
    touch_chunk(&s, 0);
    s.set_files(vec![FileDiff::from_texts("b.txt", "a\n", "b\n")]);
    assert_eq!((s.chunks.borrow().len(), s.chunks.borrow().bytes()), (0, 0));
}

#[test]
fn hostile_and_fuzzed_patches_never_panic_or_blow_up() {
    let check_state = |state: &mut DiffState| {
        for mode in [DiffMode::Unified, DiffMode::Split] {
            state.set_mode(mode);
            assert_unique_keys(state);
            for &r in &state.rows {
                let f = r.file();
                for side in [Side::Old, Side::New] {
                    if let Some(n) = state.row_line(r, side) {
                        let _ = state.side_line(f, side, n);
                        let _ = state.highlights(f, side, n);
                    }
                }
            }
        }
    };
    let cases = [
        "",
        "diff --git\n--- \n+++ \n@@ -4294967295,4294967295 +4294967295,4294967295 @@\n-a\n+b\n\\ No newline",
        "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -4294967295,2 +4294967295,2 @@\n let a = 1;\n-let b = 2;\n+let c = 3;\n let d = 4;\n",
        "diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1,2 +1,2 @@\n let a = 1;\n-old\n+new\n@@ -1,2 +1,2 @@\n let a = 1;\n-old2\n+new2\n",
        "diff --git \"a/unclosed b/unclosed\n--- \"a/\\777\\x\n+++ b/\n@@ -0,0 +0,0 @@\n",
        "diff --git 🚀 a/x 🚀 b/y\n@@ -1,999999 +1,999999 @@\n+truncated",
        "--- a/f\n+++ b/f\n@@ -10,2 +10,2 @@\n ctx\n-old\n+new\n@@ -2,1 +2,1 @@\n-out_of_order\n+ok\n",
    ];
    for patch in cases {
        let mut state = DiffState::new(crate::diff::parse(patch));
        check_state(&mut state);
    }

    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed as usize) % n
    };
    let fragments = [
        "diff --git a/f.rs b/f.rs\n",
        "diff --git \"a/sp ace\\303\\251\" \"b/sp ace\\n\"\n",
        "--- a/f.rs\n",
        "+++ b/f.rs\n",
        "--- /dev/null\n",
        "+++ /dev/null\n",
        "@@ -1,3 +1,3 @@ fn f()\n",
        "@@ -0,0 +1,5 @@\n",
        "@@ -4294967295,10 +0,4294967295 @@\n",
        "@@ malformed @@\n",
        " context line\n",
        "-removed line\n",
        "+added line\n",
        "\\ No newline at end of file\n",
        "rename from \"a/\\123\"\n",
        "similarity index 999%\n",
        "Binary files a/x and b/x differ\n",
        "\r\n",
    ];
    for _ in 0..300 {
        let len = 1 + next(24);
        let patch: String = (0..len).map(|_| fragments[next(fragments.len())]).collect();
        let mut state = DiffState::new(crate::diff::parse(&patch));
        check_state(&mut state);
        for f in 0..state.files().len() {
            let _ = state.side_line(f, Side::Old, 1);
            let _ = state.side_line(f, Side::New, 1);
            let _ = state.side_line(f, Side::Old, u32::MAX);
            let _ = state.side_line(f, Side::New, u32::MAX);
        }
    }
}

#[test]
fn languages_come_from_the_extension() {
    let f = |p: &str| crate::syntax::lang_for_path(FileDiff::from_texts(p, "", "x").path());
    assert_eq!(f("src/lib.rs"), Some("rust"));
    assert_eq!(f("web/App.tsx"), Some("tsx"));
    assert_eq!(f(".gitignore"), None);
    assert_eq!(f("Makefile"), Some("makefile"));
}

#[test]
fn compact_diff_key_size_and_exact_string_parity() {
    assert_eq!(std::mem::size_of::<CompactDiffKey>(), 16);

    let cases = [
        (CompactDiffKey::new(0, DiffKeyKind::File, 0, 0), "df0"),
        (CompactDiffKey::new(3, DiffKeyKind::Note, 0, 0), "df3.note"),
        (CompactDiffKey::new(1, DiffKeyKind::Gap, 4, 0), "df1.g4"),
        (CompactDiffKey::new(2, DiffKeyKind::Context, 42, 0), "df2.c42"),
        (CompactDiffKey::new(2, DiffKeyKind::Old, 17, 0), "df2.o17"),
        (CompactDiffKey::new(2, DiffKeyKind::New, 19, 0), "df2.n19"),
        (CompactDiffKey::edit(7), "df7.edit"),
        (CompactDiffKey::new(0, DiffKeyKind::Context, 5, 1), "df0.c5#1"),
        (CompactDiffKey::new(0, DiffKeyKind::Old, 5, 2), "df0.o5#2"),
        (CompactDiffKey::new(9, DiffKeyKind::New, 100, 123), "df9.n100#123"),
    ];
    for (key, expected) in cases {
        assert_eq!(key.format_buf().as_str(), expected);
        assert_eq!(key.to_key_string(), expected);
        assert_eq!(format!("{key}"), expected);
    }
    assert_eq!(edit::edit_row_key(7), "df7.edit");
    // Lossless full u32 dup parity across and past the 28-bit boundary (268435455 vs 268435456).
    let dup_lo = CompactDiffKey::new(0, DiffKeyKind::Context, 1, 268_435_455);
    let dup_hi = CompactDiffKey::new(0, DiffKeyKind::Context, 1, 268_435_456);
    assert_ne!(dup_lo, dup_hi);
    assert_eq!(dup_lo.to_key_string(), "df0.c1#268435455");
    assert_eq!(dup_hi.to_key_string(), "df0.c1#268435456");
    let max_key = CompactDiffKey::new(u32::MAX, DiffKeyKind::New, u32::MAX, u32::MAX);
    assert_eq!(max_key.to_key_string(), format!("df{}.n{}#{}", u32::MAX, u32::MAX, u32::MAX));

    // End-to-end parity across duplicate hunks, binary note, gaps, context/old/new, and edit row.
    let dup_patch = concat!(
        "diff --git a/dup.rs b/dup.rs\n",
        "--- a/dup.rs\n",
        "+++ b/dup.rs\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old\n",
        "+new\n",
        "@@ -1,2 +1,2 @@\n",
        " let a = 1;\n",
        "-old2\n",
        "+new2\n",
        "diff --git a/bin.dat b/bin.dat\n",
        "Binary files a/bin.dat and b/bin.dat differ\n",
    );
    let mut files = crate::diff::parse(dup_patch);
    let old_c = numbered(40);
    let new_c = old_c.replace("line 20\n", "line twenty\n");
    files.push(FileDiff::from_texts("c.rs", &old_c, &new_c));

    let mut s = DiffState::new(files);
    let rendered: Vec<String> = s.keys.iter().map(|k| k.to_key_string()).collect();
    assert_eq!(
        &rendered[..10],
        &[
            "df0",
            "df0.c1",
            "df0.o2",
            "df0.n2",
            "df0.c1#1",
            "df0.o2#1",
            "df0.n2#1",
            "df1",
            "df1.note",
            "df2",
        ],
    );
    assert!(rendered.contains(&"df2.g0".to_owned()));
    assert!(rendered.contains(&"df2.c17".to_owned()));
    assert!(rendered.contains(&"df2.o20".to_owned()));
    assert!(rendered.contains(&"df2.n20".to_owned()));
    assert!(rendered.contains(&"df2.g1".to_owned()));
    assert_unique_keys(&s);

    assert!(s.start_edit(2, 20, crate::diff::DiffOptions::new()));
    let edit_row = s.row_of_line(2, Side::New, 20).expect("edited line row");
    assert_eq!(s.keys[edit_row].format_buf().as_str(), "df2.edit");
}

#[test]
fn chunk_cache_trim_to_visible_and_rest_shrinks_backing_storage() {
    let old = numbered(1_000);
    let new = old.replace("line 500\n", "line five-hundred\n");
    let mut s = DiffState::new(vec![FileDiff::from_texts("big.rs", &old, &new)]);
    s.set_gaps_expanded(true);
    s.set_highlighter(plain_highlighter());

    for c in 0..128 {
        touch_chunk(&s, c);
    }
    let _ = s.highlights(0, Side::Old, 500);
    let (map_cap_before, order_cap_before) = s.chunks.borrow().capacities();
    assert!(s.chunks.borrow().len() >= 128);
    assert!(map_cap_before >= 128 && order_cap_before >= 128);

    // Line 500 sits in chunk 3 ((500 - 1) / 128 == 3); keep visible chunks plus ±1 chunk overscan.
    let r500 = s.row_of_line(0, Side::New, 500).expect("row for line 500");
    s.set_visible_rows(r500.saturating_sub(2)..(r500 + 3).min(s.row_count()));
    s.trim_chunks_to_visible();

    {
        let cache = s.chunks.borrow();
        assert_eq!(cache.len(), 4, "visible old/new chunks plus ±1 chunk overscan remain");
        assert!(cache.contains(&(0, Side::New, 2)));
        assert!(cache.contains(&(0, Side::New, 3)));
        assert!(cache.contains(&(0, Side::New, 4)));
        assert!(cache.contains(&(0, Side::Old, 3)));
        assert!(!cache.contains(&(0, Side::New, 1)));
        assert!(!cache.contains(&(0, Side::New, 5)));
        assert!(!cache.contains(&(0, Side::New, 0)));
        assert!(!cache.contains(&(0, Side::New, 100)));
        let (map_cap_after, order_cap_after) = cache.capacities();
        assert!(
            map_cap_after < map_cap_before && order_cap_after < order_cap_before,
            "trim_chunks_to_visible must shrink sparse capacities: before=({map_cap_before}, {order_cap_before}), after=({map_cap_after}, {order_cap_after})"
        );
    }

    // rest() drops all cached chunks and shrinks both backing containers to 0.
    s.rest();
    assert_eq!((s.chunks.borrow().len(), s.chunks.borrow().bytes()), (0, 0));
    assert_eq!(s.chunks.borrow().capacities(), (0, 0));

    // Empty visible_rows (e.g. whole mode or before first viewport report) must not evict chunks.
    for c in 0..32 {
        touch_chunk(&s, c);
    }
    s.set_visible_rows(0..0);
    s.trim_chunks_to_visible();
    assert_eq!(s.chunks.borrow().len(), 32);
}

#[test]
fn packed_chunk_run_layout_round_trip_exact_bytes_and_cache_budget() {
    use crate::syntax::{Highlighter, Paint, Syntax};

    assert_eq!(std::mem::size_of::<chunks::PackedChunkRun>(), 12);
    assert_eq!(chunks::MAX_BYTES, 3 << 19, "default chunk cache byte budget is 1.5 MiB");

    let custom_a = rune::Color { r: 0.91, g: 0.27, b: 0.43, a: 1.0 };
    let custom_b = rune::Color { r: 0.12, g: 0.68, b: 0.85, a: 0.75 };
    let all_kinds = [
        Syntax::Keyword,
        Syntax::String,
        Syntax::Number,
        Syntax::Comment,
        Syntax::Type,
        Syntax::Function,
        Syntax::Property,
        Syntax::Punctuation,
        Syntax::Inserted,
        Syntax::Deleted,
        Syntax::Parameter,
        Syntax::Heading,
        Syntax::Link,
        Syntax::Operator,
        Syntax::Regex,
        Syntax::Attribute,
        Syntax::Variable,
    ];
    assert_eq!(all_kinds.len(), Syntax::COUNT);

    // Line 1 covers all 17 Paint::Kind variants; line 2 exercises custom Paint::Color runs with a
    // repeated colour to verify side-table deduplication and exact byte accounting.
    let line1: String = (0..Syntax::COUNT).map(|i| (b'a' + i as u8) as char).collect();
    let line1_len = line1.len();
    let line2 = "alpha beta gamma";
    let text = format!("{line1}\n{line2}\n");
    let mut s = DiffState::new(vec![FileDiff::from_texts("custom.rs", &text, &text)]);
    s.set_highlighter(Highlighter::new(move |_, src| {
        let mut out = Vec::new();
        for (i, &k) in all_kinds.iter().enumerate() {
            if i < src.len() {
                out.push((i..i + 1, Paint::Kind(k)));
            }
        }
        let off = line1_len + 1;
        if off + 16 <= src.len() {
            out.push((off..off + 5, Paint::Color(custom_a)));
            out.push((off + 6..off + 10, Paint::Color(custom_b)));
            out.push((off + 11..off + 16, Paint::Color(custom_a)));
        }
        out
    }));

    let got1 = s.highlights(0, Side::New, 1);
    let expected1: Vec<_> = all_kinds.iter().enumerate().map(|(i, &k)| (i..i + 1, Paint::Kind(k))).collect();
    assert_eq!(got1, expected1, "every Syntax variant round-trips losslessly through PackedChunkRun");

    let got2 = s.highlights(0, Side::New, 2);
    assert_eq!(
        got2,
        vec![(0..5, Paint::Color(custom_a)), (6..10, Paint::Color(custom_b)), (11..16, Paint::Color(custom_a))],
        "custom Paint::Color runs round-trip losslessly"
    );

    let chunk = s.chunks.borrow().get(&(0, Side::New, 0)).expect("custom chunk cached");
    let (starts_len, runs_len, custom_len) = chunk.counts();
    assert_eq!(starts_len, layout::CHUNK as usize + 1);
    assert_eq!(runs_len, Syntax::COUNT + 3);
    assert_eq!(custom_len, 2, "repeated custom colours deduplicate in the side table");
    let expected_bytes = std::mem::size_of::<chunks::Chunk>() + starts_len * 4 + runs_len * 12 + custom_len * 16;
    assert_eq!(chunk.bytes(), expected_bytes);
    assert_eq!(s.chunks.borrow().bytes(), expected_bytes);

    // Eviction under a tight byte budget drops oldest packed chunks and retains newest.
    s.chunks = RefCell::new(ChunkCache::with_limits(512, expected_bytes * 2));
    for c in 0..5 {
        touch_chunk(&s, c);
    }
    let cache = s.chunks.borrow();
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.bytes(), expected_bytes * 2);
    assert!(cache.contains(&(0, Side::New, 4)));
    assert!(cache.contains(&(0, Side::New, 3)));
    assert!(!cache.contains(&(0, Side::New, 0)));
    assert!(!cache.contains(&(0, Side::New, 2)));
}

#[cfg(feature = "syntax")]
#[test]
fn builtin_diff_chunk_bypasses_syntax_cache_and_matches_builtin_tokens() {
    let line1_text = "pub fn add(a: usize, b: usize) -> usize {";
    let line2_text = "    let sum = a + b; // sum";
    let code = format!("{line1_text}\n{line2_text}\n    sum\n}}\n");
    let s = DiffState::new(vec![FileDiff::from_texts("lib.rs", &code, &code)]);
    let before = crate::syntax::cache_stats();

    let line1 = s.highlights(0, Side::New, 1);
    let line2 = s.highlights(0, Side::New, 2);
    assert!(!line1.is_empty(), "builtin diff chunk must highlight Rust code");
    assert!(!line2.is_empty(), "builtin diff chunk must highlight second line");
    assert_eq!(crate::syntax::cache_stats(), before, "builtin 128-line diff chunks must not pollute syntax::CACHE");

    // Token-for-token parity against `Highlighter::builtin()` over the same 128-line chunk text.
    let mut chunk_text = String::new();
    for i in 1..=layout::CHUNK {
        chunk_text.push_str(s.side_line(0, Side::New, i).unwrap_or(""));
        chunk_text.push('\n');
    }
    let reference = crate::syntax::Highlighter::builtin().highlight(Some("rust"), &chunk_text);
    let slice_line = |start: usize, end: usize| -> Vec<_> {
        reference
            .iter()
            .filter_map(|(r, p)| {
                let a = r.start.max(start);
                let b = r.end.min(end);
                (a < b).then(|| (a - start..b - start, *p))
            })
            .collect()
    };
    assert_eq!(line1, slice_line(0, line1_text.len()));
    let line2_start = line1_text.len() + 1;
    assert_eq!(line2, slice_line(line2_start, line2_start + line2_text.len()));

    // Builtin chunks allocate zero custom colour entries and report exact packed byte size.
    let chunk = s.chunks.borrow().get(&(0, Side::New, 0)).expect("chunk 0 cached");
    let (starts_len, runs_len, custom_len) = chunk.counts();
    assert_eq!(starts_len, layout::CHUNK as usize + 1);
    assert!(runs_len > 0);
    assert_eq!(custom_len, 0, "builtin Paint::Kind chunks must not allocate custom_colors");
    assert_eq!(chunk.bytes(), std::mem::size_of::<chunks::Chunk>() + starts_len * 4 + runs_len * 12);
}

#[test]
fn packed_chunk_deduplicates_over_32_custom_colors_and_slices_multiline_tokens() {
    use crate::syntax::{Highlighter, Paint, Syntax};

    // 48 distinct custom colours repeated across lines 1 and 2 (past the 32-entry linear limit).
    let palette: Vec<rune::Color> =
        (0..48).map(|i| rune::Color { r: i as f32 / 48.0, g: 0.5, b: 0.25, a: 1.0 }).collect();
    let palette_for_hl = palette.clone();
    let line1 = "a".repeat(48);
    let line2 = "b".repeat(48);
    let text = format!("{line1}\n{line2}\n/* alpha\n\nbeta */\n");
    let ml_start = line1.len() + 1 + line2.len() + 1;
    let ml_end = ml_start + "/* alpha\n\nbeta */".len();

    let mut s = DiffState::new(vec![FileDiff::from_texts("many.rs", &text, &text)]);
    s.set_highlighter(Highlighter::new(move |_, src| {
        let mut out = Vec::with_capacity(97);
        for (i, &c) in palette_for_hl.iter().enumerate() {
            if i < src.len() {
                out.push((i..i + 1, Paint::Color(c)));
            }
        }
        let off2 = 49;
        for (i, &c) in palette_for_hl.iter().enumerate() {
            if off2 + i < src.len() {
                out.push((off2 + i..off2 + i + 1, Paint::Color(c)));
            }
        }
        if ml_end <= src.len() {
            out.push((ml_start..ml_end, Paint::Kind(Syntax::Comment)));
        }
        out
    }));

    let expected_colors: Vec<_> = palette.iter().enumerate().map(|(i, &c)| (i..i + 1, Paint::Color(c))).collect();
    assert_eq!(s.highlights(0, Side::New, 1), expected_colors);
    assert_eq!(s.highlights(0, Side::New, 2), expected_colors);
    // Multi-line block-comment token spanning an empty middle line (lines 3, 4, 5).
    assert_eq!(s.highlights(0, Side::New, 3), vec![(0..8, Paint::Kind(Syntax::Comment))]);
    assert_eq!(s.highlights(0, Side::New, 4), Vec::new());
    assert_eq!(s.highlights(0, Side::New, 5), vec![(0..7, Paint::Kind(Syntax::Comment))]);

    let chunk = s.chunks.borrow().get(&(0, Side::New, 0)).expect("chunk 0 cached");
    let (starts_len, runs_len, custom_len) = chunk.counts();
    assert_eq!(starts_len, layout::CHUNK as usize + 1);
    assert_eq!(runs_len, 97);
    assert_eq!(custom_len, 48, "all 48 distinct colours must deduplicate cleanly past the 32-entry threshold");
    assert_eq!(
        chunk.bytes(),
        std::mem::size_of::<chunks::Chunk>() + starts_len * 4 + runs_len * 12 + custom_len * 16,
    );
}

#[cfg(feature = "syntax")]
#[test]
fn builtin_diff_chunk_handles_multiline_block_comment_without_cache_pollution() {
    use crate::syntax::{Highlighter, Paint, Syntax};

    let code = "/* alpha\n\nbeta */\nlet x = 1;\n";
    let s = DiffState::new(vec![FileDiff::from_texts("comment.rs", code, code)]);
    let before = crate::syntax::cache_stats();

    let l1 = s.highlights(0, Side::New, 1);
    let l2 = s.highlights(0, Side::New, 2);
    let l3 = s.highlights(0, Side::New, 3);
    let l4 = s.highlights(0, Side::New, 4);
    assert_eq!(crate::syntax::cache_stats(), before, "builtin multi-line diff chunks must not pollute syntax::CACHE");

    assert!(!l1.is_empty() && l1.iter().all(|(_, p)| *p == Paint::Kind(Syntax::Comment)));
    assert!(l2.is_empty(), "empty line inside multi-line block comment yields no spans");
    assert!(!l3.is_empty() && l3.iter().all(|(_, p)| *p == Paint::Kind(Syntax::Comment)));
    assert!(!l4.is_empty());

    let mut chunk_text = String::new();
    for i in 1..=layout::CHUNK {
        chunk_text.push_str(s.side_line(0, Side::New, i).unwrap_or(""));
        chunk_text.push('\n');
    }
    let reference = Highlighter::builtin().highlight(Some("rust"), &chunk_text);
    let slice_line = |start: usize, end: usize| -> Vec<_> {
        reference
            .iter()
            .filter_map(|(r, p)| {
                let a = r.start.max(start);
                let b = r.end.min(end);
                (a < b).then(|| (a - start..b - start, *p))
            })
            .collect()
    };
    assert_eq!(l1, slice_line(0, 8));
    assert_eq!(l3, slice_line(10, 17));
    assert_eq!(l4, slice_line(18, 28));
}
