//! Web runtime bridge, accessibility mirror, page metadata and static HTML export.
use super::*;

#[doc(hidden)]
pub mod a11y;
#[cfg(any(
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "static-html-snapshot",
    ),
    test,
    feature = "test-helpers",
))]
#[doc(hidden)]
pub mod export;
#[cfg(not(any(
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "static-html-snapshot",
    ),
    test,
    feature = "test-helpers",
)))]
#[doc(hidden)]
pub mod export {
    // Inline the type/dispatch-only snapshot stub instead of loading `web/export/snapshot.rs` so
    // browser `wasm32-unknown-unknown` builds compiled with `static-html-snapshot` do not pull in
    // `super::{css, page_with_limit}` from the omitted exporter module.
    #[doc(hidden)]
    pub mod snapshot {
        pub use rune_el::runtime::web_export::*;
        #[doc(hidden)]
        pub use crate::runtime::web::hooks::dispatch_static_html_snapshot;
    }
    pub use super::hooks::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    #[doc(hidden)]
    pub use super::hooks::ExportNode;
    #[doc(hidden)]
    pub use snapshot::{StaticHtmlReadFn, dispatch_static_html_snapshot};

    #[cfg(feature = "devtools")]
    #[inline]
    #[doc(hidden)]
    pub fn page(_widths: &[(f32, Vec<ExportNode>)]) -> (String, String) {
        (String::new(), String::new())
    }

    #[cfg(any(
        feature = "tooling",
        feature = "devtools",
        all(debug_assertions, feature = "json"),
    ))]
    #[inline]
    #[doc(hidden)]
    pub fn page_with_count(_widths: &[(f32, Vec<ExportNode>)]) -> (String, String, usize) {
        (String::new(), String::new(), 0)
    }

    #[cfg(any(
        feature = "tooling",
        feature = "devtools",
        all(debug_assertions, feature = "json"),
    ))]
    #[inline]
    #[doc(hidden)]
    pub fn fill_template(_template: &str, _css: &str, _body: &str) -> String {
        String::new()
    }

    #[allow(dead_code)]
    #[doc(hidden)]
    pub trait WebExportCoreExt {
        fn export_nodes(&self) -> Vec<ExportNode>;
        fn snapshot_static_html(
            &self,
            opts: StaticHtmlOptions,
        ) -> Result<StaticHtmlSnapshot, StaticHtmlError>;
    }

    impl WebExportCoreExt for crate::runtime::RuntimeCore {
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
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)]
pub mod runtime;

/// Extension trait exposing `Runtime<S>` web accessibility mirror and browser input methods whose
/// signatures name types owned by `rune-runtime-a11y` (`A11yItem`, `A11yMirror`, `Mirror`).
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[allow(dead_code)]
#[doc(hidden)]
pub trait RuntimeWebExt {
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    fn web_a11y_items(&self) -> Vec<a11y::A11yItem>;
    #[doc(hidden)]
    fn web_a11y_patch<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str>;
    #[doc(hidden)]
    fn web_a11y<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str>;
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    fn web_a11y_focus<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str>;
    #[doc(hidden)]
    fn web_edit_context(&mut self, mirror: &mut self::runtime::Mirror) -> Option<bool>;
    #[doc(hidden)]
    fn web_context(&self, mirror: &mut self::runtime::Mirror) -> bool;
    #[doc(hidden)]
    fn web_ime(&mut self, event: &rune_json::Value, mirror: &mut self::runtime::Mirror) -> bool;
    #[doc(hidden)]
    fn web_edit(&mut self, event: &rune_json::Value, mirror: &mut self::runtime::Mirror);
    #[doc(hidden)]
    fn web_field_clipboard(&mut self, key: &str, cut: bool, mirror: &mut self::runtime::Mirror) -> Option<String>;
}

#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl<S: 'static> RuntimeWebExt for crate::runtime::Runtime<S> {
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    fn web_a11y_items(&self) -> Vec<a11y::A11yItem> {
        a11y::tree::WebA11yTreeCoreExt::web_a11y_items(self.core())
    }

    #[inline(always)]
    fn web_a11y_patch<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_patch(self.core(), mirror)
    }

    #[inline(always)]
    fn web_a11y<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::sync::WebA11ySyncCoreExt::web_a11y(self.core(), mirror)
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    fn web_a11y_focus<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::focus::WebA11yFocusCoreExt::web_a11y_focus(self.core(), mirror)
    }

    #[inline(always)]
    fn web_edit_context(&mut self, mirror: &mut self::runtime::Mirror) -> Option<bool> {
        self.with_scoped_driver(|core, app| {
            self::runtime::WebRuntimeCoreExt::web_edit_context(core, app, mirror)
        })
    }

    #[inline(always)]
    fn web_context(&self, mirror: &mut self::runtime::Mirror) -> bool {
        self::runtime::WebRuntimeCoreExt::web_context(self.core(), mirror)
    }

    #[inline(always)]
    fn web_ime(&mut self, event: &rune_json::Value, mirror: &mut self::runtime::Mirror) -> bool {
        self.with_scoped_driver(|core, app| {
            self::runtime::WebRuntimeCoreExt::web_ime(core, app, event, mirror)
        })
    }

    #[inline(always)]
    fn web_edit(&mut self, event: &rune_json::Value, mirror: &mut self::runtime::Mirror) {
        self.with_scoped_driver(|core, app| {
            self::runtime::WebRuntimeCoreExt::web_edit(core, app, event, mirror);
        });
    }

    #[inline(always)]
    fn web_field_clipboard(&mut self, key: &str, cut: bool, mirror: &mut self::runtime::Mirror) -> Option<String> {
        self.with_scoped_driver(|core, app| {
            self::runtime::WebRuntimeCoreExt::web_field_clipboard(core, app, key, cut, mirror)
        })
    }
}

