//! Headless Runtime tests for per-element/inherited `El::text_wrap` (`Greedy`, `Pretty`, `Balance`,
//! #12797) and `El::text_box_trim` / `El::text_box_edge` (#12796).

use super::*;
use crate::el::{col, row, text, text_input};
use crate::text::{Alignment, BrokenParagraph, TextInput, TextSystem};
use crate::{
    Align, Env, TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder, TextEdit, TextStyle, TextWrap,
};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn make_text_system() -> TextSystem {
    TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn single_layout<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a BrokenParagraph {
    node_by_key(rt, key)
        .text_layout()
        .unwrap_or_else(|| panic!("missing layout for {key}"))
        .single()
        .unwrap_or_else(|| panic!("expected single BrokenParagraph for {key}"))
}

fn line_ranges(l: &BrokenParagraph) -> Vec<std::ops::Range<usize>> {
    l.lines().map(|ln| ln.text_range()).collect()
}

fn line_ink_widths(l: &BrokenParagraph) -> Vec<f32> {
    l.lines().map(|ln| (ln.advance() - ln.hanging_advance()).max(0.0)).collect()
}

fn painted_first_baseline<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    let n = node_by_key(rt, key);
    let r = rect_of(rt, key);
    let spec = n.text_spec().expect("text spec");
    let flow = n.text_layout().expect("text layout").view();
    let s = rt.env.scale;
    let th = crate::runtime::commit::text_layout::text_height(spec, flow, s) / s;
    let ins = rt.node_inset(n);
    let oy = crate::runtime::commit::text_layout::text_y(spec, r[1] + ins[1], r[1] + r[3] - ins[3], th);
    let base_px = flow.first_baseline().expect("first line baseline");
    oy + base_px / s
}

#[test]
fn hot_struct_sizes_and_default_zero_alloc() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
        assert_eq!(std::mem::size_of::<crate::el::TextCold>(), 80);
    }

    let plain_trim = text("hello")
        .text_box_trim(TextBoxTrim::None)
        .text_box_edge(TextBoxOver::Text, TextBoxUnder::Text);
    assert!(plain_trim.text.as_ref().unwrap().cold.is_empty());

    let greedy = text("hello").wrap_greedy();
    assert!(greedy.text.as_ref().unwrap().cold.is_empty());

    let mut toggled = text("hello")
        .text_wrap(TextWrap::Pretty)
        .wrap_greedy();
    assert_eq!(
        toggled.text.as_ref().unwrap().explicit_text_wrap(),
        Some(TextWrap::Greedy),
    );
    toggled.set_text_wrap(TextWrap::Balance);
    assert_eq!(
        toggled.text.as_ref().unwrap().explicit_text_wrap(),
        Some(TextWrap::Balance),
    );
    assert_eq!(TextBoxEdge::default(), TextBoxEdge::TEXT);
}

