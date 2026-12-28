//! View environment (`Env`), background wake handle (`Waker`) and view context (`Cx`).
use std::marker::PhantomData;
use super::*;

mod a11y_visual;
mod clock;
#[doc(hidden)] pub mod display_features;
pub mod edr_headroom;
#[doc(hidden)] pub mod input_source; #[doc(hidden)] pub mod keyboard_inset;
mod keymap;
mod locale;
mod native_view;
#[doc(hidden)] pub mod network_status;
pub mod provided;
#[doc(hidden)] pub mod shader_status;
pub mod shortcuts_inhibit;
#[doc(hidden)] pub mod viewport;
#[doc(hidden)] pub mod window;
pub use display_features::{DISPLAY_FEATURES_ENV, DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState}; pub use edr_headroom::EdrHeadroom; pub use keyboard_inset::{KeyboardCurve, KeyboardShift}; pub use provided::{Provided, provided};
#[doc(hidden)] pub use {provided::{ScopeNode, capture_provided, with_provided}, shader_status::{ShaderStatusCell, note_shader_read}, viewport::ViewportMetrics, window::WindowSizeRead};

#[derive(Clone, Copy, Debug)]
pub struct Env {
    pub system_dark: bool,
    pub scale: f32,
}
impl Env {
    pub const fn new(system_dark: bool, scale: f32) -> Self { Self { system_dark, scale } }
}
impl Default for Env {
    fn default() -> Self { Self::new(true, 1.0) }
}

/// What a view declares for the elements that don't style themselves (`Cx::foreground`,
/// `Cx::focus_ring`, `Cx::help_look`, `Cx::press_cursor`, `Cx::disabled_cursor`, `Cx::web_focus`,
/// `Cx::press_on_return`, `Cx::press_on_space_release`, `Cx::tab_into_view`, `Cx::focus_into_popovers`, `Cx::option_tab`,
/// `Cx::no_focus_rescue`, `Cx::keyboard_focus_only`, `Cx::force_focus_rings`, `Cx::mark_texts`).
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ViewDefaults {
    pub foreground: Option<Color>,
    #[doc(hidden)] pub focus_ring: Option<crate::el::Outline>,
    pub help: Option<super::HelpLook>,
    #[doc(hidden)] pub press_cursor: Option<crate::el::Cursor>,
    pub disabled_cursor: Option<crate::el::Cursor>,
    #[doc(hidden)] pub web_focus: bool,
    pub press_on_return: bool,
    #[doc(hidden)] pub press_on_space_release: bool,
    pub tab_into_view: bool,
    #[doc(hidden)] pub focus_into_popovers: bool,
    pub option_tab: bool,
    #[doc(hidden)] pub no_focus_rescue: bool,
    pub keyboard_focus_only: bool, pub controls_preserve_focus_on_press: bool, pub labelled_buttons_keep_text: bool, pub keyboard_shift: KeyboardShift,
    #[doc(hidden)] pub force_focus_rings: bool,
    pub marks: Rc<[super::TextMark]>, #[doc(hidden)] pub default_transition: Option<rune_motion::Transition>,
}

pub use rune_core::Waker;

rune_core::tls::thread_local! {
    #[doc(hidden)] pub static COMMITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many commits (runs of a view that go on to the screen) have started on this thread,
/// across all its windows; 0 before the first. A cache of what views draw can keep whatever
/// the last commit or two used and evict the rest.
pub fn commit_generation() -> u64 { COMMITS.get() }

/// Bitmask recorded by `CxCore::app_drag_read`: bit 0 = drag active state, bit 1 = pointer.
#[doc(hidden)] pub const APP_DRAG_READ_STATE: u8 = 1;
pub const APP_DRAG_READ_POINTER: u8 = 2;

/// Primary pointer capability and hover mode (`Cx::hover_none`, `Cx::touch_controls`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PrimaryPointer {
    /// Fine/hover-capable primary pointer (mouse, trackpad, pen/stylus).
    #[default]
    Hover,
    /// Primary pointer cannot hover, but is not coarse touch (web `(hover: none)` without `(pointer: coarse)`).
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    NoHover,
    /// Coarse touch primary pointer that cannot hover (`Cx::touch_controls` and `Cx::hover_none`).
    Touch,
}

impl PrimaryPointer {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn hover_none(self) -> bool { !matches!(self, Self::Hover) }

    #[inline]
    #[doc(hidden)] pub const fn touch_controls(self) -> bool { matches!(self, Self::Touch) }
}

