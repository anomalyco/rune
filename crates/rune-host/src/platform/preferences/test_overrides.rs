use std::cell::Cell;
use super::SystemContrast;

rune_core::tls::thread_local! {
    static CONTRAST: Cell<Option<Option<SystemContrast>>> = const { Cell::new(None) };
    static INCREASED_CONTRAST: Cell<Option<bool>> = const { Cell::new(None) };
    static REDUCED_TRANSPARENCY: Cell<Option<bool>> = const { Cell::new(None) };
    static BOLD_TEXT: Cell<Option<bool>> = const { Cell::new(None) };
    static BUTTON_SHAPES: Cell<Option<bool>> = const { Cell::new(None) };
    static DIFFERENTIATE_WITHOUT_COLOR: Cell<Option<bool>> = const { Cell::new(None) };
    static INVERT_COLORS: Cell<Option<bool>> = const { Cell::new(None) };
    static LEFT_TO_APP: Cell<Option<bool>> = const { Cell::new(None) };
}

#[doc(hidden)] pub fn contrast() -> Option<Option<SystemContrast>> { CONTRAST.with(Cell::get) }
#[doc(hidden)] pub fn increased_contrast() -> Option<bool> { INCREASED_CONTRAST.with(Cell::get) }
#[doc(hidden)] pub fn reduced_transparency() -> Option<bool> { REDUCED_TRANSPARENCY.with(Cell::get) }
#[doc(hidden)] pub fn bold_text() -> Option<bool> { BOLD_TEXT.with(Cell::get) }
#[doc(hidden)] pub fn button_shapes() -> Option<bool> { BUTTON_SHAPES.with(Cell::get) }
#[doc(hidden)] pub fn differentiate_without_color() -> Option<bool> { DIFFERENTIATE_WITHOUT_COLOR.with(Cell::get) }
#[doc(hidden)] pub fn invert_colors() -> Option<bool> { INVERT_COLORS.with(Cell::get) }
#[doc(hidden)] pub fn left_to_app() -> Option<bool> { LEFT_TO_APP.with(Cell::get) }

#[doc(hidden)] pub struct Guard {
    prev_contrast: Option<Option<SystemContrast>>,
    prev_increased: Option<bool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        CONTRAST.with(|c| c.set(self.prev_contrast));
        INCREASED_CONTRAST.with(|c| c.set(self.prev_increased));
    }
}

#[doc(hidden)] pub fn set_contrast(contrast: Option<SystemContrast>, increased_contrast: bool) -> Guard {
    let prev_contrast = CONTRAST.with(|c| c.replace(Some(contrast)));
    let prev_increased = INCREASED_CONTRAST.with(|c| c.replace(Some(increased_contrast)));
    Guard { prev_contrast, prev_increased }
}

#[doc(hidden)] pub struct ReducedTransparencyGuard {
    prev: Option<bool>,
}

impl Drop for ReducedTransparencyGuard {
    fn drop(&mut self) {
        REDUCED_TRANSPARENCY.with(|c| c.set(self.prev));
    }
}

#[doc(hidden)] pub fn set_reduced_transparency(reduced: bool) -> ReducedTransparencyGuard {
    let prev = REDUCED_TRANSPARENCY.with(|c| c.replace(Some(reduced)));
    ReducedTransparencyGuard { prev }
}

#[doc(hidden)] pub struct LeftToAppGuard {
    prev: Option<bool>,
}

impl Drop for LeftToAppGuard {
    fn drop(&mut self) {
        LEFT_TO_APP.with(|c| c.set(self.prev));
    }
}

#[doc(hidden)] pub fn set_left_to_app(leave: bool) -> LeftToAppGuard {
    let prev = LEFT_TO_APP.with(|c| c.replace(Some(leave)));
    LeftToAppGuard { prev }
}

#[doc(hidden)] pub struct BoolPrefGuard {
    slot: &'static rune_core::tls::LocalKey<Cell<Option<bool>>>,
    prev: Option<bool>,
}

impl Drop for BoolPrefGuard {
    fn drop(&mut self) {
        self.slot.with(|c| c.set(self.prev));
    }
}

#[doc(hidden)] pub fn set_bold_text(enabled: bool) -> BoolPrefGuard {
    let prev = BOLD_TEXT.with(|c| c.replace(Some(enabled)));
    BoolPrefGuard { slot: &BOLD_TEXT, prev }
}

#[doc(hidden)] pub fn set_button_shapes(enabled: bool) -> BoolPrefGuard {
    let prev = BUTTON_SHAPES.with(|c| c.replace(Some(enabled)));
    BoolPrefGuard { slot: &BUTTON_SHAPES, prev }
}

#[doc(hidden)] pub fn set_differentiate_without_color(enabled: bool) -> BoolPrefGuard {
    let prev = DIFFERENTIATE_WITHOUT_COLOR.with(|c| c.replace(Some(enabled)));
    BoolPrefGuard { slot: &DIFFERENTIATE_WITHOUT_COLOR, prev }
}

#[doc(hidden)] pub fn set_invert_colors(enabled: bool) -> BoolPrefGuard {
    let prev = INVERT_COLORS.with(|c| c.replace(Some(enabled)));
    BoolPrefGuard { slot: &INVERT_COLORS, prev }
}
