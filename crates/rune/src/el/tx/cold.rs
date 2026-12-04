//! [`TxCold`]: the requests few handlers make, kept out of `Tx` until one is asked for so
//! a handler's `Tx` stays small and allocates nothing for them.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{ClipboardFormatRead, ClipboardFormatsRead, ClipboardRead, CopyImageCallback, PickRead, PrimarySelectionRead};

use super::{FocusAsk, FullScreenRequest, SelectRequest, Shell, SubtreeCaptureRequest};

/// Type-erased `SharedWindowSpec<S>` + `WindowHandle` queued by `Tx::open_shared_window`.
#[derive(Clone)]
pub(crate) struct SharedWindowRequest(Rc<Cell<Option<Box<dyn std::any::Any>>>>);

impl SharedWindowRequest {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new<S: 'static>(spec: crate::SharedWindowSpec<S>, handle: crate::WindowHandle) -> Self {
        Self(Rc::new(Cell::new(Some(Box::new((spec, handle))))))
    }

    pub(crate) fn take(&self) -> Option<Box<dyn std::any::Any>> {
        self.0.take()
    }
}

impl std::fmt::Debug for SharedWindowRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedWindowRequest")
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TraceCalls {
    pub events: Vec<String>,
    pub channels: Vec<(&'static str, &'static str, f32)>,
}

