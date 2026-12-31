//! SVG `<text>`, `<tspan>`, `<tref>`, and `<foreignObject>` plain-text layout & outline emission.

use std::ops::Range;
use std::rc::Rc;

use crate::compile::defs::DefsTable;
use crate::compile::style::{DominantBaseline, InheritedStyle, TextAnchor};
use crate::css::{CssScratch, PropId, ResolvedProps, Stylesheet};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::PathBuf;
use crate::xml::{Length, NodeId, NodeKind, NsKind, XmlDoc};

use super::fallback::shape_run_with_fallback;
use super::{FontSet, TextCompileScratch};

/// A styled glyph outline run emitted from a `<text>` or `<foreignObject>` element.
pub(crate) struct StyledGlyphPath {
    pub(crate) path: PathBuf,
    pub(crate) style: InheritedStyle,
}

/// Owned span run returned by the test-only `collect_text_runs` adapter.
#[cfg(test)]
pub(crate) struct TextSpanRun {
    pub(crate) text: String,
    #[allow(dead_code)]
    pub(crate) style: Rc<InheritedStyle>,
    pub(crate) new_x: Option<f32>,
    pub(crate) new_y: Option<f32>,
    pub(crate) dx: f32,
    pub(crate) dy: f32,
}

#[derive(Debug)]
struct SpanRun {
    text_range: Range<usize>,
    style: Rc<InheritedStyle>,
    new_x: Option<f32>,
    new_y: Option<f32>,
    dx: f32,
    dy: f32,
}

/// Reusable per-compile buffers for `<text>` / `<tspan>` / `<tref>` / `<foreignObject>` layout.
///
/// `new()` is `const` and leaves every container empty so SVGs without text allocate zero bytes.
#[derive(Debug, Default)]
pub(crate) struct TextLayoutScratch {
    runs: Vec<SpanRun>,
    text_arena: String,
    chunk_items: Vec<ChunkItem>,
    chunks: Vec<TextChunk>,
    ancestors: Vec<NodeId>,
    stack: Vec<Frame>,
    css_scratch: Option<CssScratch>,
}

impl TextLayoutScratch {
    /// Creates an empty layout scratch container with zero initial heap allocations.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            runs: Vec::new(),
            text_arena: String::new(),
            chunk_items: Vec::new(),
            chunks: Vec::new(),
            ancestors: Vec::new(),
            stack: Vec::new(),
            css_scratch: None,
        }
    }

    /// Clears transient per-element entries while retaining backing capacities (including the
    /// pooled `CssScratch` heap buffers, which `Stylesheet::resolve_props_into` resets on reuse).
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.runs.clear();
        self.text_arena.clear();
        self.chunk_items.clear();
        self.chunks.clear();
        self.ancestors.clear();
        self.stack.clear();
    }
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
    scratch: &mut TextCompileScratch,
    budget: &mut CompileBudget,
) -> Result<Vec<StyledGlyphPath>, SvgError> {
    if fonts.is_empty() {
        return Ok(Vec::new());
    }

    // Detach layout scratch while `shape_run_to_path` borrows the shaping side of `scratch`.
    let mut layout = std::mem::take(&mut scratch.layout);
    let result = compile_text_with_layout(
        doc,
        sheet,
        defs,
        node,
        ancestors,
        base_style,
        vp,
        fonts,
        scratch,
        budget,
        &mut layout,
    );
    layout.clear();
    scratch.layout = layout;
    result
}

