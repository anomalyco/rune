//! Lazy `OnceLock` dispatch table and shared static-HTML export PODs decoupling `rune-runtime`
//! core (`runtime::api::a11y`, `runtime::elements`) from `rune-runtime-a11y`.
//!
//! Callers register a lazy bootstrap via [`register_bootstrap`] or install the table directly via
//! [`register`]; the first registration wins. If `WEB_HOOK_BOOTSTRAP` is not yet populated on
//! first lookup (for example on `wasm32`, which has no pre-main native constructor), the cold path
//! invokes [`crate::runtime::host_hooks::ensure_el_hooks`] before reading the bootstrap.
//! Unregistered lookups return the non-poisoning [`DEFAULT_WEB_HOOKS`] table without locking out
//! later registration.

#![forbid(unsafe_code)]

#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
use std::borrow::Cow;
use std::sync::OnceLock;

#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_el::runtime::web_export::StaticHtmlReadFn;
pub use rune_el::runtime::web_export::{
    DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
};

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
use crate::runtime::AppDriver;
use crate::runtime::RuntimeCore;

/// When a web input event should activate the browser's editing proxy (`bridge.js::activate`)
/// after its immediate frame commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WebActivate {
    /// Leave DOM focus alone.
    Never,
    /// Activate the editing proxy (or the canvas outside document mode when no field is focused).
    Always,
    /// Activate only when the committed frame has an editable text field focused, so a mouse
    /// release handler that calls `Tx::focus` moves DOM focus to the proxy without disturbing
    /// DOM focus on ordinary releases.
    IfFieldFocused,
}

#[cfg(any(test, feature = "test-helpers"))]
impl WebActivate {
    /// Resolves whether `sync_input` should call `activate()` for the post-frame runtime state.
    /// Never steals DOM focus while a pop-up menu is open.
    #[doc(hidden)]
    pub fn should_activate(self, rt: &RuntimeCore) -> bool {
        if rt.popup_menu().is_some() {
            return false;
        }
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::IfFieldFocused => rt.web_has_editable_focus(),
        }
    }
}

/// One element of the exported tree, in document order.
#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct ExportNode {
    pub path: String,
    pub depth: usize,
    pub tag: &'static str,
    /// Attributes besides `class`, already escaped: ` id="views" href="…"`.
    pub attrs: Cow<'static, str>,
    /// Inner HTML for text and shapes; children follow otherwise.
    pub inner: String,
    /// CSS declarations, property then value.
    pub decls: Vec<(&'static str, Cow<'static, str>)>,
    /// Laid-out width in points, which an image's `sizes` follows across widths.
    pub width: f32,
    /// A text element: its children are inline runs, not elements.
    pub text: bool,
}

#[cfg(not(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
)))]
#[allow(dead_code)]
#[doc(hidden)]
pub struct ExportNode;

#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
type StaticHtmlSnapshotFn =
    fn(&RuntimeCore, StaticHtmlOptions) -> Result<StaticHtmlSnapshot, StaticHtmlError>;

#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
static STATIC_HTML_SNAPSHOT_HOOK: OnceLock<StaticHtmlSnapshotFn> = OnceLock::new();
#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
static STATIC_HTML_SNAPSHOT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the static-HTML snapshot callback populated lazily when
/// `PickRead::StaticHtml` is used; the first registration wins.
#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
#[inline]
#[doc(hidden)]
pub fn register_static_html_snapshot(f: StaticHtmlSnapshotFn) {
    STATIC_HTML_SNAPSHOT_HOOK.set(f).ok();
}

/// Registers the lazy bootstrap populating `STATIC_HTML_SNAPSHOT_HOOK`; the first registration
/// wins.
#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
#[inline]
#[doc(hidden)]
pub fn register_static_html_snapshot_bootstrap(boot: fn()) {
    STATIC_HTML_SNAPSHOT_BOOTSTRAP.set(boot).ok();
}

#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
#[cold]
#[inline(never)]
fn ensure_static_html_snapshot_cold() {
    if STATIC_HTML_SNAPSHOT_HOOK.get().is_some() {
        return;
    }
    if STATIC_HTML_SNAPSHOT_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
        if STATIC_HTML_SNAPSHOT_HOOK.get().is_some() {
            return;
        }
    }
    if let Some(boot) = STATIC_HTML_SNAPSHOT_BOOTSTRAP.get() {
        boot();
    }
}

