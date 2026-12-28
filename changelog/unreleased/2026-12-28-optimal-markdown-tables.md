- **Optimal Markdown table layout and start-anchored bleed (`TableShrink::Optimal`, `TableBleed`, `MarkdownStyle::table_bleed`).**
  Added an opt-in discrete breakpoint solver for Markdown tables (under `Markdown::scroll_wide` and
  `MarkdownStyle::text_width`, falling back to `TableShrink::WidestFirst` otherwise) with
  zero-allocation semantic cell classification, unbiased quantile sampling on tall tables, balanced
  bottom-aligned headers, optical `End -> Start` seam padding, non-mutating `El::no_wrap_ranges`
  protection for short inline-code tokens and numeric ranges, a sticky first column with
  `ScrollFade::below_sticky` on horizontal overflow when an opaque fill is configured, and a
  monotonic streaming / `±24 pt` resize-hysteresis latch; `TableBleed::EndFirst` keeps top-level
  centred-prose tables anchored to the inline-start edge while expanding into the inline-end gutter
  before centring as a wide plate. Defaults stay `TableShrink::Proportional` and
  `TableBleed::Symmetric`.
