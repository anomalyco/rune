use super::*;
use crate::{Color, Env, Runtime, Span, TextEdit, TextStyle, col, el, text, text_input};

fn element_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

/// Scans across the horizontal midline of `rect` collecting distinct non-empty lookup words in
/// left-to-right order.
fn scan_words_in_rect<S: 'static>(rt: &Runtime<S>, rect: [f32; 4]) -> Vec<LookupWord> {
    let mut found: Vec<LookupWord> = Vec::new();
    let y = rect[1] + rect[3] * 0.5;
    let steps = (rect[2].ceil() as usize).max(1) * 2;
    for step in 0..=steps {
        let x = rect[0] + (step as f32) * 0.5;
        if let Some(hit) = rt.core().word_at_point(x, y)
            && found.last().is_none_or(|prev| prev.word != hit.word)
        {
            found.push(hit);
        }
    }
    found
}

#[test]
fn word_at_point_extracts_words_baseline_and_font_size_from_visible_text() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col()
                .size(320.0, 120.0)
                .padding(10.0)
                .child(
                    text("hello wonderful world")
                        .key("msg")
                        .font(TextStyle::new(16.0, 400.0))
                        .selectable(true),
                )
                .child(
                    text("plain static label")
                        .key("label")
                        .font(TextStyle::new(14.0, 400.0))
                        .spans([Span::new(6, 12).size(22.0)]),
                )
        },
        (320.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let msg_rect = element_rect(&rt, "msg");
    let msg_words = scan_words_in_rect(&rt, msg_rect);
    let names: Vec<&str> = msg_words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(names, vec!["hello", "wonderful", "world"]);
    for hit in &msg_words {
        assert!((hit.font_size - 16.0).abs() < 0.01, "font_size={}", hit.font_size);
        assert!(
            hit.baseline_origin[0] >= msg_rect[0] - 1.0
                && hit.baseline_origin[0] <= msg_rect[0] + msg_rect[2] + 1.0,
            "baseline_x={} outside {:?}",
            hit.baseline_origin[0],
            msg_rect,
        );
        assert!(
            hit.baseline_origin[1] > msg_rect[1] && hit.baseline_origin[1] <= msg_rect[1] + msg_rect[3] + 1.0,
            "baseline_y={} outside {:?}",
            hit.baseline_origin[1],
            msg_rect,
        );
    }
    assert!(
        msg_words[0].baseline_origin[0] < msg_words[1].baseline_origin[0]
            && msg_words[1].baseline_origin[0] < msg_words[2].baseline_origin[0],
        "words should advance monotonically left to right: {msg_words:?}",
    );

    // Non-selectable visible text also supports Look Up and reports inline span font sizes.
    let label_rect = element_rect(&rt, "label");
    let label_words = scan_words_in_rect(&rt, label_rect);
    let label_names: Vec<&str> = label_words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(label_names, vec!["plain", "static", "label"]);
    assert!((label_words[0].font_size - 14.0).abs() < 0.01);
    assert!((label_words[1].font_size - 22.0).abs() < 0.01);
    assert!((label_words[2].font_size - 14.0).abs() < 0.01);
}

/// Returns the measured view-space `[x0, y0, x1, y1]` box of `needle` inside the text node
/// keyed by `key`.
fn substring_box<S: 'static>(rt: &Runtime<S>, key: &str, needle: &str) -> [f32; 4] {
    let core = rt.core();
    let (idx, node) = core
        .tree
        .nodes
        .iter()
        .enumerate()
        .find(|(_, n)| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing text node {key:?}"));
    let spec = node.text().expect("node must be text");
    let text = spec.content_str();
    let start = text
        .find(needle)
        .unwrap_or_else(|| panic!("missing substring {needle:?} in {text:?}"));
    let end = start + needle.len();
    let flow = node.text_layout().expect("text layout").view();
    let s = core.env.scale;
    let z = core.paint.drawn_scale.get(idx).copied().unwrap_or(1.0).max(1e-4);
    let px = s / z;
    let rect = core.drawn_box(idx);
    let [ox, oy] = super::super::links::origin(core.tree.tables.node_inset(node), spec, flow, rect, s, z);
    let (bb, _) = flow
        .range_boxes(start, end, false)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing range box for {needle:?}"));
    [
        ox + bb.x0 / px,
        oy + bb.y0 / px,
        ox + bb.x1 / px,
        oy + bb.y1 / px,
    ]
}