/// Dispatches a queued [`PickRead::StaticHtml`](crate::el::PickRead::StaticHtml) read through the
/// lazily registered snapshot builder.
#[inline]
#[doc(hidden)]
pub fn dispatch_static_html_snapshot(
    rt: &RuntimeCore,
    opts: StaticHtmlOptions,
) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    {
        if STATIC_HTML_SNAPSHOT_HOOK.get().is_none()
            && crate::el::used::USED_STATIC_HTML_SNAPSHOT
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            ensure_static_html_snapshot_cold();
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
    #[cfg(not(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    )))]
    {
        let _ = (rt, opts);
        Err(StaticHtmlError::Empty)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn static_html_snapshot_hook_registered() -> bool {
    STATIC_HTML_SNAPSHOT_HOOK.get().is_some()
        || crate::el::used::USED_STATIC_HTML_SNAPSHOT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Non-generic dispatch table for `Runtime<S>` and `RuntimeCore` web accessibility, static HTML
/// export, and browser input entrypoints whose signatures stay free of `rune-runtime-a11y`-owned
/// mirror structs.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct WebHooks {
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub a11y_json: fn(&RuntimeCore) -> String,
    #[cfg(any(
        target_arch = "wasm32",
        feature = "headless",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub page_text_selects: fn(&RuntimeCore) -> Vec<bool>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub scroll_digest_for_test: fn(&RuntimeCore) -> u64,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub page_scroll_x: fn(&RuntimeCore) -> Vec<(String, f32, bool)>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_a11y_scroll_active: fn(&RuntimeCore) -> bool,
    #[cfg(all(
        any(
            target_arch = "wasm32",
            feature = "headless",
            any(test, feature = "test-helpers")
        ),
        any(
            feature = "json",
            target_arch = "wasm32",
            any(test, feature = "test-helpers")
        )
    ))]
    #[doc(hidden)]
    pub web_a11y_root_dir: fn(&RuntimeCore) -> &'static str,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_a11y_action: fn(&mut RuntimeCore, &rune_json::Value) -> bool,
    #[doc(hidden)]
    pub export_nodes: fn(&RuntimeCore) -> Vec<ExportNode>,
    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub export_stage_nodes: fn(&RuntimeCore) -> Vec<ExportNode>,
    #[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub export_omitted_counts: fn(&RuntimeCore) -> (usize, usize),
    #[doc(hidden)]
    pub snapshot_static_html:
        fn(&RuntimeCore, StaticHtmlOptions) -> Result<StaticHtmlSnapshot, StaticHtmlError>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_release_needs_frame: fn(&RuntimeCore) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_focus_field: fn(&mut RuntimeCore, &mut dyn AppDriver) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_has_editable_focus: fn(&RuntimeCore) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_has_app_ime: fn(&RuntimeCore) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_has_text_proxy_focus: fn(&RuntimeCore) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub should_defer_web_mirror_sync: fn(&RuntimeCore, bool, bool) -> bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub web_field_blur: fn(&mut RuntimeCore, &str) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_field_blur_with_escape: fn(&mut RuntimeCore, &str, bool) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_canvas_blur: fn(&mut RuntimeCore) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_canvas_blur_with_escape: fn(&mut RuntimeCore, bool) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_key: fn(&mut RuntimeCore, &mut dyn AppDriver, &rune_json::Value) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_secure: fn(&mut RuntimeCore, &str, String),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_secure_replace: fn(&mut RuntimeCore, &mut dyn AppDriver, &str, String),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_autofill: fn(&mut RuntimeCore, &mut dyn AppDriver, &str, String, bool),
}

