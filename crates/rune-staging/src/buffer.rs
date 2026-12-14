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
/// `true`, the underlying [`wgpu::Buffer`] was replaced and callers must rebind or rewrite.
pub struct GrowBuffer {
    buffer: crate::OwnedBuffer,
    label: &'static str,
    usage: wgpu::BufferUsages,
    stride: usize,
    min_bytes: u64,
    capacity: usize,
    cooldown: CooldownState,
}

impl GrowBuffer {
    /// Allocates a buffer for `initial_capacity` items of `stride` bytes, floored to `min_bytes`.
    pub fn new(
        device: &wgpu::Device,
        label: &'static str,
        usage: wgpu::BufferUsages,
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
    /// before the caller uploads fresh items). Returns `true` if the underlying [`wgpu::Buffer`]
    /// was replaced and callers must rebind or rewrite.
    #[inline]
    pub fn ensure(&mut self, device: &wgpu::Device, count: usize) -> bool {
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
    /// fresh [`wgpu::Buffer`] (at least the current or grown capacity) so any held unsubmitted
    /// encoders retain sole ownership of the prior buffer.
    #[inline]
    pub fn ensure_or_recreate(&mut self, device: &wgpu::Device, count: usize, force_recreate: bool) -> bool {
        if force_recreate {
            let new_cap = self.capacity.max(next_growth_capacity(self.capacity, count, self.stride));
            self.reallocate(device, new_cap);
            return true;
        }
        self.ensure(device, count)
    }

    #[cold]
    fn grow(&mut self, device: &wgpu::Device, count: usize) {
        let new_cap = next_growth_capacity(self.capacity, count, self.stride);
        self.reallocate(device, new_cap);
    }

    #[cold]
    fn reallocate(&mut self, device: &wgpu::Device, new_cap: usize) {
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
    /// Returns `true` when the underlying [`wgpu::Buffer`] was replaced; callers must invalidate
    /// any diff baseline or bind group referencing the old buffer. Call only between frames
    /// (in-flight GPU submissions retain their own reference to the replaced buffer).
    pub fn shrink_if_oversized(&mut self, device: &wgpu::Device, used_bytes: u64, min_bytes: u64) -> bool {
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
        device: &wgpu::Device,
        label: &'static str,
        usage: wgpu::BufferUsages,
        stride: usize,
        capacity: usize,
        min_bytes: u64,
    ) -> crate::OwnedBuffer {
        crate::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: (capacity as u64).saturating_mul(stride as u64).max(min_bytes),
            usage,
            mapped_at_creation: false,
        }))
    }

    #[inline]
    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn as_entire_binding(&self) -> wgpu::BindingResource<'_> {
        self.buffer.as_entire_binding()
    }

    #[inline]
    pub fn slice<S: std::ops::RangeBounds<wgpu::BufferAddress>>(&self, bounds: S) -> wgpu::BufferSlice<'_> {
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
/// rounded up to [`wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`]. A stride past `u32::MAX` saturates to
/// the largest aligned `u32`, which no texture copy fits in.
#[inline]
pub const fn padded_row_bytes(width: u32, bytes_per_pixel: u32) -> u32 {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;
    let padded = (width as u64 * bytes_per_pixel as u64).div_ceil(align) * align;
    let max = u32::MAX as u64 / align * align;
    if padded > max { max as u32 } else { padded as u32 }
}

