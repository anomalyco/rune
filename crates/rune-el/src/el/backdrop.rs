//! Backdrops: system materials behind the window (`El::system_material`) and blur of the
//! window's own content (`El::backdrop_blur`, [`BackdropBlur`]).
use crate::El;
use crate::color_matrix::ColorMatrix;

/// Composable backdrop blur and vibrancy filter chain for [`El::backdrop_blur`].
///
/// Combines a Gaussian blur radius (`sigma` in logical points) with an optional 5×4 straight-sRGB
/// [`ColorMatrix`] filter chain evaluated on the blurred backdrop sample before the element's own
/// fill tint, border, and children composite on top. Requires `sigma > 0.0`: a `sigma <= 0.0`
/// blur is a no-op and discards any attached colour-matrix filters.
///
/// For refractive Liquid Glass optics (edge bevel refraction, chromatic dispersion, and specular
/// rim highlights) over in-window content, use `rune_fx::Fx::lens` (`LensParams`) with
/// [`El::effect_backdrop`](El::effect_backdrop). To compile both plain and filtered
/// `BackdropBlur` pipelines off-thread ahead of first use on native, pass
/// `PrewarmEffects::BACKDROP_BLUR` to `App::prewarm_effects` or `WindowSpec::prewarm_effects`.
///
/// Implements `From<f32>` so plain `el().backdrop_blur(12.0)` stays unchanged and defaults to
/// [`ColorMatrix::IDENTITY`] with zero extra GPU or CPU overhead:
///
/// ```no_run
/// use rune::{BackdropBlur, Color, el};
///
/// let _glass = el()
///     .size(280.0, 120.0)
///     .radius(16.0)
///     .backdrop_blur(BackdropBlur::new(20.0).saturate(1.8).contrast(1.1))
///     .fill(Color::WHITE.alpha(0.18));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropBlur {
    sigma: f32,
    matrix: ColorMatrix,
}

impl Default for BackdropBlur {
    #[inline]
    fn default() -> Self {
        Self { sigma: 0.0, matrix: ColorMatrix::IDENTITY }
    }
}

impl From<f32> for BackdropBlur {
    #[inline]
    fn from(sigma: f32) -> Self {
        Self::new(sigma)
    }
}

impl BackdropBlur {
    /// Creates a backdrop blur with Gaussian standard deviation `sigma` in logical points and
    /// [`ColorMatrix::IDENTITY`] (no colour filtering). Non-finite or negative `sigma` clamps to `0.0`,
    /// which disables the backdrop blur and discards any attached colour-matrix filters.
    #[inline]
    pub fn new(sigma: f32) -> Self {
        let s = if sigma.is_finite() { sigma.max(0.0) } else { 0.0 };
        if s > 0.0 {
            rune_core::render_used::mark_backdrop_blur();
            rune_core::render_used::mark_effect_warm();
        }
        Self { sigma: s, matrix: ColorMatrix::IDENTITY }
    }

    /// Returns the Gaussian blur standard deviation in logical points (`>= 0.0`).
    #[inline]
    pub fn sigma(self) -> f32 {
        self.sigma
    }

    /// Returns the composed 5×4 straight-sRGB [`ColorMatrix`] applied to the blurred backdrop.
    #[inline]
    pub fn matrix(self) -> ColorMatrix {
        self.matrix
    }

    /// Appends a 5×4 straight-sRGB [`ColorMatrix`] stage via [`ColorMatrix::then`].
    /// Non-finite matrices are ignored.
    #[inline]
    pub fn color_matrix(mut self, matrix: ColorMatrix) -> Self {
        if matrix.is_finite() {
            self.matrix = self.matrix.then(matrix.canonicalize());
        }
        self
    }

    /// Appends a saturation stage (`0.0` = grayscale, `1.0` = identity, `1.8` = vibrant glass).
    #[inline]
    pub fn saturate(self, amount: f32) -> Self {
        self.color_matrix(ColorMatrix::saturate(amount))
    }

    /// Appends a contrast stage (`0.0` = flat 50% gray, `1.0` = identity, `> 1.0` = punchier).
    #[inline]
    pub fn contrast(self, amount: f32) -> Self {
        self.color_matrix(ColorMatrix::contrast(amount))
    }

