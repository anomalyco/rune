---
title: GPU-to-GPU glyph atlas growth copies and Windfoil text paint trims
kind: perf
---

- Copy already-uploaded `COPY_SRC` glyph atlas pages (ClearType, DirectWrite, Windfoil fills, and promoted `GpuMask`s) GPU-to-GPU via `staging.copy_texture_rows` on page growth instead of resending every live mask through staging, gated by per-renderer `(page_epoch, drained_rev)` verification.
- Preserve per-pixel `Emit::Outline` on rotated/skewed Windfoil text even when `outline_gliding` is disabled, hoist `coverage_exponent` per ink in `paint_text_glyphs`, short-circuit `Paths::step` on empty resting frames, and skip `skrifa::FontRef` parsing in `outline_look` when CoreGraphics hinting is inactive.