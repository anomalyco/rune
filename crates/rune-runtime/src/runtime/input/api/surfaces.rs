//! Forwarders for drag and drop, help, titlebar and chrome insets, popups, file dialogs, share
//! sheets and text selection.

use std::path::PathBuf;

use super::*;
#[cfg(any(test, feature = "test-helpers"))]
use crate::file_dialog::DialogOutcome;
use crate::file_dialog::{FileDialogError, FileDialogKind, FileDialogOptions, FileHandle};
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
use crate::popup_menu::Show;
use crate::popup_menu::{PopupMenu, PopupMenuError};

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    forward_runtime! {
        // ── Drag & drop, drag-out, help, titlebar, popup, file dialog & selection ─────────────────

        // ── Drag & drop, drag-out, help, titlebar, popup, file dialog & selection ─────────────────

        core_mut pub fn drag_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>);
        core_mut pub fn drag_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations);
        core_mut pub fn drag_files_to(&mut self, at: Option<(f32, f32)>) -> bool;
        core_mut pub fn drag_files_to_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations) -> bool;
        core_mut pub fn drag_files_leave(&mut self);
        core_mut pub fn drag_file_handles(&mut self, at: Option<(f32, f32)>);
        core_mut pub fn drag_file_handles_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations);
        core_mut pub fn drag_text(&mut self, at: Option<(f32, f32)>);
        core_mut pub fn drag_text_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations);
        core_mut pub fn drop_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>);
        core_mut pub fn drop_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>);
        core_mut pub fn drop_file_handles(&mut self, handles: Vec<crate::FileHandle>, at: Option<(f32, f32)>);
        core_mut pub fn drop_file_handles_with(&mut self, handles: Vec<crate::FileHandle>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>);
        core_mut pub fn drop_text(&mut self, text: impl Into<String>, at: Option<(f32, f32)>);
        core_mut pub fn drop_text_with(&mut self, text: impl Into<String>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>);
        core_mut pub fn drag_offer(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>);
        core_mut pub fn drag_offer_with(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations);
        core_mut pub fn drop_offer(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>);
        core_mut pub fn drop_offer_with(&mut self, mimes: Vec<String>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>);
        core_mut pub fn take_drop_read_cancels(&mut self) -> Vec<crate::FileDragId>;
        core_mut pub fn take_drop_read_requests(&mut self) -> Vec<crate::DropReadRequest>;
        core_mut pub fn complete_drop_read(&mut self, read_id: u64, result: Result<Vec<u8>, crate::DropReadError>) -> bool;
        core pub fn dragging_files(&self) -> bool;
        core pub fn drop_hovered(&self) -> Option<String>;
        core pub fn drop_rejected_hovered(&self) -> Option<String>;
        core pub fn drop_feedback(&self) -> Option<&crate::DropFeedback>;
        #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
        core #[doc(hidden)] pub fn has_drop_targets(&self) -> bool;
        #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
        split #[doc(hidden)] pub fn evaluate_drop_operation(&self) -> Option<crate::DragOperation>;
        #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
        core_mut #[doc(hidden)] pub fn finish_drag_out(&mut self, path: String, outcome: crate::DragOutcome);
        /// Whether an in-app typed payload drag session is currently active in this process.
        core pub fn is_app_dragging(&self) -> bool;
        /// Snapshot of the active in-app typed payload drag session, if any.
        core pub fn active_app_drag(&self) -> Option<crate::ActiveAppDragInfo>;
        /// Key (or path when unkeyed) of the currently hovered in-app drop target in this window.
        core pub fn app_drag_hovered(&self) -> Option<String>;
        /// Logical rect `[x, y, w, h]` of the in-app drag preview drawn on the last frame, if any.
        core pub fn app_drag_preview_rect(&self) -> Option<[f32; 4]>;
        #[cfg(any(test, feature = "test-helpers"))]
        split #[doc(hidden)] pub fn peek_app_drag_out_item(&self) -> Option<crate::DragItem>;
        core_mut #[doc(hidden)] pub fn take_drag_out(&mut self) -> Option<crate::drag_out::DragOutStart>;
        core #[doc(hidden)] pub fn drag_end_sink(&self) -> crate::drag_out::DragEnds;
        core #[doc(hidden)] pub fn drag_action_sink(&self) -> crate::drag_out::DragActions;
        core_mut #[doc(hidden)] pub fn take_drag_image_request(&mut self) -> Option<(crate::DragImage, [f32; 4])>;
        core #[doc(hidden)] pub fn drag_ends_pending(&self) -> bool;
        core_mut #[doc(hidden)] pub fn set_os_drag(&mut self, supported: bool);
        /// Whether built-in text drag-and-drop is enabled for `text_input` fields in this runtime
        /// (default `true`; set via `App::text_drag_and_drop` or `WindowOptions::text_drag_and_drop`).
        core pub fn text_drag_and_drop(&self) -> bool;
        /// Enables or disables built-in text drag-and-drop for `text_input` fields in this runtime.
        core_mut pub fn set_text_drag_and_drop(&mut self, on: bool);
        #[cfg(target_os = "macos")]
        core_mut #[doc(hidden)] pub fn set_native_help(&mut self, on: bool);
        core pub fn help_regions(&self) -> &[([f32; 4], String)];
        core pub fn help_tooltip(&self) -> Option<(&str, [f32; 4])>;
        core_mut pub fn set_native_titlebar_band(&mut self, points: f32);
        core_mut pub fn take_titlebar_action(&mut self) -> Option<TitlebarAction>;
        /// A window resize edge requested by the press just delivered on an
        /// [`El::window_resize`](crate::El::window_resize) region. The shell must act on it
        /// before returning from that press event.
        ///
        /// ```no_run
        /// # fn handle(rt: &mut rune::Runtime<()>, window: &rune_window::window::Window) {
        /// if let Some(edge) = rt.take_resize_action() {
        ///     let _ = window.drag_resize_window(edge.into());
        /// }
        /// # }
        /// ```
        core_mut pub fn take_resize_action(&mut self) -> Option<crate::ResizeEdge>;
        core_mut pub fn set_chrome_insets(&mut self, insets: crate::ChromeInsets);
        core pub fn chrome_insets(&self) -> crate::ChromeInsets;
        /// Sets the revealed macOS full-screen menu bar and titlebar height in window points reported
        /// by [`Cx::full_screen_top_inset`](crate::Cx::full_screen_top_inset) and
        /// `Cx::chrome_insets().top`. Negative and non-finite values clamp to `0.0`. A change
        /// re-runs the view and its memos.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// fn view(_: &(), cx: &mut Cx<()>) -> El {
        ///     el().pt(cx.full_screen_top_inset())
        /// }
        /// let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
        /// rt.set_full_screen(true);
        /// rt.set_full_screen_top_inset(52.0);
        /// rt.frame(0.0);
        /// ```
        core_mut pub fn set_full_screen_top_inset(&mut self, points: f32);
        /// Returns the full-screen top inset in window points last set via
        /// [`Self::set_full_screen_top_inset`] or [`Self::set_chrome_insets`].
        core pub fn full_screen_top_inset(&self) -> f32;
        /// Sets the safe-area insets `[top, right, bottom, left]` in logical points reported by
        /// [`Cx::safe_area`](crate::Cx::safe_area) and added to [`El::on_edge_drag`](crate::El::on_edge_drag)
        /// bands (for example, forwarding `UIView.safeAreaInsets` from an embedded iOS `LayerHost`
        /// or `WindowInsets` on Android). Negative and non-finite values clamp to `0.0`.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// # fn view(_: &[f32; 4], cx: &mut Cx<[f32; 4]>) -> El { let _ = cx.safe_area(); el() }
        /// let mut rt = Runtime::new([0.0; 4], view, (390.0, 844.0), Env::new(true, 1.0));
        /// rt.set_safe_area([47.0, 0.0, 34.0, 0.0]);
        /// rt.frame(0.0);
        /// ```
        core_mut pub fn set_safe_area(&mut self, insets: [f32; 4]);
        /// Safe-area insets in logical points, in `[top, right, bottom, left]` order, matching
        /// [`Cx::safe_area`](crate::Cx::safe_area): the host override from
        /// [`Self::set_safe_area`], else browser insets on the web, else `[0.0; 4]`.
        core pub fn safe_area(&self) -> [f32; 4];
        /// Sets the bottom overlap of an on-screen software keyboard in logical points reported by
        /// [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) (for example, Android
        /// `WindowInsets.Type.ime()` under `adjustNothing` or iOS `keyboardLayoutGuide`).
        ///
        /// Kept separate from [`Self::set_safe_area`] so hardware edge-drag bands
        /// ([`El::on_edge_drag`](crate::El::on_edge_drag)) do not expand by the keyboard height.
        /// When positive, automatic caret reveal scrolls focused fields into the visible band above
        /// the keyboard. Negative and non-finite values clamp to `0.0`.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// # fn view(_: &f32, cx: &mut Cx<f32>) -> El { let _ = cx.keyboard_inset(); el() }
        /// let mut rt = Runtime::new(0.0, view, (390.0, 844.0), Env::new(true, 1.0));
        /// rt.set_keyboard_inset(312.0);
        /// rt.frame(0.0);
        /// ```
        core_mut pub fn set_keyboard_inset(&mut self, points: f32);
        /// Current software-keyboard bottom overlap in logical points (`Cx::keyboard_inset`).
        core pub fn keyboard_inset(&self) -> f32;
        /// Settled target of [`Self::keyboard_inset`] while a keyboard animation is in flight.
        core pub fn keyboard_inset_target(&self) -> f32;
        /// Animates [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) smoothly from its current
        /// height to `target` over `duration_secs` along `curve`, snapping immediately when
        /// `duration_secs <= 0.0` or Reduce Motion is active.
        core_mut pub fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: crate::KeyboardCurve);
        /// Consumes and returns whether a scroll viewport's
        /// [`KeyboardDismissMode::OnDrag`](crate::KeyboardDismissMode::OnDrag) or
        /// [`KeyboardDismissMode::Interactive`](crate::KeyboardDismissMode::Interactive) gesture
        /// requested soft-keyboard dismissal.
        core_mut pub fn take_keyboard_dismiss_request(&mut self) -> bool;
        /// Whether a scroll viewport gesture has requested soft-keyboard dismissal and the host
        /// has not yet consumed the request.
        core pub fn keyboard_dismiss_requested(&self) -> bool;
        /// Whether a [`KeyboardDismissMode::Interactive`](crate::KeyboardDismissMode::Interactive)
        /// drag has crossed into the keyboard band and is actively tracking the finger.
        core pub fn keyboard_interactive_dismiss_active(&self) -> bool;
        /// Returns the foldable display features currently reported by
        /// [`Cx::display_features`](crate::Cx::display_features).
        core pub fn display_features(&self) -> &[crate::DisplayFeature];
        /// Sets the foldable display features reported by
        /// [`Cx::display_features`](crate::Cx::display_features) in logical window points. Negative
        /// and non-finite coordinates clamp to `0.0`. Unchanged slices are a no-op; a change re-runs
        /// the view and its memos.
        core_mut pub fn set_display_features(&mut self, features: impl IntoIterator<Item = crate::DisplayFeature>);
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn set_caption(&mut self, caption: Option<crate::titlebar::Caption>);
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn set_server_resize_edges(&mut self, edges: Option<crate::titlebar::linux::Sides>);
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn set_window_menu_trigger(&mut self, trigger: WindowMenuTrigger);
        core_mut #[doc(hidden)] pub fn headless_chrome(&mut self, chrome: crate::app::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool) -> crate::app::Chrome;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut #[doc(hidden)] pub fn take_toggle_maximized(&mut self) -> bool;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut #[doc(hidden)] pub fn take_full_screen_request(&mut self) -> Option<crate::el::FullScreenRequest>;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut #[doc(hidden)] pub fn take_window_menu(&mut self) -> Option<WindowMenu>;
        core #[doc(hidden)] pub fn titlebar_set(&self) -> crate::titlebar::TitlebarSet;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut #[doc(hidden)] pub fn take_titlebar_changed(&mut self) -> bool;
        core pub fn popup_menu(&self) -> Option<&PopupMenu>;
    }

    /// Hit-tests a live `El::drag_out` element at logical window point `(x, y)` and initiates an
    /// OS drag session for iOS `UIDragInteractionDelegate`.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[inline(always)]
    #[doc(hidden)] pub fn begin_drag_out_at_window(
        &mut self,
        x: f32,
        y: f32,
    ) -> Option<crate::drag_out::DragOutStart> {
        self.with_scoped_driver(|core, app| {
            let (vx, vy) = core.map_window_point(app, x, y)?;
            core.begin_drag_out_at(app, vx, vy)
        })
    }

    #[inline(always)]
    pub fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), PopupMenuError> {
        let out = self.with_scoped_driver(|core, app| core.resolve_popup(app, picked));
        self.drain_headless_shared_windows();
        out
    }
    forward_runtime! {
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        core_mut #[doc(hidden)] pub fn take_popup(&mut self) -> Option<Option<Show>>;
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        core #[doc(hidden)] pub fn popup_waits_for_layout(&self) -> bool;
        driver #[doc(hidden)] pub fn cancel_popups(&mut self);
        driver #[doc(hidden)] pub fn open_popup_headless(&mut self);
        /// The file dialog showing, or about to show, from [`Tx::open_file`], [`Tx::open_files`],
        /// [`Tx::save_file`], [`Tx::open_folder`] or [`Tx::open_folders`].
        core pub fn file_dialog(&self) -> Option<(FileDialogKind, &FileDialogOptions)>;
        /// True when the pending file dialog allows selecting multiple files or folders
        /// ([`Tx::open_files`], [`Tx::open_folders`]).
        ///
        /// ```no_run
        /// # fn check(rt: &rune::Runtime<()>) {
        /// assert!(rt.file_dialog_multiple());
        /// # }
        /// ```
        core pub fn file_dialog_multiple(&self) -> bool;
        /// True when the pending file dialog accepts platform-neutral [`FileHandle`]s
        /// ([`Tx::pick_file`], [`Tx::pick_files`], [`Tx::pick_save_file`]).
        core pub fn file_dialog_handles(&self) -> bool;
        core_mut pub fn resolve_file_dialog(&mut self, path: Option<PathBuf>) -> Result<(), FileDialogError>;
        /// Answers the pending file dialog with a [`crate::SaveFileChoice`] (path plus optional
        /// zero-based index into [`FileDialogOptions::filters`]), or cancels with `None`. Out-of-range
        /// filter indices are normalized to `None`.
        core_mut pub fn resolve_save_file_dialog(&mut self, choice: Option<crate::SaveFileChoice>) -> Result<(), FileDialogError>;
        /// Answers the pending file dialog with a [`crate::FileDialogChoice`] (chosen path(s),
        /// optional Save filter index, and checked checkbox IDs), or cancels with `None`.
        core_mut pub fn resolve_file_dialog_choice(&mut self, choice: Option<crate::FileDialogChoice>) -> Result<(), FileDialogError>;
        /// Answers the open file dialog as if the user chose `paths`, or cancelled with `None`.
        /// For a single-file dialog, the first path (if any) is delivered. Its callback runs on
        /// the next frame. For tests and headless drivers; native dialogs answer themselves.
        ///
        /// ```no_run
        /// # fn answer(rt: &mut rune::Runtime<()>) {
        /// rt.resolve_file_dialog_files(Some(vec!["/a.csv".into(), "/b.csv".into()])).unwrap();
        /// rt.frame(1.0 / 60.0);
        /// # }
        /// ```
        core_mut pub fn resolve_file_dialog_files(&mut self, paths: Option<Vec<PathBuf>>) -> Result<(), FileDialogError>;
        /// Answers the pending file dialog with a single [`FileHandle`], or cancels with `None`.
        core_mut pub fn resolve_file_dialog_handle(&mut self, handle: Option<FileHandle>) -> Result<(), FileDialogError>;
        /// Answers the pending file dialog with one or more [`FileHandle`]s, or cancels with `None`.
        core_mut pub fn resolve_file_dialog_handles(&mut self, handles: Option<Vec<FileHandle>>) -> Result<(), FileDialogError>;
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn take_file_dialog(&mut self) -> Option<(u64, FileDialogKind, bool, FileDialogOptions)>;
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn answer_file_dialog(&mut self, id: u64, result: DialogOutcome);
        core_mut #[doc(hidden)] pub fn refuse_file_dialog(&mut self, why: &str);
    }

    /// Refuses native dialogs queued by an offscreen gesture. A dialog already shown by the
    /// normal host keeps its owner. Returns whether a dialog, deferred link, or system window
    /// menu was refused.
    pub fn refuse_offscreen_dialogs(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let _guard = crate::compose::suppress_offscreen_dialogs();
        self.with_scoped_driver(|core, app| core.refuse_offscreen_requests(app, true))
    }
    forward_runtime! {
        driver #[doc(hidden)] pub fn cancel_file_dialogs(&mut self);
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn file_dialog_json(&self) -> Option<rune_json::Value>;
        /// Answers the pending system share sheet request in headless runs and tests.
        core_mut pub fn resolve_share(&mut self, result: crate::ShareResult) -> Result<(), crate::ShareError>;
        driver #[doc(hidden)] pub fn cancel_shares(&mut self);
        /// The pending in-app authentication session from [`Tx::open_auth`], if one is open.
        core pub fn auth_session(&self) -> Option<&rune_el::auth_session::AuthSessionOptions>;
        /// Answers the pending in-app authentication session in headless runs and tests.
        core_mut pub fn resolve_auth_session(&mut self, result: rune_el::auth_session::AuthResult) -> Result<(), String>;
        driver #[doc(hidden)] pub fn cancel_auth_sessions(&mut self);
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn share_json(&self) -> Option<rune_json::Value>;
        core pub fn text_selection(&self) -> Option<(&str, std::ops::Range<usize>)>;
        split pub fn selected_text(&self) -> Option<String>;
        split pub fn selection(&self) -> Option<TextSelection>;
        /// Logical endpoints of the active selection when both ends lie inside the same virtual list
        /// (`El::virtual_rows` or `El::virtualize`), without building intermediate offscreen rows or
        /// materializing the full selected string.
        core pub fn virtual_document_selection(&self) -> Option<VirtualDocumentCopyRange>;
        #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
        split #[doc(hidden)] pub fn copy_text(&self) -> Option<String>;
        #[cfg(any(test, feature = "test-helpers"))]
        split #[doc(hidden)] pub fn copy_content(&self) -> Option<(String, Option<String>)>;
        #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
        driver #[doc(hidden)] pub fn can_perform_edit_action(&mut self, action: super::super::super::field_menu::EditAction) -> bool;
        #[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
        driver #[doc(hidden)] pub fn perform_edit_action(&mut self, action: super::field_menu::EditAction) -> bool;
    }
}
