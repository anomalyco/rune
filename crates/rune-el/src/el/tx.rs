//! `Tx`: what a handler may say about the commit it causes.
//!
//! What most handlers read or set lives in `Tx` itself: the input being handled (drag and drop
//! context included), the change's motion and wakes. Requests few handlers make (scrolls,
//! flights, live growth, drop overrides, the clipboard, window chrome, menus, fonts, programmatic
//! focus) live in a [`TxCold`] boxed the first time one is asked for, so a `Tx` allocates
//! nothing until then.

use std::rc::Rc;

use rune_motion::{Anim, Spring};

use crate::el::*;

mod app_hide;
mod appearance;
mod capture;
mod cold;
mod commit;
mod elements;
mod focus;
mod geometry;
#[doc(hidden)] pub mod hover;
mod in_window;
mod keymap;
mod keys;
#[doc(hidden)] pub mod pick;
mod press;
mod quit;
#[doc(hidden)] pub mod rects;
mod remote_notifications;
mod scoped_pointer;
mod scroll;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
mod undo;
mod wake;
mod window;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use appearance::PreparedRequest;
pub use app_hide::AppHideRequest;
pub use capture::{DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, SubtreeCaptureFn, SubtreeCaptureOptions, SubtreeCaptureRequest, SubtreeCaptureTarget};
#[doc(hidden)]
pub use cold::SharedWindowRequest;
#[doc(hidden)]
pub use in_window::WindowTxRequest;
#[doc(hidden)] pub use cold::{TraceCalls, TxCold, TxColdSlot};
#[doc(hidden)] pub use scoped_pointer::ScopedPointer;
pub use commit::{Commit, MotionSource};
#[doc(hidden)] pub use elements::GpuResourcesRead;
pub use focus::{FocusAsk, MenuReturnFocusOp, SelectRequest};
#[doc(hidden)] pub use pick::{
    ElementsReadFn, FrameDamageReadFn, LayoutReadFn, LinksReadFn,
    PickRead, PresentedReadFn,
};
#[doc(hidden)] pub use hover::{HoverSnapshot, innermost_key as innermost_hover_key};
pub use keymap::{KeymapSnapshot, KeymapTxOp};
pub use keys::InputCause;
#[doc(hidden)] pub use keys::{InputVisualGuard, InputVisualSnapshot, InputVisualSource};
pub use press::PressActivation;
#[doc(hidden)] pub use remote_notifications::RemoteNotificationsRequest;
pub use scroll::{ScrollAlign, ScrollFling, ScrollGlide, WheelForward};
pub use undo::{StandardUndoItem, StandardUndoState};
pub use wake::WakeKey;
#[doc(hidden)] pub use wake::{KeyedWake, KeyedWakeOp, normalize_wake_deadline};
pub use window::FullScreenRequest;
#[cfg(any(any(test, feature = "test-helpers"), feature = "test-support"))]
pub use test_support::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
#[doc(hidden)]
pub use window::SharedWindowOpen;
pub use window::Shell;



#[cfg(test)]
#[path = "tx/wake_tests.rs"]
mod wake_tests;



