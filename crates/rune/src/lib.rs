//! Rune: GPU-rendered Rust UI framework with keyed element trees, `rune-layout` Flexbox/Grid layout,
//! analytic springs, `rune-text`/Windfoil text, direct GPU backends, overlays, owned `rune-a11y`
//! accessibility, media, and headless tooling.

#[cfg(all(target_arch = "wasm32", feature = "native-file-dialog"))]
compile_error!(
    "web does not support Rune's native-file-dialog feature; disable it for wasm32"
);

#[cfg(feature = "full-runtime")]
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
extern crate rune_window as winit;

#[doc(hidden)]
pub use rune_core::tls;

#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
mod flat_core;
#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
pub use flat_core::{AppSpec, Cx, El, KeyEvent, Tx, col, el, row, run, text};
#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
pub use rune_core::{Waker, tok};

#[cfg(feature = "full-runtime")]
mod app;
#[cfg(feature = "full-runtime")]
mod compute_module;
#[cfg(feature = "full-runtime")]
mod flight;
#[cfg(feature = "full-runtime")]
mod frame;
#[cfg(feature = "full-runtime")]
mod haptics;
#[cfg(feature = "full-runtime")]
mod input;
#[cfg(feature = "full-runtime")]
mod look_up;
#[cfg(feature = "full-runtime")]
mod native_menu;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
mod open_path;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
use rune_shell::open_path;
#[cfg(feature = "full-runtime")]
mod open_url;
#[cfg(feature = "full-runtime")]
mod overlay;
#[cfg(feature = "full-runtime")]
mod platform;
#[cfg(feature = "full-runtime")]
mod popup_menu;
#[cfg(feature = "full-runtime")]
mod quit;
#[cfg(feature = "full-runtime")]
mod session_lock;
#[cfg(feature = "full-runtime")]
mod shortcuts;
#[cfg(feature = "full-runtime")]
mod states;
#[cfg(feature = "full-runtime")]
mod system_material;
#[cfg(feature = "full-runtime")]
#[cfg(all(test, target_os = "macos"))]
mod testing;
#[cfg(feature = "full-runtime")]
mod web_image;
#[cfg(feature = "full-runtime")]
mod window;

#[cfg(feature = "full-runtime")]
pub mod a11y;
#[cfg(feature = "full-runtime")]
pub(crate) mod a11y_host;
#[cfg(feature = "full-runtime")]
pub mod app_drag;
#[cfg(feature = "full-runtime")]
pub mod auth_session;
#[cfg(feature = "full-runtime")]
pub mod calendar;
#[cfg(feature = "full-runtime")]
pub mod clipboard;
#[cfg(feature = "full-runtime")]
pub mod clock;
#[cfg(feature = "full-runtime")]
pub mod compose;
#[cfg(feature = "full-runtime")]
pub mod credentials;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod desktop_pointer;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::desktop_pointer;
#[cfg(feature = "full-runtime")]
pub mod drag_out;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub mod edit_stub;
#[cfg(feature = "full-runtime")]
pub mod el;
#[cfg(feature = "full-runtime")]
pub mod file_dialog;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod handoff;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::handoff;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "hot")]
pub mod hot;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod jump_list;
#[cfg(feature = "full-runtime")]
pub mod labels;
#[cfg(feature = "full-runtime")]
pub mod lazy;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod login_item;
#[cfg(feature = "full-runtime")]
pub mod memo;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod message_dialog;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::message_dialog;
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
pub mod motion_gate;
#[cfg(feature = "full-runtime")]
#[cfg(not(any(feature = "devtools", all(test, not(target_arch = "wasm32")))))]
#[doc(hidden)]
pub mod motion_gate {
    #[doc(hidden)]
    pub use rune_el::runtime_pods::motion_gate::VerticalThumbMetrics;
}
#[cfg(feature = "full-runtime")]
pub mod native_view;
#[cfg(feature = "full-runtime")]
pub mod pay;
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
pub mod playground;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod popup;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod power;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::power;
#[cfg(feature = "full-runtime")]
pub mod present;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use rune_shell::privacy;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod print;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::print;
#[cfg(feature = "full-runtime")]
pub mod render;
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
pub mod rewind;
#[cfg(feature = "full-runtime")]
pub mod runtime;
#[cfg(feature = "full-runtime")]
pub mod share;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub mod spell_stub;
#[cfg(feature = "full-runtime")]
pub mod split;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod spotlight;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::spotlight;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod taskbar;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::taskbar;
#[cfg(feature = "full-runtime")]
pub mod text;
#[cfg(feature = "full-runtime")]
pub mod tooling;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub mod tray;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
#[allow(unused_imports)]
pub(crate) use rune_shell::tray;
#[cfg(feature = "full-runtime")]
pub use text::unicode;
#[cfg(feature = "full-runtime")]
pub mod user_presence;

#[cfg(feature = "full-runtime")]
pub(crate) use input::cursor;
#[cfg(feature = "full-runtime")]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use quit::relaunch;
#[cfg(feature = "full-runtime")]
pub(crate) use rune_core::cold;
#[cfg(feature = "full-runtime")]
#[doc(hidden)]
pub mod gpu {
    pub use rune_gpu::*;

    /// Lazily installs the `rune-wgsl` runtime WGSL compiler hook table into `rune-gpu` across all
    /// native backends when `wgsl-compiler` is enabled.
    #[inline]
    pub fn register_wgsl_compiler() {
        rune_render_core::register_wgsl_compiler();
    }

    /// Lazily installs the `rune-wgsl` runtime WGSL compiler hook table for Metal and other native
    /// backends when `wgsl-compiler` is enabled.
    #[inline]
    pub fn register_metal_wgsl_compiler() {
        rune_render_core::register_wgsl_compiler();
    }
}
#[cfg(feature = "full-runtime")]
pub(crate) use rune_image::pixels;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "media")]
pub(crate) use rune_media_av::{audio, recorder, video};
#[cfg(feature = "full-runtime")]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(unused_imports))]
pub(crate) use runtime::{
    SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows,
};
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
pub(crate) use tooling::virtual_desktop as desktop;
#[cfg(feature = "full-runtime")]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use window::spec::downcast_scene_windows;
#[cfg(feature = "full-runtime")]
pub(crate) use window::titlebar;

