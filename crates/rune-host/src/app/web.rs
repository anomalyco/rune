//! The builders that place an app in a web page: its canvas, a whole-page document, its
//! fonts by URL, same-tab link routing, and GPU fallback notification.

use super::*;

pub use rune_el::runtime_pods::app::FocusExit;

/// Which stage of a web app's GPU lifecycle permanently fell back off the GPU.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GpuFallbackStage {
    /// Initial async GPU acquisition failed (no adapter, software/fallback adapter rejected under
    /// `CpuFirst::Auto`, `requestDevice` error, surface configuration failure, or pipeline warm
    /// failure).
    Init,
    /// The GPU asynchronously rejected Rune's primary renderer shader or pipeline.
    Shader,
    /// The GPU did not finish its first hand-over frame within the hand-over timeout.
    HandoverTimeout,
    /// The GPU device was lost and bounded recovery exhausted its retry budget (or cannot recover).
    DeviceLost,
}

impl GpuFallbackStage {
    /// Stable lowercase identifier exposed as `detail.stage` on the bubbling `runegpufallback`
    /// DOM `CustomEvent`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Shader => "shader",
            Self::HandoverTimeout => "handover_timeout",
            Self::DeviceLost => "device_lost",
        }
    }
}

/// Details delivered to [`App::on_gpu_fallback`] (and mirrored on `canvas[data-rune-canvas]` as a
/// bubbling `runegpufallback` DOM `CustomEvent` with `detail: { stage, reason }`) when a web
/// page permanently falls back off the GPU or exhausts GPU recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuFallback {
    stage: GpuFallbackStage,
    reason: Box<str>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<GpuFallback>() == 24);

impl GpuFallback {
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn new(stage: GpuFallbackStage, reason: impl Into<String>) -> Self {
        Self { stage, reason: reason.into().into_boxed_str() }
    }

    /// Which GPU lifecycle stage failed.
    pub const fn stage(&self) -> GpuFallbackStage {
        self.stage
    }

    /// Human-readable diagnostic reason for the failure.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// Default HTML attribute name emitted for [`El::test_id`](crate::El::test_id).
#[doc(hidden)] pub use rune_core::runtime_pods::app::DEFAULT_TEST_ID_ATTRIBUTE;

/// Default idle delay before a Chromium WebGPU canvas reconfigures its swapchain to release spare
/// swap-chain buffers back down to a single backing texture ([`App::web_idle_surface_reconfigure`]).
#[doc(hidden)] pub const DEFAULT_WEB_IDLE_SURFACE_RECONFIGURE: std::time::Duration =
    std::time::Duration::from_secs(3);

const RESERVED_TEST_ID_ATTRS: &[&str] = &[
    "id",
    "class",
    "style",
    "role",
    "href",
    "src",
    "srcset",
    "sizes",
    "alt",
    "title",
    "type",
    "name",
    "value",
    "tabindex",
    "inert",
    "hidden",
    "disabled",
    "readonly",
    "required",
    "placeholder",
    "autocomplete",
    "autocorrect",
    "autocapitalize",
    "inputmode",
    "enterkeyhint",
    "spellcheck",
    "dir",
    "lang",
    "start",
    "target",
    "rel",
    "width",
    "height",
    "loading",
    "decoding",
    "wrap",
    "novalidate",
    "slot",
    "is",
    "contenteditable",
    "draggable",
    "popover",
];

fn starts_with_ignore_ascii_case(s: &str, prefix: &[u8]) -> bool {
    s.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Validates and normalizes an HTML attribute name for [`App::test_id_attribute`].
/// Returns `None` (falling back to [`DEFAULT_TEST_ID_ATTRIBUTE`]) for empty strings, non-ASCII or
/// unsafe characters, HTML `on*` event handlers, `aria-*`, `data-rune-*`, or attributes managed
/// by Rune's web mirror, focus proxies, and `--html` export.
#[doc(hidden)] pub fn normalize_test_id_attribute(attr: &str) -> Option<String> {
    let bytes = attr.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_alphabetic()
        || !bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return None;
    }
    if (starts_with_ignore_ascii_case(attr, b"on") && !bytes.contains(&b'-'))
        || starts_with_ignore_ascii_case(attr, b"aria-")
        || starts_with_ignore_ascii_case(attr, b"data-rune-")
        || RESERVED_TEST_ID_ATTRS.iter().any(|r| attr.eq_ignore_ascii_case(r))
    {
        return None;
    }
    Some(attr.to_ascii_lowercase())
}

