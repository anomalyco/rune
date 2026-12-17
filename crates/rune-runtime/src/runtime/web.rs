//! Web runtime bridge, accessibility mirror, page metadata and static HTML export.
use super::*;

#[doc(hidden)] pub mod a11y;
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod export;
#[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
#[path = "web/export"]
#[doc(hidden)] pub mod export {
    #[path = "snapshot.rs"]
    #[doc(hidden)] pub mod snapshot;
    pub use snapshot::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    #[doc(hidden)] pub use snapshot::{StaticHtmlReadFn, dispatch_static_html_snapshot};

    #[allow(dead_code)]
    #[doc(hidden)] pub struct ExportNode;

    impl crate::runtime::RuntimeCore {
        #[inline]
        #[allow(dead_code)]
        #[doc(hidden)] pub fn export_nodes(&self) -> Vec<ExportNode> {
            Vec::new()
        }

        #[inline]
        #[doc(hidden)] pub fn snapshot_static_html(
            &self,
            _opts: StaticHtmlOptions,
        ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
            Err(StaticHtmlError::Empty)
        }
    }
}
#[doc(hidden)] pub mod page;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod runtime;
