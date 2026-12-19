//! Shared glyph-atlas, outline-store, and subpixel-blending ABI bridging `rune-text` and
//! `rune-render` without creating a compile-time dependency between them.

#![forbid(unsafe_code)]

use std::cell::Cell;
use rune_core::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

/// Width and maximum height of each greyscale glyph atlas page, in texels (`2048 × 2048`).
pub const ATLAS_SIZE: u32 = 2048;

/// Coverage mode for RGB LCD subpixel atlas masks (3 texels per pixel, `-1/3, 0, +1/3`).
#[doc(hidden)]
pub const COVERAGE_LCD_RGB: u32 = 3;

/// Coverage mode for BGR LCD subpixel atlas masks queued for CPU `fill_masks` (3 texels per
/// pixel, outer R/B subpixels swapped inside parallel CPU workers).
#[doc(hidden)]
pub const COVERAGE_LCD_BGR: u32 = 5;

/// Texels per row of the GPU Windfoil outline store texture (`Rgba32Uint`).
#[doc(hidden)]
pub const OUTLINE_WIDTH: u32 = 1024;

/// Rows the GPU outline texture starts at and shrinks back to when settled (64 KiB).
#[doc(hidden)]
pub const OUTLINE_MIN_ROWS: u32 = 4;

/// Per-node tile residency record stored on a glyph atlas:
/// `(signature, tile_size, [layer_w, layer_h], sorted_row_major_packed_coords)`.
#[doc(hidden)]
pub type ResidentTileEntry = (u64, u32, [u32; 2], Vec<u64>);

/// One mask the renderer fills: its outline record and hint, scale (px per font unit), dilation
/// radius (px) and pen relative to the mask's top-left texel (px, y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fill {
    pub record: u32,
    pub hint: u32,
    pub scale: f32,
    pub radius: f32,
    pub pen: [f32; 2],
    /// The coverage function (`text::Outline::coverage`).
    pub coverage: u32,
}

impl Fill {
    /// Whether this fill writes a 3-texel-per-pixel horizontal LCD subpixel mask (RGB or BGR).
    #[inline]
    pub const fn is_lcd(self) -> bool {
        self.coverage == COVERAGE_LCD_RGB || self.coverage == COVERAGE_LCD_BGR
    }

    /// Whether this fill writes a BGR-swapped 3-texel-per-pixel horizontal LCD subpixel mask.
    #[inline]
    pub const fn is_lcd_bgr(self) -> bool {
        self.coverage == COVERAGE_LCD_BGR
    }
}

/// One fill for the renderer: the mask's place on its page and its outline.
#[derive(Clone, Copy, Debug)]
pub struct QueuedFill {
    /// Texels `[x, y, w, h]`, the one-texel border not included.
    pub rect: [u32; 4],
    pub fill: Fill,
}

/// CPU heap residency snapshot for glyph atlas mask pages and their outline store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasCpuResidency {
    /// Total allocated CPU heap capacity across glyph mask pages and outline texels.
    pub allocated_bytes: u64,
    /// Bytes actively holding live shelf rows and outline texels (`used_bytes <= allocated_bytes`).
    pub used_bytes: u64,
    /// Bytes retained for live glyphs and device-loss recovery.
    pub pinned_bytes: u64,
    /// Excess post-eviction capacity immediately reclaimable by trimming.
    pub evictable_bytes: u64,
    /// Number of non-empty CPU backing buffers (mask pages + outline texel buffer).
    pub allocations: u32,
}

/// Where an outline store's texels live after GPU upload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutlineBacking {
    /// Full `[u32; 4]` texel shadow retained on the CPU (`cpu_boot`, recordings, CPU fallback).
    #[default]
    Cpu,
    /// GPU texture owns uploaded texels; CPU retains only the un-uploaded pending tail
    /// (`texel_base..used`) and drops it to `0 B` immediately after draining dirty rects.
    Gpu,
}

/// What the renderer can do with outlines: its shader machine as text sees it, set at each upload,
/// or `MasksOnly` when the CPU painter fills queued atlas masks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutlineSupport {
    /// No renderer has said: its shader may still become one that draws outlines.
    #[default]
    Untried,
    /// The renderer fills queued outline masks in batch (`cpu_boot::fill_masks`) and samples
    /// cached atlas masks for both resting and moving text instead of emitting per-pixel
    /// `Emit::Outline` primitives.
    MasksOnly,
    /// The renderer draws outline glyphs directly and fills queued outline masks.
    Drawn,
    /// It can't: text draws from the atlas alone.
    Unavailable,
}

impl OutlineSupport {
    /// Whether moving text may emit per-pixel `Emit::Outline` primitives (the GPU Windfoil
    /// shader is built, or untried so it may still adopt one).
    #[inline]
    pub const fn draws_outlines(self) -> bool {
        matches!(self, Self::Untried | Self::Drawn)
    }

    /// Whether resting outline glyphs queue fills for a batch mask filler (GPU `atlas_fill` or
    /// CPU `cpu_boot::fill_masks`) rather than filling one by one on the layout thread.
    #[inline]
    pub const fn queues_fills(self) -> bool {
        matches!(self, Self::MasksOnly | Self::Drawn)
    }
}

/// Whether the GPU blends by a second fragment output: 0 nothing yet, 1 yes, 2 no.
static DUAL: AtomicU8 = AtomicU8::new(0);

