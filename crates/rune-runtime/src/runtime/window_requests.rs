//! What a commit asks of the window besides its pixels: the content height a window that
//! fits its content asks for (`App::fit_content_height`), and the title (`Tx::set_title`).
use super::*;

#[doc(hidden)] pub mod fit;
#[doc(hidden)] pub mod presentation;
use presentation::FitHold;
#[doc(hidden)] pub use presentation::{FitWindow, Latched, Title};
#[doc(hidden)] pub use semantic::A11yTreeSlot;

/// Window/host boundary state owned by [`RuntimeCore`]: system settings, zoom, titlebar, window
/// frame/title/fit/minimize requests, popups, file dialogs, open-URL requests, accessibility and
/// web page bands.
#[doc(hidden)] pub struct HostState {
    /// The view's UI zoom and the window it applies to (`Cx::zoom`).
    #[doc(hidden)] pub zoom: zoom::Zoom,
    #[doc(hidden)] pub titlebar: titlebar::Titlebar,
    #[doc(hidden)] pub titlebar_inset: f32,
    #[doc(hidden)] pub maximized: bool,
    #[doc(hidden)] pub full_screen: bool,
    #[doc(hidden)] pub has_native_menubar: bool,
    /// Opt-in leftmost app-menu title (`App::app_menu_title` / `AppHandle::set_app_menu_title`),
    /// reported by [`Cx::app_menu_title`].
    #[doc(hidden)] pub app_menu_title: Option<Rc<str>>,
    /// Confirmed OS-active whole-window backdrop reported by [`Cx::window_backdrop`].
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    /// Bitmask of non-`None` `WindowBackdrop` variants currently supported by the active host
    /// surface and OS/compositor, reported by [`Cx::window_backdrop_supported`].
    #[doc(hidden)] pub window_backdrop_supported: u8,
    /// Whether the active host surface and display backend currently support
    /// `El::native_view_under`, reported by [`Cx::native_view_under_supported`].
    #[doc(hidden)] pub native_view_under_supported: bool,
    /// Active renderer backing this window or overlay, reported by [`Cx::renderer_kind`].
    #[doc(hidden)] pub renderer_kind: crate::RendererKind,
    /// Settled rendering tier backing this window, or `None` while probing / pending CPU-first
    /// handover or unclassified, reported by [`Cx::render_tier`] and [`Runtime::render_tier`].
    #[doc(hidden)] pub render_tier: Option<crate::RenderTier>,
    /// Live GPU adapter identity backing this window or overlay, reported by
    /// [`Cx::gpu_adapter_info`]. `None` on `CpuPainter`, headless without GPU, or while released.
    #[doc(hidden)] pub gpu_adapter_info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    /// When `true` on a transparent window, `clear_color()` clears to an opaque theme-matched
    /// fallback so a requested backdrop that could not activate never opens a transparent hole.
    #[doc(hidden)] pub backdrop_opaque_fallback: bool,
    #[doc(hidden)] pub system_reduced_motion: bool,
    #[doc(hidden)] pub natural_scrolling: Option<bool>,
    /// Platform caret blink timing (on/off seconds), or `None` when OS disables blinking.
    #[doc(hidden)] pub system_caret_blink: Option<crate::platform::caret_blink::CaretBlinkTiming>,
    #[doc(hidden)] pub system_accent: crate::SystemAccent,
    /// What [`Cx::system_contrast`] reports.
    #[doc(hidden)] pub system_contrast: Option<crate::SystemContrast>,
    /// What [`Cx::system_increased_contrast`] reports.
    #[doc(hidden)] pub system_increased_contrast: bool,
    /// What [`Cx::system_text_scale`] reports (`1.0` by default).
    #[doc(hidden)] pub system_text_scale: f32,
    /// What [`Cx::large_content_viewer_enabled`] reports (`false` off iOS).
    #[doc(hidden)] pub large_content_viewer_enabled: bool,
    /// What [`Cx::system_reduced_transparency`] reports.
    #[doc(hidden)] pub system_reduced_transparency: bool,
    /// What [`Cx::bold_text`] reports.
    #[doc(hidden)] pub system_bold_text: bool,
    /// What [`Cx::button_shapes`] reports.
    #[doc(hidden)] pub system_button_shapes: bool,
    /// What [`Cx::differentiate_without_color`] reports.
    #[doc(hidden)] pub system_differentiate_without_color: bool,
    /// What [`Cx::invert_colors`] reports.
    #[doc(hidden)] pub system_invert_colors: bool,
    #[doc(hidden)] pub scroll_bars: system_settings::ScrollBarHost,
    #[doc(hidden)] pub companion: rest::CompanionStore,
    /// Preferred languages set via `Runtime::set_languages`, browser `languagechange`, or Windows `WM_SETTINGCHANGE` (`None`: lazy OS query).
    #[doc(hidden)] pub system_languages: Option<Rc<[String]>>,
    /// True when `Runtime::set_languages` explicitly overrode OS language detection.
    #[cfg_attr(not(any(target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub system_languages_override: bool,
    /// Incremented whenever `system_languages` changes, so memos rebuild without querying the OS.
    #[doc(hidden)] pub languages_gen: u64,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub languages_setting_gen: u64,
    /// System 12/24-hour preference (`None`: lazy OS query).
    #[doc(hidden)] pub system_hour_cycle: Option<crate::HourCycle>,
    /// True when `Runtime::set_system_hour_cycle` explicitly overrode OS hour-cycle detection.
    #[doc(hidden)] pub system_hour_cycle_override: bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub hour_cycle_setting_gen: u64,
    #[doc(hidden)] pub native_overlay: bool,
    /// True on non-activating overlays (`KeyPolicy::None`) that intentionally never take OS
    /// keyboard focus: a shown overlay with a focused field (or caret-browsing text) still shows
    /// and blinks its caret even while `window_focused` stays `None` or `Some(false)`.
    #[doc(hidden)] pub nonactivating_overlay: bool,
    /// The window or overlay surface's frame counts, published by its host.
    #[doc(hidden)] pub surface_stats: Option<std::sync::Arc<std::sync::Mutex<crate::SurfaceStats>>>,
    /// `App::dev_stats`.
    #[doc(hidden)] pub app_stats: Option<fn() -> String>,
    /// Validated HTML attribute name for `El::test_id` (`App::test_id_attribute`; `None` means `"data-testid"`).
    #[doc(hidden)] pub test_id_attribute: Option<String>,
    /// Opt-in web automation mode (`App::web_automation` / `globalThis.RUNE_AUTOMATION`).
    #[doc(hidden)] pub web_automation: bool,
    /// The window's content top-left in global screen points, as its host last saw it.
    window_origin: (f32, f32),
    /// The window's content top-left in desktop pixels, as its host last saw it (`Drag::screen_point`).
    #[doc(hidden)] pub window_pixels: Option<(i32, i32)>,
    #[doc(hidden)] pub window_focused: Option<bool>,
    /// Whether the last committed base view (or a reused `memo` / `region`) read `Cx::window_focused`.
    #[doc(hidden)] pub window_focused_read: bool,
    /// Per-window focus/press state for classifying [`Tx::press_activation`].
    #[doc(hidden)] pub press_activation: crate::input::press_activation::WindowFocusActivation,
    /// The host's window frame isn't moving or about to: set by the host before each frame.
    #[doc(hidden)] pub window_resting: bool,
    /// A frame change for the window (`Tx::resize_window`), with its spring resolved.
    #[doc(hidden)] pub window_frame: Option<crate::window::frame::FrameRequest>,
    /// A whole-window opacity change (`Tx::set_window_opacity` / `WindowHandle::set_opacity`).
    #[doc(hidden)] pub window_opacity: Option<crate::window::opacity::OpacityRequest>,
    /// Key of the window hosting this runtime (`Cx::window_key`, `Tx::window_key`).
    #[doc(hidden)] pub window_key: Option<Rc<str>>,
    /// Current browser page URL (`Cx::current_url`, `Runtime::current_url`), seeded on web
    /// startup and kept in sync across `popstate`, `hashchange`, `Tx::push_url`, and
    /// `Tx::replace_url`.
    #[doc(hidden)] pub current_url: Option<Rc<str>>,
    /// Monotonic generation bumped when `current_url` changes, for per-read `memo` / `region`
    /// invalidation (`Cx::current_url`).
    #[doc(hidden)] pub current_url_gen: Rc<std::cell::Cell<u64>>,
    /// Whether this live web runtime mirrors the shared thread-local live page URL cell so
    /// reentrant `web::push_url` / `web::replace_url` calls update `Cx::current_url` immediately.
    #[doc(hidden)] pub syncs_live_page_url: bool,
    /// Last `web_history::live_page_url_gen()` synced into `current_url`.
    #[doc(hidden)] pub live_url_gen: u64,
    /// The window's title (`Tx::set_title`), from `AppSpec`'s.
    #[doc(hidden)] pub window_title: Title,
    /// Per-window native color scheme requested via `Tx::set_color_scheme`, taken by the host.
    #[doc(hidden)] pub window_color_scheme: Option<crate::ColorScheme>,
    /// Active per-window color scheme (`App::color_scheme`, `WindowSpec::color_scheme`,
    /// `Tx::set_color_scheme`, `WindowHandle::set_color_scheme`), defaulting to `System`.
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    /// Optional CLI `--theme light|dark` override set by the host; takes precedence over
    /// `color_scheme` and the app-wide scheme when resolving menu and tooltip polarity.
    #[doc(hidden)] pub theme_override: Option<crate::ColorScheme>,
    /// Per-window system backdrop requested via `Tx::set_window_backdrop`, taken by the host.
    #[doc(hidden)] pub window_backdrop_request: Option<crate::WindowBackdrop>,
    /// Per-window surface transparency requested via `Tx::set_window_transparent`, taken by the host.
    #[doc(hidden)] pub window_transparent_request: Option<bool>,
    /// Per-window resize anchor requested via `Tx::set_resize_anchor`, taken by the host.
    #[doc(hidden)] pub window_resize_anchor: Option<crate::ResizeAnchor>,
    /// Active resize anchor of the window (seeded from `App::resize_anchor` and updated on
    /// `Tx::set_resize_anchor` or `WindowHandle::set_resize_anchor`).
    #[doc(hidden)] pub resize_anchor: crate::ResizeAnchor,
    /// Resize anchor last committed into `Scene` by `RuntimeCore::apply`.
    #[doc(hidden)] pub committed_resize_anchor: crate::ResizeAnchor,
    /// Per-window content size limits requested via `Tx::set_window_size_limits`, taken by the host.
    #[doc(hidden)] pub window_size_limits: Option<crate::window::spec::WindowSizeLimits>,
    /// Per-window content aspect ratio requested via `Tx::set_window_aspect_ratio`, taken by the host.
    #[doc(hidden)] pub window_aspect_ratio: Option<Option<(f32, f32)>>,
    /// Active keep-awake request for this window (`App::keep_awake`, `Tx::set_keep_awake`,
    /// `WindowHandle::set_keep_awake`), reported by [`Cx::keep_awake`].
    #[doc(hidden)] pub keep_awake: bool,
    /// Per-window keep-awake update requested via `Tx::set_keep_awake`, taken by the host.
    #[doc(hidden)] pub window_keep_awake: Option<bool>,
    /// Active system shortcut inhibition request for this window (default `false`).
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    /// Per-window shortcut inhibition toggle requested via `Tx::set_inhibit_shortcuts`, taken by the host.
    #[doc(hidden)] pub window_inhibit_shortcuts: Option<bool>,
    /// Whether an `on_frame_landed` hook is installed (gates zero-cost queueing).
    #[doc(hidden)] pub has_on_frame_landed: bool,

    /// macOS document path (`MacWindowOptions::represented_file`, `Tx::set_represented_file`).
    #[doc(hidden)] pub represented_file: Latched<Option<std::path::PathBuf>>,
    /// macOS document edited dot (`MacWindowOptions::document_edited`, `Tx::set_document_edited`).
    #[doc(hidden)] pub document_edited: Latched<bool>, #[doc(hidden)] pub standard_undo_state: Latched<Option<rune_el::StandardUndoState>>,
    /// Web `beforeunload` dirty-state guard (`App::confirm_leave`, `Tx::set_confirm_leave`).
    #[doc(hidden)] pub confirm_leave: Latched<bool>,
    /// Per-screen mobile system chrome (`App::system_chrome`, `Tx::set_system_chrome`, `WindowHandle::set_system_chrome`).
    #[doc(hidden)] pub system_chrome: Latched<crate::SystemChrome>,
    /// Live cell mirroring `system_chrome` for per-read `memo` / `region` invalidation (`Cx::system_chrome`).
    #[doc(hidden)] pub system_chrome_cell: Rc<std::cell::Cell<crate::SystemChrome>>,
    /// How the root fits its content (`App::fit_content_height` sets `ContentSizing::FitHeight`;
    /// `OverlaySpec::sizing` / `fit_content_height` sets any `ContentSizing` mode).
    #[doc(hidden)] pub content_sizing: crate::ContentSizing,
    /// Optional root `(min_size, max_size)` bounds in window points for content-sized overlays.
    #[doc(hidden)] pub content_limits: crate::overlay::sizing::SizeLimits,
    /// The height a window that fits its content last asked for, and the frame its move
    /// starts with. The host takes the hold as it starts the move.
    #[doc(hidden)] pub fit: FitWindow,
    /// The content's `(width, height)` a content-sized native overlay asked for, apart from
    /// `window_frame` (`Tx::resize_window`, which overlays ignore). Its host takes it.
    #[doc(hidden)] pub overlay_fit: Option<(f32, f32)>,
    /// A user-initiated close request (`Tx::request_user_close`) waiting for the host's
    /// `close_requested` gate.
    #[doc(hidden)] pub user_close_request: bool,
    /// `Tx::request_urgent_frame` waiting for the host to arm one-shot macOS display-link
    /// admission on the next drawn frame.
    #[doc(hidden)] pub urgent_frame: bool,
    /// `Tx::hold_frame` waiting for a native host to defer its next redraw while idle.
    #[doc(hidden)] pub hold_frame: Option<std::time::Duration>,
    /// A handler or `update` asked to minimize the window (`Tx::minimize`); the shell takes it,
    /// after a show the same turn asked for (`window::Minimize`).
    #[doc(hidden)] pub minimize: crate::window::Minimize,
    /// Links handlers asked to open that this runtime left unopened (`Runtime::take_url_requests`).
    url_requests: Vec<String>,
    /// History updates (`Tx::push_url` / `Tx::replace_url`) recorded in headless runs (`Runtime::take_history_requests`).
    history_requests: Vec<crate::open_url::HistoryRequest>,
    /// Count of `Tx::history_back` calls recorded in headless runs (`Runtime::take_history_back_requests`).
    history_back_requests: usize,
    /// Local paths handlers asked to open or reveal that this runtime left unopened (`Runtime::take_path_requests`).
    path_requests: Vec<crate::open_path::PathRequest>,
    /// Local paths handlers asked to open in a chosen application that this runtime left unopened (`Runtime::take_open_with_requests`).
    open_with_requests: Vec<crate::open_path::OpenWithRequest>,
    /// In-flight off-thread `Tx::open_paths_with_then` / `Tx::open_with` callbacks and headless override.
    open_with_pending: crate::open_path::OpenWithPending,
    /// Pending headless trash requests and in-flight trash callbacks (`Tx::trash_paths`).
    #[doc(hidden)] pub trash: crate::open_path::TrashQueue,
    /// Local paths handlers asked to preview in Quick Look (`Runtime::take_quick_look_requests`).
    quick_look_requests: Vec<std::path::PathBuf>,
    /// System Look Up requests queued by `Tx::look_up` (`Runtime::take_look_up_requests`).
    look_up_requests: Vec<crate::LookUpRequest>,
    /// Schemes `AppHandle::register_url_scheme` / `claim_url_scheme` asked to claim in headless runs (`Runtime::take_url_scheme_requests`).
    url_scheme_requests: Vec<String>,
    /// Schemes `AppHandle::restore_url_scheme` / `unregister_url_scheme` asked to restore in headless runs (`Runtime::take_url_scheme_restore_requests`).
    url_scheme_restore_requests: Vec<String>,
    /// In-memory URL scheme handler map used by headless runs and tests without touching the host OS.
    headless_url_schemes: std::collections::BTreeMap<String, crate::UrlSchemeHandler>,
    /// True when attached to a live window, overlay or web canvas, not a headless or scripted run.
    #[doc(hidden)] pub open_urls_natively: bool,
    /// True on a live Wayland window host that defers external link opens so it can attach an
    /// `xdg_activation_v1` token non-blockingly before spawning `xdg-open`.
    #[doc(hidden)] pub defer_open_urls: bool,
    /// External links queued for the Wayland window host to launch once `defer_open_urls` is set.
    pending_open_urls: Vec<crate::open_url::Link>,
    /// Local path requests queued for the Wayland window host to launch once `defer_open_urls` is set.
    #[cfg(all(feature = "desktop-shell", not(target_arch = "wasm32")))]
    pub(crate) pending_open_paths: Vec<crate::open_path::PathRequest>,
    /// In-flight off-thread `Tx::open_url_then` callbacks awaiting their launcher outcome.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) open_url_pending: rune_el::open_url::OpenUrlPending,
    /// True when at least one external link was refused during an offscreen turn.
    offscreen_urls_refused: bool,
    /// `Tx::open_url_then` callbacks refused during an offscreen turn, drained inside the same turn.
    offscreen_url_refusals: Vec<crate::open_url::OpenedFn>,
    /// File dialog ids refused during an offscreen turn (including concurrent or while-busy asks).
    offscreen_file_dialog_refusals: Vec<u64>,
    /// Pop-up menus asked for (`Tx::popup_menu`) and not yet answered, oldest first.
    #[doc(hidden)] pub popups: popup_dispatch::Popups,
    /// Opt-in (`App::in_window_popup_menus`) routing pop-up and field menus to `on_popup_menu` / `on_field_menu` on macOS and Windows too.
    #[doc(hidden)] pub in_window_popup_menus: bool,
    /// Lifecycle state of the in-window fallback pop-up menu delivered to `App::on_popup_menu`.
    #[doc(hidden)] pub popup_fallback: popup_fallback::PopupFallbackState,
    /// Monotonic token tagging each opened fallback pop-up menu.
    #[doc(hidden)] pub popup_fallback_seq: u64,
    /// Live flag mirroring `popup_fallback.is_open()` for `Cx::popup_menu_fallback_open`.
    #[doc(hidden)] pub popup_fallback_open: Rc<std::cell::Cell<bool>>,
    /// Hosting display EDR headroom (`Cx::edr_headroom`, `Frame::edr_headroom`, `Runtime::edr_headroom`).
    #[doc(hidden)] pub edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::edr_headroom`.
    #[doc(hidden)] pub edr_headroom_read: bool,
    /// Per-window settled custom element shader statuses (`Cx::shader_status`, `Cx::is_shader_ready`).
    #[doc(hidden)] pub shader_statuses: cx::shader_status::ShaderStatusCell,
    /// Shader content hashes queried by the last committed view (or any reused `memo` / `region`).
    #[doc(hidden)] pub shader_status_reads: Vec<u64>,
    /// Host network reachability snapshot (`Cx::network_status`, `Runtime::network_status`).
    #[doc(hidden)] pub network_status: Rc<std::cell::Cell<crate::NetworkStatus>>,
    /// Monotonic counter incremented on every network status or same-kind path transition
    /// (`Runtime::network_path_generation`). Not subscribed by `Cx::network_status` so views
    /// and memos do not rebuild on silent same-kind path switches.
    #[doc(hidden)] pub network_path_generation: u64,
    /// Last desktop `NetworkWatch` generation applied to this runtime, preventing duplicate
    /// per-turn delivery when `NetworkWatch::latest_snapshot` is polled.
    #[doc(hidden)] pub last_network_watch_gen: u64,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::network_status`.
    #[doc(hidden)] pub network_status_read: bool, #[doc(hidden)] pub input_source: Rc<crate::InputSource>, #[doc(hidden)] pub input_source_gen: Rc<std::cell::Cell<u64>>, #[doc(hidden)] pub last_input_source_watch_gen: u64, #[doc(hidden)] pub input_source_read: bool,
    /// Live platform status of per-window system shortcut inhibition (`Cx::shortcuts_inhibit_status`).
    #[doc(hidden)] pub shortcuts_inhibit_status: Rc<std::cell::Cell<crate::ShortcutsInhibitStatus>>, #[doc(hidden)] pub blur_policy: crate::BlurPolicy, #[doc(hidden)] pub backdrop_blur_batching: crate::BackdropBlurBatching, #[doc(hidden)] pub blur_allowed: Rc<std::cell::Cell<bool>>, #[doc(hidden)] pub blur_allowed_read: bool,
    /// Whether the last committed view (or a reused `memo` / `region`) read `Cx::shortcuts_inhibit_status`.
    #[doc(hidden)] pub shortcuts_inhibit_status_read: bool,
    /// Whether an `App::on_network_change` hook is installed (gates lazy desktop watcher).
    #[doc(hidden)] pub has_on_network_change: bool, #[doc(hidden)] pub has_on_input_source_change: bool,
    /// Reactive generation incremented on every system clock / time-zone change (`Cx::clock_generation`).
    #[doc(hidden)] pub clock_generation: Rc<std::cell::Cell<u64>>,
    /// Whether the non-retained base view (or its reused `memo` / `region`) read `Cx::clock_generation`.
    #[doc(hidden)] pub clock_generation_read: bool,
    /// Whether any committed view, memo, or region read `Cx::clock_generation` since the last
    /// dormant-memo invalidation (so stopping desktop monitoring invalidates dormant cached memos).
    #[doc(hidden)] pub clock_generation_cached: bool,
    /// Non-retained base view's earliest `Cx::wake_at_wall_time` / `Cx::wake_at_unix` deadline.
    #[doc(hidden)] pub base_view_wall_wake: Option<i128>,
    /// Whether an `App::on_clock_change` hook is installed (gates lazy desktop watcher).
    #[doc(hidden)] pub has_on_clock_change: bool,
    /// Current wall-clock timestamp (nanoseconds since `UNIX_EPOCH`) refreshed before every view measure
    /// so `Cx::wall_time` and `Read::WallWake` stay consistent across views and memos.
    #[doc(hidden)] pub wall_now_ns: Rc<std::cell::Cell<i128>>,
    /// Shared `PopupMenuRequest::is_open` flag for the currently open fallback pop-up menu.
    #[doc(hidden)] pub popup_fallback_request_open: Option<Rc<std::cell::Cell<bool>>>,
    /// Test-only seam forcing `App::on_popup_menu` even where `popup_menu_supported()` is true.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub force_popup_menu_fallback: bool,
    /// Pending text-field menu delivered to `App::on_field_menu`, awaiting `Tx::resolve_field_menu`.
    #[doc(hidden)] pub field_menu_fallback: Option<Box<crate::runtime::field_menu::PendingFieldMenu>>,
    /// Monotonic token tagging each opened fallback field menu so a deferred pick never matches a newer menu.
    #[doc(hidden)] pub field_menu_seq: u64,
    /// `Tx::resolve_field_menu(Some(id))` deferred until after the frame's commit unmounts a closing modal.
    #[doc(hidden)] pub deferred_field_menu_pick: Option<(u64, String)>,
    /// Test-only seam forcing `App::on_field_menu` even where `popup_menu_supported()` is true.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub force_field_menu_fallback: bool,
    /// True when the embedding host presents text-selection menus natively (e.g. Android's
    /// floating `ActionMode`): text menus (a field's, selected text's Copy) stay in `popups` for
    /// `take_text_menu`, `App::on_field_menu` yields to the native toolbar, and long presses
    /// select the word under the finger.
    #[doc(hidden)] pub text_menus: bool,
    /// True when the embedding host presents file dialogs itself rather than refusing them.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_vendor = "apple", target_os = "android")), allow(dead_code))]
    #[doc(hidden)] pub file_dialogs: bool,
    /// The file dialog asked for (`Tx::open_file`, `Tx::pick_file`, `Tx::save_file`) and not yet answered.
    #[doc(hidden)] pub file_dialog: crate::file_dialog::DialogState,
    /// File dialog callbacks, by id, until their answer runs.
    #[doc(hidden)] pub file_dialog_answers: Vec<(u64, crate::file_dialog::AnswerFn)>,
    #[doc(hidden)] pub next_file_dialog: u64,
    /// True when the embedding host presents share sheets itself rather than refusing them.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios")), allow(dead_code))]
    #[doc(hidden)] pub share_sheets: bool,
    /// The system share sheet asked for (`Tx::share`) and not yet answered.
    #[doc(hidden)] pub sharing: rune_el::runtime_pods::share::Sharing,
    /// True when the embedding host presents in-app auth sessions itself rather than refusing them.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "ios", target_os = "android")), allow(dead_code))]
    #[doc(hidden)] pub auth_session_host: bool,
    /// The in-app authentication session asked for (`Tx::open_auth`) and not yet answered.
    #[doc(hidden)] pub auth_sessions: rune_el::runtime_pods::auth_session::AuthSessions,
    /// True when the embedding host presents user-presence prompts itself rather than refusing them.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "android")), allow(dead_code))]
    #[doc(hidden)] pub user_presence_host: bool,
    /// Updated by the window host before each `a11y_turn` so `SemanticView::motion_active`
    /// paces accessibility updates during animated window frame/opacity transitions.
    #[doc(hidden)] pub window_motion_moving: bool,
    /// The user-presence request (`Tx::request_user_presence`) and id-fenced callbacks.
    #[doc(hidden)] pub user_presence: crate::user_presence::Presence,
    /// True when the embedding host presents payment sheets (`Tx::pay`) itself.
    #[doc(hidden)] pub payment_host: bool,
    /// The payment sheet request (`Tx::pay`) and id-fenced callbacks.
    #[doc(hidden)] pub payments: crate::pay::Payments,
    /// Pending frame capture requests and callbacks (`Tx::capture_frame`).
    #[doc(hidden)] pub frame_captures: crate::frame::capture::CaptureQueue,
    #[doc(hidden)] pub after_presented: crate::frame::after_presented::AfterPresentedQueue,
    /// `Tx::capture_subtree` pending requests and callbacks.
    #[doc(hidden)] pub subtree_captures: crate::runtime::subtree_capture::SubtreeCaptures,
    /// `Tx::announce`'s last words, for the accessibility tree's live region.
    #[doc(hidden)] pub announcement: crate::a11y::Announcement,
    /// `Tx::haptic` requests waiting for `Runtime::take_haptics`.
    #[doc(hidden)] pub haptics: crate::haptics::Haptics,
    /// The accessibility tree, while an assistive client listens (`a11y/tree.rs`).
    #[doc(hidden)] pub a11y: Option<Box<dyn A11yTreeSlot>>,
    /// Monotonic counter feeding `SemanticRevision` across deactivate/reactivate cycles.
    #[doc(hidden)] pub a11y_revision: u64,
    /// Whether the OS currently reports an active screen reader (defaults to `false` in
    /// `Runtime::new` so headless tests stay deterministic).
    #[doc(hidden)] pub system_screen_reader: bool, #[doc(hidden)] pub system_screen_reader_cell: Rc<std::cell::Cell<bool>>, #[doc(hidden)] pub system_screen_reader_read: bool, #[doc(hidden)] pub a11y_expand_static_text_runs: bool,
    /// Covered-window screen-reader refresh pacer (`semantic::hooks::covered`).
    #[doc(hidden)] pub covered_a11y: semantic::hooks::covered::State,
    /// `CommitState::commits` snapshot when `covered_a11y` was armed; any intervening commit
    /// (such as uncovering and drawing a visible frame) invalidates the stale deadline.
    #[doc(hidden)] pub covered_a11y_commit: u64,
    /// The band of a taller document the window draws (`App::web_document`).
    #[doc(hidden)] pub page: Option<web_page::Page>,
    #[doc(hidden)] pub wm_state: crate::WindowManagerState,
    /// Whether the last committed view read `Cx::decoration_mode`, `Cx::tiled_edges`, or `Cx::window_actions`.
    #[doc(hidden)] pub wm_state_read: bool,
    /// Per-window native primary pointer mode (`Cx::touch_controls`, `Cx::hover_none`).
    #[doc(hidden)] pub primary_pointer: cx::PrimaryPointer,
    /// Whether the last committed view read `Cx::touch_controls` or `Cx::hover_none`.
    #[doc(hidden)] pub primary_pointer_read: bool,
    /// Last sampled OS tablet/slate-mode posture, so focus changes on hybrid touchscreen laptops
    /// preserve live touch vs. mouse mode unless the system posture itself transitioned.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub system_tablet_mode: Option<bool>,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub tablet_setting_gen: u64,
    /// Host-supplied safe-area insets `[top, right, bottom, left]` in logical points
    /// (`Runtime::set_safe_area`); `None` falls back to browser insets on wasm32 or `[0.0; 4]`.
    #[doc(hidden)] pub safe_area: Option<[f32; 4]>,
    /// Bottom overlap of an on-screen software keyboard in logical points
    /// (`Runtime::set_keyboard_inset`), kept separate from `safe_area` so edge-drag bands stay
    /// bound to hardware bars and cutouts.
    #[doc(hidden)] pub keyboard_inset: cx::keyboard_inset::KeyboardInsetTracker,
    /// Whether the last committed view (or a reused memo/region) read `Cx::keyboard_inset`,
    /// `Cx::keyboard_inset_target`, or `Cx::visible_viewport`, signalling `KeyboardShift::Auto`.
    #[doc(hidden)] pub keyboard_inset_read: bool,
    /// Host-supplied foldable display features (`Runtime::set_display_features`); `None` falls
    /// back to `RUNE_DISPLAY_FEATURES` on desktop native targets or `&[]` elsewhere.
    #[doc(hidden)] pub display_features: Option<Rc<[crate::DisplayFeature]>>,
    /// Visible vertical band `(top, bottom)` of the host's visual viewport in window points when
    /// smaller than the layout viewport (e.g. an on-screen keyboard under `resizes-visual`), or
    /// `None` when the full layout viewport is visible.
    #[doc(hidden)] pub visual_viewport_y: Option<(f32, f32)>,
    /// Host overrides for `Cx::visible_viewport`, `Cx::unoccluded_viewport_size`, and
    /// `Cx::keyboard_resizes_viewport`, in logical window points.
    #[doc(hidden)] pub viewport_state: cx::viewport::HostViewportState,
    /// Shared secondary windows queued via [`Tx::open_shared_window`] waiting for the host to
    /// promote state and launch them.
    #[doc(hidden)] pub pending_shared_windows: Vec<crate::el::SharedWindowRequest>,
    #[doc(hidden)] pub pending_window_txs: Vec<crate::el::WindowTxRequest>,
    /// Latest cross-window activation request queued via [`Tx::focus_window`] with its monotonic
    /// call order so requests across windows resolve last-call-wins.
    #[doc(hidden)] pub pending_focus_window: Option<(std::num::NonZeroU64, String)>,
    app_hide: fit::AppHideSlot,
    /// RAII lease arming thread-local foreground capture while a standalone/headless runtime lives.
    #[doc(hidden)] pub foreground_lease: crate::platform::foreground::HeadlessForegroundLease,
    #[doc(hidden)] pub pointer_obs: Option<Box<crate::runtime::input::pointer::observe::PointerObservability>>,
}

