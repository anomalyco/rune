pub mod params;
pub use params::{MacVisualEffectMaterial, MaterialParams};
#[doc(hidden)] pub use params::{DEFAULT_BACKDROP_BLUR, FadeMaskKey, MAX_MATERIAL_BLUR, MAX_MATERIAL_BRIGHTNESS, MAX_MATERIAL_SATURATION, visual_effect_config};

/// A backdrop material the system composites behind a window.
///
/// On Windows 11 (`windows-system-material`) and Linux Wayland, the element's fill controls
/// whether behind-window blur is requested:
/// - **No fill**: the material draws alone (Windows 11 Acrylic supplies Microsoft's WinUI 3
///   light/dark tint; Wayland draws transparent over compositor blur).
/// - **Translucent fill (`alpha < 1.0`)**: draws as a tint over the live blur.
/// - **Opaque fill (`alpha >= 1.0`)**: the fill wins and no material or blur is requested (use
///   for surfaces that blur only when a theme makes them translucent). Drop `.fill(...)` or make
///   it translucent to blur.
///
/// On Windows 11, light-theme Acrylic uses Microsoft's WinUI 3 light recipes (`#FCFCFC` /
/// `#F3F3F3`), which are designed for dark text chosen from the active theme.
///
/// ```no_run
/// use rune::{Color, El, SystemMaterial, el};
///
/// // No fill: platform material alone (self-tinted Acrylic on Windows 11).
/// let _pill: El = el().size(220.0, 48.0).radius(24.0).system_material(SystemMaterial::Popover);
///
/// // Translucent fill: tinted over the live blur.
/// let _tinted: El = el().w(240.0).h_full()
///     .fill(Color::BLACK.alpha(0.35))
///     .system_material(SystemMaterial::Sidebar);
///
/// // Opaque fill: stays solid and unblurred on Windows/Wayland (no material requested).
/// let _solid: El = el().w_full().h(48.0).fill(Color::WHITE).system_material(SystemMaterial::Sidebar);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SystemMaterial {
    /// Liquid Glass (`NSGlassEffectView`, regular style) on macOS 26 and later; the popover
    /// material on earlier macOS.
    Glass,
    /// The popover vibrancy material (`NSVisualEffectView`, `.popover`, behind window, always
    /// active).
    Popover,
    /// The sidebar vibrancy material (`NSVisualEffectView`, `.sidebar`, behind window,
    /// following the window's active state: vibrant while active and flat when inactive,
    /// matching Finder and Mail sidebars). Kept as `.sidebar` in legacy mode and before
    /// macOS 26.
    Sidebar,
    /// Tunable behind-window blur (`CABackdropLayer` + `CAFilter` on macOS when built with
    /// the opt-in `macos-backdrop` feature, not disabled via `RUNE_MACOS_BACKDROP=off` or
    /// `RUNE_SYSTEM_MATERIAL=legacy`, and backed by runtime QuartzCore classes). Tune blur
    /// radius, saturation, brightness, lift, highlights, and shadows via [`MaterialParams`].
    ///
    /// Falls back cleanly to [`SystemMaterial::Popover`] on macOS when `macos-backdrop` is
    /// disabled, opted out, in legacy mode, or unavailable at runtime. Maps to chromatic
    /// Acrylic on Windows 11 (`windows-system-material`) and uses standard platform fallback
    /// everywhere else.
    Backdrop,
}

/// Default native material views per window. Elements past the window's limit draw their
/// fallback instead; raise or lower the per-window cap (up to 64) with
/// [`App::max_native_materials`](crate::App::max_native_materials).
pub const MAX_NATIVE_MATERIALS: usize = 4;

/// Hard upper bound on per-window native material views so a large configured limit cannot
/// exhaust AppKit backdrop surfaces.
#[doc(hidden)] pub const MAX_NATIVE_MATERIALS_CAP: usize = 64;