/// Re-exports every `RuntimeCore` and `Runtime<S>` extension trait implemented under
/// `runtime::web`.
#[allow(unused_imports)]
#[doc(hidden)]
pub mod ext {
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub use super::RuntimeWebExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub use super::a11y::WebA11yCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub use super::a11y::actions::WebA11yActionsCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub use super::a11y::focus::WebA11yFocusCoreExt;
    #[doc(hidden)]
    pub use super::a11y::helpers::WebA11yHelpersCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub use super::a11y::sync::WebA11ySyncCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub use super::a11y::tree::WebA11yTreeCoreExt;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub use super::a11y::tree::cache::WebA11yTreeCacheCoreExt;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub use super::a11y::tree::cache::eval::WebA11yTreeCacheEvalCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub use super::a11y::tree::mirror::WebA11yTreeMirrorCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub use super::a11y::tree::pose::WebA11yTreePoseCoreExt;
    #[doc(hidden)]
    pub use super::export::WebExportCoreExt;
    #[cfg(any(
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            feature = "static-html-snapshot",
        ),
        test,
        feature = "test-helpers",
    ))]
    #[doc(hidden)]
    pub use super::export::snapshot::WebExportSnapshotCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub use super::runtime::WebRuntimeCoreExt;
}

/// Concrete lazy bootstrap populating [`hooks::WebHooks`] in `rune-runtime`.
#[cold]
#[inline(never)]
pub(crate) fn install_web_hooks() {
    type SnapshotStaticHtmlFn = fn(
        &crate::runtime::RuntimeCore,
        hooks::StaticHtmlOptions,
    ) -> Result<hooks::StaticHtmlSnapshot, hooks::StaticHtmlError>;

    #[cfg(any(
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            feature = "static-html-snapshot",
        ),
        test,
        feature = "test-helpers",
    ))]
    hooks::register_static_html_snapshot_bootstrap(
        export::snapshot::register_static_html_snapshot_hook,
    );

    #[cfg(any(
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            feature = "static-html-snapshot",
        ),
        test,
        feature = "test-helpers",
    ))]
    let snapshot_static_html: SnapshotStaticHtmlFn =
        <crate::runtime::RuntimeCore as export::snapshot::WebExportSnapshotCoreExt>::snapshot_static_html;
    #[cfg(not(any(
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            feature = "static-html-snapshot",
        ),
        test,
        feature = "test-helpers",
    )))]
    let snapshot_static_html: SnapshotStaticHtmlFn =
        <crate::runtime::RuntimeCore as export::WebExportCoreExt>::snapshot_static_html;

    #[allow(clippy::needless_update)]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(unused_mut))]
    let mut hooks = hooks::WebHooks {
        #[cfg(all(
            target_arch = "wasm32",
            target_os = "unknown",
            rune_wasm_split,
            feature = "web-a11y-split",
            not(any(test, feature = "test-helpers")),
        ))]
        a11y_json: a11y::hook::dispatch_a11y_json,
        #[cfg(all(
            any(
                feature = "json",
                target_arch = "wasm32",
                any(test, feature = "test-helpers")
            ),
            not(all(
                target_arch = "wasm32",
                target_os = "unknown",
                rune_wasm_split,
                feature = "web-a11y-split",
                not(any(test, feature = "test-helpers")),
            )),
        ))]
        a11y_json: <crate::runtime::RuntimeCore as a11y::WebA11yCoreExt>::a11y_json,
        page_text_selects:
            <crate::runtime::RuntimeCore as a11y::helpers::WebA11yHelpersCoreExt>::page_text_selects,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        page_scroll_x:
            <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::page_scroll_x,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_a11y_scroll_active:
            <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::web_a11y_scroll_active,
        #[cfg(any(
            feature = "json",
            target_arch = "wasm32",
            any(test, feature = "test-helpers")
        ))]
        web_a11y_root_dir:
            <crate::runtime::RuntimeCore as a11y::tree::WebA11yTreeCoreExt>::web_a11y_root_dir,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_a11y_action:
            <crate::runtime::RuntimeCore as a11y::actions::WebA11yActionsCoreExt>::web_a11y_action,
        export_nodes: <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_nodes,
        #[cfg(any(
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "headless", feature = "devtools", feature = "tooling"),
            ),
            test,
            feature = "test-helpers",
        ))]
        export_stage_nodes:
            <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_stage_nodes,
        #[cfg(any(
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                feature = "devtools",
            ),
            test,
            feature = "test-helpers",
        ))]
        export_omitted_counts:
            <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_omitted_counts,
        snapshot_static_html,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_release_needs_frame:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_release_needs_frame,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_focus_field:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_focus_field,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_has_editable_focus:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_has_editable_focus,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_has_app_ime:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_has_app_ime,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_has_text_proxy_focus:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_has_text_proxy_focus,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        should_defer_web_mirror_sync:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::should_defer_web_mirror_sync,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_field_blur_with_escape:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_field_blur_with_escape,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_canvas_blur:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_canvas_blur,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_canvas_blur_with_escape:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_canvas_blur_with_escape,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_key: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_key,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_secure: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_secure,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_secure_replace:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_secure_replace,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_autofill:
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_autofill,
        ..hooks::DEFAULT_WEB_HOOKS
    };
    #[cfg(any(test, feature = "test-helpers"))]
    {
        hooks.scroll_digest_for_test =
            <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::scroll_digest_for_test;
        hooks.web_field_blur =
            <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_field_blur;
    }
    hooks::register(hooks);
}
