//! Minimal no-op partial-damage stubs compiled when `partial-damage` is disabled (outside tests).
//!
//! Keeps the `#[doc(hidden)]` types, constants, shared `hash_bits` helpers, and `Renderer`
//! methods used by production workspace callers compiling while omitting `damaged/**` and
//! `pixel_check` (rather than mirroring every `pub` internal item in `damaged.rs`). Every arming
//! entry point declines to arm and `damage_drawn` returns `Err("not armed")` so callers draw
//! whole frames. When
//! `layer-effects` is enabled alongside `partial-damage = false`, sustained-unfocus tracking stays
//! active so `trim_unfocused_resources` still releases spare layer targets after two seconds.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments)]

use std::sync::{Mutex, MutexGuard};

use rune_core::time::Instant;
use rune_gpu::{
    Adapter, AdapterInfo, CommandEncoder, Device, PurgeableState, Queue, RenderPassTimestampWrites,
    Texture, TextureFormat, TextureView,
};
#[cfg(not(target_arch = "wasm32"))]
use rune_gpu::{Backend, TextureUsages};

use crate::{EffectBackdropHook, Instance, Renderer};

pub use crate::hash_bits::{
    EnclosingLayerSig, LayerContentSig, LayerHazard, LayerHazards, LayerPartialMode, f32_bits,
    f32x4_bits, hash_instances, mix_words,
};

pub mod hazards {
    pub use super::padded_edges_to_i32;
    pub use crate::hash_bits::{
        EnclosingLayerSig, LayerContentSig, LayerHazard, LayerHazards, LayerPartialMode, f32_bits,
        f32x4_bits, hash_instances, mix_words,
    };
}

/// Rectangles a frame redraws at most.
pub const MAX_RECTS: usize = 8;
const _: () = assert!(MAX_RECTS <= u8::MAX as usize);

/// Whether this build enables the Apple Silicon TBDR / `wasm32` retained-damage policy.
pub const USE_TBDR_RETAINED_GATE: bool = cfg!(any(
    all(target_vendor = "apple", target_arch = "aarch64"),
    target_arch = "wasm32"
));

/// Expands `[x0, y0, x1, y1]` by `pad` pixels, rounds outward, and clamps to `size` (`[x0, y0, x1, y1)`).
pub fn padded_edges_to_i32(edges: [f32; 4], pad: f32, size: (u32, u32)) -> Option<[i32; 4]> {
    if !edges.iter().all(|v| v.is_finite()) || !pad.is_finite() || pad < 0.0 {
        return None;
    }
    if edges[2] <= edges[0] || edges[3] <= edges[1] {
        return Some([0; 4]);
    }
    let (w, h) = (
        size.0.min(i32::MAX as u32) as f32,
        size.1.min(i32::MAX as u32) as f32,
    );
    let x0 = (edges[0] - pad).floor().clamp(0.0, w);
    let y0 = (edges[1] - pad).floor().clamp(0.0, h);
    let x1 = (edges[2] + pad).ceil().clamp(0.0, w);
    let y1 = (edges[3] + pad).ceil().clamp(0.0, h);
    if !(x1 > x0 && y1 > y0) {
        return Some([0; 4]);
    }
    Some([x0 as i32, y0 as i32, x1 as i32, y1 as i32])
}

/// Fixed-capacity inline list of at most [`MAX_RECTS`] damage rectangles (`Copy`, zero allocs).
#[derive(Clone, Copy, Debug)]
pub struct RectList<T> {
    items: [T; MAX_RECTS],
    len: u8,
}

impl<T: Copy + Default> RectList<T> {
    pub fn new() -> Self {
        Self {
            items: [T::default(); MAX_RECTS],
            len: 0,
        }
    }
    pub fn single(item: T) -> Self {
        let mut out = Self::new();
        out.items[0] = item;
        out.len = 1;
        out
    }
    pub fn try_from_slice(slice: &[T]) -> Option<Self> {
        if slice.len() > MAX_RECTS {
            return None;
        }
        let mut out = Self::new();
        out.items[..slice.len()].copy_from_slice(slice);
        out.len = slice.len() as u8;
        Some(out)
    }
    pub fn map<U: Copy + Default>(self, mut f: impl FnMut(T) -> U) -> RectList<U> {
        let mut out = RectList::new();
        let n = usize::from(self.len);
        for (dst, &src) in out.items[..n].iter_mut().zip(&self.items[..n]) {
            *dst = f(src);
        }
        out.len = self.len;
        out
    }
}

