//! Compatibility shim re-exporting [`rune_runtime_a11y::a11y`] and mounting retained
//! host-integrated unit tests.
//!
//! # Screen-reader presentation
//!
//! Read [`Cx::system_screen_reader`](crate::Cx::system_screen_reader) inside views (and
//! [`Tx::system_screen_reader`](crate::Tx::system_screen_reader) inside handlers) to structure
//! app-level reader-mode transcripts without reacting to non-screen-reader accessibility clients:
//!
//! ```
//! use rune::{Cx, El, Env, Runtime, col, el, text};
//!
//! fn view(_: &(), cx: &mut Cx<()>) -> El {
//!     let reader = cx.system_screen_reader();
//!     cx.reduced_motion(reader || cx.system_reduced_motion());
//!     col()
//!         .role("log")
//!         .child(text("Session").role("heading").level(1))
//!         .child(el().role("article").child(text(if reader { "Plain" } else { "Rich" })))
//! }
//!
//! let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
//! rt.frame(0.0);
//! assert!(!rt.system_screen_reader());
//! rt.set_system_screen_reader(true);
//! assert!(rt.system_screen_reader());
//! ```

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime_a11y::a11y::*;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_runtime_a11y::a11y_ext;