#[cfg(feature = "full-runtime")]
/// Accessibility audit, link, and semantic tree types, for [`El::on_a11y_action`], [`Runtime::accessibility_tree`], [`Runtime::accessibility_action`], and [`Runtime::a11y_audit`].
pub use a11y::A11yAuditOptions;
#[cfg(feature = "full-runtime")]
pub use a11y::A11yAuditRule;
#[cfg(feature = "full-runtime")]
pub use a11y::A11yIssue;
#[cfg(feature = "full-runtime")]
pub use a11y::A11ySourceLocation;
#[cfg(feature = "full-runtime")]
pub use a11y::AccessibilityLink;
#[cfg(feature = "full-runtime")]
pub use app::{
    App, AppHandle, AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, CloseResponse,
    CrashFrame, CrashKind, CrashReport, FnFrameSink, FocusExit, FrameSink, GpuFallback,
    GpuFallbackStage, GpuFrameRequest, GpuFrameSink, IoAction, IoControl, IoInterest, IoReadiness,
    IoSourceError, IoSourceHandle, IslandHandle, IslandMemory,
    IslandMemorySharing, LaunchReason, MAX_CRASH_REPORTS, MAX_SAVED_STATE_BYTES, NativeIoSource,
    PendingCrashReport,
    QuitKeyEvent, QuitKeyResponse, QuitResponse, RELAUNCH_DROPS, RemoteNotificationCompletion, RemoteNotificationFetchResult,
    RuntimeMemory, SavedState, SavedStateRuntime, ServiceInput, SharedIslandMemory,
    StallReport, SurfaceConfigSummary, WebIsland, acknowledge_crash_report,
    acknowledge_crash_report_in, capture_color_info, extra_args, frame_sink_fn,
    io_sources_supported, is_headless, launch_reason, launched_at_login,
    peek_crash_reports, peek_crash_reports_in,
    run, run_windows, run_windows_with, run_windows_with_args, run_windows_with_cpu_first,
    run_with, set_app_id, take_crash_reports, take_crash_reports_in, try_run_windows_with,
    try_run_windows_with_args,
    try_run_windows_with_args_report, try_run_windows_with_cpu_first, try_run_windows_with_report,
    without_relaunch_drops,
};
#[cfg(feature = "full-runtime")]
pub use app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragPreview, DEFAULT_DRAG_PREVIEW_OPACITY, DragPayload,
    PayloadDragOutcome, PayloadHover, PayloadHoverPhase,
};
#[cfg(feature = "full-runtime")]
pub use auth_session::{AuthResult, AuthSessionOptions};
#[cfg(feature = "full-runtime")]
pub use clipboard::{
    ClipboardChange, ClipboardContent, ClipboardHandoffOutcome, ClipboardImage, ClipboardOffer, ClipboardOfferToken, ClipboardOwner, ClipboardReadCancel, ClipboardReadError, ClipboardReadKind, ClipboardReadOptions, ClipboardReadRequest,
    ClipboardSubscription, ClipboardWrite, CopyError, CopyImageError, SecretCopy, SecretState,
    WebFile,
};
#[cfg(feature = "full-runtime")]
pub use clock::ClockChangeKind;
#[cfg(feature = "full-runtime")]
pub use color::{Color, hex, oklch, oklch_mapped, oklch_wide, oklcha, oklcha_mapped, oklcha_wide};
#[cfg(feature = "full-runtime")]
pub use compose::{
    CacheTrim, Compositor, CpuFrame, CpuPaintFrame, EffectCompositor, EffectPainter, EffectRegistry,
    EffectSlot, Frame, GpuHandle, OffscreenUpdate, PaintBuffers, PaintFrame, ScaledPaint,
    StatelessCompositor,
};
#[cfg(feature = "full-runtime")]
pub use desktop_pointer::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
    desktop_pointer_supported, observe_desktop_pointer,
};
#[cfg(feature = "full-runtime")]
pub use drag_out::{
    DragDataError, DragImage, DragImageEl, DragItem, DragOperation, DragOperations, DragOutcome,
    LazyDragData,
    PromisedFile,
};
#[cfg(feature = "full-runtime")]
pub use edit::{
    Block, BudgetScope, Caret, Clause, CodeBlockStyle, DisplayMap, DisplaySpan, HtmlImage,
    HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL, Ime, InputBudget, Key, KeyEvent, KeyModifierState,
    KeySide, LengthUnit, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, Mark, MarkRange, MediaKey, Modifier,
    Mods, ParagraphInfo, QuoteStyle, RichStyle, SecretInput, SecretString, SecretVisibility,
    TextEdit, TextReplacement, TextSubstitutions,
};
#[cfg(feature = "full-runtime")]
pub use el::MultiCaretClick;
#[cfg(feature = "full-runtime")]
#[doc(hidden)]
pub use el::PathBind;
#[cfg(feature = "full-runtime")]
pub use el::layout_watch::{IntersectionEntry, IntersectionSpec, LayoutBound, LayoutBounds, ScrollPhase, ScrollPos, ScrollSource};
#[cfg(feature = "full-runtime")]
pub use el::motion::{MAX_MOTION_BLUR_RADIUS, MotionBlur, MotionIntent};
#[cfg(feature = "full-runtime")]
pub use el::{
    A11yActionHandler, A11yTextAction, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, AdaptiveGlyph, Align,
    AlignContent, Anchor, AnyPressHandler, AppHideRequest, AsHostedNativeView, AutoComplete, Autocapitalize, Autofill, BackGestureHandler,
    BackdropBlur, BlurStyle, BoolHandler,
    ButtonHandler, CaretShape, CaretStyle, ColorFilter, Current, Cursor, CursorImage, Cycle, Direction, DotCycle,
    DotCycleDot, Drag, DragActionHandler, DragAutoScroll, DragEndHandler, DragHandler, DragPayloadHandler,
    DragPreviewHandler, DropDescription, DropDescriptionKind, DropFeedback, DropFileHandlesHandler,
    DropFilesHandler, DropInfo, DropOffer, DropReadError, DropReadRequest, DropTextHandler, EditLens, El, ElementShader, EnterKeyHint,
    EscapeBand, FieldMenuBuildHandler, FieldMenuPickHandler, FileDragId, FocusGroupAxis,
    FocusGroupMove, FocusReveal, GestureArenaHandler, GlyphRun, GridAutoFlow, GridRow, GridSection, GridSectionItem,
    GridTrack, GrowthSpec, HasPopup, HelpKey, HostMomentum, HostTrackpadScrollPhysics, HoverOffsetHandler,
    ImePurpose, InlineIcon, InlineImage, InlineTextStr, InputCause, InputCopyHandler, InputMode,
    InputPasteHandler, InputPress, InputPressHandler, IntoPressHandler, IntoTextStr, JustifyItems,
    JustifySelf, KeyHandler, KeyScroll, KeyboardDismissMode, LargeContentSpec, LayerFilter, LayoutHandler, LineFill,
    LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, LiveRegion,
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, MagicTapHandler,
    MagnifyHandler, MaintainVisibleContentPosition, OptionAsAlt, Orientation, Outline, OverlayTarget, OverscrollBehavior,
    PasteContentHandler, PasteHandler, PayloadDragEndHandler, PayloadDragStartHandler,
    PayloadDropHandler, PayloadHoverHandler, Phase, PhysicalInputHandler, PillPressHandler,
    PillStyle, PointerEvent, PointerHandler, PointerKind, PointerLockHandler, PointerMetrics,
    PointerPress, PressActivation, RadialRadius, RenderEffect, RenderEffectChain, RevealUnit, RotateHandler, ScaleMode, ScreenScale,
    ScrollAlign, ScrollAnchor, ScrollBoolHandler, ScrollFade, ScrollFling, ScrollGlide, ScrollMotion,
    ScrollPhysics, ScrollPhysicsBounds, ScrollSnapAlign, ScrollSnapAxis, ScrollSnapHandler,
    ScrollSnapStop, ScrollSnapType, ScrollSpec, SecretEditLens, SelectionChangeHandler,
    SelectionMenuBuildHandler, SelectionMenuPickHandler, SelectionStyle, ShaderPending, ShaderSpec,
    ShaderStatus, ShaderUniforms, Shadow, SharedScrollPhysics, SharedSpans, Shell, Side,
    DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, SmartMagnifyHandler, SpellcheckLanguagesHandler, StandardUndoItem, StandardUndoState, StepHandler, SubtreeCaptureOptions, SwipeEdge,
    SystemContextMenuActionHandler, SystemContextMenuBuildHandler, TextAnchor, TextGeometryLine,
    TextHelp, TextPath, TextShadow, TextStr, TextStroke, TileMode, TouchHandler, TouchScrollPhysics,
    TrackpadScrollPhysics, Tx, TxHandler, ValueHandler,
    VirtualFill, VirtualItems, VisibleRows, VisibleRowsDetailHandler, VisibleRowsHandler, WakeKey,
    WebTrackpadScrollPhysics, WheelForward, WheelHandler, WritingTools, anchor_rect, anchor_rect_in, auto_grow, canvas, canvas_live,
    canvas_vector, canvas_vector_fit, canvas_with, canvas_with_live, col, col_reverse, edit_access,
    edit_access_opt, effect, el, glyph_run, grid, hairline, icon, lottie, lottie_fit, lottie_static,
    positioned_text, radius_to_sigma, rich, rich_shared, row, row_reverse, rule, secret_edit_access,
    secret_edit_access_opt, secret_input, sigma_to_radius, spacer, text, text_input, text_static,
};
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "test-support", test))]
pub use el::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
#[cfg(feature = "full-runtime")]
pub use file_dialog::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogRequest, FileDialogResult,
    FileDialogs, FileHandle, FileHandleProvider, FileHandleResult, FileHandlesResult, PhotoFilter,
    PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation, SaveFileChoice,
    SaveFileDialogResult, ScriptedFileDialog,
};
#[cfg(feature = "full-runtime")]
pub use frame::after_presented::PresentedOutcome;
#[cfg(feature = "full-runtime")]
pub use frame::capture::{CaptureError, FramePixels, LinearFramePixels};
#[cfg(feature = "full-runtime")]
pub use frame::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip, NativeSurfaceId, SampledSurfaceFrame};
#[cfg(feature = "full-runtime")]
pub use frame::presented::FramePresented;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::{PHASES, take_frame_allocations, take_frame_phases, thread_cpu_ms};
#[cfg(feature = "full-runtime")]
pub use frame::profile::{ThreadCpuMark, thread_cpu_mark, thread_cpu_ns, thread_cpu_since};
#[cfg(feature = "full-runtime")]
pub use frame::stage::CompletedGpuTime;
#[cfg(feature = "full-runtime")]
pub use frame::stage::CrossBoundaryCounts;
#[cfg(feature = "full-runtime")]
pub use frame::stage::DamageFastPathSnapshot;
#[cfg(feature = "full-runtime")]
pub use frame::stage::DamageWholeReasons;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameAcquireTiming;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameFastPaths;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameGate;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameGpuStats;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameObservation;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameStage;
#[cfg(feature = "full-runtime")]
pub use frame::stage::FrameStageEvent;
#[cfg(feature = "full-runtime")]
pub use frame::stage::GpuMeta;
#[cfg(feature = "full-runtime")]
pub use frame::stage::LayerTargetAllocEvent;
#[cfg(feature = "full-runtime")]
pub use frame::stage::ObservationSpan;
#[cfg(feature = "full-runtime")]
pub use frame::stage::PipelineBuildEvent;
#[cfg(feature = "full-runtime")]
pub use frame::stage::PresentMarginTiming;
#[cfg(feature = "full-runtime")]
pub use frame::stage::PresentWorkerTiming;
#[cfg(feature = "full-runtime")]
pub use frame::stage::RemountBlockerCounts;
#[cfg(feature = "full-runtime")]
pub use frame::stage::RemountFastPathSnapshot;
#[cfg(feature = "full-runtime")]
pub use frame::stage::StageBoundary;
#[cfg(feature = "full-runtime")]
pub use frame::stage::TouchEncodeSample;
#[cfg(feature = "full-runtime")]
pub use frame::stage::TouchEncodedTiming;
#[cfg(feature = "full-runtime")]
pub use frame::stage::TouchPresentStatus;
#[cfg(feature = "full-runtime")]
pub use frame::stage::TouchPresentTiming;
#[cfg(feature = "full-runtime")]
pub use frame::stage::UploadFastPathSnapshot;
#[cfg(feature = "full-runtime")]
pub use frame::stage::UploadRejectCounts;
#[cfg(feature = "full-runtime")]
pub use frame::stage::{
    PointerHandled, WindowFocusEvent, WindowKeyEvent, WindowPointerEvent, WindowPointerKind,
};
#[cfg(feature = "full-runtime")]
pub use frame::stage::damage_area_pct;
#[cfg(feature = "full-runtime")]
pub use frame::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
#[cfg(feature = "full-runtime")]
pub use gpu::backend::{GpuBackend, describe as describe_gpu};
#[cfg(feature = "full-runtime")]
#[cfg(target_os = "windows")]
pub use gpu::dx12_compiler::set_dxc_path;
#[cfg(feature = "full-runtime")]
pub use gpu::memory::GpuMemoryPolicy;
#[cfg(feature = "full-runtime")]
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[doc(hidden)]
pub use gpu::metal::bench::dispatch_overhead as __metal_dispatch_overhead;
#[cfg(feature = "full-runtime")]
pub use gradient::Gradient;
#[cfg(feature = "full-runtime")]
pub use growth::{GROWTH, StreamEdge, edge};
#[cfg(feature = "full-runtime")]
pub use haptics::{Haptic, HapticOutcome, ImpactStrength};
#[cfg(feature = "full-runtime")]
pub use image::AnimatedRgba;
#[cfg(feature = "full-runtime")]
pub use image::AnimationControl;
#[cfg(feature = "full-runtime")]
pub use image::BUDGET_HEAD_THRESHOLD;
#[cfg(feature = "full-runtime")]
pub use image::BlockFormat;
#[cfg(feature = "full-runtime")]
pub use image::Blocks;
#[cfg(feature = "full-runtime")]
pub use image::ColorGamut;
#[cfg(feature = "full-runtime")]
pub use image::ColorInfo;
#[cfg(feature = "full-runtime")]
pub use image::{CropRect, EncodeFormat};
#[cfg(feature = "full-runtime")]
pub use image::FrameRgba;
#[cfg(feature = "full-runtime")]
pub use image::FrameRgbaIter;
#[cfg(feature = "full-runtime")]
pub use image::GpuBudget;
#[cfg(feature = "full-runtime")]
pub use image::GpuStats;
#[cfg(feature = "full-runtime")]
pub use image::HeifError;
#[cfg(feature = "full-runtime")]
pub use image::WebmError;
#[cfg(feature = "full-runtime")]
pub use image::Image;
#[cfg(feature = "full-runtime")]
pub use image::ImageCache;
#[cfg(feature = "full-runtime")]
pub use image::ImageError;
#[cfg(feature = "full-runtime")]
pub use image::ImageFilter;
#[cfg(feature = "full-runtime")]
pub use image::ImageId;
#[cfg(feature = "full-runtime")]
pub use image::ImageLimits;
#[cfg(feature = "full-runtime")]
pub use image::ImageSlot;
#[cfg(feature = "full-runtime")]
pub use image::Lottie;
#[cfg(feature = "full-runtime")]
pub use image::LottieCache;
#[cfg(feature = "full-runtime")]
pub use image::LottieCacheConfig;
#[cfg(feature = "full-runtime")]
pub use image::LottieCacheStats;
#[cfg(feature = "full-runtime")]
pub use image::LottieId;
#[cfg(feature = "full-runtime")]
pub use image::LottieStatus;
#[cfg(feature = "full-runtime")]
pub use image::LottieUrlPolicy;
#[cfg(feature = "full-runtime")]
pub use image::PageImage;
#[cfg(feature = "full-runtime")]
pub use image::PdfPreview;
#[cfg(feature = "full-runtime")]
pub use image::PdfPreviewError;
#[cfg(feature = "full-runtime")]
pub use image::PixelsWrap;
#[cfg(feature = "full-runtime")]
pub use image::RasterFormat;
#[cfg(feature = "full-runtime")]
pub use image::RasterInfo;
#[cfg(feature = "full-runtime")]
pub use image::RgbaError;
#[cfg(feature = "full-runtime")]
pub use image::SanitizedSvg;
#[cfg(feature = "full-runtime")]
pub use image::SurfaceFit;
#[cfg(feature = "full-runtime")]
pub use image::SurfacePlace;
#[cfg(feature = "full-runtime")]
pub use image::SvgDiagnostic;
#[cfg(feature = "full-runtime")]
pub use image::SvgDiagnosticKind;
#[cfg(feature = "full-runtime")]
pub use image::SvgLimits;
#[cfg(feature = "full-runtime")]
pub use image::SvgRasterOptions;
#[cfg(feature = "full-runtime")]
pub use image::admit_icon_svg;
#[cfg(feature = "full-runtime")]
pub use image::avif_sequences_available;
#[cfg(feature = "full-runtime")]
pub use image::{crop_and_encode, decode_rgba_scaled, downsample_rgba, to_png};
#[cfg(feature = "full-runtime")]
pub use image::{encode_jpeg_rgb8, encode_png_rgba8, encode_webp_lossless};
#[cfg(feature = "full-runtime")]
pub use image::heif_available;
#[cfg(feature = "full-runtime")]
pub use image::heif_release;
#[cfg(feature = "full-runtime")]
pub use image::heif_sequences_available;
#[cfg(feature = "full-runtime")]
pub use image::webm_available;
#[cfg(feature = "full-runtime")]
pub use image::webm_release;
#[cfg(feature = "full-runtime")]
pub use image::probe_raster;
#[cfg(feature = "full-runtime")]
pub use image::probe_raster_with_format;
#[cfg(feature = "full-runtime")]
pub use image::raster_rgba_contain;
#[cfg(feature = "full-runtime")]
pub use image::raster_rgba_cover;
#[cfg(feature = "full-runtime")]
pub use image::sanitize_svg;
#[cfg(feature = "full-runtime")]
pub use image::svg_rgba_with_options;
#[cfg(feature = "full-runtime")]
pub use input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
#[cfg(feature = "full-runtime")]
pub use input::chord::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
#[cfg(feature = "full-runtime")]
pub use input::key_table::{dom_code, dom_key, key_from_dom, physical_key_from_dom};
#[cfg(feature = "full-runtime")]
pub use input::keymap::{
    Action, ActionScope, BufferedKey, CaptureClass, CaptureSpec, ChordContinuation, ChordEffect,
    ChordEvent, ChordMachine, ChordState, ChordTimeoutPolicy, CountConfig,
    DEFAULT_AMBIGUOUS_TIMEOUT_SECS, DEFAULT_CHORD_TIMEOUT_SECS, DEFAULT_MAX_COUNT, KeyBinding,
    KeyBindings, KeyConflict, KeyConflictKind, KeyContext, KeyPredicate, KeySequence, Keymap,
    KeymapError, KeymapOutcome, KeymapStep, MAX_PENDING_STROKES, MatchOptions, MatchedAction,
    MatchedCandidate, PendingCapture, PendingScope, PendingState, ResolvedMatch, StrokeMatch,
    StrokeRef, fold_ctrl_char, fold_ctrl_char_on, ime_cancels_pending, types_character,
};
#[cfg(feature = "full-runtime")]
pub use input::physical_input::{KeyFallback, PhysicalInput};
#[cfg(feature = "full-runtime")]
pub use input::pointer_input::{
    PointerButtonEvent, PointerGrab, PointerInput, PointerMode, WheelDelta,
};
#[cfg(feature = "full-runtime")]
pub use input::time::last_input;
#[cfg(feature = "full-runtime")]
pub use input::window_event::{
    KeyLocation, LogicalKey, NativeKeyCode, PhysicalKey, RawKeyEvent, WindowEvent,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use jump_list::{JumpItem, JumpList, set_jump_list};
#[cfg(feature = "full-runtime")]
pub use labels::{Label, set_labels};
#[cfg(feature = "full-runtime")]
pub use latest::Latest;
#[cfg(feature = "full-runtime")]
pub use lazy::{
    LazyCompleter, LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep, LazyView,
    lazy_el, lazy_state_el,
};
#[cfg(feature = "full-runtime")]
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use login_item::{
    LoginItemError, LoginItemOptions, LoginItemStatus, login_item_status, set_login_item,
};
#[cfg(feature = "full-runtime")]
pub use look_up::{LookUpAnchor, LookUpRequest};
#[cfg(feature = "full-runtime")]
pub use memo::{
    IntoMemoKey, RegionSubscription, RegionToken, RetainedFallbackReason, RetainedKey,
    RetainedRegion, RetainedStats, memo, region, region_with,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use message_dialog::{
    MessageButton, MessageButtonRole, MessageDialog, MessageKind, MessageResult,
};
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
pub use message_dialog::{MessageDialog, MessageResult};
#[cfg(feature = "full-runtime")]
pub use native_menu::{
    AboutPanel, ErasedMenu, ErasedMenuItem, ErasedMenuItemAction, MenuActionHandler, MenuError,
    MenuItem, MenuItemAction, MenuLocation, StandardEditAction,
};
#[cfg(feature = "full-runtime")]
pub use native_view::{
    NativeView,
    NativeViewDraw,
    NativeViewId,
    NativeViewPlacement,
    NativeViewRoundedClip,
};
#[cfg(feature = "full-runtime")]
pub use open_path::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, TrashError, TrashFailure, TrashRequest,
    open_path, open_paths_with, quick_look_path, reveal_path, trash_paths,
};
#[cfg(feature = "full-runtime")]
pub use open_url::instance::{
    LaunchArgs, SingleInstanceOptions, release_instance, single_instance, single_instance_with,
    url_schemes,
};
#[cfg(feature = "full-runtime")]
pub use open_url::scheme::{
    ClaimUrlScheme, RegisterUrlScheme, RestoreUrlScheme, UrlSchemeError, UrlSchemeHandler,
    UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus, UrlSchemeStatusFuture,
    claim_url_scheme, claim_url_scheme_blocking, register_url_scheme,
    register_url_scheme_blocking, restore_url_scheme, restore_url_scheme_blocking,
    unregister_url_scheme, unregister_url_scheme_blocking, url_scheme_status,
    url_scheme_status_blocking,
};
#[cfg(feature = "full-runtime")]
pub use open_url::{HistoryAction, HistoryRequest, OpenUrlError};
#[cfg(feature = "full-runtime")]
pub use overlay::options::{
    DisplayId, DisplayTarget, KeyPolicy, NativeDisplayId, OutsideArea, OutsideHoleFrame,
    OutsidePress, OverlayCapabilities, OverlayCreated, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, OverlaySupport, PointerEdgePolicy, ResolvedPlacement, WaylandSurface,
};
#[cfg(feature = "full-runtime")]
pub use overlay::sizing::ContentSizing;
#[cfg(feature = "full-runtime")]
pub use overlay::wayland_layer::{ExclusiveZone, WaylandLayer};
#[cfg(feature = "full-runtime")]
pub use overlay::{Availability, CommittedOutcome, OverlayHandle, OverlaySpec, ScreenEdge};
#[cfg(feature = "full-runtime")]
pub use pay::{
    PaymentEnvironment, PaymentItem, PaymentNetwork, PaymentRequest, PaymentResult,
};
#[cfg(feature = "full-runtime")]
pub use pixels::Pixels;
#[cfg(feature = "full-runtime")]
pub use platform::accent::{SystemAccent, system_accent};
#[cfg(feature = "full-runtime")]
#[cfg(target_os = "android")]
pub use platform::android;
#[cfg(feature = "full-runtime")]
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use platform::android as __android;
#[cfg(feature = "full-runtime")]
#[doc(hidden)]
pub use platform::web_history as __web_history;
#[cfg(feature = "full-runtime")]
#[cfg(target_os = "windows")]
pub use platform::app_icon::set_app_icon_resource;
#[cfg(feature = "full-runtime")]
pub use platform::app_icon::{AppIcon, set_app_icon, set_app_icon_choice};
#[cfg(feature = "full-runtime")]
pub use platform::desktop_settings::{DesktopSetting, DesktopSettingWatch, desktop_setting};
#[cfg(feature = "full-runtime")]
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub use platform::embed;
#[cfg(feature = "full-runtime")]
pub use platform::foreground::{ForegroundRequest, allow_foreground, bring_window_to_front};
#[cfg(feature = "full-runtime")]
pub use platform::hour_cycle::system_hour_cycle;
#[cfg(feature = "full-runtime")]
pub use platform::idle_inhibit::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};
#[cfg(feature = "full-runtime")]
/// Pure, clock-injected display-link pacing and post-foreground watchdog state machines
/// (compiled on every target so embedded hosts can drive and unit-test pacing off-device).
pub use rune_present::pacing::ios as pacing;
#[cfg(feature = "full-runtime")]
#[cfg(target_os = "ios")]
pub use platform::ios;
#[cfg(feature = "full-runtime")]
pub use platform::languages::system_languages;
#[cfg(feature = "full-runtime")]
pub use platform::preferences::{
    Appearance, CaretBlinkRate, SystemContrast, last_appearance, leave_preferences_to_app,
    set_caret_blink_rate, set_caret_blink_timeout,
};
#[cfg(feature = "full-runtime")]
pub use platform::promote_launch_qos;
#[cfg(feature = "full-runtime")]
#[doc(hidden)]
pub use platform::scroll_bars::current_runtime_id;
#[cfg(feature = "full-runtime")]
pub use platform::scroll_bars::{
    ScrollBars, system_scroll_bars, system_scroller_jumps, system_scroller_overlay,
};
#[cfg(feature = "full-runtime")]
pub use platform::shortcuts_inhibit::ShortcutsInhibitStatus;
#[cfg(feature = "full-runtime")]
/// Browser-oriented helpers available across targets (with native headless stubs off `wasm32`)
/// plus the full `wasm32` web runtime surface.
pub mod web {
    #[cfg(target_arch = "wasm32")]
    pub use crate::platform::web::*;
    pub use crate::platform::web_sw as service_worker;
    pub use rune_core::prefs::web_storage::{WebStorageError, session_storage, storage};
}
#[cfg(feature = "full-runtime")]
/// Windows: raises this process's threads whose name passes the filter to a priority floor, walking
/// only this process's threads.
#[cfg(target_os = "windows")]
pub use platform::win32::raise_threads;
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
pub use playground::{Play, Playground, Stage, Step, Story};
#[cfg(feature = "full-runtime")]
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))))]
#[doc(hidden)]
#[allow(unused_imports)]
pub use app::tooling_hooks::ErasedPlayground as Playground;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use popup::{
    CommitOrigin, DismissPhase, FrameRetryState, PopupAction, PopupActionSender, PopupAnchorEdge,
    PopupAnchorRect, PopupConstraintAdjustment, PopupContext, PopupDismissReason, PopupEffect,
    PopupEffects, PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHandle,
    PopupHost, PopupId, PopupInputKind, PopupNotification, PopupOutcome, PopupParent,
    PopupPlacement, PopupScene, PopupSerial, PopupSpec, PopupState, PriorCommitOrigin, PriorReposition,
    RepositionPhase, ResolvedPopupPlacement,
};
#[cfg(feature = "full-runtime")]
pub use popup_menu::{
    FieldMenuContext, FieldMenuRequest, PopupAnchor, PopupEntry, PopupItem, PopupMenu,
    PopupMenuError, PopupMenuRequest, PopupMenuStyle, SelectionMenuContext, popup_menu_supported,
};
#[cfg(feature = "full-runtime")]
pub use power::{PowerEvent, system_idle_time};
#[cfg(feature = "full-runtime")]
pub use present::FrameId;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use print::{
    PageOrientation, PaperSize, PrintError, PrintJob, PrintMargins, PrintOptions, PrintOutcome,
    PrintPage, PrintResult, PrintSource, encode_pages_to_pdf, print_pages, print_pdf, print_pixels,
    print_supported,
};
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "desktop-shell"))]
pub use print::{PrintError, PrintJob, PrintOutcome, PrintResult, print_supported};
#[cfg(feature = "full-runtime")]
pub use procwatch::{OsVersion, os_version};
#[cfg(feature = "full-runtime")]
#[cfg(not(target_arch = "wasm32"))]
pub use quit::exit_deadline;
#[cfg(feature = "full-runtime")]
pub use quit::{
    QuitCleanup, QuitCleanupStatus, QuitReason, fast_exit, fast_exit_hide_after_last, nested_loop,
    orderly_exit, quit_reason, quitting, session_ending, spawn_relaunch,
};
#[cfg(feature = "full-runtime")]
pub use raw_window_handle;
#[cfg(feature = "full-runtime")]
pub use render::gpu_events::{GpuEvent, gpu_ready_instant, on_gpu};
#[cfg(feature = "full-runtime")]
pub use render::{
    BackdropBlurBatching, BlurPolicy, ELEMENT_SHADER_PRELUDE_WGSL, Gpu, GpuLossPolicy, GpuResourceBytes, GpuResourceClass,
    GpuResourceKind, GpuResourceUsage, MAX_BACKDROP_BLURS, PrewarmEffects, RenderTier,
    RendererKind, clear_gpu_adapter_selector, gpu_adapters, prewarm_gpu, prewarm_gpu_on,
    prewarm_gpu_with, set_gpu_adapter_selector, set_gpu_experimental_features, set_gpu_limits,
    set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache, shutdown_gpu, warm_gpu,
    warm_gpu_cache, warm_gpu_with,
};
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "a11y-tree", test))]
pub use rune_a11y;
#[cfg(feature = "full-runtime")]
pub mod live {
    pub use rune_core::live::*;
    pub use rune_shape::LiveShape;
}
#[cfg(feature = "full-runtime")]
pub mod task {
    pub use crate::compute_module::{
        ComputeModule, ComputeModuleSpec, ModuleConfig, ModuleError, ModuleExports, ModuleStatus,
        WireError,
    };
    pub use rune_core::task::*;
}
#[cfg(feature = "full-runtime")]
pub use compute_module::{
    ComputeModule, ComputeModuleSpec, ModuleConfig, ModuleError, ModuleExports, ModuleStatus,
};
#[cfg(feature = "full-runtime")]
pub use rune_core::{
    AdapterInfo, BackGestureEvent, BackSwipeEdge, BlendMode, ColorMatrix, DateFieldFormat,
    DateOrder, DateSep, DecimalSymbols, DeviceType, Diagnostic, DiagnosticCode, DiagnosticGuard,
    DiagnosticSeverity, DiagnosticSubsystem, HourCycle, InputConversionMode, InputSource, MAX_DIAGNOSTIC_MESSAGE_BYTES, NetworkKind,
    NetworkStatus, Selector, SelectorInvalidator, Weekday, back_gesture, blend_mode,
    clear_diagnostic_hook, color, color_matrix, diagnostic, dirs, env, gradient, growth, hour_cycle,
    input_source, latest, locale, machine, marks, network, on_diagnostic, prefs, process, selector, sync,
    tap_diagnostics, theme, time, tok, tracked,
};
#[cfg(feature = "full-runtime")]
pub use rune_shape as shape;
#[cfg(feature = "full-runtime")]
pub use rune_vector as vector;
#[cfg(feature = "full-runtime")]
pub use rune_vector::{
    Affine2, DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest,
    DotLottieVersion, LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits,
    LottieMarker, LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, MorphPath,
    ResolvedPaint, ShapeSink, Track, TrackActivity, TrackEasing, TrackKey, Transform2D, VectorClip,
    VectorFill, VectorFit, VectorGeometry, VectorGroup, VectorLerp, VectorMatte, VectorMatteMode,
    VectorNode, VectorPaint, VectorPlayer, VectorScene, VectorShape, VectorSink, VectorStep,
    VectorStroke, is_dotlottie_bytes,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "text-edit")]
