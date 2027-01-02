# rune-cli

First-class cross-platform CLI (`rune`) for creating, checking, and running Rune applications without repository scripts, Bash, or Python.

## Install

```sh
cargo install --git https://github.com/anomalyco/rune --rev <dev-rev> rune-cli
```

Or from a local Rune checkout:

```sh
cargo install --path crates/rune-cli
```

## Commands

- `rune new <name>` — scaffolds a working Rune app with a pinned upstream `rune` revision (resolving `dev` from upstream rather than pinning unpushed local or fork-only commits), matching `[patch.crates-io]` entries, `[features] hot = ["rune/hot"]`, `[profile.rune-hot]`, `rune.toml`, a live-patchable `src/view.rs`, a headless spring test, and best-effort `Cargo.lock` generation (skip with `--no-lockfile`). Pass `--path <rune-dir>` to target a local Rune checkout, or `--rev <sha>` / `--git <url>` to customize the pin. Pass `--android` to scaffold one shared desktop + Android project (`src/app.rs`, `src/lib.rs` with `rune::android_main!`, `cdylib` + `rlib`, safe-area/keyboard padding in `src/view.rs`, and `AndroidManifest.xml`).
- `rune dev` — runs your app in development mode:
  - On macOS and Linux with Dioxus CLI `0.7.10` (`dx`) installed and `[features] hot` present, runs guarded live function-body hot patching (with the AST contract guard embedded directly in `rune`, so no external guard binary or Python/Bash script is needed) and automatically rebuilds and relaunches on structural/state edits. `dx`'s interactive TUI (build progress list and keyboard shortcuts) is enabled automatically when attached to a TTY and can be overridden with `--interactive[=<bool>]`, `--no-interactive`, or `[dev] interactive`.
  - When `dx` `0.7.10` is not installed — or by default on Windows, where stock upstream `dx` `0.7.10` has known patching bugs — automatically falls back to a native watch-and-restart `cargo run` loop. Pass `--mode hot` to require `dx` hot patching or `--mode restart` to always use watch-and-restart. Set `RUNE_DX=/path/to/dx` (or `RUNE_DX_UNPINNED=1`) to use a patched or newer Dioxus CLI build without hitting the exact `0.7.10` version pin. Hot-patch builds default `CARGO_TARGET_DIR` to the workspace's own `target/` directory (overridable via `--target-dir` or `RUNE_DEV_TARGET_DIR`).
