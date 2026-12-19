//! Regression tests for:
//! - `#5897`: `frame_snapshot` `mirror_in_rtl()` icon rotation composition matching GPU paint.
//! - `#5898`: `frame_snapshot` IME `"composition"` fill clipping, exact `TextLayout::Custom`
//!   clause widths (no lossy 1pt inset), live paint parity, and `ElementInfo::preedit_range` /
//!   `ElementInfo::single_line_scroll`.
//! - `#5899`: `El::trailing_on_last_line` measurement and placement under `TextLayout::Custom`.

use std::f32::consts::FRAC_PI_4;
use std::rc::Rc;

use crate::edit::{Clause, Ime};
use crate::text::{
    CaretSide, CaretStop, FontConfig, Icon, LineEnd, MeasuredLine, MeasuredText, PlainAlign,
    PlainWrap, TextLayout, TextMeasureRequest, TextMeasurer, TextSystem, TextWidth, VisualCluster,
};
use crate::{
    Color, Cx, DecorationStyle, Direction, El, ElementInfo, Env, FrameSnapshot, PaintCommand,
    Runtime, TextEdit, TextStyle, col, el, icon, text, text_input,
};

const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");

static DIR_ICON: Icon = Icon {
    name: "dir-chevron",
    view: 24.0,
    body: r#"<path d="M9 6l6 6-6 6" stroke="currentColor" stroke-width="2" fill="none"/>"#,
};

struct CellMeasurer {
    cell_w: f32,
    line_h: f32,
}

impl CellMeasurer {
    fn new(cell_w: f32, line_h: f32) -> Rc<Self> {
        Rc::new(Self { cell_w, line_h })
    }
}