pub use rune_edit as edit;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub use edit_stub as edit;
#[cfg(feature = "full-runtime")]
pub use rune_image as image;
#[cfg(feature = "full-runtime")]
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
pub use rune_json;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "media")]
pub use rune_media_av as media;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "native-surface")]
pub use rune_media_surface::{
    DisplayGeometry, FrameError, FrameIndex, FrameMemory, FrameRate, FrameStorageKind,
    NativeSurface, RationalTime, SampleAspect, StridedByteFrameView, VideoFrame, VideoFrameBuilder,
    WeakVideoFrame, native_surface,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "media")]
pub use rune_media_av::{
    AudioBackend, AudioClip, AudioClipError, AudioClipPlayer, AudioDeviceEvent, AudioDeviceWatcher,
    AudioEvent, AudioInputCallback, AudioInputConfig, AudioInputDevice, AudioInputError,
    AudioInputFeeder, AudioInputInfo, AudioInputInfoCallback, AudioInputState, AudioInputStream,
    AudioLoopBounds, AudioMixerOutput,
    AudioOutput, AudioOutputDevice, AudioOutputError, AudioOutputSpec, AudioOutputState,
    AudioPosition, AudioPushError, AudioRenderCallback,
    AudioRenderInfo, AudioStreamInfo, AudioTrackInfo, AudioTrim, BarrierFailure, BarrierStatus, BeatMarker, ByteStream,
    CallbackPcmSource, Camera, CameraConfig, CameraDevice, CameraError, CameraPosition, Chapter, ClockError, ClockMode,
    ColorPrimaries, ColorRange, ColorTransfer, ContentLightLevel,
    DEFAULT_FALLBACK_GOP_WINDOW, DEFAULT_THUMBNAIL_MAX_SIDE, DecodePath, DecodePriority, DecodeTicket,
    DecodedThumbnail, DolbyVisionInfo, FakeAudioDevices, FakeAudioDevicesGuard, FakeCamera, FakeCameraGuard,
    FakeMicrophone, FakeScreenCapture, FakeScreenCaptureGuard, FakeVoice, FrameBarrier, FrameBudget, FrameClock, FrameKey, FrameRequest,
    FrameRingCache, GopBatch, GopBatchPlan, GopDecodeRequest, GopDecoderFactory, GopDecoderSession,
    GopIndex, GopRange, HdrMetadata, KeyframeEntry, Level, LiveSegmentFormat, LiveSegmentWriter, LiveStreamError, LiveStreamWriter, MAX_THUMBNAIL_DIMENSION, MasteringDisplayInfo, MatrixCoefficients, MediaAction, MediaArtwork,
    MediaCommand, MediaCustomAction, MediaInfo, MediaPermission, MediaPlayback, MediaPlaybackState, MediaRepeatMode, MediaRequest,
    MediaSession, MediaSessionConfig, MediaSessionError, MediaSource, MediaStream, MicPermission,
    MixerConfig, MixerError, MixerEvent, MixerEventKind, MultiTrackMixer, NeighborWindow,
    NowPlaying, OutputLimiter, PcmWindowSource, PcmWindowStreamer, Player,
    PlayerState, ReadCancel, ReadCancelGuard, ReadinessKind, ReadinessToken, RealtimeStep, RecordFormat, Recorder,
    RecorderConfig, RecorderError, RecorderState, Recording, SampleFormat, ScreenCapture, ScreenCaptureConfig,
    ScreenCaptureError, ScreenListOptions, ScreenPickerKind, ScreenSource, ScreenSourceInfo, ScreenSourceKind,
    ScreenTarget, ScrubDirection, ScrubError,
    SeekReceipt, ShuttleConfig, ShuttleEffect, ShuttleEffects, ShuttleEvent, ShuttleRate,
    ShuttleState, ShuttleTransport, SoloMode, StreamingPcmRing, StripBatchStats, StripCancelToken,
    StripSampleCallback, StripSampleEvent, StripScopeId, SubtitleAlign, SubtitleBorderStyle,
    SubtitleCue, SubtitleFade, SubtitleMargins, SubtitlePosition, SubtitleRun, SubtitleStyle,
    Thumbnail, ThumbnailAssetId,
    ThumbnailCacheBudget, ThumbnailCacheInsert, ThumbnailCacheKey, ThumbnailCacheStats,
    ThumbnailLayout, ThumbnailPoolConfig, ThumbnailPoolStats, ThumbnailPrecision, ThumbnailQuality,
    ThumbnailRequest, ThumbnailSample, ThumbnailSizeMode, ThumbnailSizeSpec, ThumbnailSlotState,
    ThumbnailStripCache, ThumbnailStripError, ThumbnailStripHandle, ThumbnailStripPool,
    ThumbnailStripRequest, Thumbnails, TimelineClip, TimestampTarget, TokenResolution, TrackConfig,
    TrackHandle, TrackId as AudioTrackId, TrackRole, TrackSource, Video, VideoColorInfo, VideoStreamInfo, Voice, VoiceError, VoiceEvent,
    VoiceMic, VoicePushError, VoiceSpeaker, VoiceSpec, VoiceState, WarmupPlan, WaveformBin,
    WaveformBuilder, WaveformConfig, WaveformError, WaveformJob, WaveformLevel, WaveformMipmap,
    WaveformProgress, WaveformState, WindowStreamConfig, list_audio_input_devices,
    list_audio_input_devices_async, list_audio_output_devices, list_audio_output_devices_async,
    plan_gop_batches, probe_media, resolve_thumbnail_layout, step_shuttle,
};
#[cfg(feature = "full-runtime")]
pub use rune_motion::{
    Anim, AnimExt, AnimLoop, AnimPlayback, AnimRate, Beat, Blend, Clock, CubicBezier, Curve, Decay,
    Easing, Edge, Effect, FlingRule, Keyframe, Keyframes, LayoutAnim, LoopKind, LoopSpec, ManualClock,
    MotionEvent, NodeId, Phase as PresencePhase, PlaybackClock, PlaybackSample, Presented, PropId,
    Reveal, Sequence, ShadowBeat, ShadowSequence, Spring, SpringPair, Stagger, StaggerFrom,
    StepPosition, TrackId, Transition, Travel, Vec2, Velocity, VelocityTracker, deceleration,
    fling_commits, project, rubber_band, rubber_band_clamp, rubber_band_with,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "speech")]
