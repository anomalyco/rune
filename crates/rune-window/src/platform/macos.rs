//! macOS (AppKit) window and event-loop configuration, extension traits, and direct AppKit hooks.

use std::ops::Range;
use std::sync::Arc;

use crate::event_loop::{ActiveEventLoop, EventLoopBuilder};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::window::{Window, WindowAttributes, WindowId};

/// AppKit `NSApplicationActivationPolicy` mode selected when initializing the event loop.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum ActivationPolicy {
    /// Ordinary application with Dock icon and menu bar.
    #[default]
    Regular,
    /// Accessory application without a Dock icon or menu bar (e.g. launcher/overlay).
    Accessory,
    /// Background-only application that cannot activate windows.
    Prohibited,
}

/// Controls whether macOS Option keys act as Alt (disabling composed dead-key/accent text).
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum OptionAsAlt {
    OnlyLeft,
    OnlyRight,
    Both,
    #[default]
    None,
}

/// Focused text context published to macOS `NSTextInputClient` on a specific window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosImeDocument {
    pub text: String,
    pub selection: Range<usize>,
    pub start_offset: usize,
}

/// Result returned by a [`MacosA11yViewHandler`] callback on `RuneView`.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub enum MacosA11yQuery<T> {
    /// The handler answered the query (`Some(value)` or `None` / `nil`).
    Handled(Option<T>),
    /// The handler declined (re-entrant borrow or inactive teardown); delegate to `super`.
    FallbackToSuper,
}

/// Per-view `NSAccessibility` callback trait installed natively on `RuneView`.
#[cfg(target_os = "macos")]
pub trait MacosA11yViewHandler {
    fn accessibility_children(
        &self,
        view: &rune_objc::app_kit::NSView,
    ) -> MacosA11yQuery<rune_objc::Retained<rune_objc::foundation::NSArray>>;
    fn accessibility_focused_ui_element(
        &self,
        view: &rune_objc::app_kit::NSView,
    ) -> MacosA11yQuery<rune_objc::Retained<rune_objc::foundation::NSObject>>;
    fn accessibility_hit_test(
        &self,
        view: &rune_objc::app_kit::NSView,
        point: rune_objc::NSPoint,
    ) -> MacosA11yQuery<rune_objc::Retained<rune_objc::foundation::NSObject>>;
    fn is_accessibility_element(&self, _view: &rune_objc::app_kit::NSView) -> Option<bool> {
        None
    }
}

/// Per-view `NSDraggingDestination` callback trait installed natively on `RuneView`.
#[cfg(target_os = "macos")]
pub trait MacosDragDestination {
    fn dragging_entered(
        &self,
        view: &rune_objc::app_kit::NSView,
        info: &rune_objc::AnyObject,
    ) -> usize;
    fn dragging_updated(
        &self,
        view: &rune_objc::app_kit::NSView,
        info: &rune_objc::AnyObject,
    ) -> usize;
    fn dragging_exited(
        &self,
        view: &rune_objc::app_kit::NSView,
        info: Option<&rune_objc::AnyObject>,
    );
    fn prepare_for_drag_operation(
        &self,
        view: &rune_objc::app_kit::NSView,
        info: &rune_objc::AnyObject,
    ) -> bool;
    fn perform_drag_operation(
        &self,
        view: &rune_objc::app_kit::NSView,
        info: &rune_objc::AnyObject,
    ) -> bool;
}

/// macOS-specific window creation options stored in [`WindowAttributes::macos`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOSWindowAttributes {
    pub movable_by_window_background: bool,
    pub titlebar_transparent: bool,
    pub title_hidden: bool,
    pub titlebar_hidden: bool,
    pub titlebar_buttons_hidden: bool,
    pub fullsize_content_view: bool,
    pub disallow_hidpi: bool,
    pub has_shadow: bool,
    pub accepts_first_mouse: bool,
    pub tabbing_identifier: Option<String>,
    pub option_as_alt: OptionAsAlt,
    pub borderless_game: bool,
}

