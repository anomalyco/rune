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

#[cfg(feature = "runtime")]
mod absent;
#[cfg(feature = "runtime")]
pub mod bridge;
#[cfg(feature = "runtime")]
mod card;
#[cfg(feature = "runtime")]
mod data;
mod error;
#[cfg(feature = "runtime")]
mod functions;
#[cfg(feature = "runtime")]
mod handle;
#[cfg(feature = "runtime")]
mod lifecycle;
#[cfg(feature = "runtime")]
mod options;
#[cfg(test)]
mod prelude_tests;
#[cfg(feature = "runtime")]
mod require;
#[cfg(feature = "runtime")]
mod script;
#[cfg(feature = "runtime")]
mod scroll;
#[cfg(feature = "runtime")]
mod signal;
mod sources;
#[cfg(feature = "runtime")]
mod task;
#[cfg(feature = "compiler")]
mod transform;
#[cfg(feature = "runtime")]
mod ui;
#[cfg(feature = "runtime")]
mod vm;
#[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
mod watch;
#[cfg(feature = "runtime")]
mod workers;

#[cfg(feature = "runtime")]
pub use bridge::DirectArgs;
#[cfg(feature = "runtime")]
pub use bridge::FnHandle;
#[cfg(feature = "runtime")]
pub use bridge::HostCtx;
#[cfg(feature = "runtime")]
pub use bridge::Key;
#[cfg(feature = "runtime")]
pub use bridge::Session;
#[cfg(feature = "runtime")]
pub use bridge::Val;
#[cfg(feature = "runtime")]
pub use bridge::ValHandle;
#[cfg(feature = "runtime")]
pub use bridge::key_pool_retained_bytes;
#[cfg(feature = "runtime")]
pub use data::Data;
pub use error::ErrorKind;
#[cfg(feature = "runtime")]
pub use error::JsError;
#[cfg(feature = "runtime")]
pub use error::JsResult;
pub use error::ScriptError;
#[cfg(feature = "runtime")]
pub use handle::JsFn;
#[cfg(feature = "runtime")]
pub use handle::JsObj;
#[cfg(feature = "runtime")]
pub use handle::JsVal;
#[cfg(feature = "runtime")]
pub use handle::Record;
#[cfg(feature = "runtime")]
pub use options::EventRouter;
#[cfg(feature = "runtime")]
pub use options::RoutedEvent;
#[cfg(feature = "runtime")]
pub use options::PollBudget;
#[cfg(feature = "runtime")]
pub use options::ScriptOptions;
#[cfg(feature = "runtime")]
pub use options::ScrollWrap;
#[cfg(feature = "runtime")]
pub use options::Shadows;
pub use psychoscript;
#[cfg(feature = "runtime")]
pub use psychoscript::AllocatedBytes;
#[cfg(feature = "runtime")]
pub use script::LogLevel;
#[cfg(feature = "runtime")]
pub use script::LogLine;
#[cfg(feature = "runtime")]
pub use script::Metrics;
#[cfg(feature = "runtime")]
pub use script::Reload;
#[cfg(feature = "runtime")]
pub use script::Script;
pub use sources::Compiled;
pub use sources::ENTRY;
pub use sources::ENTRY_JSX;
pub use sources::ENTRY_TS;
pub use sources::ENTRY_TSX;
pub use sources::Sources;
#[cfg(feature = "compiler")]
pub use sources::precompile_module;
#[cfg(feature = "compiler")]
pub use sources::precompile_module_stripped;
#[cfg(feature = "runtime")]
pub use ui::Palette;
#[cfg(feature = "runtime")]
pub use ui::default_palette;
#[cfg(feature = "runtime")]
pub use ui::host::Handler;
#[cfg(feature = "runtime")]
pub use ui::host::HostNode;
#[cfg(feature = "runtime")]
pub use ui::host::Invoker;
#[cfg(feature = "runtime")]
pub use ui::host::NodeArgs;
#[cfg(feature = "runtime")]
pub use ui::host::Press;
#[cfg(feature = "runtime")]
pub use ui::host::Prop;
#[cfg(feature = "runtime")]
pub use ui::props::prop_names;
#[cfg(feature = "runtime")]
pub use vm::Host;
#[cfg(feature = "runtime")]
pub use vm::boot_image_retained_bytes;
#[cfg(feature = "runtime")]
pub use vm::boot_image_retained_bytes_dedup;
#[cfg(feature = "runtime")]
pub use workers::BudgetExceeded;
#[cfg(feature = "runtime")]
pub use workers::CompleteError;
#[cfg(feature = "runtime")]
pub use workers::Completer;
#[cfg(feature = "runtime")]
pub use workers::CompletionLimits;
#[cfg(feature = "runtime")]
pub use workers::CompletionUsage;
#[cfg(feature = "runtime")]
pub use workers::spawn_blocking;
