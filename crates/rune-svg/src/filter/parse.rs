//! Iterative parsing for SVG `<filter>` graphs and CSS `filter:` functions (`blur()`, `drop-shadow()`, etc.).
//!
//! Never recurses into tree compilation: `<feImage>` element references and embedded sub-SVGs
//! are returned as [`PendingFeImage`] work items scheduled on the caller's explicit heap worklist.

use crate::geom::Transform;

use crate::blit::pixmap::BlendMode;
use crate::compile::defs::{DefsTable, Units, ancestor_chain, parse_opacity};
use crate::compile::image::{ResolvedImage, resolve_image_href};
use crate::compile::resources::ResourceGuard;
use crate::compile::shapes::parse_number_list;
use crate::compile::{
    ColorInterp, ColorMatrixOp, CompositeOp, FilterInput, FilterPlan, FilterPrim, FilterPrimKind,
};
use crate::css::{PropId, ResolvedProps, Stylesheet};
use crate::css::color::{parse_color, parse_url_ref};
use crate::limits::{CompileBudget, SvgError, SvgOptions};
use crate::xml::{Length, NodeId, NsKind, XmlDoc};

use super::MAX_FILTER_PRIMITIVES;

/// Deferred `<feImage>` sub-scene queued onto `CompileEngine`'s explicit heap worklist.
pub(crate) enum PendingFeImage {
    ElementRef { prim_idx: usize, target: NodeId },
    SubSvg { prim_idx: usize, bytes: Vec<u8> },
}

/// Parsed filter plan plus any deferred `<feImage>` sub-scenes and guarded filter node id.
pub(crate) struct ParsedFilter {
    pub(crate) plan: FilterPlan,
    pub(crate) pending_images: Vec<PendingFeImage>,
    /// Filter `<filter>` node entered in `ResourceGuard` (if `url(#id)`), popped once deferred
    /// `<feImage>` tasks finish.
    pub(crate) guarded_filter_node: Option<NodeId>,
}