    /// Appends a brightness stage (`0.0` = black, `1.0` = identity, `> 1.0` = brighter).
    #[inline]
    pub fn brightness(self, amount: f32) -> Self {
        self.color_matrix(ColorMatrix::brightness(amount))
    }
}

impl El {
    /// Back this node with a system backdrop material: the platform blurs what is behind the
    /// window under the node's rect and corner radius (the largest of its corners), which follow
    /// layout and animation like any other paint.
    ///
    /// ### Fill rules (Windows 11 and Linux Wayland)
    ///
    /// On Windows 11 (`windows-system-material`) and Linux Wayland, the element's fill decides
    /// whether behind-window blur is requested:
    /// - **No fill**: the material draws alone (Windows 11 Acrylic supplies Microsoft's WinUI 3
    ///   theme tint; Wayland draws transparent over compositor blur).
    /// - **Translucent fill (`alpha < 1.0`)**: the fill draws as a tint over the live blur.
    /// - **Opaque fill (`alpha >= 1.0`)**: the fill wins and **no material or blur is requested**
    ///   (use this for a surface that is a material only when the theme makes it translucent, such
    ///   as `rune-kit::Toolbar`). Drop `.fill(...)` or lower its alpha to restore blur.
    ///
    /// On macOS, native views sit behind the element and always replace its fill while active.
    ///
    /// - **macOS**: native in transparent windows (`NSGlassEffectView` / `NSVisualEffectView`).
    ///   The native view sits behind the element, replaces its fill, ignores ancestor clips, and
    ///   punches a hole inside the node's outer shadows.
    /// - **Windows 11 Build 22000+**: opt-in behind the off-by-default `windows-system-material`
    ///   Cargo feature on transparent DirectComposition hardware-GPU windows and overlays when the
    ///   system permits effects (Transparency effects enabled, Battery/Energy Saver off,
    ///   composition effects supported/fast, High Contrast off, and not in a Remote Desktop
    ///   session). Uses Microsoft's Windows 11 Acrylic Luminosity + Color `CompositionEffectBrush`
    ///   over `HostBackdropBrush` (`Popover` = Default Acrylic, `Sidebar` = Base Acrylic,
    ///   `Glass` = clearer chromatic Acrylic), following light/dark theme switches and degrading to
    ///   a WCAG >=4.5:1 flat tint if the effect factory fails. Light-theme Acrylic matches
    ///   Microsoft's WinUI 3 light brushes (`#FCFCFC` / `#F3F3F3`) and is intended for dark text
    ///   chosen from `cx.system_dark()` (white text over light Acrylic will look washed out).
    ///   Whenever the system will not draw the material, Rune tears down visuals and draws the
    ///   element's fallback fill instead.
    /// - **Linux Wayland**: active on transparent GPU windows and overlays (`zwlr_layer_shell_v1`
    ///   and toplevel fallbacks) when [`WindowBackdrop::None`](crate::WindowBackdrop::None) is
    ///   active and the compositor advertises `ext_background_effect_v1` (`Capability::Blur`) or
    ///   `org_kde_kwin_blur_manager` (opt out with `RUNE_SYSTEM_MATERIAL=off`). Because Wayland
    ///   compositor blur has no tint of its own, Wayland mode keeps a translucent fill as the tint
    ///   (drawing transparent when no fill is set), punches the outer-shadow interior hole, clips
    ///   the blur region to ancestor clips and rounded corners, and leaves opaque fills
    ///   (`alpha >= 1.0`) unchanged without adding them to the blur region. Because Wayland blur
    ///   protocols have no opacity parameter, compositor blur is all-or-nothing under a fading
    ///   element: it stays at full strength until effective opacity drops below `0.10`, then turns
    ///   off. Respects [`App::max_native_materials`](crate::App::max_native_materials) (default 4;
    ///   elements beyond the limit draw their fallback fill).
    ///   Query [`Cx::window_backdrop_supported`](crate::Cx::window_backdrop_supported) with
    ///   [`WindowBackdrop::Blur`](crate::WindowBackdrop::Blur) to choose translucent vs opaque
    ///   fills with one check.
    /// - **Elsewhere**: in opaque windows, X11/XWayland, unsupported compositors, web, and
    ///   headless renders, the element's fill (or a neutral tint without one) draws instead. Under
    ///   [`El::cache`](Self::cache), a fallback-only material keeps reusing its cached raster and
    ///   replays its recorded rect (translated and scaled with the layer) into
    ///   [`Runtime::system_materials`](crate::Runtime::system_materials) and
    ///   [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials), while an
    ///   active native or Wayland blur mode draws the subtree live.
    ///
    /// `Glass` also turns on `continuous_corners`, the only curve `NSGlassEffectView` draws, so
    /// the fill, clip and shadow hole match the glass; `Popover` and `Sidebar` follow
    /// `continuous_corners`. A window hosts at most [`App::max_native_materials`](crate::App::max_native_materials)
    /// native views (default [`MAX_NATIVE_MATERIALS`](crate::MAX_NATIVE_MATERIALS)); later visible
    /// elements draw their fallback and report [`ElementInfo::material_fallback`](crate::ElementInfo::material_fallback).
    ///
    /// For a whole-window OS backdrop (Windows 11 Mica, Mica Alt, or Desktop Acrylic, or Linux
    /// Wayland whole-surface blur via [`WindowBackdrop::Blur`](crate::WindowBackdrop::Blur)), use
    /// [`WindowBackdrop`](crate::WindowBackdrop) instead. For an in-window blur of Rune's own
    /// content on every platform, use [`El::backdrop_blur`](Self::backdrop_blur).
    ///
    /// ```no_run
    /// use rune::{Color, El, SystemMaterial, el};
    ///
    /// // 1. No fill: the platform material supplies its own tint (theme-aware Acrylic on Windows 11).
    /// let _material_only: El = el()
    ///     .size(220.0, 48.0).radius(24.0)
    ///     .system_material(SystemMaterial::Popover);
    ///
    /// // 2. Translucent fill (alpha < 1.0): draws as an authored tint over the live blur.
    /// let _tinted: El = el()
    ///     .size(320.0, 180.0).radius(12.0)
    ///     .fill(Color::BLACK.alpha(0.35))
    ///     .system_material(SystemMaterial::Glass);
    ///
    /// // 3. Opaque fill (alpha >= 1.0): the fill wins and no material is requested on Windows/Wayland
    /// //    (use when an opaque theme covers a surface that blurs only in a translucent theme).
    /// let _opaque_themed: El = el()
    ///     .w_full().h(48.0)
    ///     .fill(Color::WHITE)
    ///     .system_material(SystemMaterial::Sidebar);
    /// ```
    pub fn system_material(self, material: crate::SystemMaterial) -> Self {
        self.system_material_with(material, crate::MaterialParams::new())
    }

