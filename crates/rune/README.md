# rune

Rune's core crate: views, layout, animation, GPU rendering, text, native platform bridges, and
headless agent tooling. Apps depend on `rune` alone; it re-exports the public APIs of the
foundation crates beneath it (`rune-core`, `rune-motion`, `rune-gpu`, `rune-image`, `rune-text`,
`rune-edit`, `rune-spell`, `rune-media-surface`, `rune-media-av`).

- **How it works internally:** [`ARCHITECTURE.md`](../../ARCHITECTURE.md) (crate layering,
  single-thread frame pipeline, `RuntimeCore` state ownership, hosts, and shader variants).
- **Runnable apps and scenes:** [`examples/README.md`](../../examples/README.md) (`settings`,
  `hello`, `kit-gallery`, `overlay`, `video-tiles`, `live-values`, `shapes`, `web-hello`).
- **Companion docs:** [`rune-kit`](../rune-kit/README.md) (themable components),
  [`rune-cli`](../rune-cli/README.md) (`rune new`, `rune dev`, `rune check`),
  [`REACT.md`](../../REACT.md) (migrating from React), [`WEB.md`](../../WEB.md), and [`ANDROID.md`](../../ANDROID.md).

![dark](../../demo/settings-dark.png)

## Depending on Rune

Pin Rune to a `dev` revision. Rune ships zero vendored crates and requires no `[patch.crates-io]` entries:

```toml
[dependencies]
rune = { git = "https://github.com/anomalyco/rune", rev = "<rev>" }
```

All GPU backends (`crates/rune-gpu`), accessibility bridges (`crates/rune-a11y`), windowing (`crates/rune-window`), text (`crates/rune-text`), and SVG (`crates/rune-svg`) live in first-party workspace crates with zero vendored forks.

### From a mirror or without network

Cargo treats every distinct `(git URL, rev)` pair as a separate source. Every Rune dependency and
`[patch.crates-io]` entry must share one URL and one `rev`, or Cargo either builds two copies of
Rune or skips patches with ``Patch \`...\` was not used in the crate graph``.

1. **Git URL rewrite (recommended):** keep `https://github.com/anomalyco/rune` in `Cargo.toml`,
   set `[net] git-fetch-with-cli = true` in `.cargo/config.toml`, and configure
   `git config --global url."<mirror>".insteadOf "https://github.com/anomalyco/rune"` on
   restricted runners. `Cargo.lock` stays identical across machines.
2. **Mirror URL in manifests:** rewrite every Rune dependency and patch line together;
   `Cargo.lock` records the mirror URL.
3. **Vendoring:** run `cargo vendor` where the source is reachable and commit the generated
   `[source]` config for offline builds.

For offline CI without vendoring, warm a stable `CARGO_HOME` path once with `cargo fetch` and
build with `--offline` or `--frozen`.

### Bumping Rune

1. Read `git show <rev>:Cargo.toml` and align `rev` and the `[patch.crates-io]` crate list across
   your workspace.
2. Run `cargo check` and verify zero `Patch ... was not used` warnings. If Cargo warns that a patch
   was unused because a newer compatible point release exists on crates.io, pin the lockfile to the
   patched version with `cargo update -p <crate> --precise <patched-version>`.
3. On web targets, match `wasm-bindgen-cli` to the locked `wasm-bindgen` version (see
   [`WEB.md`](../../WEB.md)).
4. Verify in CI with [`scripts/check_rune_pins.py`](../../scripts/check_rune_pins.py):

```sh
git -C path/to/rune show <rev>:Cargo.toml > rune-Cargo.toml
python3 check_rune_pins.py --rune-manifest rune-Cargo.toml
```

### Linux system packages

Linux builds load `libxkbcommon.so.0` and `libwayland-client.so.0` at runtime via `dlopen` (no
link-time `-lxkbcommon` or `-lwayland-client` dependency, so headerless hosts and
`x86_64-unknown-linux-musl` targets link without `-dev` headers). Install the runtime libraries on
hosts that open windows or run Linux keyboard tests:

- **Debian/Ubuntu:** `apt-get install libxkbcommon0 libwayland-client0` (plus `libxkbcommon-x11-0`
  and `mesa-vulkan-drivers` for X11/Xvfb or software Vulkan).
- **Fedora:** `dnf install libxkbcommon wayland-client`
- **Arch:** `pacman -S libxkbcommon wayland`

On `musl` targets, Rust defaults to `+crt-static`, where musl's stub `dlopen` cannot load shared
libraries at runtime. Windowed binaries on musl distributions (such as Alpine) need
`RUSTFLAGS="-C target-feature=-crt-static"`.

Headless `--snap` runs need no display server. Visible opaque and transparent windows fall back to
`CpuPainter` when no Vulkan driver is present unless `CpuFirst::Off` or `WGPU_ADAPTER_NAME` is set.
Wayland-only apps can disable the default `x11` feature (`default-features = false`) so no X11
libraries are linked (clipboard then uses Wayland data-control directly).

### Lean builds (`default-features = false`)

When depending on `rune` with `default-features = false`, enable `full-runtime` (directly or via
any feature that implies it) plus the subsystems your app uses. Many default features keep their
public APIs compiling as thin stubs so lean apps can omit code without conditional compilation; see
[`crates/rune/Cargo.toml`](Cargo.toml) for the full feature list.

