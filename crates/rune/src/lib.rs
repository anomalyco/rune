//! Rune: GPU-rendered Rust UI framework with keyed element trees, Taffy layout, analytic springs,
//! Parley/Windfoil text, native Metal and wgpu backends, overlays, AccessKit accessibility, media,
//! and headless tooling.

#[cfg(all(
    target_arch = "wasm32",
    any(feature = "hot", feature = "native-file-dialog")
))]
compile_error!(
    "web does not support Rune's hot or native-file-dialog features; disable them for wasm32"
);

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
extern crate rune_window as winit;

mod app;
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[path = "tooling/devtools.rs"]
mod devtools;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[allow(dead_code)]
mod devtools_json_stubs {
    #[doc(hidden)]
    pub mod motion_gate {
        /// Vertical thumb geometry attached via `El::data` for observer-driven scrollbars.
        #[doc(hidden)]
        pub struct VerticalThumbMetrics {
            pub min_thumb: f32,
            pub device_pixels: f32,
            pub clear_border: f32,
        }

        pub(crate) mod check {
            pub(crate) mod paint {
                use std::sync::Arc;
                use crate::color::Color;

                #[derive(Clone, Debug, PartialEq)]
                pub(crate) struct GlyphProbe {
                    pub bounds: [f32; 4],
                    pub origins: Arc<[[f32; 2]]>,
                }

                pub(crate) const COLORS: usize = 6;
                pub(crate) const C_FILL: usize = 0;
                pub(crate) const C_BORDER: usize = 1;
                pub(crate) const C_TEXT: usize = 2;
                pub(crate) const C_SHADOW: usize = 3;
                pub(crate) const C_GRADIENT: usize = 4;
                pub(crate) const C_OUTLINE: usize = 5;

                pub(crate) const SIZES: usize = 5;
                pub(crate) const S_RADIUS: usize = 0;
                pub(crate) const S_BORDER: usize = 1;
                pub(crate) const S_BLUR: usize = 2;
                pub(crate) const S_BACKDROP: usize = 3;
                pub(crate) const S_SHADOW: usize = 4;

                #[derive(Clone, Debug, PartialEq)]
                pub(crate) struct Paint {
                    pub colors: [Color; COLORS],
                    pub sizes: [f32; SIZES],
                    pub corners: [f32; 4],
                    pub gradient_end: Color,
                    pub effect: Option<[f32; 4]>,
                    pub image: Option<(u64, u64)>,
                    pub rank: u32,
                    pub intent: u16,
                    pub own_intent: u16,
                    pub instant: bool,
                    pub at_once: u16,
                    pub pointer: [f32; 2],
                    pub exact_px: Option<[f32; 4]>,
                    pub box_px: Option<[f32; 4]>,
                    pub glyph_px: Option<GlyphProbe>,
                }

                pub(crate) fn at_once(_motion: bool, _blur: Option<bool>) -> u16 { 0 }
            }

            #[derive(Clone, Debug, PartialEq)]
            pub(crate) struct FrameMeta {
                pub timestamp_s: f64,
                pub scale: f32,
                pub script_step: Option<String>,
                pub wake_sources: u16,
                pub wake_reason: Option<String>,
                pub wake_deadline_s: Option<f64>,
                pub has_pending_wakes: bool,
                pub animating: bool,
                pub commit_why: u16,
            }

            #[derive(Clone, Copy, Debug)]
            pub(crate) struct NodeMotionProbe {
                pub ancestor_clip: [f32; 4],
                pub eff_opacity: f32,
                pub velocity: [f32; 4],
                pub target_op: f32,
                pub vel_op: f32,
                pub spring_id: u32,
            }

            #[derive(Clone, Debug, PartialEq)]
            pub(crate) struct ScrollSample {
                pub path: String,
                pub offset_y: f32,
                pub max_y: f32,
                pub pinned: bool,
                pub raw_offset_y: f32,
                pub slack_y: f32,
                pub viewport_h: f32,
                pub viewport_rect: [f32; 4],
                pub input_delta_y: f32,
                pub committed_keep_y: f32,
                pub user_scrolling: bool,
                pub painted_thumb: Option<[f32; 4]>,
                pub painted_track: Option<[f32; 4]>,
                pub thumb_spec: Option<(f32, f32, f32)>,
            }
        }
    }

    pub(crate) mod playground {
        use std::convert::Infallible;
        use std::marker::PhantomData;

        pub(crate) const FILTER: &str = "playground-filter";

        #[doc(hidden)]
        pub struct Playground<S>(Infallible, PhantomData<fn(S)>);

        impl<S> Playground<S> {
            #[inline(always)]
            pub(crate) fn is_enabled(&self) -> bool { match self.0 {} }
            #[inline(always)]
            pub(crate) fn into_never<T>(self) -> T { match self.0 {} }
        }

