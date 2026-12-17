//! Lazy `OnceLock` dispatch table and shared static-HTML export PODs decoupling `runtime::api::a11y`
//! from `runtime::web::{a11y, export, runtime}` ahead of extracting `rune-runtime-a11y`.
//!
//! While `runtime::web` still lives inside `rune-runtime`, the first lookup falls back to the
//! concrete `super::register_web_hooks` initializer if no external bootstrap was installed via
//! [`register_bootstrap`]. Callers that register external hooks call [`register_bootstrap`] or
//! [`register`]; the first registration wins. Unregistered lookups return a safe, non-panicking
//! fallback table without locking out later registration.

#![forbid(unsafe_code)]

#[cfg(any(
    feature = "headless",
    feature = "devtools",
    feature = "tooling",
    any(test, feature = "test-helpers")
))]
use std::borrow::Cow;
use std::sync::OnceLock;

pub use rune_el::runtime::web_export::{
    DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
};

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
use crate::runtime::AppDriver;
use crate::runtime::RuntimeCore;

/// Transitional adapter allowing internal web entrypoints to accept both `&serde_json::Value` and
/// `&rune_json::Value` while the `serde_json` -> `rune-json` migration PRs land in parallel.
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
#[doc(hidden)]
pub trait AsRuneJson {
    fn as_rune_json(&self) -> std::borrow::Cow<'_, rune_json::Value>;
    fn as_serde_json(&self) -> std::borrow::Cow<'_, serde_json::Value>;
}

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
impl AsRuneJson for rune_json::Value {
    #[inline]
    fn as_rune_json(&self) -> std::borrow::Cow<'_, rune_json::Value> {
        std::borrow::Cow::Borrowed(self)
    }

    #[inline]
    fn as_serde_json(&self) -> std::borrow::Cow<'_, serde_json::Value> {
        let value = rune_json::to_string(self)
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or(serde_json::Value::Null);
        std::borrow::Cow::Owned(value)
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
impl AsRuneJson for serde_json::Value {
    #[inline]
    fn as_rune_json(&self) -> std::borrow::Cow<'_, rune_json::Value> {
        std::borrow::Cow::Owned(
            rune_json::parse_owned(&self.to_string()).unwrap_or(rune_json::Value::Null),
        )
    }

    #[inline]
    fn as_serde_json(&self) -> std::borrow::Cow<'_, serde_json::Value> {
        std::borrow::Cow::Borrowed(self)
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

/// Non-generic dispatch table for `Runtime<S>` web accessibility, static HTML export, and browser
/// input-mirror entrypoints.
#[doc(hidden)]
pub struct WebHooks {
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)]
    pub a11y_json: fn(&RuntimeCore) -> String,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub web_a11y_items: fn(&RuntimeCore) -> Vec<super::a11y::A11yItem>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub page_scroll_x: fn(&RuntimeCore) -> Vec<(String, f32, bool)>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_a11y_patch:
        for<'a> fn(&RuntimeCore, &'a mut super::a11y::A11yMirror) -> Option<&'a str>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_a11y: for<'a> fn(&RuntimeCore, &'a mut super::a11y::A11yMirror) -> Option<&'a str>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_a11y_focus:
        for<'a> fn(&RuntimeCore, &'a mut super::a11y::A11yMirror) -> Option<&'a str>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_a11y_action: fn(&mut RuntimeCore, &serde_json::Value) -> bool,
    #[doc(hidden)]
    pub export_nodes: fn(&RuntimeCore) -> Vec<ExportNode>,
    #[doc(hidden)]
    pub snapshot_static_html:
        fn(&RuntimeCore, StaticHtmlOptions) -> Result<StaticHtmlSnapshot, StaticHtmlError>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_release_needs_frame: fn(&RuntimeCore) -> bool,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub web_focus_field: fn(&mut RuntimeCore, &mut dyn AppDriver) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_edit_context:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &mut super::runtime::Mirror) -> Option<bool>,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_context: fn(&RuntimeCore, &mut super::runtime::Mirror) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_key: fn(&mut RuntimeCore, &mut dyn AppDriver, &serde_json::Value) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_ime: fn(
        &mut RuntimeCore,
        &dyn AppDriver,
        &serde_json::Value,
        &mut super::runtime::Mirror,
    ) -> bool,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_secure: fn(&mut RuntimeCore, &str, String),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_secure_replace: fn(&mut RuntimeCore, &mut dyn AppDriver, &str, String),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_autofill: fn(&mut RuntimeCore, &mut dyn AppDriver, &str, String, bool),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)]
    pub web_edit:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &serde_json::Value, &mut super::runtime::Mirror),
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
fn default_web_a11y_mirror<'a>(
    _rt: &RuntimeCore,
    _mirror: &'a mut super::a11y::A11yMirror,
) -> Option<&'a str> {
    None
}

