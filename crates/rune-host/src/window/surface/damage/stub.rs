//! Whole-frame stubs for `window::surface::damage` when compiled without `partial-damage`.
//!
//! Preserves every internal type, field, and method signature while bypassing cross-frame instance
//! diffing, primitive clustering, flat-rect/occluder subtraction, dirty image atlas mapping,
//! scroll-blit matching, Wayland incremental-present tracking, and DX12 preserving copy-ring
//! targeting so lean `--no-default-features` builds redraw whole swap-chain frames.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::too_many_arguments)]

use crate::pixels::DirtyAtlasRect;
use crate::render::Instance;
use crate::runtime::paint::damage_emit::FrameDamageHints;
#[doc(hidden)] pub use rune_render_core::damaged::RectList;

/// Above this integer percentage of the window, a frame draws all of it.
#[doc(hidden)] pub const MOST_PCT: u32 = 60;
/// Raised partial-damage integer percentage cap on low-fill-rate UMA adapters.
#[doc(hidden)] pub const LOW_UMA_MOST_PCT: u32 = 88;

/// Returns [`MOST_PCT`] when partial-damage planning is disabled.
#[inline(always)]
#[doc(hidden)] pub const fn most_pct_for_policy(
    _policy: rune_render_core::damaged::RetainedDamagePolicy,
) -> u32 {
    MOST_PCT
}

/// Glyph atlas state snapshot stub (unused when partial-damage planning is disabled).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct GlyphAtlas {
    #[doc(hidden)] pub resets: u64,
    #[doc(hidden)] pub rasterized: u64,
    #[doc(hidden)] pub dirty_rows: bool,
    #[doc(hidden)] pub pending_fills: bool,
}

impl GlyphAtlas {
    #[inline(always)]
    #[doc(hidden)] pub fn of(_atlas: &crate::text::Atlas) -> Self {
        Self::default()
    }
}

/// Whole-frame damage tracker stub.
#[derive(Default)]
#[doc(hidden)] pub struct Damage {
    /// The current window draw synthesized a one-pixel present for an empty diff.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub synthetic_present: bool,
    /// The last change seen, however much was drawn (frame-profile).
    #[cfg_attr(not(feature = "frame-profile"), allow(dead_code))]
    #[doc(hidden)] pub seen: Option<[u32; 4]>,
}

/// What a frame draws.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Plan {
    /// Everything, and why.
    All(&'static str),
    /// Redraw `draw` (`[x, y, width, height]` each), present `present` (`[x0, y0, x1, y1]` each).
    Part {
        draw: Vec<[u32; 4]>,
        present: Vec<[i32; 4]>,
    },
    /// Shift retained pixels by `blit`, redraw narrow `draw` strips, and present `present`.
    #[cfg(not(target_arch = "wasm32"))]
    ScrollBlit {
        blit: crate::render::ScrollBlit,
        draw: Vec<[u32; 4]>,
        present: Vec<[i32; 4]>,
    },
}

/// Stack-backed equivalent of [`Plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InlinePlan {
    /// Everything, and why.
    All(&'static str),
    /// Redraw `draw` (`[x, y, width, height]` each), present `present` (`[x0, y0, x1, y1]` each).
    Part {
        draw: RectList<[u32; 4]>,
        present: RectList<[i32; 4]>,
    },
    /// Shift retained pixels by `blit`, redraw narrow `draw` strips, and present `present`.
    #[cfg(not(target_arch = "wasm32"))]
    ScrollBlit {
        blit: crate::render::ScrollBlit,
        draw: RectList<[u32; 4]>,
        present: RectList<[i32; 4]>,
    },
}

impl InlinePlan {
    #[inline]
    #[doc(hidden)] pub fn into_plan(self) -> Plan {
        match self {
            Self::All(why) => Plan::All(why),
            Self::Part { draw, present } => Plan::Part {
                draw: draw.to_vec(),
                present: present.to_vec(),
            },
            #[cfg(not(target_arch = "wasm32"))]
            Self::ScrollBlit {
                blit,
                draw,
                present,
            } => Plan::ScrollBlit {
                blit,
                draw: draw.to_vec(),
                present: present.to_vec(),
            },
        }
    }
}

/// Outcome of [`Damage::plan_with_images`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ImagePlan {
    #[doc(hidden)] pub plan: Plan,
    #[doc(hidden)] pub first_dirty_image: Option<usize>,
}

/// Stack-backed equivalent of [`ImagePlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InlineImagePlan {
    #[doc(hidden)] pub plan: InlinePlan,
    #[doc(hidden)] pub first_dirty_image: Option<usize>,
}