| Default feature | When off (`default-features = false`) |
| --- | --- |
| `virtual-list` | `El::virtualize` mounts every row without windowing; `El::virtual_rows*`, `El::virtual_cols*`, `El::virtual_grid*`, and `El::virtual_items` build no rows or items, and scroll-only remount plus parked virtual-list retention are compiled out. Debug builds warn once per list (`RUNE_PERF_WARN=0` silences); release builds (and debug builds without registered tooling hooks) warn once on stderr. |
| `retained-paint` | Cross-frame `PaintKeep` reuse, content-local spatial-node emission (and its draw-chunk / pure-scroll fast paths), and quiet-loop / caret in-place patching are stubbed; every changed frame (including focused text caret blinks) runs a full flat paint build. Debug builds warn once on caret-blink fallback. |
| `retained-region` | Isolated `RetainedRegion` subtree splicing is skipped; `El::retained` still expands and renders identically via a normal full rebuild when invalidated. Implied by `desktop-shell` and `hot`. |
| `eager-scroll-cull` | Deferred layout and text shaping for offscreen rows in eager (non-virtual) vertical scroll lists is stubbed; all rows lay out and shape directly. Implied by `desktop-shell`. |
| `partial-damage` | Cross-frame partial-damage diffing and scroll-blit planning are stubbed; every presented frame redraws the whole swap-chain surface. |
| `cpu-boot` | Omits the software `CpuPainter` rasterizer; `CpuFirst` stays public but opens windows directly on the GPU (no CPU-first startup frame or GPU-less fallback). |
| `uber-shaders` | `Renderer` boots in `Uber::FlatCore` (`rect_fast` + `glyph_compact_unfaded`): `Kind::Shadow` lowers to a feathered rect and non-flat primitives (such as filled canvas shapes) are skipped with a one-shot warning. Implied by `desktop-shell`, `web-browser`, `headless`, and `tooling`. |
| `layer-effects` | Offscreen layer passes compile as no-ops (implies `uber-shaders`): `El::backdrop_blur`, `El::blur`, `El::motion_blur`, scroll-fade blur, `El::drop_shadow`, `El::render_effect`, `El::shader`, masks (`El::mask_linear`, `El::mask_fade_x`, `El::mask_fade_y`), cutouts (`El::cutout_circle`, `El::cutout_circles`), `El::blend_mode`, `El::layer_isolated`, `PresentBridge` retained layers, and offscreen-layer transforms — `El::rotate` (except pure vector-shape and plain solid-box leaves, which rotate directly), non-uniform/negative `El::scale_xy`, `El::skew_xy`, `El::transform_matrix`, `El::rotate_x`, `El::rotate_y`, `El::rotate_3d`, and `El::transform_4x4`. Layer clip, soft fade, and opacity still flatten onto child primitives (without isolated group opacity), while dropped offscreen-layer effects draw flat/untransformed and warn once on stderr (or the browser console on wasm). |
| `text-edit` | `TextEdit`, `SecretInput`, undo history, IME composition, and HTML import/export compile as a minimal stub (implies `text-selection`). |
| `text-selection` | Selectable text (`El::selectable`), caret browsing, inline text links, selection/image/link context menus, touch handles, and highlight queries compile as no-ops (implied by `text-edit`). |
| `css-grid` | Omits the CSS Grid solver while `GridTrack`, `GridPlacement`, and `Display::Grid` still compile (also required by `El::virtual_grid*`); laying out `Display::Grid` trips a `debug_assert!` in debug builds and measures `0×0` in release (implied by `desktop-shell`). |
| `terminal-grid` | Skips `grid()` cell-grid paint hook registration while `Grid` / `GridRow` still compile (implied by `desktop-shell`). |
| `app-drag` | Drops in-app drag preview painting while `DragPayload` and `El::drag_preview*` still compile (implied by `desktop-shell`). |
| `icons` / `animated-icons` | Without `icons`, `icon()` compiles an inert stub and draws nothing (implied by `svg` and `web-browser`); without `animated-icons` (implied by `desktop-shell`), SMIL-animated icons paint statically. |
| `desktop-shell` | OS peripheral modules (tray, native/popup menus, global shortcuts, system backdrop materials, printing, login items, message dialogs, Spotlight, out-of-window popups) compile as no-op stubs. Also implies `uber-shaders`, `css-grid`, `terminal-grid`, `app-drag`, `animated-icons`, and `memory-inspect`. |
| `a11y-tree` / `accessibility` | Without `a11y-tree`, the accessibility tree builder and actions compile as no-op stubs; without `accessibility` (which implies `a11y-tree`), OS screen-reader bridges are omitted while `Runtime::accessibility_tree` still reports the tree. |
| `spellcheck` / `hunspell` | Without `spellcheck`, `El::spellcheck` is a no-op everywhere; without `hunspell` (which implies `spellcheck`), Linux and web spellchecking fall back to a no-op while macOS and Windows keep OS spellcheckers. |
| `animated` | Animated GIF, WebP, and APNG decode frame 0 only and `AnimationControl` is a stateful stub (not implied by `png`, `gif`, or `webp`). |
| `headless` / `devtools` / `tooling` | Without `headless`, frame snapshots and static HTML export (`static-html-snapshot`) fall back to stubs / `StaticHtmlError::FeatureDisabled`; without `devtools` / `tooling`, playground, rewind, motion-gate, and release CLI headless flags compile as stubs. |
| `dx12-backend` | On Windows, native DX12 GPU rendering and precompiled `.dxbc` shader archives are off under `default-features = false`; Windows GPU apps must enable `dx12-backend` (or `direct-dx12`), while strictly CPU-rendered apps can enable `cpu-boot` alone. |
| `metal-backend` | On macOS and iOS, native Metal GPU rendering is off under `default-features = false`; Apple GPU apps must enable `metal-backend`. |

