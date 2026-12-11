//! Deterministic unit tests for [`Runtime::frame_snapshot`] with pluggable [`TextMeasurer`]
//! (`TextLayout::Custom` runs, overlays, placeholders, redaction, scrolling, highlights, and
//! truncation).

use std::cell::RefCell;
use std::rc::Rc;

use crate::text::{
    CaretSide, CaretStop, FontConfig, LineEnd, MeasuredLine, MeasuredText, PlainAlign, PlainWrap,
    TextHighlight, TextMeasureRequest, TextMeasurer, TextSystem, TextWidth, VisualCluster,
};
use crate::{
    Align, Color, Cx, El, Env, FrameSnapshot, PaintCommand, PaintTextRun, Runtime, ScrollSpec,
    SelectionStyle, TextEdit, TextStyle, col, el, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");

type SeenLog = Rc<RefCell<Vec<(String, TextWidth, PlainWrap, PlainAlign, f32)>>>;

struct GridMeasurer {
    cell_w: f32,
    line_h: f32,
    decline_rtl: bool,
    omit_clusters: bool,
    seen: SeenLog,
}

impl GridMeasurer {
    fn new(cell_w: f32, line_h: f32) -> (Rc<Self>, SeenLog) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let m = Rc::new(Self {
            cell_w,
            line_h,
            decline_rtl: true,
            omit_clusters: false,
            seen: Rc::clone(&seen),
        });
        (m, seen)
    }

    fn without_clusters(cell_w: f32, line_h: f32) -> Rc<Self> {
        Rc::new(Self {
            cell_w,
            line_h,
            decline_rtl: false,
            omit_clusters: true,
            seen: Rc::new(RefCell::new(Vec::new())),
        })
    }
}

impl TextMeasurer for GridMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
        self.seen.borrow_mut().push((req.display.to_owned(), req.width, req.wrap, req.align, req.scale));
        if self.decline_rtl && req.display.chars().any(|c| ('\u{0590}'..='\u{06FF}').contains(&c)) {
            return None;
        }
        let cw = self.cell_w;
        let max_w = match req.width {
            TextWidth::MaxContent => f32::INFINITY,
            TextWidth::MinContent => 0.0,
            TextWidth::AtMost(w) => w.max(0.0),
        };
        let s = req.display;
        let bytes = s.as_bytes();
        let mut lines = Vec::new();
        let mut top = 0.0f32;
        let mut pstart = 0usize;
        loop {
            let nl = bytes[pstart..].iter().position(|&b| b == b'\n').map(|o| pstart + o);
            let pend = nl.unwrap_or(s.len());
            let para = &s[pstart..pend];
            let chars: Vec<(usize, usize)> = para.char_indices().map(|(i, c)| (i, i + c.len_utf8())).collect();
            if chars.is_empty() {
                lines.push(MeasuredLine {
                    bytes: pstart..pend,
                    end: if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                    top,
                    height: self.line_h,
                    baseline: top + self.line_h * 0.8,
                    advance: 0.0,
                    full_advance: 0.0,
                    clusters: Vec::new(),
                    carets: vec![CaretStop { byte: pstart, side: CaretSide::Downstream, x: 0.0 }],
                });
                top += self.line_h;
            } else {
                let mut i = 0;
                while i < chars.len() {
                    let lstart = chars[i].0;
                    let mut x = 0.0f32;
                    let mut clusters = Vec::new();
                    let mut lend = lstart;
                    let mut wrapped = false;
                    while i < chars.len() {
                        let (cs, ce) = chars[i];
                        if req.wrap != PlainWrap::NoWrap && !clusters.is_empty() && x + cw > max_w + 1e-4 {
                            wrapped = true;
                            break;
                        }
                        clusters.push(VisualCluster { bytes: (pstart + cs)..(pstart + ce), x: x..(x + cw) });
                        x += cw;
                        lend = ce;
                        i += 1;
                    }
                    let align_off = if max_w.is_finite() {
                        match req.align {
                            PlainAlign::Start => 0.0,
                            PlainAlign::Center => ((max_w - x) * 0.5).max(0.0),
                            PlainAlign::End => (max_w - x).max(0.0),
                        }
                    } else {
                        0.0
                    };
                    if align_off > 0.0 {
                        for cl in &mut clusters {
                            cl.x = (cl.x.start + align_off)..(cl.x.end + align_off);
                        }
                    }
                    let mut carets = vec![CaretStop {
                        byte: pstart + lstart,
                        side: CaretSide::Downstream,
                        x: align_off,
                    }];
                    for (ci, cl) in clusters.iter().enumerate() {
                        let soft_last = wrapped && ci + 1 == clusters.len();
                        carets.push(CaretStop {
                            byte: cl.bytes.end,
                            side: if soft_last { CaretSide::Upstream } else { CaretSide::Downstream },
                            x: cl.x.end,
                        });
                    }
                    lines.push(MeasuredLine {
                        bytes: (pstart + lstart)..(pstart + lend),
                        end: if wrapped { LineEnd::SoftWrap } else if nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText },
                        top,
                        height: self.line_h,
                        baseline: top + self.line_h * 0.8,
                        advance: x,
                        full_advance: x,
                        clusters: if self.omit_clusters { Vec::new() } else { clusters },
                        carets,
                    });
                    top += self.line_h;
                }
            }
            match nl {
                Some(pos) => pstart = pos + 1,
                None => break,
            }
        }
        Some(MeasuredText { lines })
    }
}