#[test]
fn text_wrap_balance_pretty_and_greedy_in_one_window_and_inheritance() {
    const HEADING: &str = "Design systems built for fast native desktop apps";
    const PROSE: &str = "A short prose paragraph designed to end with a single orphan word.";
    const LONG_TEXT: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";

    let heading_style = TextStyle::new(20.0, 400.0).lh(26.0);
    let prose_style = TextStyle::new(14.0, 400.0).lh(20.0);

    let mut probe = make_text_system();
    let heading_full = probe
        .layout_for_spec(&TextInput::plain(HEADING, &[], heading_style), 1.0, None, Alignment::Start)
        .full_width();
    // Pick a width where greedy leaves just the last word ("apps") on line 2.
    let mut heading_w = None;
    let h_start = (heading_full * 0.65).floor() as i32;
    let h_end = heading_full.ceil() as i32;
    for wi in (h_start..h_end).rev() {
        let w = wi as f32;
        let g = probe.layout_for_spec(&TextInput::plain(HEADING, &[], heading_style), 1.0, Some(w), Alignment::Start);
        if g.len() == 2 {
            let last = HEADING[g.line(1).unwrap().text_range()].trim();
            if !last.contains(' ') {
                heading_w = Some(w - 2.0);
                break;
            }
        }
    }
    let heading_w = heading_w.expect("expected a 2-line width with a lone trailing word");

    // Pick a width where pretty shifts an orphan word off a single-word last line.
    let prose_full = probe
        .layout_for_spec(&TextInput::plain(PROSE, &[], prose_style), 1.0, None, Alignment::Start)
        .full_width();
    let mut orphan_w = None;
    let p_start = (prose_full * 0.45).floor() as i32;
    let p_end = (prose_full + 4.0).ceil() as i32;
    for wi in (p_start..=p_end).step_by(2) {
        let w = wi as f32;
        let g = probe.layout_for_spec(&TextInput::plain(PROSE, &[], prose_style), 1.0, Some(w), Alignment::Start);
        let mut p_in = TextInput::plain(PROSE, &[], prose_style);
        p_in.pretty = true;
        let p = probe.layout_for_spec(&p_in, 1.0, Some(w), Alignment::Start);
        if g.len() >= 2 && p.len() >= 2 && line_ranges(&g) != line_ranges(&p) {
            let g_last = PROSE[g.line(g.len() - 1).unwrap().text_range()].trim();
            let p_last = PROSE[p.line(p.len() - 1).unwrap().text_range()].trim();
            if !g_last.contains(' ') && p_last.contains(' ') {
                orphan_w = Some(w);
                break;
            }
        }
    }
    let orphan_w = orphan_w.expect("expected a width where pretty avoids a one-word last line");

    struct State {
        heading_w: f32,
        orphan_w: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let hs = TextStyle::new(20.0, 400.0).lh(26.0);
        let ps = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .w(900.0)
            .items_start()
            .child(text(HEADING).key("h_greedy").font(hs).wrap().w(s.heading_w))
            .child(text(HEADING).key("h_balance").font(hs).wrap().w(s.heading_w).text_wrap(TextWrap::Balance))
            .child(text(HEADING).key("h_balance_center").font(hs).wrap().w(s.heading_w).align(Align::Center).text_wrap(TextWrap::Balance))
            .child(text(PROSE).key("p_default").font(ps).wrap().w(s.orphan_w))
            .child(text(PROSE).key("p_pretty").font(ps).wrap().w(s.orphan_w).text_wrap(TextWrap::Pretty))
            .child(
                col()
                    .text_wrap(TextWrap::Pretty)
                    .items_start()
                    .child(text(PROSE).key("p_inherited").font(ps).wrap().w(s.orphan_w))
                    .child(text(PROSE).key("p_opt_out").font(ps).wrap().w(s.orphan_w).wrap_greedy())
                    .child(text(HEADING).key("h_override").font(hs).wrap().w(s.heading_w).text_wrap(TextWrap::Balance)),
            )
            .child(text(LONG_TEXT).key("long_greedy").font(ps).wrap().w(140.0).text_wrap(TextWrap::Greedy))
            .child(text(LONG_TEXT).key("long_balance").font(ps).wrap().w(140.0).text_wrap(TextWrap::Balance))
    }

    let mut rt = Runtime::with_text(
        State { heading_w, orphan_w },
        view,
        (920.0, 1200.0),
        Env::new(true, 1.0),
        make_text_system(),
    );
    rt.frame(0.0);

    // Balanced heading keeps 2 lines and sharply narrows the line-width gap.
    let hg = single_layout(&rt, "h_greedy");
    let hb = single_layout(&rt, "h_balance");
    assert_eq!(hg.len(), 2);
    assert_eq!(hb.len(), 2);
    let gw = line_ink_widths(hg);
    let bw = line_ink_widths(hb);
    let g_diff = (gw[0] - gw[1]).abs();
    let b_diff = (bw[0] - bw[1]).abs();
    assert!(b_diff < g_diff * 0.5, "expected balanced gap {b_diff} << greedy gap {g_diff} (bw={bw:?}, gw={gw:?})");

    // Centered balanced heading stays centered in the full container width, not the narrowed cap.
    let hbc = single_layout(&rt, "h_balance_center");
    assert_eq!(line_ranges(hbc), line_ranges(hb));
    let expected_off = (heading_w - bw[0]) * 0.5;
    assert!((hbc.line(0).unwrap().offset() - expected_off).abs() <= 2.0,
        "expected centered offset ~{expected_off}, got {}", hbc.line(0).unwrap().offset());

    // Pretty opts in per element while default stays greedy.
    let pd = single_layout(&rt, "p_default");
    let pp = single_layout(&rt, "p_pretty");
    assert_ne!(line_ranges(pd), line_ranges(pp));
    assert!(!PROSE[pd.line(pd.len() - 1).unwrap().text_range()].trim().contains(' '));
    assert!(PROSE[pp.line(pp.len() - 1).unwrap().text_range()].trim().contains(' '));

    // Subtree inheritance and overrides.
    assert_eq!(line_ranges(single_layout(&rt, "p_inherited")), line_ranges(pp));
    assert_eq!(line_ranges(single_layout(&rt, "p_opt_out")), line_ranges(pd));
    assert_eq!(line_ranges(single_layout(&rt, "h_override")), line_ranges(hb));

    // Paragraphs longer than BALANCE_MAX_LINES fall back to greedy.
    let lg = single_layout(&rt, "long_greedy");
    let lb = single_layout(&rt, "long_balance");
    assert!(lg.len() > TextWrap::BALANCE_MAX_LINES, "expected > {} lines, got {}", TextWrap::BALANCE_MAX_LINES, lg.len());
    assert_eq!(line_ranges(lb), line_ranges(lg));
}

