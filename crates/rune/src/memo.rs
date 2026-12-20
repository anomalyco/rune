#[cfg(test)] #[allow(unused_imports)] use rune_el::memo::key::EntryKey;
#[cfg(test)] #[allow(unused_imports)] use rune_el::el::ElFlags;
#[cfg(test)] #[allow(unused_imports)] use crate::{El, el, col, row, text};
#[cfg(test)] #[allow(unused_imports)] use std::rc::Rc;
#[cfg(test)] #[allow(unused_imports)] use std::hash::{Hash, Hasher};
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::layout_read::LayoutRects;
pub use rune_el::memo::*;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod cold_age_tests;
#[cfg(test)]
mod deferred_tests;
#[cfg(test)]
mod regression_tests;
#[cfg(test)]
mod key_digest_tests;
#[cfg(test)]
mod retained_move_tests;
#[cfg(test)]
mod retained_regression_tests;
#[cfg(test)]
mod retained_tests;
#[cfg(test)]
mod retention_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod verify_tests;
#[cfg(test)]
mod verify_regression_tests;
#[cfg(test)]
mod built_tests;
#[cfg(test)]
mod vrow_budget_tests;
#[cfg(test)]
#[path = "memo"]
mod t_memo_retention {
    #[allow(unused_imports)] use rune_el::memo::retention::*;
    #[allow(unused_imports)] use rune_el::memo::{Entry, EntryCold}; #[allow(unused_imports)] use rune_el::memo::key::EntryKey;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[cfg(test)]
    #[path = "retention_cascade_tests.rs"]
    mod cascade_tests;
}

#[cfg(test)]
mod derived_tests {
    use super::*;
    pub(super) fn scope(cache: MemoCache) -> Guard {
        enter(cache, crate::Env::default(), crate::SystemAccent::DEFAULT, false, false, false, 0, true,
            [0; 6], (200.0, 200.0), crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)), false, false, None, crate::runtime::layout_read::LayoutRects::default())
    }
}
