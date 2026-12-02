- **Glyph outline strokes and drop shadows on text.** `El::text_stroke(width, color)` (and
  `El::set_text_stroke`, `TextStroke`) outlines each glyph via `tiny-skia-path`'s stroker and
  analytic scan converter up to `16` pt behind the glyph fills (as CSS `paint-order: stroke fill`),
  so neighbouring glyphs never cover each other's fills. `El::text_shadow(dx, dy, blur, color)`
  (and `El::text_shadows`, `El::add_text_shadow`, `El::clear_text_shadows`, `TextShadow`) draws
  hard (`blur = 0`) or Gaussian-blurred (`blur = 2σ`, up to `32` pt) drop shadows behind the
  stroke and fills, cached in the glyph atlas and expanding paint and damage bounds so partial
  redraws never clip shadows or outlines. State lives in `TextCold`, so plain text pays nothing.
