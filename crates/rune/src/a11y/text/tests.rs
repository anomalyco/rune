use std::borrow::Cow;

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Node as AkNode, Role, TextPosition, TextSelection as AkSel, TreeId};

use super::runs;
use super::{has_replaced_labels, spoken_slice, spoken_text};
use crate::el::TextSpec;
use crate::{Cx, El, Env, InlineImage, Pixels, PositionedText, Runtime, col, positioned_text, text};

fn spec_of(el: crate::El) -> TextSpec { el.text.as_deref().expect("a text").clone() }

/// dev's `spoken_slice`, transcribed: labels in, uncopied bytes kept.
fn dev_spoken_slice(spec: &TextSpec, start: u32, end: u32) -> String {
    let end = end.min(spec.content.len() as u32);
    let start = start.min(end);
    if !has_replaced_labels(spec) {
        return spec.source_slice(start, end).unwrap_or("").to_owned();
    }
    let mut out = String::new();
    let mut cur = start;
    for p in &spec.cold.pills {
        let Some(label) = p.bare.as_deref().filter(|b| b.replace.is_some()).and_then(|b| b.label.as_deref()) else { continue };
        if p.end <= cur || p.start >= end { continue; }
        let stop = p.start.max(cur).min(end);
        if cur < stop && let Some(chunk) = spec.source_slice(cur, stop) { out.push_str(chunk); }
        out.push_str(label);
        cur = p.end.min(end);
    }
    if cur < end && let Some(tail) = spec.source_slice(cur, end) { out.push_str(tail); }
    out
}

fn build_lines_page(lines: &[(&str, f32, f32, f32, f32)]) -> PositionedText {
    let mut s = String::new();
    let mut rects = Vec::new();
    for (idx, &(line, x0, y, cw, ch)) in lines.iter().enumerate() {
        let mut cx = x0;
        for c in line.chars() {
            s.push(c);
            rects.push([cx, y, cw, ch]);
            cx += cw;
        }
        if idx + 1 < lines.len() {
            s.push('\n');
            rects.push([0.0; 4]);
        }
    }
    PositionedText::new(s, rects).view_box(600.0, 400.0)
}

fn mount_single<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (600.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    rt
}

fn text_runs_for<'a>(tree: &'a rune_a11y::TreeUpdate, key: &str) -> (&'a AkNode, Vec<(rune_a11y::NodeId, &'a AkNode)>) {
    let (_, node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).expect("node keyed so");
    let runs = node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(id, n)| (*id, n)))
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    (node, runs)
}

fn assert_run_invariants<S>(rt: &Runtime<S>, key: &str, expected_spoken: &str) {
    let tree = rt.accessibility_tree();
    let (node, runs) = text_runs_for(&tree, key);
    assert_eq!(node.value(), Some(expected_spoken), "node value for {key}");
    assert!(!runs.is_empty(), "expected TextRun children for {key}");

    let mut joined = String::new();
    for (run_idx, (_, run)) in runs.iter().enumerate() {
        let val = run.value().expect("TextRun has value");
        joined.push_str(val);
        let lengths = run.character_lengths();
        let positions = run.character_positions().expect("character_positions");
        let widths = run.character_widths().expect("character_widths");
        let word_starts = run.word_starts();
        assert_eq!(positions.len(), lengths.len(), "positions.len() on run {run_idx}");
        assert_eq!(widths.len(), lengths.len(), "widths.len() on run {run_idx}");
        let mut acc = 0usize;
        for &len in lengths {
            acc += usize::from(len);
            assert!(val.is_char_boundary(acc), "non-boundary {acc} in {val:?}");
        }
        assert_eq!(acc, val.len(), "character_lengths sum matches value length on run {run_idx}");
        for w in word_starts.windows(2) {
            assert!(w[0] < w[1], "word_starts strictly ascending on run {run_idx}: {word_starts:?}");
        }
        for &ws in word_starts {
            assert!((ws as usize) < lengths.len(), "word_start {ws} out of bounds ({}) on run {run_idx}", lengths.len());
        }
        if run_idx == 0 {
            assert!(!word_starts.contains(&0), "first run must not have word_start 0: {word_starts:?}");
        }
    }
    assert_eq!(joined, expected_spoken, "concatenated TextRuns match node spoken value for {key}");

    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect("tree node");
    let (content, lines) = rt.core().a11y_lines(i).expect("a11y_lines");
    assert_eq!(lines.len(), runs.len());
    for (k, l) in lines.iter().enumerate() {
        if let Some(map) = &l.raw_offsets {
            assert_eq!(map.len(), l.lengths.len() + 1, "raw_offsets len on line {k}");
            for &b in map {
                assert!(content.is_char_boundary(b), "raw_offset {b} not char boundary");
            }
        }
        // Every distinct raw offset for a character index round-trips through byte_at -> position.
        for c in 0..l.lengths.len() {
            let b = runs::byte_at(&lines, k, c).expect("byte_at");
            assert!(content.is_char_boundary(b), "byte_at({k}, {c}) = {b} not char boundary");
            let (pk, pc) = runs::position(&lines, b).expect("position");
            let first_c = l.raw_offsets.as_ref().map_or(c, |m| m.partition_point(|&x| x < b));
            assert_eq!((pk, pc), (k, first_c), "byte_at -> position round-trip at ({k}, {c}) byte={b}");
        }
    }
    // End of text maps to end of last line.
    let last = lines.len() - 1;
    let end_byte = runs::byte_at(&lines, last, lines[last].lengths.len()).expect("end byte");
    assert_eq!(end_byte, content.len());
    assert_eq!(runs::position(&lines, content.len()), Some((last, lines[last].lengths.len())));
}

#[test]
fn a_reader_never_hears_uncopied_padding_or_bidi_isolates() {
    let s = "run \u{202f}\u{202f}\u{2066}ls\u{2069}\u{202f}\u{202f} now";
    let (open, close, pad) = ("run ".len(), s.len() - " now".len(), "\u{202f}\u{202f}\u{2066}".len());
    let spec = spec_of(text(s).uncopied(open..open + pad).uncopied(close - pad..close));
    assert_eq!(spoken_text(&spec), "run ls now");
    assert!(dev_spoken_slice(&spec, 0, s.len() as u32).contains('\u{2066}'), "dev said the isolates");
    assert_eq!(spoken_slice(&spec, 0, (open + pad + 2) as u32), "run ls");
}

