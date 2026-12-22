//! Shaping and layout entry points on `TextSystem`.
//!
//! Under `feature = "text-system-core"`, lines are shaped through [`crate::system_text::SystemTextEngine`].
//! Without `text-system-core`, layout methods return a shared empty [`BrokenParagraph`] with zero
//! allocations.

use std::rc::Rc;

use rune_core::tok::TextStyle;

use super::block::Block;
use super::engine::{Alignment, BrokenParagraph};
use super::layout::{
    ColumnLayout, RichLayoutOptions, Run, RunLayout, TabularGlyphs, TextColumns, TextInput,
};
use super::measurer::{PlainWrap, TextWidth};
use super::paragraphs::{Paragraph, ParagraphLayout, TextLayout};
use super::span::{CertifiedSpans, PillChip, Span, SpanProof};
use super::styles::{InlineBoxRun, SpanBoxRun, SpanStyle};
use super::system::TextSystem;

impl TextSystem {
    pub(super) fn shape_broken(
        &mut self,
        text: &str,
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        #[cfg(feature = "text-system-core")]
        {
            use super::engine::{BreakReason, LineExtra, LineRecord, ShapedParagraph, SysLine};

            let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            if text.is_empty() {
                let mut bp = BrokenParagraph::empty();
                let h = (style.line_px() * scale).max(0.0);
                bp.height = h;
                bp.height_f64 = f64::from(h);
                bp.alignment = align;
                bp.max_width = max_width;
                return Rc::new(bp);
            }
            let sys_style = super::measure::sys_style_for(style, scale, &self.sans, &self.mono);
            let Some(engine) = self.engine.as_mut() else {
                return Rc::clone(&self.empty_layout);
            };
            let Some(shaped_lines) = engine.shape_lines(text, sys_style, max_width) else {
                return Rc::clone(&self.empty_layout);
            };
            let size_px = sys_style.size_px;
            let fallback_lh = (style.line_px() * scale).max(size_px);
            let mut lines = Vec::with_capacity(shaped_lines.len());
            let mut line_extras = Vec::new();
            let mut sys_lines = Vec::with_capacity(shaped_lines.len());
            let mut y = 0.0f32;
            let mut y_f64 = 0.0f64;
            let mut max_w = 0.0f32;
            let mut prev_end = 0u32;
            let text_len = text.len().min(u32::MAX as usize) as u32;
            let count = shaped_lines.len();
            let align_w = max_width.filter(|w| w.is_finite() && *w > 0.0);

            for (i, sl) in shaped_lines.into_iter().enumerate() {
                let lh = if style.line_height > 0.0 {
                    style.line_height * scale
                } else if sl.line_height > 0.0 {
                    sl.line_height
                } else {
                    (sl.ascent + sl.descent).max(fallback_lh)
                };
                let ascent = if sl.ascent > 0.0 { sl.ascent } else { size_px * 0.8 };
                let descent = if sl.descent > 0.0 { sl.descent } else { size_px * 0.2 };
                let leading = (lh - (ascent + descent)).max(0.0);
                let top = y;
                let baseline = y + leading * 0.5 + ascent;
                let bottom = y + lh;
                y = bottom;
                y_f64 += f64::from(lh);
                max_w = max_w.max(sl.width);

                let offset = match (align, align_w) {
                    (Alignment::Center, Some(mw)) => ((mw - sl.width) * 0.5).max(0.0),
                    (Alignment::End | Alignment::Right, Some(mw)) => (mw - sl.width).max(0.0),
                    _ => 0.0,
                };
                // Encode the 13-bit `line_extras` slot hint matching `engine::breaker::LineRecord`
                // (`LF_HAS_EXTRA = 1 << 2`, `LF_EXTRA_SHIFT = 3`, sentinel `0x1FFF`).
                const HAS_EXTRA: u16 = 1 << 2;
                const EXTRA_SHIFT: u32 = 3;
                const EXTRA_SENTINEL: usize = 0x1FFF;
                let extra_flags = if offset != 0.0 {
                    let hint = line_extras.len().min(EXTRA_SENTINEL) as u16;
                    line_extras.push(LineExtra {
                        line_index: i as u32,
                        offset,
                        inline_min_coord: offset,
                        inline_max_coord: offset + sl.width,
                        content_top: top,
                        content_bottom: bottom,
                        line_height: lh,
                        ..LineExtra::default()
                    });
                    HAS_EXTRA | (hint << EXTRA_SHIFT)
                } else {
                    0
                };

                let byte_start = sl
                    .glyphs
                    .iter()
                    .map(|g| g.cluster)
                    .min()
                    .unwrap_or(prev_end)
                    .max(prev_end)
                    .min(text_len);
                let byte_end = if i + 1 == count {
                    text_len
                } else {
                    sl.glyphs
                        .iter()
                        .map(|g| g.cluster)
                        .max()
                        .map_or(byte_start, |c| super::segmenter::next_grapheme_boundary(text, c as usize) as u32)
                        .max(byte_start)
                        .min(text_len)
                };
                prev_end = byte_end;
                let mut rec = LineRecord::new(0, 0, BreakReason::None, top, baseline, bottom, sl.width)
                    .with_byte_range(byte_start, byte_end);
                rec.flags |= extra_flags;
                lines.push(rec);
                sys_lines.push(SysLine { shaped: sl, font_size_px: size_px });
            }

            self.shaped = self.shaped.wrapping_add(1);
            let height_f64 = y_f64.max(f64::from(fallback_lh));
            Rc::new(BrokenParagraph {
                shaped: ShapedParagraph::with_text_len(text.len()),
                lines,
                line_extras,
                width: max_w,
                full_width: max_w,
                height: height_f64 as f32,
                height_f64,
                alignment: align,
                max_width,
                sys_lines,
            })
        }
        #[cfg(not(feature = "text-system-core"))]
        {
            let _ = (text, style, scale, max_width, align);
            Rc::clone(&self.empty_layout)
        }
    }

