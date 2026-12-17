use super::{AccentSlot, SystemAccent};

static CURRENT: AccentSlot = AccentSlot::new();

#[doc(hidden)] pub fn current() -> SystemAccent {
    CURRENT.current()
}

#[doc(hidden)] pub fn set_current(accent: SystemAccent) {
    CURRENT.set(accent);
}
