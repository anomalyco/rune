//! Masked layout, caret/selection mapping, and [`PaintTextRun`] emission for revealed secure
//! fields, revealed secure labels, and text inside `.secure()` subtrees during
//! [`Runtime::frame_snapshot`].
//!
//! Keeps the visual layout untouched for the trusted GPU/CPU renderer while ensuring
//! [`FrameSnapshot`] computes origins, scroll/clip, selection rectangles, caret coordinates, and
//! [`PaintTextRun`]s strictly from the masked bullet layout (never the revealed plaintext layout),
//! using uncached `Keep::Secret` shaping.

use super::{RunDeco, emit_layout_runs};
use super::super::*;
use super::super::super::*;

/// Uncached Parley layout of a masked bullet string built strictly for [`Runtime::frame_snapshot`].
pub(super) struct MaskedSnapshotLayout {
    pub(super) text: Arc<str>,
    pub(super) layout: std::rc::Rc<parley::Layout<Ink>>,
    pub(super) single_line_per_char: bool,
}

/// Maps a model byte offset in `e.text` to the matching byte offset inside the masked display
/// string, matching [`crate::edit::TextEdit::display_index`] for hidden secure fields.
#[inline]
pub(super) fn masked_byte_for_model(
    e: &crate::edit::TextEdit,
    byte: usize,
    single_line_per_char: bool,
    mask_len: usize,
) -> usize {
    if mask_len == 0 {
        return 0;
    }
    if single_line_per_char {
        let mut b = byte.min(e.text.len());
        while b > 0 && !e.text.is_char_boundary(b) {
            b -= 1;
        }
        let prefix = &e.text[..b];
        let chars = if prefix.is_ascii() { prefix.len() } else { prefix.chars().count() };
        (chars * '•'.len_utf8()).min(mask_len)
    } else {
        mask_len
    }
}

/// Maps a model selection byte range `(a, b)` in `e.text` to the matching byte range inside the
/// masked display string, matching [`crate::edit::TextEdit::display_selection_range`] for hidden
/// secure fields.
#[inline]
pub(super) fn masked_selection_range(
    e: &crate::edit::TextEdit,
    a: usize,
    b: usize,
    single_line_per_char: bool,
    mask_len: usize,
) -> (usize, usize) {
    if a == b || mask_len == 0 {
        return (0, 0);
    }
    if single_line_per_char {
        (
            masked_byte_for_model(e, a.min(b), true, mask_len),
            masked_byte_for_model(e, a.max(b), true, mask_len),
        )
    } else {
        (0, mask_len)
    }
}

/// Horizontal scroll offset (device px) for a single-line masked snapshot layout, computed solely
/// from `caret_byte` on the masked layout without reading or mutating `edit.input_scroll`.
fn masked_single_line_offset(
    inp: &crate::el::InputSpec,
    caret_byte: usize,
    layout: crate::text::TextFlow<'_>,
    s: f32,
    visible: f32,
) -> f32 {
    if !inp.edit.focused {
        return 0.0;
    }
    let style = inp.caret_style;
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = if style.is_some() { (width_pt * s).round().max(1.0) } else { (1.5 * s).round() };
    let half = crate::runtime::paint::helpers::caret_center_offset_px(style, caret_w);
    let cx = layout.caret(caret_byte, parley::Affinity::Downstream, width_pt * s).x0 as f32;
    let (cx, sign) = match layout.flow() {
        crate::el::Flow::Ltr => (cx, 1.0),
        crate::el::Flow::Rtl => (layout.full_width() - cx, -1.0),
    };
    let left = if half > 0.0 { (cx - half).max(0.0) } else { cx };
    let right = left + caret_w;
    let max_right = if half > 0.0 {
        ((layout.full_width() - half).max(0.0) + caret_w).max(layout.full_width())
    } else {
        layout.full_width() + caret_w
    };
    let scroll = (right - visible).max(0.0);
    sign * scroll.min(left).clamp(0.0, (max_right - visible).max(0.0))
}

