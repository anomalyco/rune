//! The focus machine: which element has keyboard focus, how focus shows, and where Tab starts
//! while nothing has it. `step` decides; `Runtime::set_focus` and the input routes feed it and
//! carry out what it returns (the IME, links and the inputs' own focus flags follow a move).
//!
//! The pieces it keeps apart, as a browser does:
//! - [`Focus`]: nothing focused, or one element. Only an element the pointer lit as a
//!   `focus_highlight` row is `hovered`, and only while nothing is focused is there a starting
//!   point for Tab (`from`) or a focus a press just took away (`blurred`).
//! - [`Modality`]: whether focus shows (CSS `:focus-visible`'s heuristic). It outlives a blur,
//!   so focus a closing modal hands back shows as it did.
//! - [`TypeSelect`]: a list's typed prefix, which a pause ends.
use crate::machine::Effects;

/// Whether the keyboard drove focus last: then a focused control shows its ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Modality {
    #[default]
    Pointer,
    Keyboard,
}

/// How focus came to the element that has it: by the keys (a Tab, an arrow in a group, `Tx::focus`
/// with a ring), or otherwise (a press, a hand-over without a ring, nothing focused). A field's
/// keyboard-entry ring follows it, not [`Modality`]: an arrow typed in a field a click focused
/// doesn't make it the keys' (`El::focus_visible_within_ring`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Entry {
    #[default]
    Other,
    Keys,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Focus {
    /// Nothing has focus. Tab starts from `from` (the element last focused, or pressed without
    /// taking focus, as a browser's sequential focus navigation starting point). `blurred` is
    /// the focus the gesture or commit underway took away: a scrim that blurs on pointer-down
    /// and closes its overlay on pointer-up still returns focus through `El::focus_return`.
    /// `handoff` is whether that focus may go to a neighbour once its element leaves the tree
    /// (the user's Escape or a press): `Tx::blur` and a modal returning focus to nowhere hand
    /// nothing on.
    None {
        from: Option<String>,
        blurred: Option<String>,
        handoff: bool,
    },
    /// `path` has focus. `hovered`: the pointer lit it as a `focus_highlight` row, so its
    /// highlight shows without a key. `from`: a press on content that takes no focus queued a
    /// blur, and Tab starts there once it lands.
    On {
        path: String,
        hovered: bool,
        from: Option<String>,
    },
}

impl Default for Focus {
    fn default() -> Self {
        Self::None {
            from: None,
            blurred: None,
            handoff: false,
        }
    }
}

#[doc(hidden)] pub enum FocusEvent {
    /// Focus moves to `path`, or nowhere, and shows as `keyboard` says. When `keep_entry` is
    /// set (a commit keeping focus on the same element without an explicit `Tx::focus`), [`Entry`]
    /// stays as it arrived so an in-field arrow key or window return doesn't light a field's ring.
    Set {
        path: Option<String>,
        keyboard: bool,
        keep_entry: bool,
    },
    /// The pointer lit (`true`) or left (`false`) the focused `focus_highlight` row.
    Hover(bool),
    /// A key that navigates (Tab, an arrow): focus shows from now on.
    Navigated,
    /// The window came to the front again with focus where it was: that isn't the keys moving
    /// focus there.
    WindowReturned,
    /// A pointer press, or a key on a highlight the user couldn't see: focus stops showing.
    Pointed,
    /// A press on content that takes no focus: Tab goes on from there.
    StartAt(String),
    /// `Tx::blur`, `Cx::no_focus_rescue`, or a modal returning focus to nowhere: focus was
    /// dropped without rescue, so nothing hands the keyboard on when the element it left goes
    /// too, unlike Escape or a press that blurred a non-modal field under default focus rescue.
    Dropped,
    /// A commit settled with no press held, or `Tx::blur`: a blur it carried is final.
    Settled,
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusEffect {
    /// Focus left the element it was on (or arrived from nowhere): the IME, links and the
    /// selection's keyboard follow.
    Moved,
}