impl Default for MacOSWindowAttributes {
    fn default() -> Self {
        Self {
            movable_by_window_background: false,
            titlebar_transparent: false,
            title_hidden: false,
            titlebar_hidden: false,
            titlebar_buttons_hidden: false,
            fullsize_content_view: false,
            disallow_hidpi: false,
            has_shadow: true,
            accepts_first_mouse: true,
            tabbing_identifier: None,
            option_as_alt: OptionAsAlt::None,
            borderless_game: false,
        }
    }
}

/// macOS-specific event-loop configuration stored in [`EventLoopBuilder::macos`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOSEventLoopConfig {
    pub activation_policy: ActivationPolicy,
    /// `true` once [`EventLoopBuilderExtMacOS::with_activation_policy`] was explicitly called.
    pub activation_policy_explicit: bool,
    pub default_menu: bool,
    pub activate_ignoring_other_apps: bool,
    pub init_before_finish_launching: bool,
}

impl Default for MacOSEventLoopConfig {
    fn default() -> Self {
        Self {
            activation_policy: ActivationPolicy::Regular,
            activation_policy_explicit: false,
            default_menu: true,
            activate_ignoring_other_apps: true,
            init_before_finish_launching: false,
        }
    }
}

/// macOS-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtMacOS {
    fn with_movable_by_window_background(self, movable: bool) -> Self;
    fn with_titlebar_transparent(self, transparent: bool) -> Self;
    fn with_title_hidden(self, hidden: bool) -> Self;
    fn with_titlebar_hidden(self, hidden: bool) -> Self;
    fn with_titlebar_buttons_hidden(self, hidden: bool) -> Self;
    fn with_fullsize_content_view(self, fullsize: bool) -> Self;
    fn with_disallow_hidpi(self, disallow: bool) -> Self;
    fn with_has_shadow(self, has_shadow: bool) -> Self;
    fn with_accepts_first_mouse(self, accepts: bool) -> Self;
    fn with_tabbing_identifier(self, identifier: &str) -> Self;
    fn with_option_as_alt(self, option_as_alt: OptionAsAlt) -> Self;
    fn with_borderless_game(self, borderless_game: bool) -> Self;
}

impl WindowAttributesExtMacOS for WindowAttributes {
    fn with_movable_by_window_background(mut self, movable: bool) -> Self { self.macos.movable_by_window_background = movable; self }
    fn with_titlebar_transparent(mut self, transparent: bool) -> Self { self.macos.titlebar_transparent = transparent; self }
    fn with_title_hidden(mut self, hidden: bool) -> Self { self.macos.title_hidden = hidden; self }
    fn with_titlebar_hidden(mut self, hidden: bool) -> Self { self.macos.titlebar_hidden = hidden; self }
    fn with_titlebar_buttons_hidden(mut self, hidden: bool) -> Self { self.macos.titlebar_buttons_hidden = hidden; self }
    fn with_fullsize_content_view(mut self, fullsize: bool) -> Self { self.macos.fullsize_content_view = fullsize; self }
    fn with_disallow_hidpi(mut self, disallow: bool) -> Self { self.macos.disallow_hidpi = disallow; self }
    fn with_has_shadow(mut self, has_shadow: bool) -> Self { self.macos.has_shadow = has_shadow; self }
    fn with_accepts_first_mouse(mut self, accepts: bool) -> Self { self.macos.accepts_first_mouse = accepts; self }
    fn with_tabbing_identifier(mut self, identifier: &str) -> Self { self.macos.tabbing_identifier = Some(identifier.to_owned()); self }
    fn with_option_as_alt(mut self, option_as_alt: OptionAsAlt) -> Self { self.macos.option_as_alt = option_as_alt; self }
    fn with_borderless_game(mut self, borderless_game: bool) -> Self { self.macos.borderless_game = borderless_game; self }
}

macro_rules! on_macos {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(target_os = "macos", feature = "macos"))]
        { $then }
        #[cfg(not(all(target_os = "macos", feature = "macos")))]
        { $fallback }
    }};
}