impl TextMeasurer for CellMeasurer {
    fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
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
            let chars: Vec<(usize, usize)> =
                para.char_indices().map(|(i, c)| (i, i + c.len_utf8())).collect();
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
                    carets: vec![CaretStop {
                        byte: pstart,
                        side: CaretSide::Downstream,
                        x: 0.0,
                    }],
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
                        if req.wrap != PlainWrap::NoWrap
                            && !clusters.is_empty()
                            && x + cw > max_w + 1e-4
                        {
                            wrapped = true;
                            break;
                        }
                        clusters.push(VisualCluster {
                            bytes: (pstart + cs)..(pstart + ce),
                            x: x..(x + cw),
                        });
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
                            side: if soft_last {
                                CaretSide::Upstream
                            } else {
                                CaretSide::Downstream
                            },
                            x: cl.x.end,
                        });
                    }
                    lines.push(MeasuredLine {
                        bytes: (pstart + lstart)..(pstart + lend),
                        end: if wrapped {
                            LineEnd::SoftWrap
                        } else if nl.is_some() {
                            LineEnd::HardBreak
                        } else {
                            LineEnd::EndOfText
                        },
                        top,
                        height: self.line_h,
                        baseline: top + self.line_h * 0.8,
                        advance: x,
                        full_advance: x,
                        clusters,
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

fn find_el<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn apply_rot(angle: f32, p: [f32; 2]) -> [f32; 2] {
    let (s, c) = angle.sin_cos();
    [c * p[0] - s * p[1], s * p[0] + c * p[1]]
}

#[test]
fn mirror_in_rtl_icon_rotation_matches_gpu_orientation_in_snapshot() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 160.0)
            .child(
                col()
                    .dir(Direction::Rtl)
                    .size(120.0, 80.0)
                    .child(
                        icon(&DIR_ICON, 24.0)
                            .key("rtl_mirror_rot")
                            .color(Color::WHITE)
                            .mirror_in_rtl()
                            .icon_rotation(FRAC_PI_4),
                    )
                    .child(
                        icon(&DIR_ICON, 24.0)
                            .key("rtl_mirror_zero")
                            .color(Color::WHITE)
                            .mirror_in_rtl(),
                    )
                    .child(
                        icon(&DIR_ICON, 24.0)
                            .key("rtl_plain_rot")
                            .color(Color::WHITE)
                            .icon_rotation(FRAC_PI_4),
                    ),
            )
            .child(
                icon(&DIR_ICON, 24.0)
                    .key("ltr_mirror_rot")
                    .color(Color::WHITE)
                    .mirror_in_rtl()
                    .icon_rotation(FRAC_PI_4),
            )
    }

    let mut rt = Runtime::new((), view, (160.0, 160.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "diagnostics: {:?}", snap.diagnostics);

    let els = rt.elements();
    let idx_of = |k: &str| els.iter().position(|e| e.key.as_deref() == Some(k)).unwrap();

    // Walk commands tracking whether the immediately enclosing transform is a horizontal mirror.
    let mut stack: Vec<Option<[f32; 6]>> = Vec::new();
    let mut found: Vec<(usize, [f32; 4], f32, Option<[f32; 6]>)> = Vec::new();
    for cmd in &snap.commands {
        match cmd {
            PaintCommand::PushTransform(m) => stack.push(Some(*m)),
            PaintCommand::PushClip(_) | PaintCommand::PushOpacityGroup(_) => stack.push(None),
            PaintCommand::Pop => {
                stack.pop();
            }
            PaintCommand::Icon { element_index: Some(ei), rect, rotation, .. } => {
                let outer_tx = stack.iter().rev().find_map(|m| *m);
                found.push((*ei, *rect, *rotation, outer_tx));
            }
            _ => {}
        }
    }

    let lookup = |k: &str| {
        let i = idx_of(k);
        found
            .iter()
            .copied()
            .find(|(ei, ..)| *ei == i)
            .unwrap_or_else(|| panic!("missing PaintCommand::Icon for {k}"))
    };

    // 1. RTL + mirror_in_rtl + icon_rotation(+FRAC_PI_4):
    //    GPU mirrors first (`Facing::Mirrored`) and rotates second by `node.vis.icon_turn`
    //    (`-FRAC_PI_4`): `R(-FRAC_PI_4) * MirrorX`.
    //    Snapshot wraps `Icon { rotation: +FRAC_PI_4 }` inside `PushTransform(MirrorX)`:
    //    `MirrorX * R(+FRAC_PI_4) == R(-FRAC_PI_4) * MirrorX`.
    let (i_mr, rect_mr, rot_mr, tx_mr) = lookup("rtl_mirror_rot");
    let cx = rect_mr[0] + rect_mr[2] * 0.5;
    let m = tx_mr.expect("mirrored RTL icon must push horizontal mirror transform");
    assert!(
        approx(m[0], -1.0, 1e-5)
            && approx(m[1], 0.0, 1e-5)
            && approx(m[2], 0.0, 1e-5)
            && approx(m[3], 1.0, 1e-5)
            && approx(m[4], 2.0 * cx, 1e-4)
            && approx(m[5], 0.0, 1e-5),
        "unexpected mirror matrix {m:?} for cx={cx}"
    );
    assert!(approx(rot_mr, FRAC_PI_4, 1e-5), "expected +FRAC_PI_4 inside MirrorX, got {rot_mr}");

    let gpu_turn = rt.core().tree.nodes[i_mr].vis.icon_turn;
    assert!(approx(gpu_turn, -FRAC_PI_4, 1e-5), "GPU icon_turn should be negated: {gpu_turn}");
    // Compare transformed unit vector `(1, 0)` (tip of a right-pointing chevron) under both pipelines.
    let probe = [1.0, 0.0];
    let gpu_pt = apply_rot(gpu_turn, [-probe[0], probe[1]]);
    let snap_rot_pt = apply_rot(rot_mr, probe);
    let snap_pt = [-snap_rot_pt[0], snap_rot_pt[1]];
    assert!(
        approx(gpu_pt[0], snap_pt[0], 1e-5) && approx(gpu_pt[1], snap_pt[1], 1e-5),
        "GPU {gpu_pt:?} vs snapshot {snap_pt:?} orientation mismatch"
    );

    // 2. RTL + mirror_in_rtl + 0.0 rotation: preserves positive +0.0 (never -0.0).
    let (_, _, rot_zero, tx_zero) = lookup("rtl_mirror_zero");
    assert!(tx_zero.is_some());
    assert_eq!(rot_zero, 0.0);
    assert!(!rot_zero.is_sign_negative());

    // 3. RTL without mirror_in_rtl: no mirror transform, authored rotation unchanged.
    let (_, _, rot_plain, tx_plain) = lookup("rtl_plain_rot");
    assert!(tx_plain.is_none());
    assert!(approx(rot_plain, FRAC_PI_4, 1e-5));

    // 4. LTR with mirror_in_rtl: no mirror transform, authored rotation unchanged.
    let (_, _, rot_ltr, tx_ltr) = lookup("ltr_mirror_rot");
    assert!(tx_ltr.is_none());
    assert!(approx(rot_ltr, FRAC_PI_4, 1e-5));
}