/// The whole focus state the runtime keeps.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct FocusState {
    #[doc(hidden)] pub focus: Focus,
    #[doc(hidden)] pub modality: Modality,
    #[doc(hidden)] pub entry: Entry,
    /// Per landmark (by path), the element focused last inside it, most recent first: where F6
    /// lands when it comes back to that pane.
    scopes: Vec<(String, String)>,
}

/// How many panes F6 remembers a focus for.
const SCOPES: usize = 16;

impl FocusState {
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match &self.focus {
            Focus::On { path, .. } => Some(path),
            Focus::None { .. } => None,
        }
    }

    #[doc(hidden)] pub fn owned(&self) -> Option<String> {
        self.path().map(str::to_owned)
    }

    #[doc(hidden)] pub fn is(&self, path: &str) -> bool {
        self.path() == Some(path)
    }

    #[doc(hidden)] pub fn keyboard(&self) -> bool {
        self.modality == Modality::Keyboard
    }

    /// The keys put focus where it is.
    #[doc(hidden)] pub fn entered_by_keys(&self) -> bool {
        self.entry == Entry::Keys
    }

    /// The pointer lit the focused row.
    #[doc(hidden)] pub fn hovered(&self) -> bool {
        matches!(self.focus, Focus::On { hovered: true, .. })
    }

    /// Focus shows, by the keyboard or the pointer's light on a row.
    #[doc(hidden)] pub fn shown(&self) -> bool {
        self.keyboard() || self.hovered()
    }

    /// Notes that `path` has focus inside landmark `scope`.
    #[doc(hidden)] pub fn remember_scope(&mut self, scope: String, path: String) {
        if self
            .scopes
            .first()
            .is_some_and(|(s, p)| *s == scope && *p == path)
        {
            return;
        }
        // Scopes are unique (every call removes the old entry), so a known scope rotates to the
        // front in place instead of shifting the whole list twice.
        if let Some(at) = self.scopes.iter().position(|(s, _)| *s == scope) {
            self.scopes[..=at].rotate_right(1);
            self.scopes[0].1 = path;
        } else {
            self.scopes.truncate(SCOPES - 1);
            self.scopes.insert(0, (scope, path));
        }
    }

    /// The element focused last inside landmark `scope`.
    #[doc(hidden)] pub fn scope_memory(&self, scope: &str) -> Option<&str> {
        self.scopes
            .iter()
            .find(|(s, _)| s == scope)
            .map(|(_, p)| p.as_str())
    }

    /// Where Tab starts when nothing or a non-stop container holds focus.
    #[doc(hidden)] pub fn tab_start(&self) -> Option<&str> {
        match &self.focus {
            Focus::None { from, .. } | Focus::On { from, .. } => from.as_deref(),
        }
    }

    /// Clears the sequential Tab starting point (`from`) so re-entering Rune via Tab or
    /// Shift+Tab lands cleanly at the first or last reachable stop instead of a stale position.
    #[doc(hidden)] pub fn clear_tab_start(&mut self) {
        match &mut self.focus {
            Focus::None { from, .. } | Focus::On { from, .. } => *from = None,
        }
    }

    /// Focus now, else the focus the gesture underway took away.
    #[doc(hidden)] pub fn now_or_blurred(&self) -> Option<&str> {
        match &self.focus {
            Focus::On { path, .. } => Some(path),
            Focus::None { blurred, .. } => blurred.as_deref(),
        }
    }

    /// Whether focus the element lost may move to a neighbour once it leaves the tree.
    #[doc(hidden)] pub fn handoff(&self) -> bool {
        matches!(self.focus, Focus::None { handoff: true, .. })
    }

    #[doc(hidden)] pub fn step(&mut self, event: FocusEvent) -> Effects<FocusEffect> {
        match event {
            FocusEvent::Set {
                path,
                keyboard,
                keep_entry,
            } => {
                self.modality = if keyboard {
                    Modality::Keyboard
                } else {
                    Modality::Pointer
                };
                if !keep_entry {
                    self.entry = if keyboard && path.is_some() {
                        Entry::Keys
                    } else {
                        Entry::Other
                    };
                }
                let moved = self.path() != path.as_deref();
                self.focus = match (std::mem::take(&mut self.focus), path) {
                    (
                        Focus::On {
                            path: old, hovered, from,
                        },
                        Some(path),
                    ) if old == path => Focus::On {
                        path,
                        hovered,
                        from: if keep_entry { from } else { None },
                    },
                    (_, Some(path)) => Focus::On {
                        path,
                        hovered: false,
                        from: None,
                    },
                    (
                        Focus::On {
                            path: old, from, ..
                        },
                        None,
                    ) => Focus::None {
                        from: from.or_else(|| Some(old.clone())),
                        blurred: Some(old),
                        handoff: true,
                    },
                    (none @ Focus::None { .. }, None) => none,
                };
                if moved {
                    Effects::one(FocusEffect::Moved)
                } else {
                    Effects::none()
                }
            }
            FocusEvent::Hover(lit) => {
                if let Focus::On { hovered, .. } = &mut self.focus {
                    *hovered = lit;
                }
                Effects::none()
            }
            FocusEvent::Navigated => {
                self.modality = Modality::Keyboard;
                Effects::none()
            }
            FocusEvent::WindowReturned => {
                self.entry = Entry::Other;
                Effects::none()
            }
            FocusEvent::Pointed => {
                self.modality = Modality::Pointer;
                Effects::none()
            }
            FocusEvent::StartAt(path) => {
                match &mut self.focus {
                    Focus::None { from, .. } | Focus::On { from, .. } => *from = Some(path),
                }
                Effects::none()
            }
            FocusEvent::Dropped => {
                if let Focus::None { handoff, .. } = &mut self.focus {
                    *handoff = false;
                }
                Effects::none()
            }
            FocusEvent::Settled => {
                if let Focus::None { blurred, .. } = &mut self.focus {
                    *blurred = None;
                }
                Effects::none()
            }
        }
    }

    /// Sets focus aside for a key the playground's stage presses, without a transition: nothing
    /// moves, and [`Self::put_back`] restores it if nothing took focus meanwhile.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn set_aside(&mut self) -> Option<Focus> {
        let Focus::On { path, from, .. } = &self.focus else {
            return None;
        };
        let rest = Focus::None {
            from: from.clone(),
            blurred: Some(path.clone()),
            handoff: false,
        };
        Some(std::mem::replace(&mut self.focus, rest))
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn put_back(&mut self, aside: Focus) {
        if matches!(self.focus, Focus::None { .. }) {
            self.focus = aside;
        }
    }
}