/// macOS-specific methods on [`Window`].
pub trait WindowExtMacOS {
    fn simple_fullscreen(&self) -> bool;
    fn set_simple_fullscreen(&self, fullscreen: bool) -> bool;
    fn has_shadow(&self) -> bool;
    fn set_has_shadow(&self, has_shadow: bool);
    fn set_tabbing_identifier(&self, identifier: &str);
    fn tabbing_identifier(&self) -> String;
    fn select_next_tab(&self);
    fn select_previous_tab(&self);
    fn select_tab_at_index(&self, index: usize);
    fn num_tabs(&self) -> usize;
    fn is_document_edited(&self) -> bool;
    fn set_document_edited(&self, edited: bool);
    fn set_option_as_alt(&self, option_as_alt: OptionAsAlt);
    fn option_as_alt(&self) -> OptionAsAlt;
    fn set_borderless_game(&self, borderless_game: bool);
    fn is_borderless_game(&self) -> bool;
    fn cancel_pending_hide(&self);
    /// Whether a `set_visible(false)` call is deferred while a native full-screen transition finishes.
    fn has_pending_hide(&self) -> bool;

    #[cfg(target_os = "macos")]
    fn ns_view(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSView>>;
    #[cfg(target_os = "macos")]
    fn ns_window(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSWindow>>;
    #[cfg(target_os = "macos")]
    fn source_ns_window(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSWindow>>;

    fn mouse_down_can_move_window(&self) -> bool;
    fn set_mouse_down_can_move_window(&self, can_move: bool);
    fn set_content_aspect_ratio(&self, ratio: Option<(f64, f64)>);

    #[cfg(target_os = "macos")]
    fn adopt_into_panel(
        &self,
        panel: &rune_objc::app_kit::NSWindow,
        ordinary: bool,
        hit_test: Option<std::rc::Rc<dyn Fn(f32, f32) -> bool>>,
    ) -> bool;
    #[cfg(target_os = "macos")]
    fn detach_from_panel(&self);

    #[cfg(target_os = "macos")]
    fn set_drag_destination(
        &self,
        dragged_types: &[&str],
        handler: Option<std::rc::Rc<dyn MacosDragDestination>>,
    ) -> bool;

    #[cfg(target_os = "macos")]
    fn set_a11y_view_handler(
        &self,
        handler: Option<std::rc::Rc<dyn MacosA11yViewHandler>>,
    ) -> Option<u64>;

    fn set_ime_document(&self, doc: Option<MacosImeDocument>);
    fn take_ime_clauses(&self, preedit: &str) -> Vec<(Range<usize>, bool)>;
    fn take_ime_replacement(&self) -> Option<Range<usize>>;
    fn take_direct_commit(&self) -> Option<String>;
    fn take_dead_key_preedit(&self) -> Option<(String, Option<(usize, usize)>)>;
    fn take_key_commands(&self) -> Vec<String>;
    fn take_quick_look(&self) -> Option<(f64, f64)>;
    fn discard_marked_text(&self) -> bool;
    fn set_fn_key_tracking(&self, enabled: bool);
    fn take_fn_key_transitions(&self) -> Vec<bool>;
    fn set_media_key_tracking(
        &self,
        filter_and_wake: Option<Arc<dyn Fn(i16, isize, usize) -> bool + Send + Sync>>,
    );
}

impl WindowExtMacOS for Window {
    fn simple_fullscreen(&self) -> bool { on_macos!(self.inner.simple_fullscreen(), else false) }
    fn set_simple_fullscreen(&self, fullscreen: bool) -> bool { on_macos!(self.inner.set_simple_fullscreen(fullscreen), else { let _ = fullscreen; false }) }
    fn has_shadow(&self) -> bool { on_macos!(self.inner.has_shadow(), else true) }
    fn set_has_shadow(&self, has_shadow: bool) { on_macos!(self.inner.set_has_shadow(has_shadow), else { let _ = has_shadow; }) }
    fn set_tabbing_identifier(&self, identifier: &str) { on_macos!(self.inner.set_tabbing_identifier(identifier), else { let _ = identifier; }) }
    fn tabbing_identifier(&self) -> String { on_macos!(self.inner.tabbing_identifier(), else String::new()) }
    fn select_next_tab(&self) { on_macos!(self.inner.select_next_tab(), else ()) }
    fn select_previous_tab(&self) { on_macos!(self.inner.select_previous_tab(), else ()) }
    fn select_tab_at_index(&self, index: usize) { on_macos!(self.inner.select_tab_at_index(index), else { let _ = index; }) }
    fn num_tabs(&self) -> usize { on_macos!(self.inner.num_tabs(), else 1) }
    fn is_document_edited(&self) -> bool { on_macos!(self.inner.is_document_edited(), else false) }
    fn set_document_edited(&self, edited: bool) { on_macos!(self.inner.set_document_edited(edited), else { let _ = edited; }) }
    fn set_option_as_alt(&self, option_as_alt: OptionAsAlt) { on_macos!(self.inner.set_option_as_alt(option_as_alt), else { let _ = option_as_alt; }) }
    fn option_as_alt(&self) -> OptionAsAlt { on_macos!(self.inner.option_as_alt(), else OptionAsAlt::None) }
    fn set_borderless_game(&self, borderless_game: bool) { on_macos!(self.inner.set_borderless_game(borderless_game), else { let _ = borderless_game; }) }
    fn is_borderless_game(&self) -> bool { on_macos!(self.inner.is_borderless_game(), else false) }
    fn cancel_pending_hide(&self) { on_macos!(self.inner.cancel_pending_hide(), else ()) }
    fn has_pending_hide(&self) -> bool { on_macos!(self.inner.has_pending_hide(), else false) }

    #[cfg(target_os = "macos")]
    fn ns_view(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSView>> {
        on_macos!(self.inner.ns_view(), else None)
    }

    #[cfg(target_os = "macos")]
    fn ns_window(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSWindow>> {
        on_macos!(self.inner.ns_window(), else None)
    }

    #[cfg(target_os = "macos")]
    fn source_ns_window(&self) -> Option<rune_objc::Retained<rune_objc::app_kit::NSWindow>> {
        on_macos!(self.inner.source_ns_window(), else None)
    }

    fn mouse_down_can_move_window(&self) -> bool {
        on_macos!(self.inner.mouse_down_can_move_window(), else true)
    }

    fn set_mouse_down_can_move_window(&self, can_move: bool) {
        on_macos!(self.inner.set_mouse_down_can_move_window(can_move), else { let _ = can_move; })
    }

    fn set_content_aspect_ratio(&self, ratio: Option<(f64, f64)>) {
        on_macos!(self.inner.set_content_aspect_ratio(ratio), else { let _ = ratio; })
    }

    #[cfg(target_os = "macos")]
    fn adopt_into_panel(
        &self,
        panel: &rune_objc::app_kit::NSWindow,
        ordinary: bool,
        hit_test: Option<std::rc::Rc<dyn Fn(f32, f32) -> bool>>,
    ) -> bool {
        on_macos!(self.inner.adopt_into_panel(panel, ordinary, hit_test), else {
            let _ = (panel, ordinary, hit_test);
            false
        })
    }

    #[cfg(target_os = "macos")]
    fn detach_from_panel(&self) {
        on_macos!(self.inner.detach_from_panel(), else ())
    }

    #[cfg(target_os = "macos")]
    fn set_drag_destination(
        &self,
        dragged_types: &[&str],
        handler: Option<std::rc::Rc<dyn MacosDragDestination>>,
    ) -> bool {
        on_macos!(self.inner.set_drag_destination(dragged_types, handler), else {
            let _ = (dragged_types, handler);
            false
        })
    }

    #[cfg(target_os = "macos")]
    fn set_a11y_view_handler(
        &self,
        handler: Option<std::rc::Rc<dyn MacosA11yViewHandler>>,
    ) -> Option<u64> {
        on_macos!(self.inner.set_a11y_view_handler(handler), else { let _ = handler; None })
    }

    fn set_ime_document(&self, doc: Option<MacosImeDocument>) {
        on_macos!(self.inner.set_ime_document(doc), else { let _ = doc; })
    }

    fn take_ime_clauses(&self, preedit: &str) -> Vec<(Range<usize>, bool)> {
        on_macos!(self.inner.take_ime_clauses(preedit), else { let _ = preedit; Vec::new() })
    }

    fn take_ime_replacement(&self) -> Option<Range<usize>> {
        on_macos!(self.inner.take_ime_replacement(), else None)
    }

    fn take_direct_commit(&self) -> Option<String> {
        on_macos!(self.inner.take_direct_commit(), else None)
    }

    fn take_dead_key_preedit(&self) -> Option<(String, Option<(usize, usize)>)> {
        on_macos!(self.inner.take_dead_key_preedit(), else None)
    }

    fn take_key_commands(&self) -> Vec<String> {
        on_macos!(self.inner.take_key_commands(), else Vec::new())
    }

    fn take_quick_look(&self) -> Option<(f64, f64)> {
        on_macos!(self.inner.take_quick_look(), else None)
    }

    fn discard_marked_text(&self) -> bool {
        on_macos!(self.inner.discard_marked_text(), else false)
    }

    fn set_fn_key_tracking(&self, enabled: bool) {
        on_macos!(self.inner.set_fn_key_tracking(enabled), else { let _ = enabled; })
    }

    fn take_fn_key_transitions(&self) -> Vec<bool> {
        on_macos!(self.inner.take_fn_key_transitions(), else Vec::new())
    }

    fn set_media_key_tracking(
        &self,
        filter_and_wake: Option<Arc<dyn Fn(i16, isize, usize) -> bool + Send + Sync>>,
    ) {
        on_macos!(self.inner.set_media_key_tracking(filter_and_wake), else { let _ = filter_and_wake; })
    }
}

/// macOS-specific builders on [`EventLoopBuilder`].
///
/// Setting `with_activate_ignoring_other_apps(false)` skips both `window_activation_hack` and
/// `activateIgnoringOtherApps:` during launch.
pub trait EventLoopBuilderExtMacOS {
    fn with_activation_policy(&mut self, policy: ActivationPolicy) -> &mut Self;
    fn with_default_menu(&mut self, enable: bool) -> &mut Self;
    fn with_activate_ignoring_other_apps(&mut self, ignore: bool) -> &mut Self;
    fn with_init_before_finish_launching(&mut self, early: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtMacOS for EventLoopBuilder<T> {
    fn with_activation_policy(&mut self, policy: ActivationPolicy) -> &mut Self { self.macos.activation_policy = policy; self.macos.activation_policy_explicit = true; self }
    fn with_default_menu(&mut self, enable: bool) -> &mut Self { self.macos.default_menu = enable; self }
    fn with_activate_ignoring_other_apps(&mut self, ignore: bool) -> &mut Self { self.macos.activate_ignoring_other_apps = ignore; self }
    fn with_init_before_finish_launching(&mut self, early: bool) -> &mut Self { self.macos.init_before_finish_launching = early; self }
}

/// macOS-specific methods on [`ActiveEventLoop`].
pub trait ActiveEventLoopExtMacOS {
    fn hide_application(&self);
    fn hide_other_applications(&self);
    fn set_allows_automatic_window_tabbing(&self, enabled: bool);
    fn allows_automatic_window_tabbing(&self) -> bool;
}

impl ActiveEventLoopExtMacOS for ActiveEventLoop {
    fn hide_application(&self) { on_macos!(self.inner.hide_application(), else ()) }
    fn hide_other_applications(&self) { on_macos!(self.inner.hide_other_applications(), else ()) }
    fn set_allows_automatic_window_tabbing(&self, enabled: bool) { on_macos!(self.inner.set_allows_automatic_window_tabbing(enabled), else { let _ = enabled; }) }
    fn allows_automatic_window_tabbing(&self) -> bool { on_macos!(self.inner.allows_automatic_window_tabbing(), else false) }
}

/// macOS-specific monitor identifier accessors on [`MonitorHandle`].
pub trait MonitorHandleExtMacOS {
    /// Returns the macOS `CGDirectDisplayID` (or `0` if not backed by a macOS display).
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtMacOS for MonitorHandle {
    fn native_id(&self) -> u32 {
        match *self.native_id_info() {
            MonitorNativeId::MacOS { display_id } => display_id,
            _ => 0,
        }
    }
}

// --- Direct AppKit hooks (zero global TLS/Mutex shims) ---

/// Returns `true` if AppKit's global `NSApp` singleton has already been initialized.
#[cfg(target_os = "macos")]
pub fn has_shared_application() -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::has_shared_application()
    }
    #[cfg(not(feature = "macos"))]
    {
        false
    }
}

/// Installs the default macOS Application menu on the main thread when deferred during launch.
pub fn install_default_menu() {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::app::install_default_menu_hook();
}

/// Returns whether AppKit's current `NSEvent` is the first-mouse activation click.
pub fn current_event_is_first_mouse() -> bool {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::gestures::current_event_is_first_mouse()
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        false
    }
}

/// Returns whether AppKit is actively inside `-[NSApplication sendEvent:]` for a `ScrollWheel`
/// event on the current thread (`false` between events, unlike `NSApp.currentEvent`).
pub fn is_dispatching_scroll_wheel() -> bool {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::send_event::is_dispatching_scroll_wheel()
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        false
    }
}

/// Consumes non-`noop:` `doCommandBySelector:` selector names recorded for `window_id`, once.
pub fn take_key_commands(window_id: WindowId) -> Vec<String> {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::app::take_key_commands(window_id)
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        let _ = window_id;
        Vec::new()
    }
}

/// Consumes a pending `quickLookWithEvent:` logical view point `(x, y)` for `window_id`, once.
pub fn take_quick_look(window_id: WindowId) -> Option<(f64, f64)> {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::app::take_quick_look(window_id)
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        let _ = window_id;
        None
    }
}

/// Enables or disables Fn (Globe) key tracking on the `RuneView` identified by `window_id`.
pub fn set_fn_key_tracking(window_id: WindowId, enabled: bool) {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::app::set_fn_key_tracking(window_id, enabled);
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    let _ = (window_id, enabled);
}

/// Drains recorded Fn (Globe) key press/release transitions for `window_id`, oldest first.
pub fn take_fn_key_transitions(window_id: WindowId) -> Vec<bool> {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        crate::macos::app::take_fn_key_transitions(window_id)
    }
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    {
        let _ = window_id;
        Vec::new()
    }
}

/// Clears any hardware media-key handler armed on the `RuneView` identified by `window_id`.
pub fn clear_media_key_tracking(window_id: WindowId) {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::app::clear_media_key_tracking(window_id);
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    let _ = window_id;
}

/// Detaches any adopted panel registered on `source`'s `RuneWindowDelegate`.
#[cfg(target_os = "macos")]
pub fn detach_panel(source: &rune_objc::app_kit::NSWindow) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::detach_panel_for_source(source);
    #[cfg(not(feature = "macos"))]
    let _ = source;
}

