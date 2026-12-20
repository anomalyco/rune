//! SVG `<text>`, `<tspan>`, `<tref>`, and `<foreignObject>` plain-text layout & outline emission.

use crate::geom::Transform;

use crate::compile::defs::DefsTable;
use crate::compile::style::{DominantBaseline, InheritedStyle, TextAnchor};
use crate::css::{ResolvedProps, Stylesheet};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::PathBuf;
use crate::xml::{Length, NodeId, NodeKind, NsKind, XmlDoc};

use super::{FontSet, shape_run_to_path};

/// A styled glyph outline run emitted from a `<text>` or `<foreignObject>` element.
pub(crate) struct StyledGlyphPath {
    pub(crate) path: PathBuf,
    pub(crate) style: InheritedStyle,
}

pub(crate) struct TextSpanRun {
    pub(crate) text: String,
    pub(crate) style: InheritedStyle,
    pub(crate) new_x: Option<f32>,
    pub(crate) new_y: Option<f32>,
    pub(crate) dx: f32,
    pub(crate) dy: f32,
}

/// Compiles a `<text>` or `<foreignObject>` element into positioned glyph outlines.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_text_element(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    node: NodeId,
    ancestors: &[NodeId],
    base_style: &InheritedStyle,
    vp: [f32; 2],
    fonts: &FontSet,
    budget: &mut CompileBudget,
) -> Result<Vec<StyledGlyphPath>, SvgError> {
    if fonts.is_empty() {
        return Ok(Vec::new());
    }

    let is_foreign = matches!(doc.element_tag(node), Some((NsKind::Svg, "foreignObject")));
    let base_x = parse_first_coord(doc.attr(node, "x"), vp[0], base_style.font_size).unwrap_or(0.0);
    let base_y = parse_first_coord(doc.attr(node, "y"), vp[1], base_style.font_size).unwrap_or(0.0);
    let base_dx = parse_first_coord(doc.attr(node, "dx"), vp[0], base_style.font_size).unwrap_or(0.0);
    let base_dy = parse_first_coord(doc.attr(node, "dy"), vp[1], base_style.font_size).unwrap_or(0.0);

    if is_foreign {
        // Plain-text fallback for `<foreignObject>`: collect text content and lay out at (x, y + ascent).
        let raw = doc.collect_text(node, budget.max_text_bytes)?;
        let text = collapse_svg_ws(&raw, base_style.xml_space_preserve);
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let Some(face) = fonts.select_face(&base_style.font_family, base_style.font_weight, base_style.font_italic) else {
            return Ok(Vec::new());
        };
        let Some((path_opt, _, ascent, _)) = shape_run_to_path(
            face,
            &text,
            base_style.font_size,
            base_style.font_weight,
            base_style.letter_spacing,
            base_x,
            base_y + base_style.font_size,
        ) else {
            return Ok(Vec::new());
        };
        let _ = ascent;
        return Ok(path_opt
            .map(|path| StyledGlyphPath {
                path,
                style: base_style.clone(),
            })
            .into_iter()
            .collect());
    }

    // Collect styled runs iteratively across `<text>`, `<tspan>`, `<tref>`, `<a>`.
    let mut runs: Vec<TextSpanRun> = Vec::new();
    collect_text_runs(doc, sheet, defs, node, ancestors, base_style, vp, budget, &mut runs)?;
    if runs.is_empty() {
        return Ok(Vec::new());
    }

    // Group runs into positioned chunks (each explicit `x` or `y` starts a new SVG text chunk
    // anchored independently by `text-anchor`).
    let mut chunks: Vec<(f32, f32, TextAnchor, Vec<(Option<PathBuf>, InheritedStyle, f32, f32, f32)>)> =
        Vec::new();
    let mut cur_x = base_x + base_dx;
    let mut cur_y = base_y + base_dy;

    for (idx, run) in runs.into_iter().enumerate() {
        let starts_chunk = idx == 0 || run.new_x.is_some() || run.new_y.is_some();
        if let Some(nx) = run.new_x {
            cur_x = nx;
        }
        if let Some(ny) = run.new_y {
            cur_y = ny;
        }
        cur_x += run.dx;
        cur_y += run.dy;

        if starts_chunk {
            chunks.push((cur_x, cur_y, run.style.text_anchor, Vec::new()));
        }

        let Some(face) = fonts.select_face(&run.style.font_family, run.style.font_weight, run.style.font_italic) else {
            continue;
        };
        if let Some((path_opt, adv, ascent, descent)) = shape_run_to_path(
            face,
            &run.text,
            run.style.font_size,
            run.style.font_weight,
            run.style.letter_spacing,
            cur_x,
            cur_y,
        ) {
            let baseline_shift = dominant_baseline_offset(run.style.dominant_baseline, ascent, descent, run.style.font_size);
            if let Some(chunk) = chunks.last_mut() {
                chunk.3.push((path_opt, run.style, adv, baseline_shift, cur_x));
            }
            cur_x += adv;
        }
    }

    let mut out = Vec::new();
    for (_cx, _cy, anchor, items) in chunks {
        let total_adv: f32 = items.iter().map(|i| i.2).sum();
        let anchor_dx = match anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -total_adv * 0.5,
            TextAnchor::End => -total_adv,
        };
        for (path_opt, style, _adv, baseline_dy, _) in items {
            let Some(mut path) = path_opt else { continue };
            if anchor_dx.abs() > 1e-4 || baseline_dy.abs() > 1e-4 {
                let shift = Transform::new(1.0, 0.0, 0.0, 1.0, anchor_dx, baseline_dy);
                if !path.transform_in_place(shift) {
                    continue;
                }
            }
            out.push(StyledGlyphPath { path, style });
        }
    }
    Ok(out)
}

