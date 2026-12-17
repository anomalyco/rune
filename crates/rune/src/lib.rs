//! Rune: GPU-rendered Rust UI framework with keyed element trees, Taffy layout, analytic springs,
//! Parley/Windfoil text, native Metal and wgpu backends, overlays, owned `rune-a11y` accessibility, media,
//! and headless tooling.

#[cfg(all(
    target_arch = "wasm32",
    any(feature = "hot", feature = "native-file-dialog")
))]
compile_error!(
    "web does not support Rune's hot or native-file-dialog features; disable them for wasm32"
);

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
extern crate rune_window as winit;

#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
mod flat_core;
#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
pub use flat_core::{AppSpec, run};
#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
pub use rune_core::{Waker, tok};
#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]
pub use rune_el::{Cx, El, KeyEvent, Tx, col, el, row, text};

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod app;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[path = "tooling/devtools.rs"]
mod devtools;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[path = "tooling/devtools_json_stubs.rs"]
#[allow(dead_code)]
mod devtools_json_stubs;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod flight;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod frame;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod haptics;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod input;
#[cfg(test)]
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod labels_tests;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod look_up;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod native_menu;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
mod open_path;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/open_path.rs"]
mod open_path;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod open_url;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod overlay;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod platform;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod popup_menu;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod quit;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod session_lock;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod shortcuts;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod states;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod system_material;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(test, target_os = "macos"))]
mod testing;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod web_image;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
mod window;

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod a11y;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) mod a11y_host;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod app_drag;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod clipboard;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod clock;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod compose;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod credentials;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/credentials.rs"]
pub(crate) mod credentials;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod desktop_pointer;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/desktop_pointer.rs"]
pub(crate) mod desktop_pointer;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod drag_out;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub mod edit_stub;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod el;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod file_dialog;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod handoff;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/handoff.rs"]
pub(crate) mod handoff;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "hot")]
pub mod hot;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod jump_list;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod labels;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod lazy;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod login_item;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod memo;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod message_dialog;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/message_dialog.rs"]
pub(crate) mod message_dialog;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "devtools", test))]
pub mod motion_gate;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[doc(hidden)]
pub use devtools::motion_gate;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[doc(hidden)]
pub use devtools_json_stubs::motion_gate;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod native_view;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "devtools", test))]
pub mod playground;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::playground;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
pub(crate) use devtools_json_stubs::playground;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod popup;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod power;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/power.rs"]
pub(crate) mod power;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod present;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod print;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/print.rs"]
pub(crate) mod print;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod render;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub mod rewind;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::rewind;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod runtime;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod share;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub mod spell_stub;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod split;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod spotlight;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/spotlight.rs"]
pub(crate) mod spotlight;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod taskbar;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/taskbar.rs"]
pub(crate) mod taskbar;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod text;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod tooling;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub mod tray;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/tray.rs"]
pub(crate) mod tray;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod user_presence;

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) use input::cursor;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use quit::relaunch;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) use rune_core::cold;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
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
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) use rune_image::pixels;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "media")]
pub(crate) use rune_media_av::{audio, recorder, video};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(unused_imports))]
pub(crate) use runtime::{
    SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) use tooling::virtual_desktop as desktop;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use window::spec::downcast_scene_windows;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub(crate) use window::titlebar;

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
/// Accessibility audit, link, and semantic tree types, for [`El::on_a11y_action`], [`Runtime::accessibility_tree`], [`Runtime::accessibility_action`], and [`Runtime::a11y_audit`].
pub use a11y::A11yAuditOptions;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use a11y::A11yAuditRule;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use a11y::A11yIssue;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use a11y::AccessibilityLink;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use app::{
    App, AppHandle, AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, CloseResponse,
    FnFrameSink, FocusExit, FrameSink, GpuFallback, GpuFallbackStage, GpuFrameRequest,
    GpuFrameSink, IslandHandle, IslandMemory, IslandMemorySharing, MAX_SAVED_STATE_BYTES,
    QuitResponse, RELAUNCH_DROPS, RemoteNotificationCompletion, RemoteNotificationFetchResult,
    RuntimeMemory, SavedState, SavedStateRuntime, ServiceInput, SharedIslandMemory,
    SurfaceConfigSummary, WebIsland, capture_color_info, extra_args, frame_sink_fn, is_headless,
    run, run_windows, run_windows_with, run_windows_with_args, run_windows_with_cpu_first,
    run_with, set_app_id, try_run_windows_with, try_run_windows_with_args,
    try_run_windows_with_args_report, try_run_windows_with_cpu_first, try_run_windows_with_report,
    without_relaunch_drops,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragPreview, DEFAULT_DRAG_PREVIEW_OPACITY, DragPayload,
    PayloadDragOutcome, PayloadHover, PayloadHoverPhase,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use clipboard::{
    ClipboardContent, ClipboardImage, ClipboardOffer, ClipboardReadKind, ClipboardReadRequest,
    ClipboardSubscription, ClipboardWrite, CopyError, CopyImageError, SecretCopy, SecretState,
    WebFile,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use clock::ClockChangeKind;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use color::{Color, hex, oklch, oklch_mapped, oklch_wide, oklcha, oklcha_mapped, oklcha_wide};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use compose::{
    Compositor, CpuFrame, CpuPaintFrame, EffectCompositor, EffectPainter, EffectRegistry,
    EffectSlot, Frame, GpuHandle, OffscreenUpdate, PaintBuffers, PaintFrame, ScaledPaint,
    StatelessCompositor,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use desktop_pointer::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
    desktop_pointer_supported, observe_desktop_pointer,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use drag_out::{DragImage, DragItem, DragOperation, DragOperations, DragOutcome, PromisedFile};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use edit::{
    Block, BudgetScope, Caret, Clause, CodeBlockStyle, DisplayMap, DisplaySpan, HtmlImage,
    HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL, Ime, InputBudget, Key, KeyEvent, KeyModifierState,
    KeySide, LengthUnit, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, Mark, MarkRange, MediaKey, Modifier,
    Mods, ParagraphInfo, QuoteStyle, RichStyle, SecretInput, SecretString, SecretVisibility,
    TextEdit, TextReplacement, TextSubstitutions,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use el::MultiCaretClick;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[doc(hidden)]
pub use el::PathBind;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use el::layout_watch::{IntersectionEntry, IntersectionSpec, ScrollPos, ScrollSource};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use el::motion::{MAX_MOTION_BLUR_RADIUS, MotionBlur, MotionIntent};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use el::{
    A11yActionHandler, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, Align,
    AlignContent, Anchor, AnyPressHandler, AutoComplete, Autocapitalize, Autofill, BackGestureHandler,
    BackdropBlur, BoolHandler,
    ButtonHandler, CaretStyle, Current, Cursor, CursorImage, Cycle, Direction, DotCycle,
    DotCycleDot, Drag, DragAutoScroll, DragEndHandler, DragHandler, DragPayloadHandler,
    DragPreviewHandler, DropDescription, DropDescriptionKind, DropFeedback, DropFileHandlesHandler,
    DropFilesHandler, DropInfo, DropTextHandler, EditLens, El, ElementShader, EnterKeyHint,
    EscapeBand, FieldMenuBuildHandler, FieldMenuPickHandler, FileDragId, FocusGroupAxis,
    FocusGroupMove, GestureArenaHandler, GridAutoFlow, GridRow, GridSection, GridSectionItem,
    GridTrack, GrowthSpec, HasPopup, HelpKey, HoverOffsetHandler,
    ImePurpose, InlineIcon, InlineImage, InlineTextStr, InputCause, InputCopyHandler, InputMode,
    InputPasteHandler, InputPress, InputPressHandler, IntoPressHandler, IntoTextStr, JustifyItems,
    JustifySelf, KeyHandler, KeyboardDismissMode, LargeContentSpec, LayoutHandler, LineFill,
    LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, LiveRegion,
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, MagnifyHandler,
    OptionAsAlt, Orientation, Outline, OverlayTarget, OverscrollBehavior, PasteContentHandler,
    PasteHandler, PayloadDragEndHandler, PayloadDragStartHandler, PayloadDropHandler,
    PayloadHoverHandler, Phase, PhysicalInputHandler, PillPressHandler, PillStyle, PointerEvent,
    PointerHandler, PointerKind, PointerLockHandler, PointerMetrics, PointerPress, PressActivation,
    RadialRadius,
    RevealUnit, RotateHandler, ScaleMode, ScreenScale, ScrollAnchor, ScrollBoolHandler, ScrollFade,
    ScrollFling, ScrollGlide, ScrollSnapAlign, ScrollSnapAxis, ScrollSnapHandler, ScrollSnapStop,
    ScrollSnapType, ScrollSpec, SecretEditLens, SelectionChangeHandler, SelectionMenuBuildHandler,
    SelectionMenuPickHandler, SelectionStyle, ShaderPending, ShaderSpec,
    ShaderStatus, ShaderUniforms, Shadow, SharedSpans, Shell, Side, SmartMagnifyHandler,
    SpellcheckLanguagesHandler, StepHandler, SwipeEdge, SystemContextMenuActionHandler,
    SystemContextMenuBuildHandler, TextAnchor, TextGeometryLine, TextHelp, TextPath, TextShadow,
    TextStr, TextStroke, TouchHandler, Tx, TxHandler, ValueHandler, VirtualFill, VirtualItems,
    VisibleRows, VisibleRowsDetailHandler, VisibleRowsHandler, WakeKey, WheelHandler, anchor_rect,
    anchor_rect_in, auto_grow, canvas, canvas_live, canvas_vector, canvas_vector_fit, canvas_with,
    canvas_with_live, col, col_reverse, edit_access, edit_access_opt, effect, el, grid, hairline,
    icon, lottie, lottie_fit, lottie_static, positioned_text, rich, rich_shared, row, row_reverse,
    rule, secret_edit_access, secret_edit_access_opt, secret_input, spacer, text, text_input,
    text_static,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "test-support", test))]
pub use el::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use file_dialog::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogRequest, FileDialogResult,
    FileDialogs, FileHandle, FileHandleProvider, FileHandleResult, FileHandlesResult, PhotoFilter,
    PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation, SaveFileChoice,
    SaveFileDialogResult, ScriptedFileDialog,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::after_presented::PresentedOutcome;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::capture::{CaptureError, FramePixels, LinearFramePixels};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::presented::FramePresented;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::{PHASES, take_frame_allocations, take_frame_phases, thread_cpu_ms};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::profile::{ThreadCpuMark, thread_cpu_mark, thread_cpu_ns, thread_cpu_since};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::CompletedGpuTime;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::CrossBoundaryCounts;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::DamageFastPathSnapshot;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::DamageWholeReasons;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameFastPaths;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameGate;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameGpuStats;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameObservation;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameStage;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::FrameStageEvent;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::GpuMeta;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::LayerTargetAllocEvent;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::PipelineBuildEvent;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::RemountBlockerCounts;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::RemountFastPathSnapshot;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::StageBoundary;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::UploadFastPathSnapshot;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::UploadRejectCounts;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::WindowFocusEvent;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::WindowKeyEvent;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::stage::damage_area_pct;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use frame::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use gpu::backend::{GpuBackend, describe as describe_gpu};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_os = "windows")]