#[test]
fn text_box_trim_two_fonts_baseline_hit_test_and_input() {
    struct State {
        dyn_trim: TextBoxTrim,
        single_edit: TextEdit,
        multi_edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sans = TextStyle::new(20.0, 400.0).lh(36.0);
        let mono = TextStyle::new(20.0, 400.0).lh(36.0).mono();
        col()
            .w(500.0)
            .items_start()
            .child(text("Hxp").key("sans_raw").font(sans))
            .child(text("Hxp").key("sans_cap").font(sans).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(text("Hxp").key("sans_ex").font(sans).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Ex, TextBoxUnder::Alphabetic))
            .child(text("Hxp").key("sans_text").font(sans).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Text, TextBoxUnder::Text))
            .child(text("Hxp").key("sans_start").font(sans).text_box_trim(TextBoxTrim::Start).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(text("Hxp").key("sans_end").font(sans).text_box_trim(TextBoxTrim::End).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(text("Hxp").key("sans_padded").font(sans).pt(12.0).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(text("Hxp").key("mono_raw").font(mono))
            .child(text("Hxp").key("mono_cap").font(mono).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(text("First\nSecond").key("two_raw").font(sans))
            .child(text("First\nSecond").key("two_cap").font(sans).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
            .child(
                row()
                    .items_baseline()
                    .child(text("Hxp").key("row_raw").font(sans))
                    .child(text("Hxp").key("row_cap").font(sans).text_box_trim(TextBoxTrim::Both).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic)),
            )
            .child(
                text_input(&s.single_edit, sans)
                    .key("in_single")
                    .single_line()
                    .w(200.0)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic),
            )
            .child(
                text_input(&s.multi_edit, sans)
                    .key("in_multi")
                    .w(200.0)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic),
            )
            .child(text("Hxp").key("dyn").font(sans).text_box_trim(s.dyn_trim).text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic))
    }

    let mut rt = Runtime::with_text(
        State {
            dyn_trim: TextBoxTrim::None,
            single_edit: TextEdit::new("Hxp"),
            multi_edit: TextEdit::new("First\nSecond"),
        },
        view,
        (520.0, 900.0),
        Env::new(true, 1.0),
        make_text_system(),
    );
    rt.frame(0.0);

    let sans_fm = single_layout(&rt, "sans_raw").line(0).unwrap().glyph_runs().next().unwrap().metrics();
    let mono_fm = single_layout(&rt, "mono_raw").line(0).unwrap().glyph_runs().next().unwrap().metrics();
    assert!((sans_fm.ascent - mono_fm.ascent).abs() > 0.5,
        "expected distinct ascents: sans={} mono={}", sans_fm.ascent, mono_fm.ascent);

    let sans_cap = sans_fm.cap_height.expect("Inter OS/2 sCapHeight");
    let sans_ex = sans_fm.x_height.expect("Inter OS/2 sxHeight");
    let mono_cap = mono_fm.cap_height.expect("IBM Plex Mono OS/2 sCapHeight");
    let tol = 1.0 / 32.0;

    assert!((rect_of(&rt, "sans_raw")[3] - 36.0).abs() <= tol);
    assert!((rect_of(&rt, "sans_cap")[3] - sans_cap).abs() <= tol,
        "Inter cap trim height {} != cap_height {sans_cap}", rect_of(&rt, "sans_cap")[3]);
    assert!((single_layout(&rt, "sans_cap").line(0).unwrap().baseline() - sans_cap).abs() <= 1e-3);
    assert!((rect_of(&rt, "mono_cap")[3] - mono_cap).abs() <= tol,
        "Plex cap trim height {} != cap_height {mono_cap}", rect_of(&rt, "mono_cap")[3]);
    assert!((single_layout(&rt, "mono_cap").line(0).unwrap().baseline() - mono_cap).abs() <= 1e-3);

    assert!((rect_of(&rt, "sans_ex")[3] - sans_ex).abs() <= tol);
    let sans_text_h = sans_fm.ascent + sans_fm.descent;
    assert!((rect_of(&rt, "sans_text")[3] - sans_text_h).abs() <= tol);
    assert!(rect_of(&rt, "sans_text")[3] < 36.0);

    // Start-only and End-only trim.
    let raw_base = single_layout(&rt, "sans_raw").line(0).unwrap().baseline();
    let top_trim = raw_base - sans_cap;
    let bot_trim = 36.0 - raw_base;
    assert!((rect_of(&rt, "sans_start")[3] - (36.0 - top_trim)).abs() <= tol);
    assert!((rect_of(&rt, "sans_end")[3] - (36.0 - bot_trim)).abs() <= tol);
    assert!((single_layout(&rt, "sans_end").line(0).unwrap().baseline() - raw_base).abs() <= 1e-3);

    // Padding above a trimmed label equals the exact gap to the capitals.
    let pad_r = rect_of(&rt, "sans_padded");
    assert!((pad_r[3] - (12.0 + sans_cap)).abs() <= tol);
    let cap_top = painted_first_baseline(&rt, "sans_padded") - sans_cap;
    assert!((cap_top - (pad_r[1] + 12.0)).abs() <= tol);

    // Baseline alignment in a row matches untrimmed sibling.
    let b_raw = painted_first_baseline(&rt, "row_raw");
    let b_cap = painted_first_baseline(&rt, "row_cap");
    assert!((b_raw - b_cap).abs() <= 0.5, "baseline mismatch: raw={b_raw} cap={b_cap}");

    // Multi-line hit testing shifts up by top_trim.
    let two_raw = single_layout(&rt, "two_raw");
    let two_cap = single_layout(&rt, "two_cap");
    assert!((rect_of(&rt, "two_cap")[3] - (72.0 - top_trim - bot_trim)).abs() <= tol);
    let probe_y = two_raw.line(0).unwrap().bottom() - top_trim * 0.5;
    assert_eq!(two_raw.line_at_y(probe_y).unwrap().index(), 0);
    assert_eq!(two_cap.line_at_y(probe_y).unwrap().index(), 1);

    // Text inputs (single-line and multi-line) follow the trimmed box.
    assert!((rect_of(&rt, "in_single")[3] - sans_cap).abs() <= tol);
    assert!((rect_of(&rt, "in_multi")[3] - (72.0 - top_trim - bot_trim)).abs() <= tol);

    // Dynamic invalidation across commits.
    assert!((rect_of(&rt, "dyn")[3] - 36.0).abs() <= tol);
    rt.state.dyn_trim = TextBoxTrim::Both;
    rt.invalidate();
    rt.frame(0.016);
    rt.settle_all();
    rt.frame(0.0);
    assert!((rect_of(&rt, "dyn")[3] - sans_cap).abs() <= tol);
}

