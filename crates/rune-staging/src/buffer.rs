//! Non-generic growable GPU buffers and 2D texture readback staging buffers.

/// Consecutive quiet trim ticks with sustained `>= 2×` power-of-two slack required before
/// [`GrowBuffer::shrink_if_oversized`] shrinks a buffer below the immediate `4×` threshold.
pub(crate) const COOLDOWN_SHRINK_TICKS: u8 = 4;
const _: () = assert!(COOLDOWN_SHRINK_TICKS >= 2);

/// Byte threshold at/above which [`GrowBuffer::grow`] switches from power-of-two doubling to
/// `1.5×` geometric growth rounded up to clean `256`-item / `32 KiB` multiples (`512 KiB`).
pub(crate) const GROW_GEOMETRIC_THRESHOLD_BYTES: u64 = 512 << 10;

/// Minimum item-count quantum for `1.5×` geometric [`GrowBuffer`] growth (`256` items).
const GROW_MIN_ITEM_QUANTUM: usize = 256;

/// Minimum byte quantum for `1.5×` geometric [`GrowBuffer`] growth (`32 KiB`, matching `256`
/// 128-byte `Instance` slots).
const GROW_MIN_BYTE_QUANTUM: u64 = 32 << 10;

/// Explicit cooldown state machine for `2×` power-of-two shrink on [`GrowBuffer`].
///
/// Immediate `>= 4×` shrink runs on the first trim tick. When slack sits in the `2×..4×` band,
/// the buffer stays warm across brief dips; after [`COOLDOWN_SHRINK_TICKS`] consecutive quiet
/// trim ticks with no intervening demand above `cur_bytes / 2`, an empty buffer (`used_bytes == 0`)
/// shrinks immediately while a populated buffer (`used_bytes > 0`) transitions to
/// [`Self::ReadyToShrink`] so any direct `draw()` before the next `prepare()` still reads live
/// geometry, and the next [`GrowBuffer::ensure`] recreates the smaller buffer right before writing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownState {
    /// Peak demand recently exceeded half the current buffer (or the buffer was just allocated).
    Active,
    /// `streak` consecutive periodic trim ticks (`1..COOLDOWN_SHRINK_TICKS`) observed sustained
    /// `>= 2×` power-of-two slack with no intervening demand above `cur_bytes / 2`.
    Quiet { streak: u8 },
    /// Sustained `2×` slack reached [`COOLDOWN_SHRINK_TICKS`] while live data was present
    /// (`used_bytes > 0`); wait until the next [`GrowBuffer::ensure`] (or an empty trim) to
    /// replace the GPU buffer at `target_capacity`.
    ReadyToShrink { target_capacity: usize },
}

/// Events driving [`CooldownState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownEvent {
    /// A frame requested `demand_bytes` (`count` items) against a buffer of `cur_bytes`
    /// (`stride` bytes/item, `self_min_bytes` floor).
    Demand {
        count: usize,
        demand_bytes: u64,
        cur_bytes: u64,
        self_min_bytes: u64,
        stride: usize,
    },
    /// The underlying GPU buffer was allocated, grown, or shrunk.
    Reallocated,
    /// A periodic trim tick checked whether `cur_bytes` has sustained `>= 2×` power-of-two slack:
    /// `Some((target_capacity, has_live))` when eligible, or `None` when not eligible.
    TrimTick { eligible_2x: Option<(usize, bool)> },
}

/// Effect returned by [`CooldownState::step`] for the caller to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownEffect {
    None,
    /// Shrink the buffer now to this item capacity.
    Shrink(usize),
}