- `rune check` — verifies Rune git URL, revision, `[patch.crates-io]` list, and `Cargo.lock` alignment (plus optional `--wasm-bindgen-cli`), then runs `cargo check` (or `--pins-only`). Pass `--a11y [--base <rev>]` to scan Rust view sources for accessibility issues (`unnamed-control`, `focus-role-mismatch`, `unnamed-image`, and literal `label-in-name-mismatch`) without building; suppress intentional sites with `// rune-a11y-allow(<rule>): <reason>`. When `.rune-pin.json` sits beside the workspace manifest and `--rune-manifest` is omitted, the required patch list and expected rev come from that file, so CI checks need no network and do not depend on the CLI's own Rune revision.
- `rune pins sync` — aligns every workspace member's `anomalyco/rune` git dependency, Rune git entries in any `[patch.*]` table, and the root `[patch.crates-io]` table on one 40-character commit and the canonical `https://github.com/anomalyco/rune` URL (an `ssh://` or `git@` spelling becomes `https://`), removes Rune patches the new rev no longer needs, preserves app-owned patches, writes `.rune-pin.json`, and refreshes `Cargo.lock` with `cargo metadata` (skip with `--no-lock`, preview with `--dry-run`). Members come from `cargo metadata --no-deps`, so glob members, `exclude`, and unlisted path-dependency members count; it fails when nothing pins `anomalyco/rune` by git (pin a mirror or path dependency by hand). The target rev comes from `--rev`, `--from-peer <peer-workspace>`, the `--rune-manifest` checkout (its `HEAD`, or the newest upstream `dev` commit beneath unpushed work), or upstream `dev`; required patches come from `--rune-manifest` read at that rev when given, otherwise from the Rune root `Cargo.toml` at that rev via a shallow, blob-filtered fetch. `--peer-rev` also moves a peer repository's own git rev (only when asked).
- `rune pins check` — alias for `rune check --pins-only`.
- `rune doctor` — inspects `rustc`, `cargo`, platform prerequisites (Windows GNU `dlltool`, Linux runtime `libxkbcommon.so.0`/`libwayland-client.so.0` via `dlopen`), `dx` `0.7.10` status, and the current project's config and pins.
- `rune preview` — builds or verifies an offline, static-first, content-addressed story preview bundle (`--story`, `--head`, `--baseline`, `--interactive`, `--verify`, `--json`).
- `rune capture` — inspects, diffs, views, or saves privacy-safe observed `.runecap` diagnostic bundles (`inspect`, `diff`, `save`, `view`).
- `rune replay` — validates a declared fixture replay plan and pinpoints per-step semantic divergence (`--actual-revisions`, `--validate-only`, `--json`).
- `rune inspect` — queries, controls, captures, or bridges stdio MCP over a live `--inspect-socket` (`mcp`, `hello`, `windows`, `tree`, `tree-diff`, `a11y-audit`, `action`, `input`, `snap`, `capture-save`, `wait`, `clock`, `call`).
- `rune android build` / `rune android run` — cross-platform Android APK packager and device runner for Windows, macOS, and Linux (no Bash, Python, or `zip` binary required). Reads defaults from `[package.metadata.rune.android]` and `rune.toml` `[android]`, resolves Rune's Kotlin host (`dev.rune.*`) from the app's pinned `rune` dependency via `cargo metadata` (overridable with `--rune-kotlin-dir`), compiles optional `res/` via `aapt2 compile --dir` and custom Kotlin/Java sources, packages optional Gradle-style extra native `.so` directories via repeatable `--jni-libs <dir>` / `jni_libs = [...]` (`<dir>/<abi>/*.so`) and optional local `.jar`/`.aar` libraries via repeatable `--library <file>` / `libraries = [...]` (classpath and `d8`/R8 JARs, `res/` overlays with `--extra-packages` `R.java`, `assets/`, `jni/<abi>/*.so`, `proguard.txt`, and `AndroidManifest.xml` merging; no Maven/Gradle transitive resolution), verifies `.so` exports and `DT_NEEDED` symbols natively in Rust (resolving packaged `jniLibs` alongside NDK sysroot libraries and invoking sibling `clang.exe` directly on Windows NDK `.cmd`/`.bat` wrappers with sysroot fallback), strips the staged `.so` copy via NDK `llvm-strip` while keeping the unstripped `target/` `.so` for host symbolication (`--strip <none|debuginfo|symbols>` / `strip`: default `debuginfo` runs `--strip-debug`, `symbols` runs `--strip-all` to also strip `.symtab`/`.strtab` while keeping dynamic/unwind/build-id sections, and `none` or `--keep-debug-symbols` / `keep_debug_symbols` keeps symbols, independent of `--compact`, emitting a `[profile.dev]` hint when an unstripped `.so` exceeds 250 MiB), packs multiple ABIs into one universal APK by default (or per-ABI outputs with `--split-per-abi`), aligns with `zipalign -P 16 4`, and signs with deterministic debug or release credentials. Uncompressed 16 KiB-aligned `.so` + `d8` remains the default (including under `--release`) so Android can `mmap` native libraries directly from the APK with lower installed storage; opt into smaller download artifacts with `--compress-native-libs` (`compress_native_libs`, level-9 deflate for `.so` and `classes*.dex`, staging `android:extractNativeLibs="true"` if omitted and failing if explicitly `"false"`—smaller APK download at the cost of install-time extraction), `--minify` (`minify`, R8 from `build-tools/lib/d8.jar` with `aapt2 link --proguard`, shipped `crates/rune/android/proguard-rules.pro`, and repeatable `--proguard-rules <file>` / `proguard_rules`, falling back to `d8` with a warning if R8/`java` is unavailable), or `--compact` (`compact`) to enable both.

