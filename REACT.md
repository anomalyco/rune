# Migrating a React app to Rune

This guide maps React patterns to their Rune equivalents and flags the habits that fail silently when porting a React codebase one surface at a time.

For a side-by-side port you can run and test headlessly, see [`examples/react-port`](examples/react-port) (`react/App.tsx` beside `src/lib.rs` and `tests/port.rs`). For Rune on its own terms, see [`crates/rune/README.md`](crates/rune/README.md) and [`ARCHITECTURE.md`](ARCHITECTURE.md).

## Mental model in 30 seconds

- **One owned state `S`, one pure view `fn(&S, &mut Cx<S>) -> El`.** Components do not own local hook instances or mount lifecycles; they are plain Rust functions returning `El`.
- **Handlers mutate `&mut S` directly.** `.on_press(|s: &mut S, tx: &mut Tx| ..)` runs between frames, re-runs `view`, and retargets springs.
- **Retained identity lives on `.key(..)`.** Focus, scroll offsets, text-field state, presence transitions, and spring tracks attach to element keys across commits.
- **Zero work at rest.** Hover/press styling paints without rebuilding `view`, and `poll` must return `true` only when visible state actually changed.

## Concept map

| React | Rune | Where to look |
| --- | --- | --- |
| Component + props | Plain `fn(&S, &mut Cx<S>) -> El` or helper `fn(..) -> El`; no instances, no lifecycle | [Views, state, and background work](crates/rune/README.md#views-state-and-background-work) |
| `useState` / `useReducer` | Fields on app state `S`; handlers take `&mut S` (`.on_press(\|s, tx\| ..)`); a reducer is a `fn apply(&mut S, Action, &mut Tx)` called by handlers | [`el/handlers.rs`](crates/rune-el/src/el/handlers.rs) |
| `useEffect`, data fetching, timers | `App::on_ready` for startup work after frame 1; `AppSpec.poll` (runs at frame start, returns `true` only when state changed); `rune::Latest<T>` for latest-wins queries; `rune::task::spawn` / `serve`; `AppHandle::update` / `update_if` from worker threads | [`tooling.rs`](crates/rune/src/tooling.rs), [`latest.rs`](crates/rune-core/src/latest.rs), [`app/handle.rs`](crates/rune-host/src/app/handle.rs), [`examples/fetch`](examples/fetch) |
| `useContext` / Provider | Pass `&S` (or a `Theme` / config struct) down as function arguments; nothing to subscribe to | [`crates/rune/README.md`](crates/rune/README.md#views-state-and-background-work) |
| `key` on list items & virtualization | `.key(..)` on every sibling row; `El::virtual_rows` for long vertical/horizontal lists and `El::virtual_items` for 2D canvases | [`el/virtual_rows/builders.rs`](crates/rune-el/src/el/virtual_rows/builders.rs), [`el/items.rs`](crates/rune-el/src/el/items.rs) |
| `React.memo` / `useMemo` | `rune::memo(id, version, \|\| El)` with an explicit `Hash` version, or `Tracked<T>` + `region` / `Selector<T>` for signal-like tracked reads | [`memo.rs`](crates/rune/src/memo.rs), [Derived data and reactive regions](crates/rune/README.md#derived-data-and-reactive-regions) |
| `useRef().focus()`, `scrollIntoView` | `Tx::focus(key, ring)`, `Tx::return_focus(key, ring)`, `Tx::scroll_into_view(key)` (and `scroll_into_view_in`, `scroll_center`) | [`el/tx/focus.rs`](crates/rune-el/src/el/tx/focus.rs), [`el/tx/scroll.rs`](crates/rune-el/src/el/tx/scroll.rs) |
| Portals, modals, popovers, tooltips | `.modal(click_outside, dismiss)` / `.modal_tx(..)`, `.on_escape(..)`, `.focus_return(trigger)`, `.autofocus()`, `.anchored(key, side, align, gap)` / `.anchored_fit(..)`, `.help(text)` | [`el/focus/modal.rs`](crates/rune-el/src/el/focus/modal.rs), [`el/anchor.rs`](crates/rune-el/src/el/anchor.rs), [`el/help.rs`](crates/rune-el/src/el/help.rs) |
| Controlled `<input>` + `onChange` / submit | `TextEdit` field on `S`, `text_input(&s.field, style)`, `.on_edit(\|s: &mut S\| &mut s.field)`, `.on_input_change(..)`, `.on_submit(..)`; see `rune-kit` for themed fields | [`el/input.rs`](crates/rune-el/src/el/input.rs), [`el/text/selection/field.rs`](crates/rune-el/src/el/text/selection/field.rs), [`crates/rune-kit`](crates/rune-kit/README.md) |
| `onKeyDown`, global hotkeys | `.on_key`, `.on_key_preview`, `.key_layer`, `App::on_key_capture`, `AppSpec.on_key` | [`el/focus.rs`](crates/rune-el/src/el/focus.rs), [Key routing](crates/rune/README.md#key-routing) |
| CSS / Flexbox / Tailwind | Builder methods over `rune-layout` Flexbox and CSS Grid (`row()`, `col()`, `grid()`, `.gap()`, `.padding()`, `.grow()`, `.shrink()`); hover and press paint via `.hover(..)` / `.hover_fill(..)` / `.press_fill(..)` without a view commit | [Layout rules](crates/rune/README.md#layout-rules), [`el/visuals/interaction.rs`](crates/rune-el/src/el/visuals/interaction.rs) |
| `display: none` | `El::hidden(true)` hides the subtree while keeping it mounted (preserving scroll, focus, and field state) | [`el/layout.rs`](crates/rune-el/src/el/layout.rs) |
| `aria-*`, `role`, `tabIndex`, live regions | `.role(..)`, `.label(..)`, `.key(..)` as automation ID, `.focusable(true)`, `.focus_group()` (+ `.focus_follows()`), `.focus_selected(..)`, `.invalid(..)`, `.described_by(..)`, `Tx::announce(text, LiveRegion::..)` | [`el/a11y/properties.rs`](crates/rune-el/src/el/a11y/properties.rs), [`el/focus.rs`](crates/rune-el/src/el/focus.rs), [`el/tx/window.rs`](crates/rune-el/src/el/tx/window.rs) |
| Jest + Testing Library | `Runtime::new(state, view, size, env)` or `App::headless_runtime`, `rt.click(key)`, `rt.find(key)`, `rt.key(..)`, `rt.accessibility_json()`, `rt.accessibility_action(..)`, `--snap` / `--tree` | [`runtime.rs`](crates/rune/src/runtime.rs), [`runtime/api/elements.rs`](crates/rune-runtime/src/runtime/api/elements.rs), [`runtime/api/a11y.rs`](crates/rune-runtime/src/runtime/api/a11y.rs) |
| Storybook | `AppSpec.scenes` + `--scene`, `App::playground` + `--playground` | [Agent tooling](crates/rune/README.md#agent-tooling), [`examples/playground`](examples/playground) |
| JSX as-is (escape hatch) | `rune-psychoscript`'s zero-build JSX/TSX runtime (`ui.h`, `ui.Fragment`) for script-driven panels | [`prelude.js`](crates/rune-psychoscript/src/prelude.js), [`examples/psychoscript-panel`](examples/psychoscript-panel) |

## Quick translations

### Component, props, and state (`useState` / `useReducer`)

In React, components hold local hook slots and trigger re-renders through setters. In Rune, state lives in `S` and event handlers mutate `&mut S` directly:

```rust
use rune::tok::{self, type_};
use rune::{Cx, El, Tx, col, el, text};

#[derive(Default)]
struct Counter {
    count: i32,
}

fn view(s: &Counter, cx: &mut Cx<Counter>) -> El {
    let t = tok::theme(cx.system_dark());
    col()
        .w_full().h_full().center().gap(12.0).fill(t.bg)
        .child(text(format!("Count: {}", s.count)).font(type_::TITLE).color(t.text))
        .child(
            el().key("increment")
                .role("button")
                .focusable(true)
                .press_on_return()
                .px(14.0).py(8.0).radius(8.0)
                .fill(t.card)
                .hover_fill(t.hover)
                .press_fill(t.press)
                .on_press(|s: &mut Counter, _tx: &mut Tx| s.count += 1)
                .child(text("Add one").font(type_::LABEL).color(t.text)),
        )
}
```

### Data fetching (`useEffect` + abort flag -> `App::on_ready` + `Latest<T>` + `poll`)

Start initial fetches in `App::on_ready` so frame 1 paints immediately (and headless `--snap` scenes stay deterministic). Use `rune::Latest<T>` so stale responses from superseded requests are dropped automatically:

```rust
use rune::{App, AppSpec, Latest, Tx};

struct State {
    items: Vec<String>,
    loader: Latest<Result<Vec<String>, String>>,
}

fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let Some(result) = s.loader.take() else { return false };
    if let Ok(items) = result {
        s.items = items;
    }
    tx.instant();
    true
}

// Wire once in startup:
// spec.setup = Some(|s: &mut State, waker| s.loader.set_waker(waker));
// spec.poll = Some(poll);
// let app = App::new(spec);
// let handle = app.handle();
// app.on_ready(move |_| handle.update(|s, _| s.loader.request((), |_| Ok(vec![])))).run();
```

### Controlled inputs, modals, and focus return

Store each field's `TextEdit` in `S`, bind it with `text_input(&s.title, style).on_edit(|s: &mut S| &mut s.title)`, and let `.modal_tx(..)` + `.on_escape(..)` + `.focus_return(trigger)` manage focus trapping, light dismiss, and focus restoration without refs. See [`examples/react-port/src/lib.rs`](examples/react-port/src/lib.rs) for the complete validated dialog and live-region announcement pattern.

## React habits that bite

Every item below fails silently or wastes frame budget when translated literally from React:

1. **Duplicate sibling keys are renamed, not rejected by default.** Two siblings with the same `.key(..)` get renamed `key#dupN` with a warning, breaking focus and animations. Enable `App::strict_keys(true)` (or `Runtime::strict_keys(true)` / `RUNE_STRICT_KEYS=1`) in tests to panic on collisions.
2. **Bare keys match window-wide.** `Tx::focus("save", true)` and `Runtime::find("save")` resolve to the first shown match in the window. Scope keys (`"modal/save"`, `"item-42"`) or pass `"parent/child"` paths when controls repeat across panels.
3. **`memo` has no exhaustive-deps lint.** Missing an input in `rune::memo(id, version, || ..)` produces a silently stale subtree. Run tests with `RUNE_VERIFY_MEMO=1` (or `rt.verify_memos(MemoVerifyMode::STRICT)`), or prefer `Tracked<T>` + `region` / `Selector<T>` so reads are recorded automatically.
4. **Reused `memo` subtrees keep their old closures.** Row handlers inside `memo` must capture stable IDs (like `item.id`), never `Vec` indices that shift when items above them are inserted, filtered, or deleted.
5. **Omitting an element unmounts its retained state.** Conditional rendering (`s.open.then(|| ..)`) resets scroll offset, focus, and field state when toggled off. For CSS `display: none` behavior that keeps state alive, use `El::hidden(true)`.
6. **Hover state in `S` commits on every pointer move.** Wiring `.on_hover_change` to a bool in `S` forces a full view commit on every hover transition. Use `.hover(..)`, `.hover_fill(..)`, `.hover_border(..)`, `.press_fill(..)`, or `.hover_group()` so visual feedback paints without rebuilding `view`.
7. **Always returning `true` from `poll` keeps the window awake.** Return `true` from `AppSpec.poll` only when visible state changed. Fence async replies with `Latest<T>`, `rune::machine::Attempt`, or a monotonically increasing request ID in `AppHandle::update_if` so late replies cannot overwrite newer state.
8. **Layout is `rune-layout` flex/grid, not browser CSS.**
   - Every element defaults to `flex-shrink: 0`.
   - A `.grow(1.0)` scroll container inside an auto-height flex column collapses to `0 pt` unless an ancestor has a bounded height (`.h(..)` or `.h_full()`) and every intermediate column sets `.min_h(0.0)`.
   - Text does not wrap unless `.wrap()` is set.
   - Borders paint inside the box and consume `0 pt` of layout space unless `.border_layout()` is set.
9. **`Cx::window_layout` re-runs `view` on every scroll frame.** Reading `cx.window_layout(key)` invalidates the view whenever scrolling moves the element past half a point. Prefer `cx.window_layout_with(key, |r| r[1] < 0.0)` for coarse predicates or `cx.layout_size(key)` when only dimensions matter.
10. **Focused buttons press on Space, not Return.** Rune follows AppKit by default: Return goes to `.default_button()`. Ported web `<button>` controls that expect Return to activate them while focused need `.press_on_return()` (or `.default_button()` for the primary form action).
11. **Focused text fields consume keys before `.on_key`.** While a `TextEdit` is focused, `.on_key` is skipped so typing reaches the editor. Shortcuts that must win while typing belong in `.on_key_preview(..)` or `App::on_key_capture`.
12. **Web builds have no system font discovery.** Symbol glyphs that render via desktop font fallback (`⌘`, `✕`, `▸`, `↻`) render as fallback boxes on the web unless bundled in `AppSpec.fonts` ([`WEB.md`](WEB.md#fonts-and-browser-input)). Draw UI icons as vector `Shape`s (`canvas(Shape::new().stroke_svg(..))`) or bundled SVG icons instead.

## Next step: read the side-by-side port

[`examples/react-port`](examples/react-port) implements the same small item inbox in both React (`react/App.tsx`) and Rune (`src/lib.rs`), along with Testing Library-style headless tests (`tests/port.rs`) and snapshot scenes:

```sh
cargo run -p react-port
cargo run -p react-port -- --scene modal --snap target/react-port-modal.png
cargo test -p react-port
```