impl CooldownState {
    /// Transitions `self` on `event` and returns whether the caller should shrink the buffer.
    #[inline]
    pub(crate) fn step(&mut self, event: CooldownEvent) -> CooldownEffect {
        let (next, effect) = match (*self, event) {
            (_, CooldownEvent::Reallocated) => (Self::Active, CooldownEffect::None),
            (
                Self::ReadyToShrink { target_capacity },
                CooldownEvent::Demand { count, demand_bytes, cur_bytes, self_min_bytes, stride },
            ) => {
                if demand_bytes > cur_bytes / 2 {
                    (Self::Active, CooldownEffect::None)
                } else {
                    let shrink_cap = count
                        .checked_next_power_of_two()
                        .unwrap_or(count)
                        .max(target_capacity);
                    let new_bytes = (shrink_cap as u64)
                        .saturating_mul(stride as u64)
                        .max(self_min_bytes);
                    if new_bytes < cur_bytes {
                        (Self::Active, CooldownEffect::Shrink(shrink_cap))
                    } else {
                        (Self::Active, CooldownEffect::None)
                    }
                }
            }
            (state, CooldownEvent::Demand { demand_bytes, cur_bytes, .. }) => {
                if demand_bytes > cur_bytes / 2 {
                    (Self::Active, CooldownEffect::None)
                } else {
                    (state, CooldownEffect::None)
                }
            }
            (_, CooldownEvent::TrimTick { eligible_2x: None }) => {
                (Self::Active, CooldownEffect::None)
            }
            (Self::Active, CooldownEvent::TrimTick { eligible_2x: Some(_) }) => {
                (Self::Quiet { streak: 1 }, CooldownEffect::None)
            }
            (
                Self::Quiet { streak },
                CooldownEvent::TrimTick { eligible_2x: Some((cap, has_live)) },
            ) => {
                let next_streak = streak.saturating_add(1);
                if next_streak >= COOLDOWN_SHRINK_TICKS {
                    if has_live {
                        (Self::ReadyToShrink { target_capacity: cap }, CooldownEffect::None)
                    } else {
                        (Self::Active, CooldownEffect::Shrink(cap))
                    }
                } else {
                    (Self::Quiet { streak: next_streak }, CooldownEffect::None)
                }
            }
            (
                Self::ReadyToShrink { .. },
                CooldownEvent::TrimTick { eligible_2x: Some((cap, has_live)) },
            ) => {
                if has_live {
                    (Self::ReadyToShrink { target_capacity: cap }, CooldownEffect::None)
                } else {
                    (Self::Active, CooldownEffect::Shrink(cap))
                }
            }
        };
        *self = next;
        effect
    }
}

/// A GPU buffer holding fixed-stride items that grows to the next power of two when `ensure`
/// sees a count past its current capacity.
///
/// On the steady path `ensure` is a single comparison and allocates nothing. When it returns
/// `true`, the underlying [`rune_gpu::Buffer`] was replaced and callers must rebind or rewrite.
pub struct GrowBuffer {
    buffer: crate::OwnedBuffer,
    label: &'static str,
    usage: rune_gpu::BufferUsages,
    stride: usize,
    min_bytes: u64,
    capacity: usize,
    cooldown: CooldownState,
}

impl GrowBuffer {
    /// Allocates a buffer for `initial_capacity` items of `stride` bytes, floored to `min_bytes`.
    pub fn new(
        device: &rune_gpu::Device,
        label: &'static str,
        usage: rune_gpu::BufferUsages,
        stride: usize,
        initial_capacity: usize,
        min_bytes: u64,
    ) -> Self {
        let buffer = Self::alloc(device, label, usage, stride, initial_capacity, min_bytes);
        Self {
            buffer,
            label,
            usage,
            stride,
            min_bytes,
            capacity: initial_capacity,
            cooldown: CooldownState::Active,
        }
    }

    /// Ensures room for at least `count` items (or completes a deferred `2×` cooldown shrink right
    /// before the caller uploads fresh items). Returns `true` if the underlying [`rune_gpu::Buffer`]
    /// was replaced and callers must rebind or rewrite.
    #[inline]
    pub fn ensure(&mut self, device: &rune_gpu::Device, count: usize) -> bool {
        if count > self.capacity {
            self.grow(device, count);
            return true;
        }
        if !matches!(self.cooldown, CooldownState::Active) {
            let demand_bytes = (count as u64).saturating_mul(self.stride as u64);
            if let CooldownEffect::Shrink(new_cap) = self.cooldown.step(CooldownEvent::Demand {
                count,
                demand_bytes,
                cur_bytes: self.buffer.size(),
                self_min_bytes: self.min_bytes,
                stride: self.stride,
            }) {
                self.reallocate(device, new_cap);
                return true;
            }
        }
        false
    }

    /// Like [`Self::ensure`], but when `force_recreate` is `true` unconditionally allocates a
    /// fresh [`rune_gpu::Buffer`] (at least the current or grown capacity) so any held unsubmitted
    /// encoders retain sole ownership of the prior buffer.
    #[inline]
    pub fn ensure_or_recreate(&mut self, device: &rune_gpu::Device, count: usize, force_recreate: bool) -> bool {
        if force_recreate {
            let new_cap = self.capacity.max(next_growth_capacity(self.capacity, count, self.stride));
            self.reallocate(device, new_cap);
            return true;
        }
        self.ensure(device, count)
    }

    #[cold]
    fn grow(&mut self, device: &rune_gpu::Device, count: usize) {
        let new_cap = next_growth_capacity(self.capacity, count, self.stride);
        self.reallocate(device, new_cap);
    }

