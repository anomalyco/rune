//! Runtime-tracked menu access-key underline cues and lone-Alt / F10 / `Alt+<key>` activation.
//!
//! Tracks Alt press/release on physical input (even when `App::modifier_keys` is off) and on
//! direct logical `Runtime::key(Key::Modifier { .. })` events so `rune_kit::Menubar` needs no
//! extra app state and respects Windows' `SPI_GETKEYBOARDCUES` accessibility preference.

use std::cell::Cell;

use super::*;
use crate::runtime::motion::live_check::fold_retained;
use crate::{Key, KeyEvent, Modifier, Mods, PhysicalInput, PhysicalKeyCode as Code};

rune_core::tls::thread_local! {
    static KEYBOARD_CUES: Cell<bool> = const { Cell::new(false) };
    static HAS_NATIVE_MENUBAR: Cell<bool> = const { Cell::new(false) };
    static FOCUS_TARGET_KEYS: std::cell::RefCell<(Option<String>, Option<String>)> =
        const { std::cell::RefCell::new((None, None)) };
}

/// Returns whether `f` matches either the currently focused element's key or a pending
/// `Tx::focus` / `Tx::focus_when_shown` target key during the active view build.
///
/// Returns `false` outside a view build. Viewport-culled canvases (such as `NodeGraph`) use this
/// to keep a focused or focus-targeted off-screen element mounted so focus lands and
/// `on_focus_change` can reveal it.
pub fn focus_target_key_matches(mut f: impl FnMut(&str) -> bool) -> bool {
    FOCUS_TARGET_KEYS.with(|cell| {
        let keys = cell.borrow();
        keys.0.as_deref().is_some_and(&mut f) || keys.1.as_deref().is_some_and(f)
    })
}

/// RAII scope restoring [`FOCUS_TARGET_KEYS`] after a view measurement pass.
#[doc(hidden)] pub struct FocusTargetKeysGuard((Option<String>, Option<String>));

impl Drop for FocusTargetKeysGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.0);
        FOCUS_TARGET_KEYS.with(|cell| cell.replace(prev));
    }
}

/// Whether menu access-key underlines should be drawn during the active view build.
///
/// Returns `true` when Windows' `SPI_GETKEYBOARDCUES` setting is on (or overridden via
/// [`Runtime::set_keyboard_cues`]), while a lone Alt key is held over a reachable menu bar, or
/// while keyboard cues are latched via [`Tx::set_keyboard_cues`]. Returns `false` outside a view
/// build.
pub fn keyboard_cues_visible() -> bool {
    KEYBOARD_CUES.get()
}

/// Runs `f` with [`keyboard_cues_visible`] reporting `show`.
#[doc(hidden)] pub fn with_keyboard_cues<T>(show: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            KEYBOARD_CUES.set(self.0);
        }
    }
    let _restore = Restore(KEYBOARD_CUES.replace(show));
    f()
}

/// Whether the active window currently serves a live native menu bar during the active view build.
///
/// Mirrors [`Cx::has_native_menubar`](crate::Cx::has_native_menubar) without threading `Cx`
/// through helper constructors (matching [`keyboard_cues_visible`]). Returns `false` outside a
/// view build.
pub fn has_native_menubar() -> bool {
    HAS_NATIVE_MENUBAR.get()
}

/// Runs `f` with [`has_native_menubar`] reporting `has`.
#[doc(hidden)] pub fn with_native_menubar<T>(has: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            HAS_NATIVE_MENUBAR.set(self.0);
        }
    }
    let _restore = Restore(HAS_NATIVE_MENUBAR.replace(has));
    f()
}

/// Queries Windows' "Underline access keys when available" preference (`SPI_GETKEYBOARDCUES`).
/// Always returns `false` on non-Windows targets.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[doc(hidden)] pub fn system_keyboard_cues() -> bool {
    #[cfg(target_os = "windows")]
    {
        crate::runtime::host_hooks::win32_access_key_cues()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Per-window access-key cue and lone-Alt tap state owned by `KeyboardState`.
#[derive(Default)]
#[doc(hidden)] pub struct AccessKeyState {
    /// OS preference (`SPI_GETKEYBOARDCUES` on Windows) or headless override.
    #[doc(hidden)] pub system_always_show: bool,
    /// A lone Alt key (`AltLeft` or `AltRight`, not `AltGraph`) is currently held down.
    alt_down: bool,
    /// The held Alt press has not been combined with any other key, modifier, pointer press, or
    /// focus loss, so its non-inferred release completes a lone-Alt tap.
    alt_tap_armed: bool,
    /// Latched while a menubar is armed or showing a keyboard-opened menu.
    cues_latched: bool,
    /// An upcoming physical `AltLeft`/`AltRight` release is queued behind the current
    /// `PhysicalInput::Modifiers` event in the same frame batch.
    defer_alt_release: bool,
    /// Key of the element focused before entering the menubar via Alt / F10 / `Alt+<key>`.
    saved_focus: Option<String>,
}

