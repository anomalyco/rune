//! Minimal `AVFoundation` ABI types, constants, foreign declarations, and
//! [`Retained`](crate::Retained) Objective-C wrappers.
//!
//! Enabled by the `av-foundation` Cargo feature, which links Apple's
//! `AVFoundation` framework (including its re-exported `AVFAudio` and
//! `AVFCapture` symbols). Cross-framework bindings are gated on their peer
//! feature so every feature subset compiles independently:
//!
//! - `foundation`: methods referencing `NSError`, `NSURL`, `NSArray`,
//!   `NSDictionary`, or `NSData`, plus `Deref<Target = NSObject>` upcasts.
//! - `core-media`: methods referencing `CMTime`, `CMTimeRange`,
//!   `CMPersistentTrackID`, or `CMSampleBuffer`.
//! - `core-video`: `AVPlayerItemVideoOutput::copy_pixel_buffer_for_item_time`
//!   (also requires `core-media`).
//! - `core-graphics`: `AVAssetImageGenerator::copy_cg_image_at_time` (also
//!   requires `core-media` and `foundation`).
//! - `quartz-core`: `Deref<Target = CALayer>` for `AVPlayerLayer` (unavailable on `watchos`).
//!
//! macOS-only APIs (`AVURLAssetShouldSupportAliasDataReferencesKey`,
//! `AVPlayer::{audio_output_device_unique_id, set_audio_output_device_unique_id}`)
//! are gated on `target_os = "macos"`; iOS-only [`AVAudioSession`] bindings are
//! gated on `target_os = "ios"`; iOS 16+ / macOS 13+
//! `entireLengthAvailableOnDemand` accessors are guarded with
//! `respondsToSelector:` for iOS 15 compatibility.

mod asset;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod audio;
#[cfg(not(target_os = "watchos"))]
mod composition;
mod item;
mod loader;
mod player;
mod reader;
mod sys;
mod types;

pub use sys::*;
pub use types::*;
