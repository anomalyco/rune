//! Runtime static HTML/CSS first-frame snapshot matching CLI `--html` (`[data-rune-static]`),
//! with strict escaping, unconditional `El::secure` redaction, and safe output size bounds.

use crate::runtime::RuntimeCore;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
use super::{css, page_with_limit};
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[allow(unused_imports)]
use crate::runtime::web::ext::*;


pub use rune_el::runtime::web_export::*;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
type StaticHtmlSnapshotFn =
    fn(&RuntimeCore, StaticHtmlOptions) -> Result<StaticHtmlSnapshot, StaticHtmlError>;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
static STATIC_HTML_SNAPSHOT_HOOK: std::sync::OnceLock<StaticHtmlSnapshotFn> =
    std::sync::OnceLock::new();

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
fn register_static_html_snapshot_cold() {
    STATIC_HTML_SNAPSHOT_HOOK
        .set(<RuntimeCore as WebExportSnapshotCoreExt>::snapshot_static_html as StaticHtmlSnapshotFn)
        .ok();
}

/// Dispatches a queued [`PickRead::StaticHtml`](crate::el::PickRead::StaticHtml) read through the
/// lazily registered snapshot builder.
#[inline]
#[doc(hidden)] pub fn dispatch_static_html_snapshot(
    rt: &RuntimeCore,
    opts: StaticHtmlOptions,
) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    {
        if STATIC_HTML_SNAPSHOT_HOOK.get().is_none()
            && crate::el::used::USED_STATIC_HTML_SNAPSHOT.load(std::sync::atomic::Ordering::Relaxed)
        {
            register_static_html_snapshot_cold();
        }
        let Some(run) = STATIC_HTML_SNAPSHOT_HOOK.get().copied() else {
            debug_assert!(
                false,
                "PickRead::StaticHtml dispatched without STATIC_HTML_SNAPSHOT_HOOK registered"
            );
            return Err(StaticHtmlError::Empty);
        };
        run(rt, opts)
    }
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    {
        let _ = (rt, opts);
        Err(StaticHtmlError::Empty)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn static_html_snapshot_hook_registered() -> bool {
    STATIC_HTML_SNAPSHOT_HOOK.get().is_some()
        || crate::el::used::USED_STATIC_HTML_SNAPSHOT.load(std::sync::atomic::Ordering::Relaxed)
}


#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[allow(dead_code)]
pub(crate) trait WebExportSnapshotCoreExt {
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