#[test]
fn ime_composition_custom_layout_exact_widths_clip_culling_and_element_info() {
    const COMP_INK: Color = Color { r: 0.25, g: 0.75, b: 0.5, a: 1.0 };

    struct State {
        wide: TextEdit,
        narrow: TextEdit,
        secret: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(1.0, 400.0).lh(1.0);
        col()
            .size(40.0, 24.0)
            .child(
                text_input(&s.wide, style)
                    .key("wide")
                    .single_line()
                    .size(30.0, 6.0)
                    .color(COMP_INK)
                    .on_edit(|st: &mut State| &mut st.wide),
            )
            .child(
                text_input(&s.narrow, style)
                    .key("narrow")
                    .single_line()
                    .size(6.0, 6.0)
                    .color(COMP_INK)
                    .on_edit(|st: &mut State| &mut st.narrow),
            )
            .child(
                text_input(&s.secret, style)
                    .key("secret")
                    .single_line()
                    .size(20.0, 6.0)
                    .color(COMP_INK)
                    .on_edit(|st: &mut State| &mut st.secret),
            )
    }

    // 1pt = 1 cell grid: clauses of lengths 3, 4, 5 (target), and 6 cells.
    let mut wide = TextEdit::new("");
    wide.focused = true;
    assert!(!wide.ime(&Ime::Preedit(
        "abcdefghijklmno123".to_owned(),
        Some((18, 18)),
        vec![
            Clause::new(0..3),
            Clause::new(3..7),
            Clause::new(7..12).target(),
            Clause::new(12..18),
        ],
    )).submit);

    let narrow = TextEdit::new("0123456789");
    let mut secret = TextEdit::new("hunter2");
    secret.set_secure(true);

    let state = State { wide, narrow, secret };
    let mut rt = Runtime::with_text(
        state,
        view,
        (40.0, 24.0),
        Env::new(true, 1.0),
        text_system_with(CellMeasurer::new(1.0, 1.0)),
    );
    rt.window_focus(true);
    let out = rt.frame_snapshot(0.0);
    assert_balanced(&out.snapshot);

    let comp_rects: Vec<[f32; 4]> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill {
                key: Some(k),
                role: "composition",
                shape,
                decoration_style: Some(DecorationStyle::Solid),
                ..
            } if k.as_ref() == "wide" => Some(shape.rect),
            _ => None,
        })
        .collect();
    assert_eq!(comp_rects.len(), 4, "all 4 clauses emitted: {comp_rects:?}");
    let expected = [
        (0.0, 3.0, 1.0),
        (3.0, 4.0, 1.0),
        (7.0, 5.0, 2.0),
        (12.0, 6.0, 1.0),
    ];
    for (got, (ex, ew, eh)) in comp_rects.iter().zip(expected) {
        assert!(
            approx(got[0], ex, 1e-4) && approx(got[2], ew, 1e-4) && approx(got[3], eh, 1e-4),
            "custom composition rect must preserve exact cell span without 1pt inset: got={got:?} expected=({ex}, w={ew}, h={eh})"
        );
    }

    // Live paint (`frame()`) matches snapshot geometry for `TextLayout::Custom` clauses.
    rt.frame(1.0 / 60.0);
    let live_comp_widths: Vec<f32> = rt
        .core()
        .instances
        .iter()
        .filter(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect)
                && inst.rect[1] < 4.0
                && (approx(inst.rect[3], 1.0, 1e-4) || approx(inst.rect[3], 2.0, 1e-4))
                && inst.rect[2] >= 2.5
        })
        .map(|inst| inst.rect[2])
        .collect();
    assert_eq!(live_comp_widths, vec![3.0, 4.0, 5.0, 6.0], "live paint must match snapshot widths");

    // `ElementInfo` reports `preedit_range` and `single_line_scroll`.
    let els = rt.elements();
    let wide_el = find_el(&els, "wide");
    assert_eq!(wide_el.preedit_range, Some([0, 18]));
    assert!(approx(wide_el.single_line_scroll, 0.0, 1e-4));
    let secret_el = find_el(&els, "secret");
    assert_eq!(secret_el.preedit_range, None);
    assert_eq!(secret_el.single_line_scroll, 0.0);

    // Focus narrow single-line field with long prefix + two IME clauses so the first clause
    // scrolls completely past the left clip edge and must be culled by `rect_in_clip`.
    rt.update(|s, _| {
        s.wide.focused = false;
        s.narrow.focused = true;
        s.narrow.anchor = 10;
        s.narrow.focus = 10;
        assert!(!s.narrow.ime(&Ime::Preedit(
            "aaaaabbbbb".to_owned(),
            Some((10, 10)),
            vec![Clause::new(0..5), Clause::new(5..10).target()],
        )).submit);
    });
    let out2 = rt.frame_snapshot(2.0 / 60.0);
    assert_balanced(&out2.snapshot);

    let narrow_comps: Vec<[f32; 4]> = out2
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "composition", shape, .. }
                if k.as_ref() == "narrow" =>
            {
                Some(shape.rect)
            }
            _ => None,
        })
        .collect();
    // Total display is 20pt in a 6pt box with caret at x = 20pt (caret width 2pt -> scroll = 16pt),
    // shifting clause 0 (10..15) to -6..-1 <= 0 so `rect_in_clip` culls it while clause 1 (-1..4) stays.
    assert_eq!(
        narrow_comps.len(),
        1,
        "off-clip composition clause must be culled by rect_in_clip: {narrow_comps:?}"
    );
    assert!(
        approx(narrow_comps[0][2], 5.0, 1e-4) && approx(narrow_comps[0][3], 2.0, 1e-4),
        "visible target clause keeps exact 5-cell width and 2pt height: {:?}",
        narrow_comps[0]
    );

    let els2 = rt.elements();
    let narrow_el = find_el(&els2, "narrow");
    assert_eq!(narrow_el.preedit_range, Some([10, 20]));
    assert!(
        narrow_el.single_line_scroll > 10.0,
        "expected positive single_line_scroll, got {}",
        narrow_el.single_line_scroll
    );
    // Unfocused `wide` reports no preedit_range and 0.0 scroll.
    let wide_blurred = find_el(&els2, "wide");
    assert_eq!(wide_blurred.preedit_range, None);
    assert_eq!(wide_blurred.single_line_scroll, 0.0);
}

