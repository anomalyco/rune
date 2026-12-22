//! Differential and reuse tests for `TextLayoutScratch`, SWAR `stream_svg_ws_into`, and
//! `trim_trailing_default_ws`.

use std::rc::Rc;

use crate::compile::defs::DefsTable;
use crate::compile::style::InheritedStyle;
use crate::css::Stylesheet;
use crate::limits::CompileBudget;
use crate::xml::{NodeId, NsKind, XmlDoc};

use super::super::{FontSet, TextCompileScratch};
use super::{
    SpanRun, WsStreamState, collapse_svg_ws_into, collect_text_runs_into, compile_text_element,
    stream_svg_ws_into, trim_trailing_default_ws,
};

fn ref_stream_svg_ws(raw: &str, preserve: bool, state: &mut WsStreamState) -> String {
    if preserve {
        let out = raw.replace(['\r', '\n', '\t'], " ");
        if let Some(last) = out.chars().next_back() {
            state.started_non_ws = true;
            state.prev_was_ws = last == ' ';
        }
        return out;
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n') {
            continue;
        }
        if ch == ' ' || ch == '\t' {
            if state.started_non_ws && !state.prev_was_ws {
                out.push(' ');
                state.prev_was_ws = true;
            }
        } else {
            out.push(ch);
            state.started_non_ws = true;
            state.prev_was_ws = false;
        }
    }
    out
}

fn ref_trim_trailing(runs: &mut Vec<(String, bool)>) {
    while let Some((text, preserve)) = runs.last_mut() {
        if *preserve {
            break;
        }
        let trimmed = text.trim_end_matches(' ').len();
        if trimmed == text.len() {
            break;
        }
        text.truncate(trimmed);
        if text.is_empty() {
            runs.pop();
        } else {
            break;
        }
    }
}

fn next_u64(seed: &mut u64) -> u64 {
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    x
}

fn find_el_by_id(doc: &XmlDoc, tag: &str, want: &str) -> NodeId {
    (0..doc.nodes.len() as NodeId)
        .find(|&id| {
            matches!(doc.element_tag(id), Some((NsKind::Svg, t)) if t == tag)
                && doc.attr(id, "id") == Some(want)
        })
        .expect("element with requested id")
}

#[test]
fn fresh_text_compile_scratch_layout_is_const_and_zero_alloc() {
    const fn make_empty() -> TextCompileScratch {
        TextCompileScratch::new()
    }
    for scratch in [make_empty(), TextCompileScratch::default()] {
        assert_eq!(scratch.layout.runs.capacity(), 0);
        assert_eq!(scratch.layout.text_arena.capacity(), 0);
        assert_eq!(scratch.layout.chunk_items.capacity(), 0);
        assert_eq!(scratch.layout.chunks.capacity(), 0);
        assert_eq!(scratch.layout.ancestors.capacity(), 0);
        assert_eq!(scratch.layout.stack.capacity(), 0);
        assert!(scratch.layout.css_scratch.is_none());
        assert!(!format!("{scratch:?}").is_empty());
    }
}

