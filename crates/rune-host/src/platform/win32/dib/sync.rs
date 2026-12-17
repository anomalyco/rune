//! Explicit state machine and zero-alloc RAM synchronization for double-DIB Win32 `PresentWorker`
//! presentation (`back: Dib` painted by `CpuPainter` -> `front: Dib` blitted off-thread).
//!
//! Keeping the state machine and pixel-copy helpers portable (no Win32 GDI handles) lets unit
//! tests verify every transition and byte-for-byte `UploadPlan` sync parity on all host OSes.

use rune_core::machine::Effects;

use crate::render::cpu_boot::{ScrollBlit, UploadPlan};

/// Exact `(generation, size, stride)` snapshot stored in the front DIB after syncing from `back`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct FrontSync {
    #[doc(hidden)] pub generation: u64,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub stride: usize,
}

/// Explicit lifecycle state of the off-thread Win32 GDI present pipeline.
///
/// Guarantees at most one `BitBlt` is in flight at any time and prevents concurrent reads/writes
/// on the front DIB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresentState {
    /// Worker is idle; the UI thread exclusively owns the front DIB (synced to `synced`, if any).
    Idle { synced: Option<FrontSync> },
    /// Worker is running one atomic `BitBlt` for `in_flight` on the front DIB.
    Presenting { in_flight: FrontSync },
}

impl Default for PresentState {
    fn default() -> Self {
        Self::Idle { synced: None }
    }
}

/// Events driving [`step_present`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresentEvent {
    /// Submit a steady-state dirty-rect frame for `target` to the off-thread `PresentWorker`.
    Submit { target: FrontSync },
    /// The in-flight off-thread `BitBlt` finished; `failed` is `true` if `GetDC` or `BitBlt`
    /// failed so the caller forces a full synchronous recovery blit.
    Completed { failed: bool },
    /// Wait for any in-flight `BitBlt` before synchronous presentation, resize/reallocation,
    /// handover, or window teardown. When `invalidate_front` is `true`, clears the front DIB's
    /// synced snapshot so the next async frame performs a full client RAM copy.
    Drain { invalidate_front: bool },
}

/// Side effects emitted by [`step_present`] in strict execution order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresentEffect {
    /// Block on `PresentWorker::wait()` until the previous `BitBlt` finishes and reclaim `front`.
    WaitWorker,
    /// Sync only the changed pixels (`UploadPlan::blit` + `UploadPlan::uploads`) from `back` into
    /// `front` in RAM because `front` already holds exact `target.generation - 1` at `(size, stride)`.
    SyncIncremental,
    /// Sync the entire active client rect `[0..size]` from `back` into `front` in RAM.
    SyncFull,
    /// Dispatch `(front, hwnd, plan)` to `PresentWorker` for off-thread `BitBlt`.
    DispatchWorker,
}

/// Whether `front` holding `prev` can be updated to `target` incrementally via `UploadPlan`.
#[inline]
const fn can_sync_incremental(prev: Option<FrontSync>, target: FrontSync) -> bool {
    match prev {
        Some(prev) => {
            prev.size.0 == target.size.0
                && prev.size.1 == target.size.1
                && prev.stride == target.stride
                && target.generation != 0
                && prev.generation == target.generation - 1
        }
        None => false,
    }
}

/// Advances the off-thread Win32 present state machine and returns the ordered side effects.
#[doc(hidden)] pub fn step_present(
    state: &mut PresentState,
    event: PresentEvent,
) -> Effects<PresentEffect> {
    match (*state, event) {
        (PresentState::Idle { synced }, PresentEvent::Submit { target }) => {
            *state = PresentState::Presenting { in_flight: target };
            if synced == Some(target) {
                Effects::one(PresentEffect::DispatchWorker)
            } else if can_sync_incremental(synced, target) {
                Effects::two(
                    PresentEffect::SyncIncremental,
                    PresentEffect::DispatchWorker,
                )
            } else {
                Effects::two(PresentEffect::SyncFull, PresentEffect::DispatchWorker)
            }
        }
        (PresentState::Presenting { in_flight }, PresentEvent::Submit { target }) => {
            let mut effects = Effects::one(PresentEffect::WaitWorker);
            if in_flight == target {
                // `front` already holds `target` once the in-flight read completes.
            } else if can_sync_incremental(Some(in_flight), target) {
                effects.push(PresentEffect::SyncIncremental);
            } else {
                effects.push(PresentEffect::SyncFull);
            }
            effects.push(PresentEffect::DispatchWorker);
            *state = PresentState::Presenting { in_flight: target };
            effects
        }
        (PresentState::Presenting { in_flight }, PresentEvent::Completed { failed }) => {
            *state = PresentState::Idle {
                synced: (!failed).then_some(in_flight),
            };
            Effects::none()
        }
        (PresentState::Idle { .. }, PresentEvent::Completed { .. }) => Effects::none(),
        (PresentState::Presenting { in_flight }, PresentEvent::Drain { invalidate_front }) => {
            *state = PresentState::Idle {
                synced: (!invalidate_front).then_some(in_flight),
            };
            Effects::one(PresentEffect::WaitWorker)
        }
        (PresentState::Idle { synced }, PresentEvent::Drain { invalidate_front }) => {
            *state = PresentState::Idle {
                synced: (!invalidate_front).then_some(synced).flatten(),
            };
            Effects::none()
        }
    }
}