fn text_system_with(m: Rc<dyn TextMeasurer>) -> TextSystem {
    TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false).measurer(m))
}

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_color(a: Color, b: Color, eps: f32) -> bool {
    approx(a.r, b.r, eps) && approx(a.g, b.g, eps) && approx(a.b, b.b, eps) && approx(a.a, b.a, eps)
}

fn runs_for<'a>(snap: &'a FrameSnapshot, key: &str) -> Vec<&'a PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some(r),
            _ => None,
        })
        .collect()
}

#[test]
fn custom_text_emits_runs_at_hidpi_with_alignment_max_lines_and_zero_diagnostics() {
    const INK: Color = Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 200.0)
            .child(text("hello").key("plain").font(style).color(INK))
            .child(
                text("hi")
                    .key("centered")
                    .font(style)
                    .color(INK)
                    .size(100.0, 20.0)
                    .align(Align::Center),
            )
            .child(
                text("line1\nline2\nline3")
                    .key("clamped")
                    .font(style)
                    .color(INK)
                    .size(120.0, 80.0)
                    .max_lines(2),
            )
    }

    let (m, _) = GridMeasurer::new(10.0, 20.0);
    let mut rt = Runtime::with_text((), view, (200.0, 200.0), Env::new(true, 2.0), text_system_with(m));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "expected zero diagnostics, got {:?}", snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0, "custom text snapshot must invoke zero Parley shaping");
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Plain single-line custom text at HiDPI 2.0 stays in exact logical points.
    let plain = runs_for(snap, "plain");
    assert_eq!(plain.len(), 1);
    let r = plain[0];
    assert_eq!(r.display.as_ref(), "hello");
    assert_eq!(r.bytes, 0..5);
    assert!(approx(r.baseline_origin[0], 0.0, 1e-3));
    assert!(approx(r.baseline_origin[1], 16.0, 1e-3), "baseline_y={}", r.baseline_origin[1]);
    assert!(approx_color(r.color, INK, 1e-4));
    assert!(!r.rtl && !r.redacted && !r.placeholder);
    assert!(!r.resolved_family.is_empty());
    assert_eq!(r.clusters.len(), 5);
    for (idx, cl) in r.clusters.iter().enumerate() {
        assert_eq!(cl.bytes, idx..(idx + 1));
        assert!(approx(cl.x, idx as f32 * 10.0, 1e-3));
        assert!(approx(cl.advance, 10.0, 1e-3));
    }

    // Centered 20pt text inside 100pt box starts at x = 40pt.
    let centered = runs_for(snap, "centered");
    assert_eq!(centered.len(), 1);
    assert!(approx(centered[0].baseline_origin[0], 40.0, 1e-3), "x={}", centered[0].baseline_origin[0]);
    assert!(approx(centered[0].baseline_origin[1], 20.0 + 16.0, 1e-3));

    // max_lines(2) elides overflow with an ellipsis and emits only two lines.
    let clamped = runs_for(snap, "clamped");
    assert_eq!(clamped.len(), 2);
    assert_eq!(&clamped[0].display[clamped[0].bytes.clone()], "line1");
    assert_eq!(&clamped[1].display[clamped[1].bytes.clone()], "line2…");
    let clamped_node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("clamped"))
        .expect("clamped node");
    assert!(clamped_node.elided.is_some());
}

