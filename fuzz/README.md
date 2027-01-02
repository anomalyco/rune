# Fuzzing

Standalone, workspace-excluded `libFuzzer` harnesses for Rune's image, font, SVG, and Markdown
parsers. Keeping `fuzz/` in the root `Cargo.toml`'s `exclude` list keeps `libfuzzer-sys` out of
the main workspace `Cargo.lock` and PR builds.

`.github/workflows/fuzz.yml` runs these targets nightly on `ubuntu-latest` (and on manual
`workflow_dispatch`) with a cached corpus and uploads crash inputs as workflow artifacts on failure.

## Targets

| Target | Crate | Notes |
| --- | --- | --- |
| `jpeg` | `rune-jpeg` | Header, RGBA8 (triangle/nearest), scaled IDCT, raw |
| `webp` | `rune-webp` | Header, RGBA8/premul/RGB8, up to 4 animated frames |
| `png` | `rune-codecs` | PNG header/info/RGBA8/premul/RGB8/raw, up to 4 APNG frames |
| `gif` | `rune-codecs` | GIF header/first frame, up to 4 animated frames |
| `exr` | `rune-exr` | Header, RGBA f32/f16, display f32 |
| `avif_parse` | `rune-avif-parse` | Still AVIF and animated `avis` ISOBMFF containers |
| `font` | `rune-font` | SFNT/TTC tables, `cmap`, `name`, outlines, hinting, bitmaps, shaping |
| `svg` | `rune-svg` | SVG/SVGZ compile, preflight, static & animated raster, icon plan |
| `markdown` | `rune-markdown` | Block/inline parsing, option bitmasks, UTF-8 offset invariants |
| `image_heif_avif` | `rune-image` | `native-image` feature; HEIF/AVIF probe and decode under ASan |

## Running locally

With `cargo-fuzz` and the repo's pinned toolchain (`RUSTC_BOOTSTRAP=1` enables sanitizer flags):

```sh
RUSTC_BOOTSTRAP=1 cargo fuzz run --sanitizer none jpeg -- -max_total_time=60
RUSTC_BOOTSTRAP=1 cargo fuzz run --features native-image image_heif_avif -- -max_total_time=60
```

To reproduce a crash artifact downloaded from CI:

```sh
RUSTC_BOOTSTRAP=1 cargo fuzz run --sanitizer none <target> path/to/crash-file
```
