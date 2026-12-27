# 23. Text raster quality and motion

> **Status: Shipped / updated on `dev`.** Spike S5 from [`PLAN.md`](../PLAN.md), documenting the
> CoreText bitmap oracle and the calibration sheets in [`demo/text/`](../demo/text/README.md). Rune
> has since replaced the initial swash embolden approximation measured below with a direct port of
> CoreGraphics' glyph pipeline (`FontSmoothing::On` / `ApplePipeline::SMOOTHED` by default on macOS
> and Mac browsers) and GPU-filled outline box coverage (`FontSmoothing::WindfoilChromium` by
> default elsewhere) in [`crates/rune-text-raster/src/raster/coretext_match.rs`](../crates/rune-text-raster/src/raster/coretext_match.rs),
> `raster/macos/`, and `outline/`, and retired vendored Parley (`#7854`) in favor of first-party
> `crates/rune-text`. See [`research/README.md`](README.md).

## Oracle and metrics

`crates/rune/examples/text_quality.rs` renders Inter Regular and system SF at 11, 12, 13, 15, and
24 pt at 1× and 2× (`#181818` on `#eeeeee` and its inverse) across prose, UI labels, digits,
ambiguous letters, ligatures, and a horizontal stem probe. It exports exact Parley glyph IDs,
quarter-pixel x positions, and pixel-snapped baselines so `scripts/coretext-quality.swift` can draw
the identical positioned glyphs into an sRGB CoreGraphics bitmap with font smoothing enabled,
isolating **rasterization and blend weight** from shaping or line breaking.

`scripts/text-quality.py` scores Gaussian SSIM (σ = 1.5) on ink-bounded row crops, relative ink
weight error, normalized ink MAE, and phase-sweep brightness variation (`demo/text/metrics.json`,
`demo/text/performance.json`).

## S5 calibration results vs uncalibrated baseline (Apple M5 Max)

Values are row-crop means across 11–24 pt (`before` = uncalibrated swash coverage; `after` =
centered outline dilation + polarity/scale-aware luminance curve):

| Font & mode | SSIM (before → after) | Mean abs weight error (before → after) | Display ink phase CV (before → after) |
|---|---|---|---|
| Inter dark, 1× | .9716 → .9807 | 7.46% → 6.46% | 0.714% → 0.207% |
| Inter dark, 2× | .9825 → .9855 | 11.93% → 6.32% | 0.466% → 0.142% |
| Inter light, 1× | .9586 → .9827 | 30.14% → 4.04% | 1.543% → 0.990% |
| Inter light, 2× | .9683 → .9908 | 22.84% → 3.46% | 0.434% → 0.271% |
| SF dark, 1× | .9496 → .9482 | 8.10% → 6.20% | 0.502% → 0.233% |
| SF dark, 2× | .9773 → .9794 | 12.42% → 7.13% | 0.222% → 0.132% |
| SF light, 1× | .9234 → .9501 | 30.69% → 2.68% | 2.155% → 1.652% |
| SF light, 2× | .9630 → .9867 | 23.87% → 2.80% | 1.209% → 0.752% |

## Takeaways carried into `rune-text`

- **Quarter-pixel x phases + whole-pixel baselines + analytic settle:** ordinary text uses exact
  texel loads (bilinear filtering is reserved for scaled flight snapshots), four subpixel x phases
  at rest/translation, and `rune-motion`'s exact analytic settle time so resting text allocates and
  writes zero atlas texels.
- **CoreGraphics parity required CoreGraphics' own pipeline:** five luminance buckets or uniform
  swash emboldening only approximate Apple's ppem-dependent subpixel quantization and luminance
  outline dilation, motivating the full `ApplePipeline` port in `crates/rune-text/src/raster/macos/`
  and GPU outline coverage in `crates/rune-text/src/outline/`.
