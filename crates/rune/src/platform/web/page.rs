//! What a web app holds of the page while it runs, and gives back when it ends: the event loop
//! (winit allows one at a time), a canvas the page passed in, the body's style and the
//! document title. An app started while the running one is quitting starts once it has gone,
//! so a route can unmount Rune and mount it again in the same tick. Additional inline islands
//! attach onto the running page event loop without restarting it.
use std::cell::RefCell;

type Quitting = Box<dyn Fn() -> bool>;
type Start = Box<dyn FnOnce() -> Result<(), String>>;
type AttachIsland = Box<dyn FnMut(super::islands::PendingIsland) -> Result<(), String>>;
type CanAttachInline =
    Box<dyn Fn(Option<&str>, &str, Option<&web_sys::HtmlCanvasElement>, bool, bool) -> Result<bool, String>>;
type HasCanvasConflict = Box<dyn Fn(Option<&str>, &web_sys::HtmlCanvasElement) -> bool>;

struct ActiveHost {
    attach: AttachIsland,
    can_attach_inline: CanAttachInline,
    has_canvas_conflict: HasCanvasConflict,
}

#[derive(Default)]
struct Page {
    /// The running app's "a quit is on its way".
    live: Option<Quitting>,
    /// The app to start once the running one has gone.
    next: Option<(Quitting, Start)>,
    router: Option<std::rc::Rc<dyn Fn(&str) -> bool>>,
    url_wake: Option<rune_window::event_loop::EventLoopProxy<super::Wake>>,
    host: Option<ActiveHost>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
    static URL_SYNC: RefCell<crate::platform::web_history::UrlSyncHub> = RefCell::default();
}

const BUSY: &str = "a Rune app is already running on this page; call its AppHandle::quit before starting another";

/// Starts an app now if the page is free, or once the running app (asked to quit) has gone.
/// `quitting` reports whether the new app was itself asked to quit before it started.
pub(super) fn start(quitting: Quitting, start: Start) -> Result<(), String> {
    let now = PAGE.with_borrow_mut(|page| {
        // The app this one would follow: one already waiting, else the running one.
        let ahead = page.next.as_ref().map(|(quitting, _)| quitting).or(page.live.as_ref()).map(|quitting| quitting());
        match ahead {
            None => Ok(Some(start)),
            Some(true) => { page.next = Some((quitting, start)); Ok(None) }
            Some(false) => Err(BUSY.to_owned()),
        }
    })?;
    now.map_or(Ok(()), |start| start())
}

/// The event loop for `quitting`'s app started.
pub(super) fn occupy(quitting: Quitting, router: Option<Box<dyn Fn(&str) -> bool>>) {
    PAGE.with_borrow_mut(|page| { page.live = Some(quitting); page.router = router.map(Into::into); });
}

/// Registers the active `Browser` host so dynamic `mount_island` calls and sibling inline
/// `App::canvas_id` runs attach directly onto the shared page event loop.
pub(super) fn set_host(
    attach: AttachIsland,
    can_attach_inline: CanAttachInline,
    has_canvas_conflict: HasCanvasConflict,
) {
    PAGE.with_borrow_mut(|page| {
        page.host = Some(ActiveHost { attach, can_attach_inline, has_canvas_conflict });
    });
}

/// Returns `true` if a live, non-quitting page host already owns or queued `registry_key` or `canvas`.
pub(super) fn has_canvas_conflict(registry_key: Option<&str>, canvas: &web_sys::HtmlCanvasElement) -> bool {
    PAGE.with_borrow(|page| {
        if page.live.as_ref().is_none_or(|quitting| quitting()) {
            return false;
        }
        page.host.as_ref().is_some_and(|host| (host.has_canvas_conflict)(registry_key, canvas))
    })
}

/// Checks whether an incoming `App::try_run()` can attach as an inline island on the currently
/// running non-quitting page host.
pub(super) fn can_attach_inline(
    registry_key: Option<&str>,
    display_id: &str,
    canvas: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
) -> Result<bool, String> {
    PAGE.with_borrow(|page| {
        if page.live.as_ref().is_none_or(|quitting| quitting()) {
            return Ok(false);
        }
        match page.host.as_ref() {
            Some(host) => (host.can_attach_inline)(registry_key, display_id, canvas, embedded, document),
            None => Ok(false),
        }
    })
}