pub mod speech {
    pub use rune_speech::*;
}
#[cfg(feature = "full-runtime")]
#[cfg(feature = "speech")]
pub use rune_speech::{
    FakeSpeech, FakeUtterance, MAX_UTTERANCE_BYTES, Speech, SpeechAudioSession, SpeechError,
    SpeechEvent,
    SpeechOptions, SpeechState, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "spellcheck")]
pub use rune_spell as spell;
#[cfg(feature = "full-runtime")]
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub use spell_stub as spell;
#[cfg(feature = "full-runtime")]
#[cfg(feature = "split")]
pub use rune_split_macro::split;
#[cfg(feature = "full-runtime")]
pub use runtime::elements::inspect::{
    FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage,
};
#[cfg(feature = "full-runtime")]
pub use runtime::gesture_arena::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberId, ArenaMemberStatus,
    ArenaOutput, ArenaPointerEvent, ArenaPointerKind, ArenaResolution, ArenaState, ContactTracker,
    DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer, GestureArena,
    GestureChannel, GestureDominance, LongPressRecognizer, PanAxis, PanRecognizer,
    PinchRotateRecognizer, RecognizerOutput, TapRecognizer,
};
#[cfg(feature = "full-runtime")]
pub use runtime::{
    CaretKind, ClickError, Cx, DEFAULT_STATIC_HTML_MAX_BYTES, DISPLAY_FEATURES_ENV, DisplayFeature,
    DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState,
    DuplicateKey, EdrHeadroom, ElementDetails, ElementInfo, Env, FrameSnapshot, HelpLook, HighlightAnchor,
    HighlightLayout, HighlightLayoutBatch, HighlightLayoutQuery, ImageMenu, KeyboardCurve, KeyboardShift,
    LargeContentItem, LayoutNode, LayoutSeed, MatchedHandover, MotionElement, Occluder, OverflowKind,
    OverflowWarning, PaintCluster,
    PaintCommand, PaintTextRun, PanicPhase, PanicReport, PasteCompletion, PasteRequest, Pick, Picked, Pose,
    Provided, ResolvedTextStyle, RoundedBox, Runtime, SceneClock, SelectedText, SelectionChange,
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyJob, SelectionCopyProgress,
    SelectionCopyResult, SelectionCopyStep, ShownLink, SnapshotFrame, StaticHtmlError, StaticHtmlOptions,
    StaticHtmlSnapshot, SystemContextMenuTarget, TextCaretGeometry, TextHit, TextLine, TextMark, TextSelection, TitlebarAction,
    TouchHandleAnchor, TouchPhase, TouchSelectionHandle, TouchSelectionKind,
    TouchSelectionSnapshot, UnsupportedPaint, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect, Waker, WheelCurve, commit_generation,
    gesture_arena, is_live_commit, panic_boundary, provided, register_thread_rest_hook, register_thread_trim_hook,
    runtime_commit_generation, runtime_slot, runtime_slot_with_trim, scene_clock, scene_focus,
    scene_hover,
};
#[cfg(feature = "full-runtime")]
#[doc(hidden)]
pub use runtime::{child_path, path_segment, scroll_watch_state};
#[cfg(feature = "full-runtime")]
pub use session_lock::{SessionLockEvent, SessionLockHandle, session_lock_supported};
#[cfg(feature = "full-runtime")]
pub use shape::{
    Area, ClipOp, DEFAULT_DIAGRAM_PATH_TOLERANCE, DEFAULT_MITER_LIMIT, DiagramPaintKind, DiagramPathKey,
    DiagramPathSpec, DiagramPathTransform, FillRule, Gradient as ShapeGradient, LineCap, LineJoin,
    Path, PathBackendChoice, PathBudget, PathCommand, PathFallbackReason, PathSample, Shape, StrokeStyle,
};
#[cfg(feature = "full-runtime")]
pub use share::{Share, ShareError, ShareResult, SharedContent};
#[cfg(feature = "full-runtime")]
pub use shortcuts::{
    DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, GlobalShortcutEvent, PhysicalKeyCode, Shortcut,
    ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, keyboard_layout_generation, modifier_keycaps,
};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use spotlight::{
    SpotlightError, SpotlightItem, spotlight_available, spotlight_delete, spotlight_delete_all,
    spotlight_delete_domain, spotlight_index, spotlight_replace_domain,
    spotlight_replace_domain_then,
};
#[cfg(feature = "full-runtime")]
pub use states::{StateAccess, StateRef};
#[cfg(feature = "full-runtime")]
pub use system_material::{
    MAX_NATIVE_MATERIALS, MacVisualEffectMaterial, MaterialDraw, MaterialFrame, MaterialParams,
    SystemMaterial,
};
#[cfg(feature = "full-runtime")]
pub use taskbar::{Taskbar, TaskbarBadgeStyle, TaskbarIcon, TaskbarIconError, TaskbarProgress};
#[cfg(feature = "full-runtime")]
pub use text::{
    ColorSpan, ColumnPolicy, DecorationLine, DecorationStyle, DynamicIconCache, DynamicIconError,
    DynamicIconId, DynamicIconLimits, ExternalFont, ExternalGlyph, ExternalGlyphRun, FontBlob, FontFace, FontSmoothing, FontSynthesis, FontWidth, Icon, IconSource, InlineAlign, InlineBox,
    LazyFont, LineHeightMode, LineLayout, LineWidgetHeight, Link, LinkPaint, MiddleFit, MiddleTruncate, MiddleTruncateOptions, OwnedIcon,
    PositionedText, ScriptTag, SmoothingSupport, Span, SpanBox, SpanFamily, SpanStyle,
    SubpixelOrder, TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder, TextCase, TextColumns,
    TextDecoration, TextHighlight, TextTuning, TextWrap, WordBreak,
};
#[cfg(feature = "full-runtime")]
pub use theme::Theme;
#[cfg(feature = "full-runtime")]
pub use time::LocalTime;
#[cfg(feature = "full-runtime")]
pub use titlebar::{ChromeInsets, Titlebar};
#[cfg(feature = "full-runtime")]
pub use tok::{Family, OpticalSize, TextStyle};
#[cfg(feature = "full-runtime")]
pub use tooling::process_age;
#[cfg(feature = "full-runtime")]
pub use tracked::{Reads, Tracked, TrackedToken, tracked_reads};
#[cfg(feature = "full-runtime")]
#[cfg(feature = "desktop-shell")]
pub use tray::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};
#[cfg(feature = "full-runtime")]
pub use user_presence::{UserPresenceError, UserPresenceOptions, UserPresenceResult};
#[cfg(feature = "full-runtime")]
pub use web_image::{WebImageClip, WebImageDraw};
#[cfg(feature = "full-runtime")]
/// `wgpu` types for [`Compositor`], [`Frame`] and [`GpuHandle`], so compositors stay on the same
/// `wgpu` version and features Rune built with.
pub mod wgpu {
    pub use crate::gpu::{register_metal_wgsl_compiler, register_wgsl_compiler};
    pub use rune_gpu::*;
}
#[cfg(feature = "full-runtime")]
pub use window::display_queue::{DisplayQueueWatch, watch_display_queue};
#[cfg(feature = "full-runtime")]
pub use window::displays::{DisplayEvent, displays, primary_display_scale};
#[cfg(feature = "full-runtime")]
pub use window::geometry::WindowGeometry;
#[cfg(feature = "full-runtime")]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use window::heap_trim_test as __heap_trim;
#[cfg(feature = "full-runtime")]
pub use window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
#[cfg(feature = "full-runtime")]
pub use window::{
    Attention, ColorScheme, CpuFirst, FrameLanded, KeyboardDispatch, Orientations, PointerDispatch,
    ResizeSync, ScreenEdges, StatusBarStyle, SystemChrome, WideColorBlend, WideColorDepth,
    WindowBackdrop, WindowHandle, spec as windows,
};
#[cfg(feature = "full-runtime")]
pub use windows::{
    AnyWindowSpec, Display, LinuxWindowOptions, MacColorSpace, MacTabbingMode, MacWindowOptions,
    OffscreenPlacement, ResizeAnchor, ResizeEdge, ResizeEdges, RunOptions, SharedWindowSpec, TransientOutcome,
    TransientParent, WindowOptions, WindowPlacement, WindowSpec, WindowsWindowOptions, open_window,
    scene_window,
};

