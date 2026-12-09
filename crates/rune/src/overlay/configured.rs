//! Constructor and builder methods for [`OverlaySpec`].

use crate::{Align, Cx, El, ScreenEdge};

use super::{OverlayCreated, OverlayOptions, OverlaySpec, WaylandSurface};

impl<T: 'static> OverlaySpec<T> {
    /// Creates an overlay with default placement (`ScreenEdge::Top`, centered, `0.0` margin/inset,
    /// non-interactive) and default runtime/platform options.
    pub fn new(name: &'static str, size: (f32, f32), view: fn(&T, &mut Cx<T>) -> El) -> Self {
        Self {
            name, size, edge: ScreenEdge::Top, margin: 0.0, align: Align::Center, inset: 0.0, interactive: false, view,
            options: OverlayOptions::default(), on_key: None, on_created: None, on_availability: None, poll: None, compositor: None,
            setup: None, runtime: crate::app::RuntimeConfig::default(), font_smoothing: None, wheel_glide: None,
            wheel_curve: None, wheel_line: None, trackpad_momentum: None, in_window_popup_menus: None, macos_level: None,
            macos_color_space: crate::MacColorSpace::Srgb, window_backdrop: crate::WindowBackdrop::None,
            frame_latency: None, wide_color: false, wide_color_blend: crate::WideColorBlend::Linear, vsync: true,
            keyboard_dispatch: crate::KeyboardDispatch::Batched, pointer_dispatch: crate::PointerDispatch::Batched,
            on_materials: None, animate_reveal: false, release_after: None,
            renderer: crate::RendererKind::Gpu, sizing: crate::ContentSizing::Fixed, min_size: None, max_size: None,
            outside_namespace: None, outside_all_outputs: false, outside_layer: None,
            outside_hole_frame: crate::OutsideHoleFrame::Catcher, on_outside_press: None,
            wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig::default(),
            wayland_surface: WaylandSurface::Layer,
            scenes: &[],
        }
    }

    /// Screen edge this overlay sits on when `options.placement` is `None` (default `ScreenEdge::Top`).
    pub fn edge(mut self, edge: ScreenEdge) -> Self { self.edge = edge; self }
    /// Distance from the screen edge, in points (default `0.0`).
    pub fn margin(mut self, margin: f32) -> Self { self.margin = margin; self }
    /// Alignment along the anchored edge (default `Align::Center`).
    pub fn align(mut self, align: Align) -> Self { self.align = align; self }
    /// Inset from the start or end of the anchored edge, in points (default `0.0`).
    pub fn inset(mut self, inset: f32) -> Self { self.inset = inset; self }
    /// Whether pointer clicks reach the view instead of passing through (default `false`).
    pub fn interactive(mut self, interactive: bool) -> Self { self.interactive = interactive; self }
    /// Sets display targeting, placement, stacking, capture exclusion, and native input policy,
    /// preserving any other builder settings already configured on this overlay.
    pub fn options(mut self, options: OverlayOptions) -> Self { self.options = options; self }

    pub fn on_focus(mut self, f: fn(&mut T, bool, &mut crate::Tx)) -> Self { self.runtime.on_focus = Some(f); self }
    /// Maps pointer, wheel, and touch coordinates from logical window points to logical view
    /// points before hit testing, returning `None` when off-plane or occluded, like
    /// [`App::map_pointer`](crate::App::map_pointer).
    pub fn map_pointer(
        mut self,
        f: impl Fn(&T, (f32, f32)) -> Option<(f32, f32)> + 'static,
    ) -> Self {
        self.runtime.map_pointer = Some(std::rc::Rc::new(f));
        self
    }
    /// Selects the Wayland surface role for this overlay (defaults to [`WaylandSurface::Layer`]).
    ///
    /// [`WaylandSurface::SessionLock`] binds an `ext_session_lock_surface_v1` to the app's active
    /// [`AppHandle::lock_session`](crate::AppHandle::lock_session) lock on the targeted output and
    /// fails cleanly without falling back to XWayland, a toplevel, or a regular window off Wayland.
    pub fn wayland(mut self, surface: WaylandSurface) -> Self {
        self.wayland_surface = surface;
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
    pub fn on_field_menu(mut self, f: fn(&mut T, crate::FieldMenuRequest, &mut crate::Tx)) -> Self {
        self.runtime.on_field_menu = Some(f);
        self
    }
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
    pub fn on_popup_menu(mut self, f: fn(&mut T, crate::PopupMenuRequest, &mut crate::Tx)) -> Self {
        self.runtime.on_popup_menu = Some(f);
        self
    }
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
    pub fn in_window_popup_menus(mut self, enabled: bool) -> Self {
        self.in_window_popup_menus = Some(enabled);
        self
    }
    /// Composite this overlay's translucent fills, blurs, shadows, images, video and text in
    /// sRGB (gamma) space instead of linear light, matching CSS and Core Animation (on by
    /// default). With a `Compositor`, `Frame::srgb_blend` says which encoding its passes must
    /// match.
    pub fn srgb_blend(mut self, enabled: bool) -> Self { self.runtime.srgb_blend = enabled; self }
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
    pub fn max_native_materials(mut self, max: usize) -> Self {
        self.runtime.max_native_materials = crate::system_material::clamp_max_native_materials(max);
        self
    }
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
    pub fn reveal_fps(mut self, fps: f32) -> Self {
        self.runtime.reveal_fps = crate::app::RuntimeConfig::<T>::normalize_reveal_fps(fps);
        self
    }
    /// How this overlay rasterises and places glyphs (see [`crate::FontSmoothing`]).
    /// Defaults to the app's `App::font_smoothing`; `Tx::set_font_smoothing` switches it
    /// while running.
    pub fn font_smoothing(mut self, mode: crate::FontSmoothing) -> Self { self.font_smoothing = Some(mode); self }
    /// Whether whole mouse-wheel notches ease smoothly rather than jumping immediately for this
    /// overlay. Defaults to the app's [`App::wheel_glide`](crate::App::wheel_glide).
    pub fn wheel_glide(mut self, on: bool) -> Self { self.wheel_glide = Some(on); self }
    /// Whether phased trackpad scroll gestures synthesize elastic edge rubber-band and release
    /// momentum coasting for this overlay. Defaults to the app's
    /// [`App::trackpad_momentum`](crate::App::trackpad_momentum) (which defaults to enabled on
    /// native Linux/BSD and disabled elsewhere).
    pub fn trackpad_momentum(mut self, on: bool) -> Self { self.trackpad_momentum = Some(on); self }
    /// Easing curve used for whole mouse-wheel notches in this overlay when wheel glide is
    /// enabled. Defaults to the app's [`App::wheel_curve`](crate::App::wheel_curve).
    pub fn wheel_curve(mut self, curve: crate::WheelCurve) -> Self { self.wheel_curve = Some(curve); self }
    /// Window points scrolled per mouse-wheel line/notch for this overlay, overriding the app's
    /// [`App::wheel_line`](crate::App::wheel_line) (and the platform default). Positive finite
    /// values set an explicit distance; zero, negative, or non-finite values restore the
    /// platform default for this overlay even if the app sets a custom distance.
    pub fn wheel_line(mut self, points: f32) -> Self {
        self.wheel_line = Some(crate::app::normalize_wheel_line(points));
        self
    }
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
    pub fn poll(mut self, f: fn(&mut T, f64, &mut crate::Tx) -> bool) -> Self { self.poll = Some(f); self }
    /// Draw every rendered overlay frame, including hidden prewarm frames, through this
    /// compositor. `Frame::draw_ui` keeps the overlay's transparent clear. Runtime-only
    /// hidden timer updates do not render or call the compositor.
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<T>) -> Self {
        self.compositor = Some(Box::new(compositor));
        self
    }
    pub fn on_key(mut self, f: fn(&mut T, &crate::KeyEvent, &mut crate::Tx) -> bool) -> Self { self.on_key = Some(f); self }
    /// Like `App::modifier_keys`: send modifier keys pressed and released on their own
    /// (`Key::Modifier`) to `on_key` and the focused input. Off by default.
    pub fn modifier_keys(mut self) -> Self { self.runtime.modifier_keys = true; self }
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
    pub fn media_keys(mut self) -> Self { self.runtime.media_keys = true; self }
    /// Like [`App::keymap`](crate::App::keymap): install a declarative [`Keymap`](crate::Keymap) for this overlay.
    pub fn keymap(mut self, keymap: crate::Keymap) -> Self { self.runtime.keymap = Some(keymap); self }
    /// Like `AppSpec::setup`: called once at startup (and re-run on live edits under `rune/hot`) with a waker other threads use when new data arrives
    /// (an `ImageCache` decode, a channel). It runs on the event thread when the event loop
    /// starts, before the overlay's first frame and before updates queued through its handle.
    /// Waking a shown overlay draws a frame, which polls; a hidden one runs a frame without
    /// drawing. Headless runs invoke it once before the overlay's first frame.
    pub fn setup(mut self, f: fn(&mut T, crate::Waker)) -> Self { self.setup = Some(f); self }
    /// Called on the event thread after native creation, before the first show, and again for
    /// each window made later (Windows and macOS make a new one for each show with
    /// `release_gpu_when_hidden`), so a window number in a capture filter stays current.
    /// Use `prewarm: true` to create at startup rather than waiting for `show()`.
    pub fn on_created(mut self, f: impl FnMut(OverlayCreated) + 'static) -> Self { self.on_created = Some(Box::new(f)); self }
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
    pub fn on_availability(mut self, f: fn(&mut T, crate::Availability, &mut crate::Tx)) -> Self {
        self.on_availability = Some(f);
        self
    }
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
    pub fn on_materials(mut self, f: impl FnMut(crate::MaterialFrame<'_>) + 'static) -> Self {
        self.on_materials = Some(Box::new(f));
        self
    }
    /// Showing doesn't settle motion: what the state started while hidden plays from the
    /// first visible frame, such as a notification stack's first card entering. By default
    /// an unretained overlay shows settled, at its target.
    pub fn animate_reveal(mut self) -> Self { self.animate_reveal = true; self }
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
    pub fn sizing(mut self, sizing: crate::ContentSizing) -> Self { self.sizing = sizing; self }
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
    pub fn min_size(mut self, size: (f32, f32)) -> Self { self.min_size = Some(size); self }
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
    pub fn max_size(mut self, size: (f32, f32)) -> Self { self.max_size = Some(size); self }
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
    /// `release_gpu_when_hidden`, once the overlay has stayed hidden for `after`: shows in
    /// a burst (a HUD across a few dictations) keep their surface and show at once, and an app
    /// at rest gives the device back. A non-prewarmed overlay keeps its CPU glyph and icon masks
    /// until `after` elapses, then releases them with the GPU surface and places what it draws
    /// again on the next show; a prewarmed overlay (`OverlayOptions::prewarm`) keeps its masks
    /// and still makes its surface only to show. macOS ignores it: a prewarmed panel retains its
    /// pixels at alpha zero.
    pub fn release_gpu_after(mut self, after: std::time::Duration) -> Self { self.release_after = Some(after); self }
    /// The macOS window level (`NSWindow.Level`, e.g. 3 for `.floating`), in place of
    /// `OverlayOptions::level`; `OverlayHandle::set_macos_level` changes it later. At any
    /// level a macOS overlay goes exactly where it's placed, over the menu bar too.
    pub fn macos_level(mut self, level: isize) -> Self { self.macos_level = Some(level); self }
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
    pub fn macos_color_space(mut self, color_space: crate::MacColorSpace) -> Self {
        self.macos_color_space = color_space;
        self
    }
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
    /// By Microsoft design, Windows 11 draws Mica, Mica Alt, and Desktop Acrylic only while the
    /// window is the foreground window and shows its own flat solid fallback otherwise. A
    /// non-activating overlay ([`KeyPolicy::None`]) never takes focus and therefore never shows
    /// the live material—even while `cx.window_backdrop().is_active()` is `true`. Pair with
    /// [`Self::on_focus`] (on a key-taking overlay) to tell "active and focused" from "active".
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, WindowBackdrop, el};
    ///
    /// let _overlay = OverlaySpec::new("hud", (280.0, 96.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .window_backdrop(WindowBackdrop::Acrylic);
    /// ```
    pub fn window_backdrop(mut self, backdrop: crate::WindowBackdrop) -> Self {
        self.window_backdrop = backdrop;
        self
    }
    /// Cap the swap chain's frame latency on macOS (`1` = 2 drawables, `2` = 3 drawables; clamped
    /// to `1..=2`; default `1` at `<= 65 Hz`, `2` above/unknown). Ignored on Windows, Linux, web.
    ///
    /// With two drawables a frame that runs late waits instead of overlapping the next; at
    /// 120 Hz that can show as a dropped frame during fast animation, whereas for a rarely
    /// animating overlay it is the right trade. Applied when the surface is created rather than
    /// changed live (changing `CAMetalLayer.maximumDrawableCount` while visible forces a
    /// synchronous reconfigure and can reallocate drawables or drop a frame).
    ///
    /// ```no_run
    /// use rune::{OverlayOptions, OverlaySpec, el};
    ///
    /// let _overlay = OverlaySpec::new("panel", (488.0, 873.0), |_: &(), _| el())
    ///     .options(OverlayOptions::default())
    ///     .frame_latency(1);
    /// ```
    pub fn frame_latency(mut self, latency: u32) -> Self {
        self.frame_latency = Some(latency.clamp(1, 2));
        self
    }
    /// Opt into wide-color extended-range sRGB output (`Rgba16Float` with
    /// `EXTENDED_SRGB_LINEAR` by default, or `EXTENDED_SRGB` with [`Self::wide_color_blend`]),
    /// like [`App::wide_color`](crate::App::wide_color). Off by default (standard 8-bit sRGB).
    pub fn wide_color(mut self, enabled: bool) -> Self {
        self.wide_color = enabled;
        self
    }
    /// Blending transfer space when [`Self::wide_color`] is enabled, like
    /// [`App::wide_color_blend`](crate::App::wide_color_blend). Defaults to
    /// [`WideColorBlend::Linear`](crate::WideColorBlend::Linear).
    pub fn wide_color_blend(mut self, blend: crate::WideColorBlend) -> Self {
        self.wide_color_blend = blend;
        self
    }
    /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD; default
    /// `true`), like [`App::vsync`](crate::App::vsync). Ignored on iOS, Android, and the web.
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
        self
    }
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
    pub fn keyboard_dispatch(mut self, mode: crate::KeyboardDispatch) -> Self {
        self.keyboard_dispatch = mode;
        self
    }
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
    pub fn pointer_dispatch(mut self, mode: crate::PointerDispatch) -> Self {
        self.pointer_dispatch = mode;
        self
    }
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
    pub fn renderer(mut self, kind: crate::RendererKind) -> Self {
        self.renderer = kind;
        self
    }
    /// Registers a Wayland layer-shell outside-press catcher with its own compositor `namespace`
    /// and `on_press` callback, activated via [`OverlayHandle::set_outside`](crate::OverlayHandle::set_outside).
    ///
    /// `on_press` runs on the event thread when a press begins on the catcher outside its holes
    /// and edge bands and releases there cleanly (a single-finger tap reports
    /// `PointerButton::Primary`).
    /// Compiles on every platform; where [`OverlayCapabilities::outside`] is not `Supported`,
    /// `set_outside` does nothing.
    pub fn outside(
        mut self,
        namespace: impl Into<String>,
        on_press: fn(&mut T, crate::PointerButton, &mut crate::Tx),
    ) -> Self {
        self.outside_namespace = Some(namespace.into());
        self.on_outside_press = Some(on_press);
        self
    }
    /// Covers every connected Wayland `wl_output` with its own outside-press catcher surface
    /// instead of only the overlay's own output (default `false`).
    ///
    /// Requires [`Self::outside`]. Each output's catcher uses the same resolved exclusive zone
    /// (`0` or `-1`) so panels and docks on every output keep their own clear area.
    /// [`OutsideArea::holes`](crate::OutsideArea::holes) apply only to the overlay's own output;
    /// [`OutsideArea::bands`](crate::OutsideArea::bands) apply to every output. Hot-plugged
    /// outputs receive a catcher while the area is active, and removed outputs are torn down.
    /// Ignored on other platforms.
    pub fn outside_all_outputs(mut self, all: bool) -> Self {
        self.outside_all_outputs = all;
        self
    }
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
    pub fn outside_layer(mut self, layer: crate::WaylandLayer) -> Self {
        self.outside_layer = Some(layer);
        self
    }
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
    pub fn outside_hole_frame(mut self, frame: crate::OutsideHoleFrame) -> Self {
        self.outside_hole_frame = frame;
        self
    }
    /// Named review states, as [`AppSpec::scenes`](crate::tooling::AppSpec::scenes):
    /// `--window <overlay key> --scene NAME` shows the overlay with this state applied before its
    /// first frame.
    pub fn scenes(mut self, scenes: &'static [(&'static str, fn(&mut T))]) -> Self {
        self.scenes = scenes;
        self
    }
}
