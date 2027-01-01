//! Constructor and builder methods for [`OverlaySpec`].

use crate::{Align, Cx, El, ScreenEdge};

use super::{OverlayCreated, OverlayOptions, OverlaySpec, PointerEdgePolicy, WaylandSurface};

macro_rules! overlay_setters {
    (@set $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = $a; self } )*
    };
    (@opt $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = Some($a); self } )*
    };
    (@flag $( $(#[$m:meta])* $fn:ident => $($f:ident).+; )*) => {
        $( $(#[$m])* pub fn $fn(mut self) -> Self { self.$($f).+ = true; self } )*
    };
    (@box $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$f = Some(Box::new($a)); self } )*
    };
    (@map $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+ = $val:expr; )*) => {
        $( $(#[$m])* pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = $val; self } )*
    };
}

impl<T: 'static> OverlaySpec<T> {
    /// Creates an overlay with default placement (`ScreenEdge::Top`, centered, `0.0` margin/inset,
    /// non-interactive) and default runtime/platform options.
    pub fn new(name: &'static str, size: (f32, f32), view: fn(&T, &mut Cx<T>) -> El) -> Self {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        crate::overlay::runtime_hooks::register_overlay();
        Self {
            name, size, edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 0.0, interactive: false, view,
            options: OverlayOptions::default(), on_key: None, on_created: None, on_availability: None, poll: None, compositor: None,
            setup: None, runtime: crate::app::RuntimeConfig::default(), font_smoothing: None, wheel_glide: None,
            wheel_curve: None, wheel_line: None, trackpad_scroll_multiplier: None, trackpad_momentum: None, in_window_popup_menus: None, macos_level: None,
            macos_color_space: crate::MacColorSpace::Srgb, window_backdrop: crate::WindowBackdrop::None,
            frame_latency: None, wide_color: false, wide_color_blend: crate::WideColorBlend::Linear, wide_color_depth: crate::WideColorDepth::Float16, vsync: true, present_mode: None, retain_large_damage: false, layer_cache_budget: None,
            keyboard_dispatch: crate::KeyboardDispatch::Batched, pointer_dispatch: crate::PointerDispatch::Batched,
            on_materials: None, animate_reveal: false, suspend_during_file_dialog: false, release_after: None, rest_after: crate::window::rest::REST_AFTER,
            renderer: crate::RendererKind::Gpu, pointer_edge: PointerEdgePolicy::default(), pointer_insets: [0.0; 4], sizing: crate::ContentSizing::Fixed, min_size: None, max_size: None,
            outside_namespace: None, outside_all_outputs: false, outside_layer: None,
            outside_hole_frame: crate::OutsideHoleFrame::Catcher, on_outside_press: None, on_outside_press_detail: None, on_placement: None, on_displays: None, on_active_space: None, on_frame_encoded: None, on_frame_drawn: None,
            wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig::default(),
            wayland_surface: WaylandSurface::Layer,
            prewarm_shaders: None,
            scenes: &[],
        }
    }

    overlay_setters! { @set
        /// Screen edge this overlay sits on when `options.placement` is `None` (default `ScreenEdge::Top`).
        edge(edge: ScreenEdge) => edge;
        /// Distance from the screen edge, in points (default `0.0`).
        margin(margin: f32) => margin;
        /// Alignment along the anchored edge (default `Align::Center`).
        align(align: Align) => align;
        /// Inset from the start or end of the anchored edge, in points (default `0.0`).
        inset(inset: f32) => inset;
        /// Whether pointer clicks reach the view instead of passing through (default `false`).
        interactive(interactive: bool) => interactive;
        /// Sets display targeting, placement, stacking, capture exclusion, and native input policy,
        /// preserving any other builder settings already configured on this overlay.
        options(options: OverlayOptions) => options;
        /// Selects how pointer-anchored placements ([`OverlayPlacement::FollowPointer`](crate::OverlayPlacement::FollowPointer)
        /// and [`OverlayPlacement::AtPointer`](crate::OverlayPlacement::AtPointer)) handle display
        /// edges (defaults to [`PointerEdgePolicy::Clamp`]).
        ///
        /// Update at runtime with [`OverlayHandle::set_pointer_edge`](crate::OverlayHandle::set_pointer_edge).
        /// Ignored by non-pointer placements (`Edge`, `Rect`, `FullScreen`).
        pointer_edge(policy: PointerEdgePolicy) => pointer_edge;
        /// Temporarily hides this overlay while any native file dialog in this app is open
        /// (whether opened by the main window, another window, another overlay, or this overlay
        /// itself) and restores it automatically once no file dialog remains open (defaults to
        /// `false`).
        ///
        /// Useful for high-level overlays (`NSPanel` status/above-status levels on macOS,
        /// Wayland `Top`/`Overlay` layers with exclusive keyboard interactivity, or Windows
        /// `HWND_TOPMOST` tool windows) that would otherwise obscure or block a native file
        /// picker. When an overlay with `suspend_during_file_dialog(true)` opens its own file
        /// dialog, the suspension hides the overlay without cancelling the dialog and restores it
        /// once the user picks or cancels. Explicitly calling
        /// [`OverlayHandle::hide`](crate::OverlayHandle::hide),
        /// [`OverlayHandle::fade_out`](crate::OverlayHandle::fade_out),
        /// [`OverlayHandle::close`](crate::OverlayHandle::close), or
        /// [`Tx::close_window`](crate::Tx::close_window) while suspended cancels both suspension
        /// and any in-flight file dialog owned by this overlay. Update at runtime with
        /// [`OverlayHandle::set_suspend_during_file_dialog`](crate::OverlayHandle::set_suspend_during_file_dialog).
        suspend_during_file_dialog(suspend: bool) => suspend_during_file_dialog;
        /// Selects the Wayland surface role for this overlay (defaults to [`WaylandSurface::Layer`]).
        ///
        /// [`WaylandSurface::SessionLock`] binds an `ext_session_lock_surface_v1` to the app's active
        /// [`AppHandle::lock_session`](crate::AppHandle::lock_session) lock on the targeted output and
        /// fails cleanly without falling back to XWayland, a toplevel, or a regular window off Wayland.
        wayland(surface: WaylandSurface) => wayland_surface;
        /// How long this overlay stays idle after presenting a frame before giving back unused
        /// renderer and runtime caches (default `2 s`), like [`App::rest_after`](crate::App::rest_after).
        ///
        /// Increase this on overlays that redraw on a multi-second cadence (for example every
        /// 3–5 s) so Rune does not wake between redraws to tear down and reallocate warm caches
        /// on every cycle. Under OS low-memory pressure, idle rest still clamps to at most `1 s`,
        /// sustained active drawing still trims every `30 s`, and hiding or full occlusion still
        /// gives back everything immediately. Ignored on web (web in-canvas overlays do not
        /// schedule idle rest timers).
        ///
        /// ```no_run
        /// use std::time::Duration;
        /// use rune::{OverlayOptions, OverlaySpec, el};
        ///
        /// let _overlay = OverlaySpec::new("status", (240.0, 64.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .rest_after(Duration::from_secs(10));
        /// ```
        rest_after(after: std::time::Duration) => rest_after;
        /// Composite this overlay's translucent fills, blurs, shadows, images, video and text in
        /// sRGB (gamma) space instead of linear light, matching CSS and Core Animation (on by
        /// default). With a `Compositor`, `Frame::srgb_blend` says which encoding its passes must
        /// match.
        srgb_blend(enabled: bool) => runtime.srgb_blend;
        /// Selects how this overlay derives its surface dimensions from its layout content
        /// (defaults to [`ContentSizing::Fixed`](crate::ContentSizing::Fixed)).
        ///
        /// With [`ContentSizing::Fit`](crate::ContentSizing::Fit),
        /// [`ContentSizing::FitHeight`](crate::ContentSizing::FitHeight), or
        /// [`ContentSizing::FitWidth`](crate::ContentSizing::FitWidth), Rune measures the view
        /// before creating or showing the surface so the very first presented frame opens at the
        /// exact measured size (no flash at a guessed size), and resizes in the same frame when
        /// content grows or shrinks. Pair with [`Self::min_size`] and [`Self::max_size`] to clamp
        /// fitted axes and wrap overflowing text at `max_size.0`.
        ///
        /// ```no_run
        /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
        ///
        /// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
        ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
        /// })
        /// .options(OverlayOptions::default())
        /// .sizing(ContentSizing::Fit)
        /// .max_size((420.0, 320.0));
        /// ```
        sizing(sizing: crate::ContentSizing) => sizing;
        /// Sets how macOS colour-manages this overlay panel (`NSWindow.colorSpace` and its
        /// `CAMetalLayer.colorspace`), like [`MacWindowOptions::color_space`](crate::MacWindowOptions::color_space).
        ///
        /// Defaults to [`MacColorSpace::Srgb`](crate::MacColorSpace::Srgb) so both the native Metal
        /// backend and the wgpu backend show sRGB colours as sRGB on wide-gamut displays. Pass
        /// [`MacColorSpace::Unmanaged`](crate::MacColorSpace::Unmanaged) to leave
        /// `NSWindow.colorSpace` unset (`nil`) and clear `CAMetalLayer.colorspace` so framebuffer
        /// values reach the display unmodified. Retained across hide/recreate and ignored on other
        /// platforms.
        ///
        /// ```no_run
        /// use rune::{MacColorSpace, OverlayOptions, OverlaySpec, el};
        ///
        /// let _overlay = OverlaySpec::new("raw", (240.0, 80.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .macos_color_space(MacColorSpace::Unmanaged);
        /// ```
        macos_color_space(color_space: crate::MacColorSpace) => macos_color_space;
        /// Opt-in whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop))
        /// for this overlay, applied on Windows 11 Build 22621+ (`DWMWA_SYSTEMBACKDROP_TYPE`) and
        /// retained across hide/show and recreation. Defaults to
        /// [`WindowBackdrop::None`](crate::WindowBackdrop::None).
        ///
        /// Update at runtime with
        /// [`OverlayHandle::set_window_backdrop`](crate::OverlayHandle::set_window_backdrop) or
        /// [`Tx::set_window_backdrop`](crate::Tx::set_window_backdrop), and read whether the OS
        /// accepted the backdrop attribute with [`Cx::window_backdrop`](crate::Cx::window_backdrop).
        ///
        /// On Windows 11, Rune keeps the overlay's non-client frame marked active
        /// (`WS_ACTIVECAPTION`) while a system backdrop is active so DWM draws live Mica, Mica
        /// Alt, and Desktop Acrylic even on non-activating overlays ([`KeyPolicy::None`]) without
        /// stealing foreground or keyboard focus. Windows still shows its own solid neutral
        /// fallback under system policies such as Battery Saver, High Contrast, or disabled
        /// Transparency Effects.
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, WindowBackdrop, el};
        ///
        /// let _overlay = OverlaySpec::new("hud", (280.0, 96.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .window_backdrop(WindowBackdrop::Acrylic);
        /// ```
        window_backdrop(backdrop: crate::WindowBackdrop) => window_backdrop;
        /// Opt into wide-color extended-range sRGB output (`Rgba16Float` with
        /// `EXTENDED_SRGB_LINEAR` by default, or `EXTENDED_SRGB` with [`Self::wide_color_blend`]),
        /// like [`App::wide_color`](crate::App::wide_color). Off by default (standard 8-bit sRGB).
        wide_color(enabled: bool) => wide_color;
        /// Blending transfer space when [`Self::wide_color`] is enabled, like
        /// [`App::wide_color_blend`](crate::App::wide_color_blend). Defaults to
        /// [`WideColorBlend::Linear`](crate::WideColorBlend::Linear).
        wide_color_blend(blend: crate::WideColorBlend) => wide_color_blend;
        /// Drawable storage format when [`Self::wide_color`] is enabled, like
        /// [`App::wide_color_depth`](crate::App::wide_color_depth). Defaults to
        /// [`WideColorDepth::Float16`](crate::WideColorDepth::Float16).
        wide_color_depth(depth: crate::WideColorDepth) => wide_color_depth;

        /// Controls when this key-taking native overlay drains queued keyboard input
        /// ([`KeyboardDispatch`](crate::KeyboardDispatch)), like
        /// [`App::keyboard_dispatch`](crate::App::keyboard_dispatch).
        ///
        /// Defaults to [`KeyboardDispatch::Batched`](crate::KeyboardDispatch::Batched). Ignored for
        /// overlays with [`KeyPolicy::None`](crate::KeyPolicy::None) and on web, iOS, and headless
        /// hosts.
        ///
        /// ```no_run
        /// use rune::{KeyPolicy, KeyboardDispatch, OverlayOptions, OverlaySpec, el};
        ///
        /// let _overlay = OverlaySpec::new("palette", (420.0, 280.0), |_: &(), _| el())
        ///     .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() })
        ///     .keyboard_dispatch(KeyboardDispatch::Immediate);
        /// ```
        keyboard_dispatch(mode: crate::KeyboardDispatch) => keyboard_dispatch;
        /// Controls when this input-taking native overlay drains queued pointer button presses
        /// and releases ([`PointerDispatch`](crate::PointerDispatch)), like
        /// [`App::pointer_dispatch`](crate::App::pointer_dispatch).
        ///
        /// Defaults to [`PointerDispatch::Batched`](crate::PointerDispatch::Batched). Ignored for
        /// native input on overlays with [`OverlayInput::None`](crate::OverlayInput::None) and on
        /// web, iOS, and headless hosts.
        ///
        /// ```no_run
        /// use rune::{OverlayInput, OverlayOptions, OverlaySpec, PointerDispatch, el};
        ///
        /// let _overlay = OverlaySpec::new("palette", (420.0, 280.0), |_: &(), _| el())
        ///     .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
        ///     .pointer_dispatch(PointerDispatch::Immediate);
        /// ```
        pointer_dispatch(mode: crate::PointerDispatch) => pointer_dispatch;
        /// Selects which rendering backend presents this overlay (defaults to
        /// [`RendererKind::Gpu`](crate::RendererKind::Gpu)).
        ///
        /// On Windows, [`RendererKind::Cpu`](crate::RendererKind::Cpu) keeps a transparent overlay on
        /// Rune's CPU painter (`CpuPainter`) for its whole lifetime and presents premultiplied BGRA
        /// frames through a documented Win32 layered window (`UpdateLayeredWindowIndirect` with
        /// `ULW_ALPHA`), creating no GPU device, swap chain, or `wgpu::Surface`. On macOS, Linux, iOS,
        /// and web in this step, `RendererKind::Cpu` is ignored cleanly (the overlay stays on GPU and
        /// [`Cx::renderer_kind`](crate::Cx::renderer_kind) reports `RendererKind::Gpu`); macOS has no
        /// CPU painter, and Linux transparent CPU overlays (`wl_shm` ARGB8888 / 32-bit ARGB X11) are a
        /// planned follow-up on this same builder.
        ///
        /// Trade-offs and limits on Windows CPU overlays:
        /// - **Frame pacing**: layered windows have no DXGI swap chain or hardware vsync queue; frames
        ///   are paced with `DwmGetCompositionTimingInfo` and the monitor refresh rate, which can show
        ///   minor cadence drift (~4–5% measured at 165 Hz). Keep continuously animating 120–165 Hz
        ///   overlays on [`RendererKind::Gpu`](crate::RendererKind::Gpu).
        /// - **GPU-only features**: [`WindowBackdrop`](crate::WindowBackdrop) reports
        ///   `WindowBackdrop::None` (`Cx::window_backdrop_supported` returns `false`),
        ///   [`El::system_material`](crate::El::system_material) draws its fallback fill (even with the
        ///   `windows-system-material` feature enabled, because CPU overlays have no DirectComposition
        ///   swap chain; query [`Cx::renderer_kind`](crate::Cx::renderer_kind) to detect CPU mode),
        ///   [`Self::compositor`] overrides `RendererKind::Cpu` back to GPU, and `NativeSurface`,
        ///   `El::blur`, non-90° `El::rotate`, nested `El::backdrop_blur`, and `FontSmoothing::Slug`
        ///   require the GPU (degradable modifiers paint without the GPU-only effect; non-degradable
        ///   features hold the previous frame or fail frame 1 cleanly). Query
        ///   [`Cx::renderer_kind`](crate::Cx::renderer_kind) inside the view to adapt.
        /// - **Hit-testing**: under `ULW_ALPHA`, Win32 treats pixels with `alpha == 0` as click-through
        ///   before `WM_NCHITTEST`; an invisible hit target needs `alpha >= 1/255`.
        /// - **Verification status**: live Windows desktop presentation has not yet been watched by the
        ///   team.
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, RendererKind, el};
        ///
        /// let _candidates = OverlaySpec::new("candidates", (320.0, 220.0), |_: &(), cx| {
        ///     let card = if cx.renderer_kind().is_cpu() { el().w_full().h_full() } else { el().w_full().h_full().blur(8.0) };
        ///     card
        /// }).options(OverlayOptions::default()).renderer(RendererKind::Cpu);
        /// ```
        renderer(kind: crate::RendererKind) => renderer;
        /// Covers every connected Wayland `wl_output` with its own outside-press catcher surface
        /// instead of only the overlay's own output (default `false`).
        ///
        /// Requires [`Self::outside`]. Each output's catcher uses the same resolved exclusive zone
        /// (`0` or `-1`) so panels and docks on every output keep their own clear area.
        /// [`OutsideArea::holes`](crate::OutsideArea::holes) apply only to the overlay's own output;
        /// [`OutsideArea::bands`](crate::OutsideArea::bands) apply to every output. Hot-plugged
        /// outputs receive a catcher while the area is active, and removed outputs are torn down.
        /// Ignored on other platforms.
        outside_all_outputs(all: bool) => outside_all_outputs;
        /// Selects the coordinate frame for [`OutsideArea::holes`](crate::OutsideArea::holes) on the
        /// Wayland outside-press catcher (default
        /// [`OutsideHoleFrame::Catcher`](crate::OutsideHoleFrame::Catcher)).
        ///
        /// Requires [`Self::outside`]. With
        /// [`OutsideHoleFrame::Overlay`](crate::OutsideHoleFrame::Overlay), holes are measured from
        /// the overlay's own top-left corner in compositor logical points and translated into the
        /// catcher's frame from the overlay's anchors, margins, and size whenever both share the same
        /// layout box (`exclusive_zone` `0` or `-1`). Translated holes are clipped only to the
        /// catcher's bounds (not the overlay's own box), so negative or extended coordinates can
        /// exclude adjacent controls. [`OutsideArea::bands`](crate::OutsideArea::bands) stay in the
        /// catcher's frame either way, and holes still apply only to the overlay's own output. Under
        /// [`ExclusiveZone::Reserve`](crate::ExclusiveZone::Reserve) (positive zone), overlay-local
        /// holes are ignored while `bands` still apply. Ignored on other platforms.
        outside_hole_frame(frame: crate::OutsideHoleFrame) => outside_hole_frame;
        /// Named review states, as [`AppSpec::scenes`](crate::app::AppSpec::scenes):
        /// `--window <overlay key> --scene NAME` shows the overlay with this state applied before its
        /// first frame.
        scenes(scenes: &'static [(&'static str, fn(&mut T))]) => scenes;
    }

    overlay_setters! { @opt
        on_focus(f: fn(&mut T, bool, &mut crate::Tx)) => runtime.on_focus;
        /// Runs when the system wall clock, time zone, or sleep/wake boundary changes, like
        /// [`App::on_clock_change`](crate::App::on_clock_change).
        on_clock_change(f: fn(&mut T, crate::ClockChangeKind, &mut crate::Tx)) => runtime.on_clock_change;
        /// Runs inside an update transaction when connected displays change (including work area
        /// and macOS safe-area/auxiliary notch rects), complementing [`App::on_displays`](crate::App::on_displays).
        on_displays(f: fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut crate::Tx)) => on_displays;
        /// macOS: runs inside an update transaction when the active Space changes, like
        /// [`App::on_active_space`](crate::App::on_active_space).
        on_active_space(f: fn(&mut T, &mut crate::Tx)) => on_active_space;
    }
    /// Runs on the UI thread after each frame of this overlay (`Drawn`, `Unchanged`, or
    /// `Skipped`), with `FrameEncoded::window` set to this overlay's name, like
    /// [`App::on_frame_encoded`](crate::App::on_frame_encoded). Zero-cost when unset.
    #[inline]
    pub fn on_frame_encoded(mut self, f: impl FnMut(&crate::FrameEncoded) + 'static) -> Self {
        self.on_frame_encoded = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each `Drawn` frame of this overlay with its runtime, like
    /// [`App::on_frame_drawn`](crate::App::on_frame_drawn). Zero-cost when unset.
    #[inline]
    pub fn on_frame_drawn(mut self, f: impl FnMut(&crate::Runtime<T>) + 'static) -> Self {
        self.on_frame_drawn = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after Rune dispatches a pointer or scroll interaction on this
    /// overlay, with `WindowPointerEvent::window` set to this overlay's name, like
    /// [`App::on_window_pointer`](crate::App::on_window_pointer). Zero-cost when unset.
    #[inline]
    pub fn on_window_pointer(mut self, f: impl FnMut(&crate::WindowPointerEvent) + 'static) -> Self {
        self.runtime.core.on_window_pointer = Some(std::rc::Rc::new(std::cell::RefCell::new(f)) as crate::frame::stage::SharedWindowPointer);
        self
    }

    /// Fallback handler for text-field menus when native pop-ups are unavailable, like
    /// [`App::on_field_menu`](crate::App::on_field_menu).
    ///
    /// ```no_run
    /// use rune::{FieldMenuRequest, OverlayOptions, OverlaySpec, Tx, el};
    ///
    /// let _overlay = OverlaySpec::new("quick", (320.0, 200.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .on_field_menu(|_: &mut (), _req: FieldMenuRequest, _tx: &mut Tx| {});
    /// ```
    #[inline]
    pub fn on_field_menu(mut self, f: fn(&mut T, rune_el::popup_menu::FieldMenuRequest, &mut crate::Tx)) -> Self {
        crate::runtime::hooks::register_edit();
        self.runtime.on_field_menu = Some(f);
        self
    }

    overlay_setters! { @opt
        /// Fallback handler for pop-up and context menus when native pop-ups are unavailable (such as
        /// Linux), like [`App::on_popup_menu`](crate::App::on_popup_menu).
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, PopupMenuRequest, Tx, el};
        ///
        /// let _overlay = OverlaySpec::new("quick", (320.0, 200.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .on_popup_menu(|_: &mut (), _req: PopupMenuRequest, _tx: &mut Tx| {});
        /// ```
        on_popup_menu(f: fn(&mut T, rune_el::popup_menu::PopupMenuRequest, &mut crate::Tx)) => runtime.on_popup_menu;
        /// Routes pop-up and context menus in this overlay to `on_popup_menu` / `on_field_menu` on
        /// macOS and Windows too, overriding the app's
        /// [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) (default `false`).
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, PopupMenuRequest, Tx, el};
        ///
        /// let _overlay = OverlaySpec::new("quick", (320.0, 200.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .in_window_popup_menus(true)
        ///     .on_popup_menu(|_: &mut (), _req: PopupMenuRequest, _tx: &mut Tx| {});
        /// ```
        in_window_popup_menus(enabled: bool) => in_window_popup_menus;
        /// How this overlay rasterises and places glyphs (see [`crate::FontSmoothing`]).
        /// Defaults to the app's `App::font_smoothing`; `Tx::set_font_smoothing` switches it
        /// while running.
        font_smoothing(mode: crate::FontSmoothing) => font_smoothing;
        /// Whether whole mouse-wheel notches ease smoothly rather than jumping immediately for this
        /// overlay. Defaults to the app's [`App::wheel_glide`](crate::App::wheel_glide).
        wheel_glide(on: bool) => wheel_glide;
        /// Whether phased trackpad scroll gestures synthesize elastic edge rubber-band and release
        /// momentum coasting for this overlay. Defaults to the app's
        /// [`App::trackpad_momentum`](crate::App::trackpad_momentum) (which defaults to enabled on
        /// native Linux/BSD and disabled elsewhere).
        trackpad_momentum(on: bool) => trackpad_momentum;
        /// Easing curve used for whole mouse-wheel notches in this overlay when wheel glide is
        /// enabled. Defaults to the app's [`App::wheel_curve`](crate::App::wheel_curve).
        wheel_curve(curve: crate::WheelCurve) => wheel_curve;
        /// Called at the start of every frame (unless a resting timer's poll already stood for it)
        /// so background data and timers can update the tree before input routes. Queued input and
        /// event handlers then run; whenever a non-`live_only` handler runs, `poll` runs again at the
        /// same frame clock before the view commits, alternating with any input `poll` itself queues
        /// (`Tx::send_key`) up to 4 follow-up rounds so work queued in a turn never waits for the next
        /// mouse move or wake. Idle frames, animation-only frames, `Tx::live_only` handlers, layout
        /// observers, and overlays without `poll` run no extra poll; call `Tx::request_poll` from a
        /// `live_only` handler or outside a frame when one is still needed. True means state changed,
        /// not that another frame is due. Defaults to the app's poll when its state type matches this
        /// overlay's. Use `Tx::wake_after` for the next timed update; deadlines also run while hidden,
        /// like the window host, without drawing.
        poll(f: fn(&mut T, f64, &mut crate::Tx) -> bool) => poll;
        on_key(f: fn(&mut T, &crate::KeyEvent, &mut crate::Tx) -> bool) => on_key;
        /// Like [`App::keymap`](crate::App::keymap): install a declarative [`Keymap`](crate::Keymap) for this overlay.
        keymap(keymap: crate::Keymap) => runtime.keymap;
        /// Like `AppSpec::setup`: called once at startup (and re-run on live edits under `rune/hot`) with a waker other threads use when new data arrives
        /// (an `ImageCache` decode, a channel). It runs on the event thread when the event loop
        /// starts, before the overlay's first frame and before updates queued through its handle.
        /// Waking a shown overlay draws a frame, which polls; a hidden one runs a frame without
        /// drawing. Headless runs invoke it once before the overlay's first frame.
        setup(f: fn(&mut T, crate::Waker)) => setup;
        /// Called on the event thread whenever this overlay's [`Availability`](crate::Availability)
        /// changes (for example `Unknown` to `Available` once created, `Available` to `Unavailable`
        /// when a surface fails or a Wayland compositor closes it, or `Unavailable` to `Available`
        /// when a later show succeeds).
        ///
        /// Repeated transitions to the same [`Availability`](crate::Availability) are ignored, and
        /// dropping the overlay does not call `f`. Inside `f`, [`OverlayHandle::availability`](crate::OverlayHandle::availability)
        /// and [`OverlayHandle::failure`](crate::OverlayHandle::failure) already report the new state.
        ///
        /// ```no_run
        /// use rune::{Availability, OverlayOptions, OverlaySpec, el};
        ///
        /// let overlay = OverlaySpec::new("status", (240.0, 44.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .on_availability(|_, availability, _tx| {
        ///         if availability == Availability::Unavailable {
        ///             // React to surface loss without a polling timer.
        ///         }
        ///     });
        /// ```
        on_availability(f: fn(&mut T, crate::Availability, &mut crate::Tx)) => on_availability;
        /// Minimum logical size `(width, height)` in points for axes fitted by [`Self::sizing`].
        /// Clamped to at least `(1.0, 1.0)` and never exceeding [`Self::max_size`] or the target
        /// display's sizing bounds (on Windows, [`Display::work_area`](crate::Display::work_area)
        /// for edge placements and full display bounds for [`OverlayPlacement::Rect`]; full display
        /// bounds on other platforms).
        ///
        /// ```no_run
        /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, el};
        ///
        /// let _hud = OverlaySpec::new("hud", (0.0, 0.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .sizing(ContentSizing::Fit)
        ///     .min_size((120.0, 36.0));
        /// ```
        min_size(size: (f32, f32)) => min_size;
        /// Maximum logical size `(width, height)` in points for axes fitted by [`Self::sizing`].
        /// Also applied as the root Taffy `max_size` constraint so wrapping text wraps at `size.0`
        /// instead of laying out on one unbounded line; further capped by the target display's
        /// sizing bounds (on Windows, [`Display::work_area`](crate::Display::work_area) for edge
        /// placements and full display bounds for [`OverlayPlacement::Rect`]; full display bounds
        /// on other platforms) and the surface's physical pixel limit. Pass bounds derived from
        /// [`Display::work_area`](crate::Display::work_area) here when a content-sized
        /// [`OverlayPlacement::Rect`] overlay should not exceed the work area.
        ///
        /// ```no_run
        /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
        ///
        /// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
        ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
        /// })
        /// .options(OverlayOptions::default())
        /// .sizing(ContentSizing::Fit)
        /// .max_size((420.0, 320.0));
        /// ```
        max_size(size: (f32, f32)) => max_size;
        /// `release_gpu_when_hidden`, once the overlay has stayed hidden for `after`: shows in
        /// a burst (a HUD across a few dictations) keep their surface and show at once, and an app
        /// at rest gives the device back. A non-prewarmed overlay keeps its CPU glyph and icon masks
        /// until `after` elapses, then releases them with the GPU surface and places what it draws
        /// again on the next show; a prewarmed overlay (`OverlayOptions::prewarm`) keeps its masks
        /// and still makes its surface only to show. macOS ignores it: a prewarmed panel retains its
        /// pixels at alpha zero.
        release_gpu_after(after: std::time::Duration) => release_after;
        /// The macOS window level (`NSWindow.Level`, e.g. 3 for `.floating`), in place of
        /// `OverlayOptions::level`; `OverlayHandle::set_macos_level` changes it later. At any
        /// level a macOS overlay goes exactly where it's placed, over the menu bar too.
        macos_level(level: isize) => macos_level;
        /// Places the Wayland outside-press catcher on a fixed [`WaylandLayer`](crate::WaylandLayer)
        /// instead of following the overlay's own layer (default: follow the overlay's layer).
        ///
        /// Requires [`Self::outside`]. Use [`WaylandLayer::Top`](crate::WaylandLayer::Top) while the
        /// overlay sits on [`WaylandLayer::Overlay`](crate::WaylandLayer::Overlay) so other `Overlay`
        /// surfaces (such as notification toasts or hot-corner strips) keep taking pointer input above
        /// the catcher without manual holes; fullscreen windows still sit between `Top` and
        /// `Overlay`. When set, catchers stay on `layer` across live
        /// [`OverlayHandle::set_wayland_layer`](crate::OverlayHandle::set_wayland_layer) updates.
        /// Ignored on other platforms.
        outside_layer(layer: crate::WaylandLayer) => outside_layer;
    }

    overlay_setters! { @flag
        /// Like `App::modifier_keys`: send modifier keys pressed and released on their own
        /// (`Key::Modifier`) to `on_key` and the focused input. Off by default.
        modifier_keys => runtime.modifier_keys;
        /// Like [`App::media_keys`](crate::App::media_keys): opt into hardware media transport
        /// keys ([`Key::Media`](crate::Key::Media)) for this overlay. Off by default.
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, el};
        ///
        /// let overlay = OverlaySpec::new("mini-player", (240.0, 64.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .media_keys();
        /// let _ = overlay;
        /// ```
        media_keys => runtime.media_keys;
        /// Showing doesn't settle motion: what the state started while hidden plays from the
        /// first visible frame, such as a notification stack's first card entering. By default
        /// an unretained overlay shows settled, at its target.
        animate_reveal => animate_reveal;
    }

    /// Draw every rendered overlay frame, including hidden prewarm frames, through this
    /// compositor. `Frame::draw_ui` keeps the overlay's transparent clear. Runtime-only
    /// hidden timer updates do not render or call the compositor.
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<T>) -> Self {
        crate::gpu::register_wgsl_compiler();
        self.compositor = Some(Box::new(compositor));
        self
    }

    overlay_setters! { @box
        /// Called on the event thread after native creation, before the first show, and again for
        /// each window made later (Windows and macOS make a new one for each show with
        /// `release_gpu_when_hidden`), so a window number in a capture filter stays current.
        /// Use `prewarm: true` to create at startup rather than waiting for `show()`.
        on_created(f: impl FnMut(OverlayCreated) + 'static) => on_created;
        /// Called on the event thread with each frame's
        /// [`El::system_material`](crate::El::system_material) rects
        /// ([`MaterialFrame`](crate::MaterialFrame)), after the frame is built and just before it
        /// presents, hidden prewarm frames included; an idle overlay draws no frames and so calls
        /// nothing. Where Rune hosts no native material (everywhere but macOS) the element draws only
        /// its fallback fill, so an app can keep its own backdrop (a companion window or composition
        /// visual) under these rects in step with the frame. Give the element a translucent
        /// [`El::fill`](crate::El::fill) of its own to replace the neutral fallback tint. A frame
        /// lists no rects once the last material element is gone. It only runs for frames that
        /// present, so hiding the overlay ([`OverlayHandle::hide`](crate::OverlayHandle::hide)),
        /// releasing its surface (`release_gpu_when_hidden`, `release_gpu_after`) or losing it sends
        /// no final empty frame: hide the backdrop alongside the app's own `hide` calls and when
        /// [`on_availability`](Self::on_availability) reports the overlay unavailable.
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, SystemMaterial, el};
        ///
        /// let _overlay = OverlaySpec::new("island", (720.0, 200.0), |_: &(), _| {
        ///     el().w(240.0).h(44.0).radius(22.0).system_material(SystemMaterial::Glass)
        /// })
        /// .options(OverlayOptions::default())
        /// .on_materials(|frame| {
        ///     for draw in frame.draws() {
        ///         let (_rect, _radius) = draw.points(frame.scale());
        ///         // Move this app's own backdrop visual to `_rect` with `_radius` corners.
        ///     }
        /// });
        /// ```
        on_materials(f: impl FnMut(crate::app::shell_hooks::MaterialFrame<'_>) + 'static) => on_materials;
    }

    overlay_setters! { @map
        /// Maps pointer, wheel, and touch coordinates from logical window points to logical view
        /// points before hit testing, returning `None` when off-plane or occluded, like
        /// [`App::map_pointer`](crate::App::map_pointer).
        map_pointer(f: impl Fn(&T, (f32, f32)) -> Option<(f32, f32)> + 'static) => runtime.map_pointer = Some(std::rc::Rc::new(f));
        /// Maximum number of native `El::system_material` views this overlay may host at once
        /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64), like
        /// [`App::max_native_materials`](crate::App::max_native_materials).
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, el};
        ///
        /// let overlay = OverlaySpec::new("notifications", (360.0, 520.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .max_native_materials(8);
        /// ```
        max_native_materials(max: usize) => runtime.max_native_materials = rune_el::runtime_pods::system_material::clamp_max_native_materials(max);
        /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation in
        /// this overlay (`0.0`, default = full display rate; positive finite values clamp to at least
        /// `1.0` Hz, non-positive or non-finite values normalize to `0.0`), like
        /// [`App::reveal_fps`](crate::App::reveal_fps).
        ///
        /// `30.0` Hz is recommended because it divides both 60 Hz and 120 Hz displays cleanly without
        /// beat judder (Apple WWDC21 Session 10147), though any positive rate is accepted.
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, el};
        ///
        /// let _overlay = OverlaySpec::new("stream", (360.0, 220.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .reveal_fps(30.0);
        /// ```
        reveal_fps(fps: f32) => runtime.reveal_fps = crate::app::RuntimeConfig::<T>::normalize_reveal_fps(fps);
        /// Window points scrolled per mouse-wheel line/notch for this overlay, overriding the app's
        /// [`App::wheel_line`](crate::App::wheel_line) (and the platform default). Positive finite
        /// values set an explicit distance; zero, negative, or non-finite values restore the
        /// platform default for this overlay even if the app sets a custom distance.
        wheel_line(points: f32) => wheel_line = Some(crate::app::normalize_wheel_line(points));
        /// Multiplier applied to precise trackpad/touchpad scroll deltas for this overlay,
        /// overriding [`App::trackpad_scroll_multiplier`](crate::App::trackpad_scroll_multiplier).
        /// Positive finite values are kept; zero, negative, or non-finite values restore `1.0`.
        trackpad_scroll_multiplier(multiplier: f32) => trackpad_scroll_multiplier = Some(crate::app::normalize_trackpad_scroll_multiplier(multiplier));
        /// Cap the swap chain's frame latency on desktop platforms — macOS, Windows, and desktop
        /// Unix/Linux (`1` = 2 drawables / swapchain buffers, `2` = 3; clamped to `1..=2`; steady
        /// default `2` across all refresh rates, with explicit `.frame_latency(1)` opt-in for
        /// auxiliary or rarely-presenting overlays). On Wayland layer-shell overlays with vsync
        /// enabled, explicit `.frame_latency(1)` pairs with `PresentMode::Fifo` instead of
        /// `Mailbox` so Vulkan drivers keep the minimum swapchain image count. Ignored on mobile
        /// and the web.
        ///
        /// On macOS (`CAMetalLayer`), `.frame_latency(1)` configures double-buffering
        /// (`maximumDrawableCount = 2`). Under sustained drawable contention during continuous
        /// animation or scrolling, Core Animation holds the front drawable across display scanout
        /// past the next vsync boundary, which can halve presentation rate (for example, 60 Hz on a
        /// 120 Hz ProMotion display or 30 Hz on 60 Hz). Keep `.frame_latency(2)` (the default, 3
        /// drawables) for smooth continuous animation or scrolling, and reserve `.frame_latency(1)`
        /// for static or rarely-animating overlays.
        /// Applied when the surface is created rather than changed live (changing
        /// `CAMetalLayer.maximumDrawableCount` while visible forces a synchronous reconfigure and
        /// can reallocate drawables or drop a frame).
        ///
        /// ```no_run
        /// use rune::{OverlayOptions, OverlaySpec, el};
        ///
        /// let _overlay = OverlaySpec::new("panel", (488.0, 873.0), |_: &(), _| el())
        ///     .options(OverlayOptions::default())
        ///     .frame_latency(1);
        /// ```
        frame_latency(latency: u32) => frame_latency = Some(latency.clamp(1, 2));
    }

    /// Size the overlay's height to its content: shorthand for
    /// `.sizing(ContentSizing::FitHeight)`.
    ///
    /// Each show and prewarm measures what changed while hidden (at the target monitor's scale
    /// and active [`RendererKind`](crate::RendererKind), clamped to [`Self::min_size`],
    /// [`Self::max_size`], and the target display's sizing bounds — on Windows,
    /// [`Display::work_area`](crate::Display::work_area) for edge placements and full display
    /// bounds for [`OverlayPlacement::Rect`], matching placement coordinates; full display
    /// bounds elsewhere) without committing, so the first frame
    /// presents at the content's height with no flash. While shown, a height change resizes
    /// and re-places the overlay before painting in the same frame (no spring; on Wayland
    /// layer-shell, holds the previous frame until the compositor confirms the new size).
    /// `OverlaySpec::size` and `OverlayHandle::resize` set only the width; `Tx::resize_window`
    /// stays ignored. Give the root no fixed or `fill` height.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, col, text};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (320.0, 0.0), |items: &Vec<String>, _| {
    ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
    /// })
    /// .options(OverlayOptions::default())
    /// .fit_content_height();
    /// ```
    pub fn fit_content_height(self) -> Self { self.sizing(crate::ContentSizing::FitHeight) }

    /// While hidden, the overlay holds no GPU surface, swapchain or renderer. Each show makes the
    /// surface, and each hide drops it. Away from macOS, the GPU device and renderer then wait
    /// five minutes for the next surface (a window's or overlay's) before they go, so an overlay
    /// shown often (a HUD on each dictation) keeps one device rather than making one per show
    /// On Windows and macOS the window comes and goes with the surface, and a
    /// prewarmed one makes nothing at startup, so a hidden overlay there has no window at all
    /// (NVIDIA's Instant Replay took a hidden display-sized window for a game on Windows, and
    /// macOS 27's Mission Control lost its Space thumbnails to hidden screen-sized panels). On X11
    /// a prewarmed one makes only its window at startup and keeps it. A show then waits for the
    /// surface (a few milliseconds), and with no device to take, for a new device and its
    /// pipelines too (over half a second on some Windows PCs). For overlays that show rarely and
    /// cover a display, such as a drawing layer or a picker: hidden, their swapchains hold tens
    /// of megabytes. A non-prewarmed overlay also releases its CPU glyph and icon masks, outline
    /// records, cached glyph runs and text quads with the GPU surface, placing what it draws
    /// again on the next show; a prewarmed overlay (`OverlayOptions::prewarm`) keeps its masks.
    /// By default a prewarmed overlay makes its surface at startup and keeps it, so it shows at
    /// once.
    pub fn release_gpu_when_hidden(mut self) -> Self { self.release_after = Some(std::time::Duration::ZERO); self }

    /// Registers a Wayland layer-shell outside-press catcher with its own compositor `namespace`
    /// and `on_press` callback, activated via [`OverlayHandle::set_outside`](crate::OverlayHandle::set_outside).
    ///
    /// `on_press` runs on the event thread when a press begins on the catcher outside its holes
    /// and edge bands and releases there cleanly (a single-finger tap reports
    /// `PointerButton::Primary`).
    /// Compiles on every platform; where [`OverlayCapabilities::outside`] is not `Supported`,
    /// `set_outside` does nothing.
    pub fn outside(mut self, namespace: impl Into<String>, on_press: fn(&mut T, crate::PointerButton, &mut crate::Tx)) -> Self {
        self.outside_namespace = Some(namespace.into());
        self.on_outside_press = Some(on_press);
        self
    }

    /// Like [`Self::outside`], passing an [`OutsidePress`](crate::OutsidePress) with the button,
    /// catcher-local logical release position, and display (`NativeDisplayId::Wayland(output)` on
    /// Wayland).
    pub fn outside_detail(mut self, namespace: impl Into<String>, on_press: fn(&mut T, crate::OutsidePress, &mut crate::Tx)) -> Self {
        self.outside_namespace = Some(namespace.into());
        self.on_outside_press_detail = Some(on_press);
        self
    }

    /// Per-edge CSS `[top, right, bottom, left]` logical insets (in points) used by
    /// [`PointerEdgePolicy::Clamp`] and [`PointerEdgePolicy::Flip`] for `AtPointer` and
    /// `FollowPointer`, so transparent shadow margins may extend past the display edge.
    /// Non-finite or negative values clamp to `0.0`. Update live with
    /// [`OverlayHandle::set_pointer_insets`](crate::OverlayHandle::set_pointer_insets).
    pub fn pointer_insets(mut self, insets: [f32; 4]) -> Self {
        self.pointer_insets = super::sanitize_pointer_insets(insets);
        self
    }

    /// Reports the overlay's resolved display-local [`ResolvedPlacement`](crate::ResolvedPlacement)
    /// before building the first visible frame and whenever `origin` or `size` changes (skipping
    /// plain same-size `FollowPointer` pointer moves). Delivered on Wayland layer-shell, web, and
    /// headless overlays; on Wayland `origin` is in the clear area unless `exclusive_zone`
    /// resolves to `-1`, while `pointer` is on the full output.
    pub fn on_placement(mut self, on_placement: fn(&mut T, crate::ResolvedPlacement, &mut crate::Tx)) -> Self {
        self.on_placement = Some(on_placement);
        self
    }

    /// Registers custom [`ShaderSpec`](crate::ShaderSpec)s for this overlay to compile on a
    /// background thread ahead of their first use, overriding any list inherited from
    /// [`App::prewarm_shaders`](crate::App::prewarm_shaders).
    ///
    /// Deduplicates by [`ShaderSpec::content_hash`](crate::ShaderSpec::content_hash). When paired
    /// with [`OverlayOptions::prewarm`](crate::OverlayOptions::prewarm), warming begins right
    /// after the hidden startup prewarm frame so the overlay's first visible frame hits the
    /// compiled pipeline immediately. Ignored on `wasm32`.
    pub fn prewarm_shaders(mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>) -> Self {
        crate::runtime::hooks::register_shader();
        self.prewarm_shaders = Some(rune_render_core::element_shader::dedup_prewarm_specs(specs));
        self
    }

    /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD; default
    /// `true`), like [`App::vsync`](crate::App::vsync). Clears any earlier
    /// [`Self::present_mode`] override. Ignored on iOS, Android, and the web.
    ///
    /// When `false` on desktop, selects `PresentMode::AutoNoVsync` (resolving `Immediate`, then
    /// `Mailbox`, then `Fifo` per surface capabilities; on macOS, disables
    /// `CAMetalLayer.displaySyncEnabled` while `CVDisplayLink` continues to pace submissions).
    /// Tearing is allowed with vsync disabled, so vsync stays `true` by default.
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("hud", (480.0, 120.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .vsync(false);
    /// ```
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = enabled;
        self.present_mode = None;
        self
    }

    /// Requests an explicit swap-chain presentation mode (`wgpu::PresentMode`) for this overlay,
    /// like [`App::present_mode`](crate::App::present_mode) (unset by default). Updates
    /// [`Self::vsync`] to stay consistent.
    pub fn present_mode(mut self, mode: rune_gpu::PresentMode) -> Self {
        self.present_mode = Some(mode);
        self.vsync = !matches!(
            mode,
            rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
        );
        self
    }

    /// Opts this overlay into retaining partial-damage backing above Apple Silicon's `8 MiB` cap
    /// (default `false`), like [`App::retain_large_damage`](crate::App::retain_large_damage).
    pub fn retain_large_damage(mut self, enabled: bool) -> Self {
        self.retain_large_damage = enabled;
        self
    }

    /// Sets the maximum bytes of offscreen GPU layer textures this overlay retains between frames
    /// for [`El::cache`](crate::El::cache), like
    /// [`App::layer_cache_budget`](crate::App::layer_cache_budget).
    pub fn layer_cache_budget(mut self, bytes: u64) -> Self {
        self.layer_cache_budget = Some(bytes);
        self
    }
}
