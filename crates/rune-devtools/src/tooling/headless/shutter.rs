//! Temporal supersampling (motion blur) shutter configuration and linear-light subframe
//! accumulator for headless capture and [`super::HeadlessStepper`].

// This module is loaded via `#[path]`, so child modules resolve relative to `headless/`.
#[path = "shutter/driver.rs"]
#[doc(hidden)] pub mod driver;

#[doc(hidden)] pub use driver::try_run_shuttered_frame;

pub use crate::app::args::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
#[doc(hidden)] pub use crate::app::headless_stepper::shutter::ShutterAccumulator;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::app::headless_stepper::shutter::f32_to_f16_bits;
