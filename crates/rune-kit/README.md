# rune-kit

Generic, themable components for Rune matching the names, variants, sizes, and states of
`@opencode/ui`. Components read only semantic tokens from a `Kit`; nothing in this crate is
OpenCode-specific.

Browse every component interactively with `cargo run -p kit-gallery -- --explorer` (from [`examples/kit-gallery`](../../examples/kit-gallery)), and see the [component API index](../../docs/kit-api-index.md) for a flat list of builders and types.

![gallery, light](../../demo/kit/index-light.png) ![gallery, dark](../../demo/kit/index-dark.png)

## The split (PLAN.md §7)

| Crate | Holds | Brand-specific? |
|---|---|---|
| `crates/rune` | Elements, layout, renderer, `Theme::from_json`, box shadows, gradients, `El::anchored` overlays. | No |
| `crates/rune-headless` | Design-system-agnostic WAI-ARIA behavioural primitives, roving focus, floating placement, disclosure state machines, and overlay dismissal. | No |
| `crates/rune-kit-core` | Canonical `Kit` token schema (`Palette`, `Elevation`, `Type`, `Radius`, `Motion`, `Glyphs`, `Metrics`), core components, `Kit::neutral`, and opt-in per-widget features (`ansi-log`, `chart`, `code-editor`, `extra-widgets`, `media-viewer`, `menu`, `node-graph`, `number-pad`, `shell-layout`, `sortable`, `swipe-row`, `table`, `timeline`, `wheel-picker`, `zoom-pan`, or the umbrella `studio` bundle). | No |
| `crates/rune-kit` | 100%-compatible re-export facade over `rune-kit-core` with `syntax` and `studio` enabled by default (opt out via `default-features = false`). | No |
| `themes/opencode` (`rune-theme-opencode`) | OpenCode's resolved light/dark theme tokens (`assets/theme.json`), fonts, icons, and `Kit` mapping. | Yes (only here) |
| `examples/kit-gallery` | One scene per story ID (`--kit neutral` renders on `Kit::neutral`). | Uses the theme |

## Quick start

```rust
let k = rune_theme_opencode::kit(cx.system_dark());
let mut layer = Vec::new(); // anchored overlays mounted above the body
let body = col()
    .child(Button::new("Save").variant(ButtonVariant::Contrast).on_press(|s: &mut App| s.save()).build(k))
    .child(Switch::new(s.sync).label("Sync").on_toggle(|s: &mut App| s.sync = !s.sync).build(k))
    .child(
        Select::new("model", &MODELS)
            .current(Some(&s.model))
            .open(s.open == Some("model"))
            .on_toggle(|s: &mut App| s.toggle("model"))
            .on_close(|s: &mut App| s.open = None)
            .on_choose(|s: &mut App, v: &str, _: &mut Tx| s.model = v.into())
            .build(k, &mut layer),
    );
rune_kit::root(body, layer)
```

- **Custom palettes & metrics:** `Kit::from_palette(PaletteSeed { bg, fg, accent })` derives
  accessible semantic tokens in OKLab; `k.metrics` overrides per-component heights, padding, radii,
  flat switch chrome, and `PopupBackdrop::frosted(sigma, alpha)` across menus and popovers. See the
  [Theming and sizing guide](../../docs/kit-theming.md) for linear `Color` constructors, `Palette`
  roles, `k.metrics` defaults per `ControlSize`, and a full dark/light theme example.
- **Conventions:** non-overlay builders end in `.build(&k)`; overlays take `.build(&k, &mut layer)`
  and return their trigger element. Disabled controls drop attached handlers automatically;
  `.state(State::Hover | Pressed | Focus | Disabled)` forces visual story states.

## Components

See rustdoc on each builder and `examples/kit-gallery` for every option and scene.

