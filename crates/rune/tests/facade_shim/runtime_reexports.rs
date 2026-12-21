// Full `crate::runtime` re-exports mirroring `crates/rune/src/runtime.rs` under `cfg(test)`,
// including `web_runtime` and `paint_ext::*` which are absent from non-test `rune`.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::runtime::*;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::paint;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::paint_probe;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::text_fill;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::paint_ext;
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_a11y;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_export;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_runtime;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::web_ext;