#[test]
fn custom_text_preserves_painter_z_order_under_raised_overlay_clips_and_transforms() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        el().size(200.0, 160.0)
            .child(
                col()
                    .key("bg_col")
                    .size(200.0, 160.0)
                    .child(text("background").key("bg_text").font(style).color(Color::WHITE))
                    .child(
                        col()
                            .key("scroller")
                            .size(120.0, 20.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(text("row1\nrow2\nrow3").key("clipped").font(style).color(Color::WHITE)),
                    )
                    .child(
                        el().key("rot")
                            .size(60.0, 20.0)
                            .rotate(std::f32::consts::FRAC_PI_2)
                            .child(text("spin").key("rot_text").font(style).color(Color::WHITE)),
                    )
                    .child(
                        el().key("scrim")
                            .size(200.0, 160.0)
                            .fill(Color::BLACK)
                            .raise()
                            .child(text("modal").key("modal_text").font(style).color(Color::WHITE)),
                    ),
            )
    }

    let (m, _) = GridMeasurer::new(10.0, 20.0);
    let mut rt = Runtime::with_text((), view, (200.0, 160.0), Env::new(true, 1.0), text_system_with(m));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0);

    // Z-order: bg_text < scrim Fill < modal_text.
    let bg_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("bg_text")))
        .expect("bg_text");
    let scrim_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Fill { key: Some(k), role: "surface", .. } if k.as_ref() == "scrim"))
        .expect("scrim fill");
    let modal_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("modal_text")))
        .expect("modal_text");
    assert!(bg_pos < scrim_pos && scrim_pos < modal_pos, "wrong z-order: bg={bg_pos}, scrim={scrim_pos}, modal={modal_pos}");

    // Scrolled 20pt viewport clips off row3 (at y = 40..60).
    let clipped = runs_for(snap, "clipped");
    assert!(
        !clipped.iter().any(|r| &r.display[r.bytes.clone()] == "row3"),
        "off-clip row3 must be culled: {clipped:?}"
    );
    assert!(clipped.iter().any(|r| &r.display[r.bytes.clone()] == "row1"));

    // Rotated custom text sits inside a PushTransform scope.
    let rot_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("rot_text")))
        .expect("rot_text");
    let mut transform_depth = 0i32;
    for cmd in &snap.commands[..rot_pos] {
        match cmd {
            PaintCommand::PushTransform(_) => transform_depth += 1,
            PaintCommand::Pop if transform_depth > 0 => transform_depth -= 1,
            _ => {}
        }
    }
    assert!(transform_depth > 0, "rot_text must be inside PushTransform");
}

