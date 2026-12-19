//! Parity tests for accessibility text-run capacity pre-sizing, scratch cluster reuse,
//! owned `LocalLines` moves, `LineCache` hits, and long-field fallback (`#7499`).

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
use rune_a11y::{Node as AkNode, NodeId as AkId, Role, TextDirection, TextPosition, TextSelection};

use super::RUN_MAX_BYTES;
use super::runs;
use super::super::tree::{LINE_CLASS, LINES_BOX_CLASS};
use crate::{Cx, El, Env, Ime, InlineImage, Pixels, Runtime, TextEdit, col, text, text_input};

fn run_nodes_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> (AkId, &'a AkNode, Vec<(AkId, &'a AkNode)>) {
    let (id, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"));
    let runs = node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(nid, _)| nid == cid).map(|(nid, n)| (*nid, n)))
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    (id, node, runs)
}

fn assert_runs_parity(tree: &rune_a11y::TreeUpdate, key: &str, expected_value: &str, expected_runs: &str) {
    let (_, node, runs) = run_nodes_for(tree, key);
    assert_eq!(node.value(), Some(expected_value), "node value for {key}");
    assert!(!runs.is_empty(), "expected TextRun children for {key}");

    let mut joined = String::with_capacity(expected_runs.len());
    for (idx, &(_, run)) in runs.iter().enumerate() {
        let val = run.value().expect("TextRun value");
        joined.push_str(val);
        let lengths = run.character_lengths();
        let positions = run.character_positions().expect("character_positions");
        let widths = run.character_widths().expect("character_widths");
        let word_starts = run.word_starts();
        assert!(lengths.len() <= 255, "run {idx} exceeded 255 chars: {}", lengths.len());
        assert_eq!(positions.len(), lengths.len(), "positions.len() on run {idx}");
        assert_eq!(widths.len(), lengths.len(), "widths.len() on run {idx}");
        assert!(positions.iter().all(|p| p.is_finite()), "non-finite position on run {idx}");
        assert!(widths.iter().all(|w| w.is_finite() && *w >= 0.0), "invalid width on run {idx}");
        let mut acc = 0usize;
        for &len in lengths {
            acc += usize::from(len);
            assert!(val.is_char_boundary(acc), "non-boundary {acc} in run {idx}");
        }
        assert_eq!(acc, val.len(), "character_lengths sum mismatch on run {idx}");
        for pair in word_starts.windows(2) {
            assert!(pair[0] < pair[1], "word_starts not ascending on run {idx}: {word_starts:?}");
        }
        for &ws in word_starts {
            assert!((ws as usize) < lengths.len(), "word_start {ws} out of bounds on run {idx}");
        }
        if idx == 0 {
            assert!(!word_starts.contains(&0), "first run must not start with word_start 0");
        }
        if let Some(prev) = run.previous_on_line() {
            assert!(idx > 0 && prev == runs[idx - 1].0, "bad previous_on_line on run {idx}");
            assert_eq!(runs[idx - 1].1.next_on_line(), Some(runs[idx].0), "asymmetric next_on_line");
        }
        if let Some(next) = run.next_on_line() {
            assert!(idx + 1 < runs.len() && next == runs[idx + 1].0, "bad next_on_line on run {idx}");
            assert_eq!(runs[idx + 1].1.previous_on_line(), Some(runs[idx].0), "asymmetric previous_on_line");
        }
    }
    assert_eq!(joined, expected_runs, "concatenated TextRuns mismatch for {key}");
}

fn assert_byte_roundtrip<S: 'static>(rt: &Runtime<S>, key: &str) {
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect("tree node");
    let (content, lines) = rt.core().a11y_lines(i).expect("a11y_lines");
    for (k, l) in lines.iter().enumerate() {
        for c in 0..l.lengths.len() {
            let b = runs::byte_at(&lines, k, c).expect("byte_at");
            assert!(content.is_char_boundary(b), "byte_at({k}, {c})={b} not char boundary");
            let (pk, pc) = runs::position(&lines, b).expect("position");
            let first_c = l.raw_offsets.as_ref().map_or(c, |m| m.partition_point(|&x| x < b));
            assert_eq!((pk, pc), (k, first_c), "round-trip mismatch at ({k}, {c})");
        }
    }
    let last = lines.len() - 1;
    assert_eq!(runs::byte_at(&lines, last, lines[last].lengths.len()), Some(content.len()));
    assert_eq!(runs::position(&lines, content.len()), Some((last, lines[last].lengths.len())));
}

