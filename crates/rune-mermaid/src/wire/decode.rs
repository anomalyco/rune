//! Fail-closed `MD01` binary wire decoders.

use crate::compat::shape::{DiagramPathSpec, PathBudget, PathCommand};
use crate::compat::tok::{Family, OpticalSize};
use crate::compat::{Align, Color, LineCap, Shape, TextStyle};

use super::{
    KIND_SCENE_RES, KIND_STYLE_REQ, KIND_SVG_RES, MAX_CODE_RANGES, MAX_HOVER_LABELS, MAX_HOVERS,
    MAX_LABELS, MAX_OPS, MAX_PATH_COMMANDS, MAX_PIECES, MAX_POINTS_PER_OP, MAX_STEADY_LAYOUTS,
    MAX_STEADY_NODES, MAX_STEADY_RANK, MAX_STR_BYTES, MAX_STYLE_BYTES, MAX_TOTAL_POINTS,
    MAX_WIRE_BYTES, SceneWireResponse, StyleRequest, WIRE_MAGIC, WIRE_MAGIC_V2, WIRE_MAGIC_V3, WireError,
};
use crate::canvas::model::{Code, Hover, Kind, Label, LabelKey, Op, Piece, Scene, Spot};
use crate::error::MermaidError;
use crate::steady_mem::{SteadyMemo, SteadyMemory};
use crate::{DiagramStyle, FlowchartGeometry, MAX_ITEMS_CEILING};

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], max_len: usize, expected_kind: u8) -> Result<Self, WireError> {
        if bytes.len() > max_len {
            return Err(WireError::LimitExceeded);
        }
        if bytes.len() < 5 {
            return Err(WireError::Truncated);
        }
        if bytes[..4] != WIRE_MAGIC && !(expected_kind == KIND_SCENE_RES && (bytes[..4] == WIRE_MAGIC_V2 || bytes[..4] == WIRE_MAGIC_V3)) {
            return Err(WireError::BadMagic);
        }
        if bytes[4] != expected_kind {
            return Err(WireError::BadKind);
        }
        Ok(Self { bytes, at: 5 })
    }

    fn new_style_req(bytes: &'a [u8], max_len: usize) -> Result<(Self, bool), WireError> {
        if bytes.len() > max_len {
            return Err(WireError::LimitExceeded);
        }
        if bytes.len() < 5 {
            return Err(WireError::Truncated);
        }
        let is_v2 = if bytes[..4] == WIRE_MAGIC {
            false
        } else if bytes[..4] == WIRE_MAGIC_V2 {
            true
        } else {
            return Err(WireError::BadMagic);
        };
        if bytes[4] != KIND_STYLE_REQ {
            return Err(WireError::BadKind);
        }
        Ok((Self { bytes, at: 5 }, is_v2))
    }

    fn finish(self) -> Result<(), WireError> {
        if self.at == self.bytes.len() {
            Ok(())
        } else {
            Err(WireError::TrailingBytes)
        }
    }

    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.at.checked_add(n).ok_or(WireError::Truncated)?;
        let slice = self.bytes.get(self.at..end).ok_or(WireError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::InvalidTag),
        }
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_count(&mut self, cap: usize) -> Result<usize, WireError> {
        let n = self.read_u32()? as usize;
        if n > cap {
            return Err(WireError::LimitExceeded);
        }
        Ok(n)
    }

    #[inline]
    fn read_f32_raw(&mut self) -> Result<f32, WireError> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_f32(&mut self) -> Result<f32, WireError> {
        let v = self.read_f32_raw()?;
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        Ok(v)
    }

    #[inline]
    fn read_nonneg_f32(&mut self) -> Result<f32, WireError> {
        let v = self.read_f32()?;
        if v < 0.0 {
            return Err(WireError::NegativeDimension);
        }
        Ok(v)
    }

    #[inline]
    fn read_pt(&mut self) -> Result<[f32; 2], WireError> {
        Ok([self.read_f32()?, self.read_f32()?])
    }

    #[inline]
    fn read_size(&mut self) -> Result<[f32; 2], WireError> {
        Ok([self.read_nonneg_f32()?, self.read_nonneg_f32()?])
    }

    fn read_color(&mut self) -> Result<Color, WireError> {
        Ok(Color {
            r: self.read_f32()?,
            g: self.read_f32()?,
            b: self.read_f32()?,
            a: self.read_f32()?,
        })
    }

    fn read_string(&mut self, max_len: usize) -> Result<String, WireError> {
        let len = self.read_count(max_len)?;
        let bytes = self.take(len)?;
        let s = std::str::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)?;
        Ok(s.to_owned())
    }

    fn read_budget(&mut self) -> Result<PathBudget, WireError> {
        let max_curves_per_band = self.read_u32()? as usize;
        let max_total_curves = self.read_u32()? as usize;
        let max_projected_area_px = self.read_nonneg_f32()?;
        let max_record_texels = self.read_u32()? as usize;
        let min_store_headroom_texels = self.read_u32()? as usize;
        Ok(PathBudget {
            max_curves_per_band,
            max_total_curves,
            max_projected_area_px,
            max_record_texels,
            min_store_headroom_texels,
        })
    }

    fn read_steady_memo(&mut self) -> Result<SteadyMemo, WireError> {
        let rank_len = self.read_count(MAX_STEADY_NODES)?;
        let mut rank = Vec::with_capacity(rank_len.min(128));
        for _ in 0..rank_len {
            let r = self.read_u32()? as usize;
            if r > MAX_STEADY_RANK {
                return Err(WireError::LimitExceeded);
            }
            rank.push(r);
        }
        let along_len = self.read_count(MAX_STEADY_NODES)?;
        let mut along = Vec::with_capacity(along_len.min(128));
        for _ in 0..along_len {
            match self.read_u8()? {
                0 => along.push(None),
                1 => along.push(Some(self.read_f32()?)),
                _ => return Err(WireError::InvalidTag),
            }
        }
        let depth_len = self.read_count(MAX_STEADY_NODES)?;
        let mut depth = Vec::with_capacity(depth_len.min(128));
        for _ in 0..depth_len {
            depth.push(self.read_f32()?);
        }
        let ids_len = self.read_count(MAX_STEADY_NODES)?;
        let mut ids = Vec::with_capacity(ids_len.min(128));
        for _ in 0..ids_len {
            ids.push(self.read_string(MAX_STR_BYTES)?);
        }
        Ok(SteadyMemo {
            rank,
            along,
            depth,
            ids,
        })
    }

    fn read_steady(&mut self) -> Result<SteadyMemory, WireError> {
        let layouts_len = self.read_count(MAX_STEADY_LAYOUTS)?;
        let mut layouts = Vec::with_capacity(layouts_len.min(16));
        for _ in 0..layouts_len {
            layouts.push(self.read_steady_memo()?);
        }
        let turned = self.read_bool()?;
        let origin = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_pt()?),
            _ => return Err(WireError::InvalidTag),
        };
        let size = self.read_size()?;
        Ok(SteadyMemory {
            layouts,
            turned,
            origin,
            size,
        })
    }

    fn read_error(&mut self) -> Result<MermaidError, WireError> {
        match self.read_u8()? {
            0 => Ok(MermaidError::Empty),
            1 => Ok(MermaidError::UnsupportedDiagram {
                header: self.read_string(MAX_STR_BYTES)?,
            }),
            2 => {
                let diagram = self.read_string(MAX_STR_BYTES)?;
                let limit = self.read_u32()? as usize;
                let kind = match self.read_u8()? {
                    0 => "items",
                    1 => "participants",
                    2 => "members",
                    3 => "attributes",
                    _ => return Err(WireError::InvalidTag),
                };
                Ok(MermaidError::ItemLimitExceeded {
                    diagram,
                    limit,
                    kind,
                })
            }
            3 => Ok(MermaidError::DepthLimitExceeded {
                diagram: self.read_string(MAX_STR_BYTES)?,
                limit: self.read_u32()? as usize,
            }),
            4 => Ok(MermaidError::LayoutLimitExceeded {
                diagram: self.read_string(MAX_STR_BYTES)?,
            }),
            5 => {
                let diagram = self.read_string(MAX_STR_BYTES)?;
                let line = match self.read_u8()? {
                    0 => None,
                    1 => Some(self.read_u32()? as usize),
                    _ => return Err(WireError::InvalidTag),
                };
                let statement = match self.read_u8()? {
                    0 => None,
                    1 => Some(self.read_string(MAX_STR_BYTES)?),
                    _ => return Err(WireError::InvalidTag),
                };
                Ok(MermaidError::NoItems {
                    diagram,
                    line,
                    statement,
                })
            }
            6 => Ok(MermaidError::InternalError),
            7 => Ok(MermaidError::ModuleUnavailable),
            _ => Err(WireError::InvalidTag),
        }
    }

    fn read_points(
        &mut self,
        min_len: usize,
        total_pts: &mut usize,
    ) -> Result<Vec<[f32; 2]>, WireError> {
        let len = self.read_count(MAX_POINTS_PER_OP)?;
        if len < min_len {
            return Err(WireError::LimitExceeded);
        }
        *total_pts = total_pts.checked_add(len).ok_or(WireError::LimitExceeded)?;
        if *total_pts > MAX_TOTAL_POINTS {
            return Err(WireError::LimitExceeded);
        }
        let mut pts = Vec::with_capacity(len.min(256));
        for _ in 0..len {
            pts.push(self.read_pt()?);
        }
        Ok(pts)
    }

    fn read_shape(
        &mut self,
        total_ops: &mut usize,
        total_pts: &mut usize,
        total_cmds: &mut usize,
    ) -> Result<Shape, WireError> {
        let view_box = match self.read_u8()? {
            0 => None,
            1 => {
                let w = self.read_f32()?;
                let h = self.read_f32()?;
                if w <= 0.0 || h <= 0.0 {
                    return Err(WireError::NonPositiveScale);
                }
                Some([w, h])
            }
            _ => return Err(WireError::InvalidTag),
        };
        let op_count = self.read_count(MAX_OPS)?;
        *total_ops = total_ops
            .checked_add(op_count)
            .ok_or(WireError::LimitExceeded)?;
        if *total_ops > MAX_OPS {
            return Err(WireError::LimitExceeded);
        }
        let mut shape = Shape::new();
        for _ in 0..op_count {
            match self.read_u8()? {
                0 => {
                    let color = self.read_color()?;
                    let anti_alias = self.read_bool()?;
                    let points = self.read_points(3, total_pts)?;
                    shape = if anti_alias {
                        shape.fill(points, color)
                    } else {
                        shape.fill_crisp(points, color)
                    };
                }
                1 => {
                    let closed = self.read_bool()?;
                    let width = self.read_f32()?;
                    if width <= 0.0 {
                        return Err(WireError::NegativeDimension);
                    }
                    let cap = decode_cap(self.read_u8()?)?;
                    let color = self.read_color()?;
                    let points = self.read_points(2, total_pts)?;
                    shape = shape.stroke_with(points, closed, width, cap, color);
                }
                2 => {
                    let offset = self.read_pt()?;
                    let color = self.read_color()?;
                    let budget = match self.read_u8()? {
                        0 => PathBudget::DEFAULT,
                        1 => self.read_budget()?,
                        _ => return Err(WireError::InvalidTag),
                    };
                    let cmd_count = self.read_count(MAX_PATH_COMMANDS)?;
                    if cmd_count == 0 {
                        return Err(WireError::LimitExceeded);
                    }
                    *total_cmds = total_cmds
                        .checked_add(cmd_count)
                        .ok_or(WireError::LimitExceeded)?;
                    if *total_cmds > MAX_PATH_COMMANDS {
                        return Err(WireError::LimitExceeded);
                    }
                    let mut cmds = Vec::with_capacity(cmd_count.min(64));
                    for _ in 0..cmd_count {
                        let cmd = match self.read_u8()? {
                            0 => PathCommand::MoveTo(self.read_pt()?),
                            1 => PathCommand::LineTo(self.read_pt()?),
                            2 => PathCommand::QuadTo(self.read_pt()?, self.read_pt()?),
                            3 => PathCommand::CubicTo(
                                self.read_pt()?,
                                self.read_pt()?,
                                self.read_pt()?,
                            ),
                            4 => PathCommand::Close,
                            _ => return Err(WireError::InvalidTag),
                        };
                        cmds.push(cmd);
                    }
                    shape = shape.fill_diagram_path_at(
                        DiagramPathSpec::new(cmds),
                        offset,
                        color,
                        budget,
                    );
                }
                _ => return Err(WireError::InvalidTag),
            }
        }
        if let Some([w, h]) = view_box {
            shape = shape.view_box(w, h);
        }
        Ok(shape)
    }

    fn read_scene(&mut self, base_font: TextStyle) -> Result<Scene, WireError> {
        let title = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_string(MAX_STR_BYTES)?),
            _ => return Err(WireError::InvalidTag),
        };
        let title_size = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_size()?),
            _ => return Err(WireError::InvalidTag),
        };
        let size = self.read_size()?;
        let full = self.read_size()?;
        let scale = self.read_f32()?;
        if scale <= 0.0 {
            return Err(WireError::NonPositiveScale);
        }
        let lit = self.read_color()?;
        let pill = self.read_color()?;
        let ops_offset = self.read_pt()?;
        let turned = self.bytes.starts_with(&WIRE_MAGIC_V3) && self.read_bool()?;

        let mut total_ops = 0usize;
        let mut total_pts = 0usize;
        let mut total_cmds = 0usize;

        let pieces_len = self.read_count(MAX_PIECES)?;
        let mut pieces = Vec::with_capacity(pieces_len.min(256));
        for _ in 0..pieces_len {
            let key = self.read_string(MAX_STR_BYTES)?;
            let kind = decode_kind(self.read_u8()?)?;
            let at = self.read_pt()?;
            let psize = self.read_size()?;
            let analytic = self.read_bool()?;
            let shape = self.read_shape(&mut total_ops, &mut total_pts, &mut total_cmds)?;
            let far = if !self.bytes.starts_with(&WIRE_MAGIC) && kind == Some(Kind::Edge) && self.read_bool()? {
                let end_cap = shape.ops.len().checked_sub(1).ok_or(WireError::InvalidLabelIndex)?;
                let start = self.read_count(end_cap)?;
                let end = self.read_count(end_cap)?;
                if start > end { return Err(WireError::InvalidLabelIndex); }
                Some(start..end)
            } else {
                None
            };
            let route = if self.bytes.starts_with(&WIRE_MAGIC_V3) && kind == Some(Kind::Edge) && self.read_bool()? {
                let start = self.read_count(shape.ops.len())?;
                let end = self.read_count(shape.ops.len())?;
                if start > end || far.as_ref().is_some_and(|r| r.start > start || r.end != end) {
                    return Err(WireError::InvalidLabelIndex);
                }
                Some(crate::canvas::model::RouteInk {
                    tips: [(self.read_pt()?, self.read_pt()?), (self.read_pt()?, self.read_pt()?)],
                    end_head: start..end,
                    joins: [self.read_pt()?, self.read_pt()?, self.read_pt()?, self.read_pt()?],
                }.into())
            } else {
                None
            };
            pieces.push(Piece {
                route,
                far,
                key,
                kind,
                at,
                size: psize,
                shape,
                analytic,
            });
        }

        let labels_len = self.read_count(MAX_LABELS)?;
        let mut labels = Vec::with_capacity(labels_len.min(256));
        let mut label_keys: Vec<LabelKey> = Vec::with_capacity(labels_len.min(256));
        for _ in 0..labels_len {
            let key = self.read_string(MAX_STR_BYTES)?;
            let kind = decode_kind(self.read_u8()?)?;
            let text = self.read_string(MAX_STR_BYTES)?;
            let whole = self.read_bool()?;
            let range_len = self.read_count(MAX_CODE_RANGES)?;
            let mut ranges = Vec::with_capacity(range_len.min(16));
            for _ in 0..range_len {
                let start = self.read_u32()? as usize;
                let end = self.read_u32()? as usize;
                if start > end
                    || end > text.len()
                    || !text.is_char_boundary(start)
                    || !text.is_char_boundary(end)
                {
                    return Err(WireError::InvalidCodeRange);
                }
                ranges.push(start..end);
            }
            let at = self.read_pt()?;
            let lsize = self.read_size()?;
            let font_size = self.read_f32()?;
            if font_size <= 0.0 {
                return Err(WireError::NegativeDimension);
            }
            let font_weight = self.read_nonneg_f32()?;
            let font_lh = self.read_f32()?.max(0.0);
            let italic = self.read_bool()?;
            let color = self.read_color()?;
            let wrap = self.read_bool()?;
            let align = decode_align(self.read_u8()?)?;
            let font = TextStyle {
                size: font_size,
                weight: font_weight,
                line_height: font_lh,
                italic,
                ..base_font
            };
            labels.push(Label {
                text,
                code: Code { ranges, whole },
                at,
                size: lsize,
                font,
                color,
                wrap,
                align,
            });
            label_keys.push((key, kind));
        }

        let hovers_len = self.read_count(MAX_HOVERS)?;
        let mut hovers = Vec::with_capacity(hovers_len.min(256));
        for _ in 0..hovers_len {
            let key = self.read_string(MAX_STR_BYTES)?;
            let rect = [
                self.read_f32()?,
                self.read_f32()?,
                self.read_nonneg_f32()?,
                self.read_nonneg_f32()?,
            ];
            let lit = self.read_shape(&mut total_ops, &mut total_pts, &mut total_cmds)?;
            let hlabels_len = self.read_count(MAX_HOVER_LABELS)?;
            let mut hlabels = Vec::with_capacity(hlabels_len.min(16));
            for _ in 0..hlabels_len {
                let idx = self.read_u32()? as usize;
                if idx >= labels.len() {
                    return Err(WireError::InvalidLabelIndex);
                }
                hlabels.push(idx);
            }
            hovers.push(Spot {
                key,
                rect,
                lit,
                labels: hlabels,
            });
        }

        let ops_len = self.read_count(MAX_OPS)?;
        total_ops = total_ops
            .checked_add(ops_len)
            .ok_or(WireError::LimitExceeded)?;
        if total_ops > MAX_OPS {
            return Err(WireError::LimitExceeded);
        }
        let mut ops = Vec::with_capacity(ops_len.min(256));
        for _ in 0..ops_len {
            match self.read_u8()? {
                0 => {
                    let color = self.read_color()?;
                    let points = self.read_points(3, &mut total_pts)?;
                    ops.push(Op::Fill(points, color));
                }
                tag @ (1 | 2) => {
                    let closed = self.read_bool()?;
                    // Allow `0.0` from `stroke-width: 0px` in raw `Scene::ops`.
                    let width = self.read_nonneg_f32()?;
                    let cap = decode_cap(self.read_u8()?)?;
                    let color = self.read_color()?;
                    let dash = if tag == 2 {
                        let (on, off) = (self.read_nonneg_f32()?, self.read_nonneg_f32()?);
                        if on <= 0.0 || off <= 0.0 { return Err(WireError::NegativeDimension); }
                        Some([on, off])
                    } else {
                        None
                    };
                    let points = self.read_points(2, &mut total_pts)?;
                    ops.push(Op::Stroke { points, closed, width, cap, color, dash });
                }
                _ => return Err(WireError::InvalidTag),
            }
        }

        Ok(Scene {
            turned,
            title,
            title_size,
            size,
            full,
            scale,
            pieces,
            labels,
            label_keys,
            hovers,
            lit,
            pill,
            ops,
            ops_offset,
        })
    }
}

