//! [`TxCold`]: the requests few handlers make, kept out of `Tx` until one is asked for so
//! a handler's `Tx` stays small and allocates nothing for them.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{CopyImageCallback, PendingClipboardRead, PickRead};

use super::{FocusAsk, FullScreenRequest, GpuResourcesRead, KeyedWake, KeyedWakeOp, MenuReturnFocusOp, SelectRequest, Shell, SubtreeCaptureRequest, WakeKey};

/// Opaque single-take payload queued by `Tx::open_shared_window`.
///
/// Encodes `(Box<dyn Any>, WindowHandle)` in `window::spec::shared` so `el` does not reference
/// `WindowHandle` or `SharedWindowSpec`.
#[doc(hidden)]
#[derive(Clone)]
pub struct SharedWindowRequest(Rc<Cell<Option<Box<dyn std::any::Any>>>>);

impl SharedWindowRequest {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn from_any(payload: Box<dyn std::any::Any>) -> Self {
        Self(Rc::new(Cell::new(Some(payload))))
    }

    #[doc(hidden)] pub fn take_any(&self) -> Option<Box<dyn std::any::Any>> {
        self.0.take()
    }
}

impl std::fmt::Debug for SharedWindowRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedWindowRequest")
    }
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct TraceCalls {
    pub events: Vec<String>,
    pub channels: Vec<(&'static str, &'static str, f32)>,
}

/// Whether a [`TxCold`] field a mount round's follow-up commit carries holds anything.
///
/// By type, so a field's category in [`tx_cold_fields!`] never decides whether it is carried.
trait Carried {
    fn carried(&self) -> bool;
}

impl Carried for bool {
    fn carried(&self) -> bool {
        *self
    }
}

impl<T> Carried for Vec<T> {
    fn carried(&self) -> bool {
        !self.is_empty()
    }
}