/// Attaches `island` onto the active page host when one is running and not quitting.
/// Returns `Err(island)` when no live host exists so the caller can start a fresh island host.
pub(super) fn try_attach_island(
    island: super::islands::PendingIsland,
) -> Result<Result<(), String>, super::islands::PendingIsland> {
    PAGE.with_borrow_mut(|page| {
        if page.live.as_ref().is_none_or(|quitting| quitting()) {
            return Err(island);
        }
        let Some(host) = page.host.as_mut() else {
            return Err(island);
        };
        Ok((host.attach)(island))
    })
}

/// The running app's event loop is ending. A queued app starts after this turn, once winit
/// has let go of its loop.
pub(super) fn vacate() {
    let next = PAGE.with_borrow_mut(|page| {
        page.live = None;
        page.router = None;
        page.url_wake = None;
        page.host = None;
        page.next.take()
    });
    URL_SYNC.with_borrow_mut(crate::platform::web_history::UrlSyncHub::clear);
    crate::platform::web_history::clear_live_page_url();
    if let Some((_, start)) = next {
        rune_core::web_promise::spawn_local(async move {
            if let Err(e) = start() { super::error(&e, None, false, false); }
        });
    }
}

/// Drops all page-level host hooks, queued follow-up apps, and URL sync registrations without
/// spawning a replacement app (used by fatal panic teardown and `rune::web::shutdown()`).
pub(super) fn clear_for_shutdown() {
    PAGE.try_with(|cell| {
        if let Ok(mut page) = cell.try_borrow_mut() {
            page.live = None;
            page.router = None;
            page.url_wake = None;
            page.host = None;
            page.next = None;
        }
    })
    .ok();
    URL_SYNC
        .try_with(|cell| {
            if let Ok(mut hub) = cell.try_borrow_mut() {
                hub.clear();
            }
        })
        .ok();
    super::memory::clear_all();
    crate::platform::web_history::clear_live_page_url();
}

/// The running app's `App::same_tab_router`, which routed `href` when it returns true.
pub(super) fn route(href: &str) -> bool {
    let router = PAGE.with_borrow(|page| page.router.clone());
    router.is_some_and(|route| route(href))
}

/// Installs the active browser event-loop proxy used to schedule deferred URL sync passes when a
/// programmatic `push_url` / `replace_url` runs while a host's `Running` cell is borrowed.
pub(super) fn set_url_wake(proxy: rune_window::event_loop::EventLoopProxy<super::Wake>) {
    PAGE.with_borrow_mut(|page| {
        page.url_wake = Some(proxy);
    });
}

fn wake_url_sync() {
    let proxy = PAGE.with_borrow(|page| page.url_wake.clone());
    if let Some(proxy) = proxy {
        proxy.send_event(super::Wake::SyncUrl).ok();
    }
}

/// Wakes the active web event loop so a newly pushed external surface frame draws promptly.
#[cfg(all(target_os = "unknown", feature = "web-video"))]
pub(super) fn wake_app() {
    let proxy = PAGE.with_borrow(|page| page.url_wake.clone());
    if let Some(proxy) = proxy {
        proxy.send_event(super::Wake::App).ok();
    }
}

/// Registers a live web host's (primary app or sibling island) URL sync hook so programmatic
/// `rune::web::push_url` / `rune::web::replace_url` calls synchronize every mounted view.
pub(super) fn register_url_sync(
    sync: impl Fn(&str, bool) -> crate::platform::web_history::UrlSyncOutcome + 'static,
) -> u64 {
    URL_SYNC.with_borrow_mut(|hub| hub.register(sync))
}

/// Removes a host's URL sync registration when its `LocationWatch` drops.
pub(super) fn unregister_url_sync(id: u64) {
    URL_SYNC.with_borrow_mut(|hub| hub.unregister(id));
}

/// Updates the shared live page URL cell synchronously and fans out `href` to every live host
/// (primary + sibling islands). When any host is currently borrowed (reentrant call inside a
/// handler), schedules `Wake::SyncUrl` so it catches up once its borrow unwinds.
pub(super) fn sync_url(href: &str) {
    let deferred = URL_SYNC.with(|hub| {
        crate::platform::web_history::UrlSyncHub::dispatch_cell(hub, href)
    });
    if deferred {
        wake_url_sync();
    }
}

/// Latches `href` for deferred synchronization when a non-`popstate` location event arrived while
/// a host's `Running` cell was already borrowed.
pub(super) fn defer_url_sync(href: &str) {
    let deferred = URL_SYNC.with(|hub| {
        crate::platform::web_history::UrlSyncHub::defer_cell(hub, href)
    });
    if deferred {
        wake_url_sync();
    }
}

