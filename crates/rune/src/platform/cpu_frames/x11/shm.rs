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

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm;
use x11rb::rust_connection::RustConnection;

/// One page used to verify that the live X server can actually map a local SysV SHM segment.
const PROBE_BYTES: usize = 4096;

/// Page alignment for SHM segment allocations.
const SHM_ALIGN_BYTES: usize = 4096;

/// Shrink an oversized segment only when its capacity is both above this floor (4 MiB) and more
/// than 4x the new frame size.
const SHM_MIN_SHRINK_BYTES: usize = 4 * 1024 * 1024;

/// Growth headroom (+25%) when expanding a segment during interactive drag-resize.
const SHM_GROWTH_DIV: usize = 4;

/// Why MIT-SHM was permanently disabled for a window surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DisableReason {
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
pub(super) enum ShmStatus {
    Available,
    Disabled(DisableReason),
}

/// Action chosen when resizing an existing SHM segment for a new frame byte length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SegmentAction {
    /// Existing segment capacity already fits `needed_len` without excessive slack.
    Reuse,
    /// Detach the existing segment and attach a new one of `alloc_len` bytes.
    Replace { alloc_len: usize },
}

/// Validated `ShmPutImage` parameters guaranteed to stay within the attached segment and X11
/// `i16`/`u16` coordinate limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShmPutRect {
    pub(super) total_width: u16,
    pub(super) total_height: u16,
    pub(super) src_x: u16,
    pub(super) src_y: u16,
    pub(super) src_width: u16,
    pub(super) src_height: u16,
    pub(super) dst_x: i16,
    pub(super) dst_y: i16,
}

/// Failure category when allocating and attaching a new [`ShmSegment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShmCreateError {
    /// Local kernel `shmget`/`shmat` failed (e.g. `shmmax` limit or OOM); caller falls back to
    /// heap storage for this size.
    LocalAllocFailed,
    /// X server rejected `ShmAttach` (remote X11, permission/IPC error); caller permanently
    /// disables SHM for this surface.
    AttachFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingTransfer {
    seg: shm::Seg,
    first_seq: u16,
    last_seq: u16,
}

/// Pure-Rust state machine tracking MIT-SHM availability and in-flight completion sequence numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShmState {
    status: ShmStatus,
    pending: Option<PendingTransfer>,
    /// Set whenever an async SHM error, `ShmPutImage` failure, or failed `sync()` disables SHM so
    /// the next socket present uploads the full framebuffer instead of leaving rejected pixels
    /// stale on screen.
    force_full_socket_repaint: bool,
    /// Set when `sync()` fails while a transfer is still in flight; callers must not write into
    /// or send `ShmDetach` for an unconfirmed segment.
    unconfirmed_in_flight: bool,
}