/// How long a list waits for the next typed letter before its prefix starts over (AppKit's).
#[doc(hidden)] pub const TYPE_SELECT_PAUSE: f64 = 1.0;

/// A pending programmatic focus change from `Tx::focus*` or `Tx::blur`, resolved in
/// `sync_requested_focus` once the new view is built so stale input accessors never run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusRequest {
    Blur,
    Focus(Option<String>, String, bool, crate::el::FocusAsk),
    StepIn {
        scope: String,
        backward: bool,
        ring: bool,
    },
}

/// Deferred focus transfer to an unmounted virtual list row being scrolled into view by
/// `focus_group` navigation (`Arrow`, `Home`, `End`, `PageUp`/`PageDown`, type-select).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingVirtualFocus {
    #[doc(hidden)] pub group_path: String,
    #[doc(hidden)] pub list_path: String,
    #[doc(hidden)] pub row_key: String,
    #[doc(hidden)] pub target_path: Option<String>,
    #[doc(hidden)] pub prefer_last: bool,
    #[doc(hidden)] pub ring: bool,
}

/// A list's type-select: nothing typed, or a prefix and when its last letter arrived.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum TypeSelect {
    #[default]
    Idle,
    Typing {
        prefix: String,
        at: f64,
    },
}

impl TypeSelect {
    /// The prefix after `typed` arrives at `now`: it starts over after a pause.
    #[doc(hidden)] pub fn typed(&mut self, typed: &str, now: f64) -> &str {
        let mut prefix = match std::mem::take(self) {
            Self::Typing { prefix, at } if now - at <= TYPE_SELECT_PAUSE => prefix,
            _ => String::new(),
        };
        // ASCII fast path: lower-cases in place without a temporary `String`; other text keeps
        // `str::to_lowercase`'s full Unicode rules (final sigma included).
        if typed.is_ascii() {
            prefix.reserve(typed.len());
            prefix.extend(typed.bytes().map(|b| char::from(b.to_ascii_lowercase())));
        } else {
            prefix.push_str(&typed.to_lowercase());
        }
        *self = Self::Typing { prefix, at: now };
        match self {
            Self::Typing { prefix, .. } => prefix,
            Self::Idle => "",
        }
    }

    /// Whether a typed prefix is still active at `now` (has not timed out).
    #[doc(hidden)] pub fn is_active(&self, now: f64) -> bool {
        matches!(self, Self::Typing { at, .. } if now - at <= TYPE_SELECT_PAUSE)
    }

    /// A key that moves by position (an arrow, Home, End) ends the prefix.
    #[doc(hidden)] pub fn reset(&mut self) {
        *self = Self::Idle;
    }
}

