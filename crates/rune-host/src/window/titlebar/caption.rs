//! Re-exports of pure custom-titlebar caption builders owned by `rune-el`.

#[cfg(any(test, feature = "test-hooks"))]
use crate::Color;
#[cfg(any(test, feature = "test-hooks"))]
use crate::el::el;

#[cfg(any(test, feature = "test-hooks"))]
use super::CaptionButton;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use super::{Caption, linux};

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::runtime_pods::titlebar::caption::{BORDER_KEY, SERVER_EDGES_KEY};
#[doc(hidden)] pub use rune_el::runtime_pods::titlebar::caption::{
    BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY, frame, resize_edges_frame, system_bar_height,
};
#[cfg(any(test, feature = "test-hooks"))]
use rune_el::runtime_pods::titlebar::caption::{
    ROUND_CIRCLE, no_transition, symbol_el, symbol_el_flat,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use rune_el::runtime_pods::titlebar::caption::{
    acting, button_el, csd_border, edges, system_headerbar,
};
