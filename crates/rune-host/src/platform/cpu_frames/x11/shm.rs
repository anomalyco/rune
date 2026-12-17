//! X11 MIT-SHM negotiation, SysV shared-memory segment lifecycle, and completion state machine.
//!
//! Probes the live X server (`MIT-SHM` extension presence, `ShmQueryVersion`, and a synchronous
//! 1-page `ShmAttach` check) before using shared memory. Any failure (remote X11, container IPC
//! namespace mismatch, unsupported visual/format/byte order, or runtime X11 error) permanently
//! disables SHM for this surface so frames fall back transparently to the disjoint-rect socket
//! `PutImage` path.
//!
//! Every attached segment is marked `IPC_RMID` immediately after the synchronous `ShmAttach`
//! check succeeds (or fails), guaranteeing zero leaked kernel shared-memory segments on resize,
//! fallback, drop, or process crash.

#![allow(unsafe_code)]

use std::ptr::NonNull;

use rune_x11::{XcbConn, shm};

/// One page used to verify that the live X server can actually map a local SysV SHM segment.
const PROBE_BYTES: usize = 4096;

/// Page alignment for SHM segment allocations.
#[doc(hidden)] pub const SHM_ALIGN_BYTES: usize = 4096;

/// Shrink an oversized segment only when its capacity is both above this floor (4 MiB) and more
/// than 4x the new frame size.
#[doc(hidden)] pub const SHM_MIN_SHRINK_BYTES: usize = 4 * 1024 * 1024;

/// Growth headroom (+25%) when expanding a segment during interactive drag-resize.
const SHM_GROWTH_DIV: usize = 4;

/// Why MIT-SHM was permanently disabled for a window surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DisableReason {
    /// Server does not advertise `MIT-SHM` or `ShmQueryVersion` failed.
    UnsupportedExtension,
    /// `ShmQueryVersion` reported an unsupported major version (< 1).
    IncompatibleVersion,
    /// Visual depth, byte order, pixel width, or scanline pad does not match 32-bpp BGRX/BGRA.
    UnsupportedFormat,
    /// Synchronous `ShmAttach` probe or segment attach failed (remote X11, IPC namespace, or
    /// permission failure).
    AttachFailed,
    /// Runtime `ShmPutImage` failed or reported an X11 error (`ShmBadSeg` / sequence error).
    PutFailed,
    /// Synchronous X11 round-trip (`GetInputFocus`) failed while an `ShmPutImage` was in flight,
    /// leaving server completion unconfirmed.
    SyncFailed,
}

/// Surface-scoped MIT-SHM negotiation status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ShmStatus {
    Available,
    Disabled(DisableReason),
}

/// Action chosen when resizing an existing SHM segment for a new frame byte length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SegmentAction {
    /// Existing segment capacity already fits `needed_len` without excessive slack.
    Reuse,
    /// Detach the existing segment and attach a new one of `alloc_len` bytes.
    Replace { alloc_len: usize },
}

/// Validated `ShmPutImage` parameters guaranteed to stay within the attached segment and X11
/// `i16`/`u16` coordinate limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ShmPutRect {
    #[doc(hidden)] pub total_width: u16,
    #[doc(hidden)] pub total_height: u16,
    #[doc(hidden)] pub src_x: u16,
    #[doc(hidden)] pub src_y: u16,
    #[doc(hidden)] pub src_width: u16,
    #[doc(hidden)] pub src_height: u16,
    #[doc(hidden)] pub dst_x: i16,
    #[doc(hidden)] pub dst_y: i16,
}

/// Failure category when allocating and attaching a new [`ShmSegment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ShmCreateError {
    /// Local kernel `shmget`/`shmat` failed (e.g. `shmmax` limit or OOM); caller falls back to
    /// heap storage for this size.
    LocalAllocFailed,
    /// X server rejected `ShmAttach` (remote X11, permission/IPC error); caller permanently
    /// disables SHM for this surface.
    AttachFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingTransfer {
    seg: shm::Seg,
    first_seq: u16,
    #[doc(hidden)] pub last_seq: u16,
}

