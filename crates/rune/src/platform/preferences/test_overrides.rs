use std::cell::Cell;
use super::SystemContrast;

thread_local! {
    static CONTRAST: Cell<Option<Option<SystemContrast>>> = const { Cell::new(None) };
    static INCREASED_CONTRAST: Cell<Option<bool>> = const { Cell::new(None) };
    static REDUCED_TRANSPARENCY: Cell<Option<bool>> = const { Cell::new(None) };
    static LEFT_TO_APP: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn contrast() -> Option<Option<SystemContrast>> { CONTRAST.with(Cell::get) }
pub(super) fn increased_contrast() -> Option<bool> { INCREASED_CONTRAST.with(Cell::get) }
pub(super) fn reduced_transparency() -> Option<bool> { REDUCED_TRANSPARENCY.with(Cell::get) }
pub(super) fn left_to_app() -> Option<bool> { LEFT_TO_APP.with(Cell::get) }

pub(crate) struct Guard {
    prev_contrast: Option<Option<SystemContrast>>,
    prev_increased: Option<bool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        CONTRAST.with(|c| c.set(self.prev_contrast));
        INCREASED_CONTRAST.with(|c| c.set(self.prev_increased));
    }
}

pub(crate) fn set_contrast(contrast: Option<SystemContrast>, increased_contrast: bool) -> Guard {
    let prev_contrast = CONTRAST.with(|c| c.replace(Some(contrast)));
    let prev_increased = INCREASED_CONTRAST.with(|c| c.replace(Some(increased_contrast)));
    Guard { prev_contrast, prev_increased }
}

pub(crate) struct ReducedTransparencyGuard {
    prev: Option<bool>,
}

impl Drop for ReducedTransparencyGuard {
    fn drop(&mut self) {
        REDUCED_TRANSPARENCY.with(|c| c.set(self.prev));
    }
}

pub(crate) fn set_reduced_transparency(reduced: bool) -> ReducedTransparencyGuard {
    let prev = REDUCED_TRANSPARENCY.with(|c| c.replace(Some(reduced)));
    ReducedTransparencyGuard { prev }
}

pub(crate) struct LeftToAppGuard {
    prev: Option<bool>,
}

impl Drop for LeftToAppGuard {
    fn drop(&mut self) {
        LEFT_TO_APP.with(|c| c.set(self.prev));
    }
}

pub(crate) fn set_left_to_app(leave: bool) -> LeftToAppGuard {
    let prev = LEFT_TO_APP.with(|c| c.replace(Some(leave)));
    LeftToAppGuard { prev }
}
