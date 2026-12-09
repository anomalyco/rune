//! Rune: GPU-rendered Rust UI framework with keyed element trees, Taffy layout, analytic springs,
//! Parley/Windfoil text, native Metal and wgpu backends, overlays, AccessKit accessibility, media,
//! and headless tooling.

#[cfg(all(target_arch = "wasm32", any(feature = "hot", feature = "native-file-dialog")))]
compile_error!("web does not support Rune's hot or native-file-dialog features; disable them for wasm32");

mod a11y;
mod app;
mod flight;
mod frame;
mod haptics;
mod input;
#[cfg(test)]
mod labels_tests;
mod native_menu;
mod open_path;
mod open_url;
mod overlay;
mod platform;
mod popup_menu;
mod power;
mod quit;
mod session_lock;
mod shortcuts;
mod states;
mod system_material;
#[cfg(all(test, target_os = "macos"))]
mod testing;
mod web_image;
mod window;

pub mod app_drag;
pub mod clipboard;
pub mod compose;
pub mod credentials;
pub mod drag_out;
pub mod el;
pub mod file_dialog;
#[cfg(feature = "hot")]
pub mod hot;
pub mod jump_list;
pub mod labels;
pub mod login_item;
pub mod memo;
pub mod message_dialog;
pub mod motion_gate;
pub mod native_view;
pub mod playground;
pub mod popup;
pub mod print;
pub mod render;
pub mod rewind;
pub mod runtime;
pub mod share;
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
pub(crate) use rune_media::audio;
pub(crate) use rune_media::recorder;
pub(crate) use rune_media::video;
pub(crate) use runtime::SceneSetup;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use runtime::downcast_scene_windows;
pub(crate) use runtime::with_scene_clock;
pub(crate) use runtime::with_scene_setup;
pub(crate) use runtime::with_scene_setup_windows;
pub(crate) use tooling::virtual_desktop as desktop;
pub(crate) use window::titlebar;

