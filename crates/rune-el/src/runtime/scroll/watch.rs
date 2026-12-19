#![forbid(unsafe_code)]
use std::cell::Cell;

rune_core::tls::thread_local! {
    #[doc(hidden)]
    pub static SCROLL_WATCH_STATE: Cell<(bool, bool, f64)> = const { Cell::new((false, false, 0.0)) };
}

#[doc(hidden)]
pub fn scroll_watch_state() -> (bool, bool, f64) {
    SCROLL_WATCH_STATE.get()
}
