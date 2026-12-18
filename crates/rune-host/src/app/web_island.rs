//! Web multi-canvas island specifications ([`WebIsland`]) and lifecycle handles ([`IslandHandle`]).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::edit::KeyEvent;
use crate::el::{El, Tx};
use crate::runtime::Cx;

static NEXT_ISLAND_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)] pub type OnIslandReady = Box<dyn FnMut(&crate::WindowHandle) + Send>;
#[doc(hidden)] pub type OnIslandFrameDrawn<S> = Box<dyn FnMut(&crate::Runtime<S>) + Send>;
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnIslandFrameEncoded = Box<dyn FnMut(&crate::FrameEncoded) + Send>;
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnIslandFrameStage =
    (Option<crate::FrameGate>, Box<dyn FnMut(&crate::FrameStageEvent) + Send>);
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnIslandFrameObservation =
    (crate::FrameGate, Box<dyn FnMut(crate::FrameObservation<'_>) + Send>);
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnIslandWindowPointer = crate::window::spec::options::SharedSendWindowPointer;

struct IslandPointerSlot {
    key: usize,
    hook: OnIslandWindowPointer,
    has_user_obs: bool,
}

static ISLAND_POINTER_HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);
static ISLAND_POINTER_HOOKS: Mutex<Vec<IslandPointerSlot>> = Mutex::new(Vec::new());

struct IslandPointerGuard(Arc<AtomicUsize>);

impl Drop for IslandPointerGuard {
    fn drop(&mut self) {
        let key = self.0.swap(0, Ordering::AcqRel);
        if key != 0 {
            drop(remove_island_pointer_hook(key));
        }
    }
}

#[allow(clippy::type_complexity)]
fn obs_box_key(cb: &(dyn for<'a> FnMut(crate::FrameObservation<'a>) + Send)) -> usize {
    std::ptr::from_ref(cb).cast::<()>().addr()
}

fn remove_island_pointer_hook(key: usize) -> Option<IslandPointerSlot> {
    if ISLAND_POINTER_HOOK_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let mut hooks = crate::sync::lock_unpoisoned(&ISLAND_POINTER_HOOKS);
    let pos = hooks.iter().position(|slot| slot.key == key)?;
    let slot = hooks.swap_remove(pos);
    ISLAND_POINTER_HOOK_COUNT.fetch_sub(1, Ordering::Release);
    Some(slot)
}
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type RedrawKey<S> = Box<dyn Fn(&S) -> u64 + Send>;

