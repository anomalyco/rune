//! Host-owned shared-state defaults, shared window builders, [`HostRuntime`], and headless multi-window and lifecycle
//! attachments for [`crate::App`] and [`crate::Runtime`].
//!
//! Keeps host types (`App`, `SharedWindowSpec`, `AnyWindowSpec`, `WindowHandle`,
//! `app::Shared`, `quit::CleanupBarrier`) out of `crate::runtime::shared_state`. Inherent
//! `impl<S: 'static> Runtime<S>` entrypoints remain in `crate::runtime::api::host_ext` so
//! extracting `rune-runtime` avoids `E0116` coherence violations.

mod defaults;
mod headless;
mod headless_lifecycle;
mod host_runtime;
mod window_parts;

pub(crate) use defaults::SharedWindowDefaults;
pub(crate) use headless::HeadlessSharedState;
pub(crate) use headless_lifecycle::HeadlessLifecycle;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use host_runtime::HostRuntime;
#[cfg_attr(
    any(
        target_arch = "wasm32",
        all(
            target_os = "ios",
            not(any(feature = "devtools", feature = "tooling", test))
        ),
    ),
    allow(unused_imports)
)]
pub(crate) use window_parts::shared_runtime_for_spec;
