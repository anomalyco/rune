//! Masked [`PaintTextRun`] emission for revealed secure fields, revealed secure labels, and
//! text inside `.secure()` subtrees during [`Runtime::frame_snapshot`].
//!
//! Keeps the visual layout untouched for the trusted GPU/CPU renderer while ensuring
//! [`FrameSnapshot`] exports only masked bullets (`'•'`) with `redacted: true` and never leaks
//! plaintext bytes, per-character glyph advances, or line structure.

use super::{RunDeco, emit_layout_runs};
use super::super::*;
use super::super::super::*;

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_redacted_text_runs(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        x0: f32,
        x1: f32,
        y0: f32,
        y1: f32,
        off: [f32; 2],
        glide: [f32; 2],
        s: f32,
        inv_s: f32,
        tk: f32,
        o: f32,
        color: Color,
        clip: [f32; 4],
        base_style: crate::TextStyle,
        base_family: &Arc<str>,
    ) {
        let (mask_text, exact_lines, line_height_mode) = {
            let n = &self.tree.nodes[i];
            let Some(spec) = n.text() else { return };
            let raw = spec.display_str(n.input.as_deref());
            if raw.is_empty() {
                return;
            }
            let mask: Arc<str> = match n.input.as_deref() {
                Some(inp) if inp.single_line && inp.edit.is_secure() => {
                    let count = if raw.is_ascii() { raw.len() } else { raw.chars().count() };
                    Arc::from("•".repeat(count))
                }
                _ => Arc::from(crate::edit::MULTILINE_SECURE_MASK),
            };
            (mask, spec.exact_lines, spec.cold.line_height_mode)
        };

        let masked_layout = {
            let Some(spec) = self.tree.nodes[i].text() else { return };
            let mut mask_input = spec.as_text_input_unkeyed(&mask_text, base_style);
            mask_input.blocks = &[];
            mask_input.pills = &[];
            mask_input.span_boxes = &[];
            mask_input.inline_boxes = &[];
            mask_input.line_widgets = &[];
            mask_input.no_wrap_ranges = &[];
            mask_input.span_styles = &[];
            mask_input.line_layouts = &[];
            mask_input.text_indent = 0.0;
            mask_input.hanging_indent = crate::text::HangingIndent::None;
            mask_input.wrap_anywhere = false;
            mask_input.pretty = false;
            mask_input.total_fit = false;
            mask_input.redacted = true;
            mask_input.by_line = false;
            mask_input.by_paragraph = false;
            self.text.layout_for_spec(&mask_input, s, None, line_alignment(spec))
        };

        let flow = crate::el::Flow::of_layout(&masked_layout);
        let mask_w = text_width(masked_layout.full_width() * tk);
        let mask_h = crate::text::spec_height_with_mode(&masked_layout, base_style, s, exact_lines, line_height_mode) * tk;
        let masked_origin = {
            let Some(spec) = self.tree.nodes[i].text() else { return };
            [
                text_x(spec, x0, x1, mask_w, flow) - off[0] + glide[0],
                text_y(spec, y0, y1, mask_h) - off[1] + glide[1],
            ]
        };

        let identity = |_: usize, c: Option<Color>| c;
        let no_deco = |_: usize, _: bool| RunDeco::default();
        let no_link = |_: usize| None;
        if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            emit_layout_runs(
                rec,
                &masked_layout,
                0..masked_layout.len(),
                0,
                masked_origin,
                tk,
                inv_s,
                clip,
                Some(i),
                key,
                &mask_text,
                None,
                base_style,
                base_family,
                base_family,
                &[],
                color,
                o,
                true,
                false,
                false,
                &identity,
                &no_deco,
                &no_link,
            );
        }
    }
}