/// Registers the standard Edit/Window menu responder callback handled natively by `RuneView`.
#[cfg(target_os = "macos")]
pub fn set_standard_menu_action_handler(
    handler: Option<fn(&rune_objc::app_kit::NSView, rune_objc::Sel)>,
) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::set_standard_menu_action_handler(handler);
    #[cfg(not(feature = "macos"))]
    let _ = handler;
}

/// Registers the `validateMenuItem:` callback handled natively by `RuneView`.
#[cfg(target_os = "macos")]
pub fn set_standard_menu_validator(
    validator: Option<fn(&rune_objc::app_kit::NSView, &rune_objc::app_kit::NSMenuItem) -> bool>,
) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::set_standard_menu_validator(validator);
    #[cfg(not(feature = "macos"))]
    let _ = validator;
}

/// Registers the Dock menu provider invoked by `RuneApplicationDelegate::applicationDockMenu:`.
#[cfg(target_os = "macos")]
pub fn set_dock_menu_provider(
    provider: Option<
        Box<dyn Fn() -> Option<rune_objc::Retained<rune_objc::app_kit::NSMenu>>>,
    >,
) -> Result<(), &'static str> {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::set_dock_menu_provider(provider)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = provider;
        Err("macOS AppKit backend is not enabled")
    }
}

