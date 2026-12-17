//! What a commit asks of the window besides its pixels: the content height a window that
//! fits its content asks for (`App::fit_content_height`), and the title (`Tx::set_title`).
use super::*;

mod fit;
mod presentation;
use presentation::FitHold;
pub(crate) use presentation::{FitWindow, Latched, Title};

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
    pub(in crate::runtime) has_native_menubar: bool,
    /// Opt-in leftmost app-menu title (`App::app_menu_title` / `AppHandle::set_app_menu_title`),
    /// reported by [`Cx::app_menu_title`].
    pub(in crate::runtime) app_menu_title: Option<Rc<str>>,
    /// Confirmed OS-active whole-window backdrop reported by [`Cx::window_backdrop`].
    pub(in crate::runtime) window_backdrop: crate::WindowBackdrop,
    /// Bitmask of non-`None` `WindowBackdrop` variants currently supported by the active host
    /// surface and OS/compositor, reported by [`Cx::window_backdrop_supported`].
    pub(in crate::runtime) window_backdrop_supported: u8,
    /// Active renderer backing this window or overlay, reported by [`Cx::renderer_kind`].
    pub(in crate::runtime) renderer_kind: crate::RendererKind,
    /// Settled rendering tier backing this window, or `None` while probing / pending CPU-first
    /// handover or unclassified, reported by [`Cx::render_tier`] and [`Runtime::render_tier`].
    pub(in crate::runtime) render_tier: Option<crate::RenderTier>,
    /// Live GPU adapter identity backing this window or overlay, reported by
    /// [`Cx::gpu_adapter_info`]. `None` on `CpuPainter`, headless without GPU, or while released.
    pub(in crate::runtime) gpu_adapter_info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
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
    /// What [`Cx::large_content_viewer_enabled`] reports (`false` off iOS).
    pub(in crate::runtime) large_content_viewer_enabled: bool,
    /// What [`Cx::system_reduced_transparency`] reports.
    pub(in crate::runtime) system_reduced_transparency: bool,
    /// What [`Cx::bold_text`] reports.
    pub(in crate::runtime) system_bold_text: bool,
    /// What [`Cx::button_shapes`] reports.
    pub(in crate::runtime) system_button_shapes: bool,
    /// What [`Cx::differentiate_without_color`] reports.
    pub(in crate::runtime) system_differentiate_without_color: bool,
    /// What [`Cx::invert_colors`] reports.
    pub(in crate::runtime) system_invert_colors: bool,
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
    /// System 12/24-hour preference (`None`: lazy OS query).
    pub(in crate::runtime) system_hour_cycle: Option<crate::HourCycle>,
    /// True when `Runtime::set_system_hour_cycle` explicitly overrode OS hour-cycle detection.
    pub(in crate::runtime) system_hour_cycle_override: bool,
    #[cfg(target_os = "windows")]
    pub(in crate::runtime) hour_cycle_setting_gen: u64,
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
    /// Whether the last committed base view (or a reused `memo` / `region`) read `Cx::window_focused`.
    pub(in crate::runtime) window_focused_read: bool,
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
    /// Current browser page URL (`Cx::current_url`, `Runtime::current_url`), seeded on web
    /// startup and kept in sync across `popstate`, `hashchange`, `Tx::push_url`, and
    /// `Tx::replace_url`.
    pub(in crate::runtime) current_url: Option<Rc<str>>,
    /// Whether this live web runtime mirrors the shared thread-local live page URL cell so
    /// reentrant `web::push_url` / `web::replace_url` calls update `Cx::current_url` immediately.
    pub(in crate::runtime) syncs_live_page_url: bool,
    /// Last `web_history::live_page_url_gen()` synced into `current_url`.
    pub(in crate::runtime) live_url_gen: u64,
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
    /// Active system shortcut inhibition request for this window (default `false`).
    pub(crate) inhibit_shortcuts: bool,
    /// Per-window shortcut inhibition toggle requested via `Tx::set_inhibit_shortcuts`, taken by the host.
    pub(crate) window_inhibit_shortcuts: Option<bool>,
    /// Whether an `on_frame_landed` hook is installed (gates zero-cost queueing).
    pub(crate) has_on_frame_landed: bool,

    /// macOS document path (`MacWindowOptions::represented_file`, `Tx::set_represented_file`).
    pub(crate) represented_file: Latched<Option<std::path::PathBuf>>,
    /// macOS document edited dot (`MacWindowOptions::document_edited`, `Tx::set_document_edited`).
    pub(crate) document_edited: Latched<bool>,
    /// Web `beforeunload` dirty-state guard (`App::confirm_leave`, `Tx::set_confirm_leave`).
    pub(crate) confirm_leave: Latched<bool>,
    /// Per-screen mobile system chrome (`App::system_chrome`, `Tx::set_system_chrome`, `WindowHandle::set_system_chrome`).
    pub(crate) system_chrome: Latched<crate::SystemChrome>,
    /// Live cell mirroring `system_chrome` for per-read `memo` / `region` invalidation (`Cx::system_chrome`).
    pub(in crate::runtime) system_chrome_cell: Rc<std::cell::Cell<crate::SystemChrome>>,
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
    /// History updates (`Tx::push_url` / `Tx::replace_url`) recorded in headless runs (`Runtime::take_history_requests`).
    history_requests: Vec<crate::open_url::HistoryRequest>,
    /// Local paths handlers asked to open or reveal that this runtime left unopened (`Runtime::take_path_requests`).
    path_requests: Vec<crate::open_path::PathRequest>,
    /// Local paths handlers asked to open in a chosen application that this runtime left unopened (`Runtime::take_open_with_requests`).
    open_with_requests: Vec<crate::open_path::OpenWithRequest>,
    /// System Look Up requests queued by `Tx::look_up` (`Runtime::take_look_up_requests`).
    look_up_requests: Vec<crate::LookUpRequest>,
    /// Schemes `AppHandle::register_url_scheme` / `claim_url_scheme` asked to claim in headless runs (`Runtime::take_url_scheme_requests`).
    url_scheme_requests: Vec<String>,
    /// Schemes `AppHandle::restore_url_scheme` / `unregister_url_scheme` asked to restore in headless runs (`Runtime::take_url_scheme_restore_requests`).
    url_scheme_restore_requests: Vec<String>,
    /// In-memory URL scheme handler map used by headless runs and tests without touching the host OS.
    headless_url_schemes: std::collections::BTreeMap<String, crate::UrlSchemeHandler>,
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
    /// Per-window settled custom element shader statuses (`Cx::shader_status`, `Cx::is_shader_ready`).
    pub(crate) shader_statuses: cx::shader_status::ShaderStatusCell,
    /// Shader content hashes queried by the last committed view (or any reused `memo` / `region`).
    pub(crate) shader_status_reads: Vec<u64>,
    /// Host network reachability snapshot (`Cx::network_status`, `Runtime::network_status`).
    pub(crate) network_status: Rc<std::cell::Cell<crate::NetworkStatus>>,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::network_status`.
    pub(crate) network_status_read: bool,
    /// Live platform status of per-window system shortcut inhibition (`Cx::shortcuts_inhibit_status`).
    pub(crate) shortcuts_inhibit_status: Rc<std::cell::Cell<crate::ShortcutsInhibitStatus>>,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::shortcuts_inhibit_status`.
    pub(crate) shortcuts_inhibit_status_read: bool,
    /// Whether an `App::on_network_change` hook is installed (gates lazy desktop watcher).
    pub(crate) has_on_network_change: bool,
    /// Reactive generation incremented on every system clock / time-zone change (`Cx::clock_generation`).
    pub(crate) clock_generation: Rc<std::cell::Cell<u64>>,
    /// Whether the non-retained base view (or its reused `memo` / `region`) read `Cx::clock_generation`.
    pub(crate) clock_generation_read: bool,
    /// Whether any committed view, memo, or region read `Cx::clock_generation` since the last
    /// dormant-memo invalidation (so stopping desktop monitoring invalidates dormant cached memos).
    pub(crate) clock_generation_cached: bool,
    /// Non-retained base view's earliest `Cx::wake_at_wall_time` / `Cx::wake_at_unix` deadline.
    pub(crate) base_view_wall_wake: Option<i128>,
    /// Whether an `App::on_clock_change` hook is installed (gates lazy desktop watcher).
    pub(crate) has_on_clock_change: bool,
    /// Current wall-clock timestamp (nanoseconds since `UNIX_EPOCH`) refreshed before every view measure
    /// so `Cx::wall_time` and `Read::WallWake` stay consistent across views and memos.
    pub(crate) wall_now_ns: Rc<std::cell::Cell<i128>>,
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
    pub(crate) sharing: rune_el::runtime_pods::share::Sharing,
    /// True when the embedding host presents user-presence prompts itself rather than refusing them.
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) user_presence_host: bool,
    /// Updated by the window host before each `a11y_turn` so `SemanticView::motion_active`
    /// paces accessibility updates during animated window frame/opacity transitions.
    pub(crate) window_motion_moving: bool,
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
    /// Whether the OS currently reports an active screen reader (defaults to `false` in
    /// `Runtime::new` so headless tests stay deterministic).
    pub(crate) system_screen_reader: bool,
    /// Covered-window screen-reader refresh pacer (`a11y/covered.rs`).
    pub(in crate::runtime) covered_a11y: crate::a11y::covered::State,
    /// `CommitState::commits` snapshot when `covered_a11y` was armed; any intervening commit
    /// (such as uncovering and drawing a visible frame) invalidates the stale deadline.
    pub(in crate::runtime) covered_a11y_commit: u64,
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
    pub(in crate::runtime) keyboard_inset: cx::keyboard_inset::KeyboardInsetTracker,
    /// Latched `true` once the view reads `Cx::keyboard_inset` or `Cx::visible_viewport`, so the
    /// web shell suppresses whole-canvas `keyboardShift` when the app handles keyboard layout itself.
    pub(in crate::runtime) keyboard_inset_read: Rc<std::cell::Cell<bool>>,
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
    /// RAII lease arming thread-local foreground capture while a standalone/headless runtime lives.
    pub(crate) foreground_lease: crate::platform::foreground::HeadlessForegroundLease,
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
            has_native_menubar: false,
            app_menu_title: None,
            window_backdrop: crate::WindowBackdrop::None,
            window_backdrop_supported: 0,
            renderer_kind: crate::RendererKind::Gpu,
            render_tier: None,
            gpu_adapter_info: None,
            backdrop_opaque_fallback: false,
            system_reduced_motion: false,
            system_caret_blink: Some(crate::platform::caret_blink::CaretBlinkTiming::DEFAULT),
            system_accent: crate::SystemAccent::DEFAULT,
            system_contrast: None,
            system_increased_contrast: false,
            system_text_scale: crate::platform::text_scale::DEFAULT,
            large_content_viewer_enabled: false,
            system_reduced_transparency: false,
            system_bold_text: false,
            system_button_shapes: false,
            system_differentiate_without_color: false,
            system_invert_colors: false,
            scroll_bars,
            companion,
            system_languages: None,
            system_languages_override: false,
            languages_gen: 0,
            #[cfg(target_os = "windows")]
            languages_setting_gen: 0,
            system_hour_cycle: None,
            system_hour_cycle_override: false,
            #[cfg(target_os = "windows")]
            hour_cycle_setting_gen: 0,
            native_overlay: false,
            nonactivating_overlay: false,
            surface_stats: None,
            app_stats: None,
            test_id_attribute: None,
            web_automation: false,
            window_origin: (0.0, 0.0),
            window_pixels: None,
            window_focused: None,
            window_focused_read: false,
            press_activation: crate::input::press_activation::WindowFocusActivation::Unfocused,
            window_resting: false,
            window_frame: None,
            window_opacity: None,
            window_key: None,
            current_url: None,
            syncs_live_page_url: false,
            live_url_gen: 0,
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
            inhibit_shortcuts: false,
            window_inhibit_shortcuts: None,
            has_on_frame_landed: false,

            represented_file: Default::default(),
            document_edited: Default::default(),
            confirm_leave: Default::default(),
            system_chrome: Default::default(),
            system_chrome_cell: Rc::new(std::cell::Cell::new(crate::SystemChrome::default())),
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
            fit: Default::default(),
            overlay_fit: None,
            user_close_request: false,
            urgent_frame: false,
            hold_frame: None,
            minimize: Default::default(),
            url_requests: Vec::new(),
            history_requests: Vec::new(),
            path_requests: Vec::new(),
            open_with_requests: Vec::new(),
            look_up_requests: Vec::new(),
            url_scheme_requests: Vec::new(),
            url_scheme_restore_requests: Vec::new(),
            headless_url_schemes: std::collections::BTreeMap::new(),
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
            shader_statuses: Default::default(),
            shader_status_reads: Vec::new(),
            network_status: Rc::new(std::cell::Cell::new(crate::NetworkStatus::UNKNOWN)),
            network_status_read: false,
            shortcuts_inhibit_status: Rc::new(std::cell::Cell::new(crate::ShortcutsInhibitStatus::Inactive)),
            shortcuts_inhibit_status_read: false,
            has_on_network_change: false,
            clock_generation: Rc::new(std::cell::Cell::new(0)),
            clock_generation_read: false,
            clock_generation_cached: false,
            base_view_wall_wake: None,
            has_on_clock_change: false,
            wall_now_ns: Rc::new(std::cell::Cell::new(0)),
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
            window_motion_moving: false,
            user_presence: Default::default(),
            frame_captures: Default::default(),
            after_presented: Default::default(),
            subtree_captures: Default::default(),
            announcement: Default::default(),
            haptics: Default::default(),
            a11y: None,
            a11y_revision: 0,
            system_screen_reader: false,
            covered_a11y: crate::a11y::covered::State::Idle,
            covered_a11y_commit: 0,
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
            keyboard_inset: cx::keyboard_inset::KeyboardInsetTracker::default(),
            keyboard_inset_read: Rc::new(std::cell::Cell::new(false)),
            display_features: None,
            visual_viewport_y: None,
            viewport_state: cx::viewport::HostViewportState::default(),
            pending_shared_windows: Vec::new(),
            pending_focus_window: None,
            foreground_lease: crate::platform::foreground::HeadlessForegroundLease::unarmed(),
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

    /// Takes browser history mutations (`Tx::push_url` / `Tx::replace_url`) recorded in headless
    /// runs and tests.
    #[inline]
    pub(crate) fn take_history_requests(&mut self) -> Vec<crate::open_url::HistoryRequest> {
        std::mem::take(&mut self.history_requests)
    }

    #[inline]
    pub(crate) fn push_history_request(&mut self, req: crate::open_url::HistoryRequest) {
        self.history_requests.push(req);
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

    /// Takes the schemes `AppHandle::restore_url_scheme` / `unregister_url_scheme` asked to
    /// restore in headless runs and tests.
    #[inline]
    pub(crate) fn take_url_scheme_restore_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_scheme_restore_requests)
    }

    #[inline]
    pub(crate) fn push_url_scheme_restore_request(&mut self, scheme: String) {
        self.url_scheme_restore_requests.push(scheme);
    }

    #[inline]
    pub(crate) fn headless_url_scheme_handler(
        &self,
        scheme: &str,
    ) -> Option<&crate::UrlSchemeHandler> {
        self.headless_url_schemes.get(scheme)
    }

    #[inline]
    pub(crate) fn set_headless_url_scheme_handler(
        &mut self,
        scheme: String,
        handler: Option<crate::UrlSchemeHandler>,
    ) {
        match handler {
            Some(h) => { self.headless_url_schemes.insert(scheme, h); }
            None => { self.headless_url_schemes.remove(&scheme); }
        }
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

    /// Takes the open-with requests (`Tx::open_paths_with`) that this runtime didn't execute
    /// natively: all of them in a headless run or test, none in a window.
    #[inline]
    pub(crate) fn take_open_with_requests(&mut self) -> Vec<crate::open_path::OpenWithRequest> {
        std::mem::take(&mut self.open_with_requests)
    }

    #[inline]
    pub(crate) fn push_open_with_request(&mut self, request: crate::open_path::OpenWithRequest) {
        self.open_with_requests.push(request);
    }

    /// Takes queued system Look Up requests (`Tx::look_up`).
    #[inline]
    pub(crate) fn take_look_up_requests(&mut self) -> Vec<crate::LookUpRequest> {
        std::mem::take(&mut self.look_up_requests)
    }

    #[inline]
    pub(crate) fn push_look_up_request(&mut self, request: crate::LookUpRequest) {
        self.look_up_requests.push(request);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn window_motion_moving(&self) -> bool {
        self.window_motion_moving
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
        self.covered_a11y.reset();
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

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(super) fn clear_titlebar(&mut self) {
        self.titlebar.clear();
    }

    #[inline]
    pub(crate) fn set_app_stats(&mut self, stats: Option<fn() -> String>) {
        self.app_stats = stats;
    }

    #[inline]
    pub(crate) fn app_menu_title(&self) -> Option<&str> {
        self.app_menu_title.as_deref()
    }

    pub(in crate::runtime) fn set_app_menu_title(&mut self, title: Option<&str>) -> bool {
        let clean = rune_el::runtime_pods::native_menu::normalize_app_menu_title(title);
        if self.app_menu_title.as_deref() == clean {
            return false;
        }
        self.app_menu_title = clean.map(Rc::from);
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }
}

impl RuntimeCore {
    /// The opt-in leftmost app-menu title reported by [`Cx::app_menu_title`], or `None` by
    /// default.
    #[inline]
    pub fn app_menu_title(&self) -> Option<&str> {
        self.host.app_menu_title()
    }

    /// Sets what [`Cx::app_menu_title`] reports; empty or whitespace-only strings normalize to
    /// `None`. A change re-runs the view and its memos.
    #[inline]
    pub fn set_app_menu_title(&mut self, title: Option<&str>) {
        if self.host.set_app_menu_title(title) {
            self.commit.dirty = true;
        }
    }
}

#[cfg(test)]
#[path = "window_requests_tests.rs"]
mod tests;

impl HostState {
    #[inline]
    pub(in crate::runtime) fn set_gpu_adapter_info(
        &mut self,
        info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    ) -> bool {
        if self.gpu_adapter_info.as_deref() == info.as_deref() {
            return false;
        }
        self.gpu_adapter_info = info;
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }
}

impl RuntimeCore {
    /// Live GPU adapter identity backing this runtime, or `None` when drawing on `CpuPainter`,
    /// running headless without a GPU, or while the GPU is released.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn gpu_adapter_info(&self) -> Option<&rune_core::AdapterInfo> {
        self.host.gpu_adapter_info.as_deref()
    }

    /// Sets the live GPU adapter identity reported by [`Cx::gpu_adapter_info`], marking the view
    /// dirty and bumping memo inputs once on a real transition.
    #[inline]
    pub(crate) fn set_gpu_adapter_info(
        &mut self,
        info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    ) -> bool {
        let changed = self.host.set_gpu_adapter_info(info);
        if changed {
            self.commit.dirty = true;
        }
        changed
    }
}