impl ShmState {
    pub(super) fn new(status: ShmStatus) -> Self {
        Self {
            status,
            pending: None,
            force_full_socket_repaint: false,
            unconfirmed_in_flight: false,
        }
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> ShmStatus {
        self.status
    }

    #[inline]
    pub(super) fn is_available(&self) -> bool {
        self.status == ShmStatus::Available
    }

    #[inline]
    pub(super) fn is_in_flight(&self) -> bool {
        self.pending.is_some()
    }

    #[inline]
    pub(super) fn needs_full_socket_repaint(&self) -> bool {
        self.force_full_socket_repaint
    }

    #[inline]
    pub(super) fn clear_full_socket_repaint(&mut self) {
        self.force_full_socket_repaint = false;
    }

    #[cfg(test)]
    pub(super) fn has_unconfirmed_in_flight(&self) -> bool {
        self.unconfirmed_in_flight
    }

    /// Whether no `ShmPutImage` request is still pending or unconfirmed, so sending `ShmDetach`
    /// is safe.
    #[inline]
    pub(super) fn can_detach(&self) -> bool {
        self.pending.is_none() && !self.unconfirmed_in_flight
    }

    /// Permanently disables MIT-SHM for this surface, preserving the first recorded root cause.
    pub(super) fn disable(&mut self, reason: DisableReason) {
        if self.status == ShmStatus::Available {
            self.status = ShmStatus::Disabled(reason);
        }
    }

    /// Permanently disables MIT-SHM after a `ShmPutImage` failure and arms a full socket repaint
    /// so rejected or partially-submitted pixels are never left stale on screen.
    pub(super) fn on_put_failed(&mut self) {
        self.force_full_socket_repaint = true;
        self.disable(DisableReason::PutFailed);
    }

    /// Records a batch of `ShmPutImage` requests (`first_seq..=last_seq`) whose final request
    /// asked for an `ShmCompletion` event.
    pub(super) fn on_submitted(&mut self, seg: shm::Seg, first_seq: u16, last_seq: u16) {
        self.pending = Some(PendingTransfer { seg, first_seq, last_seq });
        self.unconfirmed_in_flight = false;
    }

    /// Processes an incoming `ShmCompletion` event; returns `true` when it completes the pending
    /// transfer.
    pub(super) fn on_completion(&mut self, seg: shm::Seg, sequence: u16) -> bool {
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
    pub(super) fn on_error(&mut self, is_bad_seg: bool, sequence: u16) -> bool {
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
    pub(super) fn on_sync_result(&mut self, sync_ok: bool) {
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
    pub(super) fn on_segment_abandoned(&mut self) {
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
pub(super) fn validate_shm_format(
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
pub(super) fn validate_query_version(major: u16, _minor: u16) -> bool {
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
pub(super) fn initial_alloc_len(needed_len: usize, max_bytes: usize) -> Option<usize> {
    if needed_len == 0 || needed_len > max_bytes {
        return None;
    }
    Some(align_shm_len(needed_len, max_bytes))
}

/// Decides whether an existing SHM segment of `current_capacity` can be reused for `needed_len`
/// or should be replaced (on growth or >4x shrink above [`SHM_MIN_SHRINK_BYTES`]).
pub(super) fn plan_segment_resize(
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
pub(super) fn validate_put_rect(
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
struct ShmidGuard<F: FnMut(libc::c_int) -> bool> {
    shmid: libc::c_int,
    removed: bool,
    remove_op: F,
}

impl<F: FnMut(libc::c_int) -> bool> ShmidGuard<F> {
    fn new(shmid: libc::c_int, remove_op: F) -> Self {
        Self { shmid, removed: false, remove_op }
    }

    fn remove_now(&mut self) -> bool {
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
pub(super) struct ShmSegment {
    seg: shm::Seg,
    ptr: NonNull<u8>,
    capacity: usize,
    attached: bool,
}

// SAFETY: A SysV shared memory mapping is process-wide (not thread-affine), and `ShmSegment`
// exposes mutable pixel access only via `&mut self`.
unsafe impl Send for ShmSegment {}

impl ShmSegment {
    /// Allocates a private SysV shared memory segment of `len` bytes, maps it locally, attaches
    /// it to `conn` with a synchronous X11 error check, and immediately marks it `IPC_RMID`.
    pub(super) fn create(conn: &RustConnection, len: usize) -> Result<Self, ShmCreateError> {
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
    pub(super) fn seg(&self) -> shm::Seg {
        self.seg
    }

    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub(super) fn as_slice(&self, len: usize) -> &[u8] {
        assert!(len <= self.capacity);
        // SAFETY: `self.ptr` points to `self.capacity` valid readable bytes owned by this mapping
        // for the lifetime of `&self`, and callers wait for in-flight server reads before mutating.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), len) }
    }

    #[inline]
    pub(super) fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.capacity);
        // SAFETY: `self.ptr` points to `self.capacity` valid writable bytes; `&mut self` guarantees
        // exclusive Rust access, and callers synchronize pending `ShmPutImage` completion before
        // borrowing mutably.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), len) }
    }

    /// Detaches the X11 server's SHM resource ID. Callers must ensure no `ShmPutImage` is in
    /// flight before calling `detach`.
    pub(super) fn detach(&mut self, conn: &RustConnection) {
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
pub(super) fn probe(conn: &RustConnection, format_ok: bool) -> ShmStatus {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_format_validation_checks_endianness_depth_bpp_and_scanline_pad() {
        assert!(validate_shm_format(true, true, 24, 32, 32));
        assert!(validate_shm_format(true, true, 32, 32, 32));
        assert!(validate_shm_format(true, true, 24, 32, 16));
        assert!(validate_shm_format(true, true, 24, 32, 8));

        // Big-endian host or MSB-first X server is rejected.
        assert!(!validate_shm_format(false, true, 24, 32, 32));
        assert!(!validate_shm_format(true, false, 24, 32, 32));
        // Unsupported depths, bpp, or 64-bit scanline padding are rejected.
        assert!(!validate_shm_format(true, true, 16, 32, 32));
        assert!(!validate_shm_format(true, true, 24, 24, 32));
        assert!(!validate_shm_format(true, true, 24, 32, 64));
        assert!(!validate_shm_format(true, true, 24, 32, 0));

        assert!(validate_query_version(1, 0));
        assert!(validate_query_version(1, 2));
        assert!(!validate_query_version(0, 9));
    }

    #[test]
    fn segment_resize_reuses_within_bounds_grows_capped_and_shrinks_oversized() {
        let cap = super::super::MAX_FRAME_BYTES;

        // Zero or oversized frames are rejected.
        assert_eq!(initial_alloc_len(0, cap), None);
        assert_eq!(initial_alloc_len(cap + 4, cap), None);
        assert_eq!(plan_segment_resize(4096, 0, cap), None);
        assert_eq!(plan_segment_resize(4096, cap + 4, cap), None);

        // Small resizes within existing capacity reuse the segment.
        assert_eq!(plan_segment_resize(8 * 1024 * 1024, 6 * 1024 * 1024, cap), Some(SegmentAction::Reuse));
        // Small segments below SHM_MIN_SHRINK_BYTES are not churned on shrink.
        assert_eq!(plan_segment_resize(2 * 1024 * 1024, 256 * 1024, cap), Some(SegmentAction::Reuse));

        // Large >4x shrink replaces with a right-sized page-aligned segment.
        assert_eq!(
            plan_segment_resize(32 * 1024 * 1024, 1024 * 1024, cap),
            Some(SegmentAction::Replace { alloc_len: 1024 * 1024 })
        );

        // Growth adds page-aligned headroom without exceeding MAX_FRAME_BYTES.
        match plan_segment_resize(4 * 1024 * 1024, 6 * 1024 * 1024, cap) {
            Some(SegmentAction::Replace { alloc_len }) => {
                assert!(alloc_len >= 6 * 1024 * 1024);
                assert!(alloc_len <= cap);
                assert_eq!(alloc_len % SHM_ALIGN_BYTES, 0);
            }
            other => panic!("expected Replace on growth, got {other:?}"),
        }
        assert_eq!(
            plan_segment_resize(4 * 1024 * 1024, cap, cap),
            Some(SegmentAction::Replace { alloc_len: cap })
        );
    }

    #[test]
    fn validate_put_rect_enforces_frame_segment_and_protocol_bounds() {
        let size = (1920, 1080);
        let frame_bytes = 1920 * 1080 * 4;

        let ok = validate_put_rect([16, 32, 80, 64], size, frame_bytes).unwrap();
        assert_eq!(
            ok,
            ShmPutRect {
                total_width: 1920,
                total_height: 1080,
                src_x: 16,
                src_y: 32,
                src_width: 64,
                src_height: 32,
                dst_x: 16,
                dst_y: 32,
            }
        );

        // Segment smaller than frame is rejected.
        assert!(validate_put_rect([0, 0, 64, 32], size, frame_bytes - 4).is_none());
        // Empty or out-of-frame rects are rejected.
        assert!(validate_put_rect([10, 10, 10, 20], size, frame_bytes).is_none());
        assert!(validate_put_rect([1900, 0, 1921, 32], size, frame_bytes).is_none());
        // Destination coordinates past i16::MAX are rejected cleanly.
        assert!(validate_put_rect([32_768, 0, 32_770, 1], (40_000, 1), 40_000 * 4).is_none());
    }

    #[test]
    fn shm_state_machine_tracks_completion_wraparound_and_permanent_fallback() {
        let mut state = ShmState::new(ShmStatus::Available);
        assert!(state.is_available());
        assert!(!state.is_in_flight());

        // Submit a 3-rect batch wrapping across u16::MAX (65534, 65535, 0).
        state.on_submitted(0x100, 65_534, 0);
        assert!(state.is_in_flight());

        // Mismatched segment or intermediate sequence does not clear in-flight.
        assert!(!state.on_completion(0x999, 0));
        assert!(!state.on_completion(0x100, 65_535));
        assert!(state.is_in_flight());

        // Matching final sequence clears in-flight cleanly.
        assert!(state.on_completion(0x100, 0));
        assert!(!state.is_in_flight());
        assert!(state.is_available());

        // Unrelated X11 error outside the in-flight sequence range does not disable SHM.
        state.on_submitted(0x100, 10, 12);
        assert!(!state.on_error(false, 9));
        assert!(!state.on_error(false, 13));
        assert!(state.is_available());
        assert!(state.is_in_flight());

        // Sync clears in-flight when completion wasn't delivered yet.
        state.on_sync_result(true);
        assert!(!state.is_in_flight());
        assert!(state.is_available());
        assert!(!state.needs_full_socket_repaint());

        // An X11 error matching a non-final request in a wrapped in-flight batch permanently
        // disables SHM and arms a full socket repaint, while keeping the batch in flight until
        // the final request errors/completes or sync succeeds.
        state.on_submitted(0x100, 65_535, 1);
        assert!(state.on_error(false, 0));
        assert!(state.is_in_flight());
        assert!(!state.can_detach());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(state.needs_full_socket_repaint());

        // Error on the final request (`last_seq = 1`) confirms the batch is complete.
        assert!(state.on_error(false, 1));
        assert!(!state.is_in_flight());
        assert!(state.can_detach());

        // Subsequent disable calls preserve the original root-cause reason.
        state.disable(DisableReason::AttachFailed);
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));

        // ShmBadSeg disables even when no transfer is currently tracked and arms full repaint.
        let mut bad_seg_state = ShmState::new(ShmStatus::Available);
        assert!(bad_seg_state.on_error(true, 42));
        assert_eq!(bad_seg_state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(bad_seg_state.needs_full_socket_repaint());
    }

    #[test]
    fn async_shm_error_before_sync_finalization_arms_full_socket_repaint() {
        let mut state = ShmState::new(ShmStatus::Available);
        state.on_submitted(0x200, 10, 12);

        // Poll queued X11 errors (e.g. BadMatch at seq 11) BEFORE finalizing sync so the error
        // still matches the in-flight range, disables SHM, and forces a full socket repaint.
        assert!(state.on_error(false, 11));
        assert!(state.is_in_flight());
        assert!(!state.can_detach());
        state.on_sync_result(true);
        assert!(!state.is_available());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(!state.is_in_flight());
        assert!(!state.has_unconfirmed_in_flight());
        assert!(state.can_detach());
        assert!(state.needs_full_socket_repaint());

        // Clearing after a full socket upload resets the repaint trigger but keeps SHM disabled.
        state.clear_full_socket_repaint();
        assert!(!state.needs_full_socket_repaint());
        assert!(!state.is_available());

        // Direct ShmPutImage submission failure also disables SHM and triggers a full repaint.
        let mut put_fail_state = ShmState::new(ShmStatus::Available);
        put_fail_state.on_put_failed();
        assert_eq!(put_fail_state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(put_fail_state.needs_full_socket_repaint());
    }

    #[test]
    fn failed_sync_does_not_mark_completion_and_blocks_unsafe_detach() {
        let mut state = ShmState::new(ShmStatus::Available);
        state.on_submitted(0x300, 20, 22);

        // A failed `sync()` while in-flight must NOT pretend the transfer completed.
        state.on_sync_result(false);
        assert!(state.is_in_flight());
        assert!(state.has_unconfirmed_in_flight());
        assert!(!state.is_available());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::SyncFailed));
        assert!(state.needs_full_socket_repaint());

        // Abandoning the segment during safe heap demotion clears in-flight tracking without
        // clearing the pending full socket repaint or re-enabling SHM.
        state.on_segment_abandoned();
        assert!(!state.is_in_flight());
        assert!(!state.has_unconfirmed_in_flight());
        assert!(!state.is_available());
        assert!(state.needs_full_socket_repaint());

        // A failed `sync()` when nothing is in flight does not falsely disable SHM.
        let mut idle = ShmState::new(ShmStatus::Available);
        idle.on_sync_result(false);
        assert!(idle.is_available());
        assert!(!idle.is_in_flight());
        assert!(!idle.has_unconfirmed_in_flight());
        assert!(idle.can_detach());
        assert!(!idle.needs_full_socket_repaint());
    }

    #[test]
    fn non_final_batch_error_followed_by_failed_sync_keeps_pending_and_blocks_detach() {
        let mut state = ShmState::new(ShmStatus::Available);
        state.on_submitted(0x400, 30, 32);

        // Non-final request (seq 31 of 30..=32) gets an async X11 error (e.g. BadMatch):
        // disables SHM and arms a full socket repaint, but MUST NOT clear the pending batch
        // while final request 32 is still unconfirmed.
        assert!(state.on_error(false, 31));
        assert!(state.is_in_flight());
        assert!(!state.can_detach());
        assert!(!state.is_available());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(state.needs_full_socket_repaint());

        // Subsequent `conn.sync()` fails while seq 32 is still pending: batch stays pending and
        // unconfirmed so `demote_shm_to_heap` / `Drop` do NOT send `ShmDetach`, while preserving
        // the original `PutFailed` root cause.
        state.on_sync_result(false);
        assert!(state.is_in_flight());
        assert!(state.has_unconfirmed_in_flight());
        assert!(!state.can_detach());
        assert!(!state.is_available());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
        assert!(state.needs_full_socket_repaint());

        // Only when the final request (seq 32) completes or errors does detach become safe.
        let mut completed_late = state;
        assert!(completed_late.on_completion(0x400, 32));
        assert!(!completed_late.is_in_flight());
        assert!(!completed_late.has_unconfirmed_in_flight());
        assert!(completed_late.can_detach());
        assert!(completed_late.needs_full_socket_repaint());

        // Abandoning the segment without detaching clears in-flight tracking while preserving
        // disabled status and the pending full socket repaint.
        state.on_segment_abandoned();
        assert!(!state.is_in_flight());
        assert!(!state.has_unconfirmed_in_flight());
        assert!(state.needs_full_socket_repaint());
    }

    #[test]
    fn shmid_guard_retries_ipc_rmid_in_drop_only_after_failure() {
        use std::cell::Cell;

        let failed_then_ok_calls = Cell::new(0usize);
        {
            let mut guard = ShmidGuard::new(7, |_| {
                let n = failed_then_ok_calls.get() + 1;
                failed_then_ok_calls.set(n);
                n > 1
            });
            assert!(!guard.remove_now());
            assert_eq!(failed_then_ok_calls.get(), 1);
        }
        assert_eq!(failed_then_ok_calls.get(), 2);

        let immediate_ok_calls = Cell::new(0usize);
        {
            let mut guard = ShmidGuard::new(9, |_| {
                immediate_ok_calls.set(immediate_ok_calls.get() + 1);
                true
            });
            assert!(guard.remove_now());
            assert_eq!(immediate_ok_calls.get(), 1);
        }
        assert_eq!(immediate_ok_calls.get(), 1);
    }
}