impl RuntimeCore {
    /// Shapes an uncached (`Keep::Secret`) bullet-mask Parley layout for an unmasked secure node
    /// during [`Runtime::frame_snapshot`].
    pub(super) fn build_masked_snapshot_layout(
        &mut self,
        i: usize,
        s: f32,
    ) -> Option<MaskedSnapshotLayout> {
        let (mask_text, single_line_per_char, base_style) = {
            let n = &self.tree.nodes[i];
            let spec = n.text()?;
            let raw = spec.display_str(n.input.as_deref());
            if raw.is_empty() {
                (
                    Arc::from(""),
                    n.input.as_deref().is_some_and(|inp| inp.single_line && inp.edit.is_secure()),
                    spec.style,
                )
            } else {
                match n.input.as_deref() {
                    Some(inp) if inp.single_line && inp.edit.is_secure() => {
                        let count = if raw.is_ascii() { raw.len() } else { raw.chars().count() };
                        (Arc::from("•".repeat(count)), true, spec.style)
                    }
                    _ => (Arc::from(crate::edit::MULTILINE_SECURE_MASK), false, spec.style),
                }
            }
        };

        let layout = {
            let spec = self.tree.nodes[i].text()?;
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
            mask_input.masked_display = false;
            mask_input.by_line = false;
            mask_input.by_paragraph = false;
            self.text.layout_for_spec(&mask_input, s, None, line_alignment(spec))
        };

        Some(MaskedSnapshotLayout { text: mask_text, layout, single_line_per_char })
    }

    /// Computes single-line horizontal scroll & overflow strictly from `masked` (never from the
    /// revealed plaintext layout).
    pub(super) fn masked_single_scroll(
        &self,
        i: usize,
        masked: &MaskedSnapshotLayout,
        x0: f32,
        x1: f32,
        s: f32,
        tk: f32,
    ) -> Option<(f32, bool)> {
        let inp = self.tree.nodes[i].input.as_ref().filter(|inp| inp.single_line)?;
        let flow = crate::text::TextFlow::Single(&masked.layout);
        let caret_byte = masked_byte_for_model(&inp.edit, inp.edit.focus, masked.single_line_per_char, masked.text.len());
        let raw_scroll = masked_single_line_offset(inp, caret_byte, flow, s, (x1 - x0) / tk.max(1e-4));
        Some((raw_scroll, flow.full_width() * tk > x1 - x0 || raw_scroll.abs() > 0.0))
    }

    /// Computes horizontal truncation clip strictly from `masked` (never inspecting revealed width).
    pub(super) fn masked_trunc_clip(
        &self,
        i: usize,
        masked: &MaskedSnapshotLayout,
        x0: f32,
        x1: f32,
        tk: f32,
        clip: [f32; 4],
    ) -> Option<[f32; 4]> {
        let spec = self.tree.nodes[i].text()?;
        ((spec.truncate || spec.truncate_fade) && masked.layout.full_width() * tk > x1 - x0)
            .then_some([clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]])
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_redacted_text_runs(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        masked: &MaskedSnapshotLayout,
        rest_origin: [f32; 2],
        glide: [f32; 2],
        inv_s: f32,
        tk: f32,
        o: f32,
        color: Color,
        clip: [f32; 4],
        base_style: crate::TextStyle,
        base_family: &Arc<str>,
    ) {
        if masked.text.is_empty() {
            return;
        }
        let masked_origin = [rest_origin[0] + glide[0], rest_origin[1] + glide[1]];
        let identity = |_: usize, c: Option<Color>| c;
        let no_deco = |_: usize, _: bool| RunDeco::default();
        let no_link = |_: usize| None;
        if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            emit_layout_runs(
                rec,
                &masked.layout,
                0..masked.layout.len(),
                0,
                masked_origin,
                tk,
                inv_s,
                clip,
                Some(i),
                key,
                &masked.text,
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
