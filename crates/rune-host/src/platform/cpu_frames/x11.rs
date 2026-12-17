//! X11: CPU frames kept in one buffer and presented to the window on a connection of this
//! window's own: the server takes the bytes as the frame's, with nothing to convert, for a 24-bit
//! true-colour visual (B, G, R, X in memory) or, when alpha is requested for a transparent window,
//! a 32-bit ARGB true-colour visual (premultiplied B, G, R, A, falling back to 24-bit opaque when
//! the server gave the window no 32-bit visual).
//!
//! When the live X server supports MIT-SHM and accepts a verified `ShmAttach` (`shm`), frames
//! paint directly into one attached shared-memory segment and submit disjoint dirty rectangles via
//! `ShmPutImage` (zero bulk pixel bytes on the X11 socket), synchronizing completion before
//! writing or detaching. On remote X11, container IPC mismatches, or unsupported servers/formats,
//! the surface falls back permanently to bounded disjoint-rectangle `PutImage` uploads (`upload`)
//! split within the server's `maximum_request_length`.
//!
//! The server keeps nothing of a window that isn't on screen yet or was covered (no backing
//! store), and says so with an Expose: this connection asks for the window's, and the frame that
//! finds one sends everything again.

#[doc(hidden)] pub mod shm;
#[doc(hidden)] pub mod upload;

use rune_x11::{
    self as x11, ErrorKind, Event, XcbConn, shm as x11_shm,
    xproto::{
        ChangeWindowAttributesAux, CreateGCAux, EventMask, ImageFormat, ImageOrder, VisualClass,
    },
};

use self::shm::{DisableReason, SegmentAction, ShmCreateError, ShmSegment, ShmState};
use super::{Canvas, Put};

/// The most one window's frame buffer may take (256 MiB: 8192x8192 at 32 bits per pixel). A
/// server can ask for a window no display shows; the frame is skipped rather than allocated.
#[doc(hidden)] pub const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Shrink a heap fallback buffer only when it is both above 4 MiB and more than 4x the new size.
const HEAP_MIN_SHRINK_BYTES: usize = 4 * 1024 * 1024;
/// Warm capacity ceiling retained for socket sub-width strip scratch across frames (256 KiB).
#[doc(hidden)] pub const STRIP_RETAIN_BYTES: usize = 256 * 1024;
/// Consecutive quiet socket frames before shrinking an oversized strip buffer back to
/// [`STRIP_RETAIN_BYTES`] (prevents alloc/free thrash during drags or resizes).
#[doc(hidden)] pub const STRIP_SHRINK_QUIET_FRAMES: u8 = 8;

/// Reusable tightly-packed row buffer for non-full-width socket `PutImage` strips with hysteresis
/// shrink so transient multi-MiB spikes release back to [`STRIP_RETAIN_BYTES`].
#[derive(Default)]
#[doc(hidden)] pub struct StripScratch {
    buf: Vec<u8>,
    quiet_frames: u8,
}

impl StripScratch {
    #[doc(hidden)] pub fn buf_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }

    /// Records `peak_used` bytes packed during one `present_socket` frame and shrinks oversized
    /// capacity back to [`STRIP_RETAIN_BYTES`] after [`STRIP_SHRINK_QUIET_FRAMES`] consecutive
    /// frames at or below that ceiling.
    #[doc(hidden)] pub fn end_frame(&mut self, peak_used: usize) {
        if self.buf.capacity() <= STRIP_RETAIN_BYTES || peak_used > STRIP_RETAIN_BYTES {
            self.quiet_frames = 0;
            return;
        }
        self.quiet_frames = self.quiet_frames.saturating_add(1);
        if self.quiet_frames >= STRIP_SHRINK_QUIET_FRAMES {
            self.buf.clear();
            self.buf.shrink_to(STRIP_RETAIN_BYTES);
            self.quiet_frames = 0;
        }
    }

    /// Releases any oversized scratch immediately (for example on `forget()`).
    #[doc(hidden)] pub fn trim(&mut self) {
        self.quiet_frames = 0;
        if self.buf.capacity() > STRIP_RETAIN_BYTES {
            self.buf.clear();
            self.buf.shrink_to(STRIP_RETAIN_BYTES);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }
}