#[doc(hidden)] pub struct IslandControl {
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub id: u64,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub owner_app_id: AtomicU64,
    #[doc(hidden)] pub canvas_id: String,
    #[doc(hidden)] pub mounted: AtomicBool,
    #[doc(hidden)] pub unmount_requested: AtomicBool,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub closed: AtomicBool,
    #[doc(hidden)] pub redraw_requested: AtomicBool,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub release_surface_buffers: AtomicBool,
    #[doc(hidden)] pub wake: Mutex<Option<crate::Waker>>,
    #[doc(hidden)] pub error: Mutex<Option<String>>,
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub on_purge: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl IslandControl {
    #[doc(hidden)] pub fn new(canvas_id: String) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ISLAND_ID.fetch_add(1, Ordering::Relaxed),
            owner_app_id: AtomicU64::new(0),
            canvas_id,
            mounted: AtomicBool::new(false),
            unmount_requested: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            redraw_requested: AtomicBool::new(false),
            release_surface_buffers: AtomicBool::new(false),
            wake: Mutex::new(None),
            error: Mutex::new(None),
            on_purge: Mutex::new(None),
        })
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn id(&self) -> u64 {
        self.id
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn bind_owner_app(&self, app_id: u64) {
        self.owner_app_id.store(app_id, Ordering::Release);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn owner_app_id(&self) -> u64 {
        self.owner_app_id.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.unmount_requested.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn set_purge(&self, purge: Box<dyn FnOnce() + Send>) {
        if self.is_closed() {
            purge();
            return;
        }
        let prev = {
            let mut slot = crate::sync::lock_unpoisoned(&self.on_purge);
            if self.is_closed() {
                drop(slot);
                purge();
                return;
            }
            slot.replace(purge)
        };
        drop(prev);
    }

    #[doc(hidden)] pub fn run_purge(&self) {
        let purge = crate::sync::lock_unpoisoned(&self.on_purge).take();
        if let Some(purge) = purge {
            purge();
        }
    }

    #[doc(hidden)] pub fn canvas_id(&self) -> &str {
        &self.canvas_id
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn connect(&self, wake: crate::Waker) {
        *self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wake);
        if self.unmount_requested.load(Ordering::Acquire) || self.redraw_requested.load(Ordering::Acquire) {
            self.notify();
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn mark_mounted(&self, mounted: bool) {
        if mounted {
            *crate::sync::lock_unpoisoned(&self.error) = None;
            self.mounted.store(true, Ordering::Release);
        } else {
            *self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.mounted.store(false, Ordering::Release);
            self.closed.store(true, Ordering::Release);
            self.release_surface_buffers.store(false, Ordering::Release);
            #[cfg(target_arch = "wasm32")]
            canvas_slot::release_direct_canvases_for_island(self.id);
            self.run_purge();
        }
    }

    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn fail(&self, err: impl Into<String>) {
        *crate::sync::lock_unpoisoned(&self.error) = Some(err.into());
        *self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.mounted.store(false, Ordering::Release);
        self.closed.store(true, Ordering::Release);
        self.release_surface_buffers.store(false, Ordering::Release);
        #[cfg(target_arch = "wasm32")]
        canvas_slot::release_direct_canvases_for_island(self.id);
        self.run_purge();
    }

    #[doc(hidden)] pub fn mount_error(&self) -> Option<String> {
        crate::sync::lock_unpoisoned(&self.error).clone()
    }

    #[doc(hidden)] pub fn is_mounted(&self) -> bool {
        self.mounted.load(Ordering::Acquire) && !self.unmount_requested.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn unmount_requested(&self) -> bool {
        self.unmount_requested.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_redraw_requested(&self) -> bool {
        self.redraw_requested.swap(false, Ordering::AcqRel)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_release_surface_buffers(&self) -> bool {
        self.release_surface_buffers.swap(false, Ordering::AcqRel)
    }

    #[doc(hidden)] pub fn notify(&self) {
        let wake = self.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// Handle to a web island mounted into a `<canvas>` element on the DOM page.
///
/// Returned by [`crate::App::web_island`], [`crate::App::web_island_with`],
/// [`crate::AppHandle::mount_web_island`], and (on `wasm32`) `rune::web::mount_island`.
/// Calling [`IslandHandle::unmount`] tears down only this island—releasing its DOM listeners,
/// `ResizeObserver`, animation wakes, canvas surface, and `[data-rune-a11y]` mirror—without
/// affecting sibling islands mounted on the same page.
#[derive(Clone)]
pub struct IslandHandle {
    #[doc(hidden)] pub inner: Arc<IslandControl>,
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
    #[doc(hidden)] pub fn new(canvas_id: impl Into<String>) -> Self {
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

    /// Why this island failed to mount (for example, an unsupported app mode, a missing or
    /// duplicate `<canvas id="…">`, or window creation failure), if mounting failed.
    pub fn mount_error(&self) -> Option<String> {
        self.inner.mount_error()
    }

    /// Schedules a redraw on this island's canvas without disturbing sibling islands.
    pub fn request_redraw(&self) {
        if self.inner.unmount_requested.load(Ordering::Acquire) {
            return;
        }
        self.inner.redraw_requested.store(true, Ordering::Release);
        self.inner.notify();
    }

    /// Samples this web island's memory footprint on demand (GPU resources, configured canvas
    /// surface, per-island CPU runtime estimate, and sharing flags).
    ///
    /// App-wide shared resources (`IslandMemory::shared`) are reported once on
    /// [`crate::AppHandle::memory`] and omitted (`None`) here so summing the primary app and its
    /// sibling islands never double-counts. Returns `None` on native targets, before this island
    /// mounts, or after [`Self::unmount`]. Costs nothing on frames where it is not called. If
    /// called re-entrantly while a frame is actively drawing, falls back to the last published
    /// snapshot (if any).
    pub fn memory(&self) -> Option<super::IslandMemory> {
        #[cfg(target_arch = "wasm32")]
        {
            if !self.is_mounted() {
                return None;
            }
            crate::platform::target_hooks::web_sample_island_memory(self.inner.id())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            None
        }
    }

    /// Requests an immediate WebGPU swap-buffer release on this web island's canvas.
    ///
    /// When the island is visible and currently holds multiple swap-chain buffers on a WebGPU
    /// surface, Rune schedules a single uncapped `requestAnimationFrame` that synchronously
    /// unconfigures, reconfigures, and repaints the canvas to drop spare swap buffers. When the
    /// island is already hidden, occluded, or zero-sized, its WebGPU surface is unconfigured
    /// directly without scheduling `requestAnimationFrame`. Safe no-op on native targets, before
    /// mount, after [`Self::unmount`], on WebGL2 or CPU 2D canvases, on single-buffer surfaces, or
    /// when `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` disables release.
    pub fn release_surface_buffers(&self) {
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        {
            if !self.is_mounted() || self.inner.is_closed() {
                return;
            }
            self.inner.release_surface_buffers.store(true, Ordering::Release);
            if self.inner.is_closed() {
                self.inner.release_surface_buffers.store(false, Ordering::Release);
                return;
            }
            self.inner.notify();
        }
    }

    /// Unmounts this island from its `<canvas>`, releasing its listeners, `ResizeObserver`,
    /// frame wakes, surface, and `[data-rune-a11y]` mirror while leaving sibling islands alive.
    /// Safe to call multiple times or before the island finishes mounting.
    pub fn unmount(&self) {
        self.inner.mounted.store(false, Ordering::Release);
        self.inner.closed.store(true, Ordering::Release);
        self.inner.release_surface_buffers.store(false, Ordering::Release);
        let first = !self.inner.unmount_requested.swap(true, Ordering::AcqRel);
        self.inner.run_purge();
        if first {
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
/// Threshold of unowned (`owner == 0`) direct-canvas registrations before scanning and pruning
/// disconnected canvases (since `WebIsland` omits `Drop` to preserve partial-move destructuring).
/// Live connected canvases are never evicted.
#[doc(hidden)] pub const UNOWNED_CANVAS_PRUNE_THRESHOLD: usize = 64;

/// Prunes unowned (`owner == 0`) direct-canvas slots whose canvas is no longer connected once the
/// unowned count reaches [`UNOWNED_CANVAS_PRUNE_THRESHOLD`]. Owned slots (`owner != 0`) and live
/// connected unowned slots are always preserved so creating 65+ `WebIsland::from_canvas` values
/// before mounting keeps every registration valid.
#[doc(hidden)] pub fn prune_disconnected_unowned_slots<T>(
    slots: &mut Vec<(u64, u64, T)>,
    is_connected: impl Fn(&T) -> bool,
) {
    if slots.iter().filter(|(_, owner, _)| *owner == 0).count() >= UNOWNED_CANVAS_PRUNE_THRESHOLD {
        slots.retain(|(_, owner, canvas)| *owner != 0 || is_connected(canvas));
    }
}

#[cfg(target_arch = "wasm32")]
mod canvas_slot {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};

    const PREFIX: &str = "\0rune-canvas:";
    const ISLAND_OWNER_BIT: u64 = 1 << 63;

    static NEXT_CANVAS_SLOT: AtomicU64 = AtomicU64::new(1);

    thread_local! {
        static CANVAS_SLOTS: RefCell<Vec<(u64, u64, web_sys::HtmlCanvasElement)>> =
            const { RefCell::new(Vec::new()) };
    }

    fn parse(raw: &str) -> Option<(u64, &str)> {
        let rest = raw.strip_prefix(PREFIX)?;
        let (id_str, display) = rest.split_once(':')?;
        Some((id_str.parse::<u64>().ok()?, display))
    }

    #[doc(hidden)] pub fn is_direct_canvas(raw: &str) -> bool {
        parse(raw).is_some()
    }

    #[doc(hidden)] pub fn display_canvas_id(raw: &str) -> &str {
        parse(raw).map_or(raw, |(_, display)| display)
    }

    #[doc(hidden)] pub fn encode_direct_canvas(canvas: web_sys::HtmlCanvasElement, owner: u64) -> String {
        let id = NEXT_CANVAS_SLOT.fetch_add(1, Ordering::Relaxed);
        let display = canvas.id();
        CANVAS_SLOTS.with_borrow_mut(|slots| {
            if owner == 0 {
                super::prune_disconnected_unowned_slots(slots, |c| c.is_connected());
            }
            slots.push((id, owner, canvas));
        });
        format!("{PREFIX}{id}:{display}")
    }

    #[doc(hidden)] pub fn peek_direct_canvas(raw: &str) -> Option<web_sys::HtmlCanvasElement> {
        let (id, _) = parse(raw)?;
        CANVAS_SLOTS
            .try_with(|cell| {
                let slots = cell.try_borrow().ok()?;
                slots.iter().find(|(k, _, _)| *k == id).map(|(_, _, c)| c.clone())
            })
            .ok()
            .flatten()
    }

    #[doc(hidden)] pub fn take_direct_canvas(raw: &str) -> Option<web_sys::HtmlCanvasElement> {
        let (id, _) = parse(raw)?;
        CANVAS_SLOTS
            .try_with(|cell| {
                let mut slots = cell.try_borrow_mut().ok()?;
                let pos = slots.iter().position(|(k, _, _)| *k == id)?;
                Some(slots.swap_remove(pos).2)
            })
            .ok()
            .flatten()
    }

    #[doc(hidden)] pub fn rebind_direct_canvas_to_island(raw: &str, island_id: u64) {
        let Some((id, _)) = parse(raw) else { return };
        let new_owner = island_id | ISLAND_OWNER_BIT;
        let _res = CANVAS_SLOTS.try_with(|cell| {
            if let Ok(mut slots) = cell.try_borrow_mut()
                && let Some(entry) = slots.iter_mut().find(|(k, _, _)| *k == id)
            {
                entry.1 = new_owner;
            }
        });
    }

    #[doc(hidden)] pub fn release_direct_canvas(raw: &str) {
        drop(take_direct_canvas(raw));
    }

    #[doc(hidden)] pub fn release_direct_canvases_for_owner(owner: u64) {
        if owner == 0 {
            return;
        }
        let _res = CANVAS_SLOTS.try_with(|cell| {
            if let Ok(mut slots) = cell.try_borrow_mut() {
                slots.retain(|(_, o, _)| *o != owner);
            }
        });
    }

    #[doc(hidden)] pub fn release_direct_canvases_for_island(island_id: u64) {
        release_direct_canvases_for_owner(island_id | ISLAND_OWNER_BIT);
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for IslandControl {
    fn drop(&mut self) {
        canvas_slot::release_direct_canvases_for_island(self.id);
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use canvas_slot::{
    display_canvas_id, encode_direct_canvas, is_direct_canvas, peek_direct_canvas,
    rebind_direct_canvas_to_island, release_direct_canvas, release_direct_canvases_for_owner,
    take_direct_canvas,
};

#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
pub struct WebIsland<S: 'static> {
    #[doc(hidden)] pub canvas_id: String,
    #[doc(hidden)] pub view: fn(&S, &mut Cx<S>) -> El,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub fit_content_height: bool,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub cpu_first: Option<crate::CpuFirst>,
    #[doc(hidden)] pub web_idle_surface_reconfigure: Option<Option<std::time::Duration>>,
    #[doc(hidden)] pub click_through_empty: bool,
    #[doc(hidden)] pub preserve_host_focus: bool,
    #[doc(hidden)] pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_focus_exit: Option<fn(&mut S, crate::FocusExit, &mut Tx)>,
    #[doc(hidden)] pub on_ready: Option<OnIslandReady>,
    #[doc(hidden)] pub on_frame_drawn: Option<OnIslandFrameDrawn<S>>,
    #[doc(hidden)] pub on_frame_encoded: Option<OnIslandFrameEncoded>,
    #[doc(hidden)] pub on_frame_stage: Option<OnIslandFrameStage>,
    #[doc(hidden)] pub on_frame_observation: Option<OnIslandFrameObservation>,
    #[doc(hidden)] pub redraw_key: Option<RedrawKey<S>>,
}

impl<S: 'static> WebIsland<S> {
    /// Creates an inline web island that renders `view` into `<canvas id="canvas_id">` while
    /// sharing state `S` with its owning [`crate::App<S>`].
    pub fn new(canvas_id: impl Into<String>, view: fn(&S, &mut Cx<S>) -> El) -> Self {
        super::ensure_host_hooks();
        Self {
            canvas_id: canvas_id.into(),
            view,
            size: (640.0, 480.0),
            fit_content_height: false,
            transparent: false,
            cpu_first: None,
            web_idle_surface_reconfigure: None,
            click_through_empty: false,
            preserve_host_focus: false,
            on_key: None,
            on_focus: None,
            on_focus_exit: None,
            on_ready: None,
            on_frame_drawn: None,
            on_frame_encoded: None,
            on_frame_stage: None,
            on_frame_observation: None,
            redraw_key: None,
        }
    }

    /// Creates an inline web island that renders `view` directly into `canvas` while sharing state
    /// `S` with its owning [`crate::App<S>`]. Use this for anonymous canvases or canvases inside
    /// closed shadow roots where ID lookup cannot reach them.
    #[cfg(target_arch = "wasm32")]
    pub fn from_canvas(
        canvas: web_sys::HtmlCanvasElement,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self::new(canvas_slot::encode_direct_canvas(canvas, 0), view)
    }

    /// The HTML `id` of the `<canvas>` element this island targets.
    pub fn canvas_id(&self) -> &str {
        #[cfg(target_arch = "wasm32")]
        {
            canvas_slot::display_canvas_id(&self.canvas_id)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            &self.canvas_id
        }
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

    /// Controls whether this island uses Rune's CPU 2D canvas renderer ([`crate::CpuFirst::Only`])
    /// instead of starting on WebGPU/WebGL2.
    ///
    /// When unset, inherits the owning [`crate::App`]'s [`crate::App::cpu_first`] setting;
    /// `globalThis.RUNE_CPU_FIRST` overrides both without a rebuild. Because HTML permanently locks
    /// a `<canvas>` to its first context type (`2d` vs `webgpu`/`webgl2`) and `2d` `alpha` mode,
    /// remounting an island with a different renderer or transparency mode requires a fresh
    /// `<canvas>` element. Requires the default-on `cpu-boot` feature on `rune`; without it, the
    /// island starts on the GPU and explicit CPU-first requests warn once per process.
    pub fn cpu_first(mut self, mode: crate::CpuFirst) -> Self {
        self.cpu_first = Some(mode);
        self
    }

    /// Overrides the owning [`crate::App`]'s [`crate::App::web_idle_surface_reconfigure`] idle
    /// WebGPU swap-buffer reclaim delay for this island.
    ///
    /// When unset (the default), inherits the owning app's setting. Automatic idle reconfiguration
    /// runs only while the window is focused and visible (never on `window.blur`), while hiding or
    /// occluding the tab unconfigures immediately. Pass `Some(duration)` to set a custom idle
    /// delay, or `None` (or `Some(Duration::ZERO)`) to opt this island out of automatic idle
    /// reconfiguration while keeping [`IslandHandle::release_surface_buffers`] available. Ignored
    /// on WebGL2, CPU 2D canvases, and native targets.
    pub fn web_idle_surface_reconfigure(mut self, after: Option<std::time::Duration>) -> Self {
        self.web_idle_surface_reconfigure = Some(after.filter(|d| !d.is_zero()));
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

    /// Focus-exit callback scoped to this island's canvas under [`Self::preserve_host_focus`]
    /// (see [`crate::App::on_focus_exit`]).
    pub fn on_focus_exit(mut self, f: fn(&mut S, crate::FocusExit, &mut Tx)) -> Self {
        self.on_focus_exit = Some(f);
        self
    }

    /// Callback run once after this island presents its first frame.
    pub fn on_ready(mut self, f: impl FnMut(&crate::WindowHandle) + Send + 'static) -> Self {
        self.on_ready = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each drawn frame of this island with its runtime
    /// (`Runtime::window_key` identifies this island's `canvas_id`), like
    /// [`crate::App::on_frame_drawn`].
    pub fn on_frame_drawn(mut self, f: impl FnMut(&crate::Runtime<S>) + Send + 'static) -> Self {
        self.on_frame_drawn = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each drawn frame of this island with its frame report
    /// (`FrameEncoded::window` identifies this island's `canvas_id`), like
    /// [`crate::App::on_frame_encoded`].
    pub fn on_frame_encoded(
        mut self,
        f: impl FnMut(&crate::FrameEncoded) + Send + 'static,
    ) -> Self {
        self.on_frame_encoded = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread at each CPU wall-time stage boundary of this island's startup and
    /// frames (`FrameStageEvent::window` identifies this island's `canvas_id`), like
    /// [`crate::App::on_frame_stage`].
    ///
    /// Replaces any prior `on_frame_stage` or `on_frame_stage_when` callback on this island
    /// without affecting [`Self::on_frame_observation_when`].
    pub fn on_frame_stage(
        mut self,
        f: impl FnMut(&crate::FrameStageEvent) + Send + 'static,
    ) -> Self {
        self.on_frame_stage = Some((None, Box::new(f)));
        self
    }

    /// Like [`Self::on_frame_stage`], but only activates when `gate` is enabled at scope entry,
    /// like [`crate::App::on_frame_stage_when`].
    ///
    /// Replaces any prior `on_frame_stage` or `on_frame_stage_when` callback on this island
    /// without affecting [`Self::on_frame_observation_when`].
    pub fn on_frame_stage_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(&crate::FrameStageEvent) + Send + 'static,
    ) -> Self {
        self.on_frame_stage = Some((Some(gate), Box::new(f)));
        self
    }

    /// Runs on the UI thread for both stage boundaries and finished frame reports of this island
    /// whenever `gate` is enabled at redraw entry, like
    /// [`crate::App::on_frame_observation_when`].
    ///
    /// Keeps any independent [`Self::on_frame_encoded`] / [`Self::on_frame_stage`] callbacks on
    /// this island unaffected.
    pub fn on_frame_observation_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(crate::FrameObservation<'_>) + Send + 'static,
    ) -> Self {
        let existing_ptr = self
            .on_frame_observation
            .as_ref()
            .and_then(|(_, cb)| remove_island_pointer_hook(obs_box_key(cb.as_ref())))
            .map(|slot| slot.hook);
        self.on_frame_observation = Some((gate, Box::new(f)));
        if let Some(hook) = existing_ptr {
            self.attach_window_pointer_hook(hook);
        }
        self
    }

    /// Runs on the UI thread after Rune dispatches a pointer or scroll interaction on this island
    /// (`WindowPointerEvent::window` identifies this island's `canvas_id`), like
    /// [`crate::App::on_window_pointer`].
    pub fn on_window_pointer(
        mut self,
        f: impl FnMut(&crate::WindowPointerEvent) + Send + 'static,
    ) -> Self {
        self.attach_window_pointer_hook(Arc::new(Mutex::new(f)) as OnIslandWindowPointer);
        self
    }

    fn attach_window_pointer_hook(&mut self, hook: OnIslandWindowPointer) {
        if ISLAND_POINTER_HOOK_COUNT.load(Ordering::Acquire) != 0
            && let Some((_, cb)) = self.on_frame_observation.as_ref()
        {
            let key = obs_box_key(cb.as_ref());
            let replaced = {
                let mut hooks = crate::sync::lock_unpoisoned(&ISLAND_POINTER_HOOKS);
                hooks
                    .iter_mut()
                    .find(|slot| slot.key == key)
                    .map(|slot| std::mem::replace(&mut slot.hook, Arc::clone(&hook)))
            };
            if let Some(old) = replaced {
                drop(old);
                return;
            }
        }
        let prev = self.on_frame_observation.take();
        let has_user_obs = prev.is_some();
        let (gate, mut user_cb) = match prev {
            Some((gate, cb)) => (gate, Some(cb)),
            None => (crate::FrameGate::new(false), None),
        };
        let key_slot = Arc::new(AtomicUsize::new(0));
        let guard = IslandPointerGuard(Arc::clone(&key_slot));
        let boxed: Box<dyn FnMut(crate::FrameObservation<'_>) + Send> =
            Box::new(move |ev: crate::FrameObservation<'_>| {
                let _keep = &guard;
                if let Some(cb) = user_cb.as_mut() {
                    cb(ev);
                }
            });
        let key = obs_box_key(boxed.as_ref());
        {
            let mut hooks = crate::sync::lock_unpoisoned(&ISLAND_POINTER_HOOKS);
            hooks.push(IslandPointerSlot {
                key,
                hook,
                has_user_obs,
            });
            ISLAND_POINTER_HOOK_COUNT.fetch_add(1, Ordering::Release);
        }
        key_slot.store(key, Ordering::Release);
        self.on_frame_observation = Some((gate, boxed));
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn window_pointer_hook(&self) -> Option<OnIslandWindowPointer> {
        if ISLAND_POINTER_HOOK_COUNT.load(Ordering::Acquire) == 0 {
            return None;
        }
        let key = obs_box_key(self.on_frame_observation.as_ref()?.1.as_ref());
        let hooks = crate::sync::lock_unpoisoned(&ISLAND_POINTER_HOOKS);
        hooks
            .iter()
            .find(|slot| slot.key == key)
            .map(|slot| Arc::clone(&slot.hook))
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn has_window_pointer_hook(&self) -> bool {
        self.window_pointer_hook().is_some()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_frame_encoded(&mut self) -> Option<crate::frame::encoded::OnFrameEncoded> {
        self.on_frame_encoded.take().map(|mut f| {
            Box::new(move |e: &crate::FrameEncoded| f(e)) as crate::frame::encoded::OnFrameEncoded
        })
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn take_window_observability(&mut self) -> crate::frame::stage::WindowObservability {
        let on_frame_stage = self.on_frame_stage.take().map(|(gate, mut f)| {
            crate::frame::stage::StageRegistration {
                gate,
                hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
            }
        });
        let on_frame_observation = self.on_frame_observation.take().and_then(|(gate, mut f)| {
            if let Some(slot) = remove_island_pointer_hook(obs_box_key(f.as_ref()))
                && !slot.has_user_obs
            {
                return None;
            }
            Some(crate::frame::stage::ObservationRegistration {
                gate,
                hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
            })
        });
        crate::frame::stage::WindowObservability {
            on_frame_stage,
            on_frame_observation,
            ..Default::default()
        }
    }

    /// Redraw this island on shared-state changes only when the hashed value returned by `f`
    /// changes (selector-style).
    ///
    /// When configured, mutations to shared state `S` from sibling islands or
    /// [`crate::AppHandle::update`] skip invalidating and redrawing this island whenever `f(&S)`
    /// hashes to the same value it had at this island's last committed frame. Local input,
    /// resizes, animations, and explicit [`IslandHandle::request_redraw`] calls still redraw
    /// normally. When unset, any shared-state mutation re-evaluates the view and skips
    /// presentation when the drawn frame is unchanged.
    pub fn redraw_when<K: std::hash::Hash>(
        mut self,
        f: impl Fn(&S) -> K + Send + 'static,
    ) -> Self {
        self.redraw_key = Some(Box::new(move |s| crate::memo::hash_of(&f(s))));
        self
    }
}

/// Routing target for an incoming browser `WindowEvent` identified by its `WindowId`.
///
/// Distinguishes live sibling islands, the active primary window, and stale events arriving for a
/// closed island or retired primary window so stale events are never misrouted to the primary
/// canvas.
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown"), test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WebWindowEventTarget {
    Island,
    Primary,
    Stale,
}

/// Classifies an incoming browser `WindowEvent` by whether its `window_id` belongs to a live
/// sibling island, the active primary window, or a closed/stale window.
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn classify_web_window_event<Id: Copy + Eq>(
    is_live_island: bool,
    primary_window_id: Option<Id>,
    event_window_id: Id,
) -> WebWindowEventTarget {
    if is_live_island {
        WebWindowEventTarget::Island
    } else if primary_window_id == Some(event_window_id) {
        WebWindowEventTarget::Primary
    } else {
        WebWindowEventTarget::Stale
    }
}

impl<S: 'static> super::AppHandle<S> {
    /// Runs `f` on the UI thread against shared state `S` and a [`Tx`] scoped strictly to
    /// `island`, in call order.
    ///
    /// Unlike [`Self::update`], [`Tx`] operations such as [`Tx::focus`], [`Tx::focus_in`],
    /// [`Tx::focus_when_shown`], [`Tx::focus_next_in`], [`Tx::focus_previous_in`],
    /// [`Tx::blur`], [`Tx::scroll_into_view`], and [`Tx::announce`] target `island`'s own
    /// retained tree, focus state, and accessibility mirror without disturbing the primary canvas
    /// or sibling islands, and without stealing browser DOM focus from the host page. Mutating
    /// shared state `S` still fans out to sibling islands sharing `S`.
    ///
    /// Updates queued before `island` finishes mounting drain in FIFO order once `island` mounts.
    /// Ignored (dropping `f`) on native targets, after [`IslandHandle::unmount`], on mount
    /// failure, after the owning app closes, or when `island` belongs to a different
    /// [`crate::App`].
    pub fn update_island(
        &self,
        island: &IslandHandle,
        f: impl FnOnce(&mut S, &mut Tx) + Send + 'static,
    ) {
        self.update_island_if(island, move |s, tx| {
            f(s, tx);
            true
        });
    }

    /// Conditional variant of [`Self::update_island`] matching [`Self::update_if`]: `f` returns
    /// whether it changed shared state `S` that views read.
    ///
    /// Returning `false` skips dirtying sibling islands while still applying any [`Tx`] requests
    /// made on `island` (such as [`Tx::focus`], [`Tx::blur`], [`Tx::scroll_into_view`], or
    /// [`Tx::announce`]). Ignored (dropping `f`) on native targets, after
    /// [`IslandHandle::unmount`], on mount failure, after the owning app closes, or when `island`
    /// belongs to a different [`crate::App`].
    pub fn update_island_if(
        &self,
        island: &IslandHandle,
        f: impl FnOnce(&mut S, &mut Tx) -> bool + Send + 'static,
    ) {
        #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
        {
            self.shared.push_island_update(island, Box::new(f));
        }
        #[cfg(not(any(target_arch = "wasm32", test, feature = "test-hooks")))]
        {
            let _ = (island, f);
        }
    }
}