/// Type-erased view context owned inside [`Cx<S>`] and constructed by non-generic
/// [`Measurement`](super::commit::Measurement).
#[derive(Clone)]
#[doc(hidden)] pub struct CxCore {
    pub env: Env,
    #[doc(hidden)] pub window_key: Option<Rc<str>>,
    pub current_url: Option<Rc<str>>,
    #[doc(hidden)] pub current_url_gen: Rc<std::cell::Cell<u64>>,
    #[doc(hidden)] pub a11y_active: bool,
    pub a11y_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub system_screen_reader: Rc<std::cell::Cell<bool>>, #[doc(hidden)] pub system_screen_reader_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub titlebar_inset: f32,
    pub chrome: crate::ChromeInsets,
    #[doc(hidden)] pub maximized: bool,
    pub full_screen: bool,
    #[doc(hidden)] pub has_native_menubar: bool,
    pub app_menu_title: Option<Rc<str>>,
    #[doc(hidden)] pub keep_awake: bool,
    pub system_chrome: Rc<std::cell::Cell<crate::SystemChrome>>,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    pub window_backdrop_supported: u8,
    #[doc(hidden)] pub native_view_under_supported: bool,
    #[doc(hidden)] pub renderer_kind: crate::RendererKind,
    pub render_tier: Option<crate::RenderTier>,
    #[doc(hidden)] pub gpu_adapter_info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    /// `Cx::caption_color`, read once the view returns.
    #[doc(hidden)] pub caption_color: Option<Color>,
    /// `Cx::foreground` and `Cx::focus_ring`, read once the view returns.
    #[doc(hidden)] pub defaults: ViewDefaults,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, read once the view returns.
    #[doc(hidden)] pub titlebar: crate::titlebar::TitlebarSet,
    pub system_accent: crate::SystemAccent,
    #[doc(hidden)] pub system_contrast: Option<crate::SystemContrast>,
    pub system_increased_contrast: bool,
    #[doc(hidden)] pub system_text_scale: f32,
    pub large_content_viewer_enabled: bool,
    #[doc(hidden)] pub system_reduced_transparency: bool,
    pub system_bold_text: bool,
    #[doc(hidden)] pub system_button_shapes: bool,
    pub system_differentiate_without_color: bool,
    #[doc(hidden)] pub system_invert_colors: bool,
    pub system_scroll_bars: crate::platform::scroll_bars::SystemScrollBars,
    #[doc(hidden)] pub system_languages: Option<Rc<[String]>>,
    pub system_hour_cycle: Option<crate::HourCycle>,
    #[doc(hidden)] pub system_reduced_motion: bool,
    #[doc(hidden)] pub natural_scrolling: Option<bool>,
    pub double_click_interval: f64,
    #[doc(hidden)] pub pointer_locked: bool,
    pub window_focused: bool, pub window_focused_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub pointer_mode: crate::PointerMode,
    pub reduced_motion: bool,
    #[doc(hidden)] pub time_scale: f32,
    /// [`Cx::zoom`], read once the view returns.
    #[doc(hidden)] pub zoom: f32,
    pub window_size: (f32, f32),
    #[doc(hidden)] pub viewport_metrics: viewport::ViewportMetrics,
    pub window_size_read: std::cell::Cell<WindowSizeRead>,
    #[doc(hidden)] pub caret: Option<(String, [f32; 4])>,
    pub caret_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub wm_state: crate::WindowManagerState,
    pub wm_state_read: std::cell::Cell<bool>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub primary_pointer: PrimaryPointer,
    pub primary_pointer_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub app_drag_pointer: Option<[f32; 2]>,
    pub app_drag_read: std::cell::Cell<u8>,
    #[doc(hidden)] pub safe_area: [f32; 4],
    pub keyboard_inset: f32,
    #[doc(hidden)] pub keyboard_inset_target: f32,
    pub keyboard_inset_read: Rc<std::cell::Cell<bool>>,
    #[doc(hidden)] pub popup_fallback_open: Rc<std::cell::Cell<bool>>,
    pub keymap: Rc<input::keymap::KeymapCxCell>,
    #[doc(hidden)] pub edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    pub edr_headroom_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub shader_statuses: shader_status::ShaderStatusCell,
    pub shader_status_reads: std::cell::RefCell<Vec<u64>>,
    #[doc(hidden)] pub network_status: Rc<std::cell::Cell<crate::NetworkStatus>>, #[doc(hidden)] pub network_status_read: std::cell::Cell<bool>, #[doc(hidden)] pub input_source: Rc<crate::InputSource>, #[doc(hidden)] pub input_source_gen: Rc<std::cell::Cell<u64>>, #[doc(hidden)] pub input_source_read: std::cell::Cell<bool>,
    pub clock_generation: Rc<std::cell::Cell<u64>>, pub clock_generation_read: std::cell::Cell<bool>,
    #[doc(hidden)] pub shortcuts_inhibit_status: Rc<std::cell::Cell<crate::ShortcutsInhibitStatus>>, #[doc(hidden)] pub shortcuts_inhibit_status_read: std::cell::Cell<bool>, #[doc(hidden)] pub blur_allowed: Rc<std::cell::Cell<bool>>, #[doc(hidden)] pub blur_allowed_read: std::cell::Cell<bool>,
    pub wall_now_ns: Rc<std::cell::Cell<i128>>,
    #[doc(hidden)] pub wall_wake: std::cell::Cell<Option<i128>>,
    pub display_features: Option<Rc<[display_features::DisplayFeature]>>,
    #[doc(hidden)] pub layout: layout_read::LayoutRects,
    pub layout_reads: std::cell::RefCell<layout_read::LayoutReads>,
    #[doc(hidden)] pub provided: Option<Rc<provided::ScopeNode>>,
}

/// The host's safe-area insets in points, top/right/bottom/left: the browser's on the web,
/// zero on native.
#[doc(hidden)] pub fn safe_area_insets() -> [f32; 4] {
    #[cfg(target_arch = "wasm32")]
    { crate::platform::web::safe_area() }
    #[cfg(not(target_arch = "wasm32"))]
    { [0.0; 4] }
}

macro_rules! cx_core_methods {
    (@get $( $fn:ident -> $ty:ty => $($field:ident).+; )*) => {
        $( #[doc(hidden)] pub fn $fn(&self) -> $ty { self.$($field).+ } )*
    };
    (@opt $( $fn:ident ($ty:ty) => $($field:ident).+; )*) => {
        $( #[doc(hidden)] pub fn $fn(&mut self, value: $ty) { self.$($field).+ = Some(value); } )*
    };
    (@flag $( $flag:ident ),* $(,)?) => {
        $( #[doc(hidden)] pub fn $flag(&mut self) { self.defaults.$flag = true; } )*
    };
    (@wm $( $fn:ident -> $ty:ty => $field:ident; )*) => {
        $(
            #[doc(hidden)] pub fn $fn(&self) -> $ty {
                self.wm_state_read.set(true);
                self.wm_state.$field
            }
        )*
    };
    (@pointer $( $fn:ident ),* $(,)?) => {
        $(
            #[doc(hidden)] pub fn $fn(&self) -> bool {
                #[cfg(target_arch = "wasm32")]
                { crate::platform::web::$fn() }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.primary_pointer_read.set(true);
                    self.primary_pointer.$fn()
                }
            }
        )*
    };
}