## Core model

### Views, state, and background work

- **Plain Rust views:** `fn view(s: &S, cx: &mut Cx<S>) -> El` builds an element tree with
  `row()`, `col()`, `el()`, and `text()`. Explicit `.key(..)` strings preserve retained identity
  across commits; scope app keys (or use `"parent/child"` paths) so they don't collide with
  component internals.
- **Queued handlers:** `.on_press(|s: &mut S| ..)`, `.on_press(|s: &mut S, tx: &mut Tx| ..)`, and
  `.on_drag(|s, drag, tx| ..)` queue mutations between frames with `&mut S`, then re-run `view`
  and retarget spring tracks. Pointer hover and press states retarget tracks directly without
  re-running `view`.
- **High-frequency values (`Live<T>`):** scroll offsets, zoom, audio meters, and canvas pan/scale
  bind directly through `Live<T>` (`El::live_opacity`, `El::live_offset`, `El::live_scale`)
  and `Tx::live_only()` with zero view commits per frame (see `examples/live-values`). Scaling
  does not clip to the element's box; clip an unscaled parent viewport (`.clip_soft(0.0)` or
  `.clip_rounded(r)`).
- **Off-thread work:** `rune::Latest<T>` runs debounced latest-wins queries on a bounded worker
  pool and wakes `poll` once with the newest answer; `rune::task::spawn` and `rune::task::serve`
  run one-off tasks and long-lived services off the UI thread; `rune::machine` models modal/timed
  flows as pure `step(&mut State, Event) -> Effects<Effect>` state machines fenced by `Attempt`.
- **Large lists and caching:** `El::virtual_rows` mounts only visible rows plus overscan (skipping
  `view` during pure scroll remounts when `&S` is unchanged), and `rune::memo` shares unchanged
  subtrees, flattened nodes, and retained layout subtrees across commits.

### Derived data and reactive regions

Keep a `Selector<T>` on the window state to cache a pure computation (either `Selector::new()`
for ad-hoc call-site closures with optional keys, or `Selector::computed(...)` for owned
pull-validated selectors with early cutoff). It owns one `Rc<T>` and records the same `Tracked`
reads as `region`. A hit checks those versions and returns the same `Rc`, without calling the
closure; its output revision reaches enclosing regions and outer selectors. The cache also
works in polls and event handlers.

```rust
use rune::{Cx, El, Selector, Tracked, region, text};

#[derive(Default)]
struct State {
    names: Tracked<Vec<String>>,
    joined: Selector<String>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    region("summary", || text(s.joined.get(|| s.names.join(", ")).as_str()))
}
```

Use `cache.get_or_compute(key, || ...)` when the computation also depends on plain inputs,
such as a search query or a formatting option. Keys are hashed, as with `region_with`.
The cache tracks state reads, not layout reads, environment or time; include those in the
key if needed. It does not schedule a frame: handlers and polls request commits as usual.

A region containing `virtual_rows` also observes `Tracked` reads made only inside its lazy
row builder. Rows first built by a scroll-only remount join the same dependency record.
No eager reads in the region body are needed:

```rust
use rune::{El, GrowthSpec, Tracked, col, el, region};

struct State { row_width: Tracked<f32> }

fn rows() -> El {
    region("rows", || col().growth(GrowthSpec::default()).virtual_rows(
        1_000, 24.0,
        |_: &State, i| format!("row-{i}").into(),
        |s: &State, _| el().h(24.0).w(*s.row_width),
    ))
}
```

### Layout rules

Rune uses its zero-dependency, iterative SoA `rune-layout` engine (Flexbox, CSS Grid, and Block) over `rune_layout::LayoutStore`. Every element defaults
to `display: flex`, `position: relative`, `flex-shrink: 0`, and `box-sizing: border-box` (`col()`
is `column`; `row()`, `el()`, and `text()` are `row`). Borders paint inside the box with zero
layout width unless `.border_layout()` is set.

- **Scrolling inside flex columns:** `.grow(g)` sets `flex: g 1 0` (`flex-basis: 0`), so a grown
  `.scroll(..)` inside an unbounded auto-height ancestor collapses to `0 pt`. Bound an ancestor's
  height (`.h(..)` or `.h_full()`) and add `.min_h(0.0)` on every intermediate flex column above
  the scroll viewport.
- **Truncation:** `.shrink()`, `.truncate()`, `.truncate_middle()`, `.truncate_head()`, and
  `.truncate_fade()` set `flex-shrink: 1` and lower automatic `min-width` to `0`.
- **Overlays and sticky headers:** `.anchored*` positions popovers and menus against an anchor
  key, flipping and clamping inside the window (or `.anchored_in(key)` boundary; `.anchored_fit`
  clamps both axes so long menus scroll). `.sticky_top`, `.sticky_bottom`, and `.sticky_left` pin
  headers during paint and hit testing without re-running layout.

#### Layout differences from CSS

- **Items do not shrink by default (`flex-shrink: 0`):** unlike browser Flexbox (`flex-shrink: 1`),
  children overflow a narrow row or column unless you opt in with `.shrink()`, `.grow(..)`, or a
  truncation helper (`.truncate()`, `.truncate_middle()`, `.truncate_head()`, `.truncate_fade()`).
