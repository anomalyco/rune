//! Layout entry points for truncated runs.
use super::*;
impl TextSystem {
    /// [`Self::layout_blocks_inner`] of a cut of `spec`'s content, in its direction.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::cut(spec, text, spans, &[], &[], &[], &[], &[]),
            scale,
            max_width,
            align,
            keep_cache(cache),
        )
    }

    /// [`Self::layout_cut`] carrying kept [`InlineBoxRun`]s across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::cut(spec, text, spans, &[], &[], inline_boxes, &[], &[]),
            scale,
            max_width,
            align,
            keep_cache(cache),
        )
    }

    /// Live text, reusing the shaping context without inserting into the shared layout cache,
    /// carrying kept [`InlineBoxRun`]s across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_live_inline(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        inline_boxes: &[InlineBoxRun],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::cut(spec, text, spans, &[], &[], inline_boxes, &[], &[]),
            scale,
            max_width,
            align,
            Keep::Owned,
        )
    }

    /// [`Self::layout_cut`] carrying kept [`PillChip`]s, [`SpanBoxRun`]s, [`InlineBoxRun`]s
    /// and no-wrap ranges across truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        inline_boxes: &[InlineBoxRun],
        no_wrap_ranges: &[(u32, u32)],
        span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        cache: bool,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::cut(
                spec,
                text,
                spans,
                pills,
                span_boxes,
                inline_boxes,
                no_wrap_ranges,
                span_styles,
            ),
            scale,
            max_width,
            align,
            keep_cache(cache),
        )
    }

    /// Live text, reusing the shaping context without inserting into the shared layout cache,
    /// carrying kept [`PillChip`]s, [`SpanBoxRun`]s, [`InlineBoxRun`]s and no-wrap ranges across
    /// truncation or line clamping.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn layout_cut_live_rich(
        &mut self,
        spec: &TextInput<'_>,
        text: &str,
        spans: &[Span],
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        inline_boxes: &[InlineBoxRun],
        no_wrap_ranges: &[(u32, u32)],
        span_styles: &[SpanStyle],
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Rc<BrokenParagraph> {
        self.layout_input(
            &TextInput::cut(
                spec,
                text,
                spans,
                pills,
                span_boxes,
                inline_boxes,
                no_wrap_ranges,
                span_styles,
            ),
            scale,
            max_width,
            align,
            Keep::Owned,
        )
    }
}
