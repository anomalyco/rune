//! Parity tests for `HangingIndent::LeadingWhitespace` on deferred fixed-pitch wrapped rows
//! (`lazy/fixed_wrap.rs`, `flow/waiting_wrap.rs`): waiting records must match the shaped rows
//! they become, so filling never moves a line.

use std::num::NonZeroU8;
use std::rc::Rc;
use std::time::Duration;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

const HANG: HangingIndent = HangingIndent::LeadingWhitespace { extra_cols: 2 };

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn code_input(content: &str, hanging_indent: HangingIndent) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        by_line: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        mono_tab_columns: NonZeroU8::new(4).expect("non-zero tab width"),
        wrap_anywhere: true,
        hanging_indent,
        ..TextInput::plain(content, &[], TextStyle::new(13.0, 400.0).mono().lh(18.0))
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn drained(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    let moved = ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert_eq!(moved, Some(false), "filling hanging-indent waiting rows must not move them");
    assert!(!out.waiting());
    out
}

fn code_doc(count: usize) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        match i % 7 {
            0 => doc.push_str(&format!("fn handler_{i:03}(request: Request, state: &mut State) -> Result<Response, Error> {{")),
            1 => doc.push_str(&format!("    let value_{i:03} = compute(alpha, beta, gamma).map(|x| x * 2).unwrap_or_default();")),
            2 => doc.push_str(&format!("\t\tif let Some(entry) = cache_{i:03}.get(&key) {{ return entry.clone_into_response(); }}")),
            3 => doc.push_str(&format!("        unbreakable_{i:03}_{}", "abcdefghij".repeat(6))),
            4 => doc.push_str(&format!("$ cargo run --release -p example_{i:03} -- --fixture fixtures/sample.json --snap out.png")),
            5 => doc.push_str(&format!("  short {i:03}")),
            _ => {}
        }
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

#[test]
fn leading_whitespace_hang_defers_wrapped_rows_and_matches_drained_layout() {
    check_deferred_parity(2);
    check_deferred_parity(0);
}