impl HostState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new(viewport: (f32, f32), env: &Env) -> Self {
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
            native_view_under_supported: false,
            renderer_kind: crate::RendererKind::Gpu,
            render_tier: None,
            gpu_adapter_info: None,
            backdrop_opaque_fallback: false,
            system_reduced_motion: false,
            natural_scrolling: None,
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
            current_url_gen: Rc::new(std::cell::Cell::new(0)),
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
            document_edited: Default::default(), standard_undo_state: Default::default(),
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
            history_back_requests: 0,
            path_requests: Vec::new(),
            open_with_requests: Vec::new(),
            open_with_pending: Default::default(),
            trash: Default::default(),
            quick_look_requests: Vec::new(),
            look_up_requests: Vec::new(),
            url_scheme_requests: Vec::new(),
            url_scheme_restore_requests: Vec::new(),
            headless_url_schemes: std::collections::BTreeMap::new(),
            open_urls_natively: false,
            defer_open_urls: false,
            pending_open_urls: Vec::new(),
            #[cfg(all(feature = "desktop-shell", not(target_arch = "wasm32")))]
            pending_open_paths: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            open_url_pending: Default::default(),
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
            network_path_generation: 0,
            last_network_watch_gen: 0,
            network_status_read: false, input_source: Rc::new(crate::InputSource::UNKNOWN), input_source_gen: Rc::new(std::cell::Cell::new(0)), last_input_source_watch_gen: 0, input_source_read: false,
            shortcuts_inhibit_status: Rc::new(std::cell::Cell::new(crate::ShortcutsInhibitStatus::Inactive)), blur_policy: crate::BlurPolicy::default(), backdrop_blur_batching: crate::BackdropBlurBatching::default(), blur_allowed: Rc::new(std::cell::Cell::new(true)), blur_allowed_read: false,
            shortcuts_inhibit_status_read: false,
            has_on_network_change: false, has_on_input_source_change: false,
            clock_generation: Rc::new(std::cell::Cell::new(0)),
            clock_generation_read: false,
            clock_generation_cached: false,
            base_view_wall_wake: None,
            has_on_clock_change: false,
            wall_now_ns: Rc::new(std::cell::Cell::new(0)),
            popup_fallback_request_open: None,
            #[cfg(any(test, feature = "test-helpers"))]
            force_popup_menu_fallback: false,
            field_menu_fallback: None,
            field_menu_seq: 0,
            deferred_field_menu_pick: None,
            #[cfg(any(test, feature = "test-helpers"))]
            force_field_menu_fallback: false,
            text_menus: false,
            file_dialogs: false,
            file_dialog: Default::default(),
            file_dialog_answers: Vec::new(),
            next_file_dialog: 0,
            share_sheets: false,
            sharing: Default::default(),
            auth_session_host: false,
            auth_sessions: Default::default(),
            user_presence_host: false,
            window_motion_moving: false,
            user_presence: Default::default(),
            payment_host: false,
            payments: Default::default(),
            frame_captures: Default::default(),
            after_presented: Default::default(),
            subtree_captures: Default::default(),
            announcement: Default::default(),
            haptics: Default::default(),
            a11y: None,
            a11y_revision: 0,
            system_screen_reader: false, system_screen_reader_cell: Rc::new(std::cell::Cell::new(false)), system_screen_reader_read: false, a11y_expand_static_text_runs: true,
            covered_a11y: semantic::hooks::covered::State::Idle,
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
            keyboard_inset_read: false,
            display_features: None,
            visual_viewport_y: None,
            viewport_state: cx::viewport::HostViewportState::default(),
            pending_shared_windows: Vec::new(),
            pending_window_txs: Vec::new(),
            pending_focus_window: None,
            app_hide: Default::default(),
            foreground_lease: crate::platform::foreground::HeadlessForegroundLease::unarmed(),
            pointer_obs: None,
        }
    }

    /// Records a `Tx::focus_window` request when its monotonic `order` is at least as recent as
    /// any currently latched request.
    #[doc(hidden)] pub fn queue_focus_window(&mut self, order: std::num::NonZeroU64, key: String) {
        if self.pending_focus_window.as_ref().is_none_or(|(prev, _)| order >= *prev) {
            self.pending_focus_window = Some((order, key));
        }
    }

    /// Takes the links handlers asked to open that this runtime didn't open: all of them in a
    /// headless run or test, none in a window. Each was already checked.
    #[inline]
    #[doc(hidden)] pub fn take_url_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_url_request(&mut self, url: String) {
        self.url_requests.push(url);
    }

    /// Takes browser history mutations (`Tx::push_url` / `Tx::replace_url`) recorded in headless
    /// runs and tests.
    #[inline]
    #[doc(hidden)] pub fn take_history_requests(&mut self) -> Vec<crate::open_url::HistoryRequest> {
        std::mem::take(&mut self.history_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_history_request(&mut self, req: crate::open_url::HistoryRequest) {
        self.history_requests.push(req);
    }

    /// Takes the number of `Tx::history_back` calls recorded in headless runs and tests.
    #[inline]
    #[doc(hidden)] pub fn take_history_back_requests(&mut self) -> usize {
        std::mem::take(&mut self.history_back_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn add_history_back_requests(&mut self, count: u32) {
        self.history_back_requests = self.history_back_requests.saturating_add(count as usize);
    }

    #[inline]
    #[doc(hidden)] pub fn push_pending_open_urls(&mut self, links: Vec<crate::open_url::Link>) {
        self.pending_open_urls.extend(links);
    }

    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn take_pending_open_urls(&mut self) -> Vec<crate::open_url::Link> {
        std::mem::take(&mut self.pending_open_urls)
    }

    #[inline]
    #[doc(hidden)] pub fn note_offscreen_url_refused(&mut self) { self.offscreen_urls_refused = true; }
    #[inline]
    #[doc(hidden)] pub fn take_offscreen_urls_refused(&mut self) -> bool { std::mem::take(&mut self.offscreen_urls_refused) }
    #[inline]
    #[doc(hidden)] pub fn push_offscreen_url_refusal(&mut self, callback: crate::open_url::OpenedFn) { self.offscreen_url_refusals.push(callback); }
    #[inline]
    #[doc(hidden)] pub fn take_offscreen_url_refusals(&mut self) -> Vec<crate::open_url::OpenedFn> { std::mem::take(&mut self.offscreen_url_refusals) }
    #[inline]
    #[doc(hidden)] pub fn push_offscreen_file_dialog_refusal(&mut self, id: u64) { self.offscreen_file_dialog_refusals.push(id); }
    #[inline]
    #[doc(hidden)] pub fn take_offscreen_file_dialog_refusals(&mut self) -> Vec<u64> { std::mem::take(&mut self.offscreen_file_dialog_refusals) }

    /// Takes the schemes `AppHandle::register_url_scheme` asked to claim that this runtime
    /// didn't claim: all of them in a headless run or test, none in a window.
    #[inline]
    #[doc(hidden)] pub fn take_url_scheme_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_scheme_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_url_scheme_request(&mut self, scheme: String) {
        self.url_scheme_requests.push(scheme);
    }

    /// Takes the schemes `AppHandle::restore_url_scheme` / `unregister_url_scheme` asked to
    /// restore in headless runs and tests.
    #[inline]
    #[doc(hidden)] pub fn take_url_scheme_restore_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.url_scheme_restore_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_url_scheme_restore_request(&mut self, scheme: String) {
        self.url_scheme_restore_requests.push(scheme);
    }

    #[inline]
    #[doc(hidden)] pub fn headless_url_scheme_handler(
        &self,
        scheme: &str,
    ) -> Option<&crate::UrlSchemeHandler> {
        self.headless_url_schemes.get(scheme)
    }

    #[inline]
    #[doc(hidden)] pub fn set_headless_url_scheme_handler(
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
    #[doc(hidden)] pub fn take_path_requests(&mut self) -> Vec<crate::open_path::PathRequest> {
        std::mem::take(&mut self.path_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_path_request(&mut self, request: crate::open_path::PathRequest) {
        self.path_requests.push(request);
    }

    /// Takes the open-with requests (`Tx::open_paths_with`) that this runtime didn't execute
    /// natively: all of them in a headless run or test, none in a window.
    #[inline]
    #[doc(hidden)] pub fn take_open_with_requests(&mut self) -> Vec<crate::open_path::OpenWithRequest> {
        std::mem::take(&mut self.open_with_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_open_with_request(&mut self, request: crate::open_path::OpenWithRequest) {
        self.open_with_requests.push(request);
    }

    /// Takes the Quick Look preview requests (`Tx::quick_look_path`) that this runtime didn't
    /// execute natively: all of them in a headless run or test, none in a window.
    #[inline]
    #[doc(hidden)] pub fn take_quick_look_requests(&mut self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.quick_look_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_quick_look_request(&mut self, path: std::path::PathBuf) {
        self.quick_look_requests.push(path);
    }

    #[inline]
    #[doc(hidden)] pub fn set_open_with_waker(&mut self, wake: rune_core::Waker) {
        self.open_with_pending.set_waker(wake);
    }

    #[inline]
    #[doc(hidden)] pub fn set_headless_open_with_error(&mut self, error: Option<crate::open_path::OpenPathError>) {
        self.open_with_pending.set_headless_error(error);
    }

    #[cfg(feature = "desktop-shell")]
    #[inline]
    #[doc(hidden)] pub fn headless_open_with_result(&self) -> Result<(), crate::open_path::OpenPathError> {
        self.open_with_pending.headless_result()
    }

    #[inline]
    #[doc(hidden)] pub fn has_open_with_results(&self) -> bool {
        self.open_with_pending.has_completed()
    }

    #[inline]
    #[doc(hidden)] pub fn open_with_pending_mut(&mut self) -> &mut crate::open_path::OpenWithPending {
        &mut self.open_with_pending
    }

    /// Takes queued system Look Up requests (`Tx::look_up`).
    #[inline]
    #[doc(hidden)] pub fn take_look_up_requests(&mut self) -> Vec<crate::LookUpRequest> {
        std::mem::take(&mut self.look_up_requests)
    }

    #[inline]
    #[doc(hidden)] pub fn push_look_up_request(&mut self, request: crate::LookUpRequest) {
        self.look_up_requests.push(request);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn window_motion_moving(&self) -> bool {
        self.window_motion_moving
    }

    #[inline]
    #[doc(hidden)] pub fn a11y_slot(&self) -> Option<&dyn A11yTreeSlot> {
        self.a11y.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn a11y_slot_mut(&mut self) -> Option<&mut dyn A11yTreeSlot> {
        self.a11y.as_deref_mut()
    }

    #[inline]
    #[doc(hidden)] pub fn a11y_slot_or_insert_with(&mut self, make: impl FnOnce() -> Box<dyn A11yTreeSlot>) -> &mut dyn A11yTreeSlot {
        &mut **self.a11y.get_or_insert_with(make)
    }

    #[inline]
    #[doc(hidden)] pub fn a11y_deactivate(&mut self) {
        self.a11y = None;
        self.covered_a11y.reset();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn a11y_revision(&self) -> semantic::SemanticRevision {
        semantic::SemanticRevision::new(self.a11y_revision)
    }

    #[inline]
    #[doc(hidden)] pub fn next_a11y_revision(&mut self) -> semantic::SemanticRevision {
        self.a11y_revision = self.a11y_revision.saturating_add(1);
        semantic::SemanticRevision::new(self.a11y_revision)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn popup_is_open(&self) -> bool {
        self.popups.is_open()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn clear_titlebar(&mut self) {
        self.titlebar.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn set_app_stats(&mut self, stats: Option<fn() -> String>) {
        self.app_stats = stats;
    }

    #[inline]
    #[doc(hidden)] pub fn app_menu_title(&self) -> Option<&str> {
        self.app_menu_title.as_deref()
    }

    #[doc(hidden)] pub fn set_app_menu_title(&mut self, title: Option<&str>) -> bool {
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


impl HostState {
    #[inline]
    #[doc(hidden)] pub fn set_gpu_adapter_info(
        &mut self,
        info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    ) -> bool {
        if self.gpu_adapter_info.as_deref() == info.as_deref() {
            return false;
        }
        self.gpu_adapter_info = info; self.sync_blur_allowed();
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }
}

impl RuntimeCore {
    /// Live GPU adapter identity backing this runtime, or `None` when drawing on `CpuPainter`,
    /// running headless without a GPU, or while the GPU is released.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn gpu_adapter_info(&self) -> Option<&rune_core::AdapterInfo> {
        self.host.gpu_adapter_info.as_deref()
    }

    /// Sets the live GPU adapter identity reported by [`Cx::gpu_adapter_info`], marking the view
    /// dirty and bumping memo inputs once on a real transition.
    #[inline]
    #[doc(hidden)] pub fn set_gpu_adapter_info(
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
