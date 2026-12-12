//! Web multi-canvas island specifications ([`WebIsland`]) and lifecycle handles ([`IslandHandle`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::edit::KeyEvent;
use crate::el::{El, Tx};
use crate::runtime::Cx;

static NEXT_ISLAND_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) type OnIslandReady = Box<dyn FnMut(&crate::WindowHandle) + Send>;

pub(crate) struct IslandControl {
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    id: u64,
    canvas_id: String,
    mounted: AtomicBool,
    unmount_requested: AtomicBool,
    redraw_requested: AtomicBool,
    wake: Mutex<Option<crate::Waker>>,
}

impl IslandControl {
    pub(crate) fn new(canvas_id: String) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ISLAND_ID.fetch_add(1, Ordering::Relaxed),
            canvas_id,
            mounted: AtomicBool::new(false),
            unmount_requested: AtomicBool::new(false),
            redraw_requested: AtomicBool::new(false),
            wake: Mutex::new(None),
        })
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn canvas_id(&self) -> &str {
        &self.canvas_id
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn connect(&self, wake: crate::Waker) {
        *self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wake);
        if self.unmount_requested.load(Ordering::Acquire) || self.redraw_requested.load(Ordering::Acquire) {
            self.notify();
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn mark_mounted(&self, mounted: bool) {
        self.mounted.store(mounted, Ordering::Release);
    }

    pub(crate) fn is_mounted(&self) -> bool {
        self.mounted.load(Ordering::Acquire) && !self.unmount_requested.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn unmount_requested(&self) -> bool {
        self.unmount_requested.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn take_redraw_requested(&self) -> bool {
        self.redraw_requested.swap(false, Ordering::AcqRel)
    }

    fn notify(&self) {
        let wake = self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

#[cfg(target_arch = "wasm32")]
static NEXT_WEB_CANVAS_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(target_arch = "wasm32")]
thread_local! {
    static WEB_CANVASES: std::cell::RefCell<Vec<(u64, web_sys::HtmlCanvasElement)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Main-thread token for a `web_sys::HtmlCanvasElement` so [`WebIsland`] stays `Send + Sync`
/// (including under `wasm32` with `target_feature = "atomics"`) without any `unsafe` impls.
#[cfg(target_arch = "wasm32")]
pub(crate) struct WebCanvas(u64);

#[cfg(target_arch = "wasm32")]
impl WebCanvas {
    pub(crate) fn new(canvas: web_sys::HtmlCanvasElement) -> Self {
        let id = NEXT_WEB_CANVAS_ID.fetch_add(1, Ordering::Relaxed);
        WEB_CANVASES.with(|slot| slot.borrow_mut().push((id, canvas)));
        Self(id)
    }

    pub(crate) fn clone_element(&self) -> Option<web_sys::HtmlCanvasElement> {
        if self.0 == 0 {
            return None;
        }
        WEB_CANVASES.with(|slot| {
            slot.borrow()
                .iter()
                .find(|(id, _)| *id == self.0)
                .map(|(_, canvas)| canvas.clone())
        })
    }

    pub(crate) fn into_inner(mut self) -> Option<web_sys::HtmlCanvasElement> {
        let id = std::mem::replace(&mut self.0, 0);
        if id == 0 {
            return None;
        }
        WEB_CANVASES.with(|slot| {
            let mut list = slot.borrow_mut();
            list.iter()
                .position(|(k, _)| *k == id)
                .map(|pos| list.swap_remove(pos).1)
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for WebCanvas {
    fn drop(&mut self) {
        let id = std::mem::replace(&mut self.0, 0);
        if id == 0 {
            return;
        }
        WEB_CANVASES.with(|slot| {
            let mut list = slot.borrow_mut();
            if let Some(pos) = list.iter().position(|(k, _)| *k == id) {
                list.swap_remove(pos);
            }
        });
    }
}

/// Handle to a web island mounted into a `<canvas>` element on the DOM page.
///
/// Returned by [`crate::App::web_island`], [`crate::App::web_island_with`],
/// [`crate::AppHandle::mount_web_island`], and (on `wasm32`) `rune::web::mount_island` /
/// `rune::web::mount_canvas`.
/// Calling [`IslandHandle::unmount`] tears down only this island—releasing its DOM listeners,
/// `ResizeObserver`, animation wakes, canvas surface, and `[data-rune-a11y]` mirror—without
/// affecting sibling islands mounted on the same page.
#[derive(Clone)]
pub struct IslandHandle {
    pub(crate) inner: Arc<IslandControl>,
}

impl std::fmt::Debug for IslandHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IslandHandle")
            .field("canvas_id", &self.inner.canvas_id)
            .field("mounted", &self.is_mounted())
            .finish()
    }
}

impl IslandHandle {
    pub(crate) fn new(canvas_id: impl Into<String>) -> Self {
        Self {
            inner: IslandControl::new(canvas_id.into()),
        }
    }

    /// The HTML `id` of the `<canvas>` element this island mounts into.
    pub fn canvas_id(&self) -> &str {
        self.inner.canvas_id()
    }

    /// Whether this island is currently mounted and has not been asked to unmount.
    pub fn is_mounted(&self) -> bool {
        self.inner.is_mounted()
    }

    /// Schedules a redraw on this island's canvas without disturbing sibling islands.
    pub fn request_redraw(&self) {
        if self.inner.unmount_requested.load(Ordering::Acquire) {
            return;
        }
        self.inner.redraw_requested.store(true, Ordering::Release);
        self.inner.notify();
    }

    /// Unmounts this island from its `<canvas>`, releasing its listeners, `ResizeObserver`,
    /// frame wakes, surface, and `[data-rune-a11y]` mirror while leaving sibling islands alive.
    /// Safe to call multiple times or before the island finishes mounting.
    pub fn unmount(&self) {
        self.inner.mounted.store(false, Ordering::Release);
        if !self.inner.unmount_requested.swap(true, Ordering::AcqRel) {
            self.inner.notify();
        }
    }
}

/// Configuration for an additional web canvas island that shares state `S` with its owning
/// [`crate::App<S>`].
///
/// Mutating `S` from any shared-state island (or through [`crate::AppHandle::update`])
/// automatically marks every sibling island sharing `S` dirty and schedules its redraw.
/// Ignored on native targets.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub struct WebIsland<S> {
    pub(crate) canvas_id: String,
    #[cfg(target_arch = "wasm32")]
    pub(crate) canvas: Option<WebCanvas>,
    #[cfg(target_arch = "wasm32")]
    pub(crate) by_element: bool,
    pub(crate) view: fn(&S, &mut Cx<S>) -> El,
    pub(crate) size: (f32, f32),
    pub(crate) fit_content_height: bool,
    pub(crate) transparent: bool,
    pub(crate) click_through_empty: bool,
    pub(crate) preserve_host_focus: bool,
    pub(crate) on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_ready: Option<OnIslandReady>,
}

impl<S: 'static> WebIsland<S> {
    /// Creates an inline web island that renders `view` into `<canvas id="canvas_id">` while
    /// sharing state `S` with its owning [`crate::App<S>`].
    pub fn new(canvas_id: impl Into<String>, view: fn(&S, &mut Cx<S>) -> El) -> Self {
        Self {
            canvas_id: canvas_id.into(),
            #[cfg(target_arch = "wasm32")]
            canvas: None,
            #[cfg(target_arch = "wasm32")]
            by_element: false,
            view,
            size: (640.0, 480.0),
            fit_content_height: false,
            transparent: false,
            click_through_empty: false,
            preserve_host_focus: false,
            on_key: None,
            on_focus: None,
            on_ready: None,
        }
    }

    /// Creates an inline web island that renders `view` directly into `canvas` while sharing state
    /// `S` with its owning [`crate::App<S>`].
    ///
    /// Works with canvases inside closed `ShadowRoot`s, canvases without an HTML `id`, and
    /// multiple Web Components reusing the same local `id`.
    #[cfg(target_arch = "wasm32")]
    pub fn from_canvas(canvas: web_sys::HtmlCanvasElement, view: fn(&S, &mut Cx<S>) -> El) -> Self {
        let canvas_id = canvas.id();
        Self {
            canvas_id,
            canvas: Some(WebCanvas::new(canvas)),
            by_element: true,
            view,
            size: (640.0, 480.0),
            fit_content_height: false,
            transparent: false,
            click_through_empty: false,
            preserve_host_focus: false,
            on_key: None,
            on_focus: None,
            on_ready: None,
        }
    }

    /// The HTML `id` of the `<canvas>` element this island targets.
    pub fn canvas_id(&self) -> &str {
        &self.canvas_id
    }

    /// Fallback logical size `(width, height)` in CSS points when CSS does not size the canvas.
    pub fn size(mut self, size: (f32, f32)) -> Self {
        self.size = size;
        self
    }

    /// Size the island's `<canvas>` height to its content, like [`crate::App::fit_content_height`].
    pub fn fit_content_height(mut self) -> Self {
        self.fit_content_height = true;
        self
    }

    /// Composite the island's canvas transparently over the page.
    pub fn transparent(mut self, transparent: bool) -> Self {
        self.transparent = transparent;
        self
    }

    /// Pass pointer clicks, hovers, and wheel events over empty or transparent regions of this
    /// island's canvas through to underlying host DOM elements (see
    /// [`crate::App::click_through_empty`]). Defaults to `false`.
    pub fn click_through_empty(mut self, enabled: bool) -> Self {
        self.click_through_empty = enabled;
        self
    }

    /// Prevent this island's canvas from forcibly claiming keyboard focus from the host page on
    /// mount, redraws, or non-focusing pointer clicks (see [`crate::App::preserve_host_focus`]).
    /// Defaults to `false`.
    pub fn preserve_host_focus(mut self, enabled: bool) -> Self {
        self.preserve_host_focus = enabled;
        self
    }

    /// Unhandled key callback scoped to this island's canvas focus.
    pub fn on_key(mut self, f: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.on_key = Some(f);
        self
    }

    /// Focus callback scoped to this island's canvas.
    pub fn on_focus(mut self, f: fn(&mut S, bool, &mut Tx)) -> Self {
        self.on_focus = Some(f);
        self
    }

    /// Callback run once after this island presents its first frame.
    pub fn on_ready(mut self, f: impl FnMut(&crate::WindowHandle) + Send + 'static) -> Self {
        self.on_ready = Some(Box::new(f));
        self
    }
}