/// Pixel depth and alpha support matched for an X11 window's visual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VisualFormat {
    /// X11 depth passed to `PutImage` / `ShmPutImage` (`32` for ARGB TrueColor, `24` for opaque
    /// BGRX TrueColor).
    #[doc(hidden)] pub depth: u8,
    /// Whether the visual composites per-pixel alpha (`depth == 32`).
    #[doc(hidden)] pub has_alpha: bool,
}

/// Pure visual entry for matching without a live X server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VisualInfo {
    #[doc(hidden)] pub id: u32,
    #[doc(hidden)] pub depth: u8,
    #[doc(hidden)] pub true_color: bool,
    #[doc(hidden)] pub rgb_masks: (u32, u32, u32),
}

/// Pure X11 pixmap format entry (`depth`, `bits_per_pixel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PixmapFormat {
    #[doc(hidden)] pub depth: u8,
    #[doc(hidden)] pub bits_per_pixel: u8,
}

/// Matches `visual_id` against the X11 server's byte order, pixmap formats, and visual table.
///
/// - When `want_alpha` is `true`: accepts a 32-bit ARGB TrueColor visual (`has_alpha = true`) or
///   falls back to a 24-bit BGRX TrueColor visual (`has_alpha = false`) if the server gave the
///   window no 32-bit visual.
/// - When `want_alpha` is `false`: accepts only a 24-bit BGRX TrueColor visual (unchanged).
#[doc(hidden)] pub fn match_visual(
    lsb_first: bool,
    pixmap_formats: &[PixmapFormat],
    visuals: &[VisualInfo],
    visual_id: u32,
    want_alpha: bool,
) -> Option<VisualFormat> {
    if !lsb_first {
        return None;
    }
    let visual = visuals.iter().find(|v| {
        v.id == visual_id && v.true_color && v.rgb_masks == (0xff0000, 0xff00, 0xff)
    })?;
    let accepted_depth = match (want_alpha, visual.depth) {
        (true, 32) => 32,
        (_, 24) => 24,
        _ => return None,
    };
    let has_pixmap = pixmap_formats
        .iter()
        .any(|f| f.depth == accepted_depth && f.bits_per_pixel == 32);
    if !has_pixmap {
        return None;
    }
    Some(VisualFormat { depth: accepted_depth, has_alpha: accepted_depth == 32 })
}

enum ShmPresent {
    Sent(bool),
    Fallback,
}

#[doc(hidden)] pub enum Backing {
    /// Process-private heap buffer uploaded over the X11 socket via disjoint `PutImage` strips.
    Heap(Vec<u8>),
    /// Live MIT-SHM segment attached read-only on the X server; `len` is the active frame byte
    /// count (`<= segment.capacity()`).
    Shm { segment: ShmSegment, len: usize },
}

impl Backing {
    fn as_slice(&self) -> &[u8] {
        match self {
            Backing::Heap(buf) => buf.as_slice(),
            Backing::Shm { segment, len } => segment.as_slice(*len),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Backing::Heap(buf) => buf.as_mut_slice(),
            Backing::Shm { segment, len } => segment.as_mut_slice(*len),
        }
    }
}

#[doc(hidden)] pub struct Frames {
    #[doc(hidden)] pub conn: XcbConn,
    window: u32,
    gc: u32,
    depth: u8,
    backing: Backing,
    shm: ShmState,
    #[doc(hidden)] pub size: (u32, u32),
    /// The buffer holds the frame painted last.
    painted: bool,
    /// The server asked for the window's pixels and hasn't had them since.
    exposed: bool,
    /// The most image bytes one `PutImage` request carries.
    most: usize,
    /// Reusable planned dirty-rectangle list.
    plan_buf: Vec<[u32; 4]>,
    /// Reusable `PutImage` strip list for socket uploads.
    strips_buf: Vec<upload::UploadStrip>,
    /// Reusable tightly-packed row buffer for non-full-width socket `PutImage` strips.
    strip_buf: StripScratch,
}