/// Delivers an arriving `popstate` `href` immediately via `deliver` only when `sync_id` has no
/// queued deferred `popstate` events and `deliver` returns `true`; otherwise appends `href` behind
/// `sync_id`'s pending queue in FIFO order (without double-firing unborrowed sibling hosts) and
/// schedules a flush wake.
pub(super) fn deliver_or_defer_popstate(
    sync_id: u64,
    href: &str,
    deliver: impl FnOnce() -> bool,
) {
    let deferred = URL_SYNC.with(|hub| {
        crate::platform::web_history::UrlSyncHub::deliver_or_defer_popstate_cell(
            hub, sync_id, href, deliver,
        )
    });
    if deferred {
        wake_url_sync();
    }
}

/// Flushes any deferred URL synchronization once the browser event loop is idle.
pub(super) fn flush_url_sync() {
    let still_deferred = URL_SYNC.with(crate::platform::web_history::UrlSyncHub::flush_cell);
    if still_deferred {
        wake_url_sync();
    }
}

/// What Rune changed on the page, to put back when the app ends.
/// Fixed-capacity stack UTF-8 formatting buffer for short CSS property values without heap churn.
pub(super) struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    pub(super) const fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

pub(super) fn fmt_px(v: f32) -> StackBuf<64> {
    use std::fmt::Write as _;
    let mut buf = StackBuf::new();
    write!(buf, "{v}px").ok();
    buf
}

pub(super) fn fmt_translate_y(top: f32) -> StackBuf<96> {
    use std::fmt::Write as _;
    let mut buf = StackBuf::new();
    write!(buf, "translate3d(0,{top}px,0)").ok();
    buf
}

impl<const N: usize> std::fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        if bytes.len() > avail {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

const DOCUMENT_CANVAS_CSS: &str = "position:absolute;left:0;top:0;width:100%;display:block;transform:translate3d(0,0,0);will-change:transform;pointer-events:auto;touch-action:pan-y pinch-zoom;outline:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none;-webkit-tap-highlight-color:transparent";
const OVERLAY_CANVAS_CSS: &str = "position:fixed;inset:0;width:100%;height:100%;display:block;touch-action:none;outline:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none;-webkit-tap-highlight-color:transparent;pointer-events:none";
const FULLSCREEN_CANVAS_CSS: &str = "position:fixed;inset:0;width:100%;height:100%;display:block;touch-action:none;outline:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none;-webkit-tap-highlight-color:transparent";

/// Inline scroll/overscroll longhands locked on `document.documentElement` and `document.body` for
/// full-window apps. Saved and restored per-longhand with priority (never via `cssText`) so
/// independent `overflow-x`/`overflow-y`, `!important` flags, and `:root` custom properties stay
/// intact. Only `overscroll-behavior-y` is locked; `overscroll-behavior-x` stays unlocked per #7153
/// so horizontal Back/Forward browser navigation continues to work.
const SCROLL_LOCK_PROPS: [(&str, &str); 3] = [
    ("overflow-x", "hidden"),
    ("overflow-y", "hidden"),
    ("overscroll-behavior-y", "none"),
];

const MARGIN_PROPS: [(&str, &str); 4] = [
    ("margin-top", "0"),
    ("margin-right", "0"),
    ("margin-bottom", "0"),
    ("margin-left", "0"),
];

type SavedProp = (String, String);

fn save_and_apply_props<const N: usize>(
    style: &web_sys::CssStyleDeclaration,
    props: [(&str, &str); N],
) -> [SavedProp; N] {
    let saved = props.map(|(name, _)| {
        (style.get_property_value(name).unwrap_or_default(), style.get_property_priority(name))
    });
    for (name, value) in props {
        style.set_property(name, value).ok();
    }
    saved
}

fn restore_props<const N: usize>(
    style: &web_sys::CssStyleDeclaration,
    props: [(&str, &str); N],
    saved: [SavedProp; N],
) {
    for ((name, _), (value, priority)) in props.into_iter().zip(saved) {
        if value.is_empty() {
            style.remove_property(name).ok();
        } else {
            style.set_property_with_priority(name, &value, &priority).ok();
        }
    }
}

/// Applies fixed full-viewport click-through overlay styling without locking scrolling or title.
pub(super) fn style_overlay_canvas(canvas: &web_sys::HtmlCanvasElement) {
    canvas.style().set_css_text(OVERLAY_CANVAS_CSS);
}

fn document_root(document: &web_sys::Document) -> Option<web_sys::HtmlElement> {
    wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(document.document_element()?).ok()
}

#[derive(Default)]
pub(super) struct Borrowed {
    canvas_style: Option<(web_sys::HtmlCanvasElement, String)>,
    canvas_attrs: Option<(web_sys::HtmlCanvasElement, [Option<String>; CANVAS_ATTRIBUTES.len()])>,
    root_scroll: Option<[SavedProp; SCROLL_LOCK_PROPS.len()]>,
    body_margin: Option<[SavedProp; MARGIN_PROPS.len()]>,
    body_scroll: Option<[SavedProp; SCROLL_LOCK_PROPS.len()]>,
    title: Option<String>,
}

/// The attributes Rune and winit set on a canvas.
const CANVAS_ATTRIBUTES: [&str; 7] = [
    "tabindex",
    "alt",
    "width",
    "height",
    "data-rune-canvas",
    "data-rune-cpu",
    "data-rune-fallback-height",
];

impl Borrowed {
    /// Remembers a canvas the page owns, before Rune styles it.
    pub(super) fn canvas(&mut self, canvas: &web_sys::HtmlCanvasElement) {
        let attributes = CANVAS_ATTRIBUTES.map(|name| canvas.get_attribute(name));
        self.canvas_style = Some((canvas.clone(), canvas.style().css_text()));
        self.canvas_attrs = Some((canvas.clone(), attributes));
    }