#[test]
fn engine_ime_composition_keeps_1pt_inset_and_matches_live_paint() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(240.0, 60.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("engine_comp")
                .single_line()
                .size(200.0, 32.0)
                .color(Color::WHITE)
                .on_edit(|st: &mut TextEdit| st),
        )
    }

    let mut edit = TextEdit::new("");
    edit.focused = true;
    assert!(!edit.ime(&Ime::Preedit(
        "hello world".to_owned(),
        Some((11, 11)),
        vec![Clause::new(0..5), Clause::new(5..11).target()],
    )).submit);

    let engine_text = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
    let mut rt = Runtime::with_text(edit, view, (240.0, 60.0), Env::new(true, 1.0), engine_text);
    rt.window_focus(true);
    let out = rt.frame_snapshot(0.0);
    assert_balanced(&out.snapshot);

    let snap_rects: Vec<[f32; 4]> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "composition", shape, .. }
                if k.as_ref() == "engine_comp" =>
            {
                Some(shape.rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(snap_rects.len(), 2, "expected 2 Parley composition clauses: {snap_rects:?}");
    // Parley preserves the 1pt Chromium inset at both ends of wide clauses (`x0 >= 1.0`).
    assert!(snap_rects[0][0] >= 0.99, "first Parley clause keeps 1pt left inset: {:?}", snap_rects[0]);
    assert!(approx(snap_rects[0][3], 1.0, 1e-4));
    assert!(approx(snap_rects[1][3], 2.0, 1e-4));
    // Adjacent clauses have a 2pt visual gap between them (1pt inset on each side).
    let gap = snap_rects[1][0] - (snap_rects[0][0] + snap_rects[0][2]);
    assert!(approx(gap, 2.0, 0.25), "expected ~2pt Chromium clause separation, got {gap}");

    // Live paint (`frame()`) emits the exact same clause rects.
    rt.frame(1.0 / 60.0);
    let live_rects: Vec<[f32; 4]> = rt
        .core()
        .instances
        .iter()
        .filter(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect)
                && (approx(inst.rect[3], 1.0, 1e-4) || approx(inst.rect[3], 2.0, 1e-4))
                && inst.rect[2] > 5.0
        })
        .map(|inst| inst.rect)
        .collect();
    assert_eq!(live_rects.len(), 2, "expected 2 live Parley composition instances: {live_rects:?}");
    for (lr, sr) in live_rects.iter().zip(&snap_rects) {
        for k in 0..4 {
            assert!(approx(lr[k], sr[k], 1e-3), "live {lr:?} vs snap {sr:?}");
        }
    }
}

