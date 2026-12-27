# 08. Standalone Rust hot-patching with Subsecond

> **Status: Shipped.** Spike S1 from [`PLAN.md`](../PLAN.md). Production integration now lives in
> [`crates/rune-devtools/src/hot.rs`](../crates/rune-devtools/src/hot.rs) (re-exported via
> [`crates/rune/src/hot.rs`](../crates/rune/src/hot.rs)) behind the opt-in `hot` feature, driven by
> `rune dev` (`crates/rune-cli`) and `scripts/rune-dev`. See [`research/README.md`](README.md).

## Summary

- **Standalone Rust hot-patching works without a Dioxus UI.** `dioxus_devtools::connect_subsecond()`
  plus `subsecond::HotFn::current(f).call(args)` hot-patched a plain Rust loop on an Apple M2 Max
  worker across ten successive edits while preserving PID, heap allocations, and `main`-owned state.
- **Latency:** save → first new output measured **989 ms median / 1,150 ms p95** (712–1,150 ms
  range; save → patch-applied **826 ms median**, `dx` compile/patch **687 ms median**), compared
  with **1.85 s** for an incremental `cargo build` and **71.3 s** artifact-cold.
- **Dispatch & state traps closed by `hot.rs`:**
  - Single-reference closure capture (`subsecond::call(|| render(&state))`) silently ran old code in
    Subsecond 0.7.10 because pointer-sized closures took `call_as_ptr` jump-table lookup; explicit
    `HotFn::current` function-pointer boundaries avoid this.
  - Cached `Box<dyn Trait>` objects keep old vtables, tip-crate statics and thread-locals reset on
    patch, and struct layout or signature edits are not rejected by Subsecond itself. Rune's edit
    guard restricts live patches to function bodies and restarts on struct, signature, import,
    constant, trait-impl, or `setup` changes.
- **Platform scope:** Subsecond 0.7.10 excludes physical iOS devices due to code-signing rules, so
  desktop uses `hot` while physical iOS devices remain slated for split-process dev mode (`PLAN.md` §5).

## Latency samples (10 body edits, background-priority M2 Max worker)

| Metric | Median | p95 (max of 10) | Range |
|---|---:|---:|---:|
| `dx` CLI reported compile + link | 686.5 ms | 962.0 ms | 523–962 ms |
| Save → patch callback applied | 825.8 ms | 1,099.7 ms | 663–1,100 ms |
| Save → first patched output | 989.0 ms | 1,150.1 ms | 712–1,150 ms |

## Compatibility matrix

| Edit | Result |
|---|---|
| Free/inherent function body, closure body, existing generic monomorphization | Patches cleanly; `main`-owned state preserved |
| Cached `Box<dyn Trait>` in state | Keeps old vtable; event handlers must rebuild across patches |
| Changing `HotFn` boundary signature or adding `AppState` fields | Unsafe / ignored by jump table; guarded as **restart-needed** |
| Tip-crate `AtomicU64` static or `thread_local!` | Resets to initializer on patch; keep persistent state in `AppSpec::init` |