pub use gpu::dx12_compiler::set_dxc_path;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use gpu::memory::GpuMemoryPolicy;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[doc(hidden)]
pub use gpu::metal::bench::dispatch_overhead as __metal_dispatch_overhead;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use gradient::Gradient;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use growth::{GROWTH, StreamEdge, edge};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use haptics::{Haptic, HapticOutcome, ImpactStrength};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::AnimationControl;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::BUDGET_HEAD_THRESHOLD;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::BlockFormat;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::Blocks;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ColorGamut;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ColorInfo;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::FrameRgba;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::GpuBudget;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::GpuStats;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::HeifError;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::Image;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ImageCache;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ImageError;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ImageFilter;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ImageId;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::ImageLimits;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::Lottie;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieCache;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieCacheConfig;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieCacheStats;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieId;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieStatus;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::LottieUrlPolicy;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::PageImage;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::PdfPreview;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::PdfPreviewError;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::PixelsWrap;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::RasterFormat;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::RasterInfo;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::RgbaError;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SanitizedSvg;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SurfaceFit;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SurfacePlace;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SvgDiagnostic;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SvgDiagnosticKind;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SvgLimits;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::SvgRasterOptions;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::admit_icon_svg;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::downsample_rgba;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::{encode_jpeg_rgb8, encode_png_rgba8, encode_webp_lossless};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::heif_available;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::heif_release;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::probe_raster;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::probe_raster_with_format;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::raster_rgba_contain;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::raster_rgba_cover;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::sanitize_svg;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use image::svg_rgba_with_options;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::chord::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::key_table::{dom_code, dom_key, key_from_dom, physical_key_from_dom};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::keymap::{
    Action, ActionScope, BufferedKey, ChordContinuation, ChordEffect, ChordEvent, ChordMachine,
    ChordState, DEFAULT_CHORD_TIMEOUT_SECS, KeyBinding, KeyBindings, KeyConflict, KeyConflictKind,
    KeyContext, KeyPredicate, KeySequence, Keymap, KeymapError, MAX_PENDING_STROKES, PendingScope,
    StrokeMatch, StrokeRef, fold_ctrl_char, fold_ctrl_char_on, types_character,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::physical_input::{KeyFallback, PhysicalInput};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::pointer_input::{
    PointerButtonEvent, PointerGrab, PointerInput, PointerMode, WheelDelta,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::time::last_input;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use input::window_event::{
    KeyLocation, LogicalKey, NativeKeyCode, PhysicalKey, RawKeyEvent, WindowEvent,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use jump_list::{JumpItem, JumpList, set_jump_list};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use labels::{Label, set_labels};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use latest::Latest;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use lazy::{
    LazyCompleter, LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep, LazyView,
    lazy_el, lazy_state_el,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use login_item::{
    LoginItemError, LoginItemOptions, LoginItemStatus, login_item_status, set_login_item,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use look_up::{LookUpAnchor, LookUpRequest};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use memo::{
    IntoMemoKey, RegionSubscription, RegionToken, RetainedFallbackReason, RetainedKey,
    RetainedRegion, RetainedStats, memo, region, region_with,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use message_dialog::{
    MessageButton, MessageButtonRole, MessageDialog, MessageKind, MessageResult,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
pub use message_dialog::{MessageDialog, MessageResult};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use native_menu::{
    AboutPanel, ErasedMenu, ErasedMenuItem, ErasedMenuItemAction, MenuActionHandler, MenuError,
    MenuItem, MenuItemAction, MenuLocation, StandardEditAction,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use native_view::{
    NativeView,
    NativeViewDraw,
    NativeViewId,
    NativeViewPlacement,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use open_path::{OpenPathError, OpenWithRequest, PathAction, PathRequest, open_path, open_paths_with, reveal_path};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use open_url::instance::{LaunchArgs, release_instance, single_instance, url_schemes};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use open_url::scheme::{
    ClaimUrlScheme, RegisterUrlScheme, RestoreUrlScheme, UrlSchemeError, UrlSchemeHandler,
    UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus, UrlSchemeStatusFuture,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use open_url::{HistoryAction, HistoryRequest, OpenUrlError};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use overlay::options::{
    DisplayId, DisplayTarget, KeyPolicy, NativeDisplayId, OutsideArea, OutsideHoleFrame,
    OverlayCapabilities, OverlayCreated, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, OverlaySupport, PointerEdgePolicy, WaylandSurface,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use overlay::sizing::ContentSizing;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use overlay::wayland_layer::{ExclusiveZone, WaylandLayer};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use overlay::{Availability, CommittedOutcome, OverlayHandle, OverlaySpec, ScreenEdge};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use pixels::Pixels;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::accent::{SystemAccent, system_accent};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_os = "android")]
pub use platform::android;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use platform::android as __android;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_os = "windows")]
pub use platform::app_icon::set_app_icon_resource;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::app_icon::{AppIcon, set_app_icon, set_app_icon_choice};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::desktop_settings::{DesktopSetting, DesktopSettingWatch, desktop_setting};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub use platform::embed;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::foreground::{ForegroundRequest, allow_foreground, bring_window_to_front};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::hour_cycle::system_hour_cycle;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::idle_inhibit::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
/// Pure, clock-injected display-link pacing and post-foreground watchdog state machines
/// (compiled on every target so embedded hosts can drive and unit-test pacing off-device).
pub use rune_present::pacing::ios as pacing;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_os = "ios")]
pub use platform::ios;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::languages::system_languages;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::preferences::{
    Appearance, SystemContrast, last_appearance, leave_preferences_to_app,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::promote_launch_qos;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[doc(hidden)]
pub use platform::scroll_bars::current_runtime_id;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::scroll_bars::{
    ScrollBars, system_scroll_bars, system_scroller_jumps, system_scroller_overlay,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use platform::shortcuts_inhibit::ShortcutsInhibitStatus;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(target_arch = "wasm32")]
pub use platform::web;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
/// Windows: raises this process's threads whose name passes the filter to a priority floor, walking
/// only this process's threads.
#[cfg(target_os = "windows")]
pub use platform::win32::raise_threads;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "devtools", test))]
pub use playground::{Play, Playground, Stage, Step, Story};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::playground::Playground;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[doc(hidden)]
pub use devtools_json_stubs::playground::Playground;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use popup::{
    CommitOrigin, DismissPhase, FrameRetryState, PopupAction, PopupActionSender, PopupAnchorEdge,
    PopupAnchorRect, PopupConstraintAdjustment, PopupContext, PopupDismissReason, PopupEffect,
    PopupEffects, PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHandle,
    PopupHost, PopupId, PopupInputKind, PopupNotification, PopupOutcome, PopupParent,
    PopupPlacement, PopupSerial, PopupSpec, PopupState, PriorCommitOrigin, PriorReposition,
    RepositionPhase, ResolvedPopupPlacement,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use popup_menu::{
    FieldMenuContext, FieldMenuRequest, PopupAnchor, PopupEntry, PopupItem, PopupMenu,
    PopupMenuError, PopupMenuRequest, PopupMenuStyle, SelectionMenuContext, popup_menu_supported,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use power::{PowerEvent, system_idle_time};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(target_arch = "wasm32"))]
pub use present::ThreadedPresenter;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use present::{
    CommittedScene, CompositingMode, DeviceGeneration, FallbackReason, FrameId, HitOutcome,
    HitQuery, HitRegion, HitRejectReason, HitResult, HitTimestampTrust, InlinePresenter,
    LayerContentKey, LayerSample, PatchBatch, PopulatedRange, PresentCadenceStats, PresentEffect,
    PresentEvent, PresentRect, PresentState, PresentedFrame, PresenterConfig, PropertyUpdate,
    ResourceFence, RetainedLayerContent, RetainedLayerDesc, RetainedLayerId, RetainedLayerSpec,
    RetainedTargetBinding, SceneGeneration, ScenePatch, SceneSnapshot, ScrollCommitCorrection,
    StructuralOp, SurfaceGeneration, TargetGeneration, TargetId,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use print::{
    PageOrientation, PaperSize, PrintError, PrintJob, PrintMargins, PrintOptions, PrintOutcome,
    PrintPage, PrintResult, PrintSource, encode_pages_to_pdf, print_pages, print_pdf, print_pixels,
    print_supported,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "desktop-shell"))]
pub use print::{PrintError, PrintJob, PrintOutcome, PrintResult, print_supported};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(target_arch = "wasm32"))]
pub use quit::exit_deadline;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use quit::{
    QuitCleanup, QuitCleanupStatus, QuitReason, fast_exit, fast_exit_hide_after_last, orderly_exit,
    quit_reason, quitting, session_ending, spawn_relaunch,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use raw_window_handle;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use render::gpu_events::{GpuEvent, gpu_ready_instant, on_gpu};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use render::{
    ELEMENT_SHADER_PRELUDE_WGSL, Gpu, GpuLossPolicy, GpuResourceBytes, GpuResourceClass,
    GpuResourceKind, GpuResourceUsage, MAX_BACKDROP_BLURS, PrewarmEffects, RenderTier,
    RendererKind, clear_gpu_adapter_selector, gpu_adapters, prewarm_gpu, prewarm_gpu_on,
    prewarm_gpu_with, set_gpu_adapter_selector, set_gpu_experimental_features, set_gpu_limits,
    set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache, shutdown_gpu, warm_gpu,
    warm_gpu_cache, warm_gpu_with,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "a11y-tree", test))]