#[test]
fn trailing_on_last_line_works_under_custom_text_measurer() {
    struct State {
        width: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = TextStyle::new(14.0, 400.0).lh(20.0);
        let meta = TextStyle::new(11.0, 400.0).lh(20.0);
        col()
            .size(300.0, 320.0)
            .items_start()
            // 1. Fits on short last line of wrapped 2-line paragraph (12 chars at 10pt -> line0=100, line1=20).
            .child(text("0123456789ab").key("fit_plain").w(s.width).font(body).wrap())
            .child(
                text("0123456789ab")
                    .key("fit_msg")
                    .w(s.width)
                    .font(body)
                    .wrap()
                    .trailing_on_last_line(8.0, el().key("fit_ts").size(40.0, 14.0)),
            )
            // 2. Overflows onto new trailing line when last line is too wide (line1=60; 60+8+40 > 100).
            .child(
                text("0123456789abcdef")
                    .key("over_msg")
                    .w(100.0)
                    .font(body)
                    .wrap()
                    .trailing_on_last_line(8.0, el().key("over_ts").size(40.0, 14.0)),
            )
            // 3. Shrink-to-fit unconstrained bubble with custom-measured trailing text child ("12:34" = 50x20).
            .child(
                text("hi")
                    .key("bubble_msg")
                    .font(body)
                    .trailing_on_last_line(8.0, text("12:34").key("bubble_ts").font(meta)),
            )
            // 4. Taller trailing child (28pt > 20pt line height) grows container on frame 1.
            .child(
                text("ok")
                    .key("tall_msg")
                    .w(120.0)
                    .font(body)
                    .wrap()
                    .trailing_on_last_line(8.0, el().key("tall_ts").size(30.0, 28.0)),
            )
            // 5. LTR paragraph whose last line is RTL forces trailing child onto a new line below.
            .child(
                text("hello\nمرحبا")
                    .key("rtl_last_msg")
                    .w(120.0)
                    .font(body)
                    .wrap()
                    .trailing_on_last_line(8.0, el().key("rtl_last_ts").size(30.0, 14.0)),
            )
            // 6. max_lines(1) uses clamped line 0's metrics (3 chars = 30pt fits with 8+30 in 100pt).
            .child(
                text("abc\ndefghijkl")
                    .key("clamp_msg")
                    .w(100.0)
                    .font(body)
                    .wrap()
                    .max_lines(1)
                    .trailing_on_last_line(8.0, el().key("clamp_ts").size(30.0, 14.0)),
            )
    }

    let mut rt = Runtime::with_text(
        State { width: 100.0 },
        view,
        (300.0, 320.0),
        Env::new(true, 1.0),
        text_system_with(CellMeasurer::new(10.0, 20.0)),
    );
    let out = rt.frame_snapshot(0.0);
    assert_balanced(&out.snapshot);
    assert_eq!(rt.core().text.shaped, 0, "custom trailing_on_last_line must not fall back to Parley");

    // Verify all text leaves actually used `TextLayout::Custom`.
    for key in ["fit_msg", "over_msg", "bubble_msg", "bubble_ts", "tall_msg", "rtl_last_msg", "clamp_msg"] {
        let node = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"));
        assert!(
            matches!(node.text_layout(), Some(TextLayout::Custom(_))),
            "{key} must stay TextLayout::Custom"
        );
    }

    let els = rt.elements();

    // 1. Short last line fits: height matches plain 2-line text (40pt), child sits bottom-right of line 1.
    let fit_plain = find_el(&els, "fit_plain").rect;
    let fit_msg = find_el(&els, "fit_msg").rect;
    let fit_ts = find_el(&els, "fit_ts").rect;
    assert!(approx(fit_msg[3], fit_plain[3], 1e-3), "fit height: msg={fit_msg:?} plain={fit_plain:?}");
    assert!(approx(fit_ts[0], fit_msg[0] + 60.0, 1e-3), "fit_ts x: {fit_ts:?}");
    assert!(approx(fit_ts[1], fit_msg[1] + 26.0, 1e-3), "fit_ts y: {fit_ts:?}");

    // 2. Long last line overflows onto new line below: height == 40 + 14 == 54pt.
    let over_msg = find_el(&els, "over_msg").rect;
    let over_ts = find_el(&els, "over_ts").rect;
    assert!(approx(over_msg[3], 54.0, 1e-3), "overflow height: {over_msg:?}");
    assert!(approx(over_ts[0], over_msg[0] + 60.0, 1e-3), "over_ts x: {over_ts:?}");
    assert!(approx(over_ts[1], over_msg[1] + 40.0, 1e-3), "over_ts y: {over_ts:?}");

    // 3. Shrink-to-fit bubble: width == 20 + 8 + 50 == 78pt, height == 20pt.
    let bubble_msg = find_el(&els, "bubble_msg").rect;
    let bubble_ts = find_el(&els, "bubble_ts").rect;
    assert!(approx(bubble_msg[2], 78.0, 1e-3), "bubble width: {bubble_msg:?}");
    assert!(approx(bubble_msg[3], 20.0, 1e-3), "bubble height: {bubble_msg:?}");
    assert!(approx(bubble_ts[0], bubble_msg[0] + 28.0, 1e-3), "bubble_ts x: {bubble_ts:?}");
    assert!(approx(bubble_ts[1], bubble_msg[1], 1e-3), "bubble_ts y: {bubble_ts:?}");

    // 4. Taller trailing child grows height from 20pt to 28pt on frame 1.
    let tall_msg = find_el(&els, "tall_msg").rect;
    let tall_ts = find_el(&els, "tall_ts").rect;
    assert!(approx(tall_msg[3], 28.0, 1e-3), "tall height: {tall_msg:?}");
    assert!(approx(tall_ts[0], tall_msg[0] + 90.0, 1e-3), "tall_ts x: {tall_ts:?}");
    assert!(approx(tall_ts[1], tall_msg[1], 1e-3), "tall_ts y: {tall_ts:?}");

    // 5. Mixed LTR paragraph with an RTL last line overflows onto a new line below.
    let rtl_msg = find_el(&els, "rtl_last_msg").rect;
    let rtl_ts = find_el(&els, "rtl_last_ts").rect;
    assert!(approx(rtl_msg[3], 54.0, 1e-3), "rtl_last height: {rtl_msg:?}");
    assert!(approx(rtl_ts[0], rtl_msg[0] + 90.0, 1e-3), "rtl_last_ts x: {rtl_ts:?}");
    assert!(approx(rtl_ts[1], rtl_msg[1] + 40.0, 1e-3), "rtl_last_ts y: {rtl_ts:?}");

    // 6. max_lines(1): clamped to line 0 (height 20pt), trailing child fits on line 0.
    let clamp_msg = find_el(&els, "clamp_msg").rect;
    let clamp_ts = find_el(&els, "clamp_ts").rect;
    assert!(approx(clamp_msg[3], 20.0, 1e-3), "clamp height: {clamp_msg:?}");
    assert!(approx(clamp_ts[0], clamp_msg[0] + 70.0, 1e-3), "clamp_ts x: {clamp_ts:?}");
    assert!(approx(clamp_ts[1], clamp_msg[1] + 6.0, 1e-3), "clamp_ts y: {clamp_ts:?}");

    // 7. Narrowing `fit_msg` from 100pt to 60pt wraps "0123456789ab" into 2 full 60pt lines
    //    (60 + 8 + 40 > 60) and transitions trailing child cleanly onto a new line below.
    rt.update(|s, tx| {
        s.width = 60.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let els_narrow = rt.elements();
    let fit_msg2 = find_el(&els_narrow, "fit_msg").rect;
    let fit_ts2 = find_el(&els_narrow, "fit_ts").rect;
    assert!(approx(fit_msg2[3], 54.0, 1e-3), "narrowed overflow height: {fit_msg2:?}");
    assert!(approx(fit_ts2[0], fit_msg2[0] + 20.0, 1e-3), "narrowed ts x: {fit_ts2:?}");
    assert!(approx(fit_ts2[1], fit_msg2[1] + 40.0, 1e-3), "narrowed ts y: {fit_ts2:?}");
}

#[test]
fn clamped_and_truncated_rtl_last_line_places_trailing_below_under_custom_measurer() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(200.0, 200.0)
            .items_start()
            // 1. Clamped LTR paragraph whose last visible line is RTL: elided line 1 is
            //    "مرحبا…" (60pt), which would fit beside the 30pt child (60 + 8 + 30 <= 120)
            //    if RTL detection dropped elided text.
            .child(
                text("hello\nمرحبا\nworld")
                    .key("clamped_rtl_msg")
                    .w(120.0)
                    .font(body)
                    .wrap()
                    .max_lines(2)
                    .trailing_on_last_line(8.0, el().key("clamped_rtl_ts").size(30.0, 14.0)),
            )
            // 2. Single-line truncated RTL text inside an explicit LTR node: trimmed spaces
            //    yield "مرحبا…" (60pt), which would fit beside the 30pt child (60 + 8 + 30 <= 100)
            //    if RTL detection dropped elided text.
            .child(
                text("مرحبا     بالعالم")
                    .key("trunc_rtl_msg")
                    .dir(Direction::Ltr)
                    .w(100.0)
                    .font(body)
                    .truncate()
                    .trailing_on_last_line(8.0, el().key("trunc_rtl_ts").size(30.0, 14.0)),
            )
    }

    let mut rt = Runtime::with_text(
        (),
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
        text_system_with(CellMeasurer::new(10.0, 20.0)),
    );
    let out = rt.frame_snapshot(0.0);
    assert_balanced(&out.snapshot);
    assert_eq!(rt.core().text.shaped, 0, "clamped/truncated custom trailing must not fall back to Parley");

    for key in ["clamped_rtl_msg", "trunc_rtl_msg"] {
        let node = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"));
        assert!(
            matches!(node.text_layout(), Some(TextLayout::Custom(_))),
            "{key} must stay TextLayout::Custom"
        );
        assert!(node.elided.is_some(), "{key} must be elided");
        assert_eq!(node.flow(), crate::el::Flow::Ltr, "{key} must stay an LTR node");
    }

    let els = rt.elements();

    let clamped_msg = find_el(&els, "clamped_rtl_msg").rect;
    let clamped_ts = find_el(&els, "clamped_rtl_ts").rect;
    assert!(approx(clamped_msg[3], 54.0, 1e-3), "clamped RTL height: {clamped_msg:?}");
    assert!(approx(clamped_ts[0], clamped_msg[0] + 90.0, 1e-3), "clamped RTL ts x: {clamped_ts:?}");
    assert!(approx(clamped_ts[1], clamped_msg[1] + 40.0, 1e-3), "clamped RTL ts y: {clamped_ts:?}");

    let trunc_msg = find_el(&els, "trunc_rtl_msg").rect;
    let trunc_ts = find_el(&els, "trunc_rtl_ts").rect;
    assert!(approx(trunc_msg[3], 34.0, 1e-3), "truncated RTL height: {trunc_msg:?}");
    assert!(approx(trunc_ts[0], trunc_msg[0] + 70.0, 1e-3), "truncated RTL ts x: {trunc_ts:?}");
    assert!(approx(trunc_ts[1], trunc_msg[1] + 20.0, 1e-3), "truncated RTL ts y: {trunc_ts:?}");
}