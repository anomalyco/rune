//! Web runtime bridge, accessibility mirror, page metadata and static HTML export.
use super::*;

#[doc(hidden)]
pub mod a11y;
#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
#[doc(hidden)]
pub mod export;
#[cfg(not(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
)))]
#[path = "web/export"]
#[doc(hidden)]
pub mod export {
    #[path = "snapshot.rs"]
    #[doc(hidden)]
    pub mod snapshot;
    pub use super::hooks::{
        DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
    };
    #[doc(hidden)]
    pub use super::hooks::ExportNode;
    #[doc(hidden)]
    pub use snapshot::{StaticHtmlReadFn, dispatch_static_html_snapshot};

    #[allow(dead_code)]
    pub(crate) trait WebExportCoreExt {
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
            Err(StaticHtmlError::Empty)
        }
    }
}
#[doc(hidden)]
pub mod hooks;
#[doc(hidden)]
pub mod page;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)]
pub mod runtime;

/// Re-exports every crate-internal `RuntimeCore` extension trait implemented under `runtime::web`.
#[allow(unused_imports)]
pub(crate) mod ext {
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::a11y::WebA11yCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::a11y::actions::WebA11yActionsCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    pub(crate) use super::a11y::focus::WebA11yFocusCoreExt;
    pub(crate) use super::a11y::helpers::WebA11yHelpersCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    pub(crate) use super::a11y::sync::WebA11ySyncCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::a11y::tree::WebA11yTreeCoreExt;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    pub(crate) use super::a11y::tree::cache::WebA11yTreeCacheCoreExt;
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    pub(crate) use super::a11y::tree::cache::eval::WebA11yTreeCacheEvalCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::a11y::tree::mirror::WebA11yTreeMirrorCoreExt;
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::a11y::tree::pose::WebA11yTreePoseCoreExt;
    pub(crate) use super::export::WebExportCoreExt;
    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    pub(crate) use super::export::snapshot::WebExportSnapshotCoreExt;
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    pub(crate) use super::runtime::WebRuntimeCoreExt;
}

/// Concrete lazy bootstrap populating [`hooks::WebHooks`] while `runtime::web` lives in core.
fn register_web_hooks() {
    type SnapshotStaticHtmlFn = fn(
        &crate::runtime::RuntimeCore,
        hooks::StaticHtmlOptions,
    ) -> Result<hooks::StaticHtmlSnapshot, hooks::StaticHtmlError>;

    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    let snapshot_static_html: SnapshotStaticHtmlFn =
        <crate::runtime::RuntimeCore as export::snapshot::WebExportSnapshotCoreExt>::snapshot_static_html;
    #[cfg(not(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    )))]
    let snapshot_static_html: SnapshotStaticHtmlFn =
        <crate::runtime::RuntimeCore as export::WebExportCoreExt>::snapshot_static_html;

    hooks::register(hooks::WebHooks {
        #[cfg(any(
            feature = "json",
            target_arch = "wasm32",
            any(test, feature = "test-helpers")
        ))]
        a11y_json: <crate::runtime::RuntimeCore as a11y::WebA11yCoreExt>::a11y_json,
        #[cfg(any(test, feature = "test-helpers"))]
        web_a11y_items: <crate::runtime::RuntimeCore as a11y::tree::WebA11yTreeCoreExt>::web_a11y_items,
        #[cfg(target_arch = "wasm32")]
        page_scroll_x: <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::page_scroll_x,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_a11y_patch: <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::web_a11y_patch,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_a11y: <crate::runtime::RuntimeCore as a11y::sync::WebA11ySyncCoreExt>::web_a11y,
        #[cfg(target_arch = "wasm32")]
        web_a11y_focus: <crate::runtime::RuntimeCore as a11y::focus::WebA11yFocusCoreExt>::web_a11y_focus,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_a11y_action: <crate::runtime::RuntimeCore as a11y::actions::WebA11yActionsCoreExt>::web_a11y_action::<serde_json::Value>,
        export_nodes: <crate::runtime::RuntimeCore as export::WebExportCoreExt>::export_nodes,
        snapshot_static_html,
        #[cfg(target_arch = "wasm32")]
        web_release_needs_frame: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_release_needs_frame,
        #[cfg(target_arch = "wasm32")]
        web_focus_field: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_focus_field,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_edit_context: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_edit_context,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_context: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_context,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_key: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_key::<serde_json::Value>,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_ime: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_ime::<serde_json::Value>,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_secure: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_secure,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_secure_replace: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_secure_replace,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_autofill: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_autofill,
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        web_edit: <crate::runtime::RuntimeCore as self::runtime::WebRuntimeCoreExt>::web_edit::<serde_json::Value>,
    });
}