#[cfg(feature = "full-runtime")]
/// Exports the Android JNI entry point (`JNI_OnLoad`) for a Rune app compiled as a `cdylib`.
///
/// Pass your app's entry function (typically `main`). When `dev.rune.RuneView` loads your shared
/// library via `System.loadLibrary`, `JNI_OnLoad` installs the logcat panic hook and forwards any
/// `stdout`/`stderr` descriptor currently pointing at `/dev/null` to logcat, binds `RuneView`'s
/// native methods with `RegisterNatives`, and registers `entry` to run when `RuneView` initializes.
///
/// Pass `redirect_stdio = false` (e.g. `rune::android_main!(start, redirect_stdio = false);`) to
/// skip `stdout`/`stderr` redirection unconditionally while keeping the `E/Rune` panic hook.
///
/// Expands to nothing on non-Android targets so the same source compiles on desktop, web and iOS.
/// Safe to invoke from crates with `#![forbid(unsafe_code)]`.
#[macro_export]
macro_rules! android_main {
    ($entry:path $(,)?) => {
        $crate::android_main!($entry, redirect_stdio = true);
    };
    ($entry:path, redirect_stdio = $redirect_stdio:expr $(,)?) => {
        #[cfg(target_os = "android")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub unsafe extern "system" fn JNI_OnLoad(
                vm: *mut ::std::ffi::c_void,
                _reserved: *mut ::std::ffi::c_void,
            ) -> i32 {
                let entry: fn() = $entry;
                let redirect_stdio: bool = $redirect_stdio;
                // SAFETY: ART passes a valid `JavaVM*` to `JNI_OnLoad` when loading this library.
                unsafe { $crate::__android::jni_on_load_with_options(vm, entry, redirect_stdio) }
            }
        };
    };
}