/// Resolves a `filter="..."` attribute (either `url(#id)` or CSS filter functions) while checking
/// the active `ResourceGuard` for `<filter>` <-> `<feImage>` cycles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_filter_attr(
    raw: &str,
    doc_idx: usize,
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
    guard: &mut ResourceGuard,
) -> Result<Option<ParsedFilter>, SvgError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if let Some(id) = parse_url_ref(trimmed) {
        let Some(fnode) = defs.get(id) else {
            return Ok(None);
        };
        if !matches!(doc.element_tag(fnode), Some((NsKind::Svg, "filter"))) {
            return Ok(None);
        }
        budget.charge_resource_ref(1)?;
        if !guard.enter(doc_idx, fnode, budget)? {
            return Ok(None);
        }
        let res = parse_filter_element(
            doc,
            sheet,
            defs,
            fnode,
            owner_ctm,
            owner_bbox,
            vp,
            font_size,
            current_color,
            sub_depth,
            options,
            budget,
        );
        match res {
            Ok(Some((plan, pending_images))) => {
                if pending_images.is_empty() {
                    guard.exit();
                    return Ok(Some(ParsedFilter {
                        plan,
                        pending_images,
                        guarded_filter_node: None,
                    }));
                }
                return Ok(Some(ParsedFilter {
                    plan,
                    pending_images,
                    guarded_filter_node: Some(fnode),
                }));
            }
            Ok(None) => {
                guard.exit();
                return Ok(None);
            }
            Err(e) => {
                guard.exit();
                return Err(e);
            }
        }
    }
    Ok(
        parse_css_filter_functions(trimmed, owner_ctm, owner_bbox, current_color, budget)?.map(
            |plan| ParsedFilter {
                plan,
                pending_images: Vec::new(),
                guarded_filter_node: None,
            },
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_filter_element(
    doc: &XmlDoc,
    sheet: &Stylesheet,
    defs: &DefsTable,
    fnode: NodeId,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    vp: [f32; 2],
    font_size: f32,
    current_color: [u8; 4],
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<Option<(FilterPlan, Vec<PendingFeImage>)>, SvgError> {
    let chain = defs.resolve_href_chain(doc, fnode, budget)?;
    let mut filter_units = None;
    let mut primitive_units = None;
    let (mut fx, mut fy, mut fw, mut fh) = (None, None, None, None);
    let mut prim_parent = None;
    let mut default_interp = ColorInterp::LinearRgb;

    for &nid in &chain {
        if !matches!(doc.element_tag(nid), Some((NsKind::Svg, "filter"))) {
            continue;
        }
        if filter_units.is_none()
            && let Some(u) = doc.attr(nid, "filterUnits")
        {
            filter_units = Some(Units::parse(Some(u), Units::ObjectBoundingBox));
        }
        if primitive_units.is_none()
            && let Some(u) = doc.attr(nid, "primitiveUnits")
        {
            primitive_units = Some(Units::parse(Some(u), Units::UserSpaceOnUse));
        }
        if fx.is_none() {
            fx = doc.attr(nid, "x").and_then(Length::parse);
        }
        if fy.is_none() {
            fy = doc.attr(nid, "y").and_then(Length::parse);
        }
        if fw.is_none() {
            fw = doc.attr(nid, "width").and_then(Length::parse);
        }
        if fh.is_none() {
            fh = doc.attr(nid, "height").and_then(Length::parse);
        }
        if let Some(cif) = doc.attr(nid, "color-interpolation-filters") {
            default_interp = parse_color_interp(cif);
        }
        if prim_parent.is_none() && doc.children(nid).next().is_some() {
            prim_parent = Some(nid);
        }
    }

    let Some(prim_parent) = prim_parent else {
        return Ok(None);
    };
    let f_units = filter_units.unwrap_or(Units::ObjectBoundingBox);
    let p_units = primitive_units.unwrap_or(Units::UserSpaceOnUse);

    let region_user = match (f_units, owner_bbox) {
        (Units::ObjectBoundingBox, Some(b)) => {
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            let rx = fx.unwrap_or(Length::Percent(-0.1)).resolve_bbox(bw, font_size);
            let ry = fy.unwrap_or(Length::Percent(-0.1)).resolve_bbox(bh, font_size);
            let rw = fw.unwrap_or(Length::Percent(1.2)).resolve_bbox(bw, font_size);
            let rh = fh.unwrap_or(Length::Percent(1.2)).resolve_bbox(bh, font_size);
            finite_region(b[0] + rx, b[1] + ry, rw, rh)
        }
        (Units::UserSpaceOnUse, _) => {
            let rx = fx.unwrap_or(Length::Percent(-0.1)).resolve(vp[0], font_size);
            let ry = fy.unwrap_or(Length::Percent(-0.1)).resolve(vp[1], font_size);
            let rw = fw.unwrap_or(Length::Percent(1.2)).resolve(vp[0], font_size);
            let rh = fh.unwrap_or(Length::Percent(1.2)).resolve(vp[1], font_size);
            finite_region(rx, ry, rw, rh)
        }
        _ => None,
    };

    let mut prims = Vec::new();
    let mut prim_entries = 0usize;
    let mut pending_images = Vec::new();
    let mut ancestors = ancestor_chain(doc, prim_parent);
    let mut props = ResolvedProps::new();
    for child in doc.children(prim_parent) {
        budget.charge_nodes(1)?;
        let Some((NsKind::Svg, tag)) = doc.element_tag(child) else {
            continue;
        };
        if !is_filter_primitive_tag(tag) {
            continue;
        }
        charge_filter_entry(&mut prim_entries)?;
        budget.charge_resource_ref(1)?;
        ancestors.push(child);
        sheet.resolve_props_into(doc, &ancestors, budget, &mut props)?;
        ancestors.pop();

        let interp = props
            .get(PropId::ColorInterpolationFilters)
            .map_or(default_interp, parse_color_interp);
        let result = doc
            .attr(child, "result")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Into::into);
        let in1 = parse_filter_input(doc.attr(child, "in"), prims.is_empty());

        let kind = match tag {
            "feGaussianBlur" => {
                let nums = doc
                    .attr(child, "stdDeviation")
                    .map(parse_number_list)
                    .unwrap_or_default();
                let sx = finite_or(nums.first().copied().unwrap_or(0.0), 0.0).max(0.0);
                let sy = finite_or(nums.get(1).copied().unwrap_or(sx), sx).max(0.0);
                FilterPrimKind::GaussianBlur {
                    input: in1,
                    std_x: sx,
                    std_y: sy,
                }
            }
            "feDropShadow" => {
                let dx = parse_finite_f32(doc.attr(child, "dx"), 2.0);
                let dy = parse_finite_f32(doc.attr(child, "dy"), 2.0);
                let nums = doc
                    .attr(child, "stdDeviation")
                    .map(parse_number_list)
                    .unwrap_or_default();
                let sx = finite_or(nums.first().copied().unwrap_or(2.0), 2.0).max(0.0);
                let sy = finite_or(nums.get(1).copied().unwrap_or(sx), sx).max(0.0);
                let mut col = props
                    .get(PropId::FloodColor)
                    .and_then(|v| parse_color(v, current_color))
                    .unwrap_or([0, 0, 0, 255]);
                let op = props
                    .get(PropId::FloodOpacity)
                    .map_or(1.0, |v| parse_opacity(v, 1.0));
                col[3] = ((f32::from(col[3]) * op).round().clamp(0.0, 255.0)) as u8;
                FilterPrimKind::DropShadow {
                    input: in1,
                    dx,
                    dy,
                    std_x: sx,
                    std_y: sy,
                    color: col,
                }
            }
            "feOffset" => {
                let dx = parse_finite_f32(doc.attr(child, "dx"), 0.0);
                let dy = parse_finite_f32(doc.attr(child, "dy"), 0.0);
                FilterPrimKind::Offset { input: in1, dx, dy }
            }
            "feFlood" => {
                let mut col = props
                    .get(PropId::FloodColor)
                    .and_then(|v| parse_color(v, current_color))
                    .unwrap_or([0, 0, 0, 255]);
                let op = props
                    .get(PropId::FloodOpacity)
                    .map_or(1.0, |v| parse_opacity(v, 1.0));
                col[3] = ((f32::from(col[3]) * op).round().clamp(0.0, 255.0)) as u8;
                FilterPrimKind::Flood { color: col }
            }
            "feColorMatrix" => {
                let kind_str = doc.attr(child, "type").map(str::trim).unwrap_or("matrix");
                let vals = doc
                    .attr(child, "values")
                    .map(parse_number_list)
                    .unwrap_or_default();
                let op = match kind_str {
                    "saturate" => {
                        ColorMatrixOp::Saturate(finite_or(vals.first().copied().unwrap_or(1.0), 1.0))
                    }
                    "hueRotate" => {
                        ColorMatrixOp::HueRotate(finite_or(vals.first().copied().unwrap_or(0.0), 0.0))
                    }
                    "luminanceToAlpha" => ColorMatrixOp::LuminanceToAlpha,
                    _ => {
                        let mut m = [0.0f32; 20];
                        if vals.len() >= 20 && vals[..20].iter().all(|v| v.is_finite()) {
                            m.copy_from_slice(&vals[..20]);
                        } else {
                            m[0] = 1.0;
                            m[6] = 1.0;
                            m[12] = 1.0;
                            m[18] = 1.0;
                        }
                        ColorMatrixOp::Matrix(m)
                    }
                };
                FilterPrimKind::ColorMatrix { input: in1, op }
            }
            "feBlend" => {
                let in2 = parse_filter_input(doc.attr(child, "in2"), prims.is_empty());
                let mode = doc
                    .attr(child, "mode")
                    .and_then(BlendMode::parse)
                    .unwrap_or(BlendMode::Normal);
                FilterPrimKind::Blend { in1, in2, mode }
            }
            "feComposite" => {
                let in2 = parse_filter_input(doc.attr(child, "in2"), prims.is_empty());
                let op = match doc.attr(child, "operator").map(str::trim).unwrap_or("over") {
                    "in" => CompositeOp::In,
                    "out" => CompositeOp::Out,
                    "atop" => CompositeOp::Atop,
                    "xor" => CompositeOp::Xor,
                    "lighter" => CompositeOp::Lighter,
                    "arithmetic" => CompositeOp::Arithmetic {
                        k1: parse_finite_f32(doc.attr(child, "k1"), 0.0),
                        k2: parse_finite_f32(doc.attr(child, "k2"), 0.0),
                        k3: parse_finite_f32(doc.attr(child, "k3"), 0.0),
                        k4: parse_finite_f32(doc.attr(child, "k4"), 0.0),
                    },
                    _ => CompositeOp::Over,
                };
                FilterPrimKind::Composite { in1, in2, op }
            }
            "feMerge" => {
                let mut inputs = Vec::new();
                for mn in doc.children(child) {
                    budget.charge_nodes(1)?;
                    if matches!(doc.element_tag(mn), Some((NsKind::Svg, "feMergeNode"))) {
                        charge_filter_entry(&mut prim_entries)?;
                        budget.charge_resource_ref(1)?;
                        inputs.push(parse_filter_input(doc.attr(mn, "in"), prims.is_empty()));
                    }
                }
                FilterPrimKind::Merge { inputs }
            }
            "feImage" => {
                let prim_idx = prims.len();
                let mut pixmap = None;
                if let Some(href) = doc.href(child) {
                    let h = href.trim();
                    if let Some(id) = h.strip_prefix('#') {
                        if let Some(target) = defs.get(id) {
                            budget.charge_resource_ref(1)?;
                            pending_images.push(PendingFeImage::ElementRef { prim_idx, target });
                        }
                    } else if let Some(resolved) =
                        resolve_image_href(h, sub_depth, options, budget)?
                    {
                        match resolved {
                            ResolvedImage::Raster(pm) => pixmap = Some(pm),
                            ResolvedImage::SubSvg(bytes) => {
                                pending_images.push(PendingFeImage::SubSvg { prim_idx, bytes });
                            }
                            ResolvedImage::SkippedRaster => {}
                        }
                    }
                }
                FilterPrimKind::Image {
                    pixmap,
                    cmds: Vec::new(),
                }
            }
            _ => continue,
        };

        prims.push(FilterPrim {
            kind,
            result,
            interp,
        });
    }

    if prims.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        FilterPlan {
            region_user,
            owner_ctm,
            primitive_units: p_units,
            owner_bbox,
            prims,
        },
        pending_images,
    )))
}

