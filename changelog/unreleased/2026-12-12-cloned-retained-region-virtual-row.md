- **Propagate `RetainedRegion` and `El::portal` presence on `El` so cloned and prebuilt subtrees always mount.**
  Track unexpanded `RetainedRegion` and `El::portal` descendants directly via
  `ElFlags::HAS_RETAINED` and `ElFlags::HAS_PORTAL` (moving `El::unmirrored` and
  `El::width_leads` to `ElRare` so `size_of::<El>()` stays 160 bytes) and bubble them through
  `El` child attachment, memo placeholders, `virtual_rows`, `virtual_items`, eager
  `virtualize`, and portal virtual lists. Full rebuilds now expand and mount cloned or moved
  prebuilt `RetainedRegion` and portal subtrees everywhere while deferring eager `.virtualize()`
  children until after windowing so offscreen regions stay unmounted and clean up on scroll-out.
