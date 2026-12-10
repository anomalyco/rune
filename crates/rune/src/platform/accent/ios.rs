use super::{AccentSlot, SystemAccent};

static CURRENT: AccentSlot = AccentSlot::new();

pub(super) fn current() -> SystemAccent {
    CURRENT.current()
}

pub(super) fn set_current(accent: SystemAccent) {
    CURRENT.set(accent);
}