/// Registers the reopen handler invoked by
/// `RuneApplicationDelegate::applicationShouldHandleReopen:hasVisibleWindows:`. Returns `false`
/// off the main thread or when a foreign `NSApplicationDelegate` owns the application.
#[cfg(target_os = "macos")]
pub fn set_reopen_handler(handler: Option<Box<dyn Fn(bool) -> bool>>) -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::set_reopen_handler(handler)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = handler;
        false
    }
}

/// Registers the termination reply handler invoked by
/// `RuneApplicationDelegate::applicationShouldTerminate:`. Returns `false` if a foreign
/// application delegate already owns termination handling.
#[cfg(target_os = "macos")]
pub fn set_should_terminate_handler(handler: Option<fn() -> usize>) -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::set_should_terminate_handler(handler)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = handler;
        false
    }
}

/// Registers an optional main-thread callback consulted by
/// `RuneApplicationDelegate::applicationWillTerminate:`. Returning `true` suppresses
/// `LoopExiting` until the caller invokes [`trigger_internal_exit`].
#[cfg(target_os = "macos")]
pub fn set_will_terminate_defer_handler(handler: Option<fn() -> bool>) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::set_will_terminate_defer_handler(handler);
    #[cfg(not(feature = "macos"))]
    let _ = handler;
}

