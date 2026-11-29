pub(crate) mod activation;
pub(crate) mod aspect_ratio;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod overlay;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod pointer;
pub(crate) mod query;
pub(crate) mod window_menu;
pub(crate) mod wm_state;
pub(crate) mod xwayland;
