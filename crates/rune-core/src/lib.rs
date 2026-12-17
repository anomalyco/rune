//! Foundation primitives for Rune: colour, design tokens, themes, vector shapes, state
//! machines, clocks, off-UI tasks, tracked state reads, growth curves, live values, latest-wins
//! background requests, launch marks, app directories, and preferences, with no GPU or windowing
//! dependencies. Apps normally reach these modules and types through `rune`, which re-exports them.

pub mod adapter_info;
#[doc(hidden)]
pub mod android_ffi;
#[doc(hidden)]
pub mod android_jni;
pub mod back_gesture;
pub mod blake3;
pub mod blend_mode;
#[doc(hidden)]
pub mod clock_conv;
#[doc(hidden)]
pub mod cold;
pub mod color;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod com;
pub mod color_matrix;
pub mod diagnostic;
pub mod dirs;
pub mod env;
pub mod fs;
pub mod fx;
pub mod gpu_resources;
pub mod gradient;
pub mod growth;
pub mod handoff;
pub mod headless;
#[doc(hidden)]
pub mod hosted_surface;
pub mod hour_cycle;
#[doc(hidden)]
pub mod input_scope;
pub mod key_code;
pub mod keys;
#[doc(hidden)]
pub mod languages;
pub mod latest;
pub mod lazy;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox"
    )),
    any(feature = "wayland", feature = "wayland-core")
))]
#[doc(hidden)]
pub mod linux_wayland;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox"
    )),
    feature = "x11"
))]
#[doc(hidden)]
pub mod linux_x11;
pub mod live;
pub mod locale;
pub mod machine;
#[cfg(target_vendor = "apple")]
#[doc(hidden)]
pub mod main_queue;
pub mod marks;
pub mod network;
#[doc(hidden)]
pub mod offscreen_latch;
pub mod prefs;
#[doc(hidden)]
pub mod render_used;
pub mod renderer_kind;
#[doc(hidden)]
pub mod rest_hooks;
#[doc(hidden)]
pub mod runtime_pods;
pub mod selector;
pub mod shape;
pub mod sort;
pub mod svg_sanitize;
pub mod sync;
pub mod system_prefs;
pub mod task;
pub mod text;
pub mod theme;
pub mod time;
pub mod tok;
pub mod tracked;
pub mod vector;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod web_promise;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod win_reg;
#[doc(hidden)]
pub mod wipe;
pub mod zeroize;

pub use adapter_info::{AdapterInfo, Backend, DeviceType, MAXIMUM_SUBGROUP_MAX_SIZE, MINIMUM_SUBGROUP_MIN_SIZE};
pub use back_gesture::{BackGestureEvent, BackSwipeEdge};
pub use blend_mode::BlendMode;
pub use color::Color;
pub use color::hex;
pub use color::oklch;
pub use color::oklch_mapped;
pub use color::oklch_wide;
pub use color::oklcha;
pub use color::oklcha_mapped;
pub use color::oklcha_wide;
pub use color_matrix::ColorMatrix;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use com::dwrite as dwrite_com;
pub use diagnostic::{Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity, DiagnosticSubsystem, MAX_DIAGNOSTIC_MESSAGE_BYTES, clear_diagnostic_hook, on_diagnostic, tap_diagnostics};
pub use fx::{FxBuildHasher, FxHashMap, FxHashSet, FxHasher};
pub use gpu_resources::{GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage};
pub use gradient::Gradient;
pub use gradient::MAX_GRADIENT_STOPS;
pub use growth::GROWTH;
pub use growth::StreamEdge;
pub use growth::edge;
pub use hour_cycle::HourCycle;
pub use key_code::KeyCode;
pub use keys::{Key, KeyEvent, KeyModifierState, KeyPlatform, KeySide, MediaKey, Modifier, Mods};
#[doc(hidden)]
pub use keys::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
pub use latest::Latest;
pub use lazy::{LazyCompleter, LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep};
pub use live::{Live, LiveRev, LiveShape, LiveText, Tween};
pub use locale::DateFieldFormat;
pub use locale::DateLocaleData;
pub use locale::DateLocaleSource;
pub use locale::LocaleDayLabelFn;
pub use locale::LocaleMonthTitleFn;
pub use locale::DateOrder;
pub use locale::DateSep;
pub use locale::DecimalSymbols;
pub use locale::NameWidth;
pub use locale::Weekday;
pub use network::{NetworkKind, NetworkStatus};
pub use renderer_kind::{RenderTier, RendererKind};
#[doc(hidden)]
pub use rest_hooks::hash_usable_cap;
pub use selector::Selector;
pub use selector::SelectorInvalidator;
pub use shape::Area;
pub use shape::DEFAULT_DIAGRAM_PATH_TOLERANCE;
pub use shape::DiagramPaintKind;
pub use shape::DiagramPathKey;
pub use shape::DiagramPathSpec;
pub use shape::DiagramPathTransform;
pub use shape::FillRule;
pub use shape::Gradient as ShapeGradient;
pub use shape::{DEFAULT_MITER_LIMIT, LineCap, LineJoin, StrokeStyle};
pub use shape::Path;
pub use shape::PathBackendChoice;
pub use shape::PathBudget;
pub use shape::PathCommand;
pub use shape::PathFallbackReason;
pub use shape::RadialRadius;
pub use shape::Shape;
pub use system_prefs::{ScrollBars, ShortcutsInhibitStatus, SystemAccent, SystemContrast};
pub use text::Affinity;
pub use theme::Theme;
pub use time::LocalTime;
pub use tok::Family;
pub use tok::OpticalSize;
pub use tok::TextStyle;
pub use tracked::Reads;
pub use tracked::Tracked;
pub use tracked::TrackedToken;
pub use tracked::tracked_reads;
pub use tracked::shrink_tracked_slab;
pub use tracked::tracked_slab_bytes;
pub use vector::{Affine2, DotLottieAnimationInfo, DotLottieArchive, DotLottieLimits, DotLottieManifest, DotLottieVersion, LottieAnimation, LottieControl, LottieError, LottieImageAsset, LottieLimits, LottieMarker, LottiePlayer, LottieStep, LottieWarning, LottieWarningKind, MorphPath, ResolvedPaint, ShapeSink, Track, TrackActivity, TrackEasing, TrackKey, Transform2D, VectorClip, VectorFill, VectorFit, VectorGeometry, VectorGroup, VectorLerp, VectorMatte, VectorMatteMode, VectorNode, VectorPaint, VectorPlayer, VectorScene, VectorShape, VectorSink, VectorStep, VectorStroke, is_dotlottie_bytes};
#[doc(hidden)]
pub use wipe::{Wiped, wipe};

/// Wakes the shell from another thread (new data arrived); a no-op headless.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Fast non-cryptographic hash map (`FxHashMap`) for runtime node ids and paths.
pub type HashMap<K, V> = fx::FxHashMap<K, V>;

/// Fast non-cryptographic hash set (`FxHashSet`) for runtime node ids and paths.
pub type HashSet<T> = fx::FxHashSet<T>;

/// How a scope combines its contents. The completed scope still uses source-over on its parent
/// unless that parent also requests additive composition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Blend {
    #[default]
    SourceOver,
    /// Premultiplied One/One addition, clamped when the isolated scope is composited.
    PlusLighter,
}

#[cfg(test)]
mod wasm_target_tests;