static DEFAULT_WEB_HOOKS: WebHooks = WebHooks {
    #[cfg(any(
        feature = "json",
        target_arch = "wasm32",
        any(test, feature = "test-helpers")
    ))]
    a11y_json: |_| String::from("[]"),
    #[cfg(any(test, feature = "test-helpers"))]
    web_a11y_items: |_| Vec::new(),
    #[cfg(target_arch = "wasm32")]
    page_scroll_x: |_| Vec::new(),
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_a11y_patch: default_web_a11y_mirror,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_a11y: default_web_a11y_mirror,
    #[cfg(target_arch = "wasm32")]
    web_a11y_focus: default_web_a11y_mirror,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_a11y_action: |_, _| false,
    export_nodes: |_| Vec::new(),
    snapshot_static_html: |_, _| Err(StaticHtmlError::Empty),
    #[cfg(target_arch = "wasm32")]
    web_release_needs_frame: |_| false,
    #[cfg(target_arch = "wasm32")]
    web_focus_field: |_, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_edit_context: |_, _, _| None,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_context: |_, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_key: |_, _, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_ime: |_, _, _, _| false,
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_secure: |_, _, _| {},
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_secure_replace: |_, _, _, _| {},
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_autofill: |_, _, _, _, _| {},
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    web_edit: |_, _, _, _| {},
};

static WEB_HOOK: OnceLock<WebHooks> = OnceLock::new();
static WEB_HOOK_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy web-hook bootstrap callback; the first registration wins.
#[doc(hidden)]
pub fn register_bootstrap(boot: fn()) {
    WEB_HOOK_BOOTSTRAP.get_or_init(|| boot);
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
    if let Some(boot) = WEB_HOOK_BOOTSTRAP.get() {
        boot();
        if let Some(hooks) = WEB_HOOK.get() {
            return hooks;
        }
    }
    // Concrete lazy bootstrap while `runtime::web` stays inside `rune-runtime`.
    super::register_web_hooks();
    WEB_HOOK.get().unwrap_or(&DEFAULT_WEB_HOOKS)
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

#[cfg(any(test, feature = "test-helpers"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y_items(rt: &RuntimeCore) -> Vec<super::a11y::A11yItem> {
    (get().web_a11y_items)(rt)
}

#[cfg(target_arch = "wasm32")]
#[inline(always)]
#[doc(hidden)]
pub fn page_scroll_x(rt: &RuntimeCore) -> Vec<(String, f32, bool)> {
    (get().page_scroll_x)(rt)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y_patch<'a>(
    rt: &RuntimeCore,
    mirror: &'a mut super::a11y::A11yMirror,
) -> Option<&'a str> {
    (get().web_a11y_patch)(rt, mirror)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y<'a>(rt: &RuntimeCore, mirror: &'a mut super::a11y::A11yMirror) -> Option<&'a str> {
    (get().web_a11y)(rt, mirror)
}

#[cfg(target_arch = "wasm32")]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y_focus<'a>(
    rt: &RuntimeCore,
    mirror: &'a mut super::a11y::A11yMirror,
) -> Option<&'a str> {
    (get().web_a11y_focus)(rt, mirror)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_a11y_action(rt: &mut RuntimeCore, event: &impl AsRuneJson) -> bool {
    (get().web_a11y_action)(rt, &event.as_serde_json())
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

#[cfg(target_arch = "wasm32")]
#[inline(always)]
#[doc(hidden)]
pub fn web_release_needs_frame(rt: &RuntimeCore) -> bool {
    (get().web_release_needs_frame)(rt)
}

#[cfg(target_arch = "wasm32")]
#[inline(always)]
#[doc(hidden)]
pub fn web_focus_field(rt: &mut RuntimeCore, app: &mut dyn AppDriver) -> bool {
    (get().web_focus_field)(rt, app)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_edit_context(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mirror: &mut super::runtime::Mirror,
) -> Option<bool> {
    (get().web_edit_context)(rt, app, mirror)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_context(rt: &RuntimeCore, mirror: &mut super::runtime::Mirror) -> bool {
    (get().web_context)(rt, mirror)
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_key(rt: &mut RuntimeCore, app: &mut dyn AppDriver, event: &impl AsRuneJson) -> bool {
    (get().web_key)(rt, app, &event.as_serde_json())
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_ime(
    rt: &mut RuntimeCore,
    app: &dyn AppDriver,
    event: &impl AsRuneJson,
    mirror: &mut super::runtime::Mirror,
) -> bool {
    (get().web_ime)(rt, app, &event.as_serde_json(), mirror)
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

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)]
pub fn web_edit(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &impl AsRuneJson,
    mirror: &mut super::runtime::Mirror,
) {
    (get().web_edit)(rt, app, &event.as_serde_json(), mirror);
}