    pub fn measure(&mut self, text: &str, style: TextStyle, scale: f32) -> (f32, f32) {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let bp = self.shape_broken(text, style, s, None, Alignment::Start);
        (super::hash::text_width(bp.full_width()) / s, super::hash::layout_height(&bp, style, s) / s)
    }

    pub fn layout_rich(
        &mut self,
        text: &str,
        _spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, Alignment::Start)
    }

    pub fn layout_aligned(
        &mut self,
        text: &str,
        _spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, align)
    }

    pub fn layout_rich_with(
        &mut self,
        text: &str,
        _spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, options.align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_rich_styled(
        &mut self,
        text: &str,
        _spans: &[Span],
        _span_styles: &[SpanStyle],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        options: RichLayoutOptions,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, options.align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_blocks(
        &mut self,
        text: &str,
        _spans: &[Span],
        _blocks: &[Block],
        _pills: &[PillChip],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_blocks_inner(
        &mut self,
        text: &str,
        _spans: &[Span],
        _blocks: &[Block],
        _pills: &[PillChip],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _wrap_anywhere: bool,
        _cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, max_width, align)
    }

    pub fn layout_for_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(spec.content, spec.style, scale, max_width, align)
    }

    #[doc(hidden)]
    pub fn try_measure_min_content_width_only(
        &mut self,
        _spec: &TextInput<'_>,
        _scale: f32,
        _predicted_width: Option<f32>,
    ) -> Option<f32> {
        None
    }

    pub fn layout_live_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_for_spec(spec, scale, max_width, align)
    }

    pub fn layout_grid_spec(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_for_spec(spec, scale, max_width, align)
    }

    pub fn layout_live(&mut self, text: &str, style: TextStyle, scale: f32) -> Rc<BrokenParagraph> {
        self.shape_broken(text, style, scale, None, Alignment::Start)
    }

    pub fn layout_live_tabular(
        &mut self,
        text: &str,
        style: TextStyle,
        scale: f32,
    ) -> (Rc<BrokenParagraph>, Option<Rc<TabularGlyphs>>) {
        (self.layout_live(text, style, scale), None)
    }

    pub fn layout_live_tabular_into(
        &mut self,
        text: &str,
        style: TextStyle,
        scale: f32,
        slot: &mut Option<Rc<TabularGlyphs>>,
    ) -> Rc<BrokenParagraph> {
        *slot = None;
        self.layout_live(text, style, scale)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_cut(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_cut_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        _inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_cut_live_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        _inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_cut_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        _pills: &[PillChip],
        _span_boxes: &[SpanBoxRun],
        _inline_boxes: &[InlineBoxRun],
        _no_wrap_ranges: &[(u32, u32)],
        _span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_cut_live_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        _pills: &[PillChip],
        _span_boxes: &[SpanBoxRun],
        _inline_boxes: &[InlineBoxRun],
        _no_wrap_ranges: &[(u32, u32)],
        _span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_probe_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        _spans: &[Span],
        _pills: &[PillChip],
        _span_boxes: &[SpanBoxRun],
        _inline_boxes: &[InlineBoxRun],
        _no_wrap_ranges: &[(u32, u32)],
        _span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.shape_broken(text, spec.style, scale, max_width, align)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_columns(
        &mut self,
        text: &str,
        _spans: &[Span],
        style: TextStyle,
        scale: f32,
        max_width: Option<f32>,
        max_height: Option<f32>,
        columns: TextColumns,
        options: RichLayoutOptions,
    ) -> Rc<ColumnLayout> {
        let cw = ColumnLayout::column_width_for(max_width, columns, scale);
        let bp = self.shape_broken(text, style, scale, cw, options.align);
        Rc::new(ColumnLayout::build(bp, columns, scale, max_width, max_height))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_text_columns(
        &mut self,
        spec: &TextInput<'_>,
        columns: TextColumns,
        scale: f32,
        break_width: Option<f32>,
        track_width: Option<f32>,
        max_height: Option<f32>,
        max_lines: usize,
        align: Alignment,
    ) -> Rc<ColumnLayout> {
        let bp = self.shape_broken(spec.content, spec.style, scale, break_width, align);
        Rc::new(ColumnLayout::build_clamped(bp, columns, scale, track_width, max_height, max_lines))
    }

    pub fn run_layout(&mut self, run: &Run, style: TextStyle, scale: f32) -> Rc<RunLayout> {
        Rc::new(RunLayout { layout: self.shape_broken(run.as_str(), style, scale, None, Alignment::Start) })
    }

    pub fn try_layout_custom(
        &self,
        _spec: &TextInput<'_>,
        _width: TextWidth,
        _wrap: PlainWrap,
        _align: Alignment,
        _exact_lines: bool,
        _scale: f32,
    ) -> Option<TextLayout> {
        None
    }

    pub fn layout_text(
        &mut self,
        spec: &TextInput<'_>,
        _input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _prev: Option<&TextLayout>,
    ) -> TextLayout {
        if spec.by_paragraph {
            let mut paras = Vec::new();
            let mut y = 0.0f32;
            for (start, end) in super::dir::paragraph_ranges(spec.content) {
                let bp = self.shape_broken(&spec.content[start..end], spec.style, scale, max_width, align);
                let h = bp.height;
                paras.push(Paragraph::from_broken(bp, start, end, y));
                y += h;
            }
            let proof = SpanProof::verify(spec.spans);
            TextLayout::Paragraphs(Rc::new(ParagraphLayout::new(paras, max_width, align, proof)))
        } else {
            TextLayout::Single(self.shape_broken(spec.content, spec.style, scale, max_width, align))
        }
    }

    pub fn layout_text_owned(
        &mut self,
        spec: &TextInput<'_>,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        _prev: Option<TextLayout>,
    ) -> TextLayout {
        self.layout_text(spec, input, scale, max_width, align, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_text_certified(
        &mut self,
        spec: &TextInput<'_>,
        _spans: &CertifiedSpans,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        prev: Option<&TextLayout>,
    ) -> TextLayout {
        self.layout_text(spec, input, scale, max_width, align, prev)
    }
}
