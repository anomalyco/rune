# 32. Layout and text engines: verdicts and spike measurements

> **Status: Superseded on `dev` (historical spike record).** While this note originally concluded to
> keep Taffy (`rune-taffy`) and Parley, Rune has since replaced both with first-party
> `crates/rune-layout` (`#8272`, deleting `rune-taffy`) and first-party `crates/rune-text` (`#7854`,
> retiring vendored Parley and Fontique). Per-paragraph incremental layout from Spike Q1 landed in
> `crates/rune-text/src/paragraphs/`. See [`research/README.md`](README.md) and
> [`ARCHITECTURE.md`](../ARCHITECTURE.md).

Follows [`31-layout-text-cost.md`](31-layout-text-cost.md); subsequent runtime wins are recorded in
[`37-what-to-own-next.md`](37-what-to-own-next.md) and
[`38-view-rerun-and-commit-cost.md`](38-view-rerun-and-commit-cost.md).

## Verdicts

1. **Keep Taffy, own compact style storage (`crates/rune-taffy`):** Taffy's solver itself takes
   **0.058 ms** on a 5,283-node settings commit (`stack`) and **0.71 ms** on a full 50 KB Markdown
   width-resize cache miss (`md-resize`). Earlier Taffy sample share came from cloning and
   comparing large `taffy::Style` structs during flatten, solved by `rune-taffy::CompactStyle` and
   dense `LayoutStore` slot tables rather than replacing the flexbox/grid solver.
2. **Keep Parley, cache per shape and per paragraph:** outside cold shaping, Parley is 0.4–20% of
   frame CPU; where typing in a single 50 KB `TextEdit` spent 15.5 ms, 83% sat inside HarfRust
   OpenType shaping of the unchanged paragraphs. Re-breaking cached runs on width changes
   ([`28-resize-rewrap.md`](28-resize-rewrap.md)) and `memo` / `Markdown::render` subtree caching
   eliminated redundant shaping on resizes and commits.

## Spike Q1: stacking per-`\n` `parley::Layout` slices (`research/engine-spike/paragraph_stack.rs`)

Tested across 384 runs (all `rewrap_tests` cases + RTL/Arabic + pills + block indents, 1× and 2×,
four widths):

| Stacking rule | Bit-exact runs (≤ 1e-3 px) |
|---|---:|
| Independent paragraph layouts, tops summed | 264 / 384 |
| + whole-text base bidi direction passed to every paragraph | 318 / 384 |
| + line tops rounded from running unrounded total, unbounded width aligned to widest paragraph | **384 / 384** |

Typing 1 character mid-note in a 50 KB (695-paragraph) note at 2× (480 keystrokes):

| Mode | CPU median | CPU p95 | Live Parley heap |
|---|---:|---:|---:|
| Single whole-note layout | 15.2 ms | 16.7 ms | 5.39 MB |
| Incremental per-paragraph layout | **0.10 ms** | **0.14 ms** | **4.03 MB** (charge stale cache by layout heap) |

## Spike Q2: custom `parley_engine` word-shape cache vs Parley paragraph shaping

Measured on the first ~50 KB of three real files (20 cold rounds each, 2×, 1392 px):

| Input | Tokens | Distinct | Hit rate | Parley | Word cache + `Analyzer` | Speedup |
|---|---:|---:|---:|---:|---:|---:|
| `PLAN.md` | 7,480 | 3,136 | 58.1% | 14.36 ms | 9.21 ms | **1.56×** |
| `CHANGELOG.md` | 7,231 | 2,980 | 58.8% | 14.20 ms | 9.73 ms | **1.46×** |
| `runtime.rs` | 6,252 | 2,661 | 57.4% | 6.30 ms | 4.02 ms | **1.57×** |

**Verdict: reject custom word-cache line breaking.** Real prose and code repeat only ~58% of words
within 50 KB (1.46–1.57× cold gain, below the 2× bar once `Analyzer` bidi/break analysis is
included, while losing cross-space kerning and UAX #14 parity).
