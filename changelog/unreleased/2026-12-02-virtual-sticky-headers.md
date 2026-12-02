- **Sticky section headers across `El::virtual_rows` and `El::virtualize`.** Added
  `El::virtual_sticky_headers` to mark section header row indices in a flat virtual list so the
  active section header stays mounted out of flow and pinned at the top of the scroll viewport even
  after scrolling past the top overscan, smoothly pushes out as the next section header rises from
  below, preserves the `virtual_only` remount fast path without re-running `view`, and layers
  and hit-tests above scrolled rows.
