- **Multi-anchor fallback reads for virtual lists.** `Tx::read_anchors` and
  `Tx::read_anchors_erased` capture up to `limit` anchor-eligible visible items of a virtual list,
  column strip, or grid as wide `f64` `ScrollAnchor` values ordered from the viewport's leading
  edge forward, skipping zero-extent and `El::no_scroll_anchor` items. Callers can persist the
  ordered anchors and restore the first surviving item via `Tx::scroll_to_anchor` when a saved
  anchor disappears between sessions or reloads, preserving its exact viewport-relative position
  across vertical lists, 2D `virtual_grid` (including unmounted tiles via `row_of_item`), and
  horizontal `virtual_cols`.