fn check_deferred_parity(extra_cols: u8) {
    let (doc, ranges) = code_doc(210);
    let hang = HangingIndent::LeadingWhitespace { extra_cols };
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let label = format!("extra={extra_cols} scale={scale}");
        let spec = code_input(&doc, hang);
        let max_w = Some(260.0 * scale);
        let mut ts = local_text_system();
        let pl = unwrap_pl(ts.layout_text(&spec, false, scale, max_w, Alignment::Start, None));
        assert!(pl.waiting(), "{label}: wrapped read-only code must defer");
        assert!(
            pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_fixed_wrap() && p.lines > 1),
            "{label}: wrapped rows must stay fixed-wrap waiting records"
        );
        // The indent shapes nothing extra on commit: as many rows shape eagerly as without it.
        let flush = unwrap_pl(local_text_system().layout_text(&code_input(&doc, HangingIndent::None), false, scale, max_w, Alignment::Start, None));
        let shaped = |pl: &ParagraphLayout| pl.paragraphs.iter().filter(|p| p.is_shaped()).count();
        assert_eq!(shaped(&pl), shaped(&flush), "{label}: eager rows");

        let full = drained(&pl);
        assert_eq!(pl.height.to_bits(), full.height.to_bits(), "{label}: height");
        assert_eq!(pl.total_visual_lines(), full.total_visual_lines(), "{label}: visual lines");
        assert!((pl.width - full.width).abs() <= 0.05, "{label}: width {} vs {}", pl.width, full.width);
        assert!((pl.full_width - full.full_width).abs() <= 0.05, "{label}: full_width {} vs {}", pl.full_width, full.full_width);

        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&full));
        let mut saw_hang = false;
        for &(ls, le) in ranges[100..110].iter().filter(|(s, e)| e > s) {
            assert!(!wf.piece_at(ls).shaped, "{label}: row {ls}..{le} must be waiting");
            let line0 = df.caret(ls, Affinity::Downstream, 0.0).x0;
            for at in ls..=le {
                for side in [Affinity::Upstream, Affinity::Downstream] {
                    assert_eq!(wf.visual_line(at, side), df.visual_line(at, side), "{label} at={at} {side:?}: visual_line");
                    let (w, d) = (wf.caret(at, side, 1.5), df.caret(at, side, 1.5));
                    assert!(
                        (w.x0 - d.x0).abs() <= 0.05 && (w.y0 - d.y0).abs() <= 1e-2,
                        "{label} at={at} {side:?}: caret waiting={w:?} drained={d:?}"
                    );
                }
                let up = df.visual_line(at, Affinity::Upstream);
                let dn = df.visual_line(at, Affinity::Downstream);
                if up != dn {
                    // A continuation starts past the row's own indentation plus `extra_cols`.
                    let bytes = &doc.as_bytes()[ls..le];
                    let cols = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').fold(0u32, |c, &b| if b == b'\t' { c + 4 - c % 4 } else { c + 1 }) + u32::from(extra_cols);
                    let j = ls + bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
                    let cell = df.caret(j + 1, Affinity::Downstream, 0.0).x0 - df.caret(j, Affinity::Downstream, 0.0).x0;
                    let x = df.caret(at, Affinity::Downstream, 0.0).x0 - line0;
                    let want = (cols as f32 * cell).min(max_w.unwrap() * 0.5);
                    assert!((x - want).abs() <= 0.1, "{label} at={at}: continuation x={x} want={want}");
                    saw_hang = true;
                }
            }
            let cb = df.caret(ls + (le - ls) / 2, Affinity::Downstream, 0.0);
            let y = (cb.y0 + cb.y1) * 0.5;
            for x in [-4.0, 0.0, 10.0 * scale, cb.x0 + 1.0, 400.0 * scale] {
                let (wh, dh) = (wf.hit(x, y), df.hit(x, y));
                assert_eq!((wh.index, wh.side), (dh.index, dh.side), "{label}: hit({x}, {y})");
            }
            let mid = ls + (le - ls) / 2;
            let (wr, dr) = (wf.range_boxes_with_lines(ls, mid, false), df.range_boxes_with_lines(ls, mid, false));
            assert_eq!(wr.len(), dr.len(), "{label}: range_boxes len");
            for (wb, db) in wr.iter().zip(&dr) {
                assert!((wb.0.x0 - db.0.x0).abs() <= 0.05 && (wb.0.x1 - db.0.x1).abs() <= 0.05, "{label}: range box {:?} vs {:?}", wb.0, db.0);
            }
        }
        assert!(saw_hang, "{label}: fixture must exercise continuation lines");

        // A narrower width rebreaks the waiting rows without shaping them.
        let prev = TextLayout::Paragraphs(Rc::clone(&pl));
        let narrow = unwrap_pl(ts.layout_text(&spec, false, scale, Some(190.0 * scale), Alignment::Start, Some(&prev)));
        assert!(narrow.waiting(), "{label}: rebroken code must stay deferred");
        let narrow_full = drained(&narrow);
        assert_eq!(narrow.height.to_bits(), narrow_full.height.to_bits(), "{label}: narrow height");
        assert_eq!(narrow.total_visual_lines(), narrow_full.total_visual_lines(), "{label}: narrow visual lines");
    }
}

#[test]
fn leading_whitespace_hang_without_width_matches_no_hang() {
    let (doc, _) = code_doc(120);
    let mut ts = local_text_system();
    let plain = unwrap_pl(ts.layout_text(&code_input(&doc, HangingIndent::None), false, 1.0, None, Alignment::Start, None));
    let hung = unwrap_pl(ts.layout_text(&code_input(&doc, HANG), false, 1.0, None, Alignment::Start, None));
    assert_eq!(plain.height.to_bits(), hung.height.to_bits());
    assert_eq!(plain.width.to_bits(), hung.width.to_bits());
    assert_eq!(plain.total_visual_lines(), hung.total_visual_lines());
}

