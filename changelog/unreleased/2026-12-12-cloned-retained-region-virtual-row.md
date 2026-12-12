- **Propagate `RetainedRegion` presence on `El` so cloned and prebuilt regions always mount.**
  Track unexpanded `RetainedRegion` descendants directly via `ElFlags::HAS_RETAINED` (moving
  `El::unmirrored` to `ElRare` so `size_of::<El>()` stays 160 bytes) and bubble it through
  `El` child attachment, memo placeholders, `virtual_rows`, `virtual_items`, and portal virtual
  lists. Full rebuilds now expand and mount cloned or moved prebuilt `RetainedRegion` subtrees
  everywhere—including entering virtual rows—while skipping subtrees without retained regions in
  `O(1)`.