/// Validates that `front` and `back` can hold a `size` BGRA8 client region at row pitch `stride`.
#[inline]
fn validate_sync_buffers(front: &[u8], back: &[u8], stride: usize, size: (u32, u32)) -> bool {
    let Some(row_bytes) = (size.0 as usize).checked_mul(4) else {
        return false;
    };
    if stride < row_bytes {
        return false;
    }
    let Some(min_bytes) = (size.1 as usize).checked_mul(stride) else {
        return false;
    };
    front.len() >= min_bytes && back.len() >= min_bytes
}

/// Copies the entire active client region `[0..size.0, 0..size.1)` from `back` into `front`
/// without touching uncommitted padding columns or trailing display-capacity rows.
#[doc(hidden)] pub fn sync_front_full(
    front: &mut [u8],
    back: &[u8],
    stride: usize,
    size: (u32, u32),
) -> bool {
    if !validate_sync_buffers(front, back, stride, size) {
        return false;
    }
    if size.0 == 0 || size.1 == 0 {
        return true;
    }
    let row_bytes = size.0 as usize * 4;
    if row_bytes == stride {
        let total = size.1 as usize * stride;
        front[..total].copy_from_slice(&back[..total]);
    } else {
        for y in 0..size.1 as usize {
            let off = y * stride;
            front[off..off + row_bytes].copy_from_slice(&back[off..off + row_bytes]);
        }
    }
    true
}

/// Applies an in-place 2D scroll self-copy on `front` using `copy_within` (`memmove`) in the
/// overlap-safe row direction (top-to-bottom when `dst_y <= src_y`, bottom-to-top when
/// `dst_y > src_y`).
fn apply_scroll_blit_in_place(front: &mut [u8], stride: usize, blit: ScrollBlit) {
    let row_bytes = blit.width as usize * 4;
    let height = blit.height as usize;
    if blit.src_x == 0 && blit.dst_x == 0 && row_bytes == stride {
        let src_start = blit.src_y as usize * stride;
        let src_end = src_start + height * stride;
        let dst_start = blit.dst_y as usize * stride;
        front.copy_within(src_start..src_end, dst_start);
        return;
    }
    let src_x_off = blit.src_x as usize * 4;
    let dst_x_off = blit.dst_x as usize * 4;
    let src_y = blit.src_y as usize;
    let dst_y = blit.dst_y as usize;
    if dst_y <= src_y {
        for row in 0..height {
            let src = (src_y + row) * stride + src_x_off;
            let dst = (dst_y + row) * stride + dst_x_off;
            front.copy_within(src..src + row_bytes, dst);
        }
    } else {
        for row in (0..height).rev() {
            let src = (src_y + row) * stride + src_x_off;
            let dst = (dst_y + row) * stride + dst_x_off;
            front.copy_within(src..src + row_bytes, dst);
        }
    }
}

/// Syncs only the changed pixels described by `plan` (`blit` + `uploads`) from `back` into `front`
/// in RAM, assuming `front` already matches `back`'s previous frame at `(size, stride)`.
///
/// Falls back to [`sync_front_full`] if `plan.blit` fails bounds validation against `size`.
#[doc(hidden)] pub fn sync_front_incremental(
    front: &mut [u8],
    back: &[u8],
    stride: usize,
    size: (u32, u32),
    plan: &UploadPlan<'_>,
) -> bool {
    if !validate_sync_buffers(front, back, stride, size) {
        return false;
    }
    if size.0 == 0 || size.1 == 0 {
        return true;
    }
    if let Some(blit) = plan.blit {
        if !blit.is_valid_for(size) {
            return sync_front_full(front, back, stride, size);
        }
        apply_scroll_blit_in_place(front, stride, blit);
    }
    for &[raw_x0, raw_y0, raw_x1, raw_y1] in plan.uploads {
        let x0 = raw_x0.min(size.0);
        let x1 = raw_x1.min(size.0);
        let y0 = raw_y0.min(size.1);
        let y1 = raw_y1.min(size.1);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let x_off = x0 as usize * 4;
        let row_bytes = (x1 - x0) as usize * 4;
        if x0 == 0 && row_bytes == stride {
            let start = y0 as usize * stride;
            let end = y1 as usize * stride;
            front[start..end].copy_from_slice(&back[start..end]);
        } else {
            for y in y0 as usize..y1 as usize {
                let off = y * stride + x_off;
                front[off..off + row_bytes].copy_from_slice(&back[off..off + row_bytes]);
            }
        }
    }
    true
}
