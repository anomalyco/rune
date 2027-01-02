//! Foundation primitives for Rune: colour, design tokens, themes, state
//! machines, clocks, off-UI tasks, tracked state reads, growth curves, live values, latest-wins
//! background requests, launch marks, app directories, and preferences, with no GPU or windowing
//! dependencies. Apps normally reach these modules and types through `rune`, which re-exports them.

/// Writes a formatted diagnostic line to `out`, ignoring I/O errors such as a closed pipe.
#[inline]
fn write_line_lossy(out: &mut impl std::io::Write, args: core::fmt::Arguments<'_>) {
    out.write_fmt(args).and_then(|()| out.write_all(b"\n")).ok();
}

/// Writes a formatted diagnostic line to `stderr`, ignoring write errors such as a closed pipe
/// (`EPIPE` on Unix or `ERROR_NO_DATA` on Windows) so runtime logging never panics.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn write_stderr_line(args: core::fmt::Arguments<'_>) {
    let mut stderr = std::io::stderr().lock();
    write_line_lossy(&mut stderr, args);
}

/// Non-panicking replacement for `std::eprintln!` for runtime and library diagnostics.
#[doc(hidden)]
#[macro_export]
macro_rules! eprintln_lossy {
    () => {
        $crate::write_stderr_line(::core::format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::write_stderr_line(::core::format_args!($($arg)*))
    };
}

#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::eprintln_lossy!($($arg)*) };
}

pub mod a11y_audit;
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
pub mod handover;
pub mod headless;
#[doc(hidden)]
pub mod hosted_surface;
pub mod hour_cycle;
#[doc(hidden)]
pub mod input_scope;
pub mod input_source;
#[cfg(target_os = "ios")]
#[doc(hidden)]
pub mod ios_audio_session;
pub mod key_code;
pub mod keys;
#[doc(hidden)]
pub mod languages;
pub mod latest;
pub mod lazy;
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
pub mod process;
#[doc(hidden)]
pub mod render_used;
pub mod renderer_kind;
#[doc(hidden)]
pub mod rest_hooks;
#[doc(hidden)]
pub mod runtime_pods;
pub mod selector;
pub mod sort;
pub mod svg_sanitize;
pub mod sync;
pub mod system_prefs;
pub mod task;
pub mod text;
pub mod theme;
pub mod time;
#[doc(hidden)]
pub mod tls;
pub mod tok;
pub mod tracked;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod web_promise;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod win_reg;
#[doc(hidden)]
pub mod wipe;
pub mod zeroize;

pub use a11y_audit::{A11yAuditRule, A11ySourceLocation};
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
pub use input_source::{InputConversionMode, InputSource};
pub use key_code::KeyCode;
pub use keys::{Key, KeyEvent, KeyModifierState, KeyPlatform, KeySide, MediaKey, Modifier, Mods};
#[doc(hidden)]
pub use keys::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
pub use latest::Latest;
pub use lazy::{LazyCompleter, LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep};
pub use live::{Live, LiveRev, LiveText, Tween};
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
pub use renderer_kind::{BackdropBlurBatching, BlurPolicy, RenderTier, RendererKind};
#[doc(hidden)]
pub use rest_hooks::hash_usable_cap;
#[doc(hidden)]
pub use rune_alloc::SmallBuf;
#[doc(hidden)]
pub use rune_alloc::SmallVec;
pub use runtime_pods::pointer::PointerButton;
pub use selector::Selector;
pub use selector::SelectorInvalidator;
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
mod stderr_tests;
#[cfg(test)]
mod wasm_target_tests;