/// Requested flags last pushed into a bound input's app-owned `TextEdit` by `sync_input_focus`.
/// Tracking this per path ensures a field whose `TextEdit` clone was pre-mutated before
/// `text_input` still syncs on first mount and on flag changes, while staying quiet on unrelated
/// commits once settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SyncedInputFlags(std::num::NonZeroU8);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SyncedInputFlags>() == 1);
    assert!(std::mem::size_of::<Option<SyncedInputFlags>>() == 1);
};

impl SyncedInputFlags {
    const FOCUSED: u8 = 1 << 0;
    const SECURE: u8 = 1 << 1;
    const SINGLE_LINE: u8 = 1 << 2;
    const REVEALED_SHIFT: u8 = 3;
    const REVEALED_MASK: u8 = 0b11 << Self::REVEALED_SHIFT;
    const LINE_HOME_END_SHIFT: u8 = 5;
    const LINE_HOME_END_MASK: u8 = 0b11 << Self::LINE_HOME_END_SHIFT;
    /// Always set so `NonZeroU8` provides a zero niche for `Option<SyncedInputFlags>`.
    const PRESENT: u8 = 1 << 7;

    #[inline]
    const fn encode_opt_bool(v: Option<bool>) -> u8 {
        match v {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn of(input: &crate::el::InputSpec, focused: bool) -> Self {
        let mut bits = Self::PRESENT;
        if focused {
            bits |= Self::FOCUSED;
        }
        if input.edit.is_secure() {
            bits |= Self::SECURE;
        }
        if input.single_line {
            bits |= Self::SINGLE_LINE;
        }
        bits |= Self::encode_opt_bool(input.revealed_override) << Self::REVEALED_SHIFT;
        bits |= Self::encode_opt_bool(input.line_home_end_override) << Self::LINE_HOME_END_SHIFT;
        Self(std::num::NonZeroU8::new(bits).expect("PRESENT keeps flags non-zero"))
    }

    #[inline]
    #[doc(hidden)] pub fn has_syncable(self) -> bool {
        (self.0.get() & (Self::SECURE | Self::REVEALED_MASK | Self::LINE_HOME_END_MASK)) != 0
    }
}

/// Which inputs a focus change syncs: only the ones it moves between (an input event's or an
/// app's `set_focus`), or every input after a commit, keeping where Tab entered when focus
/// stayed put (`keep_entry`).
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum FocusPass {
    Settle,
    SyncAll { keep_entry: bool },
}

impl FocusPass {
    /// `(keep_entry, sync_all)`.
    #[inline]
    #[doc(hidden)] pub fn flags(self) -> (bool, bool) {
        match self {
            FocusPass::Settle => (false, false),
            FocusPass::SyncAll { keep_entry } => (keep_entry, true),
        }
    }
}