macro_rules! cx_core_forwarders {
    (@ref $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*) -> $ret:ty; )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&self $(, $a: $ty)*) -> $ret { self.core.$fn($($a),*) }
        )*
    };
    (@mut $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*); )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&mut self $(, $a: $ty)*) { self.core.$fn($($a),*); }
        )*
    };
}

impl CxCore {
    #[doc(hidden)] pub fn absorb(&mut self, other: CxCore) {
        self.reduced_motion = other.reduced_motion;
        self.time_scale = other.time_scale;
        self.zoom = other.zoom;
        self.defaults = other.defaults;
        self.note_window_read(other.window_size_read.get());
        for (dst, src) in [
            (&self.a11y_read, &other.a11y_read), (&self.system_screen_reader_read, &other.system_screen_reader_read),
            (&self.caret_read, &other.caret_read),
            (&self.wm_state_read, &other.wm_state_read), (&self.window_focused_read, &other.window_focused_read),
            (&self.primary_pointer_read, &other.primary_pointer_read),
            (&self.edr_headroom_read, &other.edr_headroom_read),
            (&self.network_status_read, &other.network_status_read), (&self.input_source_read, &other.input_source_read), (&self.clock_generation_read, &other.clock_generation_read), (&self.shortcuts_inhibit_status_read, &other.shortcuts_inhibit_status_read), (&self.blur_allowed_read, &other.blur_allowed_read), (&*self.keyboard_inset_read, &*other.keyboard_inset_read),
        ] {
            dst.set(dst.get() || src.get());
        }
        self.app_drag_read.set(self.app_drag_read.get() | other.app_drag_read.get());
        let mut shader_reads = self.shader_status_reads.borrow_mut();
        for hash in other.shader_status_reads.into_inner() {
            shader_status::note_shader_read(&mut shader_reads, hash);
        }
        if let Some(other_wake) = other.wall_wake.get() {
            let merged = match self.wall_wake.get() {
                Some(cur) => cur.min(other_wake),
                None => other_wake,
            };
            self.wall_wake.set(Some(merged));
        }
        let mut reads = self.layout_reads.borrow_mut();
        for read in other.layout_reads.into_inner() {
            layout_read::note_read_at(&mut reads, &read.key, read.same, read.at);
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn set_env(&mut self, env: Env) { self.env = env; }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn set_window_size(&mut self, size: (f32, f32)) {
        self.window_size = size;
        self.viewport_metrics = viewport::ViewportMetrics::from_window_size(size);
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn clear_chrome(&mut self) {
        self.window_key = None;
        self.wm_state = crate::WindowManagerState::default();
        self.titlebar_inset = 0.0;
        self.chrome = crate::ChromeInsets::default();
        self.maximized = false;
        self.full_screen = false;
        self.has_native_menubar = false;
        self.app_menu_title = None;
        self.window_backdrop = crate::WindowBackdrop::None;
        self.window_backdrop_supported = 0;
        self.native_view_under_supported = false;
        self.renderer_kind = crate::RendererKind::Gpu;
        self.render_tier = None;
        self.gpu_adapter_info = None;
    }

    cx_core_methods! { @get
        env -> Env => env;
        system_dark -> bool => env.system_dark;
        titlebar_inset -> f32 => titlebar_inset;
        chrome_insets -> crate::ChromeInsets => chrome;
        full_screen_top_inset -> f32 => chrome.top;
        is_maximized -> bool => maximized;
        is_full_screen -> bool => full_screen;
        has_native_menubar -> bool => has_native_menubar;
        keep_awake -> bool => keep_awake;
        window_backdrop -> crate::WindowBackdrop => window_backdrop;
        native_view_under_supported -> bool => native_view_under_supported;
        renderer_kind -> crate::RendererKind => renderer_kind;
        render_tier -> Option<crate::RenderTier> => render_tier;
        safe_area -> [f32; 4] => safe_area;
        system_contrast -> Option<crate::SystemContrast> => system_contrast;
        system_increased_contrast -> bool => system_increased_contrast;
        system_reduced_transparency -> bool => system_reduced_transparency;
        system_reduced_motion -> bool => system_reduced_motion;
        natural_scrolling -> Option<bool> => natural_scrolling;
        system_text_scale -> f32 => system_text_scale;
        large_content_viewer_enabled -> bool => large_content_viewer_enabled;
        pointer_locked -> bool => pointer_locked;
        pointer_mode -> crate::PointerMode => pointer_mode;
        scroll_bars -> crate::ScrollBars => system_scroll_bars.bars;
        is_reduced_motion -> bool => reduced_motion;
    }
    cx_core_methods! { @opt
        caption_color(Color) => caption_color;
        foreground(Color) => defaults.foreground;
        help_look(crate::HelpLook) => defaults.help;
        press_cursor(crate::el::Cursor) => defaults.press_cursor;
        disabled_cursor(crate::el::Cursor) => defaults.disabled_cursor;
        set_titlebar(crate::Titlebar) => titlebar.titlebar;
    }
    cx_core_methods! { @flag
        force_focus_rings, web_focus, press_on_return, press_on_space_release, tab_into_view,
        focus_into_popovers, option_tab, no_focus_rescue, keyboard_focus_only,
    }
    cx_core_methods! { @wm
        decoration_mode -> crate::DecorationMode => decoration_mode;
        tiled_edges -> Option<crate::TiledEdges> => tiled_edges;
        window_actions -> crate::WindowActions => actions;
    }
    cx_core_methods! { @pointer hover_none, touch_controls }

    #[doc(hidden)] pub fn window_key(&self) -> Option<&str> { self.window_key.as_deref() }
    #[doc(hidden)] pub fn app_menu_title(&self) -> Option<&str> { self.app_menu_title.as_deref() }
    pub fn window_backdrop_supported(&self, backdrop: crate::WindowBackdrop) -> bool { backdrop.is_supported_in(self.window_backdrop_supported) }
    #[doc(hidden)] pub fn focus_ring(&mut self, width: f32, offset: f32, color: Color) { self.defaults.focus_ring = Some(crate::el::Outline { width, offset, color }); }
    pub fn titlebar_height(&mut self, points: f32) { self.titlebar.height = Some(points.max(1.0)); }
    #[doc(hidden)] pub fn accent(&self) -> Color { self.system_accent.accent(self.env.system_dark) }
    pub fn focus_color(&self) -> Color { self.system_accent.focus(self.env.system_dark) }
    #[doc(hidden)] pub fn selection_color(&self) -> Color { self.system_accent.selection(self.env.system_dark) }
    pub fn display_features(&self) -> &[display_features::DisplayFeature] {
        self.display_features.as_deref().unwrap_or_else(|| display_features::default_display_features())
    }
    #[doc(hidden)] pub fn overlay_scroll_bars(&self) -> bool { self.system_scroll_bars.is_overlay() }
    pub fn double_click_interval(&self) -> f64 {
        crate::platform::preferences::sanitize_double_click_interval(self.double_click_interval)
    }
    #[doc(hidden)] pub fn reduced_motion(&mut self, on: bool) { self.reduced_motion = on; }
    pub fn time_scale(&mut self, scale: f32) { self.time_scale = if scale.is_nan() { 1.0 } else { scale.clamp(0.0, 8.0) }; }
    #[doc(hidden)] pub fn zoom(&mut self, k: f32) { self.zoom = if k.is_finite() { k.clamp(0.1, 10.0) } else { 1.0 }; }
    pub fn window_focused(&self) -> bool {
        self.window_focused_read.set(true);
        crate::memo::read_window_focused(self.window_focused);
        self.window_focused
    }
    #[doc(hidden)] pub fn caret(&self, key: &str) -> Option<[f32; 4]> {
        self.caret_read.set(true);
        let rect = caret_of(&self.caret, key);
        crate::memo::read_caret(key, rect);
        rect
    }
    #[inline(never)]
    #[doc(hidden)] pub fn a11y_active(&self) -> bool {
        self.a11y_read.set(true); crate::memo::read_a11y_active(self.a11y_active);
        self.a11y_active
    }
    #[inline(never)]
    #[doc(hidden)] pub fn is_app_dragging(&self) -> bool {
        self.app_drag_read.set(self.app_drag_read.get() | APP_DRAG_READ_STATE);
        crate::app_drag::is_globally_active()
    }
    #[inline(never)]
    #[doc(hidden)] pub fn active_app_drag(&self) -> Option<crate::ActiveAppDragInfo> {
        self.app_drag_read.set(self.app_drag_read.get() | APP_DRAG_READ_STATE | APP_DRAG_READ_POINTER);
        crate::app_drag::active_info_at(self.app_drag_pointer)
    }
}