#[test]
fn text_box_trim_empty_keeps_font_height() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(13.0, 400.0).lh(24.0);
        let mono = TextStyle::new(16.0, 400.0).lh(28.0).mono();
        let field = |k: &'static str| {
            text_input(&s.edit, style)
                .key(k)
                .w(120.0)
                .text_box_trim(TextBoxTrim::Both)
        };
        col()
            .items_start()
            .child(text(s.edit.text.to_string()).key("label").font(style).text_box_trim(TextBoxTrim::Both))
            .child(
                text(s.edit.text.to_string())
                    .key("label_cap")
                    .font(style)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic),
            )
            .child(
                text(s.edit.text.to_string())
                    .key("label_mono_ex")
                    .font(mono)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Ex, TextBoxUnder::Alphabetic),
            )
            .child(field("single").single_line())
            .child(field("multi"))
            .child(field("placeholder").single_line().placeholder("Name", crate::Color::WHITE))
            .child(text("Below").key("below").font(style))
    }

    let keys = ["label", "label_cap", "label_mono_ex", "single", "multi", "placeholder"];
    let tol_px = 1.0 / 32.0;
    for scale in [1.0, 1.5, 2.0] {
        let mut rt = Runtime::with_text(
            State { edit: TextEdit::new("Read") },
            view,
            (400.0, 400.0),
            Env::new(true, scale),
            make_text_system(),
        );
        rt.frame(0.0);
        let filled: Vec<f32> = keys.iter().map(|k| rect_of(&rt, k)[3] * scale).collect();
        let below_y = rect_of(&rt, "below")[1] * scale;

        rt.state.edit = TextEdit::new("");
        rt.invalidate();
        rt.frame(0.016);
        rt.settle_all();
        rt.frame(0.0);

        for (k, before) in keys.iter().zip(filled) {
            let after = rect_of(&rt, k)[3] * scale;
            assert!(
                (before - after).abs() <= tol_px,
                "{scale}x {k}: filled {before} px vs empty {after} px"
            );
        }
        let below_after = rect_of(&rt, "below")[1] * scale;
        assert!(
            (below_y - below_after).abs() <= tol_px,
            "{scale}x below shifted: {below_y} px -> {below_after} px"
        );
    }
}