/// The requests few handlers make: scrolls, flights and live growth, drop overrides, the
/// clipboard, window chrome and shell, menus and dialogs, links and haptics, fonts and blending,
/// programmatic focus and selection. `Tx::cold_mut` boxes one the first time a handler asks for
/// any of them.
#[derive(Clone, Debug, Default)]
pub(crate) struct TxCold {
    /// Rows to reveal or centre (`Tx::scroll_into_view` and `Tx::scroll_center`).
    pub(crate) scroll_to: Vec<crate::runtime::ScrollReveal>,
    /// Scroll viewports to send to their bottom: (key, animated).
    pub(crate) scroll_bottom: Vec<(String, bool)>,
    /// Scroll viewports to page: (key, pages).
    pub(crate) scroll_pages: Vec<(String, i32, crate::ScrollSource)>,
    /// Scroll viewports to move to offsets (`Tx::scroll_to` and kin).
    pub(crate) scroll_offsets: Vec<crate::runtime::ScrollRequest>,
    /// Scroll viewports to halt where they stand (`Tx::stop_scroll`).
    pub(crate) scroll_stops: Vec<String>,
    /// Elements to hold where they show across this commit (`Tx::keep_on_screen`).
    pub(crate) keep_on_screen: Vec<String>,
    /// `Tx::fly_text`: (source, destination).
    pub(crate) text_flights: Vec<(String, String)>,
    /// `Tx::launch` / `Tx::launch_gated`: (source, destination, optional landing gate).
    pub(crate) launches: Vec<(String, String, Option<crate::Live<f32>>)>,
    /// `Tx::unclipped_flights`.
    pub(crate) unclipped_flights: bool,
    /// Virtual growth stacks whose visible tail may grow for this commit alone: (selector,
    /// carry row ink).
    pub(crate) live_growth: Vec<(String, bool)>,
    /// `Tx::grow_visible_tail_from`: (stack, row, panel).
    pub(crate) tail_rooms: Vec<(String, String, String)>,
    /// `Tx::set_srgb_blend`.
    pub(crate) srgb_blend: Option<bool>,
    /// `Tx::set_font_smoothing`.
    pub(crate) font_smoothing: Option<crate::text::FontSmoothing>,
    /// `Tx::set_wheel_glide`.
    pub(crate) wheel_glide: Option<bool>,
    /// `Tx::set_wheel_curve`.
    pub(crate) wheel_curve: Option<crate::WheelCurve>,
    /// `Tx::set_trackpad_momentum`.
    pub(crate) trackpad_momentum: Option<bool>,
    /// `Tx::set_drop_operation`: `Some(op)` overrides the hovered target's drop operation.
    pub(crate) drop_op_set: Option<Option<crate::DragOperation>>,
    /// `Tx::set_drop_description`: `Some(desc)` overrides the hovered target's drop description.
    pub(crate) drop_desc_set: Option<Option<crate::el::DropDescription>>,
    /// `Tx::finish_drop`: pending `(FileDragId, Option<DragOperation>)` resolutions for `Ask` drops.
    pub(crate) drop_finishes: Vec<(crate::FileDragId, Option<crate::DragOperation>)>,
    /// `Tx::drag_repeat_after`.
    pub(crate) drag_repeat_after: Option<std::time::Duration>,
    /// `Tx::link_rect`.
    pub(crate) link_rect: Option<[f32; 4]>,
    /// Window-local pointer coordinates during an active in-app payload drag, for [`Tx::active_app_drag`](super::Tx::active_app_drag).
    pub(crate) app_drag_pointer: Option<[f32; 2]>,
    pub(crate) shortcut_activation_token: Option<String>,
    pub(crate) copy: Option<crate::ClipboardWrite>,
    pub(crate) copy_image_callback: Option<CopyImageCallback>,
    pub(crate) superseded_copy_images: Vec<CopyImageCallback>,
    pub(crate) paste: bool,
    /// `Tx::offer_primary_selection`.
    pub(crate) primary_selection: Option<crate::clipboard::tx::PrimaryProvider>,
    pub(crate) clipboard_reads: Vec<ClipboardRead>,
    pub(crate) primary_selection_reads: Vec<PrimarySelectionRead>,
    pub(crate) clipboard_formats_reads: Vec<ClipboardFormatsRead>,
    pub(crate) clipboard_format_reads: Vec<(String, ClipboardFormatRead)>,
    pub(crate) primary_format_reads: Vec<(String, ClipboardFormatRead)>,
    pub(crate) frame_captures: Vec<crate::frame::capture::CaptureRequest>,
    pub(crate) after_presented: Vec<crate::frame::after_presented::AfterPresentedRequest>,
    pub(crate) pick_reads: Vec<PickRead>,
    /// `Tx::capture_subtree`: isolated subtree pixel captures to run after the next painted frame.
    pub(crate) subtree_captures: Vec<SubtreeCaptureRequest>,
    pub(crate) clear_secret: bool,
    /// `Tx::request_urgent_frame`: arms one-shot urgent frame admission on macOS.
    pub(crate) urgent_frame: bool,
    /// `Tx::hold_frame`: defers the redraw for at most this duration when called outside an
    /// active draw on an idle native window or overlay.
    pub(crate) hold_frame: Option<std::time::Duration>,
    pub(crate) shell: Option<Shell>,
    /// User-initiated close request (macOS unhandled ⌘W / Window › Close, assistive activation of
    /// the custom caption close button): routes through `App::on_close_request` instead of
    /// programmatic `Shell::Close`.
    pub(crate) user_close_request: bool,
    pub(crate) minimize_order: Option<std::num::NonZeroU64>,
    /// `Tx::toggle_maximized`.
    pub(crate) toggle_maximized: bool,
    /// `Tx::toggle_full_screen` and `Tx::set_full_screen`; the last call in a turn wins.
    pub(crate) full_screen: Option<FullScreenRequest>,
    /// `Tx::send_key`, in order.
    pub(crate) keys: Vec<crate::KeyEvent>,
    pub(crate) title: Option<String>,
    pub(crate) color_scheme: Option<crate::ColorScheme>,
    pub(crate) window_backdrop: Option<crate::WindowBackdrop>,
    pub(crate) resize_anchor: Option<crate::ResizeAnchor>,
    pub(crate) window_size_limits: Option<crate::window::spec::WindowSizeLimits>,
    /// `Tx::set_window_aspect_ratio`: `Some(Some((w, h)))` sets, `Some(None)` clears.
    pub(crate) window_aspect_ratio: Option<Option<(f32, f32)>>,
    /// `Tx::set_keep_awake`: requests keeping the display awake while this window is shown.
    pub(crate) keep_awake: Option<bool>,

