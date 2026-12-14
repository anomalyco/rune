//! Zero-sized uninhabited [`HeadlessStepper`] stub for lean release builds compiled without
//! `tooling` or `devtools`.
//!
//! Preserves 100% of [`HeadlessStepper`]'s public API surface while returning
//! [`crate::tooling::WITHOUT_TOOLING`] from constructors and compiling out the offscreen GPU
//! capture, shutter, and readback implementation.

#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::app::App;
use crate::el::Tx;
use crate::render::{Gpu, Renderer};
use crate::runtime::Runtime;

use super::super::rgba::{HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame};
use super::super::timings::PassTimings;

/// Pull-based deterministic headless frame stepper with synchronous raw RGBA readback and
/// structured per-pass CPU/GPU timing export.
///
/// Requires debug builds or Rune's `tooling` / `devtools` feature; constructors return an error
/// naming `tooling` in lean release builds.
pub struct HeadlessStepper<S: 'static>(Infallible, PhantomData<fn(S)>);

impl<S: 'static> HeadlessStepper<S> {
    /// Creates a new deterministic headless stepper, using the app's [`App::with_gpu`] device if
    /// installed or creating a fresh headless [`Gpu`] device.
    pub fn new(app: App<S>, config: HeadlessStepperConfig) -> Result<Self, String> {
        let _ = (app, config);
        Err(crate::tooling::WITHOUT_TOOLING.into())
    }

    /// Creates a new deterministic headless stepper reusing an existing [`Arc<Gpu>`].
    pub fn with_gpu(
        app: App<S>,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<Self, String> {
        let _ = (app, gpu, config);
        Err(crate::tooling::WITHOUT_TOOLING.into())
    }

    /// Advances the app by one deterministic virtual frame.
    pub fn step_frame(&mut self) -> Result<PassTimings, String> {
        match self.0 {}
    }

    /// Advances the app by `count` consecutive deterministic frames, returning their timings in order.
    pub fn step_frames(&mut self, _count: usize) -> Result<Vec<PassTimings>, String> {
        match self.0 {}
    }

    /// Advances the app by an explicit virtual delta `dt` in seconds.
    pub fn step_by(&mut self, _dt: f64) -> Result<PassTimings, String> {
        match self.0 {}
    }

    /// Deterministically advances from the current frame to `target_frame`.
    pub fn seek_to_frame(&mut self, _target_frame: u64) -> Result<PassTimings, String> {
        match self.0 {}
    }

    /// Deterministically advances from the current virtual time to `target_time_s` (seconds).
    pub fn seek_to_time(&mut self, _target_time_s: f64) -> Result<PassTimings, String> {
        match self.0 {}
    }

    /// Reads back the most recently stepped frame as uncompressed straight sRGB RGBA8 bytes.
    #[inline]
    pub fn read_rgba_buffer(&mut self) -> Result<RgbaFrame, String> {
        match self.0 {}
    }

    /// Reads back the most recently stepped frame as uncompressed linear-light RGBA `f32` channels.
    #[inline]
    pub fn read_linear_rgba_buffer(&mut self) -> Result<LinearRgbaFrame, String> {
        match self.0 {}
    }

    /// Steps one deterministic frame and immediately reads back its raw RGBA8 buffer and timings.
    pub fn step_and_read_rgba(&mut self) -> Result<(RgbaFrame, PassTimings), String> {
        match self.0 {}
    }

    /// Resizes the logical viewport and reallocates the offscreen render target.
    #[inline]
    pub fn resize(&mut self, _size: (f32, f32), _scale: f32) -> Result<(), String> {
        match self.0 {}
    }

    /// Flushes and finalizes any attached [`App::gpu_frame_sink`] and [`App::frame_sink`].
    #[inline]
    pub fn finish(self) -> Result<(), String> {
        match self.0 {}
    }

    /// Enables or disables accumulating every rendered frame's [`PassTimings`] into [`Self::timings_history`].
    #[inline]
    pub fn set_record_history(&mut self, _enabled: bool) {
        match self.0 {}
    }

    /// Clears recorded [`Self::timings_history`].
    #[inline]
    pub fn clear_timings_history(&mut self) {
        match self.0 {}
    }

    /// Returns the most recently rendered frame's [`PassTimings`], if any frame has been rendered.
    #[inline]
    pub fn last_timings(&self) -> Option<&PassTimings> {
        match self.0 {}
    }

    /// Returns all accumulated [`PassTimings`] recorded while [`Self::set_record_history`] was on.
    #[inline]
    pub fn timings_history(&self) -> &[PassTimings] {
        match self.0 {}
    }

    /// Exports recorded [`Self::timings_history`] as a JSON array string.
    #[inline]
    pub fn export_timings_json(&self) -> String {
        match self.0 {}
    }

    /// Current zero-based frame index.
    #[inline]
    pub const fn frame_index(&self) -> u64 {
        match self.0 {}
    }

    /// Current virtual timeline timestamp in seconds.
    #[inline]
    pub const fn time_s(&self) -> f64 {
        match self.0 {}
    }

    /// Current physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn pixel_size(&self) -> (u32, u32) {
        match self.0 {}
    }

    /// Current logical viewport size in points `(width, height)`.
    #[inline]
    pub const fn logical_size(&self) -> (f32, f32) {
        match self.0 {}
    }

    /// Current device scale factor.
    #[inline]
    pub const fn scale(&self) -> f32 {
        match self.0 {}
    }

    /// Configured virtual frame rate in frames per second.
    #[inline]
    pub const fn fps(&self) -> f64 {
        match self.0 {}
    }

    /// Borrows the underlying [`Runtime<S>`].
    #[inline]
    pub fn runtime(&self) -> &Runtime<S> {
        match self.0 {}
    }

    /// Mutably borrows the underlying [`Runtime<S>`].
    #[inline]
    pub fn runtime_mut(&mut self) -> &mut Runtime<S> {
        match self.0 {}
    }

    /// Borrows the app's state `S`.
    #[inline]
    pub fn state(&self) -> &S {
        match self.0 {}
    }

    /// Mutably borrows the app's state `S`.
    #[inline]
    pub fn state_mut(&mut self) -> &mut S {
        match self.0 {}
    }

    /// Runs a state update closure with [`Tx`] against the underlying runtime.
    #[inline]
    pub fn update(&mut self, _f: impl FnOnce(&mut S, &mut Tx)) {
        match self.0 {}
    }

    /// Borrows the shared [`Gpu`] device.
    #[inline]
    pub fn gpu(&self) -> &Arc<Gpu> {
        match self.0 {}
    }

    /// Borrows the offscreen [`Renderer`].
    #[inline]
    pub fn renderer(&self) -> &Renderer {
        match self.0 {}
    }
}
