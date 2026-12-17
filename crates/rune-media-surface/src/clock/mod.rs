//! Exact rational time primitives (`fps_num / fps_den`), signed frame indices, and audio-clock
//! positions shared between native video surfaces and higher-level frame clocks.

mod rational;
#[cfg(test)]
mod rational_tests;

pub use rational::AudioPosition;
pub use rational::FrameIndex;
pub use rational::FrameRate;
pub use rational::RationalTime;
#[doc(hidden)]
pub use rational::frames_to_duration;