        pub(crate) struct Live<S> {
            never: Infallible,
            pub(crate) played: u64,
            _s: PhantomData<fn(S)>,
        }

        impl<S: 'static> Live<S> {
            #[inline(always)]
            pub(crate) fn states_ref<'a>(&'a self, _: &'a S) -> crate::states::StatesRef<'a> { match self.never {} }
            #[inline(always)]
            pub(crate) fn view(&self, _: &S, _: fn(&S, &mut crate::Cx<S>) -> crate::El, _: &mut crate::Cx<S>, _: (f32, f32)) -> crate::El { match self.never {} }
            #[inline(always)]
            pub(crate) fn states<'a>(&'a mut self, _: &'a mut S) -> crate::states::States<'a> { match self.never {} }
            #[inline(always)]
            pub(crate) fn key_state<'a>(&'a mut self, _: &'a mut S) -> Option<&'a mut S> { match self.never {} }
            #[inline(always)]
            pub(crate) fn stage_hears(&self, _: &S) -> bool { match self.never {} }
            #[inline(always)]
            pub(crate) fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
            #[inline(always)]
            pub(crate) fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
            #[inline(always)]
            pub(crate) fn apply(&mut self, _: f64, _: &mut S) -> bool { match self.never {} }
            #[inline(always)]
            pub(crate) fn typing(&self, _: &S) -> bool { match self.never {} }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Region { List, Stage, Side }

        #[derive(Clone, Debug)]
        pub(crate) enum Request { Trigger(char), Replay, Select(usize) }

        pub(crate) enum Nav {
            Pass,
            Stay,
            Request(Request),
            IntoSide,
            IntoStage,
            Filter,
            OutOfSide,
            SideStep(isize),
        }

        pub(crate) enum Moved {
            Give { region: Region, seen: Option<String> },
            Focus { focus: Option<String>, region: Option<Region> },
            Hold(Region),
            Resume { region: Region, back: Option<String> },
            Slot(bool),
        }

        pub(crate) type Attach<S> = fn(&mut crate::Runtime<S>, Option<Playground<S>>, &crate::AppSpec<S>, Option<Option<String>>, Option<String>, bool) -> Result<(), String>;

        #[inline(always)]
        pub(crate) fn call<X: 'static>(view: fn(&X, &mut crate::Cx<X>) -> crate::El, state: &X, cx: &mut crate::Cx<X>) -> crate::El { view(state, cx) }
        #[inline(always)]
        pub(crate) fn is_stage(_key: &str) -> bool { false }
        #[inline(always)]
        pub(crate) fn window_size_for_stage<S: 'static>(_: &crate::Runtime<S>, _: (f32, f32)) -> Option<(f32, f32)> { None }
        #[inline(always)]
        pub(crate) fn stage_element(_: &[crate::ElementInfo], _: &str) -> Option<usize> { None }
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn arg(argv: &[String], i: &mut usize) -> Option<String> {
            let name = argv.get(*i + 1).filter(|v| !v.starts_with("--")).cloned();
            if name.is_some() { *i += 1; }
            name
        }

        impl crate::Tx {
            pub(crate) fn close_playground(&mut self) {}
            pub(crate) fn toggle_playground(&mut self) {}
        }
    }
}
mod flight;
mod frame;
mod haptics;
mod input;
#[cfg(test)]
mod labels_tests;
mod look_up;
mod native_menu;
mod open_path;
mod open_url;
mod overlay;
mod platform;
mod popup_menu;
mod quit;
mod session_lock;
mod shortcuts;
mod states;
mod system_material;
#[cfg(all(test, target_os = "macos"))]
mod testing;
mod web_image;
mod window;

pub mod a11y;
pub mod app_drag;
pub mod clipboard;
pub mod clock;
pub mod compose;
pub mod credentials;
pub mod desktop_pointer;
pub mod drag_out;
pub mod el;
pub mod file_dialog;
pub mod handoff;
#[cfg(feature = "hot")]
pub mod hot;
pub mod jump_list;
pub mod labels;
pub mod lazy;
pub mod login_item;
pub mod memo;
pub mod message_dialog;
#[cfg(any(feature = "devtools", test))]
pub mod motion_gate;
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[doc(hidden)]
pub use devtools::motion_gate;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[doc(hidden)]
pub use devtools_json_stubs::motion_gate;
pub mod native_view;
#[cfg(any(feature = "devtools", test))]
pub mod playground;
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::playground;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
pub(crate) use devtools_json_stubs::playground;
pub mod popup;
pub mod power;
pub mod present;
pub mod print;
pub mod render;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub mod rewind;
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::rewind;
pub mod runtime;
pub mod share;
pub mod split;
pub mod spotlight;
pub mod taskbar;
pub mod text;
pub mod tooling;
pub mod tray;
pub mod user_presence;

