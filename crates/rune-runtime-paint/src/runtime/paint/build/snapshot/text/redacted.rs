//! Masked layout, caret/selection mapping, and [`PaintTextRun`] emission for revealed secure
//! fields, revealed secure labels, and text inside `.secure()` subtrees during
//! [`Runtime::frame_snapshot`].
//!
//! Keeps the visual layout untouched for the trusted GPU/CPU renderer while ensuring
//! [`FrameSnapshot`] computes origins, scroll/clip, selection rectangles, caret coordinates, and
//! [`PaintTextRun`]s strictly from a constant-length masked bullet layout (never the revealed
//! plaintext layout or password length), using uncached `Keep::Secret` shaping.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::{RunDeco, emit_layout_runs};
use super::super::super::*;

/// Constant-length bullet mask emitted in [`Runtime::frame_snapshot`] for any non-empty unmasked
/// secure field, label, or `.secure()` subtree descendant (hides both plaintext and exact length).
const SECURE_SNAPSHOT_MASK: &str = crate::edit::MULTILINE_SECURE_MASK;

/// Uncached Parley layout of a constant-length masked bullet string built strictly for
/// [`Runtime::frame_snapshot`].
#[doc(hidden)] pub struct MaskedSnapshotLayout {
    #[doc(hidden)] pub text: Arc<str>,
    #[doc(hidden)] pub layout: std::rc::Rc<crate::text::BrokenParagraph>,
}

/// Maps a model selection byte range `(a, b)` onto the constant-length masked snapshot string,
/// selecting the entire fixed mask whenever a non-empty selection is active (zero length/offset
/// leak).
#[inline]
#[doc(hidden)] pub fn masked_selection_range(a: usize, b: usize, mask_len: usize) -> (usize, usize) {
    if a == b || mask_len == 0 {
        (0, 0)
    } else {
        (0, mask_len)
    }
}