fn parse_css_filter_functions(
    raw: &str,
    owner_ctm: Transform,
    owner_bbox: Option<[f32; 4]>,
    current_color: [u8; 4],
    budget: &mut CompileBudget,
) -> Result<Option<FilterPlan>, SvgError> {
    let mut prims = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let Some(open) = rest.find('(') else { break };
        let name = rest[..open].trim();
        let after = &rest[open + 1..];
        let mut depth = 1usize;
        let mut close_idx = None;
        for (idx, b) in after.bytes().enumerate() {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
        }
        let Some(close) = close_idx else { break };
        let args = after[..close].trim();
        rest = after[close + 1..].trim_start();
        budget.charge_resource_ref(1)?;
        if prims.len() >= MAX_FILTER_PRIMITIVES {
            return Err(SvgError::new(format!(
                "SVG filter exceeds maximum primitive count of {MAX_FILTER_PRIMITIVES}"
            )));
        }

        let input = if prims.is_empty() {
            FilterInput::SourceGraphic
        } else {
            FilterInput::Previous
        };
        if name.eq_ignore_ascii_case("blur") {
            let r = finite_or(Length::parse(args).map_or(0.0, |l| l.resolve(0.0, 12.0)), 0.0)
                .max(0.0);
            prims.push(FilterPrim {
                kind: FilterPrimKind::GaussianBlur {
                    input,
                    std_x: r,
                    std_y: r,
                },
                result: None,
                interp: ColorInterp::SRgb,
            });
        } else if name.eq_ignore_ascii_case("opacity") {
            let op = parse_opacity(args, 1.0);
            let mut m = [0.0f32; 20];
            m[0] = 1.0;
            m[6] = 1.0;
            m[12] = 1.0;
            m[18] = op;
            prims.push(FilterPrim {
                kind: FilterPrimKind::ColorMatrix {
                    input,
                    op: ColorMatrixOp::Matrix(m),
                },
                result: None,
                interp: ColorInterp::SRgb,
            });
        } else if name.eq_ignore_ascii_case("grayscale") {
            let amt = parse_opacity(args, 1.0);
            prims.push(FilterPrim {
                kind: FilterPrimKind::ColorMatrix {
                    input,
                    op: ColorMatrixOp::Saturate(1.0 - amt),
                },
                result: None,
                interp: ColorInterp::SRgb,
            });
        } else if name.eq_ignore_ascii_case("drop-shadow") {
            let mut nums = Vec::new();
            let mut col = current_color;
            for tok in args.split_ascii_whitespace() {
                if let Some(len) = Length::parse(tok) {
                    let v = len.resolve(0.0, 12.0);
                    if v.is_finite() {
                        nums.push(v);
                    }
                } else if let Some(c) = parse_color(tok, current_color) {
                    col = c;
                }
            }
            let dx = nums.first().copied().unwrap_or(0.0);
            let dy = nums.get(1).copied().unwrap_or(0.0);
            let blur = nums.get(2).copied().unwrap_or(0.0).max(0.0);
            prims.push(FilterPrim {
                kind: FilterPrimKind::DropShadow {
                    input,
                    dx,
                    dy,
                    std_x: blur,
                    std_y: blur,
                    color: col,
                },
                result: None,
                interp: ColorInterp::SRgb,
            });
        }
    }
    if prims.is_empty() {
        return Ok(None);
    }
    Ok(Some(FilterPlan {
        region_user: None,
        owner_ctm,
        primitive_units: Units::UserSpaceOnUse,
        owner_bbox,
        prims,
    }))
}