fn assert_selection_matches_byte<S: 'static>(rt: &Runtime<S>, tree: &rune_a11y::TreeUpdate, key: &str, byte: usize) {
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect("tree node");
    let (_, lines) = rt.core().a11y_lines(i).expect("a11y_lines");
    let (k, c) = runs::position(&lines, byte).expect("position for selection byte");
    let (_, node, runs) = run_nodes_for(tree, key);
    let expected = TextPosition { node: runs[k].0, character_index: c };
    assert_eq!(
        node.text_selection(),
        Some(&TextSelection { anchor: expected, focus: expected }),
        "text_selection mismatch for byte {byte}"
    );
}

#[test]
fn multiline_60kib_typing_and_ime_preedit_commit_preserve_runs_and_selection() {
    struct App {
        edit: TextEdit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(360.0, 240.0).child(
            text_input(&s.edit, crate::tok::type_::BODY)
                .key("note")
                .label("Note")
                .w(320.0)
                .on_edit(|s: &mut App| &mut s.edit),
        )
    }

    // ~60 KiB (< RUN_MAX_BYTES) with a non-Latin-1 char (U+0101, covered by bundled Inter) so
    // every paragraph shapes eagerly into TextRuns instead of deferring via Latin-1 (#9600).
    let line = "café\u{0101} note line alpha beta gamma delta epsilon zeta eta theta iota kappa\n";
    let body = line.repeat(840);
    assert!(body.len() >= 60_000 && body.len() < RUN_MAX_BYTES, "len={}", body.len());

    let mid = line.len() * 420 + "café\u{0101} ".len();
    let mut edit = TextEdit::new(body);
    edit.focused = true;
    edit.set_caret(mid);

    let mut rt = Runtime::new(App { edit }, view, (360.0, 240.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let note_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("note")).unwrap();
    assert!(!rt.core().a11y_uses_long_field(note_idx), "60 KiB note must use TextRun path");

    let tree0 = rt.accessibility_tree();
    assert_runs_parity(&tree0, "note", &rt.state.edit.text, &rt.state.edit.text);
    assert_selection_matches_byte(&rt, &tree0, "note", mid);

    // Typing edit in the middle of the 60 KiB note.
    rt.update(|s, _| s.edit.insert("typed "));
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree1 = rt.accessibility_tree();
    assert_runs_parity(&tree1, "note", &rt.state.edit.text, &rt.state.edit.text);
    assert_selection_matches_byte(&rt, &tree1, "note", rt.state.edit.focus);

    // Live IME preedit followed by IME commit.
    rt.ime(Ime::Preedit("かな".into(), Some((6, 6)), Vec::new()));
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let pre_disp = rt.state.edit.display().0;
    let pre_caret = rt.state.edit.focus + "かな".len();
    let tree2 = rt.accessibility_tree();
    assert_runs_parity(&tree2, "note", &rt.state.edit.text, &pre_disp);
    assert_selection_matches_byte(&rt, &tree2, "note", pre_caret);

    rt.ime(Ime::Commit("漢字".into()));
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let tree3 = rt.accessibility_tree();
    assert_runs_parity(&tree3, "note", &rt.state.edit.text, &rt.state.edit.text);
    assert_selection_matches_byte(&rt, &tree3, "note", rt.state.edit.focus);
}

#[test]
fn mixed_bidi_combining_and_crlf_runs_preserve_directions_links_and_geometry() {
    struct App {
        edit: TextEdit,
        sample: String,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(600.0, 240.0)
            .child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("bidi-edit")
                    .w(560.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
            .child(text(s.sample.as_str()).key("bidi-text").selectable(true).wrap().w(560.0))
    }

    let sample = "Hello שלום world\r\ncaf\u{0065}\u{0301} مرحبا 123\r\n\r\nend".to_owned();
    let mut edit = TextEdit::new(sample.clone());
    let sel_a = "Hello ".len();
    let sel_b = sel_a + "שלום".len();
    edit.set_selection(sel_a, sel_b);

    let mut rt = Runtime::new(App { edit, sample: sample.clone() }, view, (600.0, 240.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let tree = rt.accessibility_tree();
    for key in ["bidi-edit", "bidi-text"] {
        assert_runs_parity(&tree, key, &sample, &sample);
        assert_byte_roundtrip(&rt, key);
        let (_, _, runs) = run_nodes_for(&tree, key);
        assert!(runs.iter().any(|(_, r)| r.text_direction() == Some(TextDirection::LeftToRight)));
        assert!(runs.iter().any(|(_, r)| r.text_direction() == Some(TextDirection::RightToLeft)));
        assert!(
            runs.iter().any(|(_, r)| r.next_on_line().is_some()),
            "expected BiDi sibling runs linked on the same visual line for {key}"
        );
    }

    let (_, edit_node, edit_runs) = run_nodes_for(&tree, "bidi-edit");
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("bidi-edit")).unwrap();
    let (_, lines) = rt.core().a11y_lines(i).unwrap();
    let (ak, ac) = runs::position(&lines, sel_a).unwrap();
    let (fk, fc) = runs::position(&lines, sel_b).unwrap();
    assert_eq!(
        edit_node.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: edit_runs[ak].0, character_index: ac },
            focus: TextPosition { node: edit_runs[fk].0, character_index: fc },
        }),
    );
}