/// Focused non-input control whose unmodified `Space` key-down is armed to activate on key-up
/// ([`crate::El::press_on_space_release`] / [`crate::Cx::press_on_space_release`]).
#[derive(Clone, Default)]
#[doc(hidden)] pub enum ArmedSpace {
    #[default]
    Idle,
    Held {
        node: rune_motion::NodeId,
        path: Option<String>,
        /// Focused inline link index at arm time (`None` for non-link controls).
        link_index: Option<usize>,
        /// Captured `on_pressing_change` callback + `local_only` flag so unmount still delivers `false`.
        on_pressing_change: Option<(crate::el::WindowFocusFn, bool)>,
        /// Whether `on_pressing_change(true)` was actually delivered when this Space hold armed.
        delivered: bool,
    },
}

impl ArmedSpace {
    #[inline]
    #[doc(hidden)] pub fn is_held(&self) -> bool {
        matches!(self, Self::Held { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn node(&self) -> Option<rune_motion::NodeId> {
        match self {
            Self::Idle => None,
            Self::Held { node, .. } => Some(*node),
        }
    }
    #[inline]
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Held { path, .. } => path.as_deref(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn target(&self) -> Option<(rune_motion::NodeId, Option<usize>)> {
        match self {
            Self::Idle => None,
            Self::Held { node, link_index, .. } => Some((*node, *link_index)),
        }
    }
}

/// Keyboard focus, modal focus/scope, type-select, held keys and modifier tracking owned by
/// [`crate::runtime::RuntimeCore`]. Ordered hot-first under `#[repr(C)]` so `modal_scope`
/// (checked per interactive node in `register_node_hits`) sits at offset 0.
#[repr(C)]
#[doc(hidden)] pub struct KeyboardState {
    /// The innermost open modal this commit shows and what input may reach inside it, worked
    /// out from the nodes at each commit; none while no modal shows.
    #[doc(hidden)] pub modal_scope: Option<crate::runtime::focus::ModalScope>,
    /// What has focus, how it shows and where Tab starts (`runtime/input/focus_machine.rs`).
    #[doc(hidden)] pub focus: FocusState,
    /// Monotonic counter bumped on every focus transition (`FocusEffect::Moved`), scoping
    /// platform soft-keyboard sessions to one focus instance even when the same path re-focuses.
    #[doc(hidden)] pub focus_gen: u64,
    /// Last focused descendant path per `El::focus_group_memory(true)` container path.
    #[doc(hidden)] pub group_memory: rune_core::fx::FxHashMap<String, String>,
    /// Type-select's typed prefix and when its last key arrived (`now_clock`).
    #[doc(hidden)] pub type_select: TypeSelect,
    /// The activation key (Enter, Escape, Space) held down and the focus it was first pressed
    /// on. Its repeats are dropped once focus has moved, so a held key that closed something
    /// can't act again on whatever took focus next.
    #[doc(hidden)] pub held: crate::runtime::physical_dispatch::Activation,
    /// Modifier keys down, for `Key::Modifier` (off unless the app opts in).
    #[doc(hidden)] pub modifier_keys: crate::runtime::modifier_keys::ModifierKeys,
    /// Menu access-key underline cues, lone-Alt tap tracking, and saved pre-menubar focus.
    #[doc(hidden)] pub access_keys: crate::runtime::focus::access_keys::AccessKeyState,
    /// Opt-in core keymap engine, pending chord machine, and tracked view-read channel.
    #[doc(hidden)] pub keymap: crate::runtime::input::keymap::KeymapRuntime,
    /// Key releases an input method takes, and the focus where the held non-IME key(s) went
    /// down, so a release after focus moves still reaches that element first.
    #[doc(hidden)] pub key_releases: crate::runtime::key_releases::KeyReleases,
    /// Unmodified `Space` hold armed to activate an opted-in focused control on key-up.
    #[doc(hidden)] pub armed_space: ArmedSpace,
    /// True while dispatching a queued key event superseded by a same-frame pointer/touch press.
    #[doc(hidden)] pub space_arm_suppressed: bool,
    /// Whether an app/window `on_key_up_capture` hook is installed on the matching `RuntimeHooks`.
    #[doc(hidden)] pub has_on_key_up_capture: bool,
    /// Set while the active action ran only a built-in focused-field edit with no callbacks, blur, submit, copy, or IME transition.
    #[doc(hidden)] pub pure_focused_edit: bool,
    /// The open modals and where focus returns as each closes (`modal_focus`).
    #[doc(hidden)] pub modal_focus: crate::runtime::modal_focus::ModalFocus,
    /// Focus when the running commit began, before a new view's focus request applied: what a
    /// modal that opens in this commit returns focus to.
    #[doc(hidden)] pub focus_before_commit: Option<String>,
    /// `Tx::focus*` or `Tx::blur`: the focus change the next commit applies.
    #[doc(hidden)] pub focus_request: Option<FocusRequest>,
    /// `Tx::focus_when_shown*` still waiting for its element: optional ancestor scope key, target key, and whether its ring shows.
    #[doc(hidden)] pub focus_owed: Option<(Option<String>, String, bool)>,
    /// Deferred focus transfer into an unmounted virtual list row scrolled in by `focus_group` nav.
    #[doc(hidden)] pub pending_virtual_focus: Option<PendingVirtualFocus>,
    /// Pending `Tx::focus_next_in` / `Tx::focus_previous_in` deferred to `finalize_apply`:
    /// `(scope, backward, ring, lost_from_path, lost_layer_path, lost_modal_path)`.
    #[doc(hidden)] pub pending_focus_step:
        Option<(String, bool, bool, Option<String>, Option<String>, Option<String>)>,
    /// Focused text fields that unmounted without being blurred: while another field holds focus,
    /// remounting one with its old `focused = true` flag does not steal focus back.
    #[doc(hidden)] pub unmounted_focused: Vec<std::sync::Weak<crate::edit::History>>,
    /// Requested flags last synced per bound input path, paired with a commit generation for O(1)
    /// pruning when inputs unmount.
    #[doc(hidden)] pub synced_inputs: rune_core::fx::FxHashMap<String, (SyncedInputFlags, u64)>,
    /// Monotonic generation bumped on every full focus sync pass to prune unmounted inputs.
    #[doc(hidden)] pub synced_inputs_gen: u64,
    /// The modifiers `App::on_modifiers` last heard.
    mods_heard: crate::Mods,
    /// Modifier keys held now, as the window last reported them (`Tx::mods`).
    #[doc(hidden)] pub held_mods: crate::Mods,
    /// Extended lock and modifier state as the host last reported it (`Tx::key_modifier_state`).
    #[doc(hidden)] pub key_modifier_state: crate::KeyModifierState,
    /// `keys_lost` queued its `FocusLost` since the window last had focus.
    #[doc(hidden)] pub keys_lost: bool,
    /// The queued window-deactivation `FocusLost` already ran for the current focus; suppress one
    /// duplicate element-move `FocusLost` until focus moves or window focus returns.
    #[doc(hidden)] pub focus_lost_sent: bool,
    /// `physical_focus_lost` ran a handler that dirtied app state (not `live_only`).
    #[doc(hidden)] pub focus_lost_dirty: bool,
    #[doc(hidden)] pub focus_cb_dirty: bool, #[doc(hidden)] pub pending_nav_key: bool,
    /// Tab visits every control; off, only text fields and lists (macOS Full Keyboard
    /// Access off). Native hosts sample the system setting; headless runtimes default on.
    #[doc(hidden)] pub full_keyboard_access: bool,
    /// `App::tab_visits_controls`: Tab visits every control whatever `full_keyboard_access` says.
    #[doc(hidden)] pub tab_visits_controls: bool,
    /// `App::media_keys`: deliver hardware media transport keys (`Key::Media`). Off by default.
    #[doc(hidden)] pub media_keys: bool,
    /// Active [`KeyPlatform`](crate::KeyPlatform) for chords, keymaps, and built-in editing
    /// shortcuts (`Runtime::set_key_platform`, defaulting to `KeyPlatform::current()`).
    #[doc(hidden)] pub key_platform: crate::KeyPlatform,
    /// Whether `Shift+Insert` triggers built-in paste off macOS (`Runtime::set_shift_insert_pastes`).
    #[doc(hidden)] pub shift_insert_pastes: bool,
    /// This commit's focus is a `Tx::return_focus` hand-back (ignored as a new modal's restore
    /// target), or an explicit `Tx::blur` (which keeps a closing modal from restoring its opener).
    focus_returned: bool, pub(crate) focus_blurred: bool,
    /// Whether `App::preserve_host_focus` / `WebIsland::preserve_host_focus` is active for this
    /// surface (resolved false in `web_document` mode and on native targets by default).
    #[doc(hidden)] pub preserve_host_focus: bool,
    /// Pending Tab boundary exit (`Forward` / `Backward`) emitted by the most recently
    /// dispatched key press when focus exited Rune back to the host page.
    last_tab_exit: Option<crate::FocusExit>,
    /// Whether the most recently dispatched key press was consumed by a Rune handler or editor.
    last_key_consumed: bool,
    /// Re-entrancy guard active while `perform_magic_tap` is dispatching.
    #[doc(hidden)] pub in_magic_tap: bool,
    /// Re-entrancy guard active while `back_gesture` is dispatching.
    #[doc(hidden)] pub in_back_gesture: bool,
    /// Platform first-responder handoff state machine for hosted `El::native_view` containers.
    #[doc(hidden)] pub native_view_focus: crate::native_view::focus::NativeViewFocus,
    /// Reusable scratch topology buffer for `sync_requested_focus`'s temporary node swap.
    #[doc(hidden)] pub swap_topo: Vec<crate::runtime::types::SlotTopo>,
    pub(crate) focus_index: crate::runtime::input::focus::FocusIndexCache,
}

impl KeyboardState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            focus: Default::default(),
            focus_gen: 0,
            group_memory: Default::default(),
            type_select: Default::default(),
            held: Default::default(),
            modifier_keys: Default::default(),
            access_keys: Default::default(),
            keymap: crate::runtime::input::keymap::KeymapRuntime::new(),
            mods_heard: Default::default(),
            held_mods: Default::default(),
            key_modifier_state: Default::default(),
            key_releases: Default::default(),
            armed_space: ArmedSpace::Idle,
            space_arm_suppressed: false,
            has_on_key_up_capture: false,
            pure_focused_edit: false,
            keys_lost: false,
            focus_lost_sent: false,
            focus_lost_dirty: false,
            focus_cb_dirty: false, pending_nav_key: false,
            full_keyboard_access: true,
            tab_visits_controls: false,
            media_keys: false,
            key_platform: crate::KeyPlatform::current(),
            shift_insert_pastes: true,
            modal_focus: crate::runtime::modal_focus::ModalFocus::Closed,
            focus_before_commit: None,
            focus_request: None,
            focus_owed: None,
            pending_virtual_focus: None,
            pending_focus_step: None,
            focus_returned: false, focus_blurred: false,
            preserve_host_focus: false,
            last_tab_exit: None,
            last_key_consumed: false,
            in_magic_tap: false,
            in_back_gesture: false,
            native_view_focus: crate::native_view::focus::NativeViewFocus::default(),
            unmounted_focused: Vec::new(),
            synced_inputs: rune_core::fx::FxHashMap::default(),
            synced_inputs_gen: 0,
            modal_scope: None,
            swap_topo: Vec::new(),
            focus_index: Default::default(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn note_key_consumed(&mut self, consumed: bool) {
        self.last_key_consumed = consumed;
    }

    #[inline]
    #[cfg_attr(
        not(any(target_arch = "wasm32", target_os = "android", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn take_key_consumed(&mut self) -> bool {
        std::mem::take(&mut self.last_key_consumed)
    }

    #[inline]
    #[doc(hidden)] pub fn note_tab_exit(&mut self, exit: Option<crate::FocusExit>) {
        self.last_tab_exit = exit;
    }

    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn take_tab_exit(&mut self) -> Option<crate::FocusExit> {
        self.last_tab_exit.take()
    }

    #[inline]
    #[doc(hidden)] pub fn has_focus(&self) -> bool {
        self.focus.path().is_some()
    }

    /// The focused element's index. Unlike `RuntimeCore::node`, this finds it while it exits.
    #[inline]
    #[doc(hidden)] pub fn focused_index(
        &self,
        tree: &crate::runtime::types::TreeState,
    ) -> Option<usize> {
        tree.find_path(self.focus.path()?, |_| true)
    }

    #[inline]
    #[doc(hidden)] pub fn highlight_visible(
        &self,
        tree: &crate::runtime::types::TreeState,
        i: usize,
    ) -> bool {
        self.focus.shown() && self.focus.is(&tree.node(i).path)
    }