fn decode_cap(tag: u8) -> Result<LineCap, WireError> {
    match tag {
        0 => Ok(LineCap::Butt),
        1 => Ok(LineCap::Round),
        2 => Ok(LineCap::Square),
        _ => Err(WireError::InvalidTag),
    }
}

fn decode_kind(tag: u8) -> Result<Option<Kind>, WireError> {
    match tag {
        0 => Ok(None),
        1 => Ok(Some(Kind::Node)),
        2 => Ok(Some(Kind::Edge)),
        3 => Ok(Some(Kind::Frame)),
        _ => Err(WireError::InvalidTag),
    }
}

fn decode_align(tag: u8) -> Result<Align, WireError> {
    match tag {
        0 => Ok(Align::Start),
        1 => Ok(Align::Center),
        2 => Ok(Align::End),
        _ => Err(WireError::InvalidTag),
    }
}

/// Decodes an `MD01` style + hover + optional previous streaming [`SteadyMemory`] request.
#[allow(dead_code)]
pub(crate) fn decode_style_request(bytes: &[u8]) -> Result<StyleRequest, WireError> {
    let (mut r, is_v2) = Reader::new_style_req(bytes, MAX_STYLE_BYTES)?;
    let text = r.read_color()?;
    let muted = r.read_color()?;
    let surface = r.read_color()?;
    let surface_border = r.read_color()?;
    let node_fill = r.read_color()?;
    let node_border = r.read_color()?;
    let line = r.read_color()?;
    let cluster_fill = r.read_color()?;
    let note_fill = r.read_color()?;
    let note_border = r.read_color()?;

    let size = r.read_f32()?;
    if size <= 0.0 {
        return Err(WireError::NegativeDimension);
    }
    let weight = r.read_nonneg_f32()?;
    let line_height = r.read_f32()?.max(0.0);
    let tracking = r.read_f32()?;
    let italic = r.read_bool()?;
    let (family, family_name) = match r.read_u8()? {
        0 => (Family::Sans, None),
        1 => (Family::Mono, None),
        2 => (Family::SystemMono, None),
        3 => (Family::Sans, Some(r.read_string(MAX_STR_BYTES)?)),
        _ => return Err(WireError::InvalidTag),
    };
    let optical_size = match r.read_u8()? {
        0 => OpticalSize::Auto,
        1 => OpticalSize::FontDefault,
        2 => OpticalSize::Fixed(r.read_f32()?),
        _ => return Err(WireError::InvalidTag),
    };
    let max_width = r.read_f32_raw()?;
    if max_width.is_nan() || max_width == f32::NEG_INFINITY {
        return Err(WireError::NonFiniteFloat);
    }
    if max_width < 0.0 {
        return Err(WireError::NegativeDimension);
    }
    let min_scale = r.read_f32()?.clamp(0.0, 1.0);
    let max_items = (r.read_u32()? as usize).clamp(1, MAX_ITEMS_CEILING);
    let analytic_fills = r.read_bool()?;
    let path_budget = r.read_budget()?;

    let hover = match r.read_u8()? {
        0 => None,
        1 => {
            let mode = match r.read_u8()? {
                0 => Hover::Off,
                1 => Hover::Edges,
                2 => Hover::Neighbours,
                _ => return Err(WireError::InvalidTag),
            };
            let color = r.read_color()?;
            Some((mode, color))
        }
        _ => return Err(WireError::InvalidTag),
    };
    let prev_steady = match r.read_u8()? {
        0 => None,
        1 => Some(r.read_steady()?),
        _ => return Err(WireError::InvalidTag),
    };
    let flowchart = if is_v2 {
        FlowchartGeometry::default()
            .rect_min_size([r.read_nonneg_f32()?, r.read_nonneg_f32()?])
            .rect_padding([r.read_nonneg_f32()?, r.read_nonneg_f32()?])
            .rect_radius(r.read_nonneg_f32()?)
            .node_spacing(r.read_nonneg_f32()?)
            .rank_spacing(r.read_nonneg_f32()?)
    } else {
        FlowchartGeometry::default()
    };
    r.finish()?;

    let font = TextStyle {
        size,
        weight,
        family,
        line_height,
        tracking,
        variations: "",
        features: "",
        optical_size,
        italic,
    };
    let style = DiagramStyle {
        text,
        muted,
        surface,
        surface_border,
        node_fill,
        node_border,
        line,
        cluster_fill,
        note_fill,
        note_border,
        font,
        max_width,
        min_scale,
        max_items,
        analytic_fills,
        path_budget,
        flowchart,
    };
    Ok(StyleRequest {
        style,
        family_name,
        hover,
        prev_steady,
    })
}