#[test]
fn text_box_trim_expands_tight_lines_and_trims_max_lines() {
    const LONG: &str = "Read the spec before changing the parser, then run every single test again";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let base = TextStyle::new(13.0, 400.0);
        let tight = base.lh(11.0);
        let roomy = base.lh(24.0);
        let normal = base.lh(17.0);
        col()
            .items_start()
            .child(text("Read").key("roomy_both").font(roomy).text_box_trim(TextBoxTrim::Both))
            .child(text("Read").key("tight_raw").font(tight))
            .child(text("Read").key("tight_both").font(tight).text_box_trim(TextBoxTrim::Both))
            .child(text("Read").key("tight_start").font(tight).text_box_trim(TextBoxTrim::Start))
            .child(text("Read").key("tight_end").font(tight).text_box_trim(TextBoxTrim::End))
            .child(
                text("Read")
                    .key("roomy_cap")
                    .font(roomy)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic),
            )
            .child(
                text("Read")
                    .key("tight_cap")
                    .font(tight)
                    .text_box_trim(TextBoxTrim::Both)
                    .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic),
            )
            .child(text("First\nSecond").key("tight_two_raw").font(tight))
            .child(text("First\nSecond").key("tight_two_both").font(tight).text_box_trim(TextBoxTrim::Both))
            .child(text("Read\nthe spec").key("two_both").font(normal).text_box_trim(TextBoxTrim::Both))
            .child(text(LONG).key("clamp_both").font(normal).wrap().w(120.0).max_lines(2).text_box_trim(TextBoxTrim::Both))
            .child(text(LONG).key("clamp_start").font(normal).wrap().w(120.0).max_lines(2).text_box_trim(TextBoxTrim::Start))
            .child(text(LONG).key("clamp_roomy_raw").font(roomy).wrap().w(120.0).max_lines(2))
            .child(text(LONG).key("clamp_roomy_end").font(roomy).wrap().w(120.0).max_lines(2).text_box_trim(TextBoxTrim::End))
    }

    for scale in [1.0, 1.5, 2.0] {
        let mut rt = Runtime::with_text((), view, (400.0, 800.0), Env::new(true, scale), make_text_system());
        rt.frame(0.0);
        let h = |k: &str| rect_of(&rt, k)[3] * scale;

        // Tight lines grow to the same font-metric box as roomy lines (within 1 device px rounding).
        assert!((h("roomy_both") - h("tight_both")).abs() <= 1.0, "{scale}x: roomy={} tight={}", h("roomy_both"), h("tight_both"));
        assert!((h("roomy_cap") - h("tight_cap")).abs() <= 1.0, "{scale}x: roomy_cap={} tight_cap={}", h("roomy_cap"), h("tight_cap"));

        let raw = h("tight_raw");
        let d_start = h("tight_start") - raw;
        let d_end = h("tight_end") - raw;
        let d_both = h("tight_both") - raw;
        assert!(d_start > 0.0 && d_end > 0.0, "{scale}x: expected both sides to grow: start={d_start} end={d_end}");
        assert!((d_start + d_end - d_both).abs() <= 1.0, "{scale}x: {d_start} + {d_end} vs {d_both}");

        // Expanding a tight multi-line paragraph preserves the distance between baselines.
        let l_raw = single_layout(&rt, "tight_two_raw");
        let l_both = single_layout(&rt, "tight_two_both");
        let step_raw = l_raw.line(1).unwrap().baseline() - l_raw.line(0).unwrap().baseline();
        let step_both = l_both.line(1).unwrap().baseline() - l_both.line(0).unwrap().baseline();
        assert!((step_raw - step_both).abs() <= 1e-3, "{scale}x: step {step_raw} vs {step_both}");
        assert!(h("tight_two_both") > h("tight_two_raw"), "{scale}x: tight two-line should expand");

        // `max_lines` trims the bottom of the last visible line.
        assert!((h("two_both") - h("clamp_both")).abs() <= 1.0, "{scale}x: two={} clamp={}", h("two_both"), h("clamp_both"));
        assert!(h("clamp_start") > h("clamp_both"), "{scale}x: start={} both={}", h("clamp_start"), h("clamp_both"));
        assert!(h("clamp_roomy_end") < h("clamp_roomy_raw") - 1.0, "{scale}x: end={} raw={}", h("clamp_roomy_end"), h("clamp_roomy_raw"));
    }
}