#[test]
fn texts_without_uncopied_bytes_read_as_on_dev() {
    let plain = spec_of(text("plain words"));
    assert!(matches!(spoken_text(&plain), Cow::Borrowed(s) if std::ptr::eq(s, plain.source_text())));
    let formula = spec_of(text("so $e^x$ grows, $y$ too").inline_image(3..8, InlineImage::new(Pixels::new(), 14.0, 9.0, 0.5).label("e to the x"))
        .inline_image(16..19, InlineImage::new(Pixels::new(), 6.0, 9.0, 0.5).label("y")));
    assert_eq!(spoken_text(&formula), "so e to the x grows, y too");
    let len = formula.content.len() as u32;
    for start in 0..=len {
        for end in start..=len + 2 {
            assert_eq!(spoken_slice(&formula, start, end), dev_spoken_slice(&formula, start, end), "{start}..{end}");
        }
    }
}

#[test]
fn selectable_markdown_code_span_runs_omit_uncopied_padding_and_isolates_and_select_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let s = "Run \u{2066}\u{202f}\u{202f}\u{2066}ls\u{2069}\u{202f}\u{202f}\u{2069} now";
        let open = "Run ".len();
        let pad = "\u{2066}\u{202f}\u{202f}\u{2066}".len();
        let close = s.len() - " now".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("md")
                .selectable(true)
                .caret_browsing(true)
                .uncopied(open..open + pad)
                .uncopied(close - pad..close),
        )
    }

    let mut rt = mount_single((), view);
    assert_run_invariants(&rt, "md", "Run ls now");

    let tree = rt.accessibility_tree();
    let (md_id, _) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("md")).unwrap();
    let (_, runs) = text_runs_for(&tree, "md");
    let (run_id, run) = runs[0];
    assert_eq!(run.value(), Some("Run ls now"));
    assert!(run.word_starts().contains(&4), "word start at 'l': {:?}", run.word_starts());
    assert!(run.word_starts().contains(&7), "word start at 'n': {:?}", run.word_starts());

    // SetTextSelection over reader characters 4..6 ("ls") copies "ls" and round-trips selection.
    let req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *md_id,
        data: Some(ActionData::SetTextSelection(AkSel {
            anchor: TextPosition { node: run_id, character_index: 4 },
            focus: TextPosition { node: run_id, character_index: 6 },
        })),
    };
    assert!(rt.a11y_action(&req));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("ls"));
    let tree2 = rt.accessibility_tree();
    let (_, md2) = tree2.nodes.iter().find(|(_, n)| n.author_id() == Some("md")).unwrap();
    let sel = md2.text_selection().expect("caret browsing selection published");
    assert_eq!(sel.anchor, TextPosition { node: run_id, character_index: 4 });
    assert_eq!(sel.focus, TextPosition { node: run_id, character_index: 6 });
}

#[test]
fn overlapping_leading_and_trailing_uncopied_ranges_strip_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Leading isolate+pad, overlapping middle pads, trailing pad+isolate.
        let s = "\u{2066}\u{202f}alpha\u{202f}\u{202f}\u{202f}beta\u{202f}\u{2069}";
        let lead = "\u{2066}\u{202f}".len();
        let mid_start = lead + "alpha".len();
        let mid_end = mid_start + "\u{202f}\u{202f}\u{202f}".len();
        let tail_start = mid_end + "beta".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("ov")
                .selectable(true)
                .uncopied(0..lead)
                .uncopied(mid_start..mid_start + 6)
                .uncopied(mid_start + 3..mid_end)
                .uncopied(tail_start..s.len()),
        )
    }

    let rt = mount_single((), view);
    assert_run_invariants(&rt, "ov", "alphabeta");
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("ov")).unwrap();
    let (_, lines) = rt.core().a11y_lines(i).unwrap();
    // Leading uncopied bytes map to character 0, and byte_at(0, 0) points to 'a' (byte 6).
    assert_eq!(runs::position(&lines, 0), Some((0, 0)));
    assert_eq!(runs::byte_at(&lines, 0, 0), Some("\u{2066}\u{202f}".len()));
    assert_eq!(runs::position(&lines, "\u{2066}\u{202f}".len()), Some((0, 0)));
}

#[test]
fn long_uncopied_stretch_beside_labelled_image_strips_uncopied_and_keeps_label() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pad = "\u{202f}".repeat(120);
        let s = format!("see {pad}$x$ ok");
        let pad_start = "see ".len();
        let pad_end = pad_start + pad.len();
        let img_start = pad_end;
        let img_end = img_start + "$x$".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("long_img")
                .selectable(true)
                .uncopied(pad_start..pad_end)
                .inline_image(img_start..img_end, InlineImage::new(Pixels::new(), 18.0, 10.0, 0.5).label("chi")),
        )
    }

    let rt = mount_single((), view);
    assert_run_invariants(&rt, "long_img", "see chi ok");
    let tree = rt.accessibility_tree();
    let (_, runs) = text_runs_for(&tree, "long_img");
    let widths = runs[0].1.character_widths().expect("widths");
    // "chi" occupies chars 4..7 and preserves the 18 pt inline image width.
    let img_w: f32 = widths[4..7].iter().sum();
    assert!((img_w - 18.0).abs() < 0.5, "inline image width preserved: {img_w}");
}

#[test]
fn labelled_image_with_uncopied_placeholder_bytes_keeps_its_label() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let s = "let \u{202f}$x$\u{202f} go";
        let pad1 = "let ".len();
        let img_start = pad1 + "\u{202f}".len();
        let img_end = img_start + "$x$".len();
        let pad2_end = img_end + "\u{202f}".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("img_u")
                .selectable(true)
                .inline_image(img_start..img_end, InlineImage::new(Pixels::new(), 16.0, 10.0, 0.5).label("alpha"))
                .uncopied(pad1..img_start)
                .uncopied(img_start..img_end)
                .uncopied(img_end..pad2_end),
        )
    }

    let rt = mount_single((), view);
    assert_run_invariants(&rt, "img_u", "let alpha go");
}