/// Horizontal scroll offset (device px) for a single-line masked snapshot layout, computed solely
/// from `caret_byte` on the constant-length masked layout without reading or mutating
/// `edit.input_scroll`.
fn masked_single_line_offset(
    inp: &crate::el::InputSpec,
    caret_byte: usize,
    layout: crate::text::TextFlow<'_>,
    keep_unfocused: bool,
    s: f32,
    visible: f32,
) -> f32 {
    if !inp.edit.focused && !keep_unfocused {
        return 0.0;
    }
    let style = inp.caret_style;
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = if style.is_some() { (width_pt * s).round().max(1.0) } else { (1.5 * s).round() };
    let half = crate::runtime::paint::helpers::caret_center_offset_px(style, caret_w);
    let cx = layout.caret(caret_byte, crate::text::Affinity::Downstream, width_pt * s).x0;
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

impl PaintBuildSnapshotTextRedactedCoreExt for RuntimeCore {
    /// Shapes an uncached (`Keep::Secret`) constant-length bullet-mask Parley layout for an
    /// unmasked secure node during [`Runtime::frame_snapshot`].
    fn build_masked_snapshot_layout(
        &mut self,
        i: usize,
        s: f32,
    ) -> Option<MaskedSnapshotLayout> {
        let (mask_text, base_style) = {
            let n = self.tree.node(i);
            let spec = n.text()?;
            let raw = spec.display_str(n.input.as_deref());
            let mask_text: Arc<str> = if raw.is_empty() {
                Arc::from("")
            } else {
                Arc::from(SECURE_SNAPSHOT_MASK)
            };
            (mask_text, spec.style)
        };

        let layout = {
            let spec = self.tree.node(i).text()?;
            if mask_text.is_empty() {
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
                mask_input.wrap_trailing_spaces = false;
                mask_input.pretty = false;
                mask_input.total_fit = false;
                mask_input.redacted = true;
                mask_input.masked_display = false;
                mask_input.by_line = false;
                mask_input.by_paragraph = false;
                self.text.layout_for_spec(&mask_input, s, None, line_alignment(spec))
            } else {
                layout_masked_secure_snapshot(&mut self.text, spec, s)
            }
        };

        Some(MaskedSnapshotLayout { text: mask_text, layout })
    }

    /// Computes single-line horizontal scroll & overflow strictly from `masked` (never from the
    /// revealed plaintext layout or secret length).
    fn masked_single_scroll(
        &self,
        i: usize,
        masked: &MaskedSnapshotLayout,
        x0: f32,
        x1: f32,
        s: f32,
        tk: f32,
    ) -> Option<(f32, bool)> {
        let inp = self.tree.node(i).input.as_ref().filter(|inp| inp.single_line)?;
        let flow = crate::text::TextFlow::Single(&masked.layout);
        let keep_unfocused = !inp.edit.focused && self.input_shows_selection(i);
        let raw_scroll = masked_single_line_offset(inp, masked.text.len(), flow, keep_unfocused, s, (x1 - x0) / tk.max(1e-4));
        Some((raw_scroll, flow.full_width() * tk > x1 - x0 || raw_scroll.abs() > 0.0))
    }

    /// Computes constant-mask caret anchor metadata `(line_index, byte_offset, anchor_x)` for a
    /// hidden secure field strictly from its left content origin `x0` and constant-mask layout
    /// width with `single_line_scroll = 0.0` (zero dependence on actual bullet count, auto-sized
    /// field width, or variable horizontal scroll).
    fn hidden_secure_caret_anchor(
        &mut self,
        i: usize,
        x0: f32,
        s: f32,
        inv_s: f32,
        tk: f32,
    ) -> Option<(Option<usize>, Option<usize>, Option<f32>)> {
        let m = self.build_masked_snapshot_layout(i, s)?;
        let spec = self.tree.node(i).text()?;
        let flow = crate::text::TextFlow::Single(&m.layout);
        let mask_len = m.text.len();
        let masked_w = crate::runtime::text_width(flow.full_width() * tk);
        let origin_x = crate::runtime::commit::text_layout::text_x_flow(
            spec,
            x0,
            x0 + masked_w,
            masked_w,
            flow,
            tk,
        );
        let anchor_x =
            (origin_x + flow.caret(mask_len, crate::text::Affinity::Downstream, 0.0).x0 * tk)
                * inv_s;
        Some((Some(0), Some(mask_len), Some(anchor_x)))
    }

    /// Computes horizontal truncation clip strictly from `masked` (never inspecting revealed width).
    fn masked_trunc_clip(
        &self,
        i: usize,
        masked: &MaskedSnapshotLayout,
        x0: f32,
        x1: f32,
        tk: f32,
        clip: [f32; 4],
    ) -> Option<[f32; 4]> {
        let spec = self.tree.node(i).text()?;
        ((spec.truncate || spec.truncate_fade) && masked.layout.full_width() * tk > x1 - x0)
            .then_some([clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]])
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_redacted_text_runs(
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
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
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

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotTextRedactedCoreExt {
    fn build_masked_snapshot_layout(&mut self, i: usize, s: f32) -> Option<MaskedSnapshotLayout>;
    fn masked_single_scroll(&self, i: usize, masked: &MaskedSnapshotLayout, x0: f32, x1: f32, s: f32, tk: f32) -> Option<(f32, bool)>;
    fn hidden_secure_caret_anchor(&mut self, i: usize, x0: f32, s: f32, inv_s: f32, tk: f32) -> Option<(Option<usize>, Option<usize>, Option<f32>)>;
    fn masked_trunc_clip(&self, i: usize, masked: &MaskedSnapshotLayout, x0: f32, x1: f32, tk: f32, clip: [f32; 4]) -> Option<[f32; 4]>;
    fn snapshot_redacted_text_runs(&mut self, i: usize, key: &Option<Arc<str>>, masked: &MaskedSnapshotLayout, rest_origin: [f32; 2], glide: [f32; 2], inv_s: f32, tk: f32, o: f32, color: Color, clip: [f32; 4], base_style: crate::TextStyle, base_family: &Arc<str>);
}
