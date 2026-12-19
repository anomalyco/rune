//! Thin compile-time stub for `runtime::web` on native builds compiled without
//! `static-html-snapshot` or `headless` (and therefore without `devtools`, `tooling`, or `hot`).
//!
//! Keeps `RuntimeCore` and `Runtime` signatures, static HTML snapshot types, and root-offset
//! geometry helpers intact while skipping the browser DOM accessibility mirror, page-band
//! state machine, and static HTML/CSS exporter modules.

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod a11y {
    use crate::runtime::RuntimeCore;

    #[allow(dead_code)]
    #[doc(hidden)]
    pub trait WebA11yCoreExt {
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
    pub use super::hooks::{ExportNode, dispatch_static_html_snapshot};

    use crate::runtime::RuntimeCore;

    #[allow(dead_code)]
    #[doc(hidden)]
    pub trait WebExportCoreExt {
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
            Err(StaticHtmlError::FeatureDisabled)
        }
    }
}

#[doc(hidden)]
pub use rune_runtime::runtime::web::hooks;
#[doc(hidden)]
pub use rune_runtime::runtime::web::page;

/// Re-exports the stub extension traits matching `runtime::web::ext`.
#[allow(unused_imports)]
#[doc(hidden)]
pub mod ext {
    #[doc(hidden)]
    pub use super::a11y::WebA11yCoreExt;
    #[doc(hidden)]
    pub use super::export::WebExportCoreExt;
}

/// Concrete lazy bootstrap populating [`hooks::WebHooks`] on lean builds without `headless`.
#[cold]
#[inline(never)]
pub(crate) fn install_web_hooks() {
    #[allow(clippy::needless_update)]
    let hooks = hooks::WebHooks {
        #[cfg(feature = "json")]
        a11y_json: <crate::runtime::RuntimeCore as a11y::WebA11yCoreExt>::a11y_json,
        export_nodes: <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_nodes,
        snapshot_static_html:
            <crate::runtime::RuntimeCore as export::WebExportCoreExt>::snapshot_static_html,
        ..hooks::DEFAULT_WEB_HOOKS
    };
    hooks::register(hooks);
}
