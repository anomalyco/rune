#![forbid(unsafe_code)]
#[doc(hidden)] pub mod after_presented;
#[doc(hidden)] pub mod capture;
#[doc(hidden)]
pub mod live_log {
    #[inline]
    pub fn waker(at: &'static std::panic::Location<'static>, wait: std::time::Duration) {
        crate::hooks::waker(at, wait);
    }
}
