# `kit-bench`

Standalone headless `--profile perf` benchmark package for `rune-kit-core` workloads (`markdown_large_bench` and `scroll_bench`).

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
```

Headless measurements omit GPU upload and swap-chain presentation.

## Build cache note

Because `kit-bench` disables `rune`'s default features, Cargo assigns it a separate build fingerprint from full `rune/default` builds sharing the same `target/perf` directory. Its explicit `rune` features are aligned with `examples/perf-bench` so the two packages differ only by `text-edit` (in `perf-bench`) and `icons` (pulled in by `rune-kit-core` in `kit-bench`). Both omit `layer-effects` (unused under the default `RUNE_SPATIAL_NODES=1` path; pass `--features rune/layer-effects` when profiling `RUNE_SPATIAL_NODES=0` auto-pose).
