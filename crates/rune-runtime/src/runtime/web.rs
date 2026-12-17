//! Core web page-band geometry, static-HTML export PODs, and `WEB_HOOK` dispatch kept inside
//! `rune-runtime` so the browser DOM accessibility mirror, static HTML/CSS exporter, and browser
//! input bridge live in `rune-runtime-a11y`.

#![forbid(unsafe_code)]

#[cfg(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
))]
use super::*;

#[doc(hidden)]
pub mod hooks;

#[cfg(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
))]
#[doc(hidden)]
pub mod page;

#[cfg(not(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
)))]
#[doc(hidden)]
pub mod page {
    use crate::runtime::{Inh, RuntimeCore};

    /// Placeholder for `HostState::page` (always `None` on native builds without `headless`).
    #[derive(Clone, Copy, Debug, Default)]
    #[allow(dead_code)]
    #[doc(hidden)]
    pub struct Page {
        /// Kept so `wakes::cx_window_size` compiles without an extra `#[cfg]`; never populated.
        pub view: f32,
    }

    impl RuntimeCore {
        #[inline]
        #[doc(hidden)]
        pub fn page_scroll_y(&self) -> f32 {
            0.0
        }

        #[inline]
        #[doc(hidden)]
        pub fn page_window(&self) -> (f32, f32) {
            (0.0, self.viewport.1)
        }

        #[inline]
        #[doc(hidden)]
        pub fn root_y_offset(&self) -> f32 {
            self.fit_anchor_offset()
        }

        #[inline]
        #[doc(hidden)]
        pub fn target_box_in_window(&self, i: usize) -> [f32; 4] {
            let t = self.tree.nodes[i].target;
            let dy = self.root_y_offset();
            [t[0], t[1] + dy, t[2], t[3] + dy]
        }

        #[inline]
        #[doc(hidden)]
        pub fn target_rect_in_window(&self, i: usize) -> [f32; 4] {
            let t = self.target_box_in_window(i);
            [t[0], t[1], t[2] - t[0], t[3] - t[1]]
        }

        #[inline]
        #[doc(hidden)]
        pub fn root_inh(&self) -> Inh {
            let mut inh = Inh::default();
            let dy = self.root_y_offset();
            inh.dy = dy;
            inh.scroll_rigid(1, dy);
            inh
        }

        #[inline]
        #[doc(hidden)]
        pub fn page_offset(&self) -> f32 {
            0.0
        }
    }
}

#[doc(hidden)]
pub mod export {
    pub use super::hooks::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    #[doc(hidden)]
    #[allow(unused_imports)]
    pub use super::hooks::{ExportNode, StaticHtmlReadFn, dispatch_static_html_snapshot};
}