/// AccessKit's types, for [`El::on_a11y_action`], [`Runtime::accessibility_tree`] and [`Runtime::accessibility_action`].
pub use a11y::AccessibilityLink;
pub use accesskit;
pub use app::App;
pub use app::AppHandle;
pub use app::CloseResponse;
pub use app::GpuFallback;
pub use app::GpuFallbackStage;
pub use app::IslandHandle;
pub use app::{QuitResponse, RemoteNotificationCompletion, RemoteNotificationFetchResult, ServiceInput};
pub use app::WebIsland;
pub use app_drag::ActiveAppDragInfo;
pub use app_drag::AppDragId;
pub use app_drag::AppDragPreview;
pub use app_drag::DEFAULT_DRAG_PREVIEW_OPACITY;
pub use app_drag::DragPayload;
pub use app_drag::PayloadDragOutcome;
pub use app_drag::PayloadHover;
pub use app_drag::PayloadHoverPhase;
pub use audio::AudioBackend;
pub use audio::AudioClip;
pub use audio::AudioClipError;
pub use audio::AudioClipPlayer;
pub use audio::AudioEvent;
pub use audio::AudioInputCallback;
pub use audio::AudioInputConfig;
pub use audio::AudioInputDevice;
pub use audio::AudioInputError;
pub use audio::AudioInputFeeder;
pub use audio::AudioInputState;
pub use audio::AudioInputStream;
pub use audio::AudioLoopBounds;
pub use audio::AudioOutput;
pub use audio::AudioOutputError;
pub use audio::AudioOutputSpec;
pub use audio::AudioOutputState;
pub use audio::AudioPosition;
pub use audio::AudioPushError;
pub use audio::AudioRenderCallback;
pub use audio::AudioRenderInfo;
pub use audio::AudioTrim;
pub use audio::SampleFormat;
pub use audio::list_audio_input_devices;
pub use clipboard::ClipboardContent;
pub use clipboard::ClipboardImage;
pub use clipboard::ClipboardOffer;
pub use clipboard::ClipboardSubscription;
pub use clipboard::ClipboardWrite;
pub use clipboard::CopyError;
pub use clipboard::CopyImageError;
pub use clipboard::SecretCopy;
pub use clipboard::SecretState;
pub use clipboard::WebFile;
pub use color::Color;
pub use color::oklch;
pub use color::oklch_mapped;
pub use color::oklch_wide;
pub use color::oklcha;
pub use color::oklcha_mapped;
pub use color::oklcha_wide;
pub use compose::{Compositor, EffectSlot, Frame, GpuHandle, OffscreenUpdate, ScaledPaint};
pub use drag_out::{DragImage, DragItem, DragOperation, DragOperations, DragOutcome, PromisedFile};
pub use edit::Block;
pub use edit::BudgetScope;
pub use edit::Caret;
pub use edit::Clause;
pub use edit::CodeBlockStyle;
pub use edit::DisplayMap;
pub use edit::DisplaySpan;
pub use edit::Ime;
pub use edit::InputBudget;
pub use edit::Key;
pub use edit::KeyEvent;
pub use edit::KeyModifierState;
pub use edit::KeySide;
pub use edit::LengthUnit;
pub use edit::MAX_HEADING_LEVEL;
pub use edit::MAX_LIST_LEVEL;
pub use edit::Mark;
pub use edit::MarkRange;
pub use edit::MediaKey;
pub use edit::Modifier;
pub use edit::Mods;
pub use edit::ParagraphInfo;
pub use edit::RichStyle;
pub use edit::SecretInput;
pub use edit::SecretString;
pub use edit::SecretVisibility;
pub use edit::TextEdit;
pub use el::{
    A11yActionHandler, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, AnyPressHandler, BoolHandler, ButtonHandler, DragEndHandler, DragHandler, DragPayloadHandler, DragPreviewHandler, DropFileHandlesHandler,
    DropFilesHandler, DropTextHandler, EditLens, FieldMenuBuildHandler, FieldMenuPickHandler, InputCopyHandler, InputPasteHandler, InputPressHandler, KeyHandler, LayoutHandler, LinkHandler, LinkHoverHandler,
    LinkSecondaryHandler, MagnifyHandler, PasteContentHandler, PasteHandler, PayloadDragEndHandler, PayloadDragStartHandler, PayloadDropHandler, PayloadHoverHandler, PhysicalInputHandler, PillPressHandler,
    PointerHandler, RotateHandler, ScrollBoolHandler, ScrollSnapHandler, SelectionChangeHandler, SmartMagnifyHandler, SpellcheckLanguagesHandler, StepHandler, TouchHandler, TxHandler, ValueHandler, VisibleRowsHandler, WheelHandler,
};
pub use el::Align;
pub use el::Anchor;
pub use el::AutoComplete;
pub use el::Autofill;
pub use el::CaretStyle;
pub use el::Current;
pub use el::Cursor;
pub use el::CursorImage;
pub use el::Cycle;
pub use el::Direction;
pub use el::Drag;
pub use el::DragAutoScroll;
pub use el::DropDescription;
pub use el::DropDescriptionKind;
pub use el::DropFeedback;
pub use el::DropInfo;
pub use el::El;
pub use el::ElementShader;
pub use el::EscapeBand;
pub use el::FileDragId;
pub use el::GridRow;
pub use el::GridTrack;
pub use el::GrowthSpec;
pub use el::HasPopup;
pub use el::HelpKey;
pub use el::ImePurpose;
pub use el::InlineIcon;
pub use el::InlineImage;
pub use el::InputMode;
pub use el::InputPress;
pub use el::LineFill;
pub use el::LiveRegion;
pub use el::MAX_SHADER_UNIFORM_BYTES;
pub use el::MAX_SHADER_UNIFORM_FLOATS;
pub use el::OptionAsAlt;
pub use el::Orientation;
pub use el::Outline;
pub use el::OverlayTarget;
#[doc(hidden)]
pub use el::PathBind;
pub use el::Phase;
pub use el::PillStyle;
pub use el::{PointerEvent, PointerKind, PointerMetrics, PointerPress};
pub use el::PressActivation;
pub use el::RadialRadius;
pub use el::ScaleMode;
pub use el::ScreenScale;
pub use el::ScrollFade;
pub use el::ScrollGlide;
pub use el::{ScrollSnapAlign, ScrollSnapAxis, ScrollSnapStop, ScrollSnapType};
pub use el::ScrollSpec;
pub use el::SelectionStyle;
pub use el::ShaderSpec;
pub use el::ShaderUniforms;
pub use el::Shadow;
pub use el::Shell;
pub use el::Side;
pub use el::SwipeEdge;
pub use el::TextGeometryLine;
pub use el::TextHelp;
pub use el::TextShadow;
pub use el::TextStroke;
pub use el::Tx;
#[cfg(feature = "test-support")]
pub use el::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
pub use el::VirtualItems;
pub use el::WakeKey;
pub use el::anchor_rect;
pub use el::anchor_rect_in;
pub use el::auto_grow;
pub use el::{canvas, canvas_live, canvas_with, canvas_with_live};
pub use el::col;
pub use el::{edit_access, edit_access_opt};
pub use el::effect;
pub use el::el;
pub use el::grid;
pub use el::hairline;
pub use el::icon;
pub use el::layout_watch::{IntersectionEntry, IntersectionSpec, ScrollPos, ScrollSource};
pub use el::motion::MotionIntent;
pub use el::positioned_text;
pub use el::rich;
pub use el::row;
pub use el::rule;
pub use el::secret_edit_access;
pub use el::secret_edit_access_opt;
pub use el::secret_input;
pub use el::spacer;
pub use el::text;
pub use el::text_input;
pub use file_dialog::{
    FileDialogError, FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogResult,
    FileDialogs, FileHandle, FileHandleProvider, FileHandleResult, FileHandlesResult,
    PhotoFilter, PhotoPickerError, PhotoPickerOptions, PhotoPickerResult, PhotoRepresentation,
    SaveFileChoice, SaveFileDialogResult, ScriptedFileDialog,
};
pub use frame::capture::CaptureError;
pub use frame::capture::FramePixels;
pub use frame::capture::LinearFramePixels;
pub use frame::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip};
pub use frame::after_presented::PresentedOutcome;
pub use frame::presented::FramePresented;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::PHASES;
pub use frame::profile::ThreadCpuMark;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::take_frame_allocations;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::take_frame_phases;
pub use frame::profile::thread_cpu_mark;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame::profile::thread_cpu_ms;
pub use frame::profile::thread_cpu_ns;
pub use frame::profile::thread_cpu_since;
pub use frame::stage::FrameGate;
pub use frame::stage::FrameObservation;
pub use frame::stage::FrameStage;
pub use frame::stage::FrameStageEvent;
pub use frame::stage::StageBoundary;
pub use frame::stage::WindowFocusEvent;
pub use frame::stage::WindowKeyEvent;
pub use frame::surface_stats::Pacing;
pub use frame::surface_stats::SurfaceCounts;
pub use frame::surface_stats::SurfaceStats;
pub use gpu::backend::GpuBackend;
pub use gpu::backend::describe as describe_gpu;
#[cfg(target_os = "windows")]
pub use gpu::dx12_compiler::set_dxc_path;
pub use gpu::memory::GpuMemoryPolicy;
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[doc(hidden)]
pub use gpu::metal::bench::dispatch_overhead as __metal_dispatch_overhead;
pub use gpu::springs as gpu_springs;
pub use gradient::Gradient;
pub use growth::GROWTH;
pub use growth::StreamEdge;
pub use growth::edge;
pub use haptics::Haptic;
pub use haptics::HapticOutcome;
pub use haptics::ImpactStrength;
pub use image::AnimationControl;
pub use image::ColorGamut;
pub use image::FrameRgba;
pub use image::Image;
pub use image::ImageCache;
pub use image::ImageError;
pub use image::ImageFilter;
pub use image::ImageId;
pub use image::ImageLimits;
pub use image::PixelsWrap;
pub use image::RgbaError;
pub use input::canvas_input::GesturePhase;
pub use input::canvas_input::MagnifyEvent;
pub use input::canvas_input::PointerButton;
pub use input::canvas_input::RotateEvent;
pub use input::canvas_input::TouchEvent;
pub use input::canvas_input::WheelEvent;
pub use input::chord::Chord;
pub use input::chord::ChordError;
pub use input::chord::ChordKey;
pub use input::chord::ChordMod;
pub use input::chord::KeyPlatform;
pub use input::chord::Keybind;
pub use input::key_table::dom_code;
pub use input::key_table::dom_key;
pub use input::key_table::key_from_dom;
pub use input::key_table::physical_key_from_dom;
pub use input::keymap::{Action, DEFAULT_CHORD_TIMEOUT_SECS, KeyBinding, KeyContext, KeyPredicate, KeySequence, Keymap, KeymapError};
pub use input::physical_input::KeyFallback;
pub use input::physical_input::PhysicalInput;
pub use input::pointer_input::PointerButtonEvent;
pub use input::pointer_input::PointerGrab;
pub use input::pointer_input::PointerInput;
pub use input::pointer_input::PointerMode;
pub use input::pointer_input::WheelDelta;
pub use input::time::last_input;
pub use input::window_event::KeyLocation;
pub use input::window_event::LogicalKey;
pub use input::window_event::NativeKeyCode;
pub use input::window_event::PhysicalKey;
pub use input::window_event::RawKeyEvent;
pub use input::window_event::WindowEvent;
pub use jump_list::JumpItem;
pub use jump_list::JumpList;
pub use jump_list::set_jump_list;
pub use labels::Label;
pub use labels::set_labels;
pub use latest::Latest;
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
pub use login_item::LoginItemError;
pub use login_item::LoginItemOptions;
pub use login_item::LoginItemStatus;
pub use login_item::login_item_status;
pub use login_item::set_login_item;
pub use memo::memo;
pub use memo::region;
pub use memo::region_with;
pub use message_dialog::MessageButton;
pub use message_dialog::MessageButtonRole;
pub use message_dialog::MessageDialog;
pub use message_dialog::MessageKind;
pub use message_dialog::MessageResult;
pub use native_menu::AboutPanel;
pub use native_menu::MenuError;
pub use native_menu::MenuItem;
pub use native_surface::{ColorInfo, NativeSurface};
pub use native_surface::SurfaceFit;
pub use native_surface::SurfacePlace;
pub use open_path::OpenPathError;
pub use open_path::PathAction;
pub use open_path::PathRequest;
pub use open_url::OpenUrlError;
pub use open_url::instance::LaunchArgs;
pub use open_url::instance::release_instance;
pub use open_url::instance::single_instance;
pub use open_url::instance::url_schemes;
pub use open_url::scheme::RegisterUrlScheme;
pub use open_url::scheme::UrlSchemeError;
pub use overlay::Availability;
pub use overlay::OverlayHandle;
pub use overlay::OverlaySpec;
pub use overlay::ScreenEdge;
pub use overlay::options::ConfiguredOverlay;
pub use overlay::options::DisplayId;
pub use overlay::options::DisplayTarget;
pub use overlay::options::KeyPolicy;
pub use overlay::options::NativeDisplayId;
pub use overlay::options::{OutsideArea, OutsideHoleFrame};
pub use overlay::options::OverlayCapabilities;
pub use overlay::options::OverlayCreated;
pub use overlay::options::OverlayInput;
pub use overlay::options::OverlayLevel;
pub use overlay::options::OverlayOptions;
pub use overlay::options::OverlayPlacement;
pub use overlay::options::OverlaySupport;
pub use overlay::options::WaylandSurface;
pub use overlay::sizing::ContentSizing;
pub use overlay::wayland_layer::ExclusiveZone;
pub use overlay::wayland_layer::WaylandLayer;
pub use pixels::Pixels;
pub use platform::accent::SystemAccent;
pub use platform::accent::system_accent;
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use platform::android as __android;
pub use platform::app_icon::AppIcon;
pub use platform::app_icon::set_app_icon;
pub use platform::app_icon::set_app_icon_choice;
#[cfg(target_os = "windows")]
pub use platform::app_icon::set_app_icon_resource;
pub use platform::desktop_settings::DesktopSetting;
pub use platform::desktop_settings::DesktopSettingWatch;
pub use platform::desktop_settings::desktop_setting;
#[cfg(any(target_vendor = "apple", target_os = "android", desktop_embed))]
pub use platform::embed;
pub use platform::idle_inhibit::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};
#[cfg(target_os = "ios")]
pub use platform::ios;
pub use platform::languages::system_languages;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use platform::macos::appearance as macos_appearance;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use platform::macos::panel_bridge as macos_panel_bridge;
pub use platform::preferences::Appearance;
pub use platform::preferences::SystemContrast;
pub use platform::preferences::last_appearance;
pub use platform::preferences::leave_preferences_to_app;
pub use platform::scroll_bars::ScrollBars;
#[doc(hidden)]
pub use platform::scroll_bars::current_runtime_id;
pub use platform::scroll_bars::system_scroll_bars;
pub use platform::scroll_bars::system_scroller_jumps;
pub use platform::scroll_bars::system_scroller_overlay;
#[cfg(target_arch = "wasm32")]
pub use platform::web;
/// Windows: raises this process's threads whose name passes the filter to a priority floor, walking
/// only this process's threads.
#[cfg(target_os = "windows")]
pub use platform::win32::raise_threads;
pub use playground::Play;
pub use playground::Playground;
pub use playground::Stage;
pub use playground::Step;
pub use playground::Story;
pub use popup::DismissPhase;
pub use popup::PopupAnchorEdge;
pub use popup::PopupAnchorRect;
pub use popup::PopupConstraintAdjustment;
pub use popup::PopupDismissReason;
pub use popup::PopupEffect;
pub use popup::PopupEffects;
pub use popup::PopupEvent;
pub use popup::PopupFallbackReason;
pub use popup::PopupGrabPolicy;
pub use popup::PopupGravity;
pub use popup::PopupHandle;
pub use popup::PopupHost;
pub use popup::PopupId;
pub use popup::PopupInputKind;
pub use popup::PopupNotification;
pub use popup::PopupOutcome;
pub use popup::PopupParent;
pub use popup::PopupPlacement;
pub use popup::PopupSerial;
pub use popup::PopupSpec;
pub use popup::PopupState;
pub use popup::RepositionPhase;
pub use popup::ResolvedPopupPlacement;
pub use popup_menu::FieldMenuContext;
pub use popup_menu::FieldMenuRequest;
pub use popup_menu::PopupAnchor;
pub use popup_menu::PopupEntry;
pub use popup_menu::PopupItem;
pub use popup_menu::PopupMenu;
pub use popup_menu::PopupMenuError;
pub use popup_menu::PopupMenuRequest;
pub use popup_menu::PopupMenuStyle;
pub use popup_menu::popup_menu_supported;
pub use power::PowerEvent;
pub use print::PageOrientation;
pub use print::PaperSize;
pub use print::PrintError;
pub use print::PrintJob;
pub use print::PrintMargins;
pub use print::PrintOptions;
pub use print::PrintOutcome;
pub use print::PrintPage;
pub use print::PrintResult;
pub use print::PrintSource;
pub use print::encode_pages_to_pdf;
pub use print::print_pages;
pub use print::print_pdf;
pub use print::print_pixels;
pub use print::print_supported;
pub use quit::QuitCleanup;
pub use quit::QuitCleanupStatus;
pub use quit::QuitReason;
#[cfg(not(target_arch = "wasm32"))]
pub use quit::exit_deadline;
pub use quit::fast_exit;
pub use quit::orderly_exit;
pub use quit::quit_reason;
pub use quit::quitting;
pub use quit::session_ending;
pub use recorder::FakeMicrophone;
pub use recorder::Level;
pub use recorder::MicPermission;
pub use recorder::RecordFormat;
pub use recorder::Recorder;
pub use recorder::RecorderState;
pub use recorder::Recording;
pub use render::ELEMENT_SHADER_PRELUDE_WGSL;
pub use render::Gpu;
pub use render::GpuLossPolicy;
pub use render::MAX_BACKDROP_BLURS;
pub use render::PrewarmEffects;
pub use render::RendererKind;
pub use render::gpu_events::GpuEvent;
pub use render::gpu_events::gpu_ready_instant;
pub use render::gpu_events::on_gpu;
pub use render::prewarm_gpu;
pub use render::prewarm_gpu_on;
pub use render::prewarm_gpu_with;
pub use render::set_gpu_experimental_features;
pub use render::set_gpu_limits;
pub use render::set_gpu_memory_policy;
pub use render::set_gpu_power_preference;
pub use render::shutdown_gpu;
pub use render::warm_gpu;
pub use render::warm_gpu_cache;
pub use render::warm_gpu_with;
pub use rune_core::{Derived, Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity, DiagnosticSubsystem, MAX_DIAGNOSTIC_MESSAGE_BYTES, clear_diagnostic_hook, diagnostic, on_diagnostic, tap_diagnostics};
pub use rune_core::color;
pub use rune_core::derived;
pub use rune_core::dirs;
pub use rune_core::env;
pub use rune_core::gradient;
pub use rune_core::growth;
pub use rune_core::latest;
pub use rune_core::live;
pub use rune_core::machine;
pub use rune_core::marks;
pub use rune_core::prefs;
pub use rune_core::shape;
pub use rune_core::sync;
pub use rune_core::task;
pub use rune_core::theme;
pub use rune_core::time;
pub use rune_core::tok;
pub use rune_core::tracked;
pub use rune_edit as edit;
pub use rune_image as image;
pub use rune_media::native_surface;
pub use rune_motion::Anim;
pub use rune_motion::AnimExt;
pub use rune_motion::AnimLoop;
pub use rune_motion::AnimPlayback;
pub use rune_motion::AnimRate;
pub use rune_motion::Beat;
pub use rune_motion::Blend;
pub use rune_motion::Clock;
pub use rune_motion::CubicBezier;
pub use rune_motion::Curve;
pub use rune_motion::Decay;
pub use rune_motion::Easing;
pub use rune_motion::Edge;
pub use rune_motion::Effect;
pub use rune_motion::LayoutAnim;
pub use rune_motion::LoopKind;
pub use rune_motion::LoopSpec;
pub use rune_motion::ManualClock;
pub use rune_motion::NodeId;
pub use rune_motion::Phase as PresencePhase;
pub use rune_motion::PlaybackClock;
pub use rune_motion::PlaybackSample;
pub use rune_motion::Presented;
pub use rune_motion::Reveal;
pub use rune_motion::Sequence;
pub use rune_motion::ShadowBeat;
pub use rune_motion::ShadowSequence;
pub use rune_motion::Spring;
pub use rune_motion::SpringPair;
pub use rune_motion::Stagger;
pub use rune_motion::StaggerFrom;
pub use rune_motion::StepPosition;
pub use rune_motion::Transition;
pub use rune_motion::Travel;
pub use rune_motion::Vec2;
pub use rune_motion::Velocity;
pub use rune_spell as spell;
pub use runtime::ClickError;
pub use runtime::{Cx, DISPLAY_FEATURES_ENV, DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState, EdrHeadroom};
pub use runtime::ElementInfo;
pub use runtime::elements::inspect::{FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage};
pub use runtime::{Env, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
pub use runtime::gesture_arena;
pub use runtime::gesture_arena::{ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberId, ArenaMemberStatus, ArenaOutput, ArenaPointerEvent, ArenaPointerKind, ArenaResolution, ArenaState, ContactTracker, DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer, GestureArena, GestureChannel, GestureDominance, LongPressRecognizer, PanAxis, PanRecognizer, PinchRotateRecognizer, RecognizerOutput, TapRecognizer};
pub use runtime::HelpLook;
pub use runtime::HighlightAnchor;
pub use runtime::HighlightLayout;
pub use runtime::HighlightLayoutBatch;
pub use runtime::HighlightLayoutQuery;
pub use runtime::ImageMenu;
pub use runtime::LayoutSeed;
pub use runtime::MatchedHandover;
pub use runtime::MotionElement;
pub use runtime::Occluder;
pub use runtime::PanicPhase;
pub use runtime::PanicReport;
pub use runtime::Pick;
pub use runtime::Picked;
pub use runtime::{Pose, Provided};
pub use runtime::ResolvedTextStyle;
pub use runtime::Runtime;
pub use runtime::SceneClock;
pub use runtime::SelectedText;
pub use runtime::{SelectionChange, SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyJob, SelectionCopyProgress, SelectionCopyResult, SelectionCopyStep};
pub use runtime::TextLine;
pub use runtime::TextMark;
pub use runtime::TextSelection;
pub use runtime::TitlebarAction;
pub use runtime::{TouchHandleAnchor, TouchPhase, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot};
pub use runtime::{VirtualDocumentCopyRange, VirtualDocumentEndpoint, VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry, VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery, VirtualSelectionRange, VirtualSelectionRect};
pub use runtime::Waker;
pub use runtime::WheelCurve;
#[doc(hidden)]
pub use runtime::child_path;
pub use runtime::{commit_generation, provided};
#[doc(hidden)]
pub use runtime::path_segment;
#[doc(hidden)]
pub use runtime::{is_live_commit, register_thread_rest_hook, runtime_commit_generation, runtime_slot};
pub use runtime::scene_clock;
pub use runtime::scene_focus;
pub use runtime::scene_hover;
pub use runtime::scene_window;
#[doc(hidden)]
pub use runtime::scroll_watch_state;
pub use session_lock::SessionLockEvent;
pub use session_lock::SessionLockHandle;
pub use session_lock::session_lock_supported;
pub use shape::Area;
pub use shape::FillRule;
pub use shape::Gradient as ShapeGradient;
pub use shape::LineCap;
pub use shape::Path;
pub use shape::Shape;
pub use share::Share;
pub use share::ShareError;
pub use share::ShareResult;
pub use shortcuts::DEFAULT_DOUBLE_PRESS_INTERVAL;
pub use shortcuts::DoublePress;
pub use shortcuts::GlobalShortcutEvent;
pub use shortcuts::PhysicalKeyCode;
pub use shortcuts::Shortcut;
pub use shortcuts::ShortcutError;
pub use shortcuts::ShortcutId;
pub use shortcuts::ShortcutModifier;
pub use shortcuts::ShortcutPhase;
pub use shortcuts::modifier_keycaps;
pub use spotlight::SpotlightError;
pub use spotlight::SpotlightItem;
pub use spotlight::spotlight_available;
pub use spotlight::spotlight_delete;
pub use spotlight::spotlight_delete_all;
pub use spotlight::spotlight_delete_domain;
pub use spotlight::spotlight_index;
pub use spotlight::spotlight_replace_domain;
pub use spotlight::spotlight_replace_domain_then;
pub use states::{StateAccess, StateRef};
pub use native_view::{NativeView, NativeViewDraw, NativeViewId};
pub use system_material::MAX_NATIVE_MATERIALS;
pub use system_material::MaterialDraw;
pub use system_material::MaterialFrame;
pub use system_material::MaterialParams;
pub use system_material::SystemMaterial;
pub use taskbar::Taskbar;
pub use taskbar::TaskbarProgress;
pub use text::ColumnPolicy;
pub use text::FontSmoothing;
pub use text::Icon;
pub use text::InlineAlign;
pub use text::InlineBox;
pub use text::LineHeightMode;
pub use text::LineLayout;
pub use text::Link;
pub use text::LinkPaint;
pub use text::MiddleFit;
pub use text::MiddleTruncate;
pub use text::PositionedText;
pub use text::ScriptTag;
pub use text::SmoothingSupport;
pub use text::SubpixelOrder;
pub use text::Span;
pub use text::SpanBox;
pub use text::SpanFamily;
pub use text::SpanStyle;
pub use text::TextCase;
pub use text::TextColumns;
pub use text::TextHighlight;
pub use theme::Theme;
pub use time::LocalTime;
pub use titlebar::ChromeInsets;
pub use titlebar::Titlebar;
pub use tok::Family;
pub use tok::OpticalSize;
pub use tok::TextStyle;
pub use tooling::{AppSpec, CapturedFrame, CapturedGpuFrame, Chrome, FnFrameSink, FrameSink, GpuFrameRequest, GpuFrameSink};
pub use tooling::RELAUNCH_DROPS;
pub use tooling::{capture_color_info, extra_args, frame_sink_fn};
pub use tooling::is_headless;
pub use tooling::process_age;
pub use tooling::run;
pub use tooling::run_windows;
pub use tooling::run_windows_with;
pub use tooling::run_windows_with_args;
pub use tooling::run_with;
pub use tooling::set_app_id;
pub use tooling::{try_run_windows_with, try_run_windows_with_args, try_run_windows_with_args_report, try_run_windows_with_report};
pub use tooling::without_relaunch_drops;
pub use tracked::Reads;
pub use tracked::Tracked;
pub use tracked::TrackedToken;
pub use tracked::tracked_reads;
pub use tray::Tray;
pub use tray::TrayError;
pub use tray::TrayEvent;
pub use tray::TrayIcon;
pub use tray::TrayItem;
pub use tray::TraySpec;
pub use video::MediaInfo;
pub use video::MediaRequest;
pub use video::MediaSource;
pub use video::Player;
pub use user_presence::{UserPresenceError, UserPresenceOptions, UserPresenceResult};
pub use video::PlayerState;
pub use video::Thumbnail;
pub use video::ThumbnailPrecision;
pub use video::ThumbnailRequest;
pub use video::Thumbnails;
pub use video::Video;
pub use video::probe_media;
pub use web_image::WebImageClip;
pub use web_image::WebImageDraw;
/// `wgpu` types for [`Compositor`], [`Frame`] and [`GpuHandle`], so compositors stay on the same
/// `wgpu` version and features Rune built with.
pub use wgpu;
pub use window::ColorScheme;
pub use window::CpuFirst;
pub use window::KeyboardDispatch;
pub use window::PointerDispatch;
pub use window::ResizeSync;
pub use window::{WideColorBlend, WindowBackdrop};
pub use window::WindowHandle;
pub use window::display_queue::DisplayQueueWatch;
pub use window::display_queue::watch_display_queue;
pub use window::displays::DisplayEvent;
pub use window::displays::displays;
pub use window::displays::primary_display_scale;
pub use window::geometry::WindowGeometry;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use window::heap_trim_test as __heap_trim;
pub use window::spec as windows;
pub use window::wm_state::DecorationMode;
pub use window::wm_state::TiledEdges;
pub use window::wm_state::WindowActions;
pub use window::wm_state::WindowManagerState;
pub use windows::AnyWindowSpec;
pub use windows::ConfiguredWindowOptions;
pub use windows::Display;
pub use windows::MacColorSpace;
pub use windows::MacTabbingMode;
pub use windows::MacWindowOptions;
pub use windows::ResizeAnchor;
pub use windows::ResizeEdge;
pub use windows::ResizeEdges;
pub use windows::RunOptions;
pub use windows::SharedWindowSpec;
pub use windows::TransientOutcome;
pub use windows::TransientParent;
pub use windows::WindowOptions;
pub use windows::WindowPlacement;
pub use windows::WindowSpec;
pub use windows::WindowsWindowOptions;
pub use windows::open_window;
pub use winit::raw_window_handle;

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