/// Pure-Rust state machine tracking MIT-SHM availability and in-flight completion sequence numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ShmState {
    #[doc(hidden)] pub status: ShmStatus,
    #[doc(hidden)] pub pending: Option<PendingTransfer>,
    /// Set whenever an async SHM error, `ShmPutImage` failure, or failed `sync()` disables SHM so
    /// the next socket present uploads the full framebuffer instead of leaving rejected pixels
    /// stale on screen.
    #[doc(hidden)] pub force_full_socket_repaint: bool,
    /// Set when `sync()` fails while a transfer is still in flight; callers must not write into
    /// or send `ShmDetach` for an unconfirmed segment.
    #[doc(hidden)] pub unconfirmed_in_flight: bool,
}

impl ShmState {
    #[doc(hidden)] pub fn new(status: ShmStatus) -> Self {
        Self {
            status,
            pending: None,
            force_full_socket_repaint: false,
            unconfirmed_in_flight: false,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn status(&self) -> ShmStatus {
        self.status
    }

    #[inline]
    #[doc(hidden)] pub fn is_available(&self) -> bool {
        self.status == ShmStatus::Available
    }

    #[inline]
    #[doc(hidden)] pub fn is_in_flight(&self) -> bool {
        self.pending.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn needs_full_socket_repaint(&self) -> bool {
        self.force_full_socket_repaint
    }

    #[inline]
    #[doc(hidden)] pub fn clear_full_socket_repaint(&mut self) {
        self.force_full_socket_repaint = false;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_unconfirmed_in_flight(&self) -> bool {
        self.unconfirmed_in_flight
    }

    /// Whether no `ShmPutImage` request is still pending or unconfirmed, so sending `ShmDetach`
    /// is safe.
    #[inline]
    #[doc(hidden)] pub fn can_detach(&self) -> bool {
        self.pending.is_none() && !self.unconfirmed_in_flight
    }

    /// Permanently disables MIT-SHM for this surface, preserving the first recorded root cause.
    #[doc(hidden)] pub fn disable(&mut self, reason: DisableReason) {
        if self.status == ShmStatus::Available {
            self.status = ShmStatus::Disabled(reason);
        }
    }

    /// Permanently disables MIT-SHM after a `ShmPutImage` failure and arms a full socket repaint
    /// so rejected or partially-submitted pixels are never left stale on screen.
    #[doc(hidden)] pub fn on_put_failed(&mut self) {
        self.force_full_socket_repaint = true;
        self.disable(DisableReason::PutFailed);
    }

    /// Records a batch of `ShmPutImage` requests (`first_seq..=last_seq`) whose final request
    /// asked for an `ShmCompletion` event.
    #[doc(hidden)] pub fn on_submitted(&mut self, seg: shm::Seg, first_seq: u16, last_seq: u16) {
        self.pending = Some(PendingTransfer { seg, first_seq, last_seq });
        self.unconfirmed_in_flight = false;
    }

    /// Processes an incoming `ShmCompletion` event; returns `true` when it completes the pending
    /// transfer.
    #[doc(hidden)] pub fn on_completion(&mut self, seg: shm::Seg, sequence: u16) -> bool {
        let Some(pending) = self.pending else {
            return false;
        };
        if pending.seg == seg && pending.last_seq == sequence {
            self.pending = None;
            self.unconfirmed_in_flight = false;
            return true;
        }
        false
    }

    /// Processes an incoming X11 error event; returns `true` if the error belonged to MIT-SHM and
    /// permanently disabled SHM for this surface, arming a full socket repaint.
    ///
    /// Only clears the pending batch when the error is for the batch's final request (`last_seq`):
    /// an error on an earlier request leaves later requests in the same batch unconfirmed until
    /// `last_seq` completes/errors or a synchronous round-trip succeeds.
    #[doc(hidden)] pub fn on_error(&mut self, is_bad_seg: bool, sequence: u16) -> bool {
        let matches_pending = self
            .pending
            .is_some_and(|p| seq_in_range(sequence, p.first_seq, p.last_seq));
        if is_bad_seg || matches_pending {
            if self.pending.is_some_and(|p| p.last_seq == sequence) {
                self.pending = None;
                self.unconfirmed_in_flight = false;
            }
            self.force_full_socket_repaint = true;
            self.disable(DisableReason::PutFailed);
            return true;
        }
        false
    }

    /// Finalizes a synchronous X11 round-trip (`GetInputFocus`) **after** queued X11 events have
    /// been drained (so async errors like `BadMatch` queued during the sync already matched
    /// `pending`).
    ///
    /// A failed `sync()` is **not** treated as completion: any still-pending transfer stays
    /// unconfirmed (`unconfirmed_in_flight = true`), SHM is permanently disabled, and a full
    /// socket repaint is armed.
    #[doc(hidden)] pub fn on_sync_result(&mut self, sync_ok: bool) {
        if sync_ok {
            self.pending = None;
            self.unconfirmed_in_flight = false;
        } else if self.pending.is_some() {
            self.unconfirmed_in_flight = true;
            self.force_full_socket_repaint = true;
            self.disable(DisableReason::SyncFailed);
        }
    }

    /// Clears in-flight tracking after an SHM segment has been demoted out of active backing to
    /// heap storage (without reusing it, and without sending `ShmDetach` if unconfirmed), while
    /// preserving disabled status and any pending full socket repaint.
    #[doc(hidden)] pub fn on_segment_abandoned(&mut self) {
        self.pending = None;
        self.unconfirmed_in_flight = false;
    }
}