rune_core::tls::thread_local! {
    static DUAL_THREAD_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Overrides dual-source blending support on the current thread for the duration of `f`,
/// restoring the prior override even if `f` panics.
#[doc(hidden)]
pub fn with_dual_source_for_test<R>(yes: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DUAL_THREAD_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let prev = DUAL_THREAD_OVERRIDE.with(|cell| cell.replace(Some(yes)));
    let _reset = Reset(prev);
    f()
}

/// Records whether a renderer's device can blend subpixel text (`DUAL_SOURCE_BLENDING`, and its
/// pipeline built).
#[doc(hidden)]
pub fn note_dual_source(yes: bool) {
    DUAL.store(if yes { 1 } else { 2 }, Ordering::Relaxed);
}

/// Effective dual-source blending state: `Some(true)` if supported, `Some(false)` if refused,
/// `None` if no renderer has reported yet. Honours [`with_dual_source_for_test`] on the calling
/// thread.
#[doc(hidden)]
pub fn dual_source_state() -> Option<bool> {
    DUAL_THREAD_OVERRIDE.with(Cell::get).or_else(|| match DUAL.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    })
}

/// Directory configured by `RUNE_FILL_RECORD` on debug non-`wasm32` builds, cached once.
///
/// Always defined so mixed Cargo profiles (for example `rune-paint` compiled without
/// `debug_assertions` beside a debug `rune-text`) compile cleanly.
#[doc(hidden)]
pub fn fill_bench_record_dir() -> Option<&'static std::path::PathBuf> {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        DIR.get_or_init(|| std::env::var_os("RUNE_FILL_RECORD").map(Into::into)).as_ref()
    }
    #[cfg(not(all(debug_assertions, not(target_arch = "wasm32"))))]
    {
        None
    }
}

/// Whether debug fill recording (`RUNE_FILL_RECORD`) is active and needs retained CPU outline texels.
#[doc(hidden)]
pub fn is_fill_bench_recording() -> bool {
    fill_bench_record_dir().is_some()
}

/// Object-safe renderer-facing view of a glyph outline texel store (`rune_text::outline::OutlineStore`).
#[doc(hidden)]
pub trait OutlineSurface {
    fn backing(&self) -> OutlineBacking;
    fn set_backing(&mut self, backing: OutlineBacking) -> bool;
    fn has_full_cpu_texels(&self) -> bool;
    fn gpu_uploaded_texels(&self) -> usize;
    fn gpu_uploaded_rows(&self) -> u32;
    fn used_len(&self) -> usize;
    fn cpu_texel_bytes(&self) -> usize;
    fn has_records(&self) -> bool;
    fn support(&self) -> OutlineSupport;
    fn set_support(&mut self, support: OutlineSupport);
    fn limit_rows(&mut self, rows: u32);
    fn rows(&self) -> u32;
    fn has_dirty_texels(&self) -> bool;
    fn clear_dirty(&mut self);
    fn invalidate(&mut self) -> bool;
    fn drain_dirty_rects(&mut self, upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8]));
}

/// Object-safe renderer-facing view of a shelf-packed glyph atlas (`rune_text::Atlas`).
#[doc(hidden)]
pub trait GlyphAtlas {
    fn invalidate(&mut self);
    fn resend_rows(&mut self);
    fn resend_page(&mut self, page: usize);
    fn take_dirty_rect(&mut self, page: usize) -> Option<(u32, u32, u32, u32)>;
    fn page_rows(&self, page: usize) -> u32;
    fn page_count(&self) -> usize;
    fn overflow_page_count(&self) -> usize;
    fn page_data(&self, page: usize) -> Option<&[u8]>;
    fn resets(&self) -> u64;
    fn global_clock(&self) -> u64;
    fn rows_uploaded(&mut self, page: usize, rows: (u32, u32));
    fn has_pending_fills(&self) -> bool;
    fn flush_cpu_only_fills(&mut self) -> bool;
    fn flush_all_fills_on_cpu(&mut self) -> bool;
    fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)>;
    fn invalidate_outlines(&mut self);
    fn has_gpu_masks_on_page(&self, page: usize) -> bool;
    fn ensure_cpu_outlines(&mut self) -> bool;
    fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize);
    fn gpu_page_evictable(&self, page: usize) -> bool;
    fn page_epoch(&self, page: usize) -> u64;
    fn page_needs_full_resend(&self, page: usize) -> bool;
    fn page_content_rev(&self, page: usize) -> u64;
    fn page_drained_rev(&self, page: usize) -> u64;
    fn page_has_pending_fills(&self, page: usize) -> bool;
    fn page_needs_upload(&self, page: usize) -> bool;
    fn merge_sparse_into_cpu_page(&mut self, page: usize);
    fn release_cpu_pages(&mut self);
    fn drain_sparse_uploads(
        &mut self,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
        upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool;
    fn page_used_rows(&self, page: usize) -> u32;
    fn cpu_residency(&self) -> AtlasCpuResidency;
    fn lcd(&self) -> bool;
    fn lcd_wanted(&self) -> bool;
    fn outlines(&self) -> &dyn OutlineSurface;
    fn outlines_mut(&mut self) -> &mut dyn OutlineSurface;
    fn resident_caches_mut(&mut self) -> &mut HashMap<u64, u64>;
    fn resident_cache_tiles_mut(&mut self) -> &mut HashMap<u64, ResidentTileEntry>;
}

/// Reconstructs CPU reference masks for GPU-filled atlas glyphs (including entries whose CPU
/// outline texels were dropped or promoted to settled GPU masks).
#[doc(hidden)]
pub trait FillDriftSource {
    fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize);
}
