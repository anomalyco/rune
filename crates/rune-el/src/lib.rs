//! Element trees ([`El`]), transactions ([`Tx`]), view contexts ([`Cx`]), memoization, and pure
//! POD specifications for Rune, decoupled from GPU, rendering, media, and windowing backends.

#![deny(unsafe_code)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[doc(hidden)] pub mod a11y;
#[doc(hidden)] pub mod app_drag;
#[doc(hidden)] pub mod auth_session;
#[doc(hidden)] pub mod chrome;
#[doc(hidden)] pub mod clipboard;
#[doc(hidden)] pub mod drag_image;
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)] pub mod edit_stub;
#[doc(hidden)] pub mod el;
#[doc(hidden)] pub mod file_dialog;
#[doc(hidden)] pub mod flight;
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod haptics;
#[doc(hidden)] pub mod hooks;
#[doc(hidden)] pub mod input;
#[doc(hidden)] pub mod labels;
#[doc(hidden)] pub mod look_up;
#[doc(hidden)] pub mod memo;
#[doc(hidden)] pub mod open_path;
#[doc(hidden)] pub mod open_url;
#[doc(hidden)] pub mod pay;
#[doc(hidden)] pub mod playground;
#[doc(hidden)] pub mod popup_menu;
#[doc(hidden)] pub mod present;
#[doc(hidden)] pub mod quit;
#[doc(hidden)] pub mod rewind;
#[doc(hidden)] pub mod runtime;
#[doc(hidden)] pub mod runtime_pods;
#[doc(hidden)] pub mod share;
#[doc(hidden)] pub mod shortcuts;
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)] pub mod spell_stub;
#[doc(hidden)] pub mod states;
#[doc(hidden)] pub mod system_material;
#[doc(hidden)] pub mod user_presence;
#[doc(hidden)] pub mod web_image;
#[doc(hidden)] pub mod window;

#[doc(hidden)]
pub mod app {
    pub use rune_core::rest_hooks::window_request_order;
}
#[doc(hidden)]
pub mod clock {
    pub use rune_core::clock_conv::{
        system_time_to_unix_ns, unix_ms_to_unix_ns, unix_ns_to_system_time, unix_ns_to_unix_ms,
    };
}
#[doc(hidden)]
pub mod native_menu {
    #[inline]
    pub fn normalize_access_key(key: char) -> Option<char> {
        (!key.is_control() && !key.is_whitespace() && key != '&').then_some(key)
    }
}
#[doc(hidden)]
pub mod platform {
    pub mod languages {
        #[inline]
        pub fn cached() -> &'static [String] { crate::hooks::cached_languages() }
    }
    pub mod hour_cycle {
        #[inline]
        pub fn cached() -> rune_core::HourCycle { crate::hooks::cached_hour_cycle() }
    }
    pub mod scroll_bars {
        pub use rune_core::system_prefs::{ScrollBars, SystemScrollBars};
        #[inline]
        pub fn scoped() -> Option<SystemScrollBars> { crate::hooks::scoped_scroll_bars() }
    }
    pub mod preferences {
        pub use rune_core::system_prefs::{SystemContrast, sanitize_double_click_interval};
    }
    #[cfg(target_arch = "wasm32")]
    pub mod web {
        #[inline]
        pub fn safe_area() -> [f32; 4] { crate::hooks::web_safe_area() }
        #[inline]
        pub fn hover_none() -> bool { crate::hooks::web_hover_none() }
        #[inline]
        pub fn touch_controls() -> bool { crate::hooks::web_touch_controls() }
    }
}
#[doc(hidden)]
pub mod render {
    pub use rune_core::Blend;
    pub use rune_core::gpu_resources::{GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage};
    pub use rune_core::renderer_kind::{BackdropBlurBatching, BlurPolicy, RenderTier, RendererKind};
    pub use rune_paint::{Instance, Kind, invert_affine_2x3, pack_fade};
    pub mod layer_blur {
        pub const MAX_SIGMA: f32 = rune_paint::MAX_LAYER_BLUR_SIGMA;
    }
}
#[doc(hidden)]
pub mod tooling {
    pub mod perf_warn {
        #[cfg(debug_assertions)]
        pub use crate::hooks::text_align_ignored;
        pub use crate::hooks::{
            live_text_ignored, reveal_selected_on_virtual_rows, text_wrap_ignored,
            memo_id_reused, memo_key_replaced, virtual_rows_append_broken,
        };
    }
}