/// The field table behind [`TxCold`]: one declaration per field, grouped by how a later handler's
/// request folds into this one. It drives the struct, its `Default`, [`TxCold::merge`] and
/// [`TxCold::take_follow`], so `merge` folds a new `extend`, `or`, `later` or `replace` field
/// by itself and a field added to any of them cannot be silently skipped. A `custom` field is
/// gathered for [`TxCold::merge_custom`], whose exhaustive destructuring names every one; a
/// `local` field belongs to the handler that set it and isn't folded.
macro_rules! tx_cold_fields {
    (
        $(#[$outer:meta])*
        struct $name:ident {
            extend {
                $( $(#[$extend_meta:meta])* $extend:ident : $extend_ty:ty, )*
            }
            or {
                $( $(#[$or_meta:meta])* $or:ident : $or_ty:ty, )*
            }
            later {
                $( $(#[$later_meta:meta])* $later:ident : $later_ty:ty, )*
            }
            replace {
                $( $(#[$replace_meta:meta])* $replace:ident : $replace_ty:ty, )*
            }
            custom {
                $( $(#[$custom_meta:meta])* $custom:ident : $custom_ty:ty, )*
            }
            local {
                $( $(#[$local_meta:meta])* $local:ident : $local_ty:ty, )*
            }
        }
        follow [ $($follow:ident),* $(,)? ]
    ) => {
        $(#[$outer])*
        #[derive(Clone, Debug, Default)]
        #[doc(hidden)] pub struct $name {
            $( $(#[$extend_meta])* pub $extend: $extend_ty, )*
            $( $(#[$or_meta])* #[doc(hidden)] pub $or: $or_ty, )*
            $( $(#[$later_meta])* pub $later: $later_ty, )*
            $( $(#[$replace_meta])* #[doc(hidden)] pub $replace: $replace_ty, )*
            $( $(#[$custom_meta])* pub $custom: $custom_ty, )*
            $( $(#[$local_meta])* #[doc(hidden)] pub $local: $local_ty, )*
        }

        /// The `custom` requests of one cold transaction, moved whole for the per-field fold.
        struct TxColdCustom {
            $( $(#[$custom_meta])* $custom: $custom_ty, )*
        }

        /// Borrowed `custom` fields for exhaustive inspection in [`TxCold::is_clean_for_text_coalesce`].
        struct TxColdCustomRef<'a> {
            $( $(#[$custom_meta])* $custom: &'a $custom_ty, )*
        }

        /// Borrowed `local` fields for exhaustive inspection in [`TxCold::is_clean_for_text_coalesce`].
        struct TxColdLocalRef<'a> {
            $( $(#[$local_meta])* $local: &'a $local_ty, )*
        }

        impl $name {
            /// Folds a later handler's requests into this one's, as `merge` folds a whole `Tx`:
            /// lists keep their order, flags add up, and the later handler's single requests win.
            /// A `local` field belongs to the handler that set it and isn't folded.
            #[doc(hidden)] pub fn merge(&mut self, one: $name) {
                let $name {
                    $( $extend, )*
                    $( $or, )*
                    $( $later, )*
                    $( $replace, )*
                    $( $custom, )*
                    $( $local: _, )*
                } = one;
                $( self.$extend.extend($extend); )*
                $( self.$or |= $or; )*
                $( self.$later = $later.or(self.$later.take()); )*
                $( if $replace.is_some() { self.$replace = $replace; } )*
                self.merge_custom(TxColdCustom { $( $custom, )* });
            }

            /// Whether `self` carries no queued requests or local output mutations (ignoring
            /// read-only context snapshots and an empty `trace` shell). Exhaustively covers every
            /// field declared in [`tx_cold_fields!`].
            #[doc(hidden)] pub fn is_clean_for_text_coalesce(&self) -> bool {
                let $name {
                    $( $extend, )*
                    $( $or, )*
                    $( $later, )*
                    $( $replace, )*
                    $( $custom, )*
                    $( $local, )*
                } = self;
                true
                    $( && $extend.is_empty() )*
                    $( && !*$or )*
                    $( && $later.is_none() )*
                    $( && $replace.is_none() )*
                    && Self::custom_clean(TxColdCustomRef { $( $custom, )* })
                    && Self::local_clean(TxColdLocalRef { $( $local, )* })
            }

            /// Takes what a mount round's follow-up commit carries (live growth and flights),
            /// boxed only when there is any.
            #[doc(hidden)] pub fn take_follow(&mut self) -> Option<Box<$name>> {
                let any = false $( || self.$follow.carried() )*;
                any.then(|| {
                    Box::new($name {
                        $( $follow: std::mem::take(&mut self.$follow), )*
                        ..<$name>::default()
                    })
                })
            }
        }
    };
}

tx_cold_fields! {
    /// The requests few handlers make: scrolls, flights and live growth, drop overrides, the
    /// clipboard, window chrome and shell, menus and dialogs, links and haptics, fonts and blending,
    /// programmatic focus and selection. `Tx::cold_mut` boxes one the first time a handler asks for
    /// any of them.
    struct TxCold {
        extend {
            /// Rows to reveal or centre (`Tx::scroll_into_view` and `Tx::scroll_center`).
            scroll_to: Vec<crate::runtime::ScrollReveal>,
            /// Scroll viewports to send to their bottom: (key, animated).
            scroll_bottom: Vec<(String, bool)>,
            /// Scroll viewports to page: (key, pages).
            scroll_pages: Vec<(String, i32, crate::ScrollSource)>,
            /// Scroll viewports to move to offsets (`Tx::scroll_to` and kin).
            scroll_offsets: Vec<crate::runtime::ScrollRequest>,
            /// Scroll viewports to release into decaying momentum (`Tx::fling` / `Tx::fling_with`): (key, velocity, options).
            scroll_flings: Vec<(String, [f32; 2], crate::el::ScrollFling)>,
            /// Scroll viewports to halt where they stand (`Tx::stop_scroll`).
            scroll_stops: Vec<String>,
            /// `stick_bottom` viewports whose bottom-follow to release without scrolling (`Tx::release_stick_bottom`).
            scroll_releases: Vec<String>,
            /// Elements to hold where they show across this commit (`Tx::keep_on_screen`).
            keep_on_screen: Vec<String>,
            /// `Tx::fly_text`: (source, destination).
            text_flights: Vec<(String, String)>,
            /// Text-aligned launches requested by this transaction.
            launches: Vec<crate::flight::LaunchRequest>,
            /// `Tx::grow_visible_tail_from`: (stack, row, panel).
            tail_rooms: Vec<(String, String, String)>,
            pick_reads: Vec<PickRead>,
            /// `Tx::read_gpu_resources`: on-demand renderer GPU byte breakdown callbacks.
            gpu_resource_reads: Vec<GpuResourcesRead>,
            /// `Tx::prewarm_shader` / `Tx::prewarm_shaders`: custom element shaders to compile
            /// asynchronously on the window's or overlay's GPU renderer.
            prewarm_shaders: Vec<crate::ShaderSpec>,
            /// Batched post-layout highlight reads (`Tx::read_highlights_after_layout*`).
            highlight_reads: Vec<crate::runtime::HighlightReadRequest>,
            /// `Tx::capture_subtree`: isolated subtree pixel captures to run after the next painted frame.
            subtree_captures: Vec<SubtreeCaptureRequest>,
            /// Pending general clipboard and primary-selection read requests in FIFO call order.
            clipboard_reads: Vec<PendingClipboardRead>,
            frame_captures: Vec<crate::frame::capture::CaptureRequest>,
            after_presented: Vec<crate::frame::after_presented::AfterPresentedRequest>,
            /// One-shot `Tx::on_anim_complete(token, f)` callbacks latched into `MotionState`.
            anim_completions: Vec<crate::runtime::AnimCompleteRequest>,
            /// `Tx::invalidate_memos_by_prefix`.
            evict_memos: Vec<String>,
            /// `Tx::recover_panic_at`: clears latched panic-boundary state for the named keys.
            recover_panic_at: Vec<String>,
            /// `Tx::invalidate_region` / `Tx::retained_only`, in call order.
            retained_invalidations: Vec<crate::memo::retained::RegionToken>,
            popups: Vec<crate::popup_menu::Call>,
            file_dialogs: Vec<crate::file_dialog::Call>,
            shares: Vec<crate::share::Call>,
            user_presence: Vec<crate::user_presence::Call>,
            superseded_copy_images: Vec<CopyImageCallback>,
            /// `Tx::send_key`, in order.
            keys: Vec<crate::KeyEvent>,
            /// `Tx::dispatch_action`, in order.
            dispatch_actions: Vec<String>,
            playground: Vec<crate::playground::Request>,
            open_urls: Vec<crate::open_url::Link>,
            /// `Tx::push_url` / `Tx::replace_url`, in call order.
            history_urls: Vec<crate::open_url::HistoryRequest>,
            /// `Tx::haptic`, in order.
            haptics: Vec<crate::Haptic>,
            open_paths: Vec<crate::open_path::PathRequest>,
            open_with_paths: Vec<crate::open_path::OpenWithCall>,
            trash_paths: Vec<crate::open_path::TrashCall>,
            /// `Tx::quick_look_path`, in call order.
            quick_look_paths: Vec<std::path::PathBuf>,
            /// `Tx::look_up`, in call order.
            look_ups: Vec<crate::look_up::PendingLookUp>,
            /// `AppHandle::*_url_scheme`: URL scheme status, claim, register, and restore requests.
            url_schemes: Vec<crate::open_url::scheme::Request>,
            drop_finishes: Vec<(crate::FileDragId, Option<crate::DragOperation>)>,
            /// Secondary windows sharing this runtime's `S` queued by [`Tx::open_shared_window`].
            shared_windows: Vec<SharedWindowRequest>,
            /// [`Tx::recheck_held_drag`]: element selectors whose active held drag should hear a
            /// post-layout recheck tick on the next frame.
            recheck_held_drag: Vec<String>,
            /// `Tx::announce`: screen-reader announcements queued during this handler, in call order.
            announcements: Vec<(String, crate::LiveRegion)>,
            /// Unkeyed wall-clock wake deadlines (nanoseconds since `UNIX_EPOCH`) queued via
            /// `Tx::wake_at_wall_time` or `Tx::wake_at_unix`.
            wall_wakes: Vec<i128>,
            /// In-tree touch selection handle grab/drag/release operations, in call order.
            touch_handle_ops: Vec<crate::runtime::selection::touch_ui::TouchHandleOp>,
        }

        or {
            /// `Tx::unclipped_flights`.
            unclipped_flights: bool,
            /// Mount the full virtual overscan window in one commit without deferring offscreen
            /// overscan (`OverscanFill::Deferred`), used by instant programmatic reveals.
            full_virtual_window: bool,
            /// `Tx::request_urgent_frame`: arms one-shot urgent frame admission on macOS.
            urgent_frame: bool,
            /// User-initiated close request (macOS unhandled ⌘W / Window › Close, assistive activation of
            /// the custom caption close button): routes through `App::on_close_request` instead of
            /// programmatic `Shell::Close`.
            user_close_request: bool,
            /// `Tx::toggle_maximized`.
            toggle_maximized: bool,
            /// `Tx::drag_window`: start an interactive OS/compositor window move.
            drag_window: bool,
            /// `Tx::add_font`: new font bytes were registered during this handler.
            fonts_added: bool,
            /// `Tx::cancel_pointer`.
            cancel_pointer: bool,
            /// `Tx::cancel_pending_key_sequence`.
            cancel_pending_key_sequence: bool,
            /// `Tx::recover_panic`: clears this window's panic-recovery fallback state.
            recover_panic: bool,
            /// `Tx::release_damage_copy`: drops the retained full-window partial-damage texture.
            release_damage_copy: bool,
            /// `Tx::request_cold_trim`: runs one post-frame cold-cache trim after closing a heavy view.
            cold_trim: bool,
            /// `Tx::register_remote_notifications`: calls `UIApplication` / `NSApplication` `registerForRemoteNotifications` on iOS and macOS.
            register_remote_notifications: bool,
        }

        later {
            /// `Tx::set_srgb_blend`.
            srgb_blend: Option<bool>,
            /// `Tx::set_wide_color_depth`.
            wide_color_depth: Option<crate::WideColorDepth>,
            /// `Tx::set_animated_images_paused`.
            animated_images_paused: Option<bool>,
            /// `Tx::set_font_smoothing`.
            font_smoothing: Option<crate::text::FontSmoothing>,
            /// `Tx::set_wheel_glide`.
            wheel_glide: Option<bool>,
            /// `Tx::set_wheel_curve`.
            wheel_curve: Option<crate::WheelCurve>,
            /// `Tx::set_trackpad_momentum`.
            trackpad_momentum: Option<bool>,
        }

        replace {
            /// `Tx::offer_primary_selection`.
            primary_selection: Option<crate::clipboard::tx::PrimaryProvider>,
            /// `Tx::toggle_full_screen` and `Tx::set_full_screen`; the last call in a turn wins.
            full_screen: Option<FullScreenRequest>,
            title: Option<String>,
            color_scheme: Option<crate::ColorScheme>,
            window_backdrop: Option<crate::WindowBackdrop>,
            /// `Tx::set_window_transparent`: toggles native window transparency at runtime.
            window_transparent: Option<bool>,
            /// `Tx::set_window_opacity`: target opacity clamped to `0.0..=1.0` (last call wins).
            window_opacity: Option<f32>,
            resize_anchor: Option<crate::ResizeAnchor>,
            window_size_limits: Option<crate::window::spec::WindowSizeLimits>,
            /// `Tx::set_window_aspect_ratio`: `Some(Some((w, h)))` sets, `Some(None)` clears.
            window_aspect_ratio: Option<Option<(f32, f32)>>,
            /// `Tx::set_keep_awake`: requests keeping the display awake while this window is shown.
            keep_awake: Option<bool>,
            /// `Tx::set_inhibit_shortcuts`: requests routing system shortcuts to this focused window.
            inhibit_shortcuts: Option<bool>,
            /// `Tx::set_system_chrome`: updates mobile system chrome (orientations, status bar, home indicator).
            system_chrome: Option<crate::SystemChrome>,
            /// `Tx::set_represented_file`: `Some(Some(path))` sets, `Some(None)` clears.
            represented_file: Option<Option<std::path::PathBuf>>,
            /// `Tx::set_document_edited`.
            document_edited: Option<bool>,
            /// `Tx::set_confirm_leave`: opts in or out of the web `beforeunload` dirty guard.
            confirm_leave: Option<bool>,
            font_families: Option<(String, String)>,
            /// `Tx::set_emoji_family`: `Some(Some(name))` sets, `Some(None)` clears to system fallback.
            emoji_family: Option<Option<String>>,
            /// `Tx::record_rewind`.
            rewind: Option<Option<crate::rewind::Rewind>>,
            /// `Tx::focus*` and `Tx::return_focus`: optional ancestor scope key, target key, whether its ring shows, and which asked.
            focus_to: Option<(Option<String>, String, bool, FocusAsk)>,
            /// `Tx::set_keyboard_cues`: latch or clear menu access-key underline cues.
            keyboard_cues: Option<bool>,
            /// `Tx::save_menu_return_focus` / `restore_menu_return_focus` / `clear_menu_return_focus`.
            menu_return_focus: Option<MenuReturnFocusOp>,
            /// `Tx::focus_window`: monotonic request order and key of the open window to activate.
            focus_window: Option<(std::num::NonZeroU64, String)>,
            /// `Tx::hide_app` / `Tx::unhide_app`: monotonic request order and whole-app hide action.
            app_hide: Option<(std::num::NonZeroU64, super::AppHideRequest)>,
            /// `Tx::set_cursor`: `Some(Some(c))` overrides the window cursor, `Some(None)` clears.
            cursor_override: Option<Option<crate::Cursor>>,
            /// `Tx::set_keymap` / `Tx::clear_keymap`; the last call in a turn wins.
            keymap_op: Option<super::KeymapTxOp>,
            /// `Tx::handoff_drag_out`: explicitly hand off the active in-app payload drag to an OS `drag_out` session.
            handoff_drag_out: Option<crate::DragItem>,
        }

        custom {
            /// Coalesced keyed timer wake requests (`Tx::wake_at_key`, `Tx::wake_after_key`,
            /// `Tx::cancel_wake`); last operation per key wins.
            keyed_wakes: Vec<KeyedWake>,
            /// Virtual growth stacks whose visible tail may grow for this commit alone: (selector,
            /// carry row ink).
            live_growth: Vec<(String, bool)>,
            trace: Option<TraceCalls>,
            /// `Tx::hold_frame`: defers the redraw for at most this duration when called outside an
            /// active draw on an idle native window or overlay.
            hold_frame: Option<std::time::Duration>,
            /// A handler in this transaction opened a new fallback field menu (`App::on_field_menu`),
            /// superseding any earlier action's stale `field_menu_resolution` in the same frame.
            field_menu_opened: bool,
            /// `Tx::resolve_field_menu`: `Some(Some(id))` picks an item, `Some(None)` dismisses.
            field_menu_resolution: Option<Option<String>>,
            /// A handler in this transaction opened a new fallback popup menu (`App::on_popup_menu`),
            /// superseding any earlier action's stale `popup_menu_resolution` in the same frame.
            popup_menu_opened: bool,
            /// `Tx::resolve_popup_menu`: `Some(Some(id))` picks an item, `Some(None)` dismisses.
            popup_menu_resolution: Option<Option<String>>,
            window_frame: Option<crate::window::frame::FrameRequest>,
            /// Number of `Tx::request_paste` calls queued in this transaction (saturating).
            paste: u8,
            /// Number of `Tx::history_back` calls queued in this transaction (saturating).
            history_backs: u32,
            clear_secret: bool,
            copy: Option<crate::ClipboardWrite>,
            copy_image_callback: Option<CopyImageCallback>,
            shell: Option<Shell>,
            quit_consent: Option<crate::quit::QuitConsentTx>,
            minimize_order: Option<std::num::NonZeroU64>,
            /// `Tx::set_script_fallbacks`: full replacement of the per-script fallback map.
            script_fallbacks: Option<crate::text::ScriptFallbackMap>,
            /// `Tx::set_script_fallback`: pending `(script, Option<family>)` updates in order.
            script_fallback_updates: Vec<(crate::ScriptTag, Option<String>)>,
            /// `Tx::set_family_features` / `clear_family_features`: pending `(family, features)` updates in order.
            family_feature_updates: Vec<(String, Vec<([u8; 4], u16)>)>,
            /// `Tx::select_text`, `Tx::select_all_text` and `Tx::clear_text_selection`; the last wins.
            select: Option<SelectRequest>,
            /// `select` came from an `El::on_selection_change` handler, so applying it must not queue
            /// another `on_selection_change` round for that change.
            select_from_change: bool,
        }

        local {
            /// `Tx::set_drop_operation`: `Some(op)` overrides the hovered target's drop operation.
            drop_op_set: Option<Option<crate::DragOperation>>,
            /// `Tx::set_drop_description`: `Some(desc)` overrides the hovered target's drop description.
            drop_desc_set: Option<Option<crate::el::DropDescription>>,
            /// `Tx::drag_repeat_after`.
            drag_repeat_after: Option<std::time::Duration>,
            /// `Tx::defer_hover_enter`: re-arms a delayed `on_hover_change(true)` enter while
            /// the pointer stays inside the element.
            defer_hover_enter: Option<std::time::Duration>,
            /// `Tx::forward_wheel_to` and `Tx::release_wheel_owner`: per-call routing override
            /// consumed immediately after the `on_wheel` handler returns.
            wheel_route: Option<crate::input::canvas_input::WheelRoute>,
            /// `Tx::forward_wheel_event_to` / `Tx::forward_wheel_with`: optional transformed
            /// `WheelEvent` paired with `wheel_route`, consumed immediately after the `on_wheel`
            /// handler returns.
            wheel_forward_event: Option<Box<crate::input::canvas_input::WheelEvent>>,
            /// `Tx::forward_wheel_with`: optional per-gesture `WheelCurve` override paired with
            /// `wheel_route`, consumed immediately after the `on_wheel` handler returns.
            wheel_forward_curve: Option<crate::WheelCurve>,
            /// `Tx::forward_wheel_event_to` / `Tx::forward_wheel_with`: retain the calling
            /// `on_wheel` handler across subsequent deltas of the gesture.
            wheel_forward_keep_handler: bool,
            /// `Tx::link_rect`.
            link_rect: Option<[f32; 4]>,
            /// Window-local pointer coordinates during an active in-app payload drag, for [`Tx::active_app_drag`](super::Tx::active_app_drag).
            app_drag_pointer: Option<[f32; 2]>,
            shortcut_activation_token: Option<String>,
            /// Focused mounted text field's layout snapshot during key dispatch, for [`Tx::input_visual_line`](super::Tx::input_visual_line) and [`Tx::input_at_visual_edge`](super::Tx::input_at_visual_edge).
            input_visual: Option<Rc<super::InputVisualSnapshot>>,
            /// Logical endpoints (and lazy `TextSelection` materializer when covered by
            /// `El::virtual_document_copy`) for `Tx::virtual_document_selection` and
            /// `Tx::text_selection`.
            virtual_selection: Option<Rc<crate::runtime::selectable::LazyVirtualSelection>>,
            /// Active focus chain's keymap snapshot during handler execution.
            keymap_snapshot: Option<Rc<super::KeymapSnapshot>>,
            /// `Tx::retained_only`: this handler only mutated state read by queued retained regions.
            retained_only: bool,
            /// Number of clipboard writes queued on this `Tx` via `Tx::set_copy`.
            copy_writes: u32,
        }
    }

    follow [unclipped_flights, live_growth, tail_rooms, text_flights, launches]
}

fn scroll_selector_targets(path: &str, selector: &str) -> bool {
    use crate::el::virtual_list::VirtualList;
    use crate::runtime::element_path;

    if path.is_empty() || selector.is_empty() {
        return true;
    }
    if VirtualList::path_matches_selector(path, selector)
        || selector
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
    {
        return true;
    }
    // Also match keyed descendant selectors (such as `"scroll-0/row-5"`) when `path` ends with a
    // keyed segment; skip unkeyed `#n` tails so `"root/#0"` does not match sibling `"root/sidebar"`.
    let tail = path.rsplit_once('/').map_or(path, |(_, seg)| seg);
    element_path::decode_key_segment(tail).is_some()
        && selector
            .rmatch_indices('/')
            .any(|(at, _)| VirtualList::path_matches_selector(path, &selector[..at]))
}

impl TxCold {
    /// Folds the `custom` requests, in the order a handler's turn made them: a menu opened later
    /// supersedes an earlier action's resolution, a secret cleared before a copy is written, and a
    /// selection only takes its `select_from_change` alongside it.
    fn merge_custom(&mut self, one: TxColdCustom) {
        let TxColdCustom {
            keyed_wakes,
            live_growth,
            trace,
            hold_frame,
            field_menu_opened,
            field_menu_resolution,
            popup_menu_opened,
            popup_menu_resolution,
            window_frame,
            paste,
            history_backs,
            clear_secret,
            copy,
            copy_image_callback,
            shell,
            quit_consent,
            minimize_order,
            script_fallbacks,
            script_fallback_updates,
            family_feature_updates,
            select,
            select_from_change,
        } = one;
        for wake in keyed_wakes { self.set_keyed_wake(wake.key, wake.op); }
        for (stack, ink) in live_growth { self.grow_live(stack, ink); }
        if let Some(one) = trace {
            let trace = self.trace.get_or_insert_with(Default::default);
            trace.events.extend(one.events);
            trace.channels.extend(one.channels);
        }
        if let Some(max) = hold_frame {
            self.hold_frame = crate::window::frame_hold::merge_hold_duration(self.hold_frame, max);
        }
        if field_menu_opened {
            self.field_menu_opened = true;
            self.field_menu_resolution = field_menu_resolution;
        } else if field_menu_resolution.is_some() {
            self.field_menu_resolution = field_menu_resolution;
        }
        if popup_menu_opened {
            self.popup_menu_opened = true;
            self.popup_menu_resolution = popup_menu_resolution;
        } else if popup_menu_resolution.is_some() {
            self.popup_menu_resolution = popup_menu_resolution;
        }
        if let Some(request) = window_frame {
            self.window_frame = Some(self.window_frame.unwrap_or_default().merge(request));
        }
        self.paste = self.paste.saturating_add(paste);
        self.history_backs = self.history_backs.saturating_add(history_backs);
        if clear_secret && self.copy.as_ref().is_some_and(crate::ClipboardWrite::is_secret) { self.copy = None; }
        self.clear_secret |= clear_secret;
        if copy.is_some() {
            if let Some(old_copy) = self.copy.take() { old_copy.fire_lost(); }
            if let Some(old) = self.copy_image_callback.take() { self.superseded_copy_images.push(old); }
            self.copy = copy;
            self.copy_image_callback = copy_image_callback;
        }
        self.shell = self.shell.max(shell);
        if let Some(next) = quit_consent {
            self.quit_consent = Some(match self.quit_consent {
                Some(prev) => prev.merge(next),
                None => next,
            });
        }
        self.minimize_order = self.minimize_order.max(minimize_order);
        if script_fallbacks.is_some() {
            self.script_fallbacks = script_fallbacks;
            self.script_fallback_updates.clear();
        }
        self.script_fallback_updates.extend(script_fallback_updates);
        self.family_feature_updates.extend(family_feature_updates);
        if select.is_some() {
            self.select = select;
            self.select_from_change = select_from_change;
        }
    }

    /// Records the latest keyed wake mutation for `key`, overwriting any earlier request for
    /// the same key in place so repeated calls within a turn do not grow the vector.
    #[doc(hidden)] pub fn set_keyed_wake(&mut self, key: WakeKey, op: KeyedWakeOp) {
        if let Some(entry) = self.keyed_wakes.iter_mut().find(|entry| entry.key == key) {
            entry.op = op;
        } else {
            self.keyed_wakes.push(KeyedWake { key, op });
        }
    }

    /// Lets `stack`'s visible tail grow for this commit, once per stack: asking again only adds
    /// the ink.
    #[doc(hidden)] pub fn grow_live(&mut self, stack: String, ink: bool) {
        if let Some((_, carry)) = self.live_growth.iter_mut().find(|(key, _)| *key == stack) {
            *carry |= ink;
        } else {
            self.live_growth.push((stack, ink));
        }
    }

    /// Whether a scroll request moves a viewport: a reveal, an end, a page, an offset or a fling
    /// (a stop or a hold doesn't).
    #[doc(hidden)] pub fn scroll_requested(&self) -> bool {
        !self.scroll_to.is_empty()
            || !self.scroll_bottom.is_empty()
            || !self.scroll_pages.is_empty()
            || !self.scroll_offsets.is_empty()
            || !self.scroll_flings.is_empty()
    }

    /// Whether a stop, a stick-bottom release, a reveal or a destination waits for `finish_scroll_requests`.
    #[doc(hidden)] pub fn scrolls(&self) -> bool {
        self.scroll_requested() || !self.scroll_stops.is_empty() || !self.scroll_releases.is_empty()
    }

    /// Whether any queued scroll request may affect `scroll_path` (fail-closed).
    ///
    /// Viewport-targeted requests use `VirtualList::path_matches_selector` (plus paths under
    /// `scroll_path`), reveals return `true` when their optional ancestor `scope` is absent or
    /// encloses `scroll_path`, and keyed-anchor offset requests (`ScrollKeyAnchor != None`) return
    /// `true` because their target viewport cannot be proven disjoint without inspecting the tree.
    #[doc(hidden)] pub fn scroll_affects_path(&self, scroll_path: &str) -> bool {
        self.scroll_affects_path_inner(scroll_path, true)
    }

    /// Like [`Self::scroll_affects_path`], skipping keyed-anchor offset requests
    /// (`ScrollKeyAnchor != None`) so callers inspecting `scroll_offsets` can validate them directly.
    #[doc(hidden)] pub fn scroll_affects_path_ignoring_anchored(&self, scroll_path: &str) -> bool {
        self.scroll_affects_path_inner(scroll_path, false)
    }

    fn scroll_affects_path_inner(&self, scroll_path: &str, include_anchored: bool) -> bool {
        use crate::runtime::{ScrollKeyAnchor, element_path};
        if !self.scrolls() {
            return false;
        }
        if scroll_path.is_empty() {
            return true;
        }
        self.scroll_to.iter().any(|r| element_path::in_scope(scroll_path, r.scope.as_deref()))
            || self.scroll_bottom.iter().any(|(k, _)| scroll_selector_targets(scroll_path, k))
            || self.scroll_pages.iter().any(|(k, ..)| scroll_selector_targets(scroll_path, k))
            || self.scroll_offsets.iter().any(|r| {
                if r.anchor != ScrollKeyAnchor::None {
                    include_anchored
                } else {
                    scroll_selector_targets(scroll_path, &r.key)
                }
            })
            || self.scroll_flings.iter().any(|(k, ..)| scroll_selector_targets(scroll_path, k))
            || self.scroll_stops.iter().any(|k| scroll_selector_targets(scroll_path, k))
            || self.scroll_releases.iter().any(|k| scroll_selector_targets(scroll_path, k))
    }

    /// Whether any non-reveal scroll request is queued (failing closed across selector targets).
    #[doc(hidden)] pub fn non_reveal_scrolls(&self) -> bool {
        !self.scroll_bottom.is_empty()
            || !self.scroll_pages.is_empty()
            || !self.scroll_offsets.is_empty()
            || !self.scroll_flings.is_empty()
            || !self.scroll_stops.is_empty()
            || !self.scroll_releases.is_empty()
    }

    /// Frame work excluding focus-reveal `scroll_to` entries so `local_only` keyboard focus moves
    /// can stay zero-commit while still committing any other queued frame work.
    #[doc(hidden)] pub fn non_reveal_frame_work(&self) -> bool {
        self.non_reveal_scrolls()
            || !self.keep_on_screen.is_empty()
            || !self.text_flights.is_empty()
            || !self.launches.is_empty()
            || !self.pick_reads.is_empty()
            || !self.highlight_reads.is_empty()
            || !self.subtree_captures.is_empty()
            || !self.haptics.is_empty()
            || !self.frame_captures.is_empty()
            || !self.after_presented.is_empty()
            || self.select.is_some()
            || !self.touch_handle_ops.is_empty()
            || self.field_menu_resolution.is_some()
            || self.popup_menu_resolution.is_some()
            || !self.drop_finishes.is_empty()
            || self.recover_panic
            || !self.recover_panic_at.is_empty()
            || !self.retained_invalidations.is_empty()
    }

    fn custom_clean(custom: TxColdCustomRef<'_>) -> bool {
        let TxColdCustomRef {
            keyed_wakes, live_growth, trace, hold_frame, field_menu_opened,
            field_menu_resolution, popup_menu_opened, popup_menu_resolution, window_frame,
            paste,
            history_backs,
            clear_secret, copy, copy_image_callback, shell, quit_consent,
            minimize_order, script_fallbacks, script_fallback_updates,
            family_feature_updates, select, select_from_change,
        } = custom;
        keyed_wakes.is_empty()
            && live_growth.is_empty()
            && trace.as_ref().is_none_or(|t| t.events.is_empty() && t.channels.is_empty())
            && hold_frame.is_none()
            && !*field_menu_opened
            && field_menu_resolution.is_none()
            && !*popup_menu_opened
            && popup_menu_resolution.is_none()
            && window_frame.is_none()
            && *paste == 0
            && *history_backs == 0
            && !*clear_secret
            && copy.is_none()
            && copy_image_callback.is_none()
            && shell.is_none()
            && quit_consent.is_none()
            && minimize_order.is_none()
            && script_fallbacks.is_none()
            && script_fallback_updates.is_empty()
            && family_feature_updates.is_empty()
            && select.is_none()
            && !*select_from_change
    }

    fn local_clean(local: TxColdLocalRef<'_>) -> bool {
        let TxColdLocalRef {
            drop_op_set, drop_desc_set, drag_repeat_after, defer_hover_enter, wheel_route,
            wheel_forward_event, wheel_forward_curve, wheel_forward_keep_handler,
            link_rect, shortcut_activation_token,
            // Read-only context snapshots populated by dispatch / transaction construction.
            app_drag_pointer: _, input_visual: _, virtual_selection: _, keymap_snapshot: _,
            retained_only, copy_writes,
        } = local;
        drop_op_set.is_none()
            && drop_desc_set.is_none()
            && drag_repeat_after.is_none()
            && defer_hover_enter.is_none()
            && wheel_route.is_none()
            && wheel_forward_event.is_none()
            && wheel_forward_curve.is_none()
            && !*wheel_forward_keep_handler
            && link_rect.is_none()
            && shortcut_activation_token.is_none()
            && !*retained_only
            && *copy_writes == 0
    }
}

/// 8-byte optional [`Box<TxCold>`] whose destructor delegates populated boxes to an outlined,
/// crate-local helper so caller CGUs dropping [`super::Tx`] emit only a null check and branch
/// (while keeping `Tx` itself `Drop`-free so `Tx { .., ..Tx::default() }` stays valid).
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct TxColdSlot(Option<Box<TxCold>>);

const _: () = assert!(std::mem::size_of::<TxColdSlot>() == std::mem::size_of::<Option<Box<TxCold>>>());

impl TxColdSlot {
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn as_deref(&self) -> Option<&TxCold> {
        self.0.as_deref()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn as_deref_mut(&mut self) -> Option<&mut TxCold> {
        self.0.as_deref_mut()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn take(&mut self) -> Option<Box<TxCold>> {
        self.0.take()
    }

    #[inline(always)]
    pub(super) fn get_or_insert_with(&mut self, f: impl FnOnce() -> Box<TxCold>) -> &mut Box<TxCold> {
        self.0.get_or_insert_with(f)
    }
}

impl From<Option<Box<TxCold>>> for TxColdSlot {
    #[inline(always)]
    fn from(cold: Option<Box<TxCold>>) -> Self {
        Self(cold)
    }
}

#[cold]
#[inline(never)]
fn drop_tx_cold(cold: Box<TxCold>) {
    drop(cold);
}

impl Drop for TxColdSlot {
    #[inline]
    fn drop(&mut self) {
        if let Some(cold) = self.0.take() {
            drop_tx_cold(cold);
        }
    }
}
