# rune-ui

An early development build of **Rune**, a GPU-rendered UI framework for Rust (macOS, Windows, Linux, and the web) with its own renderer, text shaping, layout, springs, and headless tooling.

> **Not affiliated with the Rune programming language.** The `rune` crate on crates.io is the Rune scripting language; this crate is the Rune UI framework from [anomalyco/rune](https://github.com/anomalyco/rune).

## Development snapshot notice

This is a pre-release 30-crate development snapshot (`{{VERSION}}`, commit `{{REV}}`). Public APIs change without notice. Pin the exact version with `=`.

**The supported way to use Rune today is still pinning a git revision of `dev`** (see [the repository README](https://github.com/anomalyco/rune)). That gives you daily fixes and keeps Rune and its patches on the same revision.

## Building with `rune-ui`

Because Cargo does not inherit `[patch.crates-io]` from dependencies, add `rune-ui` (and any companion crates you need) plus the matching patch entries at commit `{{REV}}` to your workspace root `Cargo.toml` (`winit` and `sctk-adwaita` must come from the same revision):

```toml
[dependencies]
rune-ui = "={{VERSION}}"

[patch.crates-io]
wgpu-hal = { git = "https://github.com/anomalyco/rune", rev = "{{REV}}" }
naga = { git = "https://github.com/anomalyco/rune", rev = "{{REV}}" }
winit = { git = "https://github.com/anomalyco/rune", rev = "{{REV}}" }
sctk-adwaita = { git = "https://github.com/anomalyco/rune", rev = "{{REV}}" }
parley_engine = { git = "https://github.com/anomalyco/rune", rev = "{{REV}}" }
```

The library target is named `rune`, so Rust code imports `use rune::...;` directly:

```rust
use rune::{AppSpec, Cx, El, col, text};

fn view(_: &(), _: &mut Cx<()>) -> El {
    col().w_full().h_full().center().child(text("Hello, Rune"))
}

fn main() {
    rune::run(AppSpec::new("Hello", (400.0, 240.0), || (), view));
}
```

### Companion crates

Six public companion crates ship alongside `rune-ui` in the same 30-crate snapshot, each keeping its workspace `[lib]` import name so Rust code matches git-pinned checkouts:

| crates.io package | Rust import (`[lib] name`) | Purpose |
|---|---|---|
| `rune-ui-headless` | `rune_headless` | Design-system-agnostic WAI-ARIA controls, roving focus, floating placement, and overlay dismissal |
| `rune-ui-kit-core` | `rune_kit_core` | Canonical `Kit` token schema, `KitExt`, core components, and opt-in `studio` / `markdown` / `mermaid` / `math` features |
| `rune-ui-kit` | `rune_kit` | Re-export facade over `rune-kit-core` with `syntax` and `studio` enabled by default (opt out via `default-features = false`) |
| `rune-ui-highlights` | `rune_highlights` | 80-language syntax highlighting lexers |
| `rune-ui-mermaid` | `rune_mermaid` | Native Mermaid diagrams (17 diagram types) |
| `rune-ui-register` | `rune_register` | Distributed self-registration slices for stories, scenes, and knob groups |

On Linux, builds require no `-dev` headers (`libxkbcommon.so.0` and `libwayland-client.so.0` are loaded at runtime via `dlopen`); install `libxkbcommon0` and `libwayland-client0` (or distro equivalents) to open windows. On Windows, the MSVC toolchain (`x86_64-pc-windows-msvc`) is recommended.

- Repository: <https://github.com/anomalyco/rune>
- Framework guide: <https://github.com/anomalyco/rune/blob/{{REV}}/crates/rune/README.md>
- Component & third-party library guide: <https://github.com/anomalyco/rune/blob/{{REV}}/crates/rune-kit/README.md>
- Site: <https://anoma.ly/team/rune>
- License: MIT
