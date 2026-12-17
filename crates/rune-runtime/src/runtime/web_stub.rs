//! Thin compile-time stub for `runtime::web` on native builds compiled without `headless`
//! (and therefore without `devtools`, `tooling`, or `hot`).
//!
//! Keeps `RuntimeCore` and `Runtime` signatures, static HTML snapshot types, and root-offset
//! geometry helpers intact while skipping the browser DOM accessibility mirror, page-band
//! state machine, and static HTML/CSS exporter modules.

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod a11y {
    use crate::runtime::RuntimeCore;

    #[allow(dead_code)]
    pub(crate) trait WebA11yCoreExt {
        #[cfg(feature = "json")]
        fn a11y_json(&self) -> String;
        fn subtree_end(&self, root: usize) -> usize;
    }

    impl WebA11yCoreExt for RuntimeCore {
        /// Collect semantic DOM items for the current laid-out scene (empty without `headless`).
        #[cfg(feature = "json")]
        #[inline]
        fn a11y_json(&self) -> String {
            String::from("[]")
        }

        /// One-past-the-end index of `root`'s contiguous pre-order subtree.
        #[inline]
        fn subtree_end(&self, root: usize) -> usize {
            self.tree.subtree_end(root) + 1
        }
    }
}

#[doc(hidden)]
pub mod export {
    pub use super::hooks::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    #[doc(hidden)]
    pub use super::hooks::ExportNode;

    use crate::runtime::RuntimeCore;

    #[inline]
    #[doc(hidden)]
    pub fn dispatch_static_html_snapshot(
        _rt: &RuntimeCore,
        _opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
        Err(StaticHtmlError::Empty)
    }

    #[allow(dead_code)]
    pub(crate) trait WebExportCoreExt {
        fn export_nodes(&self) -> Vec<ExportNode>;
        fn snapshot_static_html(
            &self,
            opts: StaticHtmlOptions,
        ) -> Result<StaticHtmlSnapshot, StaticHtmlError>;
    }

    impl WebExportCoreExt for RuntimeCore {
        #[inline]
        fn export_nodes(&self) -> Vec<ExportNode> {
            Vec::new()
        }

        #[inline]
        fn snapshot_static_html(
            &self,
            _opts: StaticHtmlOptions,
        ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
            Err(StaticHtmlError::Empty)
        }
    }
}

#[path = "web/hooks.rs"]
#[doc(hidden)]
pub mod hooks;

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

/// Re-exports the crate-internal stub extension traits matching `runtime::web::ext`.
#[allow(unused_imports)]
pub(crate) mod ext {
    pub(crate) use super::a11y::WebA11yCoreExt;
    pub(crate) use super::export::WebExportCoreExt;
}

/// Concrete lazy bootstrap populating [`hooks::WebHooks`] on lean builds without `headless`.
fn register_web_hooks() {
    hooks::register(hooks::WebHooks {
        #[cfg(feature = "json")]
        a11y_json: <crate::runtime::RuntimeCore as a11y::WebA11yCoreExt>::a11y_json,
        export_nodes: <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_nodes,
        snapshot_static_html: <crate::runtime::RuntimeCore as export::WebExportCoreExt>::snapshot_static_html,
    });
}

// Thin inherent forwarders kept for callers outside `runtime::web` (such as `semantic/view.rs` and
// `Runtime<S>` API consumers) matching the non-stub `runtime::web` surface.
impl crate::runtime::RuntimeCore {
    /// Collect semantic DOM items for the current laid-out scene (empty without `headless`).
    #[cfg(feature = "json")]
    #[inline(always)]
    pub fn a11y_json(&self) -> String {
        a11y::WebA11yCoreExt::a11y_json(self)
    }

    /// One-past-the-end index of `root`'s contiguous pre-order subtree.
    #[inline(always)]
    #[allow(dead_code)]
    #[doc(hidden)]
    pub fn subtree_end(&self, root: usize) -> usize {
        a11y::WebA11yCoreExt::subtree_end(self, root)
    }

    #[inline(always)]
    #[allow(dead_code)]
    #[doc(hidden)]
    pub fn export_nodes(&self) -> Vec<hooks::ExportNode> {
        export::WebExportCoreExt::export_nodes(self)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn snapshot_static_html(
        &self,
        opts: hooks::StaticHtmlOptions,
    ) -> Result<hooks::StaticHtmlSnapshot, hooks::StaticHtmlError> {
        export::WebExportCoreExt::snapshot_static_html(self, opts)
    }
}
