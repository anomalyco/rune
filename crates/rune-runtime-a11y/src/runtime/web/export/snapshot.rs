//! Runtime static HTML/CSS first-frame snapshot matching CLI `--html` (`[data-rune-static]`),
//! with strict escaping, unconditional `El::secure` redaction, and safe output size bounds.

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
use crate::runtime::RuntimeCore;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
use super::{css, page_with_limit};
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[allow(unused_imports)]
use crate::runtime::web::ext::*;

pub use rune_el::runtime::web_export::*;
#[doc(hidden)]
pub use crate::runtime::web::hooks::dispatch_static_html_snapshot;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use crate::runtime::web::hooks::static_html_snapshot_hook_registered;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
pub(crate) fn register_static_html_snapshot_hook() {
    crate::runtime::web::hooks::register_static_html_snapshot(
        <RuntimeCore as WebExportSnapshotCoreExt>::snapshot_static_html,
    );
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[allow(dead_code)]
#[doc(hidden)]
pub trait WebExportSnapshotCoreExt {
    fn snapshot_static_html(
        &self,
        opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError>;
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
impl WebExportSnapshotCoreExt for RuntimeCore {
    /// Captures the current laid-out frame as a static `[data-rune-static]` HTML + CSS snapshot
    /// without mutating layout, viewport, scroll, or animations.
    fn snapshot_static_html(
        &self,
        opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
        let raw_scroll_y = self.page_scroll_y();
        let scroll_y = if raw_scroll_y.is_finite() && raw_scroll_y > 0.0 {
            raw_scroll_y
        } else {
            0.0
        };
        let scroll_attr = (opts.include_scroll_metadata && scroll_y > 0.0).then(|| {
            let mut attr = String::with_capacity(32);
            attr.push_str(" data-rune-scroll-y=\"");
            css::write_num(&mut attr, scroll_y);
            attr.push('"');
            attr
        });
        let wrapper_bytes = STYLE_OPEN.len() + STYLE_CLOSE.len();
        let export_base = wrapper_bytes
            + super::page::BASE_CSS.len()
            + scroll_attr.as_deref().map_or(0, str::len);
        let (nodes, redacted_secure_count) = self
            .export_nodes_with_limit(opts.exclude_secure, Some(opts.max_bytes), export_base)
            .map_err(|actual| StaticHtmlError::ExceedsMaxBytes {
                actual,
                max_bytes: opts.max_bytes,
            })?;
        if nodes.is_empty() {
            return Err(StaticHtmlError::Empty);
        }
        let width = if self.viewport.0.is_finite() && self.viewport.0 > 0.0 {
            self.viewport.0
        } else {
            1.0
        };
        let (body, css, element_count) = page_with_limit(
            &[(width, nodes)],
            Some(opts.max_bytes),
            wrapper_bytes,
            scroll_attr.as_deref(),
            true,
        )
        .map_err(|actual| StaticHtmlError::ExceedsMaxBytes {
            actual,
            max_bytes: opts.max_bytes,
        })?;
        let scroll_x = self.snapshot_scroll_x();
        Ok(StaticHtmlSnapshot {
            body,
            css,
            element_count,
            viewport: self.viewport,
            scroll_y,
            scroll_x,
            redacted_secure_count,
        })
    }
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
trait WebExportSnapshotHelpers {
    fn snapshot_scroll_x(&self) -> Vec<(String, f32)>;
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
impl WebExportSnapshotHelpers for RuntimeCore {
    fn snapshot_scroll_x(&self) -> Vec<(String, f32)> {
        if self.host.page.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            let end = self.subtree_end(i);
            if !self.modal_member(i)
                || n.hidden()
                || self.subtree_exiting(i)
                || n.vis.opacity <= 0.01
                || n.is_secure()
            {
                i = end;
                continue;
            }
            if n.scroll_axes == crate::el::ScrollAxes::X
                && let Some(st) = self.scroll.scrolls.get(&n.id)
            {
                let x = st.x.offset as f32;
                if x.is_finite() && x > 0.0 {
                    out.push((n.path.to_string(), x));
                }
            }
            i += 1;
        }
        out
    }
}