/// Passed to view functions: the environment, plus runtime settings a view may declare.
pub struct Cx<S> {
    #[doc(hidden)] pub core: CxCore,
    #[doc(hidden)] pub _s: PhantomData<fn(&S)>,
}

impl<S> Cx<S> {
    #[inline(always)]
    #[doc(hidden)] pub fn from_core(core: CxCore) -> Self { Self { core, _s: PhantomData } }

    /// A copy of this context for a sub-view over another state type, or a scratch run of
    /// the same view: environment, settings and the reads made so far. Pass it back with
    /// [`Self::absorb`] to keep what the sub-view did, or drop it to discard that, as a host
    /// does for a sub-view (a plugin's panel) that panicked partway.
    #[inline(always)]
    pub fn retype<T>(&self) -> Cx<T> { Cx { core: self.core.clone(), _s: PhantomData } }

    /// Takes back a [`Self::retype`]d context a nested view ran with: its overrides, and the
    /// caret and layout reads it added. The window's chrome stays the outer view's: a staged
    /// story's `caption_color` or titlebar isn't the window's.
    #[inline(always)]
    pub fn absorb<T>(&mut self, other: Cx<T>) { self.core.absorb(other.core); }

    /// Whether accessibility is active (native adapter attached, or always `true` on `wasm32`,
    /// matching [`Tx::assistive_technology`](crate::Tx::assistive_technology)). Gate proxies on
    /// this (tracked in `memo`, rebuilds on change); use [`Self::system_screen_reader`] for screen readers.
    #[inline(always)]
    pub fn a11y_active(&self) -> bool { self.core.a11y_active() }