#[inline]
fn seq_in_range(seq: u16, first: u16, last: u16) -> bool {
    seq.wrapping_sub(first) <= last.wrapping_sub(first)
}

/// Validates host endianness, X server byte order, visual depth, bits per pixel, and scanline
/// padding for direct 32-bpp `ZPixmap` `ShmPutImage` uploads.
#[doc(hidden)] pub fn validate_shm_format(
    host_little_endian: bool,
    server_lsb_first: bool,
    depth: u8,
    bits_per_pixel: u8,
    scanline_pad: u8,
) -> bool {
    host_little_endian
        && server_lsb_first
        && matches!(depth, 24 | 32)
        && bits_per_pixel == 32
        && matches!(scanline_pad, 8 | 16 | 32)
}

/// Validates the `ShmQueryVersion` reply major/minor version.
#[inline]
#[doc(hidden)] pub fn validate_query_version(major: u16, _minor: u16) -> bool {
    major >= 1
}

#[inline]
fn align_shm_len(len: usize, max_bytes: usize) -> usize {
    let rem = len % SHM_ALIGN_BYTES;
    let aligned = if rem == 0 {
        len
    } else {
        len.saturating_add(SHM_ALIGN_BYTES - rem)
    };
    aligned.min(max_bytes).max(len)
}

/// Computes the initial page-aligned segment capacity for `needed_len`, capped at `max_bytes`.
#[doc(hidden)] pub fn initial_alloc_len(needed_len: usize, max_bytes: usize) -> Option<usize> {
    if needed_len == 0 || needed_len > max_bytes {
        return None;
    }
    Some(align_shm_len(needed_len, max_bytes))
}

/// Decides whether an existing SHM segment of `current_capacity` can be reused for `needed_len`
/// or should be replaced (on growth or >4x shrink above [`SHM_MIN_SHRINK_BYTES`]).
#[doc(hidden)] pub fn plan_segment_resize(
    current_capacity: usize,
    needed_len: usize,
    max_bytes: usize,
) -> Option<SegmentAction> {
    if needed_len == 0 || needed_len > max_bytes {
        return None;
    }
    if current_capacity >= needed_len {
        if current_capacity > SHM_MIN_SHRINK_BYTES
            && current_capacity > needed_len.saturating_mul(4)
        {
            return Some(SegmentAction::Replace {
                alloc_len: align_shm_len(needed_len, max_bytes),
            });
        }
        return Some(SegmentAction::Reuse);
    }
    let headroom = needed_len
        .saturating_add(needed_len / SHM_GROWTH_DIV)
        .min(max_bytes);
    Some(SegmentAction::Replace {
        alloc_len: align_shm_len(headroom, max_bytes),
    })
}