- **Content-hugging items need an explicit cap:** a `.self_start()` or `.w_fit()` chip inside a
  column does not clamp to its parent automatically; add `.max_w_full()` (CSS `max-width: 100%`)
  or `.max_h_full()` (CSS `max-height: 100%`) to keep it within the parent bounds.
- **Text stays single-line until `.wrap()` is set**, and **borders consume `0 pt`** of layout
  space unless `.border_layout()` is set.

#### Centering & alignment traps

Every flex container defaults to cross-axis `stretch` and main-axis `flex-start`. `items_center()`
and `center_y()` are aliases for CSS `align-items: center`, so `center_y()` centers *horizontally*
inside a `col()`.

| Method | Axis (CSS) | In `row()` / `el()` | In `col()` |
| --- | --- | --- | --- |
| `.items_center()` / `.center_y()` | Cross (`align-items`) | Vertical | Horizontal |
| `.justify_center()` | Main (`justify-content`) | Horizontal | Vertical |
| `.center()` | Both axes | Both | Both |
| `.self_center()` | Child cross (`align-self`) | Vertical | Horizontal |

`El::align` and `El::align_y` only align text inside text nodes (`text()`, `rich()`,
`text_input()`); calling them on a container has no effect on child elements.

- **Alignment does not propagate through wrappers:** each container applies its own defaults
  independently. Any intermediate wrapper that grows larger than its child (from default stretch,
  `.h_full()` / `.w_full()`, or a taller sibling) re-anchors the child to `stretch` / `flex-start`
  unless that wrapper sets its own alignment or the child calls `.self_center()`.

```rust
// 60 pt tab-underline strip — wrong: `row()` stretches `col()` to 60 pt; `items_center()`
// centers only horizontally, leaving the stack pinned to the top edge (main-axis flex-start).
row().h(60.0).child(col().items_center().gap(4.0).child(text("Files")).child(underline));
// Right: center `col()`'s main axis too, or hug content height with `.h_fit().self_center()`
// (or `.h_fit()` inside `row().h(60.0).items_center()`).
row().h(60.0).child(col().items_center().justify_center().gap(4.0).child(text("Files")).child(underline));

// Fixed-height slider in a padded capsule row — wrong: `el().px(2.0)` stretches to 38 pt
// and top-pins `slider_16pt` (same trap if a wrapper inside `items_center()` sets `.h_full()`).
row().h(38.0).child(el().px(2.0).child(slider_16pt));
// Right: center inside the wrapper, or override the child's cross axis with `.self_center()`.
row().h(38.0).child(row().px(2.0).items_center().child(slider_16pt));
row().h(38.0).child(el().px(2.0).child(slider_16pt.self_center()));
```

- **Fluid-width slider knob:** for standard sliders, use
  `rune_kit::Slider::new("volume", value).fill().on_change(|s: &mut S, v: f32, _done: bool| s.volume = v).build(k)` (`rune-kit`), which provides pointer
  drag, keyboard stepping, and accessibility. For a custom fluid-width track whose knob follows the
  laid-out width, split the track into three CSS Grid columns (`GridTrack::new(0.0, share)` is
  `minmax(0, share fr)`, so the side tracks can collapse to `0 pt`), scaling `frac` (`0.0..=1.0`)
  and `1.0 - frac` by `2.0` so CSS Grid distributes 100% of the travel width under `f32` rounding
  (matching `crates/rune-kit-core/src/controls/slider.rs`):

```rust
use rune::{GridTrack, el};

let lead_share = frac * 2.0;
let trail_share = (1.0 - frac).max(0.0) * 2.0;
let track_y = (hit_h - bar_h) * 0.5;
let knob_y = (hit_h - knob_d) * 0.5;

el().w_full().min_w(knob_d).h(hit_h).shrink()
    .grid_columns(&[
        GridTrack::new(0.0, lead_share),
        GridTrack::fixed(knob_d),
        GridTrack::new(0.0, trail_share),
    ])
    .child(el().grid_place(0, 3, 0, 1).h(bar_h).mt(track_y).radius(bar_h * 0.5).fill(track_color))
    .child(el().grid_place(1, 1, 0, 1).size(knob_d, knob_d).mt(knob_y).radius(knob_d * 0.5).fill(knob_color))
```

### Motion, rendering, and materials

- **Analytic springs:** `Spring::new(duration, bounce)` tracks retarget keeping exact position and
  velocity. Layout animates per edge so stationary edges never jiggle; `Transition` keeps removed
  keyed elements mounted until their exit settles; colours interpolate in premultiplied OKLab.
  Nothing animates on frame 1; `Tx::instant()` snaps state updates; Reduce Motion replaces spatial
  travel with `REDUCED_FADE`.
- **Renderer and blending:** one instanced 128-byte uber-quad pipeline (`Classic`, `Windfoil`, and
  subpixel `Lcd` variants) draws rounded/squircle rects, borders, analytic Gaussian outer/inset
  shadows (`blur = 2σ`), Oklab linear/radial gradients, vector paths (`Shape`, `Area`), images,
  and glyphs, with inline soft-edge clips on every instance. All hosts and `Offscreen::new` blend
  in sRGB by default; `.srgb_blend(false)` (with `OFFSCREEN_FORMAT_LINEAR`) opts into linear-light
  blending.