/// Copies `height` tightly packed rows of `row_bytes` bytes each out of a buffer whose rows are
/// `padded_row` bytes apart. Stops at the first row `data` doesn't hold whole.
pub fn unpad_rows(data: &[u8], row_bytes: usize, height: u32, padded_row: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(row_bytes.saturating_mul(height as usize).min(data.len()));
    for y in 0..height as usize {
        let Some(start) = y.checked_mul(padded_row as usize) else { break };
        let Some(row) = start.checked_add(row_bytes).and_then(|end| data.get(start..end)) else { break };
        out.extend_from_slice(row);
    }
    out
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
    pub fn new(device: &wgpu::Device, label: &'static str, width: u32, height: u32, bytes_per_pixel: u32) -> Self {
        let padded_row = padded_row_bytes(width, bytes_per_pixel);
        let buffer = crate::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        }));
        Self { buffer, width, height, bytes_per_pixel, padded_row }
    }

    #[inline]
    pub fn buffer(&self) -> &wgpu::Buffer {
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
        self.width as usize * self.bytes_per_pixel as usize
    }

    /// Records a copy of `texture`'s mip 0 from `(0, 0, 0)` into this readback buffer.
    pub fn copy_from(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
        self.copy_from_origin(encoder, texture, wgpu::Origin3d::ZERO);
    }

    /// Records a copy of `texture`'s mip 0 starting at `origin` into this readback buffer.
    pub fn copy_from_origin(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, origin: wgpu::Origin3d) {
        crate::track_encoder(encoder);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
        );
    }

    /// Unpads pixels out of an already-mapped buffer and unmaps it, returning `None` if the
    /// buffer is not mapped.
    pub fn try_take_mapped(&self) -> Option<Vec<u8>> {
        let out = {
            let data = self.buffer.slice(..).get_mapped_range().ok()?;
            unpad_rows(&data, self.row_bytes(), self.height, self.padded_row)
        };
        self.buffer.unmap();
        Some(out)
    }

    /// Unpads pixels out of an already-mapped buffer and unmaps it.
    pub fn take_mapped(&self) -> Vec<u8> {
        self.try_take_mapped().expect("mapped range")
    }

    /// Blocks until `copy_from` finishes, maps the buffer, unpads rows, and unmaps.
    /// Returns `None` if polling or mapping fails.
    pub fn try_read(&self, device: &wgpu::Device) -> Option<Vec<u8>> {
        // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
        // then) would abort the process. A failed map shows as `try_take_mapped`'s `None`.
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        wait(device).then_some(())?;
        self.try_take_mapped()
    }

    /// Blocks until `copy_from` finishes, maps the buffer, unpads rows, and unmaps.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read(&self, device: &wgpu::Device) -> Vec<u8> {
        self.buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        assert!(wait(device), "poll: the GPU device is lost");
        self.take_mapped()
    }
}

/// Waits for the device's work; false on a lost or removed device (`crate::health::poll`).
fn wait(device: &wgpu::Device) -> bool {
    crate::health::poll(device, wgpu::PollType::wait_indefinitely()).is_ok()
}