#[test]
fn stream_svg_ws_into_matches_reference_across_controls_crlf_and_utf8() {
    let mut cases: Vec<String> = [
        "", " ", "\t", "\r", "\n", "\r\n", "\n\r", "\r\n\t ", "a", "a\nb", "a\r\nb", "  a   b  ",
        "1234567", "12345678", "123456789", "1234567\n8", "12345678\r\n9", "\t2345678", "       8",
        "abcdefghijklmno ", "abcdefghijklmno\t", "1234567é", "123456🦀 ",
        "café \t naïve\r\n日本語  🦀🚀\u{00a0}\u{2003}end",
        "0123456789abcdef\r\n\t ghijklmnopqrstuvwxyz",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    for b in 0u8..=0x20 {
        let ch = char::from(b);
        cases.push(ch.to_string());
        cases.push(format!("abcdefg{ch}hijklmno"));
        cases.push(format!(" {ch}\r\n\t{ch} "));
    }

    for raw in &cases {
        for preserve in [false, true] {
            for started in [false, true] {
                for prev_ws in [false, true] {
                    let mut rs = WsStreamState { started_non_ws: started, prev_was_ws: prev_ws };
                    let mut fs = WsStreamState { started_non_ws: started, prev_was_ws: prev_ws };
                    let expected = ref_stream_svg_ws(raw, preserve, &mut rs);
                    let mut arena = String::from("PREFIX:");
                    let range = stream_svg_ws_into(raw, preserve, &mut fs, &mut arena);
                    assert!(arena.starts_with("PREFIX:"));
                    assert_eq!(&arena[range], expected.as_str(), "raw={raw:?} preserve={preserve}");
                    assert_eq!((fs.started_non_ws, fs.prev_was_ws), (rs.started_non_ws, rs.prev_was_ws));
                }
            }
            let mut rs = WsStreamState::default();
            let mut expected = ref_stream_svg_ws(raw, preserve, &mut rs);
            if !preserve {
                expected.truncate(expected.trim_end_matches(' ').len());
            }
            let mut arena = String::from("P:");
            let range = collapse_svg_ws_into(raw, preserve, &mut arena);
            assert_eq!(&arena[range], expected.as_str());
        }
    }
}

#[test]
fn stream_svg_ws_into_multi_span_carry_and_trim_match_reference() {
    let alphabet = [
        "a", "z", " ", "\t", "\r", "\n", "\x00", "\x0b", "\x0c", "\x1f", "é", "中", "🦀",
        "\u{00a0}", "12345678",
    ];
    let default_style = Rc::new(InheritedStyle::root([0, 0, 0, 255]));
    let mut preserve_base = InheritedStyle::root([0, 0, 0, 255]);
    preserve_base.xml_space_preserve = true;
    let preserve_style = Rc::new(preserve_base);

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut arena = String::new();
    let mut runs = Vec::new();
    for _ in 0..250 {
        arena.clear();
        runs.clear();
        let mut ref_runs = Vec::new();
        let mut rs = WsStreamState::default();
        let mut fs = WsStreamState::default();
        let span_count = 1 + (next_u64(&mut seed) as usize % 6);
        for _ in 0..span_count {
            let preserve = (next_u64(&mut seed) & 1) == 1;
            let tok_count = next_u64(&mut seed) as usize % 18;
            let mut raw = String::new();
            for _ in 0..tok_count {
                raw.push_str(alphabet[next_u64(&mut seed) as usize % alphabet.len()]);
            }
            let exp = ref_stream_svg_ws(&raw, preserve, &mut rs);
            let range = stream_svg_ws_into(&raw, preserve, &mut fs, &mut arena);
            assert_eq!(&arena[range.clone()], exp.as_str());
            if !exp.is_empty() {
                ref_runs.push((exp, preserve));
                let style = if preserve { Rc::clone(&preserve_style) } else { Rc::clone(&default_style) };
                runs.push(SpanRun { text_range: range, style, new_x: None, new_y: None, dx: 0.0, dy: 0.0 });
            }
        }
        ref_trim_trailing(&mut ref_runs);
        trim_trailing_default_ws(&mut runs, &mut arena);
        let got: Vec<&str> = runs.iter().map(|r| &arena[r.text_range.clone()]).collect();
        let want: Vec<&str> = ref_runs.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(got, want);
        assert_eq!(arena.len(), want.iter().map(|s| s.len()).sum::<usize>());
    }

    // Trimming stops without truncating sentinel bytes past the last run's end.
    arena.clear();
    arena.push_str("Hi   KEEP");
    runs.clear();
    runs.push(SpanRun { text_range: 0..5, style: default_style, new_x: None, new_y: None, dx: 0.0, dy: 0.0 });
    trim_trailing_default_ws(&mut runs, &mut arena);
    assert_eq!(runs[0].text_range, 0..2);
    assert_eq!(arena, "Hi   KEEP");
}

#[test]
fn warm_text_compile_scratch_reuses_buffers_across_elements_and_errors() {
    let long_body = "word ".repeat(36);
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="80">
            <style>.hi {{ fill: #f00; }} .lo {{ stroke: #00f; }}</style>
            <defs><text id="d">ref</text></defs>
            <text id="long" x="4" y="20">  <tspan class="hi" style="/* c */ stroke:#0f0">{long_body}</tspan><tspan x="8" class="lo">tail</tspan> <tref href="#d"/> </text>
            <text id="short" x="4" y="40"><tspan class="hi">ok</tspan></text>
            <text id="empty"/>
            <foreignObject id="fo" x="0" y="0" width="100" height="40">  Hello &#10;&#9; world  </foreignObject>
        </svg>"##
    );
    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(&svg, &mut budget).expect("parse svg");
    let defs = DefsTable::build(&doc);
    let sheet = Stylesheet::from_doc(&doc, &mut budget).expect("parse css");
    let style = InheritedStyle::root([0, 0, 0, 255]);
    let vp = [200.0, 80.0];
    let long_id = find_el_by_id(&doc, "text", "long");
    let short_id = find_el_by_id(&doc, "text", "short");
    let empty_id = find_el_by_id(&doc, "text", "empty");
    let fo_id = find_el_by_id(&doc, "foreignObject", "fo");

    let mut scratch = TextCompileScratch::new();
    collect_text_runs_into(
        &doc, &sheet, &defs, long_id, &[doc.root, long_id], &style, vp, &mut budget, &mut scratch.layout,
    )
    .expect("collect long");
    assert!(scratch.layout.runs.capacity() > 0 && scratch.layout.text_arena.capacity() > 0);
    assert!(scratch.layout.ancestors.capacity() > 0 && scratch.layout.stack.capacity() > 0);
    assert!(scratch.layout.css_scratch.is_some());
    assert!(scratch.layout.ancestors.is_empty() && scratch.layout.stack.is_empty());
    let caps = (
        scratch.layout.runs.capacity(),
        scratch.layout.text_arena.capacity(),
        scratch.layout.ancestors.capacity(),
        scratch.layout.stack.capacity(),
    );
    let ptrs = (scratch.layout.runs.as_ptr(), scratch.layout.text_arena.as_ptr());

    collect_text_runs_into(
        &doc, &sheet, &defs, short_id, &[doc.root, short_id], &style, vp, &mut budget, &mut scratch.layout,
    )
    .expect("collect short");
    assert_eq!(scratch.layout.runs.len(), 1);
    assert_eq!(&scratch.layout.text_arena[scratch.layout.runs[0].text_range.clone()], "ok");
    assert_eq!(
        (
            scratch.layout.runs.capacity(),
            scratch.layout.text_arena.capacity(),
            scratch.layout.ancestors.capacity(),
            scratch.layout.stack.capacity(),
        ),
        caps
    );
    assert_eq!((scratch.layout.runs.as_ptr(), scratch.layout.text_arena.as_ptr()), ptrs);
    assert!(scratch.layout.css_scratch.is_some());

    collect_text_runs_into(
        &doc, &sheet, &defs, empty_id, &[doc.root, empty_id], &style, vp, &mut budget, &mut scratch.layout,
    )
    .expect("collect empty");
    assert!(scratch.layout.runs.is_empty() && scratch.layout.text_arena.is_empty());
    assert_eq!(scratch.layout.text_arena.capacity(), caps.1);

    let mut tight = CompileBudget::root();
    tight.max_css_match_work = 0;
    assert!(
        collect_text_runs_into(
            &doc, &sheet, &defs, short_id, &[doc.root, short_id], &style, vp, &mut tight, &mut scratch.layout,
        )
        .is_err()
    );
    assert!(
        scratch.layout.runs.is_empty()
            && scratch.layout.text_arena.is_empty()
            && scratch.layout.ancestors.is_empty()
            && scratch.layout.stack.is_empty()
    );
    assert_eq!(scratch.layout.text_arena.capacity(), caps.1);

    let empty_fonts = FontSet::new();
    let none = compile_text_element(
        &doc, &sheet, &defs, long_id, &[doc.root, long_id], &style, vp, &empty_fonts, &mut scratch, &mut budget,
    )
    .expect("empty fonts");
    assert!(none.is_empty());

    let font_path = format!("{}/../rune-text-fonts/assets/Inter-Regular.ttf", env!("CARGO_MANIFEST_DIR"));
    if let Ok(bytes) = std::fs::read(font_path) {
        let mut fonts = FontSet::new();
        fonts.add_font_bytes(bytes).expect("load font");
        let g_long = compile_text_element(
            &doc, &sheet, &defs, long_id, &[doc.root, long_id], &style, vp, &fonts, &mut scratch, &mut budget,
        )
        .expect("compile long");
        assert!(!g_long.is_empty());
        assert!(scratch.layout.chunk_items.capacity() > 0 && scratch.layout.chunks.capacity() > 0);
        assert!(scratch.layout.chunk_items.is_empty() && scratch.layout.chunks.is_empty());
        let chunk_caps = (scratch.layout.chunk_items.capacity(), scratch.layout.chunks.capacity());

        let g_short = compile_text_element(
            &doc, &sheet, &defs, short_id, &[doc.root, short_id], &style, vp, &fonts, &mut scratch, &mut budget,
        )
        .expect("compile short");
        assert_eq!(g_short.len(), 1);
        assert_eq!((scratch.layout.chunk_items.capacity(), scratch.layout.chunks.capacity()), chunk_caps);

        let g_fo = compile_text_element(
            &doc, &sheet, &defs, fo_id, &[doc.root, fo_id], &style, vp, &fonts, &mut scratch, &mut budget,
        )
        .expect("compile foreignObject");
        assert_eq!(g_fo.len(), 1);
        assert!(scratch.layout.text_arena.is_empty());
    }
}
