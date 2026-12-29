//! Host-owned shared-state defaults, shared window builders, [`HostRuntime`], and headless multi-window and lifecycle
//! attachments for [`crate::App`] and [`crate::Runtime`].
//!
//! Keeps host types (`App`, `SharedWindowSpec`, `AnyWindowSpec`, `WindowHandle`,
//! `app::Shared`, `quit::CleanupBarrier`) out of `crate::runtime::shared_state`. Inherent
//! `impl<S: 'static> Runtime<S>` entrypoints remain in `crate::runtime::api::host_ext` so
//! extracting `rune-runtime` avoids `E0116` coherence violations.

mod defaults;
#[doc(hidden)] pub mod headless;
#[doc(hidden)] pub mod headless_lifecycle;
mod host_runtime;
#[doc(hidden)] pub mod window_parts;

#[doc(hidden)] pub use defaults::{SharedPeerGuard, SharedWindowDefaults};
#[doc(hidden)] pub use headless::HeadlessSharedState;
#[doc(hidden)] pub use headless_lifecycle::HeadlessLifecycle;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use host_runtime::HostRuntime;
#[cfg_attr(
    any(
        target_arch = "wasm32",
        all(
            target_os = "ios",
            not(any(feature = "devtools", feature = "tooling", test, feature = "test-hooks"))
        ),
    ),
    allow(unused_imports)
)]
#[doc(hidden)] pub use window_parts::shared_runtime_for_spec;