/// Validates a planned rectangle against the current frame size, segment capacity, and X11
/// `ShmPutImage` integer limits.
#[doc(hidden)] pub fn validate_put_rect(
    rect: [u32; 4],
    size: (u32, u32),
    segment_capacity: usize,
) -> Option<ShmPutRect> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    let total_width = u16::try_from(size.0).ok()?;
    let total_height = u16::try_from(size.1).ok()?;
    let frame_bytes = super::frame_len(size)?;
    if frame_bytes > segment_capacity {
        return None;
    }

    let [x0, y0, x1, y1] = rect;
    if x1 <= x0 || y1 <= y0 || x1 > size.0 || y1 > size.1 {
        return None;
    }
    let src_x = u16::try_from(x0).ok()?;
    let src_y = u16::try_from(y0).ok()?;
    let src_width = u16::try_from(x1 - x0).ok()?;
    let src_height = u16::try_from(y1 - y0).ok()?;
    let dst_x = i16::try_from(x0).ok()?;
    let dst_y = i16::try_from(y0).ok()?;

    Some(ShmPutRect {
        total_width,
        total_height,
        src_x,
        src_y,
        src_width,
        src_height,
        dst_x,
        dst_y,
    })
}

/// RAII guard ensuring `shmctl(IPC_RMID)` always runs even on early error returns, retrying in
/// `Drop` if an earlier `remove_now()` call failed.
#[doc(hidden)] pub struct ShmidGuard<F: FnMut(libc::c_int) -> bool> {
    #[doc(hidden)] pub shmid: libc::c_int,
    #[doc(hidden)] pub removed: bool,
    #[doc(hidden)] pub remove_op: F,
}

impl<F: FnMut(libc::c_int) -> bool> ShmidGuard<F> {
    #[doc(hidden)] pub fn new(shmid: libc::c_int, remove_op: F) -> Self {
        Self { shmid, removed: false, remove_op }
    }

    #[doc(hidden)] pub fn remove_now(&mut self) -> bool {
        if self.removed {
            return true;
        }
        if (self.remove_op)(self.shmid) {
            self.removed = true;
            true
        } else {
            false
        }
    }
}

impl<F: FnMut(libc::c_int) -> bool> Drop for ShmidGuard<F> {
    fn drop(&mut self) {
        let _ = self.remove_now();
    }
}

/// A SysV shared memory segment mapped locally via `shmat` and attached to the X11 server via
/// `ShmAttach` (read-only on the server).
#[doc(hidden)] pub struct ShmSegment {
    seg: shm::Seg,
    #[doc(hidden)] pub ptr: NonNull<u8>,
    #[doc(hidden)] pub capacity: usize,
    attached: bool,
}

// SAFETY: A SysV shared memory mapping is process-wide (not thread-affine), and `ShmSegment`
// exposes mutable pixel access only via `&mut self`.
unsafe impl Send for ShmSegment {}

impl ShmSegment {
    /// Allocates a private SysV shared memory segment of `len` bytes, maps it locally, attaches
    /// it to `conn` with a synchronous X11 error check, and immediately marks it `IPC_RMID`.
    #[doc(hidden)] pub fn create(conn: &XcbConn, len: usize) -> Result<Self, ShmCreateError> {
        if len == 0 || len > super::MAX_FRAME_BYTES {
            return Err(ShmCreateError::LocalAllocFailed);
        }

