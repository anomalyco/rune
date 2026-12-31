# rune-psychoscript

Pure-Rust JavaScript (PsychoScript) scripts that build Rune UI. A `Script` is one sandboxed
PsychoScript VM: its `init.js` exports a module whose `render(view)` builds nodes with `@rune/ui`,
straight into `rune::El`s.

```rust,no_run
use rune::{Cx, El, Tx, Waker};
use rune_psychoscript::{Script, Sources};

struct State { script: Script }

fn view(s: &State, cx: &mut Cx<State>) -> El { s.script.view(cx) }
fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool { s.script.poll(now, tx) }
fn setup(s: &mut State, waker: Waker) { s.script.set_waker(waker) }

fn make() -> std::io::Result<Script> {
    let script = Script::new("panel", Sources::from_dir("scripts/panel")?);
    // With the `watch` feature: `script.watch("scripts/panel")?;`
    Ok(script)
}
```

```js
const ui = require("@rune/ui");
let count = 0;
module.exports = {
    render(view) {
        return ui.col({ pad: 16, gap: 8 }, [
            ui.text(`Pressed ${count} times`),
            ui.row(
                {
                    key: "inc", px: 10, py: 4, radius: 6, fill: "control-off",
                    onPress() { count += 1; },
                },
                ["Press"],
            ),
        ]);
    },
};
```

## Host API