    /// Focus is on node `i` or inside it (CSS `:focus-within`), however it got there.
    #[inline]
    #[doc(hidden)] pub fn focus_within(
        &self,
        tree: &crate::runtime::types::TreeState,
        i: usize,
    ) -> bool {
        let path = tree.node(i).path.as_str();
        self.focus.path().is_some_and(|f| {
            f.strip_prefix(path)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    #[inline]
    #[doc(hidden)] pub fn tab_visits_all(&self) -> bool {
        self.full_keyboard_access || self.tab_visits_controls
    }

    #[inline]
    #[doc(hidden)] pub fn ime_took_key(&mut self) {
        self.key_releases.ime_took_key();
    }

    #[inline]
    #[doc(hidden)] pub fn clear_ime_key_up(&mut self) {
        self.key_releases.clear_ime_eat();
    }

    #[inline]
    #[doc(hidden)] pub fn release_unrouted_key(
        &mut self,
        composing: bool,
        physical: Option<crate::PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) {
        self.key_releases
            .release_unrouted(composing, physical, logical);
    }

    #[inline]
    #[doc(hidden)] pub fn key_releases_lost(&mut self) {
        self.key_releases.lost();
    }

    #[inline]
    #[doc(hidden)] pub fn has_held_physical_keys(&self) -> bool {
        self.modifier_keys.has_held() || self.key_releases.has_held() || self.armed_space.is_held()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn age_type_select(&mut self, delta: f64) {
        if let TypeSelect::Typing { at, .. } = &mut self.type_select {
            *at -= delta;
        }
    }

    #[inline] #[doc(hidden)] pub fn focus_returned(&self) -> bool { self.focus_returned }
    #[inline] #[doc(hidden)] pub fn set_focus_returned(&mut self, returned: bool) { self.focus_returned = returned; }
    #[inline] #[doc(hidden)] pub fn take_focus_returned(&mut self) -> bool { std::mem::take(&mut self.focus_returned) }

    /// Updates the last-reported modifiers and returns them if they changed.
    #[inline]
    #[doc(hidden)] pub fn take_mods_changed(&mut self) -> Option<crate::Mods> {
        if self.held_mods == self.mods_heard {
            return None;
        }
        self.mods_heard = self.held_mods;
        Some(self.mods_heard)
    }
}