        // SAFETY: `IPC_PRIVATE` creates a new private SysV shared memory segment of `len` bytes
        // accessible only to the owning user (`0o600`). A negative return indicates failure.
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, len, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            return Err(ShmCreateError::LocalAllocFailed);
        }
        let mut guard = ShmidGuard::new(shmid, |id| {
            // SAFETY: `id` was returned by a successful `libc::shmget` and has not yet been
            // marked with `IPC_RMID`. Passing null `buf` is specified by POSIX for `IPC_RMID`.
            unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) == 0 }
        });
        let Ok(shmid_u32) = u32::try_from(shmid) else {
            return Err(ShmCreateError::LocalAllocFailed);
        };

        // SAFETY: `shmid` is a valid segment created above; a null `shmaddr` asks the kernel to
        // choose a page-aligned mapping address.
        let raw = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        if raw.addr() == usize::MAX || raw.is_null() {
            return Err(ShmCreateError::LocalAllocFailed);
        }
        let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
            return Err(ShmCreateError::LocalAllocFailed);
        };

        // Wrap immediately so any early error below detaches the local mapping via `Drop`.
        let mut segment = Self { seg: 0, ptr, capacity: len, attached: false };

        let Ok(shmseg) = conn.generate_id() else {
            return Err(ShmCreateError::AttachFailed);
        };
        let attach_ok = shm::attach(conn, shmseg, shmid_u32, true)
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_some();

        // Mark for kernel destruction right after the synchronous attach check so the segment can
        // never leak on resize, fallback, drop, or process crash.
        let _ = guard.remove_now();

        if !attach_ok {
            return Err(ShmCreateError::AttachFailed);
        }

        segment.seg = shmseg;
        segment.attached = true;
        Ok(segment)
    }

    #[inline]
    #[doc(hidden)] pub fn seg(&self) -> shm::Seg {
        self.seg
    }

    #[inline]
    #[doc(hidden)] pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    #[doc(hidden)] pub fn as_slice(&self, len: usize) -> &[u8] {
        assert!(len <= self.capacity);
        // SAFETY: `self.ptr` points to `self.capacity` valid readable bytes owned by this mapping
        // for the lifetime of `&self`, and callers wait for in-flight server reads before mutating.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), len) }
    }

    #[inline]
    #[doc(hidden)] pub fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.capacity);
        // SAFETY: `self.ptr` points to `self.capacity` valid writable bytes; `&mut self` guarantees
        // exclusive Rust access, and callers synchronize pending `ShmPutImage` completion before
        // borrowing mutably.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), len) }
    }

    /// Detaches the X11 server's SHM resource ID. Callers must ensure no `ShmPutImage` is in
    /// flight before calling `detach`.
    #[doc(hidden)] pub fn detach(&mut self, conn: &XcbConn) {
        if self.attached {
            self.attached = false;
            if let Ok(cookie) = shm::detach(conn, self.seg) {
                cookie.ignore_error();
            }
        }
    }
}

impl Drop for ShmSegment {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by a successful `libc::shmat` and has not been detached
        // yet; no slice borrowed from `self` outlives `Drop`.
        unsafe {
            libc::shmdt(self.ptr.as_ptr().cast::<libc::c_void>().cast_const());
        }
    }
}

/// Probes MIT-SHM against the live X11 connection without assuming local connections support it.
///
/// Verifies format compatibility, `MIT-SHM` extension presence, `ShmQueryVersion >= 1.0`, and a
/// synchronous 1-page `ShmAttach` + `ShmDetach` round-trip.
#[doc(hidden)] pub fn probe(conn: &XcbConn, format_ok: bool) -> ShmStatus {
    if !format_ok {
        return ShmStatus::Disabled(DisableReason::UnsupportedFormat);
    }
    let ext_present = conn
        .extension_information(shm::X11_EXTENSION_NAME)
        .ok()
        .flatten()
        .is_some();
    if !ext_present {
        return ShmStatus::Disabled(DisableReason::UnsupportedExtension);
    }
    let Ok(cookie) = shm::query_version(conn) else {
        return ShmStatus::Disabled(DisableReason::UnsupportedExtension);
    };
    let Ok(reply) = cookie.reply() else {
        return ShmStatus::Disabled(DisableReason::UnsupportedExtension);
    };
    if !validate_query_version(reply.major_version, reply.minor_version) {
        return ShmStatus::Disabled(DisableReason::IncompatibleVersion);
    }
    match ShmSegment::create(conn, PROBE_BYTES) {
        Ok(mut probe_seg) => {
            probe_seg.detach(conn);
            conn.flush().ok();
            ShmStatus::Available
        }
        Err(_) => ShmStatus::Disabled(DisableReason::AttachFailed),
    }
}
