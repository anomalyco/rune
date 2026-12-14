# `shelf-bench`

Reproducible 7,300-item virtualized image shelf sample app and GPU benchmark probe built on Rune.

All 7,300 catalog items and 128 varied-aspect RGBA artwork tiles are generated procedurally in memory via `rune::Pixels` with zero network or disk asset dependencies.

## Interactive launch

```bash
# Default masonry mode (variable-height multi-column virtualized shelf)
cargo run --profile perf -p shelf-bench

# Uniform card grid mode
cargo run --profile perf -p shelf-bench -- --mode uniform
```

Interactive controls:
- **Mode toggle (`Masonry` / `Uniform`)** in the header (or press `1` / `2` when the search field is not focused)
- **Live search filter** and **tag chips** across all 7,300 cards
- **Top** button (or `Home`) to glide back to the top of the shelf
- Click any card to inspect its selection state (`Escape` clears selection or filters)

## Reproducible benchmark probes

All probes run directly on the GPU (`CpuFirst::Off`) with `procwatch::alloc::Counting` installed as the global allocator, retry transient discarded presentations, validate required presented sample counts (exiting non-zero with a diagnostic on `stderr` if incomplete), and emit a single snake_case JSON line to `stdout` before exiting cleanly. Combine any probe with `--mode masonry` (default) or `--mode uniform`.

`footprint_bytes` and `footprint_mb` report OS physical footprint (`procwatch::memory_usage().footprint`, e.g. `ri_phys_footprint` on macOS) and emit `null` on platforms where only resident memory (`rss_bytes` / `rss_mb`) is exposed.

### First presented GPU frame (`--first-pixels`)

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --first-pixels
cargo run --profile perf -p shelf-bench -- --mode uniform --first-pixels
```

Output:
```json
{"mode":"masonry","first_pixels_ms":120.450,"rss_mb":94.125,"footprint_mb":62.500,"heap_live_bytes":41234560,"rss_bytes":98697216,"footprint_bytes":65536000}
```

### Idle memory after first frame (`--idle-ram [secs]`)

Waits `<secs>` seconds (defaults to `3` when omitted) truly idle after the first presented GPU frame before sampling memory:

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --idle-ram
cargo run --profile perf -p shelf-bench -- --mode uniform --idle-ram 5
```

Output:
```json
{"mode":"masonry","footprint_mb":62.500,"rss_mb":94.125,"idle_secs":3.000,"heap_live_bytes":41234560,"rss_bytes":98697216,"footprint_bytes":65536000}
```

### Multi-phase scripted scroll benchmark (`--scroll-bench`)

Advances strictly per presented GPU frame across three deterministic phases (67,920 pt total measured scroll travel, ~94 viewports at 1280×820, peak offset 35,520 pt):
- **Warmup:** 20 presented frames (`0 -> 1,200 pt`, `+60 pt/frame`, excluded from metrics)
- **Continuous hot scroll:** 70 frames downward (`1,200 -> 26,400 pt`, `+360 pt/frame`, 35 viewports) followed by 70 frames upward (`26,400 -> 9,600 pt`, `-240 pt/frame`, ~23.3 viewports) — 140 hot frames
- **Stepped bursts with quiet holds:** 12 bursts × (3 stepped hot scroll frames at `+720 pt/frame` advancing `9,600 -> 35,520 pt` + 7 stationary presented GPU frames) — 36 hot frames and 84 quiet frames (176 hot + 84 quiet samples total)

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --scroll-bench
cargo run --profile perf -p shelf-bench -- --mode uniform --scroll-bench
```

Output:
```json
{"mode":"masonry","p50_ms":0.420,"hot_p50_us":420.15,"quiet_p50_us":180.40,"p99_us":980.25,"allocs_per_frame":12.50,"alloc_bytes_per_frame":1024.00,"heap_live_bytes":41234560,"hot_samples":176,"quiet_samples":84}
```

### Static repaint benchmark (`--static-repaint`)

Warms up 8 presented frames, then drives 120 presented GPU static repaint frames without mutating view state:

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --static-repaint
cargo run --profile perf -p shelf-bench -- --mode uniform --static-repaint
```

Output:
```json
{"mode":"masonry","p50_ms":0.210,"p50_us":210.30,"p95_us":340.80,"allocs_per_frame":4.00,"alloc_bytes_per_frame":256.00,"samples":120}
```