#[test]
fn custom_text_input_placeholder_redaction_single_line_scroll_and_rtl_fallback() {
    const PL_COLOR: Color = Color { r: 0.6, g: 0.6, b: 0.6, a: 1.0 };

    struct State {
        empty_single: TextEdit,
        empty_multi: TextEdit,
        empty_rtl_pl: TextEdit,
        show_rtl_pl: bool,
        secret: TextEdit,
        scrolling: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut root = col()
            .size(200.0, 220.0)
            .child(
                text_input(&s.empty_single, style)
                    .key("empty_single")
                    .single_line()
                    .placeholder("Type here", PL_COLOR)
                    .size(160.0, 24.0)
                    .on_edit(|st: &mut State| &mut st.empty_single),
            )
            .child(
                text_input(&s.empty_multi, style)
                    .key("empty_multi")
                    .wrap()
                    .placeholder("abcdef", PL_COLOR)
                    .size(30.0, 60.0)
                    .on_edit(|st: &mut State| &mut st.empty_multi),
            )
            .child(
                text_input(&s.secret, style)
                    .key("secret")
                    .single_line()
                    .secure()
                    .size(140.0, 24.0)
                    .on_edit(|st: &mut State| &mut st.secret),
            )
            .child(
                text_input(&s.scrolling, style)
                    .key("scrolling")
                    .single_line()
                    .size(40.0, 24.0)
                    .on_edit(|st: &mut State| &mut st.scrolling),
            );
        if s.show_rtl_pl {
            root = root.child(
                text_input(&s.empty_rtl_pl, style)
                    .key("empty_rtl_pl")
                    .single_line()
                    .placeholder("שלום", PL_COLOR)
                    .size(120.0, 24.0)
                    .on_edit(|st: &mut State| &mut st.empty_rtl_pl),
            );
        }
        root
    }

    let (m, seen) = GridMeasurer::new(10.0, 20.0);
    let mut empty_single = TextEdit::new("");
    empty_single.focused = true;
    let secret = TextEdit::new("s3cr3t!").secure();
    let scrolling = TextEdit::new("0123456789");

    let mut rt = Runtime::with_text(
        State {
            empty_single,
            empty_multi: TextEdit::new(""),
            empty_rtl_pl: TextEdit::new(""),
            show_rtl_pl: false,
            secret,
            scrolling,
        },
        view,
        (200.0, 220.0),
        Env::new(true, 1.0),
        text_system_with(m),
    );
    rt.window_focus(true);

    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0, "custom placeholders and fields must invoke zero Parley shaping");
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Single-line custom placeholder measured through TextMeasurer, no empty-content run emitted.
    let single_pl = runs_for(snap, "empty_single");
    assert_eq!(single_pl.len(), 1);
    assert!(single_pl[0].placeholder);
    assert!(!single_pl[0].redacted);
    assert_eq!(single_pl[0].display.as_ref(), "Type here");
    assert_eq!(single_pl[0].bytes, 0..9);
    assert!(approx_color(single_pl[0].color, PL_COLOR, 1e-4));
    assert!(seen.borrow().iter().any(|(d, _, _, _, _)| d == "Type here"));

    // Wrapped multi-line placeholder ("abcdef" @ 10pt/char in 30pt box -> 2 lines: "abc", "def").
    let multi_pl = runs_for(snap, "empty_multi");
    assert_eq!(multi_pl.len(), 2, "expected wrapped custom placeholder lines: {multi_pl:?}");
    assert!(multi_pl.iter().all(|r| r.placeholder));
    assert_eq!(&multi_pl[0].display[multi_pl[0].bytes.clone()], "abc");
    assert_eq!(&multi_pl[1].display[multi_pl[1].bytes.clone()], "def");

    // Secure field emits masked bullets with `redacted: true` and NEVER exposes the raw secret.
    let sec_runs = runs_for(snap, "secret");
    assert_eq!(sec_runs.len(), 1);
    assert!(sec_runs[0].redacted);
    assert!(!sec_runs[0].placeholder);
    assert_eq!(sec_runs[0].display.as_ref(), "•••••••");
    assert!(!sec_runs[0].display.contains("s3cr3t"));
    assert!(!seen.borrow().iter().any(|(d, _, _, _, _)| d.contains("s3cr3t")));

    // Focus single-line overflowing field at End + show declined RTL placeholder.
    rt.update(|s, _| {
        s.empty_single.focused = false;
        s.scrolling.focused = true;
        s.scrolling.anchor = 10;
        s.scrolling.focus = 10;
        s.show_rtl_pl = true;
    });
    let scrolled = rt.frame_snapshot(1.0 / 60.0);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Declined RTL placeholder falls back cleanly to Parley and still emits `placeholder: true`.
    let rtl_pl = runs_for(&scrolled.snapshot, "empty_rtl_pl");
    assert!(!rtl_pl.is_empty(), "declined RTL placeholder should fall back to Parley");
    assert!(rtl_pl.iter().all(|r| r.placeholder && r.display.as_ref() == "שלום"));
    assert_balanced(&scrolled.snapshot);
    let sc_runs = runs_for(&scrolled.snapshot, "scrolling");
    assert_eq!(sc_runs.len(), 1);
    assert!(
        sc_runs[0].baseline_origin[0] < -40.0,
        "expected single_line_scroll left shift, got x={}",
        sc_runs[0].baseline_origin[0]
    );
    let sc_pos = scrolled
        .snapshot
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("scrolling")))
        .expect("scrolling run");
    let has_scroll_clip = scrolled.snapshot.commands[..sc_pos].iter().rev().any(|c| {
        matches!(c, PaintCommand::PushClip(rb) if approx(rb.rect[2], 40.0, 1.0))
    });
    assert!(has_scroll_clip, "overflowing single-line custom input must emit PushClip");
}

