//! Non-Metal per-frame pipeline logic shared by [`super::embed::LayerHost`], compiled on all
//! test targets so the frame-step ordering, clock hand-off and request draining are verified
//! off-Apple too.

#[cfg(all(not(target_arch = "wasm32"), any(test, target_vendor = "apple", unix, target_os = "windows")))]
mod damage;
mod inner;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod obs;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod subtree;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_vendor = "apple", unix, target_os = "windows")))]
#[allow(unused_imports)]
pub(crate) use self::damage::*;
#[allow(unused_imports)]
pub(crate) use self::inner::*;
#[allow(unused_imports)]
pub(crate) use self::obs::*;

#[cfg(test)]
#[allow(unused_imports)]
use crate::frame::clock::FrameClock;
#[cfg(test)]
#[allow(unused_imports)]
use crate::frame::host_step::{self, Acquire, Gate, StepInfo};
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(test)]
#[allow(unused_imports)]
use crate::time::Instant;
#[cfg(test)]
#[allow(unused_imports)]
use crate::window::Missed;

#[cfg(test)]
#[path = "embed_frame_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "embed_frame_timeout_tests.rs"]
mod timeout_tests;

#[cfg(test)]
#[path = "embed_frame_obs_tests.rs"]
mod obs_tests;

#[cfg(all(test, any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[path = "embed_frame_prestep_tests.rs"]
mod prestep_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "embed_frame_spatial_tests.rs"]
mod spatial_tests;
