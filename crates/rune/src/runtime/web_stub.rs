//! Thin compile-time stub for `runtime::web` on native builds compiled without `headless`
//! (and therefore without `devtools`, `tooling`, or `hot`).
//!
//! Keeps `RuntimeCore` and `Runtime` signatures, static HTML snapshot types, and root-offset
//! geometry helpers intact while skipping the browser DOM accessibility mirror, page-band
//! state machine, and static HTML/CSS exporter modules.

#![forbid(unsafe_code)]

mod a11y {
    use crate::runtime::RuntimeCore;

    impl RuntimeCore {
        /// Collect semantic DOM items for the current laid-out scene (empty without `headless`).
        #[cfg(feature = "json")]
        #[inline]
        pub fn a11y_json(&self) -> String {
            String::from("[]")
        }

        /// One-past-the-end index of `root`'s contiguous pre-order subtree.
        #[inline]
        #[allow(dead_code)]
        pub(crate) fn subtree_end(&self, root: usize) -> usize {
            self.tree.subtree_end(root) + 1
        }
    }
}

pub(crate) mod export {
    pub use rune_el::runtime::web_export::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };

    use crate::runtime::RuntimeCore;

    #[allow(dead_code)]
    pub(crate) struct ExportNode;

    #[inline]
    pub(crate) fn dispatch_static_html_snapshot(
        _rt: &RuntimeCore,
        _opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
        Err(StaticHtmlError::Empty)
    }

    impl RuntimeCore {
        #[inline]
        #[allow(dead_code)]
        pub(crate) fn export_nodes(&self) -> Vec<ExportNode> {
            Vec::new()
        }

        #[inline]
        pub(crate) fn snapshot_static_html(
            &self,
            _opts: StaticHtmlOptions,
        ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
            Err(StaticHtmlError::Empty)
        }
    }
}

pub(crate) mod page {
    use crate::runtime::{Inh, RuntimeCore};

    /// Placeholder for `HostState::page` (always `None` on native builds without `headless`).
    #[derive(Clone, Copy, Debug, Default)]
    #[allow(dead_code)]
    pub(crate) struct Page {
        /// Kept so `wakes::cx_window_size` compiles without an extra `#[cfg]`; never populated.
        pub view: f32,
    }

    impl RuntimeCore {
        #[inline]
        pub(crate) fn page_scroll_y(&self) -> f32 {
            0.0
        }

        #[inline]
        pub(crate) fn page_window(&self) -> (f32, f32) {
            (0.0, self.viewport.1)
        }

        #[inline]
        pub(in crate::runtime) fn root_y_offset(&self) -> f32 {
            self.fit_anchor_offset()
        }

        #[inline]
        pub(in crate::runtime) fn target_box_in_window(&self, i: usize) -> [f32; 4] {
            let t = self.tree.nodes[i].target;
            let dy = self.root_y_offset();
            [t[0], t[1] + dy, t[2], t[3] + dy]
        }

        #[inline]
        pub(in crate::runtime) fn target_rect_in_window(&self, i: usize) -> [f32; 4] {
            let t = self.target_box_in_window(i);
            [t[0], t[1], t[2] - t[0], t[3] - t[1]]
        }

        #[inline]
        pub(in crate::runtime) fn root_inh(&self) -> Inh {
            let mut inh = Inh::default();
            let dy = self.root_y_offset();
            inh.dy = dy;
            inh.scroll_rigid(1, dy);
            inh
        }

        #[inline]
        pub(crate) fn page_offset(&self) -> f32 {
            0.0
        }
    }
}
