//! `MD01` binary wire encoders.

use crate::compat::shape::{Op as ShapeOp, PathBudget, PathCommand};
use crate::compat::tok::{Family, OpticalSize};
use crate::compat::{Align, Color, LineCap, Shape};

use super::{
    KIND_SCENE_RES, KIND_STYLE_REQ, KIND_SVG_RES, MAX_CODE_RANGES, MAX_HOVER_LABELS, MAX_HOVERS,
    MAX_LABELS, MAX_OPS, MAX_PATH_COMMANDS, MAX_PIECES, MAX_POINTS_PER_OP, MAX_STEADY_LAYOUTS,
    MAX_STEADY_NODES, MAX_STEADY_RANK, MAX_STR_BYTES, MAX_STYLE_BYTES, MAX_TOTAL_POINTS,
    MAX_WIRE_BYTES, WIRE_MAGIC, WIRE_MAGIC_V2, WIRE_MAGIC_V3, WireError,
};
use crate::{DiagramStyle, FlowchartGeometry};
use crate::canvas::model::{Hover, Kind, Label, Op, Piece, Scene, Spot};
use crate::error::MermaidError;
use crate::steady_mem::{SteadyMemo, SteadyMemory};

struct Writer<'a> {
    out: &'a mut Vec<u8>,
    limit: usize,
}

impl<'a> Writer<'a> {
    fn new(out: &'a mut Vec<u8>, limit: usize) -> Self {
        out.clear();
        Self { out, limit }
    }

    #[inline]
    fn check_extra(&self, extra: usize) -> Result<(), WireError> {
        if self
            .out
            .len()
            .checked_add(extra)
            .is_none_or(|n| n > self.limit)
        {
            return Err(WireError::LimitExceeded);
        }
        Ok(())
    }

    #[inline]
    fn push_u8(&mut self, v: u8) -> Result<(), WireError> {
        self.check_extra(1)?;
        self.out.push(v);
        Ok(())
    }

    #[inline]
    fn push_bool(&mut self, v: bool) -> Result<(), WireError> {
        self.push_u8(u8::from(v))
    }