/// What a handler may say about the commit it causes.
#[derive(Clone, Debug, Default)]
pub struct Tx {
    #[doc(hidden)] pub key_repeat: bool,
    /// `Tx::key_inferred`.
    #[doc(hidden)] pub key_inferred: bool,
    /// `Tx::key_fallback`.
    #[doc(hidden)] pub key_fallback: Option<crate::KeyFallback>,
    /// `Tx::key_direction`.
    #[doc(hidden)] pub key_rtl: bool,
    /// `Tx::key_on_focused`: whether the active element key handler sits directly on the focused
    /// element itself (not an ancestor, not a window-level handler, and not a focused text input
    /// or inline link).
    #[doc(hidden)] pub key_on_focused: bool,
    /// `Tx::drag_repeat`.
    #[doc(hidden)] pub drag_repeat: bool,
    /// `Tx::input_time`.
    #[doc(hidden)] pub input_time: Option<crate::time::Instant>,
    /// `Tx::input_waiting`.
    #[doc(hidden)] pub input_waiting: bool,
    /// `Tx::input_cause`.
    #[doc(hidden)] pub input_cause: Option<InputCause>,
    #[doc(hidden)] pub physical_key: Option<crate::PhysicalKeyCode>,
    #[doc(hidden)] pub key_base: Option<char>,
    #[doc(hidden)] pub focused: Option<Rc<str>>,
    /// `Tx::text_focused`.
    #[doc(hidden)] pub text_focused: bool,
    /// Full tree path of the focused element, for [`Tx::focused_path`] and [`Tx::focus_within`].
    #[doc(hidden)] pub focused_path: Option<Rc<str>>,
    /// Focused inline link id (when focus sits on a [`Link`](crate::Link)), for [`Tx::focus_within`].
    #[doc(hidden)] pub focused_link: Option<Rc<str>>,
    /// Hovered element(s) and link snapshot, for [`Tx::hovered`] and [`Tx::is_hovered`].
    #[doc(hidden)] pub hover: Option<Rc<HoverSnapshot>>,
    /// What this change does with motion ([`Tx::instant`], [`Tx::animated`], [`Tx::settle`]).
    #[doc(hidden)] pub commit: Commit,
    /// The motion this change's layout moves on ([`Tx::motion`], [`Tx::motion_curve`]).
    #[doc(hidden)] pub motion: Option<MotionSource>,
    /// `Tx::follow_edge`.
    #[doc(hidden)] pub follow_edge: bool,
    /// No input in this window caused this commit and no handler asked for motion
    /// (`Tx::animated`): what it mounts and unmounts appears and goes in its final state.
    /// Set by the runtime for each frame's commit.
    #[doc(hidden)] pub unprompted: bool,
    /// A handler called [`Self::animated`].
    #[doc(hidden)] pub asked_motion: bool,
    /// A resting poll changed the model but hasn't committed its tree yet.
    #[doc(hidden)] pub polled_change: bool,
    #[doc(hidden)] pub color_motion: Option<Spring>,
    #[doc(hidden)] pub relayout: bool,
    /// Internal bookkeeping commit (virtual-window remount, stale-extent pass, focus follow-up)
    /// that snaps newly mounted layout without landing active stick-to-bottom scroll `Slack`.
    #[doc(hidden)] pub preserve_scroll_slack: bool,
    /// The viewport moved only because the window's own resize animation stepped it.
    #[doc(hidden)] pub window_step: bool,
    #[doc(hidden)] pub wakes: Vec<std::time::Duration>,
    /// `Tx::request_poll`: asks for another `poll` round in this frame (or a wake on the next
    /// turn when called outside a frame, such as from `AppHandle::update`).
    #[doc(hidden)] pub request_poll: bool,
    /// `Tx::drag_id`.
    #[doc(hidden)] pub drag_id: Option<FileDragId>,
    /// `Tx::drop_point`.
    #[doc(hidden)] pub drop_point: Option<Box<PointerEvent>>,
    /// `Tx::drag_paths`.
    #[doc(hidden)] pub drag_paths: Option<Rc<[std::path::PathBuf]>>,
    /// `Tx::drag_mods`.
    #[doc(hidden)] pub drag_mods: crate::Mods,
    /// `Tx::drag_operations`.
    #[doc(hidden)] pub drag_operations: crate::DragOperations,
    /// `Tx::drop_operation`.
    #[doc(hidden)] pub drop_operation: Option<crate::DragOperation>,
    /// The mouse button driving this press or drag (`Tx::button`).
    #[doc(hidden)] pub button: crate::PointerButton,
    /// Whether any mouse button was held down anywhere in the window ([`Tx::pressing`]).
    #[doc(hidden)] pub pressing: bool,
    #[doc(hidden)] pub touch_tap: bool,
    /// [`Tx::press_activation`].
    #[doc(hidden)] pub press_activation: Option<PressActivation>,
    /// `Tx::press_point`.
    #[doc(hidden)] pub press_point: Option<Box<PointerEvent>>,
    /// Modifier keys held as the handler runs.
    #[doc(hidden)] pub mods: crate::Mods,
    /// Extended lock and modifier state as the handler runs (`Tx::key_modifier_state`).
    #[doc(hidden)] pub key_modifier_state: crate::KeyModifierState,
    /// Per-runtime [`KeyPlatform`](crate::KeyPlatform) override (`Tx::key_platform`).
    #[doc(hidden)] pub key_platform: Option<crate::KeyPlatform>,
    #[doc(hidden)] pub blur: bool,
    /// `Tx::focus_visible`.
    #[doc(hidden)] pub focus_visible: bool,
    /// `Tx::keyboard_focus_only`.
    #[doc(hidden)] pub keyboard_focus_only: bool,
    /// `Tx::keyboard_cues_latched`.
    #[doc(hidden)] pub keyboard_cues_latched: bool,
    /// `Tx::assistive_technology`.
    #[doc(hidden)] pub assistive: bool,
    /// `Tx::system_screen_reader`.
    #[doc(hidden)] pub system_screen_reader: bool,
    /// Not `Tx::window_visible`, so a `Tx` no runtime made reads as visible.
    #[doc(hidden)] pub window_hidden: bool,
    /// True when the owning runtime dispatches OS URL/path actions natively (false in headless runs).
    #[doc(hidden)] pub open_urls_natively: bool,
    /// Key of the host window (`Tx::window_key`).
    #[doc(hidden)] pub window_key: Option<Rc<str>>,
    /// Confirmed maximized state of the host window (`Tx::window_maximized`).
    #[doc(hidden)] pub window_maximized: bool,
    /// Platform-applied programmatic pointer mode (`Tx::pointer_mode`).
    #[doc(hidden)] pub pointer_mode: crate::PointerMode,
    /// Programmatic pointer mode requested during this handler or `poll` (`Tx::set_pointer_mode`).
    /// Stored inline (not in `TxCold`) so calling `set_pointer_mode` every frame allocates nothing.
    #[doc(hidden)] pub pointer_mode_set: Option<crate::PointerMode>,
    /// Shared raw pointer input buffer when non-empty (`Tx::take_raw_pointer_motion`,
    /// `Tx::take_raw_pointer_buttons`); `None` when empty so ordinary handlers pay zero cost.
    #[doc(hidden)] pub raw_pointer: Option<Rc<std::cell::RefCell<crate::runtime::RawPointerInput>>>,
    /// `Tx::by_keys`.
    #[doc(hidden)] pub by_keys: bool,
    /// The text selection as the event arrived (`Tx::text_selection`).
    #[doc(hidden)] pub selection: Option<Rc<crate::TextSelection>>,
    /// `Tx::live_only`: this handler changed nothing the view reads.
    #[doc(hidden)] pub live_only: bool,
    /// `Tx::local_only`: this handler's changes only affect the active window, not peer shared
    /// windows or sibling web islands.
    #[doc(hidden)] pub local_only: bool,
    /// `Tx::frame_id`.
    #[doc(hidden)] pub frame_id: u64,
    /// `Tx::clock`.
    #[doc(hidden)] pub clock: f64,
    /// Current wall-clock timestamp in nanoseconds since `UNIX_EPOCH` when constructed by a
    /// runtime (`Tx::wall_time`, `Tx::unix_ms`). `None` falls back to `crate::time::system_now`.
    #[doc(hidden)] pub wall_time_ns: Option<i128>,
    /// `Tx::t`.
    #[doc(hidden)] pub t: f64,
    /// `Tx::scale` (0 when unset on `Tx::default()`, which reads as 1.0).
    #[doc(hidden)] pub scale: f32,
    /// `Tx::press_clicks` (1-based consecutive pointer press count; 0 outside pointer presses).
    #[doc(hidden)] pub press_clicks: u32,
    /// `Tx::double_click_interval` (0 when unset on `Tx::default()`, which reads as 0.5).
    #[doc(hidden)] pub double_click_interval: f64,
    /// Requests few handlers make, boxed the first time one is asked for ([`Tx::cold_mut`]).
    /// `None` on `Tx::default()`, and on the `Tx` the runtime hands a handler unless a motion or
    /// tooling trace is attached (its trace calls live here).
    #[doc(hidden)] pub cold: TxColdSlot,
}

