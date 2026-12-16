---
category: Performance
---

Added a two-stage `#![forbid(unsafe_code)]` incremental single-paragraph edit pipeline (`IncrementalEditCache`, Stage-1 windowed safe-to-break analysis/shaping with 4-cluster 0-ULP guard-collar seam verification and lossless 21-field `ShapedParagraph` splicing, and Stage-2 prefix/suffix-converging line breaking with warm inline `PackedMask` preservation) covering `TextLayout::Single`, two-pass `MinContent -> Definite(w)` layout, and `ParagraphLayout` edits (#8115, #8116).