    cx_core_forwarders! { @mut
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn set_env(env: Env);
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn set_window_size(size: (f32, f32));
        /// A nested view on a stage, which no window controls cover.
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn clear_chrome();
        /// The theme's text colour, as CSS `color` on the page: text, icons and text fields that
        /// aren't given a colour (`El::color`, `El::placeholder`, `El::caret`) draw in it, the
        /// placeholder at 40% and the selection at 20%, so a field left uncoloured stays readable in
        /// a light theme. Without it they draw white. Set it on every run of the view; a `memo`
        /// whose text takes it rebuilds when it changes.
        pub fn foreground(color: Color);
        /// The keyboard focus ring a focusable element draws when it doesn't set its own
        /// ([`El::focus_ring`](crate::El::focus_ring)), in place of AppKit's: `width` points wide,
        /// `offset` points outside its border box, following its corner radii, e.g. `2.0, 2.5` for
        /// CSS `outline: 2px solid; outline-offset: 2.5px`. It shows only for keyboard focus, as
        /// `:focus-visible` does. Set it on every run of the view.
        pub fn focus_ring(width: f32, offset: f32, color: Color);
        /// How [`El::help`](crate::El::help) tooltips look, where they sit and how long they wait,
        /// in place of the system's ([`HelpLook::system`](crate::HelpLook::system)): a design
        /// system's own tooltip, as a web page draws one. Rune then draws it on macOS too, instead
        /// of AppKit's. Set it on every run of the view.
        pub fn help_look(look: crate::HelpLook);
        /// Default cursor for pressable elements (those with [`El::on_press`](crate::El::on_press)
        /// or [`El::on_double_press`](crate::El::on_double_press)) that do not set their own
        /// [`El::cursor`](crate::El::cursor): e.g. `Cursor::Pointer` for a web-style pointing hand
        /// over buttons, menu items and clickable rows. Wins over a cursor inherited from an
        /// ancestor, while an element's own `.cursor(..)` still wins, [`El::disabled`](crate::El::disabled)
        /// / [`El::aria_disabled`](crate::El::aria_disabled) controls show `Cursor::Default`, and
        /// text fields and links keep their own cursors. Off by default. Set it on every run of the
        /// view.
        ///
        /// ```
        /// # use rune::{Cursor, Cx, El, Env, Runtime, col, el};
        /// fn view(_: &(), cx: &mut Cx<()>) -> El {
        ///     cx.press_cursor(Cursor::Pointer);
        ///     col().size(120.0, 40.0).child(el().size(120.0, 40.0).on_press(|_: &mut ()| {}))
        /// }
        /// # let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
        /// # rt.frame(0.0);
        /// # rt.pointer_move(20.0, 20.0);
        /// # assert_eq!(rt.cursor(), Cursor::Pointer);
        /// ```
        pub fn press_cursor(cursor: crate::el::Cursor);
        /// The cursor a disabled control shows when it sets no [`El::cursor`](crate::El::cursor) of
        /// its own—for example `Cursor::NotAllowed`. Applies to any live, visible control (a control
        /// role such as `button`, `link`, `tab`, `checkbox`, `switch`, `radio`, `combobox`,
        /// `option`, `menuitem`, `menuitemcheckbox`, `menuitemradio`, `slider`, `spinbutton`,
        /// `textbox`, `searchbox`, `treeitem`, or `gridcell`, an element with a press or drag
        /// handler, or a text field) marked [`El::disabled`](crate::El::disabled) or
        /// [`El::aria_disabled`](crate::El::aria_disabled), directly or through a disabled ancestor.
        /// Containers such as `group`, `list`, and `radiogroup` are not controls, so gaps between
        /// their children keep the cursor of what they sit in.
        ///
        /// A disabled control becomes a hit target for the cursor only: presses, focus, and hover
        /// behave as before. An element's own `El::cursor` wins, and
        /// [`El::no_disabled_cursor`](crate::El::no_disabled_cursor) opts a control out so the
        /// enclosing cursor (including [`Self::press_cursor`]) shows through. Off by default. Set it
        /// on every run of the view.
        ///
        /// ```
        /// # use rune::{Cursor, Cx, El, Env, Runtime, col, el};
        /// fn view(_: &(), cx: &mut Cx<()>) -> El {
        ///     cx.disabled_cursor(Cursor::NotAllowed);
        ///     col().size(120.0, 40.0).child(el().role("button").size(120.0, 40.0).disabled(true))
        /// }
        /// # let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
        /// # rt.frame(0.0);
        /// # rt.pointer_move(20.0, 20.0);
        /// # assert_eq!(rt.cursor(), Cursor::NotAllowed);
        /// ```
        pub fn disabled_cursor(cursor: crate::el::Cursor);
        /// Every control that can take focus draws its keyboard focus ring (and its focus fill) as
        /// if the keyboard had focused it, whether or not it has focus: a developer tool for checking
        /// focus styles at a glance, as forcing `:focus` and `:focus-visible` on every focusable
        /// element of a web page does (Chrome DevTools' `CSS.forcePseudoState`). Focus itself doesn't
        /// move. Set it on every run of the view while the tool is on.
        pub fn force_focus_rings();
        /// Keyboard focus as a web page has it, for a view that ports one: every pressable control
        /// (an `on_press` element whose role is button, link, tab, checkbox, switch, radio or
        /// combobox) is a Tab stop in document order and takes focus when clicked, as an HTML
        /// `<button>` does, unless it says [`El::focusable(false)`](crate::El::focusable) or is
        /// disabled. A modal that opens with no [`El::autofocus`](crate::El::autofocus) control and
        /// no text field focuses itself, as a web dialog does, so Tab enters it at its first control
        /// rather than landing on its close button. Set it on every run of the view.
        pub fn web_focus();
        /// Unmodified Return activates any focused focusable control with `on_press` (matching
        /// [`El::press_on_return`](crate::El::press_on_return) window-wide, including internal
        /// `rune-kit` buttons such as `Dialog` and `Popover` close buttons), without enabling
        /// [`Self::web_focus`]'s click-to-focus or Tab-stop changes.
        ///
        /// Rune follows AppKit by default: Return goes to the window's
        /// [`El::default_button`](crate::El::default_button) while Space presses the focused control.
        /// With this set, a focused focusable control with `on_press` activates on unmodified Return
        /// ahead of any `default_button` and ignores key repeats, while text fields and
        /// [`El::on_key`](crate::El::on_key) / [`El::on_key_preview`](crate::El::on_key_preview)
        /// handlers that consume Return still take precedence. Set it on every run of the view.
        ///
        /// ```
        /// use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, el};
        ///
        /// #[derive(Default)]
        /// struct App { count: usize }
        /// fn view(_: &App, cx: &mut Cx<App>) -> El {
        ///     cx.press_on_return();
        ///     el().key("go").role("button").size(80.0, 30.0)
        ///         .focusable(true)
        ///         .on_press(|s: &mut App| s.count += 1)
        /// }
        /// let mut rt = Runtime::new(App::default(), view, (120.0, 40.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// rt.update(|_, tx| tx.focus("go", true));
        /// rt.frame(0.0);
        /// rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        /// rt.frame(0.0);
        /// assert_eq!(rt.state.count, 1);
        /// ```
        pub fn press_on_return();
        /// Hold press state on Space key-down and activate on Space key-up window-wide (matching
        /// [`El::press_on_space_release`](crate::El::press_on_space_release)). Individual controls
        /// can override back to Space-down activation with
        /// [`El::space_activates_on_release`](crate::El::space_activates_on_release). Set it on
        /// every run of the view.
        pub fn press_on_space_release();
        /// Tab into a scrolled view from outside it starts at its first stop in view (Shift+Tab: its
        /// last), not its first stop above the visible rows, which Tab would scroll back up to. Off,
        /// Tab follows the order alone. Set it on every run of the view.
        pub fn tab_into_view();
        /// A non-modal dialog with [`El::focus_return`](crate::El::focus_return) (a popover) that
        /// mounts while the keyboard has focus on its trigger takes focus: its
        /// [`El::autofocus`](crate::El::autofocus) control, else its first focusable one. Off, focus
        /// stays on the trigger. Set it on every run of the view.
        pub fn focus_into_popovers();
        /// On macOS, Option-Tab and Shift-Option-Tab move focus as Tab and Shift-Tab do, through every
        /// focusable control whatever the system's Keyboard navigation setting, as Safari's Option-Tab
        /// does. Off, a key with Option held doesn't move focus. Elsewhere Alt+Tab is the system's
        /// window switcher either way. Set it on every run of the view.
        pub fn option_tab();
        /// End keyboard focus when the element holding it leaves the tree or can no longer hold focus
        /// (removed, disabled, hidden or inert), instead of rescuing focus onto a surviving neighbour.
        /// Useful for canvas- or viewport-centred windows whose unfocused `on_key` owns the keyboard
        /// while no control has focus. Also suppresses the hand-off from a text field blurred by
        /// Escape when that field later leaves.
        ///
        /// Closing a modal still returns focus to what held it before the modal opened, explicit
        /// [`El::focus_return`](crate::El::focus_return) still returns focus to its live trigger, and
        /// Tab, [`Tx::focus`](crate::Tx::focus) and pointer clicks behave as before. Off by default.
        /// Set it on every run of the view.
        ///
        /// ```
        /// use rune::{Cx, El, Env, Runtime, col, el};
        ///
        /// struct App { panel: bool }
        /// fn button(key: &str) -> El {
        ///     el().key(key).size(80.0, 30.0).role("button").focusable(true)
        /// }
        /// fn view(s: &App, cx: &mut Cx<App>) -> El {
        ///     cx.no_focus_rescue();
        ///     col().children(s.panel.then(|| button("apply"))).child(button("status"))
        /// }
        /// let mut rt = Runtime::new(App { panel: true }, view, (120.0, 80.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// rt.update(|_, tx| tx.focus("apply", true));
        /// rt.frame(0.0);
        /// rt.update(|s, tx| { tx.instant(); s.panel = false; });
        /// rt.frame(0.0);
        /// assert!(!rt.has_focus());
        /// ```
        pub fn no_focus_rescue();
        /// Keep pointer presses from focusing controls across this window, treating every non-textbox
        /// control as [`El::keyboard_focus_only`](crate::El::keyboard_focus_only) (including internal
        /// focusable parts of composite controls, `El::on_key` ancestors, focusable scroll regions,
        /// caret-browsing hosts, and right-clicks under [`Self::web_focus`]). Useful for canvas- or
        /// viewport-centred windows whose unfocused `on_key` owns the keyboard while no control has
        /// focus.
        ///
        /// Text fields still take focus on click, and individual controls can opt back into
        /// click-focus with [`El::focus_on_press`](crate::El::focus_on_press). For focus, clicking any
        /// other control acts like clicking plain content (blurring a focused field unless
        /// [`El::preserve_focus_on_press`](crate::El::preserve_focus_on_press) is set). Tab, modal
        /// initial focus, [`Tx::focus`](crate::Tx::focus) and assistive technology still reach every
        /// control. Off by default. Set it on every run of the view.
        ///
        /// ```
        /// use rune::{Cx, El, Env, Runtime, col, el};
        ///
        /// #[derive(Default)]
        /// struct App { runs: usize }
        /// fn view(_: &App, cx: &mut Cx<App>) -> El {
        ///     cx.keyboard_focus_only();
        ///     col().size(120.0, 60.0)
        ///         .child(el().key("run").role("button").size(80.0, 24.0).focusable(true)
        ///             .on_press(|s: &mut App| s.runs += 1))
        ///         .child(el().key("list").role("list").size(80.0, 24.0).focusable(true)
        ///             .focus_on_press())
        /// }
        /// let mut rt = Runtime::new(App::default(), view, (120.0, 60.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// let (x, y) = rt.find("run").unwrap();
        /// rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
        /// assert_eq!(rt.state.runs, 1);
        /// assert!(!rt.has_focus());
        /// let (lx, ly) = rt.find("list").unwrap();
        /// rt.pointer_down(lx, ly); rt.pointer_up(lx, ly); rt.frame(0.0);
        /// let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        /// assert_eq!(focused.as_deref(), Some("list"));
        /// ```
        pub fn keyboard_focus_only();
        /// Override the host preference for this commit: travel jumps, opacity/colour briefly fade.
        pub fn reduced_motion(on: bool);
        /// Scale the window's animation clock (slow motion below 1, paused at 0). To slow or freeze
        /// only part of the window, use [`El::time_scale`](crate::El::time_scale), which multiplies
        /// with this.
        pub fn time_scale(scale: f32);
        /// The UI zoom, as a browser's page zoom (Electron's `setZoomFactor`): `k` times the size,
        /// 1 unzoomed. The view lays out in a window `1 / k` as many points across, drawn at `k`
        /// times the window's scale, so borders, icons, text and pixel snapping land on the device
        /// grid at every zoom as Chromium's do, and motion runs in the space the layout is in. Set it
        /// on every run of the view; a run that doesn't is unzoomed. A change lands at once, in the
        /// commit that makes it. [`Self::env`]'s scale, layout reads and pointer positions are in
        /// the zoomed view's points; [`Self::chrome_insets`], [`Self::titlebar_inset`] and
        /// [`Self::window_size`] too.
        pub fn zoom(k: f32);
    }