#[allow(clippy::too_many_arguments)]
fn compile_text_with_layout(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    node: NodeId,
    ancestors: &[NodeId],
    base_style: &InheritedStyle,
    vp: [f32; 2],
    fonts: &FontSet,
    scratch: &mut TextCompileScratch,
    budget: &mut CompileBudget,
    layout: &mut TextLayoutScratch,
) -> Result<Vec<StyledGlyphPath>, SvgError> {
    layout.clear();

    let is_foreign = matches!(doc.element_tag(node), Some((NsKind::Svg, "foreignObject")));
    let base_x = parse_first_coord(doc.attr(node, "x"), vp[0], base_style.font_size).unwrap_or(0.0);
    let base_y = parse_first_coord(doc.attr(node, "y"), vp[1], base_style.font_size).unwrap_or(0.0);
    let base_dx = parse_first_coord(doc.attr(node, "dx"), vp[0], base_style.font_size).unwrap_or(0.0);
    let base_dy = parse_first_coord(doc.attr(node, "dy"), vp[1], base_style.font_size).unwrap_or(0.0);

    if is_foreign {
        // Plain-text fallback for `<foreignObject>`: collect text content and lay out at (x, y + ascent).
        let raw = doc.collect_text(node, budget.max_text_bytes)?;
        let range = collapse_svg_ws_into(&raw, base_style.xml_space_preserve, &mut layout.text_arena);
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let Some(face) = fonts.select_face(
            &base_style.font_family,
            base_style.font_weight,
            base_style.font_italic,
        ) else {
            return Ok(Vec::new());
        };
        let Some((path_opt, _, _, _)) = shape_run_with_fallback(
            fonts,
            face,
            &base_style.font_family,
            &layout.text_arena[range],
            base_style.font_size,
            base_style.font_weight,
            base_style.font_italic,
            base_style.letter_spacing,
            base_x,
            base_y + base_style.font_size,
            scratch,
        ) else {
            return Ok(Vec::new());
        };
        return Ok(path_opt
            .map(|path| StyledGlyphPath {
                path,
                style: base_style.clone(),
            })
            .into_iter()
            .collect());
    }

    // Collect styled runs iteratively across `<text>`, `<tspan>`, `<tref>`, `<a>`.
    collect_text_runs_into(
        doc, sheet, defs, node, ancestors, base_style, vp, budget, layout,
    )?;
    if layout.runs.is_empty() {
        return Ok(Vec::new());
    }

    // Group runs into positioned chunks (each explicit `x` or `y` starts a new SVG text chunk
    // anchored independently by `text-anchor`), stored contiguously in CSR order via `chunk.range`.
    let mut cur_x = base_x + base_dx;
    let mut cur_y = base_y + base_dy;

    for (idx, run) in layout.runs.drain(..).enumerate() {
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
            let start = layout.chunk_items.len();
            layout.chunks.push(TextChunk {
                anchor: run.style.text_anchor,
                total_adv: 0.0,
                range: start..start,
            });
        }

        let Some(face) = fonts.select_face(
            &run.style.font_family,
            run.style.font_weight,
            run.style.font_italic,
        ) else {
            continue;
        };
        if let Some((path_opt, adv, ascent, descent)) = shape_run_with_fallback(
            fonts,
            face,
            &run.style.font_family,
            &layout.text_arena[run.text_range],
            run.style.font_size,
            run.style.font_weight,
            run.style.font_italic,
            run.style.letter_spacing,
            cur_x,
            cur_y,
            scratch,
        ) {
            if let Some(chunk) = layout.chunks.last_mut() {
                chunk.total_adv += adv;
                if let Some(path) = path_opt {
                    let baseline_dy = dominant_baseline_offset(
                        run.style.dominant_baseline,
                        ascent,
                        descent,
                        run.style.font_size,
                    );
                    layout.chunk_items.push(ChunkItem {
                        path,
                        style: run.style,
                        baseline_dy,
                    });
                    chunk.range.end = layout.chunk_items.len();
                }
            }
            cur_x += adv;
        }
    }

    if layout.chunk_items.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::with_capacity(layout.chunk_items.len());
    let mut items = layout.chunk_items.drain(..);
    for chunk in layout.chunks.drain(..) {
        if chunk.range.is_empty() {
            continue;
        }
        let anchor_dx = match chunk.anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -chunk.total_adv * 0.5,
            TextAnchor::End => -chunk.total_adv,
        };
        for mut item in items.by_ref().take(chunk.range.len()) {
            if anchor_dx.abs() > 1e-4 || item.baseline_dy.abs() > 1e-4 {
                let shift = Transform::new(1.0, 0.0, 0.0, 1.0, anchor_dx, item.baseline_dy);
                if !item.path.transform_in_place(shift) {
                    continue;
                }
            }
            out.push(StyledGlyphPath {
                path: item.path,
                style: Rc::unwrap_or_clone(item.style),
            });
        }
    }
    debug_assert!(items.as_slice().is_empty());
    Ok(out)
}