pub use rune_a11y;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub mod live {
    pub use rune_core::live::*;
    pub use rune_shape::LiveShape;
}
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_core::{
    BackGestureEvent, BackSwipeEdge, BlendMode, ColorMatrix, DateFieldFormat, DateOrder, DateSep,
    DecimalSymbols, Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity,
    DiagnosticSubsystem, HourCycle, MAX_DIAGNOSTIC_MESSAGE_BYTES, NetworkKind, NetworkStatus,
    Selector, SelectorInvalidator, Weekday, back_gesture, blend_mode, clear_diagnostic_hook, color,
    color_matrix, diagnostic, dirs, env, gradient, growth, hour_cycle, latest, locale, machine,
    marks, network, on_diagnostic, prefs, selector, sync, tap_diagnostics, task, theme, time, tok,
    tracked,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_shape as shape;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_vector as vector;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_vector::{
    Affine2, DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest,
    DotLottieVersion, LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits,
    LottieMarker, LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, MorphPath,
    ResolvedPaint, ShapeSink, Track, TrackActivity, TrackEasing, TrackKey, Transform2D, VectorClip,
    VectorFill, VectorFit, VectorGeometry, VectorGroup, VectorLerp, VectorMatte, VectorMatteMode,
    VectorNode, VectorPaint, VectorPlayer, VectorScene, VectorShape, VectorSink, VectorStep,
    VectorStroke, is_dotlottie_bytes,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "text-edit")]