/// Registers an optional main-thread callback invoked at the start of
/// `RuneApplicationDelegate::applicationDidFinishLaunching:`, before initial events are
/// dispatched (while AppKit's launch Apple Event is still current).
#[cfg(target_os = "macos")]
pub fn set_did_finish_launching_handler(handler: Option<fn()>) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::set_did_finish_launching_handler(handler);
    #[cfg(not(feature = "macos"))]
    let _ = handler;
}

/// Synchronously runs `RuneApplicationDelegate`'s idempotent `LoopExiting` teardown on the main
/// thread (used to finish a termination deferred by [`set_will_terminate_defer_handler`]).
#[cfg(target_os = "macos")]
pub fn trigger_internal_exit() {
    #[cfg(feature = "macos")]
    crate::macos::hooks::trigger_internal_exit();
}

/// Returns `true` when a non-Rune `NSApplicationDelegate` already implements
/// `application:continueUserActivity:restorationHandler:`.
#[cfg(target_os = "macos")]
pub fn has_foreign_continue_user_activity_delegate() -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::has_foreign_continue_user_activity_delegate()
    }
    #[cfg(not(feature = "macos"))]
    {
        false
    }
}

/// Registers the user-activity handler invoked by
/// `RuneApplicationDelegate::application:continueUserActivity:restorationHandler:`. Returns
/// `false` if a foreign application delegate already implements it.
#[cfg(target_os = "macos")]
pub fn set_continue_user_activity_handler(
    handler: Option<fn(&rune_objc::AnyObject) -> bool>,
) -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::set_continue_user_activity_handler(handler)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = handler;
        false
    }
}