- **Controls & indicators:** `Button` (10 variants × 5 `ControlSize`s, optional `.rolling(key)`
  and inline `.shortcut(..)`), `IconButton`, `Link` (standalone inline `role("link")` with
  `LinkVariant`, `LinkUnderline`, icons, `href`, and `on_press`), `Switch` (compact, standard, `.flat()`),
  `SegmentedControl` (icons, badges, `.as_tabs()`, `.scrolls(..)`), `Checkbox`, `RadioGroup`/`RadioItem`,
  `Slider`, `RangeSlider`, `ColorPicker`, `TimeField`, `DateTimeField`, `TabStrip` (with `TabGroup` drag reorder,
  tear-out, and `TabStrip::title_floor` at large text), `ScrollOverflow` (edge chevrons that page a sideways
  scroll viewport), `LineChart`, `BarChart`, `Badge`, `Keybind`, `Divider`, `Card`, `Callout`
  (semantic `Info`/`Warning`/`Danger`/`Success`/`Neutral` banners), `Accordion`,
  `Collapsible`, `Spinner`, `Loader`, `Progress`, `ProgressCircle`, `Skeleton`, and `ScrollBarStyle`
  (`.scroll_bar(&k)`, `.scroll_bars_xy(&k)`, `windows` preset, and `row_pitch` with zero view
  commits per scroll frame).
- **Text inputs & forms:** `TextInput` and `TextArea` wrap `rune::TextEdit` (single-line,
  auto-growing, or scrolling; rich `Mark`s, `Mark::Pill` chips, line fills, `.plain()` composer
  mode, `.read_only(true)`, and `on_change` / `on_submit` / `on_blur` hooks; see
  [`crates/rune-kit/examples/rich_editor.rs`](examples/rich_editor.rs)). Multi-line layout does
  not imply newline insertion on Return: `TextArea` defaults to submit-on-Return for chat
  composers, so document editors should opt in with `.return_inserts_newline(true)`. Wrap inputs or `Select` in `Field` for a
  visible label, wrapped `.prefix()` / `.suffix()` help text, and assertive `.error()` / `.error_opt()` validation messages (passing `.label(..)`
  on the inner editor for screen readers; prefer `Field` + `TextInput` over legacy `TextField`).
- **Overlays & menus:** `Dialog` (modal or non-modal, pinned footer band, draggable header, and corner resizing), `Popover`, `HoverCard` (all 12 Floating UI `Placement`s),
  `Select`, `Combobox` / `PopupList` (virtualized fuzzy-filtered listboxes), `Menu` and
  `context_menu` (checkbox/radio items, nested `on_submenu` WAI-ARIA navigation, viewport-clamped
  scrolling, `Menu::from_popup_menu`), `Tooltip`, and `Toast` / `ToastRegion`.
- **App shell (`rune_kit::shell`):** `SplitView`, `Sidebar` (`SidebarSection`, `SidebarRow` with
  inline rename and spring drag `Reorder`, `Sidebar::virtual_rows`, `SidebarPeek`,
  `SidebarToggle`), `Toolbar`, and full-window `Page` sharing traffic-light insets and drag bands
  (`cargo run -p rune-kit --example shell`).

![rich editor](../../demo/kit/rich-editor.png)
![The shell, light](../../demo/kit/shell-light.png)

- **Tree and Table:** virtualized single-tab-stop controls with state-owned cursors and ARIA
  `tree` / `grid` semantics. `Tree` + `FileTree` collapse single-child folder chains, filter
  ancestors, lazy-load branches, and scroll 50k nodes at ~0.4 ms p50 (`--example tree`). `Table`
  + `TableState` support sticky resizable/reorderable headers (`TableColumn::label` for icon
  headers), sorting, `scroll_bar(true)`, `selectable_cells(true)`, `scroll_wide(true)` with
  sideways arrow keys, `frozen_columns`, and `virtual_columns` across 100k+ rows (`--example table`).
- **Markdown (feature `markdown`):** streaming-friendly CommonMark + GFM tables (`Markdown::new`),
  cross-block `selectable(true)` copy, `markdown::find` byte-range highlights, `MissingImage`
  fallback modes, `diff` fences, optional 80-language build-time syntax highlighting via
  `rune_kit::syntax` (default feature `syntax`, `rune-highlights`), and 17 native diagram types via
  `mermaid` fences (feature `mermaid`,
  `rune-mermaid`).
- **Subtitles (feature `subtitles`, opt-in outside `default`/`studio`):** `SubtitleOverlay` and
  `SubtitleOverlayStyle` render active `rune::SubtitleCue` slices (ASS/SSA and WebVTT) over
  `El::video` with `PlayRes` scaling, layer ordering, alignment/margins, `\pos`/`\move`, `\fad`,
  `\k` syllable-step karaoke, per-run stroke/shadow, and opaque boxes without an internal timer
  (enables `rune/media`).