impl<T> RectList<T> {
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn as_slice(&self) -> &[T] {
        &self.items[..usize::from(self.len)]
    }
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.items[..usize::from(self.len)]
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
    #[must_use]
    pub fn try_push(&mut self, item: T) -> bool {
        let idx = usize::from(self.len);
        if idx >= MAX_RECTS {
            return false;
        }
        self.items[idx] = item;
        self.len += 1;
        true
    }
    pub fn swap_remove(&mut self, index: usize) -> T
    where
        T: Copy,
    {
        let len = usize::from(self.len);
        assert!(index < len, "RectList::swap_remove index out of bounds");
        let last = len - 1;
        let removed = self.items[index];
        self.items[index] = self.items[last];
        self.len = last as u8;
        removed
    }
    pub fn retain(&mut self, mut f: impl FnMut(&T) -> bool)
    where
        T: Copy,
    {
        let mut write = 0usize;
        for read in 0..usize::from(self.len) {
            let item = self.items[read];
            if f(&item) {
                self.items[write] = item;
                write += 1;
            }
        }
        self.len = write as u8;
    }
    pub fn to_vec(&self) -> Vec<T>
    where
        T: Copy,
    {
        self.as_slice().to_vec()
    }
}

impl<T: Copy + Default> Default for RectList<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: PartialEq> PartialEq for RectList<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}
impl<T: Eq> Eq for RectList<T> {}
impl<T> std::ops::Deref for RectList<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}
impl<T> std::ops::DerefMut for RectList<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}
impl<T> AsRef<[T]> for RectList<T> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}
impl<'a, T> IntoIterator for &'a RectList<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Opaque clears and transparent black (`[0.0; 4]`) support scissored clears.
#[inline]
pub fn supports_clear(clear: [f32; 4]) -> bool {
    clear[3] == 1.0 || clear == [0.0; 4]
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub const fn restore_via_copy(_: TextureUsages, _: Backend) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn supports_scroll_blit(_: TextureUsages, _: Backend, _: bool, _: TextureFormat) -> bool {
    false
}

#[inline]
pub fn scroll_blit_fits(_: (u32, u32), _: TextureFormat) -> bool {
    false
}

/// How `draw_armed` updated the kept frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptDraw {
    Partial,
    Whole,
}

/// What the armed rectangles came to.
pub type Drawn = Result<KeptDraw, &'static str>;

/// What an opted-in compositor said of this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slots {
    #[default]
    Off,
    Armed,
    Unchanged,
}

/// Whether the current presentation target preserves back-buffer contents across flips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyRingTarget {
    #[default]
    NonPreserving,
    Preserving {
        generation: u64,
        buffer_count: u8,
    },
}

/// Copy plan emitted by [`CopyRing::plan_copy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPlan {
    Whole,
    SubRects(RectList<[u32; 4]>),
}

/// Zero-sized copy-ring stub that always plans [`CopyPlan::Whole`].
#[derive(Clone, Debug, Default)]
pub struct CopyRing;

impl CopyRing {
    pub fn reset(&mut self) {}
    pub fn note_whole(&mut self, _: CopyRingTarget, _: (u32, u32)) {}
    pub fn plan_copy(
        &mut self,
        _: CopyRingTarget,
        _: (u32, u32),
        _: bool,
        _: &[[u32; 4]],
    ) -> CopyPlan {
        CopyPlan::Whole
    }
}