#[doc(hidden)]
pub const DEFAULT_WEB_HOOKS: WebHooks = WebHooks {
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    a11y_json: |_| String::from("[]"),
    #[cfg(any(
        target_arch = "wasm32",
        feature = "headless",
        any(test, feature = "test-helpers")
    ))]
    page_text_selects: |_| Vec::new(),
    #[cfg(any(test, feature = "test-helpers"))]
    scroll_digest_for_test: |_| 0,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    page_scroll_x: |_| Vec::new(),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_a11y_scroll_active: |_| false,
    #[cfg(all(
        any(
            target_arch = "wasm32",
            feature = "headless",
            any(test, feature = "test-helpers")
        ),
        any(
            feature = "json",
            target_arch = "wasm32",
            any(test, feature = "test-helpers")
        )
    ))]
    web_a11y_root_dir: |_| "ltr",
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_a11y_action: |_, _| false,
    export_nodes: |_| Vec::new(),
    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    export_stage_nodes: |_| Vec::new(),
    #[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
    export_omitted_counts: |_| (0, 0),
    snapshot_static_html: |_, _| Err(StaticHtmlError::Empty),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_release_needs_frame: |_| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_focus_field: |_, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_has_editable_focus: |_| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_has_app_ime: |_| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_has_text_proxy_focus: |_| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    should_defer_web_mirror_sync: |_, _, _| false,
    #[cfg(any(test, feature = "test-helpers"))]
    web_field_blur: |_, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_field_blur_with_escape: |_, _, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_canvas_blur: |_| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_canvas_blur_with_escape: |_, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_key: |_, _, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_secure: |_, _, _| {},
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_secure_replace: |_, _, _, _| {},
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_autofill: |_, _, _, _, _| {},
};

static DEFAULT_WEB_HOOKS_REF: WebHooks = DEFAULT_WEB_HOOKS;
static WEB_HOOK: OnceLock<WebHooks> = OnceLock::new();
static WEB_HOOK_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy web-hook bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_bootstrap(boot: fn()) {
    WEB_HOOK_BOOTSTRAP.set(boot).ok();
}

/// Registers the web runtime dispatch table; the first registration wins.
#[doc(hidden)]
pub fn register(hooks: WebHooks) -> &'static WebHooks {
    WEB_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
fn get() -> &'static WebHooks {
    if let Some(hooks) = WEB_HOOK.get() {
        return hooks;
    }
    get_cold()
}

#[cold]
#[inline(never)]
fn get_cold() -> &'static WebHooks {
    if WEB_HOOK_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(hooks) = WEB_HOOK.get() {
        return hooks;
    }
    if let Some(boot) = WEB_HOOK_BOOTSTRAP.get() {
        boot();
    }
    WEB_HOOK.get().unwrap_or(&DEFAULT_WEB_HOOKS_REF)
}

