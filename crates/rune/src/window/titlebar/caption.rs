//! Re-exports of pure custom-titlebar caption builders owned by `rune-el`.

#[cfg(test)]
use crate::Color;
#[cfg(test)]
use crate::el::el;

#[cfg(test)]
use super::CaptionButton;
#[cfg(all(test, not(target_arch = "wasm32")))]
use super::{Caption, linux};

#[cfg(test)]
pub(crate) use rune_el::runtime_pods::titlebar::caption::{BORDER_KEY, SERVER_EDGES_KEY};
pub(crate) use rune_el::runtime_pods::titlebar::caption::{
    BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY, frame, resize_edges_frame, system_bar_height,
};
#[cfg(test)]
use rune_el::runtime_pods::titlebar::caption::{
    ROUND_CIRCLE, no_transition, symbol_el, symbol_el_flat,
};
#[cfg(all(test, not(target_arch = "wasm32")))]
use rune_el::runtime_pods::titlebar::caption::{
    acting, button_el, csd_border, edges, system_headerbar,
};

#[cfg(test)]
#[path = "caption_tests.rs"]
mod tests;