pub use rune_edit as edit;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub use edit_stub as edit;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_image as image;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
pub use rune_json;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "media")]
pub use rune_media_av as media;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "media")]
pub use rune_media_surface::{
    DisplayGeometry, FrameError, FrameIndex, FrameMemory, FrameRate, FrameStorageKind,
    NativeSurface, RationalTime, SampleAspect, VideoFrame, VideoFrameBuilder, WeakVideoFrame,
    native_surface,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "media")]
pub use rune_media_av::{
    AudioBackend, AudioClip, AudioClipError, AudioClipPlayer, AudioEvent, AudioInputCallback,
    AudioInputConfig, AudioInputDevice, AudioInputError, AudioInputFeeder, AudioInputState,
    AudioInputStream, AudioLoopBounds, AudioMixerOutput, AudioOutput, AudioOutputError,
    AudioOutputSpec, AudioOutputState, AudioPosition, AudioPushError, AudioRenderCallback,
    AudioRenderInfo, AudioTrim, BarrierFailure, BarrierStatus, BeatMarker, ByteStream,
    CallbackPcmSource, ClockError, ClockMode, DEFAULT_FALLBACK_GOP_WINDOW,
    DEFAULT_THUMBNAIL_MAX_SIDE, DecodePriority, DecodeTicket, DecodedThumbnail, FakeMicrophone,
    FakeVoice, FrameBarrier, FrameBudget, FrameClock, FrameKey, FrameRequest, FrameRingCache,
    GopBatch, GopBatchPlan, GopDecodeRequest, GopDecoderFactory, GopDecoderSession, GopIndex,
    GopRange, KeyframeEntry, Level, MAX_THUMBNAIL_DIMENSION, MediaInfo, MediaRequest, MediaSource,
    MediaStream, MicPermission, MixerConfig, MixerError, MixerEvent, MixerEventKind,
    MultiTrackMixer, NeighborWindow, OutputLimiter, PcmWindowSource, PcmWindowStreamer, Player,
    PlayerState, ReadinessKind, ReadinessToken, RealtimeStep, RecordFormat, Recorder,
    RecorderConfig, RecorderState, Recording, SampleFormat, ScrubDirection, ScrubError,
    SeekReceipt, ShuttleConfig, ShuttleEffect, ShuttleEffects, ShuttleEvent, ShuttleRate,
    ShuttleState, ShuttleTransport, SoloMode, StreamingPcmRing, StripBatchStats, StripCancelToken,
    StripSampleCallback, StripSampleEvent, StripScopeId, Thumbnail, ThumbnailAssetId,
    ThumbnailCacheBudget, ThumbnailCacheInsert, ThumbnailCacheKey, ThumbnailCacheStats,
    ThumbnailLayout, ThumbnailPoolConfig, ThumbnailPoolStats, ThumbnailPrecision, ThumbnailQuality,
    ThumbnailRequest, ThumbnailSample, ThumbnailSizeMode, ThumbnailSizeSpec, ThumbnailSlotState,
    ThumbnailStripCache, ThumbnailStripError, ThumbnailStripHandle, ThumbnailStripPool,
    ThumbnailStripRequest, Thumbnails, TimelineClip, TimestampTarget, TokenResolution, TrackConfig,
    TrackHandle, TrackId as AudioTrackId, TrackRole, Video, Voice, VoiceError, VoiceEvent,
    VoiceMic, VoicePushError, VoiceSpeaker, VoiceSpec, VoiceState, WarmupPlan, WaveformBin,
    WaveformBuilder, WaveformConfig, WaveformError, WaveformJob, WaveformLevel, WaveformMipmap,
    WaveformProgress, WaveformState, WindowStreamConfig, list_audio_input_devices,
    plan_gop_batches, probe_media, resolve_thumbnail_layout, step_shuttle,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use rune_motion::{
    Anim, AnimExt, AnimLoop, AnimPlayback, AnimRate, Beat, Blend, Clock, CubicBezier, Curve, Decay,
    Easing, Edge, Effect, Keyframe, Keyframes, LayoutAnim, LoopKind, LoopSpec, ManualClock,
    MotionEvent, NodeId, Phase as PresencePhase, PlaybackClock, PlaybackSample, Presented, PropId,
    Reveal, Sequence, ShadowBeat, ShadowSequence, Spring, SpringPair, Stagger, StaggerFrom,
    StepPosition, TrackId, Transition, Travel, Vec2, Velocity, VelocityTracker, rubber_band,
    rubber_band_clamp, rubber_band_with,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "speech")]