#[inline(always)]
const fn whole_reason(size: (u32, u32)) -> &'static str {
    if size.0 == 0 || size.1 == 0 {
        "empty"
    } else {
        "whole frames"
    }
}

impl Damage {
    #[inline(always)]
    fn clear_synthetic(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.synthetic_present = false;
        }
    }

    #[inline(always)]
    fn plan_all(&mut self, size: (u32, u32)) -> Plan {
        self.clear_synthetic();
        Plan::All(whole_reason(size))
    }

    #[inline(always)]
    fn image_all(&mut self, size: (u32, u32)) -> ImagePlan {
        ImagePlan {
            plan: self.plan_all(size),
            first_dirty_image: None,
        }
    }

    #[inline(always)]
    fn inline_all(&mut self, size: (u32, u32)) -> InlineImagePlan {
        self.clear_synthetic();
        InlineImagePlan {
            plan: InlinePlan::All(whole_reason(size)),
            first_dirty_image: None,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn can_patch_loop(
        &self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        _patched: &[u32],
        _size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
    ) -> Result<(), &'static str> {
        Err("whole frames")
    }

    #[inline(always)]
    #[doc(hidden)] pub fn can_patch_loop_with(
        &self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        _patched: &[u32],
        _size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _whole_frames: bool,
    ) -> Result<(), &'static str> {
        Err("whole frames")
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
    ) -> Plan {
        self.plan_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_prefix(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _skip_prefix: usize,
        _allow_scroll: bool,
    ) -> Plan {
        self.plan_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _dirty_images: &[DirtyAtlasRect],
        _skip_prefix: usize,
        _allow_scroll: bool,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_and_surfaces_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _dirty_images: &[DirtyAtlasRect],
        _surface_rects: &[[u32; 4]],
        _skip_prefix: usize,
        _allow_scroll: bool,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn most_pct_for_gpu(&mut self, _gpu: &crate::render::Gpu) -> u32 {
        MOST_PCT
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn note_partial_present(
        &mut self,
        _gpu: &crate::render::Gpu,
        _rects: &[[i32; 4]],
        _size: (u32, u32),
        _format: rune_gpu::TextureFormat,
    ) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn note_partial_draw(
        &mut self,
        _rects: &[[u32; 4]],
        _size: (u32, u32),
        _format: rune_gpu::TextureFormat,
    ) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn note_whole_damage(&mut self) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn note_scroll_damage(&mut self) {}

    #[inline]
    #[doc(hidden)] pub fn plan_with_images_surfaces_and_scroll_hint_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _dirty_images: &[DirtyAtlasRect],
        _surface_rects: &[[u32; 4]],
        _skip_prefix: usize,
        _allow_scroll: bool,
        _scrolling_hint: bool,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline]
    #[doc(hidden)] pub fn plan_with_images_surfaces_scroll_hint_and_most_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _dirty_images: &[DirtyAtlasRect],
        _surface_rects: &[[u32; 4]],
        _skip_prefix: usize,
        _allow_scroll: bool,
        _scrolling_hint: bool,
        _most_pct: u32,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _dirty_images: &[DirtyAtlasRect],
        _skip_prefix: usize,
    ) -> ImagePlan {
        self.image_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_hints(
        &mut self, _prev: Option<&[Instance]>, _instances: &[Instance], size: (u32, u32),
        _clear: [f32; 4], _swap: u64, _atlas: GlyphAtlas, _fade_stops: [f32; 2], _in_place: bool,
        _whole_frames: bool, _allow_scroll: bool, _most_pct: u32, _hints: Option<&FrameDamageHints>,
    ) -> Plan {
        self.plan_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
    ) -> Plan {
        self.plan_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_and_whole(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
        _dirty_images: &[DirtyAtlasRect],
    ) -> ImagePlan {
        self.image_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
        _dirty_images: &[DirtyAtlasRect],
        _skip_prefix: usize,
    ) -> ImagePlan {
        self.image_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
        _dirty_images: &[DirtyAtlasRect],
        _skip_prefix: usize,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_with_images_and_whole_prefix_scroll_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
        _dirty_images: &[DirtyAtlasRect],
        _skip_prefix: usize,
        _allow_scroll: bool,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline]
    #[doc(hidden)] pub fn plan_with_images_surfaces_and_whole_prefix_scroll_inline(
        &mut self,
        _prev: Option<&[Instance]>,
        _instances: &[Instance],
        size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
        _in_place: bool,
        _whole_frames: bool,
        _dirty_images: &[DirtyAtlasRect],
        _surface_rects: &[[u32; 4]],
        _skip_prefix: usize,
        _allow_scroll: bool,
    ) -> InlineImagePlan {
        self.inline_all(size)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn note_whole(
        &mut self,
        _size: (u32, u32),
        _clear: [f32; 4],
        _swap: u64,
        _atlas: GlyphAtlas,
        _fade_stops: [f32; 2],
    ) {
        self.clear_synthetic();
        self.seen = None;
    }

    /// A new swap chain: the next frame draws whole.
    #[inline(always)]
    #[doc(hidden)] pub fn reset(&mut self) {
        self.clear_synthetic();
    }

    /// Always `false` when partial-damage tracking is disabled so callers always redraw whole.
    #[inline(always)]
    #[doc(hidden)] pub fn current(&self, _size: (u32, u32), _clear: [f32; 4], _swap: u64) -> bool {
        false
    }
}