- `rune bundle` — builds deterministic, signed, installable desktop app packages for macOS (`.app`, `.app.zip`, `.dmg`), Windows (portable dir, `.zip`, `.msix`), and Linux (FHS dir, `.tar.gz`, pure-Rust `.deb`, `.AppImage`), emitting `<stem>.bundle.json` SHA-256 and BLAKE3 receipts. Reads defaults from `[package.metadata.rune.bundle]` and `rune.toml` `[bundle]` (rejecting secret keys in TOML, plus `[bundle.linux]` `icons` for multi-size hicolor PNG/SVG icons and `files = ["<src>:<dst>", ...]` for installing regular files at explicit FHS paths outside `usr/share/<package>/` in `linux-dir`, `tar-gz`, and `deb` — such as udev rules, AppStream metadata, or systemd user units, stripping an optional leading `/`, normalizing modes to `0644`/`0755`, and rejecting `..`, NUL/control characters, `DEBIAN/`, duplicates, and collisions; AppImage warns and stages them inside the AppDir only because AppImages cannot install system-wide `/etc` or `/usr/lib/udev` files at runtime — and `[bundle.deb]` `depends`/`recommends` for Debian `control` metadata), supports `--bin-path`, `--scheme`, `--file-type`, `--resource`, `--usage`/`--mic`/`--camera`, `--dry-run`, and `--json`, and invokes native signing/notarization tools (`codesign` with hardened runtime + timestamp for explicit identities, `xcrun notarytool` + `stapler`, `hdiutil`, `makeappx`, `signtool`, `appimagetool`) from environment credentials.
- `rune split` — splits a `--emit-relocs` WebAssembly module into main, shared, and content-hashed feature or profile-guided `cold-N` chunks (`--out-dir`, `--instrument`, `--profile`, `--keep`, `--no-default-keep`, `--max-chunk-bytes`, `--previous-layout`, `--layout-out`, `--slots-out`, `--stable-names`, `--pre-opt`, `--chunk-tag`, `--finalize-manifest`).
- `rune strip-panics` — strips panic-formatting code and embedded `.rs` source paths from a named WebAssembly module on stable Rust, wiring `__rune_panic_notify` when present (`-o`/`--out`, `--no-hook`, `--keep-paths`, `--strip-debug-fmt`, `--no-dce`, `--allow-unnamed`, `--json`).
- `rune help [command]` — shows help for a built-in command or delegates to an installed external `rune-<name> --help`.
- `rune version` (`-V` / `--version`) — prints the `rune-cli` version and pinned Rune revision.
- `rune --list` — lists all built-in commands with short descriptions alongside any installed external `rune-<name>` commands discovered on `PATH`.

## External subcommands

Like Cargo, `rune` dispatches unknown subcommand names to external `rune-<name>` executables found on explicit `PATH` entries, `$CARGO_HOME/bin`, or `~/.cargo/bin` (for example, `rune ui add dialog --dry-run` runs `rune-ui add dialog --dry-run`). Built-in commands always win and cannot be shadowed, empty `PATH` segments are ignored so the current working directory is never probed implicitly, and `rune --help` / `rune --list` display installed external commands. Running `rune help <name>` delegates to `rune-<name> --help`.

When spawning an external subcommand, `rune` forwards trailing arguments verbatim, inherits stdio, propagates the child exit code verbatim, guards against recursive dispatch with `RUNE_EXTERNAL_DEPTH` (capped at 16), and exports:

- `RUNE_CLI` — path to the invoking `rune` executable (when available)
- `RUNE_CLI_VERSION` — `rune-cli` package version
- `RUNE_CLI_REV` — Rune commit revision the CLI was built from (omitted if empty)
- `RUNE_PINNED_REV` — enclosing workspace's pinned upstream Rune rev from `.rune-pin.json` or an unambiguous `Cargo.toml` pin (best-effort offline; omitted outside a Rune workspace)
- `RUNE_WORKSPACE_ROOT` — enclosing Rune workspace root directory (best-effort offline; omitted outside a Rune workspace)

## Project configuration

Defaults can be placed in `rune.toml`:

```toml
[dev]
patch = ["src/view.rs", "src/ui/**/*.rs"]
features = []
bin = "my-app"
```

Or in `Cargo.toml` under `[package.metadata.rune.dev]` (and `[bundle]` / `[package.metadata.rune.bundle]` for `rune bundle`). Precedence is: built-in defaults < `Cargo.toml` metadata < `rune.toml` < env < CLI flags.