#[cfg(any(
    feature = "json",
    target_arch = "wasm32",
    any(test, feature = "test-helpers")
))]
#[inline(always)]
#[doc(hidden)]
pub fn a11y_json(rt: &RuntimeCore) -> String {
    (get().a11y_json)(rt)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn page_scroll_x(rt: &RuntimeCore) -> Vec<(String, f32, bool)> {
    (get().page_scroll_x)(rt)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y_action(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    (get().web_a11y_action)(rt, event)
}

#[inline(always)]
#[doc(hidden)]
pub fn export_nodes(rt: &RuntimeCore) -> Vec<ExportNode> {
    (get().export_nodes)(rt)
}

#[inline(always)]
#[doc(hidden)]
pub fn snapshot_static_html(
    rt: &RuntimeCore,
    opts: StaticHtmlOptions,
) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
    (get().snapshot_static_html)(rt, opts)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_release_needs_frame(rt: &RuntimeCore) -> bool {
    (get().web_release_needs_frame)(rt)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_focus_field(rt: &mut RuntimeCore, app: &mut dyn AppDriver) -> bool {
    (get().web_focus_field)(rt, app)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_key(rt: &mut RuntimeCore, app: &mut dyn AppDriver, event: &rune_json::Value) -> bool {
    (get().web_key)(rt, app, event)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_secure(rt: &mut RuntimeCore, key: &str, text: String) {
    (get().web_secure)(rt, key, text);
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_secure_replace(rt: &mut RuntimeCore, app: &mut dyn AppDriver, key: &str, text: String) {
    (get().web_secure_replace)(rt, app, key, text);
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_autofill(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    key: &str,
    text: String,
    secure: bool,
) {
    (get().web_autofill)(rt, app, key, text, secure);
}

// Thin inherent forwarders kept on `RuntimeCore` so core runtime, `rune/src/tooling/**`,
// `rune/src/platform/web/**`, and retained unit tests continue calling non-mirror web entrypoints
// directly without importing `rune-runtime-a11y` extension traits.
#[allow(dead_code)]
impl RuntimeCore {
    /// Collect semantic DOM items for the current laid-out scene.
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    pub fn a11y_json(&self) -> String {
        (get().a11y_json)(self)
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)]
    pub fn subtree_end(&self, root: usize) -> usize {
        #[cfg(any(
            target_arch = "wasm32",
            feature = "headless",
            any(test, feature = "test-helpers")
        ))]
        {
            let mut j = root + 1;
            while j < self.tree.nodes.len() {
                if std::iter::successors(self.tree.nodes[j].parent(), |&p| {
                    self.tree.nodes[p].parent()
                })
                .any(|p| p == root)
                {
                    j += 1;
                } else {
                    break;
                }
            }
            j
        }
        #[cfg(not(any(
            target_arch = "wasm32",
            feature = "headless",
            any(test, feature = "test-helpers")
        )))]
        {
            self.tree.subtree_end(root) + 1
        }
    }

    #[cfg(any(
        target_arch = "wasm32",
        feature = "headless",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn page_text_selects(&self) -> Vec<bool> {
        (get().page_text_selects)(self)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn scroll_digest_for_test(&self) -> u64 {
        (get().scroll_digest_for_test)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn page_scroll_x(&self) -> Vec<(String, f32, bool)> {
        (get().page_scroll_x)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_scroll_active(&self) -> bool {
        (get().web_a11y_scroll_active)(self)
    }

    #[cfg(all(
        any(
            target_arch = "wasm32",
            feature = "headless",
            any(test, feature = "test-helpers")
        ),
        any(
            feature = "json",
            target_arch = "wasm32",
            any(test, feature = "test-helpers")
        )
    ))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_root_dir(&self) -> &'static str {
        (get().web_a11y_root_dir)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_a11y_action(&mut self, event: &rune_json::Value) -> bool {
        (get().web_a11y_action)(self, event)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn export_nodes(&self) -> Vec<ExportNode> {
        (get().export_nodes)(self)
    }

    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn export_stage_nodes(&self) -> Vec<ExportNode> {
        (get().export_stage_nodes)(self)
    }

    #[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn export_omitted_counts(&self) -> (usize, usize) {
        (get().export_omitted_counts)(self)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn snapshot_static_html(
        &self,
        opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
        (get().snapshot_static_html)(self, opts)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_release_needs_frame(&self) -> bool {
        (get().web_release_needs_frame)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_focus_field(&mut self, app: &mut dyn AppDriver) -> bool {
        (get().web_focus_field)(self, app)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_editable_focus(&self) -> bool {
        (get().web_has_editable_focus)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_app_ime(&self) -> bool {
        (get().web_has_app_ime)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_has_text_proxy_focus(&self) -> bool {
        (get().web_has_text_proxy_focus)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn should_defer_web_mirror_sync(&self, focus: bool, dismiss_keyboard: bool) -> bool {
        (get().should_defer_web_mirror_sync)(self, focus, dismiss_keyboard)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_field_blur(&mut self, key: &str) -> bool {
        (get().web_field_blur)(self, key)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_field_blur_with_escape(&mut self, key: &str, escape: bool) -> bool {
        (get().web_field_blur_with_escape)(self, key, escape)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_canvas_blur(&mut self) -> bool {
        (get().web_canvas_blur)(self)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_canvas_blur_with_escape(&mut self, escape: bool) -> bool {
        (get().web_canvas_blur_with_escape)(self, escape)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_key(&mut self, app: &mut dyn AppDriver, event: &rune_json::Value) -> bool {
        (get().web_key)(self, app, event)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_secure(&mut self, key: &str, text: String) {
        (get().web_secure)(self, key, text);
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_secure_replace(&mut self, app: &mut dyn AppDriver, key: &str, text: String) {
        (get().web_secure_replace)(self, app, key, text);
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)]
    pub fn web_autofill(
        &mut self,
        app: &mut dyn AppDriver,
        key: &str,
        text: String,
        secure: bool,
    ) {
        (get().web_autofill)(self, app, key, text, secure);
    }
}
