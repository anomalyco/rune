//! Monotonic `AtomicBool` latches recording whether optional `rune-render` or `rune-gpu`
//! subsystems were constructed by element builders, so `el` never calls `rune-render` or
//! `rune-gpu` directly.
//!
//! Each subsystem's lazy `OnceLock` reader checks its latch when unset and runs its `#[cold]`
//! registration once on demand. When an app never marks a latch, Thin LTO folds it to `false`
//! and dead-strips the cold initializer and hooked subsystem without feature flags.

#![forbid(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering, fence};

static LAYER_ISOLATION: AtomicBool = AtomicBool::new(false);
static LAYER_EFFECTS: AtomicBool = AtomicBool::new(false);
static EFFECT_WARM: AtomicBool = AtomicBool::new(false);
static BACKDROP_BLUR: AtomicBool = AtomicBool::new(false);
static ELEMENT_SHADER: AtomicBool = AtomicBool::new(false);
static IMAGE: AtomicBool = AtomicBool::new(false);
static IMAGE_UPLOAD: AtomicBool = AtomicBool::new(false);
static ON_IMAGE_UPLOAD: OnceLock<fn()> = OnceLock::new();
static BLOCK_IMAGE: AtomicBool = AtomicBool::new(false);
static RETAINED_LAYER: AtomicBool = AtomicBool::new(false);
static WGSL_COMPILER: AtomicBool = AtomicBool::new(false);

/// Marks isolation-only offscreen layer hooks used (without shader-backed layer effects or
/// `effects_*` shader archives).
#[inline(always)]
pub fn mark_layer_isolation() {
    LAYER_ISOLATION.store(true, Ordering::Relaxed);
}

/// Whether isolation-only offscreen layer hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn layer_isolation_used() -> bool {
    LAYER_ISOLATION.load(Ordering::Relaxed)
}

/// Marks offscreen layer-effect hooks used (both isolation and shader-backed layer passes).
#[inline(always)]
pub fn mark_layer_effects() {
    LAYER_EFFECTS.store(true, Ordering::Relaxed);
}

/// Whether offscreen layer-effect hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn layer_effects_used() -> bool {
    LAYER_EFFECTS.load(Ordering::Relaxed)
}

/// Marks background effect-pipeline prewarm hooks used.
#[inline(always)]
pub fn mark_effect_warm() {
    EFFECT_WARM.store(true, Ordering::Relaxed);
}

/// Whether background effect-pipeline prewarm hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn effect_warm_used() -> bool {
    EFFECT_WARM.load(Ordering::Relaxed)
}

/// Marks backdrop-blur pyramid and composite hooks used.
#[inline(always)]
pub fn mark_backdrop_blur() {
    BACKDROP_BLUR.store(true, Ordering::Relaxed);
}

/// Whether backdrop-blur pyramid and composite hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn backdrop_blur_used() -> bool {
    BACKDROP_BLUR.load(Ordering::Relaxed)
}

/// Marks custom element-shader render hooks used.
#[inline(always)]
pub fn mark_element_shader() {
    ELEMENT_SHADER.store(true, Ordering::Relaxed);
}

/// Whether custom element-shader render hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn element_shader_used() -> bool {
    ELEMENT_SHADER.load(Ordering::Relaxed)
}

/// Marks image-atlas, pixel-buffer, and image-cache subsystems used.
#[inline(always)]
pub fn mark_image() {
    IMAGE.store(true, Ordering::Release);
}

/// Whether any image or pixel producer has been constructed in this process.
#[inline(always)]
#[must_use]
pub fn image_used() -> bool {
    IMAGE.load(Ordering::Acquire)
}

/// Registers a process-wide callback invoked when `IMAGE_UPLOAD` latches (or immediately if
/// [`image_upload_used`] is already `true`), letting `rune-render` materialize deferred
/// off-thread `ImageUploadGuard` workers when a `Gpu` is created before `ImageCache::new`.
///
/// `ON_IMAGE_UPLOAD` is only read inside [`mark_image_upload`], so binaries that never call
/// `mark_image_upload` leave the slot unread.
#[inline]
pub fn register_on_image_upload(hook: fn()) {
    if ON_IMAGE_UPLOAD.set(hook).is_ok() {
        fence(Ordering::SeqCst);
        if IMAGE_UPLOAD.load(Ordering::Acquire) {
            hook();
        }
    }
}

/// Marks full GPU image-atlas upload hooks used (and implies [`mark_image`]).
#[inline]
pub fn mark_image_upload() {
    IMAGE.store(true, Ordering::Release);
    if !IMAGE_UPLOAD.load(Ordering::Acquire) {
        mark_image_upload_cold();
    } else if let Some(hook) = ON_IMAGE_UPLOAD.get() {
        hook();
    }
}

#[cold]
#[inline(never)]
fn mark_image_upload_cold() {
    IMAGE_UPLOAD.store(true, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    if let Some(hook) = ON_IMAGE_UPLOAD.get() {
        hook();
    }
}

/// Whether full GPU image-atlas upload hooks have been marked used (for example by
/// `ImageCache::new` or `register_image_upload`).
#[inline(always)]
#[must_use]
pub fn image_upload_used() -> bool {
    IMAGE_UPLOAD.load(Ordering::Acquire)
}

/// Marks block-image upload hooks used (and implies [`mark_image`]).
#[inline(always)]
pub fn mark_block_image() {
    IMAGE.store(true, Ordering::Release);
    BLOCK_IMAGE.store(true, Ordering::Relaxed);
}

/// Whether block-image upload hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn block_image_used() -> bool {
    BLOCK_IMAGE.load(Ordering::Relaxed)
}

/// Marks retained-layer presentation (`PresentBridge`), GPU pose-only renderer state
/// (`PoseGpuState`), and `runtime::paint::retained` capture/pose subsystems used.
#[inline(always)]
pub fn mark_retained_layer() {
    RETAINED_LAYER.store(true, Ordering::Release);
}

/// Whether any retained-layer, auto-pose virtual list, imperative presenter, or direct GPU pose
/// producer has been marked used in this process.
#[inline(always)]
#[must_use]
pub fn retained_layer_used() -> bool {
    RETAINED_LAYER.load(Ordering::Acquire)
}

/// Marks the runtime WGSL compiler hook used.
#[inline(always)]
pub fn mark_wgsl_compiler() {
    WGSL_COMPILER.store(true, Ordering::Relaxed);
}

/// Whether the runtime WGSL compiler hook has been marked used.
#[inline(always)]
#[must_use]
pub fn wgsl_compiler_used() -> bool {
    WGSL_COMPILER.load(Ordering::Relaxed)
}