#[test]
fn positioned_text_runs_omit_uncopied_bytes_and_preserve_newline_word_starts() {
    let page = build_lines_page(&[
        ("Run \u{202f}ls\u{202f}", 10.0, 20.0, 8.0, 14.0),
        ("\u{202f}next word", 10.0, 40.0, 8.0, 14.0),
    ]);
    fn view(p: &PositionedText, _: &mut Cx<PositionedText>) -> El {
        let s = p.text();
        let p1 = s.find('\u{202f}').unwrap();
        let p2 = p1 + 3 + "ls".len();
        let p3 = s.rfind('\u{202f}').unwrap();
        col().size(600.0, 400.0).child(
            positioned_text(p)
                .key("pos")
                .size(600.0, 400.0)
                .uncopied(p1..p1 + 3)
                .uncopied(p2..p2 + 3)
                .uncopied(p3..p3 + 3),
        )
    }

    let rt = mount_single(page, view);
    assert_run_invariants(&rt, "pos", "Run ls\nnext word");
    let tree = rt.accessibility_tree();
    let (_, runs) = text_runs_for(&tree, "pos");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].1.value(), Some("Run ls\n"));
    assert!(!runs[0].1.word_starts().contains(&6), "trailing newline is not a word start: {:?}", runs[0].1.word_starts());
    assert_eq!(runs[1].1.value(), Some("next word"));
    assert_eq!(runs[1].1.word_starts().first().copied(), Some(0), "second line starts a word: {:?}", runs[1].1.word_starts());
    assert!(runs[1].1.word_starts().contains(&5), "word start at 'word': {:?}", runs[1].1.word_starts());
}

#[test]
fn plain_selectable_text_without_uncopied_stays_unmodified_and_toggling_uncopied_updates_tree() {
    fn view(strip: &bool, _: &mut Cx<bool>) -> El {
        let s = "a\u{202f}b";
        let mut el = text(s).key("plain").selectable(true);
        if *strip {
            el = el.uncopied(1..4);
        }
        col().size(600.0, 200.0).child(el)
    }

    let mut rt = mount_single(false, view);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("plain")).unwrap();
    let (_, lines) = rt.core().a11y_lines(i).unwrap();
    assert!(lines[0].text.is_none(), "no substitution without uncopied ranges");
    assert!(lines[0].raw_offsets.is_none(), "no raw_offsets without uncopied ranges");

    // Enabling uncopied without changing content must invalidate a11y_print and emit an update.
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    let diff = rt.a11y_update().expect("changing uncopied must produce an incremental a11y update");
    assert!(
        diff.nodes.iter().any(|(_, n)| n.role() == Role::TextRun && n.value() == Some("ab")),
        "incremental update publishes stripped TextRun",
    );
    assert_run_invariants(&rt, "plain", "ab");
}
fn assert_tree_free_of(tree: &rune_a11y::TreeUpdate, forbidden: &str) {
    for (id, node) in &tree.nodes {
        for s in [node.label(), node.value(), node.description()].into_iter().flatten() {
            assert!(
                !s.contains(forbidden),
                "leaked {forbidden:?} in AccessKit node {id:?} ({:?}): {s:?}",
                node.role(),
            );
        }
    }
}

#[test]
fn a11y_replace_and_exclude_hide_inline_spoiler_without_reflow_or_copy_change() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode { Plain, Replaced, Excluded, ExcludedWithOverrides }

    fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
        let mut el = crate::rich(
            "See secret now",
            vec![crate::Span::new(4, 10).color(crate::Color::TRANSPARENT)],
        )
        .key("msg")
        .selectable(true)
        .link(crate::Link::new(4..10, "spoiler").label("Hidden spoiler. Press to reveal."));
        el = match mode {
            Mode::Plain => el,
            Mode::Replaced => el.a11y_replace(4..10, "Hidden spoiler"),
            Mode::Excluded => el.a11y_exclude(4..10),
            Mode::ExcludedWithOverrides => el
                .label("See Hidden spoiler now")
                .a11y_value("See Hidden spoiler now")
                .a11y_exclude(4..10),
        };
        col().size(600.0, 200.0).child(el)
    }

    let mut rt = mount_single(Mode::Plain, view);
    let idx = |rt: &Runtime<Mode>| {
        rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("msg")).unwrap()
    };
    let plain_rect = rt.core().drawn_box(idx(&rt));
    let plain_copy = rt.tree.nodes[idx(&rt)].text_spec().unwrap().copy_slice(0, 14);
    assert_eq!(plain_copy.as_deref(), Some("See secret now"));

    // Replaced mode: incremental a11y update emitted, zero leaked plaintext, uniform label widths.
    rt.update(|m, _| *m = Mode::Replaced);
    rt.frame(1.0 / 60.0);
    let diff = rt.a11y_update().expect("enabling a11y_replace must emit incremental a11y update");
    assert_tree_free_of(&diff, "secret");
    assert_run_invariants(&rt, "msg", "See Hidden spoiler now");
    let tree = rt.accessibility_tree();
    assert_tree_free_of(&tree, "secret");
    let (_, runs) = text_runs_for(&tree, "msg");
    assert_eq!(runs[0].1.value(), Some("See Hidden spoiler now"));
    let widths = runs[0].1.character_widths().expect("widths");
    let label_widths = &widths[4..4 + "Hidden spoiler".len()];
    let w0 = label_widths[0];
    assert!(w0 > 0.0, "replacement label covers the visual spoiler advance");
    assert!(
        label_widths.iter().all(|&w| (w - w0).abs() < 1e-4),
        "replacement widths must be uniform so hidden glyph widths do not leak: {label_widths:?}",
    );
    // Word starts include the replacement's words ('H' at 4, 's' at 11) and 'n' at 19.
    let ws = runs[0].1.word_starts();
    assert!(ws.contains(&4) && ws.contains(&11) && ws.contains(&19), "word_starts={ws:?}");
    // Link chip keeps its explicit label.
    assert!(
        tree.nodes.iter().any(|(_, n)| n.role() == Role::Link && n.label() == Some("Hidden spoiler. Press to reveal.")),
    );
    // Visual layout and clipboard copy behavior remain bit-for-bit identical.
    assert_eq!(rt.core().drawn_box(idx(&rt)), plain_rect, "a11y_replace must not reflow layout");
    let rep_spec = rt.tree.nodes[idx(&rt)].text_spec().unwrap();
    assert_eq!(rep_spec.copy_slice(0, 14).as_deref(), Some("See secret now"));
    assert_eq!(
        rep_spec.extract_slice(0, 14, crate::el::Extract::EXPORT).as_deref(),
        Some("See secret now"),
    );

    // Excluded mode: spoiler omitted cleanly from both node value and TextRun.
    rt.update(|m, _| *m = Mode::Excluded);
    rt.frame(1.0 / 60.0);
    let ex_diff = rt.a11y_update().expect("switching to a11y_exclude must emit update");
    assert_tree_free_of(&ex_diff, "secret");
    assert_run_invariants(&rt, "msg", "See  now");
    assert_tree_free_of(&rt.accessibility_tree(), "secret");
    assert_eq!(rt.core().drawn_box(idx(&rt)), plain_rect);

    // Excluded with explicit .label() / .a11y_value() (issue #4352 repro shape).
    rt.update(|m, _| *m = Mode::ExcludedWithOverrides);
    rt.frame(1.0 / 60.0);
    let ov_diff = rt.a11y_update().expect("adding label/value overrides must emit update");
    assert_tree_free_of(&ov_diff, "secret");
    let tree_ov = rt.accessibility_tree();
    assert_tree_free_of(&tree_ov, "secret");
    let (node_ov, runs_ov) = text_runs_for(&tree_ov, "msg");
    assert_eq!(node_ov.label(), Some("See Hidden spoiler now"));
    assert_eq!(node_ov.value(), Some("See Hidden spoiler now"));
    assert_eq!(runs_ov[0].1.value(), Some("See  now"));

    // Revealing spoiler restores plaintext cleanly in an incremental update.
    rt.update(|m, _| *m = Mode::Plain);
    rt.frame(1.0 / 60.0);
    let reveal_diff = rt.a11y_update().expect("revealing spoiler must emit update");
    assert!(
        reveal_diff.nodes.iter().any(|(_, n)| n.role() == Role::TextRun && n.value() == Some("See secret now")),
    );
    assert_run_invariants(&rt, "msg", "See secret now");
    assert_eq!(rt.core().drawn_box(idx(&rt)), plain_rect);
}

