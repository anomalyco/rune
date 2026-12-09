//! What a commit asks of the window besides its pixels: the content height a window that
//! fits its content asks for (`App::fit_content_height`), and the title (`Tx::set_title`).
use super::*;

/// Window/host boundary state owned by [`RuntimeCore`]: system settings, zoom, titlebar, window
/// frame/title/fit/minimize requests, popups, file dialogs, open-URL requests, accessibility and
/// web page bands.
pub(crate) struct HostState {
    /// The view's UI zoom and the window it applies to (`Cx::zoom`).
    pub(in crate::runtime) zoom: zoom::Zoom,
    pub(in crate::runtime) titlebar: titlebar::Titlebar,
    pub(in crate::runtime) titlebar_inset: f32,
    pub(in crate::runtime) maximized: bool,
    pub(in crate::runtime) full_screen: bool,
    /// Confirmed OS-active whole-window backdrop reported by [`Cx::window_backdrop`].
    pub(in crate::runtime) window_backdrop: crate::WindowBackdrop,
    /// Bitmask of non-`None` `WindowBackdrop` variants currently supported by the active host
    /// surface and OS/compositor, reported by [`Cx::window_backdrop_supported`].
    pub(in crate::runtime) window_backdrop_supported: u8,
    /// Active renderer backing this window or overlay, reported by [`Cx::renderer_kind`].
    pub(in crate::runtime) renderer_kind: crate::RendererKind,
    /// When `true` on a transparent window, `clear_color()` clears to an opaque theme-matched
    /// fallback so a requested backdrop that could not activate never opens a transparent hole.
    pub(in crate::runtime) backdrop_opaque_fallback: bool,
    pub(in crate::runtime) system_reduced_motion: bool,
    /// Platform caret blink timing (on/off seconds), or `None` when OS disables blinking.
    pub(in crate::runtime) system_caret_blink: Option<crate::platform::caret_blink::CaretBlinkTiming>,
    pub(in crate::runtime) system_accent: crate::SystemAccent,
    /// What [`Cx::system_contrast`] reports.
    pub(in crate::runtime) system_contrast: Option<crate::SystemContrast>,
    /// What [`Cx::system_increased_contrast`] reports.
    pub(in crate::runtime) system_increased_contrast: bool,
    /// What [`Cx::system_text_scale`] reports (`1.0` by default).
    pub(in crate::runtime) system_text_scale: f32,
    /// What [`Cx::system_reduced_transparency`] reports.
    pub(in crate::runtime) system_reduced_transparency: bool,
    pub(in crate::runtime) scroll_bars: system_settings::ScrollBarHost,
    pub(in crate::runtime) companion: rest::CompanionStore,
    /// Preferred languages set via `Runtime::set_languages`, browser `languagechange`, or Windows `WM_SETTINGCHANGE` (`None`: lazy OS query).
    pub(in crate::runtime) system_languages: Option<Rc<[String]>>,
    /// True when `Runtime::set_languages` explicitly overrode OS language detection.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub(in crate::runtime) system_languages_override: bool,
    /// Incremented whenever `system_languages` changes, so memos rebuild without querying the OS.
    pub(in crate::runtime) languages_gen: u64,
    #[cfg(target_os = "windows")]
    pub(in crate::runtime) languages_setting_gen: u64,
    pub(crate) native_overlay: bool,
    /// True on non-activating overlays (`KeyPolicy::None`) that intentionally never take OS
    /// keyboard focus: a shown overlay with a focused field (or caret-browsing text) still shows
    /// and blinks its caret even while `window_focused` stays `None` or `Some(false)`.
    pub(crate) nonactivating_overlay: bool,
    /// The window or overlay surface's frame counts, published by its host.
    pub(crate) surface_stats: Option<std::sync::Arc<std::sync::Mutex<crate::SurfaceStats>>>,
    /// `App::dev_stats`.
    pub(crate) app_stats: Option<fn() -> String>,
    /// Validated HTML attribute name for `El::test_id` (`App::test_id_attribute`; `None` means `"data-testid"`).
    pub(crate) test_id_attribute: Option<String>,
    /// Opt-in web automation mode (`App::web_automation` / `globalThis.RUNE_AUTOMATION`).
    pub(crate) web_automation: bool,
    /// The window's content top-left in global screen points, as its host last saw it.
    window_origin: (f32, f32),
    /// The window's content top-left in desktop pixels, as its host last saw it (`Drag::screen_point`).
    pub(in crate::runtime) window_pixels: Option<(i32, i32)>,
    pub(in crate::runtime) window_focused: Option<bool>,
    /// Per-window focus/press state for classifying [`Tx::press_activation`].
    pub(in crate::runtime) press_activation: crate::input::press_activation::WindowFocusActivation,
    /// The host's window frame isn't moving or about to: set by the host before each frame.
    pub(crate) window_resting: bool,
    /// A frame change for the window (`Tx::resize_window`), with its spring resolved.
    pub(crate) window_frame: Option<crate::window::frame::FrameRequest>,
    /// A whole-window opacity change (`Tx::set_window_opacity` / `WindowHandle::set_opacity`).
    pub(crate) window_opacity: Option<crate::window::opacity::OpacityRequest>,
    /// Key of the window hosting this runtime (`Cx::window_key`, `Tx::window_key`).
    pub(in crate::runtime) window_key: Option<Rc<str>>,
    /// The window's title (`Tx::set_title`), from `AppSpec`'s.
    pub(crate) window_title: Title,
    /// Per-window native color scheme requested via `Tx::set_color_scheme`, taken by the host.
    pub(crate) window_color_scheme: Option<crate::ColorScheme>,
    /// Active per-window color scheme (`App::color_scheme`, `WindowSpec::color_scheme`,
    /// `Tx::set_color_scheme`, `WindowHandle::set_color_scheme`), defaulting to `System`.
    pub(crate) color_scheme: crate::ColorScheme,
    /// Optional CLI `--theme light|dark` override set by the host; takes precedence over
    /// `color_scheme` and the app-wide scheme when resolving menu and tooltip polarity.
    pub(crate) theme_override: Option<crate::ColorScheme>,
    /// Per-window system backdrop requested via `Tx::set_window_backdrop`, taken by the host.
    pub(crate) window_backdrop_request: Option<crate::WindowBackdrop>,
    /// Per-window surface transparency requested via `Tx::set_window_transparent`, taken by the host.
    pub(crate) window_transparent_request: Option<bool>,
    /// Per-window resize anchor requested via `Tx::set_resize_anchor`, taken by the host.
    pub(crate) window_resize_anchor: Option<crate::ResizeAnchor>,
    /// Active resize anchor of the window (seeded from `App::resize_anchor` and updated on
    /// `Tx::set_resize_anchor` or `WindowHandle::set_resize_anchor`).
    pub(crate) resize_anchor: crate::ResizeAnchor,
    /// Resize anchor last committed into `Scene` by `RuntimeCore::apply`.
    pub(in crate::runtime) committed_resize_anchor: crate::ResizeAnchor,
    /// Per-window content size limits requested via `Tx::set_window_size_limits`, taken by the host.
    pub(crate) window_size_limits: Option<crate::window::spec::WindowSizeLimits>,
    /// Per-window content aspect ratio requested via `Tx::set_window_aspect_ratio`, taken by the host.
    pub(crate) window_aspect_ratio: Option<Option<(f32, f32)>>,
    /// Active keep-awake request for this window (`App::keep_awake`, `Tx::set_keep_awake`,
    /// `WindowHandle::set_keep_awake`), reported by [`Cx::keep_awake`].
    pub(crate) keep_awake: bool,
    /// Per-window keep-awake update requested via `Tx::set_keep_awake`, taken by the host.
    pub(crate) window_keep_awake: Option<bool>,
    /// Whether an `on_frame_landed` hook is installed (gates zero-cost queueing).
    pub(crate) has_on_frame_landed: bool,

