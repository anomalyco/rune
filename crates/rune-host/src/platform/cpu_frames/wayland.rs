//! Wayland: CPU frames in `wl_shm` buffers, attached to the `wl_surface` winit made, on winit's
//! own connection through a queue of ours (as `platform::activation` does).
//!
//! The buffers are slots of one memory file as big as three frames (sparse: a slot costs memory
//! once it's painted). A compositor may read a buffer until it says `release`, so a frame paints
//! into a buffer the compositor has let go of: the one shown last when the compositor copies
//! frames out at once (then nothing is copied here either), or another, which first takes from
//! the newest buffer what it missed (`Slots`). winit keeps the surface's scale and viewport; a
//! frame is always the window's size in device pixels, so every buffer attached is.

#![allow(unsafe_code)]

use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_wayland::backend::{Backend, ObjectId, WaylandError};
use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_buffer::{self, WlBuffer};
use rune_wayland::protocol::wl_registry::WlRegistry;
use rune_wayland::protocol::wl_shm::{self, WlShm};
use rune_wayland::protocol::wl_shm_pool::WlShmPool;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

use super::{Canvas, Put};

/// Buffers a window's frames turn over at most: the one on screen, the one the compositor is
/// about to take, and one to paint.
const SLOTS: usize = 3;
/// Rectangles a buffer is known to be missing, past which it takes the whole newest frame
/// (stored inline per slot with zero heap allocation).
#[doc(hidden)] pub const MISSED: usize = 32;
const _: () = assert!(MISSED <= u8::MAX as usize);
/// The global of a compositor with explicit synchronization: with it, a driver's swap chain puts
/// an object on the surface beside which no `wl_shm` buffer may be committed (`super`).
const SYNCOBJ: &str = "wp_linux_drm_syncobj_manager_v1";
/// Chunk size for background `MADV_POPULATE_WRITE` prefaulting. A multiple of standard Linux page
/// sizes (4 KiB, 16 KiB, 64 KiB) so each chunk after a page-aligned `mmap` base stays aligned while
/// keeping cancellation responsive on resize or close.
const TOUCH_CHUNK: usize = 256 * 1024;

#[doc(hidden)] pub struct Frames {
    liveness: std::sync::Arc<std::sync::atomic::AtomicBool>,
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm: WlShm,
    surface: WlSurface,
    format: wl_shm::Format,
    pool: Option<Pool>,
    /// Pools made so far: a `release` names the pool its buffer was in.
    made: u32,
    /// The compositor has explicit synchronization (`wp_linux_drm_syncobj_manager_v1`).
    explicit_sync: bool,
    dead: bool,
}

/// Buffers the compositor released since the last look: (pool, slot).
#[derive(Default)]
#[doc(hidden)] pub struct State {
    released: Vec<(u32, usize)>,
}