// Thin inherent forwarders kept for callers outside `runtime::web` (including `semantic/view.rs`,
// `crates/rune/src/platform/web/**`, `crates/rune/src/tooling/**`, and retained unit tests) while
// the actual method bodies live in the `ext` traits above.
impl crate::runtime::RuntimeCore {
    /// Collect semantic DOM items for the current laid-out scene.
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    pub fn a11y_json(&self) -> String {
        a11y::WebA11yCoreExt::a11y_json(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_action(&mut self, event: &impl crate::AsRuneJson) -> bool {
        a11y::actions::WebA11yActionsCoreExt::web_a11y_action(self, event)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_focus<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::focus::WebA11yFocusCoreExt::web_a11y_focus(self, mirror)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn subtree_end(&self, root: usize) -> usize {
        a11y::helpers::WebA11yHelpersCoreExt::subtree_end(self, root)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn page_text_selects(&self) -> Vec<bool> {
        a11y::helpers::WebA11yHelpersCoreExt::page_text_selects(self)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn scroll_digest_for_test(&self) -> u64 {
        a11y::sync::WebA11ySyncCoreExt::scroll_digest_for_test(self)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_needs_sync_for_test(&self, mirror: &a11y::A11yMirror) -> bool {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_needs_sync_for_test(self, mirror)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn page_scroll_x(&self) -> Vec<(String, f32, bool)> {
        a11y::sync::WebA11ySyncCoreExt::page_scroll_x(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_spatial_moving(&self, mirror: &a11y::A11yMirror) -> bool {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_spatial_moving(self, mirror)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_copy_stamp(&self) -> Option<a11y::sync::CopyRevision> {
        a11y::sync::WebA11ySyncCoreExt::web_copy_stamp(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_needs_sync_with(
        &self,
        mirror: &a11y::A11yMirror,
        sd: u64,
        pd: u64,
        moving: bool,
    ) -> bool {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_needs_sync_with(self, mirror, sd, pd, moving)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_scroll_active(&self) -> bool {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_scroll_active(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_frame_event(
        &self,
        mirror: &mut a11y::A11yMirror,
        now: crate::time::Instant,
        document: bool,
    ) -> a11y::schedule::ScheduleEvent {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_frame_event(self, mirror, now, document)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_settle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> a11y::schedule::ScheduleEvent {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_settle_event(self, attempt, now)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_idle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> a11y::schedule::ScheduleEvent {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_idle_event(self, attempt, now)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_patch<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::sync::WebA11ySyncCoreExt::web_a11y_patch(self, mirror)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y<'a>(&self, mirror: &'a mut a11y::A11yMirror) -> Option<&'a str> {
        a11y::sync::WebA11ySyncCoreExt::web_a11y(self, mirror)
    }

    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_root_dir(&self) -> &'static str {
        a11y::tree::WebA11yTreeCoreExt::web_a11y_root_dir(self)
    }

    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_items(&self) -> Vec<a11y::A11yItem> {
        a11y::tree::WebA11yTreeCoreExt::web_a11y_items(self)
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn sync_web_a11y_cache(&self, cache: &mut a11y::tree::MirrorTreeCache) {
        a11y::tree::cache::WebA11yTreeCacheCoreExt::sync_web_a11y_cache(self, cache);
    }

    #[cfg(any(any(test, feature = "test-helpers"), feature = "devtools"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn export_omitted_counts(&self) -> (usize, usize) {
        export::WebExportCoreExt::export_omitted_counts(self)
    }

    #[inline(always)]
    #[allow(dead_code)]
    #[doc(hidden)]
    pub fn export_nodes(&self) -> Vec<hooks::ExportNode> {
        export::WebExportCoreExt::export_nodes(self)
    }

    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn export_stage_nodes(&self) -> Vec<hooks::ExportNode> {
        export::WebExportCoreExt::export_stage_nodes(self)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn snapshot_static_html(
        &self,
        opts: hooks::StaticHtmlOptions,
    ) -> Result<hooks::StaticHtmlSnapshot, hooks::StaticHtmlError> {
        #[cfg(any(
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers")
        ))]
        {
            export::snapshot::WebExportSnapshotCoreExt::snapshot_static_html(self, opts)
        }
        #[cfg(not(any(
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers")
        )))]
        {
            export::WebExportCoreExt::snapshot_static_html(self, opts)
        }
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_release_needs_frame(&self) -> bool {
        self::runtime::WebRuntimeCoreExt::web_release_needs_frame(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_focus_field(&mut self, app: &mut dyn crate::runtime::AppDriver) -> bool {
        self::runtime::WebRuntimeCoreExt::web_focus_field(self, app)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_edit_context(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        mirror: &mut self::runtime::Mirror,
    ) -> Option<bool> {
        self::runtime::WebRuntimeCoreExt::web_edit_context(self, app, mirror)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_editable_focus(&self) -> bool {
        self::runtime::WebRuntimeCoreExt::web_has_editable_focus(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_ime_target(&self) -> self::runtime::WebImeTarget {
        self::runtime::WebRuntimeCoreExt::web_ime_target(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_app_ime(&self) -> bool {
        self::runtime::WebRuntimeCoreExt::web_has_app_ime(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_text_proxy_focus(&self) -> bool {
        self::runtime::WebRuntimeCoreExt::web_has_text_proxy_focus(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn should_defer_web_mirror_sync(&self, focus: bool, dismiss_keyboard: bool) -> bool {
        self::runtime::WebRuntimeCoreExt::should_defer_web_mirror_sync(
            self,
            focus,
            dismiss_keyboard,
        )
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_context(&self, mirror: &mut self::runtime::Mirror) -> bool {
        self::runtime::WebRuntimeCoreExt::web_context(self, mirror)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_context_step(
        &self,
        mirror: &mut self::runtime::Mirror,
        reset: bool,
    ) -> self::runtime::WebSyncStep {
        self::runtime::WebRuntimeCoreExt::web_context_step(self, mirror, reset)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_ime(
        &mut self,
        app: &dyn crate::runtime::AppDriver,
        event: &impl crate::AsRuneJson,
        mirror: &mut self::runtime::Mirror,
    ) -> bool {
        self::runtime::WebRuntimeCoreExt::web_ime(self, app, event, mirror)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_field_blur(&mut self, key: &str) -> bool {
        self::runtime::WebRuntimeCoreExt::web_field_blur(self, key)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_field_blur_with_escape(&mut self, key: &str, escape: bool) -> bool {
        self::runtime::WebRuntimeCoreExt::web_field_blur_with_escape(self, key, escape)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_canvas_blur(&mut self) -> bool {
        self::runtime::WebRuntimeCoreExt::web_canvas_blur(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_canvas_blur_with_escape(&mut self, escape: bool) -> bool {
        self::runtime::WebRuntimeCoreExt::web_canvas_blur_with_escape(self, escape)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_key(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        event: &impl crate::AsRuneJson,
    ) -> bool {
        self::runtime::WebRuntimeCoreExt::web_key(self, app, event)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_secure(&mut self, key: &str, text: String) {
        self::runtime::WebRuntimeCoreExt::web_secure(self, key, text);
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_secure_replace(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        key: &str,
        text: String,
    ) {
        self::runtime::WebRuntimeCoreExt::web_secure_replace(self, app, key, text);
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_autofill(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        key: &str,
        text: String,
        secure: bool,
    ) {
        self::runtime::WebRuntimeCoreExt::web_autofill(self, app, key, text, secure);
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_edit(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        event: &impl crate::AsRuneJson,
        mirror: &mut self::runtime::Mirror,
    ) {
        self::runtime::WebRuntimeCoreExt::web_edit(self, app, event, mirror);
    }
}