    /// macOS document path (`MacWindowOptions::represented_file`, `Tx::set_represented_file`).
    pub(crate) represented_file: Latched<Option<std::path::PathBuf>>,
    /// macOS document edited dot (`MacWindowOptions::document_edited`, `Tx::set_document_edited`).
    pub(crate) document_edited: Latched<bool>,
    /// How the root fits its content (`App::fit_content_height` sets `ContentSizing::FitHeight`;
    /// `OverlaySpec::sizing` / `fit_content_height` sets any `ContentSizing` mode).
    pub(crate) content_sizing: crate::ContentSizing,
    /// Optional root `(min_size, max_size)` bounds in window points for content-sized overlays.
    pub(crate) content_limits: crate::overlay::sizing::SizeLimits,
    /// The height a window that fits its content last asked for, and the frame its move
    /// starts with. The host takes the hold as it starts the move.
    pub(crate) fit: FitWindow,
    /// The content's `(width, height)` a content-sized native overlay asked for, apart from
    /// `window_frame` (`Tx::resize_window`, which overlays ignore). Its host takes it.
    pub(crate) overlay_fit: Option<(f32, f32)>,
    /// A user-initiated close request (`Tx::request_user_close`) waiting for the host's
    /// `close_requested` gate.
    pub(crate) user_close_request: bool,
    /// `Tx::request_urgent_frame` waiting for the host to arm one-shot macOS display-link
    /// admission on the next drawn frame.
    pub(crate) urgent_frame: bool,
    /// `Tx::hold_frame` waiting for a native host to defer its next redraw while idle.
    pub(crate) hold_frame: Option<std::time::Duration>,
    /// A handler or `update` asked to minimize the window (`Tx::minimize`); the shell takes it,
    /// after a show the same turn asked for (`window::Minimize`).
    pub(crate) minimize: crate::window::Minimize,
    /// Links handlers asked to open that this runtime left unopened (`Runtime::take_url_requests`).
    url_requests: Vec<String>,
    /// Local paths handlers asked to open or reveal that this runtime left unopened (`Runtime::take_path_requests`).
    path_requests: Vec<crate::open_path::PathRequest>,
    /// Schemes `AppHandle::register_url_scheme` asked to claim that this runtime left alone (`Runtime::take_url_scheme_requests`).
    url_scheme_requests: Vec<String>,
    /// True when attached to a live window, overlay or web canvas, not a headless or scripted run.
    pub(crate) open_urls_natively: bool,
    /// True on a live Wayland window host that defers external link opens so it can attach an
    /// `xdg_activation_v1` token non-blockingly before spawning `xdg-open`.
    pub(crate) defer_open_urls: bool,
    /// External links queued for the Wayland window host to launch once `defer_open_urls` is set.
    pending_open_urls: Vec<crate::open_url::Link>,
    /// True when at least one external link was refused during an offscreen turn.
    offscreen_urls_refused: bool,
    /// `Tx::open_url_then` callbacks refused during an offscreen turn, drained inside the same turn.
    offscreen_url_refusals: Vec<crate::open_url::OpenedFn>,
    /// File dialog ids refused during an offscreen turn (including concurrent or while-busy asks).
    offscreen_file_dialog_refusals: Vec<u64>,
    /// Pop-up menus asked for (`Tx::popup_menu`) and not yet answered, oldest first.
    pub(in crate::runtime) popups: popup_dispatch::Popups,
    /// Opt-in (`App::in_window_popup_menus`) routing pop-up and field menus to `on_popup_menu` / `on_field_menu` on macOS and Windows too.
    pub(in crate::runtime) in_window_popup_menus: bool,
    /// Lifecycle state of the in-window fallback pop-up menu delivered to `App::on_popup_menu`.
    pub(in crate::runtime) popup_fallback: popup_fallback::PopupFallbackState,
    /// Monotonic token tagging each opened fallback pop-up menu.
    pub(in crate::runtime) popup_fallback_seq: u64,
    /// Live flag mirroring `popup_fallback.is_open()` for `Cx::popup_menu_fallback_open`.
    pub(in crate::runtime) popup_fallback_open: Rc<std::cell::Cell<bool>>,
    /// Hosting display EDR headroom (`Cx::edr_headroom`, `Frame::edr_headroom`, `Runtime::edr_headroom`).
    pub(crate) edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::edr_headroom`.
    pub(crate) edr_headroom_read: bool,
    /// Shared `PopupMenuRequest::is_open` flag for the currently open fallback pop-up menu.
    pub(in crate::runtime) popup_fallback_request_open: Option<Rc<std::cell::Cell<bool>>>,
    /// Test-only seam forcing `App::on_popup_menu` even where `popup_menu_supported()` is true.
    #[cfg(test)]
    pub(crate) force_popup_menu_fallback: bool,
    /// Pending text-field menu delivered to `App::on_field_menu`, awaiting `Tx::resolve_field_menu`.
    pub(in crate::runtime) field_menu_fallback: Option<Box<crate::runtime::field_menu::PendingFieldMenu>>,
    /// Monotonic token tagging each opened fallback field menu so a deferred pick never matches a newer menu.
    pub(in crate::runtime) field_menu_seq: u64,
    /// `Tx::resolve_field_menu(Some(id))` deferred until after the frame's commit unmounts a closing modal.
    pub(in crate::runtime) deferred_field_menu_pick: Option<(u64, String)>,
    /// Test-only seam forcing `App::on_field_menu` even where `popup_menu_supported()` is true.
    #[cfg(test)]
    pub(crate) force_field_menu_fallback: bool,
    /// True when the embedding host presents text-selection menus natively (e.g. Android's
    /// floating `ActionMode`): text menus (a field's, selected text's Copy) stay in `popups` for
    /// `take_text_menu`, `App::on_field_menu` yields to the native toolbar, and long presses
    /// select the word under the finger.
    pub(crate) text_menus: bool,
    /// True when the embedding host presents file dialogs itself rather than refusing them.
    #[cfg_attr(not(any(test, target_vendor = "apple", target_os = "android")), allow(dead_code))]
    pub(crate) file_dialogs: bool,
    /// The file dialog asked for (`Tx::open_file`, `Tx::pick_file`, `Tx::save_file`) and not yet answered.
    pub(in crate::runtime) file_dialog: crate::file_dialog::DialogState,
    /// File dialog callbacks, by id, until their answer runs.
    pub(in crate::runtime) file_dialog_answers: Vec<(u64, crate::file_dialog::AnswerFn)>,
    pub(in crate::runtime) next_file_dialog: u64,
    /// True when the embedding host presents share sheets itself rather than refusing them.
    #[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
    pub(crate) share_sheets: bool,
    /// The system share sheet asked for (`Tx::share`) and not yet answered.
    pub(crate) sharing: crate::share::Sharing,
    /// True when the embedding host presents user-presence prompts itself rather than refusing them.
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) user_presence_host: bool,
    /// The user-presence request (`Tx::request_user_presence`) and id-fenced callbacks.
    pub(in crate::runtime) user_presence: crate::user_presence::Presence,
    /// Pending frame capture requests and callbacks (`Tx::capture_frame`).
    pub(crate) frame_captures: crate::frame::capture::CaptureQueue,
    pub(crate) after_presented: crate::frame::after_presented::AfterPresentedQueue,
    /// `Tx::capture_subtree` pending requests and callbacks.
    pub(crate) subtree_captures: crate::runtime::subtree_capture::SubtreeCaptures,
    /// `Tx::announce`'s last words, for the accessibility tree's live region.
    pub(crate) announcement: crate::a11y::Announcement,
    /// `Tx::haptic` requests waiting for `Runtime::take_haptics`.
    pub(crate) haptics: crate::haptics::Haptics,
    /// The accessibility tree, while an assistive client listens (`a11y/tree.rs`).
    pub(in crate::runtime) a11y: Option<Box<crate::a11y::tree::A11yTree>>,
    /// Monotonic counter feeding `SemanticRevision` across deactivate/reactivate cycles.
    pub(in crate::runtime) a11y_revision: u64,
    /// The band of a taller document the window draws (`App::web_document`).
    pub(in crate::runtime) page: Option<web_page::Page>,
    pub(in crate::runtime) wm_state: crate::WindowManagerState,
    /// Whether the last committed view read `Cx::decoration_mode`, `Cx::tiled_edges`, or `Cx::window_actions`.
    pub(in crate::runtime) wm_state_read: bool,
    /// Per-window native primary pointer mode (`Cx::touch_controls`, `Cx::hover_none`).
    pub(in crate::runtime) primary_pointer: cx::PrimaryPointer,
    /// Whether the last committed view read `Cx::touch_controls` or `Cx::hover_none`.
    pub(in crate::runtime) primary_pointer_read: bool,
    /// Last sampled OS tablet/slate-mode posture, so focus changes on hybrid touchscreen laptops
    /// preserve live touch vs. mouse mode unless the system posture itself transitioned.
    #[cfg(target_os = "windows")]
    pub(in crate::runtime) system_tablet_mode: Option<bool>,
    #[cfg(target_os = "windows")]
    pub(in crate::runtime) tablet_setting_gen: u64,
    /// Host-supplied safe-area insets `[top, right, bottom, left]` in logical points
    /// (`Runtime::set_safe_area`); `None` falls back to browser insets on wasm32 or `[0.0; 4]`.
    pub(in crate::runtime) safe_area: Option<[f32; 4]>,
    /// Bottom overlap of an on-screen software keyboard in logical points
    /// (`Runtime::set_keyboard_inset`), kept separate from `safe_area` so edge-drag bands stay
    /// bound to hardware bars and cutouts.
    pub(in crate::runtime) keyboard_inset: f32,
    /// Host-supplied foldable display features (`Runtime::set_display_features`); `None` falls
    /// back to `RUNE_DISPLAY_FEATURES` on desktop native targets or `&[]` elsewhere.
    pub(in crate::runtime) display_features: Option<Rc<[crate::DisplayFeature]>>,
    /// Visible vertical band `(top, bottom)` of the host's visual viewport in window points when
    /// smaller than the layout viewport (e.g. an on-screen keyboard under `resizes-visual`), or
    /// `None` when the full layout viewport is visible.
    pub(in crate::runtime) visual_viewport_y: Option<(f32, f32)>,
    /// Host overrides for `Cx::visible_viewport`, `Cx::unoccluded_viewport_size`, and
    /// `Cx::keyboard_resizes_viewport`, in logical window points.
    pub(in crate::runtime) viewport_state: cx::viewport::HostViewportState,
    /// Shared secondary windows queued via [`Tx::open_shared_window`] waiting for the host to
    /// promote state and launch them.
    pub(crate) pending_shared_windows: Vec<crate::el::SharedWindowRequest>,
    /// Latest cross-window activation request queued via [`Tx::focus_window`] with its monotonic
    /// call order so requests across windows resolve last-call-wins.
    pub(crate) pending_focus_window: Option<(std::num::NonZeroU64, String)>,
}

impl HostState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new(viewport: (f32, f32), env: &Env) -> Self {
        let scroll_bars = system_settings::ScrollBarHost::default();
        let companion = rest::CompanionStore::new(scroll_bars.runtime_id);
        Self {
            zoom: zoom::Zoom { k: 1.0, window: viewport, window_scale: env.scale },
            titlebar: Default::default(),
            titlebar_inset: 0.0,
            maximized: false,
            full_screen: false,
            window_backdrop: crate::WindowBackdrop::None,
            window_backdrop_supported: 0,
            renderer_kind: crate::RendererKind::Gpu,
            backdrop_opaque_fallback: false,
            system_reduced_motion: false,
            system_caret_blink: Some(crate::platform::caret_blink::CaretBlinkTiming::DEFAULT),
            system_accent: crate::SystemAccent::DEFAULT,
            system_contrast: None,
            system_increased_contrast: false,
            system_text_scale: crate::platform::text_scale::DEFAULT,
            system_reduced_transparency: false,
            scroll_bars,
            companion,
            system_languages: None,
            system_languages_override: false,
            languages_gen: 0,
            #[cfg(target_os = "windows")]
            languages_setting_gen: 0,
            native_overlay: false,
            nonactivating_overlay: false,
            surface_stats: None,
            app_stats: None,
            test_id_attribute: None,
            web_automation: false,
            window_origin: (0.0, 0.0),
            window_pixels: None,
            window_focused: None,
            press_activation: crate::input::press_activation::WindowFocusActivation::Unfocused,
            window_resting: false,
            window_frame: None,
            window_opacity: None,
            window_key: None,
            window_title: Default::default(),
            window_color_scheme: None,
            color_scheme: crate::ColorScheme::System,
            theme_override: None,
            window_backdrop_request: None,
            window_transparent_request: None,
            window_resize_anchor: None,
            resize_anchor: crate::ResizeAnchor::TopLeft,
            committed_resize_anchor: crate::ResizeAnchor::TopLeft,
            window_size_limits: None,
            window_aspect_ratio: None,
            keep_awake: false,
            window_keep_awake: None,
            has_on_frame_landed: false,

            represented_file: Default::default(),
            document_edited: Default::default(),
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
            fit: Default::default(),
            overlay_fit: None,
            user_close_request: false,
            urgent_frame: false,
            hold_frame: None,
            minimize: Default::default(),
            url_requests: Vec::new(),
            path_requests: Vec::new(),
            url_scheme_requests: Vec::new(),
            open_urls_natively: false,
            defer_open_urls: false,
            pending_open_urls: Vec::new(),
            offscreen_urls_refused: false,
            offscreen_url_refusals: Vec::new(),
            offscreen_file_dialog_refusals: Vec::new(),
            popups: Default::default(),
            in_window_popup_menus: false,
            popup_fallback: Default::default(),
            popup_fallback_seq: 0,
            popup_fallback_open: Rc::new(std::cell::Cell::new(false)),
            edr_headroom: Rc::new(std::cell::Cell::new(crate::EdrHeadroom::SDR)),
            edr_headroom_read: false,
            popup_fallback_request_open: None,
            #[cfg(test)]
            force_popup_menu_fallback: false,
            field_menu_fallback: None,
            field_menu_seq: 0,
            deferred_field_menu_pick: None,
            #[cfg(test)]
            force_field_menu_fallback: false,
            text_menus: false,
            file_dialogs: false,
            file_dialog: Default::default(),
            file_dialog_answers: Vec::new(),
            next_file_dialog: 0,
            share_sheets: false,
            sharing: Default::default(),
            user_presence_host: false,
            user_presence: Default::default(),
            frame_captures: Default::default(),
            after_presented: Default::default(),
            subtree_captures: Default::default(),
            announcement: Default::default(),
            haptics: Default::default(),
            a11y: None,
            a11y_revision: 0,
            page: None,
            wm_state: crate::WindowManagerState::default(),
            wm_state_read: false,
            primary_pointer: cx::PrimaryPointer::Hover,
            primary_pointer_read: false,
            #[cfg(target_os = "windows")]
            system_tablet_mode: None,
            #[cfg(target_os = "windows")]
            tablet_setting_gen: 0,
            safe_area: None,
            keyboard_inset: 0.0,
            display_features: None,
            visual_viewport_y: None,
            viewport_state: cx::viewport::HostViewportState::default(),
            pending_shared_windows: Vec::new(),
            pending_focus_window: None,
        }
    }

    /// Records a `Tx::focus_window` request when its monotonic `order` is at least as recent as
    /// any currently latched request.
    pub(crate) fn queue_focus_window(&mut self, order: std::num::NonZeroU64, key: String) {
        if self.pending_focus_window.as_ref().is_none_or(|(prev, _)| order >= *prev) {
            self.pending_focus_window = Some((order, key));
        }
    }

    #[inline]
    pub(crate) fn window_origin(&self) -> (f32, f32) {
        self.window_origin
    }

    /// Updates the cached global screen origin; returns true when it changed.
    #[inline]
    pub(super) fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        if !origin.0.is_finite() || !origin.1.is_finite() || self.window_origin == origin { return false; }
        self.window_origin = origin;
        true
    }

    /// Takes the links handlers asked to open that this runtime didn't open: all of them in a
    /// headless run or test, none in a window. Each was already checked.
    #[inline]
    pub(crate) fn take_url_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_requests)
    }

    #[inline]
    pub(crate) fn push_url_request(&mut self, url: String) {
        self.url_requests.push(url);
    }

    #[inline]
    pub(crate) fn push_pending_open_urls(&mut self, links: Vec<crate::open_url::Link>) {
        self.pending_open_urls.extend(links);
    }

    #[cfg_attr(
        not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn take_pending_open_urls(&mut self) -> Vec<crate::open_url::Link> {
        std::mem::take(&mut self.pending_open_urls)
    }

    #[inline]
    pub(crate) fn note_offscreen_url_refused(&mut self) { self.offscreen_urls_refused = true; }
    #[inline]
    pub(crate) fn take_offscreen_urls_refused(&mut self) -> bool { std::mem::take(&mut self.offscreen_urls_refused) }
    #[inline]
    pub(crate) fn push_offscreen_url_refusal(&mut self, callback: crate::open_url::OpenedFn) { self.offscreen_url_refusals.push(callback); }
    #[inline]
    pub(crate) fn take_offscreen_url_refusals(&mut self) -> Vec<crate::open_url::OpenedFn> { std::mem::take(&mut self.offscreen_url_refusals) }
    #[inline]
    pub(crate) fn push_offscreen_file_dialog_refusal(&mut self, id: u64) { self.offscreen_file_dialog_refusals.push(id); }
    #[inline]
    pub(crate) fn take_offscreen_file_dialog_refusals(&mut self) -> Vec<u64> { std::mem::take(&mut self.offscreen_file_dialog_refusals) }

    /// Takes the schemes `AppHandle::register_url_scheme` asked to claim that this runtime
    /// didn't claim: all of them in a headless run or test, none in a window.
    #[inline]
    pub(crate) fn take_url_scheme_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_scheme_requests)
    }

    #[inline]
    pub(crate) fn push_url_scheme_request(&mut self, scheme: String) {
        self.url_scheme_requests.push(scheme);
    }

    /// Takes the local path requests handlers asked to open or reveal that this runtime didn't
    /// execute natively: all of them in a headless run or test, none in a window.
    #[inline]
    pub(crate) fn take_path_requests(&mut self) -> Vec<crate::open_path::PathRequest> {
        std::mem::take(&mut self.path_requests)
    }

    #[inline]
    pub(crate) fn push_path_request(&mut self, request: crate::open_path::PathRequest) {
        self.path_requests.push(request);
    }

    #[inline]
    pub(crate) fn a11y(&self) -> Option<&crate::a11y::tree::A11yTree> {
        self.a11y.as_deref()
    }

    #[inline]
    pub(crate) fn a11y_mut(&mut self) -> Option<&mut crate::a11y::tree::A11yTree> {
        self.a11y.as_deref_mut()
    }

    #[inline]
    pub(crate) fn a11y_or_insert(&mut self) -> &mut crate::a11y::tree::A11yTree {
        self.a11y.get_or_insert_with(Default::default)
    }

    #[inline]
    pub(crate) fn a11y_deactivate(&mut self) {
        self.a11y = None;
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn a11y_revision(&self) -> crate::a11y::SemanticRevision {
        crate::a11y::SemanticRevision::new(self.a11y_revision)
    }

    #[inline]
    pub(crate) fn next_a11y_revision(&mut self) -> crate::a11y::SemanticRevision {
        self.a11y_revision = self.a11y_revision.saturating_add(1);
        crate::a11y::SemanticRevision::new(self.a11y_revision)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn popup_is_open(&self) -> bool {
        self.popups.is_open()
    }

    #[inline]
    pub(super) fn clear_titlebar(&mut self) {
        self.titlebar.clear();
    }

    #[inline]
    pub(crate) fn set_app_stats(&mut self, stats: Option<fn() -> String>) {
        self.app_stats = stats;
    }

    /// Asks the window for the content's new height, on this commit's spring. The first
    /// commit, a viewport change and `Tx::instant` jump.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fit_window(
        &mut self,
        size: (f32, f32),
        viewport: (f32, f32),
        scale: f32,
        reduced_motion: bool,
        headless: bool,
        tx: &Tx,
        first: bool,
    ) {
        // An overlay resizes through its host in window points at `window_scale`, matching
        // `measure_content` and `OverlayCore::canvas_size` under `Cx::zoom`.
        if self.native_overlay {
            let w = if self.content_sizing.fits_width() { self.content_height_from(size.0) } else { self.zoom.window.0 };
            let h = if self.content_sizing.fits_height() { self.content_height_from(size.1) } else { self.zoom.window.1 };
            let next = (w, h);
            if next == self.zoom.window { return; }
            self.overlay_fit = Some(next);
            return;
        }
        if !self.content_sizing.fits_height() { return; }
        let height = size.1.ceil_to(scale).max(1.0);
        let center = self.fit.take_center_on_first_fit();
        if !self.fit.ask(height, viewport.1) { return; }
        let jump = first || tx.commit.snaps() || tx.relayout || reduced_motion;
        // Only a macOS window and headless runs move the frame on a spring.
        if !jump && self.window_resting && (cfg!(target_os = "macos") || headless) { self.fit.hold = FitHold::Asked; }
        let request = crate::window::frame::FrameRequest {
            origin: None,
            size: Some((viewport.0, height)), animate: !jump,
            spring: (!jump).then(|| tx.motion.map_or(crate::tok::motion::DEFAULT, MotionSource::spring)),
            center,
            resize_drag: None,
            automatic: true,
        };
        self.window_frame = Some(self.window_frame.unwrap_or_default().merge(request));
    }

    #[inline]
    pub(super) fn content_height_from(&self, view_height: f32) -> f32 {
        (view_height * self.zoom.k).ceil_to(self.zoom.window_scale).max(1.0)
    }

    #[inline]
    pub(crate) fn set_fit_height(&mut self, on: bool) {
        self.content_sizing = if on { crate::ContentSizing::FitHeight } else { crate::ContentSizing::Fixed };
    }

    #[inline]
    pub(crate) fn set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.color_scheme = scheme;
    }

    #[inline]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn set_theme_override(&mut self, scheme: Option<crate::ColorScheme>) {
        self.theme_override = scheme;
    }

    #[inline]
    pub(crate) fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor) {
        self.resize_anchor = anchor;
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn fit_height(&self) -> bool {
        matches!(self.content_sizing, crate::ContentSizing::FitHeight)
    }

    /// Someone resized a window that fits its content (not a page's band) to `height`: it
    /// goes back to the content's height.
    #[inline]
    pub(super) fn fit_resized(&mut self, height: f32, current_height: f32) -> bool {
        self.content_sizing.fits_height() && !self.native_overlay && self.page.is_none() && self.window_resting && self.fit.resized(height, current_height)
    }

    /// Whether this frame holds its motion for the window (see [`FitHold`]).
    #[inline]
    pub(super) fn fit_frame_holds(&mut self) -> bool {
        self.fit.frame_holds()
    }
}

/// The window's title: `AppSpec`'s until a handler sets another, and whether the window has
/// yet to show the last one set.
#[derive(Debug, Default)]
pub(crate) enum Title {
    /// No title yet: the window hasn't taken `AppSpec`'s.
    #[default]
    Unset,
    /// The title the window shows.
    Shown(String),
    /// A title set since the window last showed one.
    Pending(String),
}

/// What moves the title on.
#[derive(Debug)]
pub(super) enum TitleEvent {
    /// The window opens with `AppSpec`'s title.
    Start(String),
    /// A handler set `title`.
    Set(String),
    /// The window showed the title it was given.
    Shown,
}

impl Title {
    /// The title the window opens with, before any handler sets one.
    pub(crate) fn start(&mut self, title: &str) {
        *self = std::mem::take(self).step(TitleEvent::Start(title.to_owned())).0;
    }

    pub(super) fn set(&mut self, title: String) {
        *self = std::mem::take(self).step(TitleEvent::Set(title)).0;
    }

    pub(crate) fn current(&self) -> Option<&str> {
        match self {
            Title::Unset => None,
            Title::Shown(title) | Title::Pending(title) => Some(title),
        }
    }

    /// A title set since the window last took one, for the window to show.
    pub(crate) fn take_change(&mut self) -> Option<&str> {
        let (title, showed) = std::mem::take(self).step(TitleEvent::Shown);
        *self = title;
        showed.then(|| self.current()).flatten()
    }

    /// The title after `event`, and whether the window shows something new.
    fn step(self, event: TitleEvent) -> (Title, bool) {
        match (self, event) {
            (Title::Unset, TitleEvent::Start(title)) => (Title::Shown(title), false),
            (title, TitleEvent::Start(_)) => (title, false),
            (title, TitleEvent::Set(next)) if title.current() == Some(next.as_str()) => (title, false),
            (_, TitleEvent::Set(title)) => (Title::Pending(title), false),
            (Title::Pending(title), TitleEvent::Shown) => (Title::Shown(title), true),
            (title, TitleEvent::Shown) => (title, false),
        }
    }
}

/// A latched host-window property seeded from creation options and updated by `Tx`.
/// Deduplicates repeated sets to the currently applied value, cancels a pending change if a
/// later `Tx` reverts back to the applied value before the host takes it, and retains the
/// latest value across native window recreation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Latched<T> {
    #[default]
    Unset,
    /// Value already applied to the native window (or seeded at creation).
    Applied(T),
    /// Value updated via `Tx` that differs from `applied` and awaits `Host::shell`.
    Pending { applied: Option<T>, next: T },
}

enum LatchedEvent<T> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Seed(T),
    Set(T),
    TakeChange,
    MarkApplied,
}

impl<T: PartialEq> Latched<T> {
    /// Seeds the initial creation-time value before any `Tx` update runs.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn seed(&mut self, value: T) {
        *self = std::mem::take(self).step(LatchedEvent::Seed(value)).0;
    }

    /// Latches a new requested value from `Tx`.
    pub(crate) fn set(&mut self, value: T) {
        *self = std::mem::take(self).step(LatchedEvent::Set(value)).0;
    }

    /// Returns the latest value (applied or pending) for native creation/recreation.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn current(&self) -> Option<&T> {
        match self {
            Latched::Unset => None,
            Latched::Applied(v) | Latched::Pending { next: v, .. } => Some(v),
        }
    }

    /// Marks the current value as already applied to a freshly created native window.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn mark_applied(&mut self) {
        *self = std::mem::take(self).step(LatchedEvent::MarkApplied).0;
    }

    /// Takes a pending change for the host to apply, transitioning it to `Applied`.
    pub(crate) fn take_change(&mut self) -> Option<&T> {
        let (next, changed) = std::mem::take(self).step(LatchedEvent::TakeChange);
        *self = next;
        if !changed { return None; }
        match &*self {
            Latched::Applied(v) => Some(v),
            _ => None,
        }
    }

    fn step(self, event: LatchedEvent<T>) -> (Self, bool) {
        match (self, event) {
            (Latched::Unset, LatchedEvent::Seed(v)) => (Latched::Applied(v), false),
            (state, LatchedEvent::Seed(_)) => (state, false),
            (Latched::Unset, LatchedEvent::Set(v)) => (Latched::Pending { applied: None, next: v }, false),
            (Latched::Applied(a), LatchedEvent::Set(v)) if a == v => (Latched::Applied(a), false),
            (Latched::Applied(a), LatchedEvent::Set(v)) => (Latched::Pending { applied: Some(a), next: v }, false),
            (Latched::Pending { applied: Some(a), .. }, LatchedEvent::Set(v)) if a == v => (Latched::Applied(a), false),
            (Latched::Pending { applied, .. }, LatchedEvent::Set(v)) => (Latched::Pending { applied, next: v }, false),
            (Latched::Pending { next, .. }, LatchedEvent::TakeChange) => (Latched::Applied(next), true),
            (state, LatchedEvent::TakeChange) => (state, false),
            (Latched::Pending { next, .. }, LatchedEvent::MarkApplied) => (Latched::Applied(next), false),
            (state, LatchedEvent::MarkApplied) => (state, false),
        }
    }
}

/// A window that fits its content (`App::fit_content_height`): the height it last asked the
/// window for, and the frame its move starts with.
#[derive(Debug, Default)]
pub(crate) struct FitWindow {
    /// None until it asks, and again once someone else resizes the window.
    asked: Option<f32>,
    hold: FitHold,
    /// When `App::fit_content_height` is paired with `App::centered`, the first content-fit commit
    /// carries `center: true` so the fitted height lands centred instead of keeping the pre-fit top.
    center_on_first_fit: bool,
}

/// A fitting window at rest asked to move. The window can't move until the next frame, so the
/// frame that asked shows the commit's motion at its start, and the host starts the window's
/// own move from that frame: both then start moving on the same frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FitHold {
    #[default]
    None,
    /// A commit asked; the frame's motion step holds.
    Asked,
    /// The last frame held, for the host to start the window's move from.
    Held,
}

impl FitWindow {
    /// Whether the window should be asked for `height`: it isn't already asked for it, nor
    /// (asked for nothing since it was last resized) already `current` tall.
    fn ask(&mut self, height: f32, current: f32) -> bool {
        if self.asked.unwrap_or(current) == height { return false; }
        self.asked = Some(height);
        true
    }

    /// The window was resized to `height` from outside: forgets what it asked, so the next
    /// commit asks for the content's height again. True when that differs from what it asked
    /// (or, never asked, from `current`).
    fn resized(&mut self, height: f32, current: f32) -> bool {
        if (self.asked.unwrap_or(current) - height).abs() <= 0.5 { return false; }
        self.asked = None;
        true
    }

    /// The frame steps its motion: whether a commit asked it to hold.
    fn frame_holds(&mut self) -> bool {
        self.hold = if self.hold == FitHold::Asked { FitHold::Held } else { FitHold::None };
        self.hold == FitHold::Held
    }

    /// Whether the last frame held its motion for the window, for the host starting the
    /// window's move. The hold ends with it.
    pub(crate) fn take_held(&mut self) -> bool {
        std::mem::take(&mut self.hold) == FitHold::Held
    }

    /// Arms or clears one-shot centring on the first content-fit commit after native creation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_center_on_first_fit(&mut self, on: bool) {
        self.center_on_first_fit = on;
    }

    /// Consumes the pending first-fit centring flag so at most one initial fit commit centres the
    /// window and later content-height changes honour `ResizeAnchor`.
    fn take_center_on_first_fit(&mut self) -> bool {
        std::mem::take(&mut self.center_on_first_fit)
    }
}

impl RuntimeCore {
    /// Asks the window for the content's new height, on this commit's spring. The first
    /// commit, a viewport change and `Tx::instant` jump.
    #[inline]
    pub(super) fn fit_window(&mut self, size: (f32, f32), tx: &Tx, first: bool) {
        self.host.fit_window(size, self.viewport, self.env.scale, self.reduced_motion, self.wall_start.is_none(), tx, first);
    }

    /// Grid-aligned vertical offset (in view points) placing a `fit_content_height` root against
    /// the window's anchored vertical edge (`pins_bottom` or `centers_y`) while the viewport
    /// height differs from the root's fitted target height. Zero at rest, under top anchors, in
    /// web page mode, or for native overlays.
    #[inline]
    pub(in crate::runtime) fn fit_anchor_offset_for(&self, root_h: f32, anchor: crate::ResizeAnchor) -> f32 {
        if !self.host.content_sizing.fits_height() || self.host.native_overlay || self.host.page.is_some() {
            return 0.0;
        }
        let frac = anchor.vertical_fraction();
        if frac == 0.0 {
            return 0.0;
        }
        let scale = self.env.scale.max(1e-3);
        let fitted = root_h.ceil_to(scale).max(1.0);
        let raw = (self.viewport.1 - fitted) * frac;
        if raw == 0.0 {
            return 0.0;
        }
        let snapped = (raw * scale).round() / scale;
        if snapped == 0.0 { 0.0 } else { snapped }
    }

    /// Current fitted-window vertical anchor offset for the committed root.
    #[inline]
    pub(in crate::runtime) fn fit_anchor_offset(&self) -> f32 {
        let Some(root) = self.tree.nodes.first() else { return 0.0 };
        self.fit_anchor_offset_for(root.local.h, self.host.resize_anchor)
    }

    /// The root's natural height at the current width, in window points (the view's times its
    /// zoom), measured without committing, so a window that fits its content can open at that
    /// height.
    pub(crate) fn content_height(&mut self, app: &dyn ViewDriver) -> f32 {
        let measured = self.measure_pass(app, &Tx::default(), false);
        let height = measured.nodes.first().map_or(self.viewport.1, |root| root.local.h);
        self.discard_measured(measured);
        self.host.content_height_from(height)
    }

    /// The root's natural `(width, height)` in window points (view points times `Cx::zoom`),
    /// measured without committing or firing `apply`, `on_layout`, `on_ready`, `poll`, or timers.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn measure_content(&mut self, app: &dyn ViewDriver) -> (f32, f32) {
        let measured = self.measure_pass(app, &Tx::default(), false);
        let zoom = measured.zoom;
        let size = measured.nodes.first().map_or(self.viewport, |root| (root.local.w, root.local.h));
        self.discard_measured(measured);
        (size.0 * zoom, size.1 * zoom)
    }

    /// The last committed root element's target `(width, height)` in window points from Taffy
    /// layout (not interpolated spring rects).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn committed_content_size(&self) -> Option<(f32, f32)> {
        let root = self.tree.nodes.first()?;
        Some((root.local.w * self.host.zoom.k, root.local.h * self.host.zoom.k))
    }

    /// Someone resized a window that fits its content (not a page's band) to `height`: it
    /// goes back to the content's height.
    #[inline]
    pub(super) fn fit_resized(&mut self, height: f32) -> bool {
        self.host.fit_resized(height, self.viewport.1)
    }

    /// Whether this frame holds its motion for the window (see [`FitHold`]).
    #[inline]
    pub(super) fn fit_frame_holds(&mut self) -> bool {
        self.host.fit_frame_holds()
    }

    /// Takes a pending user-initiated close request (`Tx::request_user_close`).
    #[inline]
    pub(crate) fn take_user_close_request(&mut self) -> bool {
        std::mem::take(&mut self.host.user_close_request)
    }

    /// Takes a latched `Tx::request_urgent_frame` request for the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_urgent_frame(&mut self) -> bool {
        std::mem::take(&mut self.host.urgent_frame)
    }

    /// Takes a latched `Tx::hold_frame` request for the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_hold_frame(&mut self) -> Option<std::time::Duration> {
        self.host.hold_frame.take()
    }

    /// Whether a user-initiated close request is pending for the host.
    #[inline]
    pub(crate) fn has_user_close_request(&self) -> bool {
        self.host.user_close_request
    }
}

#[cfg(test)]
#[path = "window_requests_tests.rs"]
mod tests;