- **Effects and backdrops:** `El::backdrop_blur` blurs in-window content behind an element;
  `El::system_material` (`Glass`, `Popover`, `Sidebar`) composes native `NSGlassEffectView` /
  `NSVisualEffectView` underlays on macOS (synced via `presentsWithTransaction`), Mica/Acrylic on
  Windows 11 (`windows-system-material`), and Wayland blur on Linux (drop opaque fills or use
  translucent alpha so the blur shows through); `WindowBackdrop` configures whole-window OS
  materials. Apps needing custom GPU passes (`rune-fx`, `rune-light`, `examples/gpu-compute`)
  attach a `Compositor<S>`.

### Text, editing, and key routing

Parley shapes and wraps text (two-tier shape + line-break cache so width resizes re-break without
reshaping). Default `FontSmoothing` is `On` (CoreGraphics pipeline port with ppem-dependent
subpixel steps and dilation) on macOS and Mac browsers, and `WindfoilChromium` (GPU outline box
coverage with Skia text gamma) elsewhere; `Off`, `DirectWrite`, `Windfoil`, `Slug`, `HintedGpu`,
`Hinted`, `WindfoilRgb`, and `ClearType` are selectable via `App::font_smoothing` or
`Tx::set_font_smoothing`.

`TextEdit` (`crates/rune-edit`) provides single-line, multi-line, and rich text editing (inline
`Mark`s, `Mark::Pill` chips, paragraph blocks, multi-caret, bounded undo, HTML clipboard
import/export), paired with native IME bridges on macOS (`NSTextInputClient`), Windows (IMM32
clauses and reconversion), Wayland (`zwp_text_input_v3`), Android (`InputConnection`), and web
(sliding-window `<textarea>`), plus platform spellchecking (`rune-spell`), cross-block
`selectable(true)` text, and `positioned_text(&PositionedText)` for glyph-less selectable and
accessible text layers over externally rendered pages (such as PDF bitmaps).

`text_input(&state.body, style)` is multi-line by default, but multi-line layout does not imply
newline insertion on Return: plain Return follows the submit or `default_button` path (while
Shift+Return and Option+Return insert `\n`). Document and code editors should opt in with
`.return_inserts_newline(true)` so plain Return inserts a newline and `⌘Return` / `Ctrl+Return`
submits:

```rust
text_input(&state.body, type_::BODY)
    .min_h(160.0)
    .return_inserts_newline(true)
    .on_edit(|s: &mut State| &mut s.body)
```

In rich multi-line fields, unmodified `Tab` inserts `\t` inside code blocks and indents list items
by default, while `Shift+Tab` outdents nested list items (and exits backward at depth `0` or outside
lists); `Escape` blurs the field when no composition, extra caret, popover, or modal claims it. Set
`.indent_with_tab(false)` so `Tab` and `Shift+Tab` always move focus (WCAG 2.1.2).

### Key routing

OS keys (after global shortcuts and native menu key equivalents) route to the first step that
consumes them:

1. **Active IME preedit:** `Return` and `Escape` during composition stay inside the input method.
2. **`App::on_key_capture`:** window-wide capture hook (skipped during IME composition);
   `tx.text_focused()` reports editor focus, and `tx.key_inferred()` marks modifier releases
   inferred from state changes or focus loss (`App::modifier_keys`).
3. **Active `El::key_layer` / `El::key_layer_up`:** routes keys to the topmost non-exiting,
   input-reachable key layer (not behind an open modal or `inert`) before focused routing when
   focus is outside the layer, or at the layer boundary when focus is inside.
4. **`El::on_key_preview`:** outermost-first capture walk from allowed ancestors down to the
   focused element (including focused text fields; stops at modal/`modal_scope`/inert boundaries).
5. **`El::on_key` / `El::on_key_any`:** innermost-first bubble walk from the focused element
   (skipped when a text field has focus).
6. **Default button:** unmodified `Return` presses `default_button()` unless the focused element
   claims `Return` (a field with `on_submit`, a `press_on_return()` control, a list/menu/tree/grid
   row, or a link).
7. **Field `on_input_key` & popovers:** runs on the focused editor; then unmodified `Escape`
   closes the topmost `El::on_escape` surface not behind a modal.
8. **Unfocused `AppSpec.on_key`:** runs when `tx.focused()` is `None`.
9. **Built-in focus navigation:** before moving focus, an editable multi-line rich field consumes
   unmodified `Tab` in code blocks and list items (and `Shift+Tab` in nested lists above depth `0`)
   unless `.indent_with_tab(false)` is set; otherwise `Escape` dismisses the active modal
   (whole-window or `.modal_scope(host)`), `Tab`/`Shift+Tab` (and opt-in `Option+Tab`) move focus,
   arrows/Home/End/Page
   keys drive sliders and `focus_group`s; `Space` activates controls; `Return` activates
   `press_on_return()` items, rows, and links.
10. **Focused `TextEdit` editor:** handles typing, caret motion, selection, and clipboard shortcuts.
11. **Focused `AppSpec.on_key`:** fallback with `tx.focused()` set for keys the focused control
    passed up.
12. **Selectable text copy:** `Cmd/Ctrl+A` and `Cmd/Ctrl+C` on active read-only selections.
13. **Viewport paging:** `PageUp`, `PageDown`, `Home`, and `End` scroll the nearest overflowing
    scroll viewport around focus, the pointer, or the tree.

For a canvas or app-drawn editor (`El::ime_cursor` + `App::on_ime`) that owns typing via unfocused
`AppSpec.on_key` alongside focusable toolbar controls, call `cx.keyboard_focus_only()` on each
view run (or `El::keyboard_focus_only()` per control, with `El::focus_on_press()` for controls
that should still focus on click) so pointer clicks run `on_press` without taking focus while
`Tab` and assistive technology still reach every control; call `tx.blur()` from `on_press` when a
keyboard-navigated press should immediately hand typing back to `tx.focused().is_none()`.