#[derive(Default)]
struct WsStreamState {
    started_non_ws: bool,
    prev_was_ws: bool,
}

#[derive(Clone, Copy, Default)]
struct PendingPos {
    x: Option<f32>,
    y: Option<f32>,
    dx: f32,
    dy: f32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_text_runs(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    root: NodeId,
    base_ancestors: &[NodeId],
    base_style: &InheritedStyle,
    vp: [f32; 2],
    budget: &mut CompileBudget,
    runs: &mut Vec<TextSpanRun>,
) -> Result<(), SvgError> {
    enum Frame {
        Child(NodeId, InheritedStyle),
        PopElement {
            saved_pending: PendingPos,
            runs_before: usize,
        },
    }

    let mut ancestors: Vec<NodeId> = base_ancestors.to_vec();
    let mut stack: Vec<Frame> = Vec::new();
    let children: Vec<NodeId> = doc.children(root).collect();
    for cid in children.into_iter().rev() {
        stack.push(Frame::Child(cid, base_style.clone()));
    }

    let mut ws_state = WsStreamState::default();
    let mut pending = PendingPos::default();
    let mut props = ResolvedProps::new();

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::PopElement {
                saved_pending,
                runs_before,
            } => {
                ancestors.pop();
                if runs.len() == runs_before {
                    pending = saved_pending;
                }
            }
            Frame::Child(nid, mut style) => {
                match doc.node(nid).kind {
                    NodeKind::Text(raw) => {
                        let text =
                            stream_svg_ws(doc.str(raw), style.xml_space_preserve, &mut ws_state);
                        if !text.is_empty() {
                            runs.push(TextSpanRun {
                                text,
                                style,
                                new_x: pending.x.take(),
                                new_y: pending.y.take(),
                                dx: std::mem::take(&mut pending.dx),
                                dy: std::mem::take(&mut pending.dy),
                            });
                        }
                    }
                    NodeKind::Element { ns: NsKind::Svg, tag, .. } => {
                        let t = doc.str(tag);
                        if !matches!(t, "tspan" | "tref" | "a" | "textPath") {
                            continue;
                        }
                        ancestors.push(nid);
                        if let Some(sp) = doc.xml_attr(nid, "space") {
                            style.xml_space_preserve = sp == "preserve";
                        }
                        sheet.resolve_props_into(doc, &ancestors, budget, &mut props)?;
                        let local = style.apply_props(&props, None, vp);
                        if local.display_none || !style.visible {
                            ancestors.pop();
                            continue;
                        }
                        let ex = parse_first_coord(doc.attr(nid, "x"), vp[0], style.font_size);
                        let ey = parse_first_coord(doc.attr(nid, "y"), vp[1], style.font_size);
                        let edx = parse_first_coord(doc.attr(nid, "dx"), vp[0], style.font_size).unwrap_or(0.0);
                        let edy = parse_first_coord(doc.attr(nid, "dy"), vp[1], style.font_size).unwrap_or(0.0);

                        if t == "tref" {
                            if let Some(href) = doc.href(nid)
                                && let Some(tid) = href.trim().strip_prefix('#')
                                && let Some(target) = defs.get(tid)
                            {
                                let raw = doc.collect_text(target, budget.max_tref_bytes)?;
                                let text = stream_svg_ws(&raw, style.xml_space_preserve, &mut ws_state);
                                if !text.is_empty() {
                                    runs.push(TextSpanRun {
                                        text,
                                        style,
                                        new_x: ex.or(pending.x),
                                        new_y: ey.or(pending.y),
                                        dx: pending.dx + edx,
                                        dy: pending.dy + edy,
                                    });
                                    pending = PendingPos::default();
                                }
                            }
                            ancestors.pop();
                            continue;
                        }

                        let saved_pending = pending;
                        let runs_before = runs.len();
                        if let Some(x) = ex {
                            pending.x = Some(x);
                        }
                        if let Some(y) = ey {
                            pending.y = Some(y);
                        }
                        pending.dx += edx;
                        pending.dy += edy;

                        stack.push(Frame::PopElement {
                            saved_pending,
                            runs_before,
                        });
                        let sub: Vec<NodeId> = doc.children(nid).collect();
                        for cid in sub.into_iter().rev() {
                            stack.push(Frame::Child(cid, style.clone()));
                        }
                    }
                    NodeKind::Element { .. } => {}
                }
            }
        }
    }

    trim_trailing_default_ws(runs);
    Ok(())
}