#[cfg(test)]
#[cfg(feature = "full-runtime")]
#[cfg(feature = "split")]
extern crate self as rune;

#[cfg(test)]
#[cfg(feature = "full-runtime")]
mod color_reexport_tests {
    #[test]
    fn crate_root_hex_matches_color_srgb_constructors() {
        assert_eq!(crate::hex("#000000"), Some(crate::Color::BLACK));
        assert_eq!(crate::hex("#ffffff"), Some(crate::Color::WHITE));
        assert_eq!(crate::hex("#808080"), Some(crate::Color::srgb(0x808080)));
        assert_eq!(
            crate::hex("#3b63fb"),
            Some(crate::Color::srgb_u8(0x3b, 0x63, 0xfb))
        );
        assert_eq!(
            crate::hex("#ff880080"),
            Some(crate::Color::srgba(0xff880080))
        );
        assert_eq!(
            crate::hex("#ff880080"),
            Some(crate::Color::srgba_u8(0xff, 0x88, 0x00, 0x80))
        );
    }
}

/// Entry point invoked by `rune-host` on `wasm32` (when `rune-host/wasm-facade-bootstrap` is
/// enabled by this crate) so browser apps calling `rune::App::new(spec).run()` still register host
/// hooks despite `wasm-ld` lacking a pre-main `.init_array` constructor.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C-unwind" fn __rune_ensure_el_hooks() {
    #[cfg(feature = "full-runtime")]
    ensure_el_hooks();
}