### Windows, trays, overlays, and media

- **Multi-window & lifetime:** `App::window`, `rune::open_window`, and `rune::run_windows` run
  multiple independent typed windows in one process, while `App::shared_window`,
  `Tx::open_shared_window`, and `AppHandle::open_shared_window` (`SharedWindowSpec<S>`) open
  secondary windows over the primary app's shared state `S` with automatic cross-window dirty/wake
  sync; `App::keep_running` / `windowless` keep tray or background apps alive after windows
  close; `rune::single_instance` focuses an existing instance; `App::on_open_url` and
  `App::on_open_files` handle deep links and document opens.
- **Menus, trays, dialogs, and OS integration:** native menu bars (`App::menu_item`,
  `App::standard_menus`), pop-up/context menus (`Tx::popup_menu`), system status/tray items
  (`rune::Tray::new` / `TraySpec`: macOS `NSStatusItem`, Windows notification icons, Linux
  StatusNotifierItem), global shortcuts (`App::global_shortcut`, `App::global_shortcut_hold`,
  `App::global_shortcut_named`, `App::global_double_press`), native file
  dialogs (`native-file-dialog`) and modal alerts (`MessageDialog`), OS file drops (`on_drop_files`, `on_file_drag` across macOS,
  Windows, Wayland, and X11) and outbound drags (`drag_out` across macOS, Windows, Wayland, and
  X11 XDND v5), launch-at-login (`rune::login_item`), Spotlight indexing (`rune::spotlight`),
  credential storage (`rune::credentials`), haptics (`Tx::haptic`), and `rune-notify`
  notifications.
- **Overlays & embedded hosts:** `App::overlay` creates non-activating always-on-top surfaces
  (macOS `NSPanel`, Wayland `wlr-layer-shell`, X11 override-redirect, Windows `WS_EX_NOACTIVATE`
  tool windows; see `examples/overlay`). `LayerHost<S>` (`platform::embed`) renders directly into
  an Apple `CAMetalLayer` on macOS and iOS.
- **Images, video, and audio:** `Pixels` updates dynamic RGBA buffers without re-running `view`;
  `NativeSurface` imports zero-copy GPU video frames (macOS `IOSurface` via `CVMetalTextureCache`,
  Windows D3D shared textures, Linux dmabufs; see `examples/video-tiles`, via `rune-media-surface`); `rune-media-av` provides
  `Player`, `Thumbnails`, `Recorder`, and `AudioOutput`.

## Accessibility

Every window and overlay exposes its tree through Rune's owned `rune-a11y` bridges (macOS
`NSAccessibility` / VoiceOver, Windows UI Automation / Narrator & NVDA, Linux AT-SPI2 / Orca,
Android `AccessibilityNodeProvider` / TalkBack, and iOS `UIAccessibility`) via
the default `accessibility` feature (`crates/rune/src/a11y/`), and browser builds maintain a
semantic DOM mirror (`WEB.md`).

- **Lazy and incremental:** nothing builds until an assistive client queries the surface;
  subsequent frames diff and send only changed nodes.
- **Semantic defaults:** `El::role`, `El::label` (or inner text on buttons/rows/tabs), `.key(..)`
  as the automation ID, focus, `expanded`, `checked`, slider ranges, `TextEdit` and `positioned_text` value/caret/line
  ranges, modal background pruning, and automatic omission of `secure` text and unlabelled layout
  wrappers. Icon-only buttons require `.label(..)` (or `.help(..)`).
- **Composite actions & testing:** `El::on_a11y_action` handles bubbled actions on
  container-managed widgets (`listbox`, `tree`, `grid`, `menu`, `tablist`). Inspect trees with
  `--tree` or `Runtime::accessibility_json`, and trigger assistive actions in tests with
  `Runtime::accessibility_action`.

## Launching fast

Run `scripts/app-audit <repo>` to scan an app for common startup and frame-budget pitfalls.

- **Prewarm GPU & shaders:** call `rune::prewarm_gpu()` first in `main` on macOS (or
  `prewarm_gpu_on(GpuBackend::Wgpu)` when opting out of the default native `metal-backend`). Rune
  ships precompiled `.metallib` shaders on macOS/iOS native Metal (refresh with
  `scripts/precompile-metal-shaders.sh` after editing WGSL) and precompiled DXBC uber shaders on
  Windows. Opt into background effect compilation after first present with `App::prewarm_effects`.
- **CPU-first startup (`CpuFirst`):** on Windows, Linux, and full-window web pages, opaque windows
  paint frame 1 immediately on `CpuPainter` / 2D canvas and hand over to the GPU in the background
  (`CpuFirst::Auto`, overridable via `RUNE_CPU_FIRST`), staying on `CpuPainter` at idle when only
  software adapters (WARP, lavapipe) exist (requires the default-on `cpu-boot` feature when using
  `default-features = false`).
- **Defer non-visual startup to `on_ready`:** network, indexing, tray icons, and secondary windows
  belong in `App::on_ready`, which runs after frame 1. Land post-launch state within the first
  second via `tx.instant()` so startup stays still and holds at most two drawables.
- **Zero work at rest:** `poll` must return `true` only when visible state changed, and custom
  `Compositor::animating` must return `false` once settled. Resting windows release spare layouts,
  images, and GPU targets after 10 s idle (and call `malloc_trim(0)` once off-thread on
  Linux/glibc; disable with `App::trim_heap_at_rest(false)`).
