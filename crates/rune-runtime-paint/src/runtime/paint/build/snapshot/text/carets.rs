//! Collapsed highlight caret fills and editing/browse caret emission for [`Runtime::frame_snapshot`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::*;
use super::super::super::*;

/// Snapshot-local caret geometry plus logical text-cell anchor metadata.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SnapshotCaret {
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub line_index: Option<usize>,
    #[doc(hidden)] pub byte_offset: Option<usize>,
    #[doc(hidden)] pub anchor_x: Option<f32>,
}

/// Snapshot-local primary/browse and secondary carets collected for one text node (zero growth on
/// live GPU `PaintState::extra_carets_scratch`).
#[derive(Default)]
#[doc(hidden)] pub struct SnapshotCarets {
    #[doc(hidden)] pub primary: Option<SnapshotCaret>,
    #[doc(hidden)] pub secondary: Vec<SnapshotCaret>,
}

#[inline]
#[doc(hidden)] pub fn flow_snapshot_caret(
    flow: crate::text::TextFlow<'_>,
    rect: [f32; 4],
    drawn_byte: usize,
    affinity: crate::text::Affinity,
    origin_x: f32,
    tk: f32,
    inv_s: f32,
) -> SnapshotCaret {
    SnapshotCaret {
        rect,
        line_index: Some(flow.visual_line(drawn_byte, affinity).0),
        byte_offset: Some(drawn_byte),
        anchor_x: Some((origin_x + flow.caret(drawn_byte, affinity, 0.0).x0 * tk) * inv_s),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn geometry_snapshot_caret(
    g: &[crate::el::TextGeometryLine],
    content: &str,
    drawn_byte: usize,
    affinity: crate::text::Affinity,
    fallback_rect: Option<[f32; 4]>,
    style: Option<crate::CaretStyle>,
    r: [f32; 4],
    tk: f32,
    s: f32,
    inv_s: f32,
) -> Option<SnapshotCaret> {
    let resolved = crate::el::TextGeometryLine::caret_with_affinity(g, content, drawn_byte, affinity);
    let rect = match resolved {
        Some((_, c)) => crate::runtime::paint::helpers::geometry_caret_pixel_rect(r, c, tk, s, style),
        None => fallback_rect?,
    };
    Some(SnapshotCaret {
        rect,
        line_index: resolved
            .map(|(li, _)| li)
            .or_else(|| crate::el::TextGeometryLine::visual_line(g, content, drawn_byte, affinity).map(|(li, _)| li)),
        byte_offset: Some(drawn_byte),
        anchor_x: resolved.map(|(_, c)| (r[0] + c[0] * tk * s) * inv_s),
    })
}

impl PaintBuildSnapshotTextCaretsCoreExt for RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    fn snapshot_highlight_carets(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        r: [f32; 4],
        s: f32,
        inv_s: f32,
        o: f32,
        tk: f32,
        gliding: bool,
        origin: [f32; 2],
        clip: [f32; 4],
    ) {
        if o <= 0.0 {
            return;
        }
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        if !spec.cold.highlights.iter().any(crate::text::TextHighlight::is_caret) {
            return;
        }
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else {
            return;
        };
        let flow = laid.view();
        let content = spec.display_str(n.input.as_deref());
        let content_len = content.len();
        for h in &spec.cold.highlights {
            if !h.is_caret() || h.bg.a <= 0.0 {
                continue;
            }
            let clamped = content.floor_char_boundary((h.start as usize).min(content_len));
            let Some(drawn_byte) = n.elided.map_or(Some(clamped), |e| e.caret_byte(clamped, content_len)) else {
                continue;
            };
            let style = crate::runtime::paint::helpers::highlight_caret_style(h);
            let affinity = h.caret_affinity();
            let rect = crate::runtime::paint::content::text::caret_shape::caret_rect_for_content(
                flow,
                spec,
                content,
                drawn_byte,
                affinity,
                Some(style),
                origin,
                r[0],
                tk,
                s,
                gliding,
            );
            let fc = scale_color_alpha(h.bg, o);
            if fc.a > 0.0005 && Self::caret_rect_in_clip(rect, clip) {
                let radius = crate::runtime::paint::helpers::caret_radius_px(rect, tk, s, Some(style));
                let line_idx = flow.visual_line(drawn_byte, affinity).0;
                rec.push(PaintCommand::fill(rune_runtime::runtime::paint::build::snapshot::types::PaintFillFields {
                    element_index: Some(i),
                    key: key.clone(),
                    role: "highlight",
                    shape: rounded_box_pt(rect, [radius; 4], inv_s),
                    color: fc,
                    text_line_index: Some(line_idx),
                    text_bytes: Some(drawn_byte..drawn_byte),
                    decoration_style: None,
                    composition_target: false,
                }));
            }
        }
    }

    fn snapshot_text_carets(
        &mut self,
        i: usize,
        inv_s: f32,
        o: f32,
        color: Color,
        clip: [f32; 4],
        carets: SnapshotCarets,
    ) {
        let any_in_clip = carets.primary.is_some_and(|c| Self::caret_rect_in_clip(c.rect, clip))
            || carets.secondary.iter().any(|c| Self::caret_rect_in_clip(c.rect, clip));
        if !any_in_clip {
            return;
        }
        let Some((c, blink_alpha, style)) = self.resolve_caret_paint_in_clip(i, color) else {
            return;
        };
        let resolved_style = style.unwrap_or(crate::CaretStyle::DEFAULT);
        let primary_kind = if self.tree.node(i).input.is_some() {
            CaretKind::Primary
        } else {
            CaretKind::Browse
        };
        let cc = scale_color_alpha(c, o * blink_alpha);
        if cc.a > 0.0005 && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            let mut emit = |caret: SnapshotCaret, kind: CaretKind| {
                if Self::caret_rect_in_clip(caret.rect, clip) {
                    rec.push(PaintCommand::caret(rune_runtime::runtime::paint::build::snapshot::types::PaintCaretFields {
                        element_index: Some(i),
                        rect: xywh_pt(caret.rect, inv_s),
                        color: cc,
                        style: resolved_style,
                        kind,
                        line_index: caret.line_index,
                        byte_offset: caret.byte_offset,
                        anchor_x: caret.anchor_x,
                    }));
                }
            };
            if let Some(primary) = carets.primary {
                emit(primary, primary_kind);
            }
            for secondary in carets.secondary {
                emit(secondary, CaretKind::Secondary);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotTextCaretsCoreExt {
    fn snapshot_highlight_carets(&mut self, i: usize, key: &Option<Arc<str>>, r: [f32; 4], s: f32, inv_s: f32, o: f32, tk: f32, gliding: bool, origin: [f32; 2], clip: [f32; 4]);
    fn snapshot_text_carets(&mut self, i: usize, inv_s: f32, o: f32, color: Color, clip: [f32; 4], carets: SnapshotCarets);
}