impl Tx {
    /// The requests few handlers make ([`TxCold`]), if one was made.
    #[doc(hidden)] pub fn cold(&self) -> Option<&TxCold> {
        self.cold.as_deref()
    }

    /// The requests few handlers make, boxed the first time one is asked for.
    #[doc(hidden)] pub fn cold_mut(&mut self) -> &mut TxCold {
        self.cold.get_or_insert_with(Box::default)
    }

    /// Takes one of the requests few handlers make, leaving its default, without boxing them
    /// when none was made.
    #[doc(hidden)] pub fn take_cold<T: Default>(&mut self, field: impl FnOnce(&mut TxCold) -> &mut T) -> T {
        self.cold.as_deref_mut().map(|cold| std::mem::take(field(cold))).unwrap_or_default()
    }

    /// [`Runtime::invalidate_memos_by_prefix`](crate::Runtime::invalidate_memos_by_prefix) on
    /// this window, from a handler or `poll`: e.g. a plugin host evicting the subtrees an
    /// unloading library built.
    pub fn invalidate_memos_by_prefix(&mut self, prefix: impl Into<String>) {
        self.cold_mut().evict_memos.push(prefix.into());
    }

    /// Clears a tripped [`panic_boundary`](crate::panic_boundary) keyed `key` on this window so
    /// the next commit retries building its subtree (same as
    /// [`Runtime::recover_panic_at`](crate::Runtime::recover_panic_at)).
    ///
    /// Has no effect when no boundary keyed `key` is currently latched.
    pub fn recover_panic_at(&mut self, key: impl Into<String>) {
        self.cold_mut().recover_panic_at.push(key.into());
    }

    /// Queues an isolated invalidation of a [`RetainedRegion`](crate::RetainedRegion) in call
    /// order. Rolls back automatically if this handler panics under panic recovery.
    pub fn invalidate_region(&mut self, token: crate::memo::retained::RegionToken) {
        self.cold_mut().retained_invalidations.push(token);
    }

    /// Marks that this handler mutated state read only by the targeted
    /// [`RetainedRegion`](crate::RetainedRegion), skipping a full root `view()` rebuild unless
    /// another handler, environment change, focus/IME constraint, or layout-bounds escape requires
    /// fallback. Call alongside additional [`invalidate_region`](Self::invalidate_region) calls
    /// when one handler updates multiple retained regions.
    pub fn retained_only(&mut self, token: crate::memo::retained::RegionToken) {
        let cold = self.cold_mut();
        cold.retained_invalidations.push(token);
        cold.retained_only = true;
    }

    /// Whether this runtime has an attached motion or tooling trace.
    pub fn tracing(&self) -> bool { self.cold().is_some_and(|cold| cold.trace.is_some()) }

    /// Whether `self` carries only read-only input context and baseline text-edit bookkeeping
    /// (`Commit::Animate` or `Commit::Instant`, `local_only`, `by_keys`, and no pending requests
    /// in `TxCold`). Destructures `Tx` exhaustively so adding any field requires auditing it here.
    #[doc(hidden)] pub fn is_clean_for_text_coalesce(&self) -> bool {
        let Self {
            key_repeat: _, key_inferred: _, key_fallback: _, key_rtl: _, key_on_focused: _,
            drag_repeat: _, input_time: _, input_waiting: _, input_cause: _, physical_key: _,
            key_base: _, focused: _, text_focused: _, focused_path: _, focused_link: _,
            hover: _, unprompted: _, drag_id: _, drop_point: _, drag_paths: _, drag_mods: _,
            drag_operations: _, drop_operation: _, button: _, pressing: _, touch_tap: _,
            press_activation: _, press_point: _, mods: _, key_modifier_state: _,
            key_platform: _, focus_visible: _, keyboard_focus_only: _,
            keyboard_cues_latched: _, assistive: _, system_screen_reader: _, window_hidden: _, open_urls_natively: _, window_key: _,
            window_maximized: _, pointer_mode: _, raw_pointer: _, by_keys: _, selection: _,
            local_only: _, frame_id: _, clock: _, wall_time_ns: _, t: _, scale: _,
            press_clicks: _, double_click_interval: _,
            commit, motion, follow_edge, asked_motion, polled_change, color_motion,
            relayout, preserve_scroll_slack, window_step, wakes, request_poll, blur,
            pointer_mode_set, live_only, cold,
        } = self;
        matches!(*commit, Commit::Animate | Commit::Instant)
            && motion.is_none()
            && !*follow_edge
            && !*asked_motion
            && !*polled_change
            && color_motion.is_none()
            && !*relayout
            && !*preserve_scroll_slack
            && !*window_step
            && wakes.is_empty()
            && !*request_poll
            && !*blur
            && pointer_mode_set.is_none()
            && !*live_only
            && cold.as_deref().is_none_or(TxCold::is_clean_for_text_coalesce)
    }

    /// Work only a frame carries out that changes its pixels without a model change: a scroll
    /// or a text flight. A `wake_after` only schedules.
    #[doc(hidden)] pub fn frame_work(&self) -> bool {
        self.cold().is_some_and(|cold| {
            cold.scrolls()
                || !cold.keep_on_screen.is_empty() || !cold.text_flights.is_empty() || !cold.launches.is_empty()
                || !cold.pick_reads.is_empty() || !cold.highlight_reads.is_empty() || !cold.subtree_captures.is_empty() || !cold.haptics.is_empty() || !cold.frame_captures.is_empty() || !cold.after_presented.is_empty() || cold.select.is_some() || !cold.touch_handle_ops.is_empty() || cold.field_menu_resolution.is_some() || cold.popup_menu_resolution.is_some() || !cold.drop_finishes.is_empty() || !cold.drop_read_ops.is_empty() || cold.recover_panic || !cold.recover_panic_at.is_empty() || !cold.retained_invalidations.is_empty()
        })
    }

    /// Whether `self` carries only instant vertical `scroll_offsets` requests with no other
    /// `frame_work` items (allowing in-certificate programmatic `Tx::scroll_to_y` to route
    /// through `PoseOnly` without forcing a full commit).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn is_only_instant_vertical_scroll_offsets(&self) -> bool {
        let Some(cold) = self.cold() else { return false };
        !cold.scroll_offsets.is_empty()
            && cold.scroll_offsets.iter().all(|r| {
                r.x.is_none()
                    && r.y.is_some()
                    && r.glide.is_none()
                    && r.anchor == crate::runtime::ScrollKeyAnchor::None
            })
            && cold.scroll_to.is_empty()
            && cold.scroll_bottom.is_empty()
            && cold.scroll_pages.is_empty()
            && cold.scroll_flings.is_empty()
            && cold.scroll_shifts.is_empty()
            && cold.scroll_stops.is_empty()
            && cold.scroll_releases.is_empty()
            && cold.scroll_holds.is_empty()
            && cold.keep_on_screen.is_empty()
            && cold.text_flights.is_empty()
            && cold.launches.is_empty()
            && cold.pick_reads.is_empty()
            && cold.highlight_reads.is_empty()
            && cold.subtree_captures.is_empty()
            && cold.haptics.is_empty()
            && cold.frame_captures.is_empty()
            && cold.after_presented.is_empty()
            && cold.select.is_none()
            && cold.touch_handle_ops.is_empty()
            && cold.field_menu_resolution.is_none()
            && cold.popup_menu_resolution.is_none()
            && cold.drop_finishes.is_empty()
            && cold.drop_read_ops.is_empty()
            && !cold.recover_panic
            && cold.recover_panic_at.is_empty()
            && cold.retained_invalidations.is_empty()
    }

    /// Rows this change asked to reveal or centre (`Tx::scroll_into_view` and kin).
    #[doc(hidden)] pub fn reveals_asked(&self) -> &[crate::runtime::ScrollReveal] {
        self.cold().map_or(&[], |cold| &cold.scroll_to)
    }

    /// Virtual growth stacks whose visible tail may grow for this commit alone, and whether
    /// each carries its rows' ink (`Tx::grow_visible_tail` and kin).
    #[doc(hidden)] pub fn growth_asked(&self) -> &[(String, bool)] {
        self.cold().map_or(&[], |cold| &cold.live_growth)
    }

    /// `Tx::grow_visible_tail_from`'s (stack, row, panel) rooms.
    #[doc(hidden)] pub fn tail_rooms_asked(&self) -> &[(String, String, String)] {
        self.cold().map_or(&[], |cold| &cold.tail_rooms)
    }

    /// Whether a scroll this change asked for moves a viewport: a reveal, an end, a page or
    /// an offset (a stop or a hold doesn't).
    #[doc(hidden)] pub fn scroll_asked(&self) -> bool {
        self.cold().is_some_and(TxCold::scroll_requested)
    }

    /// Forgets the live growth and unclipped flights a commit already carried, as the next
    /// commit in the same frame starts without them.
    #[doc(hidden)] pub fn clear_commit_asks(&mut self) {
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.live_growth.clear();
            cold.tail_rooms.clear();
            cold.unclipped_flights = false;
        }
    }

    /// An app marker on the next frame, e.g. `tx.trace_event(format_args!("lab:{step:?}"))`.
    /// Formatting is skipped when tracing is off. Avoid eagerly constructing a `String`.
    pub fn trace_event(&mut self, event: impl std::fmt::Display) {
        if let Some(trace) = self.cold.as_deref_mut().and_then(|cold| cold.trace.as_mut()) { trace.events.push(event.to_string()); }
    }

    /// A sample-and-hold scalar (`position`, `level`, or `phase`), e.g. `phase:recording`.
    /// No allocation when tracing is off. Use a compositor's `Runtime::trace_channel` for
    /// presented geometry that changes between commits.
    pub fn trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        if let Some(trace) = self.cold.as_deref_mut().and_then(|cold| cold.trace.as_mut()) { trace.channels.push((name, kind, value)); }
    }

    /// Wake the app's poll hook after an unscaled duration. Every deadline due by a frame
    /// collapses into that frame's one poll, so asking on every poll never adds polls.
    /// This schedules a frame, not a view commit; poll returns true if state changed.
    /// For debounce, keep the latest due time in app state and reschedule the remaining
    /// duration when an earlier wake arrives. No timer thread is created.
    ///
    /// `wake_after(Duration::ZERO)` from the poll asks for the next frame: a poll that steps
    /// its own animation from the frame clock keeps a shown window or overlay drawing at the
    /// display's rate this way, until it stops asking. That uses the display link on macOS and
    /// display refresh pacing on Windows and Linux; hidden, covered, faded out or unpaced, a wake due sooner
    /// than a frame waits about a frame (60 Hz), so a poll that keeps asking never spins the loop.
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub fn wake_after(&mut self, duration: std::time::Duration) {
        #[cfg(feature = "frame-profile")]
        crate::frame::live_log::waker(std::panic::Location::caller(), duration);
        self.wakes.push(duration);
    }

    /// Ask for `poll` to run again for work queued in state.
    ///
    /// Called during a frame (from a handler—including a [`Tx::live_only`] handler—or from
    /// `poll`), this runs one more round of that same frame's `poll` loop before the view
    /// commits (bounded by `MAX_POLL_ROUNDS` = 4). Called outside a frame (such as from
    /// [`AppHandle::update`](crate::AppHandle::update)), this schedules a poll on the next turn.
    /// Ordinary non-`live_only` handlers already trigger a same-frame follow-up `poll`
    /// automatically and do not need to call this.
    ///
    /// ```no_run
    /// use rune::{El, Tx, el};
    ///
    /// struct State { dirty_query: bool }
    ///
    /// fn row() -> El {
    ///     el().on_hover_change(|s: &mut State, inside, tx: &mut Tx| {
    ///         tx.live_only();
    ///         if inside {
    ///             s.dirty_query = true;
    ///             tx.request_poll();
    ///         }
    ///     })
    /// }
    /// ```
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub fn request_poll(&mut self) {
        #[cfg(feature = "frame-profile")]
        crate::frame::live_log::waker(std::panic::Location::caller(), std::time::Duration::ZERO);
        self.request_poll = true;
    }

    /// Arms one-shot urgent frame admission on macOS so the next drawn frame may bypass
    /// display-link `Wait` once by advancing its target to now.
    ///
    /// Use this from [`AppHandle::update_if`](crate::AppHandle::update_if),
    /// [`OverlayHandle::update_if`](crate::OverlayHandle::update_if), or a handler when
    /// authoritative state changed and waiting another display interval adds visible latency.
    /// Duplicate requests before that frame claims pacing coalesce into one admission; normal
    /// display-link pacing resumes immediately after (even if drawable acquisition or
    /// presentation fails), and calls during a frame already being built are consumed by that
    /// frame. No-op for pacing off macOS.
    pub fn request_urgent_frame(&mut self) {
        self.cold_mut().urgent_frame = true;
    }

    /// Defers the upcoming redraw for at most `max` while waiting for another thread's reply,
    /// so an idle native window or overlay can present the press and its reply in one frame
    /// instead of drawing the press immediately and showing the reply a frame late.
    ///
    /// Applies when called outside an active draw—inside an immediate keyboard/pointer handler
    /// ([`KeyboardDispatch::Immediate`](crate::KeyboardDispatch::Immediate),
    /// [`PointerDispatch::Immediate`](crate::PointerDispatch::Immediate)) or an off-thread
    /// `update`—while the window or overlay is idle (not mid-animation). The hold releases
    /// immediately and requests a redraw on any non-quiet off-thread wake
    /// ([`AppHandle::wake`](crate::AppHandle::wake),
    /// [`OverlayHandle::update`](crate::OverlayHandle::update), `update`, or [`Live`](crate::Live)
    /// change), new user input that does not itself re-arm a hold, a resize, scale-factor, focus,
    /// or occlusion change, or when `max` elapses on the host clock.
    ///
    /// Multiple non-zero calls in the same dispatch keep the shortest `max`, clamped to one
    /// second. No-op for `Duration::ZERO`, during active animations or normal batched draws, and
    /// on web (`wasm32`), iOS, and headless hosts.
    pub fn hold_frame(&mut self, max: std::time::Duration) {
        #[cfg(any(target_arch = "wasm32", target_os = "ios"))]
        {
            let _ = max;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios")))]
        if !max.is_zero() {
            let cold = self.cold_mut();
            cold.hold_frame = crate::window::frame_hold::merge_hold_duration(cold.hold_frame, max);
        }
    }

    /// Monotonic per-window frame identifier for the [`Runtime::frame`](crate::Runtime::frame)
    /// currently executing (`1` on the first frame, advancing by `1` on each subsequent frame;
    /// `0` for a `Tx` constructed outside a frame or before the first frame).
    ///
    /// Every handler, `poll`, observer, and coalesced drag callback running inside the same
    /// `Runtime::frame` observes the same `frame_id()`, matching
    /// [`Drag::frame_id`](crate::Drag::frame_id).
    #[inline]
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    /// The window's logical clock in seconds as this handler or poll runs: the `clock` `poll`
    /// gets, and the frame's for a handler. Headless runs step it virtually, so a state
    /// machine that stamps its timers with it (`rune::machine`) runs the same in a script.
    /// 0 for a `Tx` no runtime made.
    pub fn clock(&self) -> f64 {
        self.clock
    }

    /// The current wall-clock time as this handler or `poll` runs (from the runtime's virtual
    /// wall clock in headless tests when configured via
    /// [`Runtime::set_wall_time`](crate::Runtime::set_wall_time), or
    /// [`rune::time::system_now`](crate::time::system_now) live).
    pub fn wall_time(&self) -> crate::time::SystemTime {
        match self.wall_time_ns {
            Some(ns) => crate::clock::unix_ns_to_system_time(ns),
            None => crate::time::system_now(),
        }
    }

    /// The current wall-clock time in milliseconds since `UNIX_EPOCH` (matching
    /// [`LocalTime::at`](crate::time::LocalTime::at)).
    pub fn unix_ms(&self) -> i64 {
        let ns = self
            .wall_time_ns
            .unwrap_or_else(|| crate::clock::system_time_to_unix_ns(crate::time::system_now()));
        crate::clock::unix_ns_to_unix_ms(ns)
    }

    /// The window's scaled animation time in seconds (`Runtime::t`) as this handler or `poll`
    /// runs, slowed or paused by [`Cx::time_scale`](crate::Cx::time_scale) and the playground's
    /// stage time controls. Use this beside [`Self::clock`] for app-stepped motion so it slows,
    /// pauses and steps with Rune's tracks and loops. `0.0` for a `Tx` no runtime made.
    pub fn t(&self) -> f64 {
        self.t
    }

    /// The window's display scale in device pixels per view point (matching
    /// [`Cx::env`](crate::Cx::env)`.scale`, including any [`Cx::zoom`](crate::Cx::zoom)) as
    /// this handler or `poll` runs. `1.0` for a `Tx` no runtime made.
    ///
    /// ```
    /// # use rune::el;
    /// # struct Viewer { backing_px: [u32; 2] }
    /// # let _ = el()
    /// .on_layout_tx(|s: &mut Viewer, [_, _, w, h], tx| {
    ///     let scale = tx.scale();
    ///     s.backing_px = [(w * scale).round() as u32, (h * scale).round() as u32];
    /// })
    /// # ;
    /// ```
    pub fn scale(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 }
    }

    /// The wait from `clock` to `due`, for a deadline a handler asked for: `None` when `due` is
    /// infinite or NaN (it never wakes), and a year for a finite deadline past `Duration`'s
    /// range, so a computed deadline can't panic in the app's handler.
    #[doc(hidden)] pub fn wake_delay(due: f64, clock: f64) -> Option<std::time::Duration> {
        if !due.is_finite() { return None; }
        Some(std::time::Duration::try_from_secs_f64((due - clock).max(0.0)).unwrap_or(std::time::Duration::from_secs(31_536_000)))
    }

    /// Wake the app's poll hook once the clock reaches `due` (seconds on [`Tx::clock`]), as
    /// [`Tx::wake_after`] does for the time left; a deadline already past wakes the next
    /// frame, and an infinite or NaN one never wakes. A timed state stores its deadline and
    /// asks for it here, and its poll checks `clock >= due` to fire the timer as an event.
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub fn wake_at(&mut self, due: f64) {
        // A deadline no clock can reach (infinite or NaN) never wakes, and one past `Duration`'s
        // range waits a year, rather than panicking in the app's handler.
        let Some(wake) = Tx::wake_delay(due, self.clock) else { return };
        #[cfg(feature = "frame-profile")]
        crate::frame::live_log::waker(std::panic::Location::caller(), wake);
        self.wakes.push(wake);
    }

    /// This handler changed only [`Live`](crate::Live) values (a canvas camera's
    /// `live_offset` and `live_scale`), or nothing else the view reads, so its event doesn't
    /// re-run the view or lay it out. The frame still draws the new live values, hit tests
    /// against where they put elements, and reports [`El::on_drawn_layout`]. Whatever else the
    /// handler asked of its `Tx` (a scroll, a copy, `wake_after`) still happens. It works in
    /// pointer, gesture, key, press and hover handlers, in [`App::on_ime`](crate::App::on_ime),
    /// in [`El::on_layout_tx`] and [`El::on_drawn_layout_tx`], in [`Tx::capture_frame`], [`Tx::capture_subtree`] and
    /// [`Tx::after_presented`] callbacks, and in pick/read callbacks such as [`Tx::element_at`] and [`Tx::read_layout`].
    /// Editing, paste and file-drop actions still commit Rune's own changes. A handler that
    /// declines its event (returns false) takes it back, and an event several handlers take is
    /// live-only only if each says so. It's the handler form of
    /// [`Runtime::update_if`](crate::Runtime::update_if) returning false.
    ///
    /// ```
    /// # use rune::el;
    /// # struct Camera;
    /// # impl Camera { fn zoom_about(&mut self, _: f32, _: f32, _: f32) {} }
    /// # struct Canvas { camera: Camera }
    /// # let _ = el()
    /// .on_magnify(|s: &mut Canvas, e, tx| {
    ///     s.camera.zoom_about(e.x, e.y, 1.0 + e.delta); // sets Live values only
    ///     tx.live_only();
    ///     true
    /// })
    /// # ;
    /// ```
    ///
    /// Changing state the view reads and calling this leaves the screen stale until the next
    /// commit. Debug builds look for that: a live-only event a quarter second or more after
    /// the last commit still re-runs the view, and if the elements, layout, text or colours
    /// it builds differ from what's on screen, Rune prints the handler that said `live_only`.
    /// This self-check increments [`FrameStats::commits`](crate::runtime::FrameStats::commits) in debug
    /// builds (release builds never check), so a test counting commits should turn it off with
    /// [`Runtime::check_live_only`](crate::Runtime::check_live_only)`(false)`. It is a heuristic,
    /// not a state-mutation check: a view that reads a clock or other external state can also
    /// differ.
    pub fn live_only(&mut self) {
        self.live_only = true;
        if let Some(cold) = self.cold.as_deref_mut() {
            for shift in &mut cold.scroll_shifts { shift.3 = true; }
        }
    }

    /// This handler's state changes only affect the window it ran in, not peer shared windows
    /// ([`App::shared_window`](crate::App::shared_window), [`Tx::open_shared_window`]) or sibling
    /// web islands ([`WebIsland`](crate::WebIsland)).
    ///
    /// Unlike [`Tx::live_only`], the active window still commits and rebuilds its own view
    /// normally, while the shared revision is not bumped and peer windows are not woken. Use this
    /// when per-window UI state (an open menu, hovered row, filter text, local selection) lives
    /// in shared `S` and other windows do not read it.
    ///
    /// A handler that declines its event (returns `false`) takes back its `local_only`, and an
    /// event or frame with multiple handlers stays local only if every handler that ran asked for
    /// `local_only` (or `live_only`). Works across input handlers, `poll`, `update` / `update_if`,
    /// `on_mount`, `on_unmount`, `on_focus`, `on_visibility`, popup callbacks, and pick reads.
    ///
    /// For `Tx`-less handlers such as [`El::on_edit`], [`El::on_press`], and [`El::on_hover`],
    /// mark the element (or its enclosing subtree) with [`El::local_only`]`(true)`.
    pub fn local_only(&mut self) {
        self.local_only = true;
    }

    /// Runs `f` as a chained handler step and meets its [`Self::live_only`] / [`Self::local_only`]
    /// flags with this transaction's current flags (matching
    /// [`El::chain_on_press`](crate::El::chain_on_press)).
    ///
    /// When the caller has already mutated view-visible state (so `live_only` is `false`), calling
    /// [`Self::live_only`] inside `f` cannot suppress the view commit; when both steps stay
    /// live-only (or local-only), the combined transaction preserves that flag.
    #[inline]
    pub fn chain_step<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let flags = crate::el::handlers::take_chain_flags(self);
        let out = f(self);
        crate::el::handlers::merge_chain_flags(self, flags);
        out
    }

    /// Whether this transaction's changes stay local to the active window (either `live_only` or
    /// `local_only`) and should not bump the shared revision or wake peer windows.
    #[inline]
    #[doc(hidden)] pub fn stays_local(&self) -> bool {
        self.live_only || self.local_only
    }

    /// A handler that declined its event (`taken` false) takes back `live_only`, `local_only`,
    /// and `retained_only`.
    #[doc(hidden)] pub fn took(taken: bool, tx: &mut Tx) -> bool {
        if !taken {
            (tx.live_only, tx.local_only) = (false, false);
            if let Some(cold) = tx.cold.as_deref_mut() { cold.retained_only = false; }
        }
        taken
    }

    /// Apply this change with no animation (direct manipulation): layout snaps, and any
    /// newly mounted or removed elements enter or unmount at once without playing their
    /// [`El::transition`] fade. Typing in a text field, focusing an input on pointer-down
    /// and drag moves set `instant` automatically; `AppSpec::on_key`, `El::on_key`, `on_submit`
    /// and `on_press` commits animate by default unless the handler calls `instant()` or
    /// [`Self::settle`].
    /// Changed non-streaming row heights and scroll requests in this commit also land
    /// immediately, including requests made with `scroll_to` or `scroll_to_bottom`.
    /// Motion an earlier commit started toward a place or value this commit leaves alone keeps
    /// running too, so a quick key during a layout spring doesn't land it mid-flight.
    /// An already-running scroll glide is not settled unless this commit replaces it;
    /// use [`Tx::settle`] to land running tracks.
    pub fn instant(&mut self) {
        self.commit = self.commit.instant();
    }

    /// Animate this change even where the runtime would apply it at once, as it does a drag's
    /// moves, or a commit no input in this window caused (`El::transition`: those mount and
    /// unmount at once otherwise): the rows a dragged row passes step aside on their springs, while the dragged row
    /// follows the pointer exactly with `El::offset_motion(Anim::INSTANT)`.
    /// This clears this handler's snap; another handler's `instant()` in the same frame still
    /// wins. A `settle()` in the same change keeps its landing of running tracks. It neither
    /// requests a commit after `live_only()`. `motion()` still chooses the layout spring. The
    /// last call to `instant()` or `animated()` in this handler wins.
    pub fn animated(&mut self) {
        rune_core::render_used::mark_layer_isolation();
        self.commit = self.commit.animated();
        self.asked_motion = true;
    }

    /// Animate this change's layout with `spring` instead of each element's own. Scroll
    /// requests keep the spring they name; see [`Self::motion_curve`].
    pub fn motion(&mut self, spring: Spring) {
        self.motion = Some(MotionSource::Spring(spring));
    }

    /// Animate this change's layout on `anim` instead of each element's own spring: a spring,
    /// or a fixed-duration eased tween to compare against one
    /// (`tx.motion_curve(Curve::tween(0.35, Easing::cubic(0.16, 1.0, 0.3, 1.0)))`). What
    /// moves with the layout but only takes a spring (matched flights) uses a zero-bounce
    /// spring of the curve's duration. Scroll requests don't follow it: each glides on the
    /// spring it names, [`Self::scroll_to_with`]'s or `tok::motion::GLIDE`. The last `motion` or
    /// `motion_curve` wins.
    pub fn motion_curve(&mut self, anim: impl Into<Anim>) {
        self.motion = Some(MotionSource::curve(anim.into()));
    }

    /// Rows pinned to a stick-to-bottom viewport's bottom ride its edge through this change:
    /// room the edge frees (a question dock folding back into a composer under a chat) carries
    /// the rows down on the change's curve, frame by frame, instead of waiting under the last
    /// row as slack for a new row to grow into, as a send's room does.
    pub fn follow_edge(&mut self) {
        self.follow_edge = true;
    }

    /// Apply this change with no animation and land every running track: growth, reveals and
    /// follow-the-end (opening or returning to a session, guarantee 8).
    pub fn settle(&mut self) {
        self.commit = Commit::Settle;
    }

    /// Apply this change with no animation and land every running track without re-pinning
    /// scrolled-up stick-to-bottom viewports to their end (returning to a scrolled-up session).
    pub fn settle_keep_scroll(&mut self) {
        self.commit = Commit::SettleKeepScroll;
    }

    /// Animate this change's colours with `spring` (a theme change uses `tok::motion::CALM`).
    pub fn color_motion(&mut self, spring: Spring) {
        self.color_motion = Some(spring);
    }

    /// Whether an in-app payload drag session is currently active in this process.
    #[inline]
    pub fn is_app_dragging(&self) -> bool {
        crate::app_drag::is_globally_active()
    }

    /// Read-only snapshot of the currently active in-app payload drag session (including the
    /// pointer's current position in this window's logical points, when inside the window).
    #[inline]
    pub fn active_app_drag(&self) -> Option<crate::ActiveAppDragInfo> {
        crate::app_drag::active_info_at(self.cold().and_then(|cold| cold.app_drag_pointer))
    }

    /// Clears motion and commit-mode fields on a `Tx::live_only` transaction so a handler that
    /// asks for no commit cannot alter another handler's animation or commit mode when merged.
    #[inline]
    #[doc(hidden)] pub fn strip_live_only_motion(&mut self) {
        self.commit = Commit::Animate;
        self.asked_motion = false;
        self.motion = None;
        self.follow_edge = false;
        self.color_motion = None;
        if let Some(cold) = self.cold.as_deref_mut() {
            for shift in &mut cold.scroll_shifts { shift.3 = true; }
        }
    }
}
