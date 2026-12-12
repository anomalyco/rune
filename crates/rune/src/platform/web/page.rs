//! What a web app holds of the page while it runs, and gives back when it ends: the event loop
//! (winit allows one at a time), a canvas the page passed in, the body's style and the
//! document title. An app started while the running one is quitting starts once it has gone,
//! so a route can unmount Rune and mount it again in the same tick. Additional inline islands
//! attach onto the running page event loop without restarting it.
use std::{cell::RefCell, time::Duration};
use wasm_bindgen::JsCast;

type Quitting = Box<dyn Fn() -> bool>;
type Start = Box<dyn FnOnce() -> Result<(), String>>;
type AttachIsland = Box<dyn FnMut(super::islands::PendingIsland) -> Result<(), String>>;
type CanAttachInline = Box<dyn Fn(Option<&str>, Option<&web_sys::HtmlCanvasElement>, bool, bool) -> Result<bool, String>>;

struct ActiveHost {
    attach: AttachIsland,
    can_attach_inline: CanAttachInline,
}

#[derive(Default)]
struct Page {
    /// The running app's "a quit is on its way".
    live: Option<Quitting>,
    /// The app to start once the running one has gone.
    next: Option<(Quitting, Start)>,
    router: Option<std::rc::Rc<dyn Fn(&str) -> bool>>,
    url_wake: Option<winit::event_loop::EventLoopProxy<super::Wake>>,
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
pub(super) fn set_host(attach: AttachIsland, can_attach_inline: CanAttachInline) {
    PAGE.with_borrow_mut(|page| {
        page.host = Some(ActiveHost { attach, can_attach_inline });
    });
}

/// Checks whether an incoming `App::try_run()` can attach as an inline island on the currently
/// running non-quitting page host.
pub(super) fn can_attach_inline(
    canvas_id: Option<&str>,
    canvas: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
) -> Result<bool, String> {
    PAGE.with_borrow(|page| {
        if page.live.as_ref().is_none_or(|quitting| quitting()) {
            return Ok(false);
        }
        match page.host.as_ref() {
            Some(host) => (host.can_attach_inline)(canvas_id, canvas, embedded, document),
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
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = start() { super::error(&e, None, false, false); }
        });
    }
}

/// The running app's `App::same_tab_router`, which routed `href` when it returns true.
pub(super) fn route(href: &str) -> bool {
    let router = PAGE.with_borrow(|page| page.router.clone());
    router.is_some_and(|route| route(href))
}

/// Installs the active browser event-loop proxy used to schedule deferred URL sync passes when a
/// programmatic `push_url` / `replace_url` runs while a host's `Running` cell is borrowed.
pub(super) fn set_url_wake(proxy: winit::event_loop::EventLoopProxy<super::Wake>) {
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
    sync: impl Fn(&str) -> crate::platform::web_history::UrlSyncOutcome + 'static,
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

/// Latches `href` for deferred synchronization when a location event arrived while a host's
/// `Running` cell was already borrowed.
pub(super) fn defer_url_sync(href: &str) {
    let deferred = URL_SYNC.with(|hub| {
        crate::platform::web_history::UrlSyncHub::defer_cell(hub, href)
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

#[derive(Default)]
pub(super) struct Borrowed {
    canvas_style: Option<(web_sys::HtmlCanvasElement, String)>,
    canvas_attrs: Option<(web_sys::HtmlCanvasElement, [Option<String>; CANVAS_ATTRIBUTES.len()])>,
    body: Option<String>,
    title: Option<String>,
}

/// The attributes Rune and winit set on a canvas.
const CANVAS_ATTRIBUTES: [&str; 5] = ["tabindex", "alt", "width", "height", "data-rune-canvas"];

impl Borrowed {
    /// Remembers a canvas the page owns, before Rune styles it.
    pub(super) fn canvas(&mut self, canvas: &web_sys::HtmlCanvasElement) {
        let attributes = CANVAS_ATTRIBUTES.map(|name| canvas.get_attribute(name));
        self.canvas_style = Some((canvas.clone(), canvas.style().css_text()));
        self.canvas_attrs = Some((canvas.clone(), attributes));
    }

    /// Remembers the body's inline style and the title, before Rune takes over the viewport.
    pub(super) fn viewport(&mut self, document: &web_sys::Document) {
        self.body = document.body().map(|body| body.style().css_text());
        self.title = Some(document.title());
    }

    /// Restores the borrowed canvas inline style, body style, and document title while keeping
    /// canvas attributes (such as `data-rune-canvas`) until [`Self::give_back`]. Calling this
    /// before fatal `runegpufallback` dispatch ensures host fallback styles are never clobbered
    /// when the event loop exits.
    pub(super) fn give_back_styles(&mut self) {
        if let Some((canvas, css)) = self.canvas_style.take() {
            canvas.style().set_css_text(&css);
        }
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
        if let (Some(css), Some(body)) = (self.body.take(), document.body()) {
            body.style().set_css_text(&css);
        }
        if let Some(title) = self.title.take() {
            document.set_title(&title);
        }
    }

    pub(super) fn give_back(mut self) {
        self.give_back_styles();
        if let Some((canvas, attributes)) = self.canvas_attrs.take() {
            for (name, value) in CANVAS_ATTRIBUTES.into_iter().zip(attributes) {
                match value { Some(value) => canvas.set_attribute(name, &value).ok(), None => canvas.remove_attribute(name).ok() };
            }
        }
    }
}

/// Runs `f` once `delay` has passed, from the page's timer.
pub(super) fn after(delay: Duration, f: impl FnOnce() + 'static) {
    let callback = wasm_bindgen::closure::Closure::once_into_js(f);
    if let Some(window) = web_sys::window() {
        window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), delay.as_millis().min(i32::MAX as u128) as i32).ok();
    }
}

/// Yields one browser macrotask (`setTimeout(0)`), letting the browser paint and handle input
/// before the next synchronous step runs.
pub(super) async fn yield_turn() {
    sleep_turn(Duration::ZERO).await;
}

/// Waits `delay` on the browser's timer queue before resuming the async task.
pub(super) async fn sleep_turn(delay: Duration) {
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let Some(window) = web_sys::window() else {
            resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
            return;
        };
        let done = resolve.clone();
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
            done.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
        });
        if window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms).is_err() {
            resolve.call0(&wasm_bindgen::JsValue::UNDEFINED).ok();
        }
    });
    wasm_bindgen_futures::JsFuture::from(promise).await.ok();
}
