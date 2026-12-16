//! Web runtime bridge, accessibility mirror, page metadata and static HTML export.
use super::*;

pub(crate) mod a11y;
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
pub(crate) mod export;
#[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", test)))]
#[path = "web/export"]
pub(crate) mod export {
    #[path = "snapshot.rs"]
    mod snapshot;
    pub use snapshot::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    pub(crate) use snapshot::{
        StaticHtmlReadFn, dispatch_static_html_snapshot, register_static_html_snapshot,
    };

    #[allow(dead_code)]
    pub(crate) struct ExportNode;

    impl crate::runtime::RuntimeCore {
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
pub(crate) mod page;
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) mod runtime;
#[cfg(test)]
mod test_fixtures;
