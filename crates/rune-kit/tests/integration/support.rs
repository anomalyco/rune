//! Helpers the integration tests share: finding elements, pressing keys and running frames.

use rune::runtime::ElementInfo;
use rune::{Key, KeyEvent, Mods, Runtime};

/// The live (not exiting) element keyed `key`; panics when there is none.
pub fn find<S>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("no {key}"))
}

/// The first element keyed `key`, exiting ones included.
pub fn find_key<S>(rt: &Runtime<S>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

/// Every live (not exiting) element `f` accepts, in tree order.
pub fn find_all<S>(rt: &Runtime<S>, f: impl Fn(&ElementInfo) -> bool) -> Vec<ElementInfo> {
    rt.elements().into_iter().filter(|e| !e.exiting && f(e)).collect()
}

/// Sends `key` with no modifiers, then runs one 60 Hz frame.
pub fn press<S>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

/// Runs one 60 Hz frame.
pub fn tick<S>(rt: &mut Runtime<S>) {
    rt.frame(1.0 / 60.0);
}

/// Runs frames of `dt` until the runtime goes idle, at most `max_frames`.
///
/// Idle means what lets a real window sleep: the frame asked for no further frame and no timer
/// is due (`Runtime::frame` returns false while a hover delay or another timer is still
/// pending, so the frame result alone would stop too early).
pub fn settle<S>(rt: &mut Runtime<S>, dt: f64, max_frames: usize) {
    for _ in 0..max_frames {
        if !rt.frame(dt) && rt.wake_deadline().is_none() {
            break;
        }
    }
}