impl AccessKeyState {
    #[inline]
    #[doc(hidden)] pub fn show_cues(&self) -> bool {
        self.system_always_show || self.alt_down || self.cues_latched
    }

    #[inline]
    #[doc(hidden)] pub fn cues_latched(&self) -> bool {
        self.cues_latched
    }

    #[inline]
    #[doc(hidden)] pub fn set_system_always_show(&mut self, always: bool) -> bool {
        let before = self.show_cues();
        self.system_always_show = always;
        self.show_cues() != before
    }

    #[inline]
    #[doc(hidden)] pub fn set_cues_latched(&mut self, latched: bool) -> bool {
        let before = self.show_cues();
        self.cues_latched = latched;
        self.show_cues() != before
    }

    #[inline]
    #[doc(hidden)] pub fn set_defer_alt_release(&mut self, defer: bool) {
        self.defer_alt_release = defer;
    }

    /// Whether `event` is a `Modifiers` update clearing `alt` while a lone-Alt tap is armed.
    ///
    /// Hosts such as Windows (`WM_SYSKEYUP`) emit `ModifiersChanged` immediately before the
    /// matching physical `Alt` key-up. Queueing that update when the window is at rest keeps both
    /// events in the same frame batch so `defer_alt_release` preserves the tap, matching
    /// `App::modifier_keys(true)` without requiring it.
    #[inline]
    #[doc(hidden)] pub fn alt_release_pending(&self, event: &PhysicalInput) -> bool {
        self.alt_down
            && self.alt_tap_armed
            && matches!(event, PhysicalInput::Modifiers(m) if !m.alt)
    }

    #[inline]
    #[doc(hidden)] pub fn disarm_alt_tap(&mut self) {
        self.alt_tap_armed = false;
    }

    /// Clears transient Alt/cue state (on window deactivation or focus loss) while keeping
    /// saved menu-return focus so dismissing a still-focused menu bar restores the prior control.
    /// Returns whether [`Self::show_cues`] changed.
    #[inline]
    #[doc(hidden)] pub fn clear_transient(&mut self) -> bool {
        let before = self.show_cues();
        self.alt_down = false;
        self.alt_tap_armed = false;
        self.cues_latched = false;
        self.defer_alt_release = false;
        self.show_cues() != before
    }

    #[inline]
    #[doc(hidden)] pub fn save_focus(&mut self, key: Option<String>) {
        self.saved_focus = key;
    }

    #[inline]
    #[doc(hidden)] pub fn take_saved_focus(&mut self) -> Option<String> {
        self.saved_focus.take()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_saved_focus(&mut self) {
        self.saved_focus = None;
    }
}

fn plain_alt_modifier(code: Code, logical: Option<Modifier>, alt_graph: bool) -> Option<Modifier> {
    if alt_graph {
        return None;
    }
    match logical {
        Some(Modifier::AltLeft) => Some(Modifier::AltLeft),
        Some(Modifier::AltRight) => Some(Modifier::AltRight),
        Some(_) => None,
        None => match code {
            Code::AltLeft => Some(Modifier::AltLeft),
            Code::AltRight => Some(Modifier::AltRight),
            _ => None,
        },
    }
}