    #[cold]
    fn reallocate(&mut self, device: &rune_gpu::Device, new_cap: usize) {
        self.capacity = new_cap;
        self.buffer = Self::alloc(device, self.label, self.usage, self.stride, self.capacity, self.min_bytes);
        self.cooldown.step(CooldownEvent::Reallocated);
    }

    /// Recreates the buffer at a smaller power-of-two byte size when its current allocation is
    /// strictly above `min_bytes` (and the buffer's own floor) and either:
    /// - at least `4×` `used_bytes.max(min_bytes)` (immediate shrink), or
    /// - at least `2×` `used_bytes.max(min_bytes).next_power_of_two()` for
    ///   [`COOLDOWN_SHRINK_TICKS`] consecutive quiet trim ticks without an intervening demand
    ///   burst above `cur_bytes / 2` (shrinking immediately when `used_bytes == 0`, or deferring
    ///   into [`CooldownState::ReadyToShrink`] so live GPU contents stay intact for any direct
    ///   draw until the next [`Self::ensure`] upload).
    ///
    /// Returns `true` when the underlying [`rune_gpu::Buffer`] was replaced; callers must invalidate
    /// any diff baseline or bind group referencing the old buffer. Call only between frames
    /// (in-flight GPU submissions retain their own reference to the replaced buffer).
    pub fn shrink_if_oversized(&mut self, device: &rune_gpu::Device, used_bytes: u64, min_bytes: u64) -> bool {
        let new_cap = match shrink_plan(
            self.buffer.size(),
            used_bytes,
            min_bytes,
            self.min_bytes,
            self.stride,
        ) {
            ShrinkPlan::Immediate(cap) => cap,
            ShrinkPlan::Cooldown(cap) => {
                let CooldownEffect::Shrink(target) = self.cooldown.step(CooldownEvent::TrimTick {
                    eligible_2x: Some((cap, used_bytes > 0)),
                }) else {
                    return false;
                };
                target
            }
            ShrinkPlan::None => {
                self.cooldown.step(CooldownEvent::TrimTick { eligible_2x: None });
                return false;
            }
        };
        self.reallocate(device, new_cap);
        true
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn cooldown_state(&self) -> CooldownState {
        self.cooldown
    }

    fn alloc(
        device: &rune_gpu::Device,
        label: &'static str,
        usage: rune_gpu::BufferUsages,
        stride: usize,
        capacity: usize,
        min_bytes: u64,
    ) -> crate::OwnedBuffer {
        crate::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some(label),
            size: (capacity as u64).saturating_mul(stride as u64).max(min_bytes),
            usage,
            mapped_at_creation: false,
        }))
    }

    #[inline]
    pub fn buffer(&self) -> &rune_gpu::Buffer {
        &self.buffer
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn as_entire_binding(&self) -> rune_gpu::BindingResource<'_> {
        self.buffer.as_entire_binding()
    }

    #[inline]
    pub fn slice<S: std::ops::RangeBounds<rune_gpu::BufferAddress>>(&self, bounds: S) -> rune_gpu::BufferSlice<'_> {
        self.buffer.slice(bounds)
    }
}