    /// `Tx::set_represented_file`: `Some(Some(path))` sets, `Some(None)` clears.
    pub(crate) represented_file: Option<Option<std::path::PathBuf>>,
    /// `Tx::set_document_edited`.
    pub(crate) document_edited: Option<bool>,
    /// `Tx::announce`: what a screen reader says after this handler.
    pub(crate) announce: Option<(String, crate::LiveRegion)>,
    pub(crate) open_urls: Vec<crate::open_url::Link>,
    /// `Tx::haptic`, in order.
    pub(crate) haptics: Vec<crate::Haptic>,
    pub(crate) open_paths: Vec<crate::open_path::PathRequest>,
    /// `AppHandle::register_url_scheme`: schemes to claim with the system.
    pub(crate) url_schemes: Vec<crate::open_url::scheme::Claim>,
    pub(crate) trace: Option<TraceCalls>,
    pub(crate) popups: Vec<crate::popup_menu::Call>,
    /// `Tx::resolve_field_menu`: `Some(Some(id))` picks an item, `Some(None)` dismisses.
    pub(crate) field_menu_resolution: Option<Option<String>>,
    /// A handler in this transaction opened a new fallback field menu (`App::on_field_menu`),
    /// superseding any earlier action's stale `field_menu_resolution` in the same frame.
    pub(crate) field_menu_opened: bool,
    /// `Tx::resolve_popup_menu`: `Some(Some(id))` picks an item, `Some(None)` dismisses.
    pub(crate) popup_menu_resolution: Option<Option<String>>,
    /// A handler in this transaction opened a new fallback popup menu (`App::on_popup_menu`),
    /// superseding any earlier action's stale `popup_menu_resolution` in the same frame.
    pub(crate) popup_menu_opened: bool,
    pub(crate) file_dialogs: Vec<crate::file_dialog::Call>,
    pub(crate) window_frame: Option<crate::window::frame::FrameRequest>,
    /// `Tx::record_rewind`.
    pub(crate) rewind: Option<Option<crate::rewind::Rewind>>,
    pub(crate) font_families: Option<(String, String)>,
    /// `Tx::set_emoji_family`: `Some(Some(name))` sets, `Some(None)` clears to system fallback.
    pub(crate) emoji_family: Option<Option<String>>,
    /// `Tx::set_script_fallback`: pending `(script, Option<family>)` updates in order.
    pub(crate) script_fallback_updates: Vec<(crate::ScriptTag, Option<String>)>,
    /// `Tx::set_script_fallbacks`: full replacement of the per-script fallback map.
    pub(crate) script_fallbacks: Option<crate::text::ScriptFallbackMap>,
    /// `Tx::add_font`: new font bytes were registered during this handler.
    pub(crate) fonts_added: bool,
    /// `Tx::cancel_pointer`.
    pub(crate) cancel_pointer: bool,
    /// `Tx::recover_panic`: clears this window's panic-recovery fallback state.
    pub(crate) recover_panic: bool,
    /// `Tx::focus` and `Tx::return_focus`: the key, whether its ring shows, and which asked.
    pub(crate) focus_to: Option<(String, bool, FocusAsk)>,
    /// `Tx::select_text`, `Tx::select_all_text` and `Tx::clear_text_selection`; the last wins.
    pub(crate) select: Option<SelectRequest>,
    /// `select` came from an `El::on_selection_change` handler, so applying it must not queue
    /// another `on_selection_change` round for that change.
    pub(crate) select_from_change: bool,
    /// `Tx::open_playground` and kin, and the playground's own controls.
    pub(crate) playground: Vec<crate::playground::Request>,
    /// `Tx::invalidate_memos_by_prefix`.
    pub(crate) evict_memos: Vec<String>,
    /// Secondary windows sharing this runtime's `S` queued by [`Tx::open_shared_window`].
    pub(crate) shared_windows: Vec<SharedWindowRequest>,
}

