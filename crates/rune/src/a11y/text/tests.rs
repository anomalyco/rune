use std::borrow::Cow;

use accesskit::{Action as Ak, ActionData, ActionRequest, Node as AkNode, Role, TextPosition, TextSelection as AkSel, TreeId};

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

fn text_runs_for<'a>(tree: &'a accesskit::TreeUpdate, key: &str) -> (&'a AkNode, Vec<(accesskit::NodeId, &'a AkNode)>) {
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