#[test]
fn custom_text_splits_runs_for_selected_ink_and_highlight_fg_and_handles_truncation() {
    const BASE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    const SEL_BG: Color = Color { r: 0.1, g: 0.3, b: 0.9, a: 0.6 };
    const SEL_INK: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
    const HL_BG: Color = Color { r: 0.9, g: 0.8, b: 0.1, a: 0.4 };
    const HL_FG: Color = Color { r: 0.0, g: 0.1, b: 0.2, a: 1.0 };

    struct State {
        field: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 140.0)
            .child(
                text_input(&s.field, style)
                    .key("sel_field")
                    .single_line()
                    .color(BASE)
                    .selection_style(SelectionStyle::new(SEL_BG).ink(SEL_INK))
                    .size(160.0, 24.0)
                    .on_edit(|st: &mut State| &mut st.field),
            )
            .child(
                text("alpha beta")
                    .key("hl_text")
                    .font(style)
                    .color(BASE)
                    .highlight_texts(|content| {
                        content.find("beta").map(|p| TextHighlight::new(p..p + 4, HL_BG).color(HL_FG))
                    }),
            )
            .child(
                text("abcdefghij")
                    .key("trunc")
                    .font(style)
                    .color(BASE)
                    .size(40.0, 24.0)
                    .truncate(),
            )
            .child(
                text("abcdefghij")
                    .key("trunc_narrow")
                    .font(style)
                    .color(BASE)
                    .size(5.0, 24.0)
                    .truncate(),
            )
    }

    let (m, _) = GridMeasurer::new(10.0, 20.0);
    let mut field = TextEdit::new("hello world");
    field.focused = true;
    field.anchor = 2;
    field.focus = 7;

    let mut rt = Runtime::with_text(State { field }, view, (200.0, 140.0), Env::new(true, 1.0), text_system_with(m));
    rt.window_focus(true);
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0);

    // Selection 2..7 splits "hello world" into 3 sub-runs with exact origins and colors.
    let sel_runs = runs_for(snap, "sel_field");
    assert_eq!(sel_runs.len(), 3, "expected 3 split runs for selected_ink, got {sel_runs:?}");
    assert_eq!(&sel_runs[0].display[sel_runs[0].bytes.clone()], "he");
    assert!(approx(sel_runs[0].baseline_origin[0], 0.0, 1e-3));
    assert!(approx_color(sel_runs[0].color, BASE, 1e-4));
    assert_eq!(&sel_runs[1].display[sel_runs[1].bytes.clone()], "llo w");
    assert!(approx(sel_runs[1].baseline_origin[0], 20.0, 1e-3));
    assert!(approx_color(sel_runs[1].color, SEL_INK, 1e-4));
    assert_eq!(&sel_runs[2].display[sel_runs[2].bytes.clone()], "orld");
    assert!(approx(sel_runs[2].baseline_origin[0], 70.0, 1e-3));
    assert!(approx_color(sel_runs[2].color, BASE, 1e-4));

    // Highlight foreground splits "alpha beta" into "alpha " (BASE) and "beta" (HL_FG).
    let hl_runs = runs_for(snap, "hl_text");
    assert_eq!(hl_runs.len(), 2, "expected 2 split runs for highlight fg, got {hl_runs:?}");
    assert_eq!(&hl_runs[0].display[hl_runs[0].bytes.clone()], "alpha ");
    assert!(approx_color(hl_runs[0].color, BASE, 1e-4));
    assert_eq!(&hl_runs[1].display[hl_runs[1].bytes.clone()], "beta");
    assert!(approx(hl_runs[1].baseline_origin[0], 60.0, 1e-3));
    assert!(approx_color(hl_runs[1].color, HL_FG, 1e-4));
    assert!(snap.commands.iter().any(|c| matches!(c, PaintCommand::Fill { key: Some(k), role: "highlight", .. } if k.as_ref() == "hl_text")));

    // Truncated custom text (100pt text in 40pt box) elides to "abc…" to fit the 40pt box.
    let trunc_runs = runs_for(snap, "trunc");
    assert_eq!(trunc_runs.len(), 1);
    assert_eq!(&trunc_runs[0].display[trunc_runs[0].bytes.clone()], "abc…");
    assert!(
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("trunc"))
            .expect("trunc node")
            .elided
            .is_some()
    );

    // Narrower-than-ellipsis truncated custom text (5pt box) keeps "a…" and emits PushClip.
    let narrow_runs = runs_for(snap, "trunc_narrow");
    assert_eq!(narrow_runs.len(), 1);
    assert_eq!(&narrow_runs[0].display[narrow_runs[0].bytes.clone()], "a…");
    let trunc_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("trunc_narrow")))
        .expect("trunc_narrow run");
    let has_trunc_clip = snap.commands[..trunc_pos].iter().rev().any(|c| {
        matches!(c, PaintCommand::PushClip(rb) if approx(rb.rect[2], 5.0, 1.0))
    });
    assert!(has_trunc_clip, "overflowing truncated custom text must emit PushClip");
}