#[test]
fn a11y_replace_multibyte_utf8_mid_boundary_and_selection_collapse() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // "Hi 🤫秘密!" — pass mid-codepoint start/end inside '🤫' and '密' to verify widening.
        let s = "Hi 🤫秘密!";
        let emoji_start = "Hi ".len();
        let cjk_end = s.len() - "!".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("utf8")
                .selectable(true)
                .caret_browsing(true)
                .a11y_replace(emoji_start + 1..cjk_end - 1, "🔒隠蔽"),
        )
    }

    let mut rt = mount_single((), view);
    assert_run_invariants(&rt, "utf8", "Hi 🔒隠蔽!");
    let tree = rt.accessibility_tree();
    for secret_ch in ["🤫", "秘", "密"] {
        assert_tree_free_of(&tree, secret_ch);
    }

    // Every byte strictly inside the hidden range collapses to the same reader boundary.
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("utf8")).unwrap();
    let (content, lines) = rt.core().a11y_lines(i).unwrap();
    let start = "Hi ".len();
    let end = content.len() - "!".len();
    assert_eq!(runs::position(&lines, start), Some((0, 3)));
    let collapsed = runs::position(&lines, end);
    assert_eq!(collapsed, Some((0, 6)));
    for b in (start + 1)..end {
        assert_eq!(runs::position(&lines, b), collapsed, "byte {b} must not expose interior offset");
    }

    // SetTextSelection covering the replacement characters maps back to valid char boundaries.
    let (node_id, _) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("utf8")).unwrap();
    let (_, runs) = text_runs_for(&tree, "utf8");
    let run_id = runs[0].0;
    let req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *node_id,
        data: Some(ActionData::SetTextSelection(AkSel {
            anchor: TextPosition { node: run_id, character_index: 3 },
            focus: TextPosition { node: run_id, character_index: 6 },
        })),
    };
    assert!(rt.a11y_action(&req));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("🤫秘密"));
}

#[test]
fn a11y_replace_multiline_and_hard_newline_emits_label_once() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let s = "Before secret\nstill hidden after";
        let a = "Before ".len();
        let b = s.len() - " after".len();
        col().size(600.0, 200.0).child(
            text(s).key("nl").selectable(true).wrap().a11y_replace(a..b, "Spoiler"),
        )
    }

    let rt = mount_single((), view);
    assert_run_invariants(&rt, "nl", "Before Spoiler after");
    let tree = rt.accessibility_tree();
    assert_tree_free_of(&tree, "secret");
    assert_tree_free_of(&tree, "hidden");
    let (_, runs) = text_runs_for(&tree, "nl");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].1.value(), Some("Before Spoiler"));
    assert_eq!(runs[1].1.value(), Some(" after"));
    assert!(
        !runs[1].1.word_starts().contains(&0),
        "leading space on continuation line is not a word start: {:?}",
        runs[1].1.word_starts(),
    );

    // Soft-wrapped multi-line spoiler inside a narrow column also emits label once.
    fn narrow_view(_: &(), _: &mut Cx<()>) -> El {
        let s = "Go alpha bravo charlie delta echo end";
        let a = "Go ".len();
        let b = s.len() - " end".len();
        col().size(110.0, 300.0).child(
            text(s).key("wrap").selectable(true).wrap().w(100.0).a11y_replace(a..b, "Hidden"),
        )
    }
    let rt_w = mount_single((), narrow_view);
    assert_run_invariants(&rt_w, "wrap", "Go Hidden end");
    let tree_w = rt_w.accessibility_tree();
    for word in ["alpha", "bravo", "charlie", "delta", "echo"] {
        assert_tree_free_of(&tree_w, word);
    }
    let (_, runs_w) = text_runs_for(&tree_w, "wrap");
    assert!(runs_w.len() >= 2, "expected wrapped lines, got {}", runs_w.len());
}