/// One validated pixel shift on the retained damage surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollBlit {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScrollBlit {
    pub const fn is_valid_for(self, size: (u32, u32)) -> bool {
        match (
            self.src_x.checked_add(self.width),
            self.src_y.checked_add(self.height),
            self.dst_x.checked_add(self.width),
            self.dst_y.checked_add(self.height),
        ) {
            (Some(sx1), Some(sy1), Some(dx1), Some(dy1)) => {
                self.width > 0
                    && self.height > 0
                    && (self.src_x != self.dst_x || self.src_y != self.dst_y)
                    && sx1 <= size.0
                    && sy1 <= size.1
                    && dx1 <= size.0
                    && dy1 <= size.1
            }
            _ => false,
        }
    }
    pub const fn src_xywh(self) -> [u32; 4] {
        [self.src_x, self.src_y, self.width, self.height]
    }
    pub const fn dst_xywh(self) -> [u32; 4] {
        [self.dst_x, self.dst_y, self.width, self.height]
    }
    pub const fn src_rect_i32(self) -> [i32; 4] {
        rect_xywh_to_i32(self.src_x, self.src_y, self.width, self.height)
    }
    pub const fn dst_rect_i32(self) -> [i32; 4] {
        rect_xywh_to_i32(self.dst_x, self.dst_y, self.width, self.height)
    }
    pub const fn delta(self) -> (i32, i32) {
        let dx = (self.dst_x as i64) - (self.src_x as i64);
        let dy = (self.dst_y as i64) - (self.src_y as i64);
        (clamp_i64_i32(dx), clamp_i64_i32(dy))
    }
    pub const fn pack_render_pass_offset(self) -> Option<u32> {
        let dx = (self.src_x as i64) - (self.dst_x as i64);
        let dy = (self.src_y as i64) - (self.dst_y as i64);
        if dx < i32::MIN as i64
            || dx > i32::MAX as i64
            || dy < i32::MIN as i64
            || dy > i32::MAX as i64
        {
            return None;
        }
        crate::pass::blit::pack_texel_offset(dx as i32, dy as i32)
    }
    pub const fn complement_strips(self, size: (u32, u32)) -> ([[u32; 4]; 4], usize) {
        let mut out = [[0u32; 4]; 4];
        let mut len = 0usize;
        if !self.is_valid_for(size) {
            return (out, 0);
        }
        let ((w, h), (x0, y0)) = (size, (self.dst_x, self.dst_y));
        let (x1, y1) = (x0 + self.width, y0 + self.height);
        if y0 > 0 {
            out[len] = [0, 0, w, y0];
            len += 1;
        }
        if y1 < h {
            out[len] = [0, y1, w, h - y1];
            len += 1;
        }
        if x0 > 0 {
            out[len] = [0, y0, x0, self.height];
            len += 1;
        }
        if x1 < w {
            out[len] = [x1, y0, w - x1, self.height];
            len += 1;
        }
        (out, len)
    }
}

const fn clamp_i64_i32(v: i64) -> i32 {
    if v < i32::MIN as i64 {
        i32::MIN
    } else if v > i32::MAX as i64 {
        i32::MAX
    } else {
        v as i32
    }
}

const fn clamp_u32_i32(v: u32) -> i32 {
    if v > i32::MAX as u32 {
        i32::MAX
    } else {
        v as i32
    }
}

const fn rect_xywh_to_i32(x: u32, y: u32, w: u32, h: u32) -> [i32; 4] {
    [
        clamp_u32_i32(x),
        clamp_u32_i32(y),
        clamp_u32_i32(x.saturating_add(w)),
        clamp_u32_i32(y.saturating_add(h)),
    ]
}

/// Runtime gating policy for the full-window `"last frame"` partial-damage texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedDamagePolicy {
    Standard,
    AppleTbdr,
    MobileTbdr,
    LowFillRateUma,
}

impl Default for RetainedDamagePolicy {
    fn default() -> Self {
        Self::platform_default()
    }
}