    /// Like [`El::system_material`](Self::system_material), with per-element appearance overrides
    /// ([`MaterialParams`](crate::MaterialParams)).
    ///
    /// Leaving a field unset in `params` keeps the platform preset's default. On macOS
    /// (`NSVisualEffectView`), `macos_material` selects any semantic `NSVisualEffectMaterial` and
    /// `fade_x`/`fade_y` linearly fade opacity via a 16-bit `maskImage`. On Windows 11
    /// (`windows-system-material`), `tint`, `tint_opacity`, `luminosity_opacity`, and `saturation`
    /// (including `> 1.0` saturation boosts) tune the Acrylic `CompositionEffectBrush` recipe.
    /// Platforms (and macOS Liquid Glass `NSGlassEffectView`) that cannot honour a field ignore it.
    ///
    /// ```no_run
    /// use rune::{El, MaterialParams, SystemMaterial, el};
    ///
    /// let _vibrant_glass: El = el()
    ///     .size(220.0, 48.0).radius(24.0)
    ///     .system_material_with(
    ///         SystemMaterial::Glass,
    ///         MaterialParams::new()
    ///             .luminosity_opacity(0.65)
    ///             .tint_opacity(0.08)
    ///             .saturation(1.6),
    ///     );
    /// ```
    pub fn system_material_with(
        mut self,
        material: crate::SystemMaterial,
        params: crate::MaterialParams,
    ) -> Self {
        if material == crate::SystemMaterial::Glass { self.vis_flags.set(crate::el::VisualFlags::CONTINUOUS_CORNERS, true); }
        self.cold_mut().material = Some((material, params));
        self
    }

