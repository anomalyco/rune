# `kit-bench`

Standalone headless `--profile perf` benchmark package for `rune-kit-core` workloads (`markdown_large_bench`, `scroll_bench`, `markdown_resize`, and `layout_text_cost`).

Keeping these benchmarks in their own workspace member (rather than `[[example]]` targets of `crates/rune-kit`) avoids Cargo's `[dev-dependencies]` unification, which would otherwise pull `rune/default`, `rune-svg/svg`, `rune-theme-opencode`, `rune-codecs`, and `rune-kit/studio` widgets into every `-O3` benchmark build. It depends directly on `rune-kit-core` with `markdown` and `syntax` and enables the lean `rune` feature set needed for identical shaping, `PaintKeep`, text-selection, and virtual-list behavior.

## Build and run

```sh
# Build markdown_large_bench with the non-incremental perf profile (debug builds are refused at runtime)
cargo build --profile perf -p kit-bench
target/perf/markdown_large_bench [--case large|chat|all] [--json]

# Build and run scroll_bench (requires `frame-profile` for phase and thread CPU clocks; also enables `RUNE_FRAME_LOG` on markdown_large_bench)
cargo build --profile perf -p kit-bench --bin scroll_bench --features frame-profile
target/perf/scroll_bench --workload list|markdown|sticky|growth|prose|card [--frames 480] [--fps 120]

# Or drive scroll_bench with the paired runner (save baseline binaries under saved/target/perf/)
python3 scripts/bench-ui.py --frame-cpu --scroll --out target/scroll --runs 9

# Build and run markdown_resize (requires `frame-profile`)
cargo build --profile perf -p kit-bench --bin markdown_resize --features frame-profile
target/perf/markdown_resize [--sizes 5,50] [--only resize] [--step 1] [--memo]

# Build and run layout_text_cost (requires `frame-profile` and opt-in `text-edit`; omit CARGO_PROFILE_PERF_DEBUG for timing only)
CARGO_PROFILE_PERF_DEBUG=limited cargo build --profile perf -p kit-bench --bin layout_text_cost --features frame-profile,text-edit
target/perf/layout_text_cost [--case stack,list] [--kb 50] [--mode time|sample|heap] [--out FILE] [--repeat N]
```

Headless measurements omit GPU upload and swap-chain presentation.

## Build cache note

Because `kit-bench` disables `rune`'s default features, Cargo assigns it a separate build fingerprint from full `rune/default` builds sharing the same `target/perf` directory. Its explicit `rune` features are aligned with `examples/perf-bench` so the two packages differ only by `text-edit` (always enabled in `perf-bench`; opt-in via `--features text-edit` for `layout_text_cost` in `kit-bench`) and `icons` (pulled in by `rune-kit-core` in `kit-bench`). Both omit `layer-effects` (unused under the default `RUNE_SPATIAL_NODES=1` path; pass `--features rune/layer-effects` when profiling `RUNE_SPATIAL_NODES=0` auto-pose).