#[test]
fn over_255_char_chunked_lines_and_replaced_inline_image_labels() {
    struct App {
        long_line: String,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let img_text = "alpha $x$ beta\ngamma $y$ delta";
        let x_a = "alpha ".len();
        let x_b = x_a + "$x$".len();
        let y_a = "alpha $x$ beta\ngamma ".len();
        let y_b = y_a + "$y$".len();
        col()
            .size(8000.0, 300.0)
            .child(text(s.long_line.as_str()).key("chunked").selectable(true))
            .child(
                text(img_text)
                    .key("imgs")
                    .selectable(true)
                    .inline_image(x_a..x_b, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("ex"))
                    .inline_image(y_a..y_b, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("why")),
            )
    }

    let long_line = format!("{} tail words\n{} end", "a".repeat(260), "b".repeat(270));
    let mut rt = Runtime::new(App { long_line: long_line.clone() }, view, (8000.0, 300.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let tree = rt.accessibility_tree();
    assert_runs_parity(&tree, "chunked", &long_line, &long_line);
    assert_byte_roundtrip(&rt, "chunked");
    let (_, _, chunk_runs) = run_nodes_for(&tree, "chunked");
    assert_eq!(chunk_runs.len(), 4);
    assert_eq!(chunk_runs[0].1.next_on_line(), Some(chunk_runs[1].0));
    assert_eq!(chunk_runs[1].1.previous_on_line(), Some(chunk_runs[0].0));
    assert_eq!(chunk_runs[2].1.next_on_line(), Some(chunk_runs[3].0));
    assert_eq!(chunk_runs[3].1.previous_on_line(), Some(chunk_runs[2].0));

    let expected_imgs = "alpha ex beta\ngamma why delta";
    assert_runs_parity(&tree, "imgs", expected_imgs, expected_imgs);
    assert_byte_roundtrip(&rt, "imgs");
}

#[test]
fn line_cache_hit_and_long_field_over_64kib_fallback_preserve_parity() {
    struct App {
        label: &'static str,
        big: TextEdit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(400.0, 260.0)
            .child(
                text("Cached line one\nCached line two")
                    .key("cached")
                    .label(s.label)
                    .selectable(true)
                    .w(320.0),
            )
            .child(
                text_input(&s.big, crate::tok::type_::BODY)
                    .key("huge")
                    .label("Huge")
                    .size(320.0, 120.0)
                    .on_edit(|s: &mut App| &mut s.big),
            )
    }

    let big_body = "héllo long line with utf8 🦀\r\n".repeat(2_200);
    assert!(big_body.len() > RUN_MAX_BYTES);
    let mut big = TextEdit::new(big_body.clone());
    big.focused = true;
    big.set_selection(10, 20);

    let mut rt = Runtime::new(App { label: "First", big }, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let cold_tree = rt.accessibility_tree();
    assert_runs_parity(&cold_tree, "cached", "Cached line one\nCached line two", "Cached line one\nCached line two");
    let cache_len = rt.core().semantic_view().a11y().expect("active tree").line_cache.borrow().len();
    assert!(cache_len >= 1, "expected populated LineCache, got {cache_len}");

    // Change non-text attribute so `text_nodes` re-emits `cached` via `LocalLines::Cached(arc)`.
    rt.update(|s, _| s.label = "Second");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    let warm_tree = rt.accessibility_tree();

    let (_, _, cold_runs) = run_nodes_for(&cold_tree, "cached");
    let (_, _, warm_runs) = run_nodes_for(&warm_tree, "cached");
    assert_eq!(cold_runs.len(), warm_runs.len());
    for ((cid, c), (wid, w)) in cold_runs.iter().zip(&warm_runs) {
        assert_eq!(cid, wid);
        assert_eq!(c.value(), w.value());
        assert_eq!(c.character_lengths(), w.character_lengths());
        assert_eq!(c.character_positions(), w.character_positions());
        assert_eq!(c.character_widths(), w.character_widths());
        assert_eq!(c.word_starts(), w.word_starts());
        assert_eq!(c.previous_on_line(), w.previous_on_line());
        assert_eq!(c.next_on_line(), w.next_on_line());
        assert_eq!(c.text_direction(), w.text_direction());
        assert_eq!(c.bounds(), w.bounds());
    }

    // Long field (> 64 KiB) falls back to `LINES_BOX_CLASS` + `LINE_CLASS` visual lines.
    let huge_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("huge")).unwrap();
    assert!(rt.core().a11y_uses_long_field(huge_idx));
    let (huge_id, huge_node, huge_runs) = run_nodes_for(&warm_tree, "huge");
    assert!(huge_runs.is_empty(), "long field must not emit TextRun children");
    assert_eq!(huge_node.value(), Some(big_body.as_str()));
    assert!(warm_tree.nodes.iter().any(|(_, n)| n.class_name() == Some(LINES_BOX_CLASS)));
    let drawn_lines: Vec<&AkNode> = warm_tree
        .nodes
        .iter()
        .filter(|(_, n)| n.class_name() == Some(LINE_CLASS))
        .map(|(_, n)| n)
        .collect();
    assert!(!drawn_lines.is_empty(), "expected drawn long-field lines");
    for line in &drawn_lines {
        let lens = line.character_lengths();
        assert_eq!(line.character_positions().expect("positions").len(), lens.len());
        assert_eq!(line.character_widths().expect("widths").len(), lens.len());
    }
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    assert_eq!(
        huge_node.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: huge_id, character_index: 10 },
            focus: TextPosition { node: huge_id, character_index: 20 },
        }),
    );
    let _ = huge_id;
}

