//! [`TxCold`]: the requests few handlers make, kept out of `Tx` until one is asked for so
//! a handler's `Tx` stays small and allocates nothing for them.

use crate::el::{ClipboardRead, CopyImageCallback, PickRead};

use super::{FocusAsk, FullScreenRequest, SelectRequest, Shell};

#[derive(Clone, Debug, Default)]
pub(crate) struct TraceCalls {
    pub events: Vec<String>,
    pub channels: Vec<(&'static str, &'static str, f32)>,
}

/// The requests few handlers make: the clipboard, window chrome and shell, menus and dialogs,
/// links and haptics, fonts, programmatic focus and selection. `Tx::cold_mut` boxes one the
/// first time a handler asks for any of them.
#[derive(Clone, Debug, Default)]
pub(crate) struct TxCold {
    pub(crate) shortcut_activation_token: Option<String>,
    pub(crate) copy: Option<crate::ClipboardWrite>,
    pub(crate) copy_image_callback: Option<CopyImageCallback>,
    pub(crate) superseded_copy_images: Vec<CopyImageCallback>,
    pub(crate) paste: bool,
    pub(crate) clipboard_reads: Vec<ClipboardRead>,
    pub(crate) pick_reads: Vec<PickRead>,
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
    /// `Tx::add_font`: new font bytes were registered during this handler.
    pub(crate) fonts_added: bool,
    /// `Tx::cancel_pointer`.
    pub(crate) cancel_pointer: bool,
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
}

impl TxCold {
    /// Folds a later handler's requests into this one's, as `merge` folds a whole `Tx`: lists
    /// keep their order, flags add up, and the later handler's single requests win.
    pub(crate) fn merge(&mut self, one: TxCold) {
        self.pick_reads.extend(one.pick_reads);
        self.paste |= one.paste;
        self.clipboard_reads.extend(one.clipboard_reads);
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
        if one.rewind.is_some() { self.rewind = one.rewind; }
        self.cancel_pointer |= one.cancel_pointer;
        if one.focus_to.is_some() { self.focus_to = one.focus_to; }
        if one.select.is_some() {
            self.select = one.select;
            self.select_from_change = one.select_from_change;
        }
    }
}