/// Shared ownership of a [`Pool`]'s `mmap` region so a detached `touch_first` worker keeps the
/// virtual address range alive until its last `madvise` call returns.
struct ShmMapping {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `ShmMapping` owns an OS-level `mmap` region not tied to any thread; `Pool` is the sole
// reader/writer of the mapped bytes while the background worker only calls `madvise` on the range.
unsafe impl Send for ShmMapping {}
// SAFETY: Shared references only expose `ptr` for `madvise(MADV_POPULATE_WRITE)` (which creates no
// Rust references and does not overwrite initialized bytes) and defer `munmap` until the last
// `Arc` drops.
unsafe impl Sync for ShmMapping {}

impl Drop for ShmMapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` come from a successful `libc::mmap` in `Frames::new_pool`, and
        // the final `Arc<ShmMapping>` is dropping so neither `Pool` slices nor `touch_first` can
        // access the range again.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

#[doc(hidden)] pub struct Pool {
    id: u32,
    pool: WlShmPool,
    map: Arc<ShmMapping>,
    touch_cancel: Arc<AtomicBool>,
    size: (u32, u32),
    stride: usize,
    buffers: Vec<WlBuffer>,
    slots: Slots,
    /// The slot `begin` handed out, until `present`.
    painting: Option<usize>,
    /// Set by `Frames::drop` when the foreign display connection has already failed.
    dead: bool,
}

/// Which of a pool's buffers the compositor holds, and what each lacks of the newest frame.
#[derive(Default)]
#[doc(hidden)] pub struct Slots {
    slots: Vec<Slot>,
    /// The slot that holds the newest frame.
    latest: Option<usize>,
}

#[doc(hidden)] pub struct Slot {
    busy: bool,
    stale: Stale,
}

/// Fixed-capacity inline list of missed damage rectangles for a Wayland [`Slot`].
#[derive(Clone, Copy, Eq)]
#[doc(hidden)] pub struct StaleRects {
    rects: [[u32; 4]; MISSED],
    len: u8,
}

impl StaleRects {
    #[doc(hidden)] pub const EMPTY: Self = Self {
        rects: [[0; 4]; MISSED],
        len: 0,
    };

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn from_slice(src: &[[u32; 4]]) -> Self {
        let mut out = Self::EMPTY;
        assert!(
            out.try_extend_from_slice(src),
            "exceeded inline StaleRects capacity ({MISSED})",
        );
        out
    }

    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[[u32; 4]] {
        &self.rects[..usize::from(self.len)]
    }

    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[doc(hidden)] pub fn try_extend_from_slice(&mut self, src: &[[u32; 4]]) -> bool {
        let cur = usize::from(self.len);
        let Some(next) = cur.checked_add(src.len()) else {
            return false;
        };
        if next > MISSED {
            return false;
        }
        self.rects[cur..next].copy_from_slice(src);
        self.len = next as u8;
        true
    }
}

impl PartialEq for StaleRects {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl std::fmt::Debug for StaleRects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

/// What a buffer lacks of the newest frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Stale {
    /// These rectangles (none: it is the newest frame).
    Rects(StaleRects),
    All,
}

/// How a picked slot comes to hold the newest frame before the next one paints over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Fill {
    /// It holds it.
    Kept,
    /// These rectangles from slot `from`.
    Rects { from: usize, rects: StaleRects },
    /// Everything from slot `from`.
    All { from: usize },
    /// No slot holds a frame: the painter paints every pixel.
    Unknown,
}

impl Slots {
    /// A slot the compositor doesn't hold (a new one while fewer than `SLOTS` exist), and how it
    /// gets the newest frame. None when the compositor holds them all.
    #[doc(hidden)] pub fn pick(&mut self) -> Option<(usize, Fill)> {
        // The newest first: free, it needs nothing copied.
        let free = self.latest.filter(|&i| !self.slots[i].busy).or_else(|| self.slots.iter().position(|s| !s.busy));
        let at = match free {
            Some(at) => at,
            None if self.slots.len() < SLOTS => {
                self.slots.push(Slot { busy: false, stale: Stale::All });
                self.slots.len() - 1
            }
            None => return None,
        };
        let fill = match (
            std::mem::replace(&mut self.slots[at].stale, Stale::Rects(StaleRects::EMPTY)),
            self.latest,
        ) {
            (_, None) => Fill::Unknown,
            (_, Some(from)) if from == at => Fill::Kept,
            (Stale::Rects(rects), Some(_)) if rects.is_empty() => Fill::Kept,
            (Stale::Rects(rects), Some(from)) => Fill::Rects { from, rects },
            (Stale::All, Some(from)) => Fill::All { from },
        };
        Some((at, fill))
    }

    /// Slot `at` was painted and committed, changing `put` of the frame before: the compositor
    /// holds it, it's the newest, and every other slot lacks what it changed.
    #[doc(hidden)] pub fn committed(&mut self, at: usize, put: Put<'_>) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if i == at {
                slot.busy = true;
                continue;
            }
            slot.stale = match (
                std::mem::replace(&mut slot.stale, Stale::All),
                put.present_rects(),
            ) {
                (Stale::Rects(mut missed), Some(rects)) => {
                    if missed.try_extend_from_slice(rects) {
                        Stale::Rects(missed)
                    } else {
                        Stale::All
                    }
                }
                _ => Stale::All,
            };
        }
        self.latest = Some(at);
    }

    /// Slot `at` was painted but nothing of it was sent: it's the newest all the same.
    #[doc(hidden)] pub fn painted(&mut self, at: usize) { self.latest = Some(at); }

    #[doc(hidden)] pub fn released(&mut self, at: usize) {
        if let Some(slot) = self.slots.get_mut(at) { slot.busy = false; }
    }

    /// No slot's pixels count as a frame any more.
    #[doc(hidden)] pub fn forget(&mut self) {
        self.latest = None;
        for slot in &mut self.slots { slot.stale = Stale::All; }
    }

    #[doc(hidden)] pub fn latest(&self) -> Option<usize> { self.latest }
}

/// `wl_shm` buffer format for a Wayland CPU-painted window: premultiplied ARGB8888 when alpha
/// is composited, opaque XRGB8888 otherwise. Both are mandatory in the core Wayland protocol.
#[doc(hidden)] pub const fn shm_format(alpha: bool) -> wl_shm::Format {
    if alpha { wl_shm::Format::Argb8888 } else { wl_shm::Format::Xrgb8888 }
}

/// Validated dimensions and byte sizes for a `wl_shm` 3-slot pool, checked before `memfd_create`
/// and `mmap` so an oversized frame exceeding `i32::MAX` bytes fails without leaking an `mmap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PoolLayout {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub stride: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub pool_size: i32,
}

#[doc(hidden)] pub fn pool_layout(size: (u32, u32)) -> Option<PoolLayout> {
    let (width, height) = (size.0.max(1), size.1.max(1));
    let stride = (width as usize).checked_mul(4)?;
    let len = stride.checked_mul(height as usize)?.checked_mul(SLOTS)?;
    let pool_size = i32::try_from(len).ok()?;
    Some(PoolLayout { size: (width, height), stride, len, pool_size })
}