impl RetainedDamagePolicy {
    pub const fn platform_default() -> Self {
        if USE_TBDR_RETAINED_GATE {
            Self::AppleTbdr
        } else if cfg!(target_os = "android") {
            Self::MobileTbdr
        } else {
            Self::Standard
        }
    }
    pub fn for_adapter(_: Option<&Adapter>) -> Self {
        Self::platform_default()
    }
    pub fn for_adapter_info(_: &AdapterInfo) -> Self {
        Self::platform_default()
    }
    pub fn for_adapter_info_with(info: &AdapterInfo, use_apple_tbdr: bool) -> Self {
        Self::for_adapter_info_for_target(info, use_apple_tbdr, false)
    }
    pub fn for_adapter_info_for_target(
        _: &AdapterInfo,
        use_apple_tbdr: bool,
        is_android: bool,
    ) -> Self {
        if use_apple_tbdr {
            Self::AppleTbdr
        } else if is_android {
            Self::MobileTbdr
        } else {
            Self::Standard
        }
    }
    pub fn exceeds_cap_for(self, _: (u32, u32), _: TextureFormat) -> bool {
        false
    }
    pub fn gates_small_area_for(self, _: (u32, u32), _: TextureFormat) -> bool {
        false
    }
    pub fn shortens_behind_release_for(self, _: (u32, u32), _: TextureFormat) -> bool {
        false
    }
    pub const fn reject_reason(self, exceeded_cap: bool) -> &'static str {
        match (self, exceeded_cap) {
            (Self::AppleTbdr, true) => "apple tbdr size",
            (Self::AppleTbdr, false) => "apple tbdr area",
            (Self::MobileTbdr, true) => "mobile tbdr size",
            (Self::MobileTbdr, false) => "mobile tbdr area",
            (Self::LowFillRateUma, _) => "low fill rate uma area",
            (Self::Standard, _) => "damage gate",
        }
    }
    pub const fn reject_reason_for(
        self,
        exceeded_cap: bool,
        suppressed_unfocused: bool,
    ) -> &'static str {
        if !exceeded_cap && suppressed_unfocused {
            "unfocused"
        } else {
            self.reject_reason(exceeded_cap)
        }
    }
}

#[cfg(feature = "layer-effects")]
const UNFOCUSED_RELEASE_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(feature = "layer-effects")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FocusState {
    #[default]
    Focused,
    UnfocusedSince(Instant),
}

#[cfg(feature = "layer-effects")]
impl FocusState {
    fn step(&mut self, focused: bool, now: Instant) {
        *self = match (*self, focused) {
            (_, true) => Self::Focused,
            (Self::UnfocusedSince(since), false) => Self::UnfocusedSince(since),
            (Self::Focused, false) => Self::UnfocusedSince(now),
        };
    }
    fn sustained(self, now: Instant) -> bool {
        matches!(
            self,
            Self::UnfocusedSince(since)
                if now.saturating_duration_since(since) >= UNFOCUSED_RELEASE_AFTER
        )
    }
}

/// Minimal damage-state stub (`1` byte when `layer-effects` is also disabled).
#[derive(Default)]
pub struct DamageState {
    pub policy: RetainedDamagePolicy,
    #[cfg(feature = "layer-effects")]
    focus: FocusState,
}

/// Acquires `damage`, clearing poison if a prior holder panicked.
#[inline]
pub fn lock(damage: &Mutex<DamageState>) -> MutexGuard<'_, DamageState> {
    damage.lock().unwrap_or_else(|poisoned| {
        let d = poisoned.into_inner();
        damage.clear_poison();
        d
    })
}

macro_rules! arm_loop_stub {
    ($name:ident -> $ret:ty) => {
        pub fn $name(
            &mut self,
            _: &Device,
            _: &Queue,
            _: u64,
            _: &[Instance],
            _: &[u32],
            _: [f32; 4],
            _: (u32, u32),
            _: TextureFormat,
            _: bool,
        ) -> Result<$ret, &'static str> {
            Err("partial-damage disabled")
        }
    };
}