#[test]
fn word_at_point_handles_multibyte_utf8_and_skips_punctuation_and_spaces() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col()
                .size(400.0, 100.0)
                .padding(8.0)
                .child(
                    text("café,   naïve — Привет!")
                        .key("utf8")
                        .font(TextStyle::new(15.0, 400.0))
                        .selectable(true),
                )
        },
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rect = element_rect(&rt, "utf8");
    let words = scan_words_in_rect(&rt, rect);
    let names: Vec<&str> = words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(names, vec!["café", "naïve", "Привет"]);

    // Probe measured midpoints and near-edge interiors of every whitespace/punctuation gap
    // (including the `" — "` gap) to guarantee clicks in gaps never snap to adjacent words.
    for gap in [",   ", " — ", "!"] {
        let g = substring_box(&rt, "utf8", gap);
        let mid_y = (g[1] + g[3]) * 0.5;
        let mid_x = (g[0] + g[2]) * 0.5;
        let left_edge_x = (g[0] + 0.05).min(mid_x);
        let right_edge_x = (g[2] - 0.05).max(mid_x);
        for (label, x) in [("left", left_edge_x), ("mid", mid_x), ("right", right_edge_x)] {
            assert_eq!(
                rt.core().word_at_point(x, mid_y),
                None,
                "gap {gap:?} ({label} x={x:.2}, box={g:?}) should produce None",
            );
        }
    }

    // Trailing glyph halves inside each word must still resolve to that word.
    for word in ["café", "naïve", "Привет"] {
        let w = substring_box(&rt, "utf8", word);
        let mid_y = (w[1] + w[3]) * 0.5;
        let trailing_x = (w[2] - 0.25).max((w[0] + w[2]) * 0.5);
        assert_eq!(
            rt.core().word_at_point(trailing_x, mid_y).map(|hit| hit.word),
            Some(word.to_owned()),
            "trailing edge inside {word:?} (x={trailing_x:.2}, box={w:?}) should resolve that word",
        );
    }

    assert!(!is_lookup_word(""));
    assert!(!is_lookup_word("   "));
    assert!(!is_lookup_word(".,!—"));
    assert!(is_lookup_word("café"));
}

#[test]
fn word_at_point_extracts_from_non_secure_text_input_and_ignores_empty_placeholder() {
    struct State {
        filled: TextEdit,
        empty: TextEdit,
    }
    let state = State {
        filled: TextEdit::new("alpha beta"),
        empty: TextEdit::new(""),
    };
    let mut rt = Runtime::new(
        state,
        |s: &State, _| {
            let style = TextStyle::new(15.0, 400.0);
            col()
                .size(320.0, 120.0)
                .padding(8.0)
                .child(text_input(&s.filled, style).key("filled").w_full().single_line())
                .child(
                    text_input(&s.empty, style)
                        .key("empty")
                        .w_full()
                        .single_line()
                        .placeholder("placeholder words", Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 }),
                )
        },
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let filled_rect = element_rect(&rt, "filled");
    let words = scan_words_in_rect(&rt, filled_rect);
    let names: Vec<&str> = words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    assert!((words[0].font_size - 15.0).abs() < 0.01);

    // Tapping empty space far to the right inside the wide input must not match the last word.
    let far_right_x = filled_rect[0] + filled_rect[2] - 4.0;
    let mid_y = filled_rect[1] + filled_rect[3] * 0.5;
    assert_eq!(rt.core().word_at_point(far_right_x, mid_y), None);

    // Empty input with placeholder text must return None.
    let empty_rect = element_rect(&rt, "empty");
    assert!(scan_words_in_rect(&rt, empty_rect).is_empty());
}