#[test]
fn a11y_exclude_entire_text_and_precedence_over_images_uncopied_and_overlaps() {
    // 1. Entire text excluded leaves empty TextRun with valid raw_offsets and no panics.
    fn all_excluded(_: &(), _: &mut Cx<()>) -> El {
        col().size(600.0, 200.0).child(
            text("classified")
                .key("all")
                .label("Redacted")
                .selectable(true)
                .a11y_exclude(0..10),
        )
    }
    let rt_all = mount_single((), all_excluded);
    let tree_all = rt_all.accessibility_tree();
    assert_tree_free_of(&tree_all, "classified");
    let (_, runs_all) = text_runs_for(&tree_all, "all");
    assert_eq!(runs_all.len(), 1);
    assert_eq!(runs_all[0].1.value(), Some(""));
    assert!(runs_all[0].1.character_lengths().is_empty());
    let i = rt_all.tree.nodes.iter().position(|n| n.key.as_deref() == Some("all")).unwrap();
    let (_, lines_all) = rt_all.core().a11y_lines(i).unwrap();
    for b in 0..=10 {
        assert_eq!(runs::position(&lines_all, b), Some((0, 0)));
    }
    assert_eq!(runs::byte_at(&lines_all, 0, 0), Some(0));

    // 2. a11y_replace wins over overlapping InlineImage::label and leading/enclosing El::uncopied.
    fn compose(_: &(), _: &mut Cx<()>) -> El {
        let s = "ok \u{202f}$x$\u{202f} end";
        let pad1 = "ok ".len();
        let img_a = pad1 + "\u{202f}".len();
        let img_b = img_a + "$x$".len();
        let pad2_b = img_b + "\u{202f}".len();
        col().size(600.0, 200.0).child(
            text(s)
                .key("cmp")
                .selectable(true)
                .inline_image(img_a..img_b, InlineImage::new(Pixels::new(), 14.0, 10.0, 0.5).label("secret_img"))
                .uncopied(pad1..pad2_b)
                .a11y_replace(img_a..img_b, "Hidden"),
        )
    }
    let rt_cmp = mount_single((), compose);
    assert_run_invariants(&rt_cmp, "cmp", "ok Hidden end");
    assert_tree_free_of(&rt_cmp.accessibility_tree(), "secret_img");

    // 3. Overlapping, out-of-order, and touching a11y_replace/a11y_exclude never leak bytes.
    fn overlaps(_: &(), _: &mut Cx<()>) -> El {
        // "0123456789abcdef"
        col().size(600.0, 200.0).child(
            text("0123456789abcdef")
                .key("ovrep")
                .selectable(true)
                .a11y_replace(10..12, "X")
                .a11y_replace(12..14, "Y")
                .a11y_replace(2..6, "A")
                .a11y_replace(4..8, "B")
                .a11y_exclude(4..7),
        )
    }
    let rt_ov = mount_single((), overlaps);
    assert_run_invariants(&rt_ov, "ovrep", "01AB89XYef");
    let tree_ov = rt_ov.accessibility_tree();
    for leaked in ["2", "3", "4", "5", "6", "7", "a", "b", "c", "d"] {
        assert_tree_free_of(&tree_ov, leaked);
    }
}