- **Desktop iteration & Windows installers:** reuse hidden launcher windows (`AppHandle::hide` /
  `show`), use `scripts/mac-app` with [`rune-mac`](../rune-mac/README.md) to swap rebuilt macOS
  bundles in place, and strip `__COMPAT_LAYER` (`Command::env_remove("__COMPAT_LAYER")`) when
  launching a Windows app from a `*-setup.exe` installer so `apphelp.dll` shims don't slow `main`.
- **Launch marks (`rune::marks::marks` + `rune::process_age`):** separate framework/OS launch cost
  from app cost:
  - *Framework / OS (not movable by the app, overlap GPU work via `prewarm_gpu()`):* `loop.built`
    (`EventLoop::build`, macOS `NSApplication.shared`), `loop.run` → `loop.resumed` (macOS
    `-[NSApplication finishLaunching]` up to `applicationDidFinishLaunching:` by default),
    `window.create` → `window.native` (`event_loop.create_window`), `window.frame_installed`,
    `window.framed`, `window.a11y`, and `gpu.*` / `renderer.*`.
  - *App-controlled (move slow work to `App::on_ready`):* time in `main` before `App::run`,
    `loop.resumed` → `text.begin` (`AppSpec.init`), `text.begin` → `text.fonts` (`AppSpec.fonts`),
    `app.setup` → `app.setup.done` (`AppSpec.setup`), `window.created` (`App::on_window` /
    `WindowSpec::on_created`), and `frame.first.build` (first `view` build and layout).
  - *First-frame completion:* `frame.first.encoded`, `frame.first.presented` (or
    `frame.first.cpu` on CPU-first), `frame.first.gpu_done`, `frame.first.on_display` (real
    presentation timestamp on Metal / Wayland), `text.complete`, and `window.uncovered` /
    `window.shown`. See `rune::marks` for the full list.

## Agent tooling

Debug builds always include headless CLI flags; release builds opt in with
`features = ["tooling"]`. The `--keys` and `--pointer` screencast overlays require
`features = ["keys-overlay"]` (for example `--features keys-overlay`) in both debug and release
builds. Headless runs use the real renderer and layout engine on a deterministic virtual clock
with no display server:

```sh
S=target/debug/settings
$S --list-scenes
$S --snap out.png [--scene light] [--at 0.4] [--settle] [--size 620x520] [--scale 2]
$S --tree tree.json [--settle]                 # elements, layout/drawn rects, styles, a11y tree
$S --script examples/settings/scripts/demo.json --frames 24 --every 3 --strip strip.png
$S --script examples/settings/scripts/demo.json --video demo.mp4 [--keys] [--pointer]
$S --trace run.jsonl                           # frame-by-frame motion trace for scripts/motion-audit
$S --window KEY --list-windows                 # select a secondary window or overlay
```

- **Headless integration tests:** `App::headless_runtime` drives clicks, keys, `TextEdit` input,
  timers, and layout/a11y assertions in `cargo test` without opening windows (`on_ready` is
  skipped by default; use `App::headless_runtime_with_on_ready` in tests or `--realtime` on the
  CLI to run it once after the first frame).
- **Playground (`App::playground`):** register component stories via `rune-register` and launch
  with `--playground` to browse stories across themes, scales, and reduced motion, or snapshot
  them headlessly by story ID.

### Headless input scripts

`--script FILE.json` replays a JSON array (or `{"events": [...]}`) of timestamped steps against
the virtual clock.

- **Focus before `type`:** A `"type"` step sends character key events to whichever element
  currently has focus. Unlike pointer steps (`"tap"`, `"click"`, `"drag"`, `"wheel"`, `"scroll"`),
  `"type"` does not focus or target an element named by a `"key"` field — a `"key"` field on
  `"type"` is ignored as a typing target. Focus the editor first with `"tap"` or `"focus_key"`:

  ```json
  [
    {"t": 0.10, "type": "tap", "key": "body-editor"},
    {"t": 0.25, "type": "type", "text": "hello", "every": 0.02}
  ]
  ```

  Use `{"t": 0.10, "focus_key": "body-editor"}` to move focus directly without a pointer click.

- **Waiting for elements (`wait_s`):** Add `"wait_s": N` to any keyed step (`"tap"`, `"move"`,
  `"wheel"`, `"drag"`, `"scroll"`, `"focus_key"`, `"drag_files"`/`"drop_files"`) to wait up to `N`
  seconds for that element to mount before running the step. Because omitted `"type"` defaults to
  `"tap"`, `{"t": 0.5, "key": "later", "wait_s": 5.0}` waits and then taps `"later"`. To only wait
  without sending input, write `{"t": 0.5, "type": "wait", "key": "later", "wait_s": 5.0}`.

