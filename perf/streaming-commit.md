# Streaming commit allocations

`streaming_commit_bench` drives a headless `Runtime` with 3,000 keyed timeline rows,
25 mounted rows, a memo per row, and a cached `region_with` sidebar. The final row's
text and progress width change on every frame. Two simulated clock rates, 60 and
120 Hz, run both with borrowed key comparison and `virtual_rows_version`.

```sh
cargo build --profile perf -p rune --example streaming_commit_bench --features frame-profile
target/perf/examples/streaming_commit_bench --check
python3 scripts/bench-streaming-commit.py --before ./before --after ./after --runs 7
```

Copy the perf binary after building each revision, with this same harness and
profiling instrumentation in both. The runner discards one warm-up per binary,
alternates order in seven pairs, records machine load and every result, and reports
medians and ranges. Each scenario warms 60 frames and measures 480 frames. Time
advances deterministically; the process does not sleep to pace frames.

`commit_us` includes view, layout, and apply. These nested phase timings **must not
be added** to commit. Paint runs between commits but is excluded from the commit
timer and allocation counters. GPU upload, presentation, and platform accessibility
delivery are not measured. This microbenchmark is not an application frame trace.

## Profile and experiments

Baseline phase allocation counts were view 77, layout 47 (including text's 23),
apply 26, and commit 169. Commit requested about 68 KB, with 53 KB inside layout.
Temporary allocation-stack capture attributed the large allocations to Taffy's
`generate_anonymous_flex_items` buffer growth and the mounted `Vec<El>`.

The virtual list already compares borrowed keys without materializing a full key
vector when the order is unchanged; a stable version avoids that comparison too.
Apply already retains scratch buffers, and cached memo/region spans already skip
flattening and property synchronization. A new arena or chunked-key API would not
address the measured allocations in this workload.

Kept two small changes:

1. Preserve a built row's key allocation when it already equals its source key:
   **169 → 144 allocations/commit**.
2. Retain the mounted-key set and insert only newly mounted keys:
   **144 → 118 allocations/commit**, with **zero allocations in apply**.
   Membership still compares keys after reorders, replacements, and sticky-header
   changes; oversized storage shrinks when the window contracts.

The `--check` budget catches both removed allocation sources. The unit differential
test compares retained membership with freshly collected sets across 300 reorders,
replacements and window/header changes, and requires zero allocations on a repeated
window. A second test checks storage release after a large window contracts.

## Paired measurements

On an Apple Silicon Mac, perf profile, one warm-up plus seven alternating pairs.
The confirmation batch still had competing load (one-minute load about 23–25).
These are medians of each run's per-commit p50/p95; allocations and requested bytes
are per-commit means. All runs, including outliers, participate.

| Keys / clock | Commit p50 µs, before → after | Commit p95 µs, before → after | Allocations, before → after | Bytes, before → after |
|---|---:|---:|---:|---:|
| Borrowed / 60 Hz | 91.167 → 87.125 | 166.875 → 163.042 | 169 → 118 | 67,992.1 → 66,584.1 |
| Borrowed / 120 Hz | 90.708 → 87.833 | 168.375 → 159.666 | 169 → 118 | 67,992.1 → 66,593.2 |
| Versioned / 60 Hz | 77.959 → 73.542 | 147.208 → 138.084 | 169 → 118 | 67,992.1 → 66,584.1 |
| Versioned / 120 Hz | 77.708 → 73.875 | 147.791 → 136.292 | 169 → 118 | 67,992.1 → 66,593.2 |

The verified result is **30.2% fewer allocations**, about **2.1% fewer requested
bytes**, and modest timing improvements (3.2–5.7% at p50).
For versioned 120 Hz, the median of run-mean commit CPU times fell from 83.944 to
79.721 µs; this includes view work. Versioned 120 Hz run-p50 ranges were 76.792–83.750 µs before and
73.250–74.875 µs after. Other scenarios had wider scheduling outliers.

An earlier seven-pair batch ran under competing load (one-minute load ~27) and
could not establish a timing improvement. It is retained as a noisy experiment,
not silently discarded:

| Keys / clock | Commit p50 µs, before → after | Commit p95 µs, before → after |
|---|---:|---:|
| Borrowed / 60 Hz | 179.625 → 185.917 | 370.709 → 381.000 |
| Borrowed / 120 Hz | 230.917 → 172.041 | 357.291 → 319.709 |
| Versioned / 60 Hz | 148.667 → 95.083 | 301.500 → 302.167 |
| Versioned / 120 Hz | 127.542 → 120.209 | 261.958 → 296.417 |

Both batches measured the same 169 → 118 allocation reduction. Timing alone is
not the acceptance criterion; the exact-count regression guard is.

The next large byte-reduction target is Taffy's temporary flex-layout buffers,
which need their own profile and differential layout coverage. The retained
commit scratch was not a significant allocation source here.