#[cfg(test)]
#[path = "buffer_tests.rs"]
mod buffer_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_row_bytes_aligns_to_wgpu_copy_alignment() {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        assert_eq!(padded_row_bytes(0, 4), 0);
        assert_eq!(padded_row_bytes(1, 4), align);
        assert_eq!(padded_row_bytes(64, 4), 256);
        assert_eq!(padded_row_bytes(65, 4), 512);
        assert_eq!(padded_row_bytes(37, 4), align);
        assert_eq!(padded_row_bytes(2048, 1), 2048);
    }

    #[test]
    fn unpad_rows_strips_trailing_padding() {
        let data = [1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8, 9, 9, 9, 9];
        assert_eq!(unpad_rows(&data, 4, 2, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(unpad_rows(&data[..8], 4, 1, 8), [1, 2, 3, 4]);
        assert!(unpad_rows(&[], 4, 0, 256).is_empty());
    }

    #[test]
    fn shrink_plan_distinguishes_immediate_4x_cooldown_2x_and_floor() {
        let stride = 128usize;
        let min_bytes = 256 * stride as u64; // 32 KiB
        // 2 MiB buffer holding 250 KiB (2000 items): >= 4x -> immediate shrink to 256 KiB (2048 items).
        assert_eq!(shrink_plan(2 << 20, 2000 * 128, min_bytes, 0, stride), ShrinkPlan::Immediate(2048));
        // 2 MiB buffer holding 600 KiB (2x..4x, pow2 target = 1 MiB): cooldown shrink to 8192 items.
        assert_eq!(shrink_plan(2 << 20, 600 << 10, min_bytes, 0, stride), ShrinkPlan::Cooldown(8192));
        // 1 MiB buffer holding 260 KiB or 500 KiB (2x..4x, pow2 target = 512 KiB): cooldown shrink.
        assert_eq!(shrink_plan(1 << 20, 260 << 10, min_bytes, 0, stride), ShrinkPlan::Cooldown(4096));
        assert_eq!(shrink_plan(1 << 20, 500 << 10, min_bytes, 0, stride), ShrinkPlan::Cooldown(4096));
        // 1 MiB buffer past half (512 KiB + 1 B): pow2 target is 1 MiB -> no shrink.
        assert_eq!(shrink_plan(1 << 20, (512 << 10) + 1, min_bytes, 0, stride), ShrinkPlan::None);
        // Exact 4x boundary (256 KiB vs 64 KiB used) shrinks immediately; 1 byte past enters 2x cooldown.
        assert_eq!(shrink_plan(256 << 10, 64 << 10, min_bytes, 0, stride), ShrinkPlan::Immediate(512));
        assert_eq!(shrink_plan(256 << 10, (64 << 10) + 1, min_bytes, 0, stride), ShrinkPlan::Cooldown(1024));
        // Zero used bytes clamps to min_bytes floor (32 KiB -> 256 items) and stops once at floor.
        assert_eq!(shrink_plan(2 << 20, 0, min_bytes, 0, stride), ShrinkPlan::Immediate(256));
        assert_eq!(shrink_plan(min_bytes, 0, min_bytes, 0, stride), ShrinkPlan::None);
        // Self min_bytes overrides a smaller caller floor; zero stride and overflow return None.
        assert_eq!(shrink_plan(128 << 10, 0, 1024, 64 << 10, stride), ShrinkPlan::Cooldown(512));
        assert_eq!(shrink_plan(256 << 10, 0, 1024, 64 << 10, stride), ShrinkPlan::Immediate(512));
        assert_eq!(shrink_plan(2 << 20, 0, min_bytes, 0, 0), ShrinkPlan::None);
        assert_eq!(shrink_plan(2 << 20, u64::MAX, min_bytes, 0, stride), ShrinkPlan::None);
        // Non-power-of-two stride rounds item capacity up so all used bytes still fit.
        let ShrinkPlan::Immediate(cap) = shrink_plan(98_304, 4_800, 4_096, 0, 48) else {
            panic!("expected immediate shrink for 48-byte stride");
        };
        assert!(cap * 48 >= 4_800 && (cap * 48) < 98_304);
    }

    #[test]
    fn cooldown_state_stays_warm_for_three_ticks_resets_on_burst_and_defers_live_shrink() {
        assert_eq!(COOLDOWN_SHRINK_TICKS, 4);
        let cur = 1u64 << 20;
        let demand = |count: usize, bytes: u64| CooldownEvent::Demand {
            count,
            demand_bytes: bytes,
            cur_bytes: cur,
            self_min_bytes: 0,
            stride: 128,
        };
        let mut st = CooldownState::Active;

        // 1..=3 quiet trim ticks stay warm without shrinking.
        for expected in 1..COOLDOWN_SHRINK_TICKS {
            assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) }), CooldownEffect::None);
            assert_eq!(st, CooldownState::Quiet { streak: expected });
        }

        // Demand at or below half (`cur / 2`) preserves the quiet streak; burst above half resets.
        assert_eq!(st.step(demand(4096, cur / 2)), CooldownEffect::None);
        assert_eq!(st, CooldownState::Quiet { streak: 3 });
        assert_eq!(st.step(demand(4097, cur / 2 + 1)), CooldownEffect::None);
        assert_eq!(st, CooldownState::Active);

        // An ineligible trim tick or reallocation also resets to Active.
        assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) }), CooldownEffect::None);
        assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: None }), CooldownEffect::None);
        assert_eq!(st, CooldownState::Active);
        assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) }), CooldownEffect::None);
        assert_eq!(st.step(CooldownEvent::Reallocated), CooldownEffect::None);
        assert_eq!(st, CooldownState::Active);

        // 4 consecutive quiet trim ticks with live data arm ReadyToShrink (preserving the live
        // buffer), and the next quiet Demand emits Shrink(4096) and returns to Active.
        for expected in 1..COOLDOWN_SHRINK_TICKS {
            assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) }), CooldownEffect::None);
            assert_eq!(st, CooldownState::Quiet { streak: expected });
        }
        assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) }), CooldownEffect::None);
        assert_eq!(st, CooldownState::ReadyToShrink { target_capacity: 4096 });
        assert_eq!(st.step(demand(2400, 2400 * 128)), CooldownEffect::Shrink(4096));
        assert_eq!(st, CooldownState::Active);

        // A burst Demand arriving while ReadyToShrink cancels the deferred shrink cleanly.
        for _ in 0..COOLDOWN_SHRINK_TICKS {
            st.step(CooldownEvent::TrimTick { eligible_2x: Some((4096, true)) });
        }
        assert_eq!(st, CooldownState::ReadyToShrink { target_capacity: 4096 });
        assert_eq!(st.step(demand(5000, 5000 * 128)), CooldownEffect::None);
        assert_eq!(st, CooldownState::Active);

        // Empty trim (`has_live == false`) shrinks immediately on tick 4.
        for _ in 1..COOLDOWN_SHRINK_TICKS {
            assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((256, false)) }), CooldownEffect::None);
        }
        assert_eq!(st.step(CooldownEvent::TrimTick { eligible_2x: Some((256, false)) }), CooldownEffect::Shrink(256));
        assert_eq!(st, CooldownState::Active);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn grow_buffer_cooldown_defers_live_2x_shrink_to_ensure_and_resets_on_burst() {
        let Some((device, _queue)) = crate::tests::gpu() else { return };
        let stride = 128usize;
        let min_bytes = 256 * stride as u64; // 32 KiB
        let mut buf = GrowBuffer::new(
            &device,
            "cooldown shrink test",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            stride,
            256,
            0,
        );
        // Grow to 1 MiB (8192 items).
        assert!(buf.ensure(&device, 6_000));
        assert_eq!(buf.capacity(), 8_192);
        assert_eq!(buf.buffer().size(), 1 << 20);
        assert_eq!(buf.cooldown_state(), CooldownState::Active);

        // Steady usage at 300 KiB (2400 items, ~3.4x slack): ticks 1..=3 keep buffer warm.
        let quiet_used = 2_400 * stride as u64;
        for expected in 1..COOLDOWN_SHRINK_TICKS {
            assert!(!buf.shrink_if_oversized(&device, quiet_used, min_bytes));
            assert_eq!(buf.capacity(), 8_192);
            assert_eq!(buf.cooldown_state(), CooldownState::Quiet { streak: expected });
        }

        // A transient burst above 512 KiB (`cur_bytes / 2`) without reallocation resets cooldown.
        assert!(!buf.ensure(&device, 5_000));
        assert_eq!(buf.cooldown_state(), CooldownState::Active);

        // Quiet demand <= 512 KiB leaves the quiet streak intact across ticks 1..=3; tick 4 arms
        // ReadyToShrink without replacing the live GPU buffer yet, and the next `ensure` shrinks
        // 1 MiB -> 512 KiB (4096 items) right before the caller uploads fresh instances.
        for expected in 1..COOLDOWN_SHRINK_TICKS {
            assert!(!buf.shrink_if_oversized(&device, quiet_used, min_bytes));
            assert_eq!(buf.cooldown_state(), CooldownState::Quiet { streak: expected });
            assert!(!buf.ensure(&device, 2_400));
            assert_eq!(buf.cooldown_state(), CooldownState::Quiet { streak: expected });
        }
        assert!(!buf.shrink_if_oversized(&device, quiet_used, min_bytes));
        assert_eq!(buf.capacity(), 8_192, "4th live trim keeps GPU buffer populated for direct draw");
        assert_eq!(buf.cooldown_state(), CooldownState::ReadyToShrink { target_capacity: 4_096 });
        assert!(buf.ensure(&device, 2_400), "next ensure executes deferred 2x shrink before upload");
        assert_eq!(buf.capacity(), 4_096);
        assert_eq!(buf.buffer().size(), 512 << 10);
        assert_eq!(buf.cooldown_state(), CooldownState::Active);

        // Repeated trim at 300 KiB does not thrash (512 KiB is tight).
        assert!(!buf.shrink_if_oversized(&device, quiet_used, min_bytes));
        assert_eq!(buf.capacity(), 4_096);

        // Empty 2x slack (`cur = 64 KiB`, `min = 32 KiB`, `used = 0`) shrinks immediately on tick 4.
        assert!(buf.shrink_if_oversized(&device, 512 * stride as u64, min_bytes));
        assert_eq!(buf.capacity(), 512);
        assert_eq!(buf.buffer().size(), 64 << 10);
        for expected in 1..COOLDOWN_SHRINK_TICKS {
            assert!(!buf.shrink_if_oversized(&device, 0, min_bytes));
            assert_eq!(buf.cooldown_state(), CooldownState::Quiet { streak: expected });
        }
        assert!(buf.shrink_if_oversized(&device, 0, min_bytes));
        assert_eq!(buf.capacity(), 256);
        assert_eq!(buf.buffer().size(), min_bytes);
        assert_eq!(buf.cooldown_state(), CooldownState::Active);
    }
}
