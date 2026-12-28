//! Pure state machines for a window's lifetime, sight, reveal, minimize, rest, first frame, wake
//! work and frame geometry.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod first_frame;
#[doc(hidden)] pub mod frame;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod heap_trim;
#[doc(hidden)] pub mod hold;
#[doc(hidden)] pub mod life;
#[doc(hidden)] pub mod minimize;
#[doc(hidden)] pub mod opacity;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod reopen;
#[doc(hidden)] pub mod rest;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod reveal;
#[doc(hidden)] pub mod sight;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod wake;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use first_frame::FirstFrame;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use hold::{FrameHoldEffect, FrameHoldEvent, FrameHoldState, HoldFacts};
#[doc(hidden)] pub use life::Life;
#[doc(hidden)] pub use minimize::{Minimize, MinimizeEvent};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use reopen::{ReopenState, apply_create_plan};
#[doc(hidden)] pub use rest::{Rest, RestEffect, RestEvent};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use reveal::{
    FirstPresentEffect, FirstPresentEvent, FirstPresentHold, Found, ResumeAction, Reveal,
    RevealEffect, create_visible, first_present_reveal, macos_reveal_draws_synchronously,
    resume_action,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use reveal::found_for_window;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use sight::Cover;
#[doc(hidden)] pub use sight::Sight;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use wake::{WakeFacts, WakeWork};
