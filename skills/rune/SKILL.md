---
name: rune
description: Build, debug, and verify Rust UI apps with Rune (anomalyco/rune), or work inside the Rune repository. Use for Rune views, layout, motion, rune-kit components, rune-cli workflows, and headless PNG/tree/script verification.
---

# Rune

Rune is a pre-release, GPU-rendered Rust UI framework (`macOS`, `Windows`, `Linux`, `iOS`, `Android`, and `wasm32` web) with its own renderer, text, layout, and springs. Apps pin a `dev` git revision (`dev` is fast-forward-only) and need no `[patch.crates-io]` entries.

## Source-first trust order

`dev` moves quickly and prose docs can lag the code. Always verify API names, signatures, and behavior in this order:

1. **Rust source** (`crates/**`) — authoritative when anything disagrees.
2. **Compiled examples** (`examples/*`, `crates/rune-kit/examples/*.rs`) — list the directories directly so newly added examples are not missed.
3. **Generated API indexes** — [`docs/api-index.md`](../../docs/api-index.md) (`El`, `Cx`, `Tx`, `App`, `AppSpec`) and [`docs/kit-api-index.md`](../../docs/kit-api-index.md) (`rune-kit`).
4. **Prose docs** — orientation only; confirm names and signatures in source or a compiled example before writing code.

## Locate the pinned Rune source

When working inside an external app, inspect the exact revision the app builds against:

1. Current workspace (when working in `anomalyco/rune` itself) or a local path dependency in `Cargo.toml`.
2. Cargo's cached git checkout under `$CARGO_HOME/git/checkouts/rune-*` matching the `rev` in `Cargo.lock` (or `$CARGO_HOME/registry/src/*/rune-ui-*` for `crates.io` dev snapshots).
3. If no local checkout exists, ask before cloning or fetching from the network. Never commit local machine paths.

## Workflow

1. **Start from the closest compiled example:** begin with [`examples/hello`](../../examples/hello) for a minimal app, [`examples/kit-gallery`](../../examples/kit-gallery) for components, and browse [`examples/README.md`](../../examples/README.md) plus `examples/` and `crates/rune-kit/examples/`.
2. **Look up APIs before guessing:** search [`docs/api-index.md`](../../docs/api-index.md) or [`docs/kit-api-index.md`](../../docs/kit-api-index.md) with `rg`, then read the referenced `crates/...` definition.
3. **Keep pins aligned:** every Rune dependency in a downstream workspace must share the exact same git URL and `rev`. Use `rune --list` (from `crates/rune-cli`) for the current CLI subcommands, including `rune new`, `rune dev`, `rune check`, `rune doctor`, and `rune bundle`.
4. **Verify headlessly:** Rune apps run without a display server. Render PNGs, inspect the element and accessibility tree, and replay scripted input:
   - `--snap out.png [--settle] [--size 620x520] [--scale 2]`
   - `--tree tree.json [--settle]`
   - `--script steps.json`
   - For automated Rust tests, drive `Runtime` directly (see `crates/rune/src/` tests and [`crates/rune/README.md`](../../crates/rune/README.md)).

## Key invariants and pitfalls

- **Depend on `rune` (and `rune-kit` for components):** `rune` re-exports the foundation crates (`rune-core`, `rune-motion`, `rune-gpu`, `rune-image`, `rune-text`, `rune-edit`, `rune-spell`, `rune-media-surface`, `rune-media-av`).
- **Explicit state machines for modal behavior:** model phases (drags, hover delays, retries, overlays) with an `enum` state and `rune::machine` step function, scheduling timers with `Tx::wake_at` instead of boolean/timestamp clusters.
- **Launch and stay fast:** start slow work after the first frame in `App::on_ready`, land startup state with `Tx::instant`, read sizes with `Cx::layout_size` or `Cx::layout_with` instead of full rects, call `Tx::live_only` when only moving a live value, and build large lists with `El::virtual_rows`.
- **No file I/O in the frame loop:** keep reads, writes, and stats off the UI thread during frames, input, and animation.
- **Idle windows draw nothing:** stop requesting frames once motion or polling finishes.
- **Keep `AppSpec` and config structs compatible:** check the actual struct definition in source before constructing literals; several extensible configs use builders and `#[non_exhaustive]`.

## Repository map

- Core framework & headless runner: [`crates/rune/README.md`](../../crates/rune/README.md)
- Components: [`crates/rune-kit/README.md`](../../crates/rune-kit/README.md)
- CLI: [`crates/rune-cli/README.md`](../../crates/rune-cli/README.md)
- Architecture & contributor rules: [`ARCHITECTURE.md`](../../ARCHITECTURE.md), [`AGENTS.md`](../../AGENTS.md)
- Migration & platform guides: [`REACT.md`](../../REACT.md), [`ELECTRON.md`](../../ELECTRON.md), [`WEB.md`](../../WEB.md), [`ANDROID.md`](../../ANDROID.md), [`IOS.md`](../../IOS.md)