/// Per-frame state needed by [`PresentDamage`] (unused when partial-damage is disabled).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PresentInput {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub swap: u64,
    #[doc(hidden)] pub fade_stops: [f32; 2],
    #[doc(hidden)] pub atlas: GlyphAtlas,
    #[doc(hidden)] pub instances_only: bool,
}

/// Present-only damage planner stub for Wayland layer-shell overlays.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[doc(hidden)] pub struct PresentDamage;

#[cfg(not(target_arch = "wasm32"))]
impl PresentDamage {
    #[inline(always)]
    #[doc(hidden)] pub fn plan_and_commit(
        &mut self,
        _instances: &[Instance],
        _input: PresentInput,
    ) -> Option<Vec<[i32; 4]>> {
        None
    }

    #[inline(always)]
    #[doc(hidden)] pub fn plan_and_commit_with(
        &mut self,
        _instances: &[Instance],
        _input: PresentInput,
        _whole_frames: bool,
    ) -> Option<Vec<[i32; 4]>> {
        None
    }

    #[inline(always)]
    #[doc(hidden)] pub fn reset(&mut self) {}
}

/// Always returns `None` so overlays present whole when partial-damage is disabled.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn overlay_present_damage(
    _is_layer: bool,
    _surface_presents_rects: bool,
) -> Option<PresentDamage> {
    None
}

/// Always returns `None` so overlays present whole when partial-damage is disabled.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn overlay_present_damage_with(
    _is_layer: bool,
    _surface_presents_rects: bool,
    _whole_frames: bool,
) -> Option<PresentDamage> {
    None
}

/// No-op Vulkan incremental-present hook stub when partial-damage is disabled.
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[doc(hidden)] pub mod vulkan_present {
    #[inline(always)]
    #[doc(hidden)] pub fn presents_rects(_surface: &rune_gpu::Surface<'_>) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_present_rects(_surface: &rune_gpu::Surface<'_>, _rects: &[[i32; 4]]) {}
}

/// Always `false` when partial-damage copy-ring restores are disabled.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub const fn copy_ring_present_mode_eligible(_present_mode: rune_gpu::PresentMode) -> bool {
    false
}

/// Always fails closed to [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub const fn copy_ring_target_with_count_and_pacing(
    _buffer_count: Option<u8>,
    _swap_generation: u64,
    _present_mode: rune_gpu::PresentMode,
    _eligible: bool,
    _compositor_paced_mailbox_preserving: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Always fails closed to [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub const fn copy_ring_target_with_image(
    _image_info: Option<(u8, bool)>,
    _swap_generation: u64,
    _present_mode: rune_gpu::PresentMode,
    _eligible: bool,
    _wayland: bool,
    _surface_presents_rects: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Always fails closed to [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn copy_ring_target_with_pacing(
    _surface: Option<&rune_gpu::Surface<'_>>,
    _swap_generation: u64,
    _present_mode: rune_gpu::PresentMode,
    _eligible: bool,
    _compositor_paced_mailbox_preserving: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Always fails closed to [`crate::render::CopyRingTarget::NonPreserving`].
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn copy_ring_target(
    _surface: Option<&rune_gpu::Surface<'_>>,
    _swap_generation: u64,
    _present_mode: rune_gpu::PresentMode,
    _eligible: bool,
) -> crate::render::CopyRingTarget {
    crate::render::CopyRingTarget::NonPreserving
}

/// Always `true` when `partial-damage` is disabled so every frame draws and presents whole.
#[inline(always)]
#[doc(hidden)] pub fn whole_frames() -> bool {
    true
}

#[inline(always)]
#[doc(hidden)] pub const fn resolve_whole_frames(_js_override: Option<bool>, _configured: bool) -> bool {
    true
}

#[cfg(target_arch = "wasm32")]
#[inline(always)]
#[doc(hidden)] pub fn web_whole_frames_override() -> Option<bool> {
    None
}
