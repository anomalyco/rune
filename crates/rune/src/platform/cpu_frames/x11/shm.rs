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
}

impl ShmState {
    pub(super) fn new(status: ShmStatus) -> Self {
        Self { status, pending: None }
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

    /// Permanently disables MIT-SHM for this surface, preserving the first recorded root cause.
    pub(super) fn disable(&mut self, reason: DisableReason) {
        if self.status == ShmStatus::Available {
            self.status = ShmStatus::Disabled(reason);
        }
    }

    /// Records a batch of `ShmPutImage` requests (`first_seq..=last_seq`) whose final request
    /// asked for an `ShmCompletion` event.
    pub(super) fn on_submitted(&mut self, seg: shm::Seg, first_seq: u16, last_seq: u16) {
        self.pending = Some(PendingTransfer { seg, first_seq, last_seq });
    }

    /// Processes an incoming `ShmCompletion` event; returns `true` when it completes the pending
    /// transfer.
    pub(super) fn on_completion(&mut self, seg: shm::Seg, sequence: u16) -> bool {
        let Some(pending) = self.pending else {
            return false;
        };
        if pending.seg == seg && pending.last_seq == sequence {
            self.pending = None;
            return true;
        }
        false
    }

    /// Processes an incoming X11 error event; returns `true` if the error belonged to MIT-SHM and
    /// permanently disabled SHM for this surface.
    pub(super) fn on_error(&mut self, is_bad_seg: bool, sequence: u16) -> bool {
        let matches_pending = self
            .pending
            .is_some_and(|p| seq_in_range(sequence, p.first_seq, p.last_seq));
        if is_bad_seg || matches_pending {
            self.pending = None;
            self.disable(DisableReason::PutFailed);
            return true;
        }
        false
    }

    /// Marks any in-flight transfer complete after a synchronous X11 round-trip (`GetInputFocus`).
    pub(super) fn on_synced(&mut self) {
        self.pending = None;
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

/// RAII guard ensuring `shmctl(IPC_RMID)` always runs even on early error returns.
struct ShmidGuard {
    shmid: libc::c_int,
    removed: bool,
}

impl ShmidGuard {
    fn remove_now(&mut self) {
        if !self.removed {
            self.removed = true;
            // SAFETY: `self.shmid` was returned by a successful `libc::shmget` and has not yet
            // been marked with `IPC_RMID`. Passing null `buf` is specified by POSIX for `IPC_RMID`.
            unsafe {
                libc::shmctl(self.shmid, libc::IPC_RMID, std::ptr::null_mut());
            }
        }
    }
}

impl Drop for ShmidGuard {
    fn drop(&mut self) {
        self.remove_now();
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
        let mut guard = ShmidGuard { shmid, removed: false };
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
        guard.remove_now();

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
        state.on_synced();
        assert!(!state.is_in_flight());
        assert!(state.is_available());

        // An X11 error matching a wrapped in-flight batch permanently disables SHM.
        state.on_submitted(0x100, 65_535, 1);
        assert!(state.on_error(false, 0));
        assert!(!state.is_in_flight());
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));

        // Subsequent disable calls preserve the original root-cause reason.
        state.disable(DisableReason::AttachFailed);
        assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));

        // ShmBadSeg disables even when no transfer is currently tracked.
        let mut bad_seg_state = ShmState::new(ShmStatus::Available);
        assert!(bad_seg_state.on_error(true, 42));
        assert_eq!(bad_seg_state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    }
}