impl TxCold {
    /// Lets `stack`'s visible tail grow for this commit, once per stack: asking again only adds
    /// the ink.
    pub(crate) fn grow_live(&mut self, stack: String, ink: bool) {
        if let Some((_, carry)) = self.live_growth.iter_mut().find(|(key, _)| *key == stack) {
            *carry |= ink;
        } else {
            self.live_growth.push((stack, ink));
        }
    }

    /// Whether a stop, a reveal or a destination waits for `finish_scroll_requests`.
    pub(crate) fn scrolls(&self) -> bool {
        !self.scroll_to.is_empty() || !self.scroll_bottom.is_empty() || !self.scroll_pages.is_empty() || !self.scroll_offsets.is_empty() || !self.scroll_stops.is_empty()
    }

    /// Takes what a mount round's follow-up commit carries (live growth and flights), boxed
    /// only when there is any.
    pub(crate) fn take_follow(&mut self) -> Option<Box<TxCold>> {
        let any = self.unclipped_flights || !self.live_growth.is_empty() || !self.tail_rooms.is_empty() || !self.text_flights.is_empty() || !self.launches.is_empty();
        any.then(|| Box::new(TxCold {
            unclipped_flights: std::mem::take(&mut self.unclipped_flights),
            live_growth: std::mem::take(&mut self.live_growth),
            tail_rooms: std::mem::take(&mut self.tail_rooms),
            text_flights: std::mem::take(&mut self.text_flights),
            launches: std::mem::take(&mut self.launches),
            ..TxCold::default()
        }))
    }