    #[inline]
    fn push_u32(&mut self, v: u32) -> Result<(), WireError> {
        self.check_extra(4)?;
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    #[inline]
    fn push_usize_u32(&mut self, v: usize) -> Result<(), WireError> {
        let n = u32::try_from(v).map_err(|_| WireError::LimitExceeded)?;
        self.push_u32(n)
    }

    #[inline]
    fn push_f32_raw(&mut self, v: f32) -> Result<(), WireError> {
        self.check_extra(4)?;
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    #[inline]
    fn push_f32(&mut self, v: f32) -> Result<(), WireError> {
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        self.push_f32_raw(v)
    }

    #[inline]
    fn push_nonneg_f32(&mut self, v: f32) -> Result<(), WireError> {
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        if v < 0.0 {
            return Err(WireError::NegativeDimension);
        }
        self.push_f32_raw(v)
    }

    #[inline]
    fn push_font_metrics(
        &mut self,
        size: f32,
        weight: f32,
        line_height: f32,
    ) -> Result<(), WireError> {
        if !size.is_finite() || !weight.is_finite() || !line_height.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        if size <= 0.0 || weight < 0.0 {
            return Err(WireError::NegativeDimension);
        }
        self.push_f32(size)?;
        self.push_f32(weight)?;
        // Derived fonts (e.g. `small()` / `class_fonts()` subtracting from default `0.0`) can
        // yield finite negative `line_height`, which `TextStyle::line_px()` treats identically
        // to `0.0` (`1.25 * size`).
        self.push_f32(line_height.max(0.0))
    }

    #[inline]
    fn push_max_width(&mut self, v: f32) -> Result<(), WireError> {
        if v.is_nan() || v == f32::NEG_INFINITY {
            return Err(WireError::NonFiniteFloat);
        }
        if v < 0.0 {
            return Err(WireError::NegativeDimension);
        }
        self.push_f32_raw(v)
    }

    #[inline]
    fn push_pt(&mut self, p: [f32; 2]) -> Result<(), WireError> {
        self.push_f32(p[0])?;
        self.push_f32(p[1])
    }

    fn push_color(&mut self, c: Color) -> Result<(), WireError> {
        self.push_f32(c.r)?;
        self.push_f32(c.g)?;
        self.push_f32(c.b)?;
        self.push_f32(c.a)
    }

    fn push_str(&mut self, s: &str, max_len: usize) -> Result<(), WireError> {
        let bytes = s.as_bytes();
        if bytes.len() > max_len {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(bytes.len())?;
        self.check_extra(bytes.len())?;
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn push_budget(&mut self, b: &PathBudget) -> Result<(), WireError> {
        self.push_usize_u32(b.max_curves_per_band)?;
        self.push_usize_u32(b.max_total_curves)?;
        if !b.max_projected_area_px.is_finite() || b.max_projected_area_px < 0.0 {
            return Err(WireError::NonFiniteFloat);
        }
        self.push_f32(b.max_projected_area_px)?;
        self.push_usize_u32(b.max_record_texels)?;
        self.push_usize_u32(b.min_store_headroom_texels)
    }

    fn push_steady_memo(&mut self, m: &SteadyMemo) -> Result<(), WireError> {
        if m.rank.len() > MAX_STEADY_NODES
            || m.along.len() > MAX_STEADY_NODES
            || m.depth.len() > MAX_STEADY_NODES
            || m.ids.len() > MAX_STEADY_NODES
        {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(m.rank.len())?;
        for &r in &m.rank {
            if r > MAX_STEADY_RANK {
                return Err(WireError::LimitExceeded);
            }
            self.push_usize_u32(r)?;
        }
        self.push_usize_u32(m.along.len())?;
        for &a in &m.along {
            match a {
                None => self.push_u8(0)?,
                Some(v) => {
                    self.push_u8(1)?;
                    self.push_f32(v)?;
                }
            }
        }
        self.push_usize_u32(m.depth.len())?;
        for &d in &m.depth {
            self.push_f32(d)?;
        }
        self.push_usize_u32(m.ids.len())?;
        for id in &m.ids {
            self.push_str(id, MAX_STR_BYTES)?;
        }
        Ok(())
    }

    fn push_steady(&mut self, mem: &SteadyMemory) -> Result<(), WireError> {
        if mem.layouts.len() > MAX_STEADY_LAYOUTS {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(mem.layouts.len())?;
        for m in &mem.layouts {
            self.push_steady_memo(m)?;
        }
        self.push_bool(mem.turned)?;
        match mem.origin {
            None => self.push_u8(0)?,
            Some(o) => {
                self.push_u8(1)?;
                self.push_pt(o)?;
            }
        }
        self.push_pt(mem.size)
    }

    fn push_error(&mut self, err: &MermaidError) -> Result<(), WireError> {
        match err {
            MermaidError::Empty => self.push_u8(0),
            MermaidError::UnsupportedDiagram { header } => {
                self.push_u8(1)?;
                self.push_str(header, MAX_STR_BYTES)
            }
            MermaidError::ItemLimitExceeded {
                diagram,
                limit,
                kind,
            } => {
                self.push_u8(2)?;
                self.push_str(diagram, MAX_STR_BYTES)?;
                self.push_usize_u32(*limit)?;
                let kind_tag = match *kind {
                    "items" => 0,
                    "participants" => 1,
                    "members" => 2,
                    "attributes" => 3,
                    _ => return Err(WireError::InvalidTag),
                };
                self.push_u8(kind_tag)
            }
            MermaidError::DepthLimitExceeded { diagram, limit } => {
                self.push_u8(3)?;
                self.push_str(diagram, MAX_STR_BYTES)?;
                self.push_usize_u32(*limit)
            }
            MermaidError::LayoutLimitExceeded { diagram } => {
                self.push_u8(4)?;
                self.push_str(diagram, MAX_STR_BYTES)
            }
            MermaidError::NoItems {
                diagram,
                line,
                statement,
            } => {
                self.push_u8(5)?;
                self.push_str(diagram, MAX_STR_BYTES)?;
                match line {
                    None => self.push_u8(0)?,
                    Some(l) => {
                        self.push_u8(1)?;
                        self.push_usize_u32(*l)?;
                    }
                }
                match statement {
                    None => self.push_u8(0),
                    Some(s) => {
                        self.push_u8(1)?;
                        self.push_str(s, MAX_STR_BYTES)
                    }
                }
            }
            MermaidError::InternalError => self.push_u8(6),
            MermaidError::ModuleUnavailable => self.push_u8(7),
        }
    }

    fn push_points(&mut self, pts: &[[f32; 2]], total_pts: &mut usize) -> Result<(), WireError> {
        if pts.len() > MAX_POINTS_PER_OP {
            return Err(WireError::LimitExceeded);
        }
        *total_pts = total_pts
            .checked_add(pts.len())
            .ok_or(WireError::LimitExceeded)?;
        if *total_pts > MAX_TOTAL_POINTS {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(pts.len())?;
        for &p in pts {
            self.push_pt(p)?;
        }
        Ok(())
    }

    fn push_shape(
        &mut self,
        shape: &Shape,
        total_ops: &mut usize,
        total_pts: &mut usize,
        total_cmds: &mut usize,
    ) -> Result<(), WireError> {
        match shape.view_box {
            None => self.push_u8(0)?,
            Some(vb) => {
                self.push_u8(1)?;
                self.push_pt(vb)?;
            }
        }
        *total_ops = total_ops
            .checked_add(shape.ops.len())
            .ok_or(WireError::LimitExceeded)?;
        if *total_ops > MAX_OPS {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(shape.ops.len())?;
        for op in &shape.ops {
            match op {
                ShapeOp::Fill {
                    points,
                    color,
                    anti_alias,
                } => {
                    self.push_u8(0)?;
                    self.push_color(*color)?;
                    self.push_bool(*anti_alias)?;
                    self.push_points(points, total_pts)?;
                }
                ShapeOp::Stroke {
                    points,
                    closed,
                    width,
                    cap,
                    color,
                } => {
                    self.push_u8(1)?;
                    self.push_bool(*closed)?;
                    self.push_f32(*width)?;
                    self.push_u8(encode_cap(*cap))?;
                    self.push_color(*color)?;
                    self.push_points(points, total_pts)?;
                }
                ShapeOp::FillDiagram {
                    spec,
                    offset,
                    color,
                    budget,
                } => {
                    self.push_u8(2)?;
                    self.push_pt(*offset)?;
                    self.push_color(*color)?;
                    match budget {
                        None => self.push_u8(0)?,
                        Some(b) => {
                            self.push_u8(1)?;
                            self.push_budget(b)?;
                        }
                    }
                    let cmds = spec.commands();
                    *total_cmds = total_cmds
                        .checked_add(cmds.len())
                        .ok_or(WireError::LimitExceeded)?;
                    if *total_cmds > MAX_PATH_COMMANDS {
                        return Err(WireError::LimitExceeded);
                    }
                    self.push_usize_u32(cmds.len())?;
                    for &cmd in cmds {
                        match cmd {
                            PathCommand::MoveTo(p) => {
                                self.push_u8(0)?;
                                self.push_pt(p)?;
                            }
                            PathCommand::LineTo(p) => {
                                self.push_u8(1)?;
                                self.push_pt(p)?;
                            }
                            PathCommand::QuadTo(c, p) => {
                                self.push_u8(2)?;
                                self.push_pt(c)?;
                                self.push_pt(p)?;
                            }
                            PathCommand::CubicTo(c1, c2, p) => {
                                self.push_u8(3)?;
                                self.push_pt(c1)?;
                                self.push_pt(c2)?;
                                self.push_pt(p)?;
                            }
                            PathCommand::Close => self.push_u8(4)?,
                        }
                    }
                }
                #[allow(unreachable_patterns)]
                _ => return Err(WireError::InvalidTag),
            }
        }
        Ok(())
    }

    fn push_scene(&mut self, scene: &Scene, include_ops: bool) -> Result<(), WireError> {
        if scene.pieces.len() > MAX_PIECES
            || scene.labels.len() > MAX_LABELS
            || scene.label_keys.len() != scene.labels.len()
            || scene.hovers.len() > MAX_HOVERS
        {
            return Err(WireError::LimitExceeded);
        }
        match &scene.title {
            None => self.push_u8(0)?,
            Some(t) => {
                self.push_u8(1)?;
                self.push_str(t, MAX_STR_BYTES)?;
            }
        }
        match scene.title_size {
            None => self.push_u8(0)?,
            Some(ts) => {
                self.push_u8(1)?;
                self.push_pt(ts)?;
            }
        }
        self.push_pt(scene.size)?;
        self.push_pt(scene.full)?;
        if !scene.scale.is_finite() || scene.scale <= 0.0 {
            return Err(WireError::NonPositiveScale);
        }
        self.push_f32(scene.scale)?;
        self.push_color(scene.lit)?;
        self.push_color(scene.pill)?;
        self.push_pt(scene.ops_offset)?;
        if self.out.starts_with(&WIRE_MAGIC_V3) { self.push_bool(scene.turned)?; }

        let mut total_ops = 0usize;
        let mut total_pts = 0usize;
        let mut total_cmds = 0usize;

        self.push_usize_u32(scene.pieces.len())?;
        for Piece {
            key,
            kind,
            at,
            size,
            shape,
            analytic,
            far,
            route,
        } in &scene.pieces
        {
            self.push_str(key, MAX_STR_BYTES)?;
            self.push_u8(encode_kind(*kind))?;
            self.push_pt(*at)?;
            self.push_pt(*size)?;
            self.push_bool(*analytic)?;
            self.push_shape(shape, &mut total_ops, &mut total_pts, &mut total_cmds)?;
            if !self.out.starts_with(&WIRE_MAGIC) && *kind == Some(Kind::Edge) {
                self.push_bool(far.is_some())?;
                if let Some(range) = far {
                    if range.start > range.end || range.end >= shape.ops.len() {
                        return Err(WireError::InvalidLabelIndex);
                    }
                    self.push_usize_u32(range.start)?;
                    self.push_usize_u32(range.end)?;
                }
            }
            if self.out.starts_with(&WIRE_MAGIC_V3) && *kind == Some(Kind::Edge) {
                self.push_bool(route.is_some())?;
                if let Some(r) = route {
                    self.push_usize_u32(r.end_head.start)?;
                    self.push_usize_u32(r.end_head.end)?;
                    for (p, d) in r.tips { self.push_pt(p)?; self.push_pt(d)?; }
                    for p in r.joins { self.push_pt(p)?; }
                }
            }
        }

        self.push_usize_u32(scene.labels.len())?;
        for (l, (key, kind)) in scene.labels.iter().zip(&scene.label_keys) {
            self.push_label(l, key, *kind)?;
        }

        self.push_usize_u32(scene.hovers.len())?;
        for Spot {
            key,
            rect,
            lit,
            labels,
        } in &scene.hovers
        {
            self.push_str(key, MAX_STR_BYTES)?;
            for &v in rect {
                self.push_f32(v)?;
            }
            self.push_shape(lit, &mut total_ops, &mut total_pts, &mut total_cmds)?;
            if labels.len() > MAX_HOVER_LABELS {
                return Err(WireError::LimitExceeded);
            }
            self.push_usize_u32(labels.len())?;
            for &idx in labels {
                if idx >= scene.labels.len() {
                    return Err(WireError::InvalidLabelIndex);
                }
                self.push_usize_u32(idx)?;
            }
        }

        if include_ops {
            total_ops = total_ops
                .checked_add(scene.ops.len())
                .ok_or(WireError::LimitExceeded)?;
            if total_ops > MAX_OPS {
                return Err(WireError::LimitExceeded);
            }
            self.push_usize_u32(scene.ops.len())?;
            for op in &scene.ops {
                match op {
                    Op::Fill(points, color) => {
                        self.push_u8(0)?;
                        self.push_color(*color)?;
                        self.push_points(points, &mut total_pts)?;
                    }
                    Op::Stroke {
                        points,
                        closed,
                        width,
                        cap,
                        color,
                        dash,
                    } => {
                        self.push_u8(if dash.is_some() { 2 } else { 1 })?;
                        self.push_bool(*closed)?;
                        if !width.is_finite() {
                            return Err(WireError::NonFiniteFloat);
                        }
                        if *width < 0.0 {
                            return Err(WireError::NegativeDimension);
                        }
                        self.push_f32(*width)?;
                        self.push_u8(encode_cap(*cap))?;
                        self.push_color(*color)?;
                        if let Some([on, off]) = dash {
                            if !on.is_finite() || !off.is_finite() {
                                return Err(WireError::NonFiniteFloat);
                            }
                            if *on <= 0.0 || *off <= 0.0 {
                                return Err(WireError::NegativeDimension);
                            }
                            self.push_f32(*on)?;
                            self.push_f32(*off)?;
                        }
                        self.push_points(points, &mut total_pts)?;
                    }
                }
            }
        } else {
            self.push_u32(0)?;
        }
        Ok(())
    }

    fn push_label(&mut self, l: &Label, key: &str, kind: Option<Kind>) -> Result<(), WireError> {
        self.push_str(key, MAX_STR_BYTES)?;
        self.push_u8(encode_kind(kind))?;
        self.push_str(&l.text, MAX_STR_BYTES)?;
        self.push_bool(l.code.whole)?;
        if l.code.ranges.len() > MAX_CODE_RANGES {
            return Err(WireError::LimitExceeded);
        }
        self.push_usize_u32(l.code.ranges.len())?;
        for r in &l.code.ranges {
            if r.start > r.end
                || r.end > l.text.len()
                || !l.text.is_char_boundary(r.start)
                || !l.text.is_char_boundary(r.end)
            {
                return Err(WireError::InvalidCodeRange);
            }
            self.push_usize_u32(r.start)?;
            self.push_usize_u32(r.end)?;
        }
        self.push_pt(l.at)?;
        self.push_pt(l.size)?;
        self.push_font_metrics(l.font.size, l.font.weight, l.font.line_height)?;
        self.push_bool(l.font.italic)?;
        self.push_color(l.color)?;
        self.push_bool(l.wrap)?;
        self.push_u8(encode_align(l.align))
    }
}

fn encode_cap(cap: LineCap) -> u8 {
    match cap {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

fn encode_kind(kind: Option<Kind>) -> u8 {
    match kind {
        None => 0,
        Some(Kind::Node) => 1,
        Some(Kind::Edge) => 2,
        Some(Kind::Frame) => 3,
    }
}

fn encode_align(align: Align) -> u8 {
    match align {
        Align::Start => 0,
        Align::Center => 1,
        Align::End => 2,
    }
}

/// Encodes style, hover, and optional previous streaming [`SteadyMemory`] into an `MD01` request.
#[allow(dead_code)]
pub(crate) fn encode_style_request(
    style: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    prev_steady: Option<&SteadyMemory>,
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    let has_custom_flowchart = style.flowchart != FlowchartGeometry::default();
    let mut w = Writer::new(out, MAX_STYLE_BYTES);
    w.check_extra(5)?;
    w.out.extend_from_slice(if has_custom_flowchart { &WIRE_MAGIC_V2 } else { &WIRE_MAGIC });
    w.out.push(KIND_STYLE_REQ);
    for c in [
        style.text,
        style.muted,
        style.surface,
        style.surface_border,
        style.node_fill,
        style.node_border,
        style.line,
        style.cluster_fill,
        style.note_fill,
        style.note_border,
    ] {
        w.push_color(c)?;
    }
    w.push_font_metrics(style.font.size, style.font.weight, style.font.line_height)?;
    w.push_f32(style.font.tracking)?;
    w.push_bool(style.font.italic)?;
    match style.font.family {
        Family::Sans => w.push_u8(0)?,
        Family::Mono => w.push_u8(1)?,
        Family::SystemMono => w.push_u8(2)?,
        Family::Named(list) => {
            w.push_u8(3)?;
            w.push_str(list, MAX_STR_BYTES)?;
        }
    }
    match style.font.optical_size {
        OpticalSize::Auto => w.push_u8(0)?,
        OpticalSize::FontDefault => w.push_u8(1)?,
        OpticalSize::Fixed(sz) => {
            w.push_u8(2)?;
            w.push_f32(sz)?;
        }
    }
    w.push_max_width(style.max_width)?;
    w.push_f32(style.min_scale)?;
    w.push_usize_u32(style.max_items)?;
    w.push_bool(style.analytic_fills)?;
    w.push_budget(&style.path_budget)?;
    match hover {
        None => w.push_u8(0)?,
        Some((mode, color)) => {
            w.push_u8(1)?;
            let tag = match mode {
                Hover::Off => 0,
                Hover::Edges => 1,
                Hover::Neighbours => 2,
            };
            w.push_u8(tag)?;
            w.push_color(color)?;
        }
    }
    match prev_steady {
        None => w.push_u8(0)?,
        Some(mem) => {
            w.push_u8(1)?;
            w.push_steady(mem)?;
        }
    }
    if has_custom_flowchart {
        w.push_nonneg_f32(style.flowchart.rect_min_size[0])?;
        w.push_nonneg_f32(style.flowchart.rect_min_size[1])?;
        w.push_nonneg_f32(style.flowchart.rect_padding[0])?;
        w.push_nonneg_f32(style.flowchart.rect_padding[1])?;
        w.push_nonneg_f32(style.flowchart.rect_radius)?;
        w.push_nonneg_f32(style.flowchart.node_spacing)?;
        w.push_nonneg_f32(style.flowchart.rank_spacing)?;
    }
    Ok(())
}

/// Encodes `Result<Scene, MermaidError>` plus optional streaming [`SteadyMemory`] into `MD01`.
#[allow(dead_code)]
pub(crate) fn encode_scene_result(
    result: &Result<Scene, MermaidError>,
    steady: Option<&SteadyMemory>,
    include_ops: bool,
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    let mut w = Writer::new(out, MAX_WIRE_BYTES);
    w.check_extra(5)?;
    let cuts = result.as_ref().is_ok_and(|s| s.pieces.iter().any(|p| p.far.is_some()));
    let routes = result.as_ref().is_ok_and(|s| s.turned || s.pieces.iter().any(|p| p.route.is_some()));
    w.out.extend_from_slice(if routes { &WIRE_MAGIC_V3 } else if cuts { &WIRE_MAGIC_V2 } else { &WIRE_MAGIC });
    w.out.push(KIND_SCENE_RES);
    match steady {
        None => w.push_u8(0)?,
        Some(mem) => {
            w.push_u8(1)?;
            w.push_steady(mem)?;
        }
    }
    match result {
        Err(err) => {
            w.push_u8(0)?;
            w.push_error(err)?;
        }
        Ok(scene) => {
            w.push_u8(1)?;
            w.push_scene(scene, include_ops)?;
        }
    }
    Ok(())
}

/// Encodes `Result<String, MermaidError>` SVG export payload into `MD01`.
#[allow(dead_code)]
pub(crate) fn encode_svg_result(
    result: &Result<String, MermaidError>,
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    let mut w = Writer::new(out, MAX_WIRE_BYTES);
    w.check_extra(5)?;
    w.out.extend_from_slice(&WIRE_MAGIC);
    w.out.push(KIND_SVG_RES);
    match result {
        Err(err) => {
            w.push_u8(0)?;
            w.push_error(err)?;
        }
        Ok(svg) => {
            w.push_u8(1)?;
            w.push_str(svg, MAX_WIRE_BYTES - 16)?;
        }
    }
    Ok(())
}