#[test]
fn word_at_point_never_leaks_secure_or_redacted_text_or_inputs() {
    struct Secrets {
        masked: TextEdit,
        revealed: TextEdit,
    }
    let secrets = Secrets {
        masked: TextEdit::new("hunter2 secret").secure(),
        revealed: TextEdit::new("visible secret").secure(),
    };
    let mut rt = Runtime::new(
        secrets,
        |s: &Secrets, _| {
            let style = TextStyle::new(15.0, 400.0);
            col()
                .size(320.0, 220.0)
                .padding(8.0)
                .child(text_input(&s.masked, style).key("masked_input").w_full().single_line())
                .child(
                    text_input(&s.revealed, style)
                        .key("revealed_input")
                        .w_full()
                        .single_line()
                        .secure()
                        .revealed(true),
                )
                .child(text("topsecret token").key("redacted_leaf").font(style).secure())
                .child(
                    text("revealed token")
                        .key("revealed_leaf")
                        .font(style)
                        .secure()
                        .revealed(true),
                )
                .child(
                    col()
                        .key("secure_box")
                        .secure()
                        .child(text("inherited secret").key("secure_child").font(style)),
                )
        },
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for key in [
        "masked_input",
        "revealed_input",
        "redacted_leaf",
        "revealed_leaf",
        "secure_child",
    ] {
        let rect = element_rect(&rt, key);
        assert!(
            scan_words_in_rect(&rt, rect).is_empty(),
            "secure/redacted element {key:?} must never expose words to macOS Look Up",
        );
    }
}

#[test]
fn word_at_point_handles_out_of_bounds_non_finite_hidden_inert_and_occluded_text() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            let style = TextStyle::new(15.0, 400.0);
            col()
                .size(300.0, 160.0)
                .child(text("hidden word").key("hidden").font(style).hidden(true))
                .child(text("transparent word").key("zero_op").font(style).opacity(0.0))
                .child(col().inert().child(text("inert word").key("inert_text").font(style)))
                .child(
                    el()
                        .size(200.0, 30.0)
                        .child(text("covered word").key("covered").font(style).selectable(true))
                        .child(
                            el()
                                .key("cover")
                                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                                .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }),
                        ),
                )
        },
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Out-of-bounds and non-finite coordinates return None.
    assert_eq!(rt.core().word_at_point(-5.0, 10.0), None);
    assert_eq!(rt.core().word_at_point(10.0, -5.0), None);
    assert_eq!(rt.core().word_at_point(350.0, 10.0), None);
    assert_eq!(rt.core().word_at_point(10.0, 200.0), None);
    assert_eq!(rt.core().word_at_point(f32::NAN, 10.0), None);
    assert_eq!(rt.core().word_at_point(10.0, f32::INFINITY), None);

    // Every point across the viewport must return None because every text is hidden,
    // zero-opacity, inert, or opaquely covered.
    for y_step in 0..32 {
        let y = y_step as f32 * 5.0 + 2.0;
        for x_step in 0..60 {
            let x = x_step as f32 * 5.0 + 2.0;
            assert_eq!(
                rt.core().word_at_point(x, y),
                None,
                "unexpected lookup hit at ({x}, {y}) over hidden/inert/occluded texts",
            );
        }
    }
}