    cx_core_forwarders! { @ref
        pub fn env() -> Env;
        pub fn system_dark() -> bool;
        /// Safe-area insets in logical points, in `[top, right, bottom, left]` order: the host
        /// override from [`Runtime::set_safe_area`](crate::Runtime::set_safe_area), else browser
        /// insets on the web, else `[0.0; 4]`. Apply these inside a full-canvas root so backgrounds
        /// can extend to the screen edges.
        pub fn safe_area() -> [f32; 4];
        /// Overlay bottom overlap of an on-screen software keyboard in logical points (`0.0` when
        /// closed, on headless/non-touch desktop, or when the host already shrank [`Self::window_size`]
        /// under `resizes-content` — see [`Self::keyboard_resizes_viewport`]). Populated on Android,
        /// iOS, Windows (from `IFrameworkInputPane`), and Web (from `visualViewport`), or via
        /// [`Runtime::set_keyboard_inset`](crate::Runtime::set_keyboard_inset). Kept separate from
        /// [`Self::safe_area`] so [`El::on_edge_drag`](crate::El::on_edge_drag) bands stay fixed;
        /// combine with `cx.safe_area()[2].max(cx.keyboard_inset())`. Changes re-run the view/memos.
        pub fn keyboard_inset() -> f32;
        /// The primary pointer can't hover: on the web, the browser's `(hover: none)` media query;
        /// natively, tracks the window's primary pointer—starting `true` on touch-first postures
        /// (Windows slate mode or touchscreen without a mouse, and iOS), switching to `true` on
        /// finger touch input, and returning to `false` on mouse, trackpad, or pen input (or when
        /// leaving tablet mode). What a mouse would reveal on hover (a code block's Copy, a row's
        /// actions) should show without it. Defaults to `false` in headless runs; a change re-runs
        /// the view and its memos.
        pub fn hover_none() -> bool;
        /// Whether the primary pointer is coarse touch and can't hover: on the web, the browser's
        /// `(hover: none)` and `(pointer: coarse)` media queries; natively, tracks the window's
        /// primary pointer—starting `true` on touch-first postures (Windows slate mode or touchscreen
        /// without a mouse, and iOS), switching to `true` on finger touch input, and returning to
        /// `false` on mouse, trackpad, or pen input (or when leaving tablet mode). Use this for
        /// touch-sized controls rather than viewport width: a narrow window can still have a mouse.
        /// Defaults to `false` in headless runs; a change re-runs the view and its memos.
        pub fn touch_controls() -> bool;
        /// The system's contrast theme when one is on (Windows' Contrast themes, high contrast):
        /// the colours it asks every app to paint with, which a view uses in place of its own
        /// (CSS `forced-colors: active`). None otherwise. A change re-runs the view.
        pub fn system_contrast() -> Option<crate::SystemContrast>;
        /// Whether the system asks for more contrast: macOS's Increase Contrast, a Windows contrast
        /// theme (when [`Self::system_contrast`] is also there), Linux's XDG desktop portal
        /// `org.freedesktop.appearance` `contrast` setting (such as GNOME's High Contrast), or a
        /// browser's `(prefers-contrast: more)` or `(forced-colors: active)` media query. A view can
        /// draw its stronger edges for it while keeping its own colours. A change re-runs the view.
        pub fn system_increased_contrast() -> bool;
        /// Whether the system asks apps to reduce transparency: macOS's Reduce Transparency
        /// (Accessibility > Display), Windows' Transparency effects turned off, or the browser's
        /// `prefers-reduced-transparency: reduce`. While true, [`El::backdrop_blur`] draws only its
        /// fill without blurring, and views can pick opaque fills instead of translucent tints. A
        /// change re-runs the view and its memos.
        pub fn system_reduced_transparency() -> bool;
        /// The host's OS accessibility preference, independent of this commit's override.
        pub fn system_reduced_motion() -> bool;
        /// Whether the OS's natural scrolling setting is on (`com.apple.swipescrolldirection` on
        /// macOS, `None` where the platform does not expose it or headless unless set). A change
        /// re-runs the view and its memos.
        pub fn natural_scrolling() -> Option<bool>;
        /// The double-click interval (seconds) Rune uses to count consecutive presses
        /// ([`Tx::press_clicks`](crate::Tx::press_clicks), [`Drag::clicks`](crate::Drag::clicks))
        /// and trigger [`El::on_double_press`](crate::El::on_double_press): the OS setting on
        /// macOS (`NSEvent.doubleClickInterval`), Windows (`GetDoubleClickTime`), and Linux (XDG
        /// Settings portal, GSettings, or `kdeglobals`), and `0.5` elsewhere and headless.
        /// Re-runs the view and its memos when the OS preference changes.
        pub fn double_click_interval() -> f64;
        /// The system's text-size scale factor (`1.0` by default): Windows Settings > Accessibility >
        /// Text size (`UISettings.TextScaleFactor`, `1.0..=2.25`), iOS Dynamic Type relative to the
        /// default `Large` body size, Linux's `org.gnome.desktop.interface` `text-scaling-factor`,
        /// and the browser's root `font-size` divided by `16px` on the web (`1.0` on macOS).
        ///
        /// Re-runs the view and its memos when the preference changes. Headless captures can override
        /// it with `RUNE_TEXT_SCALE=<factor>`. Apps decide whether to pass this to [`Cx::zoom`] or
        /// scale only their type ramp.
        pub fn system_text_scale() -> f32;
        /// Whether the iOS Large Content Viewer (`UILargeContentViewerInteraction.isEnabled`) is
        /// active (true on iOS 13+ at accessibility Dynamic Type sizes; always `false` elsewhere
        /// unless overridden via [`Runtime::set_large_content_viewer_enabled`]). Re-runs the view
        /// and its memos when the setting changes.
        pub fn large_content_viewer_enabled() -> bool;
        /// Whether an element in this window currently holds pointer lock
        /// ([`El::pointer_lock`](crate::El::pointer_lock)).
        ///
        /// Views can toggle a "Click to look around" or "Press Esc to release" hint from this;
        /// the view (and memos) rebuild whenever it changes. On web, becomes `true` once the browser
        /// grants pointer lock (`pointerlockchange`) and stays `false` if refused. Always `false` on
        /// iOS and native overlays.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el, text};
        /// # fn view(_: &(), cx: &mut Cx<()>) -> El {
        /// #     el().key("view").size(200.0, 200.0)
        /// #         .pointer_lock(|_: &mut (), _, _| {})
        /// #         .child(text(if cx.pointer_locked() { "Locked" } else { "Click to look" }))
        /// # }
        /// let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// assert!(!rt.pointer_locked());
        /// rt.pointer_down(100.0, 100.0);
        /// rt.frame(0.0);
        /// assert!(rt.pointer_locked());
        /// ```
        pub fn pointer_locked() -> bool;
        /// Whether this window currently has OS focus (matching
        /// [`Runtime::window_focused`](crate::Runtime::window_focused)).
        ///
        /// Lazy read-tracked: views, `memo`, `region`, and
        /// [`RetainedRegion`](crate::RetainedRegion) builders that read this rebuild
        /// automatically when focus changes, while non-reading views and sibling memos
        /// incur zero extra commits.
        pub fn window_focused() -> bool;
        /// The programmatic pointer mode currently applied by this window
        /// ([`PointerMode`](crate::PointerMode), requested via
        /// [`Tx::set_pointer_mode`](crate::Tx::set_pointer_mode)).
        ///
        /// Reports what the platform actually granted (for example `PointerGrab::Confined` when
        /// `PointerGrab::Locked` fell back on X11), and `PointerMode::FREE` while the window is
        /// unfocused, unsupported (web, iOS, Android, native overlays), or in a headless `Runtime`.
        /// The view and memos reading this rebuild whenever the applied mode changes.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, PointerMode, Runtime, el};
        /// # fn view(seen: &std::cell::Cell<PointerMode>, cx: &mut Cx<std::cell::Cell<PointerMode>>) -> El {
        /// #     seen.set(cx.pointer_mode());
        /// #     el()
        /// # }
        /// let mut rt = Runtime::new(std::cell::Cell::new(PointerMode::FREE), view, (100.0, 100.0), Env::default());
        /// rt.frame(0.0);
        /// assert_eq!(rt.state.get(), PointerMode::FREE);
        /// ```
        pub fn pointer_mode() -> crate::PointerMode;
        /// The user's "Show scroll bars" preference (System Settings › Appearance on macOS;
        /// Settings › Accessibility › Visual effects › "Always show scrollbars" on Windows;
        /// [`ScrollBars::WhenScrolling`](crate::ScrollBars::WhenScrolling) elsewhere and headless).
        /// The view and its memos re-run when it changes.
        pub fn scroll_bars() -> crate::ScrollBars;
        /// Whether scroll bars currently overlay and fade out at rest (`true` for
        /// [`ScrollBars::WhenScrolling`](crate::ScrollBars::WhenScrolling), `false` for
        /// [`ScrollBars::Always`](crate::ScrollBars::Always), and `NSScroller.preferredScrollerStyle`
        /// under [`ScrollBars::Automatic`](crate::ScrollBars::Automatic); always `true` on iOS).
        pub fn overlay_scroll_bars() -> bool;
        /// Whether this commit reduces motion: the host preference, or the view's override from
        /// [`Self::reduced_motion`]. Pass it to builders that pick a different motion under it.
        pub fn is_reduced_motion() -> bool;
        /// The focused text field's caret line in window points `[x, y, w, h]`, as last drawn (after
        /// scrolling, at the cursor inside an IME composition), when that field is keyed `key` or sits
        /// inside an element keyed `key`. A view that reads it re-runs when the caret moves, so a
        /// popup placed from it lands the frame after each edit.
        pub fn caret(key: &str) -> Option<[f32; 4]>;
    }

    /// Whether an in-app payload drag session is currently active in this process.
    ///
    /// A view that reads this re-runs when a drag starts or ends without rebuilding on every
    /// pointer move.
    #[inline]
    pub fn is_app_dragging(&self) -> bool { self.core.is_app_dragging() }

    /// Read-only snapshot of the currently active in-app payload drag session (including
    /// [`ActiveAppDragInfo::pointer`](crate::ActiveAppDragInfo::pointer) in this window's logical
    /// points).
    ///
    /// A view that reads this re-runs when a drag starts, ends, or moves in this window so apps
    /// can react to drag state or render custom overlays alongside Rune's built-in drag preview.
    #[inline]
    pub fn active_app_drag(&self) -> Option<crate::ActiveAppDragInfo> { self.core.active_app_drag() }
}

/// [`Cx::caret`] for the caret `caret` (the focused field's path and rect).
#[doc(hidden)] pub fn caret_of(caret: &Option<(String, [f32; 4])>, key: &str) -> Option<[f32; 4]> {
    let (path, rect) = caret.as_ref()?;
    path.split('/').any(|seg| element_path::segment_matches_key(seg, key)).then_some(*rect)
}