/// The bytes a frame of `size` takes (B, G, R, X a pixel), or `None` when the product overflows
/// `usize` (a 32-bit target asked for two large sides) or the frame is over [`MAX_FRAME_BYTES`]:
/// the server keeps nothing of a frame this size anyway, so it is skipped rather than allocated
/// and risking an abort.
#[doc(hidden)] pub fn frame_len(size: (u32, u32)) -> Option<usize> {
    let stride = (size.0 as usize).checked_mul(4)?;
    let len = stride.checked_mul(size.1 as usize)?;
    (len <= MAX_FRAME_BYTES).then_some(len)
}

fn alloc_heap_buffer(len: usize) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len).ok()?;
    buffer.resize(len, 0);
    Some(buffer)
}

fn create_shm_with_fallback(
    conn: &XcbConn,
    alloc_len: usize,
    exact_len: usize,
) -> Result<ShmSegment, ShmCreateError> {
    match ShmSegment::create(conn, alloc_len) {
        Ok(seg) => Ok(seg),
        Err(ShmCreateError::LocalAllocFailed) if alloc_len > exact_len => {
            ShmSegment::create(conn, exact_len)
        }
        Err(err) => Err(err),
    }
}

impl Frames {
    #[doc(hidden)] pub fn new(window: u32, visual: u32, alpha: bool) -> Option<Frames> {
        let (conn, _) = x11::connect(None).ok()?;
        let setup = conn.setup();
        let formats: Vec<PixmapFormat> = setup
            .pixmap_formats
            .iter()
            .map(|f| PixmapFormat { depth: f.depth, bits_per_pixel: f.bits_per_pixel })
            .collect();
        let visuals: Vec<VisualInfo> = setup
            .roots
            .iter()
            .flat_map(|root| &root.allowed_depths)
            .flat_map(|d| {
                d.visuals.iter().map(move |v| VisualInfo {
                    id: v.visual_id,
                    depth: d.depth,
                    true_color: v.class == VisualClass::TRUE_COLOR,
                    rgb_masks: (v.red_mask, v.green_mask, v.blue_mask),
                })
            })
            .collect();
        let lsb_first = setup.image_byte_order == ImageOrder::LSB_FIRST;
        let matched = match_visual(lsb_first, &formats, &visuals, visual, alpha)?;
        let shm_format_ok = setup.pixmap_formats.iter().any(|f| {
            f.depth == matched.depth
                && shm::validate_shm_format(
                    cfg!(target_endian = "little"),
                    lsb_first,
                    f.depth,
                    f.bits_per_pixel,
                    f.scanline_pad,
                )
        });
        let gc = conn.generate_id().ok()?;
        conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0)).ok()?;
        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::EXPOSURE),
        )
        .ok()?;
        let shm = ShmState::new(shm::probe(&conn, shm_format_ok));
        // Asks the server once how long a request may be.
        let most = upload::max_image_bytes(conn.maximum_request_bytes());
        Some(Frames {
            conn,
            window,
            gc,
            depth: matched.depth,
            backing: Backing::Heap(Vec::new()),
            shm,
            size: (0, 0),
            painted: false,
            exposed: false,
            most,
            plan_buf: Vec::new(),
            strips_buf: Vec::new(),
            strip_buf: StripScratch::default(),
        })
    }

    #[doc(hidden)] pub fn has_alpha(&self) -> bool {
        self.depth == 32
    }

    /// Drains all queued X11 events without blocking, preserving `Expose` notifications while
    /// updating MIT-SHM completion and error state.
    fn poll_events(&mut self) {
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            match event {
                Event::Expose(_) => self.exposed = true,
                Event::ShmCompletion(ev) => {
                    self.shm.on_completion(ev.shmseg, ev.sequence);
                }
                Event::Error(err) => {
                    self.shm.on_error(err.error_kind == ErrorKind::ShmBadSeg, err.sequence);
                }
                _ => {}
            }
        }
    }

    /// Runs a synchronous X11 round-trip (`GetInputFocus`), drains queued X11 events **before**
    /// finalizing pending SHM state so async errors such as `BadMatch` queued during the sync are
    /// never missed, and handles `sync()` failure without treating it as completion.
    fn sync_shm(&mut self) {
        let sync_ok = self.conn.sync().is_ok();
        self.poll_events();
        self.shm.on_sync_result(sync_ok);
    }

    /// Ensures the X server has finished reading any in-flight `ShmPutImage` before writing into
    /// or detaching the SHM segment. Uses already-arrived `ShmCompletion` events with zero extra
    /// round-trips when ready, falling back to `GetInputFocus` (`conn.sync()`) so it never hangs.
    fn wait_shm_idle(&mut self) {
        if !self.shm.is_in_flight() {
            return;
        }
        self.poll_events();
        if self.shm.is_in_flight() {
            self.sync_shm();
        }
    }

    /// Detaches an active SHM segment and replaces it with heap backing. When `preserve_pixels`
    /// is true, copies the active frame bytes into the heap buffer before detaching. Skips
    /// `ShmDetach` whenever any transfer in the batch is still pending or unconfirmed so an
    /// active segment is never detached unsafely.
    #[doc(hidden)] pub fn demote_shm_to_heap(&mut self, preserve_pixels: bool) -> bool {
        let Backing::Shm { mut segment, len } =
            std::mem::replace(&mut self.backing, Backing::Heap(Vec::new()))
        else {
            return true;
        };
        let copied = if preserve_pixels && len > 0 {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(len).is_ok() {
                buf.extend_from_slice(segment.as_slice(len));
                Some(buf)
            } else {
                None
            }
        } else {
            Some(Vec::new())
        };
        if self.shm.can_detach() {
            segment.detach(&self.conn);
            self.conn.flush().ok();
        }
        self.shm.on_segment_abandoned();
        match copied {
            Some(buf) => {
                self.backing = Backing::Heap(buf);
                if !preserve_pixels {
                    self.size = (0, 0);
                    self.painted = false;
                }
                true
            }
            None => {
                self.backing = Backing::Heap(Vec::new());
                self.size = (0, 0);
                self.painted = false;
                false
            }
        }
    }

    fn resize_heap_backing(&mut self, len: usize) -> Option<()> {
        if let Backing::Heap(buf) = &mut self.backing {
            let cap = buf.capacity();
            if cap >= len && !(cap > HEAP_MIN_SHRINK_BYTES && cap > len.saturating_mul(4)) {
                buf.resize(len, 0);
                return Some(());
            }
        }
        let fresh = alloc_heap_buffer(len)?;
        self.backing = Backing::Heap(fresh);
        Some(())
    }

    #[doc(hidden)] pub fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
        let size = (
            size.0.clamp(1, u32::from(u16::MAX)),
            size.1.clamp(1, u32::from(u16::MAX)),
        );
        self.wait_shm_idle();

        if !self.shm.is_available() && matches!(self.backing, Backing::Shm { .. }) {
            let keep = self.size == size && self.painted;
            if !self.demote_shm_to_heap(keep) {
                return None;
            }
        }

        if self.size != size {
            let len = frame_len(size)?;
            let allocated = if self.shm.is_available() {
                self.resize_shm_or_heap(len)
            } else {
                self.resize_heap_backing(len)
            };
            if allocated.is_none() {
                self.size = (0, 0);
                self.painted = false;
                return None;
            }
            self.size = size;
            self.painted = false;
        }

        Some(Canvas {
            bytes: self.backing.as_mut_slice(),
            stride: size.0 as usize * 4,
            kept: self.painted,
        })
    }

    fn resize_shm_or_heap(&mut self, len: usize) -> Option<()> {
        let existing_cap = match &self.backing {
            Backing::Shm { segment, .. } => Some(segment.capacity()),
            Backing::Heap(_) => None,
        };
        let alloc_len = match existing_cap {
            Some(cap) => match shm::plan_segment_resize(cap, len, MAX_FRAME_BYTES)? {
                SegmentAction::Reuse => {
                    if let Backing::Shm { len: seg_len, .. } = &mut self.backing {
                        *seg_len = len;
                    }
                    return Some(());
                }
                SegmentAction::Replace { alloc_len } => {
                    if let Backing::Shm { mut segment, .. } =
                        std::mem::replace(&mut self.backing, Backing::Heap(Vec::new()))
                    {
                        segment.detach(&self.conn);
                    }
                    alloc_len
                }
            },
            None => shm::initial_alloc_len(len, MAX_FRAME_BYTES)?,
        };

        match create_shm_with_fallback(&self.conn, alloc_len, len) {
            Ok(new_seg) => {
                self.backing = Backing::Shm { segment: new_seg, len };
                Some(())
            }
            Err(ShmCreateError::AttachFailed) => {
                self.shm.disable(DisableReason::AttachFailed);
                self.conn.flush().ok();
                self.resize_heap_backing(len)
            }
            Err(ShmCreateError::LocalAllocFailed) => {
                self.conn.flush().ok();
                self.resize_heap_backing(len)
            }
        }
    }

    fn present_shm(&mut self, put: Put<'_>) -> ShmPresent {
        let Backing::Shm { segment, .. } = &self.backing else {
            return ShmPresent::Fallback;
        };
        let seg_id = segment.seg();
        let seg_cap = segment.capacity();

        // Pre-validate every planned rectangle so we never emit a partial SHM frame on bad bounds.
        for &rect in &self.plan_buf {
            if shm::validate_put_rect(rect, self.size, seg_cap).is_none() {
                return ShmPresent::Fallback;
            }
        }

        let count = self.plan_buf.len();
        let mut first_seq: Option<u16> = None;
        let mut last_seq: u16 = 0;
        let mut put_failed = false;

        for (idx, &rect) in self.plan_buf.iter().enumerate() {
            let Some(p) = shm::validate_put_rect(rect, self.size, seg_cap) else {
                return ShmPresent::Fallback;
            };
            let send_event = idx + 1 == count;
            let cookie = match x11_shm::put_image(
                &self.conn,
                self.window,
                self.gc,
                p.total_width,
                p.total_height,
                p.src_x,
                p.src_y,
                p.src_width,
                p.src_height,
                p.dst_x,
                p.dst_y,
                self.depth,
                u8::from(ImageFormat::Z_PIXMAP),
                send_event,
                seg_id,
                0,
            ) {
                Ok(c) => c,
                Err(_) => {
                    put_failed = true;
                    break;
                }
            };
            let seq16 = (cookie.sequence_number() & 0xffff) as u16;
            if first_seq.is_none() {
                first_seq = Some(seq16);
            }
            last_seq = seq16;
        }

        if put_failed {
            if let Some(first) = first_seq {
                self.shm.on_submitted(seg_id, first, last_seq);
                self.sync_shm();
            }
            return ShmPresent::Fallback;
        }

        if let Some(first) = first_seq {
            self.shm.on_submitted(seg_id, first, last_seq);
        }
        if matches!(put, Put::All) {
            self.exposed = false;
        }
        ShmPresent::Sent(self.conn.flush().is_ok())
    }

    fn present_socket(&mut self, put: Put<'_>) -> bool {
        let buffer = self.backing.as_slice();
        let mut peak_strip_bytes = 0usize;
        let mut ok = true;
        'rects: for &rect in &self.plan_buf {
            if !upload::split_rect_strips(rect, self.most, &mut self.strips_buf) {
                ok = false;
                break;
            }
            for &strip in &self.strips_buf {
                let Some(image) =
                    upload::pack_strip(buffer, self.size, strip, self.strip_buf.buf_mut())
                else {
                    ok = false;
                    break 'rects;
                };
                // Only sub-width strips pack into `strip_buf`; full-width strips borrow `buffer`.
                if strip.rect[0] != 0 || strip.rect[2] != self.size.0 {
                    peak_strip_bytes = peak_strip_bytes.max(image.len());
                }
                if self
                    .conn
                    .put_image(
                        ImageFormat::Z_PIXMAP,
                        self.window,
                        self.gc,
                        strip.width,
                        strip.height,
                        strip.dst_x,
                        strip.dst_y,
                        0,
                        self.depth,
                        image,
                    )
                    .is_err()
                {
                    ok = false;
                    break 'rects;
                }
            }
        }
        self.strip_buf.end_frame(peak_strip_bytes);
        if !ok {
            return false;
        }
        if matches!(put, Put::All) {
            self.exposed = false;
        }
        self.conn.flush().is_ok()
    }

    #[doc(hidden)] pub fn stride(&self) -> usize { self.size.0 as usize * 4 }

    #[doc(hidden)] pub fn painted_size(&self) -> Option<(u32, u32)> { self.painted.then_some(self.size) }

    #[doc(hidden)] pub fn present(&mut self, put: Put<'_>) -> bool {
        self.painted = true;
        if self.size.0 == 0 || self.size.1 == 0 {
            return false;
        }
        let mut effective_put = if self.shm.needs_full_socket_repaint() {
            Put::All
        } else {
            put
        };
        match effective_put.present_rects() {
            None => {
                self.plan_buf.clear();
                self.plan_buf.push([0, 0, self.size.0, self.size.1]);
            }
            Some(rects) => {
                upload::plan_rects(rects, self.size, &mut self.plan_buf);
            }
        }
        if self.plan_buf.is_empty() {
            self.strip_buf.end_frame(0);
            return false;
        }

        if matches!(self.backing, Backing::Shm { .. }) {
            if !self.shm.is_available() {
                self.wait_shm_idle();
                if !self.demote_shm_to_heap(true) {
                    return false;
                }
            } else {
                match self.present_shm(effective_put) {
                    ShmPresent::Sent(flushed) => return flushed,
                    ShmPresent::Fallback => {
                        self.shm.on_put_failed();
                        if !self.demote_shm_to_heap(true) {
                            return false;
                        }
                    }
                }
            }
        }

        if self.shm.needs_full_socket_repaint() && !matches!(effective_put, Put::All) {
            effective_put = Put::All;
            self.plan_buf.clear();
            self.plan_buf.push([0, 0, self.size.0, self.size.1]);
        }
        let sent = self.present_socket(effective_put);
        if sent && matches!(effective_put, Put::All) {
            self.shm.clear_full_socket_repaint();
        }
        sent
    }

    #[doc(hidden)] pub fn exposed(&mut self, wait: bool) -> bool {
        if wait {
            self.sync_shm();
        } else {
            self.poll_events();
        }
        self.exposed || self.shm.needs_full_socket_repaint()
    }

    #[doc(hidden)] pub fn forget(&mut self) {
        self.painted = false;
        self.strip_buf.trim();
    }

    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        self.painted
            .then(|| (self.backing.as_slice().to_vec(), self.size))
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.wait_shm_idle();
        if self.shm.can_detach()
            && let Backing::Shm { segment, .. } = &mut self.backing
        {
            segment.detach(&self.conn);
        }
        if let Ok(cookie) = self.conn.free_gc(self.gc) {
            cookie.ignore_error();
        }
        self.conn.flush().ok();
    }
}