pub mod speech {
    pub use rune_speech::*;
}
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "speech")]
pub use rune_speech::{
    FakeSpeech, FakeUtterance, MAX_UTTERANCE_BYTES, Speech, SpeechError, SpeechEvent,
    SpeechOptions, SpeechState, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "spellcheck")]
pub use rune_spell as spell;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub use spell_stub as spell;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "split")]
pub use rune_split_macro::split;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use runtime::elements::inspect::{
    FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use runtime::gesture_arena::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberId, ArenaMemberStatus,
    ArenaOutput, ArenaPointerEvent, ArenaPointerKind, ArenaResolution, ArenaState, ContactTracker,
    DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer, GestureArena,
    GestureChannel, GestureDominance, LongPressRecognizer, PanAxis, PanRecognizer,
    PinchRotateRecognizer, RecognizerOutput, TapRecognizer,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use runtime::{
    CaretKind, ClickError, Cx, DEFAULT_STATIC_HTML_MAX_BYTES, DISPLAY_FEATURES_ENV, DisplayFeature,
    DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState,
    DuplicateKey, EdrHeadroom, ElementInfo, Env, FrameSnapshot, HelpLook, HighlightAnchor,
    HighlightLayout, HighlightLayoutBatch, HighlightLayoutQuery, ImageMenu, KeyboardCurve,
    LargeContentItem, LayoutSeed, MatchedHandover, MotionElement, Occluder, OverflowKind,
    OverflowWarning, PaintCluster,
    PaintCommand, PaintTextRun, PanicPhase, PanicReport, PasteRequest, Pick, Picked, Pose,
    Provided, ResolvedTextStyle, RoundedBox, Runtime, SceneClock, SelectedText, SelectionChange,
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyJob, SelectionCopyProgress,
    SelectionCopyResult, SelectionCopyStep, SnapshotFrame, StaticHtmlError, StaticHtmlOptions,
    StaticHtmlSnapshot, SystemContextMenuTarget, TextHit, TextLine, TextMark, TextSelection, TitlebarAction,
    TouchHandleAnchor, TouchPhase, TouchSelectionHandle, TouchSelectionKind,
    TouchSelectionSnapshot, UnsupportedPaint, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect, Waker, WheelCurve, commit_generation,
    gesture_arena, is_live_commit, provided, register_thread_rest_hook, register_thread_trim_hook,
    runtime_commit_generation, runtime_slot, runtime_slot_with_trim, scene_clock, scene_focus,
    scene_hover,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[doc(hidden)]
pub use runtime::{child_path, path_segment, scroll_watch_state};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use session_lock::{SessionLockEvent, SessionLockHandle, session_lock_supported};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use shape::{
    Area, DEFAULT_DIAGRAM_PATH_TOLERANCE, DEFAULT_MITER_LIMIT, DiagramPaintKind, DiagramPathKey,
    DiagramPathSpec, DiagramPathTransform, FillRule, Gradient as ShapeGradient, LineCap, LineJoin,
    Path, PathBackendChoice, PathBudget, PathCommand, PathFallbackReason, PathSample, Shape, StrokeStyle,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use share::{Share, ShareError, ShareResult, SharedContent};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use shortcuts::{
    DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, GlobalShortcutEvent, PhysicalKeyCode, Shortcut,
    ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, modifier_keycaps,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use spotlight::{
    SpotlightError, SpotlightItem, spotlight_available, spotlight_delete, spotlight_delete_all,
    spotlight_delete_domain, spotlight_index, spotlight_replace_domain,
    spotlight_replace_domain_then,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use states::{StateAccess, StateRef};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use system_material::{
    MAX_NATIVE_MATERIALS, MacVisualEffectMaterial, MaterialDraw, MaterialFrame, MaterialParams,
    SystemMaterial,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use taskbar::{Taskbar, TaskbarProgress};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use text::{
    ColorSpan, ColumnPolicy, DecorationLine, DecorationStyle, DynamicIconCache, DynamicIconError,
    DynamicIconId, DynamicIconLimits, FontSmoothing, Icon, IconSource, InlineAlign, InlineBox,
    LazyFont, LineHeightMode, LineLayout, LineWidgetHeight, Link, LinkPaint, MiddleFit, MiddleTruncate, OwnedIcon,
    PositionedText, ScriptTag, SmoothingSupport, Span, SpanBox, SpanFamily, SpanStyle,
    SubpixelOrder, TextCase, TextColumns, TextDecoration, TextHighlight,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use theme::Theme;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use time::LocalTime;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use titlebar::{ChromeInsets, Titlebar};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use tok::{Family, OpticalSize, TextStyle};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use tooling::process_age;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use tracked::{Reads, Tracked, TrackedToken, tracked_reads};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "desktop-shell")]
pub use tray::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use user_presence::{UserPresenceError, UserPresenceOptions, UserPresenceResult};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use web_image::{WebImageClip, WebImageDraw};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
/// `wgpu` types for [`Compositor`], [`Frame`] and [`GpuHandle`], so compositors stay on the same
/// `wgpu` version and features Rune built with.
pub mod wgpu {
    pub use crate::gpu::{register_metal_wgsl_compiler, register_wgsl_compiler};
    pub use rune_gpu::*;
}
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use window::display_queue::{DisplayQueueWatch, watch_display_queue};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use window::displays::{DisplayEvent, displays, primary_display_scale};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use window::geometry::WindowGeometry;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use window::heap_trim_test as __heap_trim;
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use window::{
    Attention, ColorScheme, CpuFirst, FrameLanded, KeyboardDispatch, Orientations, PointerDispatch,
    ResizeSync, ScreenEdges, StatusBarStyle, SystemChrome, WideColorBlend, WideColorDepth,
    WindowBackdrop, WindowHandle, spec as windows,
};
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
pub use windows::{
    AnyWindowSpec, Display, LinuxWindowOptions, MacColorSpace, MacTabbingMode, MacWindowOptions,
    ResizeAnchor, ResizeEdge, ResizeEdges, RunOptions, SharedWindowSpec, TransientOutcome,
    TransientParent, WindowOptions, WindowPlacement, WindowSpec, WindowsWindowOptions, open_window,
    scene_window,
};

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
/// Exports the Android JNI entry point (`JNI_OnLoad`) for a Rune app compiled as a `cdylib`.
///
/// Pass your app's entry function (typically `main`). When `dev.rune.RuneView` loads your shared
/// library via `System.loadLibrary`, `JNI_OnLoad` installs logcat forwarding, binds `RuneView`'s
/// native methods with `RegisterNatives`, and registers `entry` to run when `RuneView` initializes.
///
/// Expands to nothing on non-Android targets so the same source compiles on desktop, web and iOS.
/// Safe to invoke from crates with `#![forbid(unsafe_code)]`.
#[macro_export]
macro_rules! android_main {
    ($entry:path) => {
        #[cfg(target_os = "android")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub unsafe extern "system" fn JNI_OnLoad(
                vm: *mut ::std::ffi::c_void,
                _reserved: *mut ::std::ffi::c_void,
            ) -> i32 {
                let entry: fn() = $entry;
                // SAFETY: ART passes a valid `JavaVM*` to `JNI_OnLoad` when loading this library.
                unsafe { $crate::__android::jni_on_load(vm, entry) }
            }
        };
    };
}

#[cfg(test)]
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[cfg(feature = "split")]
extern crate self as rune;

#[cfg(test)]
#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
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
    #[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
    ensure_el_hooks();
}

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
#[doc(hidden)]
#[inline]
pub fn ensure_el_hooks() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(init_rune_el_hooks_cold);
}

#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]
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
    rune_el::hooks::register_perf_warn(rune_el::hooks::PerfWarnHooks {
        live_text_ignored: |site, reason| { #[cfg(debug_assertions)] runtime::tooling_hooks::live_text_ignored(site, reason); #[cfg(not(debug_assertions))] let _ = (site, reason); },
        text_wrap_ignored: |method, site| { #[cfg(debug_assertions)] tooling::perf_warn::text_wrap_ignored(method, site); #[cfg(not(debug_assertions))] let _ = (method, site); },
        virtual_rows_append_broken: |path, site, index, expected, actual| { #[cfg(debug_assertions)] tooling::perf_warn::virtual_rows_append_broken(path, site, index, expected, actual); #[cfg(not(debug_assertions))] let _ = (path, site, index, expected, actual); },
        reveal_selected_on_virtual_rows: |path, site| { #[cfg(debug_assertions)] tooling::perf_warn::reveal_selected_on_virtual_rows(path, site); #[cfg(not(debug_assertions))] let _ = (path, site); },
        memo_key_replaced: |id, existing, site| { #[cfg(debug_assertions)] tooling::perf_warn::memo_key_replaced(id, existing, site); #[cfg(not(debug_assertions))] let _ = (id, existing, site); },
        memo_id_reused: |id, site| { #[cfg(debug_assertions)] tooling::perf_warn::memo_id_reused(id, site); #[cfg(not(debug_assertions))] let _ = (id, site); },
    });
    rune_el::hooks::register_write_png(render::write_png);
    rune_el::hooks::register_text(rune_el::hooks::TextHooks {
        primary_extents: crate::text::primary_extents,
        add_font_checked: crate::text::full_faces::add_font_checked,
        add_static_font_checked: crate::text::full_faces::add_static_font_checked,
    });
    #[cfg(feature = "text-full")]
    rune_el::text::segmenter::register_words_hook(crate::text::segmenter::words);
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    rune_el::hooks::register_macos_shortcut_label(shortcuts::macos_shortcut_label);
    #[cfg(target_arch = "wasm32")]
    rune_el::hooks::register_web(rune_el::hooks::WebHooks {
        safe_area: platform::web::safe_area,
        hover_none: platform::web::hover_none,
        touch_controls: platform::web::touch_controls,
    });
}