fn parse_filter_input(raw: Option<&str>, is_first: bool) -> FilterInput {
    match raw.map(str::trim) {
        None | Some("") => {
            if is_first {
                FilterInput::SourceGraphic
            } else {
                FilterInput::Previous
            }
        }
        Some("SourceGraphic") => FilterInput::SourceGraphic,
        Some("SourceAlpha") => FilterInput::SourceAlpha,
        Some(name) => FilterInput::Named(name.into()),
    }
}

#[inline]
fn charge_filter_entry(count: &mut usize) -> Result<(), SvgError> {
    if *count >= MAX_FILTER_PRIMITIVES {
        return Err(SvgError::new(format!(
            "SVG filter exceeds maximum primitive count of {MAX_FILTER_PRIMITIVES}"
        )));
    }
    *count += 1;
    Ok(())
}

#[inline]
fn finite_or(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

#[inline]
fn parse_finite_f32(raw: Option<&str>, default: f32) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn finite_region(x0: f32, y0: f32, rw: f32, rh: f32) -> Option<[f32; 4]> {
    if !(x0.is_finite() && y0.is_finite() && rw.is_finite() && rh.is_finite()) {
        return None;
    }
    if rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let x1 = x0 + rw;
    let y1 = y0 + rh;
    (x1.is_finite() && y1.is_finite()).then_some([x0, y0, x1, y1])
}

fn is_filter_primitive_tag(tag: &str) -> bool {
    matches!(
        tag,
        "feGaussianBlur"
            | "feDropShadow"
            | "feOffset"
            | "feFlood"
            | "feColorMatrix"
            | "feBlend"
            | "feComposite"
            | "feMerge"
            | "feImage"
    )
}

fn parse_color_interp(raw: &str) -> ColorInterp {
    if raw.trim().eq_ignore_ascii_case("sRGB") {
        ColorInterp::SRgb
    } else {
        ColorInterp::LinearRgb
    }
}