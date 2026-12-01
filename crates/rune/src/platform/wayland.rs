pub(crate) mod activation;
pub(crate) mod backdrop;
pub(crate) mod drag_source;
pub(crate) mod drop;
#[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
pub(crate) mod foreign;
pub(crate) mod output;
pub(crate) mod pipe;
pub(crate) mod pipe_write;
pub(crate) mod presentation;
pub(crate) mod primary_selection;
pub(crate) mod serial;
pub(crate) mod teardown;
#[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod wire_test_support;