- **Modifier flags (`cmd` versus `ctrl`):** `"key"`, `"key-up"`, and `"wheel"` steps accept
  boolean modifier flags mapped through `mods_from_script`:

  | Flag | Meaning | Use for |
  | --- | --- | --- |
  | `"cmd": true` | Cross-platform primary shortcut modifier (`Mods::cmd`, paired with `logo` / Command on macOS and iOS, and with `ctrl` / Control on Linux and Windows; dispatches `Key::Command` for single-byte ASCII `"name"` values) | Portable application shortcuts such as Save (`⌘S` / `Ctrl+S`) |
  | `"ctrl": true` | Physical Control key only (`Mods::ctrl`; leaves `Mods::cmd` false — still matches `mod+...` via `Chord::matches` on Linux/Windows, but not `Mods::cmd` / `Key::Command` checks or `mod+...` on macOS/iOS) | Shortcuts that intentionally distinguish physical Control from the primary modifier (such as `Ctrl+Tab`) |
  | `"shift": true` | Shift (`Mods::shift`) | Shifted chords and selection |
  | `"alt": true` | Alt / Option (`Mods::alt`) | Alternate chords |
  | `"logo": true` | Physical Super / Windows / Command key (`Mods::logo`; leaves `Mods::cmd` false) | Explicit Super / Win / Command bindings |

  On Linux and Windows, use `"cmd": true` — not `"ctrl": true` — to exercise primary shortcuts
  like Ctrl+S on the application command path:

  ```json
  {"t": 0.50, "type": "key", "name": "s", "cmd": true}
  ```

### Recording clips

The new capture and discovery flags (`--stage-only`, `--seekable`, `--video-fps`,
`--until-idle`, `--max-duration`, `--clip-out`, `--json` and `--list-stories`) are
experimental and subject to change. CLI integrations can read `FlagSpec::experimental`.

Use the real app's scenes and fixture arguments alongside Rune's script and capture flags:

```sh
$S --list-scenes --json
$S --list-stories stories.json                 # omit the path for stdout
$S --scene light --script examples/settings/scripts/demo.json \
   --video clip.mp4 --fps 120 --seekable \
   --until-idle 0.4 --max-duration 8 --clip-out clip.json
$S --playground 'Controls/Button' --stage-only --video button.mp4 --fps 240 --video-fps 60
```

- `--crop KEY` crops `--video`, `--out` and `--strip` to the element's laid-out
  rectangle at the first captured frame (`--start`, after scripted setup),
  locked for the run and padded to even pixel dimensions. Pixels outside the window
  are transparent black. Strip coordinate crops are relative to this cropped frame.
- Playground videos, frame dumps and strips still capture the whole window by default.
  `--stage-only` opts into the stage; `--whole-window` also lets a keyed crop find elements
  outside the stage. Snapshots retain their existing stage-by-default behavior.
- `--seekable` makes every H.264/VP9 frame a keyframe. `--video-fps N` sets the container's
  rate, defaulting to `--fps`; virtual time still advances by `1 / fps`. Thus 240/60
  records 4× slow motion without duplicated frames.
- `--until-idle SECS` requires uninterrupted rest after all script events and scheduled wakes
  (including `Play::after`) finish. Frame zero cannot stop the run. `--max-duration SECS`
  caps virtual time, including time before `--start`; idle-stop defaults to a 30-second cap,
  extended to include explicit start, snapshot and tree checkpoints. An explicit cap before
  those checkpoints is an error, as is a video capture with no frames in range.
  Explicit frame counts and numeric durations remain upper bounds. Implicit end snapshots
  follow an early stop; explicit snapshot and tree checkpoints keep the run alive until reached.
- `--clip-out PATH.json` writes scene/story/variant, point and pixel sizes, crop, both rates,
  frames written, playback duration, script marks, final idle-span start, animation-frame count
  and CPU-time p50/p95 (milliseconds). Frame indices in marks and `idleAtFrame` use the virtual
  clock's frame zero. `durationSec` is written-frame count divided by playback rate.
  `--trace` headers include `cropPx` and `cropOriginPt` when the clip is cropped; translate
  trace rectangles with `point * scale - cropPx.origin`. Cropped traces begin at `--start`,
  retaining global virtual timestamps so the header can include the resolved crop.
- Scene/story discovery creates neither app state nor a GPU/window. Story JSON includes path,
  group, name, layout, frame, triggers, variants, side-key and live-page metadata.
  Keyed crops, idle-stop and clip sidecars operate on single-window captures (including
  `--window KEY`), not the `--desktop` compositor.

## Live Rust editing

Use [`rune-cli`](../rune-cli/README.md) (`rune dev`) for cross-platform hot-patching and
watch-and-restart, or `scripts/rune-dev` / `scripts/rune-hot` with the opt-in `hot` feature
(`hot = ["rune/hot"]`, backed by Dioxus `dx` 0.7.10 and `subsecond::HotFn` in
`crates/rune/src/hot.rs`):

```sh
rune dev                                       # via rune-cli
scripts/rune-dev --local settings              # workspace example on this machine
scripts/rune-hot --manifest ../my-app/Cargo.toml --patch 'src/ui/**/*.rs'
```

- **What patches live vs restarts:** function-body edits (free functions excluding `main`, and
  inherent `impl` methods) plus value-only `const` edits (when not used in layout/type/discriminant,
  `const fn`, `static`, or startup contracts) hot-patch in place while preserving `AppSpec.init`
  state, scroll positions, and active springs; `AppSpec.setup` and `OverlaySpec::setup` also
  re-run through the patch table before the view recommits (guard one-time work on app state), and
  panicking patched `setup`, `poll`, `on_key`, or `view` callbacks fall back to startup.
  Signature, struct/type, `static`, layout-determining `const`, import, trait-impl, or dependency
  edits require a restart (`--local` and `scripts/rune-hot` rebuild and relaunch automatically,
  starting fresh from `AppSpec.init` unless the app opts into `App::dev_state(save, restore)`).
- **Headless live loop:** pass `-- --snap-on-patch out.png --hot-control control.json` to emit a
  fresh PNG + `.json` tree on every patch or atomic JSON control command (`tap`, `scroll`,
  `pause`, `step`).