/// Returns `true` when `err` indicates a fatal Wayland socket or protocol failure (anything other
/// than transient `WouldBlock` / `Interrupted` socket backpressure).
fn is_fatal_wayland_error(err: &WaylandError) -> bool {
    match err {
        WaylandError::Io(io) => !matches!(
            io.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ),
        WaylandError::Protocol(_) => true,
    }
}

/// Finalizes slot tracking after `wl_surface.commit()` and `conn.flush()`. Returns `false` when
/// flushing or the display backend hit a fatal error so failed presents neither mark the buffer
/// slot busy nor emit `RestEvent::Drew`.
#[doc(hidden)] pub fn finish_present(
    slots: &mut Slots,
    at: usize,
    put: Put<'_>,
    flush_err: Option<&WaylandError>,
    last_err: Option<&WaylandError>,
) -> bool {
    if flush_err.is_some_and(is_fatal_wayland_error) || last_err.is_some_and(is_fatal_wayland_error) {
        slots.painted(at);
        return false;
    }
    slots.committed(at, put);
    true
}

impl Frames {
    #[doc(hidden)] pub fn has_alpha(&self) -> bool { self.format == wl_shm::Format::Argb8888 }

    #[doc(hidden)] pub fn new(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, size: (u32, u32), alpha: bool) -> Option<Frames> {
        let liveness = crate::platform::wayland::teardown::display_liveness(display as usize);
        // SAFETY: winit owns this `wl_display` and keeps it alive for the event loop, which
        // outlives every window; a foreign backend never closes it.
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
        let shm = globals.bind::<WlShm, _, _>(&queue.handle(), 1..=1, ()).ok()?;
        let explicit_sync = globals.contents().with_list(|list| list.iter().any(|global| global.interface == SYNCOBJ));
        // SAFETY: the pointer is the live `wl_surface` proxy winit created for this window, and
        // the window keeps these frames no longer than itself.
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
        let surface = WlSurface::from_id(&conn, id).ok()?;
        // Both formats are ones every compositor takes.
        let format = shm_format(alpha);
        let mut frames = Frames {
            liveness,
            conn,
            queue,
            state: State::default(),
            shm,
            surface,
            format,
            pool: None,
            made: 0,
            explicit_sync,
            dead: false,
        };
        frames.pool = frames.new_pool(size);
        frames.pool.as_ref()?.touch_first();
        Some(frames)
    }

    fn is_dead(&self) -> bool {
        self.dead
            || !self.liveness.load(std::sync::atomic::Ordering::Acquire)
            || crate::platform::wayland::foreign_connection_is_dead(&self.conn)
    }

    fn new_pool(&mut self, size: (u32, u32)) -> Option<Pool> {
        let layout = pool_layout(size)?;
        let fd = memory_file(layout.len)?;
        // SAFETY: a shared mapping of the whole file just made; unmapped in `ShmMapping::drop`.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                layout.len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                std::os::fd::AsRawFd::as_raw_fd(&fd),
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return None;
        }
        let ptr = NonNull::new(map.cast::<u8>())?;
        let map = Arc::new(ShmMapping { ptr, len: layout.len });
        let pool = self.shm.create_pool(fd.as_fd(), layout.pool_size, &self.queue.handle(), ());
        self.made += 1;
        Some(Pool {
            id: self.made,
            pool,
            map,
            touch_cancel: Arc::new(AtomicBool::new(false)),
            size: layout.size,
            stride: layout.stride,
            buffers: Vec::new(),
            slots: Slots::default(),
            painting: None,
            dead: false,
        })
    }

    #[doc(hidden)] pub fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
        if self.is_dead() {
            self.dead = true;
            return None;
        }
        // What winit's last read of the connection put in this queue.
        self.queue.dispatch_pending(&mut self.state).ok()?;
        let size = (size.0.max(1), size.1.max(1));
        if self.pool.as_ref().is_none_or(|p| p.size != size) {
            self.pool = None;
            self.pool = self.new_pool(size);
        }
        let (format, handle) = (self.format, self.queue.handle());
        let pool = self.pool.as_mut()?;
        for (id, slot) in self.state.released.drain(..) {
            if id == pool.id { pool.slots.released(slot); }
        }
        let (at, fill) = pool.slots.pick()?;
        let frame = pool.stride * pool.size.1 as usize;
        if at == pool.buffers.len() {
            let offset = i32::try_from(frame * at).ok()?;
            pool.buffers.push(pool.pool.create_buffer(offset, pool.size.0 as i32, pool.size.1 as i32, pool.stride as i32, format, &handle, (pool.id, at)));
        }
        let rows = |r: &[u32; 4]| (r[1].min(pool.size.1) as usize..r[3].min(pool.size.1) as usize, r[0].min(pool.size.0) as usize * 4, r[2].min(pool.size.0) as usize * 4);
        // SAFETY: both slots lie inside the mapping, a frame each, and don't overlap.
        let copy = |from: usize, rect: &[u32; 4]| unsafe {
            let (ys, x0, x1) = rows(rect);
            if x1 <= x0 { return; }
            for y in ys {
                let row = y * pool.stride + x0;
                std::ptr::copy_nonoverlapping(pool.map.ptr.as_ptr().add(frame * from + row), pool.map.ptr.as_ptr().add(frame * at + row), x1 - x0);
            }
        };
        let kept = match &fill {
            Fill::Kept => true,
            Fill::Rects { from, rects } => { rects.as_slice().iter().for_each(|r| copy(*from, r)); true }
            Fill::All { from } => { copy(*from, &[0, 0, pool.size.0, pool.size.1]); true }
            Fill::Unknown => false,
        };
        pool.painting = Some(at);
        // SAFETY: slot `at` of the mapping, which the compositor doesn't read (it released it, or
        // never had it) and `&mut self` keeps to this borrow.
        let bytes = unsafe { std::slice::from_raw_parts_mut(pool.map.ptr.as_ptr().add(frame * at), frame) };
        Some(Canvas { bytes, stride: pool.stride, kept })
    }

    #[doc(hidden)] pub fn stride(&self) -> usize { self.pool.as_ref().map_or(0, |p| p.stride) }

    #[doc(hidden)] pub fn painted_size(&self) -> Option<(u32, u32)> {
        self.pool.as_ref().filter(|p| p.slots.latest().is_some()).map(|p| p.size)
    }

    #[doc(hidden)] pub fn present(&mut self, put: Put<'_>) -> bool {
        if self.is_dead() {
            self.dead = true;
            return false;
        }
        let Some(pool) = self.pool.as_mut() else { return false };
        let Some(at) = pool.painting.take() else { return false };
        if put.is_empty() {
            pool.slots.painted(at);
            // Nothing new to draw, but a configure acknowledged since the last commit only takes
            // effect on a commit. A bare commit attaches no buffer and lets compositors such as
            // sway apply pending configure transactions without waiting for their timeout.
            self.surface.commit();
            self.conn.flush().ok();
            return false;
        }
        self.surface.attach(Some(&pool.buffers[at]), 0, 0);
        let whole = [0, 0, pool.size.0, pool.size.1];
        let rects = put.present_rects().unwrap_or(std::slice::from_ref(&whole));
        for r in rects {
            let (x, y, w, h) = (r[0] as i32, r[1] as i32, r[2].saturating_sub(r[0]) as i32, r[3].saturating_sub(r[1]) as i32);
            // In buffer pixels where the surface can say so (version 4); before, in surface
            // units, so all of it.
            if self.surface.version() >= 4 { self.surface.damage_buffer(x, y, w, h); } else { self.surface.damage(0, 0, i32::MAX, i32::MAX); }
        }
        self.surface.commit();
        let flush_err = self.conn.flush().err();
        let last_err = self.conn.backend().last_error();
        finish_present(&mut pool.slots, at, put, flush_err.as_ref(), last_err.as_ref())
    }

    #[doc(hidden)] pub fn commit(&self) {
        if self.is_dead() {
            return;
        }
        self.surface.commit();
        self.conn.flush().ok();
    }

    #[doc(hidden)] pub fn forget(&mut self) {
        if let Some(pool) = &mut self.pool { pool.slots.forget(); }
    }

    /// Marks the foreign `wl_display` dead so `Drop` abandons proxies without touching
    /// `libwayland-client`.
    #[doc(hidden)] pub fn mark_dead(&mut self) { self.dead = true; }

    #[doc(hidden)] pub fn explicit_sync(&self) -> bool { self.explicit_sync }

    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        let pool = self.pool.as_ref()?;
        let at = pool.slots.latest()?;
        let frame = pool.stride * pool.size.1 as usize;
        // SAFETY: slot `at` of the mapping; nothing writes it while `&self` is held.
        Some((unsafe { std::slice::from_raw_parts(pool.map.ptr.as_ptr().add(frame * at), frame) }.to_vec(), pool.size))
    }
}

