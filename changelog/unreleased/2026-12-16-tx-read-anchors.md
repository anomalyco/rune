- **Multi-anchor fallback reads for virtual lists.** `Tx::read_anchors` and
  `Tx::read_anchors_erased` capture up to `limit` anchor-eligible visible items of a virtual list,
  column strip, or grid as wide `f64` `ScrollAnchor` values ordered from the viewport's leading
  edge forward, skipping `El::no_scroll_anchor` items. Callers can persist the ordered anchors and
  restore the first surviving row via `Tx::scroll_to_anchor` when a saved anchor row disappears
  between sessions or reloads, preserving its exact viewport-relative position. Also fixes
  unmounted 2D `virtual_grid` anchor jumps to index row prefixes via `row_of_item`.