/// `App::on_gpu_fallback`'s hook, run on the browser's main thread when a web app permanently
/// falls back off the GPU or exhausts GPU recovery.
#[doc(hidden)] pub type OnGpuFallback = Box<dyn FnMut(&GpuFallback)>;

/// `fonts` and one more, kept for the life of the process as `AppSpec::fonts` requires.
#[doc(hidden)] pub fn with_font(fonts: &'static [&'static [u8]], bytes: Vec<u8>) -> &'static [&'static [u8]] {
    let mut all = Vec::with_capacity(fonts.len() + 1);
    all.extend_from_slice(fonts);
    all.push(Box::leak(bytes.into_boxed_slice()));
    Box::leak(all.into_boxed_slice())
}

#[cfg(not(target_arch = "wasm32"))]
fn report_font_load_error(url: &str, e: impl std::fmt::Display) {
    let msg = format!("font {url}: {e}");
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Image,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
        None,
        &msg,
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn load_font_url(fonts: &mut &'static [&'static [u8]], url: &str) {
    match crate::image::font_file(url) {
        Ok(bytes) => *fonts = with_font(fonts, bytes),
        Err(e) => report_font_load_error(url, e),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_font_url_with(url: &str, face: crate::text::FontFace) {
    match crate::image::font_file(url) {
        Ok(bytes) => { let _ = crate::text::add_font_with(bytes, face); }
        Err(e) => report_font_load_error(url, e),
    }
}

impl<S: 'static> App<S> {
    /// Mount an additional inline web island into `<canvas id="canvas_id">` that shares state
    /// `S` with this app.
    ///
    /// Mutating `S` in any island (or through [`AppHandle::update`]) automatically marks every
    /// sibling island sharing `S` dirty and schedules its redraw. Returns an [`IslandHandle`]
    /// whose [`IslandHandle::unmount`] tears down only this island without affecting siblings.
    /// Use [`Self::web_island_with`] to configure size, `fit_content_height`, transparency, or
    /// per-island key/focus/ready hooks. Ignored on native.
    pub fn web_island(
        &mut self,
        canvas_id: impl Into<String>,
        view: fn(&S, &mut crate::Cx<S>) -> crate::El,
    ) -> IslandHandle {
        self.web_island_with(WebIsland::new(canvas_id, view))
    }

    /// Mount an additional configured web island ([`WebIsland`]) sharing state `S` with this app.
    /// Ignored on native.
    pub fn web_island_with(&mut self, island: WebIsland<S>) -> IslandHandle {
        let handle = self.shared.new_web_island_handle(island.canvas_id());
        #[cfg(target_arch = "wasm32")]
        super::web_island::rebind_direct_canvas_to_island(&island.canvas_id, handle.inner.id());
        self.web_islands.push((island, handle.clone()));
        handle
    }

    /// On web, redraw the primary canvas on shared-state changes only when the hashed value
    /// returned by `f` changes (selector-style, matching [`WebIsland::redraw_when`]).
    ///
    /// When configured, mutations to shared state `S` from [`AppHandle::update`] or sibling
    /// islands skip invalidating and redrawing the primary canvas whenever `f(&S)` hashes to the
    /// same value it had at the primary canvas's last committed frame. Local input, resizes,
    /// animations, `Tx` requests, and explicit wakes still redraw normally. When unset, any
    /// shared-state mutation re-evaluates the view and skips presentation when the drawn frame is
    /// unchanged. Ignored on native.
    pub fn redraw_when<K: std::hash::Hash>(
        mut self,
        f: impl Fn(&S) -> K + Send + 'static,
    ) -> Self {
        self.redraw_key = Some(Box::new(move |s| crate::memo::hash_of(&f(s))));
        self
    }

    /// Mount onto an existing `<canvas id="…">` in the web document (or an open shadow root)
    /// instead of appending a full-viewport canvas and locking `document.body`. Clears any earlier
    /// [`Self::canvas`] on `wasm32`. The canvas sits inline in the page at its parent's width: pair
    /// with [`Self::fit_content_height`] to embed a Rune view in a scrollable page, or add
    /// [`Self::full_viewport`] to cover the screen. Ignored on native.
    pub fn canvas_id(mut self, id: impl Into<String>) -> Self {
        #[cfg(target_arch = "wasm32")]
        if let Some(prev) = self.canvas_id.as_deref() {
            super::web_island::release_direct_canvas(prev);
        }
        self.canvas_id = Some(id.into());
        self
    }

    /// Mount directly onto an existing `web_sys::HtmlCanvasElement` instead of looking up an `id`
    /// in the document. Supports anonymous canvases and canvases inside open or closed shadow
    /// roots. Clears any earlier [`Self::canvas_id`]. The canvas sits inline in the page unless
    /// paired with [`Self::full_viewport`] or [`Self::web_document`].
    #[cfg(target_arch = "wasm32")]
    pub fn canvas(mut self, canvas: web_sys::HtmlCanvasElement) -> Self {
        if let Some(prev) = self.canvas_id.as_deref() {
            super::web_island::release_direct_canvas(prev);
        }
        let owner = self.shared.core.id();
        self.canvas_id = Some(super::web_island::encode_direct_canvas(canvas, owner));
        self
    }

    /// On web, cover the browser viewport even when [`Self::canvas_id`] names the canvas, as an
    /// app without one does: the canvas is fixed to the visual viewport, the body stops
    /// scrolling, `Cx::safe_area` reports the page's insets and the title sets
    /// `document.title`. For a single-page app that mounts Rune full screen in a route's own
    /// `<canvas>`. [`Self::fit_content_height`] wins over it. Ignored on native.
    pub fn full_viewport(mut self) -> Self {
        self.full_viewport = true;
        self
    }

    /// On web, make the app the page: the root lays out at its natural height for the
    /// viewport's width and the browser scrolls it like any document, with its own momentum,
    /// keys, anchors, find-in-page and zoom. The canvas is a band of the document that scrolls
    /// with it, drawn tall enough to cover the window plus a little overscan at each end, so the
    /// browser's compositor moves the pixels Rune drew and a frame is drawn only when the window
    /// nears the band's edge; a semantic DOM mirror as tall as the content carries the scroll, the
    /// text, the headings, landmarks and real `<a href>` links. Give the root no fixed or `fill`
    /// height. Elsewhere it acts like [`Self::fit_content_height`], and `--html` exports it as the
    /// page's static first frame.
    pub fn web_document(mut self) -> Self {
        self.web_document = true;
        self.fit_content_height = true;
        self
    }

    /// On web, opts into inferred trackpad gesture phases for elastic edge stretch and bounce on
    /// a full-page macOS canvas (default `false`).
    ///
    /// Browsers send no finger-down, finger-up, or momentum phases on `wheel` events. When enabled
    /// on a canvas that owns the page (not embedded, not a `WebIsland`, not
    /// [`Self::fit_content_height`], and not [`Self::web_document`]) in a macOS browser, Rune
    /// infers gesture phases from unphased precise wheel deltas (a 100 ms idle gap, direction
    /// reversal, or a run of shrinking deltas) and feeds them into the host-momentum trackpad path.
    /// In-bounds scrolling stays 1:1 with the browser's own momentum (no double-coasting), vertical
    /// pulls past an end stretch and spring back using
    /// `WebTrackpadScrollPhysics` (unless overridden with
    /// [`Self::scroll_physics`] or [`El::scroll_physics`](crate::El::scroll_physics)), and
    /// sideways swipes starting at an end stay unclaimed for browser back/forward navigation.
    /// Ignored on native platforms and when [`Self::trackpad_momentum`] is explicitly `false`.
    pub fn web_trackpad_bounce(mut self, enabled: bool) -> Self {
        self.runtime.web_trackpad_bounce = enabled;
        self
    }

    /// On web, opts into Playwright-compatible automation mode on the accessibility mirror:
    /// mirrored controls become pointer-actionable (`pointer-events: auto`) with pointer and
    /// secondary-button forwarding into the canvas pipeline without double-firing, and mirrored
    /// text fields render as `<input>` / `<textarea>` controls with synced values (keeping
    /// password fields empty in the DOM mirror) and direct value replacement for `fill()`,
    /// `inputValue()` and `toHaveValue()`. Ignored on native.
    ///
    /// `globalThis.RUNE_AUTOMATION` read at mount overrides this setting without a rebuild
    /// (truthy values other than `"0"`, `"false"` and `"off"` enable it). Defaults to `false`.
    pub fn web_automation(mut self, enabled: bool) -> Self {
        self.web_automation = enabled;
        self
    }

    /// On web, lets pointer clicks, hovers, and wheel events over empty or transparent regions of
    /// this canvas pass through (`pointer-events: none`) to underlying host DOM elements while
    /// interactive Rune surfaces (buttons, inputs, popovers, menus, scroll views, tooltips, drop
    /// zones, `.hit()` panels, disabled controls, and active presses, drags, or pointer captures)
    /// reliably intercept pointer events (`pointer-events: auto`).
    ///
    /// Pair with [`WindowOptions::transparent`](crate::WindowOptions::transparent) when mounting a
    /// Rune overlay (such as a floating menu or HUD) above host HTML. Full-viewport overlays with
    /// `click_through_empty(true)` keep `document.body` scrollable, preserve `document.title`, and
    /// do not steal initial DOM focus on mount. Ignored in [`Self::web_document`] mode and on
    /// native platforms. Defaults to `false`.
    pub fn click_through_empty(mut self, enabled: bool) -> Self {
        self.click_through_empty = enabled;
        self
    }

    /// On web, prevents Rune from forcibly claiming keyboard focus on the canvas during mount,
    /// background redraws, or non-focusing pointer clicks and taps, keeping focus on the host page
    /// until the user explicitly enters Rune (such as tabbing onto the canvas, clicking a focusable
    /// Rune text field or control, or opening a Rune menu).
    ///
    /// When focus later leaves Rune (for example on `Escape`, blurring a Rune text field or
    /// control, or dismissing a Rune menu), DOM focus is released back to the host page instead of
    /// moving onto the canvas. Preserves any `tabindex` attribute the host page set on `<canvas>`.
    /// Composes with [`Self::click_through_empty`] and [`WindowOptions::transparent`](crate::WindowOptions::transparent).
    /// Ignored in [`Self::web_document`] mode and on native platforms. Defaults to `false`.
    pub fn preserve_host_focus(mut self, enabled: bool) -> Self {
        self.preserve_host_focus = enabled;
        self
    }

    /// On web, runs when keyboard focus exits this Rune surface back to the host page under
    /// [`Self::preserve_host_focus`] (`Tab` past the last reachable control, `Shift+Tab` before
    /// the first reachable control, or an unhandled `Escape`).
    ///
    /// Calling [`Tx::focus`](crate::Tx::focus) inside this callback (or inside a blurring element's
    /// [`El::on_focus_change`](crate::El::on_focus_change) handler) redirects focus back inside
    /// Rune, keeping keyboard focus on the canvas and consuming the key. Otherwise Rune completes
    /// the blur and lets the browser move DOM focus natively to the adjacent host control. Ignored
    /// on native platforms.
    pub fn on_focus_exit(mut self, f: fn(&mut S, FocusExit, &mut Tx)) -> Self {
        self.runtime.on_focus_exit = Some(f);
        self
    }

    /// On web, opts in (`true`) or out (`false`, the default) of the browser's native "Leave
    /// site?" confirmation prompt (`beforeunload` with `preventDefault()` and
    /// `returnValue = ""`) when the user closes, reloads, or navigates away from the tab.
    ///
    /// Rune attaches the `beforeunload` listener only while this guard is `true` (and detaches it
    /// immediately when cleared or on app teardown) so clean tabs keep full browser back/forward
    /// cache (bfcache) eligibility. Toggle it dynamically as unsaved edits appear or are saved with
    /// [`Tx::set_confirm_leave`](crate::Tx::set_confirm_leave), and pair with
    /// [`App::on_quit`](Self::on_quit) to flush state synchronously on `pagehide`. Ignored on
    /// native, mobile, and headless runs.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Draft", (640.0, 480.0), || (), |_, _| el()))
    ///     .confirm_leave(true)
    ///     .run();
    /// ```
    pub fn confirm_leave(mut self, confirm: bool) -> Self {
        self.confirm_leave = confirm;
        self
    }

    /// Add a font file (TrueType, OpenType, or WOFF2) to [`AppSpec::fonts`] by URL, so a web
    /// app shares one download with the page's own `@font-face`. On web the browser fetches
    /// it, relative to the page, while the GPU starts, and the first frame waits for it; WOFF2
    /// payloads are decoded with bounded size limits and a font that fails to load or decode is
    /// reported in the console and skipped. On native a path or a `file:` URL is read now, as
    /// [`ImageCache::url`](crate::ImageCache::url) reads one.
    pub fn font_url(mut self, url: &str) -> Self {
        #[cfg(target_arch = "wasm32")]
        self.font_urls.push(url.to_owned());
        #[cfg(not(target_arch = "wasm32"))]
        load_font_url(&mut self.spec.fonts, url);
        self
    }

    /// [`Self::font_url`] for a font the first frame doesn't need, such as one a setting picks:
    /// on web the browser fetches it once the first frame is up, so it costs the page neither
    /// download size nor start time. Until it arrives, text that names its family sets in the
    /// slot's fallback (embedded Inter / IBM Plex Mono when enabled, or browser/system fonts);
    /// then every window takes it up on its next frame, in place of any registered face of the
    /// same family, width, style and weight. A font that fails to load or decode is reported in
    /// the console and skipped. On native it's [`Self::font_url`].
    pub fn font_url_later(self, url: &str) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let mut app = self;
            app.late_font_urls.push(url.to_owned());
            app
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.font_url(url)
    }

    /// Registers a font file (TrueType, OpenType, or WOFF2) for `family` to fetch on demand
    /// on web without downloading at startup or after the first frame.
    ///
    /// The first time a shaped text run references `family`, Rune starts one deduplicated
    /// fetch, decodes the face, installs it via `add_font`, advances `font_epoch()`, and wakes
    /// active windows so text upgrades seamlessly. Failed or corrupt fetches are logged once and
    /// never retried. Use [`Self::font_url_on_demand_with`] to add weight, italic, or
    /// Unicode-range predicates. On native it behaves like [`Self::font_url`].
    pub fn font_url_on_demand(self, family: &str, url: &str) -> Self {
        self.font_url_on_demand_with(crate::text::LazyFont::for_family(family, url))
    }

    /// Registers a fallback font file (TrueType, OpenType, or WOFF2) to fetch on demand on web
    /// the first time a shaped run contains a code point in `ranges` that no loaded SFNT face
    /// covers (matching CSS `unicode-range`).
    ///
    /// Nothing downloads at startup or after frame 1 unless a run actually needs one of those
    /// code points. Once loaded, the face registers additively (so multi-slice Unicode-range
    /// fonts coexist), advances `font_epoch()`, and wakes active windows so text upgrades from
    /// browser fallback cleanly. On native it behaves like [`Self::font_url`].
    pub fn font_url_for(self, url: &str, ranges: &[std::ops::RangeInclusive<u32>]) -> Self {
        self.font_url_on_demand_with(crate::text::LazyFont::for_ranges(
            url,
            ranges.iter().cloned(),
        ))
    }

    /// Registers a configured [`LazyFont`](crate::LazyFont) (family, URL, optional weight,
    /// italic, and Unicode-range predicates) for on-demand fetching on web. Non-empty
    /// `unicode_ranges` also restrict face selection after the font loads. On native it loads
    /// eagerly and preserves any `unicode_ranges` restriction.
    pub fn font_url_on_demand_with(self, font: crate::text::LazyFont) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let mut app = self;
            app.on_demand_fonts.push(font);
            app
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let url = font.url.trim();
            if url.is_empty() {
                return self;
            }
            let face = crate::text::FontFace::new().unicode_ranges(font.unicode_ranges);
            if face.is_unrestricted() {
                self.font_url(url)
            } else {
                load_font_url_with(url, face);
                self
            }
        }
    }

    /// Registers a web font by CSS family name and URL directly with the browser's
    /// `document.fonts` (`new FontFace(family, "url(...)")`) without fetching or decoding font
    /// bytes in WebAssembly (so WOFF2 works without enabling Rune's `woff2` feature).
    ///
    /// This is the recommended way to load app fonts under the opt-in `web-platform-text` feature,
    /// alongside host-page `@font-face` rules. Once the browser finishes loading the face, Rune's
    /// `document.fonts` watcher invalidates platform-face caches and redraws. Use
    /// [`Self::css_font_url_with`] to pass CSS `weight` and `style` descriptors. On native it
    /// behaves like [`Self::font_url`].
    pub fn css_font_url(self, family: &str, url: &str) -> Self {
        self.css_font_url_with(family, url, "", "")
    }

    /// [`Self::css_font_url`] with explicit CSS `FontFace` `weight` (for example `"400"` or
    /// `"100 900"`) and `style` (for example `"normal"` or `"italic"`) descriptors. Empty strings
    /// omit the descriptor so the browser uses its default. On native it behaves like
    /// [`Self::font_url`].
    pub fn css_font_url_with(self, family: &str, url: &str, weight: &str, style: &str) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let mut app = self;
            let family = family.trim();
            let url = url.trim();
            if !family.is_empty() && !url.is_empty() {
                app.css_font_urls.push((
                    family.to_owned(),
                    url.to_owned(),
                    weight.trim().to_owned(),
                    style.trim().to_owned(),
                ));
            }
            app
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (family, weight, style);
            self.font_url(url)
        }
    }

    /// On web, routes [`Tx::open_url_same_tab`] links inside a single-page app: `route` gets the
    /// absolute URL of each link on the page's own origin and returns true when it handled it
    /// (`history.pushState` and a render), or false to let the browser load it with
    /// `location.assign`. Links to other origins always load. Ignored on native.
    pub fn same_tab_router(mut self, route: impl Fn(&str) -> bool + 'static) -> Self {
        self.same_tab_router = Some(Box::new(route));
        self
    }

    /// On web, runs when the browser moves through history (`popstate`) or changes the URL
    /// fragment (`hashchange`), delivering the new absolute URL (`window.location.href`) so a
    /// single-page app stays synchronized with Back and Forward navigation.
    ///
    /// Genuine `popstate` events are forwarded even when the URL matches the current
    /// `window.location.href` (for example, same-URL history entries used as Back-guards), while
    /// `hashchange` stays deduplicated against the last seen URL (so a browser firing both
    /// `popstate` and `hashchange` for one hash navigation delivers once). Programmatic updates via
    /// [`Tx::push_url`](crate::Tx::push_url) and [`Tx::replace_url`](crate::Tx::replace_url)
    /// update [`Cx::current_url`](crate::Cx::current_url) without re-firing this hook, matching
    /// the browser History API. Read the initial deep-link URL before frame 1 with
    /// [`Cx::current_url`](crate::Cx::current_url) or `rune::web::current_url()`. Ignored on
    /// live native windows; testable in headless runs with
    /// [`Runtime::notify_url_change`](crate::Runtime::notify_url_change) and
    /// [`Runtime::notify_popstate`](crate::Runtime::notify_popstate).
    pub fn on_url_change(mut self, f: fn(&mut S, &str, &mut Tx)) -> Self {
        self.runtime.on_url_change = Some(f);
        self
    }

    /// On web, runs when an already-registered Service Worker has a waiting update
    /// (`reg.waiting` on attach, or `updatefound` -> `installed` while `navigator.serviceWorker.controller`
    /// is active, so first-ever installs do not fire). Listeners are torn down automatically on
    /// app teardown.
    ///
    /// Call `rune::web::service_worker::apply_update()` (or
    /// `rune::web::service_worker::apply_update_with_message`) to ask the waiting worker to
    /// activate and reload once on `controllerchange`. Ignored on live native windows; testable in
    /// headless runs with [`Runtime::notify_service_worker_update`](crate::Runtime::notify_service_worker_update).
    pub fn on_service_worker_update(mut self, f: fn(&mut S, &mut Tx)) -> Self {
        self.runtime.on_service_worker_update = Some(f);
        self
    }

    /// On web, runs on the browser's main thread when the page permanently falls back off the GPU
    /// or exhausts GPU recovery (initial async GPU acquisition failure including a rejected
    /// software/fallback adapter under [`crate::CpuFirst::Auto`], async shader rejection,
    /// hand-over timeout, or exhausted WebGPU device-loss recovery).
    ///
    /// Rune also dispatches a bubbling, cancelable `runegpufallback` DOM `CustomEvent` on
    /// `canvas[data-rune-canvas]` with `detail: { stage, reason }` so split-bundle web hosts can
    /// unmount the WebGPU build (`AppHandle::quit`) and mount a WebGL2 build on a fresh
    /// `<canvas>` from JS without custom glue. Calling `event.preventDefault()` on
    /// `runegpufallback`, removing or hiding a previously visible canvas (or its container)
    /// during dispatch, or calling [`AppHandle::quit`] / [`IslandHandle::unmount`] suppresses
    /// Rune's default `<pre data-rune-error>` overlay on fatal GPU failures while keeping
    /// `console.error`. Ignored on native and under [`crate::CpuFirst::Only`].
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuFallback, el};
    ///
    /// let spec = AppSpec::new("App", (640.0, 480.0), || (), |_, _| el());
    /// let app = App::new(spec);
    /// let handle = app.handle();
    /// app.on_gpu_fallback(move |fallback: &GpuFallback| {
    ///     let _ = (fallback.stage(), fallback.reason());
    ///     handle.quit();
    /// }).run();
    /// ```
    pub fn on_gpu_fallback(mut self, f: impl FnMut(&GpuFallback) + 'static) -> Self {
        self.on_gpu_fallback = Some(Box::new(f));
        self
    }

    /// HTML attribute name emitted for [`El::test_id`](crate::El::test_id) on web accessibility
    /// mirror nodes, active focused text-input proxies, and `--html` static exports (default
    /// `"data-testid"`).
    ///
    /// ASCII letters are lowercased. Invalid or reserved names (empty, starting with a
    /// non-letter, containing characters outside ASCII letters, digits, `-` and `_`, `on*`
    /// event handlers, `aria-*`, `data-rune-*`, or attributes managed by Rune's mirror and
    /// export) fall back to `"data-testid"`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("App", (640.0, 480.0), || (), |_, _| el().test_id("root")))
    ///     .test_id_attribute("data-qa")
    ///     .run();
    /// ```
    pub fn test_id_attribute(mut self, attr: impl Into<String>) -> Self {
        let attr = attr.into();
        self.runtime.test_id_attribute = normalize_test_id_attribute(&attr);
        self
    }

    /// On Chromium WebGPU, controls how long a focused, visible canvas stays idle after a
    /// multi-frame burst before Rune synchronously reconfigures its `GPUCanvasContext` in place
    /// inside the next `requestAnimationFrame` and repaints once to release spare swap-chain
    /// buffers back down to a single backing texture.
    ///
    /// Automatic idle reconfiguration runs only while the window is focused and visible (never on
    /// `window.blur`), while hiding or occluding the tab unconfigures immediately. Defaults to
    /// `Some(Duration::from_secs(3))`. Pass `None` (or `Some(Duration::ZERO)`) to disable
    /// automatic idle reconfiguration while keeping explicit
    /// [`AppHandle::release_surface_buffers`] available. Sibling [`WebIsland`] canvases inherit
    /// this setting unless overridden with [`WebIsland::web_idle_surface_reconfigure`].
    /// `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` overrides both without a rebuild
    /// (`false`/`0`/`"off"`/`"no"`/`"none"` acts as a hard kill-switch; `"force"`/`"force:<ms>"`
    /// bypasses the Chromium check on WebGPU only). Ignored on WebGL2, CPU 2D canvases, and native
    /// platforms.
    pub fn web_idle_surface_reconfigure(mut self, after: Option<std::time::Duration>) -> Self {
        self.web_idle_surface_reconfigure = after.filter(|d| !d.is_zero());
        self
    }

    /// On the web, disables retained partial-redraw tracking so every GPU frame draws whole
    /// directly without allocating the full-canvas `"last frame"` texture.
    ///
    /// Defaults to `false`. Sibling shared-state [`WebIsland`] canvases inherit this setting
    /// (independent islands mounted with `rune::web::mount_island` configure their own [`App`]).
    /// Setting `globalThis.RUNE_WHOLE_FRAMES` (`true`/`1`/`"on"`/`"yes"` or `false`/`0`/`"off"`/
    /// `"no"`) overrides it at runtime without a rebuild. Ignored on native platforms (use
    /// `RUNE_WHOLE_FRAMES=1` there).
    pub fn whole_frames(mut self, enabled: bool) -> Self {
        self.window_options.set_whole_frames(enabled);
        self
    }
}
