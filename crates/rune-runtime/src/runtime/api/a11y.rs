//! Accessibility, web a11y and page-mode forwarders on `Runtime`.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_action(&mut self, request: &crate::a11y::ActionRequest) -> bool { self.core_mut().a11y_action(request) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_action_fenced(&mut self, request: &crate::a11y::ActionRequest, fence: crate::a11y::SemanticActionFence) -> Result<(), crate::a11y::SemanticActionRejection> {
        self.core_mut().a11y_action_fenced(request, fence)
    }

    #[inline(always)]
    pub fn accessibility_action(&mut self, key: &str, action: crate::a11y::Action, data: Option<crate::a11y::ActionData>) -> bool {
        self.core_mut().accessibility_action(key, action, data)
    }

    #[inline(always)]
    pub fn accessibility_action_by_role(
        &mut self,
        role: &str,
        name: &str,
        action: crate::a11y::Action,
        data: Option<crate::a11y::ActionData>,
    ) -> Result<bool, RoleQueryError> {
        self.core_mut().accessibility_action_by_role(role, name, action, data)
    }

    #[inline(always)]
    pub fn accessibility_action_by_role_in(
        &mut self,
        within: &str,
        role: &str,
        name: &str,
        action: crate::a11y::Action,
        data: Option<crate::a11y::ActionData>,
    ) -> Result<bool, RoleQueryError> {
        self.core_mut().accessibility_action_by_role_in(within, role, name, action, data)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_activate(&mut self, name: &str) { self.core_mut().a11y_activate(name); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_deactivate(&mut self) { self.core_mut().a11y_deactivate(); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn set_system_screen_reader(&mut self, active: bool) {
        self.core_mut().set_system_screen_reader(active);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_changes(&self) -> crate::a11y::tree::Changes { self.core().a11y_changes() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_update(&mut self) -> Option<crate::a11y::TreeUpdate> { self.core_mut().a11y_update() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn a11y_revision(&self) -> crate::a11y::SemanticRevision { self.core().a11y_revision() }

    /// Current window title for custom hosts and headless harnesses: seeded from
    /// [`AppSpec`](crate::AppSpec) when constructed via
    /// [`App::headless_runtime`](crate::App::headless_runtime) (`None` on a standalone
    /// [`Runtime::new`](Self::new) until set), and updated immediately when a handler calls
    /// [`Tx::set_title`](crate::Tx::set_title).
    #[inline(always)]
    pub fn window_title(&self) -> Option<&str> {
        self.core().host.window_title.current()
    }

    /// Drains all undelivered live-region announcements queued by
    /// [`Tx::announce`](crate::Tx::announce) in priority-FIFO order
    /// ([`LiveRegion::Assertive`](crate::LiveRegion::Assertive) strictly ahead of
    /// [`LiveRegion::Polite`](crate::LiveRegion::Polite), FIFO within each lane).
    ///
    /// Returns clean authored strings without the zero-width space (`\u{200B}`) parity suffix
    /// used internally for AccessKit/DOM diffing. Calling this again before another announcement
    /// is queued returns an empty [`Vec`].
    #[inline(always)]
    pub fn take_announcements(&mut self) -> Vec<(String, crate::LiveRegion)> {
        self.core_mut().host.announcement.take_all()
    }

    #[inline(always)]
    pub fn accessibility_tree(&self) -> crate::a11y::TreeUpdate { self.core().accessibility_tree() }

    /// Audits the current frame's accessibility tree using the default WCAG 2.2 AA structural rules.
    #[inline(always)]
    pub fn a11y_audit(&self) -> Vec<crate::A11yIssue> {
        self.core().a11y_audit()
    }

    /// Audits the current frame's accessibility tree with explicit [`A11yAuditOptions`](crate::A11yAuditOptions).
    #[inline(always)]
    pub fn a11y_audit_with(&self, options: &crate::A11yAuditOptions) -> Vec<crate::A11yIssue> {
        self.core().a11y_audit_with(options)
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline(always)]
    pub fn accessibility_json(&self) -> serde_json::Value { self.core().accessibility_json() }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline(always)]
    pub fn a11y_json(&self) -> String { web::hooks::a11y_json(self.core()) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_a11y_items(&self) -> Vec<web_a11y::A11yItem> { web::hooks::web_a11y_items(self.core()) }

    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    #[doc(hidden)] pub fn page_scroll_x(&self) -> Vec<(String, f32, bool)> { web::hooks::page_scroll_x(self.core()) }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_a11y_patch<'a>(&self, mirror: &'a mut web_a11y::A11yMirror) -> Option<&'a str> { web::hooks::web_a11y_patch(self.core(), mirror) }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_a11y<'a>(&self, mirror: &'a mut web_a11y::A11yMirror) -> Option<&'a str> { web::hooks::web_a11y(self.core(), mirror) }

    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    #[doc(hidden)] pub fn web_a11y_focus<'a>(&self, mirror: &'a mut web_a11y::A11yMirror) -> Option<&'a str> { web::hooks::web_a11y_focus(self.core(), mirror) }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_a11y_action(&mut self, event: &impl crate::AsRuneJson) -> bool { web::hooks::web_a11y_action(self.core_mut(), event) }

    #[inline(always)]
    #[doc(hidden)] pub fn export_nodes(&self) -> Vec<web_export::ExportNode> { web::hooks::export_nodes(self.core()) }

    /// Captures the current laid-out frame as a static `[data-rune-static]` HTML and CSS
    /// first-frame snapshot matching CLI `--html` output, without mutating layout, scroll, or
    /// animations.
    ///
    /// Safe to call from headless [`Runtime`] tests, [`App::on_frame_drawn`](crate::App::on_frame_drawn),
    /// or after [`Runtime::frame`]; from handlers, `poll`, or [`App::on_quit`](crate::App::on_quit)
    /// (web `pagehide`), use [`Tx::snapshot_static_html`](crate::Tx::snapshot_static_html).
    #[inline(always)]
    pub fn snapshot_static_html(
        &self,
        opts: crate::StaticHtmlOptions,
    ) -> Result<crate::StaticHtmlSnapshot, crate::StaticHtmlError> {
        web::hooks::snapshot_static_html(self.core(), opts)
    }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_mode(&mut self) { self.core_mut().page_mode(); }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_height(&self) -> f32 { self.core().page_height() }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn set_band(&mut self, band: f32, view: f32) -> bool { self.core_mut().set_band(band, view) }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn set_page_scroll(&mut self, y: f32) -> bool { self.core_mut().set_page_scroll(y) }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_scroll_y(&self) -> f32 { self.core().page_scroll_y() }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_window(&self) -> (f32, f32) { self.core().page_window() }

    #[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn set_page_scroll_x(&mut self, path: &str, x: f32) -> bool { self.core_mut().set_page_scroll_x(path, x) }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_offset(&self) -> f32 { self.core().page_offset() }

    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    #[doc(hidden)] pub fn web_release_needs_frame(&self) -> bool { web::hooks::web_release_needs_frame(self.core()) }

    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    #[doc(hidden)] pub fn web_focus_field(&mut self) -> bool {
        self.with_scoped_driver(|core, app| web::hooks::web_focus_field(core, app))
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_edit_context(&mut self, mirror: &mut web_runtime::Mirror) -> Option<bool> {
        self.with_scoped_driver(|core, app| web::hooks::web_edit_context(core, app, mirror))
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_context(&self, mirror: &mut web_runtime::Mirror) -> bool { web::hooks::web_context(self.core(), mirror) }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_key(&mut self, event: &impl crate::AsRuneJson) -> bool {
        self.with_scoped_driver(|core, app| web::hooks::web_key(core, app, event))
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_ime(&mut self, event: &impl crate::AsRuneJson, mirror: &mut web_runtime::Mirror) -> bool {
        self.with_scoped_driver(|core, app| web::hooks::web_ime(core, app, event, mirror))
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_secure(&mut self, key: &str, text: String) { web::hooks::web_secure(self.core_mut(), key, text); }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_secure_replace(&mut self, key: &str, text: String) {
        self.with_scoped_driver(|core, app| web::hooks::web_secure_replace(core, app, key, text));
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_autofill(&mut self, key: &str, text: String, secure: bool) {
        self.with_scoped_driver(|core, app| web::hooks::web_autofill(core, app, key, text, secure));
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn web_edit(&mut self, event: &impl crate::AsRuneJson, mirror: &mut web_runtime::Mirror) {
        self.with_scoped_driver(|core, app| web::hooks::web_edit(core, app, event, mirror));
    }
}