    /// Folds a later handler's requests into this one's, as `merge` folds a whole `Tx`: lists
    /// keep their order, flags add up, and the later handler's single requests win. A drop
    /// override (`drop_op_set`, `drop_desc_set`) belongs to the handler that set it and isn't
    /// folded.
    pub(crate) fn merge(&mut self, one: TxCold) {
        self.scroll_to.extend(one.scroll_to);
        self.scroll_bottom.extend(one.scroll_bottom);
        self.scroll_pages.extend(one.scroll_pages);
        self.scroll_offsets.extend(one.scroll_offsets);
        self.scroll_stops.extend(one.scroll_stops);
        self.keep_on_screen.extend(one.keep_on_screen);
        self.text_flights.extend(one.text_flights);
        self.launches.extend(one.launches);
        self.unclipped_flights |= one.unclipped_flights;
        self.srgb_blend = one.srgb_blend.or(self.srgb_blend);
        self.font_smoothing = one.font_smoothing.or(self.font_smoothing);
        self.wheel_glide = one.wheel_glide.or(self.wheel_glide);
        self.wheel_curve = one.wheel_curve.or(self.wheel_curve);
        self.trackpad_momentum = one.trackpad_momentum.or(self.trackpad_momentum);
        for (stack, ink) in one.live_growth { self.grow_live(stack, ink); }
        self.tail_rooms.extend(one.tail_rooms);
        self.pick_reads.extend(one.pick_reads);
        self.subtree_captures.extend(one.subtree_captures);
        self.paste |= one.paste;
        if one.primary_selection.is_some() { self.primary_selection = one.primary_selection; }
        self.clipboard_reads.extend(one.clipboard_reads);
        self.primary_selection_reads.extend(one.primary_selection_reads);
        self.clipboard_formats_reads.extend(one.clipboard_formats_reads);
        self.clipboard_format_reads.extend(one.clipboard_format_reads);
        self.primary_format_reads.extend(one.primary_format_reads);
        self.frame_captures.extend(one.frame_captures);
        self.after_presented.extend(one.after_presented);
        if let Some(one) = one.trace {
            let trace = self.trace.get_or_insert_with(Default::default);
            trace.events.extend(one.events);
            trace.channels.extend(one.channels);
        }
        self.evict_memos.extend(one.evict_memos);
        self.urgent_frame |= one.urgent_frame;
        if let Some(max) = one.hold_frame {
            self.hold_frame = crate::window::frame_hold::merge_hold_duration(self.hold_frame, max);
        }
        self.popups.extend(one.popups);
        if one.field_menu_opened {
            self.field_menu_opened = true;
            self.field_menu_resolution = one.field_menu_resolution;
        } else if one.field_menu_resolution.is_some() {
            self.field_menu_resolution = one.field_menu_resolution;
        }
        if one.popup_menu_opened {
            self.popup_menu_opened = true;
            self.popup_menu_resolution = one.popup_menu_resolution;
        } else if one.popup_menu_resolution.is_some() {
            self.popup_menu_resolution = one.popup_menu_resolution;
        }
        self.file_dialogs.extend(one.file_dialogs);
        if let Some(request) = one.window_frame { self.window_frame = Some(self.window_frame.unwrap_or_default().merge(request)); }
        if one.clear_secret && self.copy.as_ref().is_some_and(crate::ClipboardWrite::is_secret) { self.copy = None; }
        self.clear_secret |= one.clear_secret;
        self.superseded_copy_images.extend(one.superseded_copy_images);
        if one.copy.is_some() {
            if let Some(old_copy) = self.copy.take() { old_copy.fire_lost(); }
            if let Some(old) = self.copy_image_callback.take() { self.superseded_copy_images.push(old); }
            self.copy = one.copy;
            self.copy_image_callback = one.copy_image_callback;
        }
        self.shell = self.shell.max(one.shell);
        self.user_close_request |= one.user_close_request;
        self.minimize_order = self.minimize_order.max(one.minimize_order);
        self.toggle_maximized |= one.toggle_maximized;
        if one.full_screen.is_some() { self.full_screen = one.full_screen; }
        self.keys.extend(one.keys);
        if one.title.is_some() { self.title = one.title; }
        if one.color_scheme.is_some() { self.color_scheme = one.color_scheme; }
        if one.window_backdrop.is_some() { self.window_backdrop = one.window_backdrop; }
        if one.resize_anchor.is_some() { self.resize_anchor = one.resize_anchor; }
        if one.window_size_limits.is_some() { self.window_size_limits = one.window_size_limits; }
        if one.window_aspect_ratio.is_some() { self.window_aspect_ratio = one.window_aspect_ratio; }
        if one.keep_awake.is_some() { self.keep_awake = one.keep_awake; }

        if one.represented_file.is_some() { self.represented_file = one.represented_file; }
        if one.document_edited.is_some() { self.document_edited = one.document_edited; }
        if one.announce.is_some() { self.announce = one.announce; }
        self.playground.extend(one.playground);
        self.open_urls.extend(one.open_urls);
        self.haptics.extend(one.haptics);
        self.open_paths.extend(one.open_paths);
        self.url_schemes.extend(one.url_schemes);
        self.fonts_added |= one.fonts_added;
        if one.font_families.is_some() { self.font_families = one.font_families; }
        if one.emoji_family.is_some() { self.emoji_family = one.emoji_family; }
        if one.script_fallbacks.is_some() {
            self.script_fallbacks = one.script_fallbacks;
            self.script_fallback_updates.clear();
        }
        self.script_fallback_updates.extend(one.script_fallback_updates);
        if one.rewind.is_some() { self.rewind = one.rewind; }
        self.cancel_pointer |= one.cancel_pointer;
        self.recover_panic |= one.recover_panic;
        if one.focus_to.is_some() { self.focus_to = one.focus_to; }
        if one.select.is_some() {
            self.select = one.select;
            self.select_from_change = one.select_from_change;
        }
        self.drop_finishes.extend(one.drop_finishes);
        self.shared_windows.extend(one.shared_windows);
    }
}