| Call | What it does |
| --- | --- |
| `Script::new(name, sources)`, `Script::with_options(..)` | Compiles and starts a script. One that fails to start still renders, as an error card. |
| `ScriptOptions::new().palette(..).setup(..).node(..).time_limit(..).memory_limit(..).on_log(..)` | Colour names, host bindings for each new VM, host-built `ui.*` nodes, the per-entry time budget (250 ms), the heap limit (64 MB), and a log sink. |
| `ScriptOptions::start(..).around(..).around_read(..).shadows(..).scroll_wrap(..).text(..)` | A hook that runs with each new VM and the exports value its entry returned; hooks around entries from the UI with the app's state and transaction; elevation shadows; an optional wrapper for scrollable `scrollX`/`scrollY`/`virtualList` viewports (for example host scrollbars); the base text style and the weights `regular`..`bold` name. |
| `Sources::entry(path)` | Starts from another module than `init.js` (`app.js` beside it). |
| `script.render_fn(id, version, dark, f, args)`, `script.try_render_fn(dark, f, args)`, `script.error_card(err, dark)`, `script.spawn_fn(f, args, tx)`, `script.eval_fn(f, args)` | Functions a script handed the host: render one as a memoized surface or once uncached as `Result<Option<El>, ScriptError>` (`Ok(None)` for `null`/`undefined` with cached absence on `render_fn`, `Ok(Some(el))` for a node or empty fragment, `Err(err)` on failure; call `error_card` for Rune's built-in error card), run one as a task, or call one at once. `script.version()` moves whenever script code runs. |
| `script.view(cx)`, `script.view_with_salt(cx, extra_salt)`, `script.surface(cx, name)`, `script.surface_with_salt(cx, name, extra_salt)` | The module's `render(view)` (or `name(view)`), memoized on the script's version, dark appearance, `Cx::is_reduced_motion()`, and optional `extra_salt`: a view rebuilt for other reasons reuses it without entering the VM. Pass a host-state hash (such as a `TextEdit` hash) to `*_with_salt` to invalidate just that surface without flushing inner `view.Memo` or frozen template caches. Host nodes read the same flags via `NodeArgs::dark()` and `NodeArgs::reduced_motion()`. |
| `script.set_reduced_motion(on)`, `script.reduced_motion()` | Forces reduced motion for this script (ORed with `Cx::is_reduced_motion()`), dropping `enter`, `exit` other than `none`, and `layout` and rebuilding every memo when the effective reduced-motion state changes. |
| `script.poll(now, tx)` | Runs finished host calls, due `task.wait`/`task.delay` deadlines and deferred tasks, then arms `Tx::wake_after` for the next deadline. With nothing due it never enters the VM. |
| `script.set_frame_clock(now)` | Sets the scheduler's frame clock to `now` (seconds) without running JS callbacks and sticky-enables authoritative host-clock mode, turning off wall-time interpolation across polls, entries, prewarmed spares, and VM reloads. Non-finite values are ignored. |
| `script.reload(sources)`, `script.watch(dir)` | Hot reload: the new VM gets `loadHotState(saveHotState())`. A compile or start error keeps the running VM. |
| `script.fire(name, data)`, `script.call(name, data)`, `script.query(name, data)` | Fires a host signal; runs an export as a task; calls an export and returns its result. |
| `Host::signal`, `Host::script_signal`, `Host::async_function`, `Host::register_module`, `Host::global` | What `ScriptOptions::setup` binds. An async function returns a JS `Promise` settled by a `Completer` from any thread; `spawn_blocking` runs work off the UI thread. |
| `script.error()`, `script.log()`, `script.metrics()`, `script.memory()` | Why it stopped, recent `console` / error lines, VM entries and time, and live reachable heap bytes. |
| `Data`, `Data::decode` (`serde` feature) | Plain values across the VM boundary. Whole numbers are `Data::Integer` and decode into `i64` fields on every target. |

## In JavaScript

- **`@rune/ui`**: `row`, `col`, `box`, `spacer`, `text(content, props)`, `rich(items, props?)`, `virtualList`, `each`,
  `hex`. Containers take `(props, children)`; a string child is text, and `null`, `undefined`, or `false`
  children are skipped. A props object frozen with `Object.freeze` is decoded once per VM and its
  node copied after that; a node whose props are partly its own takes the frozen style first and
  a small object of its own after it (`ui.row(ROW, { key: id }, children)`,
  `ui.text(words, LABEL, { color: ink })`, host nodes too), and only that object is decoded.
  Values after a text's props fill `{1}`, `{2}`... in its content (`ui.text("{1} / {2}", VALUE, read, write)`).
  `ui.rich(items, props?)` builds inline rich text (`El::spans`, `El::strikes`, `El::link`) from an array of strings,
  numbers, `null`/`undefined`/`false` (skipped), or objects `{ text, color?, bold?, weight?, italic?, mono?, size?, underline?, strike?, href? }`.
- **Props**: `key`, `w`/`h` (points, `"full"`, or a non-negative CSS percentage string such as `"40%"`), `minW`..`maxH`, `grow`, `shrink`, `cols`, `aspect`, `pad`, `px`..`pl`, `m`..`ml`, `gap`, `align`, `justify`, `center`, `wrap`, `fill`, `hover`, `press`, `border`, `borderWidth`, `outline`, `outlineWidth`, `radius`, `clip`, `scrollY`, `scrollX`, `stickBottom`, `onScroll`, `opacity`, `pressScale`, `scale`, `rotate`, `origin`, `offset`, `raise`, `pressOffset`, `bounce`, `loop` (`"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, `"blink:<s>:<low>"`, each optionally ending `":essential"` to keep running under reduced motion), `gradient` (2 to 16 colours with `angle`, `radial`, `cx`, `cy`), `matched`, `matchedCrop`, `enter`/`exit`, `layout`, `dragAxis`, `role`, `label`, `help`, `helpSide`, `helpOpen`, `dir`, `cursor`, `hit`, `pin`, `corners`, `shadow`, `selected`, `focusable`, `disabled`, `hoverTransition` (`"default"`, `"instant"`, or seconds `0..=60`), `hoverGroup`, `hoverGroupColor`, `revealOnHover`, `onPress`, `onMiddlePress`, `onDrag`, `onLink`, `menuTrigger`, `onHover`, and for text `size`, `weight`, `lineHeight`, `tracking`, `color`, `mono`, `tabular`, `noWrap`, `truncate`, `fadeOut`, `maxLines`, `selectable`, `textAlign`.
- **`view.Memo(key, version, build)`** reuses the subtree while `version` is unchanged (and neither `view.dark` nor `view.reducedMotion` flipped), without calling `build`. **`view.dark`** and **`view.reducedMotion`** expose the host's appearance and reduced-motion state. **`view.Handler(fn)`** returns `fn`; handlers run as tasks and receive a `UiEvent`.
- **`ui.each(items, key, version, build)`** returns `build(item, index)` (0-based) for each item, memoized per item.
- **`ui.virtualList({ count, estimatedRowHeight, version, renderRow, rowKey?, rowVersions?, onVisibleRows?, onScroll?, scrollToIndex?, gap?, scrollY? })`** wraps `El::virtual_rows` with 0-based JS indices (`0..count`).
- **`task` & JS timers**: `task` (`spawn`, `defer`, `delay`, `wait` returning `Promise<number>`, `cancel`) plus standard `setTimeout`, `clearTimeout`, `setInterval`, and `clearInterval` (milliseconds), all driven by the frame clock `poll` receives.
- **Signals**: a host's `Signal` has `Connect`, `Once` and `Wait` (returns a `Promise`); a `ScriptSignal` (`require("@rune/signal").new()`) adds `Fire` and `Version`.
- **`require`**: CommonJS module loading strictly confined to the script's folder (`@self/...`, `./...`, `../...`, plus built-in `@rune/ui`, `@rune/signal`, and host-registered modules), with module caching and cycle detection.

## Platforms

Pure Rust everywhere — no C or C++ compiler on native platforms and no WASI SDK on
`wasm32-unknown-unknown`. Build `examples/psychoscript-panel` for the web directly with
`scripts/web-build.sh psychoscript-panel`.

## Example

`examples/psychoscript-panel`: a header, a pulse driven by `await task.wait(...)`, a signal, a
1,000-row virtual list, and a **Props** showcase (`--scene props`).
`cargo run -p psychoscript-panel --bin psychoscript-panel` (or `-- --scene props --snap target/psychoscript-panel-props.png`);
`cargo run -p psychoscript-panel --bin psychoscript-bench --profile perf` measures idle frames, memo hits, a 20-row rebuild, list scrolling, and hot reload.