#[test]
fn waiting_paragraphs_skip_contextual_shaping_in_fast_mode_and_preserve_exact_mode() {
    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

    let doc: String = (0..240).map(|i| format!("{i:04} x=>x")).collect::<Vec<_>>().join("\n");
    let scale = 1.333_f32;
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        doc.clone(),
        |s: &String, _: &mut Cx<String>| {
            col().size(389.0, 160.0).child(
                text(s.as_str())
                    .key("log")
                    .selectable(true)
                    .font(crate::TextStyle::new(14.0, 400.0).mono())
                    .w(350.0)
                    .by_line(),
            )
        },
        (389.0, 160.0),
        Env::new(true, scale),
        crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.frame(0.0);

    let pl = {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("log")).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("log layout") else {
            panic!("expected ParagraphLayout");
        };
        pl.clone()
    };
    assert!(pl.waiting(), "240-line by_line layout must remain waiting after first clipped frame");
    let ascii = pl.waiting_ascii().expect("waiting ascii metrics");
    let flow = crate::text::TextFlow::Paragraphs(&pl);
    let direct = runs::lines(flow, &doc, &[], scale, [0.0, 0.0]);
    let exact = runs::lines_with_waiting(flow, &doc, &[], scale, [0.0, 0.0], runs::WaitingShape::Exact);
    let fast = runs::lines_with_waiting(flow, &doc, &[], scale, [0.0, 0.0], runs::WaitingShape::Fast);
    assert!(pl.waiting(), "waiting line queries must not drain deferred paragraphs");
    assert_eq!(exact.len(), direct.len());
    assert_eq!(fast.len(), exact.len());
    for (a, b) in exact.iter().zip(&direct) {
        assert_eq!((&a.range, &a.lengths, &a.word_starts), (&b.range, &b.lengths, &b.word_starts));
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits));
        assert_eq!(a.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), b.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }
    for (f, e) in fast.iter().zip(&exact) {
        assert_eq!((&f.range, &f.lengths, &f.word_starts), (&e.range, &e.lengths, &e.word_starts));
        assert_eq!((f.rect[1].to_bits(), f.rect[3].to_bits()), (e.rect[1].to_bits(), e.rect[3].to_bits()));
    }
    let mut checked_waiting = 0usize;
    for p in flow.pieces().filter(|p| !p.shaped) {
        for line in fast.iter().filter(|l| l.range.start >= p.start && l.range.start < p.end) {
            let (vis, _) = runs::strip_trailing_break(&doc[line.range.clone()], &line.lengths);
            let wb = vis.as_bytes();
            for (ci, &b) in wb.iter().enumerate() {
                let expected_w = ascii.exact_char_advance(b, wb.get(ci + 1).copied()) / scale;
                assert_eq!(line.widths[ci].to_bits(), expected_w.to_bits());
            }
            checked_waiting += 1;
        }
    }
    assert!(checked_waiting > 0, "expected unshaped waiting lines in fast mode");

    // Non-input by_line activation populates the tree without draining waiting paragraphs.
    rt.a11y_activate("Log");
    let _ = rt.a11y_update().expect("initial log tree");
    let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("log")).unwrap();
    assert!(matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting()));
}