/// Registers the APNs remote-notification handlers invoked by `RuneApplicationDelegate`
/// (`application:didRegisterForRemoteNotificationsWithDeviceToken:`,
/// `application:didFailToRegisterForRemoteNotificationsWithError:`, and
/// `application:didReceiveRemoteNotification:`). Returns `false` off the main thread or when a
/// foreign `NSApplicationDelegate` owns the application.
#[cfg(target_os = "macos")]
pub fn set_remote_notification_handlers(
    did_register: Option<fn(Option<&rune_objc::AnyObject>)>,
    did_fail: Option<fn(Option<&rune_objc::AnyObject>)>,
    did_receive: Option<fn(Option<&rune_objc::AnyObject>)>,
) -> bool {
    #[cfg(feature = "macos")]
    {
        crate::macos::hooks::set_remote_notification_handlers(did_register, did_fail, did_receive)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = (did_register, did_fail, did_receive);
        false
    }
}

/// Clears the installed [`MacosA11yViewHandler`] on `view` when it is a `RuneView` whose
/// current registration matches `token`.
#[cfg(target_os = "macos")]
pub fn clear_a11y_view_handler(view: &rune_objc::app_kit::NSView, token: u64) {
    #[cfg(feature = "macos")]
    crate::macos::a11y::clear_view_handler(view, token);
    #[cfg(not(feature = "macos"))]
    let _ = (view, token);
}