/// Decodes an `MD01` scene response, inheriting non-varying font metadata (`family`, `tracking`,
/// `variations`, `features`, `optical_size`) from `base_font`.
#[allow(dead_code)]
pub(crate) fn decode_scene_result(
    bytes: &[u8],
    base_font: TextStyle,
) -> Result<SceneWireResponse, WireError> {
    let mut r = Reader::new(bytes, MAX_WIRE_BYTES, KIND_SCENE_RES)?;
    let steady = match r.read_u8()? {
        0 => None,
        1 => Some(r.read_steady()?),
        _ => return Err(WireError::InvalidTag),
    };
    let result = match r.read_u8()? {
        0 => Err(r.read_error()?),
        1 => Ok(r.read_scene(base_font)?),
        _ => return Err(WireError::InvalidTag),
    };
    r.finish()?;
    Ok(SceneWireResponse { result, steady })
}

/// Decodes an `MD01` SVG export response.
#[allow(dead_code)]
pub(crate) fn decode_svg_result(bytes: &[u8]) -> Result<Result<String, MermaidError>, WireError> {
    let mut r = Reader::new(bytes, MAX_WIRE_BYTES, KIND_SVG_RES)?;
    let result = match r.read_u8()? {
        0 => Err(r.read_error()?),
        1 => Ok(r.read_string(MAX_WIRE_BYTES - 16)?),
        _ => return Err(WireError::InvalidTag),
    };
    r.finish()?;
    Ok(result)
}