    /// Styles a document-flow canvas and saves `document.body`'s inline margin longhands and title.
    pub(super) fn style_document_canvas(&mut self, canvas: &web_sys::HtmlCanvasElement, title: &str) {
        // The browser scrolls the page over a canvas that is part of the document, not fixed
        // to the screen; the bridge clips and translates it to `page.top`.
        canvas.set_attribute("tabindex", "-1").ok();
        canvas.style().set_css_text(DOCUMENT_CANVAS_CSS);
        if let Some(document) = web_sys::window().and_then(|w| w.document()) {
            self.title = Some(document.title());
            document.set_title(title);
            if let Some(body) = document.body() {
                self.body_margin = Some(save_and_apply_props(&body.style(), MARGIN_PROPS));
            }
        }
    }

    /// Styles a full-viewport canvas and locks `document.documentElement` and `document.body`
    /// scroll/overscroll/margin longhands while saving prior values and priorities for exit.
    pub(super) fn style_fullscreen_canvas(&mut self, canvas: &web_sys::HtmlCanvasElement, title: &str) {
        // No border/padding: physical input and resize coordinates must match pixels.
        canvas.style().set_css_text(FULLSCREEN_CANVAS_CSS);
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
        self.title = Some(document.title());
        document.set_title(title);
        if let Some(root) = document_root(&document) {
            self.root_scroll = Some(save_and_apply_props(&root.style(), SCROLL_LOCK_PROPS));
        }
        if let Some(body) = document.body() {
            let style = body.style();
            self.body_margin = Some(save_and_apply_props(&style, MARGIN_PROPS));
            self.body_scroll = Some(save_and_apply_props(&style, SCROLL_LOCK_PROPS));
        }
    }

    /// Restores the borrowed canvas inline style, root/body longhands (with priorities), and
    /// document title while keeping canvas attributes (such as `data-rune-canvas`) until
    /// [`Self::give_back`]. Calling this before fatal `runegpufallback` dispatch ensures host
    /// fallback styles are never clobbered when the event loop exits.
    pub(super) fn give_back_styles(&mut self) {
        if let Some((canvas, css)) = self.canvas_style.take() {
            super::platform::clear_inline_canvas_style(&canvas);
            canvas.style().set_css_text(&css);
        }
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
        if let (Some(saved), Some(root)) = (self.root_scroll.take(), document_root(&document)) {
            restore_props(&root.style(), SCROLL_LOCK_PROPS, saved);
        }
        if let Some(body) = document.body() {
            let style = body.style();
            if let Some(saved) = self.body_margin.take() {
                restore_props(&style, MARGIN_PROPS, saved);
            }
            if let Some(saved) = self.body_scroll.take() {
                restore_props(&style, SCROLL_LOCK_PROPS, saved);
            }
        }
        if let Some(title) = self.title.take() {
            document.set_title(&title);
        }
    }

