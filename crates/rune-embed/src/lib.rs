//! External-runtime embedding API for driving a retained Rune element tree from outside Rust, on
//! both desktop and the web (`wasm32`).
//!
//! Instead of rebuilding a full JSON tree every commit, callers maintain flat numeric [`NodeId`]s
//! inside a [`TreeStore`] and send incremental [`Patch`] operations (`Create`, `PatchProps`,
//! `SetText`, `SetValue`, `InsertChild`, `MoveChild`, `RemoveChild`, `SetChildren`, `Remove`,
//! `WantRects`, `Focus`, `Blur`, `ScrollTo`, `ScrollIntoView`), or replace the whole tree with
//! [`TreeSpec`].
//!
//! Unchanged subtrees without live [`NodeKind::TextInput`] descendants reuse cached [`rune::El`]
//! trees automatically through [`rune::memo::memo_with_hash`] via O(depth) `subtree_version`
//! propagation. Controlled text inputs keep their live [`rune::TextEdit`] state (caret, selection,
//! focus, undo history, IME composition) and stamp every user edit with a monotonic `seq` counter
//! so stale round-trip echoes (`ack_seq < seq`) never overwrite newer typing.
//!
//! # Hosting modes
//!
//! - **Desktop window:** [`build_app`] returns `(rune::App<EmbedState>, EmbedHandle)`. Run `app`
//!   on the UI thread while another thread (or NDJSON stdio reader using [`dispatch_ndjson_line`])
//!   drives [`EmbedHandle`].
//! - **Raw native window / plugin:** pair [`embed_spec`] and [`EmbedState::new`] directly with
//!   `rune::embed::LayerHost`.
//! - **Web (`wasm32`) multi-canvas islands:** [`mount_canvas`] mounts an independent island into
//!   `<canvas id="…">` via `rune::web::mount_island`, sharing the page's event loop and WebGPU
//!   device; with `--features wasm`, [`JsEmbedHost`] exposes `wasm-bindgen` bindings to JavaScript.
//! - **Headless / synchronous:** [`HeadlessEmbed`] drives a [`rune::Runtime<EmbedState>`] with no
//!   GPU or windowing for deterministic tests and layout inspection.

#![forbid(unsafe_code)]

mod events;
mod headless;
mod host;
#[cfg(feature = "json")]
mod json;
mod props;
mod store;
mod types;
mod view;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
mod wasm;

#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod store_tests;

pub use headless::HeadlessEmbed;
pub use host::EmbedHandle;
pub use host::EmbedOptions;
pub use host::EmbedState;
pub use host::build_app;
pub use host::embed_spec;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use host::mount_canvas;
#[cfg(feature = "json")]
pub use json::dispatch_ndjson_line;
#[cfg(feature = "json")]
pub use json::encode_event_json;
#[cfg(feature = "json")]
pub use json::encode_events_json;
#[cfg(feature = "json")]
pub use json::parse_command_json;
#[cfg(feature = "json")]
pub use json::parse_patch_json;
#[cfg(feature = "json")]
pub use json::parse_tree_json;
pub use props::NodeProps;
pub use props::PropChange;
pub use props::PropsPatch;
pub use store::TreeStore;
pub use types::ClipMode;
pub use types::ColorSpec;
pub use types::CursorKind;
pub use types::EmbedEvent;
pub use types::HostCommand;
pub use types::InputModeKind;
pub use types::ItemsAlign;
pub use types::Justify;
pub use types::Limits;
pub use types::NodeId;
pub use types::NodeKind;
pub use types::Patch;
pub use types::PatchError;
pub use types::RoleKind;
pub use types::ScrollMode;
pub use types::TextAlign;
pub use types::TreeOp;
pub use types::TreeSpec;
pub use view::embed_view;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
pub use wasm::JsEmbedHost;