/// Resolves the canonical AppKit `NSCursor` for `icon` without calling `-[NSCursor set]`.
///
/// Must be called on the macOS main thread so AppKit cursor access and thread-local caches stay
/// strictly on the main thread.
#[cfg(target_os = "macos")]
pub fn ns_cursor_for_icon(
    icon: crate::cursor::CursorIcon,
) -> rune_objc::Retained<rune_objc::app_kit::NSCursor> {
    #[cfg(feature = "macos")]
    {
        crate::macos::cursor::cursor_from_icon(icon)
    }
    #[cfg(not(feature = "macos"))]
    {
        let _ = icon;
        rune_objc::app_kit::NSCursor::arrow_cursor()
    }
}

/// Returns the main-thread cached transparent `NSCursor` for hidden pointer cursors.
#[cfg(target_os = "macos")]
pub fn invisible_ns_cursor() -> rune_objc::Retained<rune_objc::app_kit::NSCursor> {
    #[cfg(feature = "macos")]
    {
        crate::macos::cursor::invisible_cursor()
    }
    #[cfg(not(feature = "macos"))]
    {
        rune_objc::app_kit::NSCursor::arrow_cursor()
    }
}
/// Public-AppKit `Ctrl+Tab`/`Ctrl+Shift+Tab`/`Ctrl+Escape` hook for host-owned `NSWindow` /
/// `NSPanel` subclasses (such as `RuneOverlayPanel`) that host a `RuneView`.
///
/// Must be called on the macOS main thread at the start of `-[NSWindow sendEvent:]`, before
/// forwarding to `super`. Returns `true` when handled and `super sendEvent:` must be skipped.
/// Always returns `false` when `apple-private-apis` is enabled or `macos` is off.
#[doc(hidden)]
#[cfg(target_os = "macos")]
pub fn handle_macos_ctrl_key_down(
    window: &rune_objc::app_kit::NSWindow,
    event: &rune_objc::app_kit::NSEvent,
) -> bool {
    #[cfg(all(feature = "macos", not(feature = "apple-private-apis")))]
    {
        crate::macos::send_event::handle_window_ctrl_key_down(window, event)
    }
    #[cfg(not(all(feature = "macos", not(feature = "apple-private-apis"))))]
    {
        let _ = (window, event);
        false
    }
}
/// Delivers a synthetic `effectiveAppearance` KVO change dictionary to `window`'s
/// `RuneWindowDelegate` appearance observer.
#[doc(hidden)]
#[cfg(target_os = "macos")]
pub fn deliver_appearance_kvo_change(
    window: &rune_objc::app_kit::NSWindow,
    change: &rune_objc::foundation::NSDictionary,
) {
    #[cfg(feature = "macos")]
    crate::macos::hooks::deliver_appearance_kvo_change(window, change);
    #[cfg(not(feature = "macos"))]
    let _ = (window, change);
}

#[doc(hidden)]
pub use super::macos_quit_key::{
    QuitKeyAction, QuitKeyInput, QuitKeyTracker, is_command_only, is_quit_key_chars,
};
pub use super::macos_quit_key::{QuitKeyPhase, set_quit_key_interception};
pub mod work_interval;
