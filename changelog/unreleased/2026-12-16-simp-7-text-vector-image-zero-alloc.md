---
area: performance
kind: changed
crates: [rune-text, rune-edit, rune-svg, rune-image]
---

### Zero-allocation text, vector, and image content pipeline

- **`rune-text` & `rune-edit`:**
  - Recycled a thread-local placeholder `TextSystem` in `measure::lend` so steady-state borrows perform zero allocations and zero `SHAPER_GAUGE_LOCK` acquisitions.
  - Added an ABA-safe 64-byte inline exact-content L0 front-cache (`PlainHitL0`) to `TextSystem::layout_rich` to skip `plain_layout_keys` hashing on repeated short plain lookups without raw-pointer hazards or `Rc::strong_count` interference.
  - Stored `LayoutId` inline on `BrokenParagraph` (`Cell<u64>`) and removed the address-keyed `LayoutIds` `HashMap` and median-eviction churn.
  - Replaced `O(C²)` bidi `line_stops` and `O(C²)` `visual_step` word stepping with single-pass `O(C log C)` / `O(C)` algorithms, upgraded `line_for_offset_in` to `O(log L)` `partition_point`, and scanned flat `shaped.runs` in `CaretMotion::of`.
  - Borrowed `SpanScratch` slices in `flatten_spans` with an empty single-style `char_style_indices` sentinel, stack-inlined single `opsz` variations (`ResolvedVariations`), cached resolved `FamilyStack`/features on `PlainAsciiReadyPlan`, fused cluster fallback to a single collection read lock with per-shape matched-face bucket caching, switched `SmallLru` to generation ticks (zero `Vec::remove`/`insert(0)` shifts), and removed dead Parley-era `Ink` brush-bit shims.
- **`rune-svg` & `rune-image`:**
  - Added in-place `build_mip0_owned_alive` and `mip_chain_from_owned_alive` and routed owned decodes through them, eliminating redundant full-frame `bytes.to_vec()` copies on 4K/8K images.
  - Replaced per-pixel `255.0 / f32::from(a)` division in `rune_svg::Pixmap` with an exact Q16 integer reciprocal LUT plus in-place `into_straight_rgba`, `to_linear_premul_into`, and `into_linear_premul`.
  - Added a bounded (`64` entries / `4 MiB`, cleared on atlas `rest`/`trim_unused`) `Arc<CompiledSvg>` cache in `rune-image`, collapsed repeated SVG decode match arms onto `svg_mip_chain_alive`, downsampled 2× SVGs in linear-premultiplied space before un-premultiplying in `readback.rs`, and deduplicated `freedesktop::read_bounded_bytes` onto `decode::read_regular_file_checked_max`.