pub(crate) use input::cursor;
pub(crate) use rune_core::cold;
pub(crate) use rune_image::pixels;
pub(crate) use rune_transfer::drag_out;
pub(crate) use window::titlebar;

#[cfg(feature = "text-edit")]
pub use rune_edit as edit;
#[cfg(not(feature = "text-edit"))]
#[doc(hidden)]
pub use edit_stub as edit;
pub use rune_image as image;
#[cfg(feature = "spellcheck")]
pub use rune_spell as spell;
#[cfg(not(feature = "spellcheck"))]
#[doc(hidden)]
pub use spell_stub as spell;
#[doc(hidden)]
pub mod text {
    pub use rune_text_types::*;
    pub type BareIcon = rune_text_types::BareIcon<rune_image::pixels::Pixels>;
    pub type PillChip = rune_text_types::PillChip<rune_image::pixels::Pixels>;
    pub type TextInput<'a> = rune_text_types::TextInput<'a, rune_image::pixels::Pixels>;

    #[inline]
    pub fn shape_key(
        text: &str,
        spans: &[Span],
        style: rune_core::tok::TextStyle,
        scale: f32,
        wrap_anywhere: bool,
        pills: &[PillChip],
    ) -> u64 {
        rune_text_types::hash::shape_key(text, spans, style, scale, wrap_anywhere, pills)
    }
}

