//! Monotonic `AtomicBool` latches recording whether optional `rune-render` or `rune-gpu`
//! subsystems were constructed by element builders, so `el` never calls `rune-render` or
//! `rune-gpu` directly.
//!
//! Each subsystem's lazy `OnceLock` reader checks its latch when unset and runs its `#[cold]`
//! registration once on demand. When an app never marks a latch, Thin LTO folds it to `false`
//! and dead-strips the cold initializer and hooked subsystem without feature flags.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};

static LAYER_ISOLATION: AtomicBool = AtomicBool::new(false);
static LAYER_EFFECTS: AtomicBool = AtomicBool::new(false);
static EFFECT_WARM: AtomicBool = AtomicBool::new(false);
static BACKDROP_BLUR: AtomicBool = AtomicBool::new(false);
static ELEMENT_SHADER: AtomicBool = AtomicBool::new(false);
static BLOCK_IMAGE: AtomicBool = AtomicBool::new(false);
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

/// Marks block-image upload hooks used.
#[inline(always)]
pub fn mark_block_image() {
    BLOCK_IMAGE.store(true, Ordering::Relaxed);
}

/// Whether block-image upload hooks have been marked used.
#[inline(always)]
#[must_use]
pub fn block_image_used() -> bool {
    BLOCK_IMAGE.load(Ordering::Relaxed)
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