- **Diff (`rune_kit::diff`):** `diff::parse` and `FileDiff::from_texts` feed a virtualized
  `DiffView` supporting unified and split modes (wrapped via `set_wrap(true)` or unwrapped with
  horizontal `scroll_bar(true)`), word-level highlights, syntax colouring, expandable context
  folds, sticky file headers, line-range selection, and inline review annotations
  (`cargo run -p rune-kit --example diff`).

![split diff](../../demo/kit/diff-split-dark.png)

### Accessibility

Every component populates Rune's accessibility tree (see "Accessibility" in
[`crates/rune/README.md`](../rune/README.md)): role, accessible name (visible label, inner text,
or explicit `.label(..)` / `.help(..)` on icon buttons and editors), numeric/choice values,
expanded/checked/selected/modal states, and live regions for errors, badges, and toasts.
`tests/a11y` verifies component trees against goldens in `tests/a11y/golden/` (`RUNE_BLESS=1`
updates them).

## Third-party component libraries

External component and theme crates can build on `rune`, `rune-headless`, and `rune-kit-core` without forking `Kit` or patching Rune:

- **Pre-1.0 posture:** Rune is pre-1.0. Pin a `dev` git revision (recommended) or an exact `=0.0.0-dev.N` crates.io snapshot (`rune-ui`, `rune-ui-headless`, `rune-ui-kit-core`, `rune-ui-kit`, `rune-ui-register`) along with the matching workspace `[patch.crates-io]` block.
- **Typed token extensions (`KitExt`):** Implement `rune_kit_core::KitExt` (re-exported as `rune_kit::KitExt`) on your library's token struct so components read defaults via `kit.ext::<MyTokens>()` and apps or themes override them via `kit.with_ext(...)`, `kit.set_ext(...)`, or `KitTheme::with_ext(...)`. Because `rune-kit` re-exports `rune-kit-core`'s canonical `Kit`, `TypeId`s match across both crates.
- **Forward-compatible `Kit` construction:** `Kit` stays an open struct (no `#[non_exhaustive]`) so themes can set fields directly. Derive a complete kit with `Kit::from_palette(PaletteSeed { bg, fg, accent })` or use struct update syntax `Kit { c, radius, ..Kit::neutral(dark) }.with_ext(...)` so future fields added to `Kit` inherit sensible defaults without breaking external themes.
- **CLI extensions (`rune-<name>`):** Like Cargo, `rune-cli` dispatches unknown subcommands to `rune-<name>` binaries on `PATH` (or `$CARGO_HOME/bin` / `~/.cargo/bin`), discovers them in `rune --list`, forwards arguments verbatim, and exports `RUNE_CLI_VERSION` and `RUNE_PINNED_REV`. Component registries and generators can ship as standalone `rune-<name>` tools.
- **Headless testing:** Test component behaviour and accessibility without opening a GPU window by driving `rune::Runtime` off-screen (`rt.frame(...)`, `rt.accessibility_json()`, scripted pointer/keyboard input) alongside `rune-headless` state machines and placement primitives.

## Checking against Storybook

```sh
OPENCODE=<path/to/opencode> scripts/kit-diff.py [--only button,switch] [--schemes light]
```

Renders matching `kit-gallery` scenes and Playwright Storybook stories at 2× into
`perf/kit-diff/<story>/<scheme>/` (`web.png`, `rune.png`, `diff.png`, `side.png`, `report.md`).
Regenerate `themes/opencode` from Storybook with:

```sh
OPENCODE=<path/to/opencode> node themes/opencode/tools/theme.mjs > themes/opencode/assets/theme.json
python3 themes/opencode/tools/icons.py "$OPENCODE/packages/ui/src/icons" > themes/opencode/src/icons.rs
```

Intentional differences vs Linux headless Chromium:

- **Glyph advances & hinting:** Parley retains fractional advances (Chromium on Linux rounds per
  glyph), and `WindfoilChromium` uses quarter-pixel GPU outline box coverage rather than FreeType
  whole-pixel `hintslight`.
- **Motion & chrome:** transitions run on analytic springs (static poses under Reduce Motion);
  textarea resize grips and hover-card trigger underlines are omitted.