    /// Blurs what is already drawn behind this element in the same window, inside its rounded
    /// (or continuous) corners and clip, then draws the element's fill over the blur as a tint,
    /// with its border and children on top: `el().backdrop_blur(8.0).fill(tint)` is a frosted
    /// bar. `sigma` is the Gaussian standard deviation in points, as in CSS
    /// `backdrop-filter: blur()`; `sigma <= 0.0` turns it off and discards any attached
    /// [`BackdropBlur`] colour-matrix filters. Blurs past about 78 points at 2x stop growing.
    ///
    /// Unlike [`El::system_material`](Self::system_material) (per-element behind-window blur on
    /// macOS, Linux Wayland, and opt-in Windows 11) and [`WindowBackdrop`](crate::WindowBackdrop)
    /// (whole-window OS backdrop on Windows 11 and Linux Wayland), this blurs Rune's own content
    /// and looks the same on every platform. The element's own opacity (including its
    /// default enter and exit fade) fades the blur with it while still blurring what sits behind
    /// the element, and its outer shadows leave the blurred interior clear. Blurs drawn into a
    /// target that can't be copied (no `COPY_SRC`, or a caller's own `wgpu::RenderPass` via
    /// `Renderer::draw_range`) draw only their fill. Inside an ancestor drawn as one layer (an
    /// ancestor with opacity below 1 — including one playing a fade transition — `El::group_opacity`,
    /// `El::blur`, `El::cache` or a rotation) the backdrop is what that layer has drawn so far,
    /// matching CSS's Backdrop Root. While [`Cx::system_reduced_transparency`](crate::Cx::system_reduced_transparency)
    /// is true, the blur is skipped and the element draws only its fill, border and children.
    /// Inspection tools read the presented sigma via
    /// [`ElementInfo::backdrop_blur`](crate::ElementInfo::backdrop_blur) (and `backdropBlur` in
    /// `--tree` JSON).
    ///
    /// # Memory & cost model
    ///
    /// On the GPU, active blurs share a pooled backdrop copy sized to the union of visible blur
    /// regions and a half-resolution `Rgba16Float` dual-filter pyramid (`7` down mips, `6` up mips)
    /// packed across independent sibling blurs in the same pass. When a window rests (both visible
    /// idle rest and hidden rest), the renderer immediately releases the backdrop copy and pyramid
    /// textures to zero bytes and schedules non-blocking GPU retirement, recreating them lazily on
    /// the next blurred frame. Root-pass backdrop blurs completely covered by an opaque rectangle
    /// are culled before texture allocation or drawing. During CPU software boot, blurring uses
    /// packed `Rgba16Float` (`8 B/texel`) single-slot scratch with a `1 MiB` per-level retention
    /// cap and no full-region pixel cache. Keep blurred elements scoped to the frosted surface area
    /// rather than spanning the whole window behind opaque panels.
    #[inline]
    pub fn backdrop_blur(self, blur: impl Into<BackdropBlur>) -> Self {
        self.backdrop_blur_value(blur.into())
    }

    /// Non-generic body of [`backdrop_blur`](Self::backdrop_blur): one copy for every caller's
    /// argument type.
    fn backdrop_blur_value(mut self, blur: BackdropBlur) -> Self {
        let s = blur.sigma;
        if s > 0.0 {
            rune_core::render_used::mark_backdrop_blur();
            rune_core::render_used::mark_effect_warm();
        }
        let matrix = (s > 0.0 && blur.matrix.is_finite() && !blur.matrix.is_identity())
            .then(|| blur.matrix.canonicalize());
        if s != 0.0
            || matrix.is_some()
            || self.vis.cold.rare_extra_get().is_some_and(|e| {
                e.backdrop_blur != 0.0 || e.backdrop_color_matrix.is_some()
            })
        {
            let extra = &mut *self.vis.cold_mut().rare.extra;
            extra.backdrop_blur = s;
            match (extra.backdrop_color_matrix.as_deref_mut(), matrix) {
                (Some(slot), Some(m)) => *slot = m,
                (None, Some(m)) => extra.backdrop_color_matrix = Some(Box::new(m)),
                (_, None) => extra.backdrop_color_matrix = None,
            }
        }
        self
    }
}