#[test]
fn leading_whitespace_hang_resolves_to_the_same_width_shaped_and_waiting() {
    let mut ts = local_text_system();
    for (row, scale) in [("\t  let x = alpha_beta_gamma(delta, epsilon, zeta, eta, theta, iota, kappa);", 1.0f32), ("            deeply_nested_call(argument_one, argument_two, argument_three)", 1.5)] {
        let spec = code_input(row, HANG);
        let max_w = 200.0 * scale;
        let laid = ts.layout_for_spec(&spec, scale, Some(max_w), Alignment::Start);
        let lines: Vec<_> = laid.lines().collect();
        assert!(lines.len() >= 2, "{row:?} must wrap");
        let start = |l: &crate::LineView<'_>| l.metrics().inline_min_coord + l.metrics().offset;
        assert_eq!(start(&lines[0]), 0.0);
        let hang = start(&lines[1]);
        assert!(hang > 0.0 && hang <= max_w * 0.5 + 1e-3, "{row:?}: hang {hang} must be clamped to half the line");
        for l in &lines[1..] {
            assert_eq!(start(l).to_bits(), hang.to_bits(), "{row:?}: every continuation hangs alike");
        }
    }
}

#[test]
fn toggling_wrap_with_leading_whitespace_hang_rebreaks_without_reshaping() {
    let (doc, _) = code_doc(14);
    let mut ts = local_text_system();
    let unwrapped = code_input(&doc, HangingIndent::None);
    let wrapped = code_input(&doc, HANG);
    let l0 = ts.layout_text(&unwrapped, false, 2.0, None, Alignment::Start, None);
    let shaped = ts.shaped;
    let l1 = ts.layout_text(&wrapped, false, 2.0, Some(520.0), Alignment::Start, Some(&l0));
    let l2 = ts.layout_text(&unwrapped, false, 2.0, None, Alignment::Start, Some(&l1));
    let l3 = ts.layout_text(&wrapped, false, 2.0, Some(520.0), Alignment::Start, Some(&l2));
    assert_eq!(ts.shaped, shaped, "toggling wrap must rebreak shaped lines in place");
    assert!(unwrap_pl(l3.clone()).total_visual_lines() > unwrap_pl(l2.clone()).total_visual_lines());
    // A steady frame lays out the same text at the same width: the cached layout comes back.
    let l4 = ts.layout_text(&wrapped, false, 2.0, Some(520.0), Alignment::Start, Some(&l3));
    assert_eq!(ts.shaped, shaped);
    assert!(Rc::ptr_eq(&unwrap_pl(l3), &unwrap_pl(l4)), "steady frames reuse the layout");
}

#[test]
fn leading_whitespace_zero_extra_keeps_column_zero_flush_and_preserves_indent() {
    let mut ts = local_text_system();
    let hang = HangingIndent::LeadingWhitespace { extra_cols: 0 };
    let start = |l: &crate::LineView<'_>| l.metrics().inline_min_coord + l.metrics().offset;

    let prose = "Execute a shell command and return its output. Quote file paths containing spaces or special characters.";
    let laid = ts.layout_for_spec(&code_input(prose, hang), 2.0, Some(480.0), Alignment::Start);
    let lines: Vec<_> = laid.lines().collect();
    assert!(lines.len() >= 2, "prose must wrap");
    for l in &lines {
        assert_eq!(start(l), 0.0, "column-0 line must wrap flush left");
    }

    let indented = "    let value = compute(alpha, beta, gamma, delta, epsilon, zeta, eta);";
    let laid = ts.layout_for_spec(&code_input(indented, hang), 2.0, Some(480.0), Alignment::Start);
    let lines: Vec<_> = laid.lines().collect();
    assert!(lines.len() >= 2, "indented line must wrap");
    assert_eq!(start(&lines[0]), 0.0);
    assert!(start(&lines[1]) > 0.0, "indented continuation must keep its leading whitespace");
}
