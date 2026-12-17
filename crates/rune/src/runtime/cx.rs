#[cfg(test)] #[allow(unused_imports)] use crate::{El, el, col, row, text};
pub use rune_el::runtime::cx::{
    APP_DRAG_READ_POINTER, COMMITS, Cx, CxCore, Env, PrimaryPointer, ViewDefaults, Waker,
    WindowSizeRead, commit_generation, display_features, provided, safe_area_insets,
};
#[cfg(test)]
pub(super) use rune_el::runtime::cx::{
    DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation,
    DisplayFeatureState, capture_provided,
};
mod clock;
pub(super) mod edr_headroom;
pub(crate) mod keyboard_inset;
pub(super) mod network_status;
pub(crate) mod shader_status;
pub(super) mod shortcuts_inhibit;
pub(crate) mod viewport;

#[cfg(test)] mod window_size_tests;
#[cfg(test)] mod display_features_tests;
#[cfg(test)] mod edr_headroom_tests;
#[cfg(test)] mod network_status_tests;
#[cfg(test)] mod provided_tests;
#[cfg(test)] mod shader_status_tests;
#[cfg(test)] mod viewport_tests;