pub mod live {
    pub use rune_core::live::*;
    pub use rune_shape::LiveShape;
}
pub use rune_core::{
    BackGestureEvent, BackSwipeEdge, BackdropBlurBatching, BlendMode, BlurPolicy, Color, ColorMatrix, DateFieldFormat, DateOrder,
    DateSep, DecimalSymbols, Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity,
    DiagnosticSubsystem, GpuResourceUsage, Gradient, HourCycle, InputConversionMode, InputSource, NetworkKind, NetworkStatus,
    RenderTier, RendererKind, Selector, SelectorInvalidator, Waker, Weekday, back_gesture,
    blend_mode, color, color_matrix, diagnostic, dirs, env, gradient, growth, hex, hour_cycle,
    input_source, latest, locale, machine, marks, network, oklch, oklch_mapped, oklch_wide, oklcha,
    oklcha_mapped, oklcha_wide, prefs, selector, sync, task, theme, time, tok, tracked,
};
pub use rune_shape as shape;
pub use rune_vector as vector;
pub use rune_vector::{
    Affine2, DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest,
    DotLottieVersion, LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits,
    LottieMarker, LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, MorphPath,
    ResolvedPaint, ShapeSink, Track, TrackActivity, TrackEasing, TrackKey, Transform2D, VectorClip,
    VectorFill, VectorFit, VectorGeometry, VectorGroup, VectorLerp, VectorMatte, VectorMatteMode,
    VectorNode, VectorPaint, VectorPlayer, VectorScene, VectorShape, VectorSink, VectorStep,
    VectorStroke, is_dotlottie_bytes,
};
pub use rune_core::system_prefs::{ScrollBars, ShortcutsInhibitStatus, SystemAccent, SystemContrast};
pub use rune_image::{
    AnimationControl, ColorInfo, Image, ImageCache, ImageError, ImageFilter, ImageLimits, Pixels, PixelsWrap, SurfaceFit, SurfacePlace,
};
pub use rune_motion::{
    Anim, AnimExt, AnimLoop, AnimPlayback, AnimRate, Beat, Blend, Clock, CubicBezier, Curve, Decay,
    Easing, Edge, Effect, FlingRule, Keyframe, Keyframes, LayoutAnim, LoopKind, LoopSpec, ManualClock,
    MotionEvent, NodeId, Phase as PresencePhase, PlaybackClock, PlaybackSample, Presented, PropId,
    Reveal, Sequence, ShadowBeat, ShadowSequence, Spring, SpringPair, Stagger, StaggerFrom,
    StepPosition, TrackId, Transition, Travel, Vec2, Velocity, VelocityTracker, deceleration,
    fling_commits, project, rubber_band, rubber_band_clamp, rubber_band_with,
};
pub use rune_paint::{
    BlurStyle, ColorFilter, LayerFilter, MAX_MOTION_BLUR_RADIUS, MAX_SHADER_TEXTURES,
    MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, RenderEffect, RenderEffectChain,
    ShaderPending, ShaderSpec, ShaderStatus, TileMode, radius_to_sigma, sigma_to_radius,
};
pub use rune_transfer::clipboard::{
    ClipboardContent, ClipboardHandoffOutcome, ClipboardImage, ClipboardOffer, ClipboardOfferToken, ClipboardReadCancel, ClipboardReadError, ClipboardReadOptions, ClipboardSubscription, ClipboardWrite,
    CopyError, CopyImageError, SecretCopy, SecretState, WebFile,
};
pub use rune_transfer::drag_out::{
    DragImage, DragImageEl, DragItem, DragOperation, DragOperations, DragOutcome, PromisedFile,
};
pub use rune_transfer::file_handle::{FileHandle, FileHandleProvider};
pub use auth_session::{AuthResult, AuthSessionOptions};
pub use edit::{
    Block, BudgetScope, Caret, Clause, CodeBlockStyle, DisplayMap, DisplaySpan, HtmlImage,
    HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL, Ime, InputBudget, Key, KeyEvent, KeyModifierState,
    KeySide, LengthUnit, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, Mark, MarkRange, MediaKey, Modifier,
    Mods, ParagraphInfo, QuoteStyle, RichStyle, SecretInput, SecretString, SecretVisibility,
    TextEdit, TextReplacement, TextSubstitutions,
};
pub use rune_core::keys::KeyPlatform;
pub use text::{
    ColorSpan, ColumnPolicy, DecorationLine, DecorationStyle, FontFace, FontSmoothing, FontSynthesis, FontWidth, HighlightKey, Icon,
    IconSource,
    InlineAlign, InlineBox, LazyFont, LineHeightMode, LineLayout, LineWidgetHeight, Link,
    LinkPaint, MiddleFit, MiddleTruncate, MiddleTruncateOptions, OwnedIcon, PositionedText, ScriptTag, Span, SpanBox,
    SpanFamily, SpanStyle, SubpixelOrder, TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder,
    TextCase, TextColumns, TextDecoration, TextHighlight, TextTuning, TextWrap, WordBreak,
};
pub use shape::{Area, FillRule, LineCap, LineJoin, Path, PathCommand, Shape, StrokeStyle};
pub use theme::Theme;
pub use time::LocalTime;
pub use tok::{Family, OpticalSize, TextStyle};
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
pub use tracked::{Reads, Tracked, TrackedToken, tracked_reads};