#[test]
fn a11y_replace_handles_positioned_text_projections_and_noop_cold_allocation() {
    // PositionedText across two lines.
    let page = build_lines_page(&[
        ("See secret", 10.0, 20.0, 8.0, 14.0),
        ("hidden end", 10.0, 40.0, 8.0, 14.0),
    ]);
    fn pos_view(p: &PositionedText, _: &mut Cx<PositionedText>) -> El {
        let a = "See ".len();
        let b = p.text().len() - " end".len();
        col().size(600.0, 400.0).child(
            positioned_text(p).key("p").size(600.0, 400.0).a11y_replace(a..b, "Hidden"),
        )
    }
    let rt_p = mount_single(page, pos_view);
    assert_run_invariants(&rt_p, "p", "See Hidden end");
    assert_tree_free_of(&rt_p.accessibility_tree(), "secret");
    assert_tree_free_of(&rt_p.accessibility_tree(), "hidden");

    // Static text_case + conceal + a11y_replace never leaks concealed or cased spoiler text.
    let mut cased = spec_of(
        text("hello secret!")
            .text_case(crate::TextCase::Uppercase)
            .conceal(std::iter::once(6..12))
            .a11y_replace(6..12, "Hidden"),
    );
    cased.apply_case();
    assert_eq!(spoken_text(&cased), "hello Hidden!");
    assert_eq!(cased.copy_slice(0, cased.content.len() as u32).as_deref(), Some("hello secret!"));

    // Unlabelled link inside a spoiler gets the replacement label (or empty when past start).
    let link_spec = spec_of(text("See secret now").a11y_replace(4..10, "Spoiler"));
    assert_eq!(spoken_slice(&link_spec, 4, 10), "Spoiler");
    assert_eq!(spoken_slice(&link_spec, 5, 9), "");
    assert_eq!(spoken_slice(&link_spec, 0, 7), "See Spoiler");
    assert_eq!(spoken_slice(&link_spec, 7, 14), " now");

    // Invalid/empty/out-of-bounds/secure calls do not allocate TextCold.
    let plain = text("abc")
        .a11y_exclude(2..2)
        .a11y_exclude(std::ops::Range { start: 3, end: 1 })
        .a11y_replace(99..120, "x");
    assert!(plain.text.as_ref().unwrap().cold.get().is_none(), "no-op must not allocate TextCold");
    let edit = crate::TextEdit::new("secret");
    let inp = crate::text_input(&edit, crate::TextStyle::new(14.0, 400.0)).a11y_exclude(0..6);
    assert!(inp.text.as_ref().unwrap().cold.a11y_replacements.is_empty());
    let sec = text("secret").secure().a11y_replace(0..6, "x");
    assert!(sec.text.as_ref().unwrap().cold.get().is_none());

    // Size budgets remain locked.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn long_text_run_over_255_chars_chunks_with_links_and_local_word_starts() {
    // Line 0: 253 'a's + " hello" -> split at 255 lands mid-word (" h" | "ello").
    let line_mid = format!("{} hello", "a".repeat(253));
    // Line 1: 254 'b's + " world tail" -> split at 255 lands on a word boundary (" " | "world tail").
    let line_word = format!("{} world tail", "b".repeat(254));
    let content = format!("{line_mid}\n{line_word}");

    struct State(String);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(8000.0, 400.0).child(text(s.0.as_str()).key("long").selectable(true))
    }
    let mut rt = Runtime::new(State(content.clone()), view, (8000.0, 400.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    assert_run_invariants(&rt, "long", &content);
    let tree = rt.accessibility_tree();
    let (_, runs) = text_runs_for(&tree, "long");
    assert_eq!(runs.len(), 4, "two >255-char lines split into 2 linked chunks each");
    for (_, run) in &runs {
        assert!(run.character_lengths().len() <= 255);
    }

    assert_eq!(runs[0].1.previous_on_line(), None);
    assert_eq!(runs[0].1.next_on_line(), Some(runs[1].0));
    assert_eq!(runs[1].1.previous_on_line(), Some(runs[0].0));
    assert_eq!(runs[1].1.next_on_line(), None);
    assert!(
        !runs[1].1.word_starts().contains(&0),
        "mid-word chunk split must not add word_start 0: {:?}",
        runs[1].1.word_starts(),
    );

    assert_eq!(runs[2].1.previous_on_line(), None);
    assert_eq!(runs[2].1.next_on_line(), Some(runs[3].0));
    assert_eq!(runs[3].1.previous_on_line(), Some(runs[2].0));
    assert_eq!(runs[3].1.next_on_line(), None);
    assert_eq!(runs[3].1.word_starts(), &[0, 5, 6]);

    // Contraction spanning the 255-char split ("...acan" | "'t") must not get a bogus break at 't'.
    let contraction = format!("{}can't", "a".repeat(252));
    let mut rt_c = Runtime::new(State(contraction.clone()), view, (8000.0, 400.0), Env::new(true, 1.0));
    rt_c.a11y_activate("Test");
    rt_c.frame(0.0);
    let _ = rt_c.a11y_update();
    assert_run_invariants(&rt_c, "long", &contraction);
    let tree_c = rt_c.accessibility_tree();
    let (_, c_runs) = text_runs_for(&tree_c, "long");
    assert_eq!(c_runs.len(), 2);
    assert_eq!(c_runs[0].1.value(), Some(format!("{}can", "a".repeat(252)).as_str()));
    assert_eq!(c_runs[1].1.value(), Some("'t"));
    assert!(c_runs[0].1.word_starts().is_empty(), "single word chunk 0: {:?}", c_runs[0].1.word_starts());
    assert!(c_runs[1].1.word_starts().is_empty(), "contraction tail must not break at apostrophe/t: {:?}", c_runs[1].1.word_starts());

    // Spoken-text a11y_replace spanning the 255-char boundary runs before chunking without leaking or splitting.
    fn rep_view(s: &State, _: &mut Cx<State>) -> El {
        col().size(8000.0, 400.0).child(
            text(s.0.as_str()).key("rep").selectable(true).a11y_replace(250..261, "Hidden"),
        )
    }
    let raw_rep = format!("{}secret_word tail", "a".repeat(250));
    let expected_rep = format!("{}Hidden tail", "a".repeat(250));
    let mut rt_r = Runtime::new(State(raw_rep), rep_view, (8000.0, 400.0), Env::new(true, 1.0));
    rt_r.a11y_activate("Test");
    rt_r.frame(0.0);
    let _ = rt_r.a11y_update();
    assert_run_invariants(&rt_r, "rep", &expected_rep);
    assert_tree_free_of(&rt_r.accessibility_tree(), "secret_word");
    let tree_r = rt_r.accessibility_tree();
    let (_, r_runs) = text_runs_for(&tree_r, "rep");
    assert_eq!(r_runs.len(), 2);
    for (_, r) in &r_runs {
        assert!(r.character_lengths().len() <= 255);
    }
}

#[test]
fn geometry_lines_multibyte_utf8_word_starts_and_over_255_chunking() {
    let make_geo = |s: &str| {
        let chars = s.chars().count();
        vec![crate::el::TextGeometryLine {
            range: 0..s.len(),
            rect: [0.0, 0.0, chars as f32 * 8.0, 16.0],
            carets: (0..=chars).map(|k| k as f32 * 8.0).collect(),
        }]
    };

    let accent = "é alpha beta";
    let accent_lines = runs::geometry_lines(&make_geo(accent), accent, [10.0, 20.0], 1.0);
    assert_eq!(accent_lines.len(), 1);
    assert_eq!(accent_lines[0].word_starts, vec![1, 2, 7, 8]);

    let emoji = "🚀 hello world";
    let emoji_lines = runs::geometry_lines(&make_geo(emoji), emoji, [0.0, 0.0], 1.0);
    assert_eq!(emoji_lines.len(), 1);
    assert_eq!(emoji_lines[0].word_starts, vec![1, 2, 7, 8]);

    // >255-char multi-byte line splits cleanly with valid local word_starts and contiguous ranges.
    let long = format!("{} alpha beta", "é".repeat(254));
    let long_lines = runs::geometry_lines(&make_geo(&long), &long, [0.0, 0.0], 1.0);
    assert_eq!(long_lines.len(), 2);
    assert_eq!(long_lines[0].lengths.len(), 255);
    assert!(!long_lines[0].continues_line);
    assert_eq!(long_lines[0].word_starts, vec![254]);
    assert_eq!(long_lines[1].lengths.len(), 10);
    assert!(long_lines[1].continues_line);
    assert_eq!(long_lines[1].word_starts, vec![0, 5, 6]);
    assert_eq!(long_lines[0].range.start, 0);
    assert_eq!(long_lines[0].range.end, long_lines[1].range.start);
    assert_eq!(long_lines[1].range.end, long.len());
    assert_eq!(long_lines[1].positions[0], 0.0);
}

#[test]
fn grid_rows_300_col_chunks_at_255_without_duplicate_word_starts_and_maps_caret() {
    let row0 = format!("{} alpha beta gamma {}", "a".repeat(254), "z".repeat(28));
    assert_eq!(row0.len(), 300);

    struct GridState(String);
    fn view(r0: &GridState, _: &mut Cx<GridState>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        col().size(2500.0, 100.0).child(
            crate::el::grid(
                300,
                8.0,
                16.0,
                vec![
                    crate::el::GridRow::new(r0.0.as_str(), Vec::new(), style).into(),
                    crate::el::GridRow::new("second row", Vec::new(), style).into(),
                ],
            )
            .grid_caret(266, 0)
            .size(2400.0, 32.0)
            .key("term"),
        )
    }
    let mut rt = Runtime::new(GridState(row0.clone()), view, (2500.0, 100.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let tree = rt.accessibility_tree();
    let (node, runs) = text_runs_for(&tree, "term");
    assert_eq!(runs.len(), 3, "300-col row splits into 2 chunks plus 1 chunk for row 1");
    for (idx, (_, run)) in runs.iter().enumerate() {
        assert_eq!(run.text_direction(), Some(rune_a11y::TextDirection::LeftToRight));
        let lengths = run.character_lengths();
        assert!(lengths.len() <= 255, "run {idx} exceeded 255 chars: {}", lengths.len());
        assert_eq!(run.character_positions().unwrap().len(), lengths.len());
        assert_eq!(run.character_widths().unwrap().len(), lengths.len());
        let ws = run.word_starts();
        for w in ws.windows(2) {
            assert!(w[0] < w[1], "duplicate or unsorted word_starts on run {idx}: {ws:?}");
        }
        for &w in ws {
            assert!((w as usize) < lengths.len(), "word_start {w} out of bounds on run {idx}");
        }
    }
    assert_eq!(runs[0].1.previous_on_line(), None);
    assert_eq!(runs[0].1.next_on_line(), Some(runs[1].0));
    assert_eq!(runs[1].1.previous_on_line(), Some(runs[0].0));
    assert_eq!(runs[1].1.next_on_line(), None);
    assert_eq!(runs[2].1.previous_on_line(), None);
    assert_eq!(runs[2].1.next_on_line(), None);

    assert_eq!(runs[0].1.value(), Some(format!("{} ", "a".repeat(254)).as_str()));
    assert_eq!(runs[1].1.value(), Some(format!("alpha beta gamma {}\n", "z".repeat(28)).as_str()));
    assert_eq!(runs[2].1.value(), Some("second row"));
    assert_eq!(runs[1].1.word_starts(), &[0, 5, 6, 10, 11, 16, 17]);
    assert_eq!(runs[2].1.word_starts(), &[0, 6, 7]);

    let sel = node.text_selection().expect("grid caret selection");
    assert_eq!(sel.anchor, TextPosition { node: runs[1].0, character_index: 11 });
    assert_eq!(sel.focus, sel.anchor);
}

fn mount_grid_tree(
    cols: u16,
    rows: Vec<std::rc::Rc<crate::el::GridRow>>,
    caret: Option<(u16, u16)>,
) -> rune_a11y::TreeUpdate {
    struct State {
        cols: u16,
        rows: Vec<std::rc::Rc<crate::el::GridRow>>,
        caret: Option<(u16, u16)>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (w, h) = (f32::from(s.cols.max(1)) * 8.0, s.rows.len().max(1) as f32 * 16.0);
        let mut g = crate::el::grid(s.cols, 8.0, 16.0, s.rows.clone()).size(w, h).key("term");
        if let Some((c, r)) = s.caret { g = g.grid_caret(c, r); }
        col().size(w, h).child(g)
    }
    let vp = (f32::from(cols.max(1)) * 8.0, rows.len().max(1) as f32 * 16.0);
    let mut rt = Runtime::new(State { cols, rows, caret }, view, vp, Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    rt.accessibility_tree()
}

#[test]
fn grid_rows_reading_line_exposes_vector_box_drawing_and_preserves_pinned_cells() {
    use crate::{Color, Shape, TextStyle, el::GridRow};
    let style = TextStyle::new(14.0, 400.0);
    let box_shape = || Shape::new().stroke([[4.0, 0.0], [4.0, 8.0], [24.0, 8.0]], 1.0, Color::WHITE);
    let rows = vec![
        GridRow::new("    ", Vec::new(), style).shape(box_shape()).into(),
        GridRow::new("    ", Vec::new(), style).shape(box_shape()).reading_line("├── ").into(),
        GridRow::new("      hi  ", Vec::new(), style)
            .shape(box_shape())
            .reading_line(String::from("├──   hi"))
            .cell(4, 2, "漢", style, Color::WHITE)
            .into(),
        GridRow::new("visible", Vec::new(), style).reading_line("").cell(2, 1, "x", style, Color::WHITE).into(),
        GridRow::new("visible", Vec::new(), style).reading_line("").into(),
    ];
    let tree = mount_grid_tree(10, rows, Some((5, 2)));
    let (node, runs) = text_runs_for(&tree, "term");
    assert_eq!(runs.len(), 5);
    assert_eq!(runs[0].1.value(), Some("\n"));
    assert_eq!(runs[1].1.value(), Some("├──\n"));
    assert_eq!(runs[1].1.character_lengths(), &[3, 3, 3, 1]);
    assert_eq!(runs[1].1.character_positions(), Some([0.0, 8.0, 16.0, 24.0].as_slice()));
    assert_eq!(runs[1].1.character_widths(), Some([8.0, 8.0, 8.0, 0.0].as_slice()));
    assert_eq!(runs[2].1.value(), Some("├── 漢hi\n"));
    assert_eq!(runs[2].1.character_positions(), Some([0.0, 8.0, 16.0, 24.0, 32.0, 48.0, 56.0, 64.0].as_slice()));
    assert_eq!(runs[2].1.character_widths(), Some([8.0, 8.0, 8.0, 8.0, 16.0, 8.0, 8.0, 0.0].as_slice()));
    assert_eq!(runs[3].1.value(), Some("  x\n"));
    assert_eq!(runs[4].1.value(), Some(""));
    assert!(runs[4].1.character_lengths().is_empty());
    let sel = node.text_selection().expect("caret on pinned wide cell");
    assert_eq!(sel.anchor, TextPosition { node: runs[2].0, character_index: 4 });
    assert_eq!(sel.focus, sel.anchor);
}

#[test]
fn grid_rows_wrapped_wide_combining_mark_trailing_spaces_caret_and_wrap_spacer() {
    use crate::{Color, TextStyle, el::GridRow};
    let style = TextStyle::new(14.0, 400.0);

    // Subcase A: wide cell + combining mark at margin, before margin, and unwrapped `\n` position.
    let tree_a = mount_grid_tree(
        10,
        vec![
            GridRow::new("abcdefgh  ", Vec::new(), style).cell(8, 2, "漢\u{0301}", style, Color::WHITE).wraps(true).into(),
            GridRow::new("abcdefgh  ", Vec::new(), style).cell(8, 2, "漢\u{0301}", style, Color::WHITE).into(),
            GridRow::new("ab  ", Vec::new(), style).cell(2, 2, "漢\u{0301}", style, Color::WHITE).wraps(true).into(),
            GridRow::new("next", Vec::new(), style).into(),
        ],
        None,
    );
    let (_, runs_a) = text_runs_for(&tree_a, "term");
    assert_eq!(runs_a[0].1.value(), Some("abcdefgh漢\u{0301}"));
    assert_eq!(runs_a[0].1.character_positions(), Some([0.0, 8.0, 16.0, 24.0, 32.0, 40.0, 48.0, 56.0, 64.0, 64.0].as_slice()));
    assert_eq!(runs_a[0].1.character_widths(), Some([8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 16.0, 0.0].as_slice()));
    assert_eq!(runs_a[1].1.value(), Some("abcdefgh漢\u{0301}\n"));
    assert_eq!(runs_a[1].1.character_positions().unwrap()[10], 80.0);
    assert_eq!(runs_a[1].1.character_widths().unwrap()[10], 0.0);
    assert_eq!(runs_a[2].1.value(), Some("ab漢\u{0301}      "));
    assert_eq!(runs_a[2].1.character_positions().unwrap()[4], 32.0);
    assert_eq!(runs_a[2].1.character_widths().unwrap()[4], 8.0);

    // Subcase B: caret in wrapped trailing spaces, unwrapped caret clamped before `\n`, and `char_at`.
    let make_b = || vec![
        GridRow::new("echo    ", Vec::new(), style).wraps(true).into(),
        GridRow::new("echo    ", Vec::new(), style).into(),
        GridRow::new("z", Vec::new(), style).into(),
    ];
    let tree_bw = mount_grid_tree(8, make_b(), Some((6, 0)));
    let (node_bw, runs_bw) = text_runs_for(&tree_bw, "term");
    assert_eq!(runs_bw[0].1.value(), Some("echo    "));
    let sel_bw = node_bw.text_selection().expect("wrapped trailing-space caret");
    assert_eq!(sel_bw.anchor, TextPosition { node: runs_bw[0].0, character_index: 6 });
    assert_eq!(sel_bw.focus, sel_bw.anchor);

    let tree_bu = mount_grid_tree(8, make_b(), Some((6, 1)));
    let (node_bu, runs_bu) = text_runs_for(&tree_bu, "term");
    assert_eq!(runs_bu[1].1.value(), Some("echo\n"));
    let sel_bu = node_bu.text_selection().expect("unwrapped clamped caret");
    assert_eq!(sel_bu.anchor, TextPosition { node: runs_bu[1].0, character_index: 4 });
    assert_eq!(sel_bu.focus, sel_bu.anchor);

    assert_eq!(GridRow::char_at(&[(0, 1), (8, 2), (8, 0), (10, 1)], 8), 1);
    assert_eq!(GridRow::char_at(&[(0, 1), (8, 2), (8, 0), (10, 1)], 9), 1);
    assert_eq!(GridRow::char_at(&[(0, 1), (8, 2), (8, 0), (10, 1)], 10), 3);
    assert_eq!(GridRow::char_at(&[(u16::MAX, 2)], u16::MAX), 1);

    // Subcase C: `wrap_spacer` omits col `cols - 1` while keeping `2..cols-1`, plus full-row & 0-col.
    let tree_c = mount_grid_tree(
        5,
        vec![
            GridRow::new("ab", Vec::new(), style).wraps(true).wrap_spacer().into(),
            GridRow::new("abcde", Vec::new(), style).wraps(true).wrap_spacer().into(),
            GridRow::new("  ", Vec::new(), style).cell(0, 2, "漢", style, Color::WHITE).into(),
        ],
        Some((4, 0)),
    );
    let (node_c, runs_c) = text_runs_for(&tree_c, "term");
    assert_eq!(runs_c[0].1.value(), Some("ab  "));
    assert_eq!(runs_c[0].1.character_positions(), Some([0.0, 8.0, 16.0, 24.0].as_slice()));
    assert_eq!(runs_c[0].1.character_widths(), Some([8.0, 8.0, 8.0, 8.0].as_slice()));
    assert_eq!(runs_c[1].1.value(), Some("abcde"));
    assert_eq!(runs_c[2].1.value(), Some("漢"));
    let sel_c = node_c.text_selection().expect("wrap_spacer caret");
    assert_eq!(sel_c.anchor, TextPosition { node: runs_c[0].0, character_index: 4 });
    assert_eq!(sel_c.focus, sel_c.anchor);

    let tree_z = mount_grid_tree(0, vec![GridRow::new("", Vec::new(), style).wraps(true).wrap_spacer().into()], Some((0, 0)));
    let (node_z, runs_z) = text_runs_for(&tree_z, "term");
    assert_eq!(runs_z.len(), 1);
    assert_eq!(runs_z[0].1.value(), Some(""));
    let sel_z = node_z.text_selection().expect("0-col caret");
    assert_eq!(sel_z.anchor, TextPosition { node: runs_z[0].0, character_index: 0 });
}