#[derive(Default)]
struct WsStreamState {
    started_non_ws: bool,
    prev_was_ws: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct PendingPos {
    x: Option<f32>,
    y: Option<f32>,
    dx: f32,
    dy: f32,
}

#[derive(Debug)]
struct TextChunk {
    anchor: TextAnchor,
    total_adv: f32,
    range: Range<usize>,
}

#[derive(Debug)]
struct ChunkItem {
    path: PathBuf,
    style: Rc<InheritedStyle>,
    baseline_dy: f32,
}

#[derive(Debug)]
enum Frame {
    Child(NodeId, Rc<InheritedStyle>),
    PopElement {
        saved_pending: PendingPos,
        runs_before: usize,
    },
}

/// Bitmask of [`PropId`] variants that never mutate [`InheritedStyle`].
///
/// Mirrors `LOCAL_MASK | IGNORED_MASK` in `InheritedStyle::apply_props_cow`
/// (which is `pub(super)` to `crate::compile`). Any newly added inherited
/// property stays outside this mask and therefore conservatively triggers CoW.
const NON_INHERITED_PROP_MASK: u64 = PropId::Opacity.bit()
    | PropId::MixBlendMode.bit()
    | PropId::Display.bit()
    | PropId::VectorEffect.bit()
    | PropId::ClipPath.bit()
    | PropId::Mask.bit()
    | PropId::Filter.bit()
    | PropId::Isolation.bit()
    | PropId::MaskType.bit()
    | PropId::StopColor.bit()
    | PropId::StopOpacity.bit()
    | PropId::FloodColor.bit()
    | PropId::FloodOpacity.bit()
    | PropId::WordSpacing.bit()
    | PropId::ColorInterpolationFilters.bit()
    | PropId::Overflow.bit()
    | crate::css::ANIM_PROP_MASK;

/// Applies `xml:space` and resolved `props` to `style` copy-on-write, returning
/// `true` while the element remains rendered (`display != none` and `visible`).
fn apply_text_style_cow(
    style: &mut Rc<InheritedStyle>,
    props: &ResolvedProps<'_>,
    xml_space: Option<&str>,
    vp: [f32; 2],
) -> bool {
    if props
        .get(PropId::Display)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
    {
        return false;
    }
    if let Some(sp) = xml_space {
        let preserve = sp == "preserve";
        if preserve != style.xml_space_preserve {
            Rc::make_mut(style).xml_space_preserve = preserve;
        }
    }
    if props.mask() & !NON_INHERITED_PROP_MASK != 0 {
        Rc::make_mut(style).apply_props(props, None, vp);
    }
    style.visible
}

/// Pushes a sibling chain ending at `cid` (a container's `last_child`) onto `stack` in reverse
/// document order, sharing `style` via `Rc::clone` for preceding pushes and moving it into the
/// final push.
fn push_children_rev(
    doc: &XmlDoc,
    mut cid: NodeId,
    style: Rc<InheritedStyle>,
    stack: &mut Vec<Frame>,
) {
    while let Some(prev) = doc.node(cid).prev_sibling {
        stack.push(Frame::Child(cid, Rc::clone(&style)));
        cid = prev;
    }
    stack.push(Frame::Child(cid, style));
}

#[cfg(test)]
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
    let mut layout = TextLayoutScratch::new();
    collect_text_runs_into(
        doc,
        sheet,
        defs,
        root,
        base_ancestors,
        base_style,
        vp,
        budget,
        &mut layout,
    )?;
    for run in layout.runs.drain(..) {
        runs.push(TextSpanRun {
            text: layout.text_arena[run.text_range].to_owned(),
            style: run.style,
            new_x: run.new_x,
            new_y: run.new_y,
            dx: run.dx,
            dy: run.dy,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_text_runs_into(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    root: NodeId,
    base_ancestors: &[NodeId],
    base_style: &InheritedStyle,
    vp: [f32; 2],
    budget: &mut CompileBudget,
    layout: &mut TextLayoutScratch,
) -> Result<(), SvgError> {
    layout.runs.clear();
    layout.text_arena.clear();
    layout.ancestors.clear();
    layout.stack.clear();

    let Some(root_last_child) = doc.node(root).last_child else {
        return Ok(());
    };

    layout.ancestors.extend_from_slice(base_ancestors);
    push_children_rev(
        doc,
        root_last_child,
        Rc::new(base_style.clone()),
        &mut layout.stack,
    );

    let mut props = None;
    let result = collect_text_runs_loop(doc, sheet, defs, vp, budget, layout, &mut props);
    if let Some(resolved) = props {
        layout.css_scratch = Some(resolved.into_scratch());
    }
    layout.ancestors.clear();
    layout.stack.clear();
    if let Err(err) = result {
        layout.runs.clear();
        layout.text_arena.clear();
        return Err(err);
    }

    trim_trailing_default_ws(&mut layout.runs, &mut layout.text_arena);
    Ok(())
}

fn collect_text_runs_loop<'a>(
    doc: &'a XmlDoc,
    sheet: &'a Stylesheet,
    defs: &DefsTable,
    vp: [f32; 2],
    budget: &mut CompileBudget,
    layout: &mut TextLayoutScratch,
    props: &mut Option<ResolvedProps<'a>>,
) -> Result<(), SvgError> {
    let mut ws_state = WsStreamState::default();
    let mut pending = PendingPos::default();

    while let Some(frame) = layout.stack.pop() {
        match frame {
            Frame::PopElement {
                saved_pending,
                runs_before,
            } => {
                layout.ancestors.pop();
                if layout.runs.len() == runs_before {
                    pending = saved_pending;
                }
            }
            Frame::Child(nid, mut style) => match doc.node(nid).kind {
                NodeKind::Text(raw) => {
                    let text_range = stream_svg_ws_into(
                        doc.str(raw),
                        style.xml_space_preserve,
                        &mut ws_state,
                        &mut layout.text_arena,
                    );
                    if !text_range.is_empty() {
                        layout.runs.push(SpanRun {
                            text_range,
                            style,
                            new_x: pending.x.take(),
                            new_y: pending.y.take(),
                            dx: std::mem::take(&mut pending.dx),
                            dy: std::mem::take(&mut pending.dy),
                        });
                    }
                }
                NodeKind::Element {
                    ns: NsKind::Svg,
                    tag,
                    ..
                } => {
                    let t = doc.str(tag);
                    if !matches!(t, "tspan" | "tref" | "a" | "textPath") {
                        continue;
                    }
                    layout.ancestors.push(nid);
                    let last_child = doc.node(nid).last_child;
                    let visible = if let Some(resolved) = props.as_mut() {
                        sheet.resolve_props_into(doc, &layout.ancestors, budget, resolved)?;
                        (t == "tref" || last_child.is_some())
                            && apply_text_style_cow(
                                &mut style,
                                resolved,
                                doc.xml_attr(nid, "space"),
                                vp,
                            )
                    } else {
                        let css_scratch = layout.css_scratch.take().unwrap_or_default();
                        let resolved = props.insert(sheet.resolve_props_with(
                            doc,
                            &layout.ancestors,
                            budget,
                            css_scratch,
                        )?);
                        (t == "tref" || last_child.is_some())
                            && apply_text_style_cow(
                                &mut style,
                                resolved,
                                doc.xml_attr(nid, "space"),
                                vp,
                            )
                    };
                    if !visible {
                        layout.ancestors.pop();
                        continue;
                    }
                    let ex = parse_first_coord(doc.attr(nid, "x"), vp[0], style.font_size);
                    let ey = parse_first_coord(doc.attr(nid, "y"), vp[1], style.font_size);
                    let edx =
                        parse_first_coord(doc.attr(nid, "dx"), vp[0], style.font_size).unwrap_or(0.0);
                    let edy =
                        parse_first_coord(doc.attr(nid, "dy"), vp[1], style.font_size).unwrap_or(0.0);

                    if t == "tref" {
                        if let Some(href) = doc.href(nid)
                            && let Some(tid) = href.trim().strip_prefix('#')
                            && let Some(target) = defs.get(tid)
                        {
                            let raw = doc.collect_text(target, budget.max_tref_bytes)?;
                            let text_range = stream_svg_ws_into(
                                &raw,
                                style.xml_space_preserve,
                                &mut ws_state,
                                &mut layout.text_arena,
                            );
                            if !text_range.is_empty() {
                                layout.runs.push(SpanRun {
                                    text_range,
                                    style,
                                    new_x: ex.or(pending.x),
                                    new_y: ey.or(pending.y),
                                    dx: pending.dx + edx,
                                    dy: pending.dy + edy,
                                });
                                pending = PendingPos::default();
                            }
                        }
                        layout.ancestors.pop();
                        continue;
                    }

                    let Some(last_child) = last_child else {
                        layout.ancestors.pop();
                        continue;
                    };
                    let saved_pending = pending;
                    let runs_before = layout.runs.len();
                    if let Some(x) = ex {
                        pending.x = Some(x);
                    }
                    if let Some(y) = ey {
                        pending.y = Some(y);
                    }
                    pending.dx += edx;
                    pending.dy += edy;

                    layout.stack.push(Frame::PopElement {
                        saved_pending,
                        runs_before,
                    });
                    push_children_rev(doc, last_child, style, &mut layout.stack);
                }
                NodeKind::Element { .. } => {}
            },
        }
    }
    Ok(())
}

fn parse_first_coord(raw: Option<&str>, vp_len: f32, font_size: f32) -> Option<f32> {
    let tok = raw?
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .find(|s| !s.is_empty())?;
    Length::parse(tok).map(|l| l.resolve(vp_len, font_size))
}

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the offset of the first byte in `bytes` matching any entry of `needles` (or
/// `bytes.len()` when absent), scanning 8 bytes per word via carry-free `SWAR_LO7`.
#[inline]
fn find_any_byte<const N: usize>(bytes: &[u8], needles: [u8; N]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mut mask = 0u64;
        for b in needles {
            mask |= eq_byte(w, b);
        }
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    tail.iter()
        .position(|b| needles.contains(b))
        .map_or(bytes.len(), |off| base + off)
}

/// Appends `raw` normalized for SVG `xml:space` into `arena` and returns the appended byte range.
fn stream_svg_ws_into(
    raw: &str,
    preserve: bool,
    state: &mut WsStreamState,
    arena: &mut String,
) -> Range<usize> {
    let start = arena.len();
    if raw.is_empty() {
        return start..start;
    }
    arena.reserve(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    if preserve {
        while i < bytes.len() {
            let rel = find_any_byte(&bytes[i..], [b'\r', b'\n', b'\t']);
            if rel > 0 {
                arena.push_str(&raw[i..i + rel]);
                i += rel;
            }
            while i < bytes.len() && matches!(bytes[i], b'\r' | b'\n' | b'\t') {
                arena.push(' ');
                i += 1;
            }
        }
        state.started_non_ws = true;
        state.prev_was_ws = arena.as_bytes().ends_with(b" ");
        return start..arena.len();
    }

    while i < bytes.len() {
        let rel = find_any_byte(&bytes[i..], [b' ', b'\t', b'\n', b'\r']);
        if rel > 0 {
            arena.push_str(&raw[i..i + rel]);
            state.started_non_ws = true;
            state.prev_was_ws = false;
            i += rel;
        }
        while i < bytes.len() {
            match bytes[i] {
                b'\r' | b'\n' => i += 1,
                b' ' | b'\t' => {
                    if state.started_non_ws && !state.prev_was_ws {
                        arena.push(' ');
                        state.prev_was_ws = true;
                    }
                    i += 1;
                }
                _ => break,
            }
        }
    }
    start..arena.len()
}

fn trim_trailing_default_ws(runs: &mut Vec<SpanRun>, arena: &mut String) {
    while let Some(last) = runs.last_mut() {
        if last.style.xml_space_preserve {
            break;
        }
        let start = last.text_range.start;
        let end = last.text_range.end;
        let trimmed_len = arena[start..end].trim_end_matches(' ').len();
        let new_end = start + trimmed_len;
        if new_end == end {
            break;
        }
        last.text_range.end = new_end;
        if arena.len() == end {
            arena.truncate(new_end);
        }
        if trimmed_len == 0 {
            runs.pop();
        } else {
            break;
        }
    }
}

fn collapse_svg_ws_into(raw: &str, preserve: bool, arena: &mut String) -> Range<usize> {
    let mut state = WsStreamState::default();
    let mut range = stream_svg_ws_into(raw, preserve, &mut state, arena);
    if !preserve {
        let end = range.start + arena[range.clone()].trim_end_matches(' ').len();
        if end < range.end {
            if arena.len() == range.end {
                arena.truncate(end);
            }
            range.end = end;
        }
    }
    range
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

#[cfg(all(test, feature = "text"))]
#[path = "layout_fast_tests.rs"]
mod layout_fast_tests;