pub use app_drag::{
    ActiveAppDragInfo, AppDragId, AppDragPreview, DEFAULT_DRAG_PREVIEW_OPACITY, DragPayload,
    PayloadDragOutcome, PayloadHover, PayloadHoverPhase,
};
pub use chrome::Chrome;
pub use clipboard::{ClipboardReadKind, ClipboardReadRequest};
pub use el::MultiCaretClick;
#[doc(hidden)] pub use el::PathBind;
pub use el::layout_watch::{IntersectionEntry, IntersectionSpec, LayoutBound, LayoutBounds, ScrollPhase, ScrollPos, ScrollSource};
pub use el::motion::{MotionBlur, MotionIntent};
pub use el::{
    A11yActionHandler, A11yTextAction, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, AdaptiveGlyph, Align,
    AlignContent, Anchor, AnyPressHandler, AppHideRequest, AsHostedNativeView, AutoComplete, Autocapitalize, Autofill,
    BackGestureHandler, BackdropBlur, BoolHandler, ButtonHandler, CaretShape, CaretStyle, Current, Cursor,
    CursorImage, Cycle, Direction, DotCycle, DotCycleDot, Drag, DragActionHandler, DragAutoScroll, DragEndHandler,
    DragHandler, DragPayloadHandler, DragPreviewHandler, DropDescription, DropDescriptionKind,
    DropFeedback, DropFileHandlesHandler, DropFilesHandler, DropInfo, DropOffer, DropReadError,
    DropReadRequest, DropTextHandler, EditLens,
    El, ElementShader, EnterKeyHint, EscapeBand, FieldMenuBuildHandler, FieldMenuPickHandler,
    FileDragId, FocusGroupAxis, FocusGroupMove, FocusReveal, GestureArenaHandler, GlyphRun, GridAutoFlow, GridRow,
    GridSection, GridSectionItem, GridTrack, GrowthSpec, HasPopup, HelpKey, HostMomentum,
    HostTrackpadScrollPhysics, HoverOffsetHandler,
    ImePurpose, InlineIcon, InlineImage, InlineTextStr, InputCause, InputCopyHandler, InputMode,
    InputPasteHandler, InputPress, InputPressHandler, IntoPressHandler, IntoTextStr, JustifyItems,
    JustifySelf, KeyHandler, KeyScroll, KeyboardDismissMode, LargeContentSpec, LayoutHandler, LineFill,
    LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, LiveRegion,
    MagicTapHandler, MagnifyHandler, MaintainVisibleContentPosition, OptionAsAlt, Orientation, Outline, OverlayTarget,
    OverscrollBehavior, PasteContentHandler, PasteHandler, PayloadDragEndHandler,
    PayloadDragStartHandler, PayloadDropHandler, PayloadHoverHandler, Phase, PhysicalInputHandler,
    PillPressHandler, PillStyle, PointerEvent, PointerHandler, PointerKind, PointerLockHandler,
    PointerMetrics, PointerPress, PressActivation, RadialRadius, RevealUnit, RotateHandler,
    ScaleMode, ScreenScale, ScrollAlign, ScrollAnchor, ScrollBoolHandler, ScrollFade, ScrollFling, ScrollGlide,
    ScrollMotion, ScrollPhysics, ScrollPhysicsBounds, ScrollSnapAlign, ScrollSnapAxis,
    ScrollSnapHandler, ScrollSnapStop, ScrollSnapType, ScrollSpec, SecretEditLens,
    SelectionChangeHandler, SelectionMenuBuildHandler, SelectionMenuPickHandler, SelectionStyle,
    ShaderUniforms, Shadow, SharedScrollPhysics, SharedSpans, Shell, Side, SmartMagnifyHandler,
    DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, SpellcheckLanguagesHandler, StandardUndoItem, StandardUndoState, StepHandler,
    SubtreeCaptureOptions, SwipeEdge, SystemContextMenuActionHandler,
    SystemContextMenuBuildHandler, TextAnchor, TextGeometryLine, TextHelp, TextPath, TextShadow,
    TextStr, TextStroke, TouchHandler, TouchScrollPhysics, TrackpadScrollPhysics, Tx, TxHandler,
    ValueHandler, VirtualFill, VirtualItems,
    VisibleRows, VisibleRowsDetailHandler, VisibleRowsHandler, WakeKey, WebTrackpadScrollPhysics, WheelForward, WheelHandler, WritingTools,
    anchor_rect, anchor_rect_in, auto_grow, canvas, canvas_live, canvas_vector, canvas_vector_fit, canvas_with,
    canvas_with_live, col, col_reverse, edit_access, edit_access_opt, effect, el, glyph_run, grid, hairline,
    icon, lottie, lottie_fit, lottie_static, positioned_text, rich, rich_shared, row, row_reverse,
    rule, secret_edit_access, secret_edit_access_opt, secret_input, spacer, text, text_input,
    text_static,
};
#[cfg(feature = "test-support")]
pub use el::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
pub use file_dialog::{
    FileDialogCheckbox, FileDialogChoice, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogRequest, FileDialogResult,
    FileHandleResult, FileHandlesResult, PhotoFilter, PhotoPickerError, PhotoPickerOptions,
    PhotoPickerResult, PhotoRepresentation, SaveFileChoice, SaveFileDialogResult,
};
pub use frame::after_presented::PresentedOutcome;
pub use frame::capture::{CaptureError, FramePixels, LinearFramePixels};
pub use haptics::{Haptic, ImpactStrength};
pub use input::canvas_input::{GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent};
pub use input::chord::{Chord, ChordError, ChordKey, ChordMod, Keybind};
pub use input::key_diagnostics::DuplicateKey;
pub use input::key_table::{dom_code, physical_key_from_dom};
pub use input::keymap::{ActionScope, KeyContext, KeySequence, Keymap, KeymapError};
pub use input::physical_input::{KeyFallback, PhysicalInput};
pub use input::pointer_input::{PointerButtonEvent, PointerInput, PointerMode, WheelDelta};
pub use labels::{Label, set_labels};
pub use look_up::{LookUpAnchor, LookUpRequest};
pub use memo::{
    IntoMemoKey, RegionSubscription, RegionToken, RetainedFallbackReason, RetainedKey,
    RetainedRegion, RetainedStats, memo, region, region_with,
};
pub use open_path::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, TrashError, TrashFailure, TrashRequest,
};
pub use open_url::scheme::{
    UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus,
};
pub use open_url::{HistoryAction, HistoryRequest, OpenUrlError};
pub use pay::{
    PaymentEnvironment, PaymentItem, PaymentNetwork, PaymentRequest, PaymentResult,
};
pub use popup_menu::{
    FieldMenuContext, FieldMenuRequest, PopupAnchor, PopupEntry, PopupItem, PopupMenu,
    PopupMenuError, PopupMenuRequest, PopupMenuStyle, SelectionMenuContext,
};
pub use quit::QuitReason;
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
    Cx, DEFAULT_STATIC_HTML_MAX_BYTES, DisplayFeature, DisplayFeatureKind,
    DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState, EdrHeadroom,
    ElementInfo, Env, HelpLook, HighlightAnchor, HighlightLayout, HighlightLayoutBatch,
    HighlightLayoutQuery, ImageMenu, KeyboardCurve, KeyboardShift, LayoutNode, Pick, Picked, Provided, RawPointerInput,
    ResolvedTextStyle, SelectedText, SelectionChange, ShownLink, StaticHtmlError, StaticHtmlOptions,
    StaticHtmlSnapshot, TextCaretGeometry, TextHit, TextLine, TextMark, TextSelection, TouchHandleAnchor, TouchPhase,
    TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot, VirtualDocumentCopyRange,
    VirtualDocumentEndpoint, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect, WheelCurve, commit_generation, gesture_arena,
    provided,
};
#[doc(hidden)] pub use runtime::{child_path, path_segment, scroll_watch_state};
pub use share::{Share, ShareError, ShareResult};
pub use shortcuts::{
    DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, GlobalShortcutEvent, PhysicalKeyCode, Shortcut,
    ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, keyboard_layout_generation,
    modifier_keycaps,
};
pub use states::{StateAccess, StateRef};
pub use system_material::{
    MAX_NATIVE_MATERIALS, MacVisualEffectMaterial, MaterialParams, SystemMaterial,
};
pub use user_presence::{UserPresenceError, UserPresenceOptions, UserPresenceResult};
pub use web_image::{WebImageClip, WebImageDraw};
pub use window::backdrop::WindowBackdrop;
pub use window::color_scheme::ColorScheme;
pub use window::resize::{ResizeAnchor, ResizeEdge};
pub use window::system_chrome::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};
pub use window::titlebar::{ChromeInsets, Titlebar};
pub use window::wide_color::{WideColorBlend, WideColorDepth};
pub use window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