#[test]
fn custom_text_minimal_measurer_without_clusters_still_emits_text_run() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 60.0)
            .child(text("hello").key("minimal").font(TextStyle::new(14.0, 400.0)).color(Color::WHITE))
    }

    let m = GridMeasurer::without_clusters(10.0, 20.0);
    let mut rt = Runtime::with_text((), view, (160.0, 60.0), Env::new(true, 1.0), text_system_with(m));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty());
    assert_eq!(rt.core().text.shaped, 0);

    let runs = runs_for(snap, "minimal");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].bytes, 0..5);
    assert_eq!(runs[0].clusters.len(), 1);
    assert_eq!(runs[0].clusters[0].bytes, 0..5);
    assert!(approx(runs[0].clusters[0].x, 0.0, 1e-3));
    assert!(approx(runs[0].clusters[0].advance, 50.0, 1e-3));
}

#[test]
fn custom_text_field_placeholder_empty_and_non_empty_frame_snapshot() {
    const INK: Color = Color { r: 0.9, g: 0.9, b: 0.95, a: 1.0 };
    const PL_COLOR: Color = Color { r: 0.5, g: 0.55, b: 0.6, a: 1.0 };

    struct State {
        field: TextEdit,
        hint: &'static str,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let base_style = TextStyle::new(14.0, 400.0).lh(16.0);
        let pl_style = TextStyle::new(13.0, 400.0).lh(16.0);
        col().size(200.0, 60.0).child(
            text_input(&s.field, base_style)
                .key("field")
                .color(INK)
                .size(160.0, 24.0)
                .placeholder(s.hint, PL_COLOR)
                .placeholder_font(pl_style)
                .on_edit(|st: &mut State| &mut st.field),
        )
    }

    let (m, seen) = GridMeasurer::new(10.0, 16.0);
    let mut rt = Runtime::with_text(
        State { field: TextEdit::new(""), hint: "Hint" },
        view,
        (200.0, 60.0),
        Env::new(true, 1.0),
        text_system_with(m),
    );

    // 1. Empty field with non-empty placeholder: spec holds a cached shape key for "", and
    //    snapshot_text_field lays out the placeholder under the custom measurer without panic.
    let empty_out = rt.frame_snapshot(0.0);
    let empty_snap = &empty_out.snapshot;
    assert_balanced(empty_snap);
    assert!(empty_snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", empty_snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0, "custom placeholder must invoke zero Parley shaping");
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    let pl_runs = runs_for(empty_snap, "field");
    assert_eq!(pl_runs.len(), 1, "expected one placeholder run, got {pl_runs:?}");
    assert!(pl_runs[0].placeholder);
    assert!(!pl_runs[0].redacted);
    assert_eq!(pl_runs[0].display.as_ref(), "Hint");
    assert_eq!(pl_runs[0].bytes, 0..4);
    assert_eq!(pl_runs[0].style, TextStyle::new(13.0, 400.0).lh(16.0));
    assert!(approx_color(pl_runs[0].color, PL_COLOR, 1e-4));
    assert!(seen.borrow().iter().any(|(d, _, _, _, _)| d == "Hint"));

    // 2. Non-empty field: emits the entered text run with base style/color and no placeholder run.
    rt.update(|s, _| {
        s.field = TextEdit::new("Hello");
    });
    let filled_out = rt.frame_snapshot(1.0 / 60.0);
    let filled_snap = &filled_out.snapshot;
    assert_balanced(filled_snap);
    assert!(filled_snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", filled_snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0, "custom entered text must invoke zero Parley shaping");
    let text_runs = runs_for(filled_snap, "field");
    assert_eq!(text_runs.len(), 1, "expected one entered text run, got {text_runs:?}");
    assert!(!text_runs[0].placeholder);
    assert!(!text_runs[0].redacted);
    assert_eq!(text_runs[0].display.as_ref(), "Hello");
    assert_eq!(text_runs[0].bytes, 0..5);
    assert_eq!(text_runs[0].style, TextStyle::new(14.0, 400.0).lh(16.0));
    assert!(approx_color(text_runs[0].color, INK, 1e-4));

    // 3. Clearing back to empty with a new placeholder re-emits the placeholder cleanly at 2x scale.
    rt.update(|s, _| {
        s.field = TextEdit::new("");
        s.hint = "Type again";
    });
    rt.set_viewport((200.0, 60.0), 2.0);
    let cleared_out = rt.frame_snapshot(2.0 / 60.0);
    let cleared_snap = &cleared_out.snapshot;
    assert_balanced(cleared_snap);
    assert!(cleared_snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", cleared_snap.diagnostics);
    assert_eq!(rt.core().text.shaped, 0, "cleared custom placeholder must invoke zero Parley shaping");
    let cleared_runs = runs_for(cleared_snap, "field");
    assert_eq!(cleared_runs.len(), 1, "expected one cleared placeholder run, got {cleared_runs:?}");
    assert!(cleared_runs[0].placeholder);
    assert_eq!(cleared_runs[0].display.as_ref(), "Type again");
    assert_eq!(cleared_runs[0].bytes, 0..10);
    assert!(approx_color(cleared_runs[0].color, PL_COLOR, 1e-4));
}

#[test]
fn exact_fit_single_line_input_scrolled_for_caret_emits_inner_clip() {
    struct State {
        exact: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(120.0, 40.0).child(
            text_input(&s.exact, style)
                .key("exact")
                .single_line()
                .color(Color::WHITE)
                .size(60.0, 24.0)
                .px(10.0)
                .on_edit(|st: &mut State| &mut st.exact),
        )
    }

    // 4 chars * 10pt = 40pt == inner width (60pt - 2 * 10pt padding).
    let (m, _) = GridMeasurer::new(10.0, 20.0);
    let mut exact = TextEdit::new("abcd");
    exact.focused = true;
    exact.anchor = 0;
    exact.focus = 0;

    let mut rt = Runtime::with_text(State { exact }, view, (120.0, 40.0), Env::new(true, 1.0), text_system_with(m));
    rt.window_focus(true);

    let at_start = rt.frame_snapshot(0.0).snapshot;
    assert_balanced(&at_start);
    let start_runs = runs_for(&at_start, "exact");
    assert_eq!(start_runs.len(), 1);
    assert!(approx(start_runs[0].baseline_origin[0], 10.0, 1e-3));

    rt.update(|s, _| {
        s.exact.anchor = 4;
        s.exact.focus = 4;
    });
    let at_end = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert_balanced(&at_end);
    assert!(at_end.diagnostics.is_empty(), "unexpected diagnostics: {:?}", at_end.diagnostics);
    let end_runs = runs_for(&at_end, "exact");
    assert_eq!(end_runs.len(), 1);
    assert!(end_runs[0].baseline_origin[0] < 10.0, "expected left scroll for trailing caret, got x={}", end_runs[0].baseline_origin[0]);
    let pos = at_end
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Text(r) if r.key.as_deref() == Some("exact")))
        .expect("exact run");
    let has_inner_clip = at_end.commands[..pos].iter().rev().any(|c| {
        matches!(c, PaintCommand::PushClip(rb) if approx(rb.rect[0], 10.0, 0.5) && approx(rb.rect[2], 40.0, 0.5))
    });
    assert!(has_inner_clip, "exact-fit scrolled input must emit inner horizontal PushClip: {:?}", &at_end.commands[..pos]);

    rt.frame(2.0 / 60.0);
    let has_live_inner_clip = rt.core().instances.iter().any(|inst| {
        approx(inst.clip[0], 10.0, 0.5) && approx(inst.clip[2], 50.0, 0.5)
    });
    assert!(has_live_inner_clip, "live GPU paint must apply the same inner horizontal clip [10, 50]");
}