#[cfg(feature = "full-runtime")]
#[doc(hidden)]
#[inline]
pub fn ensure_el_hooks() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(init_rune_el_hooks_cold);
}

#[cfg(feature = "full-runtime")]
#[cold]
#[inline(never)]
fn init_rune_el_hooks_cold() {
    runtime::host_hooks_bootstrap::register_bootstraps();
    rune_el::hooks::register_platform(rune_el::hooks::PlatformHooks {
        cached_languages: platform::languages::cached,
        cached_hour_cycle: platform::hour_cycle::cached,
        scoped_scroll_bars: platform::scroll_bars::scoped,
        offscreen_dialogs_suppressed: compose::offscreen_dialogs_suppressed,
        clipboard_hook_registered: clipboard::clipboard_hook_registered,
        waker: |at, wait| {
            #[cfg(feature = "frame-profile")]
            frame::live_log::waker(at, wait);
            #[cfg(not(feature = "frame-profile"))]
            let _ = (at, wait);
        },
    });
    #[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
    rune_el::hooks::register_perf_warn(rune_el::hooks::PerfWarnHooks {
        live_text_ignored: |site, reason| { #[cfg(debug_assertions)] runtime::tooling_hooks::live_text_ignored(site, reason); #[cfg(not(debug_assertions))] let _ = (site, reason); },
        text_wrap_ignored: |method, site| { #[cfg(debug_assertions)] tooling::perf_warn::text_wrap_ignored(method, site); #[cfg(not(debug_assertions))] let _ = (method, site); },
        #[cfg(debug_assertions)] text_align_ignored: tooling::perf_warn::text_align_ignored,
        virtual_rows_append_broken: |path, site, index, expected, actual| { #[cfg(debug_assertions)] tooling::perf_warn::virtual_rows_append_broken(path, site, index, expected, actual); #[cfg(not(debug_assertions))] let _ = (path, site, index, expected, actual); },
        reveal_selected_on_virtual_rows: |path, site| { #[cfg(debug_assertions)] tooling::perf_warn::reveal_selected_on_virtual_rows(path, site); #[cfg(not(debug_assertions))] let _ = (path, site); },
        memo_key_replaced: |id, existing, site| { #[cfg(debug_assertions)] tooling::perf_warn::memo_key_replaced(id, existing, site); #[cfg(not(debug_assertions))] let _ = (id, existing, site); },
        memo_id_reused: |id, site| { #[cfg(debug_assertions)] tooling::perf_warn::memo_id_reused(id, site); #[cfg(not(debug_assertions))] let _ = (id, site); },
    });
    rune_el::hooks::register_write_png(render::write_png);
    rune_el::hooks::register_text(rune_el::hooks::TextHooks {
        primary_extents: crate::text::primary_extents,
        add_font_checked: crate::text::full_faces::add_font_checked,
        add_font_with_checked: crate::text::full_faces::add_font_with_checked,
        add_static_font_checked: crate::text::full_faces::add_static_font_checked,
        add_static_font_with_checked: crate::text::full_faces::add_static_font_with_checked,
    });
    #[cfg(feature = "text-full")]
    rune_el::text::segmenter::register_words_hook(crate::text::segmenter::words);
    shortcuts::register_layout_hooks();
    #[cfg(target_arch = "wasm32")]
    rune_el::hooks::register_web(rune_el::hooks::WebHooks {
        safe_area: platform::web::safe_area,
        hover_none: platform::web::hover_none,
        touch_controls: platform::web::touch_controls,
    });
}