fn parse_first_coord(raw: Option<&str>, vp_len: f32, font_size: f32) -> Option<f32> {
    let tok = raw?.split(|c: char| c.is_ascii_whitespace() || c == ',').find(|s| !s.is_empty())?;
    Length::parse(tok).map(|l| l.resolve(vp_len, font_size))
}

fn stream_svg_ws(raw: &str, preserve: bool, state: &mut WsStreamState) -> String {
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

fn trim_trailing_default_ws(runs: &mut Vec<TextSpanRun>) {
    while let Some(last) = runs.last_mut() {
        if last.style.xml_space_preserve {
            break;
        }
        let trimmed_len = last.text.trim_end_matches(' ').len();
        if trimmed_len == last.text.len() {
            break;
        }
        last.text.truncate(trimmed_len);
        if last.text.is_empty() {
            runs.pop();
        } else {
            break;
        }
    }
}

fn collapse_svg_ws(raw: &str, preserve: bool) -> String {
    let mut state = WsStreamState::default();
    let mut out = stream_svg_ws(raw, preserve, &mut state);
    if !preserve {
        out.truncate(out.trim_end_matches(' ').len());
    }
    out
}

fn dominant_baseline_offset(b: DominantBaseline, ascent: f32, descent: f32, font_size: f32) -> f32 {
    match b {
        DominantBaseline::Auto | DominantBaseline::Alphabetic => 0.0,
        DominantBaseline::Middle | DominantBaseline::Central => (ascent + descent) * 0.5,
        DominantBaseline::Hanging => ascent * 0.8,
        DominantBaseline::TextBeforeEdge => ascent,
        DominantBaseline::TextAfterEdge | DominantBaseline::Ideographic => descent,
        DominantBaseline::Mathematical => font_size * 0.35,
    }
}