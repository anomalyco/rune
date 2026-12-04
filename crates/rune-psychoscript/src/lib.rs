//! Pure-Rust PsychoScript (JavaScript) plugin engine for Rune UIs.
//!
//! A [`Script`] is one sandboxed PsychoScript VM whose `init.js` exports a module whose
//! `render(view)` builds `rune::El` nodes directly via `@rune/ui`:
//!
//! ```js
//! const ui = require("@rune/ui");
//! let count = 0;
//! module.exports = {
//!     render(view) {
//!         return ui.col({ pad: 16, gap: 8 }, [
//!             ui.text(`Pressed ${count} times`),
//!             ui.row(
//!                 {
//!                     key: "inc", px: 10, py: 4, radius: 6, fill: "control-off",
//!                     onPress() { count += 1; },
//!                 },
//!                 ["Press"],
//!             ),
//!         ]);
//!     },
//! };
//! ```
//!
//! - **Nodes** are built straight into `rune::El`s by direct host functions, with no intermediate
//!   virtual DOM or tree diff. `view.Memo(key, version, build)` reuses a subtree without calling
//!   `build`; `ui.virtualList` wraps `El::virtual_rows`, calling `renderRow(i)` only for rows
//!   entering the window.
//! - **`task` & JS timers** (`task.spawn`, `defer`, `delay`, `wait`, `cancel`, plus standard
//!   `setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`) run on the frame clock the app's
//!   `poll` receives, backed by native JS `Promise` / `async` / `await`; an idle script never
//!   enters its VM. A host's **`Signal`** has `Connect`, `Once` and `Wait`; a `ScriptSignal` adds
//!   `Fire` and `Version`. Connections run as tasks.
//! - **Errors never panic**: a failed render shows an error card, a failed task is logged, and a
//!   per-entry time slice stops any entry that exceeds its budget (250 ms by default).
//! - **Hot reload**: [`Script::reload`] (or `Script::watch` with the `watch` feature) swaps the
//!   VM, carrying `saveHotState()` into `loadHotState(state)`.
//! - **Pure Rust everywhere**: builds natively and for `wasm32-unknown-unknown` with no C/C++
//!   toolchain or WASI SDK.

#![forbid(unsafe_code)]

pub mod bridge;
mod card;
mod data;
mod error;
mod functions;
mod handle;
mod options;
mod require;
mod script;
mod scroll;
mod sources;
mod task;
mod transform;
mod ui;
mod vm;
#[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
mod watch;
mod workers;

pub use bridge::DirectArgs;
pub use bridge::FnHandle;
pub use bridge::HostCtx;
pub use bridge::Key;
pub use bridge::Session;
pub use bridge::Val;
pub use bridge::ValHandle;
pub use data::Data;
pub use error::ErrorKind;
pub use error::JsError;
pub use error::JsResult;
pub use error::ScriptError;
pub use handle::JsFn;
pub use handle::JsObj;
pub use handle::JsVal;
pub use handle::Record;
pub use options::EventRouter;
pub use options::RoutedEvent;
pub use options::ScriptOptions;
pub use options::Shadows;
pub use psychoscript;
pub use script::LogLevel;
pub use script::LogLine;
pub use script::Metrics;
pub use script::Reload;
pub use script::Script;
pub use sources::Compiled;
pub use sources::ENTRY;
pub use sources::ENTRY_JSX;
pub use sources::ENTRY_TS;
pub use sources::ENTRY_TSX;
pub use sources::Sources;
pub use sources::precompile_module;
pub use ui::Palette;
pub use ui::default_palette;
pub use ui::host::Handler;
pub use ui::host::HostNode;
pub use ui::host::NodeArgs;
pub use ui::host::Press;
pub use ui::host::Prop;
pub use ui::props::prop_names;
pub use vm::Host;
pub use workers::Completer;
pub use workers::spawn_blocking;
