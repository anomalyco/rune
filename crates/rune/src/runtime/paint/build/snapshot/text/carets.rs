//! Collapsed highlight caret fills and editing/browse caret emission for [`Runtime::frame_snapshot`].

use super::field::{SnapshotCaret, SnapshotCarets};
use super::super::*;
use super::super::super::*;

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_highlight_carets(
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
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        if !spec.cold.highlights.iter().any(crate::text::TextHighlight::is_caret) {
            return;
        }
        let Some(rec) = self.paint.fast.snapshot.as_deref_mut() else {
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
            let rect = Self::caret_rect_for_flow(
                flow,
                spec,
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
                rec.push(PaintCommand::Fill {
                    element_index: Some(i),
                    key: key.clone(),
                    role: "highlight",
                    shape: rounded_box_pt(rect, [radius; 4], inv_s),
                    color: fc,
                    text_line_index: Some(line_idx),
                    text_bytes: Some(drawn_byte..drawn_byte),
                    decoration_style: None,
                    composition_target: false,
                });
            }
        }
    }

    pub(super) fn snapshot_text_carets(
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
        let primary_kind = if self.tree.nodes[i].input.is_some() {
            CaretKind::Primary
        } else {
            CaretKind::Browse
        };
        let cc = scale_color_alpha(c, o * blink_alpha);
        if cc.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            let mut emit = |caret: SnapshotCaret, kind: CaretKind| {
                if Self::caret_rect_in_clip(caret.rect, clip) {
                    rec.push(PaintCommand::Caret {
                        element_index: Some(i),
                        rect: xywh_pt(caret.rect, inv_s),
                        color: cc,
                        style: resolved_style,
                        kind,
                        line_index: caret.line_index,
                        byte_offset: caret.byte_offset,
                        anchor_x: caret.anchor_x,
                    });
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