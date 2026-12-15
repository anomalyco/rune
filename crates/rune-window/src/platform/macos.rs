//! macOS (AppKit) window and event-loop configuration, extension traits, and patched hooks.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Mutex;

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
}

impl WindowExtMacOS for Window {
    fn simple_fullscreen(&self) -> bool { self.platform().macos_simple_fullscreen() }
    fn set_simple_fullscreen(&self, fullscreen: bool) -> bool { self.platform().macos_set_simple_fullscreen(fullscreen) }
    fn has_shadow(&self) -> bool { self.platform().macos_has_shadow() }
    fn set_has_shadow(&self, has_shadow: bool) { self.platform().macos_set_has_shadow(has_shadow); }
    fn set_tabbing_identifier(&self, identifier: &str) { self.platform().macos_set_tabbing_identifier(identifier); }
    fn tabbing_identifier(&self) -> String { self.platform().macos_tabbing_identifier() }
    fn select_next_tab(&self) { self.platform().macos_select_next_tab(); }
    fn select_previous_tab(&self) { self.platform().macos_select_previous_tab(); }
    fn select_tab_at_index(&self, index: usize) { self.platform().macos_select_tab_at_index(index); }
    fn num_tabs(&self) -> usize { self.platform().macos_num_tabs() }
    fn is_document_edited(&self) -> bool { self.platform().macos_is_document_edited() }
    fn set_document_edited(&self, edited: bool) { self.platform().macos_set_document_edited(edited); }
    fn set_option_as_alt(&self, option_as_alt: OptionAsAlt) { self.platform().macos_set_option_as_alt(option_as_alt); }
    fn option_as_alt(&self) -> OptionAsAlt { self.platform().macos_option_as_alt() }
    fn set_borderless_game(&self, borderless_game: bool) { self.platform().macos_set_borderless_game(borderless_game); }
    fn is_borderless_game(&self) -> bool { self.platform().macos_is_borderless_game() }
    fn cancel_pending_hide(&self) { self.platform().macos_cancel_pending_hide(); }
}

/// macOS-specific builders on [`EventLoopBuilder`].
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
    fn hide_application(&self) { self.platform().hide_application(); }
    fn hide_other_applications(&self) { self.platform().hide_other_applications(); }
    fn set_allows_automatic_window_tabbing(&self, enabled: bool) { self.platform().set_allows_automatic_window_tabbing(enabled); }
    fn allows_automatic_window_tabbing(&self) -> bool { self.platform().allows_automatic_window_tabbing() }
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

// --- Patched Rune macOS hooks (wired by the AppKit backend in M1-PR6) ---

static DEFAULT_MENU_INSTALLER: Mutex<Option<fn()>> = Mutex::new(None);
static FIRST_MOUSE_QUERY: Mutex<Option<fn() -> bool>> = Mutex::new(None);

thread_local! {
    static IME_TEXT: RefCell<Option<(String, Range<usize>)>> = const { RefCell::new(None) };
    static IME_CLAUSES: RefCell<Option<(String, Vec<(Range<usize>, bool)>)>> = const { RefCell::new(None) };
    static IME_REPLACEMENT: RefCell<Option<Range<usize>>> = const { RefCell::new(None) };
    static KEY_COMMANDS: RefCell<Option<(u64, Vec<String>)>> = const { RefCell::new(None) };
    static QUICK_LOOK: RefCell<Option<(u64, (f64, f64))>> = const { RefCell::new(None) };
}

/// Installs the default macOS Application menu on the main thread when deferred during launch.
pub fn install_default_menu() {
    let hook = *DEFAULT_MENU_INSTALLER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f();
    }
}

/// Updates the focused text context `(text, selection_byte_range)` read by AppKit `NSTextInputClient`.
pub fn set_ime_text(text: Option<(String, Range<usize>)>) {
    IME_TEXT.with_borrow_mut(|slot| *slot = text);
}

/// Consumes marked-text IME clauses matching `preedit` recorded during `setMarkedText:`.
pub fn take_ime_clauses(preedit: &str) -> Vec<(Range<usize>, bool)> {
    IME_CLAUSES.with_borrow_mut(|slot| match slot.take() {
        Some((text, clauses)) if text == preedit => clauses,
        _ => Vec::new(),
    })
}

/// Consumes the pending reconversion byte range recorded during `setMarkedText:`, once.
pub fn take_ime_replacement() -> Option<Range<usize>> {
    IME_REPLACEMENT.with_borrow_mut(Option::take)
}

/// Consumes non-`noop:` `doCommandBySelector:` selector names recorded for `window_id`, once.
pub fn take_key_commands(window_id: WindowId) -> Vec<String> {
    KEY_COMMANDS.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|(id, _)| *id == window_id.0) {
            slot.take().map_or_else(Vec::new, |(_, cmds)| cmds)
        } else {
            Vec::new()
        }
    })
}

/// Returns whether AppKit's current `NSEvent` is the first-mouse activation click.
pub fn current_event_is_first_mouse() -> bool {
    let hook = *FIRST_MOUSE_QUERY.lock().unwrap_or_else(|e| e.into_inner());
    hook.is_some_and(|f| f())
}

/// Consumes a pending `quickLookWithEvent:` logical view point `(x, y)` for `window_id`, once.
pub fn take_quick_look(window_id: WindowId) -> Option<(f64, f64)> {
    QUICK_LOOK.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|(id, _)| *id == window_id.0) {
            slot.take().map(|(_, pt)| pt)
        } else {
            None
        }
    })
}

/// Backend integration hooks used by the AppKit backend to feed macOS-specific state.
pub mod hooks {
    use super::*;

    pub fn register_default_menu_installer(hook: fn()) {
        *DEFAULT_MENU_INSTALLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn register_first_mouse_query(hook: fn() -> bool) {
        *FIRST_MOUSE_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn read_ime_text() -> Option<(String, Range<usize>)> {
        IME_TEXT.with_borrow(Clone::clone)
    }

    pub fn set_ime_clauses(preedit: String, clauses: Vec<(Range<usize>, bool)>) {
        IME_CLAUSES.with_borrow_mut(|slot| *slot = Some((preedit, clauses)));
    }

    pub fn set_ime_replacement(range: Option<Range<usize>>) {
        IME_REPLACEMENT.with_borrow_mut(|slot| *slot = range);
    }

    pub fn set_key_commands(window_id: WindowId, commands: Vec<String>) {
        KEY_COMMANDS.with_borrow_mut(|slot| *slot = Some((window_id.0, commands)));
    }

    pub fn set_quick_look(window_id: WindowId, point: (f64, f64)) {
        QUICK_LOOK.with_borrow_mut(|slot| *slot = Some((window_id.0, point)));
    }
}