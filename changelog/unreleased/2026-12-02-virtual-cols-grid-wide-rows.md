- **Horizontal virtualization, 2D wrapped virtual grids, and wide `virtual_rows` in `scroll_xy`.**
  Added `El::virtual_cols` for index-built horizontal virtual lists inside `scroll_x()` / `scroll_xy()`
  and fixed `.virtualize(..)` on horizontal rows inside `scroll_x()` / `scroll_xy()` so items lay out
  horizontally along X without diagonal stacking, mount only the visible horizontal slice with overscan,
  and take `CommitKind::Remount` with zero `view` runs. Added `El::virtual_grid` (and optional
  `El::virtual_grid_cols`) to virtualize wrapped tile grids by mounting only visible rows of tiles with
  width-derived reflow and stable tile keys across resize. Preserved natural `max-content` width for
  wide unwrapped rows inside vertical `El::virtual_rows` + `scroll_xy()` (including `.grow(1.0)` scroll
  children) so wide rows are not cut horizontally (#1384).