pub(crate) use input::cursor;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use quit::relaunch;
pub(crate) use rune_core::cold;
pub(crate) use rune_gpu as gpu;
pub(crate) use rune_image::pixels;
#[cfg(feature = "media")]
pub(crate) use rune_media::{audio, recorder, video};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use runtime::downcast_scene_windows;
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(unused_imports))]
pub(crate) use runtime::{
    SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows,
};
pub(crate) use tooling::virtual_desktop as desktop;
pub(crate) use window::titlebar;

/// AccessKit's types, for [`El::on_a11y_action`], [`Runtime::accessibility_tree`] and [`Runtime::accessibility_action`].
pub use a11y::AccessibilityLink;
pub use rune_a11y as accesskit;
pub use app::{
    App, AppHandle, CloseResponse, FocusExit, GpuFallback, GpuFallbackStage, IslandHandle,
    IslandMemory, IslandMemorySharing, MAX_SAVED_STATE_BYTES, QuitResponse,
    RemoteNotificationCompletion, RemoteNotificationFetchResult, RuntimeMemory, SavedState,
    SavedStateRuntime, ServiceInput, SharedIslandMemory, SurfaceConfigSummary, WebIsland,
};
pub use app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragPreview, DEFAULT_DRAG_PREVIEW_OPACITY, DragPayload,
    PayloadDragOutcome, PayloadHover, PayloadHoverPhase,
};
pub use clipboard::{
    ClipboardContent, ClipboardImage, ClipboardOffer, ClipboardReadKind, ClipboardReadRequest,
    ClipboardSubscription, ClipboardWrite, CopyError, CopyImageError, SecretCopy, SecretState,
    WebFile,
};
pub use clock::ClockChangeKind;
pub use color::{Color, hex, oklch, oklch_mapped, oklch_wide, oklcha, oklcha_mapped, oklcha_wide};
pub use compose::{
    Compositor, EffectCompositor, EffectPainter, EffectRegistry, EffectSlot, Frame, GpuHandle,
    OffscreenUpdate, PaintBuffers, PaintFrame, ScaledPaint, StatelessCompositor,
};
pub use desktop_pointer::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
    desktop_pointer_supported, observe_desktop_pointer,
};
pub use drag_out::{DragImage, DragItem, DragOperation, DragOperations, DragOutcome, PromisedFile};
pub use edit::{
    Block, BudgetScope, Caret, Clause, CodeBlockStyle, DisplayMap, DisplaySpan, HtmlImage,
    HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL, Ime, InputBudget, Key, KeyEvent, KeyModifierState,
    KeySide, LengthUnit, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, Mark, MarkRange, MediaKey, Modifier,
    Mods, ParagraphInfo, QuoteStyle, RichStyle, SecretInput, SecretString, SecretVisibility,
    TextEdit, TextReplacement, TextSubstitutions,
};
pub use el::MultiCaretClick;
#[doc(hidden)]
pub use el::PathBind;
pub use el::layout_watch::{IntersectionEntry, IntersectionSpec, ScrollPos, ScrollSource};
pub use el::motion::{MAX_MOTION_BLUR_RADIUS, MotionBlur, MotionIntent};
pub use el::{
    A11yActionHandler, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, Align,
    AlignContent, Anchor, AnyPressHandler, AutoComplete, Autofill, BackdropBlur, BoolHandler,
    ButtonHandler, CaretStyle, Current, Cursor, CursorImage, Cycle, Direction, DotCycle,
    DotCycleDot, Drag, DragAutoScroll, DragEndHandler, DragHandler, DragPayloadHandler,
    DragPreviewHandler, DropDescription, DropDescriptionKind, DropFeedback, DropFileHandlesHandler,
    DropFilesHandler, DropInfo, DropTextHandler, EditLens, El, ElementShader, EnterKeyHint,
    EscapeBand, FieldMenuBuildHandler, FieldMenuPickHandler, FileDragId, GestureArenaHandler,
    GridAutoFlow, GridRow, GridSection, GridSectionItem, GridTrack, GrowthSpec, HasPopup, HelpKey,
    ImePurpose, InlineIcon, InlineImage, InlineTextStr, InputCopyHandler, InputMode,
    InputPasteHandler, InputPress, InputPressHandler, IntoPressHandler, IntoTextStr, JustifyItems,
    JustifySelf, KeyHandler, KeyboardDismissMode, LargeContentSpec, LayoutHandler, LineFill,
    LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, LiveRegion,
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, MagnifyHandler,
    OptionAsAlt, Orientation, Outline, OverlayTarget, OverscrollBehavior, PasteContentHandler,
    PasteHandler, PayloadDragEndHandler, PayloadDragStartHandler, PayloadDropHandler,
    PayloadHoverHandler, Phase, PhysicalInputHandler, PillPressHandler, PillStyle, PointerEvent,
    PointerHandler, PointerKind, PointerMetrics, PointerPress, PressActivation, RadialRadius,
    RevealUnit, RotateHandler, ScaleMode, ScreenScale, ScrollAnchor, ScrollBoolHandler, ScrollFade,
    ScrollFling, ScrollGlide, ScrollSnapAlign, ScrollSnapAxis, ScrollSnapHandler, ScrollSnapStop,
    ScrollSnapType, ScrollSpec, SelectionChangeHandler, SelectionMenuBuildHandler,
    SelectionMenuPickHandler, SelectionStyle, ShaderPending, ShaderSpec,
    ShaderStatus, ShaderUniforms, Shadow, SharedSpans, Shell, Side, SmartMagnifyHandler,
    SpellcheckLanguagesHandler, StepHandler, SwipeEdge, SystemContextMenuActionHandler,
    SystemContextMenuBuildHandler, TextAnchor, TextGeometryLine, TextHelp, TextPath, TextShadow,
    TextStr, TextStroke, TouchHandler, Tx, TxHandler, ValueHandler, VirtualFill, VirtualItems,
    VisibleRows,
    VisibleRowsDetailHandler, VisibleRowsHandler, WakeKey, WheelHandler, anchor_rect,
    anchor_rect_in, auto_grow, canvas, canvas_live, canvas_vector, canvas_vector_fit, canvas_with,
    canvas_with_live, col, col_reverse, edit_access, edit_access_opt, effect, el, grid, hairline,
    icon, lottie, lottie_fit, lottie_static, positioned_text, rich, rich_shared, row, row_reverse,
    rule, secret_edit_access, secret_edit_access_opt, secret_input, spacer, text, text_input,
    text_static,
};
#[cfg(feature = "test-support")]
pub use el::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
pub use file_dialog::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogRequest, FileDialogResult,
    FileDialogs, FileHandle, FileHandleProvider, FileHandleResult, FileHandlesResult, PhotoFilter,
    PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation, SaveFileChoice,
    SaveFileDialogResult, ScriptedFileDialog,
};
pub use frame::after_presented::PresentedOutcome;
pub use frame::capture::{CaptureError, FramePixels, LinearFramePixels};
pub use frame::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip};
pub use frame::presented::FramePresented;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::{PHASES, take_frame_allocations, take_frame_phases, thread_cpu_ms};
pub use frame::profile::{ThreadCpuMark, thread_cpu_mark, thread_cpu_ns, thread_cpu_since};
pub use frame::stage::CompletedGpuTime;
pub use frame::stage::CrossBoundaryCounts;
pub use frame::stage::DamageFastPathSnapshot;
pub use frame::stage::DamageWholeReasons;
pub use frame::stage::FrameFastPaths;
pub use frame::stage::FrameGate;
pub use frame::stage::FrameGpuStats;
pub use frame::stage::FrameObservation;
pub use frame::stage::FrameStage;
pub use frame::stage::FrameStageEvent;
pub use frame::stage::GpuMeta;
pub use frame::stage::LayerTargetAllocEvent;
pub use frame::stage::PipelineBuildEvent;
pub use frame::stage::RemountBlockerCounts;
pub use frame::stage::RemountFastPathSnapshot;
pub use frame::stage::StageBoundary;
pub use frame::stage::UploadFastPathSnapshot;
pub use frame::stage::UploadRejectCounts;
pub use frame::stage::WindowFocusEvent;
pub use frame::stage::WindowKeyEvent;
pub use frame::stage::damage_area_pct;
pub use frame::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
pub use gpu::backend::{GpuBackend, describe as describe_gpu};
#[cfg(target_os = "windows")]
pub use gpu::dx12_compiler::set_dxc_path;
pub use gpu::memory::GpuMemoryPolicy;
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[doc(hidden)]
pub use gpu::metal::bench::dispatch_overhead as __metal_dispatch_overhead;
pub use gradient::Gradient;
pub use growth::{GROWTH, StreamEdge, edge};
pub use haptics::{Haptic, HapticOutcome, ImpactStrength};
pub use image::AnimationControl;
pub use image::BUDGET_HEAD_THRESHOLD;
pub use image::BlockFormat;
pub use image::Blocks;
pub use image::ColorGamut;
pub use image::ColorInfo;
pub use image::FrameRgba;
pub use image::GpuBudget;
pub use image::GpuStats;
pub use image::HeifError;
pub use image::Image;
pub use image::ImageCache;
pub use image::ImageError;
pub use image::ImageFilter;
pub use image::ImageId;
pub use image::ImageLimits;
pub use image::Lottie;
pub use image::LottieCache;
pub use image::LottieCacheConfig;
pub use image::LottieCacheStats;
pub use image::LottieId;
pub use image::LottieStatus;
pub use image::LottieUrlPolicy;
pub use image::PageImage;
pub use image::PdfPreview;
pub use image::PdfPreviewError;
pub use image::PixelsWrap;
pub use image::RasterFormat;
pub use image::RasterInfo;
pub use image::RgbaError;
pub use image::SanitizedSvg;
pub use image::SurfaceFit;
pub use image::SurfacePlace;
pub use image::SvgDiagnostic;
pub use image::SvgDiagnosticKind;
pub use image::SvgLimits;
pub use image::SvgRasterOptions;
pub use image::admit_icon_svg;
pub use image::downsample_rgba;
pub use image::{encode_jpeg_rgb8, encode_webp_lossless};
pub use image::heif_available;
pub use image::heif_release;
pub use image::probe_raster;
pub use image::probe_raster_with_format;
pub use image::raster_rgba_contain;
pub use image::raster_rgba_cover;
pub use image::sanitize_svg;
pub use image::svg_rgba_with_options;
pub use input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
pub use input::chord::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
pub use input::key_table::{dom_code, dom_key, key_from_dom, physical_key_from_dom};
pub use input::keymap::{
    Action, ActionScope, BufferedKey, ChordContinuation, ChordEffect, ChordEvent, ChordMachine,
    ChordState, DEFAULT_CHORD_TIMEOUT_SECS, KeyBinding, KeyBindings, KeyConflict, KeyConflictKind,
    KeyContext, KeyPredicate, KeySequence, Keymap, KeymapError, MAX_PENDING_STROKES, PendingScope,
    StrokeMatch, StrokeRef, fold_ctrl_char, fold_ctrl_char_on, types_character,
};
pub use input::physical_input::{KeyFallback, PhysicalInput};
pub use input::pointer_input::{
    PointerButtonEvent, PointerGrab, PointerInput, PointerMode, WheelDelta,
};
pub use input::time::last_input;
pub use input::window_event::{
    KeyLocation, LogicalKey, NativeKeyCode, PhysicalKey, RawKeyEvent, WindowEvent,
};
pub use jump_list::{JumpItem, JumpList, set_jump_list};
pub use labels::{Label, set_labels};
pub use latest::Latest;
pub use lazy::{
    LazyCompleter, LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep, LazyView,
    lazy_el, lazy_state_el,
};
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
pub use login_item::{
    LoginItemError, LoginItemOptions, LoginItemStatus, login_item_status, set_login_item,
};
pub use look_up::{LookUpAnchor, LookUpRequest};
pub use memo::{
    IntoMemoKey, RegionSubscription, RegionToken, RetainedFallbackReason, RetainedKey,
    RetainedRegion, RetainedStats, memo, region, region_with,
};
pub use message_dialog::{
    MessageButton, MessageButtonRole, MessageDialog, MessageKind, MessageResult,
};
pub use native_menu::{
    AboutPanel, MenuError, MenuItem, MenuItemAction, MenuLocation, StandardEditAction,
};
pub use native_view::{
    NativeView,
    NativeViewDraw,
    NativeViewId,
    NativeViewPlacement,
};
pub use open_path::{OpenPathError, PathAction, PathRequest, open_path, reveal_path};
pub use open_url::instance::{LaunchArgs, release_instance, single_instance, url_schemes};
pub use open_url::scheme::{
    ClaimUrlScheme, RegisterUrlScheme, RestoreUrlScheme, UrlSchemeError, UrlSchemeHandler,
    UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus, UrlSchemeStatusFuture,
};
pub use open_url::{HistoryAction, HistoryRequest, OpenUrlError};
pub use overlay::options::{
    DisplayId, DisplayTarget, KeyPolicy, NativeDisplayId, OutsideArea, OutsideHoleFrame,
    OverlayCapabilities, OverlayCreated, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, OverlaySupport, PointerEdgePolicy, WaylandSurface,
};
pub use overlay::sizing::ContentSizing;
pub use overlay::wayland_layer::{ExclusiveZone, WaylandLayer};
pub use overlay::{Availability, CommittedOutcome, OverlayHandle, OverlaySpec, ScreenEdge};
pub use pixels::Pixels;
pub use platform::accent::{SystemAccent, system_accent};
#[cfg(target_os = "android")]
pub use platform::android;
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use platform::android as __android;
#[cfg(target_os = "windows")]
pub use platform::app_icon::set_app_icon_resource;
pub use platform::app_icon::{AppIcon, set_app_icon, set_app_icon_choice};
pub use platform::desktop_settings::{DesktopSetting, DesktopSettingWatch, desktop_setting};
#[cfg(any(target_vendor = "apple", target_os = "android", desktop_embed))]
pub use platform::embed;
pub use platform::foreground::{ForegroundRequest, allow_foreground, bring_window_to_front};
pub use platform::hour_cycle::system_hour_cycle;
pub use platform::idle_inhibit::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};
/// Pure, clock-injected display-link pacing and post-foreground watchdog state machines
/// (compiled on every target so embedded hosts can drive and unit-test pacing off-device).
pub use rune_present::pacing::ios as pacing;
#[cfg(target_os = "ios")]
pub use platform::ios;
pub use platform::languages::system_languages;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use platform::macos::{appearance as macos_appearance, panel_bridge as macos_panel_bridge};
pub use platform::preferences::{
    Appearance, SystemContrast, last_appearance, leave_preferences_to_app,
};
pub use platform::promote_launch_qos;
#[doc(hidden)]
pub use platform::scroll_bars::current_runtime_id;
pub use platform::scroll_bars::{
    ScrollBars, system_scroll_bars, system_scroller_jumps, system_scroller_overlay,
};
pub use platform::shortcuts_inhibit::ShortcutsInhibitStatus;
#[cfg(target_arch = "wasm32")]
pub use platform::web;
/// Windows: raises this process's threads whose name passes the filter to a priority floor, walking
/// only this process's threads.
#[cfg(target_os = "windows")]
pub use platform::win32::raise_threads;
#[cfg(any(feature = "devtools", test))]
pub use playground::{Play, Playground, Stage, Step, Story};
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
pub(crate) use devtools::playground::Playground;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
#[doc(hidden)]
pub use devtools_json_stubs::playground::Playground;
pub use popup::{
    CommitOrigin, DismissPhase, FrameRetryState, PopupAction, PopupActionSender, PopupAnchorEdge,
    PopupAnchorRect, PopupConstraintAdjustment, PopupContext, PopupDismissReason, PopupEffect,
    PopupEffects, PopupEvent, PopupFallbackReason, PopupGrabPolicy, PopupGravity, PopupHandle,
    PopupHost, PopupId, PopupInputKind, PopupNotification, PopupOutcome, PopupParent,
    PopupPlacement, PopupSerial, PopupSpec, PopupState, PriorCommitOrigin, PriorReposition,
    RepositionPhase, ResolvedPopupPlacement,
};
pub use popup_menu::{
    FieldMenuContext, FieldMenuRequest, PopupAnchor, PopupEntry, PopupItem, PopupMenu,
    PopupMenuError, PopupMenuRequest, PopupMenuStyle, SelectionMenuContext, popup_menu_supported,
};
pub use power::{PowerEvent, system_idle_time};
#[cfg(not(target_arch = "wasm32"))]
pub use present::ThreadedPresenter;
pub use present::{
    CommittedScene, CompositingMode, DeviceGeneration, FallbackReason, FrameId, HitOutcome,
    HitQuery, HitRegion, HitRejectReason, HitResult, HitTimestampTrust, InlinePresenter,
    LayerContentKey, LayerSample, PatchBatch, PopulatedRange, PresentCadenceStats, PresentEffect,
    PresentEvent, PresentRect, PresentState, PresentedFrame, PresenterConfig, PropertyUpdate,
    ResourceFence, RetainedLayerContent, RetainedLayerDesc, RetainedLayerId, RetainedLayerSpec,
    RetainedTargetBinding, SceneGeneration, ScenePatch, SceneSnapshot, ScrollCommitCorrection,
    StructuralOp, SurfaceGeneration, TargetGeneration, TargetId,
};
pub use print::{
    PageOrientation, PaperSize, PrintError, PrintJob, PrintMargins, PrintOptions, PrintOutcome,
    PrintPage, PrintResult, PrintSource, encode_pages_to_pdf, print_pages, print_pdf, print_pixels,
    print_supported,
};
#[cfg(not(target_arch = "wasm32"))]
pub use quit::exit_deadline;
pub use quit::{
    QuitCleanup, QuitCleanupStatus, QuitReason, fast_exit, fast_exit_hide_after_last, orderly_exit,
    quit_reason, quitting, session_ending, spawn_relaunch,
};
pub use raw_window_handle;
pub use render::gpu_events::{GpuEvent, gpu_ready_instant, on_gpu};
pub use render::{
    ELEMENT_SHADER_PRELUDE_WGSL, Gpu, GpuLossPolicy, GpuResourceBytes, GpuResourceClass,
    GpuResourceKind, GpuResourceUsage, MAX_BACKDROP_BLURS, PrewarmEffects, RenderTier,
    RendererKind, prewarm_gpu, prewarm_gpu_on, prewarm_gpu_with, set_gpu_experimental_features,
    set_gpu_limits, set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache,
    shutdown_gpu, warm_gpu, warm_gpu_cache, warm_gpu_with,
};
pub use rune_core::{
    Affine2, BackGestureEvent, BackSwipeEdge, BlendMode, ColorMatrix, Diagnostic, DiagnosticCode,
    DiagnosticGuard, DiagnosticSeverity, DiagnosticSubsystem, DotLottieAnimationInfo,
    DotLottieArchive, DotLottieLimits, DotLottieManifest, DotLottieVersion, HourCycle,
    LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits, LottieMarker,
    LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, MAX_DIAGNOSTIC_MESSAGE_BYTES,
    MorphPath, NetworkKind, NetworkStatus, ResolvedPaint, Selector, SelectorInvalidator, ShapeSink,
    Track, TrackActivity, TrackEasing, TrackKey, Transform2D, VectorClip, VectorFill, VectorFit,
    VectorGeometry, VectorGroup, VectorLerp, VectorMatte, VectorMatteMode, VectorNode, VectorPaint,
    VectorPlayer, VectorScene, VectorShape, VectorSink, VectorStep, VectorStroke, back_gesture,
    blend_mode, clear_diagnostic_hook, color, color_matrix, diagnostic, dirs, env, gradient,
    growth, is_dotlottie_bytes, latest, live, machine, marks, network, on_diagnostic, prefs,
    selector, shape, sync, tap_diagnostics, task, theme, time, tok, tracked, vector,
};
pub use rune_edit as edit;
pub use rune_image as image;
#[cfg(feature = "media")]
pub use rune_media::{
    AudioBackend, AudioClip, AudioClipError, AudioClipPlayer, AudioEvent, AudioInputCallback,
    AudioInputConfig, AudioInputDevice, AudioInputError, AudioInputFeeder, AudioInputState,
    AudioInputStream, AudioLoopBounds, AudioOutput, AudioOutputError, AudioOutputSpec,
    AudioOutputState, AudioPosition, AudioPushError, AudioRenderCallback, AudioRenderInfo,
    AudioTrim, ByteStream, FakeMicrophone, Level, MediaInfo, MediaRequest, MediaSource,
    MediaStream, MicPermission, NativeSurface, Player, PlayerState, RecordFormat, Recorder,
    RecorderConfig, RecorderState, Recording, SampleFormat, Thumbnail, ThumbnailPrecision,
    ThumbnailRequest, Thumbnails, Video, list_audio_input_devices, native_surface, probe_media,
};
pub use rune_motion::{
    Anim, AnimExt, AnimLoop, AnimPlayback, AnimRate, Beat, Blend, Clock, CubicBezier, Curve, Decay,
    Easing, Edge, Effect, Keyframe, Keyframes, LayoutAnim, LoopKind, LoopSpec, ManualClock,
    MotionEvent, NodeId, Phase as PresencePhase, PlaybackClock, PlaybackSample, Presented, PropId,
    Reveal, Sequence, ShadowBeat, ShadowSequence, Spring, SpringPair, Stagger, StaggerFrom,
    StepPosition, TrackId, Transition, Travel, Vec2, Velocity, VelocityTracker, rubber_band,
    rubber_band_clamp, rubber_band_with,
};
#[cfg(feature = "speech")]
pub mod speech {
    pub use rune_speech::*;
}
#[cfg(feature = "speech")]
pub use rune_speech::{
    FakeSpeech, FakeUtterance, MAX_UTTERANCE_BYTES, Speech, SpeechError, SpeechEvent,
    SpeechOptions, SpeechState, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
pub use rune_spell as spell;
#[cfg(feature = "split")]
pub use rune_split_macro::split;
pub use runtime::elements::inspect::{
    FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage,
};
pub use runtime::gesture_arena::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberId, ArenaMemberStatus,
    ArenaOutput, ArenaPointerEvent, ArenaPointerKind, ArenaResolution, ArenaState, ContactTracker,
    DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer, GestureArena,
    GestureChannel, GestureDominance, LongPressRecognizer, PanAxis, PanRecognizer,
    PinchRotateRecognizer, RecognizerOutput, TapRecognizer,
};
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
    StaticHtmlSnapshot, SystemContextMenuTarget, TextLine, TextMark, TextSelection, TitlebarAction,
    TouchHandleAnchor, TouchPhase, TouchSelectionHandle, TouchSelectionKind,
    TouchSelectionSnapshot, UnsupportedPaint, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect, Waker, WheelCurve, commit_generation,
    gesture_arena, is_live_commit, provided, register_thread_rest_hook, register_thread_trim_hook,
    runtime_commit_generation, runtime_slot, runtime_slot_with_trim, scene_clock, scene_focus,
    scene_hover, scene_window,
};
#[doc(hidden)]
pub use runtime::{child_path, path_segment, scroll_watch_state};
pub use session_lock::{SessionLockEvent, SessionLockHandle, session_lock_supported};
pub use shape::{
    Area, DEFAULT_DIAGRAM_PATH_TOLERANCE, DEFAULT_MITER_LIMIT, DiagramPaintKind, DiagramPathKey,
    DiagramPathSpec, DiagramPathTransform, FillRule, Gradient as ShapeGradient, LineCap, LineJoin,
    Path, PathBackendChoice, PathBudget, PathCommand, PathFallbackReason, PathSample, Shape, StrokeStyle,
};
pub use share::{Share, ShareError, ShareResult, SharedContent};
pub use shortcuts::{
    DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, GlobalShortcutEvent, PhysicalKeyCode, Shortcut,
    ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, modifier_keycaps,
};
pub use spotlight::{
    SpotlightError, SpotlightItem, spotlight_available, spotlight_delete, spotlight_delete_all,
    spotlight_delete_domain, spotlight_index, spotlight_replace_domain,
    spotlight_replace_domain_then,
};
pub use states::{StateAccess, StateRef};
pub use system_material::{
    MAX_NATIVE_MATERIALS, MacVisualEffectMaterial, MaterialDraw, MaterialFrame, MaterialParams,
    SystemMaterial,
};
pub use taskbar::{Taskbar, TaskbarProgress};
pub use text::{
    ColorSpan, ColumnPolicy, DecorationLine, DecorationStyle, DynamicIconCache, DynamicIconError,
    DynamicIconId, DynamicIconLimits, FontSmoothing, Icon, IconSource, InlineAlign, InlineBox,
    LazyFont, LineHeightMode, LineLayout, LineWidgetHeight, Link, LinkPaint, MiddleFit, MiddleTruncate, OwnedIcon,
    PositionedText, ScriptTag, SmoothingSupport, Span, SpanBox, SpanFamily, SpanStyle,
    SubpixelOrder, TextCase, TextColumns, TextDecoration, TextHighlight,
};
pub use theme::Theme;
pub use time::LocalTime;
pub use titlebar::{ChromeInsets, Titlebar};
pub use tok::{Family, OpticalSize, TextStyle};
pub use tooling::{
    AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, FnFrameSink, FrameSink,
    GpuFrameRequest, GpuFrameSink, RELAUNCH_DROPS, capture_color_info, extra_args, frame_sink_fn,
    is_headless, process_age, run, run_windows, run_windows_with, run_windows_with_args,
    run_windows_with_cpu_first, run_with, set_app_id, try_run_windows_with,
    try_run_windows_with_args, try_run_windows_with_args_report, try_run_windows_with_cpu_first,
    try_run_windows_with_report, without_relaunch_drops,
};
pub use tracked::{Reads, Tracked, TrackedToken, tracked_reads};
pub use tray::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};
pub use user_presence::{UserPresenceError, UserPresenceOptions, UserPresenceResult};
pub use web_image::{WebImageClip, WebImageDraw};
/// `wgpu` types for [`Compositor`], [`Frame`] and [`GpuHandle`], so compositors stay on the same
/// `wgpu` version and features Rune built with.
pub use rune_gpu as wgpu;
pub use window::display_queue::{DisplayQueueWatch, watch_display_queue};
pub use window::displays::{DisplayEvent, displays, primary_display_scale};
pub use window::geometry::WindowGeometry;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use window::heap_trim_test as __heap_trim;
pub use window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
pub use window::{
    Attention, ColorScheme, CpuFirst, FrameLanded, KeyboardDispatch, Orientations, PointerDispatch,
    ResizeSync, ScreenEdges, StatusBarStyle, SystemChrome, WideColorBlend, WideColorDepth,
    WindowBackdrop, WindowHandle, spec as windows,
};
pub use windows::{
    AnyWindowSpec, Display, LinuxWindowOptions, MacColorSpace, MacTabbingMode, MacWindowOptions,
    ResizeAnchor, ResizeEdge, ResizeEdges, RunOptions, SharedWindowSpec, TransientOutcome,
    TransientParent, WindowOptions, WindowPlacement, WindowSpec, WindowsWindowOptions, open_window,
};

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
#[cfg(feature = "split")]
extern crate self as rune;

#[cfg(test)]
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