macro_rules! noop_fn {
    ($($(#[$m:meta])* $vis:vis fn $name:ident ($($arg:tt)*);)*) => {
        $($(#[$m])* #[inline] $vis fn $name($($arg)*) {})*
    };
}

macro_rules! ret_fn {
    ($($(#[$m:meta])* $vis:vis fn $name:ident ($($arg:tt)*) -> $ret:ty = $val:expr;)*) => {
        $($(#[$m])* #[inline] $vis fn $name($($arg)*) -> $ret { $val })*
    };
}

#[cfg(feature = "layer-effects")]
impl Renderer {
    pub fn set_window_focused(&mut self, focused: bool) -> bool {
        self.set_window_focused_at(focused, rune_core::time::now())
    }
    pub fn set_window_focused_at(&mut self, focused: bool, now: Instant) -> bool {
        self.damage
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .focus
            .step(focused, now);
        false
    }
    pub fn is_damage_sustained_unfocused(&self) -> bool {
        let focus = lock(&self.damage).focus;
        match focus {
            FocusState::Focused => false,
            FocusState::UnfocusedSince(since) => {
                rune_core::time::now().saturating_duration_since(since) >= UNFOCUSED_RELEASE_AFTER
            }
        }
    }
    pub fn is_damage_sustained_unfocused_at(&self, now: Instant) -> bool {
        let focus = lock(&self.damage).focus;
        focus.sustained(now)
    }
    pub fn on_window_focus(&mut self, focused: bool) -> bool {
        let now = rune_core::time::now();
        self.set_window_focused_at(focused, now);
        !focused && self.is_damage_sustained_unfocused_at(now) && self.trim_unfocused_resources(now)
    }
    #[inline]
    pub(crate) fn maybe_trim_unfocused_resources(&mut self) -> bool {
        let focus = self
            .damage
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .focus;
        let FocusState::UnfocusedSince(since) = focus else {
            return false;
        };
        if self.layers.spare.is_empty() {
            return false;
        }
        let now = rune_core::time::now();
        now.saturating_duration_since(since) >= UNFOCUSED_RELEASE_AFTER
            && self.trim_unfocused_resources(now)
    }
    pub fn trim_unfocused_resources(&mut self, now: Instant) -> bool {
        if !self.is_damage_sustained_unfocused_at(now) {
            return false;
        }
        let had_spares = !self.layers.spare.is_empty();
        self.layers.trim_spare(0);
        self.trim_layer_slabs();
        self.sync_layers_and_staging_gauges();
        had_spares
    }
}

#[cfg(not(feature = "layer-effects"))]
impl Renderer {
    ret_fn! {
        pub fn set_window_focused(&mut self, _: bool) -> bool = false;
        pub fn set_window_focused_at(&mut self, _: bool, _: Instant) -> bool = false;
        pub fn is_damage_sustained_unfocused(&self) -> bool = false;
        pub fn is_damage_sustained_unfocused_at(&self, _: Instant) -> bool = false;
        pub fn on_window_focus(&mut self, _: bool) -> bool = false;
        pub(crate) fn maybe_trim_unfocused_resources(&mut self) -> bool = false;
        pub fn trim_unfocused_resources(&mut self, _: Instant) -> bool = false;
    }
}

impl Renderer {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn lock_damage(&self) -> MutexGuard<'_, DamageState> {
        lock(&self.damage)
    }
    noop_fn! {
        pub fn disarm_damage(&self);
        pub fn disarm_damage_if_target_differs(&self, _: (u32, u32), _: [f32; 4]);
        #[cfg(not(target_arch = "wasm32"))]
        pub fn arm_for_compositor(&self, _: bool);
        pub fn effects_unchanged(&self);
        pub fn set_damage_copy_target(&self, _: CopyRingTarget);
        pub(crate) fn clear_damage_verified_prefix(&self);
        pub(crate) fn set_damage_verified_prefix(&self, _: u64, _: u64, _: (usize, usize), _: usize);
        pub fn invalidate_damage(&mut self);
        pub fn release_damage_copy(&mut self);
        #[cfg(not(target_arch = "wasm32"))]
        pub fn clear_damage_loop_units(&mut self);
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn sync_damage_loop_units_after_prepare(&mut self, _: bool);
        pub fn trim_damage_unused(&mut self);
        pub fn arm_damage_culled(&mut self, _: &Device, _: &Queue, _: &[Instance], _: &[[u32; 4]], _: [f32; 4], _: (u32, u32), _: TextureFormat, _: bool);
        pub fn arm_damage_culled_with_synthetic(&mut self, _: &Device, _: &Queue, _: &[Instance], _: &[[u32; 4]], _: [f32; 4], _: (u32, u32), _: TextureFormat, _: bool, _: bool);
        pub fn note_armed_dirty_image(&self, _: &[Instance], _: Option<usize>);
    }
    ret_fn! {
        pub fn cycle_leaves_layers(&self) -> bool = false;
        pub fn damage_drawn(&self) -> Drawn = Err("not armed");
        pub fn armed_for_compositor(&self) -> bool = false;
        pub fn redraws_in_place(&self, _: bool) -> Result<(), &'static str> = Err("whole frames");
        #[cfg(not(target_arch = "wasm32"))]
        pub fn can_present_whole_as_partial(&self, _: &[[i32; 4]], _: (u32, u32)) -> bool = false;
        pub fn armed(&self) -> bool = false;
        pub fn release_damage_retained(&mut self) -> bool = false;
        pub fn trim_damage_idle(&mut self) -> bool = false;
        pub fn mark_damage_retained_volatile(&mut self) -> bool = false;
        pub(crate) fn mark_damage_retained_volatile_if_confirmed_idle(&mut self, _: bool) -> bool = false;
        pub fn promote_damage_retained_with(&mut self, _: impl FnMut(&Texture) -> Option<PurgeableState>) -> bool = false;
        pub fn trim_damage_active(&mut self) -> bool = false;
        pub fn trim_damage_active_at(&mut self, _: Instant) -> bool = false;
        pub fn retained_damage_residency_with_count(&self) -> Option<(u64, u32, bool)> = None;
        pub fn retained_damage_residency(&self) -> Option<(u64, bool)> = None;
        pub fn draw_armed(&self, _: &mut CommandEncoder, _: &TextureView) -> bool = false;
        pub fn draw_armed_timed(&self, _: &mut CommandEncoder, _: &TextureView, _: Option<RenderPassTimestampWrites<'_>>) -> bool = false;
        pub fn draw_armed_with(&self, _: &mut CommandEncoder, _: &TextureView, _: Option<(&mut EffectBackdropHook<'_>, [f32; 4])>) -> bool = false;
        pub(crate) fn draw_armed_with_timed(&self, _: &mut CommandEncoder, _: &TextureView, _: Option<(&mut EffectBackdropHook<'_>, [f32; 4])>, _: Option<RenderPassTimestampWrites<'_>>, _: bool) -> bool = false;
        pub fn is_damage_suppressed_unfocused(&self) -> bool = false;
        pub fn damage_size_cap_reason(&self, _: (u32, u32), _: TextureFormat) -> Option<&'static str> = None;
        pub fn arm_damage_scroll_culled(&mut self, _: &Device, _: &Queue, _: &[Instance], _: ScrollBlit, _: &[[u32; 4]], _: [f32; 4], _: (u32, u32), _: TextureFormat, _: bool) -> bool = false;
        pub fn non_spatial_in_place(&self, _: bool) -> Result<(), &'static str> = Err("whole frames");
        pub fn check_cycle_slots(&self, _: bool, _: &[u32], _: &[Instance]) -> Result<(), &'static str> = Err("whole frames");
        pub fn check_i32_rects_in_place(&self, _: bool, _: &[[i32; 4]], _: (u32, u32), _: Option<usize>) -> Result<(), &'static str> = Err("whole frames");
        pub fn check_u32_rects_in_place(&self, _: bool, _: &[[u32; 4]], _: (u32, u32), _: Option<usize>) -> Result<(), &'static str> = Err("whole frames");
        pub fn check_armed_in_place(&self, _: &mut DamageState, _: bool, _: &Texture) -> Result<(), &'static str> = Err("whole frames");
    }
    arm_loop_stub!(arm_cycle -> ());
    arm_loop_stub!(arm_loop_inline -> RectList<[i32; 4]>);
    arm_loop_stub!(arm_loop_inline_damage -> (RectList<[i32; 4]>, bool));
    arm_loop_stub!(arm_loop -> Vec<[i32; 4]>);
}