impl Pool {
    /// The first slot's pages made on a worker while the first frame is laid out: painting into
    /// memory never touched takes a fault per 4 KiB (6.4 MB at 1600 x 1000). The worker shares
    /// ownership of `ShmMapping` so `munmap` cannot race with `madvise`, and stops promptly when
    /// the pool drops.
    fn touch_first(&self) {
        let map = Arc::clone(&self.map);
        let cancel = Arc::clone(&self.touch_cancel);
        let len = (self.stride * self.size.1 as usize).min(map.len);
        std::thread::Builder::new().name("rune-frame-touch".into()).spawn(move || {
            let mut offset = 0usize;
            while offset < len && !cancel.load(Ordering::Relaxed) {
                let chunk = (len - offset).min(TOUCH_CHUNK);
                // SAFETY: `map` keeps the `mmap` region alive for the entire call, `offset + chunk
                // <= len <= map.len` stays within the allocation, and `MADV_POPULATE_WRITE` only
                // prefaults pages without aliasing Rust references or overwriting painted bytes.
                let rc = unsafe {
                    libc::madvise(
                        map.ptr.as_ptr().add(offset).cast::<libc::c_void>(),
                        chunk,
                        libc::MADV_POPULATE_WRITE,
                    )
                };
                if rc != 0 {
                    break;
                }
                offset += chunk;
            }
        }).ok();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.touch_cancel.store(true, Ordering::Relaxed);
        if !self.dead {
            // A buffer the compositor still shows may go: its memory is the compositor's own
            // mapping of the file, which nothing writes again.
            for buffer in &self.buffers { buffer.destroy(); }
            self.pool.destroy();
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        if self.is_dead() {
            self.dead = true;
            if let Some(pool) = self.pool.as_mut() { pool.dead = true; }
            self.pool = None;
            crate::platform::wayland::forget_foreign_connection(&self.conn);
            return;
        }
        self.pool = None;
        self.conn.flush().ok();
    }
}

// SAFETY: the mapping isn't tied to a thread, and a pool is used by one thread at a time (it goes
// to a worker only to be freed).
unsafe impl Send for Pool {}

/// An unnamed memory file of `len` bytes.
fn memory_file(len: usize) -> Option<OwnedFd> {
    // SAFETY: a new descriptor, owned from here on.
    let fd = unsafe { libc::memfd_create(c"rune-frame".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 { return None; }
    // SAFETY: `fd` was just made and nothing else owns it.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sets the length of the file `fd` names.
    (unsafe { libc::ftruncate(std::os::fd::AsRawFd::as_raw_fd(&fd), libc::off_t::try_from(len).ok()?) } == 0).then_some(fd)
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlShm, ()> for State {
    fn event(_: &mut Self, _: &WlShm, _: <WlShm as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlShmPool, ()> for State {
    fn event(_: &mut Self, _: &WlShmPool, _: <WlShmPool as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlBuffer, (u32, usize)> for State {
    fn event(state: &mut Self, _: &WlBuffer, event: wl_buffer::Event, slot: &(u32, usize), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = event { state.released.push(*slot); }
    }
}