/// Computes the next item capacity for [`GrowBuffer::grow`] when `count > cur_cap`.
///
/// Preserves power-of-two doubling below [`GROW_GEOMETRIC_THRESHOLD_BYTES`] (`512 KiB`, and for
/// cold jumps up to `1 MiB`). Once at/above `512 KiB` (or on jumps past `1 MiB`), grows
/// geometrically by `1.5×` rounded up to clean `256`-item / `32 KiB` multiples, capped at
/// `count.next_power_of_two()` (and `u64::MAX / stride`) so growth never overshoots the previous
/// power-of-two policy. Crossing `1 MiB` (`8,193`–`8,200` 128-byte instances) steps to `1.5 MiB`
/// (`12,288`) instead of `2 MiB` (`16,384`).
pub(crate) fn next_growth_capacity(cur_cap: usize, count: usize, stride: usize) -> usize {
    if stride == 0 || count == 0 {
        return count;
    }
    let Some(pow2) = count.checked_next_power_of_two() else {
        return count;
    };
    let stride_u64 = stride as u64;
    let max_items = usize::try_from(u64::MAX / stride_u64).unwrap_or(usize::MAX);
    if count >= max_items {
        return count;
    }
    let cap_ceiling = pow2.min(max_items).max(count);
    let cur_bytes = (cur_cap as u64).saturating_mul(stride_u64);
    let pow2_bytes = (pow2 as u64).saturating_mul(stride_u64);

    if cur_bytes < GROW_GEOMETRIC_THRESHOLD_BYTES
        && pow2_bytes <= GROW_GEOMETRIC_THRESHOLD_BYTES.saturating_mul(2)
    {
        return cap_ceiling;
    }

    let quantum = usize::try_from(GROW_MIN_BYTE_QUANTUM.div_ceil(stride_u64))
        .unwrap_or(GROW_MIN_ITEM_QUANTUM)
        .max(GROW_MIN_ITEM_QUANTUM)
        .checked_next_multiple_of(GROW_MIN_ITEM_QUANTUM)
        .unwrap_or(GROW_MIN_ITEM_QUANTUM);

    let speculative = if cur_bytes >= GROW_GEOMETRIC_THRESHOLD_BYTES {
        let mut cap = cur_cap.max(1);
        while cap < count {
            let Some(next) = cap.checked_add((cap / 2).max(1)) else {
                return cap_ceiling;
            };
            let Some(aligned) = next.checked_next_multiple_of(quantum) else {
                return cap_ceiling;
            };
            cap = aligned.max(next);
        }
        cap
    } else {
        let half = pow2 / 2;
        let mid = half
            .saturating_add(half / 2)
            .checked_next_multiple_of(quantum)
            .unwrap_or(cap_ceiling);
        if count <= mid { mid } else { cap_ceiling }
    };

    speculative.min(cap_ceiling).max(count)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShrinkPlan {
    /// At/below floor, invalid stride, or `< 2×` power-of-two slack.
    None,
    /// `cur_bytes >= 4 * needed`: shrink immediately to this item capacity.
    Immediate(usize),
    /// `cur_bytes >= 2 * needed.next_power_of_two()` (`< 4 * needed`): shrink to this item capacity
    /// once [`CooldownState`] reaches [`COOLDOWN_SHRINK_TICKS`] consecutive quiet trim ticks.
    Cooldown(usize),
}

fn shrink_plan(
    cur_bytes: u64,
    used_bytes: u64,
    min_bytes: u64,
    self_min_bytes: u64,
    stride: usize,
) -> ShrinkPlan {
    let Ok(stride_u64) = u64::try_from(stride) else {
        return ShrinkPlan::None;
    };
    if stride_u64 == 0 {
        return ShrinkPlan::None;
    }
    let floor = min_bytes.max(self_min_bytes).max(stride_u64);
    if cur_bytes <= floor {
        return ShrinkPlan::None;
    }
    let needed = used_bytes.max(floor);
    let target_bytes = needed.checked_next_power_of_two().unwrap_or(needed).max(floor);
    let Ok(new_cap) = usize::try_from(target_bytes.div_ceil(stride_u64)) else {
        return ShrinkPlan::None;
    };
    let new_bytes = (new_cap as u64).saturating_mul(stride_u64).max(self_min_bytes);
    if new_bytes >= cur_bytes {
        return ShrinkPlan::None;
    }
    if needed.checked_mul(4).is_some_and(|t| cur_bytes >= t) {
        ShrinkPlan::Immediate(new_cap)
    } else if target_bytes.checked_mul(2).is_some_and(|t| cur_bytes >= t) {
        ShrinkPlan::Cooldown(new_cap)
    } else {
        ShrinkPlan::None
    }
}

/// Row stride in bytes for a texture copy of `width` pixels at `bytes_per_pixel` bytes each,
/// rounded up to [`rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT`]. A stride past `u32::MAX` saturates to
/// the largest aligned `u32`, which no texture copy fits in.
#[inline]
pub const fn padded_row_bytes(width: u32, bytes_per_pixel: u32) -> u32 {
    let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;
    let padded = (width as u64 * bytes_per_pixel as u64).div_ceil(align) * align;
    let max = u32::MAX as u64 / align * align;
    if padded > max { max as u32 } else { padded as u32 }
}

/// Fallible [`unpad_rows`]: reserves the tightly packed output with [`Vec::try_reserve_exact`]
/// and returns `None` instead of aborting when the byte count overflows `usize` or allocation fails.
pub fn try_unpad_rows(data: &[u8], row_bytes: usize, height: u32, padded_row: u32) -> Option<Vec<u8>> {
    let rows = if row_bytes == 0 || height == 0 || data.len() < row_bytes {
        0
    } else if padded_row == 0 {
        height as usize
    } else {
        ((data.len() - row_bytes) / padded_row as usize).saturating_add(1).min(height as usize)
    };
    let cap = rows.checked_mul(row_bytes)?;
    let mut out = Vec::new();
    out.try_reserve_exact(cap).ok()?;
    for y in 0..rows {
        let Some(start) = y.checked_mul(padded_row as usize) else { break };
        let Some(row) = start.checked_add(row_bytes).and_then(|end| data.get(start..end)) else { break };
        out.extend_from_slice(row);
    }
    Some(out)
}

/// Copies `height` tightly packed rows of `row_bytes` bytes each out of a buffer whose rows are
/// `padded_row` bytes apart. Stops at the first row `data` doesn't hold whole.
pub fn unpad_rows(data: &[u8], row_bytes: usize, height: u32, padded_row: u32) -> Vec<u8> {
    try_unpad_rows(data, row_bytes, height, padded_row)
        .expect("failed to allocate unpadded row buffer")
}

/// A reusable `COPY_DST | MAP_READ` buffer sized to read back a 2D texture.
pub struct Readback {
    buffer: crate::OwnedBuffer,
    width: u32,
    height: u32,
    bytes_per_pixel: u32,
    padded_row: u32,
}

impl Readback {
    pub fn new(device: &rune_gpu::Device, label: &'static str, width: u32, height: u32, bytes_per_pixel: u32) -> Self {
        let padded_row = padded_row_bytes(width, bytes_per_pixel);
        let buffer = crate::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some(label),
            size: u64::from(padded_row) * u64::from(height),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        }));
        Self { buffer, width, height, bytes_per_pixel, padded_row }
    }

    #[inline]
    pub fn buffer(&self) -> &rune_gpu::Buffer {
        &self.buffer
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn padded_row(&self) -> u32 {
        self.padded_row
    }

    #[inline]
    pub fn row_bytes(&self) -> usize {
        (self.width as usize).saturating_mul(self.bytes_per_pixel as usize)
    }

    /// Records a copy of `texture`'s mip 0 from `(0, 0, 0)` into this readback buffer.
    pub fn copy_from(&self, encoder: &mut rune_gpu::CommandEncoder, texture: &rune_gpu::Texture) {
        self.copy_from_origin(encoder, texture, rune_gpu::Origin3d::ZERO);
    }

    /// Records a copy of `texture`'s mip 0 starting at `origin` into this readback buffer.
    pub fn copy_from_origin(&self, encoder: &mut rune_gpu::CommandEncoder, texture: &rune_gpu::Texture, origin: rune_gpu::Origin3d) {
        crate::track_encoder(encoder);
        encoder.copy_texture_to_buffer(
            rune_gpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin,
                aspect: rune_gpu::TextureAspect::All,
            },
            rune_gpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            rune_gpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
        );
    }

    /// Unpads pixels out of an already-mapped buffer using fallible allocation and unmaps it,
    /// returning an error if the buffer is not mapped or allocation fails.
    pub fn try_take_mapped_fallible(&self) -> Result<Vec<u8>, &'static str> {
        let out = {
            let data = self
                .buffer
                .slice(..)
                .get_mapped_range()
                .map_err(|_| "GPU readback buffer was not mapped")?;
            try_unpad_rows(&data, self.row_bytes(), self.height, self.padded_row)
        };
        self.buffer.unmap();
        out.ok_or("failed to allocate GPU readback pixel buffer")
    }

    /// Unpads pixels out of an already-mapped buffer and unmaps it, returning `None` if the
    /// buffer is not mapped or allocation fails.
    pub fn try_take_mapped(&self) -> Option<Vec<u8>> {
        self.try_take_mapped_fallible().ok()
    }

    /// Unpads pixels out of an already-mapped buffer and unmaps it.
    pub fn take_mapped(&self) -> Vec<u8> {
        self.try_take_mapped().expect("mapped range")
    }

    /// Blocks until `copy_from` finishes, maps the buffer, unpads rows, and unmaps.
    /// Returns `None` if polling or mapping fails.
    pub fn try_read(&self, device: &rune_gpu::Device) -> Option<Vec<u8>> {
        // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
        // then) would abort the process. A failed map shows as `try_take_mapped`'s `None`.
        self.buffer.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
        wait(device).then_some(())?;
        self.try_take_mapped()
    }

    /// Blocks until `copy_from` finishes, maps the buffer, unpads rows, and unmaps.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read(&self, device: &rune_gpu::Device) -> Vec<u8> {
        self.buffer.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
        assert!(wait(device), "poll: the GPU device is lost");
        self.take_mapped()
    }
}

/// Waits for the device's work; false on a lost or removed device (`crate::health::poll`).
fn wait(device: &rune_gpu::Device) -> bool {
    crate::health::poll(device, rune_gpu::PollType::wait_indefinitely()).is_ok()
}

#[cfg(test)]
#[path = "buffer_tests.rs"]
mod buffer_tests;