impl RuntimeCore {
    /// Scopes the currently focused and pending-focus element keys for [`focus_target_key_matches`]
    /// during a view measurement pass.
    #[doc(hidden)] pub fn scope_focus_target_keys(&self) -> FocusTargetKeysGuard {
        let focused = self.kbd.focus.path().and_then(|path| {
            self.tree
                .find_path(path, |i| !self.subtree_exiting(i))
                .and_then(|i| self.tree.node(i).key.as_deref().map(str::to_owned))
        });
        let requested = match &self.kbd.focus_request {
            Some(focus_machine::FocusRequest::Focus(_, key, _, _)) => Some(key.clone()),
            Some(focus_machine::FocusRequest::Blur | focus_machine::FocusRequest::StepIn { .. }) => {
                None
            }
            None => self.kbd.focus_owed.as_ref().map(|(_, key, _, _)| key.clone()),
        };
        FocusTargetKeysGuard(FOCUS_TARGET_KEYS.with(|cell| cell.replace((focused, requested))))
    }

    /// Sets whether menu access-key underline cues are always visible (mirroring Windows'
    /// `SPI_GETKEYBOARDCUES` preference).
    pub fn set_keyboard_cues(&mut self, always_show: bool) {
        if self.kbd.access_keys.set_system_always_show(always_show) {
            self.commit.dirty = true;
        }
    }

    /// Whether menu access-key underline cues are currently visible (from `SPI_GETKEYBOARDCUES` /
    /// [`Self::set_keyboard_cues`], a held Alt key, or latched menubar keyboard activation).
    #[inline]
    pub fn keyboard_cues(&self) -> bool {
        self.kbd.access_keys.show_cues()
    }

    /// Re-samples Windows' `SPI_GETKEYBOARDCUES` preference and dirties the view when visibility changes.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_keyboard_cues(&mut self) -> bool {
        let changed = self.kbd.access_keys.set_system_always_show(system_keyboard_cues());
        if changed {
            self.commit.dirty = true;
        }
        changed
    }

    /// The active reachable element with [`El::on_menu_bar_key`], preferring one that contains
    /// keyboard focus, else the last in tree order. Blocked behind active modals or `El::inert`.
    #[doc(hidden)] pub fn find_menu_bar_key(&self) -> Option<usize> {
        let mut fallback = None;
        crate::runtime::input::for_each_rev_present_safe(&self.tree, |i| {
            let has = self.tree.node(i)
                .handlers
                .get()
                .is_some_and(|h| h.menu_bar_key.is_some());
            if !has || !self.allowed(i) || self.subtree_exiting(i) || self.subtree_unmounted(i) {
                return std::ops::ControlFlow::Continue(());
            }
            if self.focus_inside_layer(i) {
                return std::ops::ControlFlow::Break(i);
            }
            if fallback.is_none() {
                fallback = Some(i);
            }
            std::ops::ControlFlow::Continue(())
        })
        .or(fallback)
    }

    #[inline]
    #[doc(hidden)] pub fn has_menu_bar_key(&self) -> bool {
        self.find_menu_bar_key().is_some()
    }

    /// Dispatches `ev` to the active reachable [`El::on_menu_bar_key`] handler, if any.
    #[doc(hidden)] pub fn dispatch_menu_bar_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(idx) = self.find_menu_bar_key() else { return false };
        let Some(f) = self.tree.node(idx).handlers.get().and_then(|h| h.menu_bar_key.clone())
        else {
            return false;
        };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.node(idx).flow() == crate::el::Flow::Rtl);
        let took = Tx::took(f(app.states(), ev, tx), tx);
        tx.key_rtl = rtl;
        if took && self.is_node_local_only(idx) {
            tx.local_only = true;
        }
        took
    }

    /// The active reachable element with [`El::on_menu_shortcut`] (`fallback == false`) or
    /// [`El::on_menu_shortcut_fallback`] (`fallback == true`), preferring one that contains
    /// keyboard focus, else the last in tree order. Blocked behind active modals or `El::inert`.
    pub(crate) fn find_menu_shortcut(&self, fallback: bool) -> Option<usize> {
        let mut found = None;
        crate::runtime::input::for_each_rev_present_safe(&self.tree, |i| {
            let has = self.tree.node(i).handlers.get().is_some_and(|h| {
                if fallback { h.menu_shortcut_fallback.is_some() } else { h.menu_shortcut.is_some() }
            });
            if !has || !self.allowed(i) || self.subtree_exiting(i) || self.subtree_unmounted(i) {
                return std::ops::ControlFlow::Continue(());
            }
            if self.focus_inside_layer(i) {
                return std::ops::ControlFlow::Break(i);
            }
            if found.is_none() {
                found = Some(i);
            }
            std::ops::ControlFlow::Continue(())
        })
        .or(found)
    }

    /// Dispatches `ev` to the active reachable in-window menu shortcut handler (`fallback == false`
    /// for eager shortcuts ahead of focused controls, `fallback == true` for `keys_first`
    /// shortcuts after focused controls and `App::on_key` decline).
    #[doc(hidden)] pub fn dispatch_menu_shortcut(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
        fallback: bool,
    ) -> bool {
        let Some(idx) = self.find_menu_shortcut(fallback) else { return false };
        let Some(f) = self.tree.node(idx).handlers.get().and_then(|h| {
            if fallback { h.menu_shortcut_fallback.clone() } else { h.menu_shortcut.clone() }
        }) else {
            return false;
        };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.node(idx).flow() == crate::el::Flow::Rtl);
        let took = Tx::took(f(app.states(), ev, tx), tx);
        tx.key_rtl = rtl;
        if took && self.is_node_local_only(idx) {
            tx.local_only = true;
        }
        took
    }

    /// Whether the currently focused element (or an ancestor inside the same active modal) opted
    /// into [`crate::El::claims_menu_keys`].
    #[doc(hidden)] pub fn focus_claims_menu_keys(&self) -> bool {
        let Some(start) = self.focused_index() else { return false };
        let modal = self.active_modal_boundary(start);
        let mut cur = Some(start);
        for _ in 0..self.tree.live_len() {
            let Some(j) = cur.filter(|&k| self.tree.is_alive(k)) else { break };
            if !self.allowed(j)
                || self.subtree_exiting(j)
                || modal.is_some_and(|m| !self.in_modal_boundary(m, j))
            {
                break;
            }
            if self.tree.node(j).focus.claims_menu_keys {
                return true;
            }
            cur = crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
                .or_else(|| self.tree.get_node(j).and_then(|n| n.parent()));
        }
        false
    }

    /// Runs fallback in-window menu shortcuts after focused controls and `App::on_key` decline.
    /// When the focused view sets [`crate::El::claims_menu_keys`], eager (`!keys_first`)
    /// shortcuts were held back before focus routing and are offered here first.
    #[doc(hidden)] pub fn dispatch_fallback_menu_shortcut(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        (self.focus_claims_menu_keys() && self.dispatch_menu_shortcut(app, ev, tx, false))
            || self.dispatch_menu_shortcut(app, ev, tx, true)
    }

    /// Completes a key press after a focused handler called [`Tx::defer_to_menu`] and returned
    /// `false`: offers in-window menu shortcuts directly (skipping outer `El::on_key` and
    /// `App::on_key`), or returns `Ignored` so a pending host `Unhandled::Menu` runs.
    #[doc(hidden)] pub fn finish_deferred_menu_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        tx: &mut Tx,
    ) -> crate::runtime::input::KeyOutcome {
        if !repeat
            && !self.composing(app)
            && !app.playground_typing()
            && (self.dispatch_menu_shortcut(app, ev, tx, false)
                || self.dispatch_menu_shortcut(app, ev, tx, true))
        {
            return crate::runtime::input::KeyOutcome::Handled;
        }
        crate::runtime::input::KeyOutcome::Ignored
    }

    /// Offers plain `F10` or pure `Alt+<char>` chords to the reachable [`El::on_menu_bar_key`].
    #[doc(hidden)] pub fn focus_menu_bar_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let is_f10 = ev.key == Key::Function(10) && ev.mods == Mods::default();
        let is_alt_chord = ev.mods.alt
            && !(ev.mods.ctrl || ev.mods.cmd || ev.mods.logo || ev.mods.shift)
            && !tx.key_modifier_state.alt_graph()
            && !tx.key_modifier_state.hyper()
            && !tx.key_modifier_state.xkb_meta()
            && (matches!(&ev.key, Key::Text(t) if !t.trim().is_empty()) || tx.key_base.is_some());
        if !is_f10 && !is_alt_chord {
            return false;
        }
        if is_f10 && tx.key_repeat {
            return self.has_menu_bar_key();
        }
        self.dispatch_menu_bar_key(app, ev, tx)
    }

    /// Updates lone-Alt tap and hold cue state from a physical input event, dispatching a lone-Alt
    /// release to [`El::on_menu_bar_key`] when unconsumed. Returns `(consumed, cues_changed)`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn handle_physical_access_keys(
        &mut self,
        app: &mut dyn AppDriver,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        consumed: bool,
        tx: &mut Tx,
        live: &mut Option<bool>,
        local: &mut Option<bool>,
        retained: &mut Option<bool>,
    ) -> (bool, bool) {
        let has_bar = self.has_menu_bar_key();
        let before = self.kbd.access_keys.show_cues();
        let defer_alt = std::mem::take(&mut self.kbd.access_keys.defer_alt_release);
        let composing = self.composing(app);
        let alt_graph = self.kbd.key_modifier_state.alt_graph()
            || logical_modifier == Some(Modifier::AltGraph);
        let mut ran = false;
        match *event {
            PhysicalInput::FocusLost => {
                self.kbd.access_keys.clear_transient();
            }
            PhysicalInput::Modifiers(m) => {
                if m.ctrl || m.shift || m.logo || m.cmd || alt_graph {
                    self.kbd.access_keys.disarm_alt_tap();
                }
                if !m.alt && self.kbd.access_keys.alt_down && !defer_alt {
                    self.kbd.access_keys.alt_down = false;
                    self.kbd.access_keys.alt_tap_armed = false;
                }
            }
            PhysicalInput::Key { key, mods, pressed, repeat, .. } => {
                if let Some(m) = plain_alt_modifier(key, logical_modifier, alt_graph) {
                    if pressed {
                        if !repeat {
                            let clean = has_bar
                                && !consumed
                                && !composing
                                && !mods.ctrl
                                && !mods.shift
                                && !mods.logo
                                && !mods.cmd;
                            if clean {
                                self.kbd.access_keys.alt_down = true;
                                self.kbd.access_keys.alt_tap_armed = true;
                            } else {
                                self.kbd.access_keys.alt_tap_armed = false;
                            }
                        }
                    } else {
                        let fire = self.kbd.access_keys.alt_tap_armed && !consumed && !composing;
                        self.kbd.access_keys.alt_down = false;
                        self.kbd.access_keys.alt_tap_armed = false;
                        if fire {
                            let ev = KeyEvent {
                                key: Key::Modifier { modifier: m, pressed: false },
                                mods: Mods::default(),
                            };
                            let mut one = self.transaction(app);
                            one.by_keys = true;
                            one.physical_key = Some(key);
                            one.focused = self.focused_key().map(std::rc::Rc::<str>::from);
                            one.text_focused = self.text_focused();
                            one.key_repeat = false;
                            let took = self.dispatch_menu_bar_key(app, &ev, &mut one);
                            fold_live(live, took, &one);
                            fold_local(local, took, &one);
                            fold_retained(retained, took, &one);
                            if took && one.live_only { one.strip_live_only_motion(); }
                            ran = took;
                            merge(tx, one);
                        }
                    }
                } else if pressed {
                    self.kbd.access_keys.disarm_alt_tap();
                    if alt_graph {
                        self.kbd.access_keys.alt_down = false;
                    }
                }
            }
        }
        let cues_changed = self.kbd.access_keys.show_cues() != before;
        if cues_changed {
            self.commit.dirty = true;
            *live = Some(false);
            *retained = Some(false);
        }
        (ran, cues_changed)
    }

    /// Updates lone-Alt tap and hold cue state for direct logical `Runtime::key(Key::Modifier)`
    /// calls that bypassed `dispatch_physical`.
    #[doc(hidden)] pub fn handle_logical_modifier_access_keys(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        one: &mut Tx,
    ) -> bool {
        let Key::Modifier { modifier, pressed } = ev.key else { return false };
        let has_bar = self.has_menu_bar_key();
        let before = self.kbd.access_keys.show_cues();
        let composing = self.composing(app);
        let alt_graph = self.kbd.key_modifier_state.alt_graph();
        let mut ran = false;
        match modifier {
            Modifier::AltLeft | Modifier::AltRight if !alt_graph => {
                if pressed {
                    let clean = has_bar
                        && !composing
                        && !ev.mods.ctrl
                        && !ev.mods.shift
                        && !ev.mods.logo
                        && !ev.mods.cmd;
                    if clean {
                        self.kbd.access_keys.alt_down = true;
                        self.kbd.access_keys.alt_tap_armed = true;
                    } else {
                        self.kbd.access_keys.alt_tap_armed = false;
                    }
                } else {
                    let fire = self.kbd.access_keys.alt_tap_armed && !composing && !one.key_inferred;
                    self.kbd.access_keys.alt_down = false;
                    self.kbd.access_keys.alt_tap_armed = false;
                    if fire {
                        one.key_repeat = false;
                        ran = self.dispatch_menu_bar_key(app, ev, one);
                    }
                }
            }
            _ => {
                if pressed {
                    self.kbd.access_keys.disarm_alt_tap();
                    if modifier == Modifier::AltGraph {
                        self.kbd.access_keys.alt_down = false;
                    }
                }
            }
        }
        let cues_changed = self.kbd.access_keys.show_cues() != before;
        if cues_changed {
            self.commit.dirty = true;
            if let Some(cold) = one.cold.as_deref_mut() { cold.retained_only = false; }
            return true;
        }
        ran
    }
}
