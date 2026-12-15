# `perf-bench`

Deterministic, headless Rust benchmark suite for Rune (`examples/perf-bench`) paired with the cross-platform runner `scripts/bench-suite.py`.

Every benchmark runs on a windowless `rune::Runtime` (or directly against `rune::text::TextSystem`) with `procwatch::alloc::Counting` installed as the global allocator. Each workload records warmup iterations, measured median and p95 wall time, exact per-operation allocation counts and allocated bytes (`procwatch::alloc::thread_traffic()`), and steady-state live heap bytes (`procwatch::alloc::live_bytes()`). Build revision (`binaryRev`) and Cargo profile (`binaryProfile`) are baked in at compile time by `build.rs`.

## Benchmarks

| Name | Category | Workload |
| --- | --- | --- |
| `static_repaint` | `frame` | Full window paint traversal and draw-list emission over an unchanged 48-card UI tree |
| `rebuild_50k_virt` | `list` | 50,000-row virtualized list (`El::virtual_rows`) rebuild on state tick |
| `rebuild_50k_eager` | `list` | 50,000-row eager list (`El::children`) rebuild on state tick |
| `dynamic_list_churn_virt` | `list` | 10,000-row virtualized list with per-frame insert, delete, reorder, and item mutation |
| `grid_13k_virt` | `grid` | 13,000-cell (260 × 50) virtualized 2D grid (`El::virtual_grid`) rebuild |
| `grid_13k_eager` | `grid` | 13,000-cell (260 × 50) eager 2D grid rebuild |
| `resize_10k_virt` | `resize` | 10,000-row virtualized list under live viewport width oscillation (`960 px ↔ 1280 px`) |
| `resize_10k_eager` | `resize` | 10,000-row eager list under live viewport width oscillation (`960 px ↔ 1280 px`) |
| `editor_typing` | `editor` | Multi-paragraph `TextEdit` / `text_input` single-character insert + backspace cycle per frame |
| `micro_point_hit` | `micro` | Interactive pointer hit-testing (`Runtime::element_at_with(..., Pick::new().interactive(true))`) on a 240-row tree |
| `micro_point_hit_all` | `micro` | Full-tree point picking including passive layers (`Runtime::element_at`) on a 240-row tree |
| `micro_warm_shape` | `micro` | Cached `TextSystem::layout_rich` lookup |
| `micro_cold_wrap` | `micro` | Uncached paragraph shaping and line wrapping (verified against `TextSystem::shaped`) |
| `micro_rewrap` | `micro` | Strictly uncached width-change line rebreaking on a shaped paragraph (verified against `TextSystem::rebroken`) |
| `micro_caret_move` | `micro` | Vertical caret navigation (`rune::text::move_line`) across wrapped lines |

## Quick Start

Always build with `--profile perf` (non-incremental `-O3`) so timings are comparable across revisions. `--runs <N>` (default `11`) applies uniformly to every benchmark.

### Run directly

```bash
# Build once with the non-incremental perf profile
cargo build --profile perf -p perf-bench

# Run the full suite and save a baseline JSON scorecard
target/perf/perf-bench --runs 11 --out target/bench-baseline.json

# Filter to a subset of benchmarks
target/perf/perf-bench --filter grid_13k --runs 11

# Emit JSON to stdout (schema: rune.bench.v1)
target/perf/perf-bench --filter micro_ --json
```

### Compare before and after

```bash
# 1. On the baseline commit:
cargo build --profile perf -p perf-bench
target/perf/perf-bench --runs 11 --out /tmp/rune-baseline.json

# 2. On your candidate commit:
cargo build --profile perf -p perf-bench
target/perf/perf-bench --runs 11 --out /tmp/rune-candidate.json --compare /tmp/rune-baseline.json
```

### Unified cross-platform runner (`scripts/bench-suite.py`)

`scripts/bench-suite.py` requires Python 3.10+ (standard library only), enforces `--profile perf` binaries via `scripts/perf_binary.py`, and runs on macOS, Linux, and Windows:

```bash
# Build and run perf-bench, emitting a unified JSON scorecard and Markdown summary
python3 scripts/bench-suite.py --runs 11 --out target/suite-baseline.json

# Reuse a prebuilt perf binary and compare against a previous scorecard
python3 scripts/bench-suite.py \
  --binary target/perf/perf-bench \
  --runs 11 \
  --out target/suite-candidate.json \
  --compare target/suite-baseline.json

# Optionally include examples/shelf-bench probes (when present) and build / cargo metadata metrics
python3 scripts/bench-suite.py --with-shelf --build-metrics --out target/suite-full.json
```