#[test]
fn positioned_text_lookup_trims_uncopied_and_secure_ancestors_suppress_highlight_boxes() {
    use crate::{PositionedText, TextHighlight, positioned_text};

    let raw = "éhelloé";
    let rects: Vec<[f32; 4]> = raw
        .chars()
        .enumerate()
        .map(|(k, _)| [10.0 + k as f32 * 10.0, 10.0, 10.0, 20.0])
        .collect();
    let page = PositionedText::new(raw, rects).view_box(200.0, 60.0);

    let mut rt = Runtime::new(
        page,
        |page: &PositionedText, _| {
            let style = TextStyle::new(15.0, 400.0);
            col()
                .size(320.0, 260.0)
                .child(
                    positioned_text(page)
                        .key("pos")
                        .size(200.0, 60.0)
                        .uncopied(0..1)
                        .uncopied(8..9),
                )
                .child(
                    text("éhelloé")
                        .key("plain_uncopied")
                        .font(style)
                        .uncopied(0..1)
                        .uncopied(8..9),
                )
                .child(
                    col().key("sec_wrap").secure().child(
                        text("secret word")
                            .key("sec_child")
                            .font(style)
                            .text_highlight(TextHighlight::new(0..6, Color::WHITE).key("sec-mark")),
                    ),
                )
                .child(
                    text("public word")
                        .key("pub_text")
                        .font(style)
                        .text_highlight(TextHighlight::new(100..110, Color::WHITE).key("dup-mark"))
                        .text_highlight(TextHighlight::new(0..6, Color::WHITE).key("dup-mark")),
                )
                .child(
                    col().key("unmount_wrap").child(
                        text("gone word")
                            .key("gone_text")
                            .font(style)
                            .text_highlight(TextHighlight::new(0..4, Color::WHITE).key("gone-mark")),
                    ),
                )
                .child(
                    text("live word")
                        .key("gone_live")
                        .font(style)
                        .text_highlight(TextHighlight::new(0..4, Color::WHITE).key("gone-mark")),
                )
        },
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // PositionedText trims leading/trailing uncopied ranges (including mid-UTF-8 offsets).
    let pos_rect = element_rect(&rt, "pos");
    let pos_y = pos_rect[1] + 20.0;
    assert_eq!(rt.core().word_at_point(pos_rect[0] + 15.0, pos_y), None);
    assert_eq!(
        rt.core().word_at_point(pos_rect[0] + 45.0, pos_y).map(|h| h.word),
        Some("hello".to_owned()),
    );
    assert_eq!(rt.core().word_at_point(pos_rect[0] + 75.0, pos_y), None);

    // Regular text also trims mid-UTF-8 uncopied ranges without panicking.
    let plain_rect = element_rect(&rt, "plain_uncopied");
    let plain_words: Vec<String> = scan_words_in_rect(&rt, plain_rect)
        .into_iter()
        .map(|h| h.word)
        .collect();
    assert_eq!(plain_words, vec!["hello"]);

    let node_idx = |core: &RuntimeCore, key: &str| {
        core.tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key:?}"))
    };

    let (gone_wrap_idx, gone_live_idx) = {
        let core = rt.core();
        let pos_idx = node_idx(core, "pos");
        let plain_idx = node_idx(core, "plain_uncopied");
        assert_eq!(core.unit_in(pos_idx, 3, Unit::Word), (2, 7));
        assert_eq!(core.unit_in(plain_idx, 3, Unit::Word), (2, 7));

        let sec_wrap_idx = node_idx(core, "sec_wrap");
        let sec_idx = node_idx(core, "sec_child");
        let pub_idx = node_idx(core, "pub_text");
        let gone_wrap_idx = node_idx(core, "unmount_wrap");
        let gone_idx = node_idx(core, "gone_text");
        let gone_live_idx = node_idx(core, "gone_live");

        // `sec_child` is not marked `.secure()` itself; `prepare_text` sets `redacted` and
        // `secure_revealed` on inherited `.secure()` descendants for `Keep::Secret` cache
        // isolation, so `is_secure()` is true on the live node while `a11y.secure` stays false.
        let sec_node = &core.tree.nodes[sec_idx];
        assert!(sec_node.cold.get().is_none_or(|c| !c.a11y.secure));
        assert!(sec_node.in_secure());
        assert!(sec_node.text().is_some_and(|t| t.redacted && t.cold.secure_revealed));
        let sec_target = sec_node.target;
        // Clear `sec_child`'s own `IN_SECURE` and `redacted` bits on a cloned prefix so the
        // `*_in` slice helpers also exercise ancestor-only `node_is_secure_in` walking.
        let mut prefix = core.tree.nodes[..=sec_idx].to_vec();
        prefix[sec_idx].flags.set(crate::runtime::types::NodeFlags::IN_SECURE, false);
        prefix[sec_idx].text_mut().expect("sec_child text").redacted = false;
        assert!(!prefix[sec_idx].in_secure() && !prefix[sec_idx].is_secure());
        assert!(!std::ptr::eq(prefix.as_slice(), core.tree.nodes.as_slice()));

        assert!(core.highlight_boxes(sec_idx, sec_target).is_empty());
        assert!(core.highlight_boxes_in(&prefix, sec_idx, sec_target, 1.0).is_empty());
        assert_eq!(core.highlight_inline_target_in(&core.tree.nodes, None, "sec-mark"), None);
        assert_eq!(core.highlight_inline_target_in(&prefix, None, "sec-mark"), None);
        assert_eq!(core.highlight_target_in(&core.tree.nodes, None, "sec-mark"), None);
        assert_eq!(core.highlight_target_in(&prefix, None, "sec-mark"), None);
        assert_eq!(core.highlight_target_in_subtree(sec_wrap_idx, "sec-mark"), None);
        assert_eq!(core.find_highlight_box("sec-mark"), None);

        // `find_highlight_box` skips an earlier empty/out-of-range highlight with the same key.
        let (found_idx, dup_box) = core
            .find_highlight_box("dup-mark")
            .expect("second matching highlight with the same key must resolve");
        assert_eq!(found_idx, pub_idx);
        assert!(dup_box[2] > dup_box[0] && dup_box[3] > dup_box[1], "dup_box={dup_box:?}");

        assert_eq!(core.find_highlight_box("gone-mark").map(|(i, _)| i), Some(gone_idx));
        (gone_wrap_idx, gone_live_idx)
    };

    // Unmounting an ancestor hides its descendant highlight so `find_highlight_box` moves on.
    let gone_wrap_id = rt.core().tree.nodes[gone_wrap_idx].id;
    rt.core_mut().scene.unmount(gone_wrap_id);
    assert_eq!(rt.core().find_highlight_box("gone-mark").map(|(i, _)| i), Some(gone_live_idx));
}