    pub(super) fn give_back(mut self) {
        if let Some((canvas, _)) = &self.canvas_attrs {
            super::platform::clear_inline_canvas_style(canvas);
        }
        self.give_back_styles();
        if let Some((canvas, attributes)) = self.canvas_attrs.take() {
            for (name, value) in CANVAS_ATTRIBUTES.into_iter().zip(attributes) {
                match value { Some(value) => canvas.set_attribute(name, &value).ok(), None => canvas.remove_attribute(name).ok() };
            }
        }
    }
}

impl super::Running {
    /// Checks whether an incoming `WindowEvent::Occluded(true)` on a live `App::web_document`
    /// canvas only reflects a stale `translate3d` band after a same-frame scroll jump (for example
    /// `history.back()` followed by `window.scrollTo` before the queued `scroll` event runs).
    ///
    /// When the document is still visible and the canvas sits wholly outside its own window's
    /// viewport, applies the live `window.scrollY`. Returns `true` when the band now needs to move
    /// so the caller keeps the surface and caches live and requests a catch-up redraw instead of
    /// entering `Occluded(true)`.
    pub(super) fn defer_document_band_occlusion(&mut self, window: &rune_window::window::Window) -> bool {
        use rune_window::platform::web::WindowExtWebSys as _;
        use super::web_math::document_band::{
            DocumentOcclusionInput, should_defer_document_occlusion, should_probe_document_scroll,
        };
        if !self.document
            || !self.presented
            || self.suspended
            || self.raf_wake.is_occluded()
            || matches!(self.draw, super::gpu::Draw::TerminalFailed)
        {
            return false;
        }
        // `rune-window` installs its `visibilitychange` listener before `platform.js`, so consult
        // the live `Document::hidden` flag alongside the cached visibility bit.
        let doc_hidden = self.is_doc_hidden() || self.owner_document().is_some_and(|d| d.hidden());
        let Some(canvas) = window.html_canvas() else { return false };
        let Some(win) = self.owner_window() else { return false };
        let Some(view_h) = win.inner_height().ok().and_then(|v| v.as_f64()) else { return false };
        let rect = canvas.get_bounding_client_rect();
        let rect_top = rect.y();
        let rect_bottom = rect_top + rect.height();
        if !should_probe_document_scroll(DocumentOcclusionInput {
            document: self.document,
            presented: self.presented,
            doc_hidden,
            suspended: self.suspended,
            already_occluded: self.raf_wake.is_occluded(),
            rect_top,
            rect_bottom,
            view_h,
        }) {
            return false;
        }
        let scroll_moved = win
            .scroll_y()
            .ok()
            .filter(|y| y.is_finite())
            .is_some_and(|y| self.apply_scroll(y as f32, window));
        let target_band = self.app.rt().page_offset();
        if !should_defer_document_occlusion(scroll_moved, self.band, target_band) {
            return false;
        }
        self.frame_touch.mark_full();
        true
    }

    /// Moves an already-occluded live `App::web_document` canvas to its current `page_offset()`
    /// without waiting for a frame, so `IntersectionObserver` can report it back in view once
    /// visible. Returns `true` if the DOM band moved and the reveal redraw was marked dirty.
    pub(super) fn sync_occluded_document_band(&mut self, window: &rune_window::window::Window) -> bool {
        let target_band = self.app.rt().page_offset();
        if !super::web_math::document_band::should_sync_occluded_band(
            self.document,
            self.presented,
            self.raf_wake.is_occluded(),
            self.band,
            target_band,
        ) {
            return false;
        }
        self.sync_band(window);
        self.frame_touch.mark_full();
        self.last_presented = None;
        self.note_covered_dirty();
        true
    }

    /// Samples live `window.scrollY` when a hidden `App::web_document` tab becomes visible while
    /// still marked occluded, repositioning the canvas if a scroll jump happened before its
    /// `scroll` event was delivered.
    pub(super) fn sync_occluded_document_scroll(&mut self, window: &rune_window::window::Window) {
        if !self.document || !self.presented || !self.raf_wake.is_occluded() {
            return;
        }
        if let Some(y) = self.owner_window().and_then(|w| w.scroll_y().ok()).filter(|y| y.is_finite()) {
            let _ = self.apply_scroll(y as f32, window);
        }
        let _ = self.sync_occluded_document_band(window);
    }
}
