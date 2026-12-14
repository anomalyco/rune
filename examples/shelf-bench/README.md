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

All probes run with `procwatch::alloc::Counting` installed as the global allocator and print a single JSON line to `stdout` before exiting cleanly. Combine any probe with `--mode masonry` (default) or `--mode uniform`.

### First presented GPU frame (`--first-pixels`)

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --first-pixels
cargo run --profile perf -p shelf-bench -- --mode uniform --first-pixels
```

Output:
```json
{"mode":"masonry","firstPixelsMs":120.450,"heapLiveBytes":41234560,"rssBytes":98765432}
```

### Idle memory after first frame (`--idle-ram <secs>`)

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --idle-ram 5
cargo run --profile perf -p shelf-bench -- --mode uniform --idle-ram 5
```

Output:
```json
{"mode":"masonry","idleSecs":5.000,"heapLiveBytes":41234560,"rssBytes":98765432}
```

### Multi-phase scripted scroll benchmark (`--scroll-bench`)

Drives warmup, continuous hot scrolling down and back up across the 7,300-item shelf, and 12 stepped scroll bursts interleaved with quiet hold frames:

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --scroll-bench
cargo run --profile perf -p shelf-bench -- --mode uniform --scroll-bench
```

Output:
```json
{"mode":"masonry","hotP50Us":420.15,"quietP50Us":38.40,"p99Us":980.25,"allocsPerFrame":12.50,"allocBytesPerFrame":1024.00,"heapLiveBytes":41234560}
```

### Static repaint benchmark (`--static-repaint`)

Drives 120 presented static repaint frames without mutating view state:

```bash
cargo run --profile perf -p shelf-bench -- --mode masonry --static-repaint
cargo run --profile perf -p shelf-bench -- --mode uniform --static-repaint
```

Output:
```json
{"mode":"masonry","p50Us":210.30,"p95Us":340.80,"allocsPerFrame":4.00,"allocBytesPerFrame":256.00}
```